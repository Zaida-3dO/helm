//! The Bot API over HTTPS: the long poll, calls, uploads and downloads. What the bot says and does
//! is in `telegram.rs`.
//!
//! **The long poll.** A connection can die without either end being told: the request arrives, and
//! then nothing sent on that one connection is ever answered, while a new connection works at once.
//! Waiting out a time limit would leave a message unread for that long, so the poll's connection
//! asks for a sign of life every second while it waits (TCP keepalive, see [`KEEPALIVE`]) and is
//! given up on after about five seconds without one. The next poll starts at once on a new
//! connection. Nothing is lost or handled twice: the Bot API keeps an update until a later poll
//! asks for the ones after it, and each update is handled once by its id.

use crate::stt::{agent_with, blocking, Stt, SttConfig, SttFuture, Transcribe, VoiceFuture};
use crate::telegram::{ApiError, ApiFuture, Files, TelegramApi, Voice, MAX_FILE_BYTES, TOO_LARGE};
use serde_json::{json, Value};
use std::io::{ErrorKind, Read, Write};
use std::net::TcpStream;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use ureq::unversioned::resolver::DefaultResolver;
use ureq::unversioned::transport::{
    Buffers, ConnectProxyConnector, ConnectionDetails, Connector, Either, LazyBuffers, NextTimeout,
    RustlsConnector, Transport,
};

/// How long one `getUpdates` long poll waits for a message.
pub const POLL_SECONDS: u64 = 10;
/// How long opening a connection may take.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// How long every call but the long poll may take, start to finish.
const CALL_TIMEOUT: Duration = Duration::from_secs(40);
/// How long one Bot API file upload may take in all. A full-sized file over a home line runs far
/// past an ordinary call's timeout; the asking PC waits longer than this, so the wait is worth it.
const UPLOAD_TIMEOUT: Duration = Duration::from_secs(110);
/// How long a file download from Telegram may take in all.
pub const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(100);
/// Dropped polls are told in the log at most this often, with their count.
const DROPS_TOLD_EVERY: Duration = Duration::from_secs(3600);
/// The longest wait between polls that keep failing.
const BACKOFF_MAX: Duration = Duration::from_secs(60);

/// When a quiet connection is given up on: the first sign of life is asked for after `quiet`,
/// then every `every`, and `misses` unanswered ones end it.
#[derive(Debug, Clone, Copy)]
struct Keepalive {
    quiet: Duration,
    every: Duration,
    misses: u32,
}

const KEEPALIVE: Keepalive = Keepalive {
    quiet: Duration::from_secs(2),
    every: Duration::from_secs(1),
    misses: 3,
};

impl Keepalive {
    /// The longest a dead connection goes unnoticed.
    #[cfg(target_os = "linux")]
    fn limit(&self) -> Duration {
        self.quiet + self.every * self.misses
    }

    fn set(&self, stream: &TcpStream) -> std::io::Result<()> {
        let socket = socket2::SockRef::from(stream);
        socket.set_tcp_keepalive(
            &socket2::TcpKeepalive::new()
                .with_time(self.quiet)
                .with_interval(self.every)
                .with_retries(self.misses),
        )?;
        // Keepalive only speaks up once everything sent has been acknowledged. A connection that
        // dies with the request still on its way is bounded by this instead.
        #[cfg(target_os = "linux")]
        socket.set_tcp_user_timeout(Some(self.limit()))?;
        Ok(())
    }
}

/// Opens connections to the Bot API: the long poll's with [`KEEPALIVE`], the others without.
#[derive(Debug)]
struct BotConnector {
    kept_alive: bool,
}

impl<In: Transport> Connector<In> for BotConnector {
    type Out = Either<In, BotStream>;

    fn connect(
        &self,
        details: &ConnectionDetails,
        chained: Option<In>,
    ) -> Result<Option<Self::Out>, ureq::Error> {
        // A proxy has already opened the connection.
        if let Some(open) = chained {
            return Ok(Some(Either::A(open)));
        }
        // Every address gets an equal share, so a dead first one leaves time for the next.
        let share = CONNECT_TIMEOUT / details.addrs.len().max(1) as u32;
        let stream = details
            .addrs
            .iter()
            .find_map(|addr| TcpStream::connect_timeout(addr, share).ok())
            .ok_or(ureq::Error::ConnectionFailed)?;
        stream.set_nodelay(true)?;
        if self.kept_alive {
            // Without it the poll still works and its time limit still ends a dead one.
            if let Err(e) = KEEPALIVE.set(&stream) {
                eprintln!("telegram: no keepalive on the poll's connection: {e}");
            }
        }
        let config = details.config;
        Ok(Some(Either::B(BotStream {
            stream,
            buffers: LazyBuffers::new(config.input_buffer_size(), config.output_buffer_size()),
            unheard: details.uri.scheme_str() == Some("https"),
        })))
    }
}

/// A connection to the Bot API.
#[derive(Debug)]
struct BotStream {
    stream: TcpStream,
    buffers: LazyBuffers,
    /// Over HTTPS the other end must speak before the request can go out. While it has not, a
    /// connection that breaks has carried no request, and the call may safely be made again.
    unheard: bool,
}

impl BotStream {
    /// Tells apart a step that ran out of its own time and a connection the system gave up on
    /// because nothing answered. Windows reports both the same way, so there it is the first.
    fn failed(&self, e: std::io::Error, step: ureq::Timeout) -> ureq::Error {
        match e.kind() {
            _ if self.unheard => ureq::Error::ConnectionFailed,
            ErrorKind::WouldBlock => ureq::Error::Timeout(step),
            ErrorKind::TimedOut if cfg!(windows) => ureq::Error::Timeout(step),
            _ => ureq::Error::Io(e),
        }
    }
}

impl Transport for BotStream {
    fn buffers(&mut self) -> &mut dyn Buffers {
        &mut self.buffers
    }

    fn transmit_output(&mut self, amount: usize, timeout: NextTimeout) -> Result<(), ureq::Error> {
        self.stream
            .set_write_timeout(timeout.not_zero().map(|t| *t))?;
        self.stream
            .write_all(&self.buffers.output()[..amount])
            .map_err(|e| self.failed(e, timeout.reason))
    }

    fn await_input(&mut self, timeout: NextTimeout) -> Result<bool, ureq::Error> {
        self.stream
            .set_read_timeout(timeout.not_zero().map(|t| *t))?;
        let n = self
            .stream
            .read(self.buffers.input_append_buf())
            .map_err(|e| self.failed(e, timeout.reason))?;
        if n == 0 && self.unheard {
            return Err(ureq::Error::ConnectionFailed);
        }
        self.unheard = false;
        self.buffers.input_appended(n);
        Ok(n > 0)
    }

    /// Whether an idle connection can carry another call: it is open, with nothing waiting to be
    /// read that nobody asked for.
    fn is_open(&mut self) -> bool {
        let quiet = self.stream.set_nonblocking(true).is_ok()
            && matches!(self.stream.peek(&mut [0]), Err(e) if e.kind() == ErrorKind::WouldBlock);
        quiet && self.stream.set_nonblocking(false).is_ok()
    }
}

/// `getUpdates` with the offset, the back-off after failures and what the log is told of them.
#[derive(Default)]
pub(crate) struct Poller {
    offset: i64,
    /// Polls that failed since the last one that was answered.
    failed: u32,
    /// Single drops since the log last told of them, and when it did.
    drops: u32,
    told: Option<Instant>,
}

impl Poller {
    /// The next batch of updates (empty after an error, once the back-off has passed).
    pub(crate) async fn next(&mut self, api: &dyn TelegramApi) -> Vec<Value> {
        let started = Instant::now();
        let r = api
            .call(
                "getUpdates",
                json!({ "offset": self.offset, "timeout": POLL_SECONDS,
                        "allowed_updates": ["message", "callback_query"] }),
            )
            .await;
        match r {
            Ok(Value::Array(updates)) => {
                self.failed = 0;
                for u in &updates {
                    if let Some(id) = u.get("update_id").and_then(Value::as_i64) {
                        self.offset = self.offset.max(id + 1);
                    }
                }
                updates
            }
            Ok(_) => Vec::new(),
            Err(e) => {
                let (wait, line) = self.on_failure(&e, started.elapsed(), Instant::now());
                if let Some(line) = line {
                    eprintln!("telegram: {line}");
                }
                tokio::time::sleep(wait).await;
                Vec::new()
            }
        }
    }

    /// How long to wait before the next poll, and the line for the log. One lost connection is
    /// ordinary: the next poll goes at once, and the log hears of them hourly, with a count. A
    /// second failure in a row, or a refusal by the Bot API, is trouble: each is told, and the
    /// wait doubles.
    fn on_failure(
        &mut self,
        e: &ApiError,
        ran: Duration,
        now: Instant,
    ) -> (Duration, Option<String>) {
        self.failed += 1;
        let (ran, why) = (ran.as_secs(), &e.description);
        if self.failed == 1 && e.code.is_none() {
            self.drops += 1;
            if self
                .told
                .is_some_and(|t| now.duration_since(t) < DROPS_TOLD_EVERY)
            {
                return (Duration::ZERO, None);
            }
            self.told = Some(now);
            let line = format!(
                "getUpdates lost its connection after {ran} s and starts again at once: {why} \
                 (lost since this was last logged: {})",
                std::mem::take(&mut self.drops)
            );
            return (Duration::ZERO, Some(line));
        }
        let doublings = self.failed.saturating_sub(1).min(6);
        let wait = Duration::from_secs(1 << doublings).min(BACKOFF_MAX);
        let line = format!(
            "getUpdates failed after {ran} s ({} in a row): {why}",
            self.failed
        );
        (wait, Some(line))
    }
}

/// Errors are reported without the URL, which carries the bot token.
fn scrub(text: String, token: &str) -> String {
    text.replace(token, "<token>")
}

/// The `multipart/form-data` body of one upload: the plain fields first, then the file in a
/// part named `part`. Same shape as the speech server's multipart (`stt.rs`); a file name never
/// carries a quote or a line break that could bend the framing.
fn upload_multipart(
    boundary: &str,
    parts: &[(&str, &str)],
    file: (&str, &str, &str, &[u8]),
) -> Vec<u8> {
    let (part, name, mime, bytes) = file;
    let name = name.replace(['"', '\\', '\r', '\n'], "_");
    let mime = mime.replace(['\r', '\n'], "");
    let mut body = Vec::with_capacity(bytes.len() + 512);
    for (k, v) in parts {
        body.extend_from_slice(
            format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{k}\"\r\n\r\n{v}\r\n")
                .as_bytes(),
        );
    }
    body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"{part}\"; \
             filename=\"{name}\"\r\nContent-Type: {mime}\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(bytes);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    body
}

/// The longest each step of a long poll may take before the poll is given up as stalled. Each
/// step has its own limit, so the log can name the one that hung.
#[derive(Debug, Clone, Copy)]
pub struct PollLimits {
    /// Writing the request out (the headers, then the body).
    pub send: Duration,
    /// Waiting for the answer to begin. The Bot API holds it back for up to [`POLL_SECONDS`].
    pub wait: Duration,
    /// Reading the answer's body.
    pub read: Duration,
}

impl Default for PollLimits {
    fn default() -> Self {
        PollLimits {
            send: Duration::from_secs(5),
            wait: Duration::from_secs(POLL_SECONDS + 5),
            read: Duration::from_secs(5),
        }
    }
}

/// The Bot API over HTTPS (or plain http for a local fake).
pub struct HttpApi {
    base: String,
    token: String,
    /// Every call but the long poll: a pooled agent, so sends reuse their connection.
    agent: ureq::Agent,
    /// The long poll's own agent, which never keeps a connection idle between polls: a
    /// connection that sat quiet can be dropped by a router or the host without either end
    /// being told, and the next poll then waits on it until the request limit. Behind a lock
    /// so a poll that stalled can swap in a fresh agent.
    poll_agent: Mutex<ureq::Agent>,
    poll_limits: PollLimits,
}

/// An HTTP agent for the Bot API. Given the long poll's limits, each
/// step has its own, no connection is kept idle, and a dead one is noticed early (see
/// [`BotConnector`]). Given one duration, that bounds the whole call.
fn bot_agent(limits: Result<PollLimits, Duration>) -> ureq::Agent {
    let builder = ureq::Agent::config_builder()
        // A name that does not resolve or a host that does not answer a connection is given up
        // on early, and the error then says which step stalled.
        .timeout_resolve(Some(Duration::from_secs(10)))
        .timeout_connect(Some(CONNECT_TIMEOUT))
        .http_status_as_error(false);
    let builder = match limits {
        Ok(limits) => builder
            .max_idle_connections(0)
            .timeout_send_request(Some(limits.send))
            .timeout_send_body(Some(limits.send))
            .timeout_recv_response(Some(limits.wait))
            .timeout_recv_body(Some(limits.read)),
        Err(whole) => builder.timeout_global(Some(whole)),
    };
    let config = builder.build();
    let connector = ()
        .chain(ConnectProxyConnector::default())
        .chain(BotConnector {
            kept_alive: limits.is_ok(),
        })
        .chain(RustlsConnector::default());
    ureq::Agent::with_parts(config, connector, DefaultResolver::default())
}

/// The failure of a call that never got as far as the Bot API: for certain, nothing was done.
const UNREACHED: &str = "the Bot API could not be reached";
/// How long after such a failure a call is made once more.
const REACH_AGAIN_AFTER: Duration = Duration::from_secs(1);

/// Whether a failed call certainly did nothing: the Bot API refused it, or was never reached.
pub(crate) fn did_nothing(e: &ApiError) -> bool {
    e.code.is_some() || e.description == UNREACHED
}

/// Why a call got no usable answer. A step that ran out of time is named; anything else is told
/// in the client's own words, run through [`scrub`].
fn call_failed(what: &str, e: &ureq::Error, token: &str) -> ApiError {
    if matches!(
        e,
        ureq::Error::ConnectionFailed
            | ureq::Error::HostNotFound
            | ureq::Error::Timeout(ureq::Timeout::Resolve | ureq::Timeout::Connect)
    ) {
        return ApiError {
            code: None,
            description: UNREACHED.to_owned(),
        };
    }
    let step = match e {
        ureq::Error::Timeout(ureq::Timeout::SendRequest | ureq::Timeout::SendBody) => {
            Some("sending")
        }
        ureq::Error::Timeout(ureq::Timeout::RecvResponse) => Some("waiting for the answer"),
        ureq::Error::Timeout(ureq::Timeout::RecvBody) => Some("reading the answer"),
        _ => None,
    };
    ApiError {
        code: None,
        description: match step {
            Some(step) => format!("stalled while {step}"),
            None => scrub(format!("{what}: {e}"), token),
        },
    }
}

impl HttpApi {
    pub fn new(base: &str, token: &str) -> Self {
        HttpApi {
            base: base.trim_end_matches('/').to_owned(),
            token: token.to_owned(),
            agent: bot_agent(Err(CALL_TIMEOUT)),
            poll_agent: Mutex::new(bot_agent(Ok(PollLimits::default()))),
            poll_limits: PollLimits::default(),
        }
    }

    /// Other limits for the steps of a long poll.
    #[doc(hidden)]
    pub fn with_poll_limits(mut self, limits: PollLimits) -> Self {
        self.poll_agent = Mutex::new(bot_agent(Ok(limits)));
        self.poll_limits = limits;
        self
    }

    fn call_blocking(
        agent: &ureq::Agent,
        url: &str,
        token: &str,
        body: &Value,
    ) -> Result<Value, ApiError> {
        let mut resp = agent
            .post(url)
            .send_json(body)
            .map_err(|e| call_failed("request failed", &e, token))?;
        // The whole body first, then the JSON: parsing straight off the connection would bury a
        // stall inside a parse error.
        let bytes = resp
            .body_mut()
            .read_to_vec()
            .map_err(|e| call_failed("unreadable reply", &e, token))?;
        let v: Value = serde_json::from_slice(&bytes).map_err(|e| ApiError {
            code: None,
            description: scrub(format!("unreadable reply: {e}"), token),
        })?;
        Self::api_result(v, token)
    }

    /// The Bot API's answer as JSON: its `result`, or the reason it refused — in both cases run
    /// through [`scrub`], so no error can carry the token. Shared by calls and uploads.
    fn api_result(v: Value, token: &str) -> Result<Value, ApiError> {
        if v.get("ok") == Some(&Value::Bool(true)) {
            Ok(v.get("result").cloned().unwrap_or(Value::Null))
        } else {
            Err(ApiError {
                code: v.get("error_code").and_then(Value::as_i64),
                description: scrub(
                    v.get("description")
                        .and_then(Value::as_str)
                        .unwrap_or("the Bot API refused the call")
                        .to_owned(),
                    token,
                ),
            })
        }
    }

    /// One file upload on the blocking pool. Its agent is built for the wait (see
    /// [`UPLOAD_TIMEOUT`]), not for a long poll.
    fn upload_blocking(
        url: &str,
        token: &str,
        boundary: &str,
        body: &[u8],
    ) -> Result<Value, ApiError> {
        let agent = bot_agent(Err(UPLOAD_TIMEOUT));
        let mut resp = agent
            .post(url)
            .header(
                "Content-Type",
                format!("multipart/form-data; boundary={boundary}"),
            )
            .send(body)
            .map_err(|e| call_failed("request failed", &e, token))?;
        let v: Value = resp.body_mut().read_json().map_err(|e| ApiError {
            code: None,
            description: scrub(format!("unreadable reply: {e}"), token),
        })?;
        Self::api_result(v, token)
    }
}

impl TelegramApi for HttpApi {
    fn call<'a>(&'a self, method: &'a str, body: Value) -> ApiFuture<'a> {
        let url = format!("{}/bot{}/{}", self.base, self.token, method);
        let polling = method == "getUpdates";
        let agent = if polling {
            self.poll_agent
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .clone()
        } else {
            self.agent.clone()
        };
        let token = self.token.clone();
        let limits = self.poll_limits;
        Box::pin(async move {
            let answer = tokio::task::spawn_blocking(move || {
                let first = Self::call_blocking(&agent, &url, &token, &body);
                match &first {
                    // The poll has its own way to try again.
                    Err(e) if !polling && e.description == UNREACHED => {
                        std::thread::sleep(REACH_AGAIN_AFTER);
                        Self::call_blocking(&agent, &url, &token, &body)
                    }
                    _ => first,
                }
            })
            .await
            .unwrap_or_else(|e| {
                Err(ApiError {
                    code: None,
                    description: format!("the call did not finish: {e}"),
                })
            });
            // A poll that failed without an answer from the Bot API (a stall, a reset) leaves
            // its agent behind and the next poll starts on a new one.
            if polling && matches!(&answer, Err(e) if e.code.is_none()) {
                *self.poll_agent.lock().unwrap_or_else(|p| p.into_inner()) = bot_agent(Ok(limits));
            }
            answer
        })
    }

    fn upload<'a>(
        &'a self,
        method: &'a str,
        fields: &[(&'a str, &'a str)],
        file: (&'a str, &'a str, Vec<u8>),
    ) -> ApiFuture<'a> {
        let url = format!("{}/bot{}/{}", self.base, self.token, method);
        // Telegram reads the file from a part named for the method without its `send`:
        // `sendPhoto` takes a `photo` part, `sendDocument` a `document`.
        let part = method
            .strip_prefix("send")
            .unwrap_or(method)
            .to_ascii_lowercase();
        let boundary = format!("helm-hub-{}", uuid::Uuid::new_v4().simple());
        let body = upload_multipart(&boundary, fields, (&part, file.0, file.1, &file.2));
        let token = self.token.clone();
        Box::pin(async move {
            tokio::task::spawn_blocking(move || {
                Self::upload_blocking(&url, &token, &boundary, &body)
            })
            .await
            .unwrap_or_else(|e| {
                Err(ApiError {
                    code: None,
                    description: format!("the upload did not finish: {e}"),
                })
            })
        })
    }
}

/// Voice notes over HTTP: the file from the Bot API's file host, the transcript from the
/// speech-to-text server (see `stt.rs`).
pub struct HttpVoice {
    files: HttpFiles,
    stt: Stt,
}

impl HttpVoice {
    pub fn new(api_base: &str, token: &str, stt: &SttConfig) -> Self {
        HttpVoice {
            files: HttpFiles::new(api_base, token),
            stt: Stt::new(stt),
        }
    }
}

/// Files over HTTP, from the Bot API's file host.
pub struct HttpFiles {
    base: String,
    token: String,
    agent: ureq::Agent,
}

impl HttpFiles {
    pub fn new(api_base: &str, token: &str) -> Self {
        HttpFiles {
            base: api_base.trim_end_matches('/').to_owned(),
            token: token.to_owned(),
            agent: agent_with(DOWNLOAD_TIMEOUT),
        }
    }
}

impl Files for HttpFiles {
    fn download<'a>(&'a self, file_path: &'a str) -> VoiceFuture<'a, Vec<u8>> {
        fetch(&self.agent, &self.base, &self.token, file_path)
    }
}

/// A file from the Bot API's file host, at most [`MAX_FILE_BYTES`]. No error carries the token.
fn fetch<'a>(
    agent: &ureq::Agent,
    base: &str,
    token: &str,
    file_path: &str,
) -> VoiceFuture<'a, Vec<u8>> {
    let url = format!("{base}/file/bot{token}/{file_path}");
    let (agent, token) = (agent.clone(), token.to_owned());
    Box::pin(blocking(move || {
        let failed = |e: ureq::Error| match e {
            ureq::Error::BodyExceedsLimit(_) => TOO_LARGE.to_owned(),
            e => scrub(format!("the download from Telegram failed: {e}"), &token),
        };
        let mut resp = agent.get(&url).call().map_err(failed)?;
        let status = resp.status().as_u16();
        if status != 200 {
            return Err(format!("the download from Telegram failed (HTTP {status})"));
        }
        resp.body_mut()
            .with_config()
            .limit(MAX_FILE_BYTES)
            .read_to_vec()
            .map_err(failed)
    }))
}

impl Voice for HttpVoice {
    fn download<'a>(&'a self, file_path: &'a str) -> VoiceFuture<'a, Vec<u8>> {
        self.files.download(file_path)
    }

    fn transcribe<'a>(
        &'a self,
        audio: Vec<u8>,
        name: &'a str,
        mime: &'a str,
    ) -> SttFuture<'a, String> {
        self.stt.transcribe(audio, name, mime)
    }

    fn endpoint(&self) -> &str {
        self.stt.url()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_lost_poll_starts_again_at_once_and_repeated_failures_back_off() {
        let lost = ApiError {
            code: None,
            description: "went quiet".into(),
        };
        let refused = ApiError {
            code: Some(409),
            description: "another poll".into(),
        };
        let start = Instant::now();
        // When it fails (seconds in), how, whether a poll was answered just before, the wait in
        // seconds, and what the log says of it.
        let rows: [(u64, &ApiError, bool, u64, Option<&str>); 11] = [
            (0, &lost, true, 0, Some("logged: 1)")),
            (170, &lost, true, 0, None),
            (340, &lost, true, 0, None),
            (3700, &lost, true, 0, Some("logged: 3)")),
            (3701, &lost, false, 2, Some("2 in a row): went quiet")),
            (3702, &lost, false, 4, Some("3 in a row")),
            (3710, &refused, true, 1, Some("1 in a row): another poll")),
            (3711, &refused, false, 2, Some("2 in a row")),
            (3720, &lost, true, 0, None),
            (3721, &lost, false, 2, Some("2 in a row")),
            (3722, &lost, false, 4, Some("3 in a row")),
        ];
        let mut poller = Poller::default();
        for (at, e, answered, wait, line) in rows {
            if answered {
                poller.failed = 0;
            }
            let now = start + Duration::from_secs(at);
            let (waits, said) = poller.on_failure(e, Duration::from_secs(5), now);
            assert_eq!(waits, Duration::from_secs(wait), "at {at}");
            match line {
                Some(part) => assert!(said.unwrap().contains(part), "at {at}"),
                None => assert_eq!(said, None, "at {at}"),
            }
        }
        for _ in 0..20 {
            assert!(poller.on_failure(&lost, Duration::ZERO, start).0 <= BACKOFF_MAX);
        }
    }
}
