//! Keeping Claude Code up to date.
//!
//! Chats run Claude Code with its own updater switched off, so nothing is replaced in the middle
//! of a turn. Helm runs `claude update` itself instead: by itself at most once a day, once no chat
//! has worked for a while, or when the user presses "Update now" in Settings > Runtime. Either way
//! it waits until no chat is working, and holds the [`Gate`] that everything starting Claude Code
//! waits on, so no start meets a program that is being replaced. An open chat that is idle keeps
//! the version it runs until it next starts.
//!
//! Before the gate opens again the program is asked for its version. If it does not answer, the
//! version before goes back.
//!
//! | op | does |
//! |---|---|
//! | `claude_update_status` | the switch, what is happening now, the last check and its result |
//! | `claude_update_set` | `{enabled}`: whether Helm updates it by itself |
//! | `claude_update_now` | update as soon as no chat works; `{cancel: true}` calls a waiting one off |
//!
//! Every change of the status is announced as `claude_update`. What an update did is a
//! `runtime_notice` with its `text`. The switch is also the setting `claudeAutoUpdate`.

use helm_core::lifecycle::{QuitCoordinator, Workers};
use helm_core::profile::Profile;
use helm_hosttools::{SettingsExtension, StagedPart};
use helm_ipc::{ApiError, AppEvent, EventSink, OpClass, OpCtx, OpRegistry, Services};
use helm_workers::claude_gate::{gate, Gate};
use rusqlite::Transaction;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

pub const AUTO_UPDATE: &str = "claudeAutoUpdate";

const DAY_MS: i64 = 24 * 60 * 60 * 1000;
/// How long no chat may have worked before Helm updates Claude Code by itself.
const QUIET_MS: i64 = 10 * 60 * 1000;
/// How often the working chats are looked at, and how often while an update waits for them.
const LOOK_EVERY: Duration = Duration::from_secs(20);
const LOOK_WAITING: Duration = Duration::from_secs(3);
/// How long reading the new model list may wait for its turn to start Claude Code.
const MODELS_WAIT: Duration = Duration::from_secs(30);

/// What running Claude Code's update takes, so a test can stand in for all of it.
pub trait Runner: Send + Sync {
    /// Whether Helm may update by itself, without being asked.
    fn by_itself(&self) -> bool;
    /// The program to update, or why Helm does not update this one.
    fn place(&self) -> Result<PathBuf, String>;
    /// Its version, when it answers.
    fn version(&self, program: &Path) -> Option<String>;
    /// `claude update`, ended at its time limit.
    fn update(&self, program: &Path) -> Result<(), String>;
    /// Put an earlier version in its place; the version that answers now, if one does.
    fn put_back(&self, program: &Path, before: Option<&str>) -> Option<String>;
    /// The models it lists, as a worker's `get_state` reports them.
    fn models(&self, program: &Path) -> Option<Value>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Outcome {
    Updated,
    Current,
    Failed,
}

/// `<profile>/claude-update.json`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Saved {
    enabled: bool,
    /// The last time an update ran, and the last time one ended well (Unix ms).
    checked_at: Option<i64>,
    ok_at: Option<i64>,
    outcome: Option<Outcome>,
    from: Option<String>,
    to: Option<String>,
    /// Why the last one failed.
    message: Option<String>,
}

impl Default for Saved {
    fn default() -> Self {
        Self {
            enabled: true,
            checked_at: None,
            ok_at: None,
            outcome: None,
            from: None,
            to: None,
            message: None,
        }
    }
}

struct State {
    saved: Saved,
    /// The user asked for an update that has not started yet.
    asked: bool,
    running: bool,
    /// How many chats were working at the last look.
    working: usize,
    last_worked: i64,
    /// Look again at once.
    look: bool,
}

/// How many chats are working, or `None` when nothing may start (Helm is quitting).
pub type WorkingFn = dyn Fn() -> Option<usize> + Send + Sync;

pub struct ClaudeUpdates {
    profile_dir: PathBuf,
    gate: Arc<Gate>,
    runner: Arc<dyn Runner>,
    working: Box<WorkingFn>,
    events: Arc<dyn EventSink>,
    state: Mutex<State>,
    wake: Condvar,
}

fn path_in(profile_dir: &Path) -> PathBuf {
    profile_dir.join("claude-update.json")
}

impl ClaudeUpdates {
    pub fn new(
        profile_dir: PathBuf,
        gate: Arc<Gate>,
        runner: Arc<dyn Runner>,
        working: Box<WorkingFn>,
        events: Arc<dyn EventSink>,
        now: i64,
    ) -> Self {
        let saved = helm_core::privfs::read_capped(&path_in(&profile_dir), 16 * 1024)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        Self {
            profile_dir,
            gate,
            runner,
            working,
            events,
            state: Mutex::new(State {
                saved,
                asked: false,
                running: false,
                working: 0,
                // Helm just started: chats may be about to carry on, so the quiet time starts now.
                last_worked: now,
                look: false,
            }),
            wake: Condvar::new(),
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn changed(&self) {
        self.events.emit(AppEvent::new("claude_update"));
    }

    fn notice(&self, text: String) {
        self.events
            .emit(AppEvent::new("runtime_notice").with("text", text));
    }

    fn save(&self, saved: &Saved) -> std::io::Result<()> {
        let bytes = serde_json::to_vec_pretty(saved).map_err(std::io::Error::other)?;
        helm_core::privfs::write_atomic(&path_in(&self.profile_dir), &bytes)
    }

    pub fn enabled(&self) -> bool {
        self.state().saved.enabled
    }

    pub fn set_enabled(&self, on: bool) -> std::io::Result<()> {
        {
            let mut st = self.state();
            let mut next = st.saved.clone();
            next.enabled = on;
            self.save(&next)?;
            st.saved = next;
        }
        self.changed();
        Ok(())
    }

    pub fn status(&self) -> Value {
        let why = self.runner.place().err();
        let st = self.state();
        let doing = if st.running {
            "updating"
        } else if st.asked {
            "waiting"
        } else {
            "idle"
        };
        json!({
            "enabled": st.saved.enabled,
            "unavailable": why,
            "doing": doing,
            "waitingFor": st.working,
            "checkedAt": st.saved.checked_at,
            "okAt": st.saved.ok_at,
            "outcome": st.saved.outcome,
            "from": st.saved.from,
            "to": st.saved.to,
            "message": st.saved.message,
        })
    }

    /// Ask for an update as soon as no chat works, or call a waiting one off.
    pub fn ask(&self, wanted: bool) -> Result<(), String> {
        if wanted {
            self.runner.place()?;
        }
        let working = (self.working)().unwrap_or(0);
        {
            let mut st = self.state();
            if st.running {
                return Ok(());
            }
            st.asked = wanted;
            st.working = working;
            st.look = wanted;
        }
        self.wake.notify_all();
        self.changed();
        Ok(())
    }

    /// One look: update now if one is asked for or due and nothing stands in the way. The outcome
    /// when an update ran.
    pub fn look(&self, now: i64) -> Option<Outcome> {
        let working = (self.working)()?;
        let asked = self.due(working, now)?;
        let program = match self.runner.place() {
            Ok(p) => p,
            Err(_) => {
                if asked {
                    self.state().asked = false;
                    self.changed();
                }
                return None;
            }
        };
        // Something is starting Claude Code right now: look again later.
        let hold = self.gate.try_update()?;
        // A chat may have started work between the first look and the gate. From here on none can
        // get as far as starting Claude Code.
        if (self.working)()? > 0 {
            return None;
        }
        {
            let mut st = self.state();
            // Called off in the meantime.
            if asked && !st.asked {
                return None;
            }
            st.asked = false;
            st.running = true;
        }
        let running = Running(self);
        self.changed();
        let done = self.run(&program, now);
        drop(hold);
        let outcome = done.outcome;
        let text = match (outcome, &done.to) {
            (Some(Outcome::Updated), Some(to)) => Some(format!(
                "Claude Code was updated to {to}. Open chats use it from their next start."
            )),
            (Some(Outcome::Failed), None) => {
                Some("Claude Code does not start after its update. Install it again.".to_owned())
            }
            _ => None,
        };
        {
            let mut st = self.state();
            st.saved = Saved {
                enabled: st.saved.enabled,
                ok_at: done.ok_at.or(st.saved.ok_at),
                ..done
            };
            if let Err(e) = self.save(&st.saved) {
                log::warn!("claude update: the result was not saved: {e}");
            }
        }
        drop(running);
        self.changed();
        if outcome == Some(Outcome::Updated) {
            self.refresh_models(&program);
        }
        if let Some(text) = text {
            self.notice(text);
        }
        outcome
    }

    /// Note how many chats are working, and say whether an update should run now: `Some(true)`
    /// when the user asked for it, `Some(false)` when it is time for Helm's own.
    fn due(&self, working: usize, now: i64) -> Option<bool> {
        let mut st = self.state();
        if working > 0 {
            st.last_worked = now;
        }
        let count_changed = st.asked && st.working != working;
        st.working = working;
        let day_over = match st.saved.checked_at {
            Some(at) => now < at || now - at >= DAY_MS,
            None => true,
        };
        let own = self.runner.by_itself()
            && st.saved.enabled
            && day_over
            && now - st.last_worked >= QUIET_MS;
        let asked = st.asked;
        drop(st);
        if count_changed {
            self.changed();
        }
        (working == 0 && (asked || own)).then_some(asked)
    }

    /// The update itself, with the gate held by the caller. `to` is the version in place
    /// afterwards, `None` when no version answers.
    fn run(&self, program: &Path, now: i64) -> Saved {
        let before = self.runner.version(program);
        let ran = self.runner.update(program);
        let after = self.runner.version(program);
        let (outcome, to, message) = match (after, ran) {
            // Another version that answers is an update, however the command ended. Without an
            // answer from before there is nothing to compare, so none is claimed.
            (Some(v), _) if before.as_ref().is_some_and(|b| *b != v) => {
                (Outcome::Updated, Some(v), None)
            }
            (Some(v), Ok(())) => (Outcome::Current, Some(v), None),
            (Some(v), Err(why)) => (Outcome::Failed, Some(v), Some(why)),
            (None, _) => match self.runner.put_back(program, before.as_deref()) {
                Some(v) => {
                    let why = format!("the new version did not start, so {v} was put back");
                    (Outcome::Failed, Some(v), Some(why))
                }
                None => {
                    let why = "Claude Code does not start and no earlier version could be put back";
                    (Outcome::Failed, None, Some(why.to_owned()))
                }
            },
        };
        match &message {
            Some(why) => log::warn!("claude update failed: {why}"),
            None => log::info!("claude update: {before:?} -> {to:?}"),
        }
        Saved {
            enabled: true,
            checked_at: Some(now),
            ok_at: (outcome != Outcome::Failed).then_some(now),
            outcome: Some(outcome),
            from: before,
            to,
            message,
        }
    }

    /// Read the model list from the new version: the open chats still run the old one, whose list
    /// says nothing of what is new.
    fn refresh_models(&self, program: &Path) {
        let deadline = Some(Instant::now() + MODELS_WAIT);
        let Some(_pass) = self.gate.launch(deadline, None) else {
            return;
        };
        let Some(data) = self.runner.models(program) else {
            log::warn!("claude update: the new version did not list its models");
            return;
        };
        let Some(models) = helm_chats::catalogue::from_get_state(&data) else {
            return;
        };
        helm_chats::catalogue::note_versions(&self.profile_dir, &data);
        match helm_chats::catalogue::store(&self.profile_dir, models) {
            Ok(_) => {
                let harness = helm_chats::types::Harness::Claude;
                let e = helm_chats::types::ChatEvent::Catalogue { harness };
                self.events.emit(e.to_app_event());
            }
            Err(e) => log::warn!("claude update: the model list was not saved: {e}"),
        }
    }

    fn keep_looking(&self) {
        loop {
            let _ = catch_unwind(AssertUnwindSafe(|| self.look(helm_core::now_ms())));
            let mut st = self.state();
            if !st.look {
                let every = if st.asked { LOOK_WAITING } else { LOOK_EVERY };
                let woken = self.wake.wait_timeout(st, every);
                st = woken.unwrap_or_else(|e| e.into_inner()).0;
            }
            st.look = false;
        }
    }
}

/// Clears "updating" on every way out, a panic included.
struct Running<'a>(&'a ClaudeUpdates);

impl Drop for Running<'_> {
    fn drop(&mut self) {
        self.0.state().running = false;
    }
}

pub fn register_ops(reg: &mut OpRegistry) {
    reg.blocking("claude_update_status", OpClass::Blocking, op_status)
        .blocking("claude_update_set", OpClass::Blocking, op_set)
        .blocking("claude_update_now", OpClass::Blocking, op_now);
}

/// Adds the service and starts its looks. After the app's own services (the profile, the workers
/// and the quit sequence) are in place.
pub fn register_services(services: &mut Services, events: &Arc<dyn EventSink>) {
    let (Some(profile), Some(workers)) = (services.get::<Profile>(), services.get::<Workers>())
    else {
        log::error!("helm-updates: no profile or workers; Claude Code is not kept up to date");
        return;
    };
    let quit = services.get::<QuitCoordinator>();
    let working = move || {
        let quitting = quit.as_ref().is_some_and(|q| q.is_quitting());
        (!quitting).then(|| workers.0.running_work().len())
    };
    let runner = crate::claude_run::RealRunner {
        profile_dir: profile.dir.clone(),
    };
    let svc = Arc::new(ClaudeUpdates::new(
        profile.dir.clone(),
        gate().clone(),
        Arc::new(runner),
        Box::new(working),
        events.clone(),
        helm_core::now_ms(),
    ));
    services.insert(svc.clone());
    std::thread::Builder::new()
        .name("claude-update".into())
        .spawn(move || svc.keep_looking())
        .map_or_else(|e| log::warn!("claude update thread: {e}"), |_| ());
}

fn op_status(ctx: &OpCtx, _args: Value) -> Result<Value, ApiError> {
    Ok(ctx.services.need::<ClaudeUpdates>()?.status())
}

fn op_set(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    let svc = ctx.services.need::<ClaudeUpdates>()?;
    let on = args
        .get("enabled")
        .and_then(Value::as_bool)
        .ok_or_else(|| ApiError::bad_args("enabled must be true or false"))?;
    svc.set_enabled(on)
        .map_err(|e| ApiError::internal(e.to_string()))?;
    Ok(svc.status())
}

fn op_now(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    let svc = ctx.services.need::<ClaudeUpdates>()?;
    let cancel = args.get("cancel").and_then(Value::as_bool).unwrap_or(false);
    svc.ask(!cancel).map_err(ApiError::conflict)?;
    Ok(svc.status())
}

/// The switch as a setting chats read and change, with the usual notice and Undo.
pub fn settings_extension(svc: Arc<ClaudeUpdates>) -> Arc<dyn SettingsExtension> {
    Arc::new(AutoUpdateKey(svc))
}

struct AutoUpdateKey(Arc<ClaudeUpdates>);

impl AutoUpdateKey {
    /// The switch now, and as `value` (null: the default, on) would set it.
    fn checked(&self, value: &Value) -> Result<(bool, bool), String> {
        let after = match value {
            Value::Null => true,
            v => v
                .as_bool()
                .ok_or_else(|| format!("{AUTO_UPDATE} is true or false."))?,
        };
        Ok((self.0.enabled(), after))
    }
}

impl SettingsExtension for AutoUpdateKey {
    fn keys(&self) -> Vec<&'static str> {
        vec![AUTO_UPDATE]
    }

    fn describe(&self, key: &str) -> Option<Value> {
        (key == AUTO_UPDATE).then(|| {
            json!({
                "type": "boolean",
                "default": true,
                "about": "Settings > Runtime: Helm updates Claude Code by itself, at most once a day, when no chat has worked for 10 minutes.",
            })
        })
    }

    fn staged_parts(&self, _key: &str) -> &'static [StagedPart] {
        &[]
    }

    fn read(&self, _tx: &Transaction<'_>, _key: &str) -> Value {
        json!(self.0.enabled())
    }

    fn apply(
        &self,
        _tx: &Transaction<'_>,
        _key: &str,
        value: &Value,
    ) -> Result<(Value, Value), String> {
        let (before, after) = self.checked(value)?;
        self.0
            .set_enabled(after)
            .map_err(|e| format!("{AUTO_UPDATE} was not saved: {e}"))?;
        Ok((json!(before), json!(after)))
    }

    fn check_approved(
        &self,
        _tx: &Transaction<'_>,
        _key: &str,
        value: &Value,
    ) -> Result<(Value, Value), String> {
        let (before, after) = self.checked(value)?;
        Ok((json!(before), json!(after)))
    }

    fn restore(&self, tx: &Transaction<'_>, key: &str, value: &Value) -> Result<(), String> {
        self.apply(tx, key, value).map(|_| ())
    }

    fn changed_event(&self, _key: &str) -> AppEvent {
        AppEvent::new("claude_update")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use helm_ipc::RecordingSink;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// Claude Code as a test sets it up: its version now, what an update makes of it, and what is
    /// done while the update runs.
    struct Fake {
        version: Mutex<Option<&'static str>>,
        becomes: Option<&'static str>,
        ran: Result<(), String>,
        kept: Option<&'static str>,
        place: Result<PathBuf, String>,
        updates: AtomicUsize,
        during: Box<dyn Fn() + Send + Sync>,
        by_itself: bool,
    }

    impl Runner for Fake {
        fn by_itself(&self) -> bool {
            self.by_itself
        }
        fn place(&self) -> Result<PathBuf, String> {
            self.place.clone()
        }
        fn version(&self, _: &Path) -> Option<String> {
            self.version.lock().unwrap().map(str::to_owned)
        }
        fn update(&self, _: &Path) -> Result<(), String> {
            self.updates.fetch_add(1, Ordering::SeqCst);
            (self.during)();
            *self.version.lock().unwrap() = self.becomes;
            self.ran.clone()
        }
        fn put_back(&self, _: &Path, before: Option<&str>) -> Option<String> {
            assert_eq!(before, Some("1.0"));
            *self.version.lock().unwrap() = self.kept;
            self.kept.map(str::to_owned)
        }
        fn models(&self, _: &Path) -> Option<Value> {
            Some(json!({"models": [
                {"id": "opus", "name": "Opus", "description": "Opus 9 · For complex work"},
            ]}))
        }
    }

    fn fake() -> Fake {
        Fake {
            version: Mutex::new(Some("1.0")),
            becomes: Some("1.1"),
            ran: Ok(()),
            kept: None,
            place: Ok(PathBuf::from("claude")),
            updates: AtomicUsize::new(0),
            during: Box::new(|| ()),
            by_itself: true,
        }
    }

    struct Setup {
        dir: tempfile::TempDir,
        svc: Arc<ClaudeUpdates>,
        fake: Arc<Fake>,
        gate: Arc<Gate>,
        sink: Arc<RecordingSink>,
    }

    fn setup(fake: Fake, working: Box<WorkingFn>) -> Setup {
        let dir = tempfile::tempdir().unwrap();
        let (fake, gate) = (Arc::new(fake), Arc::<Gate>::default());
        let sink = Arc::new(RecordingSink::default());
        let svc = Arc::new(ClaudeUpdates::new(
            dir.path().to_path_buf(),
            gate.clone(),
            fake.clone(),
            working,
            sink.clone(),
            0,
        ));
        Setup {
            dir,
            svc,
            fake,
            gate,
            sink,
        }
    }

    impl Setup {
        fn notices(&self) -> Vec<String> {
            let events = self.sink.events.lock().unwrap();
            events
                .iter()
                .filter(|e| e.kind == "runtime_notice")
                .map(|e| e.fields["text"].as_str().unwrap().to_owned())
                .collect()
        }
    }

    #[test]
    fn it_runs_once_a_day_when_nothing_has_worked_for_a_while() {
        let working = Arc::new(AtomicUsize::new(0));
        let w = working.clone();
        let s = setup(fake(), Box::new(move || Some(w.load(Ordering::SeqCst))));
        // (Unix ms, chats working, the switch, whether an update runs)
        let table = [
            (QUIET_MS - 1, 0, true, false), // Helm started less than ten minutes ago
            (QUIET_MS, 1, true, false),
            (2 * QUIET_MS - 1, 0, true, false), // a chat worked less than ten minutes ago
            (2 * QUIET_MS, 0, false, false),
            (2 * QUIET_MS, 0, true, true),
            (2 * QUIET_MS + DAY_MS - 1, 0, true, false),
            (2 * QUIET_MS + DAY_MS, 0, true, true),
        ];
        for (now, busy, on, runs) in table {
            working.store(busy, Ordering::SeqCst);
            s.svc.set_enabled(on).unwrap();
            assert_eq!(s.svc.look(now).is_some(), runs, "at {now}, {busy} working");
        }
        assert_eq!(s.fake.updates.load(Ordering::SeqCst), 2);
        // The result and the switch survive a restart.
        s.svc.set_enabled(false).unwrap();
        let again = ClaudeUpdates::new(
            s.dir.path().to_path_buf(),
            s.gate.clone(),
            s.fake.clone(),
            Box::new(|| Some(0)),
            s.sink.clone(),
            0,
        );
        let st = again.status();
        assert_eq!(st["enabled"], false);
        assert_eq!(st["checkedAt"], 2 * QUIET_MS + DAY_MS);
        assert_eq!(st["outcome"], "current", "the second run changed nothing");
        // A Helm that may not update by itself still does when asked.
        let mut f = fake();
        f.by_itself = false;
        let manual = setup(f, Box::new(|| Some(0)));
        assert_eq!(manual.svc.look(10 * DAY_MS), None);
        manual.svc.ask(true).unwrap();
        assert_eq!(manual.svc.look(10 * DAY_MS), Some(Outcome::Updated));
        // Nothing runs while Helm quits, asked for or not.
        let quitting = setup(fake(), Box::new(|| None));
        quitting.svc.ask(true).unwrap();
        assert_eq!(quitting.svc.look(10 * DAY_MS), None);
    }

    #[test]
    fn update_now_waits_for_working_chats_and_can_be_called_off() {
        let working = Arc::new(AtomicUsize::new(2));
        let w = working.clone();
        let s = setup(fake(), Box::new(move || Some(w.load(Ordering::SeqCst))));
        s.svc.ask(true).unwrap();
        let doing = || {
            let st = s.svc.status();
            (st["doing"].clone(), st["waitingFor"].clone())
        };
        assert_eq!(doing(), (json!("waiting"), json!(2)));
        assert_eq!(s.svc.look(1), None);
        s.svc.ask(false).unwrap();
        working.store(0, Ordering::SeqCst);
        assert_eq!(doing().0, "idle");
        assert_eq!(s.svc.look(2), None, "called off");
        // Asked again: one chat is left, then none, and it runs at once, no quiet time needed.
        s.svc.ask(true).unwrap();
        working.store(1, Ordering::SeqCst);
        assert_eq!(s.svc.look(3), None);
        assert_eq!(doing(), (json!("waiting"), json!(1)));
        working.store(0, Ordering::SeqCst);
        // A helper that is running Claude Code holds it up like a chat does.
        let helper = s.gate.launch(None, None).unwrap();
        assert_eq!(s.svc.look(4), None);
        assert_eq!(doing(), (json!("waiting"), json!(0)));
        drop(helper);
        assert_eq!(s.svc.look(5), Some(Outcome::Updated));
        assert_eq!(doing().0, "idle");
        assert_eq!(
            s.notices(),
            ["Claude Code was updated to 1.1. Open chats use it from their next start."]
        );
        // The new version's model list is in place.
        let cat = helm_chats::catalogue::load(s.dir.path());
        assert!(cat.models.iter().any(|m| m.name == "Opus 9"));
        assert!(s.sink.kinds().contains(&"catalogue".to_owned()));
    }

    #[test]
    fn a_chat_that_starts_work_between_the_two_looks_stops_the_update() {
        let looks = AtomicUsize::new(0);
        // Asked while idle, idle at the first look, working at the second.
        let working = move || Some(usize::from(looks.fetch_add(1, Ordering::SeqCst) == 2));
        let s = setup(fake(), Box::new(working));
        s.svc.ask(true).unwrap();
        assert_eq!(s.svc.look(1), None);
        assert_eq!(s.fake.updates.load(Ordering::SeqCst), 0);
        assert!(!s.gate.updating(), "the gate is open again");
        assert_eq!(s.svc.look(2), Some(Outcome::Updated), "the next look runs");
    }

    #[test]
    fn a_launch_during_an_update_waits_and_then_starts() {
        let (started, starts) = std::sync::mpsc::channel::<()>();
        let (go_tx, go) = std::sync::mpsc::channel::<()>();
        let (go, started) = (Mutex::new(go), Mutex::new(started));
        let mut f = fake();
        f.during = Box::new(move || {
            started.lock().unwrap().send(()).unwrap();
            go.lock().unwrap().recv().unwrap();
        });
        let s = setup(f, Box::new(|| Some(0)));
        s.svc.ask(true).unwrap();
        let svc = s.svc.clone();
        let update = std::thread::spawn(move || svc.look(1));
        starts.recv().unwrap();
        assert_eq!(s.svc.status()["doing"], "updating");
        let (gate, fake) = (s.gate.clone(), s.fake.clone());
        let launch = std::thread::spawn(move || {
            let _pass = gate.launch(None, None).unwrap();
            fake.version(Path::new("claude"))
        });
        std::thread::sleep(Duration::from_millis(50));
        assert!(!launch.is_finished(), "the launch waits");
        go_tx.send(()).unwrap();
        assert_eq!(launch.join().unwrap().as_deref(), Some("1.1"));
        assert_eq!(update.join().unwrap(), Some(Outcome::Updated));
    }

    #[test]
    fn what_an_update_can_come_to() {
        let limit = "it was still running after 120 seconds, so Helm ended it";
        let put_back = "the new version did not start, so 1.0 was put back";
        let gone = "Claude Code does not start and no earlier version could be put back";
        use Outcome::{Current, Failed, Updated};
        // (the version after it, how the command ended, the version kept, then: the outcome, the
        // version in place, the message, how many notices)
        let table = [
            (Some("1.0"), Ok(()), None, Current, Some("1.0"), None, 0),
            // The time limit, before the program was replaced and after it.
            (
                Some("1.0"),
                Err(limit),
                None,
                Failed,
                Some("1.0"),
                Some(limit),
                0,
            ),
            (Some("1.1"), Err(limit), None, Updated, Some("1.1"), None, 1),
            // A program that does not start: the one before goes back, or nothing can.
            (
                None,
                Ok(()),
                Some("1.0"),
                Failed,
                Some("1.0"),
                Some(put_back),
                0,
            ),
            (None, Ok(()), None, Failed, None, Some(gone), 1),
        ];
        for (becomes, ran, kept, outcome, to, message, notices) in table {
            let mut f = fake();
            (f.becomes, f.ran, f.kept) = (becomes, ran.map_err(str::to_owned), kept);
            let s = setup(f, Box::new(|| Some(0)));
            s.svc.ask(true).unwrap();
            assert_eq!(s.svc.look(7), Some(outcome));
            let st = s.svc.status();
            assert_eq!(st["to"], json!(to), "{st}");
            assert_eq!(st["message"], json!(message), "{st}");
            assert_eq!(st["checkedAt"], 7);
            let ok = outcome != Failed;
            assert_eq!(st["okAt"], if ok { json!(7) } else { Value::Null });
            assert_eq!(s.notices().len(), notices, "{st}");
            assert!(!s.gate.updating());
        }
        // No answer about the version before: no update is claimed.
        let f = fake();
        *f.version.lock().unwrap() = None;
        let s = setup(f, Box::new(|| Some(0)));
        s.svc.ask(true).unwrap();
        assert_eq!(s.svc.look(7), Some(Current));
        assert_eq!(s.svc.status()["to"], "1.1");
        assert!(s.notices().is_empty());
        // An install Helm does not update says why, and is never touched.
        let mut f = fake();
        f.place = Err("It is somewhere else.".into());
        let s = setup(f, Box::new(|| Some(0)));
        assert_eq!(s.svc.ask(true), Err("It is somewhere else.".to_owned()));
        assert_eq!(s.svc.status()["unavailable"], "It is somewhere else.");
        assert_eq!(s.svc.look(10 * DAY_MS), None);
        assert_eq!(s.fake.updates.load(Ordering::SeqCst), 0);
        // A panic in the middle opens the gate again and leaves nothing "updating".
        let mut f = fake();
        f.during = Box::new(|| panic!("fell over"));
        let s = setup(f, Box::new(|| Some(0)));
        s.svc.ask(true).unwrap();
        assert!(catch_unwind(AssertUnwindSafe(|| s.svc.look(1))).is_err());
        assert!(!s.gate.updating());
        assert_eq!(s.svc.status()["doing"], "idle");
    }

    #[test]
    fn the_switch_is_a_setting_with_a_default_and_undo() {
        use helm_core::db::{Database, MigrationRegistry};
        let s = setup(fake(), Box::new(|| Some(0)));
        let db = Database::open(&s.dir.path().join("t.db"), &MigrationRegistry::new()).unwrap();
        let ext = AutoUpdateKey(s.svc.clone());
        db.write(|tx| {
            assert_eq!(ext.read(tx, AUTO_UPDATE), true);
            let off = json!(false);
            let want = Ok((json!(true), json!(false)));
            assert_eq!(ext.check_approved(tx, AUTO_UPDATE, &off), want);
            assert!(s.svc.enabled(), "checking changes nothing");
            assert_eq!(ext.apply(tx, AUTO_UPDATE, &off), want);
            assert!(!s.svc.enabled());
            assert!(ext.apply(tx, AUTO_UPDATE, &json!("no")).is_err());
            ext.restore(tx, AUTO_UPDATE, &json!(true)).unwrap();
            assert!(s.svc.enabled());
            Ok::<_, rusqlite::Error>(())
        })
        .unwrap();
        assert_eq!(ext.describe(AUTO_UPDATE).unwrap()["default"], true);
    }
}
