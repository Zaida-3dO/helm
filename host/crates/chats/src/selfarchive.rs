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
//! - so does a call earlier in the turn that failed and that no later one put right (a message
//!   that failed to one chat is not put right by one that reached another);
//! - some failures lose nothing, since the chat saw the error and went on: Claude Code's own tools
//!   (files, the shell, the web), a tool that only reads, and a call that a hook refused.
//!
//! A chat that stays open gets a notice row naming the call and why, so it can put it right and
//! archive itself again. A message that reaches the chat before it has gone is answered first: it
//! drops the request, and so does the chat calling archive with `archived: false`. A chat that is
//! rolling over is archived by the roll over.
//!
//! Archiving another chat does not come through here.

use crate::runtime::{ChatRuntime, Shared};
use crate::types::ContextKind;
use helm_hosttools::HostToolRegistry;
use rusqlite::{Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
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
                "This chat was not archived: {} was still running when the agent stopped. It stays open, so you can check it and archive it again.",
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
/// else, or its worker is gone. Answers whether there was one.
pub(crate) fn forget(chat_id: &str) -> bool {
    PENDING.lock().unwrap().remove(chat_id).is_some()
}

/// Whether the chat is archived when its turn ends, if the turn went well.
pub(crate) fn asked(chat_id: &str) -> bool {
    PENDING.lock().unwrap().contains_key(chat_id) && !crate::rollover::rolling_over(chat_id)
}

/// What the transcript says when a message drops the request.
pub(crate) const STAYS_FOR_MESSAGE: &str =
    "This chat was not archived: a message arrived as it was closing, and is answered first.";

/// What became of a request to be archived.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Leaving {
    /// The chat is being archived.
    Archived,
    /// Something in the turn did not go well: the chat stays open, with a notice.
    StaysOpen,
}

/// The chat's turn has just ended and it is quiet: carry out a request it left, if the turn went
/// well. `None` when it left none, is archived already, is rolling over or has helpers to wind up.
pub(crate) fn on_turn_end(sh: &Arc<Shared>, chat_id: &str) -> Option<Leaving> {
    let call = PENDING.lock().unwrap().remove(chat_id)?;
    if crate::rollover::rolling_over(chat_id) {
        return None;
    }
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
    let why = match sh.db.snapshot(|tx| problem(tx, chat_id, call.as_deref())) {
        Ok(None) => match crate::manage::chat_archive(&seam.ctx, json!({"chatId": chat_id})) {
            Ok(chat) if chat["archived"] == true => return Some(Leaving::Archived),
            // Its helpers still work: it is asked to wind them up, and archived after that.
            Ok(_) => return None,
            Err(e) => {
                log::warn!("self-archive of {chat_id}: {}", e.message);
                format!(
                    "This chat was not archived ({}). It stays open, so you can archive it again.",
                    e.message.trim_end_matches('.')
                )
            }
        },
        Ok(Some(p)) => p.notice(),
        Err(e) => {
            log::warn!("self-archive check for {chat_id}: {e}");
            "This chat was not archived: Helm could not check that its other calls finished. It stays open, so you can archive it again.".to_owned()
        }
    };
    rt.add_context_row(chat_id, ContextKind::Notice, &why);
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
    let rows = calls_of_turn(tx, chat_id)?;
    let step = match call {
        Some(call) => step_of(tx, chat_id, call)?,
        None => Vec::new(),
    };
    for (id, name) in step.iter().filter(|(id, _)| Some(id.as_str()) != call) {
        let row = rows.iter().find(|r| r.id == *id);
        let what = match row {
            Some(r) if r.status == "complete" => continue,
            Some(r) if r.status == "error" => What::Failed(short_error(&r.text)),
            _ => What::Unfinished,
        };
        return Ok(Some(Problem {
            tool: row.map_or(short_name(name), Row::tool).to_owned(),
            what,
        }));
    }
    for (i, row) in rows.iter().enumerate() {
        if Some(row.id.as_str()) == call {
            continue;
        }
        let what = match (row.status.as_str(), &row.effect) {
            ("streaming" | "interrupted", _) => What::Unfinished,
            ("error", Some(effect)) if !row.text.starts_with(HOOK_REFUSAL) => {
                // The archive call counts as a later call: it is what puts an archive call that
                // was refused before it right.
                let put_right = rows[i + 1..].iter().any(|later| {
                    (later.status == "complete" || Some(later.id.as_str()) == call)
                        && later
                            .effect
                            .as_ref()
                            .is_some_and(|l| effect.put_right_by(l))
                });
                if put_right {
                    continue;
                }
                What::Failed(short_error(&row.text))
            }
            _ => continue,
        };
        return Ok(Some(Problem {
            tool: row.tool().to_owned(),
            what,
        }));
    }
    Ok(None)
}

/// How Claude Code starts the answer to a call that a hook refused.
const HOOK_REFUSAL: &str = "PreToolUse:";

/// The calls (id and tool name) of the assistant message that made call `call`.
fn step_of(tx: &Connection, chat_id: &str, call: &str) -> rusqlite::Result<Vec<(String, String)>> {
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
            return Ok(calls);
        }
    }
    Ok(Vec::new())
}

/// One tool result of the turn, as far as the check needs it.
struct Row {
    id: String,
    name: String,
    status: String,
    text: String,
    effect: Option<Effect>,
}

impl Row {
    /// The tool by the name the chat used for it: inside a generic call, the one it named.
    fn tool(&self) -> &str {
        match &self.effect {
            Some(effect) if self.name == GENERIC => &effect.tool,
            _ => &self.name,
        }
    }
}

/// The tool that calls any other by its name.
const GENERIC: &str = "app_mcp_call";

/// The turn's tool calls, oldest first: those since the message that opened it (a steer read in
/// the middle of a turn does not open one).
fn calls_of_turn(tx: &Connection, chat_id: &str) -> rusqlite::Result<Vec<Row>> {
    let mut st = tx.prepare(
        "SELECT COALESCE(tool_call_id, ''), COALESCE(tool_name, ''), status, text,
                CASE WHEN json_valid(details) THEN json_extract(details, '$.effect') END
         FROM messages
         WHERE chat_id = ?1 AND role = 'toolResult'
           AND id > (SELECT COALESCE(MAX(id), 0) FROM messages
                     WHERE chat_id = ?1 AND role = 'user'
                       AND COALESCE(json_extract(details, '$.mode'), '') <> 'steer')
         ORDER BY id",
    )?;
    let rows = st.query_map([chat_id], |r| {
        Ok(Row {
            id: r.get(0)?,
            name: short_name(&r.get::<_, String>(1)?).to_owned(),
            status: r.get(2)?,
            text: r.get(3)?,
            effect: r
                .get::<_, Option<String>>(4)?
                .and_then(|e| serde_json::from_str(&e).ok()),
        })
    })?;
    rows.collect()
}

/// What a call changes, kept with its row (`details.effect`) from its whole arguments, which the
/// row itself keeps only in part.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Effect {
    /// The tool that does it, whichever way it was called.
    tool: String,
    /// What it was aimed at: the arguments that name a thing or an action.
    aim: BTreeMap<String, String>,
}

/// The arguments that say what a call is aimed at.
const AIMS: [&str; 11] = [
    "action",
    "chatId",
    "id",
    "itemId",
    "item_id",
    "name",
    "path",
    "projectId",
    "scheduleId",
    "title",
    "to",
];

impl Effect {
    /// What the call changes, or `None` when a failure of it loses nothing: one of Claude Code's
    /// own tools, or one that only reads. `name` is the tool as Claude Code calls it, `source`
    /// which server it came from (with the real tool of a call through `app_mcp_call`).
    pub(crate) fn of(
        tools: &HostToolRegistry,
        name: &str,
        source: &Value,
        args: &Value,
    ) -> Option<Self> {
        let inner = source["tool"].as_str()?;
        let args = match short_name(name) {
            GENERIC if inner != GENERIC => &args["arguments"],
            _ => args,
        };
        let merged = tools.rewrite(inner, args).ok().flatten();
        let (tool, args) = match &merged {
            Some((member, args)) => (*member, args),
            None => (inner, args),
        };
        let (tool, reads) = match source["kind"].as_str()? {
            "host" => (
                tool.to_owned(),
                tools.get(tool).is_some_and(|t| !t.spec.mutating),
            ),
            "mcp" => {
                let tool = mcp_tool(source["server"].as_str().unwrap_or_default(), tool);
                let reads = only_reads(&tool);
                (tool, reads)
            }
            _ => return None,
        };
        if reads {
            return None;
        }
        let aim = AIMS
            .iter()
            .filter_map(|k| {
                let v = match &args[*k] {
                    Value::String(s) if !s.is_empty() => s.chars().take(200).collect::<String>(),
                    Value::Number(n) => n.to_string(),
                    _ => return None,
                };
                Some(((*k).to_owned(), v))
            })
            .collect();
        Some(Self { tool, aim })
    }

    /// Whether `later` did what this one failed to: the same tool, with nothing aimed elsewhere.
    /// An id may be given in full or by its start.
    fn put_right_by(&self, later: &Self) -> bool {
        self.tool == later.tool
            && self.aim.iter().all(|(k, a)| {
                later.aim.get(k).is_none_or(|b| {
                    a == b
                        || (k.to_lowercase().ends_with("id")
                            && a.len().min(b.len()) >= 8
                            && (a.starts_with(b.as_str()) || b.starts_with(a.as_str())))
                })
            })
    }
}

/// An MCP tool by one name, however it was called: by its own (`complete_item` of the server
/// `board`) or by the one the tool search gives (`mcp_board_complete_item_<hash>`, with the tool's
/// part cut to 20 characters).
fn mcp_tool(server: &str, tool: &str) -> String {
    if let Some((found, hash)) = tool.strip_prefix("mcp_").and_then(|t| t.rsplit_once('_')) {
        if hash.len() == 12 && hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            return found.to_owned();
        }
    }
    let clean = |s: &str| {
        s.to_lowercase()
            .replace(|c: char| !c.is_ascii_alphanumeric(), "_")
    };
    let short: String = clean(tool).chars().take(20).collect();
    format!("{}_{}", clean(server), short.trim_end_matches('_'))
}

/// Whether an MCP tool only reads, going by the words of its name.
fn only_reads(tool: &str) -> bool {
    const READS: [&str; 7] = ["fetch", "find", "get", "list", "query", "read", "search"];
    const CHANGES: [&str; 11] = [
        "add", "complete", "create", "delete", "mark", "remove", "save", "send", "set", "update",
        "write",
    ];
    let has = |words: &[&str]| tool.split('_').any(|w| words.contains(&w));
    has(&READS) && !has(&CHANGES)
}

/// A tool as the chat knows it: Claude Code's `mcp__<server>__` prefix is left off.
fn short_name(name: &str) -> &str {
    match name.strip_prefix("mcp__") {
        Some(rest) => rest.rsplit("__").next().unwrap_or(rest),
        None => name,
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
    fn a_call_is_known_by_what_it_changes_and_where_it_was_aimed() {
        let mut tools = HostToolRegistry::new();
        crate::tools::register_host_tools(&mut tools);
        let merged = helm_hosttools::surface::FACADES;
        tools.facade(*merged.iter().find(|f| f.name == "app_chat").unwrap());
        let effect = |name: &str, kind: &str, server: &str, tool: &str, args: &Value| {
            let source = json!({"kind": kind, "server": server, "tool": tool});
            Effect::of(&tools, name, &source, args)
        };
        let host = |tool: &str, args: Value| {
            effect(&format!("mcp__helm__{tool}"), "host", "Helm", tool, &args)
        };
        let board = |tool: &str, args: Value| {
            let name = format!("mcp__agent_standup__{tool}");
            effect(&name, "mcp", "agent_standup", tool, &args)
        };
        let generic = |kind: &str, tool: &str, args: Value| {
            let args = json!({"name": tool, "arguments": args});
            effect("mcp__helm__app_mcp_call", kind, "MCP", tool, &args)
        };
        let long = "x".repeat(5000);
        let hashed = "mcp_agent_standup_complete_item_0123456789ab";

        // Failures of these lose nothing.
        for (label, got) in [
            (
                "a shell command",
                effect("Bash", "native", "Claude Code", "Bash", &json!({})),
            ),
            ("a read", host("app_read_chat", json!({"chatId": "ben"}))),
            ("a board read", board("get_item", json!({"id": "a1"}))),
            (
                "a read by its found name",
                generic("mcp", "mcp_notes_search_notes_0123456789ab", json!({})),
            ),
            (
                "a call from before sources were kept",
                Effect::of(&tools, "x", &Value::Null, &Value::Null),
            ),
        ] {
            assert_eq!(got, None, "{label}");
        }

        // (the call that failed, a later one that worked, whether it did what the first was for)
        for (label, failed, later, right) in [
            (
                "the same message to the same chat, however long",
                host(
                    "app_send_message",
                    json!({"message": long, "chatId": "ben"}),
                ),
                host(
                    "app_send_message",
                    json!({"message": "short", "chatId": "ben"}),
                ),
                true,
            ),
            (
                "a message to another chat",
                host(
                    "app_send_message",
                    json!({"message": long, "chatId": "ben"}),
                ),
                host("app_send_message", json!({"message": long, "chatId": "cy"})),
                false,
            ),
            (
                "a merged tool, then the tool it stands for",
                host(
                    "app_chat",
                    json!({"action": "update", "chatId": "ben", "title": "A"}),
                ),
                host("app_update_chat", json!({"chatId": "ben", "title": "A"})),
                true,
            ),
            (
                "another action of a merged tool",
                host("app_chat", json!({"action": "update", "chatId": "ben"})),
                host("app_chat", json!({"action": "archive", "chatId": "ben"})),
                false,
            ),
            (
                "a board write by its own name, then through the generic tool",
                board("complete_item", json!({"id": "a1"})),
                generic("mcp", hashed, json!({"id": "a1", "summary": long})),
                true,
            ),
            (
                "the same write to another item",
                generic("mcp", hashed, json!({"id": "a1", "summary": long})),
                generic("mcp", hashed, json!({"id": "a12"})),
                false,
            ),
            (
                "an item named by the start of its id",
                board("add_note", json!({"itemId": "0123abcd-1"})),
                board("add_note", json!({"itemId": "0123abcd"})),
                true,
            ),
            (
                "a host tool through the generic tool",
                generic("host", "app_schedule", json!({"action": "create"})),
                host("app_schedule", json!({"action": "create"})),
                true,
            ),
        ] {
            let (failed, later) = (failed.expect(label), later.expect(label));
            assert_eq!(
                failed.put_right_by(&later),
                right,
                "{label}: {failed:?} {later:?}"
            );
        }
    }
}
