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

/// When a chat stopped by the plan's limits may go on: the plan's rules, asked for the next turn
/// Helm would open in it.
struct Clock(Arc<UsageService>, ChatRuntime);

impl LimitClock for Clock {
    fn refused(&self, _chat_id: &str, error: &str, now: i64) {
        self.0.refused(error, now);
    }

    fn opens_at(&self, chat_id: &str, now: i64) -> Option<i64> {
        self.1
            .db()
            .snapshot(|tx| {
                let (provider, model): (Option<String>, Option<String>) = tx.query_row(
                    "SELECT NULLIF(provider, ''), model FROM chats WHERE id = ?1",
                    [chat_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )?;
                if provider.is_some() {
                    return Ok(now); // moved to a local model since: nothing to wait for
                }
                let who = helm_chats::starter::who(tx, chat_id, None, now)?;
                let wait = plan_limits::read_in(tx, now)?.may_start(who, model.as_deref(), now);
                Ok::<_, rusqlite::Error>(wait.map_or(now, |w| w.until))
            })
            .ok()
    }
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
