//! Who does the translating, and how a job finds its model.
//!
//! Translation runs only on a local model server set up in Helm, reached on this computer: the
//! job names the server's loopback address and the helper refuses any job without one. There is
//! no other route and no fallback, so with no local model reachable a message simply stays in
//! English.
//!
//! [`Translator`] is the seam the rest of the part works through. [`HelperTranslator`] runs the
//! translate helper through the chat runtime's spawner. [`FixtureTranslator`] answers from a
//! file and is only built into debug builds, for checks that must not need a model.

use helm_chats::{
    local::LocalModels, summary::pick_summary_model, types::LocalModelInfo, ChatRuntime,
};
use serde::Deserialize;
use serde_json::{json, Value};

/// The sentence for a message that stays in English because no model can be asked.
pub const NO_LOCAL_MODEL: &str = "No local model is reachable, so this stays in English.";

pub trait Translator: Send + Sync {
    /// Choose the local model for a job and answer the fields that send the job there: `model`,
    /// `localBaseUrl`, `localKey` and the window sizes. `preferred` is the model the reader chose,
    /// when they chose one. An `Err` is a plain sentence for the reader.
    fn route(&self, preferred: Option<&str>) -> Result<Value, String>;

    /// Run one translate job and answer the helper's JSON line. An `Err` is a plain sentence.
    fn run(&self, job: &Value) -> Result<Value, String>;

    /// How many requests the server of this route can take now without anything waiting on them:
    /// its idle slots, none while something is queued. `None` when the server does not say.
    fn free_slots(&self, _route: &Value) -> Option<usize> {
        None
    }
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

/// Runs the translate helper against a local model server.
pub struct HelperTranslator {
    rt: ChatRuntime,
}

impl HelperTranslator {
    pub fn new(rt: ChatRuntime) -> Self {
        Self { rt }
    }
}

impl Translator for HelperTranslator {
    fn route(&self, preferred: Option<&str>) -> Result<Value, String> {
        let lm = self.rt.local_models().ok_or(NO_LOCAL_MODEL)?;
        let chosen = choose_model(&*lm, preferred).ok_or(NO_LOCAL_MODEL)?;
        let (server_id, model) = helm_chats::local::split(&chosen.id)
            .ok_or("The local model list gave a name Helm cannot read.")?;
        // A refusal here (the graphics-card hold, a server that is off) is a sentence for the reader.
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

    fn run(&self, job: &Value) -> Result<Value, String> {
        // The helper refuses it too; the host never starts a job that could go anywhere else.
        let local = job
            .get("localBaseUrl")
            .and_then(Value::as_str)
            .is_some_and(|u| !u.trim().is_empty());
        if !local {
            return Err("A translation only runs on a local model server.".into());
        }
        let out = self.rt.spawner().run_translate(job)?;
        match out.get("error").and_then(Value::as_str) {
            Some(e) => Err(e.to_owned()),
            None => Ok(out),
        }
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
}

/// Nothing to translate with: a build or a test with no chat runtime.
pub struct NoTranslator;

impl Translator for NoTranslator {
    fn route(&self, _preferred: Option<&str>) -> Result<Value, String> {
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
    answer: Value,
}

#[derive(Deserialize)]
struct Rules {
    rules: Vec<Rule>,
}

/// Answers jobs from a file of rules: the first rule whose `contains` is in the job's text (and
/// whose `task`, when it names one, is the job's) gives the answer; no rule is an error. It
/// contacts no server.
pub struct FixtureTranslator {
    rules: Vec<Rule>,
}

impl FixtureTranslator {
    pub fn from_json(text: &str) -> Result<Self, String> {
        let r: Rules = serde_json::from_str(text).map_err(|e| e.to_string())?;
        Ok(Self { rules: r.rules })
    }
}

impl Translator for FixtureTranslator {
    fn route(&self, _preferred: Option<&str>) -> Result<Value, String> {
        Ok(json!({ "model": "fixture", "localBaseUrl": "http://127.0.0.1:0" }))
    }

    fn run(&self, job: &Value) -> Result<Value, String> {
        let text = job.get("text").and_then(Value::as_str).unwrap_or("");
        let task = job.get("task").and_then(Value::as_str).unwrap_or("");
        self.rules
            .iter()
            .find(|r| text.contains(&r.contains) && r.task.as_deref().is_none_or(|t| t == task))
            .map(|r| r.answer.clone())
            .ok_or_else(|| "The test translator has no answer for this text.".to_owned())
    }
}

/// The translator the app uses: the fixture file named by `HELM_TEST_TRANSLATOR` in a debug
/// build, else the helper on the chat runtime, else none.
pub fn choose(rt: Option<ChatRuntime>) -> std::sync::Arc<dyn Translator> {
    #[cfg(debug_assertions)]
    if let Some(path) = std::env::var_os("HELM_TEST_TRANSLATOR") {
        match std::fs::read_to_string(&path)
            .map_err(|e| e.to_string())
            .and_then(|t| FixtureTranslator::from_json(&t))
        {
            Ok(f) => return std::sync::Arc::new(f),
            Err(e) => {
                log::warn!("the test translator file could not be read ({e}); using the helper")
            }
        }
    }
    match rt {
        Some(rt) => std::sync::Arc::new(HelperTranslator::new(rt)),
        None => std::sync::Arc::new(NoTranslator),
    }
}
