//! A chat that archives itself: held until its turn is over, and only if the turn went well.
//!
//! Archiving a chat stops its turn, and a turn stopped in the middle of a step cuts off whatever
//! else that step had running beside the archive call (a hand-off message sent in the same step,
//! for one). So `app_set_chat_archived` on the caller's own chat applies nothing: it leaves a note
//! ([`request`]) and the worker ends the turn once the step's other calls have returned. When the
//! turn is over, [`on_turn_end`] reads the transcript for every other call of the turn (the
//! archive call's own step first, then the earlier steps since the turn's opening message):
//!
//! - all of them finished without an error: the chat is archived;
//! - one failed, or had not finished when the turn ended: the chat stays open and a notice row
//!   names the call and says why, so the chat can put it right and archive itself again. A failed
//!   call that a later call of the same tool in the turn retried with success counts as put right:
//!   a hand-off that failed once and then went through does not keep the chat open. For Helm's own
//!   action tools (a chat action, a message, a board item) the retry must also aim at the same
//!   target: a message that failed to one chat is not put right by one that reached another.
//!
//! Archiving another chat does not come through here.

use crate::runtime::{ChatRuntime, Shared};
use crate::types::ContextKind;
use rusqlite::{Connection, OptionalExtension};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex};

/// Chats that asked to be archived when their turn ends, with the id of the call that asked.
static PENDING: LazyLock<Mutex<HashMap<String, Option<String>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// The call that did not go well, and how.
#[derive(Debug, PartialEq, Eq)]
struct Problem {
    tool: String,
    what: What,
}

#[derive(Debug, PartialEq, Eq)]
enum What {
    /// The call came back with an error (its text).
    Failed(String),
    /// The call had not come back when the turn ended.
    Unfinished,
}

impl Problem {
    /// What the chat's transcript says about it.
    fn notice(&self) -> String {
        match &self.what {
            What::Failed(error) => format!(
                "This chat was not archived: {} failed ({error}). It stays open, so you can fix that and archive it again.",
                self.tool
            ),
            What::Unfinished => format!(
                "This chat was not archived: {} had not finished when the turn ended. It stays open, so you can check it and archive it again.",
                self.tool
            ),
        }
    }
}

/// Note that this chat asked to be archived when its turn ends. `call` is the id of the tool
/// call that asked; asking again replaces the earlier request.
pub(crate) fn request(chat_id: &str, call: Option<&str>) {
    PENDING
        .lock()
        .unwrap()
        .insert(chat_id.to_owned(), call.map(str::to_owned));
}

/// Drop the chat's request: its turn was stopped on purpose, the chat was archived by someone
/// else, or its worker is gone.
pub(crate) fn forget(chat_id: &str) {
    PENDING.lock().unwrap().remove(chat_id);
}

/// The chat's turn has just ended and it is quiet: carry out a request it left, if the step it
/// came from went well.
pub(crate) fn on_turn_end(sh: &Arc<Shared>, chat_id: &str) {
    let Some(call) = PENDING.lock().unwrap().remove(chat_id) else {
        return;
    };
    let Some(seam) = sh.host.get().cloned() else {
        return;
    };
    let rt = ChatRuntime { sh: sh.clone() };
    let archived: Option<bool> = sh
        .db
        .snapshot(|tx| {
            tx.query_row("SELECT archived FROM chats WHERE id = ?1", [chat_id], |r| {
                r.get(0)
            })
            .optional()
        })
        .ok()
        .flatten();
    if archived != Some(false) {
        return;
    }
    match sh.db.snapshot(|tx| problem(tx, chat_id, call.as_deref())) {
        Ok(None) => {
            let id = chat_id.to_owned();
            sh.handle.spawn_blocking(move || {
                if let Err(e) = crate::manage::chat_archive(&seam.ctx, json!({"chatId": id})) {
                    log::warn!("self-archive of {id}: {}", e.message);
                }
            });
        }
        Ok(Some(p)) => rt.add_context_row(chat_id, ContextKind::Notice, &p.notice()),
        Err(e) => {
            log::warn!("self-archive check for {chat_id}: {e}");
            rt.add_context_row(
                chat_id,
                ContextKind::Notice,
                "This chat was not archived: Helm could not check that its other calls finished. It stays open, so you can archive it again.",
            );
        }
    }
}

/// The first other call of the turn that did not finish well, if any: the step `call` was made in
/// is read first (a step is one assistant message, which names every call it made), then every
/// earlier call of the turn.
fn problem(
    tx: &Connection,
    chat_id: &str,
    call: Option<&str>,
) -> rusqlite::Result<Option<Problem>> {
    let step = match call {
        Some(call) => step_of(tx, chat_id, call)?,
        None => None,
    };
    let Some(step) = step else {
        return problem_in_turn(tx, chat_id, call);
    };
    for (id, name) in step.iter().filter(|(id, _)| Some(id.as_str()) != call) {
        let row: Option<(String, String)> = tx
            .query_row(
                "SELECT status, text FROM messages WHERE chat_id = ?1 AND source_key = ?2",
                rusqlite::params![chat_id, format!("t:{id}")],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let what = match row {
            Some((status, _)) if status == "complete" => continue,
            Some((status, text)) if status == "error" => What::Failed(short_error(&text)),
            _ => What::Unfinished,
        };
        return Ok(Some(Problem {
            tool: short_name(name),
            what,
        }));
    }
    problem_in_turn(tx, chat_id, call)
}

/// The calls (id and tool name) of the assistant message that made call `call`.
fn step_of(
    tx: &Connection,
    chat_id: &str,
    call: &str,
) -> rusqlite::Result<Option<Vec<(String, String)>>> {
    let mut st = tx.prepare(
        "SELECT details FROM messages
         WHERE chat_id = ?1 AND role = 'assistant' AND instr(details, ?2) > 0
         ORDER BY id DESC LIMIT 5",
    )?;
    let rows = st.query_map(rusqlite::params![chat_id, call], |r| r.get::<_, String>(0))?;
    for details in rows {
        let Ok(d) = serde_json::from_str::<Value>(&details?) else {
            continue;
        };
        let calls: Vec<(String, String)> = d["tools"]
            .as_array()
            .map(|a| a.as_slice())
            .unwrap_or_default()
            .iter()
            .filter_map(|t| Some((t["id"].as_str()?.to_owned(), t["name"].as_str()?.to_owned())))
            .collect();
        if calls.iter().any(|(id, _)| id == call) {
            return Ok(Some(calls));
        }
    }
    Ok(None)
}

/// A call of the turn (since the message that opened it; a steer read mid-turn does not open one)
/// that never came back (still running, or cut off when the turn ended) or came back with an
/// error that no later call of the same tool in the turn put right.
fn problem_in_turn(
    tx: &Connection,
    chat_id: &str,
    call: Option<&str>,
) -> rusqlite::Result<Option<Problem>> {
    let mut st = tx.prepare(
        "SELECT COALESCE(tool_call_id, ''), COALESCE(tool_name, ''), status, text,
                CASE WHEN json_valid(details) THEN json_extract(details, '$.toolArgs') END
         FROM messages
         WHERE chat_id = ?1 AND role = 'toolResult'
           AND id > (SELECT COALESCE(MAX(id), 0) FROM messages
                     WHERE chat_id = ?1 AND role = 'user'
                       AND COALESCE(json_extract(details, '$.mode'), '') <> 'steer')
         ORDER BY id",
    )?;
    let rows = st
        .query_map([chat_id], |r| {
            Ok(Row {
                id: r.get(0)?,
                name: r.get(1)?,
                status: r.get(2)?,
                text: r.get(3)?,
                args: r.get::<_, Option<String>>(4)?.unwrap_or_default(),
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (i, row) in rows.iter().enumerate() {
        let Row {
            id,
            name,
            status,
            text,
            ..
        } = row;
        if Some(id.as_str()) == call {
            continue;
        }
        let what = match status.as_str() {
            "streaming" | "interrupted" => What::Unfinished,
            "error" => {
                let retried = rows[i + 1..].iter().any(|later| {
                    Some(later.id.as_str()) != call
                        && later.name == *name
                        && later.status == "complete"
                        && put_right_by(row, later)
                });
                if retried {
                    continue;
                }
                What::Failed(short_error(text))
            }
            _ => continue,
        };
        return Ok(Some(Problem {
            tool: short_name(name),
            what,
        }));
    }
    Ok(None)
}

/// One tool result of the turn, as far as the check needs it.
struct Row {
    id: String,
    name: String,
    status: String,
    text: String,
    /// The call's arguments as stored with the row (cut at 4096 bytes).
    args: String,
}

/// Where a call of Helm's own action tools was aimed.
#[derive(Debug, PartialEq, Eq)]
enum Target {
    /// Any other tool: the name is all that is compared.
    Any,
    /// An action tool aimed at this chat, message recipient or board item.
    At(String),
    /// An action tool whose target cannot be read (unparsable arguments, or a cut that lost the
    /// fields that name it): the tool's name is all that is compared, as for any other tool.
    Unread,
}

/// Whether the later successful call `later` puts right the failed call `earlier` (same tool
/// already known): for action tools, only when both aimed at the same target, as far as the
/// stored arguments still say.
fn put_right_by(earlier: &Row, later: &Row) -> bool {
    match (target(earlier), target(later)) {
        (Target::At(a), Target::At(b)) => a == b,
        _ => true,
    }
}

/// The target of a call, for the tools that act on something named in their arguments.
fn target(row: &Row) -> Target {
    let tool = short_name(&row.name);
    let board = row.name.starts_with("mcp__") && row.name.contains("standup");
    if !board && !["app_chat", "app_send_message", "app_mcp_call"].contains(&tool.as_str()) {
        return Target::Any;
    }
    // Arguments cut at the stored limit are no longer whole JSON. Their keys are written in
    // sorted order, so the short fields that name a chat or an action (`action`, `chatId`, `id`)
    // come before a long message body and are usually still whole in the part that was kept.
    // A call through the generic MCP tool keeps its server and tool after the arguments it
    // passes on, so a cut one cannot be read.
    let cut = row.args.len() >= 4096;
    let args = if cut {
        if tool == "app_mcp_call" {
            return Target::Unread;
        }
        Value::Object(whole_fields(&row.args))
    } else {
        match serde_json::from_str::<Value>(&row.args) {
            Ok(args) => args,
            Err(_) => return Target::Unread,
        }
    };
    let text = |v: &Value, key: &str| v[key].as_str().filter(|s| !s.is_empty()).map(str::to_owned);
    let item = |v: &Value| ["id", "itemId", "item_id"].iter().find_map(|k| text(v, k));
    let key = match tool.as_str() {
        "app_chat" => text(&args, "action")
            .zip(text(&args, "chatId"))
            .map(|(action, chat)| format!("{action}:{chat}")),
        "app_send_message" => text(&args, "chatId").or_else(|| text(&args, "to")),
        // A call through the generic MCP tool names the server and tool in its arguments, and
        // the board item (if any) in the arguments it passes on.
        "app_mcp_call" => text(&args, "server")
            .zip(text(&args, "tool"))
            .map(|(server, tool)| {
                let inner = args.get("args").or_else(|| args.get("arguments"));
                let item = inner.and_then(item).unwrap_or_default();
                format!("{server}:{tool}:{item}")
            }),
        // A cut board call names its item only if the item's field was kept.
        _ if cut => item(&args).map(|item| format!("{}:{item}", row.name)),
        _ => Some(format!("{}:{}", row.name, item(&args).unwrap_or_default())),
    };
    key.map_or(Target::Unread, Target::At)
}

/// The top-level fields of a JSON object cut short whose value is a string that was kept whole.
/// Reading stops at the first value that is not a string or at the cut.
fn whole_fields(cut: &str) -> serde_json::Map<String, Value> {
    let mut fields = serde_json::Map::new();
    let mut rest = cut.trim_start();
    let Some(r) = rest.strip_prefix('{') else {
        return fields;
    };
    rest = r;
    loop {
        rest = rest.trim_start().trim_start_matches(',').trim_start();
        let Some((key, r)) = string_literal(rest) else {
            return fields;
        };
        let Some(r) = r.trim_start().strip_prefix(':') else {
            return fields;
        };
        let Some((value, r)) = string_literal(r.trim_start()) else {
            return fields;
        };
        fields.insert(key, Value::String(value));
        rest = r;
    }
}

/// A whole JSON string literal at the start of `s`, decoded, and what follows it.
fn string_literal(s: &str) -> Option<(String, &str)> {
    if !s.starts_with('"') {
        return None;
    }
    let mut escaped = false;
    for (i, c) in s.char_indices().skip(1) {
        match c {
            _ if escaped => escaped = false,
            '\\' => escaped = true,
            '"' => {
                let text = serde_json::from_str::<String>(&s[..=i]).ok()?;
                return Some((text, &s[i + 1..]));
            }
            _ => {}
        }
    }
    None
}

/// A tool as the chat knows it: Claude Code's `mcp__<server>__` prefix is left off.
fn short_name(name: &str) -> String {
    match name.strip_prefix("mcp__") {
        Some(rest) => rest.rsplit("__").next().unwrap_or(rest).to_owned(),
        None => name.to_owned(),
    }
}

/// The first line of an error, cut to a length a notice can carry.
fn short_error(text: &str) -> String {
    let line = text.lines().next().unwrap_or_default().trim();
    match line.char_indices().nth(200) {
        Some((end, _)) => format!("{}...", &line[..end]),
        None => line.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cut_call_is_read_as_far_as_its_whole_fields_go() {
        let long = "x".repeat(5000);
        let row = |name: &str, args: Value| Row {
            id: String::new(),
            name: name.to_owned(),
            status: "error".to_owned(),
            text: String::new(),
            args: crate::session_log::cut(&args.to_string(), 4096).to_owned(),
        };
        let send = "mcp__helm__app_send_message";
        let rows = [
            (
                "a long hand-off keeps its chat",
                row(send, json!({"chatId": "ben", "message": long})),
                Target::At("ben".to_owned()),
            ),
            (
                "a long hand-off by name only cannot be read",
                row(send, json!({"message": long, "to": "Ben"})),
                Target::Unread,
            ),
            (
                "a chat action keeps its action and chat",
                row(
                    "mcp__helm__app_chat",
                    json!({"action": "update", "chatId": "c\"y", "note": long}),
                ),
                Target::At("update:c\"y".to_owned()),
            ),
            (
                "a cut generic call cannot be read",
                row(
                    "mcp__helm__app_mcp_call",
                    json!({"args": {"id": "a1", "note": long}, "server": "s", "tool": "t"}),
                ),
                Target::Unread,
            ),
            (
                "a short hand-off is read whole",
                row(send, json!({"message": "hi", "to": "Ben"})),
                Target::At("Ben".to_owned()),
            ),
            (
                "any other tool",
                row("Bash", json!({"command": long})),
                Target::Any,
            ),
        ];
        for (label, row, want) in rows {
            assert_eq!(target(&row), want, "{label}");
        }
    }
}
