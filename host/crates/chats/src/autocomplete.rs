//! Composer autocomplete.
//!
//! - **Off by default.** The `autocomplete` preference (`{enabled}`) turns it on; while off, a
//!   request answers an empty completion and starts nothing.
//! - Claude's small model completes it; a loaded, idle local model does while Claude's limit is
//!   reached, and always for a chat on a local model server, whose draft never goes to Claude
//!   ([`crate::background`]). With neither, the answer is empty and nothing starts.
//! - `autocomplete_suggest {chatId, requestId, draft}` answers `{completion, retryAfterMs?}`. The
//!   draft is 4–8,000 characters after trimming; the request id is a UUID.
//! - **Budget per chat**, persisted under `autocompleteBudget:<chat>` and updated in one
//!   transaction: at least 2.5 s since the previous attempt and fewer than 10 in the rolling 60 s.
//!   A slot is taken before the model call and never refunded. Over budget, the answer is empty
//!   with a retry time.
//! - **App-wide**, one request runs at a time (a busy request answers empty, retry in 500 ms), and
//!   any helper failure starts a 30 s cooldown for everyone. The whole request has 5 s.
//! - **Context:** the 3 latest user and 2 latest assistant messages with text, active branch only,
//!   each cut to 1,200 characters, oldest first, plus the draft. Never thinking or tool output.
//!
//! The UI asks 350 ms after typing pauses (the 10-per-minute budget is the host's).

use crate::background::{ask, Miss, Small};
use crate::runtime::ChatRuntime;
use crate::types::*;
use serde_json::{json, Value};
use std::time::Duration;
use tokio::time::Instant;

pub const MIN_GAP_MS: i64 = 2_500;
pub const MAX_PER_MINUTE: usize = 10;
pub const DEADLINE: Duration = Duration::from_secs(5);
pub const COOLDOWN: Duration = Duration::from_secs(30);
pub const BUSY_RETRY_MS: i64 = 500;
pub const CONTEXT_CHARS: usize = 1_200;

/// What the composer says when suggestions are not coming.
const NO_MODEL: &str =
    "Claude is at its limit and no local model is ready. Suggestions come back by themselves.";
const NO_ANSWER: &str = "The suggestion model did not answer.";

/// The app-wide state: one request at a time, and the failure cooldown.
#[derive(Default)]
pub(crate) struct AutocompleteGate {
    pub busy: bool,
    pub cooldown_until: Option<Instant>,
    /// Why the last request gave nothing, said again while the cooldown lasts.
    problem: Option<&'static str>,
}

/// Whether the user turned autocomplete on (missing or unreadable means off).
pub fn enabled(tx: &rusqlite::Transaction<'_>) -> bool {
    match helm_core::prefs::read(tx, "autocomplete") {
        Some(Value::Bool(b)) => b,
        Some(Value::Object(m)) => m.get("enabled") == Some(&Value::Bool(true)),
        _ => false,
    }
}

/// Take one slot of the chat's budget, or answer how long to wait.
pub fn take_slot(
    tx: &rusqlite::Transaction<'_>,
    chat_id: &str,
    now: i64,
) -> rusqlite::Result<Result<(), i64>> {
    let key = format!("autocompleteBudget:{chat_id}");
    let mut stamps: Vec<i64> = helm_core::prefs::read(tx, &key)
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default();
    stamps.retain(|t| now - t < 60_000 && *t <= now);
    if let Some(last) = stamps.iter().max() {
        if now - last < MIN_GAP_MS {
            return Ok(Err(MIN_GAP_MS - (now - last)));
        }
    }
    if stamps.len() >= MAX_PER_MINUTE {
        let oldest = stamps.iter().min().copied().unwrap_or(now);
        return Ok(Err(60_000 - (now - oldest)));
    }
    stamps.push(now);
    helm_core::prefs::set_raw(tx, &key, &json!(stamps))
        .map_err(|e| rusqlite::Error::InvalidParameterName(e.to_string()))?;
    Ok(Ok(()))
}

/// Whether this chat's draft may be completed: it is there and not put away.
pub fn suggestable(tx: &rusqlite::Transaction<'_>, chat_id: &str) -> rusqlite::Result<bool> {
    tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM chats WHERE id = ?1 AND archived = 0)",
        [chat_id],
        |r| r.get(0),
    )
}

/// The recent turns sent with the draft.
pub fn context(tx: &rusqlite::Transaction<'_>, chat_id: &str) -> rusqlite::Result<Vec<Value>> {
    let pick = |role: &str, n: i64| -> rusqlite::Result<Vec<(i64, i64, String)>> {
        let mut st = tx.prepare(
            "SELECT timestamp, id, text FROM messages WHERE chat_id = ?1 AND role = ?2 AND active = 1
             AND text != '' ORDER BY timestamp DESC, id DESC LIMIT ?3",
        )?;
        let rows = st.query_map(rusqlite::params![chat_id, role, n], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })?;
        rows.collect()
    };
    let mut all: Vec<(i64, i64, &str, String)> = Vec::new();
    for (t, i, s) in pick("user", 3)? {
        all.push((t, i, "user", s));
    }
    for (t, i, s) in pick("assistant", 2)? {
        all.push((t, i, "assistant", s));
    }
    all.sort_by_key(|(t, i, _, _)| (*t, *i));
    Ok(all
        .into_iter()
        .map(|(_, _, role, text)| json!({"role": role, "text": text.chars().take(CONTEXT_CHARS).collect::<String>()}))
        .collect())
}

fn empty(retry: Option<i64>) -> AutocompleteResult {
    AutocompleteResult {
        completion: String::new(),
        retry_after_ms: retry,
        problem: None,
    }
}

fn failed(problem: &str) -> AutocompleteResult {
    AutocompleteResult {
        problem: Some(problem.to_owned()),
        ..empty(Some(COOLDOWN.as_millis() as i64))
    }
}

/// `autocomplete_suggest`.
pub async fn suggest(
    rt: &ChatRuntime,
    a: AutocompleteArgs,
) -> Result<AutocompleteResult, helm_ipc::ApiError> {
    if uuid::Uuid::parse_str(&a.request_id).is_err() {
        return Err(helm_ipc::ApiError::bad_args("requestId must be a UUID."));
    }
    // The person pressed the marker: ask again now.
    if a.retry {
        rt.sh.autocomplete.lock().unwrap().cooldown_until = None;
    }
    let n = a.draft.trim().chars().count();
    if !(4..=8_000).contains(&n) {
        return Ok(empty(None));
    }
    let now = helm_core::now_ms();
    let prep = rt
        .db()
        .write(|tx| {
            if !suggestable(tx, &a.chat_id)? || !enabled(tx) {
                return Ok(Err(None));
            }
            if let Err(wait) = take_slot(tx, &a.chat_id, now)? {
                return Ok(Err(Some(wait)));
            }
            Ok(Ok(context(tx, &a.chat_id)?))
        })
        .map_err(crate::ops::sql)?;
    let ctx = match prep {
        Ok(c) => c,
        Err(retry) => return Ok(empty(retry)),
    };
    let job = json!({"draft": a.draft, "context": ctx});
    {
        let mut g = rt.sh.autocomplete.lock().unwrap();
        if g.cooldown_until.is_some_and(|t| t > Instant::now()) {
            let left = g
                .cooldown_until
                .unwrap()
                .saturating_duration_since(Instant::now());
            return Ok(AutocompleteResult {
                problem: g.problem.map(str::to_owned),
                ..empty(Some(left.as_millis() as i64))
            });
        }
        if g.busy {
            return Ok(empty(Some(BUSY_RETRY_MS)));
        }
        g.busy = true;
    }
    // Released however this request ends, a cancelled one included.
    struct Release<'a>(&'a std::sync::Mutex<AutocompleteGate>);
    impl Drop for Release<'_> {
        fn drop(&mut self) {
            self.0.lock().unwrap().busy = false;
        }
    }
    let release = Release(&rt.sh.autocomplete);
    let (sh, chat) = (rt.sh.clone(), a.chat_id.clone());
    let out = tokio::time::timeout(
        DEADLINE,
        tokio::task::spawn_blocking(move || {
            ask(&sh, &chat, Small::Draft, job, |j| {
                sh.spawner.run_autocomplete(j)
            })
        }),
    )
    .await;
    drop(release);
    let mut g = rt.sh.autocomplete.lock().unwrap();
    match out {
        Ok(Ok(Ok(c))) => Ok(AutocompleteResult {
            completion: c,
            ..empty(None)
        }),
        // Nothing was asked, so there is no cooldown: the other chats' requests go on.
        Ok(Ok(Err(Miss::NoModel(_)))) => Ok(failed(NO_MODEL)),
        _ => {
            g.cooldown_until = Some(Instant::now() + COOLDOWN);
            g.problem = Some(NO_ANSWER);
            Ok(failed(NO_ANSWER))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema::tests::temp_db;

    #[test]
    fn the_budget_needs_a_gap_and_caps_ten_a_minute() {
        let (_d, db) = temp_db();
        let take = |t: i64| db.write(|tx| take_slot(tx, "c1", t)).unwrap();
        assert_eq!(take(100_000), Ok(()));
        assert_eq!(
            take(101_000),
            Err(1_500),
            "2.5 s since the previous attempt"
        );
        for i in 1..10 {
            assert_eq!(take(100_000 + i * 2_500), Ok(()), "attempt {i}");
        }
        assert!(
            take(100_000 + 10 * 2_500).is_err(),
            "the eleventh in a minute is refused"
        );
        assert_eq!(take(161_000), Ok(()), "the oldest has aged out");
        // Another chat has its own budget.
        assert_eq!(db.write(|tx| take_slot(tx, "c2", 101_000)).unwrap(), Ok(()));
    }

    #[test]
    fn an_open_chat_is_suggestable() {
        let (_d, db) = temp_db();
        db.write(|tx| {
            tx.execute(
                "INSERT INTO projects(id, name, created_at) VALUES ('p', 'P', 0)",
                [],
            )?;
            tx.execute(
                "INSERT INTO chats(id, project_id, created_at, updated_at) VALUES ('claude', 'p', 0, 0), ('put_away', 'p', 0, 0)",
                [],
            )?;
            tx.execute(
                "INSERT INTO chats(id, project_id, created_at, updated_at, provider, model) VALUES ('local', 'p', 0, 0, 'ollama', 'qwen3:8b')",
                [],
            )?;
            tx.execute("UPDATE chats SET archived = 1 WHERE id = 'put_away'", [])?;
            Ok::<(), rusqlite::Error>(())
        })
        .unwrap();
        for (id, want) in [
            ("claude", true),
            ("local", true),
            ("put_away", false),
            ("missing", false),
        ] {
            assert_eq!(db.snapshot(|tx| suggestable(tx, id)).unwrap(), want, "{id}");
        }
        for (id, want) in [
            ("claude", Some(false)),
            ("local", Some(true)),
            ("missing", None),
        ] {
            let got = db.snapshot(|tx| crate::on_local_model(tx, id)).unwrap();
            assert_eq!(got, want, "{id}");
        }
    }

    #[test]
    fn off_by_default() {
        let (_d, db) = temp_db();
        assert!(!db
            .snapshot(|tx| Ok::<_, rusqlite::Error>(enabled(tx)))
            .unwrap());
        db.write(|tx| helm_core::prefs::set_raw(tx, "autocomplete", &json!({"enabled": true})))
            .unwrap();
        assert!(db
            .snapshot(|tx| Ok::<_, rusqlite::Error>(enabled(tx)))
            .unwrap());
    }
}
