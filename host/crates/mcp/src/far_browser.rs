//! The browser on the PC the user is at.
//!
//! A chat runs on one PC while its user may be typing from another. The browser server is run by
//! the chat's worker on the chat's own PC; this module lets one call of it run on the other PC
//! instead, over the device link, so the tabs open in front of the user.
//!
//! Two halves, both here:
//!
//! - **The chat's PC:** the worker-only tool [`TOOL`]. It picks the PC (a named one, else the one
//!   the user last typed from), asks it through `devices_browser`, and saves the files the answer
//!   brings, so the paths it names are paths of this PC.
//! - **The PC the user is at:** the op [`RUN_OP`]. It runs that PC's own browser server, under
//!   that PC's own switches for the asking person, with one process for each asking chat.
//!
//! A slow call is never a reason to end the process, which would close the user's tabs: the far
//! side says it is still running and is asked again.

use crate::config::McpStore;
use crate::presets::BROKER_PRESET_ID;
use crate::probe;
use crate::types::{ResolvedServer, TransportKind};
use base64::Engine as _;
use helm_core::db::Database;
use helm_hosttools::{Condition, HostToolRegistry, ToolCtx, ToolError, ToolResult, ToolSpec};
use helm_ipc::{ApiError, OpCtx};
use rusqlite::OptionalExtension;
use serde::Deserialize;
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

/// The worker's tool on the chat's PC. Never listed to an agent.
pub const TOOL: &str = "app_browser_far";
/// The op the device link runs on the PC the user is at.
pub const RUN_OP: &str = "mcp_browser_run";

/// Starting the program and greeting it. With [`SLICE`] this stays under the link's 30 seconds.
const START: Duration = Duration::from_secs(10);
/// How long one request waits before the far side says "still running".
const SLICE: Duration = Duration::from_secs(14);
/// How long the chat's PC keeps asking after a call that is still running.
const PATIENCE: Duration = Duration::from_secs(100);
/// A process nobody has used for this long is ended.
const IDLE: Duration = Duration::from_secs(30 * 60);
/// How often the unused ones are looked for.
const SWEEP: Duration = Duration::from_secs(60);
/// The most the files of one answer may weigh together; base64 and the text must fit one frame.
const FILE_BYTES: u64 = 450 * 1024;
/// The most one answer may weigh.
const ANSWER_BYTES: usize = 690 * 1024;
/// How long saved copies are kept.
const KEEP_FILES: Duration = Duration::from_secs(24 * 60 * 60);

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

#[derive(Default)]
struct Answers {
    got: HashMap<i64, Value>,
    ended: bool,
}

/// One browser server process, for one chat of another PC.
struct Session {
    child: Mutex<Option<Child>>,
    stdin: Mutex<Option<ChildStdin>>,
    answers: Arc<(Mutex<Answers>, Condvar)>,
    next: AtomicI64,
    used: Mutex<Instant>,
    /// What it was started with: a changed set-up starts a new one.
    started_as: StartedAs,
}

impl Session {
    fn start(server: &ResolvedServer) -> Result<Self, String> {
        let program = server
            .command
            .as_deref()
            .ok_or("The browser server there has no program.")?;
        let node =
            helm_workers::node::resolve_node(&helm_workers::node::NodeLookup::from_env()).ok();
        let path_var = std::env::var_os("PATH").unwrap_or_default();
        let (exe, args) = probe::plan_spawn(
            program,
            &server.args,
            &path_var,
            node.as_ref().map(|n| n.path.as_path()),
            cfg!(windows),
        )?;
        let mut cmd = Command::new(exe);
        cmd.args(args)
            .envs(&server.env)
            .current_dir(std::env::temp_dir())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        for k in probe::STRIPPED_ENV {
            cmd.env_remove(k);
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("The browser server there could not be started: {e}."))?;
        let answers: Arc<(Mutex<Answers>, Condvar)> = Arc::default();
        let sink = answers.clone();
        let out = child.stdout.take();
        std::thread::spawn(move || {
            if let Some(out) = out {
                for line in BufReader::new(out).lines().map_while(Result::ok) {
                    let Ok(v) = serde_json::from_str::<Value>(line.trim()) else {
                        continue;
                    };
                    // An answer, not a request of the server's own.
                    if let Some(id) = v["id"].as_i64().filter(|_| v.get("method").is_none()) {
                        lock(&sink.0).got.insert(id, v);
                        sink.1.notify_all();
                    }
                }
            }
            lock(&sink.0).ended = true;
            sink.1.notify_all();
        });
        let session = Session {
            stdin: Mutex::new(child.stdin.take()),
            child: Mutex::new(Some(child)),
            answers,
            // 1 is the greeting's.
            next: AtomicI64::new(2),
            used: Mutex::new(Instant::now()),
            started_as: StartedAs::of(server),
        };
        session.send(&probe::init_request())?;
        match session.wait(1, START)? {
            Some(_) => {}
            None => return Err("The browser server there did not start in time.".into()),
        }
        session.send(&probe::initialized_note())?;
        Ok(session)
    }

    fn send(&self, v: &Value) -> Result<(), String> {
        let mut stdin = lock(&self.stdin);
        let w = stdin.as_mut().ok_or("The browser server there stopped.")?;
        writeln!(w, "{v}")
            .and_then(|_| w.flush())
            .map_err(|_| "The browser server there stopped.".to_owned())
    }

    fn call(&self, tool: &str, arguments: &Value) -> Result<i64, String> {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        self.send(&json!({
            "jsonrpc": "2.0", "id": id, "method": "tools/call",
            "params": { "name": tool, "arguments": arguments }
        }))?;
        Ok(id)
    }

    /// The result of request `id`; `None` while it is still running.
    fn wait(&self, id: i64, for_: Duration) -> Result<Option<Value>, String> {
        let (m, c) = &*self.answers;
        let (mut a, _) = c
            .wait_timeout_while(lock(m), for_, |a| !a.ended && !a.got.contains_key(&id))
            .unwrap_or_else(|p| p.into_inner());
        *lock(&self.used) = Instant::now();
        match a.got.remove(&id) {
            Some(v) => match v.get("error") {
                Some(e) => Err(e["message"]
                    .as_str()
                    .unwrap_or("The browser server there refused the call.")
                    .to_owned()),
                None => Ok(Some(v["result"].clone())),
            },
            None if a.ended => Err("The browser server there stopped.".into()),
            None => Ok(None),
        }
    }

    fn ended(&self) -> bool {
        lock(&self.answers.0).ended
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        // Closing its input lets the server give the user's tabs back before it goes.
        lock(&self.stdin).take();
        if let Some(mut child) = lock(&self.child).take() {
            std::thread::spawn(move || {
                for _ in 0..50 {
                    if matches!(child.try_wait(), Ok(Some(_))) {
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
                let _ = child.kill();
                let _ = child.wait();
            });
        }
    }
}

/// The set-up a process was started with. Its list of clickable sites is kept apart: a site added
/// since is read from the list's file while the process runs, so only a removed one needs a new
/// process.
#[derive(Clone, Debug, PartialEq)]
struct StartedAs {
    rest: String,
    sites: std::collections::BTreeSet<String>,
}

impl StartedAs {
    fn of(server: &ResolvedServer) -> Self {
        let mut env = server.env.clone();
        let sites = env
            .remove(crate::server_change::SITES_ENV)
            .unwrap_or_default()
            .split(',')
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .collect();
        Self {
            rest: format!("{:?}{:?}{env:?}", server.command, server.args),
            sites,
        }
    }

    /// Whether a process started this way still serves the set-up `now`.
    fn serves(&self, now: &Self) -> bool {
        self.rest == now.rest && self.sites.is_subset(&now.sites)
    }
}

type Sessions = Mutex<HashMap<String, Arc<Session>>>;

/// The processes running for chats of other PCs, by asking PC and chat.
#[derive(Default)]
pub struct FarBrowsers {
    sessions: Arc<Sessions>,
    sweeper: OnceLock<()>,
}

/// End what stopped by itself or went unused.
fn sweep(all: &mut HashMap<String, Arc<Session>>) {
    all.retain(|_, s| !s.ended() && lock(&s.used).elapsed() < IDLE);
}

impl FarBrowsers {
    fn session(&self, key: &str, server: &ResolvedServer) -> Result<Arc<Session>, String> {
        let started_as = StartedAs::of(server);
        {
            let mut all = lock(&self.sessions);
            sweep(&mut all);
            if let Some(s) = all.get(key).filter(|s| s.started_as.serves(&started_as)) {
                return Ok(s.clone());
            }
        }
        let s = Session::start(server)?;
        let s = Arc::new(s);
        // Another call of this chat may have started one meanwhile: replacing it would close
        // the tabs it just opened.
        let mut all = lock(&self.sessions);
        if let Some(first) = all
            .get(key)
            .filter(|x| x.started_as.serves(&s.started_as) && !x.ended())
        {
            return Ok(first.clone());
        }
        all.insert(key.to_owned(), s.clone());
        // No further call may ever come, so the unused ones are not left to the next one.
        self.sweeper.get_or_init(|| {
            let sessions = Arc::downgrade(&self.sessions);
            std::thread::spawn(move || loop {
                std::thread::sleep(SWEEP);
                let Some(sessions) = sessions.upgrade() else {
                    return;
                };
                sweep(&mut lock(&sessions));
            });
        });
        Ok(s)
    }

    fn running(&self, key: &str) -> Option<Arc<Session>> {
        lock(&self.sessions).get(key).cloned()
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RunArgs {
    /// The asking PC and its chat.
    key: String,
    /// The hub person asking, as the hub stamped it.
    person: String,
    #[serde(default)]
    tool: Option<String>,
    #[serde(default)]
    arguments: Option<Value>,
    /// The id of a call that was still running.
    #[serde(default)]
    wait: Option<i64>,
}

/// This PC's browser server as `person`'s chats here would have it, or why they would not.
fn server_for(ctx: &OpCtx, person: &str) -> Result<ResolvedServer, String> {
    let db = ctx
        .services
        .get::<Database>()
        .ok_or("That PC is not ready.")?;
    let store = ctx
        .services
        .get::<McpStore>()
        .ok_or("That PC is not ready.")?;
    if !crate::repo_gate::all_on(&db) {
        return Err("MCP servers are switched off on that PC.".into());
    }
    let profile = db
        .snapshot(|tx| {
            let found = tx
                .query_row(
                    "SELECT id, COALESCE(is_home, 0) FROM profiles WHERE hub_person_id = ?1",
                    [person],
                    |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)? != 0)),
                )
                .optional()?;
            Ok::<_, rusqlite::Error>(found.map(|(id, home)| {
                let on = crate::settings_key::allowed(tx, Some(&id));
                (id, home, on)
            }))
        })
        .map_err(|_| "That PC is not ready.".to_owned())?;
    let Some((profile, home, on)) = profile else {
        return Err("Nobody on that PC is linked to this chat's person.".into());
    };
    if !on {
        return Err("The browser is not switched on for this person's chats on that PC.".into());
    }
    let (_, servers) = store
        .resolve_enabled_in(
            &|k| std::env::var(k).ok(),
            Some(person),
            false,
            !home,
            Some(&profile),
        )
        .map_err(|_| "That PC could not read its MCP servers.".to_owned())?;
    let server = servers
        .into_iter()
        .find(|s| {
            s.transport == TransportKind::Stdio
                && (s.preset.as_deref() == Some(BROKER_PRESET_ID)
                    || (s.preset.is_none() && s.id == BROKER_PRESET_ID))
        })
        .ok_or("The browser server is not set up on that PC.")?;
    match &server.error {
        Some(why) => Err(why.clone()),
        None => Ok(server),
    }
}

/// Where the browser server keeps the files it saves.
fn files_root(env: &std::collections::BTreeMap<String, String>) -> Option<PathBuf> {
    const KEY: &str = "BROKER_ARTIFACTS_ROOT";
    if let Some(set) = env.get(KEY).cloned().or_else(|| std::env::var(KEY).ok()) {
        return Some(PathBuf::from(set));
    }
    let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })?;
    let data = if cfg!(windows) {
        Path::new(&home).join("AppData").join("Local")
    } else {
        Path::new(&home).join(".local").join("share")
    };
    Some(data.join("browser-broker").join("artefacts"))
}

/// Every string under a key `path`, in `v` and in any JSON text block inside it.
fn named_paths(v: &Value, out: &mut Vec<String>) {
    match v {
        Value::Object(m) => {
            for (k, x) in m {
                match x.as_str() {
                    Some(s) if k == "path" => out.push(s.to_owned()),
                    Some(s) if k == "text" => {
                        if let Ok(inner) = serde_json::from_str::<Value>(s) {
                            named_paths(&inner, out);
                        }
                    }
                    _ => named_paths(x, out),
                }
            }
        }
        Value::Array(a) => a.iter().for_each(|x| named_paths(x, out)),
        _ => {}
    }
}

/// The files `result` names that lie under `root`, as `{path, name, data}`, or `{path, at}` for
/// one too large to bring. Nothing outside `root` is ever read.
fn files_of(result: &Value, root: &Path) -> Vec<Value> {
    let Ok(root) = root.canonicalize() else {
        return Vec::new();
    };
    let mut named = Vec::new();
    named_paths(result, &mut named);
    named.sort();
    named.dedup();
    let mut left = FILE_BYTES;
    let mut out = Vec::new();
    for path in named {
        let p = Path::new(&path);
        let full = if p.is_absolute() {
            p.to_path_buf()
        } else {
            root.join(p)
        };
        let Ok(full) = full.canonicalize() else {
            continue;
        };
        if !full.starts_with(&root) || !full.is_file() {
            continue;
        }
        let name = full
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let size = full.metadata().map(|m| m.len()).unwrap_or(u64::MAX);
        match (size <= left).then(|| std::fs::read(&full)) {
            Some(Ok(bytes)) => {
                left -= size;
                out.push(json!({
                    "path": path,
                    "name": name,
                    "data": base64::engine::general_purpose::STANDARD.encode(bytes),
                }));
            }
            _ => out.push(json!({ "path": path, "at": full.to_string_lossy() })),
        }
    }
    out
}

fn scrub_all(v: &mut Value, secrets: &[String]) {
    match v {
        Value::String(s) => *s = probe::scrub(s, secrets),
        Value::Array(a) => a.iter_mut().for_each(|x| scrub_all(x, secrets)),
        Value::Object(m) => m.values_mut().for_each(|x| scrub_all(x, secrets)),
        _ => {}
    }
}

/// [`RUN_OP`]: one call of this PC's browser server for a chat of another PC. Answers
/// `{unavailable}` when nothing was run, `{failed}` when it may have run, `{pending}` while it
/// runs, else `{result, files, ownBrowsers}`.
pub(crate) fn run(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    let a: RunArgs = serde_json::from_value(args).map_err(|e| ApiError::bad_args(e.to_string()))?;
    let pool = ctx
        .services
        .get::<FarBrowsers>()
        .ok_or_else(|| ApiError::new("refused", "That PC is not ready."))?;
    // Asked first, every time: a switch turned off stops a call that is still running too.
    let server = match server_for(ctx, &a.person) {
        Ok(s) => s,
        Err(why) => return Ok(json!({ "unavailable": why })),
    };
    let key = format!("{}/{}", a.key, a.person);
    let (session, id) = match (a.wait, &a.tool) {
        (Some(id), _) => match pool.running(&key) {
            Some(s) => (s, id),
            None => return Ok(json!({ "failed": "The browser server there stopped." })),
        },
        (None, Some(tool)) if tool.starts_with("browser_") => {
            let mut arguments = a.arguments.unwrap_or_else(|| json!({}));
            if let Some(o) = arguments.as_object_mut() {
                // Only an Approve card of that PC's own may carry one.
                o.remove("owner_grant");
                o.remove("ownerGrant");
            }
            let session = match pool.session(&key, &server) {
                Ok(s) => s,
                Err(why) => {
                    return Ok(json!({ "unavailable": probe::scrub(&why, &server.secrets) }))
                }
            };
            match session.call(tool, &arguments) {
                Ok(id) => (session, id),
                Err(why) => return Ok(json!({ "failed": why })),
            }
        }
        _ => return Err(ApiError::bad_args("Name a browser tool.")),
    };
    let result = match session.wait(id, SLICE) {
        Ok(Some(r)) => r,
        Ok(None) => return Ok(json!({ "pending": id })),
        Err(why) => return Ok(json!({ "failed": probe::scrub(&why, &server.secrets) })),
    };
    let files = files_root(&server.env)
        .map(|root| files_of(&result, &root))
        .unwrap_or_default();
    let mut result = result;
    scrub_all(&mut result, &server.secrets);
    let mut out = Map::new();
    out.insert("result".into(), result);
    out.insert("files".into(), Value::Array(files));
    if let Some(own) = server.env.get("BROKER_ATTACHED_BROWSERS") {
        out.insert("ownBrowsers".into(), json!(own));
    }
    let mut out = Value::Object(out);
    if out.to_string().len() > ANSWER_BYTES {
        out["files"] = json!([]);
    }
    if out.to_string().len() > ANSWER_BYTES {
        return Ok(json!({ "failed": "The answer was too large to bring across." }));
    }
    Ok(out)
}

/// Save the files an answer brought under `dir` and name the copies in its text.
fn bring_home(result: &mut Value, files: &[Value], dir: &Path, pc: &str) -> Vec<String> {
    let mut notes = Vec::new();
    let mut renamed = Vec::new();
    for f in files {
        let Some(there) = f["path"].as_str() else {
            continue;
        };
        if let Some(at) = f["at"].as_str() {
            notes.push(format!(
                "A file was too large to copy and stays on {pc} at {at}. For a page read, ask again with inline: true."
            ));
            continue;
        }
        let saved = (|| {
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(f["data"].as_str()?)
                .ok()?;
            // A plain name in a folder of its own: nothing the other PC says picks the place.
            let name = Path::new(f["name"].as_str()?).file_name()?.to_owned();
            let folder = dir.join(uuid::Uuid::new_v4().simple().to_string());
            std::fs::create_dir_all(&folder).ok()?;
            let here = folder.join(name);
            std::fs::write(&here, bytes).ok()?;
            Some(here.to_string_lossy().into_owned())
        })();
        if let Some(here) = saved {
            renamed.push((there.to_owned(), here));
        }
    }
    if !renamed.is_empty() {
        rename_paths(result, &renamed);
    }
    notes
}

fn rename_paths(v: &mut Value, renamed: &[(String, String)]) {
    match v {
        Value::Object(m) => {
            for (k, x) in m.iter_mut() {
                match x {
                    Value::String(s) if k == "path" => {
                        if let Some((_, here)) = renamed.iter().find(|(there, _)| there == s) {
                            *s = here.clone();
                        }
                    }
                    Value::String(s) if k == "text" => {
                        if let Ok(mut inner) = serde_json::from_str::<Value>(s) {
                            rename_paths(&mut inner, renamed);
                            *s = inner.to_string();
                        }
                    }
                    _ => rename_paths(x, renamed),
                }
            }
        }
        Value::Array(a) => a.iter_mut().for_each(|x| rename_paths(x, renamed)),
        _ => {}
    }
}

fn prune(dir: &Path) {
    for old in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let age = old.metadata().and_then(|m| m.modified()).ok();
        if age.and_then(|t| t.elapsed().ok()) > Some(KEEP_FILES) {
            let _ = std::fs::remove_dir_all(old.path());
        }
    }
}

/// Once the other PC has said the call runs, nothing it or the link says later means it did not.
fn after_start(mut answer: Value) -> Value {
    if let Some(why) = answer.get_mut("unavailable").map(Value::take) {
        answer = json!({ "failed": why });
    }
    answer
}

/// [`TOOL`]: `{tool, arguments, pc?, device?}`. Answers `{local: true}` when the call belongs on
/// this PC, else `{pc: {uid, name}, …}` with `result`, `unavailable` (nothing ran) or `failed`.
async fn far(ctx: ToolCtx, a: Value) -> ToolResult {
    let tool = a["tool"]
        .as_str()
        .filter(|t| t.starts_with("browser_"))
        .ok_or_else(|| ToolError::refused("Name a browser tool."))?;
    let named = a["pc"].as_str().map(str::trim).filter(|s| !s.is_empty());
    let mut ask = json!({
        "chatId": ctx.caller_chat_id,
        "person": crate::lines::chat_person(&ctx.services, &ctx.caller_chat_id).person,
        "args": { "tool": tool, "arguments": a["arguments"] },
    });
    if let Some(uid) = a["device"].as_str() {
        ask["device"] = json!(uid);
    } else {
        match named {
            Some("here") => return Ok(json!({ "local": true })),
            Some(name) => ask["name"] = json!(name),
            // The PC the user last typed to this chat from is the one they are at. A phone is
            // not a PC, and neither is a schedule: those leave the chat's own.
            None => {
                let there = ctx
                    .op("devices_typed_on", json!({"chatId": ctx.caller_chat_id}))
                    .await
                    .unwrap_or(Value::Null);
                if there.is_null() {
                    return Ok(json!({ "local": true }));
                }
                ask["device"] = there["deviceUid"].clone();
            }
        }
    }
    let until = Instant::now() + PATIENCE;
    let mut started: Option<Value> = None;
    loop {
        // The op fails only before it sends anything: no such PC, no hub.
        let out = match ctx.op("devices_browser", ask.clone()).await {
            Ok(out) => out,
            Err(e) => {
                if let Some(pc) = started {
                    return Ok(json!({ "pc": pc, "failed": e.public }));
                }
                let name = named.unwrap_or("the other PC");
                return Ok(json!({ "pc": { "name": name }, "unavailable": e.public }));
            }
        };
        if out.is_null() {
            return Ok(json!({ "local": true }));
        }
        let pc = out["pc"].clone();
        let mut answer = out["answer"].clone();
        if let Some(id) = answer["pending"].as_i64() {
            if Instant::now() >= until {
                return Ok(json!({ "pc": pc, "failed": "It is still running there." }));
            }
            ask["device"] = pc["uid"].clone();
            ask["args"] = json!({ "wait": id });
            started = Some(pc);
            continue;
        }
        if started.is_some() {
            answer = after_start(answer);
        }
        if let Some(mut result) = answer.get_mut("result").map(Value::take) {
            let dir = std::env::temp_dir().join("helm-browser");
            prune(&dir);
            let files = answer["files"].as_array().cloned().unwrap_or_default();
            let name = pc["name"].as_str().unwrap_or("the other PC").to_owned();
            let notes = bring_home(&mut result, &files, &dir, &name);
            return Ok(json!({
                "pc": pc,
                "result": result,
                "notes": notes,
                "ownBrowsers": answer["ownBrowsers"],
            }));
        }
        answer["pc"] = pc;
        return Ok(answer);
    }
}

pub(crate) fn register_host_tools(r: &mut HostToolRegistry) {
    r.async_tool(
        ToolSpec::write(
            TOOL,
            "Worker-only: runs one browser call on the PC the user is at. Chats and agents never see this tool.",
            json!({
                "type": "object",
                "properties": {
                    "tool": {"type": "string"},
                    "arguments": {"type": "object"},
                    "pc": {"type": "string"},
                    "device": {"type": "string"}
                },
                "required": ["tool", "arguments"],
                "additionalProperties": false
            }),
        )
        .when(Condition::Worker)
        .large()
        .timeout_ms(130_000),
        far,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_running_browser_is_replaced_for_a_removed_site_and_not_for_an_added_one() {
        let started = |args: &[&str], sites: &str| StartedAs {
            rest: format!("{args:?}"),
            sites: sites.split_whitespace().map(str::to_owned).collect(),
        };
        let running = started(&["a"], "a.example b.example");
        for (args, sites, serves) in [
            ("a", "a.example b.example", true),
            ("a", "a.example b.example c.example", true),
            ("a", "a.example", false),
            ("other", "a.example b.example", false),
        ] {
            assert_eq!(
                running.serves(&started(&[args], sites)),
                serves,
                "{args} {sites}"
            );
        }
    }

    #[test]
    fn a_call_that_began_there_is_never_reported_as_not_run() {
        assert_eq!(
            after_start(json!({"unavailable": "It went offline."})),
            json!({"failed": "It went offline."})
        );
        let done = json!({"result": {"content": []}});
        assert_eq!(after_start(done.clone()), done);
    }

    #[test]
    fn only_files_of_the_browser_folder_cross_and_arrive_under_new_names() {
        let tmp = tempfile::tempdir().expect("a folder");
        let root = tmp.path().join("artefacts");
        std::fs::create_dir_all(root.join("a")).expect("folders");
        std::fs::write(root.join("a/shot.png"), b"picture").expect("a picture");
        std::fs::write(root.join("big.bin"), vec![0u8; FILE_BYTES as usize + 1]).expect("big");
        std::fs::write(tmp.path().join("outside.txt"), b"private").expect("outside");
        let outside = tmp
            .path()
            .join("outside.txt")
            .to_string_lossy()
            .into_owned();
        let text = json!({"value": {
            "capture": {"path": "a/shot.png"},
            "download": {"path": "big.bin"},
            "other": [{"path": "../outside.txt"}, {"path": outside}],
        }});
        let mut result = json!({"content": [{"type": "text", "text": text.to_string()}]});

        let files = files_of(&result, &root);
        assert_eq!(
            files.iter().map(|f| f["path"].as_str()).collect::<Vec<_>>(),
            [Some("a/shot.png"), Some("big.bin")]
        );
        assert!(files[1]["data"].is_null() && files[1]["at"].is_string());

        let saved = tmp.path().join("saved");
        let notes = bring_home(&mut result, &files, &saved, "Laptop");
        assert_eq!(notes.len(), 1);
        let back: Value =
            serde_json::from_str(result["content"][0]["text"].as_str().expect("text"))
                .expect("JSON");
        let here = PathBuf::from(back["value"]["capture"]["path"].as_str().expect("a path"));
        assert!(here.starts_with(&saved));
        assert_eq!(std::fs::read(here).expect("the copy"), b"picture");
    }
}
