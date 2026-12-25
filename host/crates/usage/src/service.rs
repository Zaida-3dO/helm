//! The meter's host service: one place that holds the reading, runs the control reader at
//! the allowed cadence and merges what chats report.
//!
//! - The host reads on launch and every ten minutes ([`UsageService::due`]): the figure behind the
//!   answer moves in steps of up to an hour, so asking more often tells nothing new. Refresh reads
//!   at once, but **never more often than once per 60 s**, and never two at once.
//! - Reads that fail come in spells of an hour or more, so each failure doubles the wait, up to an
//!   hour. The last numbers stay on show with their age and go on counting until their window
//!   resets.
//! - What the figures cannot say in time is that Claude has just refused a turn. A chat reports
//!   that ([`UsageService::ingest_passive`], [`UsageService::refused`]) and it is kept beside them.
//! - A cold first read can come back `no_limits` and then succeed seconds later (Claude Code
//!   2.1.289), so a `no_limits` answer is re-read after 15 s and again after 60 s
//!   ([`NO_LIMITS_RETRIES`]) instead of waiting for the UI's next poll. These re-reads are the
//!   host's own and do not move the floor's clock.
//! - A `no_figures` answer (the binary has limits but gave no numbers this time) is not re-read
//!   that way: it waits for the next read.
//!   After an hour of it the readiness line offers signing in again.
//! - A read whose number is **lower** than the one held for the same window is suspect (usage only
//!   climbs inside a window): it is held back and confirmed by one re-read 5 s later, and that
//!   answer is accepted whichever way it goes. Every control read is logged with its figures.
//! - A read runs in a short-lived helper (`helpers/usage`) on a thread of its own; the op answers
//!   at once and the result arrives as the `plan_usage` event.
//! - Whatever the helper cannot read is a readiness state with a reason, never an error toast.

use crate::store::{self, Passive};
use crate::types::*;
use helm_core::db::Database;
use helm_ipc::{AppEvent, EventSink};
use serde_json::Value;
use std::sync::{Arc, Mutex};

/// The floor between two reads.
pub const MIN_GAP_MS: i64 = 60_000;
/// How often the host reads by itself, and the longest it waits: after failures, or while the
/// chats bring the figures.
pub const READ_EVERY_MS: i64 = 10 * 60_000;
const LONGEST_WAIT_MS: i64 = 60 * 60_000;
/// The re-reads after a `no_limits` answer, each counted from the answer before it.
pub const NO_LIMITS_RETRIES: [std::time::Duration; 2] = [
    std::time::Duration::from_secs(15),
    std::time::Duration::from_secs(60),
];
/// The wait before the one confirming re-read of a control read that came in lower than the
/// number held for the same window.
pub const LOWER_RECHECK_DELAY: std::time::Duration = std::time::Duration::from_secs(5);

/// What the control reader answered, as the helper prints it.
#[derive(Clone, Debug, PartialEq)]
pub enum ControlAnswer {
    Reading {
        plan: Option<String>,
        five_hour: Option<(Option<f64>, Option<i64>)>,
        weekly: Option<(Option<f64>, Option<i64>)>,
        per_model: Vec<(String, Option<f64>, Option<i64>)>,
        version: Option<String>,
        /// The binary the read ran, when the reader knows it.
        binary_path: Option<String>,
    },
    /// `no_binary`, `unsupported`, `no_limits`, `no_figures`, `timeout` or `error`.
    Failed {
        reason: String,
        message: String,
        version: Option<String>,
    },
}

/// Runs one control read. The app's reader starts the helper; tests supply their own.
pub trait PlanReader: Send + Sync {
    fn read(&self) -> ControlAnswer;

    /// One control read cut off at `at_most`, for a caller with its own deadline (the agent tool's
    /// fresh reading). The default ignores the deadline and runs the ordinary read.
    fn read_within(&self, at_most: std::time::Duration) -> ControlAnswer {
        let _ = at_most;
        self.read()
    }
}

/// What asking for a fresh reading on the spot came down to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FreshOutcome {
    /// A control read ran there and answered.
    Read,
    /// The read ran but the binary did not give numbers; the snapshot's readiness says why.
    Failed,
    /// One was running already, so nothing new was started.
    InProgress,
    /// The 60 s floor forbade another read yet; the snapshot may be seconds old.
    TooSoon,
}

fn window(v: &Value) -> Option<(Option<f64>, Option<i64>)> {
    if v.is_null() {
        return None;
    }
    Some((
        v.get("pct").and_then(Value::as_f64),
        v.get("resetsAt").and_then(Value::as_i64),
    ))
}

/// Parse the helper's one JSON line.
pub fn parse_answer(v: &Value) -> ControlAnswer {
    let version = v.get("version").and_then(Value::as_str).map(str::to_owned);
    if v.get("ok").and_then(Value::as_bool) == Some(true) {
        let r = &v["reading"];
        return ControlAnswer::Reading {
            plan: r.get("plan").and_then(Value::as_str).map(str::to_owned),
            five_hour: window(&r["fiveHour"]),
            weekly: window(&r["weekly"]),
            binary_path: None,
            per_model: r["perModel"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|m| {
                            Some((
                                m.get("model")?.as_str()?.to_owned(),
                                m.get("pct").and_then(Value::as_f64),
                                m.get("resetsAt").and_then(Value::as_i64),
                            ))
                        })
                        .collect()
                })
                .unwrap_or_default(),
            version,
        };
    }
    ControlAnswer::Failed {
        reason: v
            .get("reason")
            .and_then(Value::as_str)
            .unwrap_or("error")
            .to_owned(),
        message: v
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("The usage helper gave no answer.")
            .to_owned(),
        version,
    }
}

/// A control read held back because it came in lower than the number held for the same window,
/// waiting for the confirming re-read.
struct Held {
    plan: Option<String>,
    five_hour: Option<(Option<f64>, Option<i64>)>,
    weekly: Option<(Option<f64>, Option<i64>)>,
    per_model: Vec<(String, Option<f64>, Option<i64>)>,
    at: i64,
}

#[derive(Default)]
struct State {
    stored: StoredUsage,
    running: bool,
    last_attempt: Option<i64>,
    /// When the last read was started, floor-checked or not — what the UI dates as "asked".
    last_ask: Option<i64>,
    /// The last control read's failure, cleared by the next success.
    failure: Option<(String, String)>,
    /// `no_limits` re-reads used since the last reading.
    no_limits_retries: usize,
    /// Reads that failed since the last one that answered.
    failures: u32,
    /// When `no_figures` answers began, while they last; a reading or another failure clears it.
    no_figures_since: Option<i64>,
    /// A reading held back until its confirming re-read answers.
    pending_low: Option<Held>,
    version: Option<String>,
    /// The last line written to the log about a read.
    logged: String,
}

impl State {
    /// Log what a read answered, once: a read every minute mostly answers what the last one did.
    fn log_once(&mut self, level: log::Level, line: String) {
        if self.logged != line {
            log::log!(level, "{line}");
            self.logged = line;
        }
    }
}

pub struct UsageService {
    db: Arc<Database>,
    events: Arc<dyn EventSink>,
    reader: Arc<dyn PlanReader>,
    state: Mutex<State>,
    retry_delays: Vec<std::time::Duration>,
    lower_recheck: std::time::Duration,
    /// Told when a window Claude had shut is open again.
    opened: std::sync::OnceLock<Box<dyn Fn() + Send + Sync>>,
}

impl UsageService {
    pub fn new(db: Arc<Database>, events: Arc<dyn EventSink>, reader: Arc<dyn PlanReader>) -> Self {
        let stored = store::load(&db);
        Self {
            db,
            events,
            reader,
            state: Mutex::new(State {
                stored,
                ..State::default()
            }),
            retry_delays: NO_LIMITS_RETRIES.to_vec(),
            lower_recheck: LOWER_RECHECK_DELAY,
            opened: std::sync::OnceLock::new(),
        }
    }

    #[cfg(test)]
    fn with_retry_delays(mut self, d: Vec<std::time::Duration>) -> Self {
        self.retry_delays = d;
        self
    }

    #[cfg(test)]
    fn with_lower_recheck(mut self, d: std::time::Duration) -> Self {
        self.lower_recheck = d;
        self
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub fn snapshot(&self, now: i64) -> UsageSnapshot {
        let st = self.lock();
        snapshot_of(&st, now)
    }

    fn emit(&self, snap: &UsageSnapshot) {
        if let Ok(Value::Object(m)) = serde_json::to_value(snap) {
            let mut e = AppEvent::new("plan_usage");
            for (k, v) in m {
                e = e.with(&k, v);
            }
            self.events.emit(e);
        }
    }

    /// Install what is told when a window opens before its time. Once.
    pub fn on_opened(&self, f: impl Fn() + Send + Sync + 'static) {
        let _ = self.opened.set(Box::new(f));
    }

    fn tell_opened(&self, was_shut: usize, still_shut: usize) {
        if still_shut < was_shut {
            if let Some(f) = self.opened.get() {
                f();
            }
        }
    }

    /// Windows a chat's worker reported from `rate_limit_event` lines.
    pub fn ingest_passive(&self, windows: &[Passive], now: i64) {
        let (snap, was, still) = {
            let mut st = self.lock();
            let was = st.stored.refusals.len();
            if !store::apply_passive(&mut st.stored, windows, now) {
                return;
            }
            store::save(&self.db, &st.stored, now);
            (snapshot_of(&st, now), was, st.stored.refusals.len())
        };
        self.emit(&snap);
        self.tell_opened(was, still);
    }

    /// A chat's turn was refused over the plan's limits, in these words. Where the chat's worker
    /// has already reported it with its reset time, that stands.
    pub fn refused(&self, error: &str, now: i64) {
        let said = crate::refusal::read(error, &chrono::Local::now());
        let mut st = self.lock();
        let told =
            st.stored.refusals.iter().any(|r| {
                r.window == said.window && r.model == said.model && now - r.at < MIN_GAP_MS
            });
        if !told {
            store::refuse(&mut st.stored, said.window, said.model, said.until, now);
            store::save(&self.db, &st.stored, now);
        }
    }

    /// Whether it is time for the host's own read. Every answer Claude gives a chat brings both
    /// windows' figures, so while chats are working only the limits on single models need one.
    pub fn due(&self, now: i64) -> bool {
        let st = self.lock();
        let fresh = |w: &Option<UsageWindow>| {
            w.as_ref().is_some_and(|w| {
                w.source == UsageSource::RateLimitEvent
                    && w.pct.is_some()
                    && now - w.at < READ_EVERY_MS
            })
        };
        let wait = if fresh(&st.stored.five_hour) && fresh(&st.stored.weekly) {
            LONGEST_WAIT_MS
        } else {
            (READ_EVERY_MS << st.failures.saturating_sub(1).min(6)).min(LONGEST_WAIT_MS)
        };
        !st.running && st.last_attempt.is_none_or(|t| now - t >= wait)
    }

    fn finish_control(self: &Arc<Self>, answer: ControlAnswer, now: i64) {
        let mut retry = None;
        let (snap, was, still) = {
            let mut st = self.lock();
            let was = st.stored.refusals.len();
            st.running = false;
            match answer {
                ControlAnswer::Reading {
                    plan,
                    five_hour,
                    weekly,
                    per_model,
                    version,
                    binary_path,
                } => {
                    st.log_once(
                        log::Level::Info,
                        format!(
                            "plan usage read ({}; Claude Code {}): five_hour {}, weekly {}",
                            binary_path.as_deref().unwrap_or("claude"),
                            version.as_deref().unwrap_or("version unknown"),
                            log_window(&five_hour),
                            log_window(&weekly),
                        ),
                    );
                    st.failure = None;
                    st.no_figures_since = None;
                    st.no_limits_retries = 0;
                    st.failures = 0;
                    if version.is_some() {
                        st.version = version;
                    }
                    let confirming = st.pending_low.take();
                    if confirming.is_none() && store::below_held(&st.stored, &five_hour, &weekly) {
                        // Lower than the held number for the same window: usage only climbs
                        // inside a window, so hold this reading back and confirm it with one
                        // more read; that answer goes in whichever way it lands.
                        st.pending_low = Some(Held {
                            plan,
                            five_hour,
                            weekly,
                            per_model,
                            at: now,
                        });
                        retry = Some(self.lower_recheck);
                    } else {
                        if let Some(h) = confirming {
                            store::apply_control(
                                &mut st.stored,
                                h.plan,
                                h.five_hour,
                                h.weekly,
                                h.per_model,
                                h.at,
                            );
                        }
                        store::apply_control(
                            &mut st.stored,
                            plan,
                            five_hour,
                            weekly,
                            per_model,
                            now,
                        );
                        store::save(&self.db, &st.stored, now);
                    }
                }
                ControlAnswer::Failed {
                    reason,
                    message,
                    version,
                } => {
                    st.failures = st.failures.saturating_add(1);
                    st.log_once(
                        log::Level::Warn,
                        format!("plan usage read failed: {reason}: {message}"),
                    );
                    if version.is_some() {
                        st.version = version;
                    }
                    if reason == "no_figures" {
                        st.no_figures_since.get_or_insert(now);
                    } else {
                        st.no_figures_since = None;
                    }
                    if reason == "no_limits" {
                        retry = self.retry_delays.get(st.no_limits_retries).copied();
                        st.no_limits_retries += 1;
                    }
                    st.failure = Some((reason, message));
                    if let Some(h) = st.pending_low.take() {
                        // The confirming read did not answer: the number it was checking is the
                        // best Helm has, so it goes in after all.
                        store::apply_control(
                            &mut st.stored,
                            h.plan,
                            h.five_hour,
                            h.weekly,
                            h.per_model,
                            h.at,
                        );
                        store::save(&self.db, &st.stored, now);
                    }
                }
            }
            (snapshot_of(&st, now), was, st.stored.refusals.len())
        };
        self.emit(&snap);
        self.tell_opened(was, still);
        if let Some(delay) = retry {
            let me = self.clone();
            let _ = std::thread::Builder::new()
                .name("plan-usage-retry".into())
                .spawn(move || {
                    std::thread::sleep(delay);
                    me.start_read(helm_core::now_ms(), false);
                });
        }
    }

    /// Start a read when the floor allows and none is running. Always answers with the current
    /// snapshot; the result of a started read arrives as the `plan_usage` event.
    pub fn refresh(self: &Arc<Self>, now: i64) -> UsageSnapshot {
        self.start_read(now, true);
        self.snapshot(now)
    }

    /// Ask the binary for a reading now, on the calling thread, and answer with the snapshot that
    /// results (and what the ask came down to). The floor still holds and two reads never overlap;
    /// the reader is asked with `at_most` so a helper that cannot answer in time is cut off and the
    /// caller keeps its own deadline.
    pub fn fresh_read(
        self: &Arc<Self>,
        now: i64,
        at_most: std::time::Duration,
    ) -> (UsageSnapshot, FreshOutcome) {
        if !self.claim(now) {
            let st = self.lock();
            let outcome = if st.running {
                FreshOutcome::InProgress
            } else {
                FreshOutcome::TooSoon
            };
            return (snapshot_of(&st, now), outcome);
        }
        let answer = self.reader.read_within(at_most);
        let failed = matches!(answer, ControlAnswer::Failed { .. });
        self.finish_control(answer, now);
        let outcome = if failed {
            FreshOutcome::Failed
        } else {
            FreshOutcome::Read
        };
        (self.snapshot(now), outcome)
    }

    /// Take the slot for one floor-checked read: true when none runs and the floor allows, marking
    /// the attempt so the next one waits.
    fn claim(&self, now: i64) -> bool {
        let mut st = self.lock();
        let due = st.last_attempt.is_none_or(|t| now - t >= MIN_GAP_MS);
        if st.running || !due {
            false
        } else {
            st.running = true;
            st.last_attempt = Some(now);
            st.last_ask = Some(now);
            true
        }
    }

    /// Start a read unless one is running (and, for `floor`, unless the 60 s floor forbids it).
    fn start_read(self: &Arc<Self>, now: i64, floor: bool) {
        let start = {
            let mut st = self.lock();
            let due = !floor || st.last_attempt.is_none_or(|t| now - t >= MIN_GAP_MS);
            if st.running || !due {
                false
            } else {
                st.running = true;
                st.last_ask = Some(now);
                if floor {
                    st.last_attempt = Some(now);
                }
                true
            }
        };
        if start {
            let me = self.clone();
            let spawned = std::thread::Builder::new()
                .name("plan-usage".into())
                .spawn(move || {
                    let answer = me.reader.read();
                    me.finish_control(answer, helm_core::now_ms());
                });
            if spawned.is_err() {
                self.finish_control(
                    ControlAnswer::Failed {
                        reason: "error".into(),
                        message: "Helm could not start the usage reader.".into(),
                        version: None,
                    },
                    now,
                );
            }
        }
    }
}

fn snapshot_of(st: &State, now: i64) -> UsageSnapshot {
    let reading = store::reading(&st.stored, now);
    let readiness = readiness(
        &st.failure,
        st.version.as_deref(),
        reading.as_ref().map(|r| r.fetched_at),
        st.running,
        st.last_attempt.is_some(),
        st.no_figures_since,
        now,
    );
    UsageSnapshot {
        reading,
        readiness,
        refreshing: st.running,
        next_refresh_at: st.last_attempt.map(|t| t + MIN_GAP_MS).filter(|t| *t > now),
        asked_at: st.last_ask,
    }
}

const WHERE_TO_ACT: &str = "Open Settings → Usage";
const ACT_TARGET: &str = "settings:usage";
/// After this long of `no_figures` answers, the readiness line offers signing in again.
const SIGN_IN_HINT_AFTER_MS: i64 = 60 * 60_000;

/// A control read's raw figures for the log.
fn log_window(w: &Option<(Option<f64>, Option<i64>)>) -> String {
    match w {
        None => "no window".into(),
        Some((pct, resets)) => format!(
            "{} at reset {}",
            pct.map(|p| p.to_string())
                .unwrap_or_else(|| "no number".into()),
            resets
                .map(|r| r.to_string())
                .unwrap_or_else(|| "unknown".into()),
        ),
    }
}

/// "less than a minute ago", "5 min ago", "2 h ago", "3 d ago".
fn age_text(ms: i64) -> String {
    let (min, hour, day) = (60_000, 3_600_000, 86_400_000);
    match ms.max(0) {
        d if d < min => "less than a minute ago".into(),
        d if d < hour => format!("{} min ago", d / min),
        d if d < day => format!("{} h ago", d / hour),
        d => format!("{} d ago", d / day),
    }
}

/// The readiness rule: with no reading, say why and where to act. `reading_at` is when the numbers
/// held were read, if any are held.
fn readiness(
    failure: &Option<(String, String)>,
    version: Option<&str>,
    reading_at: Option<i64>,
    running: bool,
    tried: bool,
    no_figures_since: Option<i64>,
    now: i64,
) -> UsageReadiness {
    let have_reading = reading_at.is_some();
    let mk = |state, reason: String, act: bool| UsageReadiness {
        state,
        reason,
        action_label: act.then(|| WHERE_TO_ACT.to_owned()),
        action_target: act.then(|| ACT_TARGET.to_owned()),
        binary_version: version.map(str::to_owned),
    };
    let with_version = |s: &str| match version {
        Some(v) => format!("{s} (Claude Code {v})"),
        None => s.to_owned(),
    };
    match failure {
        Some((reason, message)) => {
            let text = match reason.as_str() {
                "unsupported" if have_reading => {
                    with_version("This Claude Code version did not report plan usage; showing the last reading from a chat")
                }
                "unsupported" => with_version(
                    "This Claude Code version did not report plan usage. Update Claude Code, or start a chat: its rate-limit messages fill the meter",
                ),
                "no_binary" => "Helm could not find Claude Code, so it cannot read plan usage. Install it, or set its path in Settings".to_owned(),
                "no_limits" => with_version(
                    "Claude Code reports no plan limits for this sign-in (an API key or another provider has none). The meter is off",
                ),
                "no_figures" => {
                    let mut text = "Claude Code didn't return usage figures this time".to_owned();
                    if let Some(at) = reading_at {
                        text.push_str(&format!(
                            "; showing the last numbers from {}",
                            age_text(now - at)
                        ));
                    }
                    text.push('.');
                    let long = no_figures_since.is_some_and(|t| now - t > SIGN_IN_HINT_AFTER_MS);
                    if long {
                        text.push_str(" Signing in again may fix it.");
                    }
                    return UsageReadiness {
                        state: if have_reading {
                            ReadinessState::Ready
                        } else {
                            ReadinessState::Inactive
                        },
                        reason: text,
                        action_label: long.then(|| "Sign in again".to_owned()),
                        action_target: long.then(|| "signin".to_owned()),
                        binary_version: version.map(str::to_owned),
                    };
                }
                "timeout" => "Claude Code did not answer the usage request in time. Try Refresh".to_owned(),
                _ => format!("Plan usage could not be read: {message}"),
            };
            let state = if have_reading {
                ReadinessState::Ready
            } else {
                ReadinessState::Inactive
            };
            mk(state, text, true)
        }
        None if have_reading => mk(
            ReadinessState::Ready,
            "Plan usage is up to date.".into(),
            false,
        ),
        None if running || !tried => mk(
            ReadinessState::Inactive,
            "Reading plan usage from Claude Code…".into(),
            false,
        ),
        None => mk(
            ReadinessState::Inactive,
            "No plan usage has been read yet. Try Refresh".into(),
            true,
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use helm_ipc::RecordingSink;
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Scripted {
        answers: Mutex<Vec<ControlAnswer>>,
        calls: AtomicUsize,
    }
    impl PlanReader for Scripted {
        fn read(&self) -> ControlAnswer {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.answers.lock().unwrap().remove(0)
        }
    }

    fn reading(pct: f64) -> ControlAnswer {
        ControlAnswer::Reading {
            plan: Some("max".into()),
            five_hour: Some((Some(pct), Some(5_000_000))),
            weekly: Some((Some(50.0), Some(9_000_000))),
            per_model: vec![],
            version: Some("2.1.289".into()),
            binary_path: Some("C:\\claude\\claude.exe".into()),
        }
    }

    fn service(
        answers: Vec<ControlAnswer>,
    ) -> (
        Arc<UsageService>,
        Arc<Scripted>,
        Arc<RecordingSink>,
        tempfile::TempDir,
    ) {
        let mut reg = helm_core::db::MigrationRegistry::new();
        reg.initializer("plan-usage", store::init);
        let dir = tempfile::tempdir().unwrap();
        let db = Arc::new(Database::open(&dir.path().join("t.sqlite3"), &reg).unwrap());
        let reader = Arc::new(Scripted {
            answers: Mutex::new(answers),
            calls: AtomicUsize::new(0),
        });
        let sink = Arc::new(RecordingSink::default());
        let events: Arc<dyn EventSink> = sink.clone();
        (
            Arc::new(UsageService::new(db, events, reader.clone())),
            reader,
            sink,
            dir,
        )
    }

    fn wait_until(svc: &UsageService, f: impl Fn(&UsageSnapshot) -> bool) -> UsageSnapshot {
        for _ in 0..200 {
            let s = svc.snapshot(helm_core::now_ms());
            if f(&s) {
                return s;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("timed out");
    }

    fn wait_for(f: impl Fn() -> bool) {
        for _ in 0..200 {
            if f() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("timed out");
    }

    fn no_limits() -> ControlAnswer {
        ControlAnswer::Failed {
            reason: "no_limits".into(),
            message: "The binary reports no plan limits for this sign-in".into(),
            version: None,
        }
    }

    fn no_figures() -> ControlAnswer {
        ControlAnswer::Failed {
            reason: "no_figures".into(),
            message: "The binary returned no usage figures this time".into(),
            version: None,
        }
    }

    fn quick(svc: Arc<UsageService>) -> Arc<UsageService> {
        let d = std::time::Duration::from_millis(30);
        let svc = Arc::into_inner(svc).unwrap().with_retry_delays(vec![d, d]);
        Arc::new(svc)
    }

    /// A cold `no_limits` first read is re-read soon, not at the next 10-minute poll;
    /// the re-reads stop after their schedule and do not move the floor.
    #[test]
    fn a_no_limits_answer_is_read_again_soon() {
        let (svc, reader, _sink, _d) = service(vec![no_limits(), no_limits(), reading(7.0)]);
        let svc = quick(svc);
        let t0 = 1_000_000;
        svc.refresh(t0);
        let got = wait_until(&svc, |s| s.reading.is_some());
        assert_eq!(got.readiness.state, ReadinessState::Ready);
        assert_eq!(reader.calls.load(Ordering::SeqCst), 3);
        assert_eq!(
            svc.refresh(t0 + 1).next_refresh_at,
            Some(t0 + MIN_GAP_MS),
            "the floor still counts from the refresh that was asked for"
        );

        // With the schedule spent, a lasting `no_limits` stops re-reading.
        let (svc, reader, _sink, _d) =
            service(vec![no_limits(), no_limits(), no_limits(), reading(1.0)]);
        let svc = quick(svc);
        svc.refresh(t0);
        wait_for(|| reader.calls.load(Ordering::SeqCst) == 3);
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert_eq!(
            reader.calls.load(Ordering::SeqCst),
            3,
            "no fourth read on its own"
        );

        // A `no_figures` answer keeps the last numbers and shows their age; it uses none of the
        // `no_limits` re-reads, and an hour of it adds the sign-in offer. A reading clears all that.
        let (svc, reader, _sink, _d) =
            service(vec![reading(7.0), no_figures(), no_figures(), reading(8.0)]);
        let budget = std::time::Duration::from_secs(1);
        let pct = |s: &UsageSnapshot| s.reading.as_ref().unwrap().five_hour.as_ref().unwrap().pct;
        svc.fresh_read(t0, budget);
        let (snap, outcome) = svc.fresh_read(t0 + MIN_GAP_MS, budget);
        assert_eq!(outcome, FreshOutcome::Failed);
        assert_eq!(pct(&snap), Some(7.0), "the last numbers stay");
        assert_eq!(snap.readiness.state, ReadinessState::Ready);
        assert!(
            snap.readiness
                .reason
                .contains("showing the last numbers from 1 min ago"),
            "{}",
            snap.readiness.reason
        );
        assert_eq!(snap.readiness.action_target, None, "no sign-in offer yet");
        std::thread::sleep(std::time::Duration::from_millis(100));
        assert_eq!(
            reader.calls.load(Ordering::SeqCst),
            2,
            "no re-read of its own"
        );
        let later = t0 + MIN_GAP_MS + SIGN_IN_HINT_AFTER_MS + 1;
        let (snap, _) = svc.fresh_read(later, budget);
        assert!(snap
            .readiness
            .reason
            .contains("Signing in again may fix it."));
        assert!(snap.readiness.reason.contains("1 h ago"));
        assert_eq!(snap.readiness.action_target.as_deref(), Some("signin"));
        let (snap, _) = svc.fresh_read(later + MIN_GAP_MS, budget);
        assert_eq!(pct(&snap), Some(8.0));
        assert_eq!(snap.readiness.reason, "Plan usage is up to date.");
    }

    #[test]
    fn a_refresh_reads_once_then_the_floor_holds_for_sixty_seconds() {
        let (svc, reader, sink, _d) = service(vec![reading(7.0), reading(9.0)]);
        let t0 = 1_000_000;
        let first = svc.refresh(t0);
        // The op answers at once and the read finishes on its own thread, which may already be
        // done by the time the snapshot is taken: either way a read was started and not lost.
        assert!(
            first.refreshing || first.reading.is_some(),
            "a read was started"
        );
        assert_eq!(first.next_refresh_at, Some(t0 + MIN_GAP_MS));
        assert_eq!(first.asked_at, Some(t0), "the UI can date the last ask");
        let done = wait_until(&svc, |s| s.reading.is_some());
        assert_eq!(
            done.reading
                .as_ref()
                .unwrap()
                .five_hour
                .as_ref()
                .unwrap()
                .pct,
            Some(7.0)
        );
        assert_eq!(done.readiness.state, ReadinessState::Ready);
        // The reading is stored before the event is emitted (outside the lock): wait for it.
        wait_for(|| !sink.kinds().is_empty());
        assert_eq!(sink.kinds(), ["plan_usage"]);
        // Inside the floor: no second read, whatever asks.
        let again = svc.refresh(t0 + MIN_GAP_MS - 1);
        assert!(!again.refreshing);
        assert_eq!(reader.calls.load(Ordering::SeqCst), 1);
        assert_eq!(again.next_refresh_at, Some(t0 + MIN_GAP_MS));
        // At the floor it reads again.
        svc.refresh(t0 + MIN_GAP_MS);
        wait_until(&svc, |s| {
            s.reading
                .as_ref()
                .is_some_and(|r| r.five_hour.as_ref().unwrap().pct == Some(9.0))
        });
        assert_eq!(reader.calls.load(Ordering::SeqCst), 2);
    }

    /// The agent tool's `fresh` ask: one read on the spot, the floor it sets applies to the meter
    /// as well, and inside the floor the ask answers with what is on hand instead of reading.
    #[test]
    fn a_fresh_read_answers_on_the_spot_and_keeps_the_floor() {
        let (svc, reader, _sink, _d) = service(vec![reading(7.0), reading(9.0)]);
        let t0 = 1_000_000;
        let budget = std::time::Duration::from_secs(1);
        let (snap, outcome) = svc.fresh_read(t0, budget);
        assert_eq!(outcome, FreshOutcome::Read);
        assert_eq!(
            snap.reading
                .as_ref()
                .unwrap()
                .five_hour
                .as_ref()
                .unwrap()
                .pct,
            Some(7.0),
            "the answer arrives in the call, not later as an event"
        );
        assert!(!snap.refreshing);
        assert_eq!(reader.calls.load(Ordering::SeqCst), 1);
        // Inside the floor a second ask reads nothing and says so, with the numbers it has.
        let (snap2, outcome2) = svc.fresh_read(t0 + 1, budget);
        assert_eq!(outcome2, FreshOutcome::TooSoon);
        assert_eq!(reader.calls.load(Ordering::SeqCst), 1);
        assert_eq!(
            snap2
                .reading
                .as_ref()
                .unwrap()
                .five_hour
                .as_ref()
                .unwrap()
                .pct,
            Some(7.0)
        );
        assert_eq!(snap2.next_refresh_at, Some(t0 + MIN_GAP_MS));
        // The tool's read moved the meter's floor too: the UI's Refresh is refused inside it.
        assert!(!svc.refresh(t0 + MIN_GAP_MS - 1).refreshing);
        // Past the floor it reads again.
        let (snap3, outcome3) = svc.fresh_read(t0 + MIN_GAP_MS, budget);
        assert_eq!(outcome3, FreshOutcome::Read);
        assert_eq!(snap3.reading.unwrap().five_hour.unwrap().pct, Some(9.0));
        assert_eq!(reader.calls.load(Ordering::SeqCst), 2);
    }

    /// A read lower than the held number for the same window is not taken at once: one re-read
    /// confirms it a few seconds later, and the confirming answer lands whichever way it goes.
    /// A higher read needs no confirming.
    #[test]
    fn a_lower_read_in_the_same_window_is_confirmed_by_one_re_read() {
        let (svc, reader, _sink, _d) =
            service(vec![reading(7.0), reading(4.0), reading(6.0), reading(9.0)]);
        let svc = Arc::new(
            Arc::into_inner(svc)
                .unwrap()
                .with_lower_recheck(std::time::Duration::from_millis(40)),
        );
        let t0 = 1_000_000;
        let budget = std::time::Duration::from_secs(1);
        let pct = |s: &UsageSnapshot| s.reading.as_ref().unwrap().five_hour.as_ref().unwrap().pct;
        let (snap, _) = svc.fresh_read(t0, budget);
        assert_eq!(pct(&snap), Some(7.0));
        // Lower, same window: held back; the meter keeps showing the older, higher number.
        let (snap2, outcome) = svc.fresh_read(t0 + MIN_GAP_MS, budget);
        assert_eq!(outcome, FreshOutcome::Read);
        assert_eq!(pct(&snap2), Some(7.0), "the lower number waits");
        assert_eq!(snap2.asked_at, Some(t0 + MIN_GAP_MS));
        assert_eq!(reader.calls.load(Ordering::SeqCst), 2);
        // The confirming read lands in its place; nothing re-reads after that.
        let done = wait_until(&svc, |s| pct(s) == Some(6.0));
        assert_eq!(done.readiness.state, ReadinessState::Ready);
        std::thread::sleep(std::time::Duration::from_millis(150));
        assert_eq!(
            reader.calls.load(Ordering::SeqCst),
            3,
            "confirmed once, never again for the same drop"
        );
        // A higher read needs no confirmation: it goes in at once.
        svc.refresh(t0 + 2 * MIN_GAP_MS);
        wait_until(&svc, |s| pct(s) == Some(9.0));
        assert_eq!(reader.calls.load(Ordering::SeqCst), 4);
    }

    /// A confirming re-read that fails lets the held-back number in after all: it is still the
    /// newest answer Helm has.
    #[test]
    fn a_failed_confirming_read_still_lands_the_number_it_was_checking() {
        let (svc, reader, _sink, _d) = service(vec![reading(7.0), reading(4.0), no_figures()]);
        let svc = Arc::new(
            Arc::into_inner(svc)
                .unwrap()
                .with_lower_recheck(std::time::Duration::from_millis(40)),
        );
        let t0 = 1_000_000;
        let budget = std::time::Duration::from_secs(1);
        let pct = |s: &UsageSnapshot| s.reading.as_ref().unwrap().five_hour.as_ref().unwrap().pct;
        svc.fresh_read(t0, budget);
        let (snap2, _) = svc.fresh_read(t0 + MIN_GAP_MS, budget);
        assert_eq!(pct(&snap2), Some(7.0), "held back first");
        let done = wait_until(&svc, |s| pct(s) == Some(4.0));
        assert!(
            done.readiness
                .reason
                .starts_with("Claude Code didn't return usage figures this time; showing"),
            "{}",
            done.readiness.reason
        );
        std::thread::sleep(std::time::Duration::from_millis(150));
        assert_eq!(reader.calls.load(Ordering::SeqCst), 3, "no second re-read");
    }

    #[test]
    fn an_unsupported_binary_is_a_readiness_state_with_the_version_and_a_place_to_act() {
        let (svc, _r, _s, _d) = service(vec![ControlAnswer::Failed {
            reason: "unsupported".into(),
            message: "Unknown request".into(),
            version: Some("1.0.0".into()),
        }]);
        svc.refresh(10);
        let s = wait_until(&svc, |s| !s.refreshing);
        assert!(s.reading.is_none());
        assert_eq!(s.readiness.state, ReadinessState::Inactive);
        assert!(s.readiness.reason.contains("did not report plan usage"));
        assert!(s.readiness.reason.contains("1.0.0"));
        assert_eq!(s.readiness.action_target.as_deref(), Some("settings:usage"));
        // A chat's rate-limit line then supplies a reading, and the reason says so.
        svc.ingest_passive(
            &[Passive {
                kind: "five_hour".into(),
                pct: Some(33.0),
                resets_at: Some(77),
                answered: None,
            }],
            helm_core::now_ms(),
        );
        let s = svc.snapshot(helm_core::now_ms());
        assert_eq!(s.readiness.state, ReadinessState::Ready);
        assert!(s
            .readiness
            .reason
            .contains("showing the last reading from a chat"));
        assert_eq!(s.reading.unwrap().source, UsageSource::RateLimitEvent);
    }

    #[test]
    fn nothing_read_yet_says_so_and_a_success_clears_an_old_failure() {
        let (svc, _r, _s, _d) = service(vec![
            ControlAnswer::Failed {
                reason: "timeout".into(),
                message: "slow".into(),
                version: None,
            },
            reading(1.0),
        ]);
        let before = svc.snapshot(0);
        assert!(before.readiness.reason.contains("Reading plan usage"));
        svc.refresh(0);
        let s = wait_until(&svc, |s| !s.refreshing);
        assert!(s.readiness.reason.contains("did not answer"));
        svc.refresh(MIN_GAP_MS);
        let s = wait_until(&svc, |s| s.reading.is_some());
        assert_eq!(s.readiness.reason, "Plan usage is up to date.");
    }

    /// The host's own read is due every ten minutes, and once an hour while chats bring both
    /// windows' figures.
    #[test]
    fn the_host_reads_less_often_while_chats_bring_the_figures() {
        let (svc, _r, _s, _d) = service(vec![reading(1.0)]);
        // A read is dated by the real clock when it ends.
        let t0 = helm_core::now_ms();
        let (ten, hour) = (t0 + READ_EVERY_MS, t0 + LONGEST_WAIT_MS);
        assert!(svc.due(t0), "nothing was read yet");
        svc.refresh(t0);
        wait_until(&svc, |s| !s.refreshing);
        assert!(!svc.due(ten - 1));
        assert!(svc.due(ten));
        let line = |kind: &str| Passive {
            kind: kind.into(),
            pct: Some(2.0),
            resets_at: Some(t0 + 9 * LONGEST_WAIT_MS),
            answered: Some(true),
        };
        svc.ingest_passive(&[line("five_hour")], ten);
        assert!(svc.due(ten), "one window is not enough");
        svc.ingest_passive(&[line("five_hour"), line("seven_day")], ten);
        assert!(!svc.due(ten + READ_EVERY_MS - 1));
        assert!(svc.due(ten + READ_EVERY_MS), "the chats have gone quiet");
        svc.ingest_passive(&[line("five_hour"), line("seven_day")], hour - 1);
        assert!(!svc.due(hour - 1));
        assert!(svc.due(hour), "the limits on single models");
    }

    #[test]
    fn the_helper_line_parses_both_ways() {
        let ok = parse_answer(&json!({"ok": true, "version": "2.1.289",
            "reading": {"plan": "max", "fiveHour": {"pct": 5, "resetsAt": 10}, "weekly": null,
                        "perModel": [{"model": "Fable", "pct": 0, "resetsAt": 20}]}}));
        assert_eq!(
            ok,
            ControlAnswer::Reading {
                plan: Some("max".into()),
                five_hour: Some((Some(5.0), Some(10))),
                weekly: None,
                per_model: vec![("Fable".into(), Some(0.0), Some(20))],
                version: Some("2.1.289".into()),
                binary_path: None,
            }
        );
        let bad = parse_answer(&json!({"ok": false, "reason": "no_limits", "message": "m"}));
        assert!(matches!(bad, ControlAnswer::Failed { ref reason, .. } if reason == "no_limits"));
        assert!(matches!(
            parse_answer(&json!("junk")),
            ControlAnswer::Failed { .. }
        ));
    }
}
