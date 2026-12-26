//! What Helm asks of each kind of server.
//!
//! **Ollama** (`/api/*`): the installed models (`tags`), what is loaded (`ps`), a model's own
//! context length (`show`), a Helm variant of a model with a chosen context window (`create`,
//! `delete`), and loading or unloading through `generate` with no prompt.
//!
//! **Strata** (an Anthropic-style model server): `/health` says what is loaded, a model list at
//! `/v1/models` (or `/models`), `/unload` frees its memory, and `/slots` lists its slots and says
//! which are answering a request now — some builds also name how many more they are holding. It
//! answers one request at a time, so the rest wait; Helm reads `/slots` only while one of its
//! chats has a request open there, to tell a chat waiting for its turn from one whose model is
//! working on it. The model loads when a request for it arrives, so Helm never loads one itself.
//!
//! **llama.cpp** (`llama-server`): one model per process, loaded when the process starts.
//! `/health` answers 200 once the model is ready and 503 while it is still loading; `/v1/models`
//! lists the name it serves; `/props` gives the context window it runs with and whether it loaded
//! a vision projector (`modalities.vision`); `/slots` is read for the queue as for Strata. A Test
//! also asks `/v1/messages/count_tokens`, to say whether the server speaks the Anthropic-style
//! messages route a chat needs.
//!
//! Whether a model can look at pictures is read where each server says it: Ollama's `show` lists
//! `vision` among a model's capabilities, Strata's model list names `image` among a model's input
//! types (and its `/health` has `images`), llama.cpp's `/props` has `modalities.vision`. A server
//! that says nothing leaves it unknown.
//!
//! A model list entry that says it is not downloaded (`downloaded`, `installed`, `local` or
//! `cached` set to false) is left out: Helm must never name, and so never start fetching, a model
//! that is not on the machine.
//!
//! Every answer is read leniently: a field that is missing or shaped differently is skipped, not an
//! error, since these servers differ in small ways between versions.

use crate::net::{self, Conn, Http, NetError, Reply};
use helm_chats::local::QueueInfo;
use helm_chats::types::LocalServerKind;
use serde_json::{json, Value};

/// Why a call to a server gave no usable answer.
#[derive(Debug, PartialEq, Eq)]
pub enum CallError {
    Unreachable(String),
    /// The server refused the key.
    Refused,
    Status(u16, String),
    Shape(String),
}

impl CallError {
    /// A sentence for the user. `who` is the server's name.
    pub fn say(&self, who: &str, url: &str) -> String {
        match self {
            Self::Unreachable(_) => format!("{who} did not answer at {url}. Is it running?"),
            Self::Refused => {
                format!("{who} refused the key. Set it again in Settings > Local models.")
            }
            Self::Status(s, m) if m.is_empty() => format!("{who} answered with an error ({s})."),
            Self::Status(s, m) => format!("{who} answered with an error ({s}): {m}"),
            Self::Shape(m) => format!("{who} sent an answer Helm could not read: {m}"),
        }
    }
}

impl From<NetError> for CallError {
    fn from(e: NetError) -> Self {
        match e {
            NetError::Unreachable(m) => Self::Unreachable(m),
            NetError::Other(m) => Self::Shape(m),
        }
    }
}

/// The reply if it succeeded; a refused key or an error status otherwise.
fn good(r: Reply) -> Result<Reply, CallError> {
    if r.ok() {
        return Ok(r);
    }
    if r.status == 401 || r.status == 403 {
        return Err(CallError::Refused);
    }
    let msg = r
        .json()
        .and_then(|v| {
            v.get("error").and_then(|e| {
                e.as_str()
                    .map(str::to_owned)
                    .or_else(|| e.get("message")?.as_str().map(str::to_owned))
            })
        })
        .unwrap_or_default();
    Err(CallError::Status(r.status, msg.chars().take(200).collect()))
}

fn num(v: &Value) -> Option<u64> {
    v.as_u64()
        .or_else(|| v.as_f64().filter(|f| *f >= 0.0).map(|f| f as u64))
}

// ---- names ----------------------------------------------------------------------------------

/// The name without a trailing `:latest`, which Ollama adds and drops freely.
pub fn norm(name: &str) -> &str {
    name.strip_suffix(":latest").unwrap_or(name)
}

/// Helm's variant of a model with a `ctx`-token window: the model's name plus `-helm-<n>k`.
pub fn variant_name(base: &str, ctx: u32) -> String {
    format!("{}-helm-{}k", norm(base), ctx / 1024)
}

/// The window a variant name stands for.
pub fn variant_context(name: &str) -> Option<u32> {
    let rest = norm(name).rsplit_once("-helm-")?.1;
    let n: u32 = rest.strip_suffix('k')?.parse().ok()?;
    (n > 0).then(|| n * 1024)
}

/// The model a Helm variant was made from, or the name itself when it is not a variant.
pub fn variant_base(name: &str) -> &str {
    let n = norm(name);
    match n.rsplit_once("-helm-") {
        Some((base, _)) if variant_context(n).is_some() => base,
        _ => n,
    }
}

pub fn is_variant(name: &str) -> bool {
    variant_context(name).is_some()
}

// ---- Ollama ---------------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Installed {
    pub name: String,
    pub size: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Resident {
    pub name: String,
    pub size_vram: u64,
}

pub fn ollama_tags(h: &Http, c: &Conn) -> Result<Vec<Installed>, CallError> {
    let r = good(h.get(c, "/api/tags", net::QUICK)?)?;
    let v = r
        .json()
        .ok_or_else(|| CallError::Shape("not JSON".into()))?;
    Ok(v.get("models")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|m| {
                    Some(Installed {
                        name: m
                            .get("name")
                            .or_else(|| m.get("model"))?
                            .as_str()?
                            .to_owned(),
                        size: m.get("size").and_then(num).unwrap_or(0),
                    })
                })
                .collect()
        })
        .unwrap_or_default())
}

pub fn ollama_ps(h: &Http, c: &Conn) -> Result<Vec<Resident>, CallError> {
    let r = good(h.get(c, "/api/ps", net::QUICK)?)?;
    let v = r
        .json()
        .ok_or_else(|| CallError::Shape("not JSON".into()))?;
    Ok(v.get("models")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|m| {
                    Some(Resident {
                        name: m
                            .get("name")
                            .or_else(|| m.get("model"))?
                            .as_str()?
                            .to_owned(),
                        size_vram: m
                            .get("size_vram")
                            .and_then(num)
                            .or_else(|| m.get("size").and_then(num))
                            .unwrap_or(0),
                    })
                })
                .collect()
        })
        .unwrap_or_default())
}

/// What `/api/show` says about a model that Helm uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Shown {
    /// The model's own maximum context length, from `model_info`'s `<architecture>.context_length`.
    pub context: Option<u64>,
    /// False only when the server lists what the model can do and chatting is not among it (an
    /// embedding model lists `embedding` alone). A server that lists nothing, or a model it will
    /// not describe, counts as able: an unknown is shown, never hidden.
    pub can_chat: bool,
    /// Whether the model can look at pictures, when the server lists what the model can do:
    /// true when `vision` is among it, false when the list has other things and not that. A
    /// server that lists nothing leaves it unknown.
    pub vision: Option<bool>,
}

/// A model's own window and whether it can chat. `None` when the server would not describe it.
pub fn ollama_show(h: &Http, c: &Conn, model: &str) -> Option<Shown> {
    let r = h
        .post(c, "/api/show", &json!({"model": model}), net::QUICK)
        .ok()
        .and_then(|r| good(r).ok())?;
    Some(read_show(&r.json()?))
}

fn read_show(v: &Value) -> Shown {
    let context = v
        .get("model_info")
        .and_then(Value::as_object)
        .and_then(|o| {
            o.iter()
                .find(|(k, _)| k.ends_with(".context_length"))
                .and_then(|(_, v)| num(v))
        });
    let capabilities = v
        .get("capabilities")
        .and_then(Value::as_array)
        .filter(|a| !a.is_empty());
    let can_chat = capabilities.is_none_or(|a| {
        a.iter()
            .filter_map(Value::as_str)
            .any(|c| matches!(c, "completion" | "chat"))
    });
    let vision = capabilities.map(|a| a.iter().filter_map(Value::as_str).any(|c| c == "vision"));
    Shown {
        context,
        can_chat,
        vision,
    }
}

/// Make `variant` from `from` with a `num_ctx` window. The weights are shared, so it takes no
/// extra disk.
pub fn ollama_create(
    h: &Http,
    c: &Conn,
    variant: &str,
    from: &str,
    num_ctx: u32,
) -> Result<(), CallError> {
    let body = json!({"model": variant, "from": from, "parameters": {"num_ctx": num_ctx}, "stream": false});
    good(h.post(c, "/api/create", &body, net::CREATE)?).map(|_| ())
}

pub fn ollama_delete(h: &Http, c: &Conn, model: &str) -> Result<(), CallError> {
    good(h.delete(c, "/api/delete", &json!({"model": model}), net::MANAGE)?).map(|_| ())
}

/// Load `model` and keep it for `minutes` after its last use. No prompt, so nothing is generated;
/// when the model is already loaded this only resets the timer.
pub fn ollama_load(h: &Http, c: &Conn, model: &str, minutes: u32) -> Result<(), CallError> {
    let body = json!({"model": model, "keep_alive": format!("{minutes}m"), "stream": false});
    good(h.post(c, "/api/generate", &body, net::LOAD)?).map(|_| ())
}

/// One vector per text from Ollama's `/api/embed`, in order. A text over the model's window is
/// cut by the server, not refused.
pub fn ollama_embed(
    h: &Http,
    c: &Conn,
    model: &str,
    texts: &[String],
) -> Result<Vec<Vec<f32>>, CallError> {
    let body = json!({"model": model, "input": texts, "truncate": true});
    let r = good(h.post(c, "/api/embed", &body, net::EMBED)?)?;
    let v = r
        .json()
        .ok_or_else(|| CallError::Shape("not JSON".into()))?;
    let rows = v
        .get("embeddings")
        .and_then(Value::as_array)
        .ok_or_else(|| CallError::Shape("no embeddings".into()))?;
    rows.iter()
        .map(|row| {
            row.as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|x| x.as_f64().map(|f| f as f32))
                        .collect()
                })
                .ok_or_else(|| CallError::Shape("a vector is not a list".into()))
        })
        .collect()
}

pub fn ollama_unload(h: &Http, c: &Conn, model: &str) -> Result<(), CallError> {
    let body = json!({"model": model, "keep_alive": 0, "stream": false});
    good(h.post(c, "/api/generate", &body, net::MANAGE)?).map(|_| ())
}

// ---- Strata ---------------------------------------------------------------------------------

/// The models Strata has in memory. `*` stands for "something is loaded" when the server does
/// not say which.
pub fn strata_loaded(h: &Http, c: &Conn) -> Result<Vec<String>, CallError> {
    let r = good(h.get(c, "/health", net::QUICK)?)?;
    let v = r.json().unwrap_or(Value::Null);
    let mut names = loaded_names(v.get("loaded"));
    // `{"loaded": true, "model": "name"}`: the flag says something is loaded, `model` says what.
    if names == ["*"] {
        if let Some(m) = v
            .get("model")
            .and_then(Value::as_str)
            .filter(|m| !m.is_empty())
        {
            names = vec![m.to_owned()];
        }
    }
    Ok(names)
}

fn loaded_names(v: Option<&Value>) -> Vec<String> {
    match v {
        Some(Value::String(s)) if !s.is_empty() => vec![s.clone()],
        Some(Value::Bool(true)) => vec!["*".into()],
        Some(Value::Array(a)) => a
            .iter()
            .filter_map(|e| match e {
                Value::String(s) => Some(s.clone()),
                Value::Object(o) => ["model", "name", "id"]
                    .iter()
                    .find_map(|k| o.get(*k).and_then(Value::as_str))
                    .map(str::to_owned),
                _ => None,
            })
            .collect(),
        Some(Value::Object(o)) => ["model", "name", "id"]
            .iter()
            .find_map(|k| o.get(*k).and_then(Value::as_str))
            .map(|s| vec![s.to_owned()])
            .unwrap_or_else(|| vec!["*".into()]),
        _ => Vec::new(),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Listed {
    pub id: String,
    pub context: Option<u64>,
    /// The longest context the model was trained for, when the list says so (llama.cpp puts it in
    /// `meta.n_ctx_train`). Not the window the server runs with, which can be smaller (it set
    /// less aside) or larger (the model is stretched beyond its native length): it is the
    /// ceiling a chat moving to this model may be held to.
    pub train_max: Option<u64>,
    /// False when the server says the model writes no text (an image model, say): it is listed
    /// but never offered for a chat.
    pub can_chat: bool,
    /// Whether the model can look at pictures, when the list says what it takes in (`image`
    /// among its input types, or not); unknown otherwise.
    pub vision: Option<bool>,
}

impl Listed {
    /// A model known only by name (the one a server's settings name): a chat model, size unknown.
    pub fn named(id: String) -> Self {
        Listed {
            id,
            context: None,
            train_max: None,
            can_chat: true,
            vision: None,
        }
    }
}

/// What Strata's `/health` says besides what is loaded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StrataHealth {
    /// `max_context`: the window the whole server runs with. Strata's model list often leaves
    /// the size out, so this is where the window comes from. A figure outside the windows a
    /// model can really have (4k to 1M tokens) is not believed: the chat would size its context
    /// meter, and its compaction, by it.
    pub context: Option<u64>,
    /// `images`: the server has a picture reader, so its model can look at pictures.
    pub images: Option<bool>,
}

pub fn strata_health(h: &Http, c: &Conn) -> Option<StrataHealth> {
    let r = good(h.get(c, "/health", net::QUICK).ok()?).ok()?;
    let v = r.json()?;
    Some(StrataHealth {
        context: v
            .get("max_context")
            .and_then(num)
            .filter(|n| STRATA_CONTEXT_RANGE.contains(n)),
        images: v.get("images").and_then(Value::as_bool),
    })
}

/// Strata's own window from `/health`, when it says one.
pub fn strata_context(h: &Http, c: &Conn) -> Option<u64> {
    strata_health(h, c)?.context
}

/// The windows Helm believes a Strata server reports: 4,096 tokens up to one million.
const STRATA_CONTEXT_RANGE: std::ops::RangeInclusive<u64> = 4_096..=1_048_576;

/// Strata's model list: `/v1/models`, then `/models`. `None` when neither gives one.
pub fn strata_models(h: &Http, c: &Conn) -> Option<Vec<Listed>> {
    for path in ["/v1/models", "/models"] {
        let Ok(r) = h.get(c, path, net::QUICK) else {
            continue;
        };
        if !r.ok() {
            continue;
        }
        if let Some(list) = r.json().as_ref().and_then(parse_model_list) {
            return Some(list);
        }
    }
    None
}

fn parse_model_list(v: &Value) -> Option<Vec<Listed>> {
    let arr = v
        .as_array()
        .or_else(|| v.get("data").and_then(Value::as_array))
        .or_else(|| v.get("models").and_then(Value::as_array))?;
    let list: Vec<Listed> = arr
        .iter()
        .filter_map(|e| match e {
            Value::String(s) => Some(Listed::named(s.clone())),
            Value::Object(o) => {
                // A server that also lists models it would have to fetch: those are not offered.
                if ["downloaded", "installed", "local", "cached"]
                    .iter()
                    .any(|k| o.get(*k).and_then(Value::as_bool) == Some(false))
                {
                    return None;
                }
                let id = ["id", "name", "model"]
                    .iter()
                    .find_map(|k| o.get(*k).and_then(Value::as_str))?;
                let context = [
                    "context_length",
                    "max_model_len",
                    "context_window",
                    "max_context",
                ]
                .iter()
                .find_map(|k| o.get(*k).and_then(num));
                // A model that says what it outputs and leaves text out makes pictures, not
                // answers.
                let can_chat = o
                    .get("architecture")
                    .and_then(|a| a.get("output_modalities"))
                    .and_then(Value::as_array)
                    .is_none_or(|m| m.iter().any(|x| x.as_str() == Some("text")));
                let vision = o
                    .get("architecture")
                    .and_then(|a| a.get("input_modalities"))
                    .and_then(Value::as_array)
                    .map(|m| m.iter().any(|x| x.as_str() == Some("image")));
                let train_max = o
                    .get("meta")
                    .and_then(|m| m.get("n_ctx_train"))
                    .and_then(num)
                    .filter(|n| *n > 0);
                Some(Listed {
                    id: id.to_owned(),
                    context,
                    train_max,
                    can_chat,
                    vision,
                })
            }
            _ => None,
        })
        .collect();
    (!list.is_empty()).then_some(list)
}

/// Whether the model list names `model`. With no list, only `fallback` (the model name in the
/// server's settings) counts as served.
pub fn lists(list: Option<&[Listed]>, model: &str, fallback: Option<&str>) -> bool {
    match list {
        Some(l) => l.iter().any(|m| m.id == model && m.can_chat),
        None => fallback == Some(model),
    }
}

pub fn strata_unload(h: &Http, c: &Conn) -> Result<(), CallError> {
    good(h.post(c, "/unload", &json!({}), net::MANAGE)?).map(|_| ())
}

// ---- llama.cpp ------------------------------------------------------------------------------

/// What `/health` says of a llama.cpp server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Health {
    /// 200: the model is loaded and requests are answered.
    Ready,
    /// 503: the process is up and still loading its model.
    Loading,
    /// 200 with `"loaded": false`: requests are answered, and the first one loads the model. Said
    /// by a service that stands in front of the server and loads models as they are asked for.
    Empty,
}

/// Whether a server answers at all, loading or not. `None` when servers are switched off for a check.
pub fn answers(h: &Http, c: &Conn, kind: LocalServerKind) -> Option<bool> {
    if c.base == net::OFF {
        return None;
    }
    let path = match kind {
        LocalServerKind::Ollama => "/api/version",
        LocalServerKind::Strata | LocalServerKind::Llamacpp => "/health",
    };
    Some(
        h.get(c, path, net::QUICK)
            .is_ok_and(|r| r.status < 500 || r.status == 503),
    )
}

pub fn llama_health(h: &Http, c: &Conn) -> Result<Health, CallError> {
    let r = h.get(c, "/health", net::QUICK)?;
    if r.status == 503 {
        return Ok(Health::Loading);
    }
    let said = good(r)?.json();
    let empty = said.is_some_and(|v| v.get("loaded") == Some(&Value::Bool(false)));
    Ok(if empty { Health::Empty } else { Health::Ready })
}

/// The models a llama.cpp server lists at `/v1/models`. `None` when it lists none.
pub fn llama_models(h: &Http, c: &Conn) -> Option<Vec<Listed>> {
    let r = h.get(c, "/v1/models", net::QUICK).ok()?;
    if !r.ok() {
        return None;
    }
    parse_model_list(&r.json()?)
}

/// What a llama.cpp server's `/props` says that Helm uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Props {
    /// The context window it runs with (`default_generation_settings.n_ctx`, or `n_ctx` at the
    /// top). Never the model's training maximum, which can be far larger than what the server
    /// set aside.
    pub context: Option<u64>,
    /// `modalities.vision`: whether the server loaded a vision projector, so its model can look
    /// at pictures. A build that does not report modalities leaves it unknown.
    pub vision: Option<bool>,
}

pub fn llama_props(h: &Http, c: &Conn) -> Option<Props> {
    let r = good(h.get(c, "/props", net::QUICK).ok()?).ok()?;
    let v = r.json()?;
    Some(Props {
        context: read_props(&v),
        vision: v
            .get("modalities")
            .and_then(|m| m.get("vision"))
            .and_then(Value::as_bool),
    })
}

fn read_props(v: &Value) -> Option<u64> {
    v.get("default_generation_settings")
        .and_then(|d| d.get("n_ctx"))
        .or_else(|| v.get("n_ctx"))
        .and_then(num)
        .filter(|n| STRATA_CONTEXT_RANGE.contains(n))
}

/// Whether the server speaks the Anthropic-style messages route a chat needs, asked through its
/// token count (nothing is generated). `Some(false)` when the route is not there, `None` when the
/// answer says neither.
pub fn llama_speaks_messages(h: &Http, c: &Conn, model: &str) -> Option<bool> {
    let body = json!({"model": model, "messages": [{"role": "user", "content": "hi"}]});
    let r = h
        .post(c, "/v1/messages/count_tokens", &body, net::QUICK)
        .ok()?;
    match r.status {
        s if (200..300).contains(&s) => Some(true),
        404 | 405 => Some(false),
        _ => None,
    }
}

/// Strata's own picture of its one-at-a-time request handling: `/slots`. It says which of its
/// slots is answering a request now (and, where it names one, how many more it is holding). The
/// read is asked exactly when the server is in the middle of someone's request, so it gets its
/// own, longer than quick, timeout rather than the health check's 2 s. `None` when the answer
/// says nothing usable.
pub fn strata_queue(h: &Http, c: &Conn) -> Option<QueueInfo> {
    let r = h.get(c, "/slots", net::SLOT).ok()?;
    if !r.ok() {
        return None;
    }
    read_queue(&r.json()?)
}

/// A JSON value read as yes or no: a boolean, a non-zero number, a non-empty list or object, or
/// the usual words. `None` when it says nothing either way.
fn truthy(v: Option<&Value>) -> Option<bool> {
    match v? {
        Value::Bool(b) => Some(*b),
        Value::Number(n) => n.as_f64().map(|f| f != 0.0),
        Value::String(s) => match s.to_ascii_lowercase().as_str() {
            "true" | "yes" | "on" | "busy" | "serving" | "active" => Some(true),
            "false" | "no" | "off" | "idle" | "free" | "empty" => Some(false),
            _ => None,
        },
        Value::Array(a) => Some(!a.is_empty()),
        Value::Object(o) => Some(!o.is_empty()),
        Value::Null => None,
    }
}

/// One entry of a slot list: busy when it says so, by a flag or by a state word.
/// `is_processing` is the flag a llama.cpp-style server (Strata) sets on each of its slots;
/// it is false when idle, and an idle slot must read as idle — the phantom "queued = number of
/// slots" is the bug this fixes.
fn slot_busy(s: &Value) -> bool {
    truthy(
        s.get("is_processing")
            .or_else(|| s.get("busy"))
            .or_else(|| s.get("active")),
    )
    .unwrap_or_else(|| {
        s.get("state")
            .or_else(|| s.get("status"))
            .and_then(Value::as_str)
            .is_some_and(|w| {
                matches!(
                    w.to_ascii_lowercase().as_str(),
                    "busy" | "serving" | "active" | "working" | "generating"
                )
            })
    })
}

/// A `/slots` answer to queue facts, lenient like every other read: several spellings of the
/// busy flag, a queue given as a number or as a list, or a bare list of slots.
fn read_queue(v: &Value) -> Option<QueueInfo> {
    let (busy, queued) = match v {
        Value::Object(o) => {
            let busy = ["busy", "serving", "active", "occupied"]
                .iter()
                .find_map(|k| truthy(o.get(*k)))
                .or_else(|| truthy(o.get("idle")).map(|idle| !idle));
            let busy = busy.or_else(|| {
                o.get("slots")
                    .and_then(Value::as_array)
                    .map(|a| a.iter().any(slot_busy))
            });
            let queued = ["queued", "waiting", "pending"]
                .iter()
                .find_map(|k| o.get(*k).and_then(num))
                .or_else(|| {
                    ["queued", "waiting", "pending", "queue"]
                        .iter()
                        .find_map(|k| o.get(*k).and_then(Value::as_array).map(|a| a.len() as u64))
                });
            (busy, queued)
        }
        // A bare list is the server's slots, not a waiting line: it says who is answering, never
        // how many wait. Counting its length as a queue invents a waiter on a single-slot server
        // that is simply idle.
        Value::Array(a) => (Some(a.iter().any(slot_busy)), None),
        _ => (None, None),
    };
    // No busy word anywhere: a queue count still says something is holding or waiting. Where both
    // answers exist they add up: a server that calls itself free but lists two waiting requests is
    // about to be busy.
    let busy = match (busy, queued.map(|q| q > 0)) {
        (Some(b), Some(waits)) => Some(b || waits),
        (b, w) => b.or(w),
    }?;
    Some(QueueInfo { busy, queued })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn variant_names_carry_their_window_and_read_back() {
        for (base, ctx, variant) in [
            ("qwen3:8b", 65_536, "qwen3:8b-helm-64k"),
            ("llama3:latest", 32_768, "llama3-helm-32k"),
            ("hf.co/u/m:Q4_K_M", 131_072, "hf.co/u/m:Q4_K_M-helm-128k"),
        ] {
            assert_eq!(variant_name(base, ctx), variant);
            assert_eq!(variant_context(variant), Some(ctx));
            assert_eq!(variant_base(variant), norm(base));
            assert!(is_variant(variant));
            // Ollama lists a tagless variant with :latest; it is still the same variant.
            assert!(is_variant(&format!("{variant}:latest")));
        }
        for plain in ["qwen3:8b", "llama3:latest", "x-helm-foo", "x-helm-0k"] {
            assert!(!is_variant(plain), "{plain}");
            assert_eq!(variant_base(plain), norm(plain));
        }
    }

    #[test]
    fn show_answers_are_read_for_the_window_and_for_chat_ability() {
        use serde_json::json;
        for (v, context, can_chat, vision) in [
            (
                json!({"model_info": {"qwen3.context_length": 40960}, "capabilities": ["completion", "tools"]}),
                Some(40_960),
                true,
                Some(false),
            ),
            (
                json!({"capabilities": ["embedding"]}),
                None,
                false,
                Some(false),
            ),
            (
                json!({"model_info": {"bert.context_length": 2048}, "capabilities": ["embedding"]}),
                Some(2_048),
                false,
                Some(false),
            ),
            (json!({"capabilities": ["chat"]}), None, true, Some(false)),
            // A model that lists vision can look at pictures.
            (
                json!({"capabilities": ["completion", "vision", "tools"]}),
                None,
                true,
                Some(true),
            ),
            // Nothing listed, or not a list: unknown, so shown.
            (json!({"capabilities": []}), None, true, None),
            (json!({"capabilities": "embedding"}), None, true, None),
            (
                json!({"model_info": {"x.context_length": 8192}}),
                Some(8_192),
                true,
                None,
            ),
            (json!({}), None, true, None),
        ] {
            assert_eq!(
                read_show(&v),
                Shown {
                    context,
                    can_chat,
                    vision
                },
                "{v}"
            );
        }
    }

    #[test]
    fn loaded_and_listed_forms_are_read_leniently() {
        use serde_json::json;
        for (v, want) in [
            (json!("qwen"), vec!["qwen"]),
            (json!(true), vec!["*"]),
            (json!(false), vec![]),
            (json!(null), vec![]),
            (json!(["a", {"model": "b"}, 3]), vec!["a", "b"]),
            (json!({"name": "c"}), vec!["c"]),
            (json!({"x": 1}), vec!["*"]),
        ] {
            assert_eq!(loaded_names(Some(&v)), want, "{v}");
        }
        assert_eq!(loaded_names(None), Vec::<String>::new());
        let l =
            parse_model_list(&json!({"data": [{"id": "m1", "max_model_len": 262144}, "m2", 5]}))
                .unwrap();
        assert_eq!(
            l,
            vec![
                Listed {
                    id: "m1".into(),
                    context: Some(262_144),
                    train_max: None,
                    can_chat: true,
                    vision: None,
                },
                Listed::named("m2".into())
            ]
        );
        assert_eq!(parse_model_list(&json!(["a"])).unwrap().len(), 1);
        // llama-server's answer: `models` and `data` side by side, `meta` beside each id; `data`
        // is read. An entry that says it is not downloaded is never offered.
        let llama = json!({
            "models": [{"name": "example-30b", "model": "example-30b"}],
            "object": "list",
            "data": [{"id": "example-30b", "object": "model", "owned_by": "llamacpp", "meta": {"n_ctx_train": 262_144}}]
        });
        assert_eq!(
            parse_model_list(&llama).unwrap(),
            vec![Listed {
                train_max: Some(262_144),
                ..Listed::named("example-30b".into())
            }],
            "the training maximum in meta is the ceiling, not the window"
        );
        assert_eq!(
            parse_model_list(&json!({"data": [{"id": "here"}, {"id": "fetch-me", "downloaded": false}, {"id": "also", "installed": true}]}))
                .unwrap()
                .iter()
                .map(|m| m.id.as_str())
                .collect::<Vec<_>>(),
            ["here", "also"]
        );
        assert!(parse_model_list(&json!({"data": [{"id": "x", "cached": false}]})).is_none());
        let listed = parse_model_list(&json!({"data": [{"id": "a"}]})).unwrap();
        assert!(lists(Some(&listed), "a", None));
        assert!(
            !lists(Some(&listed), "b", Some("b")),
            "a list wins over the saved name"
        );
        assert!(
            lists(None, "b", Some("b")) && !lists(None, "c", Some("b")) && !lists(None, "c", None)
        );
        // A model that says it outputs pictures only is listed but is no chat model; one that
        // says text (or says nothing) is.
        let mixed = parse_model_list(&json!({"data": [
            {"id": "qwen"},
            {"id": "pictures", "architecture": {"output_modalities": ["image"]}},
            {"id": "both", "architecture": {"output_modalities": ["text", "image"]}}
        ]}))
        .unwrap();
        assert_eq!(
            mixed
                .iter()
                .map(|m| (m.id.as_str(), m.can_chat))
                .collect::<Vec<_>>(),
            [("qwen", true), ("pictures", false), ("both", true)]
        );
        assert!(lists(Some(&mixed), "qwen", None) && !lists(Some(&mixed), "pictures", None));
        // What a model takes in: `image` among its input types means it can look at pictures;
        // a list of input types without it means it cannot; no list says nothing.
        let sees = parse_model_list(&json!({"data": [
            {"id": "plain"},
            {"id": "reader", "architecture": {"input_modalities": ["text", "image"]}},
            {"id": "text-only", "architecture": {"input_modalities": ["text"]}}
        ]}))
        .unwrap();
        assert_eq!(
            sees.iter().map(|m| m.vision).collect::<Vec<_>>(),
            [None, Some(true), Some(false)]
        );
        // `/props`: the window the server runs with, never anything out of range.
        for (v, want) in [
            (
                json!({"default_generation_settings": {"n_ctx": 131_072}, "n_ctx_train": 262_144}),
                Some(131_072),
            ),
            (json!({"n_ctx": 32_768}), Some(32_768)),
            (json!({"default_generation_settings": {"n_ctx": 0}}), None),
            (json!({}), None),
        ] {
            assert_eq!(read_props(&v), want, "{v}");
        }
        assert!(parse_model_list(&json!({"data": []})).is_none());
        assert!(parse_model_list(&json!("x")).is_none());
        // `/slots` queue facts, read the same lenient way.
        for (v, want) in [
            (
                json!({"busy": true, "queued": 2}),
                Some(QueueInfo {
                    busy: true,
                    queued: Some(2),
                }),
            ),
            (
                json!({"serving": "yes"}),
                Some(QueueInfo {
                    busy: true,
                    queued: None,
                }),
            ),
            (
                json!({"active": 1, "pending": "3"}),
                Some(QueueInfo {
                    busy: true,
                    queued: None,
                }),
            ),
            (
                json!({"busy": false, "queue": ["a", "b"]}),
                Some(QueueInfo {
                    busy: true,
                    queued: Some(2),
                }),
            ),
            (
                json!({"idle": true}),
                Some(QueueInfo {
                    busy: false,
                    queued: None,
                }),
            ),
            (
                json!({"slots": [{"id": "a", "state": "idle"}, {"id": "b", "state": "generating"}]}),
                Some(QueueInfo {
                    busy: true,
                    queued: None,
                }),
            ),
            (
                json!([{"state": "serving"}]),
                Some(QueueInfo {
                    busy: true,
                    queued: None,
                }),
            ),
            // The shape a llama.cpp-style server (Strata) actually answers: a bare list of slots,
            // each with is_processing. The list is slots, not a waiting line: an idle server
            // reads idle, and only a real queue count says requests are waiting.
            (
                json!([{"id": 0, "index": 0, "is_processing": true, "n_prompt_tokens": 37}]),
                Some(QueueInfo {
                    busy: true,
                    queued: None,
                }),
            ),
            (
                json!([{"id": 0, "index": 0, "is_processing": false, "n_prompt_tokens": 0}]),
                Some(QueueInfo {
                    busy: false,
                    queued: None,
                }),
            ),
            (
                json!([{"id": 0, "is_processing": false}, {"id": 1, "is_processing": true}]),
                Some(QueueInfo {
                    busy: true,
                    queued: None,
                }),
            ),
            // Slots under a `slots` key, and a busy slot read together with a named waiting
            // count: the count stands and the server reads about-to-be-busy.
            (
                json!({"slots": [{"id": 0, "is_processing": true}]}),
                Some(QueueInfo {
                    busy: true,
                    queued: None,
                }),
            ),
            (
                json!({"slots": [{"id": 0, "is_processing": false}], "waiting": 2}),
                Some(QueueInfo {
                    busy: true,
                    queued: Some(2),
                }),
            ),
            (
                json!({"queued": 4}),
                Some(QueueInfo {
                    busy: true,
                    queued: Some(4),
                }),
            ),
            (json!({}), None),
            (json!("waiting"), None),
        ] {
            assert_eq!(read_queue(&v), want, "{v}");
        }
    }
}
