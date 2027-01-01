//! Who does the translating, and how a job finds its model.
//!
//! Messages are put into Spanish by a local model server set up in Helm, reached on this computer.
//! What belongs to one chat (a word or a selection looked up in it, what the reader types into it)
//! goes to that chat's own model, which reads the chat anyway: the same local server, or Claude,
//! through the unmodified `claude` program and the reader's own sign-in. A job says which of the two
//! it is for, and the helper refuses one that does not. The offline translator answers a card first
//! and stands in when no model can be asked: a small engine on the processor, whose files
//! [`super::offline`] downloads once; it sends nothing anywhere.
//!
//! [`Translator`] is the seam the rest of the part works through. [`HelperTranslator`] runs the
//! translate helper through the chat runtime's spawner. [`FixtureTranslator`] answers from a
//! file and is only built into debug builds, for checks that must not need a model.

use super::offline::OfflineFiles;
use super::types::EsOffline;
use helm_chats::{
    local::LocalModels, summary::pick_summary_model, types::LocalModelInfo, ChatRuntime,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// The sentence for a message that stays in English because no model can be asked.
pub const NO_LOCAL_MODEL: &str = "No local model is reachable, so this stays in English.";

pub trait Translator: Send + Sync {
    /// Choose the local model for a job and answer the fields that send the job there: `model`,
    /// `localBaseUrl`, `localKey` and the window sizes. `preferred` is the model the reader chose,
    /// when they chose one. An `Err` is a plain sentence for the reader.
    fn route(&self, preferred: Option<&str>) -> Result<Value, String>;

    /// The way to a chat's own model: on a local server when the chat has a `provider`, else Claude,
    /// which is marked `claude` and has no address.
    fn route_chat(&self, provider: Option<&str>, model: Option<&str>) -> Result<Value, String>;

    /// Run one translate job and answer the helper's JSON line. An `Err` is a plain sentence.
    fn run(&self, job: &Value) -> Result<Value, String>;

    /// How many requests the server of this route can take now without anything waiting on them:
    /// its idle slots, none while something is queued. `None` when the server does not say.
    fn free_slots(&self, _route: &Value) -> Option<usize> {
        None
    }

    /// Whether the server of this route answers at all, where it does not say what it is doing.
    fn reachable(&self, _route: &Value) -> bool {
        true
    }

    /// The offline translator, where there is one.
    fn offline(&self) -> Option<&dyn Offline> {
        None
    }
}

/// The offline translator: rough, quick, and there when no local model is.
pub trait Offline: Send + Sync {
    /// Whether it can be asked now.
    fn ready(&self) -> bool;

    /// Put a text into `to` (`en` or `es`), its placeholders and Markdown kept. With `mark`, a part
    /// of the text, the answer also carries its `meaning` and the text with it `marked`.
    fn translate(&self, text: &str, to: &str, mark: Option<&str>) -> Result<Value, String>;

    /// Where its download stands.
    fn state(&self) -> EsOffline;

    /// Download it if it is not here; `again` asks past a download that just failed.
    fn fetch(&self, again: bool);

    /// Have `told` called whenever [`state`](Self::state) moved.
    fn on_change(&self, told: Arc<dyn Fn() + Send + Sync>);
}

/// Reads the live part of a server's `/metrics` answer: `parallel` slots, what each is doing, and
/// the requests `queued` or `waiting` their turn.
pub fn free_slots(metrics: &Value) -> Option<usize> {
    let live = metrics.get("live")?;
    if live.get("parallel")?.as_u64()? == 0 {
        return None;
    }
    let slots = live.get("slots")?.as_array()?;
    if slots.is_empty() {
        return None;
    }
    let held = ["queued", "waiting"]
        .iter()
        .any(|k| live.get(k).and_then(Value::as_u64).unwrap_or(0) > 0);
    let idle = slots.iter().filter(|s| s["state"] == "idle").count();
    Some(if held { 0 } else { idle })
}

/// The local model a job goes to: the reader's own choice while it can be used, else the one that is
/// loaded. What is loaded is known for two minutes after a server was asked. Past that every model
/// looks alike, and a job sent to one that is not loaded takes the card from the one that is, or
/// waits on it until it times out: so then the servers are asked first.
pub(super) fn choose_model(
    lm: &dyn LocalModels,
    preferred: Option<&str>,
) -> Option<LocalModelInfo> {
    let pick = |catalogue: &[LocalModelInfo]| {
        let usable = |m: &&LocalModelInfo| m.loaded == Some(true) || m.reachable || m.startable;
        preferred
            .and_then(|id| catalogue.iter().find(|m| m.id == id).filter(usable))
            .or_else(|| pick_summary_model(catalogue))
            .cloned()
    };
    pick(&lm.catalogue(false))
        .filter(|m| m.loaded == Some(true))
        .or_else(|| pick(&lm.checked_catalogue()))
}

/// Runs the translate helper against a local model server, or the offline translator in it.
pub struct HelperTranslator {
    rt: ChatRuntime,
    offline: Option<HelperOffline>,
}

/// The way to `model` on a local server. A refusal (the graphics-card hold, a server that is off) is
/// a sentence for the reader.
fn local_route(lm: &dyn LocalModels, server_id: &str, model: &str) -> Result<Value, String> {
    let server = lm.server(server_id, model, None)?;
    let mut route = json!({
        "model": model,
        "localBaseUrl": server.base_url,
        "localKey": server.key,
    });
    if let Some(n) = server.context_tokens {
        route["localContextTokens"] = json!(n);
    }
    if let Some(n) = server.max_output_tokens {
        route["localMaxOutputTokens"] = json!(n);
    }
    Ok(route)
}

/// The way to Claude for a chat on `model`. A few lines need none of the long context a model may be
/// picked with.
pub(super) fn claude_route(model: Option<&str>) -> Value {
    let model = model
        .map(|m| m.trim().trim_end_matches("[1m]"))
        .filter(|m| !m.is_empty())
        .unwrap_or("default");
    json!({ "claude": true, "model": model })
}

/// Whether a job or a route is for Claude.
pub(super) fn is_claude(job: &Value) -> bool {
    job["claude"] == json!(true)
}

impl HelperTranslator {
    /// `profile_dir` is where the offline translator keeps its files; without one there is none.
    pub fn new(rt: ChatRuntime, profile_dir: Option<&Path>) -> Self {
        let offline = profile_dir.map(|dir| HelperOffline {
            rt: rt.clone(),
            files: OfflineFiles::new(dir),
            short: Mutex::new(()),
            long: Mutex::new(()),
        });
        Self { rt, offline }
    }
}

/// A text the offline translator does in about a second, in bytes.
const SHORT: usize = 2_500;

struct HelperOffline {
    rt: ChatRuntime,
    files: Arc<OfflineFiles>,
    /// One short text and one long one at a time: each run takes a processor and some 400 MB for a
    /// moment, and a card does not wait behind a long message.
    short: Mutex<()>,
    long: Mutex<()>,
}

impl Offline for HelperOffline {
    fn ready(&self) -> bool {
        self.files.ready()
    }

    fn translate(&self, text: &str, to: &str, mark: Option<&str>) -> Result<Value, String> {
        let long = text.len() > SHORT;
        let lane = if long { &self.long } else { &self.short };
        let _one = lane.lock().unwrap_or_else(|p| p.into_inner());
        let mut job = json!({
            "task": "offline",
            "text": text,
            "to": to,
            "mark": mark,
            "dir": self.files.dir(),
        });
        // Somebody waits on a short one: a run that is stuck does not hold them for long.
        if !long {
            job["wholeMs"] = json!(10_000);
        }
        answer_of(self.rt.spawner().run_translate(&job)?)
    }

    fn state(&self) -> EsOffline {
        self.files.state()
    }

    fn fetch(&self, again: bool) {
        self.files.fetch(again);
    }

    fn on_change(&self, told: Arc<dyn Fn() + Send + Sync>) {
        self.files.on_change(told);
    }
}

/// A helper's answer, or the sentence it failed with.
fn answer_of(out: Value) -> Result<Value, String> {
    match out.get("error").and_then(Value::as_str) {
        Some(e) => Err(e.to_owned()),
        None => Ok(out),
    }
}

impl Translator for HelperTranslator {
    fn route(&self, preferred: Option<&str>) -> Result<Value, String> {
        let lm = self.rt.local_models().ok_or(NO_LOCAL_MODEL)?;
        let chosen = choose_model(&*lm, preferred).ok_or(NO_LOCAL_MODEL)?;
        let (server_id, model) = helm_chats::local::split(&chosen.id)
            .ok_or("The local model list gave a name Helm cannot read.")?;
        local_route(&*lm, server_id, model)
    }

    fn route_chat(&self, provider: Option<&str>, model: Option<&str>) -> Result<Value, String> {
        let Some(server_id) = provider else {
            return Ok(claude_route(model));
        };
        let lm = self.rt.local_models().ok_or(NO_LOCAL_MODEL)?;
        local_route(&*lm, server_id, model.ok_or(NO_LOCAL_MODEL)?)
    }

    fn run(&self, job: &Value) -> Result<Value, String> {
        // The helper refuses it too; a job that lost its address never ends up somewhere else.
        let local = job
            .get("localBaseUrl")
            .and_then(Value::as_str)
            .is_some_and(|u| !u.trim().is_empty());
        if local == is_claude(job) {
            return Err("The translation does not say which model it is for.".into());
        }
        answer_of(self.rt.spawner().run_translate(job)?)
    }

    fn offline(&self) -> Option<&dyn Offline> {
        self.offline.as_ref().map(|o| o as &dyn Offline)
    }

    fn free_slots(&self, route: &Value) -> Option<usize> {
        // The address the job would go to, from the model server's own settings.
        let base = route.get("localBaseUrl")?.as_str()?.trim_end_matches('/');
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .proxy(None)
            .max_redirects(0)
            .timeout_global(Some(std::time::Duration::from_millis(1_500)))
            .user_agent("helm-spanish")
            .build()
            .new_agent();
        let mut request = agent.get(format!("{base}/metrics"));
        if let Some(key) = route["localKey"].as_str().filter(|k| !k.is_empty()) {
            request = request.header("Authorization", format!("Bearer {key}"));
        }
        let text = request
            .call()
            .ok()?
            .body_mut()
            .with_config()
            .limit(1024 * 1024)
            .read_to_string()
            .ok()?;
        free_slots(&serde_json::from_str(&text).ok()?)
    }

    fn reachable(&self, route: &Value) -> bool {
        use std::net::ToSocketAddrs;
        let address = route["localBaseUrl"].as_str().unwrap_or("");
        let host = address.trim_start_matches("http://").trim_end_matches('/');
        let host = host.split('/').next().unwrap_or(host);
        host.to_socket_addrs().is_ok_and(|mut all| {
            all.any(|a| {
                std::net::TcpStream::connect_timeout(&a, std::time::Duration::from_millis(500))
                    .is_ok()
            })
        })
    }
}

/// Nothing to translate with: a build or a test with no chat runtime.
pub struct NoTranslator;

impl Translator for NoTranslator {
    fn route(&self, _preferred: Option<&str>) -> Result<Value, String> {
        Err(NO_LOCAL_MODEL.into())
    }

    fn route_chat(&self, _provider: Option<&str>, _model: Option<&str>) -> Result<Value, String> {
        Err(NO_LOCAL_MODEL.into())
    }

    fn run(&self, _job: &Value) -> Result<Value, String> {
        Err("Helm cannot translate here.".into())
    }
}

#[derive(Deserialize)]
struct Rule {
    contains: String,
    #[serde(default)]
    task: Option<String>,
    /// How long the answer takes.
    #[serde(default)]
    slow_ms: u64,
    answer: Value,
}

#[derive(Deserialize)]
struct Rules {
    rules: Vec<Rule>,
    /// While this file exists the model is busy, and the offline translator answers: the rules
    /// whose `task` is `offline`.
    #[serde(default)]
    busy_while: Option<PathBuf>,
}

/// Answers jobs from a file of rules: the first rule whose `contains` is in the job's text (and
/// whose `task`, when it names one, is the job's) gives the answer; no rule is an error. It
/// contacts no server.
pub struct FixtureTranslator {
    rules: Vec<Rule>,
    busy_while: Option<PathBuf>,
}

impl FixtureTranslator {
    pub fn from_json(text: &str) -> Result<Self, String> {
        let r: Rules = serde_json::from_str(text).map_err(|e| e.to_string())?;
        Ok(Self {
            rules: r.rules,
            busy_while: r.busy_while,
        })
    }
}

impl Translator for FixtureTranslator {
    fn route(&self, _preferred: Option<&str>) -> Result<Value, String> {
        Ok(json!({ "model": "fixture", "localBaseUrl": "http://127.0.0.1:0" }))
    }

    fn route_chat(&self, _provider: Option<&str>, _model: Option<&str>) -> Result<Value, String> {
        self.route(None)
    }

    fn run(&self, job: &Value) -> Result<Value, String> {
        let text = job.get("text").and_then(Value::as_str).unwrap_or("");
        let task = job.get("task").and_then(Value::as_str).unwrap_or("");
        self.rules
            .iter()
            .find(|r| text.contains(&r.contains) && r.task.as_deref().is_none_or(|t| t == task))
            .map(|r| {
                std::thread::sleep(std::time::Duration::from_millis(r.slow_ms));
                r.answer.clone()
            })
            .ok_or_else(|| "The test translator has no answer for this text.".to_owned())
    }

    fn free_slots(&self, _route: &Value) -> Option<usize> {
        let busy = self.busy_while.as_ref()?.exists();
        Some(usize::from(!busy))
    }

    fn offline(&self) -> Option<&dyn Offline> {
        self.busy_while.as_ref().map(|_| self as &dyn Offline)
    }
}

impl Offline for FixtureTranslator {
    fn ready(&self) -> bool {
        true
    }

    fn translate(&self, text: &str, _to: &str, _mark: Option<&str>) -> Result<Value, String> {
        self.run(&json!({ "task": "offline", "text": text }))
    }

    fn state(&self) -> EsOffline {
        EsOffline {
            ready: true,
            ..EsOffline::default()
        }
    }

    fn fetch(&self, _again: bool) {}

    fn on_change(&self, _told: Arc<dyn Fn() + Send + Sync>) {}
}

/// The translator the app uses: the fixture file named by `HELM_TEST_TRANSLATOR` in a debug
/// build, else the helper on the chat runtime, else none.
pub fn choose(rt: Option<ChatRuntime>, profile_dir: Option<&Path>) -> Arc<dyn Translator> {
    #[cfg(debug_assertions)]
    if let Some(path) = std::env::var_os("HELM_TEST_TRANSLATOR") {
        match std::fs::read_to_string(&path)
            .map_err(|e| e.to_string())
            .and_then(|t| FixtureTranslator::from_json(&t))
        {
            Ok(f) => return Arc::new(f),
            Err(e) => {
                log::warn!("the test translator file could not be read ({e}); using the helper")
            }
        }
    }
    match rt {
        Some(rt) => Arc::new(HelperTranslator::new(rt, profile_dir)),
        None => Arc::new(NoTranslator),
    }
}
