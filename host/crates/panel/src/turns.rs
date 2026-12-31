//! Turn change sets (plan PN6): the files the agent changed in each turn, with net
//! counts, for the card under a completed turn.
//!
//! `review_turns {chatId, messageIds}` takes a page of at most 600 message ids. For each id that is
//! the last assistant reply of a completed turn, it collects that turn's file-change tool calls
//! (Edit, MultiEdit, Write that ended without error) and computes each file's net change
//! ([`crate::netchange`]). Files a Bash call changed (found by the worker comparing the checkout
//! before and after, kept as a `shellChanges` log entry) are listed too, without counts. Budgets: the last 64 turns of the page, 512 events per turn, 2,048
//! overall; anything cut is flagged. Each file's repository is found by probing upward for a
//! `.git` entry (which also finds worktrees and nested repositories), cached per request.

use crate::netchange::{self, Event, Net};
use helm_chats::session_log::FILE_TOOLS;
use rusqlite::{params, OptionalExtension, Transaction};
use serde::Serialize;
use serde_json::Value;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use ts_rs::TS;

pub const MAX_IDS: usize = 600;
pub const MAX_TURNS: usize = 64;
pub const MAX_EVENTS_PER_TURN: usize = 512;
pub const MAX_EVENTS: usize = 2048;

#[derive(Debug, Clone, Serialize, PartialEq, TS)]
#[serde(rename_all = "camelCase")]
pub struct TurnFile {
    pub path: String,
    pub repository_root: Option<String>,
    pub repository_path: String,
    #[ts(type = "number | null")]
    pub added: Option<u64>,
    #[ts(type = "number | null")]
    pub removed: Option<u64>,
    pub complete_counts: bool,
}

#[derive(Debug, Clone, Serialize, PartialEq, TS)]
#[serde(rename_all = "camelCase")]
pub struct TurnChanges {
    #[ts(type = "number")]
    pub message_id: i64,
    pub files: Vec<TurnFile>,
    pub truncated: bool,
}

struct Row {
    id: i64,
    role: String,
    tool: Option<String>,
    entry: Option<String>,
    status: String,
    timestamp: i64,
}

/// The events one tool call contributes, from its arguments (Claude Code's Edit/MultiEdit/Write).
pub fn events_of(tool: &str, args: &Value, result: &str) -> Option<(String, Vec<Event>, bool)> {
    let path = args.get("file_path").and_then(Value::as_str)?.to_owned();
    let s = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).map(str::to_owned);
    let evs = match tool {
        // Claude Code's Write result says whether it created the file or updated it.
        "Write" => vec![Event::Write {
            content: s(args, "content")?,
            created: result.starts_with("File created"),
        }],
        "Edit" => vec![Event::Edit {
            old: s(args, "old_string")?,
            new: s(args, "new_string")?,
            all: args
                .get("replace_all")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        }],
        "MultiEdit" => {
            let steps = args.get("edits")?.as_array()?;
            let evs: Vec<Event> = steps
                .iter()
                .filter_map(|e| {
                    Some(Event::Edit {
                        old: s(e, "old_string")?,
                        new: s(e, "new_string")?,
                        all: e
                            .get("replace_all")
                            .and_then(Value::as_bool)
                            .unwrap_or(false),
                    })
                })
                .collect();
            // A malformed step was dropped: the file's counts cannot be complete.
            let whole = evs.len() == steps.len();
            return Some((path, evs, whole));
        }
        _ => return None,
    };
    Some((path, evs, true))
}

/// The repository top above `file`, found by probing for `.git`, cached by folder.
fn repo_root(file: &Path, cache: &mut HashMap<PathBuf, Option<PathBuf>>) -> Option<PathBuf> {
    let mut chain = Vec::new();
    let mut cur = file.parent();
    let mut found = None;
    while let Some(dir) = cur {
        if let Some(hit) = cache.get(dir) {
            found = hit.clone();
            break;
        }
        chain.push(dir.to_path_buf());
        if std::fs::symlink_metadata(dir.join(".git")).is_ok() {
            found = Some(dir.to_path_buf());
            break;
        }
        cur = dir.parent();
    }
    for d in chain {
        cache.insert(d, found.clone());
    }
    found
}

/// The message rows of a chat's active branch, in order.
fn load_rows(tx: &Transaction<'_>, chat_id: &str) -> rusqlite::Result<Vec<Row>> {
    let mut st = tx.prepare(
        "SELECT id, role, tool_name, entry_id, status, timestamp FROM messages WHERE chat_id = ?1 AND active = 1 ORDER BY sequence, id",
    )?;
    let rows = st
        .query_map([chat_id], |r| {
            Ok(Row {
                id: r.get(0)?,
                role: r.get(1)?,
                tool: r.get(2)?,
                entry: r.get(3)?,
                status: r.get(4)?,
                timestamp: r.get(5)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(rows)
}

/// How many of a chat's latest messages and tool calls are read for the paths in them.
const PATH_ROWS: usize = 800;
/// The most paths a lookup is handed.
const MAX_PATHS: usize = 300;

/// The absolute paths a chat has been near, newest first: those written in its messages, those its
/// tools were given (files read and written, commands run) and the files its commands changed.
pub fn chat_paths(tx: &Transaction<'_>, chat_id: &str) -> rusqlite::Result<Vec<String>> {
    // A Bash call's changes are logged beside it, under `s:` where the call itself is `t:`.
    // The newest rows are picked by id first: joined before the cut, a long chat's whole log
    // would be read and sorted on every click.
    let mut st = tx.prepare(
        "SELECT m.tool_name IS NOT NULL, m.text, e.raw, s.raw
         FROM (SELECT id FROM messages
               WHERE chat_id = ?1 AND active = 1
                 AND (tool_name IS NOT NULL OR role IN ('user', 'assistant'))
               ORDER BY sequence DESC, id DESC LIMIT ?2) pick
         JOIN messages m ON m.id = pick.id
         LEFT JOIN entries e ON e.chat_id = m.chat_id AND e.entry_id = m.entry_id
           AND m.tool_name IS NOT NULL
         LEFT JOIN entries s ON s.chat_id = m.chat_id AND m.tool_name = 'Bash'
           AND s.entry_id = 's:' || substr(m.entry_id, 3)
         ORDER BY m.sequence DESC, m.id DESC",
    )?;
    let mut rows = st.query(params![chat_id, PATH_ROWS as i64])?;
    let mut out = Paths::default();
    while let Some(r) = rows.next()? {
        if !r.get::<_, bool>(0)? {
            out.scan(&r.get::<_, String>(1)?);
            continue;
        }
        for column in [2, 3] {
            let raw = r.get::<_, Option<String>>(column)?;
            let Some(raw) = raw.and_then(|r| serde_json::from_str::<Value>(&r).ok()) else {
                continue;
            };
            if raw.get("isError").and_then(Value::as_bool) == Some(true) {
                continue;
            }
            for p in raw
                .get("paths")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                out.add(p.as_str().unwrap_or_default());
            }
            let args = raw
                .get("args")
                .and_then(Value::as_str)
                .and_then(|a| serde_json::from_str::<Value>(a).ok());
            for (key, value) in args
                .as_ref()
                .and_then(Value::as_object)
                .into_iter()
                .flatten()
            {
                let Some(value) = value.as_str() else {
                    continue;
                };
                match key.as_str() {
                    "file_path" | "path" | "notebook_path" => out.add(value),
                    "command" => out.scan(value),
                    _ => {}
                }
            }
        }
        if out.list.len() >= MAX_PATHS {
            break;
        }
    }
    out.list.truncate(MAX_PATHS);
    Ok(out.list)
}

/// Paths in the order first met, each once whatever its case.
#[derive(Default)]
struct Paths {
    seen: std::collections::HashSet<String>,
    list: Vec<String>,
}

impl Paths {
    /// Keeps `p` when it is absolute: a drive, a `~` or a Git Bash `/c/` path.
    fn add(&mut self, p: &str) {
        let p = p.trim_end_matches(['/', '\\']);
        if starts_path(p.as_bytes()) && self.seen.insert(p.to_lowercase()) {
            self.list.push(p.to_owned());
        }
    }

    /// The paths written inside `text`. One with spaces is kept whole and up to its first space,
    /// since prose does not say which was meant; only the one that exists ever matters.
    fn scan(&mut self, text: &str) {
        let bytes = text.as_bytes();
        let mut next = 0;
        for (i, c) in text.char_indices() {
            if i < next || !starts_path(&bytes[i..]) {
                continue;
            }
            let before = text[..i].chars().next_back();
            if before.is_some_and(|b| c != '~' && (b.is_alphanumeric() || "_:/\\".contains(b))) {
                continue;
            }
            let rest = &text[i..];
            let end = rest
                .find(|c: char| c.is_control() || "<>\"|?*`;,()[]{}!".contains(c))
                .unwrap_or(rest.len());
            let run = &rest[..end];
            let cut = run.split_whitespace().next().unwrap_or_default();
            // A later path on the same line starts its own reading.
            next = i + cut.len().max(1);
            for p in [run.trim_end(), cut] {
                // Sentence punctuation and a `:12` or `:3-9` line suffix are not the path's.
                let p = p.trim_end_matches(['.', ':', '\'']);
                let p = match p.rsplit_once(':') {
                    Some((head, n))
                        if head.len() > 1 && n.chars().all(|c| c.is_ascii_digit() || c == '-') =>
                    {
                        head
                    }
                    _ => p,
                };
                if p.len() > 3 && p.len() <= 1024 {
                    self.add(p);
                }
            }
        }
    }
}

/// Whether these bytes open an absolute path: `X:\`, `X:/`, `~/`, `~\` or `/x/`.
fn starts_path(b: &[u8]) -> bool {
    let sep = |c: u8| c == b'/' || c == b'\\';
    match b {
        [d, b':', s, ..] => d.is_ascii_alphabetic() && sep(*s),
        [b'~', s, ..] => sep(*s),
        [b'/', d, b'/', ..] => d.is_ascii_alphabetic(),
        _ => false,
    }
}

/// Splits rows into turns at each user message.
fn split_turns(rows: &[Row]) -> Vec<std::ops::Range<usize>> {
    let mut turns: Vec<std::ops::Range<usize>> = Vec::new();
    let mut start = 0;
    for (i, r) in rows.iter().enumerate() {
        if r.role == "user" && i > start {
            turns.push(start..i);
            start = i;
        }
    }
    if start < rows.len() {
        turns.push(start..rows.len());
    }
    turns
}

/// Whether two spellings of a path name the same file: case and slash direction do not matter.
fn same_file(a: &str, b: &str) -> bool {
    let norm = |p: &str| p.replace('\\', "/").to_lowercase();
    norm(a) == norm(b)
}

/// The turn's running budgets, handed to [`add_shell_changes`].
struct Spent<'a> {
    count: &'a mut usize,
    budget: &'a mut usize,
    truncated: &'a mut bool,
    last_time: &'a mut Option<i64>,
}

/// Adds the files a Bash call changed (recorded by the worker as it compared the checkout before
/// and after the command) to the turn's files. There is no edit history for them, so their
/// counts are never complete; a file an edit tool also changed loses its counts too.
fn add_shell_changes(
    tx: &Transaction<'_>,
    chat_id: &str,
    row: &Row,
    files: &mut Vec<(String, Vec<Event>, bool)>,
    spent: &mut Spent<'_>,
) -> rusqlite::Result<()> {
    let Some(call) = row.entry.as_deref().and_then(|e| e.strip_prefix("t:")) else {
        return Ok(());
    };
    let raw: Option<String> = tx
        .query_row(
            "SELECT raw FROM entries WHERE chat_id = ?1 AND entry_id = ?2",
            params![chat_id, format!("s:{call}")],
            |x| x.get(0),
        )
        .optional()?;
    let Some(raw) = raw.and_then(|r| serde_json::from_str::<Value>(&r).ok()) else {
        return Ok(());
    };
    for path in raw
        .get("paths")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        match files.iter_mut().find(|(p, _, _)| same_file(p, path)) {
            Some((_, _, ok)) => *ok = false,
            None => {
                if *spent.count >= MAX_EVENTS_PER_TURN || *spent.budget == 0 {
                    *spent.truncated = true;
                    return Ok(());
                }
                *spent.count += 1;
                *spent.budget -= 1;
                files.push((path.to_owned(), Vec::new(), false));
            }
        }
        *spent.last_time = Some(row.timestamp);
    }
    Ok(())
}

/// What one turn's file-change tool calls amount to.
struct Gathered {
    /// Per file (first spelling of its path): the events in order and whether none was malformed.
    files: Vec<(String, Vec<Event>, bool)>,
    truncated: bool,
    /// When the last change was made.
    last_time: Option<i64>,
}

fn gather_turn(
    tx: &Transaction<'_>,
    chat_id: &str,
    rows: &[Row],
    budget: &mut usize,
) -> rusqlite::Result<Gathered> {
    let mut files: Vec<(String, Vec<Event>, bool)> = Vec::new();
    let mut truncated = false;
    let mut count = 0;
    let mut last_time = None;
    for r in rows {
        let Some(tool) = r.tool.as_deref() else {
            continue;
        };
        if tool == "Bash" && r.status == "complete" {
            add_shell_changes(
                tx,
                chat_id,
                r,
                &mut files,
                &mut Spent {
                    count: &mut count,
                    budget,
                    truncated: &mut truncated,
                    last_time: &mut last_time,
                },
            )?;
            continue;
        }
        if !FILE_TOOLS.contains(&tool) || r.status != "complete" {
            continue;
        }
        if count >= MAX_EVENTS_PER_TURN || *budget == 0 {
            truncated = true;
            break;
        }
        let Some(entry) = r.entry.as_deref() else {
            continue;
        };
        let raw: Option<String> = tx
            .query_row(
                "SELECT raw FROM entries WHERE chat_id = ?1 AND entry_id = ?2",
                params![chat_id, entry],
                |x| x.get(0),
            )
            .optional()?;
        let Some(raw) = raw.and_then(|r| serde_json::from_str::<Value>(&r).ok()) else {
            continue;
        };
        if raw.get("isError").and_then(Value::as_bool) == Some(true) {
            continue;
        }
        let args = raw
            .get("args")
            .and_then(Value::as_str)
            .and_then(|a| serde_json::from_str::<Value>(a).ok());
        let result = raw
            .get("result")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let Some((path, evs, whole)) = args.as_ref().and_then(|a| events_of(tool, a, result))
        else {
            truncated = true;
            continue;
        };
        count += 1;
        *budget -= 1;
        last_time = Some(r.timestamp);
        match files.iter_mut().find(|(p, _, _)| same_file(p, &path)) {
            Some((_, list, ok)) => {
                list.extend(evs);
                *ok &= whole;
            }
            None => files.push((path, evs, whole)),
        }
    }
    Ok(Gathered {
        files,
        truncated,
        last_time,
    })
}

pub fn review_turns(
    tx: &Transaction<'_>,
    chat_id: &str,
    ids: &[i64],
    chat_running: bool,
) -> rusqlite::Result<Vec<TurnChanges>> {
    let rows = load_rows(tx, chat_id)?;
    let turns = split_turns(&rows);
    let wanted: std::collections::HashSet<i64> = ids.iter().take(MAX_IDS).copied().collect();
    let mut out = Vec::new();
    let mut budget = MAX_EVENTS;
    let mut cache = HashMap::new();
    let last_turn = turns.len().saturating_sub(1);
    let mut picked: Vec<(usize, i64)> = Vec::new();
    for (ti, t) in turns.iter().enumerate() {
        // The turn's last assistant reply carries the card, once the turn is over.
        let Some(end) = rows[t.clone()].iter().rev().find(|r| r.role == "assistant") else {
            continue;
        };
        if !wanted.contains(&end.id) || (ti == last_turn && chat_running) {
            continue;
        }
        picked.push((ti, end.id));
    }
    let skip = picked.len().saturating_sub(MAX_TURNS);
    for (ti, message_id) in picked.into_iter().skip(skip) {
        let Gathered {
            files, truncated, ..
        } = gather_turn(tx, chat_id, &rows[turns[ti].clone()], &mut budget)?;
        let files = files
            .into_iter()
            .map(|(path, evs, whole)| {
                let Net {
                    added,
                    removed,
                    complete,
                } = netchange::net(&evs);
                let complete = complete && whole;
                let root = repo_root(Path::new(&path), &mut cache);
                let repository_path = match &root {
                    Some(r) => Path::new(&path)
                        .strip_prefix(r)
                        .map(|p| p.to_string_lossy().replace('\\', "/"))
                        .unwrap_or_else(|_| path.clone()),
                    None => path.clone(),
                };
                TurnFile {
                    repository_root: root.map(|r| r.to_string_lossy().into_owned()),
                    repository_path,
                    added: complete.then_some(added),
                    removed: complete.then_some(removed),
                    complete_counts: complete && !truncated,
                    path,
                }
            })
            .collect();
        out.push(TurnChanges {
            message_id,
            files,
            truncated: truncated || skip > 0,
        });
    }
    Ok(out)
}

/// One file's recorded change in a turn, as a unified diff of the edits the agent made.
#[derive(Debug, Clone, Serialize, PartialEq, TS)]
#[serde(rename_all = "camelCase")]
pub struct TurnDiff {
    /// Empty when the history cannot be turned into a diff (see `complete`).
    pub patch: String,
    /// False when some edit could not be verified or the file's earlier text is unknown.
    pub complete: bool,
    /// The `timestamp` of the last change to the file, as stored.
    #[ts(type = "number | null")]
    pub time: Option<i64>,
}

/// The recorded diff of `path` in the turn that ends with assistant message `message_id`.
/// `None` when that message does not end a finished turn, or the turn did not change the file.
pub fn review_turn_diff(
    tx: &Transaction<'_>,
    chat_id: &str,
    message_id: i64,
    path: &str,
    chat_running: bool,
) -> rusqlite::Result<Option<TurnDiff>> {
    let rows = load_rows(tx, chat_id)?;
    let turns = split_turns(&rows);
    let last_turn = turns.len().saturating_sub(1);
    let Some((ti, range)) = turns.iter().enumerate().find(|(_, t)| {
        rows[(*t).clone()]
            .iter()
            .rev()
            .find(|r| r.role == "assistant")
            .is_some_and(|end| end.id == message_id)
    }) else {
        return Ok(None);
    };
    if ti == last_turn && chat_running {
        return Ok(None);
    }
    let mut budget = MAX_EVENTS;
    let g = gather_turn(tx, chat_id, &rows[range.clone()], &mut budget)?;
    let Some((_, evs, whole)) = g.files.iter().find(|(p, _, _)| same_file(p, path)) else {
        return Ok(None);
    };
    let (patch, complete) = match netchange::patch(evs) {
        Some((patch, complete)) => (patch, complete && *whole && !g.truncated),
        None => (String::new(), false),
    };
    Ok(Some(TurnDiff {
        patch,
        complete,
        time: g.last_time,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use helm_core::db::{Database, MigrationRegistry};
    use serde_json::json;

    fn db() -> (tempfile::TempDir, Database) {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(&dir.path().join("t.sqlite3"), &MigrationRegistry::new()).unwrap();
        db.write(|tx| {
            tx.execute("INSERT INTO projects (id, name, path, created_at) VALUES ('p', 'p', 'C:/p', 0)", [])?;
            tx.execute("INSERT INTO chats (id, project_id, created_at, updated_at) VALUES ('c', 'p', 0, 0)", [])
        })
        .unwrap();
        (dir, db)
    }

    fn row(tx: &Transaction<'_>, seq: i64, role: &str, tool: Option<(&str, Value, bool)>) -> i64 {
        let entry = format!("e{seq}");
        tx.execute(
            "INSERT INTO messages (chat_id, source_key, role, tool_name, status, timestamp, sequence, entry_id) VALUES ('c', ?1, ?2, ?3, ?4, 0, ?5, ?1)",
            params![entry, role, tool.as_ref().map(|t| t.0), if tool.as_ref().is_some_and(|t| t.2) { "error" } else { "complete" }, seq],
        )
        .unwrap();
        if let Some((name, args, err)) = tool {
            let raw = json!({"id": entry, "type": "tool", "toolName": name, "args": args.to_string(), "isError": err, "result": "File created successfully"});
            tx.execute(
                "INSERT INTO entries (chat_id, entry_id, kind, raw) VALUES ('c', ?1, 'tool', ?2)",
                params![entry, raw.to_string()],
            )
            .unwrap();
        }
        tx.last_insert_rowid()
    }

    #[test]
    fn a_turns_recorded_diff_shows_its_edits_and_hides_nothing_it_cannot_prove() {
        let (_d, db) = db();
        let (end, running_end) = db
            .write(|tx| {
                row(tx, 1, "user", None);
                row(tx, 2, "toolResult", Some(("Edit", json!({"file_path": "C:/x/a.ts", "old_string": "keep\none\nkeep2", "new_string": "keep\ntwo\nkeep2"}), false)));
                row(tx, 3, "toolResult", Some(("Write", json!({"file_path": "C:/x/new.md", "content": "a\nb\n"}), false)));
                row(tx, 4, "toolResult", Some(("Edit", json!({"file_path": "C:/x/new.md", "old_string": "b", "new_string": "c"}), false)));
                let end = row(tx, 5, "assistant", None);
                row(tx, 6, "user", None);
                let running_end = row(tx, 7, "assistant", None);
                Ok::<_, rusqlite::Error>((end, running_end))
            })
            .unwrap();
        let get = |id: i64, path: &str, running: bool| {
            db.write(|tx| review_turn_diff(tx, "c", id, path, running))
                .unwrap()
        };
        let edit = get(end, "c:/X/A.ts", false).expect("a file the turn changed, any spelling");
        assert!(edit.complete);
        assert_eq!(
            edit.patch, "@@ @@ edit\n keep\n-one\n+two\n keep2\n",
            "an edit is shown with its own surrounding lines and no line numbers"
        );
        let made = get(end, "C:/x/new.md", false).unwrap();
        assert_eq!(
            made.patch, "@@ -0,0 +1,2 @@\n+a\n+c\n",
            "a created file is all additions of its final text"
        );
        assert!(get(end, "C:/x/other.ts", false).is_none());
        assert!(get(running_end, "C:/x/a.ts", true).is_none());
        assert!(get(end + 100, "C:/x/a.ts", false).is_none());
    }

    #[test]
    fn a_completed_turn_lists_its_files_with_net_counts() {
        let (_d, db) = db();
        let (end1, end2) = db
            .write(|tx| {
                row(tx, 1, "user", None);
                row(tx, 2, "toolResult", Some(("Edit", json!({"file_path": "C:/x/a.ts", "old_string": "one", "new_string": "two"}), false)));
                row(tx, 3, "toolResult", Some(("Edit", json!({"file_path": "C:/X/A.ts", "old_string": "two", "new_string": "three"}), false)));
                row(tx, 4, "toolResult", Some(("Write", json!({"file_path": "C:/x/new.md", "content": "a\nb\n"}), false)));
                row(tx, 5, "toolResult", Some(("Edit", json!({"file_path": "C:/x/failed.ts", "old_string": "a", "new_string": "b"}), true)));
                row(tx, 6, "toolResult", Some(("Bash", json!({"command": "ls"}), false)));
                // The worker found two files that command changed: one the Edit calls also changed
                // (another spelling of its path), one nothing else touched.
                tx.execute("UPDATE messages SET entry_id = 't:b1' WHERE sequence = 6", [])?;
                let paths = json!({"id": "s:b1", "type": "shellChanges", "paths": ["c:\\x\\A.ts", "C:/x/sed.txt"]});
                tx.execute("INSERT INTO entries (chat_id, entry_id, kind, raw) VALUES ('c', 's:b1', 'shellChanges', ?1)", params![paths.to_string()])?;
                let end1 = row(tx, 7, "assistant", None);
                row(tx, 8, "user", None);
                let end2 = row(tx, 9, "assistant", None);
                Ok::<_, rusqlite::Error>((end1, end2))
            })
            .unwrap();
        let out = db
            .write(|tx| review_turns(tx, "c", &[end1, end2], false))
            .unwrap();
        // The same calls, newest first, are where a bare file name is looked for; a failed one is not.
        let recent = db.write(|tx| chat_paths(tx, "c")).unwrap();
        assert_eq!(
            recent,
            ["c:\\x\\A.ts", "C:/x/sed.txt", "C:/x/new.md", "C:/X/A.ts"]
        );
        // Paths are read out of messages and commands too; an address is not one.
        db.write(|tx| {
            let said =
                "In `C:/x/My Notes/a.md:3`, /c/x/tree and ~/out/b.md. Not https://a.example/c/y.";
            tx.execute("UPDATE messages SET text = ?1 WHERE sequence = 7", [said])?;
            row(
                tx,
                10,
                "toolResult",
                Some(("Bash", json!({"command": "cd /d/work/w1; ls"}), false)),
            );
            Ok::<_, rusqlite::Error>(())
        })
        .unwrap();
        let named = db.write(|tx| chat_paths(tx, "c")).unwrap();
        for want in [
            "/d/work/w1",
            "C:/x/My Notes/a.md",
            "/c/x/tree",
            "~/out/b.md",
        ] {
            assert!(named.iter().any(|p| p == want), "{want}: {named:?}");
        }
        assert!(
            !named.iter().any(|p| p.starts_with("//") || p == "/c/y"),
            "{named:?}"
        );
        let t1 = out.iter().find(|t| t.message_id == end1).unwrap();
        let by: HashMap<_, _> = t1
            .files
            .iter()
            .map(|f| (f.path.as_str(), (f.added, f.removed, f.complete_counts)))
            .collect();
        assert_eq!(by.len(), 3, "same file in two spellings is one entry; failed and non-file tools are skipped: {by:?}");
        assert_eq!(
            by["C:/x/a.ts"],
            (None, None, false),
            "a shell command also changed it, so the edit counts are not the whole story"
        );
        assert_eq!(
            by["C:/x/sed.txt"],
            (None, None, false),
            "a file only a shell command changed is listed without counts"
        );
        assert_eq!(by["C:/x/new.md"], (Some(2), Some(0), true));
        assert!(out
            .iter()
            .find(|t| t.message_id == end2)
            .unwrap()
            .files
            .is_empty());
    }

    #[test]
    fn a_running_last_turn_has_no_card_yet_and_unrequested_ids_are_skipped() {
        let (_d, db) = db();
        let end = db
            .write(|tx| {
                row(tx, 1, "user", None);
                row(
                    tx,
                    2,
                    "toolResult",
                    Some((
                        "Write",
                        json!({"file_path": "C:/x/a", "content": "a"}),
                        false,
                    )),
                );
                Ok::<_, rusqlite::Error>(row(tx, 3, "assistant", None))
            })
            .unwrap();
        assert!(db
            .write(|tx| review_turns(tx, "c", &[end], true))
            .unwrap()
            .is_empty());
        assert_eq!(
            db.write(|tx| review_turns(tx, "c", &[end], false))
                .unwrap()
                .len(),
            1
        );
        assert!(db
            .write(|tx| review_turns(tx, "c", &[], false))
            .unwrap()
            .is_empty());
    }

    #[test]
    fn the_repository_root_is_found_upward_and_paths_made_relative() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join(".git")).unwrap();
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        let file = dir.path().join("src").join("gone.ts");
        let mut cache = HashMap::new();
        assert_eq!(
            repo_root(&file, &mut cache).as_deref(),
            Some(dir.path()),
            "works for a file that no longer exists"
        );
        assert!(cache.contains_key(&dir.path().join("src")));
    }

    #[test]
    fn tool_arguments_become_events() {
        let (p, e, whole) = events_of("MultiEdit", &json!({"file_path": "C:/a", "edits": [{"old_string": "a", "new_string": "b"}, {"old_string": "c", "new_string": "d", "replace_all": true}]}), "").unwrap();
        assert_eq!(p, "C:/a");
        assert_eq!(e.len(), 2);
        assert!(whole);
        let (_, e, whole) = events_of("MultiEdit", &json!({"file_path": "C:/a", "edits": [{"old_string": "a", "new_string": "b"}, {"broken": 1}]}), "").unwrap();
        assert_eq!(
            (e.len(), whole),
            (1, false),
            "a dropped step makes the file incomplete"
        );
        let created = |r: &str| {
            matches!(
                events_of("Write", &json!({"file_path": "C:/a", "content": "x"}), r)
                    .unwrap()
                    .1[0],
                Event::Write { created: true, .. }
            )
        };
        assert!(created("File created successfully at: C:/a"));
        assert!(!created("The file C:/a has been updated."));
        // Only the start of the result says so: a word inside a path or a message does not.
        assert!(!created("The file C:/created/a.txt has been updated."));
        assert!(!created("Error: File created elsewhere"));
        assert!(events_of("Read", &json!({"file_path": "C:/a"}), "").is_none());
        assert!(events_of("Edit", &json!({"file_path": "C:/a"}), "").is_none());
    }
}
