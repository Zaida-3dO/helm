//! Where the two services are, and the one way Helm talks to them: https, no redirects, and
//! answers whose words are cut before anyone sees them.
//!
//! In a debug build `HELM_TEST_PAID_BASE` names a stand-in on this computer that plays both
//! services; a release build ignores it, and anything that is not plain http on loopback is
//! refused, so an environment variable can never send a key to a stranger.

use serde_json::Value;
use std::time::Duration;

/// Debug builds only: a loopback address standing in for both services.
pub const TEST_BASE_ENV: &str = "HELM_TEST_PAID_BASE";
const MAX_MESSAGE: usize = 300;

/// The base addresses, without a closing slash.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bases {
    pub openrouter: String,
    pub fal_queue: String,
    pub fal_rest: String,
    pub fal_api: String,
    /// The stand-in's own address, when there is one: its files are plain http.
    stand_in: Option<String>,
}

impl Default for Bases {
    fn default() -> Self {
        Self {
            openrouter: "https://openrouter.ai/api/v1".into(),
            fal_queue: "https://queue.fal.run".into(),
            fal_rest: "https://rest.fal.ai".into(),
            fal_api: "https://api.fal.ai/v1".into(),
            stand_in: None,
        }
    }
}

/// The parts of an http address this crate judges: scheme, host (in lower case) and path.
fn parts(url: &str) -> Option<(&str, String, &str)> {
    let (scheme, rest) = url.split_once("://")?;
    let (authority, path) = rest.split_at(rest.find(['/', '?', '#']).unwrap_or(rest.len()));
    if authority.contains('@') || url.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return None;
    }
    Some((scheme, authority.to_ascii_lowercase(), path))
}

/// Whether `authority` (host, or host and port) is this computer.
pub fn is_loopback(authority: &str) -> bool {
    let host = match authority.strip_prefix('[').and_then(|r| r.find(']')) {
        Some(end) => &authority[..end + 2],
        None => authority.rsplit_once(':').map_or(authority, |(h, _)| h),
    };
    matches!(host, "127.0.0.1" | "localhost" | "[::1]")
}

impl Bases {
    pub fn from_env() -> Self {
        if cfg!(debug_assertions) {
            Self::resolve(std::env::var(TEST_BASE_ENV).ok().as_deref())
        } else {
            Self::default()
        }
    }

    /// The stand-in at `raw` if that is plain http on this computer, else the real services.
    pub fn resolve(raw: Option<&str>) -> Self {
        let stand_in = raw.map(|r| r.trim().trim_end_matches('/')).filter(|r| {
            parts(r).is_some_and(|(scheme, host, path)| {
                scheme == "http" && path.is_empty() && is_loopback(&host)
            })
        });
        let Some(base) = stand_in else {
            return Self::default();
        };
        Self {
            openrouter: format!("{base}/openrouter/api/v1"),
            fal_queue: format!("{base}/fal/queue"),
            fal_rest: format!("{base}/fal/rest"),
            fal_api: format!("{base}/fal/api/v1"),
            stand_in: Some(base.to_owned()),
        }
    }

    fn of_stand_in(&self, url: &str) -> bool {
        self.stand_in
            .as_ref()
            .is_some_and(|b| url.starts_with(&format!("{b}/")))
    }

    /// Whether the key may be sent to this address, which fal gave for a request of ours.
    pub fn is_queue(&self, url: &str) -> bool {
        self.of_stand_in(url)
            || parts(url).is_some_and(|(s, h, _)| s == "https" && h == "queue.fal.run")
    }

    /// Whether a file of ours may be sent to this address, which fal gave for it. Any host of
    /// theirs will do, and none of the local network.
    pub fn is_upload(&self, url: &str) -> bool {
        self.of_stand_in(url)
            || parts(url).is_some_and(|(s, h, _)| {
                let host = h.rsplit_once(':').map_or(h.as_str(), |(host, _)| host);
                s == "https"
                    && host.contains('.')
                    && host.ends_with(|c: char| c.is_ascii_alphabetic())
                    && !host.ends_with(".local")
            })
    }

    /// Whether a finished file may be fetched from this address: fal's own hosts, and the bucket
    /// some of its models still write to.
    pub fn is_result(&self, url: &str) -> bool {
        self.of_stand_in(url)
            || parts(url).is_some_and(|(s, h, path)| {
                let fal = ["fal.media", "fal.ai", "fal.run"]
                    .iter()
                    .any(|d| h == *d || h.ends_with(&format!(".{d}")));
                let bucket = h == "storage.googleapis.com" && path.starts_with("/falserverless/");
                s == "https" && (fal || bucket)
            })
    }
}

/// A client with no redirects, no proxy and no kept connections: a kept one can have died, and a
/// paid request must never be sent a second time by the plumbing.
pub fn agent(timeout: Duration) -> ureq::Agent {
    ureq::Agent::config_builder()
        .proxy(None)
        .max_redirects(0)
        .max_idle_connections(0)
        .http_status_as_error(false)
        .timeout_connect(Some(Duration::from_secs(15)))
        .timeout_global(Some(timeout))
        .user_agent("helm")
        .build()
        .new_agent()
}

/// Whether a failed call never reached the service, so nothing of it can be charged.
pub fn never_sent(e: &ureq::Error) -> bool {
    match e {
        ureq::Error::HostNotFound
        | ureq::Error::ConnectionFailed
        | ureq::Error::Timeout(ureq::Timeout::Connect | ureq::Timeout::Resolve) => true,
        ureq::Error::Io(e) => e.kind() == std::io::ErrorKind::ConnectionRefused,
        _ => false,
    }
}

/// A service's words as one short line: no addresses (a signed one lets its holder in) and no key.
pub fn plain(raw: &str, key: &str) -> String {
    let text = if key.is_empty() {
        raw.to_owned()
    } else {
        raw.replace(key, "<hidden>")
    };
    let mut out = String::new();
    for word in text.split_whitespace() {
        let word = if word.contains("://") {
            "<address>"
        } else {
            word
        };
        let clean = word.chars().filter(|c| !c.is_control());
        if !out.is_empty() {
            out.push(' ');
        }
        out.extend(clean);
    }
    if out.chars().count() > MAX_MESSAGE {
        out = out.chars().take(MAX_MESSAGE - 1).collect();
        out.push('\u{2026}');
    }
    out
}

/// The message in an error body of either service, if it has one.
pub fn message_of(body: &str, key: &str) -> Option<String> {
    let v: Value = serde_json::from_str(body).ok()?;
    let said = match &v["detail"] {
        Value::String(s) => s.clone(),
        Value::Array(list) => list
            .iter()
            .filter_map(|d| {
                let field = d["loc"].as_array().and_then(|l| l.last()?.as_str());
                let msg = d["msg"].as_str()?;
                Some(field.map_or_else(|| msg.to_owned(), |f| format!("{f}: {msg}")))
            })
            .collect::<Vec<_>>()
            .join("; "),
        _ => ["message", "error"]
            .iter()
            .find_map(|k| v["error"][*k].as_str().or_else(|| v[*k].as_str()))?
            .to_owned(),
    };
    let said = plain(&said, key);
    (!said.is_empty()).then_some(said)
}
