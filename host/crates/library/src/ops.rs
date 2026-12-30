//! The Library's window ops: the mirror's reads (`library_status`, `library_list`,
//! `library_albums`, `library_item`, `library_seen`), the pictures (`library_preview`,
//! `library_image`), showing and opening the original (`library_reveal`, `library_open`), the
//! changes with their Undo (`library_update`, `library_delete`, `library_undo`,
//! `library_album_create`, `library_album_update`), adding files (`library_add`) and sending items
//! to a chat (`library_send_to_chat`).
//!
//! The reads answer from the mirror, never the hub: the list a window shows is the mirror's, and
//! the hub is only asked about its own status (and remembered knobs). The default view is decided
//! here, machine-side: a list naming no one shows Shared items plus this person's own personal
//! ones; naming a person (`me`, `any` or a name) shows that person's.
//!
//! The changes go to the hub and come back with an Undo: every one stores an undo row (kept for a
//! week) and emits `library_notice {text, undoToken}`, so the window can offer Undo whether the
//! change came from a window or from a chat's tool. The mirror catches up when the hub announces
//! the change; until then the ops answer with the items as they are now, computed here.

use crate::{fetch, store, sync};
use helm_ipc::{ApiError, AppEvent, OpClass, OpCtx};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub fn register_ops(reg: &mut helm_ipc::OpRegistry) {
    reg.blocking("library_status", OpClass::Blocking, status)
        .blocking("library_list", OpClass::Blocking, list)
        .blocking("library_albums", OpClass::Blocking, albums)
        .blocking("library_item", OpClass::Blocking, item)
        .blocking("library_seen", OpClass::Maintenance, seen)
        .blocking("library_preview", OpClass::Blocking, preview)
        .blocking("library_image", OpClass::Blocking, image)
        .blocking("library_reveal", OpClass::Maintenance, reveal)
        .blocking("library_open", OpClass::Maintenance, open)
        .blocking("library_update", OpClass::Maintenance, update)
        .blocking("library_delete", OpClass::Maintenance, delete)
        .blocking("library_undo", OpClass::Maintenance, undo)
        .blocking("library_album_create", OpClass::Maintenance, album_create)
        .blocking("library_album_update", OpClass::Maintenance, album_update)
        .blocking("library_add", OpClass::Maintenance, add)
        .blocking("library_send_to_chat", OpClass::Maintenance, send_to_chat);
}

/// The Library service, or a plain refusal for a Helm without one.
fn library(ctx: &OpCtx) -> Result<std::sync::Arc<sync::Library>, ApiError> {
    ctx.services
        .get::<sync::Library>()
        .ok_or_else(|| ApiError::new("refused", "The Library is not available on this Helm."))
}

/// `library_status {}`: whether the household library can be reached, and the hub's own numbers.
pub(crate) fn status(ctx: &OpCtx, _args: Value) -> Result<Value, ApiError> {
    let db = ctx.services.need::<helm_core::db::Database>()?;
    let seq = store::seq(&db);
    let unseen = store::unseen(&db);
    let Some(lib) = ctx.services.get::<sync::Library>() else {
        return Ok(json!({
            "configured": false, "reachable": false, "peerAccess": false,
            "seq": seq, "unseen": unseen,
        }));
    };
    let mut out = json!({
        "configured": lib.configured(),
        "reachable": false,
        "peerAccess": false,
        "seq": seq,
        "unseen": unseen,
    });
    match lib.status() {
        Ok(v) => {
            out["configured"] = json!(true);
            out["reachable"] = json!(true);
            out["peerAccess"] = json!(true);
            for key in ["inboxDays", "maxItemBytes", "quotaBytes", "usedBytes"] {
                if let Some(x) = v.get(key) {
                    out[key] = x.clone();
                }
            }
            // The expiry marks need the hub's inbox-days knob; remember it for the mirror.
            if let Some(days) = v.get("inboxDays").and_then(Value::as_i64) {
                store::set_inbox_days(&db, days);
            }
        }
        Err(e) => {
            // The hub answered (a refusal): it is reachable, but this computer's token does not
            // reach the household's library.
            out["reachable"] = json!(e.status().is_some());
        }
    }
    Ok(out)
}

/// `library_list {album?, query?, person?, kind?, source?, since?, limit?, cursor?}`: one page of items,
/// newest first.
pub(crate) fn list(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    let db = ctx.services.need::<helm_core::db::Database>()?;
    let lib = library(ctx)?;
    let view = view_for(ctx, &lib, &args)?;
    let limit = args
        .get("limit")
        .and_then(Value::as_i64)
        .unwrap_or(50)
        .clamp(1, 100);
    let offset = args
        .get("cursor")
        .and_then(Value::as_str)
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(0)
        .max(0);
    let q = store::ListQuery {
        album: args.get("album").and_then(Value::as_str),
        query: args.get("query").and_then(Value::as_str),
        kind: args.get("kind").and_then(Value::as_str),
        source: args.get("source").and_then(Value::as_str),
        since: args.get("since").and_then(Value::as_str),
        limit,
        offset,
    };
    let page = store::list(&db, &view, &q).map_err(internal)?;
    Ok(json!({ "items": page.items, "cursor": page.cursor }))
}

/// `library_albums {person?}`: the albums a view shows, each with its live item count and its newest
/// pictures, and the same two for everything (`all`) and for what chats filed (`chats`).
pub(crate) fn albums(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    let db = ctx.services.need::<helm_core::db::Database>()?;
    let lib = library(ctx)?;
    let view = view_for(ctx, &lib, &args)?;
    let albums = store::albums(&db, &view).map_err(internal)?;
    let all = store::summary(&db, &view, None).map_err(internal)?;
    let chats = store::summary(&db, &view, Some("chat")).map_err(internal)?;
    Ok(json!({ "albums": albums, "all": all, "chats": chats }))
}

/// `library_item {id}`: one item as the mirror holds it.
pub(crate) fn item(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    let db = ctx.services.need::<helm_core::db::Database>()?;
    let lib = library(ctx)?;
    let id = args
        .get("id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ApiError::bad_args("Expected id."))?;
    let me = own_person(ctx, &lib);
    match store::one(&db, id, me).map_err(internal)? {
        Some(item) => Ok(json!({ "item": item })),
        None => Err(ApiError::new(
            "not_found",
            "That item is no longer in the Library.",
        )),
    }
}

/// `library_seen {}`: the Library was opened; the unseen count goes back to nothing.
pub(crate) fn seen(ctx: &OpCtx, _args: Value) -> Result<Value, ApiError> {
    if let Some(lib) = ctx.services.get::<sync::Library>() {
        lib.seen();
    } else if let Some(db) = ctx.services.get::<helm_core::db::Database>() {
        store::mark_seen(&db);
    }
    Ok(json!({}))
}

fn internal(e: rusqlite::Error) -> ApiError {
    ApiError::internal(e.to_string())
}

/// The view a `person` argument asks for: none shows Shared plus this person's own, `me` shows
/// this person's, `any` shows everyone's, and a name shows that person's. A name nobody is
/// linked to shows nothing (an empty list), not everything.
fn view_for(ctx: &OpCtx, lib: &sync::Library, args: &Value) -> Result<store::View, ApiError> {
    let me = own_person(ctx, lib);
    match args
        .get("person")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        None => Ok(store::View::Default(me)),
        Some("me") => Ok(store::View::Person(me.unwrap_or(i64::MIN))),
        Some("any") => Ok(store::View::All),
        Some(name) => Ok(store::View::Person(
            person_by_name(ctx, name).unwrap_or(i64::MIN),
        )),
    }
}

/// This PC's person on the hub: the saved link first, the home profile's person after it.
fn own_person(ctx: &OpCtx, lib: &sync::Library) -> Option<i64> {
    if let Ok(p) = lib.person().parse::<i64>() {
        if p > 0 {
            return Some(p);
        }
    }
    let db = ctx.services.get::<helm_core::db::Database>()?;
    db.snapshot(|tx| helm_profiles::store::home(tx))
        .ok()
        .flatten()
        .and_then(|p| p.hub_person_id)
        .and_then(|s| s.parse().ok())
}

/// The hub person a named profile belongs to, by name (case aside), if it is linked to one.
fn person_by_name(ctx: &OpCtx, name: &str) -> Option<i64> {
    let db = ctx.services.get::<helm_core::db::Database>()?;
    db.snapshot(|tx| -> rusqlite::Result<Option<i64>> {
        let profiles = helm_profiles::store::list(tx)?;
        Ok(profiles
            .into_iter()
            .find(|p| p.name.eq_ignore_ascii_case(name))
            .and_then(|p| p.hub_person_id)
            .and_then(|s| s.parse().ok()))
    })
    .ok()
    .flatten()
}

// ---------------------------------------------------------------- the pictures

/// The most a picture may be to be shown at full size: the hub's own item limit is far below
/// this, so the check is only a belt to the hub's braces.
const IMAGE_MAX: u64 = 25 * 1024 * 1024;
/// How long an undo stays available.
const UNDO_WINDOW_MS: i64 = 7 * 24 * 60 * 60 * 1000;
/// At most this many items in one change.
const MAX_IDS: usize = 500;

/// The fetch layer for one call: the mirror, the hub and the profile's folders.
fn fetch_for(ctx: &OpCtx) -> Result<Arc<fetch::Fetch>, ApiError> {
    let db = ctx.services.need::<helm_core::db::Database>()?;
    let lib = library(ctx)?;
    let profile = ctx.services.need::<helm_core::profile::Profile>()?;
    Ok(fetch::Fetch::new(db, lib.hub(), profile))
}

fn fetch_err(e: fetch::FetchError) -> ApiError {
    ApiError::new("unavailable", e.message())
}

fn hub_err(e: helm_relay::hub_http::HubError) -> ApiError {
    ApiError::new("unavailable", e.message())
}

/// A fetched path as the outside world reads it. The profile folder is canonical, and on Windows
/// that carries the verbatim (`\\?\`) prefix the handler's gate refuses; the file underneath is
/// the same file either way (the same reason `Profile::display_dir` drops the prefix).
fn gate_path(path: &Path) -> PathBuf {
    let s = path.to_string_lossy();
    match s.strip_prefix(r"\\?\") {
        Some(rest) if rest.as_bytes().get(1) == Some(&b':') => PathBuf::from(rest),
        _ => path.to_path_buf(),
    }
}

fn item_id(args: &Value) -> Result<String, ApiError> {
    args.get("id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| ApiError::bad_args("Expected id."))
}

fn id_list(args: &Value, key: &str) -> Result<Vec<String>, ApiError> {
    let Some(arr) = args.get(key).and_then(Value::as_array) else {
        return Err(ApiError::bad_args(format!("Expected {key}.")));
    };
    let mut out = Vec::new();
    for v in arr {
        let s = v
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| ApiError::bad_args("Expected a list of ids."))?;
        out.push(s.to_owned());
    }
    if out.is_empty() {
        return Err(ApiError::bad_args(format!("Expected at least one {key}.")));
    }
    if out.len() > MAX_IDS {
        return Err(ApiError::bad_args(format!(
            "At most {MAX_IDS} items at a time."
        )));
    }
    Ok(out)
}

/// A picture's bytes, base64, in the shape the message-image op answers.
fn bytes_reply(mime: &str, path: &Path) -> Result<Value, ApiError> {
    use base64::Engine as _;
    let bytes = std::fs::read(path).map_err(|e| ApiError::internal(e.to_string()))?;
    Ok(json!({
        "mime": mime,
        "bytes": base64::engine::general_purpose::STANDARD.encode(bytes),
    }))
}

/// `library_preview {id}`: the picture a tile draws — the hub's own preview, or a thumbnail of
/// the original this computer makes when the hub has none.
pub(crate) fn preview(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    let id = item_id(&args)?;
    let fetcher = fetch_for(ctx)?;
    match fetcher.ensure_preview(&id).map_err(fetch_err)? {
        Some((mime, path)) => bytes_reply(&mime, &path),
        None => Err(ApiError::new(
            "not_found",
            "That item has no preview to show.",
        )),
    }
}

/// `library_image {id}`: the picture to show full size — the original when it is a picture a
/// machine can draw, the readable copy otherwise (a phone picture in a format Read and the
/// window cannot draw).
pub(crate) fn image(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    let id = item_id(&args)?;
    let db = ctx.services.need::<helm_core::db::Database>()?;
    let meta = fetch::meta_of(&db, &id)
        .ok_or_else(|| ApiError::new("not_found", "That item is no longer in the Library."))?;
    let fetcher = fetch_for(ctx)?;
    if fetch::drawable(&meta.mime) {
        if let Ok(path) = fetcher.ensure_original(&id) {
            let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
            if size > 0 && size <= IMAGE_MAX {
                return bytes_reply(&meta.mime, &path);
            }
        }
    }
    if meta.readable_sha.is_some() {
        let path = fetcher.ensure_readable(&id).map_err(fetch_err)?;
        return bytes_reply("image/jpeg", &path);
    }
    Err(ApiError::new(
        "not_found",
        "That item cannot be shown here.",
    ))
}

/// `library_reveal {id}`: fetches the original if needed, then shows it selected in File
/// Explorer. Showing a file is not running it, so only the fetch runs first.
pub(crate) fn reveal(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    let id = item_id(&args)?;
    let fetcher = fetch_for(ctx)?;
    let path = fetcher.ensure_original(&id).map_err(fetch_err)?;
    helm_panel::handler::reveal(&gate_path(&path))
        .map_err(|e| ApiError::internal(e.to_string()))?;
    Ok(json!({}))
}

/// `library_open {id}`: fetches the original if needed, then opens it in its default app. The
/// handler's checks run in full — the executable header, the launch types, the handler's own
/// location — so a program is refused, never run.
pub(crate) fn open(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    let id = item_id(&args)?;
    let fetcher = fetch_for(ctx)?;
    let path = fetcher.ensure_original(&id).map_err(fetch_err)?;
    // The path is the profile's own library folder, and the id's shape (no separator, no dot,
    // no slash) confines it there before the disk is touched, so the private-roots check has
    // nothing left to add; every other check runs. The gate reads the path without Windows'
    // verbatim prefix, which it refuses (see `gate_path`).
    let decision = helm_panel::handler::check(
        &gate_path(&path).to_string_lossy(),
        &helm_panel::private::PrivateRoots::default(),
        &helm_panel::handler::trusted_roots(),
        &helm_panel::handler::os_lookup,
    )
    .map_err(|r| ApiError::new("refused", r.reason()))?;
    helm_panel::handler::open(&decision).map_err(|e| ApiError::internal(e.to_string()))?;
    Ok(json!({}))
}

// ---------------------------------------------------------------- the changes

/// How many of `n` items, in words: "1 item", "2 items".
fn plural(n: usize, word: &str) -> String {
    if n == 1 {
        format!("1 {word}")
    } else {
        format!("{n} {word}s")
    }
}

/// The items' state before a change, for the undo row: each as the mirror holds it.
fn old_states(db: &helm_core::db::Database, ids: &[String]) -> Vec<Value> {
    db.snapshot(|tx| -> rusqlite::Result<Vec<Value>> {
        let mut out = Vec::new();
        for id in ids {
            let (caption, scope): (String, String) = tx
                .query_row(
                    "SELECT caption, scope FROM library_items WHERE id = ?1",
                    [id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .unwrap_or_default();
            let mut stmt = tx.prepare(
                "SELECT album_id FROM library_item_albums WHERE item_id = ?1 AND deleted = 0",
            )?;
            let albums = stmt
                .query_map(rusqlite::params![id], |r| r.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            out.push(json!({
                "id": id, "caption": caption, "scope": scope, "albums": albums,
            }));
        }
        Ok(out)
    })
    .unwrap_or_default()
}

/// A live album by id or name (name case aside): id, name, built-in marker and sharing.
type AlbumRow = (String, String, Option<String>, String);

fn album_for(db: &helm_core::db::Database, name_or_id: &str) -> Option<AlbumRow> {
    db.snapshot(|tx| -> rusqlite::Result<Option<AlbumRow>> {
        Ok(tx
            .query_row(
                "SELECT id, name, builtin, scope FROM library_albums \
                 WHERE deleted_at IS NULL AND (id = ?1 OR name COLLATE NOCASE = ?1)",
                [name_or_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .ok())
    })
    .ok()
    .flatten()
}

/// The hub's album row as the window's album shape, with the mirror's live count and the
/// owner's name beside it.
fn album_reply(db: &helm_core::db::Database, row: &Value, me: Option<i64>) -> Value {
    let id = row.get("id").and_then(Value::as_str).unwrap_or_default();
    let owner = row.get("owner").and_then(Value::as_i64);
    let owner_name = owner
        .map(|o| {
            db.snapshot(|tx| -> rusqlite::Result<String> {
                Ok(helm_profiles::store::profile_for_person(tx, &o.to_string())
                    .ok()
                    .flatten()
                    .map(|p| p.name)
                    .unwrap_or_default())
            })
            .unwrap_or_default()
        })
        .unwrap_or_default();
    let count: i64 = db
        .snapshot(|tx| -> rusqlite::Result<i64> {
            Ok(tx
                .query_row(
                    "SELECT COUNT(*) FROM library_item_albums m \
                     JOIN library_items i ON i.id = m.item_id \
                     WHERE m.album_id = ?1 AND m.deleted = 0 AND i.deleted_at IS NULL",
                    [id],
                    |r| r.get(0),
                )
                .unwrap_or(0))
        })
        .unwrap_or(0);
    json!({
        "id": id,
        "name": row.get("name").cloned().unwrap_or(json!("")),
        "builtin": row.get("builtin").cloned().unwrap_or(json!(null)),
        "scope": row.get("scope").cloned().unwrap_or(json!("everyone")),
        "owner": {"personId": owner.map(|o| o.to_string()).unwrap_or_default(), "name": owner_name},
        "mine": owner.is_some_and(|o| me == Some(o)),
        "count": count,
    })
}

/// The items as the window should show them after a change: the mirror's row with the change
/// applied in memory. The sync confirms it a moment later; until then this is the truth.
#[allow(clippy::too_many_arguments)]
fn items_after(
    db: &helm_core::db::Database,
    me: Option<i64>,
    ids: &[String],
    caption: Option<&str>,
    scope: Option<&str>,
    move_to: &Option<(String, String, Option<String>, String)>,
    copy_to: &Option<(String, String, Option<String>, String)>,
    remove_from: &Option<(String, String, Option<String>, String)>,
) -> Vec<Value> {
    let mut out = Vec::new();
    for id in ids {
        let Some(mut item) = store::one(db, id, me).ok().flatten() else {
            continue;
        };
        if let Some(c) = caption {
            item["caption"] = json!(c);
        }
        if let Some(s) = scope {
            item["scope"] = json!(s);
        }
        if let Some((aid, aname, abuiltin, _)) = move_to {
            item["albums"] = json!([{ "id": aid, "name": aname, "builtin": abuiltin }]);
        }
        if let Some((aid, aname, abuiltin, _)) = copy_to {
            let has = item["albums"]
                .as_array()
                .map(|a| a.iter().any(|x| x["id"] == **aid))
                .unwrap_or(false);
            if !has {
                if let Some(arr) = item["albums"].as_array_mut() {
                    arr.push(json!({ "id": aid, "name": aname, "builtin": abuiltin }));
                }
            }
        }
        if let Some((aid, _, _, _)) = remove_from {
            if let Some(arr) = item["albums"].as_array_mut() {
                arr.retain(|a| a["id"] != *aid);
            }
        }
        out.push(item);
    }
    out
}

/// Stores an undo row (sweeping the week-old ones first) and answers its token.
fn store_undo(
    db: &helm_core::db::Database,
    kind: &str,
    payload: Value,
) -> Result<String, ApiError> {
    let token = uuid::Uuid::new_v4().to_string();
    let now = helm_core::now_ms();
    db.write(|tx| -> rusqlite::Result<()> {
        tx.execute(
            "DELETE FROM library_undo WHERE created_at < ?1",
            [now - UNDO_WINDOW_MS],
        )?;
        tx.execute(
            "INSERT INTO library_undo (token, kind, payload, created_at) VALUES (?1, ?2, ?3, ?4)",
            rusqlite::params![token, kind, payload.to_string(), now],
        )?;
        Ok(())
    })
    .map_err(internal)?;
    Ok(token)
}

/// One undo row, or `None`.
fn undo_row(db: &helm_core::db::Database, token: &str) -> Option<(String, Value, i64)> {
    db.snapshot(|tx| -> rusqlite::Result<Option<(String, String, i64)>> {
        Ok(tx
            .query_row(
                "SELECT kind, payload, created_at FROM library_undo WHERE token = ?1",
                [token],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .ok())
    })
    .ok()
    .flatten()
    .map(|(kind, payload, created)| {
        (
            kind,
            serde_json::from_str(&payload).unwrap_or(json!({})),
            created,
        )
    })
}

/// Tells the window a change went through, with the Undo's token.
fn notify(ctx: &OpCtx, text: &str, token: &str) {
    ctx.events.emit(
        AppEvent::new("library_notice")
            .with("text", text)
            .with("undoToken", token),
    );
}

/// `library_update {ids, caption?, scope?, moveTo?, copyTo?, removeFrom?}`: changes items on
/// the hub, remembers how to undo it, and answers the items as they are now. `moveTo` replaces
/// all of an item's albums with the target; `copyTo` adds; `removeFrom` takes one out.
pub(crate) fn update(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    let db = ctx.services.need::<helm_core::db::Database>()?;
    let lib = library(ctx)?;
    let hub = lib.hub();
    let me = own_person(ctx, &lib);
    let ids = id_list(&args, "ids")?;
    let caption = args
        .get("caption")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let scope = args.get("scope").and_then(Value::as_str);
    if let Some(s) = scope {
        if s != "everyone" && s != "me" {
            return Err(ApiError::bad_args("scope must be everyone or me."));
        }
    }
    let album_of = |key: &str| -> Result<Option<AlbumRow>, ApiError> {
        match args
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            None => Ok(None),
            Some(name) => Ok(Some(album_for(&db, name).ok_or_else(|| {
                ApiError::new("not_found", "That album is no longer in the Library.")
            })?)),
        }
    };
    let move_to = album_of("moveTo")?;
    let copy_to = album_of("copyTo")?;
    let remove_from = album_of("removeFrom")?;
    if caption.is_none()
        && scope.is_none()
        && move_to.is_none()
        && copy_to.is_none()
        && remove_from.is_none()
    {
        return Err(ApiError::bad_args("Expected something to change."));
    }
    // The state before the change, for the undo row.
    let before = old_states(&db, &ids);
    // The hub's patch: one call per item, with the album changes it carries.
    let set = move_to.as_ref().map(|(tid, _, _, _)| tid);
    let add = copy_to.as_ref().map(|(tid, _, _, _)| tid);
    let remove = remove_from.as_ref().map(|(tid, _, _, _)| tid);
    for (done, id) in ids.iter().enumerate() {
        let mut body = json!({});
        if let Some(c) = caption {
            body["caption"] = json!(c);
        }
        if let Some(s) = scope {
            body["scope"] = json!(s);
        }
        if let Some(tid) = set {
            body["albums"]["set"] = json!([tid.as_str()]);
        }
        if let Some(tid) = add {
            body["albums"]["add"] = json!([tid.as_str()]);
        }
        if let Some(tid) = remove {
            body["albums"]["remove"] = json!([tid.as_str()]);
        }
        if let Err(e) = hub.send_json("PATCH", &format!("/library/items/{id}"), body) {
            // The items before this one are already changed: keep an Undo for them.
            if done > 0 {
                let changed: Vec<Value> = before.iter().take(done).cloned().collect();
                if let Ok(token) = store_undo(&db, "update", json!({ "changes": changed })) {
                    let text = format!(
                        "Changed {} of {} before it stopped.",
                        plural(done, "item"),
                        ids.len()
                    );
                    notify(ctx, &text, &token);
                }
                lib.wake();
            }
            return Err(hub_err(e));
        }
    }
    let token = store_undo(&db, "update", json!({ "changes": before }))?;
    let n = ids.len();
    let text = match (&move_to, &copy_to, &remove_from) {
        (Some((_, name, _, _)), _, _) => format!("Moved {} to {}.", plural(n, "item"), name),
        (None, Some((_, name, _, _)), _) => format!("Copied {} to {}.", plural(n, "item"), name),
        (None, None, Some((_, name, _, _))) => {
            format!("Removed {} from {}.", plural(n, "item"), name)
        }
        _ => format!("Changed {}.", plural(n, "item")),
    };
    notify(ctx, &text, &token);
    lib.wake();
    let items = items_after(
        &db,
        me,
        &ids,
        caption,
        scope,
        &move_to,
        &copy_to,
        &remove_from,
    );
    Ok(json!({ "items": items, "undoToken": token }))
}

/// `library_delete {ids}`: removes items from the Library (the hub keeps them for its own undo
/// window), answers how many went, and remembers how to bring them back.
pub(crate) fn delete(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    let db = ctx.services.need::<helm_core::db::Database>()?;
    let lib = library(ctx)?;
    let hub = lib.hub();
    let ids = id_list(&args, "ids")?;
    for (done, id) in ids.iter().enumerate() {
        if let Err(e) = hub.send_json("DELETE", &format!("/library/items/{id}"), json!({})) {
            // The items before this one are already gone: keep an Undo for them.
            if done > 0 {
                let gone: Vec<&String> = ids.iter().take(done).collect();
                if let Ok(token) = store_undo(&db, "delete", json!({ "ids": gone })) {
                    let text = format!(
                        "Deleted {} of {} before it stopped.",
                        plural(done, "item"),
                        ids.len()
                    );
                    notify(ctx, &text, &token);
                }
                lib.wake();
            }
            return Err(hub_err(e));
        }
    }
    let token = store_undo(&db, "delete", json!({ "ids": ids }))?;
    let n = ids.len();
    notify(ctx, &format!("Deleted {}.", plural(n, "item")), &token);
    lib.wake();
    Ok(json!({ "deleted": n, "undoToken": token }))
}

/// `library_undo {token}`: puts one change back the way it was.
pub(crate) fn undo(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    let db = ctx.services.need::<helm_core::db::Database>()?;
    let lib = library(ctx)?;
    let hub = lib.hub();
    let token = args
        .get("token")
        .and_then(Value::as_str)
        .ok_or_else(|| ApiError::bad_args("Expected token."))?;
    let stale = || ApiError::new("not_found", "That change can no longer be undone.");
    let Some((kind, payload, created)) = undo_row(&db, token) else {
        return Err(stale());
    };
    if helm_core::now_ms() - created > UNDO_WINDOW_MS {
        let _ = db.write(|tx| tx.execute("DELETE FROM library_undo WHERE token = ?1", [token]));
        return Err(stale());
    }
    match kind.as_str() {
        "update" => {
            if let Some(changes) = payload.get("changes").and_then(Value::as_array) {
                for change in changes {
                    let Some(id) = change.get("id").and_then(Value::as_str) else {
                        continue;
                    };
                    let body = json!({
                        "caption": change.get("caption").cloned().unwrap_or(json!("")),
                        "scope": change.get("scope").cloned().unwrap_or(json!("everyone")),
                        "albums": {"set": change.get("albums").cloned().unwrap_or(json!([]))},
                    });
                    hub.send_json("PATCH", &format!("/library/items/{id}"), body)
                        .map_err(hub_err)?;
                }
            }
        }
        "delete" => {
            if let Some(ids) = payload.get("ids").and_then(Value::as_array) {
                for v in ids {
                    let Some(id) = v.as_str() else { continue };
                    hub.send_json("POST", &format!("/library/items/{id}/restore"), json!({}))
                        .map_err(hub_err)?;
                }
            }
        }
        "album_create" => {
            if let Some(id) = payload.get("albumId").and_then(Value::as_str) {
                hub.send_json("DELETE", &format!("/library/albums/{id}"), json!({}))
                    .map_err(hub_err)?;
            }
        }
        "album_update" => {
            let Some(id) = payload.get("albumId").and_then(Value::as_str) else {
                return Err(ApiError::internal("The undo row is incomplete."));
            };
            let mut body = json!({});
            if let Some(name) = payload.get("name").and_then(Value::as_str) {
                body["name"] = json!(name);
            }
            if let Some(scope) = payload.get("scope").and_then(Value::as_str) {
                body["scope"] = json!(scope);
            }
            hub.send_json("PATCH", &format!("/library/albums/{id}"), body)
                .map_err(hub_err)?;
        }
        "album_delete" => {
            let Some(name) = payload.get("name").and_then(Value::as_str) else {
                return Err(ApiError::internal("The undo row is incomplete."));
            };
            let scope = payload
                .get("scope")
                .and_then(Value::as_str)
                .unwrap_or("everyone");
            let reply = hub
                .send_json(
                    "POST",
                    "/library/albums",
                    json!({ "name": name, "scope": scope }),
                )
                .map_err(hub_err)?;
            // The album comes back with a new id; its items go back into it.
            let Some(new_id) = reply
                .get("album")
                .and_then(|a| a.get("id"))
                .and_then(Value::as_str)
                .map(str::to_owned)
            else {
                return Err(ApiError::internal("The hub made no album to undo into."));
            };
            if let Some(ids) = payload.get("itemIds").and_then(Value::as_array) {
                for v in ids {
                    let Some(id) = v.as_str() else { continue };
                    hub.send_json(
                        "PATCH",
                        &format!("/library/items/{id}"),
                        json!({ "albums": {"add": [new_id.as_str()]} }),
                    )
                    .map_err(hub_err)?;
                }
            }
        }
        _ => return Err(ApiError::internal("The undo row is of an unknown kind.")),
    }
    let _ = db.write(|tx| tx.execute("DELETE FROM library_undo WHERE token = ?1", [token]));
    lib.wake();
    Ok(json!({}))
}

/// `library_album_create {name, scope?}`: makes an album on the hub.
pub(crate) fn album_create(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    let db = ctx.services.need::<helm_core::db::Database>()?;
    let lib = library(ctx)?;
    let hub = lib.hub();
    let me = own_person(ctx, &lib);
    let name = args
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ApiError::bad_args("Expected name."))?;
    let scope = args.get("scope").and_then(Value::as_str);
    if let Some(s) = scope {
        if s != "everyone" && s != "me" {
            return Err(ApiError::bad_args("scope must be everyone or me."));
        }
    }
    let mut body = json!({ "name": name });
    if let Some(s) = scope {
        body["scope"] = json!(s);
    }
    let reply = hub
        .send_json("POST", "/library/albums", body)
        .map_err(hub_err)?;
    let row = reply.get("album").cloned().unwrap_or(json!({}));
    let token = store_undo(
        &db,
        "album_create",
        json!({ "albumId": row.get("id").cloned().unwrap_or(json!("")) }),
    )?;
    let shown = row
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or(name)
        .to_owned();
    notify(ctx, &format!("Made the album {shown}."), &token);
    lib.wake();
    Ok(json!({ "album": album_reply(&db, &row, me), "undoToken": token }))
}

/// `library_album_update {albumId, name?, scope?, delete?}`: renames, rescopes or deletes one
/// album. Deleting an album keeps its items; the undo brings the album and its memberships back.
pub(crate) fn album_update(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    let db = ctx.services.need::<helm_core::db::Database>()?;
    let lib = library(ctx)?;
    let hub = lib.hub();
    let me = own_person(ctx, &lib);
    let album_id = args
        .get("albumId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ApiError::bad_args("Expected albumId."))?;
    let name = args
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let scope = args.get("scope").and_then(Value::as_str);
    if let Some(s) = scope {
        if s != "everyone" && s != "me" {
            return Err(ApiError::bad_args("scope must be everyone or me."));
        }
    }
    let delete = args.get("delete").and_then(Value::as_bool).unwrap_or(false);
    let (aid, aname, _builtin, ascope) = album_for(&db, album_id)
        .ok_or_else(|| ApiError::new("not_found", "That album is no longer in the Library."))?;
    if delete {
        let item_ids: Vec<String> = db
            .snapshot(|tx| -> rusqlite::Result<Vec<String>> {
                let mut stmt = tx.prepare(
                    "SELECT item_id FROM library_item_albums WHERE album_id = ?1 AND deleted = 0",
                )?;
                let ids = stmt
                    .query_map([&aid], |r| r.get::<_, String>(0))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                Ok(ids)
            })
            .unwrap_or_default();
        hub.send_json("DELETE", &format!("/library/albums/{aid}"), json!({}))
            .map_err(hub_err)?;
        let token = store_undo(
            &db,
            "album_delete",
            json!({ "albumId": aid, "name": aname, "scope": ascope, "itemIds": item_ids }),
        )?;
        notify(ctx, &format!("Deleted the album {aname}."), &token);
        lib.wake();
        let row =
            json!({ "id": aid, "name": aname, "builtin": null, "scope": ascope, "owner": null });
        return Ok(json!({ "album": album_reply(&db, &row, me), "undoToken": token }));
    }
    if name.is_none() && scope.is_none() {
        return Err(ApiError::bad_args("Expected name or scope."));
    }
    let mut body = json!({});
    if let Some(n) = name {
        body["name"] = json!(n);
    }
    if let Some(s) = scope {
        body["scope"] = json!(s);
    }
    let reply = hub
        .send_json("PATCH", &format!("/library/albums/{aid}"), body)
        .map_err(hub_err)?;
    let token = store_undo(
        &db,
        "album_update",
        json!({ "albumId": aid, "name": aname, "scope": ascope }),
    )?;
    let row = reply
        .get("album")
        .cloned()
        .unwrap_or_else(|| json!({ "id": aid, "name": aname, "scope": ascope }));
    let text = match name {
        Some(n) => format!("Renamed the album {aname} to {n}."),
        None => "Changed the album's sharing.".to_owned(),
    };
    notify(ctx, &text, &token);
    lib.wake();
    Ok(json!({ "album": album_reply(&db, &row, me), "undoToken": token }))
}

/// `library_send_to_chat {ids, chatId}`: puts the items in the chat's composer as file
/// references (the originals fetched to this computer first); the user writes and sends. The
/// references go in the way the chat's own attachment op puts them, so the composer's staged set
/// shows them at once.
pub(crate) fn send_to_chat(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    let db = ctx.services.need::<helm_core::db::Database>()?;
    let ids = id_list(&args, "ids")?;
    let chat_id = args
        .get("chatId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ApiError::bad_args("Expected chatId."))?;
    let fetcher = fetch_for(ctx)?;
    // The originals come first: a reference points at a file that is on this computer.
    let mut paths = Vec::new();
    for id in &ids {
        let path = fetcher.ensure_original(id).map_err(fetch_err)?;
        paths.push(gate_path(&path));
    }
    let now = helm_core::now_ms();
    let results: Vec<Result<(), (String, String)>> = db
        .write(|tx| {
            let mut out = Vec::new();
            for path in &paths {
                let target = path.to_string_lossy().into_owned();
                match helm_chats::attachments::check_path(&target) {
                    Ok(checked) => match helm_chats::attachments::put_ref(
                        tx,
                        chat_id,
                        "path",
                        &target,
                        Some(checked),
                        now,
                    ) {
                        Ok(Ok(_)) => out.push(Ok(())),
                        Ok(Err(r)) => out.push(Err((r.code.to_owned(), r.message))),
                        Err(e) => return Err(e),
                    },
                    Err(r) => out.push(Err((r.code.to_owned(), r.message))),
                }
            }
            Ok(out)
        })
        .map_err(internal)?;
    // The first refusal is the answer: a missing chat refuses them all at once.
    for r in &results {
        if let Err((code, message)) = r {
            return Err(ApiError::new(code, message));
        }
    }
    let attached = results.iter().filter(|r| r.is_ok()).count();
    Ok(json!({ "attached": attached }))
}

// ---------------------------------------------------------------- adding files

/// At most this many files in one call.
pub(crate) const MAX_ADD: usize = 20;

fn refused(message: impl Into<String>) -> ApiError {
    ApiError::new("refused", message)
}

/// The album an `add` argument names: the mirror's id when it is there, the name as it is when
/// it is not (the hub finds it or makes it), and anything else stands as it is (the hub refuses
/// an id that does not exist).
fn album_argument(db: &helm_core::db::Database, name_or_id: &str) -> Value {
    let live: Option<String> = db
        .snapshot(|tx| -> rusqlite::Result<Option<String>> {
            Ok(tx
                .query_row(
                    "SELECT id FROM library_albums WHERE deleted_at IS NULL AND (id = ?1 OR name COLLATE NOCASE = ?1)",
                    [name_or_id],
                    |r| r.get::<_, String>(0),
                )
                .ok())
        })
        .ok()
        .flatten();
    match live {
        Some(id) => json!({ "album": id }),
        None => json!({ "albumName": name_or_id }),
    }
}

/// `library_add {paths, album?, caption?, scope?}`: each file is gated (no links, no shares, no
/// Helm's own folders but the attachments one) and uploaded as an original; the mirror is brought up
/// to date before the items answer.
pub(crate) fn add(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    let paths = id_list(&args, "paths")?;
    if paths.len() > MAX_ADD {
        return Err(ApiError::bad_args(format!(
            "At most {MAX_ADD} files at a time."
        )));
    }
    let db = ctx.services.need::<helm_core::db::Database>()?;
    let lib = library(ctx)?;
    let hub = lib.hub();
    let profile = ctx.services.get::<helm_core::profile::Profile>();
    let album = match args.get("album").and_then(Value::as_str) {
        Some(name) => album_argument(&db, name),
        None => json!({}),
    };
    let mut items = Vec::with_capacity(paths.len());
    for (i, raw) in paths.iter().enumerate() {
        let which = format!("File {}", i + 1);
        let path = gate_add_path(raw, profile.as_deref())
            .map_err(|e| refused(format!("{which}: {}", e.message)))?;
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| format!("file-{}", i + 1));
        let mut meta = json!({
            "clientId": uuid::Uuid::new_v4().simple().to_string(),
            "part": "original",
            "name": name,
        });
        for key in ["caption", "scope"] {
            if let Some(v) = args.get(key) {
                meta[key] = v.clone();
            }
        }
        if let Some(obj) = album.as_object() {
            for (k, v) in obj {
                meta[k] = v.clone();
            }
        }
        let reply = hub
            .upload_file(&meta, &path)
            .map_err(|e| refused(format!("{which}: {}", e.message())))?;
        items.push(reply.get("item").cloned().unwrap_or(json!({})));
    }
    // The mirror catches up before answering, so the items below are the ones a list would show.
    lib.mark_dirty();
    let _ = lib.sync();
    let mut out = Vec::with_capacity(items.len());
    for row in &items {
        let Some(id) = row.get("id").and_then(Value::as_str) else {
            out.push(json!({ "filed": true }));
            continue;
        };
        match item(ctx, json!({ "id": id })) {
            Ok(v) => out.push(v["item"].clone()),
            // The hub holds it; this computer's mirror is still catching up.
            Err(_) => out.push(json!({
                "id": id,
                "name": row.get("name").cloned().unwrap_or(json!("")),
                "mime": row.get("mime").cloned().unwrap_or(json!("")),
                "size": row.get("size").cloned().unwrap_or(json!(0)),
                "caption": row.get("caption").cloned().unwrap_or(json!("")),
                "local": false,
            })),
        }
    }
    Ok(json!({ "items": out }))
}

/// The refusals a path added to the Library must pass: the lexical gate, no link along the way,
/// not inside Helm's own folders (the attachments folder a reply's file lands in is the one
/// exception, so a Telegram attachment can be filed), and a file that is there.
fn gate_add_path(
    raw: &str,
    profile: Option<&helm_core::profile::Profile>,
) -> Result<PathBuf, ApiError> {
    let path = helm_platform::pathgate::check(raw).map_err(|r| refused(r.message()))?;
    helm_platform::fs::refuse_links_along(&path)
        .map_err(|_| refused("that path goes through a link."))?;
    if let Some(profile) = profile {
        let within =
            |dir: PathBuf| helm_platform::private::PrivateRoots::new(&[dir]).contains(&path);
        if within(profile.dir.clone()) && !within(profile.dir.join("attachments")) {
            return Err(refused("that path is inside Helm's own folders."));
        }
    }
    if !path.is_file() {
        return Err(refused("that file does not exist."));
    }
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_of_helms_own_is_not_added_however_its_path_is_written() {
        let dir = tempfile::tempdir().unwrap();
        // The long form: a short 8.3 name would be another spelling of the same folder.
        let root = dir.path().canonicalize().unwrap();
        let root = PathBuf::from(root.to_string_lossy().trim_start_matches(r"\\?\"));
        let own = root.join("Profile");
        std::fs::create_dir_all(own.join("attachments")).unwrap();
        let profile = helm_core::profile::Profile::open(&own).unwrap();
        let kept = [
            (own.join("servers.json"), false),
            (own.join("attachments").join("photo.jpg"), true),
            (root.join("plan.txt"), true),
        ];
        for (path, added) in kept {
            std::fs::write(&path, "x").unwrap();
            let raw = path.to_string_lossy().into_owned();
            let spellings = [raw.clone(), raw.replace("Profile", "PROFILE")];
            for raw in &spellings[..if cfg!(windows) { 2 } else { 1 }] {
                let got = gate_add_path(raw, Some(&profile));
                assert_eq!(got.is_ok(), added, "{raw}: {got:?}");
            }
        }
    }
}
