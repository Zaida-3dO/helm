//! A chat that archives itself: held until its turn is over, and only if the turn went well.
//!
//! Archiving a chat stops its turn, and a turn stopped in the middle of a step cuts off whatever
//! else that step had running beside the archive call (a hand-off message sent in the same step,
//! for one). So `app_set_chat_archived` on the caller's own chat applies nothing: it leaves a note
//! ([`request`]) and the worker ends the turn once the step's other calls have returned. When the
//! turn is over, [`on_turn_end`] reads the transcript for the turn's other calls:
//!
//! - a call of the archive call's own step that failed, or any call that had not finished when the
//!   turn ended, keeps the chat open;
//! - so does a hand-off that never went through: a message, a change to a chat or a task-board
//!   write earlier in the turn that failed, with no later success aimed at the same target (a
//!   message that failed to one chat is not put right by one that reached another);
//! - any other failed call does not: the chat saw the error and went on, and a read that failed or
//!   a call a hook refused is no reason to keep a finished chat.
//!
//! A chat that stays open gets a notice row naming the call and why, so it can put it right and
//! archive itself again.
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

/// Whether the chat has asked to be archived when its turn ends.
pub(crate) fn asked(chat_id: &str) -> bool {
    PENDING.lock().unwrap().contains_key(chat_id)
}

/// What became of a request to be archived.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Leaving {
    /// The chat is being archived.
    Archived,
    /// Something in the turn did not go well: the chat stays open, with a notice.
    StaysOpen,
}

/// The chat's turn has just ended and it is quiet: carry out a request it left, if the turn went
/// well. `None` when it left none (or is archived already).
pub(crate) fn on_turn_end(sh: &Arc<Shared>, chat_id: &str) -> Option<Leaving> {
    let call = PENDING.lock().unwrap().remove(chat_id)?;
    let Some(seam) = sh.host.get().cloned() else {
        return Some(Leaving::StaysOpen);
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
        return None;
    }
    match sh.db.snapshot(|tx| problem(tx, chat_id, call.as_deref())) {
        Ok(None) => {
            let id = chat_id.to_owned();
            sh.handle.spawn_blocking(move || {
                if let Err(e) = crate::manage::chat_archive(&seam.ctx, json!({"chatId": id})) {
                    log::warn!("self-archive of {id}: {}", e.message);
                }
            });
            return Some(Leaving::Archived);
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
    Some(Leaving::StaysOpen)
}

/// The first other call of the turn that keeps the chat open, if any: the step `call` was made in
/// is read first (a step is one assistant message, which names every call it made), then the
/// turn's earlier calls.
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
/// that never came back (still running, or cut off when the turn ended), or a hand-off that failed
/// and that no later call put right. The archive call counts as a later call: it is what puts an
/// archive call that was refused before it right.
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
                let Some(aim) = hand_off(row) else {
                    continue;
                };
                let put_right = rows[i + 1..].iter().any(|later| {
                    (later.status == "complete" || Some(later.id.as_str()) == call)
                        && hand_off(later).is_some_and(|l| aim.put_right_by(&l))
                });
                if put_right {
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

/// A call that hands something on: what it does and what it was aimed at.
#[derive(Debug, PartialEq, Eq)]
struct HandOff {
    /// `message`, `chat <action>` or `board <tool>`.
    what: String,
    /// The chat, recipient or board item; `None` when the stored arguments no longer say.
    target: Option<String>,
}

impl HandOff {
    /// Whether `later` did what this one failed to: the same thing, to the same target as far as
    /// both still name theirs. An id may be given in full or by its start.
    fn put_right_by(&self, later: &HandOff) -> bool {
        self.what == later.what
            && match (&self.target, &later.target) {
                (Some(a), Some(b)) => {
                    a == b || (a.len().min(b.len()) >= 8 && (a.starts_with(b) || b.starts_with(a)))
                }
                _ => true,
            }
    }
}

/// The hand-off a call makes, or `None` for any other call. A tool counts the same whether it was
/// called by its own name, through the merged chat tool or through the generic MCP tool.
fn hand_off(row: &Row) -> Option<HandOff> {
    let args = args_of(row);
    let tool = short_name(&row.name);
    if tool != "app_mcp_call" {
        return hand_off_by(&row.name, &tool, &args);
    }
    // The real tool's name is stored after its arguments, so a call cut at the stored limit has
    // lost it: such a call is not judged.
    let name = args["name"].as_str()?;
    let inner = args.get("arguments").cloned().unwrap_or_default();
    hand_off_by(name, &short_name(name), &inner)
}

fn hand_off_by(name: &str, tool: &str, args: &Value) -> Option<HandOff> {
    let text = |key: &str| {
        args[key]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };
    let first = |keys: &[&str]| keys.iter().find_map(|k| text(k));
    let made = |what: String, target| Some(HandOff { what, target });
    match tool {
        "app_send_message" => made("message".into(), first(&["chatId", "to"])),
        "app_chat" => made(
            format!("chat {}", text("action").unwrap_or_default()),
            text("chatId"),
        ),
        "app_set_chat_archived" => made("chat archive".into(), text("chatId")),
        "app_update_chat" => made("chat update".into(), text("chatId")),
        "app_telegram_send" | "app_telegram_group_send" | "app_gmail_send" => {
            made(tool.to_owned(), None)
        }
        _ => {
            let write = board_write(name)?;
            made(
                format!("board {write}"),
                first(&["id", "itemId", "item_id"]),
            )
        }
    }
}

/// The task-board tool a name stands for, when it is one that writes: `mcp__<server>__<tool>`, or
/// the generic MCP tool's `mcp_<server>_<tool>_<hash>`.
fn board_write(name: &str) -> Option<&str> {
    let at = name.find("standup")? + "standup".len();
    let tool = name[at..].trim_start_matches('_');
    let tool = match tool.rsplit_once('_') {
        Some((t, hash)) if hash.len() == 12 && hash.bytes().all(|b| b.is_ascii_hexdigit()) => t,
        _ => tool,
    };
    let reads = ["get_", "list_", "read_", "search"];
    (!tool.is_empty() && !reads.iter().any(|r| tool.starts_with(r))).then_some(tool)
}

/// The call's arguments. Those cut at the stored limit are no longer whole JSON; their keys are
/// written in sorted order, so the short fields that name a chat or an action (`action`, `chatId`,
/// `id`) come before a long message body and are usually still whole in the part that was kept.
fn args_of(row: &Row) -> Value {
    match serde_json::from_str(&row.args) {
        Ok(args) => args,
        Err(_) => Value::Object(whole_fields(&row.args)),
    }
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
    fn a_hand_off_is_known_by_what_it_does_and_where_it_was_aimed() {
        let long = "x".repeat(5000);
        let row = |name: &str, args: Value| Row {
            id: String::new(),
            name: name.to_owned(),
            status: "error".to_owned(),
            text: String::new(),
            args: crate::session_log::cut(&args.to_string(), 4096).to_owned(),
        };
        let send = "mcp__helm__app_send_message";
        let generic = "mcp__helm__app_mcp_call";
        let board = "mcp_agent_standup_complete_item_0123456789ab";
        let rows = [
            (
                "a long hand-off keeps its chat",
                row(send, json!({"chatId": "ben", "message": long})),
                Some(("message", Some("ben"))),
            ),
            (
                "a long hand-off by name only cannot be read",
                row(send, json!({"message": long, "to": "Ben"})),
                Some(("message", None)),
            ),
            (
                "a chat action keeps its action and chat",
                row(
                    "mcp__helm__app_chat",
                    json!({"action": "update", "chatId": "c\"y", "note": long}),
                ),
                Some(("chat update", Some("c\"y"))),
            ),
            (
                "a board write through the generic tool",
                row(generic, json!({"name": board, "arguments": {"id": "a1"}})),
                Some(("board complete_item", Some("a1"))),
            ),
            (
                "the same board write by its own name",
                row("mcp__agent_standup__complete_item", json!({"id": "a1"})),
                Some(("board complete_item", Some("a1"))),
            ),
            (
                "a board read",
                row("mcp__agent_standup__get_item", json!({"id": "a1"})),
                None,
            ),
            (
                "another tool through the generic tool",
                row(generic, json!({"name": "notes__nudge", "arguments": {}})),
                None,
            ),
            (
                "any other tool",
                row("Bash", json!({"command": long})),
                None,
            ),
        ];
        for (label, row, want) in rows {
            let got = hand_off(&row);
            let got = got.as_ref().map(|h| (h.what.as_str(), h.target.as_deref()));
            assert_eq!(got, want, "{label}");
        }
        let to = |target: Option<&str>| HandOff {
            what: "board note".into(),
            target: target.map(str::to_owned),
        };
        for (a, b, right) in [
            (Some("0123abcd-1"), Some("0123abcd"), true),
            (Some("a1"), Some("a12"), false),
            (Some("a1"), None, true),
        ] {
            assert_eq!(to(a).put_right_by(&to(b)), right, "{a:?} {b:?}");
        }
    }
}
