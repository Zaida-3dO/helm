//! How the meter runs in the app: its own schedule, a running chat asked before a new process is
//! started, and the chats told when a window opens.

use crate::service::{parse_answer, ControlAnswer, PlanReader, UsageService};
use helm_chats::seams::LimitClock;
use helm_chats::ChatRuntime;
use helm_core::plan_limits;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

/// How often the host looks whether a read is due.
const LOOK_EVERY: Duration = Duration::from_secs(30);
/// How long the running chats get to answer.
const LIVE_ANSWER: Duration = Duration::from_secs(6);

/// Asks a Claude process that is already running, and starts one of its own only when none can
/// say: a chat may be on a saved token, which cannot read usage, and there may be no chat at all.
pub(crate) struct LiveFirst<R> {
    pub chats: OnceLock<ChatRuntime>,
    pub own: R,
}

impl<R: PlanReader> LiveFirst<R> {
    fn live(&self) -> Option<ControlAnswer> {
        let v = self.chats.get()?.plan_usage_now(LIVE_ANSWER)?;
        let mut answer = parse_answer(&v);
        if let ControlAnswer::Reading { binary_path, .. } = &mut answer {
            *binary_path = Some("a running chat".into());
        }
        Some(answer)
    }
}

impl<R: PlanReader> PlanReader for LiveFirst<R> {
    fn read(&self) -> ControlAnswer {
        self.live().unwrap_or_else(|| self.own.read())
    }
    fn read_within(&self, at_most: Duration) -> ControlAnswer {
        self.live().unwrap_or_else(|| self.own.read_within(at_most))
    }
}

/// When a chat stopped by the plan's limits may go on: the plan's rules, asked for the turn Helm
/// would open in it next.
struct Clock(Arc<UsageService>, ChatRuntime);

impl LimitClock for Clock {
    fn refused(&self, _chat_id: &str, error: &str, now: i64) {
        self.0.refused(error, now);
    }

    fn opens_at(&self, chat_id: &str, now: i64) -> Option<i64> {
        let at = self
            .1
            .db()
            .snapshot(|tx| opens_at(tx, chat_id, now))
            // Not readable just now is no reason to give the chat up.
            .unwrap_or_else(|e| {
                log::warn!("chat {chat_id}: when it may go on could not be read: {e}");
                now + LOOK_EVERY.as_millis() as i64
            });
        Some(at)
    }
}

/// `now` when the turn may start at once.
fn opens_at(tx: &rusqlite::Transaction<'_>, chat_id: &str, now: i64) -> rusqlite::Result<i64> {
    let (provider, model): (String, Option<String>) = tx.query_row(
        "SELECT COALESCE(provider, ''), model FROM chats WHERE id = ?1",
        [chat_id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    if helm_chats::local::not_claude(&provider) {
        return Ok(now); // moved off Claude since: nothing to wait for
    }
    let next = helm_chats::recovery::goes_on_with(tx, chat_id)?;
    let who = helm_chats::starter::who(tx, chat_id, next.as_deref(), now)?;
    let wait = plan_limits::read_in(tx, now)?.may_start(who, model.as_deref(), now);
    Ok(wait.map_or(now, |w| w.until))
}

/// Start the meter: it reads by itself from here on, and answers the chats.
pub fn start(runtime: &ChatRuntime, services: &helm_ipc::Services) {
    let (Some(usage), Some(reader)) = (
        services.get::<UsageService>(),
        services.get::<LiveFirst<crate::helper::ProcessReader>>(),
    ) else {
        return;
    };
    let _ = reader.chats.set(runtime.clone());
    runtime.set_limit_clock(Arc::new(Clock(usage.clone(), runtime.clone())));
    let rt = runtime.clone();
    usage.on_opened(move || {
        rt.look_again();
        rt.look_at_failures_now();
    });
    runtime.handle().spawn(async move {
        let mut every = tokio::time::interval(LOOK_EVERY);
        loop {
            every.tick().await;
            let now = helm_core::now_ms();
            if usage.due(now) {
                usage.refresh(now);
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A stopped chat goes on when the plan lets its next turn start: a message the person typed
    /// waits for a refusal only, work that is carried on keeps to its share of the week as well.
    #[test]
    fn a_stopped_chat_is_told_when_its_next_turn_may_start() {
        const NOW: i64 = 1_000_000_000_000;
        let dir = tempfile::tempdir().unwrap();
        let mut reg = helm_core::db::MigrationRegistry::new();
        helm_chats::register_migrations(&mut reg);
        crate::register_migrations(&mut reg);
        let db = helm_core::db::Database::open(&dir.path().join("t.sqlite3"), &reg).unwrap();
        db.write(|tx| {
            // (its message was read, the chat runs on a local model, what the plan says) -> when
            let refused = json!({"refusals": [{"window": "fiveHour", "until": NOW + 50, "at": NOW}]});
            let week = json!({"weekly": {"pct": 95.0, "at": NOW, "resetsAt": NOW + 900}});
            let rows = [
                (false, false, &refused, NOW + 50),
                (true, false, &refused, NOW + 50),
                (false, true, &refused, NOW),
                (false, false, &week, NOW),
                (true, false, &week, NOW + 900),
            ];
            for (i, (read, local, plan, want)) in rows.into_iter().enumerate() {
                let chat = helm_chats::store::create_chat(tx, "C:/w", None, None, 1)?;
                let state = if read { "delivered" } else { "saved" };
                tx.execute_batch(&format!(
                    "DELETE FROM plan_usage;
                     INSERT INTO plan_usage(id, body, updated_at) VALUES (1, '{plan}', 1);
                     UPDATE chats SET started_by = 'person', provider = '{}', model = 'opus' WHERE id = '{chat}';
                     INSERT INTO runs(id, chat_id, status, started_at, ended_at) VALUES ('r{i}', '{chat}', 'error', 1, 2);
                     INSERT INTO submissions(id, chat_id, text, state, created_at) VALUES ('m{i}', '{chat}', 't', '{state}', 1);
                     INSERT INTO submission_meta(submission_id, origin, run_id) VALUES ('m{i}', 'typed', 'r{i}');
                     INSERT INTO chat_failures(chat_id, kind, error, run_id, began_at, last_at, state)
                         VALUES ('{chat}', 'limit', 'x', 'r{i}', 2, 2, 'retrying');",
                    if local { "local" } else { "" },
                ))?;
                assert_eq!(opens_at(tx, &chat, NOW)?, want, "row {i}");
            }
            Ok::<_, rusqlite::Error>(())
        })
        .unwrap();
    }
}
