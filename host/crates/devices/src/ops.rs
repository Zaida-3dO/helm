//! The device `api` ops.

use crate::identity::{self, DeviceError};
use crate::joined::JoinedProjects;
use crate::mirror::{self, Mirror, MirrorSlot};
use crate::route::NewChat;
use crate::tunnel::{Checked, Report};
use base64::Engine as _;
use helm_chats::clock::Clock;
use helm_chats::ChatRuntime;
use helm_core::db::Database;
use helm_ipc::{ApiError, AppEvent, OpClass, OpCtx, OpRegistry};
use rusqlite::{Connection, OptionalExtension};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashMap;

pub fn register_ops(reg: &mut OpRegistry) {
    reg.blocking("device_get", OpClass::Blocking, get)
        .blocking("device_rename", OpClass::Maintenance, rename)
        .blocking("devices_list", OpClass::Blocking, devices_list)
        .blocking("devices_chats", OpClass::Blocking, devices_chats)
        .async_op("devices_create_chat", devices_create_chat)
        .async_op("devices_open_chat", devices_open_chat)
        .async_op("devices_attach", devices_attach)
        .async_op("devices_pages", devices_pages)
        .async_op("devices_page_open", devices_page_open)
        .async_op("devices_mcp_list", devices_mcp_list)
        .blocking("devices_discard", OpClass::Blocking, devices_discard)
        .blocking(
            "devices_consent_list",
            OpClass::Blocking,
            devices_consent_list,
        )
        .async_op("devices_consent_decide", devices_consent_decide)
        .async_op("devices_consent_state", devices_consent_state)
        .async_op("devices_share_chat", devices_share_chat)
        .async_op("devices_move_profile", devices_move_profile)
        .async_op("devices_projects_refresh", devices_projects_refresh)
        .async_op("devices_project_create", devices_project_create)
        .async_op("devices_project_set", devices_project_set)
        .async_op("devices_submission_action", devices_submission_action)
        .async_op("devices_item_links", devices_item_links)
        .async_op("devices_item_links_for_item", devices_item_links_for_item)
        .async_op("devices_attention", devices_attention)
        .async_op("devices_composer_defaults", devices_composer_defaults)
        .async_op("devices_board_connection", devices_board_connection)
        .async_op("devices_board_read", devices_board_read)
        .async_op("devices_board_cancel", devices_board_cancel)
        .blocking("devices_typed_on", OpClass::Blocking, devices_typed_on)
        .async_op("devices_file_save", devices_file_save)
        .async_op("devices_file_open", devices_file_open)
        .async_op("devices_forward_offer", devices_forward_offer)
        .async_op("devices_forward_open", devices_forward_open)
        .async_op("devices_computer", devices_computer)
        .async_op("devices_browser", devices_browser)
        .blocking("devices_forwards", OpClass::Blocking, devices_forwards)
        .blocking(
            "devices_forward_close",
            OpClass::Blocking,
            devices_forward_close,
        )
        .blocking(
            "devices_forwards_hosted",
            OpClass::Blocking,
            devices_forwards_hosted,
        )
        .blocking(
            "devices_forward_hosted_stop",
            OpClass::Blocking,
            devices_forward_hosted_stop,
        )
        .async_op("devices_forwards_report", devices_forwards_report)
        .async_op("devices_move_check", devices_move_check)
        .async_op("devices_move_chat", devices_move_chat)
        .blocking("devices_moves", OpClass::Blocking, devices_moves);
}

fn fail(e: DeviceError) -> ApiError {
    match e {
        DeviceError::Bad(m) => ApiError::bad_args(m),
        DeviceError::Db(m) => ApiError::internal(m),
    }
}

fn get(ctx: &OpCtx, _args: Value) -> Result<Value, ApiError> {
    let db = ctx.services.need::<Database>()?;
    let (uid, name) = db
        .write(identity::ensure)
        .map_err(|e| ApiError::internal(e.to_string()))?;
    Ok(json!({ "uid": uid, "name": name }))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RenameArgs {
    name: String,
}

fn rename(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    let a: RenameArgs =
        serde_json::from_value(args).map_err(|e| ApiError::bad_args(e.to_string()))?;
    let db = ctx.services.need::<Database>()?;
    let (uid, name) = db.write(|tx| identity::rename(tx, &a.name)).map_err(fail)?;
    ctx.events.emit(AppEvent::new("device_changed"));
    Ok(json!({ "uid": uid, "name": name }))
}

// ---------------------------------------------------------------------------------------------
// The household's devices and their chats
// ---------------------------------------------------------------------------------------------

fn mirror_of(ctx: &OpCtx) -> Option<Mirror> {
    ctx.services.get::<MirrorSlot>().and_then(|s| s.get())
}

fn no_hub() -> ApiError {
    ApiError::new("offline", "This PC is not connected to a household hub.")
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NoArgs {}

/// `devices_list`: every device of the household (this one first) with how it reads right now:
/// `state` is `live`, `readonly`, `offline` or `reconnecting`.
fn devices_list(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    serde_json::from_value::<NoArgs>(if args.is_null() { json!({}) } else { args })
        .map_err(|e| ApiError::bad_args(e.to_string()))?;
    let db = ctx.services.need::<Database>()?;
    let up = mirror_of(ctx).is_some_and(|m| m.line_is_up());
    db.snapshot(|tx| mirror::devices_view(tx, up))
        .map_err(|e| ApiError::internal(e.to_string()))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ChatsArgs {
    /// The device whose chats show, or `all` for every device held on this PC.
    device_uid: String,
    /// The profile whose chats show (its own and those shared with it); none shows every chat.
    #[serde(default)]
    profile_id: Option<String>,
    /// Widen the copy past the profile: `any` shows every person's chat; a person id shows
    /// that person's. Absent keeps the profile's own view.
    #[serde(default)]
    who: Option<String>,
    #[serde(default)]
    archived: Option<bool>,
    #[serde(default)]
    offset: Option<usize>,
    #[serde(default)]
    limit: Option<usize>,
}

/// A `deviceUid` naming every device this PC holds a copy of, instead of one.
const ALL_DEVICES: &str = "all";

/// The most chats one `devices_chats` page carries.
const MAX_CHATS_PAGE: usize = 200;

fn project_rows(conn: &Connection) -> rusqlite::Result<Vec<Value>> {
    let mut q =
        conn.prepare("SELECT id, name, COALESCE(color, ''), kind FROM projects ORDER BY name")?;
    let rows = q.query_map([], |r| {
        Ok(json!({
            "id": r.get::<_, String>(0)?,
            "name": r.get::<_, String>(1)?,
            "colour": r.get::<_, String>(2)?,
            "kind": r.get::<_, String>(3)?,
        }))
    })?;
    rows.collect()
}

/// `devices_chats`: a page of a device's chats for a profile. This device's own come from the
/// chats table; another's from this PC's copy of them. `deviceUid: "all"` and `who: "any"` (or a
/// person id) are the sidebar's widened views over the copy: the copy always holds everything,
/// the view only picks what shows. `all` files each chat under this PC's project when this PC has
/// it too, and lists only the projects it has not.
fn devices_chats(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    let a: ChatsArgs =
        serde_json::from_value(args).map_err(|e| ApiError::bad_args(e.to_string()))?;
    let db = ctx.services.need::<Database>()?;
    let archived = a.archived.unwrap_or(false);
    let rev = ctx.services.get::<Clock>().map_or(0, |c| c.current());
    let (all, projects) = db
        .snapshot(|tx| {
            let this = identity::self_uid(tx).unwrap_or_default();
            if a.device_uid == this {
                let mut chats: Vec<_> = helm_chats::store::list_for_devices(tx, rev, None, 5000)?
                    .into_iter()
                    .filter(|c| c.archived == archived)
                    .filter(|c| match a.profile_id.as_deref() {
                        Some(p) => c.profile_id == p || c.shared_with.iter().any(|s| s == p),
                        None => true,
                    })
                    .collect();
                chats.sort_by_key(|c| std::cmp::Reverse(c.last_activity_at));
                let chats = chats
                    .iter()
                    .map(|c| serde_json::to_value(c).unwrap_or(Value::Null))
                    .collect::<Vec<_>>();
                Ok::<_, rusqlite::Error>((chats, project_rows(tx)?))
            } else {
                // The copy holds every chat of every device; the view only chooses what shows.
                let mut view = mirror::ChatView::for_profile(tx, a.profile_id.as_deref())?;
                match a.who.as_deref() {
                    Some("any") => view.who = mirror::WhoFilter::Any,
                    Some(p) if !p.trim().is_empty() => {
                        view.who = mirror::WhoFilter::Person(p.trim().to_owned())
                    }
                    _ => {}
                }
                let all_devices = a.device_uid == ALL_DEVICES;
                view.device = (!all_devices).then(|| a.device_uid.clone());
                let mut chats = mirror::chats_for_view(tx, &view, archived)?;
                if !all_devices {
                    return Ok((chats, mirror::mirror_projects(tx, &a.device_uid)?));
                }
                let joined = JoinedProjects::load(tx)?;
                for c in &mut chats {
                    mirror::file_under_shown(c, &joined);
                }
                Ok((chats, mirror::projects_elsewhere(tx, &joined)?))
            }
        })
        .map_err(|e| ApiError::internal(e.to_string()))?;
    let offset = a.offset.unwrap_or(0);
    let limit = a.limit.unwrap_or(50).clamp(1, MAX_CHATS_PAGE);
    let total = all.len();
    let chats: Vec<Value> = all.into_iter().skip(offset).take(limit).collect();
    Ok(json!({
        "chats": chats,
        "projects": projects,
        "more": offset + chats.len() < total,
    }))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CreateChatArgs {
    device_uid: String,
    project_id: String,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    effort: Option<String>,
}

/// The hub person of the profile the sidebar shows (the home profile when it shows all).
fn active_person(conn: &Connection) -> Option<String> {
    let active = helm_core::prefs::read(conn, "activeProfile")
        .and_then(|v| v.as_str().map(str::to_owned))
        .filter(|s| s != "all");
    let profile: String = match active {
        Some(id) => id,
        None => conn
            .query_row("SELECT id FROM profiles WHERE is_home = 1", [], |r| {
                r.get(0)
            })
            .optional()
            .ok()
            .flatten()?,
    };
    conn.query_row(
        "SELECT hub_person_id FROM profiles WHERE id = ?1",
        [profile],
        |r| r.get::<_, Option<String>>(0),
    )
    .optional()
    .ok()
    .flatten()
    .flatten()
}

/// `devices_create_chat`: start a chat on another device for the active profile's person, and
/// open it here. Uses that device's projects and models.
async fn devices_create_chat(ctx: OpCtx, args: Value) -> Result<Value, ApiError> {
    let a: CreateChatArgs =
        serde_json::from_value(args).map_err(|e| ApiError::bad_args(e.to_string()))?;
    let db = ctx.services.need::<Database>()?;
    let mirror = mirror_of(&ctx).ok_or_else(no_hub)?;
    if a.device_uid == mirror.inner.self_uid {
        return Err(ApiError::bad_args(
            "That is this PC: start the chat the usual way.",
        ));
    }
    let person = db
        .snapshot(|tx| Ok::<_, rusqlite::Error>(active_person(tx)))
        .map_err(|e| ApiError::internal(e.to_string()))?
        .ok_or_else(|| {
            ApiError::new(
                "refused",
                "This profile isn't set up on the hub yet; try again in a moment.",
            )
        })?;
    let id = mirror
        .create_chat(
            &a.device_uid,
            NewChat {
                person_id: &person,
                project_id: &a.project_id,
                model: a.model,
                effort: a.effort,
                title: None,
                muted: None,
            },
        )
        .await?;
    Ok(json!({ "chatId": id }))
}

/// The person the sidebar acts as, or a refusal in words.
fn acting_person_here(ctx: &OpCtx) -> Result<String, ApiError> {
    let db = ctx.services.need::<Database>()?;
    db.snapshot(|tx| Ok::<_, rusqlite::Error>(active_person(tx)))
        .map_err(|e| ApiError::internal(e.to_string()))?
        .ok_or_else(|| {
            ApiError::new(
                "refused",
                "This profile isn't set up on the hub yet; try again in a moment.",
            )
        })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct DeviceArgs {
    device_uid: String,
}

/// `devices_projects_refresh`: ask a device for its projects again and answer with them as
/// `devices_chats` lists them. A device says its projects only when this PC connects to it, so
/// the new-chat page asks when it opens.
async fn devices_projects_refresh(ctx: OpCtx, args: Value) -> Result<Value, ApiError> {
    let a: DeviceArgs =
        serde_json::from_value(args).map_err(|e| ApiError::bad_args(e.to_string()))?;
    let mirror = mirror_of(&ctx).ok_or_else(no_hub)?;
    mirror.refresh_projects(&a.device_uid).await?;
    let db = ctx.services.need::<Database>()?;
    let projects = db
        .snapshot(|tx| mirror::mirror_projects(tx, &a.device_uid))
        .map_err(|e| ApiError::internal(e.to_string()))?;
    Ok(json!({ "chats": [], "projects": projects, "more": false }))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ProjectCreateOpArgs {
    device_uid: String,
    title: String,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    folder_project_id: Option<String>,
}

/// `devices_project_create`: make a project on another device for the active profile's person.
/// The device makes a board when it has a task board connected and a folder when it has not.
async fn devices_project_create(ctx: OpCtx, args: Value) -> Result<Value, ApiError> {
    let a: ProjectCreateOpArgs =
        serde_json::from_value(args).map_err(|e| ApiError::bad_args(e.to_string()))?;
    let mirror = mirror_of(&ctx).ok_or_else(no_hub)?;
    let person = acting_person_here(&ctx)?;
    mirror
        .project_create(
            &a.device_uid,
            &person,
            &a.title,
            a.description,
            a.folder_project_id,
        )
        .await
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ProjectSetOpArgs {
    device_uid: String,
    project_id: String,
    #[serde(default)]
    pinned: Option<bool>,
    #[serde(default)]
    folder_project_id: Option<String>,
}

/// `devices_project_set`: pin a project of another device, or give its board a folder.
async fn devices_project_set(ctx: OpCtx, args: Value) -> Result<Value, ApiError> {
    let a: ProjectSetOpArgs =
        serde_json::from_value(args).map_err(|e| ApiError::bad_args(e.to_string()))?;
    let mirror = mirror_of(&ctx).ok_or_else(no_hub)?;
    let person = acting_person_here(&ctx)?;
    mirror
        .project_set(
            &a.device_uid,
            &person,
            &a.project_id,
            a.pinned,
            a.folder_project_id,
        )
        .await?;
    Ok(json!({}))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct OpenChatArgs {
    chat_id: String,
}

/// `devices_open_chat`: listen to a mirrored chat (its rows arrive as events), waiting for the
/// first of them. Reading the copy needs no call; an offline device answers at once with nothing
/// to wait for.
async fn devices_open_chat(ctx: OpCtx, args: Value) -> Result<Value, ApiError> {
    let a: OpenChatArgs =
        serde_json::from_value(args).map_err(|e| ApiError::bad_args(e.to_string()))?;
    let mirror = mirror_of(&ctx).ok_or_else(no_hub)?;
    mirror
        .open_chat(&a.chat_id)
        .await
        .map_err(|e| ApiError::new(&e.code, e.message))?;
    Ok(json!({}))
}

// ---------------------------------------------------------------------------------------------
// Attachments for a chat that runs on another device
// ---------------------------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct AttachArgs {
    chat_id: String,
    /// `image`, `file` or `text`.
    kind: String,
    name: String,
    /// The image's mime type and bytes, base64 (an image).
    #[serde(default)]
    mime: Option<String>,
    #[serde(default)]
    data: Option<String>,
    /// The file's path on this PC (a file): it is read when the message goes, not now.
    #[serde(default)]
    path: Option<String>,
    /// The words themselves (a text): saved here under the id, sent as a plain-text file.
    #[serde(default)]
    text: Option<String>,
}

/// `devices_discard`: take back one staged attachment of a chat that runs on another device,
/// the row and, for a picture or a pasted text, the file saved here.
fn devices_discard(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase", deny_unknown_fields)]
    struct Args {
        chat_id: String,
        attachment_id: String,
    }
    let a: Args = serde_json::from_value(args).map_err(|e| ApiError::bad_args(e.to_string()))?;
    let db = ctx.services.need::<Database>()?;
    let dir = mirror::staged_dir(db.path());
    let staged = db
        .write(|tx| {
            let row: Option<(String, String)> = tx
                .query_row(
                    "SELECT kind, target FROM mirror_attachments WHERE id = ?1 AND chat_id = ?2",
                    [&a.attachment_id, &a.chat_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            tx.execute(
                "DELETE FROM mirror_attachments WHERE id = ?1 AND chat_id = ?2",
                [&a.attachment_id, &a.chat_id],
            )?;
            Ok::<_, rusqlite::Error>(row)
        })
        .map_err(|e| ApiError::internal(e.to_string()))?;
    if let Some((kind, target)) = staged {
        if kind == "image" || kind == "text" {
            let _ = std::fs::remove_file(dir.join(target));
        }
    }
    Ok(json!({}))
}

/// Save words as a plain-text file staged here for a send to another PC.
fn stage_text(
    db: &Database,
    id: &str,
    chat_id: &str,
    name: &str,
    bytes: &[u8],
) -> Result<(), ApiError> {
    let dir = mirror::staged_dir(db.path());
    helm_core::privfs::create_private_dir_all(&dir)
        .map_err(|_| ApiError::internal("The staged folder could not be made."))?;
    std::fs::write(dir.join(id), bytes)
        .map_err(|_| ApiError::internal("The text could not be staged."))?;
    let spec = Staged {
        id,
        chat_id,
        kind: "text",
        name,
        mime: "text/plain",
        target: id,
        bytes: bytes.len() as i64,
    };
    stage_row(db, &spec).inspect_err(|_| {
        let _ = std::fs::remove_file(dir.join(id));
    })
}

/// `devices_attach`: stage an image or a file on this PC for the next message to a chat that
/// runs on another device. The composer uses this instead of the chats' own `attachment_put`,
/// which only knows chats that run here. Answers `{attachmentId}`; the send names it.
async fn devices_attach(ctx: OpCtx, args: Value) -> Result<Value, ApiError> {
    let a: AttachArgs =
        serde_json::from_value(args).map_err(|e| ApiError::bad_args(e.to_string()))?;
    let db = ctx.services.need::<Database>()?;
    let id = uuid::Uuid::new_v4().to_string();
    match a.kind.as_str() {
        "image" => {
            let data = a
                .data
                .ok_or_else(|| ApiError::bad_args("An image comes with its bytes."))?;
            // Base64 is about 4/3 of the bytes: refuse an oversized payload before decoding it.
            if data.len() > helm_chats::attachments::MAX_IMAGE_BYTES / 3 * 4 + 8 {
                return Err(ApiError::new("too_large", "An image can be at most 25 MB."));
            }
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(data.as_bytes())
                .map_err(|_| ApiError::bad_args("bytes must be base64."))?;
            let dir = mirror::staged_dir(db.path());
            // The same checks as a local attachment: mime, size, pixels, stillness. The file
            // is written now, under a fresh id, and stays until the send has gone through.
            let staged = match helm_chats::attachments::stage_image(
                &dir,
                &a.name,
                a.mime.as_deref().unwrap_or(""),
                &bytes,
            ) {
                Ok(s) => s,
                Err(r) => return Err(ApiError::from(r)),
            };
            let spec = Staged {
                id: &staged.id,
                chat_id: &a.chat_id,
                kind: "image",
                name: &staged.name,
                mime: &staged.mime,
                target: &staged.id,
                bytes: bytes.len() as i64,
            };
            match stage_row(&db, &spec) {
                Ok(()) => Ok(json!({ "attachmentId": staged.id })),
                Err(e) => {
                    // No row: the file would be left behind with nothing to name it.
                    let _ = std::fs::remove_file(dir.join(&staged.id));
                    Err(e)
                }
            }
        }
        "file" => {
            let path = a
                .path
                .ok_or_else(|| ApiError::bad_args("A file comes with its path on this PC."))?;
            let meta = std::fs::metadata(&path)
                .map_err(|_| ApiError::new("not_found", "That file is not on this PC."))?;
            if !meta.is_file() {
                return Err(ApiError::bad_args("Only files can be attached."));
            }
            if meta.len() > helm_chats::attachments::MAX_FILE_BYTES as u64 {
                return Err(ApiError::new("too_large", "A file can be at most 25 MB."));
            }
            // A file that holds a share link crosses as a copy without it.
            let clean = ctx
                .services
                .get::<ChatRuntime>()
                .and_then(|rt| rt.catch_file_links(&a.chat_id, &std::fs::read(&path).ok()?));
            if let Some(clean) = clean {
                stage_text(&db, &id, &a.chat_id, &a.name, &clean)?;
                return Ok(json!({ "attachmentId": id }));
            }
            let spec = Staged {
                id: &id,
                chat_id: &a.chat_id,
                kind: "file",
                name: &a.name,
                mime: "",
                target: &path,
                bytes: meta.len() as i64,
            };
            stage_row(&db, &spec)?;
            Ok(json!({ "attachmentId": id }))
        }
        "text" => {
            // A long paste on a chat that runs elsewhere: the words become a plain-text file
            // staged here, exactly what the composer's long-paste path does for a local chat.
            let text = a
                .text
                .ok_or_else(|| ApiError::bad_args("A text comes with its words."))?;
            if text.len() > helm_chats::attachments::MAX_FILE_BYTES {
                return Err(ApiError::new("too_large", "A file can be at most 25 MB."));
            }
            stage_text(&db, &id, &a.chat_id, &a.name, text.as_bytes())?;
            Ok(json!({ "attachmentId": id }))
        }
        "chat" => {
            // A pointer at another chat: nothing to carry, the send writes its link.
            let target = a
                .text
                .filter(|t| uuid::Uuid::parse_str(t).is_ok())
                .ok_or_else(|| ApiError::bad_args("A chat reference names the chat's id."))?;
            if target == a.chat_id {
                return Err(ApiError::bad_args("A chat cannot reference itself."));
            }
            let title = db
                .snapshot(|tx| {
                    let here: Option<String> = tx
                        .query_row("SELECT title FROM chats WHERE id = ?1", [&target], |r| {
                            r.get(0)
                        })
                        .optional()
                        .unwrap_or(None);
                    Ok::<_, rusqlite::Error>(here.or_else(|| {
                        mirror::chat_value(tx, &target)
                            .ok()
                            .flatten()
                            .and_then(|c| c["title"].as_str().map(str::to_owned))
                    }))
                })
                .map_err(|e| ApiError::internal(e.to_string()))?
                .ok_or_else(|| ApiError::new("not_found", "That chat no longer exists."))?;
            let spec = Staged {
                id: &id,
                chat_id: &a.chat_id,
                kind: "chat",
                name: &title,
                mime: "",
                target: &target,
                bytes: 0,
            };
            stage_row(&db, &spec)?;
            Ok(json!({ "attachmentId": id, "name": title }))
        }
        other => Err(ApiError::bad_args(format!(
            "kind must be image, file, text or chat, not {other}."
        ))),
    }
}

/// One attachment checked and ready to record for a mirrored chat.
struct Staged<'a> {
    id: &'a str,
    chat_id: &'a str,
    kind: &'a str,
    name: &'a str,
    mime: &'a str,
    /// A name in this PC's staged folder (picture) or the file's own path (file).
    target: &'a str,
    bytes: i64,
}

/// Record one staged attachment for a chat that is a copy of another device's. Only mirrored
/// chats take one; a chat keeps at most the send limit of them waiting.
fn stage_row(db: &Database, s: &Staged<'_>) -> Result<(), ApiError> {
    let (chat_id, id, kind, name, mime, target, bytes) =
        (s.chat_id, s.id, s.kind, s.name, s.mime, s.target, s.bytes);
    db.write(|tx| {
        let mirrored: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM mirror_chats WHERE chat_id = ?1)",
            [chat_id],
            |r| r.get(0),
        )?;
        if !mirrored {
            return Ok(Err(ApiError::new(
                "not_found",
                "That chat does not run on another device of this household.",
            )));
        }
        let waiting: i64 = tx.query_row(
            "SELECT count(*) FROM mirror_attachments WHERE chat_id = ?1",
            [chat_id],
            |r| r.get(0),
        )?;
        if waiting >= helm_chats::attachments::MAX_PER_MESSAGE as i64 {
            return Ok(Err(ApiError::new(
                "refused",
                "A message can carry at most 20 attachments.",
            )));
        }
        tx.execute(
            "INSERT INTO mirror_attachments(id, chat_id, kind, name, mime, target, bytes, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            rusqlite::params![id, chat_id, kind, name, mime, target, bytes, helm_core::now_ms()],
        )?;
        Ok(Ok(()))
    })
    .map_err(|e: rusqlite::Error| ApiError::internal(e.to_string()))?
}

// ---------------------------------------------------------------------------------------------
// Allow cards of a chat that runs on another device
// ---------------------------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ConsentIdArgs {
    chat_id: String,
}

/// `devices_consent_list`: the Allow cards waiting on a mirrored chat, as this PC last heard them
/// from the device that runs it. The window re-reads this on each `consent` event, exactly as it
/// does for a chat that runs here.
fn devices_consent_list(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    let a: ConsentIdArgs =
        serde_json::from_value(args).map_err(|e| ApiError::bad_args(e.to_string()))?;
    let db = ctx.services.need::<Database>()?;
    let cards = db
        .snapshot(|tx| {
            let stored: Option<String> = tx
                .query_row(
                    "SELECT consent FROM mirror_chats WHERE chat_id = ?1",
                    [&a.chat_id],
                    |r| r.get(0),
                )
                .optional()?;
            Ok::<_, rusqlite::Error>(match stored {
                Some(s) => serde_json::from_str::<Value>(&s)
                    .ok()
                    .filter(Value::is_array)
                    .unwrap_or_else(|| json!([])),
                None => json!([]),
            })
        })
        .map_err(|e: rusqlite::Error| ApiError::internal(e.to_string()))?;
    Ok(json!({ "pending": cards }))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ConsentDecideLocalArgs {
    chat_id: String,
    request_id: String,
    decision: String,
    #[serde(default)]
    grant_minutes: Option<i64>,
    #[serde(default)]
    note: Option<String>,
}

/// `devices_consent_decide`: answer an Allow card of a chat that runs on another device. The
/// store on that PC decides by compare-and-set, so the first answer on any device wins; the
/// device then pushes the closed card to every PC holding the chat.
async fn devices_consent_decide(ctx: OpCtx, args: Value) -> Result<Value, ApiError> {
    let a: ConsentDecideLocalArgs =
        serde_json::from_value(args).map_err(|e| ApiError::bad_args(e.to_string()))?;
    if !matches!(a.decision.as_str(), "allow" | "deny") {
        return Err(ApiError::bad_args("A decision is allow or deny."));
    }
    let mirror = mirror_of(&ctx).ok_or_else(no_hub)?;
    mirror
        .consent_decide(
            &a.chat_id,
            &a.request_id,
            &a.decision,
            a.grant_minutes,
            a.note,
        )
        .await?;
    Ok(json!({}))
}

/// `devices_consent_state`: ask the device that runs a mirrored chat where its Allow requests
/// stand, so a tool row on the copy can say Allowed or Refused as one does on a local chat.
async fn devices_consent_state(ctx: OpCtx, args: Value) -> Result<Value, ApiError> {
    let a: ConsentIdArgs =
        serde_json::from_value(args).map_err(|e| ApiError::bad_args(e.to_string()))?;
    let mirror = mirror_of(&ctx).ok_or_else(no_hub)?;
    mirror.consent_states(&a.chat_id).await
}

// ---------------------------------------------------------------------------------------------
// Sharing and profile moves for a chat that runs on another device
// ---------------------------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ShareChatArgs {
    chat_id: String,
    /// One of the hub people the device announced in its hello.
    person_id: String,
    shared: bool,
}

/// `devices_share_chat`: show a mirrored chat to one more person on the PC that runs it, or
/// stop. The other chat menus cross the wire through the intercepted local ops; the sharing ops
/// name a list of chats, not one, so they need an op of their own here.
async fn devices_share_chat(ctx: OpCtx, args: Value) -> Result<Value, ApiError> {
    let a: ShareChatArgs =
        serde_json::from_value(args).map_err(|e| ApiError::bad_args(e.to_string()))?;
    let mirror = mirror_of(&ctx).ok_or_else(no_hub)?;
    mirror
        .share_chat(&a.chat_id, &a.person_id, a.shared)
        .await?;
    Ok(json!({}))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct MoveProfileArgs {
    chat_id: String,
    /// One of the profiles the device listed in its hello.
    profile_id: String,
}

/// `devices_move_profile`: hand a mirrored chat to one of the profiles on the PC that runs it.
async fn devices_move_profile(ctx: OpCtx, args: Value) -> Result<Value, ApiError> {
    let a: MoveProfileArgs =
        serde_json::from_value(args).map_err(|e| ApiError::bad_args(e.to_string()))?;
    let mirror = mirror_of(&ctx).ok_or_else(no_hub)?;
    mirror
        .move_profile(&a.chat_id, &a.profile_id)
        .await
        .inspect_err(|e| log::warn!("devices: chat {} was not moved: {e:?}", a.chat_id))?;
    Ok(json!({}))
}

// ---------------------------------------------------------------------------------------------
// Queue actions and sidebar reads for chats that run on other devices
// ---------------------------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SubmissionActionArgs {
    chat_id: String,
    submission_id: String,
    /// `withdraw` or `recover`.
    action: String,
}

/// `devices_submission_action`: withdraw or recover one queued message of a chat that runs on
/// another PC. The queue lives there; the change comes back through the copy's `pending` feed.
async fn devices_submission_action(ctx: OpCtx, args: Value) -> Result<Value, ApiError> {
    let a: SubmissionActionArgs =
        serde_json::from_value(args).map_err(|e| ApiError::bad_args(e.to_string()))?;
    if !matches!(a.action.as_str(), "withdraw" | "recover") {
        return Err(ApiError::bad_args("An action is withdraw or recover."));
    }
    let mirror = mirror_of(&ctx).ok_or_else(no_hub)?;
    mirror
        .submission_action(&a.chat_id, &a.submission_id, &a.action)
        .await?;
    Ok(json!({}))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ChatIdsListArgs {
    chat_ids: Vec<String>,
}

fn parse_chat_ids(args: Value) -> Result<Vec<String>, ApiError> {
    let a: ChatIdsListArgs =
        serde_json::from_value(args).map_err(|e| ApiError::bad_args(e.to_string()))?;
    if a.chat_ids.len() > 500 {
        return Err(ApiError::bad_args("Ask for at most 500 chats."));
    }
    Ok(a.chat_ids)
}

/// `devices_item_links`: the board-item links of named mirrored chats, read from the PCs that
/// run them. The answer is the same shape as the local `item_links_for_chats`, so the sidebar
/// cannot tell a mirror chat's links from its own.
async fn devices_item_links(ctx: OpCtx, args: Value) -> Result<Value, ApiError> {
    let ids = parse_chat_ids(args)?;
    let mirror = mirror_of(&ctx).ok_or_else(no_hub)?;
    mirror.item_links(&ids).await
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ItemLinksForItemArgs {
    item_id: String,
}

/// `devices_item_links_for_item`: the chats on other PCs linked to one board item, for its page.
async fn devices_item_links_for_item(ctx: OpCtx, args: Value) -> Result<Value, ApiError> {
    let a: ItemLinksForItemArgs =
        serde_json::from_value(args).map_err(|e| ApiError::bad_args(e.to_string()))?;
    let mirror = mirror_of(&ctx).ok_or_else(no_hub)?;
    mirror.item_links_for_item(&a.item_id).await
}

/// `devices_attention`: the needs-you and idle-check flag rows of named mirrored chats, read
/// from the PCs that run them, so a copy gets the same markers a local chat shows.
async fn devices_attention(ctx: OpCtx, args: Value) -> Result<Value, ApiError> {
    let ids = parse_chat_ids(args)?;
    let mirror = mirror_of(&ctx).ok_or_else(no_hub)?;
    mirror.attention_rows(&ids).await
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ComposerDefaultsArgs {
    chat_id: String,
    /// Absent reads the device's new-chat model/effort/reply-length; present saves them.
    #[serde(default)]
    patch: Option<Value>,
}

/// `devices_composer_defaults`: the reply-length follow and the "make default" of the model
/// picker, for a chat that runs on another PC — read or saved on the PC that runs the chat.
async fn devices_composer_defaults(ctx: OpCtx, args: Value) -> Result<Value, ApiError> {
    let a: ComposerDefaultsArgs =
        serde_json::from_value(args).map_err(|e| ApiError::bad_args(e.to_string()))?;
    let mirror = mirror_of(&ctx).ok_or_else(no_hub)?;
    if let Some(patch) = &a.patch {
        // Only the three fields the picker owns; anything else is refused at the wire.
        let allowed = matches!(
            patch.as_object().map(|m| {
                m.keys()
                    .all(|k| matches!(k.as_str(), "model" | "effort" | "responseVerbosity"))
            }),
            Some(true)
        );
        if !allowed {
            return Err(ApiError::bad_args(
                "The defaults are the model, the effort and the reply length.",
            ));
        }
    }
    mirror.composer_defaults(&a.chat_id, a.patch.as_ref()).await
}

// ---------------------------------------------------------------------------------------------
// The task board of the PC that runs a mirrored chat
// ---------------------------------------------------------------------------------------------

/// The chat a board call names, and what is left of the args. The board's own read parameters
/// pass through untouched: the device that runs the chat answers with its own board op, and its
/// address and token never come across.
fn split_board_args(args: Value) -> Result<(String, Value), ApiError> {
    let mut args = args;
    let map = args
        .as_object_mut()
        .ok_or_else(|| ApiError::bad_args("The board call names a chat."))?;
    let chat_id = match map.remove("chatId") {
        Some(Value::String(s)) if !s.trim().is_empty() => s,
        _ => return Err(ApiError::bad_args("The board call names a chat.")),
    };
    Ok((chat_id, Value::Object(map.clone())))
}

/// `devices_pages`: the pages pinned on the other PCs of the household, the acting person's own
/// first, one entry per PC: `{devices: [{deviceUid, name, pages, problem?}]}`. A PC that is
/// offline, or has its switch off, answers with a `problem` in words and no pages.
async fn devices_pages(ctx: OpCtx, args: Value) -> Result<Value, ApiError> {
    serde_json::from_value::<NoArgs>(if args.is_null() { json!({}) } else { args })
        .map_err(|e| ApiError::bad_args(e.to_string()))?;
    let mirror = mirror_of(&ctx).ok_or_else(no_hub)?;
    let db = ctx.services.need::<Database>()?;
    // With no hub person to act as yet there is nothing to ask.
    let Ok(person) = mirror.acting_now() else {
        return Ok(json!({ "devices": [] }));
    };
    let peers = db
        .snapshot(|tx| mirror::load_devices(tx))
        .map_err(|e| ApiError::internal(e.to_string()))?;
    let mut asks = Vec::new();
    for d in peers.into_iter().filter(|d| !d.is_self) {
        let (m, person) = (mirror.clone(), person.clone());
        asks.push(tokio::spawn(async move {
            let (pages, problem) = match m.pages_on(&d.uid, &person).await {
                Ok(v) => (v["pages"].clone(), Value::Null),
                Err(e) => (json!([]), json!({ "code": e.code, "message": e.message })),
            };
            json!({ "deviceUid": d.uid, "name": d.name, "pages": pages, "problem": problem })
        }));
    }
    let mut devices = Vec::new();
    for a in asks {
        if let Ok(v) = a.await {
            devices.push(v);
        }
    }
    Ok(json!({ "devices": devices }))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PageOpenArgs {
    #[serde(default)]
    device_uid: Option<String>,
    #[serde(default)]
    page_id: Option<String>,
    #[serde(default)]
    chat_id: Option<String>,
    #[serde(default)]
    path: Option<String>,
}

/// `devices_page_open`: a page held on another PC, brought across and opened in a session here.
/// It is a pinned page (`deviceUid`, `pageId`) or an HTML file of a chat that runs there
/// (`chatId`, `path`). Answers as `page_open` does (the session to load, its saved state, its
/// pin there), so the page frame runs it the same way. The page's saved state is kept on this PC
/// under the device and the pin or file. A pin's messages go to the chat it names, and its
/// network follows the pin: the decision lives on the PC that owns the page. A file is not
/// pinned, so it runs offline.
async fn devices_page_open(ctx: OpCtx, args: Value) -> Result<Value, ApiError> {
    let a: PageOpenArgs =
        serde_json::from_value(args).map_err(|e| ApiError::bad_args(e.to_string()))?;
    let mirror = mirror_of(&ctx).ok_or_else(no_hub)?;
    let db = ctx.services.need::<Database>()?;
    let server = ctx.services.need::<helm_pages::PageServer>()?;
    let (key, shown, b) = match (a.device_uid, a.page_id, a.chat_id, a.path) {
        (Some(device), Some(page), None, None) => {
            let person = mirror.acting_now()?;
            let b = mirror
                .page_bundle(&device, &person, &json!({ "pageId": page }))
                .await?;
            let shown = b.pin["path"].as_str().unwrap_or_default().to_owned();
            (format!("remote:{device}:{page}"), shown, b)
        }
        (None, None, Some(chat), Some(path)) => {
            let (device, b) = mirror.file_page_bundle(&chat, &path).await?;
            (format!("remote-file:{device}:{path}"), path, b)
        }
        _ => {
            return Err(ApiError::bad_args(
                "Name a pinned page, or a chat and its file.",
            ))
        }
    };
    let network = b.pin.get("id").and_then(Value::as_str).is_some();
    let opened = server
        .open_bundle(&key, &shown, b.html, b.files, network)
        .map_err(|e| ApiError::new("refused", e.message().to_owned()))?;
    let (state, revision) = db
        .snapshot(|tx| helm_pages::store::state_get(tx, &key))
        .map_err(|e| ApiError::internal(e.to_string()))?;
    let mut out = opened.to_json();
    out["title"] = json!(b.title);
    out["state"] = state;
    out["stateRevision"] = json!(revision);
    out["pins"] = if b.pin.is_null() {
        json!([])
    } else {
        json!([b.pin])
    };
    Ok(out)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct McpListArgs {
    device_uid: String,
}

/// `devices_mcp_list`: the MCP tool servers set up on one other PC, for Settings → MCP's
/// "Copy from another PC": `{servers}`, each secret's value, saved secret id and credential-file
/// path blanked there before it leaves that PC. Any person paired on the hub may ask; an offline PC
/// answers in words.
async fn devices_mcp_list(ctx: OpCtx, args: Value) -> Result<Value, ApiError> {
    let a: McpListArgs =
        serde_json::from_value(args).map_err(|e| ApiError::bad_args(e.to_string()))?;
    let mirror = mirror_of(&ctx).ok_or_else(no_hub)?;
    let person = mirror.acting_now()?;
    mirror.mcp_list(&a.device_uid, &person).await
}

/// `devices_board_connection`: whether the PC that runs a mirrored chat has a task board set
/// up, without its address or token. The Tasks tile shows only when it answers ready.
async fn devices_board_connection(ctx: OpCtx, args: Value) -> Result<Value, ApiError> {
    let (chat_id, _) = split_board_args(args)?;
    let mirror = mirror_of(&ctx).ok_or_else(no_hub)?;
    mirror.board_connection(&chat_id).await
}

/// `devices_board_read`: one read of the task board of the PC that runs a mirrored chat, sent
/// as that PC's own `board_read` and answered the same way, so the Tasks view cannot tell the
/// difference. The `action` and its parameters are the board's own.
async fn devices_board_read(ctx: OpCtx, args: Value) -> Result<Value, ApiError> {
    let (chat_id, params) = split_board_args(args)?;
    if params.get("action").and_then(Value::as_str).is_none() {
        return Err(ApiError::bad_args("The board read names an action."));
    }
    let mirror = mirror_of(&ctx).ok_or_else(no_hub)?;
    mirror.board_read(&chat_id, params).await
}

/// `devices_board_cancel`: stop a board read this PC started, on the PC that runs the chat.
async fn devices_board_cancel(ctx: OpCtx, args: Value) -> Result<Value, ApiError> {
    let (chat_id, mut params) = split_board_args(args)?;
    let Some(request_id) = params
        .as_object_mut()
        .and_then(|m| m.remove("requestId"))
        .and_then(|v| v.as_str().map(str::to_owned))
    else {
        return Err(ApiError::bad_args("The cancel names a request."));
    };
    let mirror = mirror_of(&ctx).ok_or_else(no_hub)?;
    mirror.board_cancel(&chat_id, &request_id).await
}

// ---------------------------------------------------------------------------------------------
// Where the person is, and files of a chat that runs on another device
// ---------------------------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct TypedOnArgs {
    chat_id: String,
}

/// `devices_typed_on`: the PC the last message of a chat that runs here was typed on, when that
/// was another device: `{deviceUid, name, at}`, or `null` when it was typed on this PC or nothing
/// is known.
fn devices_typed_on(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    let a: TypedOnArgs =
        serde_json::from_value(args).map_err(|e| ApiError::bad_args(e.to_string()))?;
    let typed = ctx
        .services
        .get::<crate::EventTap>()
        .and_then(|t| t.service())
        .and_then(|s| s.typed_on(&a.chat_id));
    Ok(serde_json::to_value(typed).unwrap_or(Value::Null))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct FileSaveArgs {
    chat_id: String,
    /// The file on the PC that runs the chat, inside the chat's project folder there.
    path: String,
}

/// `devices_file_save`: a copy of one file of a chat that runs on another device, saved on this
/// PC where the person chooses: `{path}`, or `{path: null}` when the dialog is cancelled. The
/// file comes across in chunks, at most 64 MiB, and only from inside the chat's project folder.
async fn devices_file_save(ctx: OpCtx, args: Value) -> Result<Value, ApiError> {
    let a: FileSaveArgs =
        serde_json::from_value(args).map_err(|e| ApiError::bad_args(e.to_string()))?;
    let mirror = mirror_of(&ctx).ok_or_else(no_hub)?;
    if mirror.owner(&a.chat_id).is_none() {
        return Err(ApiError::new(
            "not_found",
            "That chat does not run on another device of this household.",
        ));
    }
    let saver = ctx
        .services
        .get::<helm_chats::output_save::FileSaver>()
        .ok_or_else(|| ApiError::new("unavailable", "Saving is not available here."))?;
    let blob = mirror
        .read_blob(
            &a.chat_id,
            json!({ "file": a.path }),
            crate::wire::MAX_BLOB_BYTES,
        )
        .await?;
    let name = if blob.name.is_empty() {
        "file".to_owned()
    } else {
        blob.name
    };
    helm_chats::remote::save_here(saver, name, blob.bytes).await
}

/// How long a copy brought across to be opened is kept.
const OPENED_COPY_KEPT: std::time::Duration = std::time::Duration::from_secs(24 * 60 * 60);

/// `devices_file_open`: a copy of one file of a chat that runs on another device, opened on this
/// PC in its default app: `null`. The copy goes to a temporary folder and is opened under the
/// same checks as a file of this PC, so a program or script is refused with the reason.
async fn devices_file_open(ctx: OpCtx, args: Value) -> Result<Value, ApiError> {
    let a: FileSaveArgs =
        serde_json::from_value(args).map_err(|e| ApiError::bad_args(e.to_string()))?;
    let mirror = mirror_of(&ctx).ok_or_else(no_hub)?;
    let blob = mirror
        .read_blob(
            &a.chat_id,
            json!({ "file": a.path }),
            crate::wire::MAX_BLOB_BYTES,
        )
        .await?;
    let name = std::path::Path::new(&blob.name)
        .file_name()
        .ok_or_else(|| ApiError::new("refused", "The file arrived without a name."))?
        .to_owned();
    let io = |e: std::io::Error| ApiError::internal(format!("The copy could not be written: {e}"));
    let root = std::env::temp_dir().join("helm-opened-copies");
    drop_old_copies(&root);
    let dir = root.join(uuid::Uuid::new_v4().simple().to_string());
    std::fs::create_dir_all(&dir).map_err(io)?;
    let path = dir.join(name);
    std::fs::write(&path, &blob.bytes).map_err(io)?;
    let decision = helm_panel::handler::check(
        &path.to_string_lossy(),
        &helm_panel::ops::private_roots(&ctx),
        &helm_panel::handler::trusted_roots(),
        &helm_panel::handler::os_lookup,
    )
    .map_err(|r| ApiError::new("refused", r.reason().to_owned()))?;
    helm_panel::handler::open(&decision).map_err(|e| ApiError::internal(e.to_string()))?;
    Ok(Value::Null)
}

/// Removes the copies opened more than a day ago. One still held open stays for next time.
fn drop_old_copies(root: &std::path::Path) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let old = entry
            .metadata()
            .and_then(|m| m.modified())
            .is_ok_and(|at| at.elapsed().is_ok_and(|age| age > OPENED_COPY_KEPT));
        if old {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Ports forwarded between PCs
// ---------------------------------------------------------------------------------------------

fn service_of(ctx: &OpCtx) -> Option<crate::Service> {
    ctx.services
        .get::<crate::EventTap>()
        .and_then(|t| t.service())
}

fn wire(e: crate::wire::WireError) -> ApiError {
    ApiError::new(&e.code, e.message)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct MoveChatArgs {
    chat_id: String,
    /// The PC to move it to, this one included.
    device_uid: String,
    /// The hub person an agent acts for; the window's own person when left out.
    #[serde(default)]
    person: Option<String>,
    /// The chat whose agent asks.
    #[serde(default)]
    by_chat: Option<String>,
}

/// `devices_move_check`: whether the chat can move there now, and where it would open.
async fn devices_move_check(ctx: OpCtx, args: Value) -> Result<Value, ApiError> {
    let a: MoveChatArgs =
        serde_json::from_value(args).map_err(|e| ApiError::bad_args(e.to_string()))?;
    Ok(json!(
        crate::moves::check(&ctx, &a.chat_id, &a.device_uid).await?
    ))
}

/// `devices_move_chat`: move the chat to another PC, or to this one.
async fn devices_move_chat(ctx: OpCtx, args: Value) -> Result<Value, ApiError> {
    let a: MoveChatArgs =
        serde_json::from_value(args).map_err(|e| ApiError::bad_args(e.to_string()))?;
    let person = a.person.as_deref();
    Ok(json!(
        crate::moves::start(&ctx, &a.chat_id, &a.device_uid, person, a.by_chat).await?
    ))
}

/// `devices_moves`: the moves this PC has a part in: `{moves}`.
fn devices_moves(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    serde_json::from_value::<NoArgs>(if args.is_null() { json!({}) } else { args })
        .map_err(|e| ApiError::bad_args(e.to_string()))?;
    let moves = ctx.services.need::<crate::moves::Moves>()?.list();
    Ok(json!({ "moves": moves }))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ForwardArgs {
    chat_id: String,
    port: u16,
    #[serde(default)]
    title: Option<String>,
}

/// The longest title a forward keeps.
const MAX_FORWARD_TITLE: usize = 80;

/// A forward's title as lists show it: one line, at most [`MAX_FORWARD_TITLE`] characters.
fn forward_title(t: Option<String>) -> String {
    t.unwrap_or_default()
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_FORWARD_TITLE)
        .collect::<String>()
        .trim()
        .to_owned()
}

/// A forward as the window lists it: the engine's fields and the name of the PC the port is on.
fn forward_json(mirror: Option<&Mirror>, f: crate::tunnel::ViewInfo) -> Value {
    let name = mirror
        .map(|m| m.device_name(&f.device_uid))
        .unwrap_or_else(|| f.device_uid.clone());
    let mut v = serde_json::to_value(f).unwrap_or_else(|_| json!({}));
    v["deviceName"] = json!(name);
    v
}

/// `devices_forward_offer`: an agent of a chat whose home PC is here offers a port of this PC to
/// the person: `{port, title, typedOn: {deviceUid, name} | null, samePc}`. When their last message
/// came from another PC — their seat — that seat opens the forward when the offer arrives; this
/// checks now what that open would be refused for (the port policy, nothing listening, the switch
/// off), so the agent hears it in words. When they type here nothing needs forwarding.
async fn devices_forward_offer(ctx: OpCtx, args: Value) -> Result<Value, ApiError> {
    let a: ForwardArgs =
        serde_json::from_value(args).map_err(|e| ApiError::bad_args(e.to_string()))?;
    if mirror_of(&ctx).is_some_and(|m| m.owner(&a.chat_id).is_some()) {
        return Err(ApiError::new(
            "refused",
            "That chat runs on another PC; its ports are offered there.",
        ));
    }
    let service = service_of(&ctx);
    let reserved = service
        .as_ref()
        .map(|s| s.reserved_ports())
        .unwrap_or_default();
    crate::tunnel::check_port(a.port, &reserved).map_err(wire)?;
    let typed = service.as_ref().and_then(|s| s.typed_on(&a.chat_id));
    if let Some(s) = &service {
        if typed.is_some() && !s.run_allowed() {
            return Err(ApiError::new(
                "not_allowed",
                "This PC doesn't let other devices use its chats, so its ports can't be opened from another PC. Turn on \"Let other devices use chats on this PC\" first.",
            ));
        }
        s.tunnels().check(a.port, &reserved).await.map_err(wire)?;
    }
    Ok(json!({
        "port": a.port,
        "title": forward_title(a.title),
        "typedOn": typed.as_ref().map(|t| json!({ "deviceUid": t.device_uid, "name": t.name })),
        "samePc": typed.is_none(),
    }))
}

/// `devices_forward_open`: forward a port of the PC that runs a copied chat to this PC's
/// loopback, as `Forward`. The same port of the same PC already forwarded is answered as it is.
async fn devices_forward_open(ctx: OpCtx, args: Value) -> Result<Value, ApiError> {
    let a: ForwardArgs =
        serde_json::from_value(args).map_err(|e| ApiError::bad_args(e.to_string()))?;
    let mirror = mirror_of(&ctx).ok_or_else(no_hub)?;
    let tunnels = service_of(&ctx).ok_or_else(no_hub)?.tunnels();
    let device = mirror.owner(&a.chat_id).ok_or_else(|| {
        ApiError::new(
            "not_found",
            "That chat does not run on another device of this household.",
        )
    })?;
    // The PC there checks again, with its own listeners; this spares a round trip.
    crate::tunnel::check_port(a.port, &[]).map_err(wire)?;
    if let Some(f) = tunnels.viewing(&device, a.port) {
        return Ok(forward_json(Some(&mirror), f));
    }
    let (device, forward_id) = mirror.forward_open(&a.chat_id, a.port).await?;
    let spec = crate::tunnel::ViewSpec {
        host_uid: device.clone(),
        forward_id: forward_id.clone(),
        port: a.port,
        chat_id: a.chat_id,
        title: forward_title(a.title),
    };
    match tunnels.view_start(spec).await {
        Ok(f) => Ok(forward_json(Some(&mirror), f)),
        Err(e) => {
            mirror.forward_close(&device, &forward_id).await;
            Err(wire(e))
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ComputerOpArgs {
    #[serde(default)]
    device: Option<String>,
    #[serde(default)]
    name: Option<String>,
    args: Value,
}

/// `devices_computer`: look at or use a program open on another PC of the household, named by id
/// or by name, as `desktop_act` answers there. `null` when the PC named is this one.
async fn devices_computer(ctx: OpCtx, args: Value) -> Result<Value, ApiError> {
    let a: ComputerOpArgs =
        serde_json::from_value(args).map_err(|e| ApiError::bad_args(e.to_string()))?;
    let mirror = mirror_of(&ctx).ok_or_else(no_hub)?;
    let device = match a.device {
        Some(uid) => uid,
        None => mirror
            .device_named(a.name.as_deref().unwrap_or_default())
            .map_err(|names| {
                ApiError::new(
                    "not_found",
                    format!("No PC has that name. The PCs are: {}.", names.join(", ")),
                )
            })?,
    };
    if device == mirror.inner.self_uid {
        return Ok(Value::Null);
    }
    if a.args["action"] == "type"
        && a.args["text"].as_str().map_or(0, |t| t.chars().count()) > FAR_TEXT
    {
        return Err(ApiError::bad_args(format!(
            "Nothing was typed. On another PC send at most {FAR_TEXT} characters in one call: type the text in pieces, one call after the other."
        )));
    }
    let person = acting_person_here(&ctx)?;
    mirror.computer(&device, person, a.args).await
}

/// The most typed on another PC in one call. At the slowest pace, and with the wait for the person
/// there to pause, it is done before the link gives up on the answer, so no text is reported as
/// uncertain while it is still being typed.
const FAR_TEXT: usize = 600;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct BrowserOpArgs {
    chat_id: String,
    /// The chat's person on the hub; none when its profile is linked to no one.
    #[serde(default)]
    person: Option<String>,
    #[serde(default)]
    device: Option<String>,
    #[serde(default)]
    name: Option<String>,
    args: Value,
}

/// `devices_browser`: one call of another PC's browser server for a chat that runs here, acting
/// as that chat's person: `{pc: {uid, name}, answer}`, `null` when the PC named is this one.
async fn devices_browser(ctx: OpCtx, args: Value) -> Result<Value, ApiError> {
    let a: BrowserOpArgs =
        serde_json::from_value(args).map_err(|e| ApiError::bad_args(e.to_string()))?;
    let mirror = mirror_of(&ctx).ok_or_else(no_hub)?;
    let device = match a.device {
        Some(uid) => uid,
        None => mirror
            .device_named(a.name.as_deref().unwrap_or_default())
            .map_err(|names| {
                ApiError::new(
                    "not_found",
                    format!("No PC has that name. The PCs are: {}.", names.join(", ")),
                )
            })?,
    };
    if device == mirror.inner.self_uid {
        return Ok(Value::Null);
    }
    let name = mirror.device_name(&device);
    let answer = match a.person {
        Some(person) => mirror.browser(&device, person, &a.chat_id, a.args).await,
        None => json!({ "unavailable": "This chat's profile is linked to no one on the hub." }),
    };
    Ok(json!({ "pc": { "uid": device, "name": name }, "answer": answer }))
}

/// `devices_forwards`: every port forwarded to this PC now, oldest first: `{forwards}`.
fn devices_forwards(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    serde_json::from_value::<NoArgs>(if args.is_null() { json!({}) } else { args })
        .map_err(|e| ApiError::bad_args(e.to_string()))?;
    let mirror = mirror_of(ctx);
    let forwards: Vec<Value> = service_of(ctx)
        .map(|s| s.tunnels().forwards())
        .unwrap_or_default()
        .into_iter()
        .map(|f| forward_json(mirror.as_ref(), f))
        .collect();
    Ok(json!({ "forwards": forwards }))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ForwardCloseArgs {
    forward_id: String,
}

/// `devices_forward_close`: stop a port forwarded to this PC; the PC it comes from is told.
/// A forward that has already ended is not an error.
fn devices_forward_close(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    let a: ForwardCloseArgs =
        serde_json::from_value(args).map_err(|e| ApiError::bad_args(e.to_string()))?;
    if let Some(s) = service_of(ctx) {
        s.tunnels().view_stop(&a.forward_id);
    }
    Ok(json!({}))
}

/// `devices_forwards_hosted`: the ports of this PC that seats on other PCs have open right now,
/// oldest first, in the same shape as `devices_forwards` — there `deviceUid` names the seat PC and
/// `localPort`/`url` are the server's own address on this PC.
fn devices_forwards_hosted(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    serde_json::from_value::<NoArgs>(if args.is_null() { json!({}) } else { args })
        .map_err(|e| ApiError::bad_args(e.to_string()))?;
    let mirror = mirror_of(ctx);
    let hosted: Vec<Value> = service_of(ctx)
        .map(|s| s.tunnels().hosted())
        .unwrap_or_default()
        .into_iter()
        .map(|f| forward_json(mirror.as_ref(), f))
        .collect();
    Ok(json!({ "forwards": hosted }))
}

/// `devices_forward_hosted_stop`: stop sharing one of this PC's ports; the viewing PC is told.
/// A share that has already ended is not an error.
fn devices_forward_hosted_stop(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    let a: ForwardCloseArgs =
        serde_json::from_value(args).map_err(|e| ApiError::bad_args(e.to_string()))?;
    if let Some(s) = service_of(ctx) {
        s.tunnels().host_stop(&a.forward_id);
    }
    Ok(json!({}))
}

// ---------------------------------------------------------------------------------------------
// Every forward of the household, checked
// ---------------------------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ForwardsReportArgs {
    /// Only forwards with this PC at either end: its name or its id.
    #[serde(default)]
    device: Option<String>,
    /// Only the forwards of this chat.
    #[serde(default)]
    chat_id: Option<String>,
}

/// How long a forwards report waits for one other PC before listing it as unreachable.
const REPORT_WAIT: std::time::Duration = std::time::Duration::from_secs(10);

/// One PC's own report of the forwards it takes part in.
struct PcReport {
    uid: String,
    report: Report,
}

/// Join the PCs' reports into one entry per forward. The PC that views a forward and the PC that
/// runs its server each list it under the same id; an entry is `ok` only when both agree,
/// something answers on the server's port and the viewing PC listens. `names` give each PC's
/// name. An end on a PC whose report is not in `pcs` is unknown, not wrong: `down` holds the PCs
/// that could not be asked, and any other was never asked. A forward only one PC lists that
/// opened less than [`OPEN_TIMEOUT`] before `now` (Unix ms) is still opening: the other PC binds
/// its port only once the person views the chat there. Oldest first.
///
/// [`OPEN_TIMEOUT`]: crate::tunnel::OPEN_TIMEOUT
fn merge_forwards(
    pcs: &[PcReport],
    names: &HashMap<String, String>,
    down: &HashMap<String, String>,
    now: i64,
) -> Vec<Value> {
    let name = |uid: &str| names.get(uid).cloned().unwrap_or_else(|| uid.to_owned());
    let asked = |uid: &str| pcs.iter().any(|p| p.uid == uid);
    let opening = crate::tunnel::OPEN_TIMEOUT.as_millis() as i64;
    type End<'a> = (&'a str, &'a Checked);
    let mut hosted: HashMap<&str, End> = HashMap::new();
    let mut viewing: HashMap<&str, End> = HashMap::new();
    for pc in pcs {
        for c in &pc.report.hosted {
            hosted.insert(&c.info.forward_id, (&pc.uid, c));
        }
        for c in &pc.report.viewing {
            viewing.insert(&c.info.forward_id, (&pc.uid, c));
        }
    }
    let mut ids: Vec<&str> = hosted.keys().chain(viewing.keys()).copied().collect();
    ids.sort_unstable();
    ids.dedup();
    let mut out: Vec<(i64, Value)> = Vec::new();
    for id in ids {
        let (h, v) = (hosted.get(id).copied(), viewing.get(id).copied());
        let Some((_, first)) = h.or(v) else { continue };
        // Who runs the server and who shows it: each end's own word, else the other end's.
        let host = h.map_or_else(|| first.info.device_uid.clone(), |(u, _)| u.to_owned());
        let view = v.map_or_else(|| first.info.device_uid.clone(), |(u, _)| u.to_owned());
        let server_port = first.info.port;
        // Listed by one PC only, though the other was asked, and only just made.
        let missing = if h.is_none() { &host } else { &view };
        let still_opening =
            (h.is_none() || v.is_none()) && asked(missing) && now - first.info.opened_at < opening;
        let mismatch = match (h, v) {
            (Some((_, h)), Some((view_pc, v))) => {
                if v.info.device_uid != host {
                    Some(format!(
                        "{} lists it as shown from {}, but {} runs the server.",
                        name(view_pc),
                        name(&v.info.device_uid),
                        name(&host)
                    ))
                } else if h.info.device_uid != view_pc {
                    Some(format!(
                        "{} says it is shown on {}, but {} lists it.",
                        name(&host),
                        name(&h.info.device_uid),
                        name(view_pc)
                    ))
                } else if v.info.port != h.info.port {
                    Some(format!(
                        "{} forwards port {} but {} shares port {}.",
                        name(view_pc),
                        v.info.port,
                        name(&host),
                        h.info.port
                    ))
                } else if v.info.chat_id != h.info.chat_id {
                    Some("The two PCs name different chats for it.".to_owned())
                } else {
                    None
                }
            }
            _ if still_opening => None,
            (Some(_), None) if asked(&view) => Some(format!(
                "{} does not list it, so nothing there is listening for it.",
                name(&view)
            )),
            (None, Some(_)) if asked(&host) => Some(format!(
                "{} does not share it any more, so the port there is not forwarded.",
                name(&host)
            )),
            _ => None,
        };
        let src = h.and_then(|(_, c)| c.alive);
        let dst = v.and_then(|(_, c)| c.alive);
        let (state, why) = if let Some(m) = mismatch {
            ("mismatch", Some(m))
        } else if still_opening && src != Some(false) {
            // The host lists a forward before the viewing PC binds its port.
            let wait = if v.is_none() {
                format!(
                    ", and opens on {} while the person views the chat there",
                    name(&view)
                )
            } else {
                String::new()
            };
            (
                "unknown",
                Some(format!(
                    "It is still opening{wait}; ask again in a few seconds."
                )),
            )
        } else if src == Some(false) {
            (
                "source_not_answering",
                Some(format!(
                    "Nothing answers on port {server_port} on {}: the server has stopped.",
                    name(&host)
                )),
            )
        } else if dst == Some(false) {
            (
                "destination_not_listening",
                Some(format!("{} is no longer listening for it.", name(&view))),
            )
        } else if src == Some(true) && dst == Some(true) {
            ("ok", None)
        } else {
            let who = [&host, &view].into_iter().find(|u| !asked(u.as_str()));
            (
                "unknown",
                Some(match who {
                    Some(w) if down.contains_key(w) => format!(
                        "{} could not be reached, so its end was not checked.",
                        name(w)
                    ),
                    Some(w) => format!("{} was not asked, so its end was not checked.", name(w)),
                    None => "One end could not be checked.".to_owned(),
                }),
            )
        };
        let infos = [h, v].into_iter().flatten().map(|(_, c)| &c.info);
        let opened = infos.clone().map(|i| i.opened_at).min().unwrap_or_default();
        let used = infos.map(|i| i.last_used_at).max().unwrap_or_default();
        let local = v.map(|(_, c)| (c.info.local_port, c.info.url.clone()));
        out.push((
            opened,
            json!({
                "forwardId": id,
                "state": state,
                "why": why,
                "source": {
                    "deviceName": name(&host),
                    "deviceUid": host,
                    "port": server_port,
                    "address": format!("localhost:{server_port} on {}", name(&host)),
                },
                "destination": {
                    "deviceName": name(&view),
                    "deviceUid": view,
                    "localPort": local.as_ref().map(|l| l.0),
                    "url": local.as_ref().map(|l| l.1.clone()),
                    "address": local.as_ref().map(|l| format!("localhost:{} on {}", l.0, name(&view))),
                },
                "title": v.map(|(_, c)| c.info.title.clone()).unwrap_or_default(),
                "chatId": first.info.chat_id,
                "streams": v.map_or(0, |(_, c)| c.info.streams),
                "openedAt": opened,
                "lastUsedAt": used,
            }),
        ));
    }
    out.sort_by_key(|(opened, _)| *opened);
    out.into_iter().map(|(_, v)| v).collect()
}

/// A chat's title and its person's name, as this PC knows them: its own chat, or the copy of
/// another PC's. The name is that of the profile linked to the person here, else the name the
/// household's PCs give that person (`people`, hub person id to name), else none.
fn chat_label(
    conn: &rusqlite::Connection,
    chat_id: &str,
    people: &HashMap<String, String>,
) -> (Option<String>, Option<String>) {
    let own: Option<(String, Option<String>)> = conn
        .query_row(
            "SELECT title, profile_id FROM chats WHERE id = ?1",
            [chat_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .ok()
        .flatten();
    if let Some((title, profile)) = own {
        // A chat made before profiles has none: it is the home profile's.
        let person = match profile {
            Some(p) => conn.query_row("SELECT name FROM profiles WHERE id = ?1", [p], |r| {
                r.get::<_, String>(0)
            }),
            None => conn.query_row("SELECT name FROM profiles WHERE is_home = 1", [], |r| {
                r.get::<_, String>(0)
            }),
        };
        return (Some(title), person.ok());
    }
    let record: Option<Value> = conn
        .query_row(
            "SELECT record FROM mirror_chats WHERE chat_id = ?1",
            [chat_id],
            |r| r.get::<_, String>(0),
        )
        .optional()
        .ok()
        .flatten()
        .and_then(|r| serde_json::from_str(&r).ok());
    let Some(record) = record else {
        return (None, None);
    };
    let person = record["personId"].as_str().and_then(|p| {
        conn.query_row(
            "SELECT name FROM profiles WHERE hub_person_id = ?1",
            [p],
            |r| r.get::<_, String>(0),
        )
        .ok()
        .or_else(|| people.get(p).cloned())
    });
    (record["title"].as_str().map(str::to_owned), person)
}

/// `devices_forwards_report`: every port forwarded between PCs of the household right now, whoever
/// it belongs to, with both ends and whether it points at the right place:
/// `{forwards, unreachable}`. Each forward is `{forwardId, state, why, source: {deviceName,
/// deviceUid, port, address}, destination: {deviceName, deviceUid, localPort, url, address},
/// title, chatId, chatTitle, person, streams, openedAt, lastUsedAt}`, oldest first. `state` is
/// `ok` (both PCs list the same forward, something answers on the server's port and the viewing PC
/// listens), `source_not_answering` (nothing answers on the port where the server runs),
/// `destination_not_listening` (the viewing PC no longer listens), `mismatch` (the two PCs
/// disagree; `why` says how) or `unknown` (an end could not be checked, or it is still opening).
/// Each PC checks its own end on its loopback; a PC that is offline, does not answer or was not
/// asked is in `unreachable` with the reason, never left out. `device` (a PC's name or id) and
/// `chatId` narrow the list. Other PCs are asked as this PC's own person, whichever profile the
/// sidebar shows.
async fn devices_forwards_report(ctx: OpCtx, args: Value) -> Result<Value, ApiError> {
    let a: ForwardsReportArgs =
        serde_json::from_value(if args.is_null() { json!({}) } else { args })
            .map_err(|e| ApiError::bad_args(e.to_string()))?;
    let db = ctx.services.need::<Database>()?;
    let (this_uid, this_name) = db
        .write(identity::ensure)
        .map_err(|e| ApiError::internal(e.to_string()))?;
    let devices = db
        .snapshot(|tx| mirror::load_devices(tx))
        .map_err(|e| ApiError::internal(e.to_string()))?;
    // Every person the household's PCs name, for a chat whose person has no profile here.
    let mut people: HashMap<String, String> = HashMap::new();
    for d in &devices {
        if let (Some(id), Some(n)) = (&d.person_id, &d.person) {
            people.insert(id.clone(), n.clone());
        }
        for p in d.people.iter().filter(|p| !p.person.is_empty()) {
            people
                .entry(p.person_id.clone())
                .or_insert_with(|| p.person.clone());
        }
    }
    let peers: Vec<_> = devices.into_iter().filter(|d| !d.is_self).collect();
    let mut names: HashMap<String, String> = peers
        .iter()
        .map(|d| (d.uid.clone(), d.name.clone()))
        .collect();
    names.insert(this_uid.clone(), this_name);
    // A PC named in the narrowing must be one of the household's.
    let wanted = match a.device.as_deref().map(str::trim).filter(|d| !d.is_empty()) {
        None => None,
        Some(d) => Some(
            names
                .iter()
                .find(|(uid, n)| uid.as_str() == d || n.eq_ignore_ascii_case(d))
                .map(|(uid, _)| uid.clone())
                .ok_or_else(|| {
                    let mut all: Vec<&str> = names.values().map(String::as_str).collect();
                    all.sort_unstable();
                    ApiError::new(
                        "not_found",
                        format!(
                            "No PC called \"{d}\" is paired with this household. The PCs are: {}.",
                            all.join(", ")
                        ),
                    )
                })?,
        ),
    };

    let mut pcs = vec![PcReport {
        uid: this_uid,
        report: match service_of(&ctx) {
            Some(s) => s.tunnels().report().await,
            None => Report::default(),
        },
    }];
    let mut down: HashMap<String, String> = HashMap::new();
    if let Some(mirror) = mirror_of(&ctx) {
        let mut asks = Vec::new();
        for d in &peers {
            let (m, uid) = (mirror.clone(), d.uid.clone());
            let ask = tokio::spawn(async move {
                tokio::time::timeout(REPORT_WAIT, m.forwards_report(&uid))
                    .await
                    .unwrap_or_else(|_| {
                        Err(ApiError::new(
                            "timeout",
                            "It did not answer in time, so its forwards were not checked.",
                        ))
                    })
            });
            asks.push((d.uid.clone(), ask));
        }
        for (uid, ask) in asks {
            let who = names.get(&uid).cloned().unwrap_or_else(|| uid.clone());
            let Ok(answered) = ask.await else {
                down.insert(uid, format!("{who} could not be asked."));
                continue;
            };
            match answered.map(serde_json::from_value::<Report>) {
                Ok(Ok(report)) => pcs.push(PcReport { uid, report }),
                Ok(Err(_)) => {
                    let why =
                        format!("{who} answered in a form this Helm cannot read; update both.");
                    down.insert(uid, why);
                }
                Err(e) if e.code == "offline" => {
                    down.insert(uid, format!("{who} is offline."));
                }
                Err(e) => {
                    down.insert(uid, e.message);
                }
            }
        }
    }

    let mut forwards = merge_forwards(&pcs, &names, &down, helm_core::now_ms());
    // A PC at the far end of a forward that was never asked (not paired here, or there is no
    // line) is named too, never left out.
    for c in pcs
        .iter()
        .flat_map(|p| p.report.viewing.iter().chain(&p.report.hosted))
    {
        let uid = &c.info.device_uid;
        if !pcs.iter().any(|p| &p.uid == uid) && !down.contains_key(uid) {
            let who = names.get(uid).cloned().unwrap_or_else(|| uid.clone());
            down.insert(uid.clone(), format!("{who} was not asked."));
        }
    }
    for f in &mut forwards {
        let chat = f["chatId"].as_str().unwrap_or_default().to_owned();
        let (title, person) = db
            .snapshot(|tx| Ok::<_, rusqlite::Error>(chat_label(tx, &chat, &people)))
            .unwrap_or_default();
        f["chatTitle"] = json!(title);
        f["person"] = json!(person);
    }
    let chat = a
        .chat_id
        .as_deref()
        .map(str::trim)
        .filter(|c| !c.is_empty());
    forwards.retain(|f| {
        let at = |end: &str| f[end]["deviceUid"].as_str();
        wanted
            .as_deref()
            .is_none_or(|w| at("source") == Some(w) || at("destination") == Some(w))
            && chat.is_none_or(|c| f["chatId"].as_str() == Some(c))
    });
    let mut unreachable: Vec<Value> = down
        .into_iter()
        .filter(|(uid, _)| wanted.as_deref().is_none_or(|w| w == uid))
        .map(|(uid, reason)| json!({ "deviceUid": uid, "name": names.get(&uid), "reason": reason }))
        .collect();
    unreachable.sort_by_key(|u| u["name"].as_str().map(str::to_owned));
    Ok(json!({ "forwards": forwards, "unreachable": unreachable }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tunnel::ViewInfo;

    /// One end of forward `f`: `other` is the PC at the far end, `port` the server's port and
    /// `local` where the viewer listens.
    fn end(
        f: &str,
        other: &str,
        port: u16,
        local: u16,
        chat: &str,
        alive: Option<bool>,
    ) -> Checked {
        Checked {
            info: ViewInfo {
                forward_id: f.to_owned(),
                chat_id: chat.to_owned(),
                device_uid: other.to_owned(),
                port,
                local_port: local,
                url: format!("http://127.0.0.1:{local}/"),
                title: "Preview".to_owned(),
                streams: 0,
                opened_at: 5,
                last_used_at: 6,
            },
            alive,
        }
    }

    fn pc(uid: &str, viewing: Vec<Checked>, hosted: Vec<Checked>) -> PcReport {
        PcReport {
            uid: uid.to_owned(),
            report: Report { viewing, hosted },
        }
    }

    #[test]
    fn two_lists_join_into_one_forward_that_says_whether_it_points_at_the_right_place() {
        let names: HashMap<String, String> = [("a", "Desk"), ("b", "Laptop"), ("c", "Tablet")]
            .map(|(u, n)| (u.to_owned(), n.to_owned()))
            .into();
        let gone: HashMap<String, String> =
            [("a".to_owned(), "Desk is offline.".to_owned())].into();
        let none = HashMap::new();
        // Desk runs the server of port 5173 for chat c1; Laptop views it on 6000.
        let host = |alive| pc("a", vec![], vec![end("f1", "b", 5173, 5173, "c1", alive)]);
        let view = |alive| pc("b", vec![end("f1", "a", 5173, 6000, "c1", alive)], vec![]);
        // Long after every forward here opened.
        let later = 60_000;
        let cases = vec![
            (
                "agree",
                vec![host(Some(true)), view(Some(true))],
                &none,
                later,
                "ok",
                "",
            ),
            (
                "no server",
                vec![host(Some(false)), view(Some(true))],
                &none,
                later,
                "source_not_answering",
                "Nothing answers on port 5173 on Desk",
            ),
            (
                "not listening",
                vec![host(Some(true)), view(Some(false))],
                &none,
                later,
                "destination_not_listening",
                "Laptop is no longer listening",
            ),
            (
                "unchecked",
                vec![host(None), view(Some(true))],
                &none,
                later,
                "unknown",
                "could not be checked",
            ),
            (
                "viewer forgot",
                vec![host(Some(true)), pc("b", vec![], vec![])],
                &none,
                later,
                "mismatch",
                "Laptop does not list it",
            ),
            (
                "host forgot",
                vec![pc("a", vec![], vec![]), view(Some(true))],
                &none,
                later,
                "mismatch",
                "Desk does not share it",
            ),
            (
                "host cannot be asked",
                vec![view(Some(true))],
                &gone,
                later,
                "unknown",
                "Desk could not be reached",
            ),
            (
                "another port",
                vec![
                    host(Some(true)),
                    pc(
                        "b",
                        vec![end("f1", "a", 3000, 6000, "c1", Some(true))],
                        vec![],
                    ),
                ],
                &none,
                later,
                "mismatch",
                "Laptop forwards port 3000 but Desk shares port 5173",
            ),
            (
                "another chat",
                vec![
                    host(Some(true)),
                    pc(
                        "b",
                        vec![end("f1", "a", 5173, 6000, "c2", Some(true))],
                        vec![],
                    ),
                ],
                &none,
                later,
                "mismatch",
                "different chats",
            ),
            (
                "another host",
                vec![
                    host(Some(true)),
                    pc(
                        "b",
                        vec![end("f1", "c", 5173, 6000, "c1", Some(true))],
                        vec![],
                    ),
                ],
                &none,
                later,
                "mismatch",
                "Laptop lists it as shown from Tablet",
            ),
            // Desk lists it but Laptop does not yet: it was offered a moment ago.
            (
                "opening",
                vec![host(Some(true)), pc("b", vec![], vec![])],
                &none,
                5 + 1_000,
                "unknown",
                "still opening, and opens on Laptop",
            ),
            // Laptop is not among the PCs asked (not paired here, or no line): not wrong, unknown.
            (
                "viewer never asked",
                vec![host(Some(true))],
                &none,
                later,
                "unknown",
                "Laptop was not asked",
            ),
        ];
        for (what, pcs, down, now, state, why) in cases {
            let out = merge_forwards(&pcs, &names, down, now);
            assert_eq!(out.len(), 1, "{what}");
            assert_eq!(out[0]["state"], state, "{what}: {}", out[0]);
            assert!(
                out[0]["why"].as_str().unwrap_or_default().contains(why),
                "{what}: {}",
                out[0]
            );
            // Both ends are always named, from whichever PC could say.
            assert_eq!(
                out[0]["source"]["address"], "localhost:5173 on Desk",
                "{what}"
            );
        }
        // The agreed one carries both addresses and the viewer's title.
        let out = merge_forwards(&[host(Some(true)), view(Some(true))], &names, &none, later);
        assert_eq!(out[0]["destination"]["address"], "localhost:6000 on Laptop");
        assert_eq!(out[0]["destination"]["url"], "http://127.0.0.1:6000/");
        assert_eq!(out[0]["title"], "Preview");
    }

    #[test]
    fn a_forwards_chat_is_named_with_its_person_wherever_the_chat_runs() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE profiles (id TEXT PRIMARY KEY, hub_person_id TEXT, name TEXT,
                                    is_home INTEGER NOT NULL DEFAULT 0);
             INSERT INTO profiles VALUES ('p-s', 'person-s', 'Sam', 1), ('p-j', NULL, 'Jo', 0);
             CREATE TABLE chats (id TEXT PRIMARY KEY, title TEXT NOT NULL, profile_id TEXT);
             INSERT INTO chats VALUES ('mine', 'Mine', 'p-j'), ('old', 'Old', NULL);
             CREATE TABLE mirror_chats (chat_id TEXT PRIMARY KEY, record TEXT NOT NULL);
             INSERT INTO mirror_chats VALUES
                 ('far-s', '{\"title\": \"Far\", \"personId\": \"person-s\"}'),
                 ('far-b', '{\"title\": \"Theirs\", \"personId\": \"person-b\"}'),
                 ('far-x', '{\"title\": \"Stranger\", \"personId\": \"person-x\"}');",
        )
        .unwrap();
        let people: HashMap<String, String> = [("person-b".to_owned(), "Blake".to_owned())].into();
        let s = |v: &str| Some(v.to_owned());
        for (chat, want) in [
            ("mine", (s("Mine"), s("Jo"))),
            // Made before profiles: the home profile's.
            ("old", (s("Old"), s("Sam"))),
            ("far-s", (s("Far"), s("Sam"))),
            // No profile here for that person: the name the household's PCs give them.
            ("far-b", (s("Theirs"), s("Blake"))),
            // Nobody knows the person: no name rather than a raw id.
            ("far-x", (s("Stranger"), None)),
            ("gone", (None, None)),
        ] {
            assert_eq!(chat_label(&conn, chat, &people), want, "{chat}");
        }
    }
}
