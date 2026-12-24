//! The one lock between starting Claude Code and updating it.
//!
//! An update replaces the Claude Code program while Helm runs. A start in the middle of that
//! could meet half a program, so the two never overlap: everything in Helm that starts Claude Code
//! holds a [`LaunchPass`] from just before the start until the program is up (or, for a short job,
//! until the job is over), and an update holds the [`UpdateHold`], which is only given out while no
//! pass is held. While an update runs every start waits for it; there is no way past it, and the
//! update is what has the time limit.
//!
//! Both are released when dropped, so a panic on either side cannot leave the lock closed.
//!
//! There is one gate per process ([`gate`]). A Claude Code started outside Helm does not take part.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

/// How often a wait with a cancel flag looks at the flag.
const CANCEL_LOOK: Duration = Duration::from_millis(200);

#[derive(Default)]
struct State {
    launches: usize,
    updating: bool,
    /// When the last update let go.
    freed: Option<Instant>,
}

#[derive(Default)]
pub struct Gate {
    state: Mutex<State>,
    changed: Condvar,
}

/// Held by whatever is starting (or briefly running) Claude Code.
#[must_use]
pub struct LaunchPass(Arc<Gate>);

/// Held by an update, alone.
#[must_use]
pub struct UpdateHold(Arc<Gate>);

/// This process's gate.
pub fn gate() -> &'static Arc<Gate> {
    static GATE: OnceLock<Arc<Gate>> = OnceLock::new();
    GATE.get_or_init(Default::default)
}

impl Gate {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A pass to start Claude Code, waiting for a running update to end. `None` when `deadline`
    /// passed or `cancel` was set first; with neither, it waits as long as the update takes.
    /// Blocking.
    pub fn launch(
        self: &Arc<Self>,
        deadline: Option<Instant>,
        cancel: Option<&AtomicBool>,
    ) -> Option<LaunchPass> {
        let mut st = self.state();
        while st.updating {
            if cancel.is_some_and(|c| c.load(Ordering::SeqCst)) {
                return None;
            }
            let left = deadline.map(|d| d.saturating_duration_since(Instant::now()));
            if left.is_some_and(|l| l.is_zero()) {
                return None;
            }
            let look = cancel.map(|_| CANCEL_LOOK);
            st = match left.into_iter().chain(look).min() {
                Some(slice) => {
                    let woken = self.changed.wait_timeout(st, slice);
                    woken.unwrap_or_else(|e| e.into_inner()).0
                }
                None => self.changed.wait(st).unwrap_or_else(|e| e.into_inner()),
            };
        }
        st.launches += 1;
        Some(LaunchPass(self.clone()))
    }

    /// The gate for an update, or `None` while anything is starting Claude Code or another update
    /// runs. Never waits.
    pub fn try_update(self: &Arc<Self>) -> Option<UpdateHold> {
        let mut st = self.state();
        if st.updating || st.launches > 0 {
            return None;
        }
        st.updating = true;
        Some(UpdateHold(self.clone()))
    }

    /// Whether an update holds the gate, so a start now would wait.
    pub fn updating(&self) -> bool {
        self.state().updating
    }

    /// When starts were last held up: now while an update runs, else the moment the last one let
    /// go. `None` when none has run. A limit on how long a start may take counts from here, since
    /// the wait is not the start's own.
    pub fn last_held(&self) -> Option<Instant> {
        let st = self.state();
        if st.updating {
            return Some(Instant::now());
        }
        st.freed
    }
}

impl Drop for LaunchPass {
    fn drop(&mut self) {
        self.0.state().launches -= 1;
    }
}

impl Drop for UpdateHold {
    fn drop(&mut self) {
        {
            let mut st = self.0.state();
            st.updating = false;
            st.freed = Some(Instant::now());
        }
        self.0.changed.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn starts_and_updates_never_overlap_and_every_way_out_releases() {
        let g: Arc<Gate> = Default::default();
        // Starts share the gate; an update gets it only once the last one is up.
        let a = g.launch(None, None).unwrap();
        let b = g.launch(None, None).unwrap();
        assert!(g.try_update().is_none());
        drop(a);
        assert!(g.try_update().is_none() && g.last_held().is_none());
        drop(b);
        let hold = g.try_update().unwrap();
        assert!(g.updating() && g.try_update().is_none());
        // While it runs, starts are being held up now; afterwards, until the moment it let go.
        let during = g.last_held().unwrap();
        assert!(g.last_held().unwrap() >= during);
        // A start with a deadline or a set cancel flag gives up; it never goes ahead.
        let soon = Some(Instant::now() + Duration::from_millis(30));
        assert!(g.launch(soon, None).is_none());
        assert!(g.launch(None, Some(&AtomicBool::new(true))).is_none());
        // One with neither waits for the update to end, then goes.
        let (tx, rx) = std::sync::mpsc::channel();
        let g2 = g.clone();
        let waiting = std::thread::spawn(move || {
            let pass = g2.launch(None, None).unwrap();
            tx.send(()).unwrap();
            drop(pass);
        });
        assert!(rx.recv_timeout(Duration::from_millis(100)).is_err());
        drop(hold);
        let freed = g.last_held().unwrap();
        assert!(freed > during && g.last_held() == Some(freed));
        rx.recv_timeout(Duration::from_secs(10)).unwrap();
        waiting.join().unwrap();
        // An update that panics lets go too.
        let g3 = g.clone();
        let _ = std::thread::spawn(move || {
            let _hold = g3.try_update().unwrap();
            panic!("the update fell over");
        })
        .join();
        assert!(!g.updating() && g.try_update().is_some());
    }
}
