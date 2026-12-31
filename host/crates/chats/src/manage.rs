//! Chat management ops.
//!
//! | op | class | args → result |
//! |---|---|---|
//! | `chat_archive` | maintenance | [`ChatIdArgs`] → [`ChatRecord`] (refused while busy; idempotent; retires the idle worker) |
//! | `chat_restore` | maintenance | [`ChatIdArgs`] → [`ChatRecord`] (refused in an archived project) |
//! | `chat_delete` | maintenance | [`ChatIdArgs`] → `null` (archived and idle only; emits `chat_removed`) |
//! | `chat_discard_untouched` | maintenance | [`ChatIdArgs`] → `{discarded}` (only an untouched new chat; see [`store::untouched`]) |
//! | `chat_fork` | maintenance | [`ChatForkArgs`] → [`ChatRecord`] (see [`crate::fork`]) |
//! | `message_edit_open` | blocking | [`MessageEditOpenArgs`] → [`MessageEditOpenResult`] |
//! | `message_resend` | maintenance | [`MessageResendArgs`] → [`ChatSendResult`] (two-phase; see [`crate::edit`]) |
//! | `attachment_put` | maintenance | [`AttachmentPutArgs`] → [`AttachmentPutResult`] (see [`crate::attachments`]) |
//! | `attachment_text_put` | maintenance | `{chatId, name, text}` → `{attachmentId, kind, name, target}`: pasted text saved as a file and attached by reference |
//! | `attachment_list` | blocking | `{chatId}` → `{images, refs}`: the chat's attachments not sent yet |
//! | `attachment_discard` | maintenance | `{chatId, attachmentId}` → `{discarded}`: one unsent image or reference removed with its stored file |
//! | `attachment_recover` | maintenance | `{chatId, messageId}` → `{images, refs}`: a sent message's attachments copied back to that unstaged set |
//! | `side_chat_resolve` | maintenance | [`SideChatResolveArgs`] → `ChatRecord` (promote) / `null` (discard) |
//! | `chat_mute` | maintenance | [`ChatMuteArgs`] → [`ChatRecord`] (the user's; a chat reaches it only through `app_create_chat` / `app_update_chat`, for chats it made; see [`crate::mute`]) |
//! | `triage_retry` | maintenance | [`ChatIdArgs`] → `{queued}` (user-only: a chat whose idle check gave up is checked again; see [`crate::triage::retry`]) |
//! | `attention_address` | maintenance | [`ChatIdArgs`] → `null` (out of the attention groups until new activity) |
//! | `attention_snooze` | maintenance | [`AttentionSnoozeArgs`] → `null` (out until the time, or new activity) |
//! | `unread_mark` | maintenance | [`ChatIdArgs`] → [`ChatRecord`] (a fresh token; re-marking replaces it) |
//! | `unread_clear` | maintenance | [`UnreadClearArgs`] → [`ChatRecord`] (only with the matching token) |
//! | `completion_ack` | maintenance | [`CompletionAckArgs`] → [`ChatRecord`] (only the matching completion) |
//!
//! Every op that changes a chat emits its `chat` event and republishes the attention summary.
//! Undo and redo of archive live in the UI, on top of these ops.

use crate::archive::{self, Refusal};
use crate::clock::Clock;
use crate::delete::{self, DeleteRule};
use crate::ops::{not_found, parse_args, sql};
use crate::runtime::ChatRuntime;
use crate::seams::ProjectGates;
use crate::store;
use crate::types::*;
use helm_core::db::Database;
use helm_core::profile::Profile;
use helm_ipc::{ApiError, OpClass, OpCtx, OpRegistry};
use rusqlite::{params, OptionalExtension, Transaction};
use serde_json::Value;

pub fn register(reg: &mut OpRegistry) {
    reg.blocking("chat_archive", OpClass::Maintenance, chat_archive)
        .blocking("chat_restore", OpClass::Maintenance, chat_restore)
        .blocking("chat_delete", OpClass::Maintenance, chat_delete)
        .blocking("unread_mark", OpClass::Maintenance, unread_mark)
        .blocking("unread_clear", OpClass::Maintenance, unread_clear)
        .blocking("completion_ack", OpClass::Maintenance, completion_ack)
        .blocking("chat_fork", OpClass::Maintenance, chat_fork)
        .blocking("message_edit_open", OpClass::Blocking, message_edit_open)
        .blocking("message_resend", OpClass::Maintenance, message_resend)
        .blocking("attachment_put", OpClass::Maintenance, attachment_put)
        .blocking("side_chat_resolve", OpClass::Maintenance, side_chat_resolve)
        .blocking("chat_mute", OpClass::Maintenance, chat_mute)
        .blocking("chat_set_tags", OpClass::Maintenance, chat_set_tags)
        .blocking("triage_retry", OpClass::Maintenance, triage_retry)
        .blocking("attention_address", OpClass::Maintenance, attention_address)
        .blocking("attention_snooze", OpClass::Maintenance, attention_snooze)
        .blocking(
            "chat_discard_untouched",
            OpClass::Maintenance,
            chat_discard_untouched,
        );
}

/// Whether the chat's project is archived, through the projects crate's gate (open when none).
pub(crate) fn project_archived(
    ctx: &OpCtx,
    tx: &Transaction<'_>,
    project_id: &str,
) -> rusqlite::Result<bool> {
    match ctx.services.get::<ProjectGates>() {
        Some(g) => g.0.project_archived(tx, project_id),
        None => Ok(false),
    }
}

/// Whether the project is closed, through the projects crate's gate (open when none).
pub(crate) fn project_closed(
    ctx: &OpCtx,
    tx: &Transaction<'_>,
    project_id: &str,
) -> rusqlite::Result<bool> {
    match ctx.services.get::<ProjectGates>() {
        Some(g) => g.0.project_closed(tx, project_id),
        None => Ok(false),
    }
}

pub(crate) const ARCHIVED_PROJECT: &str =
    "This chat's project is archived; restore the project first.";

/// Emit the chat's `chat` event and republish attention; returns the record.
pub(crate) fn changed(ctx: &OpCtx, chat_id: &str) -> Result<ChatRecord, ApiError> {
    let db = ctx.services.need::<Database>()?;
    let rev = ctx.services.need::<Clock>()?.next();
    let chat = db
        .snapshot(|tx| store::get_chat(tx, chat_id, rev))
        .map_err(sql)?
        .ok_or_else(not_found)?;
    ctx.events.emit(
        ChatEvent::Chat {
            chat: Box::new(chat.clone()),
        }
        .to_app_event(),
    );
    if let Some(rt) = ctx.services.get::<ChatRuntime>() {
        rt.publish_attention();
    }
    Ok(chat)
}

fn to_value<T: serde::Serialize>(v: &T) -> Result<Value, ApiError> {
    serde_json::to_value(v).map_err(|e| ApiError::internal(e.to_string()))
}

pub(crate) fn chat_archive(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    let a: ChatIdArgs = parse_args(args)?;
    let db = ctx.services.need::<Database>()?;
    let rt = ctx.services.get::<ChatRuntime>();
    if let Some(rt) = &rt {
        if crate::windup::archive_after(ctx, rt, &a.chat_id) {
            // Not archived yet: the record says so.
            return to_value(&changed(ctx, &a.chat_id)?);
        }
    }
    let now = helm_core::now_ms();
    let r = db
        .write(|tx| archive::archive_in_tx(tx, &a.chat_id, now))
        .map_err(sql)?;
    r.map_err(ApiError::from)?;
    if let Some(rt) = rt {
        rt.archived(&a.chat_id);
    }
    to_value(&changed(ctx, &a.chat_id)?)
}

fn chat_restore(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    let a: ChatIdArgs = parse_args(args)?;
    let db = ctx.services.need::<Database>()?;
    let now = helm_core::now_ms();
    let r = db
        .write(|tx| {
            let project: Option<String> = tx
                .query_row(
                    "SELECT project_id FROM chats WHERE id = ?1",
                    [&a.chat_id],
                    |r| r.get(0),
                )
                .optional()?;
            if let Some(p) = project {
                if project_archived(ctx, tx, &p)? {
                    return Ok(Err(Refusal::new("refused", ARCHIVED_PROJECT)));
                }
            }
            archive::restore_in_tx(tx, &a.chat_id, now)
        })
        .map_err(sql)?;
    r.map_err(ApiError::from)?;
    if let Some(rt) = ctx.services.get::<ChatRuntime>() {
        rt.restored(&a.chat_id);
    }
    to_value(&changed(ctx, &a.chat_id)?)
}

/// Delete through `rule`, then retire any actor, emit `chatDeleted` and clean up files.
pub(crate) fn delete_chat(ctx: &OpCtx, chat_id: &str, rule: DeleteRule) -> Result<(), ApiError> {
    let db = ctx.services.need::<Database>()?;
    let now = helm_core::now_ms();
    let r = db
        .write(|tx| delete::delete_in_tx(tx, chat_id, rule, now))
        .map_err(sql)?;
    r.map_err(ApiError::from)?;
    after_delete(ctx, &db, chat_id);
    Ok(())
}

/// What follows a deleted row: retire any actor, emit `chat_removed`, clean up files.
pub(crate) fn after_delete(ctx: &OpCtx, db: &Database, chat_id: &str) {
    if let Some(rt) = ctx.services.get::<ChatRuntime>() {
        rt.retire(chat_id);
        rt.publish_attention();
    }
    ctx.events.emit(
        ChatEvent::ChatRemoved {
            chat_id: chat_id.to_owned(),
        }
        .to_app_event(),
    );
    if let Some(profile) = ctx.services.get::<Profile>() {
        delete::run_cleanup(db, &profile.path(""));
    }
}

/// Discard a chat only if it is an untouched new chat (one the new-chat page made but
/// could not send to). Anything with content is left alone and answers `discarded: false`, so the
/// app may ask without checking first. The row goes through the ordinary delete path (files queued,
/// `chat_removed` emitted) inside one transaction.
fn chat_discard_untouched(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    let a: ChatIdArgs = parse_args(args)?;
    let db = ctx.services.need::<Database>()?;
    let now = helm_core::now_ms();
    let discarded = db
        .write(|tx| {
            if store::untouched(tx, &a.chat_id)? != Some(true) {
                return Ok(false);
            }
            // The delete path takes archived chats; the flag never outlives this transaction.
            tx.execute("UPDATE chats SET archived = 1 WHERE id = ?1", [&a.chat_id])?;
            if delete::delete_in_tx(tx, &a.chat_id, DeleteRule::Archived, now)?.is_err() {
                tx.execute("UPDATE chats SET archived = 0 WHERE id = ?1", [&a.chat_id])?;
                return Ok(false);
            }
            Ok::<_, rusqlite::Error>(true)
        })
        .map_err(sql)?;
    if discarded {
        after_delete(ctx, &db, &a.chat_id);
    }
    Ok(serde_json::json!({ "discarded": discarded }))
}

pub(crate) fn chat_delete(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    let a: ChatIdArgs = parse_args(args)?;
    delete_chat(ctx, &a.chat_id, DeleteRule::Archived)?;
    Ok(Value::Null)
}

fn exists(tx: &Transaction<'_>, chat_id: &str) -> rusqlite::Result<bool> {
    tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM chats WHERE id = ?1)",
        [chat_id],
        |r| r.get(0),
    )
}

fn unread_mark(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    let a: ChatIdArgs = parse_args(args)?;
    let db = ctx.services.need::<Database>()?;
    let token = uuid::Uuid::new_v4().to_string();
    let found = db
        .write(|tx| {
            if !exists(tx, &a.chat_id)? {
                return Ok(false);
            }
            tx.execute(
                "INSERT INTO unread_marks(chat_id, token, marked_at) VALUES (?1, ?2, ?3)
                 ON CONFLICT(chat_id) DO UPDATE SET token = excluded.token, marked_at = excluded.marked_at",
                params![a.chat_id, token, helm_core::now_ms()],
            )?;
            Ok::<_, rusqlite::Error>(true)
        })
        .map_err(sql)?;
    if !found {
        return Err(not_found());
    }
    to_value(&changed(ctx, &a.chat_id)?)
}

fn unread_clear(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    let a: UnreadClearArgs = parse_args(args)?;
    let db = ctx.services.need::<Database>()?;
    let found = db
        .write(|tx| {
            if !exists(tx, &a.chat_id)? {
                return Ok(false);
            }
            tx.execute(
                "DELETE FROM unread_marks WHERE chat_id = ?1 AND token = ?2",
                params![a.chat_id, a.token],
            )?;
            Ok::<_, rusqlite::Error>(true)
        })
        .map_err(sql)?;
    if !found {
        return Err(not_found());
    }
    to_value(&changed(ctx, &a.chat_id)?)
}

fn completion_ack(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    let a: CompletionAckArgs = parse_args(args)?;
    let db = ctx.services.need::<Database>()?;
    let found = db
        .write(|tx| {
            if !exists(tx, &a.chat_id)? {
                return Ok(false);
            }
            tx.execute(
                "UPDATE chat_completions SET read = 1 WHERE chat_id = ?1 AND id = ?2",
                params![a.chat_id, a.completion_id],
            )?;
            Ok::<_, rusqlite::Error>(true)
        })
        .map_err(sql)?;
    if !found {
        return Err(not_found());
    }
    to_value(&changed(ctx, &a.chat_id)?)
}

fn chat_fork(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    let a: ChatForkArgs = parse_args(args)?;
    let db = ctx.services.need::<Database>()?;
    let profile = ctx.services.need::<Profile>()?;
    let gate = |tx: &Transaction<'_>, p: &str| project_archived(ctx, tx, p);
    let forked = crate::fork::fork(
        &db,
        &profile.path(""),
        &crate::fork::ForkRequest {
            source: &a.chat_id,
            fork_id: &a.fork_id,
            message_id: a.message_id,
            side: a.side.unwrap_or(false),
            excerpt: a.excerpt.as_deref(),
        },
        &gate,
    )
    .map_err(ApiError::from)?;
    // A fork is shown on its source's board (a side chat is not shown in the sidebar at all).
    if !a.side.unwrap_or(false) && !forked.existing {
        let boards = store::Boards::of(&ctx.services);
        db.write(|tx| match boards.chat_board(tx, &a.chat_id)? {
            Some(b) => boards.put_on_board(tx, &forked.chat_id, &b).map(|_| ()),
            None => Ok(()),
        })
        .map_err(sql)?;
    }
    if !forked.moved.is_empty() {
        let mut e = helm_ipc::AppEvent::new("sidebar");
        e.fields
            .insert("chatIds".into(), serde_json::json!(forked.moved));
        ctx.events.emit(e);
    }
    to_value(&changed(ctx, &forked.chat_id)?)
}

fn message_edit_open(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    let a: MessageEditOpenArgs = parse_args(args)?;
    let db = ctx.services.need::<Database>()?;
    let o = crate::edit::open(&db, &a.chat_id, a.message_id).map_err(ApiError::from)?;
    to_value(&MessageEditOpenResult {
        message_id: o.message_id,
        revision: o.revision,
        text: o.text,
        has_attachments: o.has_attachments,
    })
}

fn message_resend(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    let a: MessageResendArgs = parse_args(args)?;
    let db = ctx.services.need::<Database>()?;
    let profile = ctx.services.need::<Profile>()?;
    let rt = ctx.services.need::<ChatRuntime>()?;
    let submission = crate::edit::stage(
        &db,
        &profile.path("sessions"),
        &profile.path("attachments"),
        &a,
    )
    .map_err(ApiError::from)?;
    // Phase two runs in the chat's actor once its worker has closed.
    rt.command(&a.chat_id, crate::actor::Cmd::ApplyEdit)?;
    let chat = changed(ctx, &a.chat_id)?;
    to_value(&ChatSendResult { submission, chat })
}

fn attachment_put(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    use base64::Engine as _;
    let a: AttachmentPutArgs = parse_args(args)?;
    // Base64 is about 4/3 of the bytes: refuse an oversized payload before decoding it.
    if a.bytes.len() > crate::attachments::MAX_IMAGE_BYTES / 3 * 4 + 8 {
        return Err(ApiError::new("too_large", "An image can be at most 25 MB."));
    }
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(a.bytes.as_bytes())
        .map_err(|_| ApiError::bad_args("bytes must be base64."))?;
    let db = ctx.services.need::<Database>()?;
    let profile = ctx.services.need::<Profile>()?;
    let dir = profile.path("attachments");
    let r = db
        .write(|tx| {
            crate::attachments::put(
                tx,
                &dir,
                &a.chat_id,
                &a.name,
                &a.mime,
                &bytes,
                helm_core::now_ms(),
            )
        })
        .map_err(sql)?
        .map_err(ApiError::from)?;
    to_value(&AttachmentPutResult {
        attachment_id: r.id,
    })
}

/// Promote a side chat into an ordinary chat, or discard it (hard delete, no archive needed).
/// Discard is refused once promoted, while busy, and without `confirmed` when it sent anything.
fn side_chat_resolve(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    let a: SideChatResolveArgs = parse_args(args)?;
    let db = ctx.services.need::<Database>()?;
    let row: Option<(Option<String>, i64)> = db
        .snapshot(|tx| {
            tx.query_row(
                "SELECT side_source_id, (SELECT count(*) FROM submissions s WHERE s.chat_id = c.id)
                 FROM chats c WHERE c.id = ?1",
                [&a.chat_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
        })
        .map_err(sql)?;
    let Some((side, subs)) = row else {
        return Err(not_found());
    };
    if side.is_none() {
        return Err(ApiError::new(
            "refused",
            "This chat is no longer a side chat.",
        ));
    }
    match a.action {
        SideChatAction::Promote => {
            let boards = store::Boards::of(&ctx.services);
            db.write(|tx| {
                tx.execute(
                    "UPDATE chats SET side_source_id = NULL, updated_at = ?1 WHERE id = ?2",
                    params![helm_core::now_ms(), a.chat_id],
                )?;
                // Now shown in the sidebar: on the board of the chat it came from.
                if let Some(b) = side.as_deref() {
                    if let Some(board) = boards.chat_board(tx, b)? {
                        boards.put_on_board(tx, &a.chat_id, &board)?;
                    }
                }
                Ok::<_, rusqlite::Error>(())
            })
            .map_err(sql)?;
            to_value(&changed(ctx, &a.chat_id)?)
        }
        SideChatAction::Discard => {
            if subs > 0 && a.confirmed != Some(true) {
                return Err(ApiError::new(
                    "confirm",
                    "This side chat has messages; confirm to discard it for good.",
                ));
            }
            delete_chat(ctx, &a.chat_id, DeleteRule::SideChat)?;
            Ok(Value::Null)
        }
    }
}

fn chat_mute(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    let a: ChatMuteArgs = parse_args(args)?;
    let db = ctx.services.need::<Database>()?;
    let found = db
        .write(|tx| {
            if !exists(tx, &a.chat_id)? {
                return Ok(false);
            }
            crate::mute::set_muted(tx, &a.chat_id, a.muted, helm_core::now_ms())?;
            Ok::<_, rusqlite::Error>(true)
        })
        .map_err(sql)?;
    if !found {
        return Err(not_found());
    }
    to_value(&changed(ctx, &a.chat_id)?)
}

/// `chat_set_tags`: replace a chat's tags.
fn chat_set_tags(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase", deny_unknown_fields)]
    struct A {
        chat_id: String,
        tags: Vec<String>,
    }
    let a: A = parse_args(args)?;
    let tags = crate::tags::normalize(&a.tags).map_err(ApiError::bad_args)?;
    let db = ctx.services.need::<Database>()?;
    let found = db
        .write(|tx| {
            if !exists(tx, &a.chat_id)? {
                return Ok(false);
            }
            crate::tags::set(tx, &a.chat_id, &tags)?;
            Ok::<_, rusqlite::Error>(true)
        })
        .map_err(sql)?;
    if !found {
        return Err(not_found());
    }
    to_value(&changed(ctx, &a.chat_id)?)
}

/// `triage_retry`: a chat whose idle check gave up is checked again at the next pass.
fn triage_retry(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    let a: ChatIdArgs = parse_args(args)?;
    let queued = ctx
        .services
        .need::<Database>()?
        .write(|tx| crate::triage::retry(tx, &a.chat_id))
        .map_err(sql)?;
    if let Some(rt) = ctx.services.get::<ChatRuntime>() {
        rt.publish_attention();
    }
    Ok(serde_json::json!({ "queued": queued }))
}

/// The longest snooze.
pub const MAX_SNOOZE_MS: i64 = 367 * 24 * 60 * 60 * 1000;

fn attention_write(
    ctx: &OpCtx,
    chat_id: &str,
    sql_text: &str,
    value: Option<i64>,
) -> Result<Value, ApiError> {
    let db = ctx.services.need::<Database>()?;
    let now = helm_core::now_ms();
    let found = db
        .write(|tx| {
            if !exists(tx, chat_id)? {
                return Ok(false);
            }
            tx.execute(sql_text, params![chat_id, value, now])?;
            Ok::<_, rusqlite::Error>(true)
        })
        .map_err(sql)?;
    if !found {
        return Err(not_found());
    }
    changed(ctx, chat_id)?;
    Ok(Value::Null)
}

fn attention_address(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    let a: ChatIdArgs = parse_args(args)?;
    // Addressed also ends a question its agent flagged, which would otherwise come back with
    // the chat's next activity.
    ctx.services
        .need::<Database>()?
        .write(|tx| crate::flags::clear(tx, &a.chat_id))
        .map_err(sql)?;
    attention_write(
        ctx,
        &a.chat_id,
        "INSERT INTO chat_attention(chat_id, addressed_at) VALUES (?1, ?3)
         ON CONFLICT(chat_id) DO UPDATE SET addressed_at = ?3",
        None,
    )
}

fn attention_snooze(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    let a: AttentionSnoozeArgs = parse_args(args)?;
    let now = helm_core::now_ms();
    if let Some(u) = a.until {
        if u <= now || u > now + MAX_SNOOZE_MS {
            return Err(ApiError::bad_args(
                "A snooze must end in the future and within 367 days.",
            ));
        }
    }
    attention_write(
        ctx,
        &a.chat_id,
        "INSERT INTO chat_attention(chat_id, snoozed_until, snoozed_at) VALUES (?1, ?2, ?3)
         ON CONFLICT(chat_id) DO UPDATE SET snoozed_until = ?2, snoozed_at = ?3",
        a.until,
    )
}

// ---------------------------------------------------------------------------------------------
// Completions, written by the actor
// ---------------------------------------------------------------------------------------------

pub const PREVIEW_CHARS: usize = 240;

/// The reply's opening as one line of at most [`PREVIEW_CHARS`] characters.
pub fn preview(text: &str) -> String {
    let flat: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= PREVIEW_CHARS {
        return flat;
    }
    let mut out: String = flat.chars().take(PREVIEW_CHARS - 1).collect();
    out.push('…');
    out
}

/// A clean finish: create or refresh the chat's completion (new id, read and dismissed cleared).
/// Returns it for the `completion` event, or `None` for a side chat (never announced) or an
/// archived chat (a worker winding down after the archive leaves no unread mark).
pub fn record_completion(
    tx: &Transaction<'_>,
    chat_id: &str,
    now: i64,
) -> rusqlite::Result<Option<Completion>> {
    let row: Option<(String, String, Option<String>)> = tx
        .query_row(
            "SELECT c.title, COALESCE(p.name, ''), c.side_source_id FROM chats c
             JOIN projects p ON p.id = c.project_id WHERE c.id = ?1 AND c.archived = 0",
            [chat_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((title, project, side)) = row else {
        return Ok(None);
    };
    let last: String = tx
        .query_row(
            "SELECT text FROM messages WHERE chat_id = ?1 AND role = 'assistant' AND active = 1
             AND text != '' ORDER BY timestamp DESC, id DESC LIMIT 1",
            [chat_id],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or_default();
    let id = uuid::Uuid::new_v4().to_string();
    let preview = preview(&last);
    tx.execute(
        "INSERT INTO chat_completions(chat_id, id, preview, completed_at, read, dismissed)
         VALUES (?1, ?2, ?3, ?4, 0, 0)
         ON CONFLICT(chat_id) DO UPDATE SET id = excluded.id, preview = excluded.preview,
             completed_at = excluded.completed_at, read = 0, dismissed = 0",
        params![chat_id, id, preview, now],
    )?;
    if side.is_some() || crate::mute::is_muted(tx, chat_id)? {
        // Kept as the chat's read state, but never announced (no toast for a muted chat).
        return Ok(None);
    }
    Ok(Some(Completion {
        id,
        chat_id: chat_id.to_owned(),
        title: if title.trim().is_empty() {
            "Untitled".into()
        } else {
            title
        },
        project,
        preview,
        completed_at: now,
        read: false,
        dismissed: false,
    }))
}

/// Entering an active or stopped state drops the completion.
pub fn drop_completion(tx: &Transaction<'_>, chat_id: &str) -> rusqlite::Result<()> {
    tx.execute("DELETE FROM chat_completions WHERE chat_id = ?1", [chat_id])?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ops::tests::{harness, main};
    use serde_json::json;

    #[test]
    fn previews_are_one_line_and_cut_at_240() {
        assert_eq!(preview("  a\n\n b  "), "a b");
        let long = "x".repeat(300);
        let p = preview(&long);
        assert_eq!(p.chars().count(), PREVIEW_CHARS);
        assert!(p.ends_with('…'));
    }

    async fn create(h: &crate::ops::tests::Harness) -> String {
        let c = h
            .api
            .call(
                &main(),
                "chat_create",
                json!({"cwd": h.work.to_string_lossy()}),
            )
            .await
            .unwrap();
        c["id"].as_str().unwrap().to_owned()
    }

    #[tokio::test]
    async fn marks_clear_only_with_their_token() {
        let h = harness();
        let id = create(&h).await;
        let m1 = h
            .api
            .call(&main(), "unread_mark", json!({"chatId": id}))
            .await
            .unwrap();
        let t1 = m1["unread"]["markToken"].as_str().unwrap().to_owned();
        let m2 = h
            .api
            .call(&main(), "unread_mark", json!({"chatId": id}))
            .await
            .unwrap();
        let t2 = m2["unread"]["markToken"].as_str().unwrap().to_owned();
        assert_ne!(t1, t2, "re-marking replaces the token");
        let stale = h
            .api
            .call(&main(), "unread_clear", json!({"chatId": id, "token": t1}))
            .await
            .unwrap();
        assert_eq!(
            stale["unread"]["markToken"],
            t2.as_str(),
            "a stale read leaves the newer mark"
        );
        let cleared = h
            .api
            .call(&main(), "unread_clear", json!({"chatId": id, "token": t2}))
            .await
            .unwrap();
        assert!(cleared["unread"]["markToken"].is_null());
        let gone = h
            .api
            .call(&main(), "unread_mark", json!({"chatId": "nope"}))
            .await
            .unwrap_err();
        assert_eq!(gone.code, "not_found");
    }

    /// A muted chat's completion is kept as its read state but never announced.
    #[tokio::test]
    async fn a_muted_chats_completion_is_recorded_but_not_announced() {
        let h = harness();
        let id = create(&h).await;
        h.api
            .call(&main(), "chat_mute", json!({"chatId": id, "muted": true}))
            .await
            .unwrap();
        let k = h.db.write(|tx| record_completion(tx, &id, 5)).unwrap();
        assert!(k.is_none(), "no announcement for a muted chat");
        let got = h
            .api
            .call(&main(), "chat_get", json!({"chatId": id}))
            .await
            .unwrap();
        assert!(
            got["chat"]["unread"]["completionId"].is_string(),
            "the completion is still the chat's read state"
        );
        h.api
            .call(&main(), "chat_mute", json!({"chatId": id, "muted": false}))
            .await
            .unwrap();
        assert!(h
            .db
            .write(|tx| record_completion(tx, &id, 6))
            .unwrap()
            .is_some());
    }

    #[tokio::test]
    async fn completion_ack_needs_the_matching_id() {
        let h = harness();
        let id = create(&h).await;
        let k =
            h.db.write(|tx| record_completion(tx, &id, 5))
                .unwrap()
                .unwrap();
        let got = h
            .api
            .call(&main(), "chat_get", json!({"chatId": id}))
            .await
            .unwrap();
        assert_eq!(got["chat"]["unread"]["completionId"], k.id.as_str());
        h.api
            .call(
                &main(),
                "completion_ack",
                json!({"chatId": id, "completionId": "other"}),
            )
            .await
            .unwrap();
        let got = h
            .api
            .call(&main(), "chat_get", json!({"chatId": id}))
            .await
            .unwrap();
        assert_eq!(
            got["chat"]["unread"]["completionId"],
            k.id.as_str(),
            "a stale ack changes nothing"
        );
        let acked = h
            .api
            .call(
                &main(),
                "completion_ack",
                json!({"chatId": id, "completionId": k.id}),
            )
            .await
            .unwrap();
        assert!(acked["unread"]["completionId"].is_null());
    }

    struct AllArchived;
    impl crate::seams::ProjectGate for AllArchived {
        fn project_archived(&self, _tx: &Transaction<'_>, _p: &str) -> rusqlite::Result<bool> {
            Ok(true)
        }
    }

    #[tokio::test]
    async fn an_archived_project_refuses_restore_new_chats_and_sends() {
        let open = harness();
        let id = create(&open).await;
        open.api
            .call(&main(), "chat_archive", json!({"chatId": id}))
            .await
            .unwrap();
        // The same database, now behind a gate that calls every project archived.
        let gated = crate::ops::tests::harness_with(|s| {
            s.insert(std::sync::Arc::new(ProjectGates(std::sync::Arc::new(
                AllArchived,
            ))))
        });
        let id2 = gated
            .db
            .write(|tx| store::create_chat(tx, &gated.work.to_string_lossy(), None, None, 1))
            .unwrap();
        gated
            .db
            .write(|tx| tx.execute("UPDATE chats SET archived = 1 WHERE id = ?1", [&id2]))
            .unwrap();
        let r = gated
            .api
            .call(&main(), "chat_restore", json!({"chatId": id2}))
            .await
            .unwrap_err();
        assert_eq!(r.message, ARCHIVED_PROJECT);
        let c = gated
            .api
            .call(
                &main(),
                "chat_create",
                json!({"cwd": gated.work.to_string_lossy()}),
            )
            .await
            .unwrap_err();
        assert_eq!(c.code, "refused");
    }

    /// An untouched chat goes; one with a typed draft stays; asking is never an error.
    #[tokio::test]
    async fn only_an_untouched_chat_is_discarded() {
        let h = harness();
        let bare = create(&h).await;
        let typed = create(&h).await;
        h.api
            .call(
                &main(),
                "draft_save",
                json!({"chatId": typed, "text": "keep me", "revision": 10}),
            )
            .await
            .unwrap();
        async fn discard(h: &crate::ops::tests::Harness, id: &str) -> Value {
            h.api
                .call(&main(), "chat_discard_untouched", json!({"chatId": id}))
                .await
                .unwrap()
        }
        assert_eq!(discard(&h, &typed).await, json!({"discarded": false}));
        assert!(!h.sink.kinds().contains(&"chat_removed".to_owned()));
        assert_eq!(discard(&h, &bare).await, json!({"discarded": true}));
        assert!(h.sink.kinds().contains(&"chat_removed".to_owned()));
        let gone = h
            .api
            .call(&main(), "chat_get", json!({"chatId": bare}))
            .await
            .unwrap_err();
        assert_eq!(gone.code, "not_found");
        assert_eq!(discard(&h, &bare).await, json!({"discarded": false}));
        let kept = h
            .api
            .call(&main(), "chat_get", json!({"chatId": typed}))
            .await
            .unwrap();
        assert_eq!(kept["chat"]["draft"], "keep me");
        assert_eq!(kept["chat"]["archived"], false);
    }

    #[tokio::test]
    async fn archive_restore_and_delete_through_the_ops() {
        let h = harness();
        let id = create(&h).await;
        let refused = h
            .api
            .call(&main(), "chat_delete", json!({"chatId": id}))
            .await
            .unwrap_err();
        assert_eq!(refused.code, "refused");
        let a = h
            .api
            .call(&main(), "chat_archive", json!({"chatId": id}))
            .await
            .unwrap();
        assert_eq!(a["archived"], true);
        let again = h
            .api
            .call(&main(), "chat_archive", json!({"chatId": id}))
            .await
            .unwrap();
        assert_eq!(again["archived"], true, "idempotent");
        let r = h
            .api
            .call(&main(), "chat_restore", json!({"chatId": id}))
            .await
            .unwrap();
        assert_eq!(r["archived"], false);
        h.api
            .call(&main(), "chat_archive", json!({"chatId": id}))
            .await
            .unwrap();
        h.api
            .call(&main(), "chat_delete", json!({"chatId": id}))
            .await
            .unwrap();
        assert!(h.sink.kinds().contains(&"chat_removed".to_owned()));
        let missing = h
            .api
            .call(&main(), "chat_get", json!({"chatId": id}))
            .await
            .unwrap_err();
        assert_eq!(missing.code, "not_found");
    }
}
