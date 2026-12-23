//! Requests to ComfyUI. Blocking, on loopback only (the address rule), never through a proxy, with
//! redirects off and a status code treated as an answer rather than an error.

use serde_json::{json, Value};
use std::time::Duration;

/// A JSON answer is small; the history of a finished job lists only file names.
const MAX_JSON: u64 = 4 * 1024 * 1024;
/// The largest picture Helm fetches (the gallery's own limit per picture).
pub const MAX_PICTURE: u64 = 25 * 1024 * 1024;
/// A management call: the queue, an interrupt, unloading models.
pub const MANAGE: Duration = Duration::from_secs(15);
/// Fetching one finished picture.
pub const FETCH: Duration = Duration::from_secs(60);

#[derive(Debug, PartialEq, Eq)]
pub enum NetError {
    /// Nothing answered: refused, timed out or the host could not be found.
    Unreachable(String),
    Other(String),
}

impl std::fmt::Display for NetError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unreachable(m) | Self::Other(m) => f.write_str(m),
        }
    }
}

fn map_err(e: ureq::Error) -> NetError {
    match e {
        ureq::Error::Io(_)
        | ureq::Error::Timeout(_)
        | ureq::Error::HostNotFound
        | ureq::Error::ConnectionFailed => NetError::Unreachable(e.to_string()),
        other => NetError::Other(other.to_string()),
    }
}

/// One ComfyUI at one address.
pub struct Comfy {
    agent: ureq::Agent,
    base: String,
    /// Contact nothing (a test run that must stay off the network): every call is unreachable.
    off: bool,
}

/// A status code and the JSON body (null when the body was not JSON).
pub struct Reply {
    pub status: u16,
    pub body: Value,
}

impl Reply {
    pub fn ok(&self) -> bool {
        (200..300).contains(&self.status)
    }
}

impl Comfy {
    pub fn new(base: &str, off: bool) -> Self {
        let agent = ureq::Agent::config_builder()
            .proxy(None)
            .max_redirects(0)
            .http_status_as_error(false)
            .timeout_global(Some(MANAGE))
            .user_agent("helm-home")
            .build()
            .new_agent();
        Self {
            agent,
            base: base.trim_end_matches('/').to_owned(),
            off,
        }
    }

    fn check_on(&self) -> Result<(), NetError> {
        if self.off {
            return Err(NetError::Unreachable(
                "local servers are switched off for this run".into(),
            ));
        }
        Ok(())
    }

    fn json_reply(mut res: ureq::http::Response<ureq::Body>) -> Result<Reply, NetError> {
        let status = res.status().as_u16();
        let text = res
            .body_mut()
            .with_config()
            .limit(MAX_JSON)
            .read_to_string()
            .map_err(|e| NetError::Other(e.to_string()))?;
        Ok(Reply {
            status,
            body: serde_json::from_str(&text).unwrap_or(Value::Null),
        })
    }

    pub fn get(&self, path: &str, timeout: Duration) -> Result<Reply, NetError> {
        self.check_on()?;
        let res = self
            .agent
            .get(format!("{}{path}", self.base))
            .header("Accept", "application/json")
            .config()
            .timeout_global(Some(timeout))
            .build()
            .call()
            .map_err(map_err)?;
        Self::json_reply(res)
    }

    pub fn post(&self, path: &str, body: &Value, timeout: Duration) -> Result<Reply, NetError> {
        self.check_on()?;
        let res = self
            .agent
            .post(format!("{}{path}", self.base))
            .header("Content-Type", "application/json")
            .config()
            .timeout_global(Some(timeout))
            .build()
            .send(body.to_string())
            .map_err(map_err)?;
        Self::json_reply(res)
    }

    /// A finished picture's bytes (`/view`), at most [`MAX_PICTURE`]. The query parts are encoded
    /// by the client, so a file name cannot add parts of its own.
    pub fn view(&self, filename: &str, subfolder: &str, kind: &str) -> Result<Vec<u8>, NetError> {
        self.check_on()?;
        let mut res = self
            .agent
            .get(format!("{}/view", self.base))
            .query("filename", filename)
            .query("subfolder", subfolder)
            .query("type", kind)
            .config()
            .timeout_global(Some(FETCH))
            .build()
            .call()
            .map_err(map_err)?;
        let status = res.status().as_u16();
        if !(200..300).contains(&status) {
            return Err(NetError::Other(format!(
                "ComfyUI answered {status} for the picture {filename}"
            )));
        }
        res.body_mut()
            .with_config()
            .limit(MAX_PICTURE)
            .read_to_vec()
            .map_err(|e| NetError::Other(format!("the picture {filename} could not be read: {e}")))
    }

    /// Stop a job that is running and drop the ones still waiting. Best effort.
    pub fn cancel(&self, ids: &[String]) {
        if ids.is_empty() {
            return;
        }
        for id in ids {
            let _ = self.post("/interrupt", &json!({"prompt_id": id}), MANAGE);
        }
        let _ = self.post("/queue", &json!({"delete": ids}), MANAGE);
    }

    /// Ask ComfyUI to unload its own models and free their memory. It never touches another
    /// program. Best effort.
    pub fn free(&self) {
        let _ = self.post(
            "/free",
            &json!({"unload_models": true, "free_memory": true}),
            MANAGE,
        );
    }
}

/// What `/system_stats` says about the first graphics device, in bytes.
#[derive(Clone, Debug, PartialEq)]
pub struct Card {
    pub name: String,
    pub total: u64,
    /// What ComfyUI can use: the free memory plus what ComfyUI itself already holds. Its own
    /// loaded models count as its own, since it unloads them as it needs.
    pub free_to_comfy: u64,
}

/// The version and, for a CUDA card with the memory figures, the card.
pub fn read_stats(stats: &Value) -> (Option<String>, Option<Card>) {
    let version = stats["system"]["comfyui_version"]
        .as_str()
        .map(str::to_owned);
    let dev = &stats["devices"][0];
    let card = (dev["type"].as_str() == Some("cuda"))
        .then(|| {
            let n = |k: &str| dev[k].as_u64();
            let (total, free) = (n("vram_total")?, n("vram_free")?);
            let (torch_total, torch_free) = (n("torch_vram_total")?, n("torch_vram_free")?);
            Some(Card {
                name: dev["name"].as_str().unwrap_or("graphics card").to_owned(),
                total,
                free_to_comfy: (free + torch_total.saturating_sub(torch_free)).min(total),
            })
        })
        .flatten();
    (version, card)
}

pub fn gb(bytes: u64) -> String {
    format!("{:.1}", bytes as f64 / 1_073_741_824.0)
}

/// The first part of a ComfyUI refusal of a graph (`POST /prompt` answering 400): its message
/// and the first three node errors.
pub fn graph_refusal(body: &Value) -> String {
    let mut parts = Vec::new();
    if let Some(m) = body["error"]["message"].as_str() {
        parts.push(m.to_owned());
    }
    if let Some(d) = body["error"]["details"].as_str().filter(|d| !d.is_empty()) {
        parts.push(d.to_owned());
    }
    if let Some(nodes) = body["node_errors"].as_object() {
        for (id, n) in nodes.iter().take(3) {
            let class = n["class_type"].as_str().unwrap_or("node");
            let errs: Vec<String> = n["errors"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|e| {
                            let m = e["message"].as_str()?;
                            Some(match e["details"].as_str().filter(|d| !d.is_empty()) {
                                Some(d) => format!("{m} ({d})"),
                                None => m.to_owned(),
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            parts.push(format!("node {id} {class}: {}", errs.join("; ")));
        }
    }
    if parts.is_empty() {
        parts.push("ComfyUI refused the workflow.".to_owned());
    }
    cut(&parts.join(" | "), 600)
}

/// Why a finished job failed, from its history entry's `execution_error` message.
pub fn execution_error(entry: &Value) -> String {
    let msg = entry["status"]["messages"].as_array().and_then(|m| {
        m.iter().find_map(|x| {
            (x[0].as_str() == Some("execution_error")).then(|| {
                format!(
                    "{}: {}",
                    x[1]["node_type"].as_str().unwrap_or("node"),
                    x[1]["exception_message"]
                        .as_str()
                        .unwrap_or("failed")
                        .trim()
                )
            })
        })
    });
    cut(
        &msg.unwrap_or_else(|| "ComfyUI reported an error without details.".to_owned()),
        600,
    )
}

/// `s` cut to at most `max` characters, with an ellipsis when cut.
pub fn cut(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_owned();
    }
    let mut out: String = s.chars().take(max.saturating_sub(1)).collect();
    out.push('\u{2026}');
    out
}
