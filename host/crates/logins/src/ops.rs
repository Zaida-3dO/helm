//! The `api` ops of Settings > Passwords and of the cards for a shared login. No op returns a
//! password or a link, and all but one answer only a Helm window: host tools cannot run them
//! ([`helm_ipc::OpRegistry::window_only`]).
//!
//! | Op | Arguments | Answer |
//! |---|---|---|
//! | `logins_list` | | `{logins}` |
//! | `logins_save` | `{site, username, password}` | `{login, note?}` |
//! | `logins_set_enabled` | `{id, enabled}` | `{}` |
//! | `logins_delete` | `{id}` | `{}` |
//! | `logins_undo` | `{id}` | `{}` |
//! | `login_link_keep` | `{chatId, links, from?}` | `{kept}` |
//! | `login_cards` | | `{cards: [{id, chatId, stage, site, username, replaces, why?}]}` |
//! | `login_card_save` | `{id, site, username?}` | `{note?}` |
//! | `login_card_refuse` | `{id}` | `{}` |
//!
//! The chat a link was shared in is told only that its login was saved (site and user name) or
//! was not. `login_link_keep` is the one op the host may run: another PC carries a link here with
//! it. Its `from` moves the links held for a New chat draft to the chat made from it.

use crate::import::Stage;
use crate::secret::Password;
use crate::service::Logins;
use crate::store::Login;
use helm_chats::remote::RemoteSlot;
use helm_chats::submit::HostSend;
use helm_chats::types::SubmissionOrigin;
use helm_chats::ChatRuntime;
use helm_core::db::Database;
use helm_core::share_link::{self, LinkKeeper};
use helm_ipc::{ApiError, OpClass, OpCtx, OpRegistry};
use rusqlite::OptionalExtension;
use serde_json::{json, Value};
use std::sync::Arc;

pub const SAVE: &str = "logins_save";
const KEEP: &str = "login_link_keep";

/// A login as the window and a chat see it.
pub(crate) fn shown(l: &Login) -> Value {
    json!({
        "id": l.id,
        "label": l.label,
        "site": l.site,
        "username": l.username,
        "enabled": l.enabled,
        "paused": l.paused,
        "lastUsed": l.last_used,
    })
}

fn logins(ctx: &OpCtx) -> Result<Arc<Logins>, ApiError> {
    ctx.services.need::<Logins>()
}

fn text<'a>(args: &'a Value, key: &str) -> Result<&'a str, ApiError> {
    args.get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| ApiError::bad_args(format!("{key} is needed.")))
}

fn list(ctx: &OpCtx, _args: Value) -> Result<Value, ApiError> {
    let all = logins(ctx)?.list(helm_core::now_ms())?;
    Ok(json!({ "logins": all.iter().map(shown).collect::<Vec<_>>() }))
}

fn save(ctx: &OpCtx, mut args: Value) -> Result<Value, ApiError> {
    // Read by hand: a decoder's own error would quote what it could not read.
    let password = match args.as_object_mut().and_then(|o| o.remove("password")) {
        Some(Value::String(s)) => Password::new(s).map_err(ApiError::bad_args)?,
        _ => return Err(ApiError::bad_args("Type the password.")),
    };
    let (login, note) = logins(ctx)?.save(
        text(&args, "site")?,
        text(&args, "username")?,
        &password,
        helm_core::now_ms(),
    )?;
    Ok(json!({ "login": shown(&login), "note": note }))
}

fn set_enabled(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    let on = args
        .get("enabled")
        .and_then(Value::as_bool)
        .ok_or_else(|| ApiError::bad_args("enabled is needed."))?;
    logins(ctx)?.set_enabled(text(&args, "id")?, on)?;
    Ok(json!({}))
}

fn delete(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    logins(ctx)?.remove(text(&args, "id")?, helm_core::now_ms())?;
    Ok(json!({}))
}

fn undo(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    logins(ctx)?.undo_remove(text(&args, "id")?, helm_core::now_ms())?;
    Ok(json!({}))
}

fn keep(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    let logins = logins(ctx)?;
    let chat = text(&args, "chatId")?;
    let links = args
        .get("links")
        .and_then(Value::as_array)
        .ok_or_else(|| ApiError::bad_args("links is needed."))?;
    let mut kept = 0;
    if let Some(from) = args.get("from").and_then(Value::as_str) {
        kept += logins.move_links(from, chat)?;
    }
    for link in links.iter().filter_map(Value::as_str) {
        // Only what the matcher takes for a link is kept, in its plain form.
        for link in share_link::redact(link).map(|(_, l)| l).unwrap_or_default() {
            if logins.keep(chat, &link).is_none() {
                return Err(ApiError::internal("The login link could not be kept."));
            }
            kept += 1;
        }
    }
    Ok(json!({ "kept": kept }))
}

fn cards(ctx: &OpCtx, _args: Value) -> Result<Value, ApiError> {
    let remote = ctx.services.get::<RemoteSlot>().and_then(|s| s.get());
    let all = logins(ctx)?.cards(helm_core::now_ms())?;
    let service = logins(ctx)?;
    let here: Vec<Value> = all
        .iter()
        .filter_map(|(c, replaces)| {
            let away = remote
                .as_ref()
                .is_some_and(|r| r.owns(&c.chat_id).is_some());
            // A link on its way to the PC that runs its chat has its card there, unless that PC
            // will not take it. A login already read is held here alone.
            let why = service.refusal(&c.id).filter(|_| away);
            if away && c.stage == Stage::Waiting && why.is_none() {
                return None;
            }
            let mut card = json!({
                "id": c.id,
                "chatId": c.chat_id,
                "stage": c.stage.as_str(),
                "site": c.site,
                "username": c.username,
                "replaces": replaces,
            });
            if let Some(why) = why {
                card["stage"] = json!("stuck");
                card["why"] = json!(why);
            }
            Some(card)
        })
        .collect();
    Ok(json!({ "cards": here }))
}

/// Tell the chat a login was shared in what became of it, following it across a roll over.
fn tell(ctx: &OpCtx, chat_id: &str, words: String) {
    let (Some(rt), Some(db)) = (
        ctx.services.get::<ChatRuntime>(),
        ctx.services.get::<Database>(),
    ) else {
        return;
    };
    // A draft of the New chat page that never became a chat has no one to tell.
    if chat_id.is_empty() || chat_id.starts_with("draft:") {
        return;
    }
    let mut chat = chat_id.to_owned();
    for _ in 0..50 {
        let next: Option<String> = db
            .snapshot::<_, rusqlite::Error>(|tx| {
                tx.query_row(
                    "SELECT next_session_id FROM chats WHERE id = ?1",
                    [&chat],
                    |r| r.get(0),
                )
                .optional()
            })
            .ok()
            .flatten()
            .flatten();
        match next {
            Some(n) => chat = n,
            None => break,
        }
    }
    let sent = helm_chats::submit::host_send(
        &rt,
        HostSend {
            chat_id: &chat,
            submission_id: &uuid::Uuid::new_v4().to_string(),
            text: &words,
            origin: SubmissionOrigin::App,
            page: None,
            kind: None,
            wait: None,
        },
    );
    if let Err(e) = sent {
        log::warn!(
            "saved logins: the chat was not told about a shared login: {}",
            e.message
        );
    }
}

fn card_save(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    let (card, login, note) = logins(ctx)?.accept(
        text(&args, "id")?,
        text(&args, "site")?,
        args.get("username").and_then(Value::as_str).unwrap_or(""),
        helm_core::now_ms(),
    )?;
    tell(
        ctx,
        &card.chat_id,
        format!(
            "Saved login: the shared login was saved. Site: {}. User name: {}.",
            login.label, login.username
        ),
    );
    Ok(json!({ "note": note }))
}

fn card_refuse(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    let card = logins(ctx)?.discard(text(&args, "id")?)?;
    let why = match card.stage {
        Stage::Gone => "the link could not be read",
        Stage::Empty => "the link held no password",
        Stage::Waiting | Stage::Ready => "the person declined",
    };
    tell(
        ctx,
        &card.chat_id,
        format!("Saved login: the shared login was not saved; {why}."),
    );
    Ok(json!({}))
}

pub fn register_ops(reg: &mut OpRegistry) {
    reg.blocking("logins_list", OpClass::Blocking, list)
        .blocking(SAVE, OpClass::Maintenance, save)
        .blocking("logins_set_enabled", OpClass::Maintenance, set_enabled)
        .blocking("logins_delete", OpClass::Maintenance, delete)
        .blocking("logins_undo", OpClass::Maintenance, undo);
    reg.blocking(KEEP, OpClass::Blocking, keep)
        .blocking("login_cards", OpClass::Blocking, cards)
        .blocking("login_card_save", OpClass::Maintenance, card_save)
        .blocking("login_card_refuse", OpClass::Maintenance, card_refuse);
    for op in [
        "login_cards",
        "login_card_save",
        "login_card_refuse",
        "logins_list",
        SAVE,
        "logins_set_enabled",
        "logins_delete",
        "logins_undo",
    ] {
        reg.window_only(op);
    }
}
