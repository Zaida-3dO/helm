//! The way a chat reaches a pay-as-you-go text model: a small server on this computer that takes
//! Claude Code's requests, checks them against the monthly limit, adds the key and passes them on.
//!
//! The chat holds only a token of this server's own, good for one chat on one model until the next
//! launch of that chat or the end of Helm. It never holds the key. The commands the chat runs
//! inherit the token and could spend with it too, so the limit is kept here and not by the chat.
//!
//! Every request holds the most it can cost before it is sent, and is booked at what it did cost:
//! the service's own figure where it gives one, else its tokens at the list price, which is also
//! the most a provider may ask for it. One that is cut off is booked as if it had run to its end.
//! An answer about money is a 400 that begins with [`PAID_STOPPED`]: Claude Code does not try such
//! a request again, and the chat shows the sentence. Nothing here logs a key, a token or a body.

use crate::budget::{Budget, Reservation};
use crate::keys::{self, Service};
use crate::net::{self, Bases};
use crate::openrouter::{Catalogue, Model, Used, FRESH_FOR_ANSWERS};
use crate::store::Spend;
use helm_chats::failure::PAID_STOPPED;
use helm_core::credentials::CredentialStore;
use helm_core::db::Database;
use rusqlite::OptionalExtension;
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const MAX_HEAD: u64 = 64 * 1024;
const MAX_BODY: u64 = 64 * 1024 * 1024;
/// A line of the answer's stream longer than this is passed on but not read for figures.
const MAX_LINE: usize = 4 * 1024 * 1024;
/// Chats and their helpers ask a few at a time; more than this is something gone wrong.
const MAX_OPEN: usize = 64;
/// The longest one answer may take.
const ANSWER_TIME: Duration = Duration::from_secs(30 * 60);
/// How long the chat's side may be silent while it sends, or not take what is sent to it.
const SOCKET_TIME: Duration = Duration::from_secs(60);
/// What a picture counts for before the service has counted it.
const PICTURE_TOKENS: u64 = 3_000;

/// Called after a spend is booked, with the chat it was for.
pub type OnSpend = Arc<dyn Fn(&str) + Send + Sync>;

#[derive(Clone)]
struct Launch {
    chat_id: String,
    model: String,
}

pub struct Relay {
    db: Arc<Database>,
    creds: Arc<CredentialStore>,
    bases: Bases,
    catalogue: Arc<Catalogue>,
    budget: Arc<Budget>,
    on_spend: OnSpend,
    /// Token -> who may use it, for what.
    launches: Mutex<HashMap<String, Launch>>,
    port: Mutex<Option<u16>>,
    open: AtomicUsize,
}

/// An answer this server makes itself.
struct Refusal {
    status: u16,
    kind: &'static str,
    message: String,
    retry_after: Option<String>,
}

impl Refusal {
    fn new(status: u16, kind: &'static str, message: impl Into<String>) -> Self {
        Self {
            status,
            kind,
            message: message.into(),
            retry_after: None,
        }
    }

    /// About the person's money: shown as it is, and never tried again.
    fn money(message: &str) -> Self {
        Self::new(
            400,
            "invalid_request_error",
            format!("{PAID_STOPPED} {message}"),
        )
    }
}

struct Request {
    method: String,
    path: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Request {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    }
}

impl Relay {
    pub fn new(
        db: Arc<Database>,
        creds: Arc<CredentialStore>,
        bases: Bases,
        catalogue: Arc<Catalogue>,
        budget: Arc<Budget>,
        on_spend: OnSpend,
    ) -> Arc<Self> {
        Arc::new(Self {
            db,
            creds,
            bases,
            catalogue,
            budget,
            on_spend,
            launches: Mutex::default(),
            port: Mutex::default(),
            open: AtomicUsize::new(0),
        })
    }

    /// The address and token for a worker of `chat_id` launching on `model`. The chat's earlier
    /// token stops working.
    pub fn admit(self: &Arc<Self>, chat_id: &str, model: &str) -> Result<(String, String), String> {
        let port = self.listen()?;
        let token = uuid::Uuid::new_v4().simple().to_string();
        let mut launches = self.launches.lock().unwrap_or_else(|p| p.into_inner());
        launches.retain(|_, l| l.chat_id != chat_id);
        launches.insert(
            token.clone(),
            Launch {
                chat_id: chat_id.to_owned(),
                model: model.to_owned(),
            },
        );
        Ok((format!("http://127.0.0.1:{port}"), token))
    }

    /// Start listening the first time a chat needs it.
    fn listen(self: &Arc<Self>) -> Result<u16, String> {
        let mut port = self.port.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(p) = *port {
            return Ok(p);
        }
        let failed = |e: std::io::Error| {
            log::error!("pay as you go: the relay could not start: {e}");
            "Helm could not open its own line to the pay-as-you-go service.".to_owned()
        };
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).map_err(failed)?;
        let p = listener.local_addr().map_err(failed)?.port();
        let relay = self.clone();
        std::thread::Builder::new()
            .name("paid-relay".into())
            .spawn(move || {
                for conn in listener.incoming() {
                    match conn {
                        Ok(c) => relay.take(c),
                        // A failed accept is that caller's alone; a short rest keeps a lasting
                        // fault from spinning.
                        Err(_) => std::thread::sleep(Duration::from_millis(50)),
                    }
                }
            })
            .map_err(failed)?;
        *port = Some(p);
        Ok(p)
    }

    fn take(self: &Arc<Self>, conn: TcpStream) {
        if self.open.fetch_add(1, Ordering::SeqCst) >= MAX_OPEN {
            self.open.fetch_sub(1, Ordering::SeqCst);
            return; // closed unanswered
        }
        let relay = self.clone();
        let started = std::thread::Builder::new()
            .name("paid-answer".into())
            .spawn(move || {
                relay.serve(conn);
                relay.open.fetch_sub(1, Ordering::SeqCst);
            });
        if started.is_err() {
            self.open.fetch_sub(1, Ordering::SeqCst);
        }
    }

    fn serve(&self, mut conn: TcpStream) {
        let _ = conn.set_read_timeout(Some(SOCKET_TIME));
        let _ = conn.set_write_timeout(Some(SOCKET_TIME));
        let _ = conn.set_nodelay(true);
        let answered = read_request(&mut conn)
            .and_then(|req| self.admitted(&req).map(|l| (req, l)))
            .and_then(|(req, launch)| self.forward(&req, &launch, &mut conn));
        if let Err(r) = answered {
            let _ = refuse(&mut conn, &r);
        }
    }

    /// Who is asking: a launched chat, still there and still on the model it was launched with.
    fn admitted(&self, req: &Request) -> Result<Launch, Refusal> {
        // A web page cannot be the caller: it would send an Origin, or another name for this host.
        if req.header("origin").is_some() || !req.header("host").is_some_and(net::is_loopback) {
            return Err(Refusal::new(403, "permission_error", "Not allowed."));
        }
        let token = req
            .header("authorization")
            .and_then(|a| a.strip_prefix("Bearer "))
            .or_else(|| req.header("x-api-key"))
            .unwrap_or("")
            .trim();
        let launch = self
            .launches
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(token)
            .cloned()
            .ok_or_else(|| {
                Refusal::new(401, "authentication_error", "This chat was started again.")
            })?;
        let path = req.path.split('?').next().unwrap_or("");
        if req.method != "POST" || path != "/v1/messages" {
            return Err(Refusal::new(404, "not_found_error", "Not found."));
        }
        let still = self.db.snapshot(|tx| {
            tx.query_row(
                "SELECT archived = 0 AND provider = ?2 AND model = ?3 FROM chats WHERE id = ?1",
                [
                    &launch.chat_id,
                    helm_chats::local::PAID_PROVIDER,
                    &launch.model,
                ],
                |r| r.get::<_, Option<bool>>(0),
            )
            .optional()
        });
        if !matches!(still, Ok(Some(Some(true)))) {
            return Err(Refusal::money("this chat is no longer on that model."));
        }
        Ok(launch)
    }

    fn forward(&self, req: &Request, launch: &Launch, conn: &mut TcpStream) -> Result<(), Refusal> {
        let given: Value = serde_json::from_slice(&req.body).map_err(|_| {
            Refusal::new(
                400,
                "invalid_request_error",
                "The request is not valid JSON.",
            )
        })?;
        let key = keys::read(&self.creds, Service::OpenRouter).ok_or_else(|| {
            Refusal::money("no OpenRouter key is saved. Add it in Settings > Pay as you go.")
        })?;
        // A reading that fails leaves the last known prices, which are still the best there are.
        if let Err(e) = self.catalogue.refresh(FRESH_FOR_ANSWERS) {
            log::warn!("pay as you go: {e}");
        }
        let model = self.catalogue.get(&launch.model).ok_or_else(|| {
            Refusal::money("that model is not offered any more. Give the chat another model.")
        })?;
        let mut body = request_body(&given, &model).ok_or_else(|| {
            Refusal::new(400, "invalid_request_error", "The request has no messages.")
        })?;
        let input = estimate(&body);
        body["provider"] = json!({"max_price": model.max_price(input)});
        let answer = body["max_tokens"].as_u64().unwrap_or(0);
        let spend = Spend {
            id: uuid::Uuid::new_v4().to_string(),
            service: Service::OpenRouter,
            chat_id: Some(launch.chat_id.clone()),
            what: model.name.clone(),
            usd: model.most(input, answer),
            estimated: true,
        };
        let held = self.budget.reserve_open(&spend).map_err(|why| {
            Refusal::money(&format!("{why} The limit is in Settings > Pay as you go."))
        })?;
        let meter = Meter {
            relay: self,
            model: &model,
            chat_id: &launch.chat_id,
            held: Some((held, spend)),
            input,
            answer,
            seen: Seen::default(),
        };
        self.ask(req, &key, &body, meter, conn)
    }

    fn ask(
        &self,
        req: &Request,
        key: &str,
        body: &Value,
        mut meter: Meter<'_>,
        conn: &mut TcpStream,
    ) -> Result<(), Refusal> {
        let mut out = net::agent(ANSWER_TIME)
            .post(format!("{}/messages", self.bases.openrouter))
            .header("Authorization", &format!("Bearer {key}"))
            .header("Content-Type", "application/json");
        for name in ["anthropic-version", "anthropic-beta"] {
            if let Some(v) = req.header(name) {
                out = out.header(name, v);
            }
        }
        let mut res = match out.send(body.to_string().as_bytes()) {
            Ok(r) => r,
            Err(e) => {
                if net::never_sent(&e) {
                    meter.nothing_spent();
                }
                // Lost on the way back: it may have been answered, so what was read is booked.
                return Err(Refusal::new(
                    502,
                    "api_error",
                    "Connection error: OpenRouter could not be reached.",
                ));
            }
        };
        let status = res.status().as_u16();
        let header = |name: &str| {
            res.headers()
                .get(name)
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned)
        };
        let (kind, retry_after) = (header("content-type"), header("retry-after"));
        if status != 200 {
            meter.nothing_spent();
            let said = res
                .body_mut()
                .with_config()
                .limit(1024 * 1024)
                .read_to_string()
                .ok()
                .and_then(|b| net::message_of(&b, key));
            return Err(service_refusal(status, said, retry_after));
        }
        let kind = kind.unwrap_or_else(|| "application/json".to_owned());
        let streamed = kind.starts_with("text/event-stream");
        let mut from = res.body_mut().as_reader();
        // From here on the answer has begun: a failure ends the line, and what came is booked.
        let _ = pass_on(&mut from, conn, &kind, streamed, &mut meter.seen);
        Ok(())
    }
}

/// The request as it is sent on: the launched model, and only the fields a chat needs. What is left
/// out is Claude Code's note of who is asking, and anything that would have the service run tools
/// of its own at a price nobody was shown. `None` without messages.
fn request_body(given: &Value, model: &Model) -> Option<Value> {
    const KEPT: &[&str] = &[
        "messages",
        "system",
        "stream",
        "temperature",
        "top_p",
        "top_k",
        "stop_sequences",
        "tool_choice",
        "thinking",
    ];
    given["messages"].as_array().filter(|m| !m.is_empty())?;
    let mut out = Map::new();
    out.insert("model".into(), json!(model.id));
    for k in KEPT {
        if let Some(v) = given.get(*k) {
            out.insert((*k).into(), v.clone());
        }
    }
    let limit = model.answer_limit();
    let answer = given["max_tokens"].as_u64().map_or(limit, |n| n.min(limit));
    out.insert("max_tokens".into(), json!(answer));
    if out
        .get("thinking")
        .and_then(|t| t["budget_tokens"].as_u64())
        .is_some_and(|b| b >= answer)
    {
        out["thinking"]["budget_tokens"] = json!(answer / 2);
    }
    if let Some(tools) = given["tools"].as_array() {
        let own: Vec<Value> = tools
            .iter()
            .filter(|t| matches!(t.get("type").and_then(Value::as_str), None | Some("custom")))
            .cloned()
            .collect();
        if own.is_empty() {
            out.remove("tool_choice");
        } else {
            out.insert("tools".into(), Value::Array(own));
        }
    }
    Some(Value::Object(out))
}

/// About how many tokens a request holds, on the high side: a token is rarely under three bytes.
fn estimate(v: &Value) -> u64 {
    fn bytes(v: &Value) -> u64 {
        match v {
            Value::String(s) => s.len() as u64 + 2,
            Value::Array(a) => a.iter().map(bytes).sum(),
            Value::Object(o) => {
                // A file inside the request, in base64: not read as text.
                let file = o.get("media_type").and_then(Value::as_str);
                o.iter()
                    .map(|(k, v)| match (k.as_str(), v, file) {
                        ("data", Value::String(_), Some(t)) if t.starts_with("image/") => {
                            PICTURE_TOKENS * 3
                        }
                        ("data", Value::String(s), Some(_)) => s.len() as u64 / 3,
                        _ => k.len() as u64 + 3 + bytes(v),
                    })
                    .sum()
            }
            _ => 4,
        }
    }
    bytes(v) / 3 + 1
}

/// What the service's refusal becomes for the chat.
fn service_refusal(status: u16, said: Option<String>, retry_after: Option<String>) -> Refusal {
    match status {
        401 => Refusal::money(
            "OpenRouter did not accept the key. Save it again in Settings > Pay as you go.",
        ),
        402 => Refusal::money(
            "the OpenRouter account has no credit left for this. Add credit at openrouter.ai.",
        ),
        403 => Refusal::money(&format!(
            "OpenRouter refused this: {}",
            said.as_deref().unwrap_or("it did not say why.")
        )),
        404 => Refusal::money(
            "OpenRouter does not offer that model at its listed price now. Give the chat another.",
        ),
        400 | 413 | 422 => Refusal::new(
            400,
            "invalid_request_error",
            said.unwrap_or_else(|| "OpenRouter refused the request.".into()),
        ),
        429 | 500..=599 => Refusal {
            retry_after,
            ..Refusal::new(
                status,
                if status == 429 {
                    "rate_limit_error"
                } else {
                    "api_error"
                },
                said.unwrap_or_else(|| "OpenRouter's service failed.".into()),
            )
        },
        _ => Refusal::new(
            400,
            "invalid_request_error",
            format!("OpenRouter answered in a way Helm does not know ({status})."),
        ),
    }
}

// ---- what an answer cost ------------------------------------------------------------------------

/// The figures seen in an answer so far.
#[derive(Default)]
struct Seen {
    used: Option<Used>,
    cost: Option<f64>,
    /// Bytes of text and thought that came, for an answer that failed before its figures.
    written: u64,
    /// The last figures came, or the service said that it failed: nothing more is being made.
    over: bool,
}

impl Seen {
    fn usage(&mut self, u: &Value) {
        if !u.is_object() {
            return;
        }
        let mut used = self.used.unwrap_or_default();
        for (k, at) in [
            ("input_tokens", &mut used.input),
            ("output_tokens", &mut used.output),
            ("cache_read_input_tokens", &mut used.cache_read),
            ("cache_creation_input_tokens", &mut used.cache_write),
        ] {
            // The end of a stream may leave out what its beginning said.
            if let Some(n) = u[k].as_u64().filter(|n| *n > 0) {
                *at = n;
            }
        }
        self.used = Some(used);
        if let Some(c) = u["cost"].as_f64().filter(|c| c.is_finite() && *c >= 0.0) {
            self.cost = Some(c);
        }
    }

    /// One `data:` line of the stream.
    fn event(&mut self, data: &[u8]) {
        let Ok(v) = serde_json::from_slice::<Value>(data) else {
            return;
        };
        match v["type"].as_str() {
            Some("message_start") => self.usage(&v["message"]["usage"]),
            Some("message_delta") => {
                self.usage(&v["usage"]);
                self.over = true;
            }
            Some("error") => self.over = true,
            Some("content_block_delta") => {
                for k in ["text", "thinking", "partial_json"] {
                    self.written += v["delta"][k].as_str().map_or(0, |s| s.len() as u64);
                }
            }
            _ => {}
        }
    }
}

/// Books what a request cost when it is over, however it ends.
struct Meter<'a> {
    relay: &'a Relay,
    model: &'a Model,
    chat_id: &'a str,
    held: Option<(Reservation, Spend)>,
    input: u64,
    /// The longest answer that was asked for.
    answer: u64,
    seen: Seen,
}

impl Meter<'_> {
    /// The request was refused or never arrived.
    fn nothing_spent(&mut self) {
        self.held = None;
    }
}

impl Drop for Meter<'_> {
    fn drop(&mut self) {
        let Some((held, spend)) = self.held.take() else {
            return;
        };
        let seen = &self.seen;
        let used = seen.used.unwrap_or_default();
        let (usd, estimated) = match seen.cost.filter(|_| seen.over) {
            Some(c) => (c, false),
            None => (
                self.model.cost(&Used {
                    input: if used.read() == 0 {
                        self.input
                    } else {
                        used.input
                    },
                    // Cut off, by the chat or on the way: some providers write on and charge for
                    // the whole answer, and nobody says so afterwards.
                    output: if seen.over {
                        used.output.max(seen.written / 3)
                    } else {
                        self.answer
                    },
                    ..used
                }),
                true,
            ),
        };
        held.settle(&Spend {
            usd,
            estimated,
            ..spend
        });
        (self.relay.on_spend)(self.chat_id);
    }
}

// ---- HTTP ---------------------------------------------------------------------------------------

fn bad_request() -> Refusal {
    Refusal::new(
        400,
        "invalid_request_error",
        "The request could not be read.",
    )
}

fn read_request(conn: &mut TcpStream) -> Result<Request, Refusal> {
    let bad = |_| bad_request();
    let mut from = BufReader::new(conn.try_clone().map_err(bad)?);
    let mut head = Vec::new();
    let mut left = MAX_HEAD;
    loop {
        let n = (&mut from)
            .take(left)
            .read_until(b'\n', &mut head)
            .map_err(bad)? as u64;
        left -= n;
        if n == 0 {
            return Err(bad_request());
        }
        if head.ends_with(b"\r\n\r\n") || head.ends_with(b"\n\n") {
            break;
        }
    }
    let head = String::from_utf8(head).map_err(|_| bad_request())?;
    let mut lines = head.lines();
    let mut first = lines.next().unwrap_or("").split(' ');
    let (method, path) = (first.next().unwrap_or(""), first.next().unwrap_or(""));
    let headers: Vec<(String, String)> = lines
        .filter_map(|l| l.split_once(':'))
        .map(|(n, v)| (n.trim().to_ascii_lowercase(), v.trim().to_owned()))
        .collect();
    let mut req = Request {
        method: method.to_owned(),
        path: path.to_owned(),
        headers,
        body: Vec::new(),
    };
    if req
        .header("expect")
        .is_some_and(|e| e.eq_ignore_ascii_case("100-continue"))
    {
        conn.write_all(b"HTTP/1.1 100 Continue\r\n\r\n")
            .map_err(bad)?;
    }
    let too_large = || Refusal::new(413, "invalid_request_error", "The request is too large.");
    if req
        .header("transfer-encoding")
        .is_some_and(|t| t.to_ascii_lowercase().contains("chunked"))
    {
        loop {
            let size = line(&mut from)?;
            let size = size.split(';').next().unwrap_or("").trim();
            let size = u64::from_str_radix(size, 16).map_err(|_| bad_request())?;
            if size == 0 {
                while !line(&mut from)?.is_empty() {}
                break;
            }
            if size > MAX_BODY - req.body.len() as u64 {
                return Err(too_large());
            }
            exactly(&mut from, size, &mut req.body)?;
            if !line(&mut from)?.is_empty() {
                return Err(bad_request());
            }
        }
    } else if let Some(n) = req.header("content-length") {
        let n: u64 = n.parse().map_err(|_| bad_request())?;
        if n > MAX_BODY {
            return Err(too_large());
        }
        exactly(&mut from, n, &mut req.body)?;
    }
    Ok(req)
}

fn exactly(from: &mut impl Read, n: u64, into: &mut Vec<u8>) -> Result<(), Refusal> {
    match from.take(n).read_to_end(into) {
        Ok(got) if got as u64 == n => Ok(()),
        _ => Err(bad_request()),
    }
}

/// One short line, without its ending.
fn line(from: &mut impl BufRead) -> Result<String, Refusal> {
    let mut raw = Vec::new();
    from.take(1024)
        .read_until(b'\n', &mut raw)
        .map_err(|_| bad_request())?;
    if raw.pop() != Some(b'\n') {
        return Err(bad_request());
    }
    if raw.last() == Some(&b'\r') {
        raw.pop();
    }
    String::from_utf8(raw).map_err(|_| bad_request())
}

fn refuse(conn: &mut TcpStream, r: &Refusal) -> std::io::Result<()> {
    let body =
        json!({"type": "error", "error": {"type": r.kind, "message": r.message}}).to_string();
    let retry = r
        .retry_after
        .as_ref()
        .filter(|v| v.len() < 40 && v.bytes().all(|b| (b' '..=b'~').contains(&b)))
        .map(|v| format!("Retry-After: {v}\r\n"))
        .unwrap_or_default();
    // The reason is not read by anyone: HTTP/1.1 lets it be empty.
    write!(
        conn,
        "HTTP/1.1 {} \r\nContent-Type: application/json\r\nContent-Length: {}\r\n{retry}Connection: close\r\n\r\n{body}",
        r.status,
        body.len()
    )?;
    conn.flush()
}

/// Send the answer on as it comes, reading its figures on the way.
fn pass_on(
    from: &mut impl Read,
    conn: &mut TcpStream,
    kind: &str,
    streamed: bool,
    seen: &mut Seen,
) -> std::io::Result<()> {
    let kind: String = kind.chars().filter(|c| !c.is_control()).collect();
    write!(
        conn,
        "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nTransfer-Encoding: chunked\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n"
    )?;
    let mut buf = vec![0u8; 16 * 1024];
    let mut pending: Vec<u8> = Vec::new();
    loop {
        let n = from.read(&mut buf)?;
        if n == 0 {
            break;
        }
        pending.extend_from_slice(&buf[..n]);
        if streamed {
            // Read before it is sent: the last figures count even if the chat has gone by now.
            while let Some(end) = pending.iter().position(|b| *b == b'\n') {
                let l: Vec<u8> = pending.drain(..=end).collect();
                if let Some(data) = l.strip_prefix(b"data:") {
                    seen.event(data);
                }
            }
            if pending.len() > MAX_LINE {
                pending.clear();
            }
        }
        write!(conn, "{n:x}\r\n")?;
        conn.write_all(&buf[..n])?;
        conn.write_all(b"\r\n")?;
        conn.flush()?;
        if !streamed && pending.len() as u64 > MAX_BODY {
            return Err(std::io::Error::other("the answer is too large"));
        }
    }
    if !streamed {
        if let Ok(v) = serde_json::from_slice::<Value>(&pending) {
            seen.usage(&v["usage"]);
            seen.over = true;
        }
    }
    conn.write_all(b"0\r\n\r\n")?;
    conn.flush()
}
