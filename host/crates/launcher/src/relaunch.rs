//! The watchdog an update leaves behind: `helm-launcher.exe --after-update`.
//!
//! An update quits Helm and starts the setup file, and the setup opens Helm again when it
//! succeeds. A setup that fails or is cut short opens nothing, and the always-on launcher, the
//! other way back, runs only on a PC where it is switched on. So just before Helm exits for an
//! update it starts this watchdog, which holds the promise on every PC: it waits for the setup
//! process to end (at most [`SETUP_CAP`]), waits [`SETTLE`], and starts Helm if this profile has
//! no live Helm. It looks again [`SETTLE`] later and tries once more, looks a last time only to
//! log the outcome, and exits. It leaves no scheduled task and no logon entry behind.
//!
//! It runs from its own copy of the program, `launcher\helm-relaunch.exe` in the profile, for two
//! reasons. The setup ends every process named `helm-launcher.exe` before it replaces the
//! program, and this copy has another name, so the watchdog outlives the setup it waits for. And
//! the new Helm refreshes the launcher's own copy, `launcher\helm-launcher.exe`, as it starts: a
//! watchdog running from that file would hold it open and block the refresh.
//!
//! The watchdog is not the launcher: it never takes the launcher's instance lock, never reads
//! its settings or its switch, never writes `launcher.pid` and never listens for the launcher's
//! stop signal, so neither the setup nor the next Helm mistakes it for the launcher. "Helm is
//! running" is the launcher's own test: this profile's `run.json` names a live `helm.exe` and no
//! orderly end. That test is per profile, so a test build on its own profile, or another Windows
//! user's Helm, never counts, and the watchdog only ever starts Helm in the profile it was given.
//! Starting a second Helm by mistake is harmless anyway: the profile lock turns it into a request
//! to show the first one's window. Every step is one line in `diagnostics\relaunch.log`: process
//! ids, times and versions only.

use crate::{daemon, install, ops, runkey, sys, watch};
use helm_core::profile::Profile;
use std::ffi::OsStr;
use std::io;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

/// The watchdog's own copy of the program, in the profile's `launcher` folder.
pub const RELAUNCH_EXE: &str = "helm-relaunch.exe";
/// The watchdog's log, in the profile's `diagnostics` folder.
pub const LOG_FILE: &str = "relaunch.log";
/// The flag that turns the launcher program into the watchdog.
pub const AFTER_UPDATE_ARG: &str = "--after-update";
/// How long to wait for the setup process before looking anyway.
pub const SETUP_CAP: Duration = Duration::from_secs(10 * 60);
/// The pause before each look: after the setup ends, and after each start.
pub const SETTLE: Duration = Duration::from_secs(30);

/// Start Helm in a profile. The default profile is Helm's own default, so the profile variable is
/// removed; any other profile is named in it, the way Helm reads it. `background` keeps the window
/// in the tray. A missing program file answers `NotFound`.
pub fn start_helm_process(
    profile_dir: &Path,
    is_default: bool,
    helm_exe: &Path,
    background: bool,
) -> io::Result<u32> {
    if !helm_exe.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "Helm's program file is missing",
        ));
    }
    let dir = runkey::plain_path(profile_dir);
    let profile_env = if is_default {
        None
    } else {
        Some(OsStr::new(&dir))
    };
    let args: &[&OsStr] = if background {
        &[OsStr::new("--background")]
    } else {
        &[]
    };
    sys::spawn_detached(
        helm_exe,
        args,
        &[(helm_core::profile::PROFILE_ENV, profile_env)],
    )
}

/// What the watchdog was told to watch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WatchArgs {
    /// The setup process the update started.
    pub setup_pid: u32,
    /// The Helm program to start (the one that started the update).
    pub helm_exe: PathBuf,
}

fn value_of<'a>(args: &'a [String], flag: &str) -> Option<&'a str> {
    args.iter()
        .position(|a| a == flag)
        .and_then(|i| args.get(i + 1))
        .map(String::as_str)
}

/// `--setup-pid <number> --helm-exe <path>`, or `None` when either is missing or bad.
pub fn parse_args(args: &[String]) -> Option<WatchArgs> {
    let setup_pid = value_of(args, "--setup-pid")?.parse().ok()?;
    let helm_exe = value_of(args, "--helm-exe")
        .filter(|s| !s.is_empty() && !s.starts_with("--"))
        .map(PathBuf::from)?;
    Some(WatchArgs {
        setup_pid,
        helm_exe,
    })
}

/// How the watch ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Helm was running without the watchdog starting it (the setup's own relaunch, the launcher
    /// or a person).
    AlreadyUp,
    StartedOnce,
    StartedTwice,
    /// Two starts and Helm is still not running.
    StillDown,
}

/// The whole rule, once the setup has ended: pause, look, start Helm when it is down, and once
/// more if the first start did not bring it up. `running` is looked at again just before each
/// start, so Helm that came up in the meantime is never started twice. A start that fails still
/// counts as a try.
pub fn run_watch(
    mut running: impl FnMut() -> bool,
    mut start: impl FnMut() -> io::Result<u32>,
    mut sleep: impl FnMut(Duration),
    mut log: impl FnMut(String),
) -> Outcome {
    let after = |starts: u32| match starts {
        0 => Outcome::AlreadyUp,
        1 => Outcome::StartedOnce,
        _ => Outcome::StartedTwice,
    };
    sleep(SETTLE);
    if running() {
        log("Helm is already running; nothing to start".to_owned());
        return Outcome::AlreadyUp;
    }
    for attempt in 1..=2u32 {
        if running() {
            log("Helm came up just now; not starting another".to_owned());
            return after(attempt - 1);
        }
        log(format!(
            "Helm is not running; starting it (try {attempt} of 2)"
        ));
        match start() {
            Ok(pid) => log(format!("Helm started (pid {pid})")),
            Err(e) => log(format!("Helm could not be started: {e}")),
        }
        sleep(SETTLE);
        if running() {
            log("Helm is running".to_owned());
            return after(attempt);
        }
    }
    log("Helm is still not running after two starts".to_owned());
    Outcome::StillDown
}

/// The watchdog's `main`: `--after-update --profile <dir> --setup-pid <n> --helm-exe <path>`.
pub fn main_after_update(profile: &Profile, args: &[String]) -> ExitCode {
    daemon::init_log(&profile.dir, LOG_FILE);
    log::info!(
        "relaunch: watching an update (watchdog pid {}, version {})",
        std::process::id(),
        env!("CARGO_PKG_VERSION")
    );
    // The profile is always named: the watchdog never falls back to a profile the environment
    // happens to point at.
    if value_of(args, "--profile").is_none() {
        log::error!("relaunch: expected --profile <dir>; exiting");
        return ExitCode::FAILURE;
    }
    let Some(a) = parse_args(args) else {
        log::error!("relaunch: expected --setup-pid <number> and --helm-exe <path>; exiting");
        return ExitCode::FAILURE;
    };
    let is_default = ops::is_default_profile(profile);
    if cfg!(debug_assertions) && is_default {
        log::warn!("relaunch: a test build leaves the installed Helm's profile alone; exiting");
        return ExitCode::SUCCESS;
    }
    match sys::process_handle(a.setup_pid) {
        None => log::info!(
            "relaunch: the setup (pid {}) has already ended",
            a.setup_pid
        ),
        Some(h) => {
            if h.wait_for(SETUP_CAP) {
                log::info!("relaunch: the setup (pid {}) has ended", a.setup_pid);
            } else {
                log::warn!(
                    "relaunch: the setup (pid {}) still runs after {} minutes; looking anyway",
                    a.setup_pid,
                    SETUP_CAP.as_secs() / 60
                );
            }
        }
    }
    let exe_name = a
        .helm_exe
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "helm.exe".to_owned());
    let outcome = run_watch(
        || {
            let rec = watch::read_run(&profile.dir);
            watch::running_pid(rec.as_ref(), |p| sys::process_is(p, &exe_name)).is_some()
        },
        || start_helm_process(&profile.dir, is_default, &a.helm_exe, false),
        std::thread::sleep,
        |line| log::info!("relaunch: {line}"),
    );
    log::info!("relaunch: done ({outcome:?}); exiting");
    ExitCode::SUCCESS
}

/// The app's side: start the watchdog for the setup process just started, from its own copy of
/// the launcher program shipped beside Helm. Answers the watchdog's process id. A debug build
/// starts it only with `HELM_TEST_LAUNCHER=1` and never for the default profile, so test runs
/// never leave one behind or touch the installed Helm.
pub fn spawn_watch(profile: &Profile, setup_pid: u32) -> io::Result<u32> {
    if !install::may_start_in_this_build() {
        return Err(io::Error::new(io::ErrorKind::Unsupported, "debug build"));
    }
    if cfg!(debug_assertions) && ops::is_default_profile(profile) {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "a debug build leaves the installed Helm's profile alone",
        ));
    }
    let helm_exe = std::env::current_exe()?;
    let shipped = install::bundled_beside(&helm_exe).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            "the launcher program is not beside Helm",
        )
    })?;
    let copy = install::dir(&profile.dir).join(RELAUNCH_EXE);
    if let Err(e) = refresh_copy(&shipped, &copy) {
        // An older watchdog may still run from the copy; the copy it runs from works as well.
        if !copy.is_file() {
            return Err(e);
        }
        log::warn!("update: the watchdog's program was not refreshed ({e}); using the one there");
    }
    let dir_arg = runkey::plain_path(&profile.dir);
    let exe_arg = runkey::plain_path(&helm_exe);
    let pid_arg = setup_pid.to_string();
    sys::spawn_detached(
        &copy,
        &[
            OsStr::new(AFTER_UPDATE_ARG),
            OsStr::new("--profile"),
            OsStr::new(&dir_arg),
            OsStr::new("--setup-pid"),
            OsStr::new(&pid_arg),
            OsStr::new("--helm-exe"),
            OsStr::new(&exe_arg),
        ],
        &[],
    )
}

/// Copy the shipped program to `dest` unless `dest` already holds the same bytes.
fn refresh_copy(src: &Path, dest: &Path) -> io::Result<()> {
    let new = std::fs::read(src)?;
    if std::fs::read(dest).is_ok_and(|old| old == new) {
        return Ok(());
    }
    if let Some(parent) = dest.parent() {
        helm_core::privfs::create_private_dir_all(parent)?;
    }
    helm_core::privfs::write_atomic(dest, &new)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};

    #[test]
    fn the_watch_starts_helm_at_most_twice_and_never_over_a_running_one() {
        // (why, what each look at `running` answers in turn (the last repeats), which starts fail,
        //  the outcome, how many starts)
        type Row<'a> = (&'a str, &'a [bool], &'a [bool], Outcome, usize);
        let rows: &[Row] = &[
            ("already up", &[true], &[], Outcome::AlreadyUp, 0),
            (
                "down, then up after one start (the look before the start counts)",
                &[false, false, true],
                &[],
                Outcome::StartedOnce,
                1,
            ),
            (
                "Helm appeared just before the start",
                &[false, true],
                &[],
                Outcome::AlreadyUp,
                0,
            ),
            (
                "up only after the second start",
                &[false, false, false, false, true],
                &[],
                Outcome::StartedTwice,
                2,
            ),
            (
                "up just before the second start",
                &[false, false, false, true],
                &[],
                Outcome::StartedOnce,
                1,
            ),
            ("always down", &[false], &[], Outcome::StillDown, 2),
            (
                "a start that fails still counts and is logged",
                &[false, false, false, false, true],
                &[true],
                Outcome::StartedTwice,
                2,
            ),
        ];
        for (why, looks, fails, want, want_starts) in rows {
            let next = Cell::new(0usize);
            let starts = Cell::new(0usize);
            let sleeps = Cell::new(0usize);
            let lines = RefCell::new(Vec::<String>::new());
            let got = run_watch(
                || {
                    let i = next.get();
                    next.set(i + 1);
                    looks[i.min(looks.len() - 1)]
                },
                || {
                    let n = starts.get();
                    starts.set(n + 1);
                    if fails.get(n).copied().unwrap_or(false) {
                        Err(io::Error::other("refused"))
                    } else {
                        Ok(100 + n as u32)
                    }
                },
                |d| {
                    assert_eq!(d, SETTLE, "{why}");
                    sleeps.set(sleeps.get() + 1);
                },
                |l| lines.borrow_mut().push(l),
            );
            assert_eq!(got, *want, "{why}");
            assert_eq!(starts.get(), *want_starts, "{why}");
            assert_eq!(
                sleeps.get(),
                1 + starts.get(),
                "{why}: one pause, then one per start"
            );
            let log = lines.borrow().join("\n");
            if fails.is_empty() {
                assert!(!log.contains("could not be started"), "{why}: {log}");
            } else {
                assert!(
                    log.contains("could not be started: refused"),
                    "{why}: {log}"
                );
            }
        }
    }

    #[test]
    fn the_watchdog_reads_the_setup_and_the_program_to_start() {
        let s = |v: &[&str]| v.iter().map(|a| a.to_string()).collect::<Vec<_>>();
        let rows: &[(&str, Vec<String>, Option<WatchArgs>)] = &[
            (
                "full",
                s(&[
                    "--after-update",
                    "--profile",
                    "C:\\P",
                    "--setup-pid",
                    "4242",
                    "--helm-exe",
                    "C:\\Program Files\\Helm\\helm.exe",
                ]),
                Some(WatchArgs {
                    setup_pid: 4242,
                    helm_exe: PathBuf::from("C:\\Program Files\\Helm\\helm.exe"),
                }),
            ),
            (
                "missing pid",
                s(&["--after-update", "--helm-exe", "C:\\helm.exe"]),
                None,
            ),
            (
                "pid is not a number",
                s(&["--setup-pid", "12x", "--helm-exe", "C:\\helm.exe"]),
                None,
            ),
            ("missing exe", s(&["--setup-pid", "7"]), None),
            (
                "exe flag with no value",
                s(&["--setup-pid", "7", "--helm-exe"]),
                None,
            ),
        ];
        for (why, args, want) in rows {
            assert_eq!(parse_args(args), *want, "{why}");
        }
    }
}
