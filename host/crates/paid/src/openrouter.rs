//! OpenRouter's list of models with their prices, and what an answer costs by it.
//!
//! The list needs no key. It is read when the person searches it, and again before an answer when
//! it is more than a day old; the last reading is kept in the profile. Six models are known from
//! the start, so the picker has something to show before the first reading.

use crate::net;
use helm_chats::types::PaidModelInfo;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

const MAX_LIST: u64 = 24 * 1024 * 1024;
const MAX_FOUND: usize = 40;
/// How old the list may be before an answer is priced by it.
pub const FRESH_FOR_ANSWERS: i64 = 24 * 60 * 60 * 1000;
/// How old it may be when the person searches it.
pub const FRESH_FOR_SEARCH: i64 = 60 * 60 * 1000;
/// The most an answer may run to, whatever the model allows.
const MAX_ANSWER: u64 = 32_000;

/// US dollars per token.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Price {
    pub input: f64,
    pub output: f64,
    /// Read from and written to the service's cache; the input price where none is listed.
    pub cache_read: Option<f64>,
    pub cache_write: Option<f64>,
}

impl Price {
    /// The dearer of two, part by part.
    fn or_dearer(self, o: Price) -> Price {
        let most = |a: Option<f64>, b: Option<f64>| match (a, b) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        };
        Price {
            input: self.input.max(o.input),
            output: self.output.max(o.output),
            cache_read: most(self.cache_read, o.cache_read),
            cache_write: most(self.cache_write, o.cache_write),
        }
    }
}

/// A price that holds from a size of request on, or at some hours.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Tier {
    pub from_tokens: u64,
    pub price: Price,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Model {
    /// OpenRouter's own id, `<maker>/<model>`.
    pub id: String,
    pub name: String,
    pub maker: String,
    pub price: Price,
    #[serde(default)]
    pub tiers: Vec<Tier>,
    pub context: u64,
    pub max_answer: Option<u64>,
    pub vision: bool,
    #[serde(default)]
    pub created: i64,
}

/// What one answer used, as the service counted it.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Used {
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
}

impl Used {
    pub fn read(&self) -> u64 {
        self.input + self.cache_read + self.cache_write
    }
}

impl Model {
    /// The price of a request this large. Where the list gives several, the dearest that can
    /// apply: the limit must hold whatever the hour.
    fn price_at(&self, tokens: u64) -> Price {
        self.tiers
            .iter()
            .filter(|t| t.from_tokens <= tokens)
            .fold(self.price, |p, t| p.or_dearer(t.price))
    }

    pub fn cost(&self, u: &Used) -> f64 {
        let p = self.price_at(u.read());
        u.input as f64 * p.input
            + u.output as f64 * p.output
            + u.cache_read as f64 * p.cache_read.unwrap_or(p.input)
            + u.cache_write as f64 * p.cache_write.unwrap_or(p.input)
    }

    /// The most an answer to `tokens` can cost: all of them written to the cache when that is
    /// dearer than reading them plain, and the whole length allowed.
    pub fn most(&self, tokens: u64, answer: u64) -> f64 {
        let p = self.price_at(tokens);
        tokens as f64 * p.input.max(p.cache_write.unwrap_or(0.0)) + answer as f64 * p.output
    }

    /// The dearest provider a request this large may go to, as the service takes it: dollars per
    /// million tokens. The list has one price for a model that several providers sell, and a
    /// streamed answer does not say what it cost, so without this a dearer one could answer and the
    /// ledger would never know.
    pub fn max_price(&self, tokens: u64) -> Value {
        let p = self.price_at(tokens);
        // Rounded up: the listed price itself must pass.
        let per_m = |usd: f64| format!("{:.6}", (usd * 1e12 - 1e-3).ceil().max(0.0) / 1e6);
        json!({"prompt": per_m(p.input), "completion": per_m(p.output), "request": "0"})
    }

    /// The longest answer a chat asks this model for.
    pub fn answer_limit(&self) -> u64 {
        self.max_answer
            .unwrap_or(MAX_ANSWER)
            .min(MAX_ANSWER)
            .min((self.context / 4).max(1024))
    }

    pub fn info(&self, ready: bool) -> PaidModelInfo {
        let per_m = |usd: f64| (usd * 1e6 * 1e4).round() / 1e4;
        PaidModelInfo {
            id: helm_chats::local::id(helm_chats::local::PAID_PROVIDER, &self.id),
            name: self.name.clone(),
            maker: self.maker.clone(),
            input_usd_per_m: per_m(self.price.input),
            output_usd_per_m: per_m(self.price.output),
            context_tokens: self.context,
            vision: self.vision,
            ready,
        }
    }
}

/// A model known before the list was ever read, at the prices of January 2027.
pub struct Known {
    pub id: &'static str,
    name: &'static str,
    /// Dollars per million tokens, in and out.
    usd: (f64, f64),
    context: u64,
    vision: bool,
}

/// The picker's models on a fresh install: one good model of each maker, cheap ones among them.
pub const SHORTLIST: &[Known] = &[
    known(
        "z-ai/glm-5.4",
        "Z.ai: GLM 5.4",
        (1.4, 4.4),
        1_048_576,
        false,
    ),
    known(
        "moonshotai/kimi-k3.1-pro",
        "MoonshotAI: Kimi K3.1 Pro",
        (0.3, 8.0),
        1_048_576,
        true,
    ),
    known(
        "deepseek/deepseek-v4.1-flash",
        "DeepSeek: DeepSeek V4.1 Flash",
        (0.13, 0.59),
        1_048_576,
        false,
    ),
    known(
        "qwen/qwen3.8-flash",
        "Qwen: Qwen3.8 Flash",
        (0.15, 0.47),
        1_000_000,
        true,
    ),
    known(
        "openai/gpt-5.6-terra",
        "OpenAI: GPT-5.6 Terra",
        (2.0, 12.0),
        1_050_000,
        true,
    ),
    known(
        "google/gemini-3.8-flash",
        "Google: Gemini 3.8 Flash",
        (0.825, 4.125),
        1_048_576,
        true,
    ),
];

const fn known(
    id: &'static str,
    name: &'static str,
    usd: (f64, f64),
    context: u64,
    vision: bool,
) -> Known {
    Known {
        id,
        name,
        usd,
        context,
        vision,
    }
}

impl Known {
    fn model(&self) -> Model {
        let (maker, name) = names(self.id, self.name);
        Model {
            id: self.id.to_owned(),
            name,
            maker,
            price: Price {
                input: self.usd.0 / 1e6,
                output: self.usd.1 / 1e6,
                ..Price::default()
            },
            tiers: Vec::new(),
            context: self.context,
            max_answer: None,
            vision: self.vision,
            created: 0,
        }
    }
}

/// Who makes a model and what it is called, from the service's "Z.ai: GLM 5.4". A name without a
/// maker leaves the one in the id.
fn names(id: &str, name: &str) -> (String, String) {
    let (maker, name) = name
        .split_once(": ")
        .unwrap_or((id.split('/').next().unwrap_or(""), name));
    (net::plain(maker, ""), net::plain(name, ""))
}

/// Whether Helm offers this model at all, by its id alone. Claude is used only under the person's
/// own sign-in; `:batch` and other variants, and the names that stand for whatever is newest, are
/// not one model at one price.
pub fn offered(id: &str) -> bool {
    !id.starts_with("anthropic/") && !id.starts_with('~') && !id.contains(':')
}

fn number(v: &Value) -> Option<f64> {
    let n = match v {
        Value::String(s) => s.trim().parse::<f64>().ok()?,
        Value::Number(n) => n.as_f64()?,
        _ => return None,
    };
    (n.is_finite() && n >= 0.0).then_some(n)
}

/// A price row; `None` when a part is missing, negative or unreadable, or when each request has a
/// fee of its own, because the limit could not be worked out from it.
fn price(v: &Value) -> Option<Price> {
    let part = |k: &str| match &v[k] {
        Value::Null => Some(None),
        given => number(given).map(Some),
    };
    if part("request")?.is_some_and(|fee| fee > 0.0) {
        return None;
    }
    Some(Price {
        input: number(&v["prompt"])?,
        output: number(&v["completion"])?,
        cache_read: part("input_cache_read")?,
        cache_write: part("input_cache_write")?,
    })
}

fn has(list: &Value, what: &str) -> bool {
    list.as_array()
        .is_some_and(|l| l.iter().any(|x| x.as_str() == Some(what)))
}

/// One row of the list as a model a chat can use: it takes tools, answers the kind of request
/// Claude Code makes, writes text and nothing else, and has a price for everything.
fn model(row: &Value) -> Option<Model> {
    let id = row["id"].as_str()?;
    helm_chats::local::paid_split(&helm_chats::local::id(helm_chats::local::PAID_PROVIDER, id))?;
    let text_out = row["architecture"]["output_modalities"]
        .as_array()
        .is_some_and(|l| l.len() == 1 && l[0] == "text");
    if !offered(id)
        || !text_out
        || !has(&row["supported_parameters"], "tools")
        || !has(&row["endpoints"], "/api/v1/messages")
    {
        return None;
    }
    let listed = &row["pricing"];
    let mut tiers = Vec::new();
    for o in listed["overrides"].as_array().into_iter().flatten() {
        tiers.push(Tier {
            from_tokens: o["min_prompt_tokens"].as_u64().unwrap_or(0),
            price: price(o)?,
        });
    }
    let (maker, name) = names(id, row["name"].as_str().unwrap_or(id));
    Some(Model {
        id: id.to_owned(),
        name,
        maker,
        price: price(listed)?,
        tiers,
        context: row["context_length"].as_u64().filter(|c| *c >= 8_192)?,
        max_answer: row["top_provider"]["max_completion_tokens"]
            .as_u64()
            .filter(|n| *n > 0),
        vision: has(&row["architecture"]["input_modalities"], "image"),
        created: row["created"].as_i64().unwrap_or(0),
    })
}

/// The models in the service's answer, newest first; `None` when it is not a list of models.
pub fn parse(body: &str) -> Option<Vec<Model>> {
    let v: Value = serde_json::from_str(body).ok()?;
    let mut out: Vec<Model> = v["data"].as_array()?.iter().filter_map(model).collect();
    out.sort_by(|a, b| b.created.cmp(&a.created).then_with(|| a.id.cmp(&b.id)));
    (!out.is_empty()).then_some(out)
}

#[derive(Serialize, Deserialize)]
struct Kept {
    /// When the list was read; 0 for the six known from the start.
    at: i64,
    models: Vec<Model>,
}

pub struct Catalogue {
    file: PathBuf,
    base: String,
    kept: Mutex<Kept>,
    /// One reading at a time: a second caller waits for the first and uses what it brought.
    reading: Mutex<()>,
}

impl Catalogue {
    pub fn new(file: PathBuf, base: &str) -> Self {
        let kept = helm_core::privfs::read_capped(&file, MAX_LIST)
            .ok()
            .and_then(|b| serde_json::from_slice::<Kept>(&b).ok())
            .filter(|k| !k.models.is_empty())
            .unwrap_or_else(|| Kept {
                at: 0,
                models: SHORTLIST.iter().map(Known::model).collect(),
            });
        Self {
            file,
            base: base.to_owned(),
            kept: Mutex::new(kept),
            reading: Mutex::new(()),
        }
    }

    fn kept(&self) -> std::sync::MutexGuard<'_, Kept> {
        self.kept.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub fn get(&self, id: &str) -> Option<Model> {
        self.kept().models.iter().find(|m| m.id == id).cloned()
    }

    /// Whether the service's own list has been read at least once.
    pub fn was_read(&self) -> bool {
        self.kept().at > 0
    }

    /// Blocking. Read the list again when the last reading is older than `max_age`. A failure
    /// leaves what is known in place.
    pub fn refresh(&self, max_age: i64) -> Result<(), String> {
        let _one = self.reading.lock().unwrap_or_else(|p| p.into_inner());
        let now = helm_core::now_ms();
        if now - self.kept().at < max_age {
            return Ok(());
        }
        let refused = |why: String| {
            Err(format!(
                "OpenRouter's list of models could not be read: {why}"
            ))
        };
        let got = net::agent(Duration::from_secs(20))
            .get(format!("{}/models", self.base))
            .header("Accept", "application/json")
            .call();
        let mut res = match got {
            Ok(r) => r,
            Err(_) => return refused("it could not be reached.".into()),
        };
        let status = res.status().as_u16();
        if status != 200 {
            return refused(format!("it answered {status}."));
        }
        let Some(models) = res
            .body_mut()
            .with_config()
            .limit(MAX_LIST)
            .read_to_string()
            .ok()
            .and_then(|b| parse(&b))
        else {
            return refused("the answer made no sense.".into());
        };
        let kept = Kept { at: now, models };
        if let (Ok(bytes), Some(dir)) = (serde_json::to_vec(&kept), self.file.parent()) {
            let saved = helm_core::privfs::create_private_dir_all(dir)
                .and_then(|()| helm_core::privfs::write_atomic(&self.file, &bytes));
            if let Err(e) = saved {
                log::warn!("pay as you go: the list of models was not kept: {e}");
            }
        }
        *self.kept() = kept;
        Ok(())
    }

    /// The models whose name or id has every word of `query`, newest first.
    pub fn search(&self, query: &str) -> Vec<Model> {
        let words: Vec<String> = query.split_whitespace().map(|w| w.to_lowercase()).collect();
        self.kept()
            .models
            .iter()
            .filter(|m| {
                let hay = format!("{} {}", m.id, m.name).to_lowercase();
                words.iter().all(|w| hay.contains(w.as_str()))
            })
            .take(MAX_FOUND)
            .cloned()
            .collect()
    }
}

/// Blocking. Ask about the key itself: costs nothing. The answer is a sentence for the page.
pub fn test_key(base: &str, key: &str) -> Result<String, String> {
    let unreachable = || "OpenRouter could not be reached.".to_owned();
    let mut res = net::agent(Duration::from_secs(20))
        .get(format!("{base}/key"))
        .header("Authorization", &format!("Bearer {key}"))
        .call()
        .map_err(|_| unreachable())?;
    let status = res.status().as_u16();
    let body = res
        .body_mut()
        .with_config()
        .limit(1024 * 1024)
        .read_to_string()
        .map_err(|_| unreachable())?;
    match status {
        200 => {
            let v: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
            Ok(match v["data"]["limit_remaining"].as_f64() {
                Some(left) => format!(
                    "The key works. {} is left of the limit set for it at OpenRouter.",
                    crate::budget::usd(left.max(0.0))
                ),
                None => "The key works. No limit is set for it at OpenRouter.".to_owned(),
            })
        }
        401 | 403 => Err("OpenRouter did not accept the key.".to_owned()),
        _ => Err(format!("OpenRouter answered with an error ({status}).")),
    }
}
