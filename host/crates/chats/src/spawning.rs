//! Starting a worker off the actor's task.
//!
//! [`Spawner::spawn`] stages the worker, reads the registry environment, resolves Node, writes
//! `launch.json` and starts the process: tens of milliseconds of blocking work that used to run on
//! the actor's task. [`spawn_off_actor`] runs it on the blocking pool and hands the actor a
//! [`PendingLink`] and an output channel at once:
//!
//! - lines sent before the process exists are queued and written in order once it does, and a
//!   `terminate` asked for meanwhile is applied as soon as it does;
//! - the real worker's output is forwarded to the actor's channel unchanged;
//! - a start that fails arrives as [`WorkerOutput::SpawnFailed`], and nothing was written to any
//!   process.

use crate::runtime::{Shared, SpawnRequest, Spawned, WorkerLink};
use helm_workers::WorkerOutput;
use serde_json::Value;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::time::Instant;

/// Claude worker starts in the last [`BURST_WINDOW`], oldest first.
static RECENT_STARTS: Mutex<VecDeque<Instant>> = Mutex::new(VecDeque::new());
/// Starts this close together count as one burst.
const BURST_WINDOW: Duration = Duration::from_secs(10);
/// Starts in a burst that go out at once, before any is spread.
const FREE_STARTS: usize = 2;

/// How long a start waits when `earlier` starts already went out in its burst: nothing for the
/// first [`FREE_STARTS`], then a share of `unit` per earlier start (capped at ten units),
/// scaled by `roll` (any number; only its remainder counts).
pub(crate) fn stagger_delay(earlier: usize, unit: Duration, roll: u64) -> Duration {
    if earlier < FREE_STARTS || unit.is_zero() {
        return Duration::ZERO;
    }
    let cap = unit.saturating_mul(10);
    let top = unit
        .saturating_mul((earlier - FREE_STARTS + 1) as u32)
        .min(cap);
    let top_ms = top.as_millis().max(1) as u64;
    Duration::from_millis(roll % top_ms)
}

/// Note a Claude worker start now and say how long it should wait.
fn claim_stagger(unit: Duration) -> Duration {
    let now = Instant::now();
    let earlier = {
        let mut recent = RECENT_STARTS.lock().unwrap();
        while recent
            .front()
            .is_some_and(|t| now.duration_since(*t) > BURST_WINDOW)
        {
            recent.pop_front();
        }
        let n = recent.len();
        recent.push_back(now);
        n
    };
    stagger_delay(earlier, unit, uuid::Uuid::new_v4().as_u128() as u64)
}

enum State {
    Starting { queued: Vec<Value>, terminate: bool },
    Running(Arc<dyn WorkerLink>),
    Failed,
}

/// The actor's end of a worker that may still be starting.
pub(crate) struct PendingLink {
    state: Mutex<State>,
}

impl PendingLink {
    fn new() -> Self {
        Self {
            state: Mutex::new(State::Starting {
                queued: Vec::new(),
                terminate: false,
            }),
        }
    }

    /// The process is up: write what was queued, in order, then pass everything straight through.
    fn running(&self, link: Arc<dyn WorkerLink>) {
        let mut state = self.state.lock().unwrap();
        if let State::Starting { queued, terminate } = &mut *state {
            for line in queued.drain(..) {
                link.send(&line);
            }
            if *terminate {
                link.terminate();
            }
        }
        *state = State::Running(link);
    }

    fn failed(&self) {
        *self.state.lock().unwrap() = State::Failed;
    }
}

impl WorkerLink for PendingLink {
    fn send(&self, command: &Value) -> bool {
        match &mut *self.state.lock().unwrap() {
            State::Starting { queued, .. } => {
                queued.push(command.clone());
                true
            }
            State::Running(link) => link.send(command),
            State::Failed => false,
        }
    }

    fn terminate(&self) {
        match &mut *self.state.lock().unwrap() {
            State::Starting { terminate, .. } => *terminate = true,
            State::Running(link) => link.terminate(),
            State::Failed => {}
        }
    }

    fn tree_size(&self) -> Option<u32> {
        // Not a mutable borrow: read the state, then answer outside the lock so a process
        // query never blocks the worker's own end of the link.
        let link = match &*self.state.lock().unwrap() {
            State::Running(link) => link.clone(),
            _ => return None,
        };
        link.tree_size()
    }
}

/// Start the worker on the blocking pool; the link and output channel are usable at once.
pub(crate) fn spawn_off_actor(sh: &Shared, req: SpawnRequest) -> Spawned {
    let pending = Arc::new(PendingLink::new());
    let (tx, rx) = mpsc::channel(256);
    let spawner = sh.spawner.clone();
    let local = sh.local.get().cloned();
    let link = pending.clone();
    // Claude Code processes starting together all try to refresh the one sign-in at once; a
    // random wait per start, growing with the burst, keeps most of them from colliding.
    let wait = if req.local.is_none() {
        claim_stagger(sh.cfg.limits.start_stagger)
    } else {
        Duration::ZERO
    };
    sh.handle.spawn(async move {
        if !wait.is_zero() {
            tokio::time::sleep(wait).await;
        }
        let start = move || {
            let mut req = req;
            // A chat on a local model server: its address and key are looked up here, off the
            // chat's task, since the key comes out of the credential store.
            if let Some(l) = req.local.as_mut() {
                let seam = local.ok_or_else(|| crate::local::NOT_AVAILABLE.to_owned())?;
                l.server = Some(seam.server(&l.server_id, &l.model, Some(&req.chat_id))?);
            }
            spawner.spawn(&req)
        };
        match tokio::task::spawn_blocking(start).await {
            Ok(Ok((real, mut out))) => {
                link.running(real);
                while let Some(o) = out.recv().await {
                    if tx.send(o).await.is_err() {
                        break; // the actor is gone; dropping the link closes the worker's stdin
                    }
                }
            }
            Ok(Err(e)) => {
                link.failed();
                let _ = tx.send(WorkerOutput::SpawnFailed(e)).await;
            }
            Err(e) => {
                link.failed();
                let _ = tx
                    .send(WorkerOutput::SpawnFailed(format!(
                        "Helm could not start the worker: {e}"
                    )))
                    .await;
            }
        }
    });
    (pending, rx)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[derive(Default)]
    struct Recorder {
        lines: Mutex<Vec<Value>>,
        terminated: Mutex<bool>,
    }

    impl WorkerLink for Recorder {
        fn send(&self, command: &Value) -> bool {
            self.lines.lock().unwrap().push(command.clone());
            true
        }
        fn terminate(&self) {
            *self.terminated.lock().unwrap() = true;
        }
    }

    #[test]
    fn a_burst_of_starts_is_spread_and_a_lone_start_is_not() {
        let unit = Duration::from_millis(400);
        // The first two go out at once; later ones wait up to a growing share, never over ten units.
        for (earlier, roll, max_ms) in [
            (0, 12345, 0),
            (1, 99, 0),
            (2, 123_456, 399),
            (3, 123_456, 799),
            (5, u64::MAX, 1_599),
            (60, u64::MAX, 3_999),
        ] {
            let d = stagger_delay(earlier, unit, roll);
            assert!(d.as_millis() as u64 <= max_ms, "{earlier}: {d:?}");
        }
        assert!(stagger_delay(40, unit, 3_999) > Duration::ZERO);
        // Off means off.
        assert_eq!(stagger_delay(40, Duration::ZERO, 7), Duration::ZERO);
    }

    #[test]
    fn lines_sent_while_starting_are_written_in_order_then_pass_through() {
        let p = PendingLink::new();
        assert!(p.send(&json!({"n": 1})));
        assert!(p.send(&json!({"n": 2})));
        let real = Arc::new(Recorder::default());
        p.running(real.clone());
        assert!(p.send(&json!({"n": 3})));
        let ns: Vec<i64> = real
            .lines
            .lock()
            .unwrap()
            .iter()
            .map(|v| v["n"].as_i64().unwrap())
            .collect();
        assert_eq!(ns, [1, 2, 3]);
        assert!(!*real.terminated.lock().unwrap());
    }

    #[test]
    fn a_terminate_while_starting_is_applied_once_running_and_a_failed_start_takes_nothing() {
        let p = PendingLink::new();
        p.terminate();
        let real = Arc::new(Recorder::default());
        p.running(real.clone());
        assert!(*real.terminated.lock().unwrap());
        let f = PendingLink::new();
        f.failed();
        assert!(
            !f.send(&json!({})),
            "nothing can be written after a failed start"
        );
    }
}
