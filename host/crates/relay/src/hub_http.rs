//! Plain http to the hub's library routes, with the line's own token.
//!
//! The library (the household's shelf of pictures and files) is reached by the phone and the
//! computers over plain http routes on the hub, not over the line: files are large and the line
//! caps its frames. [`HubHttp`] turns the saved `ws://host:port/relay` addresses into
//! `http://host:port` ones and tries them in order, exactly as the line does. The token is read
//! from the saved connection for each call and is never logged, never put in an error, and never
//! leaves this module: the library crate works through the [`LibraryHub`] trait, and tests use a
//! fake.
//!
//! Errors are plain sentences ("The hub could not be reached."), never the address, the request
//! or the token.

use base64::engine::Engine as _;
use serde_json::Value;
use std::fmt;
use std::fs::File;
use std::io;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

/// How long one hub call may take before it counts as unreachable.
const TIMEOUT: Duration = Duration::from_secs(30);
/// The most one JSON answer may be (a changes page of 500 rows is far below this).
const MAX_JSON: u64 = 32 * 1024 * 1024;
/// The most one downloaded file may be: the hub's own item limit is far below this, so a cut
/// connection or a broken hub can never fill the disk through this client.
const MAX_FILE: u64 = 256 * 1024 * 1024;

/// Why a hub call could not be answered. Fixed sentences only: never the address, the token or
/// the request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HubError {
    /// No hub address or token is saved on this PC.
    NotConfigured,
    /// The hub could not be reached on any saved address.
    Unreachable,
    /// The hub answered, with this status (401, 403, 404, ...).
    Refused(u16),
    /// The hub answered something unusable: not JSON, or cut off.
    BadAnswer,
}

impl HubError {
    /// A plain sentence for the user.
    pub fn message(&self) -> &'static str {
        match self {
            HubError::NotConfigured => "No hub is set up on this computer.",
            HubError::Unreachable => "The hub could not be reached.",
            HubError::Refused(401) => "The hub refused this computer's token.",
            HubError::Refused(403) => "This computer's hub access does not include the library.",
            HubError::Refused(404) => "This hub does not take library files yet.",
            HubError::Refused(409) => "The hub says that item is already there in another form.",
            HubError::Refused(413) => "That file is too big.",
            HubError::Refused(429) => "The hub is busy; try again in a moment.",
            HubError::Refused(507) => "The library is full.",
            HubError::Refused(_) => "The hub refused the call.",
            HubError::BadAnswer => "The hub's answer was not what Helm expected.",
        }
    }

    /// The status the hub answered with, when it answered at all.
    pub fn status(&self) -> Option<u16> {
        match self {
            HubError::Refused(s) => Some(*s),
            _ => None,
        }
    }
}

impl fmt::Display for HubError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for HubError {}

/// What the library needs from the hub. The relay's [`HubHttp`] is the one implementation; tests
/// in the library crate use a fake.
pub trait LibraryHub: Send + Sync {
    /// Whether a hub address and a token are saved on this PC.
    fn configured(&self) -> bool;
    /// This PC's person on the hub, as a decimal string (empty when it is not linked yet).
    fn person(&self) -> String;
    /// `GET path`, answered as JSON. `query` is appended after a `?` when given.
    fn get_json(&self, path: &str, query: Option<&str>) -> Result<serde_json::Value, HubError>;
    /// GET a path's bytes into `dest`. With `resume`, a file already at `dest` is continued with
    /// a `Range` request; a 200 answer replaces it, a 416 starts over.
    fn get_to_file(&self, path: &str, dest: &Path, resume: bool) -> Result<(), HubError>;
    /// `POST`, `PATCH`, `PUT` or `DELETE path` with a JSON body; the JSON answer comes back.
    fn send_json(&self, method: &str, path: &str, body: Value) -> Result<Value, HubError>;
    /// POST one file to the hub's upload route, described by the `meta` JSON (sent as the
    /// base64url `X-Library-Meta` header). The file's size goes as `Content-Length`.
    fn upload_file(&self, meta: &Value, file: &Path) -> Result<Value, HubError>;

    /// The hub's library status: its version and its knobs.
    fn status(&self) -> Result<Value, HubError> {
        self.get_json("/library/status", None)
    }
    /// Everything that changed since `since`, a page of at most `limit` rows.
    fn changes(&self, since: i64, limit: i64) -> Result<Value, HubError> {
        self.get_json(
            "/library/changes",
            Some(&format!("since={since}&limit={limit}")),
        )
    }
}

/// The hub over plain http, with the line's saved token.
pub struct HubHttp {
    config: Arc<dyn Fn() -> crate::config::RelayConfig + Send + Sync>,
    agent: ureq::Agent,
}

impl HubHttp {
    pub fn new(config: Arc<dyn Fn() -> crate::config::RelayConfig + Send + Sync>) -> Arc<Self> {
        let agent = ureq::Agent::config_builder()
            .proxy(None)
            .max_redirects(0)
            .http_status_as_error(false)
            .timeout_global(Some(TIMEOUT))
            .user_agent("helm")
            .build()
            .new_agent();
        Arc::new(Self { config, agent })
    }

    /// The http base of a saved line address (`ws://host:port/relay` becomes `http://host:port`).
    fn http_base(line_url: &str) -> Option<String> {
        let authority = crate::pair::authority(line_url)?;
        Some(format!("http://{authority}"))
    }

    /// Each saved address in turn. A connection failure tries the next; an answer from the hub —
    /// any status — ends the search at once, as the pairing does.
    fn each_url<T>(&self, f: impl Fn(&str, &str) -> Result<T, Fail>) -> Result<T, HubError> {
        let cfg = (self.config)();
        if !cfg.usable() {
            return Err(HubError::NotConfigured);
        }
        for line in cfg.urls() {
            let Some(base) = Self::http_base(&line) else {
                continue;
            };
            match f(&base, &cfg.token) {
                Ok(v) => return Ok(v),
                Err(Fail::Next) => {}
                Err(Fail::Stopped(e)) => return Err(e),
            }
        }
        Err(HubError::Unreachable)
    }
}

/// What one address's attempt ended as: try the next, or the hub answered and the search stops.
enum Fail {
    Next,
    Stopped(HubError),
}

impl From<HubError> for Fail {
    fn from(e: HubError) -> Self {
        Fail::Stopped(e)
    }
}

/// The body of an answer, read to its end within a cap.
fn read_body(body: ureq::Body, limit: u64) -> Result<Vec<u8>, HubError> {
    let mut reader = body.into_with_config().limit(limit).reader();
    let mut out = Vec::new();
    io::Read::read_to_end(&mut reader, &mut out).map_err(|_| HubError::BadAnswer)?;
    Ok(out)
}

impl LibraryHub for HubHttp {
    fn configured(&self) -> bool {
        (self.config)().usable()
    }

    fn person(&self) -> String {
        (self.config)().person_id.clone()
    }

    fn get_json(&self, path: &str, query: Option<&str>) -> Result<Value, HubError> {
        let path = path.to_owned();
        let query = query.map(str::to_owned);
        self.each_url(move |base, token| {
            let url = match &query {
                Some(q) => format!("{base}{path}?{q}"),
                None => format!("{base}{path}"),
            };
            let res = self
                .agent
                .get(&url)
                .header("authorization", format!("Bearer {token}"))
                .call()
                .map_err(|_| Fail::Next)?;
            let status = res.status().as_u16();
            if !(200..300).contains(&status) {
                return Err(Fail::Stopped(HubError::Refused(status)));
            }
            let bytes = read_body(res.into_body(), MAX_JSON)?;
            serde_json::from_slice(&bytes).map_err(|_| Fail::Stopped(HubError::BadAnswer))
        })
    }

    fn get_to_file(&self, path: &str, dest: &Path, resume: bool) -> Result<(), HubError> {
        let path = path.to_owned();
        let dest = dest.to_path_buf();
        self.each_url(move |base, token| {
            let url = format!("{base}{path}");
            let mut have = if resume {
                std::fs::metadata(&dest).map(|m| m.len()).unwrap_or(0)
            } else {
                0
            };
            let mut restarted = false;
            loop {
                let mut req = self
                    .agent
                    .get(&url)
                    .header("authorization", format!("Bearer {token}"));
                if have > 0 {
                    req = req.header("range", format!("bytes={have}-"));
                }
                let res = match req.call() {
                    Ok(r) => r,
                    Err(_) => return Err(Fail::Next),
                };
                let status = res.status().as_u16();
                if status == 416 {
                    // The range is not satisfiable: the partial file is not what the hub has.
                    // Drop it and ask for the whole thing, once.
                    if std::mem::replace(&mut have, 0) > 0 && !restarted {
                        restarted = true;
                        let _ = std::fs::remove_file(&dest);
                        continue;
                    }
                    return Err(Fail::Stopped(HubError::BadAnswer));
                }
                if !(200..300).contains(&status) {
                    return Err(Fail::Stopped(HubError::Refused(status)));
                }
                let append = status == 206;
                let mut reader = res.into_body().into_with_config().limit(MAX_FILE).reader();
                let mut file = match std::fs::OpenOptions::new()
                    .write(true)
                    .create(true)
                    .append(append)
                    .truncate(!append)
                    .open(&dest)
                {
                    Ok(f) => f,
                    Err(_) => return Err(Fail::Stopped(HubError::BadAnswer)),
                };
                if io::copy(&mut reader, &mut file).is_err() {
                    return Err(Fail::Next);
                }
                return Ok(());
            }
        })
    }

    fn send_json(&self, method: &str, path: &str, body: Value) -> Result<Value, HubError> {
        let path = path.to_owned();
        let body = body.to_string();
        self.each_url(move |base, token| {
            let url = format!("{base}{path}");
            let req = self
                .agent
                .post(&url)
                .header("authorization", format!("Bearer {token}"))
                .header("content-type", "application/json");
            // ureq has no generic-method builder; the library's routes are POST, PATCH and
            // DELETE, and a PUT is a POST to this client's purposes.
            let res = match method.to_ascii_uppercase().as_str() {
                "POST" => req.send(body.as_str()),
                "PATCH" => {
                    let _ = req;
                    self.agent
                        .patch(&url)
                        .header("authorization", format!("Bearer {token}"))
                        .header("content-type", "application/json")
                        .send(body.as_str())
                }
                "DELETE" => {
                    let _ = req;
                    self.agent
                        .delete(&url)
                        .header("authorization", format!("Bearer {token}"))
                        .call()
                }
                _ => return Err(Fail::Stopped(HubError::BadAnswer)),
            };
            let res = match res {
                Ok(r) => r,
                Err(_) => return Err(Fail::Next),
            };
            let status = res.status().as_u16();
            if !(200..300).contains(&status) {
                return Err(Fail::Stopped(HubError::Refused(status)));
            }
            let bytes = read_body(res.into_body(), MAX_JSON)?;
            if bytes.is_empty() {
                return Ok(Value::Null);
            }
            serde_json::from_slice(&bytes).map_err(|_| Fail::Stopped(HubError::BadAnswer))
        })
    }

    fn upload_file(&self, meta: &Value, file: &Path) -> Result<Value, HubError> {
        let meta_b64 = base64::engine::general_purpose::URL_SAFE
            .encode(serde_json::to_string(meta).unwrap_or_default());
        let file = file.to_path_buf();
        self.each_url(move |base, token| {
            let url = format!("{base}/library/upload");
            let f = match File::open(&file) {
                Ok(f) => f,
                Err(_) => return Err(Fail::Stopped(HubError::BadAnswer)),
            };
            let res = match self
                .agent
                .post(&url)
                .header("authorization", format!("Bearer {token}"))
                .header("x-library-meta", meta_b64.clone())
                .header("content-type", "application/octet-stream")
                .send(f)
            {
                Ok(r) => r,
                Err(_) => return Err(Fail::Next),
            };
            let status = res.status().as_u16();
            if !(200..300).contains(&status) {
                return Err(Fail::Stopped(HubError::Refused(status)));
            }
            let bytes = read_body(res.into_body(), MAX_JSON)?;
            serde_json::from_slice(&bytes).map_err(|_| Fail::Stopped(HubError::BadAnswer))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::RelayConfig;

    /// The saved line address becomes the http base the calls use.
    #[test]
    fn the_line_address_becomes_the_http_base() {
        assert_eq!(
            HubHttp::http_base("ws://192.168.1.5:8000/relay").as_deref(),
            Some("http://192.168.1.5:8000")
        );
        // A bare host with a port keeps both.
        assert_eq!(
            HubHttp::http_base("ws://10.0.0.2:1/relay").as_deref(),
            Some("http://10.0.0.2:1")
        );
    }

    /// An address nothing answers on ends as unreachable, on every saved address tried.
    #[test]
    fn a_dead_address_ends_unreachable() {
        let cfg = RelayConfig {
            lan_url: "ws://127.0.0.1:1/relay".into(),
            fallback_url: "ws://127.0.0.1:2/relay".into(),
            token: "a-token-that-is-long-enough-to-pass".into(),
            ..Default::default()
        };
        let hub = HubHttp::new(Arc::new(move || cfg.clone()));
        assert!(hub.configured());
        let err = hub.get_json("/library/status", None).unwrap_err();
        assert_eq!(err, HubError::Unreachable);
        assert_eq!(err.to_string(), "The hub could not be reached.");
        // The error carries no part of the request: no token, no address.
        let shown = format!("{err:?} {err}");
        assert!(!shown.contains("a-token") && !shown.contains("127.0.0.1"));
    }

    /// Nothing saved is plainly not configured, and no call is made.
    #[test]
    fn no_saved_connection_is_not_configured() {
        let hub = HubHttp::new(Arc::new(RelayConfig::default));
        assert!(!hub.configured());
        assert_eq!(hub.person(), "");
        assert_eq!(hub.status().unwrap_err(), HubError::NotConfigured);
    }
}
