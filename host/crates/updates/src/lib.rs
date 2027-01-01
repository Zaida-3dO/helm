//! Updating Helm from a folder on this computer, and Claude Code through its own update command
//! ([`claude_code`]). The rest of this page is about Helm itself.
//!
//! It installs a newer setup by itself at a quiet moment ([`auto`]) unless that is switched off.
//!
//! There is no update feed and nothing is downloaded. The user points Helm at the folder where the
//! installer build writes `Helm_<version>_x64-setup.exe` (Settings, General). After launch and then
//! every 10 minutes Helm looks there for a setup file with a higher version than its own. When one
//! is found the top bar offers "Restart to update"; confirming quits Helm the way a quit does
//! (drafts saved, workers drained) and starts that setup, hands-free and detached.
//!
//! Only a setup signed with a key this Helm knows is offered, and what starts is a private copy
//! of it that was checked whole ([`scan::stage`]): others may be able to write to the folder.
//!
//! | op | class | does |
//! |---|---|---|
//! | `update_status` | blocking | the folder, the newer setup found (if any), the last check |
//! | `update_check` | blocking | look in the folder now, then the same as `update_status` |
//! | `update_source_set` | maintenance | `{path}`: choose the folder (`null` clears it), then check |
//! | `update_prepare` | blocking | re-check the setup file; the running chats the restart would stop |
//! | `update_install` | async | `{callerChatId?}`: quit with drafts saved, leave the resume record, start the setup file, note the pending update, start the watchdog and exit |
//!
//! Three layers bring Helm back after an update. The setup opens Helm itself when it succeeds.
//! The watchdog (`helm_launcher::relaunch`), started just before Helm exits, waits for the setup
//! process to end and then starts Helm if it is not running, looking twice; it is what keeps the
//! promise on every PC, a failed update included. And an update always leaves a marker
//! (`diagnostics/update-pending.json`, see `helm_core::trail`) naming the setup's process id,
//! which the always-on launcher watches where it is switched on. A second Helm started by two
//! layers at once only shows the first one's window.
//!
//! Before the setup starts, Helm also leaves `diagnostics/update-resume.json`: the version it
//! leaves, the version it installs and the chat that asked (`callerChatId`, when an agent ran the
//! update), so the next run can tell the chats which version they now run. It is removed again if
//! the setup does not start. An agent does the same thing with the `app_update` host tool.
//!
//! The renderer never names the file to run: the host re-checks its own folder setting and picks
//! the file itself, so a compromised page cannot make Helm run an arbitrary program.

pub mod auto;
pub mod claude_code;
mod claude_run;
pub mod scan;

use helm_core::db::Database;
use helm_core::lifecycle::{AppControl, QuitCoordinator, QuitOutcome, Shell, Workers};
use helm_core::prefs::{self, PrefKey};
use helm_core::profile::Profile;
use helm_ipc::{ApiError, AppEvent, EventSink, OpClass, OpCtx, OpRegistry, Services};
use helm_setupsig::PublicKey;
use scan::{Candidate, NotStaged, Staged, Version};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// The folder to look in. Only the user chooses it, because it decides what program Helm runs.
pub const UPDATE_SOURCE: PrefKey = PrefKey::classified("updateSource");

/// The folder under the profile that checked copies of setups are started from.
const STAGED: &str = "update-setup";

/// The error code of an install that could not copy the setup from the folder: a share that went
/// away, a full disk. Nothing is wrong with the setup, so it is worth trying again.
pub(crate) const NOT_COPIED: &str = "not_copied";

const FIRST_CHECK_AFTER: Duration = Duration::from_secs(15);
const CHECK_EVERY: Duration = Duration::from_secs(10 * 60);
/// The restart dialog lists this many running chats and counts the rest.
const BUSY_SHOWN: usize = 4;
/// The flags that make the per-user setup run without questions, replace the running app and
/// open it again. Never the silent flag: the user watches it happen. The setup's own relaunch is
/// only the fast way back, and only when it succeeds: the watchdog Helm starts beside it starts
/// the installed Helm once the setup's process has ended, even if the setup failed, so an update
/// never leaves Helm down.
#[cfg_attr(not(windows), allow(dead_code))]
const SETUP_ARGS: [&str; 3] = ["/P", "/UPDATE", "/R"];

/// Starts a setup file and answers with its process id. The app uses the real launcher; tests
/// swap it so no program ever runs.
pub type LaunchFn = dyn Fn(&Path) -> std::io::Result<u32> + Send + Sync;

#[derive(Clone)]
pub struct SetupLauncher(pub Arc<LaunchFn>);

impl SetupLauncher {
    pub fn real() -> Self {
        SetupLauncher(Arc::new(launch_detached))
    }
}

#[cfg(windows)]
fn launch_detached(path: &Path) -> std::io::Result<u32> {
    use std::os::windows::process::CommandExt;
    const DETACHED_PROCESS: u32 = 0x0000_0008;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    std::process::Command::new(path)
        .args(SETUP_ARGS)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP)
        .spawn()
        .map(|child| child.id())
}

#[cfg(not(windows))]
fn launch_detached(_path: &Path) -> std::io::Result<u32> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "updating from a setup file works on Windows only",
    ))
}

/// Starts the watchdog for a setup process and answers the watchdog's process id. The app uses
/// the launcher program's one-shot mode; tests swap it so nothing is started.
pub type WatchFn = dyn Fn(&Profile, u32) -> std::io::Result<u32> + Send + Sync;

#[derive(Clone)]
pub struct RelaunchWatch(pub Arc<WatchFn>);

impl RelaunchWatch {
    pub fn real() -> Self {
        RelaunchWatch(Arc::new(helm_launcher::relaunch::spawn_watch))
    }
}

/// The longest chat id kept from `callerChatId`.
const CALLER_ID_MAX: usize = 64;

/// The chat that asked for the update, when the caller named a plausible chat id; anything else
/// is ignored, since the id only picks which chat gets a note after the restart.
fn caller_chat_id(args: &Value) -> Option<String> {
    args.get("callerChatId")
        .and_then(Value::as_str)
        .filter(|s| {
            !s.is_empty()
                && s.len() <= CALLER_ID_MAX
                && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
        .map(str::to_owned)
}

#[derive(Default)]
struct State {
    found: Option<Candidate>,
    checked_at: Option<u64>,
    error: Option<String>,
}

pub struct UpdateService {
    db: Arc<Database>,
    events: Arc<dyn EventSink>,
    current: Version,
    keys: Vec<PublicKey>,
    state: Mutex<State>,
}

impl UpdateService {
    pub fn new(db: Arc<Database>, events: Arc<dyn EventSink>, current: Version) -> Self {
        Self {
            db,
            events,
            current,
            keys: helm_setupsig::built_in(),
            state: Mutex::new(State::default()),
        }
    }

    /// Accept setups signed with these keys instead of the built-in ones.
    #[cfg(test)]
    fn with_keys(mut self, keys: Vec<PublicKey>) -> Self {
        self.keys = keys;
        self
    }

    fn source(&self) -> Option<PathBuf> {
        self.db
            .snapshot(|tx| Ok::<_, rusqlite::Error>(prefs::read(tx, UPDATE_SOURCE.name())))
            .ok()
            .flatten()
            .and_then(|v| v.as_str().map(PathBuf::from))
            .filter(|p| !p.as_os_str().is_empty())
    }

    /// Look in the folder now. Emits `update` when what the user sees changed.
    pub fn check(&self) -> Value {
        let (found, error) = match self.source() {
            None => (None, None),
            Some(dir) => match scan::scan(&dir, &self.current, &self.keys) {
                Ok(found) => (found.setup, found.refused),
                Err(e) => (None, Some(e)),
            },
        };
        let changed = {
            let mut st = self.state.lock().unwrap();
            let changed = st.found != found || st.error != error;
            st.found = found;
            st.error = error;
            st.checked_at = Some(now_ms());
            changed
        };
        if changed {
            self.events.emit(AppEvent::new("update"));
        }
        self.status()
    }

    pub fn status(&self) -> Value {
        let st = self.state.lock().unwrap();
        json!({
            "current": env!("CARGO_PKG_VERSION"),
            "source": self.source().map(|p| p.display().to_string()),
            "available": st.found.as_ref().map(|c| json!({"version": c.version, "fileName": c.file_name})),
            "checkedAt": st.checked_at,
            "error": st.error,
        })
    }

    /// The newer setup in the saved folder now, and where it is. The path is built here, never
    /// taken from the caller.
    fn candidate(&self) -> Result<(Candidate, PathBuf), ApiError> {
        let dir = self
            .source()
            .ok_or_else(|| ApiError::conflict("No update folder is chosen."))?;
        let found = scan::scan(&dir, &self.current, &self.keys).map_err(ApiError::conflict)?;
        let setup = found.setup.ok_or_else(|| {
            ApiError::conflict(
                found
                    .refused
                    .unwrap_or_else(|| "There is no newer setup file in the folder.".into()),
            )
        })?;
        let path = dir.join(&setup.file_name);
        Ok((setup, path))
    }

    /// A checked copy of the newer setup, ready to start.
    fn stage(&self, profile: &Profile) -> Result<Staged, ApiError> {
        let (setup, path) = self.candidate()?;
        let dir = path.parent().unwrap_or(&path);
        let into = profile.path(STAGED);
        scan::sweep(&into);
        scan::stage(dir, &setup, &self.current, &self.keys, &into).map_err(|e| match e {
            NotStaged::Refused(why) => ApiError::conflict(why),
            NotStaged::NotCopied(why) => ApiError::new(NOT_COPIED, why),
        })
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub fn register_ops(reg: &mut OpRegistry) {
    reg.blocking("update_status", OpClass::Blocking, update_status)
        .blocking("update_check", OpClass::Blocking, update_check)
        .blocking("update_source_set", OpClass::Maintenance, update_source_set)
        .blocking("update_prepare", OpClass::Blocking, update_prepare)
        .async_op("update_install", update_install);
    claude_code::register_ops(reg);
}

/// Adds the services and starts the periodic look for a setup file: once shortly after launch, then every 10 minutes.
pub fn register_services(services: &mut Services, events: &Arc<dyn EventSink>) {
    claude_code::register_services(services, events);
    let Some(db) = services.get::<Database>() else {
        log::error!("helm-updates: database missing; update checks are off");
        return;
    };
    let Some(current) = Version::parse(env!("CARGO_PKG_VERSION")) else {
        log::error!("helm-updates: the app version is not a plain version; update checks are off");
        return;
    };
    let svc = Arc::new(UpdateService::new(db, events.clone(), current));
    services.insert(Arc::new(SetupLauncher::real()));
    services.insert(Arc::new(RelaunchWatch::real()));
    services.insert(svc.clone());
    let staged = services.get::<Profile>().map(|p| p.path(STAGED));
    std::thread::Builder::new()
        .name("update-check".into())
        .spawn(move || {
            std::thread::sleep(FIRST_CHECK_AFTER);
            if let Some(dir) = staged {
                scan::sweep(&dir);
            }
            loop {
                svc.check();
                std::thread::sleep(CHECK_EVERY);
            }
        })
        .map_or_else(|e| log::warn!("update check thread: {e}"), |_| ());
}

fn update_status(ctx: &OpCtx, _args: Value) -> Result<Value, ApiError> {
    Ok(ctx.services.need::<UpdateService>()?.status())
}

fn update_check(ctx: &OpCtx, _args: Value) -> Result<Value, ApiError> {
    Ok(ctx.services.need::<UpdateService>()?.check())
}

/// The update folder as it would be saved: `None` (no folder) for nothing or blank, else an
/// absolute path to an existing folder that is not a link (a share path is fine).
pub fn checked_source(path: Option<&str>) -> Result<Option<String>, ApiError> {
    match path.map(str::trim).filter(|s| !s.is_empty()) {
        None => Ok(None),
        Some(s) => {
            let dir = Path::new(s);
            std::fs::symlink_metadata(dir)
                .ok()
                .filter(|m| dir.is_absolute() && m.is_dir() && !helm_platform::fs::is_link_like(m))
                .ok_or_else(|| ApiError::bad_args("Choose an existing folder."))?;
            Ok(Some(s.to_owned()))
        }
    }
}

/// The saved update folder, if any.
pub fn current_source(tx: &rusqlite::Connection) -> Option<String> {
    prefs::read(tx, UPDATE_SOURCE.name())
        .and_then(|v| v.as_str().map(str::to_owned))
        .filter(|s| !s.is_empty())
}

/// Choose the update folder (or none), then look in it at once.
pub fn set_source(svc: &UpdateService, path: Option<&str>) -> Result<Value, ApiError> {
    let value = checked_source(path)?.map_or(Value::Null, Value::String);
    svc.db
        .write(|tx| prefs::set(tx, UPDATE_SOURCE, &value))
        .map_err(|e| ApiError::internal(e.to_string()))?;
    Ok(svc.check())
}

fn update_source_set(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    let svc = ctx.services.need::<UpdateService>()?;
    let path = match args.get("path") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(s.as_str()),
        Some(_) => return Err(ApiError::bad_args("path must be a string or null")),
    };
    set_source(&svc, path)
}

fn update_prepare(ctx: &OpCtx, _args: Value) -> Result<Value, ApiError> {
    let svc = ctx.services.need::<UpdateService>()?;
    let (found, _) = svc.candidate()?;
    let running = ctx
        .services
        .get::<Workers>()
        .map(|w| w.0.running_work())
        .unwrap_or_default();
    Ok(json!({
        "version": found.version,
        "busy": running.iter().take(BUSY_SHOWN).collect::<Vec<_>>(),
        "busyTotal": running.len(),
        "takesLonger": svc.db.is_wasteful().unwrap_or(false),
    }))
}

/// Give the database's empty pages back to the disk when there are many. This is the one moment
/// nobody waits for a write: the drafts are saved, the chats have stopped, and Helm is about to
/// close. The window goes first, as it would have. Whether that happened; it never keeps the
/// update from going on.
async fn give_space_back(db: Arc<Database>, shell: &Arc<dyn AppControl>) -> bool {
    if !db.is_wasteful().unwrap_or(false) {
        return false;
    }
    shell.hide_main();
    let path = db.path().to_owned();
    let size = || std::fs::metadata(&path).map_or(0, |m| m.len()) / 1_000_000;
    let (before, began) = (size(), std::time::Instant::now());
    match tokio::task::spawn_blocking(move || db.rewrite()).await {
        Ok(Ok(())) => log::info!(
            "database written again without its empty pages: {before} MB before, {} MB now, {} s",
            size(),
            began.elapsed().as_secs()
        ),
        Ok(Err(e)) => log::warn!("database not written again: {e}"),
        Err(e) => log::warn!("database not written again: {e}"),
    }
    true
}

async fn update_install(ctx: OpCtx, args: Value) -> Result<Value, ApiError> {
    let svc = ctx.services.need::<UpdateService>()?;
    let launcher = ctx.services.need::<SetupLauncher>()?;
    let quit = ctx.services.need::<QuitCoordinator>()?;
    let workers = ctx.services.need::<Workers>()?.0.clone();
    let shell = ctx.services.need::<Shell>()?.0.clone();
    let caller = caller_chat_id(&args);
    let profile = ctx.services.need::<Profile>()?;
    // Before anything is stopped: a file that is not good stops nothing.
    let staged = {
        let (svc, profile) = (svc.clone(), profile.clone());
        tokio::task::spawn_blocking(move || svc.stage(&profile))
            .await
            .map_err(|e| ApiError::internal(e.to_string()))??
    };
    match quit
        .run_for_update(
            ctx.events.clone(),
            workers.clone(),
            ctx.services.get::<Database>(),
        )
        .await
    {
        QuitOutcome::Quit { ui_saved, drained } => {
            log::info!("restarting to update (ui saved: {ui_saved}, workers drained: {drained})");
            let hidden = give_space_back(svc.db.clone(), &shell).await;
            let call_off = || {
                quit.abort();
                workers.resume();
                if hidden {
                    shell.show_main();
                }
            };
            let diag = profile.path("diagnostics");
            // The resume record goes first, so the next run finds it however it is started; it
            // is removed again if the setup does not start.
            helm_core::trail::note_update_resume(
                &diag,
                &helm_core::trail::UpdateResume {
                    from: env!("CARGO_PKG_VERSION").to_owned(),
                    to: staged.version.clone(),
                    caller_chat_id: caller,
                    at_ms: now_ms() as i64,
                },
            );
            let setup_pid = match (launcher.0)(&staged.path) {
                Ok(pid) => pid,
                Err(e) => {
                    helm_core::trail::clear_update_resume(&diag);
                    call_off();
                    return Err(ApiError::internal(e.to_string()));
                }
            };
            // The promise outlives us: leave the note the always-on launcher watches, and start
            // the watchdog, so the installed Helm starts again once the setup's process ends,
            // whatever the setup did. Neither may keep Helm from exiting.
            helm_core::trail::note_update_pending(&diag, setup_pid, now_ms() as i64);
            match ctx.services.get::<RelaunchWatch>() {
                Some(watch) => match (watch.0)(&profile, setup_pid) {
                    Ok(pid) => log::info!("update: relaunch watch started (pid {pid})"),
                    Err(e) => log::warn!(
                        "update: the relaunch watch was not started: {e}; the setup's own relaunch and the launcher remain"
                    ),
                },
                None => log::warn!(
                    "update: no relaunch watch; the setup's own relaunch and the launcher remain"
                ),
            }
            log::info!("restarting to update (setup pid {setup_pid})");
            shell.exit(0);
            Ok(json!({"outcome": "restarting"}))
        }
        QuitOutcome::SaveFailed => Ok(json!({"outcome": "save_failed"})),
        QuitOutcome::Busy => Ok(json!({"outcome": "busy"})),
        QuitOutcome::Cancelled => Ok(json!({"outcome": "cancelled"})),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use helm_core::db::MigrationRegistry;
    use helm_core::lifecycle::WorkerDrain;
    use helm_ipc::RecordingSink;
    use std::future::Future;
    use std::pin::Pin;
    use std::sync::atomic::{AtomicBool, AtomicI32, AtomicUsize, Ordering};

    /// The exit code plus 100, and what was asked of the window.
    #[derive(Default)]
    struct FakeShell(AtomicI32, Mutex<Vec<&'static str>>);
    impl AppControl for FakeShell {
        fn show_main(&self) {
            self.1.lock().unwrap().push("show");
        }
        fn hide_main(&self) {
            self.1.lock().unwrap().push("hide");
        }
        fn exit(&self, code: i32) {
            self.0.store(code + 100, Ordering::SeqCst);
        }
    }

    struct Busy(AtomicUsize, AtomicBool);
    impl WorkerDrain for Busy {
        fn running_work(&self) -> Vec<String> {
            (0..self.0.load(Ordering::SeqCst))
                .map(|i| format!("chat {i} (C:/p)"))
                .collect()
        }
        fn drain(&self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
            self.1.store(true, Ordering::SeqCst);
            Box::pin(async {})
        }
        fn resume(&self) {
            self.1.store(false, Ordering::SeqCst);
        }
    }

    #[tokio::test]
    async fn choose_a_folder_see_the_pill_data_and_restart_into_the_setup() {
        let dir = tempfile::tempdir().unwrap();
        let profile = Arc::new(Profile::open(&dir.path().join("prof")).unwrap());
        let db = Arc::new(Database::open(&profile.db_path(), &MigrationRegistry::new()).unwrap());
        let sink = Arc::new(RecordingSink::default());
        let shell = Arc::new(FakeShell::default());
        let key = helm_setupsig::SigningKey::from_seed(&[5; 32]).unwrap();
        // What was started: the file's name, and its content at that moment.
        type Started = (PathBuf, Vec<u8>);
        let launched: Arc<Mutex<Vec<Started>>> = Arc::default();
        let l2 = launched.clone();
        let quit = Arc::new(QuitCoordinator::new());
        let svc = Arc::new(
            UpdateService::new(db.clone(), sink.clone(), Version::parse("0.3.0").unwrap())
                .with_keys(vec![key.public()]),
        );
        let mut s = Services::new();
        s.insert(db.clone());
        s.insert(profile.clone());
        s.insert(svc.clone());
        s.insert(quit.clone());
        let workers = Arc::new(Busy(AtomicUsize::new(6), AtomicBool::new(false)));
        s.insert(Arc::new(Workers(workers.clone())));
        s.insert(Arc::new(Shell(shell.clone())));
        // The setup can be made to fail to start.
        let refuse = Arc::new(AtomicBool::new(false));
        let r2 = refuse.clone();
        s.insert(Arc::new(SetupLauncher(Arc::new(move |p| {
            if r2.load(Ordering::SeqCst) {
                return Err(std::io::Error::other("refused"));
            }
            let content = std::fs::read(p).unwrap();
            l2.lock().unwrap().push((p.to_path_buf(), content));
            Ok(4242)
        }))));
        // The watchdog records the setup it was asked to watch, and starts nothing.
        let watched: Arc<Mutex<Vec<u32>>> = Arc::default();
        let w2 = watched.clone();
        s.insert(Arc::new(RelaunchWatch(Arc::new(move |_, setup_pid| {
            w2.lock().unwrap().push(setup_pid);
            Ok(7)
        }))));
        let ctx = OpCtx {
            services: Arc::new(s),
            events: sink.clone(),
        };

        // Nothing chosen: no pill, and the restart is refused.
        assert_eq!(
            update_status(&ctx, Value::Null).unwrap()["available"],
            Value::Null
        );
        assert_eq!(
            update_prepare(&ctx, Value::Null).unwrap_err().code,
            "conflict"
        );
        assert_eq!(
            update_install(ctx.clone(), Value::Null)
                .await
                .unwrap_err()
                .code,
            "conflict"
        );
        // A file is not a folder, a folder is.
        let setups = dir.path().join("setups");
        std::fs::create_dir(&setups).unwrap();
        std::fs::write(dir.path().join("a-file"), b"x").unwrap();
        let set = |p: &Path| update_source_set(&ctx, json!({"path": p.display().to_string()}));
        assert_eq!(
            set(&dir.path().join("a-file")).unwrap_err().code,
            "bad_args"
        );
        let st = set(&setups).unwrap();
        assert_eq!(st["available"], Value::Null);
        assert_eq!(st["error"], Value::Null);

        // A newer setup appears: the next check reports it once, and the dialog data lists at
        // most four of the six running chats.
        let setup = setups.join("Helm_0.3.1_x64-setup.exe");
        let put = |bytes: &[u8]| {
            std::fs::write(&setup, bytes).unwrap();
            key.sign(&setup, "0.3.1").unwrap();
            std::fs::read(&setup).unwrap()
        };
        // One with no signature is named, never offered and never started.
        std::fs::write(&setup, b"MZ").unwrap();
        let st = update_check(&ctx, Value::Null).unwrap();
        assert_eq!(st["available"], Value::Null);
        assert!(st["error"].as_str().unwrap().contains("not signed"), "{st}");
        let err = update_install(ctx.clone(), Value::Null).await.unwrap_err();
        assert!(err.message.contains("not signed"), "{}", err.message);
        assert!(!quit.is_quitting(), "nothing was stopped for it");
        let first = put(b"MZ");
        let kinds_before = sink.kinds().len();
        let st = update_check(&ctx, Value::Null).unwrap();
        assert_eq!(st["available"]["version"], "0.3.1");
        update_check(&ctx, Value::Null).unwrap();
        assert_eq!(
            sink.kinds().len(),
            kinds_before + 1,
            "one event for one change"
        );
        let prep = update_prepare(&ctx, Value::Null).unwrap();
        assert_eq!(prep["busy"].as_array().unwrap().len(), 4);
        assert_eq!(prep["busyTotal"], 6);
        assert_eq!(prep["takesLonger"], false);

        // Only a plausible chat id is kept as the one that asked.
        for (args, want) in [
            (json!({"callerChatId": "chat-1"}), Some("chat-1")),
            (json!({"callerChatId": ""}), None),
            (json!({"callerChatId": "a/b"}), None),
            (json!({"callerChatId": "x".repeat(65)}), None),
            (json!({"callerChatId": 5}), None),
            (Value::Null, None),
        ] {
            assert_eq!(caller_chat_id(&args).as_deref(), want, "{args}");
        }

        // Confirm, with drafts saved (the acknowledgement) each time.
        let confirm = |args: Value| {
            let q2 = quit.clone();
            let acker = std::thread::spawn(move || {
                while !q2.is_quitting() {
                    std::thread::sleep(Duration::from_millis(2));
                }
                q2.ui_saved();
            });
            let ctx = ctx.clone();
            async move {
                let out = update_install(ctx, args).await;
                acker.join().unwrap();
                out
            }
        };
        let diag = profile.path("diagnostics");

        // With a lot of empty pages in the database, the window closes and the file is written
        // again before the setup starts; the window is back when the setup does not start.
        db.write(|tx| {
            tx.execute_batch(
                "CREATE TABLE big(b BLOB);
                 WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 220)
                 INSERT INTO big SELECT zeroblob(1048576) FROM n;
                 DROP TABLE big;",
            )
        })
        .unwrap();
        let prep = update_prepare(&ctx, Value::Null).unwrap();
        assert_eq!(prep["takesLonger"], true);
        refuse.store(true, Ordering::SeqCst);
        confirm(Value::Null).await.unwrap_err();
        assert_eq!(*shell.1.lock().unwrap(), ["hide", "show"]);
        assert!(std::fs::metadata(db.path()).unwrap().len() < 10_000_000);
        assert!(!db.is_wasteful().unwrap());

        // The setup does not start: an error, the quit is called off, no resume record is left
        // and no watchdog is started.
        refuse.store(true, Ordering::SeqCst);
        let err = confirm(json!({"callerChatId": "chat-1"}))
            .await
            .unwrap_err();
        assert_eq!(err.code, "internal");
        assert!(!quit.is_quitting());
        assert!(
            !workers.1.load(Ordering::SeqCst),
            "the chats take work again"
        );
        assert!(helm_core::trail::take_update_resume(&diag, helm_core::now_ms()).is_none());
        assert!(helm_core::trail::read_update_pending(&diag).is_none());
        assert!(watched.lock().unwrap().is_empty());
        assert_eq!(shell.0.load(Ordering::SeqCst), 0, "Helm keeps running");

        // The setup starts, the watchdog is started for it, Helm exits.
        refuse.store(false, Ordering::SeqCst);
        let out = confirm(json!({"callerChatId": "chat-1"})).await.unwrap();
        assert_eq!(out["outcome"], "restarting");
        assert_eq!(*watched.lock().unwrap(), vec![4242]);
        // What starts is a copy of it in Helm's own folder.
        {
            let launched = launched.lock().unwrap();
            let [(path, content)] = launched.as_slice() else {
                panic!("one start: {launched:?}");
            };
            assert!(path.starts_with(profile.path(STAGED)), "{path:?}");
            assert_eq!(path.file_name(), setup.file_name());
            assert_eq!(*content, first);
        }
        assert_eq!(shell.0.load(Ordering::SeqCst), 100);
        assert_eq!(
            shell.1.lock().unwrap().len(),
            2,
            "nothing more to give back"
        );
        // The relaunch note is left behind with the setup's process id: the launcher's update
        // rule brings Helm back once that process is gone, even if the setup failed.
        let pending = helm_core::trail::read_update_pending(&profile.path("diagnostics"))
            .expect("the pending-update note");
        assert_eq!(pending.setup_pid, 4242);
        assert!(pending.at_ms > 0);
        // The resume record names both versions and the chat that asked.
        let resume = helm_core::trail::take_update_resume(&diag, helm_core::now_ms())
            .expect("the resume record");
        assert_eq!(resume.from, env!("CARGO_PKG_VERSION"));
        assert_eq!(resume.to, "0.3.1");
        assert_eq!(resume.caller_chat_id.as_deref(), Some("chat-1"));

        // By itself. The same file is left alone while anything works, while it is switched off,
        // and, after launch, until both the person and the chats have been quiet.
        quit.abort();
        launched.lock().unwrap().clear();
        db.write(|tx| tx.execute_batch("CREATE TABLE chat_activity(last_activity_at INTEGER)"))
            .unwrap();
        let look = |opened: bool, idle: Option<u64>| {
            let q2 = quit.clone();
            let ctx = ctx.clone();
            async move {
                let done = Arc::new(AtomicBool::new(false));
                let d2 = done.clone();
                let acker = std::thread::spawn(move || {
                    while !d2.load(Ordering::SeqCst) {
                        if q2.is_quitting() {
                            q2.ui_saved();
                        }
                        std::thread::sleep(Duration::from_millis(2));
                    }
                });
                let started = auto::look(&ctx, opened, || idle).await;
                done.store(true, Ordering::SeqCst);
                acker.join().unwrap();
                started
            }
        };
        let long = Some(3600);
        assert!(!look(true, long).await, "chats are working");
        workers.0.store(0, Ordering::SeqCst);
        let switch = |on: bool| {
            db.write(|tx| prefs::set(tx, auto::AUTOMATIC, &json!(on)))
                .unwrap()
        };
        switch(false);
        assert!(!look(true, long).await, "switched off");
        switch(true);
        assert!(!look(true, Some(3)).await, "typing as Helm opens");
        assert!(
            !look(false, Some(60)).await,
            "the person is at the computer"
        );
        assert!(!look(false, None).await, "idleness unknown");
        let active = |at: i64| {
            db.write(|tx| tx.execute("INSERT INTO chat_activity VALUES (?1)", [at]))
                .unwrap();
        };
        active(helm_core::now_ms());
        assert!(!look(false, long).await, "a chat did something just now");
        db.write(|tx| tx.execute("DELETE FROM chat_activity", []))
            .unwrap();

        // A setup that does not start is not tried again until the file changes.
        #[cfg(windows)]
        {
            let writing = std::fs::OpenOptions::new()
                .append(true)
                .open(&setup)
                .unwrap();
            assert!(!look(false, long).await, "still being copied");
            drop(writing);
        }
        refuse.store(true, Ordering::SeqCst);
        assert!(!look(false, long).await);
        refuse.store(false, Ordering::SeqCst);
        assert!(!look(true, long).await, "tried already");
        assert!(launched.lock().unwrap().is_empty());
        let again = put(b"MZ, built again");
        assert!(look(false, long).await);
        assert_eq!(launched.lock().unwrap()[0].1, again);
    }
}
