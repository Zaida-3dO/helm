//! The background services of this PC. The list is `<profile>/services.json`, edited on the Health
//! page or by a chat (`localServices`), so a new service needs no code. Each entry names what can
//! be asked about it: a health URL on this PC, a port or process name to find it by, and the
//! scheduled task it runs as. Nothing in the list is a program to start.
//!
//! | Op | Class | Does |
//! |---|---|---|
//! | `local_services_status` | blocking | the list, and one look at every service in it |
//! | `local_services_list` | blocking | the list alone, without a look |
//! | `local_services_save` | maintenance | replace the list |
//!
//! The look is one fixed PowerShell script (`probe.ps1`), run only when the page asks.

use helm_core::profile::Profile;
use helm_hosttools::{SettingsExtension, StagedPart};
use helm_ipc::{ApiError, AppEvent, OpCtx, OpRegistry};
use rusqlite::Transaction;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub const KEY: &str = "localServices";
const FILE: &str = "services.json";
const MAX_SERVICES: usize = 20;

/// One service of the list.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Service {
    pub name: String,
    /// `http://127.0.0.1:<port>/…`; answering 2xx means up.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub health: Option<String>,
    /// The port it listens on, when the health URL does not say.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    /// Its process name, when it listens on no port.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub process: Option<String>,
    /// The scheduled task it runs as, for a job: when it last ran and how that went.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
}

/// A health URL on this PC and nowhere else: Helm asks it by itself.
fn local_url(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("http://") else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let (host, port) = match authority.strip_prefix("[::1]") {
        Some(tail) => (
            "::1",
            tail.strip_prefix(':').or(tail.is_empty().then_some("")),
        ),
        None => match authority.split_once(':') {
            Some((h, p)) => (h, Some(p)),
            None => (authority, Some("")),
        },
    };
    matches!(host, "127.0.0.1" | "localhost" | "::1")
        && port.is_some_and(|p| p.is_empty() || p.parse::<u16>().is_ok())
}

/// The list in `value`, or what is wrong with it.
pub fn parse(value: &Value) -> Result<Vec<Service>, String> {
    let list: Vec<Service> = serde_json::from_value(value.clone())
        .map_err(|e| format!("{KEY} is a list of {{name, health, port, process, task}}: {e}."))?;
    if list.len() > MAX_SERVICES {
        return Err(format!("{KEY} holds up to {MAX_SERVICES} services."));
    }
    let plain =
        |s: &str| !s.trim().is_empty() && s.len() <= 200 && !s.chars().any(char::is_control);
    for s in &list {
        if !plain(&s.name) {
            return Err("Every service needs a short name.".to_owned());
        }
        let bad = |what: &str| Err(format!("{}: {what}", s.name));
        if s.health.is_none() && s.port.is_none() && s.process.is_none() && s.task.is_none() {
            return bad("give a health URL, a port, a process name or a scheduled task.");
        }
        if s.health
            .as_deref()
            .is_some_and(|u| !plain(u) || !local_url(u))
        {
            return bad("the health URL must be http on this PC (127.0.0.1 or localhost).");
        }
        for text in [&s.process, &s.task].into_iter().flatten() {
            if !plain(text) || text.contains(['*', '?', '[', ']']) {
                return bad("a process or task name is plain text, without wildcards.");
            }
        }
    }
    Ok(list)
}

/// The saved list, and why it could not be read when it could not.
fn load(dir: &Path) -> (Vec<Service>, Option<String>) {
    let text = match std::fs::read_to_string(dir.join(FILE)) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return (Vec::new(), None),
        Err(e) => return (Vec::new(), Some(format!("{FILE} could not be read: {e}"))),
    };
    match serde_json::from_str::<Value>(text.trim_start_matches('\u{feff}'))
        .map_err(|e| e.to_string())
        .and_then(|v| parse(&v))
    {
        Ok(list) => (list, None),
        Err(e) => (Vec::new(), Some(format!("{FILE} was not understood: {e}"))),
    }
}

fn save(dir: &Path, list: &[Service]) -> Result<(), String> {
    let text = serde_json::to_string_pretty(list).map_err(|e| e.to_string())?;
    helm_core::privfs::write_atomic(&dir.join(FILE), text.as_bytes())
        .map_err(|e| format!("{FILE} was not saved: {e}"))
}

#[cfg(windows)]
fn probe(list: &[Service]) -> Result<Value, String> {
    use std::io::Read;
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let root = std::env::var_os("SystemRoot").ok_or("Windows' folder is not known.")?;
    let program = PathBuf::from(root).join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
    let data = serde_json::to_string(list).map_err(|e| e.to_string())?;
    let mut child = Command::new(program)
        .args(["-NoProfile", "-NonInteractive", "-Command"])
        .arg(include_str!("probe.ps1"))
        .env("HELM_SERVICES", data)
        .env_remove("PSModulePath")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map_err(|e| format!("The services could not be looked at: {e}"))?;
    let mut pipe = child.stdout.take().ok_or("No output to read.")?;
    let reader = std::thread::spawn(move || {
        let mut out = Vec::new();
        let _ = pipe.read_to_end(&mut out);
        out
    });
    let deadline = Instant::now() + Duration::from_secs(30);
    while child.try_wait().map_err(|e| e.to_string())?.is_none() {
        if Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err("Looking at the services took too long.".to_owned());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let out = reader.join().map_err(|_| "The output was lost.")?;
    serde_json::from_slice(&out).map_err(|_| "The look at the services gave no answer.".to_owned())
}

#[cfg(not(windows))]
fn probe(_list: &[Service]) -> Result<Value, String> {
    Err("Services are looked at on Windows only.".to_owned())
}

fn profile_dir(ctx: &OpCtx) -> Result<PathBuf, ApiError> {
    Ok(ctx.services.need::<Profile>()?.dir.clone())
}

/// The saved list and one look at every service in it, as `local_services_status` answers it: the
/// services, their looks, and why a read or the look failed. The Health snapshot reads the same
/// list itself, so this is the one place that looks.
pub fn status(dir: &Path) -> (Vec<Service>, Vec<Value>, Option<String>) {
    let (list, mut problem) = load(dir);
    let looks = if list.is_empty() {
        Vec::new()
    } else {
        match probe(&list) {
            Ok(v) => v.as_array().cloned().unwrap_or_default(),
            Err(why) => {
                problem = Some(why);
                Vec::new()
            }
        }
    };
    (list, looks, problem)
}

fn status_op(ctx: &OpCtx, _args: Value) -> Result<Value, ApiError> {
    let (list, looks, problem) = status(&profile_dir(ctx)?);
    Ok(json!({"services": list, "looks": looks, "problem": problem}))
}

/// The list alone, without a look: the Health page's editor seeds from it.
fn list_op(ctx: &OpCtx, _args: Value) -> Result<Value, ApiError> {
    let (list, problem) = load(&profile_dir(ctx)?);
    Ok(json!({"services": list, "problem": problem}))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SaveArgs {
    services: Value,
}

fn save_op(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    let a: SaveArgs =
        serde_json::from_value(args).map_err(|e| ApiError::bad_args(e.to_string()))?;
    let list = parse(&a.services).map_err(ApiError::bad_args)?;
    save(&profile_dir(ctx)?, &list).map_err(ApiError::internal)?;
    ctx.events.emit(AppEvent::new("local_services"));
    Ok(json!({"services": list}))
}

pub fn register_ops(reg: &mut OpRegistry) {
    reg.blocking("local_services_status", helm_ipc::OpClass::Heavy, status_op)
        .blocking("local_services_list", helm_ipc::OpClass::Blocking, list_op)
        .blocking(
            "local_services_save",
            helm_ipc::OpClass::Maintenance,
            save_op,
        );
}

/// The list as the `localServices` setting, so a chat can add a service itself.
pub fn settings_extension(profile_dir: PathBuf) -> Arc<dyn SettingsExtension> {
    Arc::new(ServicesKey { dir: profile_dir })
}

struct ServicesKey {
    dir: PathBuf,
}

impl ServicesKey {
    fn put(&self, value: &Value, store: bool) -> Result<(Value, Value), String> {
        let before = load(&self.dir).0;
        let after = if value.is_null() {
            Vec::new()
        } else {
            parse(value)?
        };
        if store {
            save(&self.dir, &after)?;
        }
        Ok((json!(before), json!(after)))
    }
}

impl SettingsExtension for ServicesKey {
    fn keys(&self) -> Vec<&'static str> {
        vec![KEY]
    }

    fn describe(&self, key: &str) -> Option<Value> {
        (key == KEY).then(|| {
            json!({
                "type": "array",
                "items": "{name, health?: http://127.0.0.1:port/path, port?, process?, task?: scheduled task name}",
                "maxItems": MAX_SERVICES,
                "default": [],
                "about": "The background services of this PC shown on the Health page: whether each is up, what it uses and, for a scheduled job, when it last ran. A value replaces the whole list.",
            })
        })
    }

    fn staged_parts(&self, _key: &str) -> &'static [StagedPart] {
        &[]
    }

    fn read(&self, _tx: &Transaction<'_>, _key: &str) -> Value {
        json!(load(&self.dir).0)
    }

    fn apply(
        &self,
        _tx: &Transaction<'_>,
        _key: &str,
        value: &Value,
    ) -> Result<(Value, Value), String> {
        self.put(value, true)
    }

    fn check_approved(
        &self,
        _tx: &Transaction<'_>,
        _key: &str,
        value: &Value,
    ) -> Result<(Value, Value), String> {
        self.put(value, false)
    }

    fn restore(&self, _tx: &Transaction<'_>, _key: &str, value: &Value) -> Result<(), String> {
        self.put(value, true).map(|_| ())
    }

    fn changed_event(&self, _key: &str) -> AppEvent {
        AppEvent::new("local_services")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_list_is_checked_saved_and_looked_at() {
        for (bad, part) in [
            (json!([{"name": "a"}]), "give a health URL"),
            (
                json!([{"name": "a", "health": "http://10.0.0.1/"}]),
                "on this PC",
            ),
            (
                json!([{"name": "a", "health": "http://127.0.0.1@evil/"}]),
                "on this PC",
            ),
            (
                json!([{"name": "a", "health": "https://127.0.0.1/"}]),
                "on this PC",
            ),
            (json!([{"name": "a", "task": "back*"}]), "wildcards"),
            (
                json!([{"name": "a", "run": "x.exe", "port": 1}]),
                "unknown field",
            ),
        ] {
            let why = parse(&bad).unwrap_err();
            assert!(why.contains(part), "{bad}: {why}");
        }
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(load(dir.path()), (Vec::new(), None));
        // Nothing listens on port 9 here, and no such task exists.
        let list = parse(&json!([
            {"name": "gone", "health": "http://127.0.0.1:9/health"},
            {"name": "job", "task": "helm-test-no-such-task"},
        ]))
        .unwrap();
        save(dir.path(), &list).unwrap();
        assert_eq!(load(dir.path()).0, list);
        #[cfg(windows)]
        {
            let looks = probe(&list).unwrap();
            assert_eq!(looks[0]["up"], json!(false), "{looks}");
            assert_eq!(
                looks[1]["detail"],
                json!("no scheduled task of that name"),
                "{looks}"
            );
        }
    }
}
