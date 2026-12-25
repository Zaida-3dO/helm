//! Keeping the database level with the session logs.
//!
//! A log line is written first and shown from the database after, so a stop between the two leaves
//! the database a line behind. Two passes put that right:
//!
//! - [`before_window`] runs at every start and is quick however many chats there are: a stop can
//!   only have cut short what was being written at that moment, so it compares the last line of
//!   the logs written last with the database.
//! - [`check_logs`] reads in full every log written since the last time it finished, while the
//!   app is already in use. It finds what the first pass cannot: a line the database refused
//!   earlier on. The first run on a profile reads every log once.
//!
//! An archived chat nobody touched is read by neither.

use crate::runtime::ChatRuntime;
use crate::types::ChatEvent;
use crate::{clock::Clock, edit, session_log, store, tidy};
use helm_core::db::Database;
use helm_core::profile::Profile;
use rusqlite::OptionalExtension;
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Logs written this long before the newest write count as written at the end of the last run.
const LAST_MOMENT: Duration = Duration::from_secs(60);
/// File times and the clock may disagree a little.
const SLACK: Duration = Duration::from_secs(600);
/// The `counters` row holding when the last finished [`check_logs`] pass began.
const CHECKED: &str = "session-logs-checked";
const PAUSE: Duration = Duration::from_millis(15);

/// Every chat log in `sessions` with the time it was last written, the newest first.
fn logs(sessions: &Path) -> Vec<(SystemTime, String)> {
    let Ok(dir) = std::fs::read_dir(sessions) else {
        return Vec::new();
    };
    let mut out: Vec<(SystemTime, String)> = dir
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            let chat = name.strip_suffix(".jsonl")?.to_owned();
            Some((e.metadata().ok()?.modified().ok()?, chat))
        })
        .collect();
    out.sort_unstable_by(|a, b| b.cmp(a));
    out
}

fn is_chat(db: &Database, chat_id: &str) -> bool {
    db.snapshot(|tx| {
        tx.query_row("SELECT 1 FROM chats WHERE id = ?1", [chat_id], |_| Ok(()))
            .optional()
    })
    .is_ok_and(|r| r.is_some())
}

/// Whether the database has the last entry of the chat's log. A log that cannot be judged from
/// its end counts as behind, and is then read in full.
fn is_level(db: &Database, sessions: &Path, chat_id: &str) -> bool {
    match session_log::last_entry_id(&session_log::log_path(sessions, chat_id)) {
        Ok(Some(id)) => db
            .snapshot(|tx| {
                tx.query_row(
                    "SELECT 1 FROM entries WHERE chat_id = ?1 AND entry_id = ?2",
                    [chat_id, &id],
                    |_| Ok(()),
                )
                .optional()
            })
            .is_ok_and(|r| r.is_some()),
        _ => false,
    }
}

/// Bring one chat level. Returns the source keys of the rows that were missing. A log that cannot
/// be read is named in the app's log, and the chat's rows stay as they were.
fn catch_up(db: &Database, profile: &Profile, clock: &Clock, chat_id: &str) -> Vec<String> {
    match session_log::catch_up(
        db,
        &profile.path("sessions"),
        &profile.path("artifacts"),
        chat_id,
        clock.next(),
    ) {
        Ok(keys) => {
            if !keys.is_empty() {
                log::info!(
                    "chat {chat_id}: projected {} entries missing from the database",
                    keys.len()
                );
            }
            keys
        }
        Err(e) => {
            log::error!("chat {chat_id}: session log not readable: {e}");
            Vec::new()
        }
    }
}

/// At start, after recovery and before the window.
pub fn before_window(db: &Database, profile: &Profile, clock: &Clock) {
    // Edits a crash left staged.
    edit::recover_all(db, &profile.path(""), clock.next());
    let sessions = profile.path("sessions");
    let logs = logs(&sessions);
    let Some((newest, _)) = logs.first() else {
        return;
    };
    let from = newest.checked_sub(LAST_MOMENT).unwrap_or(UNIX_EPOCH);
    for (_, chat) in logs.iter().take_while(|(at, _)| *at >= from) {
        if is_chat(db, chat) && !is_level(db, &sessions, chat) {
            catch_up(db, profile, clock, chat);
        }
    }
}

/// Once the window is up, on a thread that may take its time.
pub(crate) fn check_logs(runtime: &ChatRuntime, profile: &Profile) {
    let db = &runtime.sh.db;
    let sessions = profile.path("sessions");
    let began = helm_core::now_ms();
    let last: Option<i64> = db
        .snapshot(|tx| {
            tx.query_row(
                "SELECT value FROM counters WHERE key = ?1",
                [CHECKED],
                |r| r.get(0),
            )
            .optional()
        })
        .unwrap_or_default();
    let from = last
        .and_then(|ms| u64::try_from(ms).ok())
        .and_then(|ms| (UNIX_EPOCH + Duration::from_millis(ms)).checked_sub(SLACK))
        .unwrap_or(UNIX_EPOCH);
    let mut checked = 0usize;
    for (_, chat) in logs(&sessions).iter().take_while(|(at, _)| *at >= from) {
        if !is_chat(db, chat) {
            continue;
        }
        let keys = catch_up(db, profile, &runtime.sh.clock, chat);
        if !keys.is_empty() {
            show(runtime, chat, &keys);
        }
        if last.is_none() {
            if let Err(e) = tidy::slim(db, &sessions, chat) {
                log::warn!("chat {chat}: its spare copies stay in the database: {e}");
            }
        }
        checked += 1;
        std::thread::sleep(PAUSE);
    }
    log::info!(
        "session logs: {checked} checked in {} s",
        (helm_core::now_ms() - began) / 1000
    );
    let saved = db.write(|tx| {
        tx.execute(
            "INSERT INTO counters(key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            (CHECKED, began),
        )
    });
    if let Err(e) = saved {
        log::warn!("session logs: the check was not noted: {e}");
    }
}

/// Send rows found late to the window, which may have the chat open.
fn show(runtime: &ChatRuntime, chat_id: &str, keys: &[String]) {
    let rows = runtime
        .sh
        .db
        .snapshot(|t| {
            let mut rows = Vec::new();
            for k in keys {
                rows.extend(store::message_by_key(t, chat_id, k)?);
            }
            Ok::<_, rusqlite::Error>(rows)
        })
        .unwrap_or_default();
    if !rows.is_empty() {
        runtime.sh.events.emit(
            ChatEvent::Message {
                chat_id: chat_id.to_owned(),
                revision: runtime.sh.clock.next(),
                rows,
            }
            .to_app_event(),
        );
    }
}
