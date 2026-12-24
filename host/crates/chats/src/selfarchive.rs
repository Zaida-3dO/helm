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
//!   a hand-off that failed once and then went through does not keep the chat open.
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
        "SELECT COALESCE(tool_call_id, ''), COALESCE(tool_name, ''), status, text FROM messages
         WHERE chat_id = ?1 AND role = 'toolResult'
           AND id > (SELECT COALESCE(MAX(id), 0) FROM messages
                     WHERE chat_id = ?1 AND role = 'user'
                       AND COALESCE(json_extract(details, '$.mode'), '') <> 'steer')
         ORDER BY id",
    )?;
    let rows = st
        .query_map([chat_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (i, (id, name, status, text)) in rows.iter().enumerate() {
        if Some(id.as_str()) == call {
            continue;
        }
        let what = match status.as_str() {
            "streaming" | "interrupted" => What::Unfinished,
            "error" => {
                let retried = rows[i + 1..]
                    .iter()
                    .any(|(_, later, status, _)| later == name && status == "complete");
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
