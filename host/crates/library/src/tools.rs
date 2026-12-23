//! This crate's host tools: the actions of the merged tool `app_library`.
//!
//! The eight tools below stay callable under their own names; the merged tool, its group and the
//! list the chat sees are declared in `helm_hosttools::surface`. Every one builds on the same
//! crate functions the window's ops use — the mirror's reads and changes through [`crate::ops`],
//! the item's bytes through [`crate::fetch`], and a picture shown in a chat through the chats
//! crate's gallery store — so an action has one implementation, shared by window and chat.
//!
//! All are Direct: `list` and `read` change nothing, and every change answers with the undo note
//! and emits `library_notice` (the ops do both), so the user sees a notice with Undo whether the
//! change came from a window or from a chat's tool.

use crate::{fetch, ops, store, sync};
use helm_hosttools::{ToolCtx, ToolError, ToolResult, ToolSpec};
use helm_ipc::{ApiError, OpCtx};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// The prompt's one line about the Library (registered with the app's tool-surface baseline).
pub const LIBRARY_ADDENDUM: &str = "Pictures and files the user sends from the phone, and anything filed for later, are in the Library: app_library (list; read gives a local path to open with Read).";

/// Register this crate's host tools, in the order the merged tool lists its actions.
pub fn register(r: &mut helm_hosttools::HostToolRegistry) {
    r.blocking(
        ToolSpec::read(
            "app_list_library",
            "List the household Library: pictures and files shared from the phone and filed for later. Filter by album (name or id, `inbox` for Sent from mobile), a search over caption, file name and album name, the person (`me`, `any` or a name), picture or file, and arrival time; page with `limit` (1-100) and `cursor`. Answers the items newest first, the albums beside them, and a cursor for the next page.",
            json!({
                "type": "object",
                "properties": {
                    "album": {"type": "string", "description": "An album by name or id; `inbox` is Sent from mobile."},
                    "query": {"type": "string", "description": "Search over caption, file name and album name."},
                    "person": {"type": "string", "description": "`me`, `any` or a person's name; without it, Shared items plus this person's own."},
                    "kind": {"type": "string", "enum": ["image", "file"]},
                    "since": {"type": "string", "description": "Only items created after this ISO 8601 time."},
                    "limit": {"type": "integer", "minimum": 1, "maximum": 100},
                    "cursor": {"type": "string", "description": "From a previous page's answer."}
                }
            }),
        )
        .timeout_ms(30_000),
        list,
    )
    .blocking(
        ToolSpec::read(
            "app_read_library_item",
            "Read one Library item: fetches its file to this computer (if it is not here yet) and answers the item with the local `path` to open with Read, the untouched `originalPath`, and its numbers (mime, size, sha256, dimensions). `readable: false` means Read cannot show the file (e.g. a HEIC added on a PC): answer with the item's caption and say so.",
            json!({
                "type": "object",
                "properties": {
                    "id": {"type": "string", "description": "The item's id, from app_library list."}
                },
                "required": ["id"]
            }),
        )
        .timeout_ms(120_000),
        read,
    )
    .blocking(
        ToolSpec::write(
            "app_add_library_item",
            "File files into the Library for the user to keep: upload them to the hub (one at a time, originals), optionally with a caption and into an album a name makes if missing. Answers the items as the Library holds them.",
            json!({
                "type": "object",
                "properties": {
                    "paths": {"type": "array", "items": {"type": "string"}, "description": "1-20 absolute paths of files on this computer."},
                    "caption": {"type": "string", "description": "One caption for the files."},
                    "album": {"type": "string", "description": "An album by name (made if missing) or id."},
                    "scope": {"type": "string", "enum": ["everyone", "me"]}
                },
                "required": ["paths"]
            }),
        )
        .timeout_ms(120_000),
        add,
    )
    .blocking(
        ToolSpec::write(
            "app_update_library_item",
            "Change Library items: a caption, the sharing (`scope`), and the albums — `moveTo` replaces all of an item's albums with the target, `copyTo` adds one, `removeFrom` takes one out (album names or ids). The user sees a notice with Undo.",
            json!({
                "type": "object",
                "properties": {
                    "ids": {"type": "array", "items": {"type": "string"}},
                    "caption": {"type": "string"},
                    "scope": {"type": "string", "enum": ["everyone", "me"]},
                    "moveTo": {"type": "string"},
                    "copyTo": {"type": "string"},
                    "removeFrom": {"type": "string"}
                },
                "required": ["ids"]
            }),
        )
        .timeout_ms(60_000),
        update,
    )
    .blocking(
        ToolSpec::write(
            "app_delete_library_item",
            "Delete Library items (the hub keeps them for a week, and the user sees a notice with Undo). Answers how many went.",
            json!({
                "type": "object",
                "properties": {
                    "ids": {"type": "array", "items": {"type": "string"}}
                },
                "required": ["ids"]
            }),
        )
        .timeout_ms(60_000),
        delete,
    )
    .blocking(
        ToolSpec::write(
            "app_create_library_album",
            "Make an album in the Library. The user sees a notice with Undo.",
            json!({
                "type": "object",
                "properties": {
                    "name": {"type": "string"},
                    "scope": {"type": "string", "enum": ["everyone", "me"]}
                },
                "required": ["name"]
            }),
        ),
        create_album,
    )
    .blocking(
        ToolSpec::write(
            "app_update_library_album",
            "Rename an album, change its sharing, or delete it (its items stay in the Library). The user sees a notice with Undo.",
            json!({
                "type": "object",
                "properties": {
                    "albumId": {"type": "string"},
                    "name": {"type": "string"},
                    "scope": {"type": "string", "enum": ["everyone", "me"]},
                    "delete": {"type": "boolean"}
                },
                "required": ["albumId"]
            }),
        ),
        update_album,
    )
    .blocking(
        ToolSpec::read(
            "app_show_library_items",
            "Show 1-20 Library pictures as a gallery card in this chat: the pictures as they are on the hub or this computer (a picture Read cannot draw is shown as its readable copy). Answers {galleryId, count}. Never paste file bytes into a reply; show pictures with this.",
            json!({
                "type": "object",
                "properties": {
                    "ids": {"type": "array", "items": {"type": "string"}, "description": "1-20 item ids from app_library list."},
                    "title": {"type": "string", "description": "The card's title."}
                },
                "required": ["ids"]
            }),
        )
        .timeout_ms(120_000),
        show,
    );
}

// ---------------------------------------------------------------- the argument checks

/// Refuse an argument a tool does not know, by name (the shape every host tool check keeps).
fn known(args: &Value, tool: &str, allowed: &[&str]) -> Result<(), ToolError> {
    let Some(obj) = args.as_object() else {
        return Err(ToolError::refused(format!(
            "{tool} expects an object of arguments."
        )));
    };
    for key in obj.keys() {
        if !allowed.contains(&key.as_str()) {
            return Err(ToolError::refused(format!(
                "{key} is not a field of {tool}"
            )));
        }
    }
    Ok(())
}

/// One optional text argument, trimmed; a value that is not text is refused.
fn opt_text(args: &Value, key: &str) -> Result<Option<String>, ToolError> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .map(Some)
            .ok_or_else(|| ToolError::refused(format!("{key} must be text."))),
    }
}

/// Refuse a label an agent supplies that holds an invisible or direction-changing character.
fn screen_label(what: &str, s: &str) -> Result<(), ToolError> {
    if s.chars().any(helm_core::hidden::is_hidden_char) {
        return Err(ToolError::refused(format!(
            "{what} cannot hold invisible or direction-changing characters."
        )));
    }
    Ok(())
}

/// The sharing an argument names, checked here so a wrong one is refused before the hub is asked.
fn scope_of(args: &Value) -> Result<Option<String>, ToolError> {
    match opt_text(args, "scope")? {
        None => Ok(None),
        Some(s) if s == "everyone" || s == "me" => Ok(Some(s)),
        Some(_) => Err(ToolError::refused("scope must be everyone or me.")),
    }
}

/// A list of ids: 1 to `max`, each a non-empty string.
fn ids_of(args: &Value, key: &str, max: usize) -> Result<Vec<String>, ToolError> {
    let Some(arr) = args.get(key).and_then(Value::as_array) else {
        return Err(ToolError::refused(format!("{key} must be a list of ids.")));
    };
    if arr.is_empty() || arr.len() > max {
        return Err(ToolError::refused(format!(
            "Expected 1 to {max} entries in {key}."
        )));
    }
    let mut out = Vec::with_capacity(arr.len());
    for (i, v) in arr.iter().enumerate() {
        let s = v
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| ToolError::refused(format!("{key} number {} is not text.", i + 1)))?;
        out.push(s.to_owned());
    }
    Ok(out)
}

fn list_args(args: &Value) -> Result<Value, ToolError> {
    known(
        args,
        "app_list_library",
        &[
            "album", "query", "person", "kind", "since", "limit", "cursor",
        ],
    )?;
    let mut out = json!({});
    for key in ["album", "query", "person", "since", "cursor"] {
        if let Some(v) = opt_text(args, key)? {
            out[key] = json!(v);
        }
    }
    if let Some(kind) = opt_text(args, "kind")? {
        if kind != "image" && kind != "file" {
            return Err(ToolError::refused("kind must be image or file."));
        }
        out["kind"] = json!(kind);
    }
    if let Some(l) = args.get("limit") {
        let n = l
            .as_i64()
            .filter(|n| (1..=100).contains(n))
            .ok_or_else(|| ToolError::refused("limit must be a whole number from 1 to 100."))?;
        out["limit"] = json!(n);
    }
    Ok(out)
}

fn read_args(args: &Value) -> Result<Value, ToolError> {
    known(args, "app_read_library_item", &["id"])?;
    let id = opt_text(args, "id")?.ok_or_else(|| ToolError::refused("Expected id."))?;
    Ok(json!({ "id": id }))
}

fn add_args(args: &Value) -> Result<(Vec<String>, Value), ToolError> {
    known(
        args,
        "app_add_library_item",
        &["paths", "caption", "album", "scope"],
    )?;
    let paths = ids_of(args, "paths", 20)?;
    let mut out = json!({});
    if let Some(c) = opt_text(args, "caption")? {
        screen_label("caption", &c)?;
        out["caption"] = json!(c);
    }
    if let Some(a) = opt_text(args, "album")? {
        out["album"] = json!(a);
    }
    if let Some(s) = scope_of(args)? {
        out["scope"] = json!(s);
    }
    Ok((paths, out))
}

fn update_args(args: &Value) -> Result<Value, ToolError> {
    known(
        args,
        "app_update_library_item",
        &["ids", "caption", "scope", "moveTo", "copyTo", "removeFrom"],
    )?;
    let ids = ids_of(args, "ids", 500)?;
    let mut out = json!({ "ids": ids });
    if let Some(c) = opt_text(args, "caption")? {
        screen_label("caption", &c)?;
        out["caption"] = json!(c);
    }
    if let Some(s) = scope_of(args)? {
        out["scope"] = json!(s);
    }
    for key in ["moveTo", "copyTo", "removeFrom"] {
        if let Some(v) = opt_text(args, key)? {
            out[key] = json!(v);
        }
    }
    Ok(out)
}

fn delete_args(args: &Value) -> Result<Value, ToolError> {
    known(args, "app_delete_library_item", &["ids"])?;
    let ids = ids_of(args, "ids", 500)?;
    Ok(json!({ "ids": ids }))
}

fn create_album_args(args: &Value) -> Result<Value, ToolError> {
    known(args, "app_create_library_album", &["name", "scope"])?;
    let name = opt_text(args, "name")?.ok_or_else(|| ToolError::refused("Expected name."))?;
    screen_label("name", &name)?;
    let mut out = json!({ "name": name });
    if let Some(s) = scope_of(args)? {
        out["scope"] = json!(s);
    }
    Ok(out)
}

fn update_album_args(args: &Value) -> Result<Value, ToolError> {
    known(
        args,
        "app_update_library_album",
        &["albumId", "name", "scope", "delete"],
    )?;
    let id = opt_text(args, "albumId")?.ok_or_else(|| ToolError::refused("Expected albumId."))?;
    let mut out = json!({ "albumId": id });
    if let Some(n) = opt_text(args, "name")? {
        screen_label("name", &n)?;
        out["name"] = json!(n);
    }
    if let Some(s) = scope_of(args)? {
        out["scope"] = json!(s);
    }
    if let Some(d) = args.get("delete") {
        let d = d
            .as_bool()
            .ok_or_else(|| ToolError::refused("delete must be true or false."))?;
        out["delete"] = json!(d);
    }
    Ok(out)
}

fn show_args(args: &Value) -> Result<(Vec<String>, String), ToolError> {
    known(args, "app_show_library_items", &["ids", "title"])?;
    let ids = ids_of(args, "ids", 20)?;
    let mut title = String::new();
    if let Some(t) = opt_text(args, "title")? {
        screen_label("title", &t)?;
        title = t;
    }
    Ok((ids, title))
}

// ---------------------------------------------------------------- the handlers

/// The ops' context, built from what the tool's caller brings: the same database and the same
/// event sink, so a change made through a tool notifies the window exactly as one made by hand.
fn opctx(ctx: &ToolCtx) -> OpCtx {
    OpCtx {
        services: ctx.services.clone(),
        events: ctx.events.clone(),
    }
}

/// An op's refusal becomes the tool's: an internal failure is a "maybe" (the change may have
/// started), anything else a plain refusal.
fn api<T>(r: Result<T, ApiError>) -> Result<T, ToolError> {
    r.map_err(|e| {
        if e.code == "internal" {
            ToolError::maybe(e.message)
        } else {
            ToolError::refused(e.message)
        }
    })
}

fn library_of(ctx: &ToolCtx) -> Result<Arc<sync::Library>, ToolError> {
    ctx.services
        .get::<sync::Library>()
        .ok_or_else(|| ToolError::refused("The Library is not available on this Helm."))
}

fn fetcher_of(ctx: &ToolCtx) -> Result<Arc<fetch::Fetch>, ToolError> {
    let db = api(ctx.services.need::<helm_core::db::Database>())?;
    let profile = api(ctx.services.need::<helm_core::profile::Profile>())?;
    let lib = library_of(ctx)?;
    Ok(fetch::Fetch::new(db, lib.hub(), profile))
}

/// The path as the outside world reads it: the profile folder's canonical Windows path carries
/// the verbatim prefix, which is the same file without it (the reason the ops drop it too).
fn display_path(path: &Path) -> String {
    let s = path.to_string_lossy();
    match s.strip_prefix(r"\\?\") {
        Some(rest) if rest.as_bytes().get(1) == Some(&b':') => rest.to_owned(),
        _ => s.into_owned(),
    }
}

/// `list`: the mirror's page, with the albums beside it so one call answers both.
fn list(ctx: &ToolCtx, args: Value) -> ToolResult {
    let a = list_args(&args)?;
    let op = opctx(ctx);
    let page = api(ops::list(&op, a.clone()))?;
    let albums = api(ops::albums(&op, a))?;
    let mut out = page;
    out["albums"] = albums.get("albums").cloned().unwrap_or_else(|| json!([]));
    Ok(out)
}

/// `read`: the bytes come to this computer first, then the item answers with the local path.
fn read(ctx: &ToolCtx, args: Value) -> ToolResult {
    let a = read_args(&args)?;
    let id = a["id"].as_str().unwrap_or_default().to_owned();
    let op = opctx(ctx);
    let db = api(op.services.need::<helm_core::db::Database>())?;
    let fetcher = fetcher_of(ctx)?;
    let original = fetcher
        .ensure_original(&id)
        .map_err(|e| ToolError::refused(e.message()))?;
    let meta = fetch::meta_of(&db, &id)
        .ok_or_else(|| ToolError::refused("That item is no longer in the Library."))?;
    // The path is the file Read can show: the original when a machine can draw it, the readable
    // copy when it cannot (a HEIC added on a PC), the original when there is no copy either.
    let web = matches!(
        meta.mime.as_str(),
        "image/png" | "image/jpeg" | "image/gif" | "image/webp"
    );
    let path = if web || meta.readable_sha.is_none() {
        original.clone()
    } else {
        fetcher
            .ensure_readable(&id)
            .map_err(|e| ToolError::refused(e.message()))?
    };
    let mut item = api(ops::item(&op, json!({ "id": id })))?["item"].clone();
    item["path"] = json!(display_path(&path));
    item["originalPath"] = json!(display_path(&original));
    item["sha256"] = json!(meta.sha256);
    Ok(item)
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

/// `add`: each file is gated (no links, no shares, no Helm's own folders but the attachments one)
/// and uploaded as an original; the mirror is brought up to date before the items answer.
fn add(ctx: &ToolCtx, args: Value) -> ToolResult {
    let (paths, a) = add_args(&args)?;
    let op = opctx(ctx);
    let db = api(op.services.need::<helm_core::db::Database>())?;
    let lib = library_of(ctx)?;
    let hub = lib.hub();
    let profile = op.services.get::<helm_core::profile::Profile>();
    let album = match a.get("album").and_then(Value::as_str) {
        Some(name) => album_argument(&db, name),
        None => json!({}),
    };
    let mut items = Vec::with_capacity(paths.len());
    for (i, raw) in paths.iter().enumerate() {
        let which = format!("File {}", i + 1);
        let path = gate_add_path(raw, profile.as_deref())
            .map_err(|e| ToolError::refused(format!("{which}: {}", e.public)))?;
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
            if let Some(v) = a.get(key) {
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
            .map_err(|e| ToolError::refused(format!("{which}: {}", e.message())))?;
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
        match ops::item(&op, json!({ "id": id })) {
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
    let mut result = json!({ "items": out });
    result["undo"] = json!(UNDO_NOTE);
    Ok(result)
}

/// The refusals a path added to the Library must pass: the lexical gate, no link along the way,
/// not inside Helm's own folders (the attachments folder a reply's file lands in is the one
/// exception, so a Telegram attachment can be filed), and a file that is there.
fn gate_add_path(
    raw: &str,
    profile: Option<&helm_core::profile::Profile>,
) -> Result<PathBuf, ToolError> {
    let path = helm_platform::pathgate::check(raw).map_err(|r| ToolError::refused(r.message()))?;
    helm_platform::fs::refuse_links_along(&path)
        .map_err(|_| ToolError::refused("that path goes through a link."))?;
    if let Some(profile) = profile {
        let own = profile
            .dir
            .canonicalize()
            .unwrap_or_else(|_| profile.dir.clone());
        if path.starts_with(&own) && !path.starts_with(own.join("attachments")) {
            return Err(ToolError::refused(
                "that path is inside Helm's own folders.",
            ));
        }
    }
    if !path.is_file() {
        return Err(ToolError::refused("that file does not exist."));
    }
    Ok(path)
}

/// `update`: the ops' change, with its undo and notice.
fn update(ctx: &ToolCtx, args: Value) -> ToolResult {
    let a = update_args(&args)?;
    let mut out = api(ops::update(&opctx(ctx), a))?;
    out["undo"] = json!(UNDO_NOTE);
    Ok(out)
}

/// `delete`: the ops' change, with its undo and notice.
fn delete(ctx: &ToolCtx, args: Value) -> ToolResult {
    let a = delete_args(&args)?;
    let mut out = api(ops::delete(&opctx(ctx), a))?;
    out["undo"] = json!(UNDO_NOTE);
    Ok(out)
}

/// `create_album`: the ops' change, with its undo and notice.
fn create_album(ctx: &ToolCtx, args: Value) -> ToolResult {
    let a = create_album_args(&args)?;
    let mut out = api(ops::album_create(&opctx(ctx), a))?;
    out["undo"] = json!(UNDO_NOTE);
    Ok(out)
}

/// `update_album`: the ops' change, with its undo and notice.
fn update_album(ctx: &ToolCtx, args: Value) -> ToolResult {
    let a = update_album_args(&args)?;
    let mut out = api(ops::album_update(&opctx(ctx), a))?;
    out["undo"] = json!(UNDO_NOTE);
    Ok(out)
}

/// `show`: the items' bytes to a gallery in this chat, stored with no source file (the mirror's
/// folders are Helm's own), under the same rules as `app_show_images`.
fn show(ctx: &ToolCtx, args: Value) -> ToolResult {
    let (ids, title) = show_args(&args)?;
    let op = opctx(ctx);
    let db = api(op.services.need::<helm_core::db::Database>())?;
    let fetcher = fetcher_of(ctx)?;
    let mut pics = Vec::with_capacity(ids.len());
    for (i, id) in ids.iter().enumerate() {
        let which = format!("Picture {}", i + 1);
        let meta = fetch::meta_of(&db, id).ok_or_else(|| {
            ToolError::refused(format!("{which}: that item is no longer in the Library."))
        })?;
        let caption = store::one(&db, id, None)
            .map_err(|e| ToolError::maybe(e.to_string()))?
            .and_then(|item| item["caption"].as_str().map(str::to_owned))
            .unwrap_or_default();
        let web = matches!(
            meta.mime.as_str(),
            "image/png" | "image/jpeg" | "image/gif" | "image/webp"
        );
        let data = if web {
            let path = fetcher
                .ensure_original(id)
                .map_err(|e| ToolError::refused(format!("{which}: {}", e.message())))?;
            std::fs::read(&path)
                .map_err(|_| ToolError::refused(format!("{which}: its file could not be read.")))?
        } else if meta.readable_sha.is_some() {
            let path = fetcher
                .ensure_readable(id)
                .map_err(|e| ToolError::refused(format!("{which}: {}", e.message())))?;
            std::fs::read(&path)
                .map_err(|_| ToolError::refused(format!("{which}: its file could not be read.")))?
        } else {
            return Err(ToolError::refused(format!(
                "{which}: that item is not a picture a machine can show."
            )));
        };
        let pic = api(helm_chats::shown_images::picture_from_bytes(
            &meta.name, &caption, data,
        ))
        .map_err(|e| ToolError::refused(format!("{which}: {}", e.public)))?;
        pics.push(pic);
    }
    let out = api(helm_chats::shown_images::add_gallery_from_bytes(
        &db,
        &ctx.caller_chat_id,
        &title,
        pics,
    ))?;
    Ok(out)
}

/// What a change answers beside its result: the user was told, and can Undo.
const UNDO_NOTE: &str = "The user was shown a notice with Undo for this change.";

#[cfg(test)]
mod tests {
    use super::*;
    use helm_core::db::{Database, MigrationRegistry};
    use helm_ipc::{RecordingSink, Services};
    use helm_relay::hub_http::{HubError, LibraryHub};
    use rusqlite::OptionalExtension;
    use sha2::Digest;
    use std::path::Path;
    use std::sync::Mutex;

    // ---------------------------------------------------------------- the arguments

    fn add_boxed(args: &Value) -> Result<Value, ToolError> {
        let (paths, out) = add_args(args)?;
        Ok(json!({ "paths": paths, "args": out }))
    }

    fn show_boxed(args: &Value) -> Result<Value, ToolError> {
        let (ids, title) = show_args(args)?;
        Ok(json!({ "ids": ids, "title": title }))
    }

    /// The call's shape is checked before anything is touched, and only known fields go through.
    #[test]
    fn the_call_is_checked_and_trimmed_to_known_fields() {
        type Check = fn(&Value) -> Result<Value, ToolError>;
        let bad: &[(Check, Value, &str)] = &[
            (
                list_args,
                json!({"album": "x", "nope": 1}),
                "nope is not a field of app_list_library",
            ),
            (
                list_args,
                json!({"limit": 0}),
                "limit must be a whole number",
            ),
            (
                list_args,
                json!({"limit": 101}),
                "limit must be a whole number",
            ),
            (
                list_args,
                json!({"limit": "x"}),
                "limit must be a whole number",
            ),
            (
                list_args,
                json!({"kind": "video"}),
                "kind must be image or file",
            ),
            (read_args, json!({}), "Expected id."),
            (read_args, json!({"id": " "}), "Expected id."),
            (
                add_boxed,
                json!({"paths": []}),
                "Expected 1 to 20 entries in paths.",
            ),
            (
                add_boxed,
                json!({"paths": ["C:/a.png"], "scope": "other"}),
                "scope must be everyone or me.",
            ),
            (
                add_boxed,
                json!({"paths": ["C:/a.png"], "caption": "c\u{200f}"}),
                "caption cannot hold invisible",
            ),
            (
                update_args,
                json!({"ids": [], "caption": "x"}),
                "Expected 1 to 500 entries in ids.",
            ),
            (
                update_args,
                json!({"ids": ["a"], "moveTo": 3}),
                "moveTo must be text.",
            ),
            (delete_args, json!({}), "ids must be a list of ids."),
            (
                create_album_args,
                json!({"name": "a\u{202e}b"}),
                "name cannot hold invisible",
            ),
            (
                update_album_args,
                json!({"albumId": "x", "delete": "yes"}),
                "delete must be true or false.",
            ),
            (
                show_boxed,
                json!({"ids": ["a"], "title": 5}),
                "title must be text.",
            ),
            (
                show_boxed,
                json!({"ids": ["a"], "nope": 1}),
                "nope is not a field of app_show_library_items",
            ),
        ];
        for (f, args, want) in bad {
            let e = f(args).expect_err("must be refused");
            assert!(e.public.contains(want), "{} does not say {want}", e.public);
        }
        // A good call keeps only the fields it was given, trimmed.
        assert_eq!(
            list_args(&json!({"album": " x ", "limit": 5, "person": "me"})).unwrap(),
            json!({"album": "x", "limit": 5, "person": "me"})
        );
        assert_eq!(
            read_args(&json!({"id": " abc "})).unwrap(),
            json!({"id": "abc"})
        );
        assert_eq!(
            add_boxed(
                &json!({"paths": [" C:/a.png ", "C:/b.png"], "caption": " two ", "scope": "me"})
            )
            .unwrap(),
            json!({"paths": ["C:/a.png", "C:/b.png"], "args": {"caption": "two", "scope": "me"}})
        );
        assert_eq!(
            update_args(&json!({"ids": ["a", "b"], "moveTo": " Album "})).unwrap(),
            json!({"ids": ["a", "b"], "moveTo": "Album"})
        );
        assert_eq!(
            show_boxed(&json!({"ids": ["a"], "title": " T "})).unwrap(),
            json!({"ids": ["a"], "title": "T"})
        );
    }

    // ---------------------------------------------------------------- the flow

    /// A hub that answers the changes and the item's file from what it is given.
    struct FakeHub {
        pages: Mutex<Vec<Value>>,
        files: std::sync::Mutex<std::collections::HashMap<String, Vec<u8>>>,
    }

    impl LibraryHub for FakeHub {
        fn configured(&self) -> bool {
            true
        }
        fn person(&self) -> String {
            "7".into()
        }
        fn get_json(&self, path: &str, _query: Option<&str>) -> Result<Value, HubError> {
            match path {
                "/library/changes" => {
                    let mut pages = self.pages.lock().unwrap();
                    Ok(if pages.is_empty() {
                        json!({"items": [], "albums": [], "memberships": [], "seq": 0, "more": false})
                    } else {
                        pages.remove(0)
                    })
                }
                "/library/status" => Ok(json!({"ok": true, "version": 1})),
                _ => Err(HubError::Unreachable),
            }
        }
        fn get_to_file(&self, path: &str, dest: &Path, _resume: bool) -> Result<(), HubError> {
            match self.files.lock().unwrap().get(path) {
                Some(bytes) => {
                    std::fs::write(dest, bytes).map_err(|_| HubError::Unreachable)?;
                    Ok(())
                }
                None => Err(HubError::Unreachable),
            }
        }
        fn send_json(&self, _method: &str, _path: &str, _body: Value) -> Result<Value, HubError> {
            Ok(json!({}))
        }
        fn upload_file(&self, _meta: &Value, _file: &Path) -> Result<Value, HubError> {
            Err(HubError::Unreachable)
        }
    }

    struct Rig {
        db: Arc<Database>,
        hub: Arc<FakeHub>,
        events: Arc<RecordingSink>,
        lib: Arc<sync::Library>,
        profile: Arc<helm_core::profile::Profile>,
        chat: String,
        _tmp: tempfile::TempDir,
    }

    /// A small PNG with a readable IHDR: enough for the sniff, the dimensions and a thumbnail.
    fn png(w: u32, h: u32) -> Vec<u8> {
        let mut b = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
        b.extend(w.to_be_bytes());
        b.extend(h.to_be_bytes());
        b.extend([8, 6, 0, 0, 0]);
        b
    }

    fn rig() -> Rig {
        let tmp = tempfile::tempdir().unwrap();
        let mut mreg = MigrationRegistry::new();
        mreg.initializer("library-mirror", store::init);
        mreg.initializer("shown-images", helm_chats::shown_images::init);
        let db = Arc::new(Database::open(&tmp.path().join("helm.db"), &mreg).unwrap());
        // The chat the gallery lands in: the core migrations bring the chats table, and the
        // gallery's chat must exist.
        db.write(|tx| -> rusqlite::Result<()> {
            tx.execute("INSERT INTO projects (id, kind, name, created_at) VALUES ('p1', 'folder', 'P', 0)", [])?;
            tx.execute("INSERT INTO chats (id, project_id, created_at, updated_at) VALUES ('chat1', 'p1', 0, 0)", [])?;
            Ok(())
        })
        .unwrap();
        let hub = Arc::new(FakeHub {
            pages: Mutex::new(Vec::new()),
            files: std::sync::Mutex::new(std::collections::HashMap::new()),
        });
        let events = Arc::new(RecordingSink::default());
        let lib = sync::Library::new(db.clone(), hub.clone(), events.clone());
        let profile =
            Arc::new(helm_core::profile::Profile::open(&tmp.path().join("prof")).unwrap());
        Rig {
            db,
            hub,
            events,
            lib,
            profile,
            chat: "chat1".into(),
            _tmp: tmp,
        }
    }

    impl Rig {
        fn ctx(&self) -> helm_hosttools::ToolCtx {
            let mut services = Services::new();
            services.insert(self.db.clone());
            services.insert(self.lib.clone());
            services.insert(self.profile.clone());
            helm_hosttools::ToolCtx {
                caller_chat_id: self.chat.clone(),
                is_child: false,
                tool_call_id: None,
                origin: helm_hosttools::CallOrigin::Agent,
                services: Arc::new(services),
                events: self.events.clone(),
                ops: None,
            }
        }

        /// One item on the hub's feed, with its file ready to fetch.
        fn push_item(&self, id: &str, mime: &str, bytes: &[u8], caption: &str) {
            let sha = format!("{:x}", sha2::Sha256::digest(bytes));
            self.hub.pages.lock().unwrap().push(json!({
                "items": [{
                    "id": id, "owner": 7, "scope": "everyone", "caption": caption,
                    "name": format!("{id}.bin"), "mime": mime, "size": bytes.len(),
                    "sha256": sha, "width": 4, "height": 3, "takenAt": null,
                    "createdAt": "2026-12-23T09:00:00.000Z", "sourceKind": "phone",
                    "sourceClient": 1, "sourceLabel": "phone", "sourceChat": null,
                    "clientId": "phone-1", "previewSha": null, "readableSha": null,
                    "seq": 1, "deletedAt": null, "changedBy": null, "updatedAt": "2026-12-23T09:00:00.000Z",
                }],
                "albums": [], "memberships": [], "seq": 1, "more": false,
            }));
            self.hub
                .files
                .lock()
                .unwrap()
                .insert(format!("/library/items/{id}/original"), bytes.to_vec());
            self.lib.mark_dirty();
            self.lib.sync().unwrap();
        }
    }

    /// `show` makes a gallery the chats crate reads back: the picture's bytes are stored with no
    /// source file, so the gallery answers that there is no file to show on disk.
    #[test]
    fn show_stores_a_gallery_the_chats_crate_reads_back_without_a_source_file() {
        let r = rig();
        let bytes = png(4, 3);
        r.push_item("item1", "image/png", &bytes, "the shot");
        let ctx = r.ctx();

        let out = show(&ctx, json!({"ids": ["item1"], "title": " From the phone "})).unwrap();
        let gallery = out["galleryId"].as_str().expect("a gallery id").to_owned();
        assert_eq!(out["count"], 1);

        // The chats crate's own op reads it back: the picture, its caption, and no file.
        let mut reg = helm_ipc::OpRegistry::new();
        helm_chats::shown_images::register(&mut reg);
        let op = OpCtx {
            services: ctx.services.clone(),
            events: ctx.events.clone(),
        };
        let dispatcher = helm_ipc::Dispatcher::new(reg, op, false);
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let back = rt
            .block_on(dispatcher.call_host(
                "shown_gallery_get",
                json!({"chatId": r.chat, "galleryId": gallery}),
            ))
            .unwrap();
        assert_eq!(back["title"], "From the phone");
        assert_eq!(back["count"], 1);
        let pic = &back["images"][0];
        assert_eq!(pic["mime"], "image/png");
        assert_eq!(pic["caption"], "the shot");
        assert_eq!(pic["width"], 4);
        assert_eq!(pic["height"], 3);
        // No source file: the card's "Show in File Explorer" answers there is none.
        assert_eq!(pic["hasFile"], false);
        let stored: Option<Option<String>> =
            r.db.snapshot(|tx| {
                tx.query_row(
                    "SELECT source_path FROM shown_images WHERE chat_id = ?1",
                    [r.chat.as_str()],
                    |row| row.get(0),
                )
                .optional()
            })
            .ok();
        // The row is there, and its source path is null: no file to show.
        assert_eq!(stored, Some(None));
    }
}
