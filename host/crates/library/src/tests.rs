//! The mirror's flow on a fake hub: the first half of the Library's end-to-end check.
//!
//! The hub here answers from prepared changes pages and a prepared status, and records what it
//! was asked. The flow: sync two pages, list with the default view, a personal item of another
//! person is hidden until that person is named, a deleted row disappears, the unseen count counts
//! only what arrives after the first sync, a cursor carries to the next page, and the status
//! reports the hub — including `peerAccess: false` when the hub refuses this computer's token.

use crate::{ops, store, sync};
use helm_core::db::{Database, MigrationRegistry};
use helm_ipc::{OpCtx, RecordingSink, Services};
use helm_relay::hub_http::{HubError, LibraryHub};
use serde_json::{json, Value};
use std::path::Path;
use std::sync::{Arc, Mutex};

/// A hub that answers from prepared pages, and records what it was asked.
struct FakeHub {
    pages: Mutex<Vec<Value>>,
    status: Mutex<Result<Value, HubError>>,
    queries: Mutex<Vec<String>>,
}

impl FakeHub {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            pages: Mutex::new(Vec::new()),
            status: Mutex::new(Ok(json!({"ok": true, "version": 1}))),
            queries: Mutex::new(Vec::new()),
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
                Ok(pages.remove(0))
            }
            "/library/status" => self.status.lock().unwrap().clone(),
            _ => Err(HubError::Unreachable),
        }
    }
    fn get_to_file(&self, _path: &str, _dest: &Path, _resume: bool) -> Result<(), HubError> {
        Err(HubError::Unreachable)
    }
    fn send_json(&self, _method: &str, _path: &str, _body: Value) -> Result<Value, HubError> {
        Err(HubError::Unreachable)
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

/// The mirror on a temp database, with a fake hub (its person is 7) and a profile of Ben's
/// linked to person 8.
struct Harness {
    db: Arc<Database>,
    hub: Arc<FakeHub>,
    events: Arc<RecordingSink>,
    lib: Arc<sync::Library>,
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
    Harness {
        db,
        hub,
        events,
        lib,
        _tmp: tmp,
    }
}

impl Harness {
    fn ctx(&self) -> OpCtx {
        let mut services = Services::new();
        services.insert(self.db.clone());
        services.insert(self.lib.clone());
        OpCtx {
            services: Arc::new(services),
            events: self.events.clone(),
        }
    }

    fn sync(&self) {
        self.lib.mark_dirty();
        self.lib.sync().unwrap();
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
    assert_eq!(items[0]["preview"], json!(false));
    assert_eq!(items[0]["local"], json!(false));

    // The album rail: the inbox is shared, so everyone sees it.
    let albums = store::albums(&h.db, &store::View::Default(Some(7))).unwrap();
    assert_eq!(albums.len(), 1);
    assert_eq!(albums[0]["id"], "inbox");
    assert_eq!(albums[0]["count"], json!(3));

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
        "items": [item("a", 7, "me", 1, "2026-12-23T10:00:00.000Z"),
                  item("b", 7, "me", 2, "2026-12-23T11:00:00.000Z")],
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
