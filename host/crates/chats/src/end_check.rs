//! The end-of-turn checks of chats as the `chatEndChecks` key of `app_get_settings`,
//! `app_update_settings` and `app_stage_settings`.
//!
//! The value maps a chat's id to the command its job is checked with, which the chat's worker runs
//! through a shell at the end of every turn, outside Claude Code's permission prompts. So a chat
//! stages setting or changing one and the user approves it on a card that shows the whole command;
//! clearing one is a chat's own to do. The worker asks for the command at each turn end
//! ([`QUESTION_TOOL`]), so a change counts at once, with no new worker.

use helm_core::db::Database;
use helm_hosttools::{JsonKey, SettingsExtension, StagedPart, ToolCtx, ToolError, ToolResult};
use rusqlite::{params, OptionalExtension, Transaction};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::Arc;

pub const KEY: &str = "chatEndChecks";
/// The worker's own question, never listed to an agent.
pub const QUESTION_TOOL: &str = "app_end_check_command";
/// The longest command (characters).
pub const MAX: usize = 2000;

fn sets_command(before: &Value, after: &Value) -> bool {
    after.as_str().is_some_and(|c| !c.trim().is_empty()) && before != after
}

const STAGED: &[StagedPart] = &[StagedPart::loosening(
    "*",
    "Helm would run this command by itself at the end of every turn, so you approve it.",
    sets_command,
)];

/// The command as it is stored: trimmed, and none when it is empty.
pub(crate) fn clean(command: Option<&str>) -> Result<Option<&str>, String> {
    let c = command.map(str::trim).filter(|c| !c.is_empty());
    if c.is_some_and(|c| c.chars().count() > MAX) {
        return Err(format!("endCheck is at most {MAX} characters."));
    }
    // The Windows shell runs only the first line and answers success for it.
    if c.is_some_and(|c| c.contains(['\r', '\n'])) {
        return Err("endCheck is one line: join commands with &&.".into());
    }
    Ok(c)
}

/// Store a chat's command (`None` clears it); false when there is no such chat here. It is a
/// setting and not activity, so `updated_at` stays as it is.
pub fn set(tx: &Transaction<'_>, chat: &str, command: Option<&str>) -> rusqlite::Result<bool> {
    let n = tx.execute(
        "UPDATE chats SET end_check = ?1 WHERE id = ?2",
        params![command, chat],
    )?;
    Ok(n > 0)
}

/// A chat's command, when it has one.
pub fn get(tx: &Transaction<'_>, chat: &str) -> rusqlite::Result<Option<String>> {
    Ok(tx
        .query_row("SELECT end_check FROM chats WHERE id = ?1", [chat], |r| {
            r.get::<_, Option<String>>(0)
        })
        .optional()?
        .flatten())
}

/// The answer to [`QUESTION_TOOL`]: the calling chat's command, or null.
pub(crate) fn question(ctx: &ToolCtx, _args: Value) -> ToolResult {
    let db = ctx
        .services
        .get::<Database>()
        .ok_or_else(|| ToolError::refused("The database is not open."))?;
    let command = db
        .snapshot(|tx| get(tx, &ctx.caller_chat_id))
        .map_err(|e| ToolError::refused(format!("The check could not be read: {e}")))?;
    Ok(json!({"command": command}))
}

fn all(tx: &Transaction<'_>) -> rusqlite::Result<BTreeMap<String, String>> {
    tx.prepare("SELECT id, end_check FROM chats WHERE end_check IS NOT NULL")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect()
}

fn load(tx: &Transaction<'_>) -> Result<Value, String> {
    Ok(json!(all(tx).map_err(|e| e.to_string())?))
}

/// Store a whole new map: a chat it does not name, or names with null, has no check.
fn save(tx: &Transaction<'_>, wanted: &Value) -> Result<Value, String> {
    let mut wanted: BTreeMap<String, Option<String>> = serde_json::from_value(wanted.clone())
        .map_err(|e| format!("{KEY} is {{chatId: command}}, each a command or null: {e}."))?;
    let had = all(tx).map_err(|e| e.to_string())?;
    for id in had.keys() {
        wanted.entry(id.clone()).or_default();
    }
    for (id, command) in wanted {
        let command = clean(command.as_deref())?;
        if command == had.get(&id).map(String::as_str) {
            continue;
        }
        if !set(tx, &id, command).map_err(|e| e.to_string())? && command.is_some() {
            return Err("There is no such chat on this PC.".into());
        }
    }
    load(tx)
}

/// The Approve card's lines: which chat, and the whole command.
fn card(tx: &Transaction<'_>, value: &Value) -> Vec<String> {
    let title = |id: &str| -> String {
        tx.query_row("SELECT title FROM chats WHERE id = ?1", [id], |r| r.get(0))
            .unwrap_or_else(|_| "a chat that is gone".into())
    };
    value
        .as_object()
        .into_iter()
        .flatten()
        .flat_map(|(id, command)| match command.as_str() {
            Some(c) => vec![
                format!(
                    "Runs at the end of every turn of \u{201c}{}\u{201d}:",
                    title(id)
                ),
                c.trim().to_owned(),
            ],
            None => vec![format!("\u{201c}{}\u{201d}: no check any more", title(id))],
        })
        .collect()
}

/// What to tell a chat that asked for a check: it is not saved; the next call is.
pub(crate) fn stage(chat: &str, command: &str) -> Value {
    json!({
        "saved": false,
        "why": "Helm would run this command by itself at the end of every turn, so it is not saved until the user approves it on one card.",
        "nextCall": {
            "tool": "app_stage_settings",
            "changes": {KEY: {chat: command}}
        }
    })
}

/// The extension to register as a [`helm_hosttools::SettingsExtensions`] entry.
pub fn settings_extension() -> Arc<dyn SettingsExtension> {
    let about = json!({
        "type": "object",
        "merge": true,
        "about": "The end-of-turn checks of chats on this PC, as {chatId: command}. The command runs in the chat's folder through a shell at the end of every turn, 55 seconds at most: exit code 0 lets the turn end, anything else sends the turn back once with the command's output, and a second failure ends it with a notice. Clearing one (null) is yours to do; setting or changing one makes Helm run a command, so you stage it with app_stage_settings and the user approves. Send only the chats to change.",
        "default": {},
    });
    JsonKey::new(
        KEY,
        "profiles_changed",
        about,
        || json!({}),
        |tx, _| load(tx),
        |tx, _, v| save(tx, v),
    )
    .staged(STAGED)
    .card(|tx, _, v| card(tx, v))
    .extension()
}
