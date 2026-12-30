//! The mirror's flow on a fake hub: the Library's end-to-end check.
//!
//! The hub here answers from prepared changes pages, a prepared status and prepared file bytes,
//! and records what it was asked. The flow: sync two pages, list with the default view, a personal
//! item of another person is hidden until that person is named, a deleted row disappears, the
//! unseen count counts only what arrives after the first sync, a cursor carries to the next page,
//! and the status reports the hub — including `peerAccess: false` when the hub refuses this
//! computer's token. Then the fetch and change half: a fetch lands the original and the readable
//! with the sha256 the mirror recorded, a change and a delete each go out with a notice and an
//! undo that restores, opening a program is refused, and an arrival notifies once for this
//! computer's own items.

use crate::{arrival, fetch, ops, store, sync};
use helm_core::db::{Database, MigrationRegistry};
use helm_ipc::{AppEvent, OpCtx, RecordingSink, Services};
use helm_relay::hub_http::{HubError, LibraryHub};
use serde_json::{json, Value};
use std::path::Path;
use std::sync::{Arc, Mutex};

/// A hub that answers from prepared pages, prepared file bytes and prepared replies, and records
/// what it was asked.
struct FakeHub {
    pages: Mutex<Vec<Value>>,
    status: Mutex<Result<Value, HubError>>,
    queries: Mutex<Vec<String>>,
    /// The bytes a file route serves, by route.
    files: Mutex<std::collections::HashMap<String, Vec<u8>>>,
    /// The file routes asked for, in order.
    fetches: Mutex<Vec<String>>,
    /// What `send_json` was asked, in order: method, path, body.
    calls: Mutex<Vec<(String, String, Value)>>,
    /// A path whose `send_json` is refused, as a hub that fell away part-way would.
    refuse: Mutex<Option<String>>,
}

impl FakeHub {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            pages: Mutex::new(Vec::new()),
            status: Mutex::new(Ok(json!({"ok": true, "version": 1}))),
            queries: Mutex::new(Vec::new()),
            files: Mutex::new(std::collections::HashMap::new()),
            fetches: Mutex::new(Vec::new()),
            calls: Mutex::new(Vec::new()),
            refuse: Mutex::new(None),
        })
    }

    fn push_page(&self, page: Value) {
        self.pages.lock().unwrap().push(page);
    }

    fn set_status(&self, status: Result<Value, HubError>) {
        *self.status.lock().unwrap() = status;
    }

    fn queries(&self) -> Vec<String> {
        self.queries.lock().unwrap().clone()
    }

    /// The bytes a file route serves.
    fn put_file(&self, route: &str, bytes: Vec<u8>) {
        self.files.lock().unwrap().insert(route.to_owned(), bytes);
    }

    fn fetches(&self) -> Vec<String> {
        self.fetches.lock().unwrap().clone()
    }

    fn calls(&self) -> Vec<(String, String, Value)> {
        self.calls.lock().unwrap().clone()
    }

    /// The events of one kind, in order.
    fn events_of(&self, sink: &RecordingSink, kind: &str) -> Vec<AppEvent> {
        sink.events
            .lock()
            .unwrap()
            .iter()
            .filter(|e| e.kind == kind)
            .cloned()
            .collect()
    }
}

impl LibraryHub for FakeHub {
    fn configured(&self) -> bool {
        true
    }
    fn person(&self) -> String {
        "7".to_owned()
    }
    fn get_json(&self, path: &str, query: Option<&str>) -> Result<Value, HubError> {
        match path {
            "/library/changes" => {
                if let Some(q) = query {
                    self.queries.lock().unwrap().push(q.to_owned());
                }
                let mut pages = self.pages.lock().unwrap();
                if pages.is_empty() {
                    return Ok(json!({
                        "items": [], "albums": [], "memberships": [], "seq": 0, "more": false,
                    }));
                }
                let page = pages.remove(0);
                // A page marked `drop` is the line going between two pages.
                if page.get("drop").is_some() {
                    return Err(HubError::Unreachable);
                }
                Ok(page)
            }
            "/library/status" => self.status.lock().unwrap().clone(),
            _ => Err(HubError::Unreachable),
        }
    }
    fn get_to_file(&self, path: &str, dest: &Path, _resume: bool) -> Result<(), HubError> {
        self.fetches.lock().unwrap().push(path.to_owned());
        match self.files.lock().unwrap().get(path) {
            Some(bytes) => {
                std::fs::write(dest, bytes).map_err(|_| HubError::Unreachable)?;
                Ok(())
            }
            None => Err(HubError::Unreachable),
        }
    }
    fn send_json(&self, method: &str, path: &str, body: Value) -> Result<Value, HubError> {
        self.calls
            .lock()
            .unwrap()
            .push((method.to_owned(), path.to_owned(), body));
        if self.refuse.lock().unwrap().as_deref() == Some(path) {
            return Err(HubError::Unreachable);
        }
        Ok(json!({}))
    }
    fn upload_file(&self, _meta: &Value, _file: &Path) -> Result<Value, HubError> {
        Err(HubError::Unreachable)
    }
}

/// A hook that keeps what the sync told it.
#[derive(Default)]
struct RecordingHook(Mutex<Vec<sync::Page>>);

impl sync::SyncHook for RecordingHook {
    fn applied(&self, page: sync::Page) {
        self.0.lock().unwrap().push(page);
    }
}

/// One item as the hub's feed sends it.
fn item(id: &str, owner: i64, scope: &str, seq: i64, created: &str) -> Value {
    json!({
        "id": id, "owner": owner, "scope": scope, "caption": "",
        "name": format!("{id}.jpg"), "mime": "image/jpeg", "size": 1000,
        "sha256": format!("sha-{id}"), "width": 100, "height": 80,
        "takenAt": null, "createdAt": created, "sourceKind": "phone",
        "sourceClient": 1, "sourceLabel": "phone", "sourceChat": null,
        "clientId": "phone-1", "previewSha": null, "readableSha": null,
        "seq": seq, "deletedAt": null, "changedBy": null, "updatedAt": created,
    })
}

/// One album as the hub's feed sends it.
fn album(
    id: &str,
    name: &str,
    builtin: Option<&str>,
    scope: &str,
    owner: Option<i64>,
    seq: i64,
) -> Value {
    json!({
        "id": id, "name": name, "builtin": builtin, "scope": scope,
        "owner": owner, "createdAt": "2026-12-23T09:00:00.000Z", "seq": seq,
        "deletedAt": null,
    })
}

/// One membership as the hub's feed sends it.
fn member(item: &str, album: &str, seq: i64) -> Value {
    json!({"item": item, "album": album, "seq": seq, "deleted": false})
}

/// The mirror on a temp database, with a fake hub (its person is 7), a profile folder to fetch
/// into, and a profile of Ben's linked to person 8.
struct Harness {
    db: Arc<Database>,
    hub: Arc<FakeHub>,
    events: Arc<RecordingSink>,
    lib: Arc<sync::Library>,
    profile: Arc<helm_core::profile::Profile>,
    _tmp: tempfile::TempDir,
}

fn harness() -> Harness {
    let tmp = tempfile::tempdir().unwrap();
    let mut reg = MigrationRegistry::new();
    reg.initializer("library-mirror", store::init);
    // The profiles tables only: the profiles crate's chat-identity step needs the chats columns
    // the chats crate's own migrations add, and these tests have no chats.
    reg.initializer("profiles", helm_profiles::store::init);
    let db = Arc::new(Database::open(&tmp.path().join("helm.db"), &reg).unwrap());
    db.write(|tx| -> rusqlite::Result<()> {
        tx.execute(
            "INSERT INTO profiles (id, name, colour, hub_person_id, is_home, created_at)
             VALUES ('ben', 'Ben', '', '8', 1, 0)",
            [],
        )?;
        Ok(())
    })
    .unwrap();
    let hub = FakeHub::new();
    let events = Arc::new(RecordingSink::default());
    let lib = sync::Library::new(db.clone(), hub.clone(), events.clone());
    let profile = Arc::new(helm_core::profile::Profile::open(&tmp.path().join("prof")).unwrap());
    Harness {
        db,
        hub,
        events,
        lib,
        profile,
        _tmp: tmp,
    }
}

impl Harness {
    fn ctx(&self) -> OpCtx {
        let mut services = Services::new();
        services.insert(self.db.clone());
        services.insert(self.lib.clone());
        services.insert(self.profile.clone());
        OpCtx {
            services: Arc::new(services),
            events: self.events.clone(),
        }
    }

    fn sync(&self) {
        self.lib.mark_dirty();
        self.lib.sync().unwrap();
    }

    /// Sets a preference, as a window or a chat would.
    fn set_pref(&self, key: &str, value: Value) {
        self.db
            .write(|tx| helm_core::prefs::set_raw(tx, key, &value))
            .unwrap();
    }
}

fn ids(page: &Value) -> Vec<String> {
    page["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["id"].as_str().unwrap().to_owned())
        .collect()
}

fn query<'a>(
    album: Option<&'a str>,
    query: Option<&'a str>,
    limit: i64,
    offset: i64,
) -> store::ListQuery<'a> {
    store::ListQuery {
        album,
        query,
        kind: None,
        source: None,
        since: None,
        limit,
        offset,
    }
}

/// Two pages apply in order, each in its own transaction, and the default view shows Shared
/// plus this person's own.
#[test]
fn two_pages_apply_and_the_default_view_holds() {
    let h = harness();
    h.hub.push_page(json!({
        "items": [item("a", 8, "everyone", 1, "2026-12-23T10:00:00.000Z")],
        "albums": [album("inbox", "Sent from mobile", Some("inbox"), "everyone", None, 1)],
        "memberships": [member("a", "inbox", 1)],
        "seq": 1,
        "more": true,
    }));
    h.hub.push_page(json!({
        "items": [
            item("b", 7, "me", 2, "2026-12-23T11:00:00.000Z"),
            item("c", 8, "me", 3, "2026-12-23T12:00:00.000Z"),
        ],
        "albums": [],
        "memberships": [member("b", "inbox", 2), member("c", "inbox", 3)],
        "seq": 3,
        "more": false,
    }));
    h.sync();

    // Both pages were asked for, from the mirror's seq each time.
    let asked = h.hub.queries();
    assert_eq!(
        asked,
        vec![
            "since=0&limit=500".to_owned(),
            "since=1&limit=500".to_owned()
        ]
    );

    // The default view: a (shared) and b (this person's own) — not c, Ben's personal one.
    let page = store::list(
        &h.db,
        &store::View::Default(Some(7)),
        &query(None, None, 50, 0),
    )
    .unwrap();
    assert_eq!(ids(&json!({"items": page.items})), ["b", "a"]);
    let items = page.items;
    assert_eq!(items[0]["id"], "b");
    assert_eq!(items[0]["mine"], json!(true));
    assert_eq!(items[0]["owner"]["personId"], "7");
    assert_eq!(items[0]["albums"][0]["id"], "inbox");
    assert_eq!(items[0]["width"], json!(100));
    // No preview on the hub, but a picture this PC can draw: it makes its own.
    assert_eq!(items[0]["preview"], json!(true));
    assert_eq!(items[0]["local"], json!(false));

    // The album rail: the inbox is shared, so everyone sees it.
    let albums = store::albums(&h.db, &store::View::Default(Some(7))).unwrap();
    assert_eq!(albums.len(), 1);
    assert_eq!(albums[0]["id"], "inbox");
    assert_eq!(albums[0]["count"], json!(3));
    // Its cover holds only pictures this person sees, the newest first.
    let cover = json!([{"id": "b", "preview": true}, {"id": "a", "preview": true}]);
    assert_eq!(albums[0]["covers"], cover);
    let everything = ops::albums(&h.ctx(), json!({})).unwrap();
    assert_eq!(everything["all"], json!({"count": 2, "covers": cover}));
    assert_eq!(everything["chats"], json!({"count": 0, "covers": []}));

    // One event per applied page.
    assert_eq!(h.events.kinds(), ["library_changed", "library_changed"]);
}

/// A personal item of another person is hidden by default, and shown when that person is named.
#[test]
fn a_personal_item_is_hidden_until_its_person_is_named() {
    let h = harness();
    h.hub.push_page(json!({
        "items": [
            item("own", 7, "me", 1, "2026-12-23T10:00:00.000Z"),
            item("bens", 8, "me", 2, "2026-12-23T11:00:00.000Z"),
            item("shared", 8, "everyone", 3, "2026-12-23T12:00:00.000Z"),
        ],
        "albums": [],
        "memberships": [],
        "seq": 3,
        "more": false,
    }));
    h.sync();

    // The default view: this person's own and everyone's — not Ben's personal one.
    let page = store::list(
        &h.db,
        &store::View::Default(Some(7)),
        &query(None, None, 50, 0),
    )
    .unwrap();
    let got: Vec<&str> = page
        .items
        .iter()
        .map(|i| i["id"].as_str().unwrap())
        .collect();
    assert_eq!(got, ["shared", "own"]);

    // Naming Ben lists his, his scope and all.
    let named = ops::list(&h.ctx(), json!({"person": "Ben"})).unwrap();
    let got: Vec<&str> = named["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["id"].as_str().unwrap())
        .collect();
    assert_eq!(got, ["shared", "bens"]);

    // "me" shows this person's; "any" shows everything; a name nobody is linked to shows
    // nothing, not everything.
    let mine = ops::list(&h.ctx(), json!({"person": "me"})).unwrap();
    assert_eq!(ids(&mine), ["own"]);
    let any = ops::list(&h.ctx(), json!({"person": "any"})).unwrap();
    assert_eq!(ids(&any), ["shared", "bens", "own"]);
    let nobody = ops::list(&h.ctx(), json!({"person": "Nobody"})).unwrap();
    assert_eq!(ids(&nobody), Vec::<String>::new());
}

/// A deleted row disappears from every view; a purged one goes for good, its row gone.
#[test]
fn a_deleted_row_disappears() {
    let h = harness();
    h.hub.push_page(json!({
        "items": [
            item("x", 7, "me", 1, "2026-12-23T10:00:00.000Z"),
            item("y", 7, "me", 2, "2026-12-23T11:00:00.000Z"),
            item("z", 8, "everyone", 3, "2026-12-23T12:00:00.000Z"),
        ],
        "albums": [],
        "memberships": [member("x", "inbox", 1), member("y", "inbox", 2), member("z", "inbox", 3)],
        "seq": 3,
        "more": false,
    }));
    h.sync();
    // x is removed (its undo window runs on the hub), y is purged for good.
    h.hub.push_page(json!({
        "items": [
            {"id": "x", "deleted": true, "seq": 4},
            {"id": "y", "deleted": true, "purged": true, "seq": 5},
        ],
        "albums": [],
        "memberships": [],
        "seq": 5,
        "more": false,
    }));
    h.sync();

    let page = store::list(&h.db, &store::View::All, &query(None, None, 50, 0)).unwrap();
    assert_eq!(ids(&json!({"items": page.items})), ["z"]);
    assert!(store::one(&h.db, "x", Some(7)).unwrap().is_none());
    assert!(store::one(&h.db, "y", Some(7)).unwrap().is_none());
    // The soft-deleted row is kept for its undo window, marked gone; the purged one is gone.
    let kept: Option<String> =
        h.db.snapshot(|tx| -> rusqlite::Result<Option<String>> {
            Ok(tx
                .query_row(
                    "SELECT deleted_at FROM library_items WHERE id = 'x'",
                    [],
                    |r| r.get(0),
                )
                .ok())
        })
        .unwrap();
    assert!(kept.is_some());
    let gone: bool =
        h.db.snapshot(|tx| -> rusqlite::Result<bool> {
            Ok(tx
                .query_row("SELECT 1 FROM library_items WHERE id = 'y'", [], |_| {
                    Ok(true)
                })
                .unwrap_or(false))
        })
        .unwrap();
    assert!(!gone);
}

/// The unseen count: nothing on the first sync of an empty mirror, then what arrives.
#[test]
fn the_unseen_count_starts_after_the_first_sync() {
    let h = harness();
    h.hub.push_page(json!({
        "items": [item("a", 7, "me", 1, "2026-12-23T10:00:00.000Z")],
        "albums": [],
        "memberships": [],
        "seq": 1,
        "more": true,
    }));
    h.hub.push_page(json!({ "drop": true }));
    h.lib.mark_dirty();
    assert!(h.lib.sync().is_err());
    // The next sync carries on with the same history.
    h.hub.push_page(json!({
        "items": [item("b", 7, "me", 2, "2026-12-23T11:00:00.000Z")],
        "albums": [],
        "memberships": [],
        "seq": 2,
        "more": false,
    }));
    h.sync();
    // The first sync of an empty mirror is history, not new arrivals.
    assert_eq!(store::unseen(&h.db), 0);

    h.hub.push_page(json!({
        "items": [item("c", 7, "me", 3, "2026-12-23T12:00:00.000Z")],
        "albums": [],
        "memberships": [],
        "seq": 3,
        "more": false,
    }));
    h.sync();
    assert_eq!(store::unseen(&h.db), 1);

    // Opening the Library puts the count back to nothing.
    ops::seen(&h.ctx(), json!({})).unwrap();
    assert_eq!(store::unseen(&h.db), 0);
}

/// A cursor carries to the next page; the last page has none.
#[test]
fn a_cursor_carries_to_the_next_page() {
    let h = harness();
    h.hub.push_page(json!({
        "items": [
            item("a", 7, "me", 1, "2026-12-23T10:00:00.000Z"),
            item("b", 7, "me", 2, "2026-12-23T11:00:00.000Z"),
            item("c", 7, "me", 3, "2026-12-23T12:00:00.000Z"),
        ],
        "albums": [],
        "memberships": [],
        "seq": 3,
        "more": false,
    }));
    h.sync();

    let first = ops::list(&h.ctx(), json!({"limit": 2})).unwrap();
    assert_eq!(ids(&first), ["c", "b"]);
    assert_eq!(first["cursor"], json!("2"));
    let second = ops::list(&h.ctx(), json!({"limit": 2, "cursor": "2"})).unwrap();
    assert_eq!(ids(&second), ["a"]);
    assert_eq!(second["cursor"], Value::Null);
}

/// The status reports the hub and its knobs; a refusal says reachable but no library access.
#[test]
fn status_reports_the_hub_and_its_refusals() {
    let h = harness();
    h.hub.set_status(Ok(json!({
        "ok": true, "version": 1, "inboxDays": 30,
        "maxItemBytes": 26214400, "quotaBytes": 1073741824, "usedBytes": 4096,
    })));
    let out = ops::status(&h.ctx(), json!({})).unwrap();
    assert_eq!(out["configured"], json!(true));
    assert_eq!(out["reachable"], json!(true));
    assert_eq!(out["peerAccess"], json!(true));
    assert_eq!(out["inboxDays"], json!(30));
    assert_eq!(out["maxItemBytes"], json!(26214400));
    assert_eq!(out["quotaBytes"], json!(1073741824));
    assert_eq!(out["usedBytes"], json!(4096));
    assert_eq!(out["seq"], json!(0));
    assert_eq!(out["unseen"], json!(0));
    // The knob is remembered, so an item kept only in the inbox carries its expiry.
    assert_eq!(store::inbox_days(&h.db), 30);
    h.hub.push_page(json!({
        "items": [item("a", 7, "me", 1, "2026-12-23T10:00:00.000Z")],
        "albums": [album("inbox", "Sent from mobile", Some("inbox"), "everyone", None, 1)],
        "memberships": [member("a", "inbox", 1)],
        "seq": 1,
        "more": false,
    }));
    h.sync();
    let listed = ops::list(&h.ctx(), json!({})).unwrap();
    assert_eq!(
        listed["items"][0]["expiresAt"],
        json!("2027-01-22T10:00:00.000Z")
    );

    // A refusal: the hub answered, so it is reachable, but this computer's token does not reach
    // the household's library.
    h.hub.set_status(Err(HubError::Refused(403)));
    let out = ops::status(&h.ctx(), json!({})).unwrap();
    assert_eq!(out["configured"], json!(true));
    assert_eq!(out["reachable"], json!(true));
    assert_eq!(out["peerAccess"], json!(false));

    // No answer at all: not reachable.
    h.hub.set_status(Err(HubError::Unreachable));
    let out = ops::status(&h.ctx(), json!({})).unwrap();
    assert_eq!(out["reachable"], json!(false));
    assert_eq!(out["peerAccess"], json!(false));
}

/// The fetch and arrival layer's hook sees each applied page: what arrived, what was purged,
/// and whether this was the first sync.
#[test]
fn the_hook_sees_each_applied_page() {
    let h = harness();
    let hook = Arc::new(RecordingHook::default());
    h.lib.set_hook(hook.clone());
    h.hub.push_page(json!({
        "items": [item("a", 7, "me", 1, "2026-12-23T10:00:00.000Z"),
                  item("b", 8, "me", 2, "2026-12-23T11:00:00.000Z")],
        "albums": [],
        "memberships": [],
        "seq": 2,
        "more": false,
    }));
    h.sync();
    let pages = hook.0.lock().unwrap().clone();
    assert_eq!(pages.len(), 1);
    assert_eq!(pages[0].seq, 2);
    assert_eq!(pages[0].fresh.len(), 2);
    assert!(pages[0].purged.is_empty());
    assert!(pages[0].first_sync);
}

/// A fetch lands the original at the profile's path with the sha256 the mirror recorded, the
/// hub's preview with the type sniffed from its bytes, and a HEIC item's readable copy as a jpeg.
#[test]
fn a_fetch_lands_the_original_preview_and_readable() {
    let h = harness();
    let jpeg: Vec<u8> = vec![0xFF, 0xD8, 0xFF, 0xE0, 1, 2, 3, 4];
    let preview_png: Vec<u8> = b"\x89PNG\r\n\x1a\n preview bytes".to_vec();
    let readable_jpg: Vec<u8> = b"the readable copy".to_vec();

    let mut pic = item("pic1", 7, "everyone", 1, "2026-12-23T10:00:00.000Z");
    pic["sha256"] = json!(helm_core::sha256_hex(&jpeg));
    pic["previewSha"] = json!(helm_core::sha256_hex(&preview_png));
    let mut heic = item("heic1", 7, "me", 2, "2026-12-23T11:00:00.000Z");
    heic["name"] = json!("photo.heic");
    heic["mime"] = json!("image/heic");
    heic["sha256"] = json!(helm_core::sha256_hex(&jpeg));
    heic["readableSha"] = json!(helm_core::sha256_hex(&readable_jpg));
    h.hub.push_page(json!({
        "items": [pic, heic],
        "albums": [], "memberships": [], "seq": 2, "more": false,
    }));
    h.sync();
    h.hub.put_file("/library/items/pic1/original", jpeg.clone());
    h.hub
        .put_file("/library/items/pic1/preview", preview_png.clone());
    h.hub
        .put_file("/library/items/heic1/readable", readable_jpg.clone());

    let fetcher = fetch::Fetch::new(h.db.clone(), h.hub.clone(), h.profile.clone());

    // The original lands under the profile's library folder, with the bytes the mirror says.
    let path = fetcher.ensure_original("pic1").unwrap();
    assert_eq!(path.file_name().unwrap(), "pic1.jpg");
    assert!(path.starts_with(h.profile.path("library/files")));
    assert_eq!(
        helm_core::sha256_hex(&std::fs::read(&path).unwrap()),
        helm_core::sha256_hex(&jpeg)
    );
    // The second time it is served from this PC: no second fetch to the hub.
    assert_eq!(fetcher.ensure_original("pic1").unwrap(), path);
    assert_eq!(
        h.hub
            .fetches()
            .iter()
            .filter(|r| *r == "/library/items/pic1/original")
            .count(),
        1
    );

    // The hub's preview lands with the type sniffed from its bytes.
    let (mime, ppath) = fetcher.ensure_preview("pic1").unwrap().unwrap();
    assert_eq!(mime, "image/png");
    assert_eq!(ppath.file_name().unwrap(), "pic1.png");

    // A HEIC item's readable copy lands as a jpeg, and the op answers those bytes.
    let rpath = fetcher.ensure_readable("heic1").unwrap();
    assert!(rpath.starts_with(h.profile.path("library/readable")));
    let shown = ops::image(&h.ctx(), json!({"id": "heic1"})).unwrap();
    assert_eq!(shown["mime"], json!("image/jpeg"));
    use base64::Engine as _;
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(shown["bytes"].as_str().unwrap())
        .unwrap();
    assert_eq!(decoded, readable_jpg);
}

/// A change and a delete each go out to the hub with a notice and an undo token, and the undo
/// puts the change back.
#[test]
fn a_change_and_a_delete_go_out_with_notices_and_undo_restores() {
    let h = harness();
    h.hub.push_page(json!({
        "items": [item("a", 7, "everyone", 1, "2026-12-23T10:00:00.000Z")],
        "albums": [album("inbox", "Inbox", Some("inbox"), "everyone", None, 1)],
        "memberships": [member("a", "inbox", 1)],
        "seq": 1, "more": false,
    }));
    h.sync();
    let ctx = h.ctx();

    // The caption change: the hub is asked, a notice goes out with the undo's token, and the
    // answer shows the item as the change made it.
    let out = ops::update(&ctx, json!({"ids": ["a"], "caption": "the cat"})).unwrap();
    let token = out["undoToken"].as_str().unwrap().to_owned();
    let calls = h.hub.calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].0, "PATCH");
    assert_eq!(calls[0].1, "/library/items/a");
    assert_eq!(calls[0].2["caption"], json!("the cat"));
    assert_eq!(out["items"][0]["caption"], json!("the cat"));
    let notices = h.hub.events_of(&h.events, "library_notice");
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].fields["text"], json!("Changed 1 item."));
    assert_eq!(notices[0].fields["undoToken"], json!(token));

    // The undo puts the old caption and album back, and the undo row is spent.
    ops::undo(&ctx, json!({"token": token})).unwrap();
    let calls = h.hub.calls();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[1].0, "PATCH");
    assert_eq!(calls[1].2["caption"], json!(""));
    assert_eq!(calls[1].2["albums"], json!({"set": ["inbox"]}));
    let err = ops::undo(&ctx, json!({"token": token})).unwrap_err();
    assert_eq!(err.code, "not_found");

    // The delete: the hub is asked, the notice counts, and the undo restores.
    let out = ops::delete(&ctx, json!({"ids": ["a"]})).unwrap();
    assert_eq!(out["deleted"], json!(1));
    let token = out["undoToken"].as_str().unwrap().to_owned();
    let calls = h.hub.calls();
    assert_eq!(calls.last().unwrap().0, "DELETE");
    assert_eq!(calls.last().unwrap().1, "/library/items/a");
    let notices = h.hub.events_of(&h.events, "library_notice");
    assert_eq!(notices.len(), 2);
    assert_eq!(notices[1].fields["text"], json!("Deleted 1 item."));
    ops::undo(&ctx, json!({"token": token})).unwrap();
    let calls = h.hub.calls();
    assert_eq!(calls.last().unwrap().0, "POST");
    assert_eq!(calls.last().unwrap().1, "/library/items/a/restore");
}

/// A change or a delete over several items that stops part-way still leaves an Undo for the items
/// that went, and an album deleted by name goes to the hub under its id.
#[test]
fn a_change_that_stops_part_way_keeps_an_undo_and_an_album_goes_by_its_id() {
    let h = harness();
    h.hub.push_page(json!({
        "items": [
            item("a", 7, "everyone", 1, "2026-12-23T10:00:00.000Z"),
            item("b", 7, "everyone", 1, "2026-12-23T10:00:00.000Z"),
        ],
        "albums": [album("al1", "Trips", None, "everyone", Some(7), 1)],
        "memberships": [member("a", "al1", 1)],
        "seq": 1, "more": false,
    }));
    h.sync();
    let ctx = h.ctx();

    *h.hub.refuse.lock().unwrap() = Some("/library/items/b".to_owned());
    let err = ops::update(&ctx, json!({"ids": ["a", "b"], "caption": "x"})).unwrap_err();
    assert_eq!(err.code, "unavailable");
    let notices = h.hub.events_of(&h.events, "library_notice");
    assert_eq!(notices.len(), 1);
    assert_eq!(
        notices[0].fields["text"],
        json!("Changed 1 item of 2 before it stopped.")
    );
    let token = notices[0].fields["undoToken"].as_str().unwrap().to_owned();
    ops::undo(&ctx, json!({"token": token})).unwrap();
    let calls = h.hub.calls();
    assert_eq!(calls.last().unwrap().1, "/library/items/a");
    assert_eq!(calls.last().unwrap().2["caption"], json!(""));

    let err = ops::delete(&ctx, json!({"ids": ["a", "b"]})).unwrap_err();
    assert_eq!(err.code, "unavailable");
    let notices = h.hub.events_of(&h.events, "library_notice");
    assert_eq!(notices.len(), 2);
    assert_eq!(
        notices[1].fields["text"],
        json!("Deleted 1 item of 2 before it stopped.")
    );
    // Nothing went when the first item is the one refused: no notice, no Undo.
    *h.hub.refuse.lock().unwrap() = Some("/library/items/a".to_owned());
    ops::delete(&ctx, json!({"ids": ["a", "b"]})).unwrap_err();
    assert_eq!(h.hub.events_of(&h.events, "library_notice").len(), 2);

    // An album named rather than numbered is deleted under its id.
    ops::album_update(&ctx, json!({"albumId": "trips", "delete": true})).unwrap();
    let calls = h.hub.calls();
    assert_eq!(calls.last().unwrap().0, "DELETE");
    assert_eq!(calls.last().unwrap().1, "/library/albums/al1");
}

/// Opening an item that is a program is refused: the bytes land, and the handler says no.
#[test]
fn open_refuses_a_program() {
    let h = harness();
    let exe: Vec<u8> = b"MZ\x90\x00\x03\x00\x00\x00\x04\x00\x00\x00".to_vec();
    let mut prog = item("prog1", 7, "me", 1, "2026-12-23T10:00:00.000Z");
    prog["name"] = json!("tool.exe");
    prog["mime"] = json!("application/vnd.microsoft.portable-executable");
    prog["sha256"] = json!(helm_core::sha256_hex(&exe));
    h.hub.push_page(json!({
        "items": [prog],
        "albums": [], "memberships": [], "seq": 1, "more": false,
    }));
    h.sync();
    h.hub.put_file("/library/items/prog1/original", exe);

    let err = ops::open(&h.ctx(), json!({"id": "prog1"})).unwrap_err();
    assert_eq!(err.code, "refused");
}

/// An arrival notifies once, for this computer's own items only; the first sync is history and
/// notifies for nothing; a purge takes the item's local files with it.
#[test]
fn an_arrival_notifies_once_and_a_purge_takes_the_files() {
    let h = harness();
    // Prefetch off: the test asserts on events and files, not on bytes landing on a thread.
    h.set_pref("libraryPrefetch", json!(false));
    h.set_pref("libraryOnArrival", json!("notify"));
    let fetcher = fetch::Fetch::new(h.db.clone(), h.hub.clone(), h.profile.clone());
    let arrival = arrival::Arrival::new(
        h.db.clone(),
        h.hub.clone(),
        h.events.clone(),
        Some(fetcher.clone()),
        None,
    );
    h.lib.set_hook(arrival);

    let n1_bytes: Vec<u8> = b"the new arrival".to_vec();
    let mut n1 = item("n1", 7, "me", 3, "2026-12-23T12:00:00.000Z");
    n1["sha256"] = json!(helm_core::sha256_hex(&n1_bytes));

    // The first sync is history: the mirror fills, but nothing is announced or fetched.
    h.hub.push_page(json!({
        "items": [item("old1", 7, "me", 1, "2026-12-23T10:00:00.000Z"),
                  item("old2", 8, "everyone", 2, "2026-12-23T11:00:00.000Z")],
        "albums": [], "memberships": [], "seq": 2, "more": false,
    }));
    h.sync();
    assert!(h.hub.events_of(&h.events, "library_arrived").is_empty());

    // A new page: only this computer's own item is an arrival, and the notice fires once.
    h.hub.push_page(json!({
        "items": [n1, item("n2", 8, "everyone", 4, "2026-12-23T13:00:00.000Z")],
        "albums": [album("inbox", "Inbox", Some("inbox"), "everyone", None, 3)],
        "memberships": [member("n1", "inbox", 3)],
        "seq": 4, "more": false,
    }));
    h.sync();
    let arrived = h.hub.events_of(&h.events, "library_arrived");
    assert_eq!(arrived.len(), 1);
    assert_eq!(arrived[0].fields["count"], json!(1));
    assert_eq!(arrived[0].fields["ids"], json!(["n1"]));
    assert_eq!(arrived[0].fields["album"], json!("Inbox"));

    // A purge takes the local files with it.
    h.hub.put_file("/library/items/n1/original", n1_bytes);
    let path = fetcher.ensure_original("n1").unwrap();
    assert!(path.exists());
    h.hub.push_page(json!({
        "items": [{"id": "n1", "deleted": true, "purged": true, "seq": 5}],
        "albums": [], "memberships": [], "seq": 5, "more": false,
    }));
    h.sync();
    assert!(!path.exists());
    assert!(store::one(&h.db, "n1", Some(7)).unwrap().is_none());
}
