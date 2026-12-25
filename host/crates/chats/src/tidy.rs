//! Giving disk space back, on a thread of its own once the window is up ([`run`]).
//!
//! The session log is the whole record of a chat; the database holds what is shown and searched.
//! Nothing here removes anything a chat has said or done. At each start:
//!
//! 1. files a delete could not remove last time go, and so do the launch folders of the last run
//!    (each launch writes its own);
//! 2. the database is brought level with the logs ([`catchup::check_logs`]). The first time, what
//!    earlier versions copied from the log into the database as well goes ([`slim`]);
//! 3. the folders of plain text are compressed by the file system;
//! 4. once the chats have been quiet for a while, a database with a lot of empty pages is
//!    written again without them.
//!
//! Each step can be cut short at any point and carries on at the next start.

use crate::runtime::ChatRuntime;
use crate::{catchup, delete, session_log};
use helm_core::db::Database;
use helm_core::profile::Profile;
use serde_json::{json, Value};
use std::collections::HashSet;
use std::path::Path;
use std::time::Duration;

/// Where the last run's launch folders wait to be removed.
const OLD_LAUNCHES: &str = "workers-old";
/// Folders of text files that are only ever read whole or added to.
const TEXT_FOLDERS: [&str; 2] = ["sessions", "artifacts"];
/// How long no chat may have been working before the database is written again: writing waits
/// while that lasts.
const QUIET: Duration = Duration::from_secs(10 * 60);
const LOOK_EVERY: Duration = Duration::from_secs(60);

/// Before any worker starts: put the last run's launch folders aside, for [`run`] to remove.
pub fn set_launches_aside(profile: &Profile) {
    // One that is still there from last time keeps the name; this run's folders then wait for the
    // next start.
    let _ = std::fs::rename(profile.path("workers"), profile.path(OLD_LAUNCHES));
}

pub fn run(runtime: &ChatRuntime, profile: &Profile) {
    let db = &runtime.sh.db;
    let n = delete::run_cleanup(db, &profile.path(""));
    if n > 0 {
        log::info!("file cleanup: {n} leftover paths settled");
    }
    remove_old_launches(&profile.path(OLD_LAUNCHES));
    catchup::check_logs(runtime, profile);
    for folder in TEXT_FOLDERS {
        let path = profile.path(folder);
        if let Err(e) = helm_platform::fs::compress_folder(&path) {
            if e.kind() != std::io::ErrorKind::NotFound {
                log::warn!("{folder} not compressed: {e}");
            }
        }
    }
    rewrite_when_quiet(runtime);
}

fn remove_old_launches(folder: &Path) {
    match std::fs::remove_dir_all(folder) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            log::warn!("the last run's launch folders are not all removed: {e}");
        }
        _ => {}
    }
}

fn rewrite_when_quiet(runtime: &ChatRuntime) {
    let db = &runtime.sh.db;
    if !db.is_wasteful().unwrap_or(false) {
        return;
    }
    let mut quiet = Duration::ZERO;
    while quiet < QUIET {
        std::thread::sleep(LOOK_EVERY);
        quiet = if runtime.busy_chats().is_empty() {
            quiet + LOOK_EVERY
        } else {
            Duration::ZERO
        };
    }
    let size = || std::fs::metadata(db.path()).map_or(0, |m| m.len()) / 1_000_000;
    let (before, began) = (size(), std::time::Instant::now());
    match db.rewrite() {
        Ok(true) => log::info!(
            "database written again without its empty pages: {before} MB before, {} MB now, {} s",
            size(),
            began.elapsed().as_secs()
        ),
        Ok(false) => log::warn!("database not written again: too little room on the disk"),
        Err(e) => log::warn!("database not written again: {e}"),
    }
}

/// Take out of the database what earlier versions copied there from the chat's log and nothing
/// reads: the log entry itself and, on the assistant's rows, what each tool was called with (the
/// call's own row has it). Only entries the log is seen to hold word for word are touched; a chat
/// whose log cannot be read keeps everything.
pub(crate) fn slim(db: &Database, sessions: &Path, chat_id: &str) -> Result<(), SlimError> {
    let log = session_log::read(&session_log::log_path(sessions, chat_id))?;
    let copies: Vec<(String, String)> = db.snapshot(|tx| {
        let mut st =
            tx.prepare("SELECT entry_id, raw FROM entries WHERE chat_id = ?1 AND raw <> ''")?;
        let rows = st.query_map([chat_id], |r| Ok((r.get(0)?, r.get(1)?)))?;
        rows.collect::<rusqlite::Result<_>>()
    })?;
    let copies: std::collections::HashMap<String, String> = copies.into_iter().collect();
    let held: HashSet<String> = log
        .entries
        .into_iter()
        .filter(|entry| !session_log::keeps_raw(entry))
        .filter_map(|entry| {
            let id = entry.get("id")?.as_str()?.to_owned();
            let copy: Value = serde_json::from_str(copies.get(&id)?).ok()?;
            (copy == Value::Object(entry)).then_some(id)
        })
        .collect();
    if held.is_empty() {
        return Ok(());
    }
    db.write(|tx| {
        let mut clear =
            tx.prepare("UPDATE entries SET raw = '' WHERE chat_id = ?1 AND entry_id = ?2")?;
        for id in &held {
            clear.execute((chat_id, id))?;
        }
        let mut st = tx.prepare(
            "SELECT id, source_key, details FROM messages
             WHERE chat_id = ?1 AND role = 'assistant' AND instr(details, '\"tools\"') > 0",
        )?;
        let rows: Vec<(i64, String, String)> = st
            .query_map([chat_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<rusqlite::Result<_>>()?;
        let mut store = tx.prepare("UPDATE messages SET details = ?2 WHERE id = ?1")?;
        for (id, key, details) in rows {
            if !held.contains(&key) {
                continue;
            }
            let Ok(mut details) = serde_json::from_str::<Value>(&details) else {
                continue;
            };
            let Some(tools) = details.get_mut("tools").and_then(Value::as_array_mut) else {
                continue;
            };
            for tool in tools.iter_mut().filter_map(Value::as_object_mut) {
                tool.insert("args".into(), json!(""));
                tool.insert("truncated".into(), json!(false));
            }
            store.execute((id, details.to_string()))?;
        }
        Ok::<_, rusqlite::Error>(())
    })?;
    Ok(())
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum SlimError {
    #[error(transparent)]
    Log(#[from] session_log::LogError),
    #[error(transparent)]
    Db(#[from] rusqlite::Error),
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema::tests::temp_db;
    use serde_json::Map;

    #[test]
    fn only_copies_the_log_holds_word_for_word_leave_the_database() {
        let (dir, db) = temp_db();
        let (sessions, artifacts) = (dir.path().join("sessions"), dir.path().join("artifacts"));
        std::fs::create_dir_all(&sessions).unwrap();
        let tools =
            json!([{"id": "1", "name": "Bash", "args": "{\"command\":\"ls\"}", "truncated": true}]);
        let assistant = |id: &str| {
            json!({"type": "message", "id": id, "timestamp": 1, "role": "assistant", "text": "said",
                   "thinking": "thought", "status": "complete", "details": {"stopReason": "end", "tools": tools}})
        };
        let tool = |id: &str, name: &str| {
            json!({"type": "tool", "id": id, "timestamp": 1, "toolCallId": id, "toolName": name,
                   "args": "{\"command\":\"ls\"}", "result": "out", "isError": false, "startedAt": 1, "endedAt": 2})
        };
        let mut other = assistant("m:other");
        other["text"] = json!("said something else");
        // (entry as the log has it, as the database has it, whether the copy goes)
        let entries: [(Option<Value>, Value, bool); 6] = [
            (Some(assistant("m:1")), assistant("m:1"), true),
            (Some(tool("t:1", "Bash")), tool("t:1", "Bash"), true),
            (Some(tool("t:2", "Edit")), tool("t:2", "Edit"), false),
            (
                Some(
                    json!({"type": "shellChanges", "id": "s:1", "timestamp": 1, "toolCallId": "1", "paths": ["a"]}),
                ),
                json!({"type": "shellChanges", "id": "s:1", "timestamp": 1, "toolCallId": "1", "paths": ["a"]}),
                false,
            ),
            // The log never got it, or has it otherwise.
            (None, assistant("m:lost"), false),
            (Some(other), assistant("m:other"), false),
        ];
        let chat = db
            .write(|tx| {
                let chat = crate::store::create_chat(tx, "C:/w", None, None, 1)?;
                for (_, copy, _) in &entries {
                    let raw: &Map<String, Value> = copy.as_object().unwrap();
                    session_log::project(tx, &artifacts, &chat, raw, 1)?;
                    // As earlier versions stored it.
                    tx.execute(
                        "UPDATE entries SET raw = ?2 WHERE entry_id = ?1",
                        (raw["id"].as_str(), copy.to_string()),
                    )?;
                    tx.execute(
                        "UPDATE messages SET details = json_set(details, '$.tools', json(?2))
                         WHERE source_key = ?1 AND role = 'assistant'",
                        (raw["id"].as_str(), tools.to_string()),
                    )?;
                }
                Ok::<_, rusqlite::Error>(chat)
            })
            .unwrap();
        let log = session_log::log_path(&sessions, &chat);
        let header = json!({"type": "header", "version": session_log::FORMAT_VERSION, "chatId": chat,
                            "harness": "claude", "cwd": "", "createdAt": 1});
        let lines: Vec<String> = std::iter::once(&header)
            .chain(entries.iter().filter_map(|(logged, _, _)| logged.as_ref()))
            .map(Value::to_string)
            .collect();
        let state = || {
            db.snapshot(|tx| {
                let mut st = tx.prepare(
                    "SELECT e.entry_id, e.raw, m.text, m.thinking, m.details FROM entries e
                     LEFT JOIN messages m ON m.source_key = e.entry_id ORDER BY e.rowid",
                )?;
                let rows = st.query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, Option<String>>(2)?,
                        r.get::<_, Option<String>>(3)?,
                        r.get::<_, Option<String>>(4)?,
                    ))
                })?;
                rows.collect::<rusqlite::Result<Vec<_>>>()
            })
            .unwrap()
        };
        let before = state();

        std::fs::write(&log, "not a log\n").unwrap();
        assert!(slim(&db, &sessions, &chat).is_err());
        assert_eq!(state(), before, "a log that cannot be read");

        std::fs::write(&log, lines.join("\n") + "\n").unwrap();
        // A write that fails part-way (a full disk) leaves the chat as it was; the next try works.
        let on_messages = |sql: &str| db.write(|tx| tx.execute_batch(sql)).unwrap();
        on_messages(
            "CREATE TRIGGER full BEFORE UPDATE ON messages
             BEGIN SELECT RAISE(FAIL, 'database or disk is full'); END;",
        );
        assert!(slim(&db, &sessions, &chat).is_err());
        assert_eq!(state(), before, "a disk that filled up");
        on_messages("DROP TRIGGER full;");
        for _ in 0..2 {
            slim(&db, &sessions, &chat).unwrap();
            for ((id, raw, text, thinking, details), (was, (_, copy, goes))) in
                state().into_iter().zip(before.iter().zip(&entries))
            {
                assert_eq!((&text, &thinking), (&was.2, &was.3), "{id}");
                assert_eq!(raw.is_empty(), *goes, "{id}");
                if !goes {
                    assert_eq!((raw, details), (copy.to_string(), was.4.clone()), "{id}");
                } else if id.starts_with("m:") {
                    let d: crate::types::MessageDetails =
                        serde_json::from_str(&details.unwrap()).unwrap();
                    let t = &d.tools.unwrap()[0];
                    assert_eq!((&*t.id, &*t.name, &*t.args), ("1", "Bash", ""));
                    assert_eq!(d.stop_reason.as_deref(), Some("end"));
                }
            }
        }
    }
}
