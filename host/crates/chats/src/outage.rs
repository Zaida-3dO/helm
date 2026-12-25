//! Outages and sleep: what chats do when the computer, the connection or the service goes away.
//!
//! - **Markers.** When the computer sleeps while chats are working, or the connection is down for
//!   a while, those chats get a line in their transcript ("The computer slept 02:10–06:40",
//!   "Offline for 3 min"), so a long silence has a reason on the page.
//! - **Probe.** Whether the connection is back is read by opening (and at once closing) a plain
//!   TCP connection to Claude's API host: no request is made and no credential is involved. It
//!   only runs while a chat is working or waits for the connection.
//! - **The watch.** [`OutageWatch`] looks every [`WATCH_EVERY`], and at once when something it
//!   waits for has changed. At each look the chats that failed take their next step
//!   ([`crate::recovery::pass`]).
//!
//! [`Outages`] is the plain state machine behind the markers.

use crate::failure::is_sign_in_error;
use crate::runtime::ChatRuntime;
use crate::types::ContextKind;
use chrono::TimeZone;
use std::collections::BTreeSet;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// How often the watch looks (and probes, when it has a reason to).
pub const WATCH_EVERY: Duration = Duration::from_secs(15);
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);
/// Claude's API host: reached or not is all the probe asks.
pub const PROBE_TARGET: &str = "api.anthropic.com:443";
/// A sleep or an outage shorter than this is not worth a line.
const MIN_GAP_MS: i64 = 60_000;
/// The head of the notice built for a sign-in style failure while a plan window reads used up.
/// The stored text starts with it, so [`crate::failure::read`] can tell the notice apart from the
/// raw sign-in error behind it.
pub const PLAN_LIMIT_HEAD: &str = "Plan limit reached";

/// What to show for a failed turn while a plan window reads used up. A sign-in style failure then
/// is the plan's limit in disguise, so it says so, with the window's reset time, and keeps the
/// raw error after a blank line for the details fold under the banner. Anything else, and any
/// turn while no window is full, is `None`: the error stands.
pub fn plan_limit_error<Tz: TimeZone>(
    tz: &Tz,
    error: &str,
    cap: Option<helm_core::usage_windows::Capacity>,
) -> Option<String>
where
    Tz::Offset: std::fmt::Display,
{
    let cap = cap.filter(|c| c.pct >= 100.0)?;
    if !is_sign_in_error(error) {
        return None;
    }
    let head = match cap.until.and_then(|u| tz.timestamp_millis_opt(u).single()) {
        Some(at) => format!("{PLAN_LIMIT_HEAD}, resets at {}", at.format("%H:%M")),
        None => PLAN_LIMIT_HEAD.to_owned(),
    };
    Some(format!(
        "{head}

{error}"
    ))
}

/// "Offline for 3 min", "Offline for 1 h 5 min".
pub fn offline_text(gap_ms: i64) -> String {
    let mins = (gap_ms + 30_000) / 60_000;
    match (mins / 60, mins % 60) {
        (0, m) => format!("Offline for {m} min"),
        (h, 0) => format!("Offline for {h} h"),
        (h, m) => format!("Offline for {h} h {m} min"),
    }
}

/// "The computer slept 02:10–06:40"; with the weekday on both ends when it slept past midnight.
pub fn sleep_text(from_ms: i64, to_ms: i64) -> String {
    sleep_text_in(&chrono::Local, from_ms, to_ms)
}

fn sleep_text_in<Tz: TimeZone>(tz: &Tz, from_ms: i64, to_ms: i64) -> String
where
    Tz::Offset: std::fmt::Display,
{
    let (Some(a), Some(b)) = (
        tz.timestamp_millis_opt(from_ms).single(),
        tz.timestamp_millis_opt(to_ms).single(),
    ) else {
        return "The computer slept".to_owned();
    };
    let fmt = if a.date_naive() == b.date_naive() {
        "%H:%M"
    } else {
        "%a %H:%M"
    };
    format!("The computer slept {}–{}", a.format(fmt), b.format(fmt))
}

/// A line to write in each of these chats' transcripts.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Marker {
    pub chats: Vec<String>,
    pub text: String,
}

/// The state machine. Every method takes the time it happens at, and nothing here touches the
/// outside world.
#[derive(Debug, Default)]
pub(crate) struct Outages {
    fails: u32,
    first_fail: Option<i64>,
    offline_since: Option<i64>,
    busy_offline: BTreeSet<String>,
    slept: Option<(i64, Vec<String>)>,
}

impl Outages {
    /// The last probes reached the host (or none was needed).
    pub fn online(&self) -> bool {
        self.fails == 0
    }

    /// Worth probing now: something is working on the network or waits for it, or the last probe
    /// failed and the end of the outage is still unknown.
    pub fn wants_probe(&self, working_or_waiting: bool) -> bool {
        working_or_waiting || self.fails > 0
    }

    /// A probe's result, with the chats working at the time and the ones a lost connection has
    /// stopped. Two misses in a row make an outage; the first answer after one ends it and may
    /// return its marker.
    pub fn probe(
        &mut self,
        now: i64,
        reached: bool,
        busy: &[String],
        stopped: &[String],
    ) -> Option<Marker> {
        if !reached {
            self.fails += 1;
            let first = *self.first_fail.get_or_insert(now);
            if self.fails >= 2 && self.offline_since.is_none() {
                self.offline_since = Some(first);
            }
            self.busy_offline.extend(busy.iter().cloned());
            return None;
        }
        self.fails = 0;
        self.first_fail = None;
        let Some(since) = self.offline_since.take() else {
            // A blip, not an outage.
            self.busy_offline.clear();
            return None;
        };
        let mut chats = std::mem::take(&mut self.busy_offline);
        chats.extend(stopped.iter().cloned());
        let gap = now - since;
        (gap >= MIN_GAP_MS && !chats.is_empty()).then(|| Marker {
            chats: chats.into_iter().collect(),
            text: offline_text(gap),
        })
    }

    /// The computer is about to sleep with these chats working. A repeat notice changes nothing.
    pub fn suspend(&mut self, now: i64, busy: Vec<String>) {
        if self.slept.is_none() {
            self.slept = Some((now, busy));
        }
    }

    /// The computer woke. What it knew of the connection is stale, so that starts afresh.
    pub fn resume(&mut self, now: i64) -> Option<Marker> {
        let (at, chats) = self.slept.take()?;
        self.fails = 0;
        self.first_fail = None;
        self.offline_since = None;
        self.busy_offline.clear();
        (now - at >= MIN_GAP_MS && !chats.is_empty()).then(|| Marker {
            chats,
            text: sleep_text(at, now),
        })
    }
}

/// Reaching the service, as a seam so a test never opens a real connection.
pub trait Probe: Send + Sync {
    fn reach(&self) -> Pin<Box<dyn Future<Output = bool> + Send + '_>>;
}

/// A plain TCP connection to `host:port`, opened and dropped.
pub struct TcpProbe(pub String);

impl Probe for TcpProbe {
    fn reach(&self) -> Pin<Box<dyn Future<Output = bool> + Send + '_>> {
        Box::pin(async move {
            matches!(
                tokio::time::timeout(
                    PROBE_TIMEOUT,
                    tokio::net::TcpStream::connect(self.0.as_str())
                )
                .await,
                Ok(Ok(_))
            )
        })
    }
}

/// Watches for outages and sleep on behalf of the chats. Created once by the app; the system's
/// sleep and wake notices call [`Self::suspending`] and [`Self::resumed`].
pub struct OutageWatch {
    rt: ChatRuntime,
    probe: Arc<dyn Probe>,
    state: Mutex<Outages>,
}

impl OutageWatch {
    pub fn new(rt: ChatRuntime) -> Arc<Self> {
        Self::with_probe(rt, Arc::new(TcpProbe(PROBE_TARGET.to_owned())))
    }

    /// A watch with its own probe.
    pub fn with_probe(rt: ChatRuntime, probe: Arc<dyn Probe>) -> Arc<Self> {
        Arc::new(Self {
            rt,
            probe,
            state: Mutex::new(Outages::default()),
        })
    }

    /// Start looking every [`WATCH_EVERY`] until the app quits, and at once when someone asks
    /// for a chat's retry now.
    pub fn start(self: &Arc<Self>) {
        let me = self.clone();
        self.rt.sh.handle.spawn(async move {
            loop {
                tokio::select! {
                    _ = tokio::time::sleep(WATCH_EVERY) => {}
                    _ = me.rt.sh.outage_poke.notified() => {}
                }
                if me
                    .rt
                    .sh
                    .shutting_down
                    .load(std::sync::atomic::Ordering::SeqCst)
                {
                    break;
                }
                me.look().await;
            }
        });
    }

    /// The computer is about to sleep. Quick by design: the system waits about two seconds. The
    /// chats that are working are remembered (their transcripts get the line when it wakes) and
    /// the database's log is folded into the main file, so the work so far is safe even if the
    /// machine never wakes.
    pub fn suspending(&self) {
        let now = helm_core::now_ms();
        let busy = self.rt.busy_chats();
        self.state.lock().unwrap().suspend(now, busy);
        let db = self.rt.db().clone();
        let (done, wait) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            if let Err(e) = db.checkpoint() {
                log::warn!("checkpoint before sleep failed: {e}");
            }
            let _ = done.send(());
        });
        let _ = wait.recv_timeout(Duration::from_millis(1200));
    }

    /// The computer woke. What it knew of the connection is stale, so that starts afresh.
    pub fn resumed(&self) {
        let marker = self.state.lock().unwrap().resume(helm_core::now_ms());
        self.write_marker(marker);
    }

    fn write_marker(&self, marker: Option<Marker>) {
        if let Some(m) = marker {
            for id in &m.chats {
                self.rt
                    .add_context_row(id, ContextKind::Interruption, &m.text);
            }
        }
    }

    /// One look: probe if there is a reason, then every chat that failed takes its next step.
    async fn look(self: &Arc<Self>) {
        self.look_at(helm_core::now_ms()).await
    }

    /// One look, as of `now` (tests pass a later time to skip a wait).
    pub(crate) async fn look_at(self: &Arc<Self>, now: i64) {
        let rt = self.rt.clone();
        let Ok((working, stopped)) = tokio::task::spawn_blocking(move || {
            (
                on_the_internet(&rt),
                crate::recovery::waits_for_connection(&rt),
            )
        })
        .await
        else {
            return;
        };
        let probe_now = self
            .state
            .lock()
            .unwrap()
            .wants_probe(!working.is_empty() || !stopped.is_empty());
        if probe_now {
            let reached = self.probe.reach().await;
            let marker = self
                .state
                .lock()
                .unwrap()
                .probe(now, reached, &working, &stopped);
            self.write_marker(marker);
        }
        let online = self.state.lock().unwrap().online();
        let rt = self.rt.clone();
        let _ = tokio::task::spawn_blocking(move || crate::recovery::pass(&rt, now, online)).await;
    }
}

/// The chats working on Claude right now: a chat on a local model server does not depend on the
/// internet.
fn on_the_internet(rt: &ChatRuntime) -> Vec<String> {
    rt.db()
        .snapshot(|tx| {
            let mut st = tx.prepare(
                "SELECT id FROM chats WHERE archived = 0 AND status IN ('starting', 'running')
                   AND COALESCE(provider, '') = ''
                 ORDER BY updated_at DESC LIMIT 300",
            )?;
            let rows = st.query_map([], |r| r.get(0))?;
            rows.collect::<rusqlite::Result<Vec<String>>>()
        })
        .unwrap_or_else(|e| {
            log::warn!("outage watch could not read the chats: {e}");
            Vec::new()
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIN: i64 = 60_000;

    #[test]
    fn a_full_plan_window_turns_a_sign_in_failure_into_the_limit_notice() {
        use helm_core::usage_windows::Capacity;
        let tz = chrono::FixedOffset::east_opt(0).unwrap();
        let at = 1_700_000_000_000i64 + 3 * 3_600_000; // 01:13 UTC
        let full = |pct: f64, until: Option<i64>| Some(Capacity { pct, until });
        let refresh = "Failed to refresh OAuth token: another Claude Code process is refreshing it";
        let rows: &[(&str, Option<Capacity>, Option<&str>)] = &[
            (
                refresh,
                full(100.0, Some(at)),
                Some("Plan limit reached, resets at 01:13"),
            ),
            (
                "Please run /login",
                full(100.0, None),
                Some("Plan limit reached"),
            ),
            (refresh, full(99.0, Some(at)), None),
            (refresh, None, None),
            ("fetch failed", full(100.0, Some(at)), None),
        ];
        for (error, cap, want) in rows {
            let got = plan_limit_error(&tz, error, *cap);
            match want {
                Some(head) => assert_eq!(
                    got,
                    Some(format!(
                        "{head}

{error}"
                    )),
                    "{error}"
                ),
                None => assert_eq!(got, None, "{error}"),
            }
        }
    }

    #[test]
    fn the_texts_read_plainly() {
        for (ms, want) in [
            (MIN, "Offline for 1 min"),
            (3 * MIN + 10_000, "Offline for 3 min"),
            (60 * MIN, "Offline for 1 h"),
            (65 * MIN, "Offline for 1 h 5 min"),
        ] {
            assert_eq!(offline_text(ms), want);
        }
        let utc = chrono::Utc;
        let at = |h: i64, m: i64| (h * 60 + m) * MIN;
        assert_eq!(
            sleep_text_in(&utc, at(2, 10), at(6, 40)),
            "The computer slept 02:10–06:40"
        );
        // Past midnight: the weekday says which morning (1 Jan 1970 was a Thursday).
        assert_eq!(
            sleep_text_in(&utc, at(23, 0), at(30, 5)),
            "The computer slept Thu 23:00–Fri 06:05"
        );
    }

    #[test]
    fn an_outage_is_two_misses_and_is_marked_when_it_ends() {
        let mut o = Outages::default();
        let busy = vec!["a".to_owned()];
        // One miss is a blip: nothing is written when the connection answers again.
        assert_eq!(o.probe(0, false, &busy, &[]), None);
        assert!(!o.online());
        assert_eq!(o.probe(15_000, true, &busy, &[]), None);
        assert!(o.online());
        // Two misses start an outage from the first one; the chats seen working are marked.
        assert_eq!(o.probe(100_000, false, &busy, &[]), None);
        assert_eq!(o.probe(115_000, false, &["b".to_owned()], &[]), None);
        let m = o.probe(100_000 + 3 * MIN, true, &[], &[]).expect("marker");
        assert_eq!(m.chats, ["a", "b"]);
        assert_eq!(m.text, "Offline for 3 min");
        // Over: the next answer says nothing more.
        assert_eq!(o.probe(100_000 + 4 * MIN, true, &busy, &[]), None);
        // A short outage (under a minute) is not worth a line.
        o.probe(1_000_000, false, &busy, &[]);
        o.probe(1_015_000, false, &busy, &[]);
        assert_eq!(o.probe(1_030_000, true, &busy, &[]), None);
    }

    #[test]
    fn sleep_marks_the_chats_that_were_working_and_resets_the_connection() {
        let mut o = Outages::default();
        o.suspend(1_000, vec!["a".to_owned()]);
        // The second notice for one sleep changes nothing.
        o.suspend(2_000, vec!["b".to_owned()]);
        o.probe(3_000, false, &[], &[]);
        let m = o.resume(1_000 + 8 * 60 * MIN).expect("marker");
        assert_eq!(m.chats, ["a"]);
        assert!(m.text.starts_with("The computer slept "), "{}", m.text);
        assert!(o.online(), "what it knew of the connection is stale");
        // A repeated wake notice, a short nap, or no working chats: nothing to write.
        assert_eq!(o.resume(1_000 + 9 * 60 * MIN), None);
        o.suspend(0, vec!["a".to_owned()]);
        assert_eq!(o.resume(10_000), None);
        o.suspend(0, vec![]);
        assert_eq!(o.resume(60 * MIN), None);
    }
}
