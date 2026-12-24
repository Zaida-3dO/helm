//! Running Claude Code for its own update: finding the install that may be updated, `claude
//! update`, checking the program afterwards, putting the previous one back, and reading the new
//! model list.

use crate::claude_code::Runner;
use helm_workers::env::{base_environment, EnvMap};
use helm_workers::job::Job;
use helm_workers::launch::{test_claude, ClaudeRuntime};
use helm_workers::status::{resolve_claude, version_within};
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// The longest an update may run. Every start of a chat waits for it, so past this it is ended.
const UPDATE_LIMIT: Duration = Duration::from_secs(120);
/// After `claude update` itself has ended, how long anything it started may still run.
const STRAGGLER_LIMIT: Duration = Duration::from_secs(10);
/// How long processes that were ended get to be gone.
const GONE_LIMIT: Duration = Duration::from_secs(5);
/// A program that was just replaced is slow the first time, while a virus scanner reads it.
const VERSION_LIMIT: Duration = Duration::from_secs(30);
const MODELS_LIMIT: Duration = Duration::from_secs(30);
const POLL: Duration = Duration::from_millis(200);
/// How many earlier versions are tried when the program does not start after an update.
const PUT_BACK_TRIES: usize = 3;
const MESSAGE_MAX: usize = 200;

/// Never handed to Claude Code here: other sign-ins, Helm's own hand-over variables, and the ones
/// that make it look like part of a running session.
const STRIPPED_ENV: [&str; 10] = [
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
    "ANTHROPIC_BASE_URL",
    "CLAUDE_CODE_OAUTH_TOKEN",
    "CLAUDECODE",
    "HELM_CLAUDE_TOKEN",
    "HELM_LOCAL_MODEL_KEY",
    "CLAUDE_CODE_ENTRYPOINT",
    "CLAUDE_CODE_SSE_PORT",
    "NODE_COMPILE_CACHE",
];
/// The two switches Helm sets for its chats so Claude Code never updates itself mid-turn. Either
/// can also block an update that was asked for.
const NO_UPDATES_ENV: [&str; 2] = [
    "DISABLE_AUTOUPDATER",
    "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC",
];

fn clean_env(mut env: EnvMap) -> EnvMap {
    for k in STRIPPED_ENV {
        env.remove(k);
    }
    env
}

/// The environment `claude update` runs in.
fn update_env(env: EnvMap) -> EnvMap {
    let mut env = clean_env(env);
    for k in NO_UPDATES_ENV {
        env.remove(k);
    }
    env
}

const PROGRAM: &str = if cfg!(windows) {
    "claude.exe"
} else {
    "claude"
};

/// `found` as the standard per-user install, `<home>/.local/bin/claude`, or why Helm does not
/// update it. The files are compared, not the way `found` was reached: that folder is usually on
/// `PATH`.
pub(crate) fn standard_install(found: &Path, home: Option<&Path>) -> Result<PathBuf, String> {
    let standard = home.map(|h| h.join(".local").join("bin").join(PROGRAM));
    let same = |s: &Path| match (found.canonicalize(), s.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    };
    standard.filter(|s| same(s)).ok_or_else(|| {
        format!(
            "Helm uses the Claude Code at {}, which is not its standard install in ~/.local/bin, so Helm leaves updating it to whatever installed it.",
            found.display()
        )
    })
}

pub(crate) struct RealRunner {
    pub profile_dir: PathBuf,
}

fn hide_window(cmd: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // no console window
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
}

/// Wait for `child` until `until`; whether it ended.
fn ended_by(child: &mut Child, until: Instant) -> bool {
    loop {
        match child.try_wait() {
            Ok(Some(_)) | Err(_) => return true,
            Ok(None) if Instant::now() >= until => return false,
            Ok(None) => std::thread::sleep(POLL),
        }
    }
}

/// Wait until nothing in the job runs, or `until`; whether it is empty.
fn empty_by(job: &Job, until: Instant) -> bool {
    loop {
        match job.active_processes() {
            Some(0) | None => return true,
            Some(_) if Instant::now() >= until => return false,
            Some(_) => std::thread::sleep(POLL),
        }
    }
}

/// The last line a log holds, cut short, without colour codes.
fn last_line(log: &Path) -> String {
    let bytes = std::fs::read(log).unwrap_or_default();
    let text = String::from_utf8_lossy(&bytes[bytes.len().saturating_sub(8 * 1024)..]).into_owned();
    let line = text
        .lines()
        .rev()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or_default();
    let mut out = String::new();
    let mut code = false;
    for c in line.chars() {
        match c {
            '\u{1b}' => code = true,
            c if code => code = !c.is_ascii_alphabetic(),
            c if !c.is_control() => out.push(c),
            _ => {}
        }
    }
    out.chars().take(MESSAGE_MAX).collect()
}

/// `<program> <args>` run to its end within `limit`, its output kept in `log`. Helm quitting does
/// not end it (nor does it write to a closed pipe then); running past the limit does, with
/// everything it started.
pub(crate) fn run_limited(
    program: &Path,
    args: &[&str],
    env: EnvMap,
    log: &Path,
    limit: Duration,
) -> Result<(), String> {
    let until = Instant::now() + limit;
    if let Some(dir) = log.parent() {
        let _ = helm_core::privfs::create_private_dir_all(dir);
    }
    let out = std::fs::File::create(log).map_err(|e| format!("its log was not made: {e}"))?;
    let err = out.try_clone().map_err(|e| e.to_string())?;
    let mut cmd = Command::new(program);
    cmd.args(args)
        .env_clear()
        .envs(env.into_pairs())
        .stdin(Stdio::null())
        .stdout(out)
        .stderr(err);
    if let Some(dir) = program.parent() {
        cmd.current_dir(dir);
    }
    hide_window(&mut cmd);
    let job = Job::outliving().map_err(|e| e.to_string())?;
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("the update did not start: {e}"))?;
    if let Err(e) = job.assign_std(&child) {
        log::warn!("claude update: not in a job of its own: {e}");
    }
    let ended = ended_by(&mut child, until);
    let quiet = ended && empty_by(&job, until.min(Instant::now() + STRAGGLER_LIMIT));
    if !quiet {
        job.terminate();
        let _ = child.kill();
        empty_by(&job, Instant::now() + GONE_LIMIT);
    }
    let status = child.wait().map_err(|e| e.to_string())?;
    if !ended {
        return Err(format!(
            "it was still running after {} seconds, so Helm ended it",
            limit.as_secs()
        ));
    }
    if status.success() {
        return Ok(());
    }
    let said = last_line(log);
    Err(match (said.is_empty(), status.code()) {
        (false, _) => said,
        (true, Some(c)) => format!("it ended with code {c}"),
        (true, None) => "it was ended before it finished".into(),
    })
}

/// Put an earlier version kept in `versions` back as `program`: `before` first, then the newest
/// others, until one `answers`. The version that is in place now, or `None`.
pub(crate) fn put_back(
    program: &Path,
    versions: &Path,
    before: Option<&str>,
    answers: &dyn Fn(&Path) -> Option<String>,
) -> Option<String> {
    let key = |v: &str| -> Vec<u64> { v.split('.').map(|p| p.parse().unwrap_or(0)).collect() };
    let mut kept: Vec<String> = std::fs::read_dir(versions)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.metadata().is_ok_and(|m| m.is_file() && m.len() > 0))
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| n.chars().all(|c| c.is_ascii_digit() || c == '.'))
        .collect();
    kept.sort_by_key(|v| (Some(v.as_str()) == before, key(v)));
    kept.iter()
        .rev()
        .take(PUT_BACK_TRIES)
        .find_map(|v| match swap_in(program, &versions.join(v)) {
            Ok(()) => answers(program),
            Err(e) => {
                log::warn!("claude update: version {v} was not put back: {e}");
                None
            }
        })
}

/// Make `program` the kept `version`: a copy of it, or a link to it where the install uses links.
/// The file in the way is moved aside first, since a running program can be renamed but not
/// overwritten, and is put back if the new one cannot take its place.
fn swap_in(program: &Path, version: &Path) -> std::io::Result<()> {
    let beside = |tail: &str| {
        let mut name = program.file_name().unwrap_or_default().to_os_string();
        name.push(tail);
        program.with_file_name(name)
    };
    let (fresh, aside) = (beside(".helm-new"), beside(".helm-old"));
    let _ = std::fs::remove_file(&fresh);
    let _ = std::fs::remove_file(&aside);
    #[cfg(unix)]
    if program.is_symlink() {
        std::os::unix::fs::symlink(version, &fresh)?;
        return std::fs::rename(&fresh, program);
    }
    std::fs::copy(version, &fresh)?;
    let moved = std::fs::rename(program, &aside);
    let placed = std::fs::rename(&fresh, program);
    if placed.is_err() {
        if moved.is_ok() {
            let _ = std::fs::rename(&aside, program);
        }
        let _ = std::fs::remove_file(&fresh);
    } else {
        // Still in use by a running chat: the next time clears it.
        let _ = std::fs::remove_file(&aside);
    }
    placed
}

/// The models a Claude Code lists, in the shape a chat's worker reports them, from its
/// `initialize` answer. No message is sent, so no model is called.
fn list_models(program: &Path, folder: &Path) -> Option<Value> {
    let mut env = clean_env(base_environment());
    for k in NO_UPDATES_ENV {
        env.set(k, "1");
    }
    let mut cmd = Command::new(program);
    cmd.args(["-p", "--input-format", "stream-json"])
        .args(["--output-format", "stream-json", "--verbose"])
        .args([
            "--strict-mcp-config",
            "--mcp-config",
            r#"{"mcpServers":{}}"#,
        ])
        .args(["--setting-sources", "", "--no-session-persistence"])
        .current_dir(folder)
        .env_clear()
        .envs(env.into_pairs())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    hide_window(&mut cmd);
    // Ends the program, and anything it started, on every way out.
    let job = Job::new(false).ok()?;
    let mut child = cmd.spawn().ok()?;
    let _ = job.assign_std(&child);
    let mut stdin = child.stdin.take()?;
    let stdout = child.stdout.take()?;
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let answer = BufReader::new(stdout)
            .lines()
            .map_while(Result::ok)
            .filter_map(|l| serde_json::from_str::<Value>(&l).ok())
            .find_map(|r| {
                (r["type"] == "control_response").then(|| r["response"]["response"].clone())
            });
        let _ = tx.send(answer);
    });
    let ask = json!({"type": "control_request", "request_id": "init", "request": {"subtype": "initialize"}});
    let _ = writeln!(stdin, "{ask}");
    let answer = rx.recv_timeout(MODELS_LIMIT).ok().flatten();
    // Closing its input lets it end by itself, which it is given a moment for.
    drop(stdin);
    if !ended_by(&mut child, Instant::now() + Duration::from_secs(2)) {
        let _ = child.kill();
        let _ = child.wait();
    }
    models_from(&answer?)
}

/// `{models: [{id, name, description}]}` from an `initialize` answer.
fn models_from(init: &Value) -> Option<Value> {
    let rows: Vec<Value> = init["models"]
        .as_array()?
        .iter()
        .filter(|m| m["value"].is_string())
        .map(|m| json!({"id": m["value"], "name": m["displayName"], "description": m["description"]}))
        .collect();
    (!rows.is_empty()).then(|| json!({ "models": rows }))
}

impl Runner for RealRunner {
    /// A development build shares the machine with the Helm its developer uses, whose starts its
    /// own lock does not hold back: it updates the real Claude Code only when asked.
    fn by_itself(&self) -> bool {
        !cfg!(debug_assertions)
    }

    fn place(&self) -> Result<PathBuf, String> {
        let test = std::env::var("HELM_TEST_CLAUDE").ok();
        if test_claude(cfg!(debug_assertions), test.as_deref()).is_some() {
            return Err(
                "This Helm runs a test copy of Claude Code, which is never updated.".into(),
            );
        }
        let env = base_environment();
        let home = env
            .get("USERPROFILE")
            .or_else(|| env.get("HOME"))
            .map(PathBuf::from);
        let (runtime, _) = ClaudeRuntime::load(&self.profile_dir);
        let (found, _) = resolve_claude(&env, &runtime.executable, home.as_deref())?;
        standard_install(&found, home.as_deref())
    }

    fn version(&self, program: &Path) -> Option<String> {
        version_within(program, VERSION_LIMIT)
    }

    fn update(&self, program: &Path) -> Result<(), String> {
        let log = self
            .profile_dir
            .join("diagnostics")
            .join("claude-update.log");
        run_limited(
            program,
            &["update"],
            update_env(base_environment()),
            &log,
            UPDATE_LIMIT,
        )
    }

    fn put_back(&self, program: &Path, before: Option<&str>) -> Option<String> {
        // `~/.local/bin/claude` keeps its versions in `~/.local/share/claude/versions`.
        let versions = program
            .parent()?
            .parent()?
            .join("share")
            .join("claude")
            .join("versions");
        put_back(program, &versions, before, &|p| self.version(p))
    }

    fn models(&self, program: &Path) -> Option<Value> {
        let folder = self.profile_dir.join("catalogue");
        helm_core::privfs::create_private_dir_all(&folder).ok()?;
        list_models(program, &folder)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use helm_workers::node::{resolve_node, NodeLookup};

    fn file(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    #[test]
    fn only_the_standard_install_is_updated_however_it_was_found() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let bin = home.join(".local").join("bin");
        file(&bin.join(PROGRAM), "standard");
        let other = dir.path().join("tools");
        file(&other.join(PROGRAM), "other");
        let on_path = |d: &Path| {
            let mut env = EnvMap::default();
            env.set("PATH", d.display().to_string());
            env
        };
        // (the environment, the executable the user set, whether it may be updated)
        for (env, set, yes) in [
            (EnvMap::default(), String::new(), true),
            (on_path(&bin), String::new(), true),
            (on_path(&bin.join("..").join("bin")), String::new(), true),
            (on_path(&other), String::new(), false),
            (
                EnvMap::default(),
                other.join(PROGRAM).display().to_string(),
                false,
            ),
        ] {
            let (found, _) = resolve_claude(&env, &set, Some(&home)).unwrap();
            match standard_install(&found, Some(&home)) {
                Ok(p) => assert!(yes && p == bin.join(PROGRAM), "{found:?}"),
                Err(why) => assert!(!yes && why.contains("standard install"), "{why}"),
            }
        }
        assert!(standard_install(&other.join(PROGRAM), None).is_err());
    }

    #[test]
    fn an_earlier_version_goes_back_the_one_before_first() {
        let dir = tempfile::tempdir().unwrap();
        let program = dir.path().join("bin").join(PROGRAM);
        let versions = dir.path().join("versions");
        for (v, text) in [
            ("2.1.9", "2.1.9"),
            ("2.1.10", "2.1.10"),
            ("2.1.11", "broken"),
            ("2.1.12", ""),
            ("notes", "text"),
        ] {
            file(&versions.join(v), text);
        }
        let answers = |p: &Path| std::fs::read_to_string(p).ok().filter(|t| t != "broken");
        // (the version before the update, what goes back)
        for (before, want) in [
            (Some("2.1.9"), "2.1.9"),
            (None, "2.1.10"),
            (Some("2.1.8"), "2.1.10"),
        ] {
            file(&program, "broken");
            let got = put_back(&program, &versions, before, &answers);
            assert_eq!(got.as_deref(), Some(want), "{before:?}");
            assert_eq!(std::fs::read_to_string(&program).unwrap(), want);
        }
        // An update that left no program at all is mended too; with nothing kept, nothing is.
        std::fs::remove_file(&program).unwrap();
        let got = put_back(&program, &versions, Some("2.1.10"), &answers);
        assert_eq!(got.as_deref(), Some("2.1.10"));
        assert_eq!(
            put_back(&program, &dir.path().join("none"), None, &answers),
            None
        );
        let left: Vec<_> = std::fs::read_dir(program.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(left, [std::ffi::OsString::from(PROGRAM)]);
    }

    /// Node stands in for Claude Code: a run that ends well, one that fails and says why, and one
    /// that is ended at the limit together with the program it started.
    #[test]
    fn a_run_has_a_limit_and_a_failure_says_why() {
        let node = resolve_node(&NodeLookup::from_env()).unwrap().path;
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("run.log");
        let run = |script: &str, limit: u64| {
            run_limited(
                &node,
                &["-e", script],
                EnvMap::from_process(),
                &log,
                Duration::from_secs(limit),
            )
        };
        assert_eq!(run("console.log('Up to date')", 30), Ok(()));
        assert_eq!(
            run(
                "console.error('\\x1b[31mNo network\\x1b[0m\\n'); process.exit(1)",
                30
            ),
            Err("No network".into())
        );
        assert_eq!(
            run("process.exit(7)", 30),
            Err("it ended with code 7".into())
        );
        let pid_file = dir.path().join("pid");
        let script = format!(
            "const c = require('child_process').spawn(process.execPath, ['-e', 'setInterval(()=>{{}}, 1000)']); \
             require('fs').writeFileSync({:?}, String(c.pid)); setInterval(()=>{{}}, 1000)",
            pid_file.display().to_string()
        );
        let why = run(&script, 5).unwrap_err();
        assert!(why.contains("still running after 5 seconds"), "{why}");
        let pid: u32 = std::fs::read_to_string(&pid_file).unwrap().parse().unwrap();
        assert!(!helm_workers::job::process_alive(pid), "its child went too");
    }

    #[test]
    fn the_update_runs_without_other_sign_ins_or_the_switches_that_block_it() {
        let mut env = EnvMap::default();
        for k in STRIPPED_ENV.iter().chain(&NO_UPDATES_ENV) {
            env.set(k, "x");
        }
        env.set("PATH", "p");
        let left = update_env(env).into_pairs();
        assert_eq!(left, [("PATH".into(), "p".into())]);
        let init = json!({"models": [
            {"value": "opus", "displayName": "Opus", "description": "Opus 5.6 · For complex work", "supportsEffort": true},
            {"displayName": "No id"},
        ]});
        assert_eq!(
            models_from(&init).unwrap(),
            json!({"models": [{"id": "opus", "name": "Opus", "description": "Opus 5.6 · For complex work"}]})
        );
        assert!(models_from(&json!({"models": []})).is_none());
    }
}
