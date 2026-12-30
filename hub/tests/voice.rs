//! The phone's voice line over real sockets: a fake phone (HTTP and `/voice/live`), a fake PC
//! (`/relay`) and a fake speech-to-text server, against the real router. The rules inside the
//! bridge (queue limits, outbox caps, ordering) have their unit tests in `src/voice.rs`; these
//! walk the routes, the statuses and the frames of the protocol. Time-dependent steps (the 45 s
//! resend, the queue and outbox lifetimes, the 60 s attachment wait) are driven by ticking the
//! bridge with a later `now`, not by waiting. All text is synthetic.

use axum::body::Bytes;
use axum::http::{header, HeaderMap, StatusCode};
use futures_util::{SinkExt, StreamExt};
use helm_hub::heal::{Heal, FRAME_GAP_MS, SERVICE, VOICE_HELD};
use helm_hub::lines::Lines;
use helm_hub::mcp::Options;
use helm_hub::registry::Registry;
use helm_hub::server::{router, AppState};
use helm_hub::store::Store;
use helm_hub::stt::{Stt, SttConfig, SttHealed, SttHealth, STT_RETRY_AFTER};
use helm_hub::telegram::now_ms;
use helm_hub::voice::{
    VoiceBridge, VoiceConfig, AUDIO_BUDGET, BUSY, DICTATE_LIMIT, EXPIRED, STT_FAILED, STT_SLOW,
};
use helm_hub::wake::Wake;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::Message;

const LINE: &str = "line-token-0123456789abcdefghij";
const PHONE: &str = "phone-token-0123456789abcdefghij";
const TABLET: &str = "tablet-token-0123456789abcdefghi";
const FORWARDER: &str = "forwarder-token-0123456789abcdef";
const NOTES: &str = "notes-token-0123456789abcdefghij";
const NOBODY: &str = "not-a-token-0123456789abcdefgh";
/// The phone app's own token: the `phone` scope, which reaches every voice route.
const PHONE_APP: &str = "phone-app-token-0123456789abcdef";

struct Opts {
    voice: bool,
    stt: bool,
    queue_max: usize,
    queue_lifetime: Duration,
    /// Where the outbox's seqs start (a real hub starts them from the clock).
    seq_base: u64,
    /// Bytes of recordings the hub holds until they are transcribed.
    audio_budget: usize,
    /// How long before a failing transcription is retried (normally [`STT_RETRY_AFTER`]).
    stt_retry: Duration,
    /// When the speech server was last seen healthy (`None`: never probed).
    stt_seen_ok: Option<i64>,
    /// How long a dictation may take (normally [`DICTATE_LIMIT`]).
    dictate_limit: Duration,
}

impl Default for Opts {
    fn default() -> Self {
        Opts {
            voice: true,
            stt: true,
            queue_max: 20,
            queue_lifetime: Duration::from_secs(30 * 60),
            seq_base: 0,
            audio_budget: AUDIO_BUDGET,
            stt_retry: STT_RETRY_AFTER,
            stt_seen_ok: None,
            dictate_limit: DICTATE_LIMIT,
        }
    }
}

/// The fake speech-to-text server: answers what it is told to and keeps what it was sent.
#[allow(clippy::type_complexity)]
struct FakeStt {
    url: String,
    answer: Arc<Mutex<(u16, String)>>,
    uploads: Arc<Mutex<Vec<(String, Vec<u8>)>>>,
    /// How long it thinks before it answers.
    delay: Arc<Mutex<Duration>>,
}

impl FakeStt {
    async fn start() -> FakeStt {
        let answer = Arc::new(Mutex::new((200u16, "Synthetic words.".to_owned())));
        let uploads = Arc::new(Mutex::new(Vec::new()));
        let delay = Arc::new(Mutex::new(Duration::ZERO));
        let (a, u, d) = (answer.clone(), uploads.clone(), delay.clone());
        let app = axum::Router::new().route(
            "/v1/audio/transcriptions",
            axum::routing::post(move |headers: HeaderMap, body: Bytes| async move {
                let kind = headers
                    .get(header::CONTENT_TYPE)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_owned();
                u.lock().unwrap().push((kind, body.to_vec()));
                let wait = *d.lock().unwrap();
                tokio::time::sleep(wait).await;
                let (status, text) = a.lock().unwrap().clone();
                (StatusCode::from_u16(status).unwrap(), text)
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!(
            "http://{}/v1/audio/transcriptions",
            listener.local_addr().unwrap()
        );
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        FakeStt {
            url,
            answer,
            uploads,
            delay,
        }
    }

    fn thinks_for(&self, ms: u64) {
        *self.delay.lock().unwrap() = Duration::from_millis(ms);
    }

    /// Which of `clips` each upload so far carried, in the order they came.
    fn order(&self, clips: &[Vec<u8>]) -> Vec<Option<usize>> {
        let uploads = self.uploads.lock().unwrap();
        let carries = |body: &[u8], clip: &[u8]| body.windows(clip.len()).any(|w| w == clip);
        uploads
            .iter()
            .map(|(_, body)| clips.iter().position(|clip| carries(body, clip)))
            .collect()
    }

    fn says(&self, status: u16, text: &str) {
        *self.answer.lock().unwrap() = (status, text.to_owned());
    }

    /// How many uploads have arrived.
    fn count(&self) -> usize {
        self.uploads.lock().unwrap().len()
    }

    /// The multipart form of the n-th upload as text (the recording's bytes are in it too).
    fn upload(&self, n: usize) -> (String, String) {
        let (kind, body) = self.uploads.lock().unwrap()[n].clone();
        (kind, String::from_utf8_lossy(&body).into_owned())
    }
}

struct Hub {
    addr: String,
    lines: Arc<Lines>,
    bridge: Option<Arc<VoiceBridge>>,
    /// The health the bridges hold, kept so a test can watch the outage like the hub does.
    stt_health: Option<Arc<SttHealth>>,
    stt: FakeStt,
}

impl Hub {
    fn bridge(&self) -> &VoiceBridge {
        self.bridge.as_ref().expect("the voice line is on")
    }
}

/// One hub with a relay token, two phones (voice tokens of the same person), the phone app's
/// token, a telegram forwarder and a memory client.
async fn start(o: Opts) -> Hub {
    let registry = Registry::from_legacy_spec(
        &format!(
            "helm-line:{LINE}:relay, phone:{PHONE}:voice, tablet:{TABLET}:voice, \
             phone-app:{PHONE_APP}:phone, forwarder:{FORWARDER}:telegram, notes:{NOTES}:rw"
        ),
        "owner",
    )
    .unwrap();
    let registry = Arc::new(Mutex::new(registry));
    let (lines, _upstream) = Lines::new(registry.clone());
    let lines = Arc::new(lines);
    let stt = FakeStt::start().await;
    let mut health = None;
    let mut state = AppState::new(
        Store::open_in_memory().unwrap(),
        registry,
        Options {
            allow_mutate: false,
        },
        lines.clone(),
        None,
    );
    let mut bridge = None;
    if o.voice {
        let mut b = VoiceBridge::new(
            lines.clone(),
            VoiceConfig {
                queue_max: o.queue_max,
                queue_lifetime: o.queue_lifetime,
                ..VoiceConfig::default()
            },
        )
        .with_seq_base(o.seq_base)
        .with_audio_budget(o.audio_budget)
        .with_dictate_limit(o.dictate_limit);
        if o.stt {
            b = b
                .with_stt(Arc::new(Stt::new(&SttConfig {
                    url: stt.url.clone(),
                    model: "fake-model".into(),
                    language: "en".into(),
                    timeout: Duration::from_secs(30),
                })))
                .with_stt_retry(o.stt_retry);
            let h = Arc::new(SttHealth::default());
            if let Some(at) = o.stt_seen_ok {
                h.note_ok(at);
                b = b.with_stt_health(h.clone());
            }
            health = Some(h);
        }
        let b = Arc::new(b);
        b.register_self();
        tokio::spawn(b.clone().run(lines.voice_receiver()));
        state = state.with_voice(b.clone());
        bridge = Some(b);
    }
    let app = router(Arc::new(state));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    Hub {
        addr,
        lines,
        bridge,
        stt_health: health,
        stt,
    }
}

// ----- HTTP -----

struct Reply {
    status: u16,
    head: String,
    body: Value,
}

/// A tiny HTTP/1.1 client over the socket, so the test needs no HTTP client crate. An empty
/// `ctype` sends none.
async fn http(
    hub: &Hub,
    method: &str,
    target: &str,
    token: Option<&str>,
    ctype: &str,
    body: &[u8],
) -> Reply {
    let mut req = format!(
        "{method} {target} HTTP/1.1\r\nhost: hub\r\nconnection: close\r\ncontent-length: {}\r\n",
        body.len()
    );
    if let Some(t) = token {
        req.push_str(&format!("authorization: Bearer {t}\r\n"));
    }
    if !ctype.is_empty() {
        req.push_str(&format!("content-type: {ctype}\r\n"));
    }
    req.push_str("\r\n");
    let mut bytes = req.into_bytes();
    bytes.extend_from_slice(body);
    let mut s = tokio::net::TcpStream::connect(&hub.addr).await.unwrap();
    s.write_all(&bytes).await.unwrap();
    let mut out = Vec::new();
    let _ = s.read_to_end(&mut out).await;
    let text = String::from_utf8_lossy(&out).into_owned();
    let status: u16 = text[9..12].parse().unwrap();
    let (head, body) = text.split_once("\r\n\r\n").unwrap_or((text.as_str(), ""));
    Reply {
        status,
        head: head.to_owned(),
        body: serde_json::from_str(body.trim()).unwrap_or(Value::Null),
    }
}

/// Wait until the fake speech-to-text server has been sent `n` recordings.
async fn uploads_reach(hub: &Hub, n: usize) {
    for _ in 0..50 {
        if hub.stt.uploads.lock().unwrap().len() >= n {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("the speech-to-text server was not sent {n} recording(s)");
}

/// What the phone is told about the PC while Helm is offline and nothing can start or wake it.
fn pc_unknown() -> Value {
    json!({"state": "unknown", "machine": null, "canStart": false, "canWake": false})
}

fn typed(text: &str) -> Vec<u8> {
    json!({ "text": text }).to_string().into_bytes()
}

fn id(kind: &str, n: u32) -> String {
    format!("{kind}-{n:04}")
}

/// `POST /voice/turn` as the phone makes it; `extra` is more query (`&continues=...`).
async fn post_turn(hub: &Hub, turn: &str, extra: &str, ctype: &str, body: &[u8]) -> Reply {
    let target = format!("/voice/turn?turn={turn}&mode=conversation{extra}");
    http(hub, "POST", &target, Some(PHONE), ctype, body).await
}

/// `POST /voice/transcribe` as the phone app makes it.
async fn dictate(hub: &Hub, ctype: &str, body: &[u8]) -> Reply {
    let target = "/voice/transcribe";
    http(hub, "POST", target, Some(PHONE_APP), ctype, body).await
}

/// A dictation sent whole by a phone that has not read its answer yet: dropping the socket is the
/// phone hanging up.
async fn dictate_and_hold(hub: &Hub, body: &[u8]) -> tokio::net::TcpStream {
    let mut s = tokio::net::TcpStream::connect(&hub.addr).await.unwrap();
    let head = format!(
        "POST /voice/transcribe HTTP/1.1\r\nhost: hub\r\nauthorization: Bearer {PHONE_APP}\r\n\
         content-type: audio/ogg\r\ncontent-length: {}\r\n\r\n",
        body.len()
    );
    s.write_all(head.as_bytes()).await.unwrap();
    s.write_all(body).await.unwrap();
    s
}

/// An OGG file that says it is `seconds` long (the page position at 48 kHz).
fn ogg(seconds: u32) -> Vec<u8> {
    let mut b = b"OggS\0\0".to_vec();
    b.extend_from_slice(&(i64::from(seconds) * 48_000).to_le_bytes());
    b.extend_from_slice(&[0; 20]);
    b
}

/// A 16 kHz mono 16-bit WAV with `data` bytes of silence.
fn wav(data: usize) -> Vec<u8> {
    let mut w = b"RIFF\0\0\0\0WAVEfmt ".to_vec();
    w.extend_from_slice(&16u32.to_le_bytes());
    w.extend_from_slice(&[1, 0, 1, 0]);
    w.extend_from_slice(&16_000u32.to_le_bytes());
    w.extend_from_slice(&32_000u32.to_le_bytes());
    w.extend_from_slice(&[2, 0, 16, 0]);
    w.extend_from_slice(b"data");
    w.extend_from_slice(&(data as u32).to_le_bytes());
    w.extend(std::iter::repeat_n(0u8, data));
    w
}

// ----- WebSockets -----

type Ws =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

async fn connect(hub: &Hub, path: &str, token: Option<&str>) -> Result<Ws, u16> {
    let mut req = format!("ws://{}{path}", hub.addr)
        .into_client_request()
        .unwrap();
    if let Some(t) = token {
        req.headers_mut()
            .insert("authorization", format!("Bearer {t}").parse().unwrap());
    }
    match tokio_tungstenite::connect_async(req).await {
        Ok((ws, _)) => Ok(ws),
        Err(tokio_tungstenite::tungstenite::Error::Http(resp)) => Err(resp.status().as_u16()),
        Err(e) => panic!("{e}"),
    }
}

async fn send(ws: &mut Ws, frame: Value) {
    ws.send(Message::Text(frame.to_string().into()))
        .await
        .unwrap();
}

/// The next text frame the test is waiting for, skipping the others.
async fn next_where(ws: &mut Ws, what: &str, want: impl Fn(&Value) -> bool) -> Value {
    let mut skipped: Vec<String> = Vec::new();
    loop {
        let got = tokio::time::timeout(Duration::from_secs(5), ws.next()).await;
        match got {
            Err(_) => panic!("no {what} within 5 s; skipped {skipped:?}"),
            Ok(Some(Ok(Message::Text(t)))) => {
                let v: Value = serde_json::from_str(t.as_str()).unwrap();
                if want(&v) {
                    return v;
                }
                skipped.push(v.to_string());
            }
            Ok(Some(Ok(_))) => {}
            Ok(other) => panic!("the socket ended waiting for {what}: {other:?}; {skipped:?}"),
        }
    }
}

fn is(kind: &'static str) -> impl Fn(&Value) -> bool {
    move |f| f["type"] == kind
}

fn turn_is(turn: String, state: &'static str) -> impl Fn(&Value) -> bool {
    move |f| f["type"] == "turn" && f["turn"] == turn.as_str() && f["state"] == state
}

/// Everything that arrives within `ms` milliseconds.
async fn drain(ws: &mut Ws, ms: u64) -> Vec<Message> {
    let end = tokio::time::Instant::now() + Duration::from_millis(ms);
    let mut out = Vec::new();
    while let Ok(Some(Ok(m))) = tokio::time::timeout_at(end, ws.next()).await {
        out.push(m);
    }
    out
}

fn frames(messages: &[Message]) -> Vec<Value> {
    messages
        .iter()
        .filter_map(|m| match m {
            Message::Text(t) => serde_json::from_str(t.as_str()).ok(),
            _ => None,
        })
        .collect()
}

/// The code and reason of a close frame among `messages`.
fn closed_with(messages: &[Message]) -> Option<(u16, String)> {
    messages.iter().find_map(|m| match m {
        Message::Close(Some(f)) => Some((u16::from(f.code), f.reason.as_str().to_owned())),
        _ => None,
    })
}

/// Helm's relay line, up.
async fn pc(hub: &Hub) -> Ws {
    let mut ws = connect(hub, "/relay", Some(LINE)).await.expect("the line");
    next_where(&mut ws, "welcome", is("welcome")).await;
    ws
}

/// A phone's live socket, with its `hello` sent and the `welcome` read.
async fn phone(hub: &Hub, token: &str, last_seq: u64, live: bool) -> (Ws, Value) {
    let mut ws = connect(hub, "/voice/live", Some(token))
        .await
        .expect("the live socket");
    let hello = json!({ "type": "hello", "lastSeq": last_seq, "live": live,
                        "mode": "conversation", "app": "test/1" });
    send(&mut ws, hello).await;
    let welcome = next_where(&mut ws, "welcome", is("welcome")).await;
    (ws, welcome)
}

/// A `voice_final` (a reply to `turn`) or, with no turn, a `voice_notify`.
fn answer(reply: &str, turn: Option<&str>, text: &str, attachments: u32) -> Value {
    json!({
        "type": if turn.is_some() { "voice_final" } else { "voice_notify" },
        "id": reply, "turn": turn, "mode": "conversation",
        "sentences": [{"n": 1, "text": text}, {"n": 2, "text": "Want the details?"}],
        "text": format!("{text} Want the details?"), "truncated": false,
        "conversation": "c-synthetic", "at": 1_800_000_000_000i64, "attachments": attachments,
        "about": if turn.is_some() { Value::Null } else { json!({"chat": "Build"}) },
    })
}

fn link(reply: &str, n: u32) -> Value {
    json!({ "type": "voice_attachment", "reply": reply, "n": n, "kind": "link",
            "title": "The page", "url": "https://example.test/page" })
}

// ----- the tests -----

#[tokio::test]
async fn every_voice_route_needs_a_voice_token_and_other_routes_refuse_it() {
    let hub = start(Opts::default()).await;
    let body_heard = br#"{"reports":[{"reply":"reply-0001","state":"all"}]}"#.to_vec();
    let body_es = br#"{"events":[{"id":"reply-0001","seen":true,"taps":["casa"]}]}"#.to_vec();
    // (method, target, content type, body, what a voice token gets)
    let routes: [(&str, &str, &str, Vec<u8>, u16); 8] = [
        (
            "POST",
            "/voice/turn?turn=turn-0001&mode=chat",
            "application/json",
            typed("Synthetic hello."),
            202,
        ),
        ("POST", "/voice/transcribe", "audio/ogg", ogg(2), 200),
        ("POST", "/voice/heard", "application/json", body_heard, 200),
        (
            "POST",
            "/voice/es",
            "application/json",
            body_es.clone(),
            409,
        ),
        ("GET", "/voice/status", "", vec![], 200),
        ("POST", "/voice/fresh", "", vec![], 409),
        ("GET", "/voice/ai", "", vec![], 200),
        (
            "PUT",
            "/voice/ai",
            "application/json",
            br#"{"model":null,"effort":null}"#.to_vec(),
            200,
        ),
    ];
    for (method, target, ctype, body, allowed) in &routes {
        for (n, (token, want)) in [
            (None, 401),
            (Some(NOBODY), 401),
            (Some(LINE), 403),
            (Some(NOTES), 403),
            (Some(FORWARDER), 403),
            (Some(PHONE), *allowed),
            // The phone app's token reaches the voice routes through the phone scope.
            (Some(PHONE_APP), *allowed),
        ]
        .into_iter()
        .enumerate()
        {
            // Each caller brings its own turn id, so two callers never meet as an `already`.
            let target = target.replace("turn-0001", &format!("turn-01{n}"));
            let r = http(&hub, method, &target, token, ctype, body).await;
            assert_eq!(r.status, want, "{method} {target} with {token:?}");
            if want == 401 {
                let head = r.head.to_ascii_lowercase();
                assert!(head.contains("www-authenticate: bearer"), "{head}");
            }
            if want == 403 {
                assert_eq!(r.body["error"], "only a voice token may use /voice");
            }
        }
    }
    // The live socket: the same refusals before the upgrade.
    for (token, want) in [
        (None, 401),
        (Some(NOBODY), 401),
        (Some(LINE), 403),
        (Some(FORWARDER), 403),
    ] {
        assert_eq!(connect(&hub, "/voice/live", token).await.err(), Some(want));
    }
    assert!(connect(&hub, "/voice/live", Some(PHONE)).await.is_ok());
    assert!(connect(&hub, "/voice/live", Some(PHONE_APP)).await.is_ok());

    // And a voice token opens nothing else: not the line, not the memory surface, not the
    // Telegram forwarder's endpoint. The phone app's token opens nothing else either.
    assert_eq!(connect(&hub, "/relay", Some(PHONE)).await.err(), Some(403));
    assert_eq!(
        connect(&hub, "/relay", Some(PHONE_APP)).await.err(),
        Some(403)
    );
    for (target, body, want) in [
        (
            "/mcp",
            r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#,
            "cannot call the MCP surface",
        ),
        (
            "/telegram/update",
            "[]",
            "only a telegram token may post updates",
        ),
    ] {
        let r = http(
            &hub,
            "POST",
            target,
            Some(PHONE),
            "application/json",
            body.as_bytes(),
        )
        .await;
        assert_eq!(r.status, 403, "{target}");
        assert!(r.body["error"].as_str().unwrap().contains(want), "{target}");
    }

    // With the voice line switched off the routes answer 404, and Telegram is unaffected.
    let off = start(Opts {
        voice: false,
        ..Opts::default()
    })
    .await;
    let r = http(&off, "GET", "/voice/status", Some(PHONE), "", &[]).await;
    assert_eq!(r.status, 404);
    let r = http(&off, "GET", "/voice/ai", Some(PHONE), "", &[]).await;
    assert_eq!(r.status, 404);
    let r = http(
        &off,
        "PUT",
        "/voice/ai",
        Some(PHONE),
        "application/json",
        br#"{"model":null,"effort":null}"#,
    )
    .await;
    assert_eq!(r.status, 404);
    assert_eq!(
        connect(&off, "/voice/live", Some(PHONE)).await.err(),
        Some(404)
    );
    let r = post_turn(&off, "turn-0001", "", "application/json", &typed("hi")).await;
    assert_eq!(r.status, 404);
    let r = dictate(&off, "audio/ogg", &ogg(2)).await;
    assert_eq!(r.status, 404);
    let r = http(
        &off,
        "POST",
        "/voice/es",
        Some(PHONE),
        "application/json",
        &body_es,
    )
    .await;
    assert_eq!(r.status, 404);
}

#[tokio::test]
async fn a_turn_is_accepted_or_refused_with_the_statuses_of_the_protocol() {
    let hub = start(Opts {
        queue_max: 2,
        ..Opts::default()
    })
    .await;
    hub.stt.says(200, "Synthetic words.");
    let app_json = "application/json";
    let long_text = "x".repeat(8001);
    let too_big = vec![0u8; 8 * 1024 * 1024 + 1024];
    let status_ok = json!({"ok": true, "turn": "turn-0101", "already": false,
                           "helm": "offline", "queued": true, "pc": pc_unknown()});
    // (name, target, content type, body, status, a piece of the answer or the whole answer)
    #[allow(clippy::type_complexity)]
    let rows: Vec<(&str, String, &str, Vec<u8>, u16, Value)> = vec![
        (
            "a short turn id",
            "/voice/turn?turn=short&mode=chat".into(),
            app_json,
            typed("hi"),
            400,
            json!("turn id"),
        ),
        (
            "no mode",
            "/voice/turn?turn=turn-0100".into(),
            app_json,
            typed("hi"),
            400,
            json!("mode"),
        ),
        (
            "a mode that does not exist",
            "/voice/turn?turn=turn-0100&mode=loud".into(),
            app_json,
            typed("hi"),
            400,
            json!("mode"),
        ),
        (
            "text/plain",
            "/voice/turn?turn=turn-0100&mode=chat".into(),
            "text/plain",
            b"hi".to_vec(),
            415,
            json!("audio/ogg, audio/wav or JSON"),
        ),
        (
            "an empty recording",
            "/voice/turn?turn=turn-0100&mode=conversation".into(),
            "audio/ogg",
            vec![],
            400,
            json!("empty"),
        ),
        (
            "blank typed text",
            "/voice/turn?turn=turn-0100&mode=chat".into(),
            app_json,
            typed("   "),
            400,
            json!("nothing to send"),
        ),
        (
            "typed text over 8000 characters",
            "/voice/turn?turn=turn-0100&mode=chat".into(),
            app_json,
            typed(&long_text),
            400,
            json!("too long"),
        ),
        (
            "a body that is not JSON",
            "/voice/turn?turn=turn-0100&mode=chat".into(),
            app_json,
            b"nope".to_vec(),
            400,
            json!("text"),
        ),
        (
            "a turn that continues an unknown one",
            "/voice/turn?turn=turn-0100&mode=chat&continues=turn-9999".into(),
            app_json,
            typed("hi"),
            400,
            json!("carries on"),
        ),
        (
            "an urgency that is neither quick nor deep",
            "/voice/turn?turn=turn-0100&mode=chat&urgency=hasty".into(),
            app_json,
            typed("hi"),
            400,
            json!("quick or deep"),
        ),
        (
            "an empty urgency",
            "/voice/turn?turn=turn-0100&mode=chat&urgency=".into(),
            app_json,
            typed("hi"),
            400,
            json!("quick or deep"),
        ),
        (
            "131 seconds of audio",
            "/voice/turn?turn=turn-0100&mode=conversation".into(),
            "audio/ogg",
            ogg(131),
            413,
            json!("That recording is too long."),
        ),
        (
            "a body over 8 MiB",
            "/voice/turn?turn=turn-0100&mode=conversation".into(),
            "audio/ogg",
            too_big,
            413,
            json!("That recording is too long."),
        ),
        (
            "a typed turn with Helm offline",
            "/voice/turn?turn=turn-0101&mode=conversation".into(),
            app_json,
            typed("Synthetic question."),
            202,
            status_ok,
        ),
        (
            "the same turn again",
            "/voice/turn?turn=turn-0101&mode=conversation".into(),
            app_json,
            typed("Synthetic question."),
            200,
            json!({"ok": true, "turn": "turn-0101", "already": true, "state": "queued"}),
        ),
        (
            "a recording, 119 seconds, with a content type that has a parameter",
            "/voice/turn?turn=turn-0102&mode=conversation".into(),
            "audio/ogg; codecs=opus",
            ogg(119),
            202,
            json!({"ok": true, "turn": "turn-0102", "already": false,
                   "helm": "offline", "queued": true, "pc": pc_unknown()}),
        ),
        (
            "a third turn with the queue full",
            "/voice/turn?turn=turn-0103&mode=conversation".into(),
            app_json,
            typed("Synthetic question."),
            429,
            json!("Helm is offline and the queue is full, so this wasn't kept."),
        ),
    ];
    for (name, target, ctype, body, status, want) in rows {
        let r = http(&hub, "POST", &target, Some(PHONE), ctype, &body).await;
        assert_eq!(r.status, status, "{name}: {}", r.body);
        match want {
            Value::String(piece) => {
                let said = r.body["error"].as_str().unwrap_or("");
                assert!(said.contains(&piece), "{name}: {said:?} lacks {piece:?}");
            }
            whole => assert_eq!(r.body, whole, "{name}"),
        }
    }

    // The recording reached the speech-to-text server once, as a multipart form with the clip
    // under the name the format gives it.
    uploads_reach(&hub, 1).await;
    let (kind, form) = hub.stt.upload(0);
    assert!(kind.starts_with("multipart/form-data; boundary="), "{kind}");
    for part in [
        "filename=\"turn.ogg\"",
        "Content-Type: audio/ogg",
        "name=\"model\"\r\n\r\nfake-model",
        "name=\"language\"\r\n\r\nen",
    ] {
        assert!(form.contains(part), "{part:?} in {form:?}");
    }
    assert_eq!(
        hub.stt.uploads.lock().unwrap().len(),
        1,
        "nothing else got through"
    );

    // A WAV goes by its own name, and a hub with no speech-to-text refuses a recording and
    // still takes typed turns.
    let hub = start(Opts::default()).await;
    let r = post_turn(&hub, "turn-0104", "", "audio/wav", &wav(3200)).await;
    assert_eq!(r.status, 202);
    uploads_reach(&hub, 1).await;
    let (_, form) = hub.stt.upload(0);
    assert!(form.contains("filename=\"turn.wav\"") && form.contains("Content-Type: audio/wav"));

    let bare = start(Opts {
        stt: false,
        ..Opts::default()
    })
    .await;
    let r = post_turn(&bare, "turn-0105", "", "audio/ogg", &ogg(2)).await;
    assert_eq!(r.status, 503);
    assert_eq!(r.body["error"], "Speech-to-text isn't set up on the hub.");
    let r = post_turn(&bare, "turn-0106", "", "application/json", &typed("hi")).await;
    assert_eq!(r.status, 202);
    let r = http(&bare, "GET", "/voice/status", Some(PHONE), "", &[]).await;
    assert_eq!(r.body["stt"], false);
    // The status says this hub takes an urgency on each turn.
    assert_eq!(r.body["urgency"], json!(true));

    // Recordings waiting to be transcribed share one budget for the whole hub: one that does not
    // fit is refused at once, and a recording gives its share back once it is transcribed.
    let tight = start(Opts {
        audio_budget: 50,
        ..Opts::default()
    })
    .await;
    let r = post_turn(&tight, "turn-0107", "", "audio/wav", &wav(3200)).await;
    assert_eq!((r.status, r.body["error"].as_str()), (429, Some(BUSY)));
    let r = post_turn(&tight, "turn-0108", "", "audio/ogg", &ogg(2)).await;
    assert_eq!(r.status, 202);
    let mut second = 0;
    for _ in 0..30 {
        second = post_turn(&tight, "turn-0109", "", "audio/ogg", &ogg(2))
            .await
            .status;
        if second != 429 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(second, 202, "the first recording gave its share back");
    let r = post_turn(&tight, "turn-0110", "", "application/json", &typed("hi")).await;
    assert_eq!(r.status, 202, "typed turns never count");
}

#[tokio::test]
async fn a_dictation_gives_its_words_back_and_helm_hears_nothing() {
    let hub = start(Opts {
        stt_retry: Duration::from_millis(1),
        ..Opts::default()
    })
    .await;
    let mut helm = pc(&hub).await;
    let (mut live, _) = phone(&hub, PHONE_APP, 0, true).await;
    let too_long = json!({"error": "That recording is too long."});
    let failed = json!({ "error": STT_FAILED });
    // (name, what the speech server answers, content type, body, status, the whole answer)
    #[allow(clippy::type_complexity)]
    let rows: Vec<(&str, (u16, &str), &str, Vec<u8>, u16, Value)> = vec![
        (
            "words, trimmed",
            (200, " Synthetic words.\n"),
            "audio/ogg; codecs=opus",
            ogg(119),
            200,
            json!({"ok": true, "text": "Synthetic words."}),
        ),
        (
            "a WAV",
            (200, "Synthetic words."),
            "audio/wav",
            wav(3200),
            200,
            json!({"ok": true, "text": "Synthetic words."}),
        ),
        (
            "silence",
            (200, ""),
            "audio/ogg",
            ogg(2),
            200,
            json!({"ok": true, "text": ""}),
        ),
        (
            "a speech server that is down",
            (503, ""),
            "audio/ogg",
            ogg(2),
            503,
            failed.clone(),
        ),
        (
            "a speech server that fails",
            (500, "broken"),
            "audio/ogg",
            ogg(2),
            503,
            failed,
        ),
        (
            "typed text",
            (200, "x"),
            "application/json",
            typed("hi"),
            415,
            json!({"error": "Send audio/ogg or audio/wav."}),
        ),
        (
            "an empty recording",
            (200, "x"),
            "audio/ogg",
            vec![],
            400,
            json!({"error": "That recording is empty."}),
        ),
        (
            "131 seconds of audio",
            (200, "x"),
            "audio/ogg",
            ogg(131),
            413,
            too_long.clone(),
        ),
        (
            "a body over 8 MiB",
            (200, "x"),
            "audio/ogg",
            vec![0u8; 8 * 1024 * 1024 + 1024],
            413,
            too_long,
        ),
    ];
    for (name, (code, says), ctype, body, status, want) in rows {
        hub.stt.says(code, says);
        let r = dictate(&hub, ctype, &body).await;
        assert_eq!((r.status, r.body), (status, want), "{name}");
    }
    // Three were heard and two failed (the 503 was tried twice); the refused ones never left.
    assert_eq!(hub.stt.count(), 6);
    assert!(hub.stt.upload(1).1.contains("filename=\"turn.wav\""));
    // None of it was a turn: Helm and the phone's live socket heard nothing.
    for ws in [&mut helm, &mut live] {
        let heard = frames(&drain(ws, 300).await);
        let about = |f: &&Value| f["type"] == "voice" || f["type"] == "turn";
        assert_eq!(heard.iter().find(about), None);
    }

    let bare = start(Opts {
        stt: false,
        ..Opts::default()
    })
    .await;
    let r = dictate(&bare, "audio/ogg", &ogg(2)).await;
    assert_eq!(r.status, 503);
    assert_eq!(r.body["error"], "Speech-to-text isn't set up on the hub.");
}

#[tokio::test]
async fn a_dictation_shares_the_budget_and_the_queue_with_spoken_turns() {
    // Over the budget it is refused at once; a phone that hangs up gives its share back while the
    // server is still busy with what it sent.
    let hub = start(Opts {
        audio_budget: 50,
        ..Opts::default()
    })
    .await;
    let r = dictate(&hub, "audio/wav", &wav(3200)).await;
    assert_eq!((r.status, r.body["error"].as_str()), (429, Some(BUSY)));
    hub.stt.thinks_for(2_000);
    let clips = [ogg(2), ogg(3)];
    let gone = dictate_and_hold(&hub, &clips[0]).await;
    uploads_reach(&hub, 1).await;
    let since = std::time::Instant::now();
    let r = dictate(&hub, "audio/ogg", &clips[1]).await;
    assert_eq!(r.status, 429, "the first one holds its share");
    drop(gone);
    within_2s("the share to come back", || {
        hub.bridge().reserve_audio(50).is_some()
    })
    .await;
    assert!(
        since.elapsed() < Duration::from_millis(1_500),
        "it came back before the server was done"
    );
    // The next one still waits until the server is done with the abandoned one.
    hub.stt.thinks_for(0);
    let r = dictate(&hub, "audio/ogg", &clips[1]).await;
    assert_eq!(r.status, 200);
    assert!(
        since.elapsed() > Duration::from_millis(1_500),
        "one recording at a time"
    );
    assert_eq!(hub.stt.order(&clips), [Some(0), Some(1)]);

    // One queue, first come first served, turns and dictations alike; one whose phone hangs up
    // while it waits never reaches the server.
    let hub = start(Opts::default()).await;
    hub.stt.thinks_for(600);
    let clips = [ogg(2), ogg(3), ogg(4), ogg(5)];
    let r = post_turn(&hub, "turn-0301", "", "audio/ogg", &clips[0]).await;
    assert_eq!(r.status, 202);
    uploads_reach(&hub, 1).await;
    let gone = dictate_and_hold(&hub, &clips[1]).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    let (dictated, turned) = tokio::join!(dictate(&hub, "audio/ogg", &clips[2]), async {
        tokio::time::sleep(Duration::from_millis(100)).await;
        drop(gone);
        post_turn(&hub, "turn-0302", "", "audio/ogg", &clips[3]).await
    });
    assert_eq!((dictated.status, turned.status), (200, 202));
    uploads_reach(&hub, 3).await;
    assert_eq!(hub.stt.order(&clips), [Some(0), Some(2), Some(3)]);
}

#[tokio::test]
async fn a_dictation_that_takes_too_long_ends_at_its_limit() {
    let hub = start(Opts {
        dictate_limit: Duration::from_millis(400),
        ..Opts::default()
    })
    .await;
    hub.stt.thinks_for(5_000);
    let since = std::time::Instant::now();
    let r = dictate(&hub, "audio/ogg", &ogg(2)).await;
    assert_eq!((r.status, r.body), (504, json!({ "error": STT_SLOW })));
    // The call to the server ended with it, so what comes next does not wait for the server.
    hub.stt.thinks_for(0);
    within_2s("the place to be free", || {
        hub.bridge().reserve_audio(AUDIO_BUDGET).is_some()
    })
    .await;
    let r = post_turn(&hub, "turn-0401", "", "audio/ogg", &ogg(3)).await;
    assert_eq!(r.status, 202);
    uploads_reach(&hub, 2).await;
    assert!(since.elapsed() < Duration::from_secs(4), "it was let go");

    // The wait for its place counts too: behind a long turn it is told in time.
    hub.stt.thinks_for(1_500);
    let r = post_turn(&hub, "turn-0402", "", "audio/ogg", &ogg(4)).await;
    assert_eq!(r.status, 202);
    uploads_reach(&hub, 3).await;
    assert_eq!(dictate(&hub, "audio/ogg", &ogg(5)).await.status, 504);
    assert_eq!(hub.stt.count(), 3, "it never reached the server");
}

#[tokio::test]
async fn a_spoken_turn_goes_to_helm_and_the_answer_comes_back() {
    let hub = start(Opts {
        stt_retry: Duration::from_millis(5),
        ..Opts::default()
    })
    .await;
    let mut helm = pc(&hub).await;
    let (mut me, welcome) = phone(&hub, PHONE, 0, true).await;
    assert_eq!(
        (
            welcome["helm"].as_str(),
            welcome["seq"].as_u64(),
            welcome["version"].as_u64()
        ),
        (Some("online"), Some(0), Some(1))
    );
    // Helm is told the talk screen is open.
    let presence = next_where(&mut helm, "presence", is("voice_presence")).await;
    assert_eq!(
        (presence["live"].as_bool(), presence["mode"].as_str()),
        (Some(true), Some("conversation"))
    );

    // The recording is transcribed, the transcript told to the phone and the turn sent to Helm.
    hub.stt.says(200, "Synthetic question one.");
    let t1 = id("turn", 1);
    // This one asks for the quick lane: the hub keeps it and passes it down to Helm.
    let r = post_turn(&hub, &t1, "&urgency=quick", "audio/ogg", &ogg(3)).await;
    assert_eq!(r.status, 202);
    assert_eq!(
        r.body,
        json!({"ok": true, "turn": t1, "already": false, "helm": "online", "queued": true})
    );
    next_where(&mut me, "transcribing", turn_is(t1.clone(), "transcribing")).await;
    let heard = next_where(&mut me, "heard", turn_is(t1.clone(), "heard")).await;
    assert_eq!(heard["transcript"], "Synthetic question one.");
    assert_eq!(heard["seq"], 1);
    let v = next_where(&mut helm, "the voice frame", is("voice")).await;
    assert_eq!(
        (
            v["id"].as_str(),
            v["mode"].as_str(),
            v["text"].as_str(),
            v["source"].as_str()
        ),
        (
            Some(t1.as_str()),
            Some("conversation"),
            Some("Synthetic question one."),
            Some("speech")
        )
    );
    assert_eq!(
        (&v["ageMinutes"], &v["continues"], &v["urgency"]),
        (&Value::Null, &Value::Null, &json!("quick"))
    );
    assert!(v["sentAt"].as_i64().unwrap() > 0);

    // Helm takes it and shows its working line.
    send(&mut helm, json!({"type": "voice_ack", "id": t1})).await;
    next_where(&mut me, "delivered", turn_is(t1.clone(), "delivered")).await;
    send(
        &mut helm,
        json!({"type": "voice_status", "turn": t1, "text": "Thinking"}),
    )
    .await;
    let status = next_where(&mut me, "status", is("status")).await;
    assert_eq!(
        (status["turn"].as_str(), status["text"].as_str()),
        (Some(t1.as_str()), Some("Thinking"))
    );

    // The answer, with one attachment sent before it, is stored under the next seq.
    let r1 = id("reply", 1);
    send(&mut helm, link(&r1, 1)).await;
    send(
        &mut helm,
        answer(&r1, Some(t1.as_str()), "Synthetic answer one.", 1),
    )
    .await;
    let reply = next_where(&mut me, "reply", is("reply")).await;
    assert_eq!(
        (
            reply["seq"].as_u64(),
            reply["kind"].as_str(),
            reply["mode"].as_str()
        ),
        (Some(2), Some("reply"), Some("conversation"))
    );
    assert_eq!(
        (reply["id"].as_str(), reply["turn"].as_str()),
        (Some(r1.as_str()), Some(t1.as_str()))
    );
    assert_eq!(
        reply["sentences"][1],
        json!({"n": 2, "text": "Want the details?"})
    );
    assert_eq!(reply["text"], "Synthetic answer one. Want the details?");
    assert_eq!(
        reply["attachments"],
        json!([{"kind": "link", "title": "The page", "url": "https://example.test/page"}])
    );
    assert_eq!(
        (&reply["about"], reply["conversation"].as_str()),
        (&Value::Null, Some("c-synthetic"))
    );
    send(&mut me, json!({"type": "ack", "seq": 2})).await;

    // What the phone played goes to Helm.
    let body = json!({"reports": [{"reply": r1, "state": "partial", "sentence": 2,
                                   "charOffset": 5, "at": 1_800_000_000_000i64}]});
    let r = http(
        &hub,
        "POST",
        "/voice/heard",
        Some(PHONE),
        "application/json",
        body.to_string().as_bytes(),
    )
    .await;
    assert_eq!(
        (r.status, &r.body),
        (200, &json!({"ok": true, "forwarded": 1}))
    );
    let heard = next_where(&mut helm, "voice_heard", is("voice_heard")).await;
    assert_eq!(heard["reports"][0]["state"], "partial");
    assert_eq!(heard["reports"][0]["sentence"], 2);

    // The screen changes reach Helm too.
    send(
        &mut me,
        json!({"type": "presence", "live": false, "mode": "chat"}),
    )
    .await;
    let presence = next_where(&mut helm, "presence", |f| {
        f["type"] == "voice_presence" && f["live"] == false
    })
    .await;
    assert_eq!(presence["mode"], "chat");

    // Helm speaks first: news carries no turn and says which chat it is about.
    let r2 = id("reply", 2);
    send(&mut helm, answer(&r2, None, "The build finished.", 0)).await;
    let news = next_where(&mut me, "news", |f| {
        f["type"] == "reply" && f["kind"] == "notify"
    })
    .await;
    assert_eq!(
        (
            news["seq"].as_u64(),
            news["about"].clone(),
            news["turn"].clone()
        ),
        (Some(3), json!({"chat": "Build"}), Value::Null)
    );

    // Cancelling a turn Helm took tells Helm to stop it.
    send(&mut me, json!({"type": "cancel", "turn": t1})).await;
    let stop = next_where(&mut helm, "voice_stop", is("voice_stop")).await;
    assert_eq!(stop["turn"], t1.as_str());

    // Cancelling one Helm has not acknowledged drops it and tells Helm in case it was taken.
    let t2 = id("turn", 2);
    let r = post_turn(
        &hub,
        &t2,
        "",
        "application/json",
        &typed("Synthetic second."),
    )
    .await;
    assert_eq!(r.status, 202);
    next_where(&mut helm, "turn 2", |f| {
        f["type"] == "voice" && f["id"] == t2.as_str()
    })
    .await;
    send(&mut me, json!({"type": "cancel", "turn": t2})).await;
    let cancelled = next_where(&mut me, "cancelled", turn_is(t2.clone(), "cancelled")).await;
    assert!(cancelled["seq"].as_u64().is_some(), "kept for the phone");
    let stop = next_where(&mut helm, "voice_stop", is("voice_stop")).await;
    assert_eq!(stop["turn"], t2.as_str());

    // A turn Helm does not acknowledge is sent again 45 s later, and a turn that carries on
    // another says so.
    let t3 = id("turn", 3);
    post_turn(
        &hub,
        &t3,
        "",
        "application/json",
        &typed("Synthetic third."),
    )
    .await;
    let is_t3 = |f: &Value| f["type"] == "voice" && f["id"] == t3.as_str();
    next_where(&mut helm, "turn 3", is_t3).await;
    hub.bridge().tick(now_ms() + 46_000);
    next_where(&mut helm, "turn 3 again", is_t3).await;
    send(&mut helm, json!({"type": "voice_ack", "id": t3})).await;
    next_where(&mut me, "delivered", turn_is(t3.clone(), "delivered")).await;
    let t4 = id("turn", 4);
    let extra = format!("&continues={t3}");
    let r = post_turn(
        &hub,
        &t4,
        &extra,
        "application/json",
        &typed("Synthetic fourth."),
    )
    .await;
    assert_eq!(r.status, 202);
    let v = next_where(&mut helm, "turn 4", |f| {
        f["type"] == "voice" && f["id"] == t4.as_str()
    })
    .await;
    assert_eq!(
        (v["continues"].as_str(), v["source"].as_str()),
        (Some(t3.as_str()), Some("typed"))
    );

    // What the speech-to-text server answers decides the turn's state, and its own words never
    // reach the phone. A failed turn can be sent again; one with nothing heard cannot. Trouble
    // that looks passing (502, 503) costs one retry; a model that cannot load does not.
    for (n, status, text, state, message, tries) in [
        (10, 200u16, "Synthetic words.", "heard", None, 1),
        (11, 500, "model not loaded", "failed", Some(STT_FAILED), 1),
        (12, 200, "{\"text\": \"  \"}", "empty", None, 1),
        // Trouble that should pass holds the recording and promises it will be done later.
        (13, 502, "busy, try again", "failed", Some(VOICE_HELD), 2),
        (14, 503, "not ready", "failed", Some(VOICE_HELD), 2),
    ] {
        let before = hub.stt.count();
        hub.stt.says(status, text);
        let turn = id("turn", n);
        let r = post_turn(&hub, &turn, "", "audio/ogg", &ogg(1)).await;
        assert_eq!(r.status, 202, "{state}");
        let f = next_where(&mut me, state, |f| {
            f["type"] == "turn" && f["turn"] == turn.as_str() && (f["state"] == state)
        })
        .await;
        assert_eq!(f["message"].as_str(), message, "{state}");
        assert_eq!(hub.stt.count(), before + tries, "{n} ({status}) uploads");
    }
    hub.stt.says(200, "Synthetic words.");
    let retry = post_turn(&hub, &id("turn", 11), "", "audio/ogg", &ogg(1)).await;
    assert_eq!(
        (retry.status, retry.body["already"].clone()),
        (202, json!(false))
    );
    let again = post_turn(&hub, &id("turn", 12), "", "audio/ogg", &ogg(1)).await;
    assert_eq!(
        (again.status, again.body["state"].clone()),
        (200, json!("empty"))
    );
}

#[tokio::test]
async fn a_standing_speech_outage_tells_the_phone_since_when() {
    let hub = start(Opts {
        stt_retry: Duration::from_millis(5),
        stt_seen_ok: Some(now_ms() - 5 * 60_000),
        ..Opts::default()
    })
    .await;
    let (mut me, _welcome) = phone(&hub, PHONE, 0, true).await;
    hub.stt.says(503, "not ready");
    let t = id("turn", 1);
    post_turn(&hub, &t, "", "audio/ogg", &ogg(1)).await;
    let f = next_where(&mut me, "failed", turn_is(t.clone(), "failed")).await;
    let msg = f["message"].as_str().unwrap();
    assert!(
        msg.starts_with(VOICE_HELD) && msg.contains("unreachable since "),
        "{msg}"
    );
    assert_eq!(hub.stt.count(), 2, "the 503 was tried twice");
}

#[tokio::test]
async fn a_held_voice_note_goes_through_when_the_health_probe_sees_the_server_back() {
    let hub = start(Opts {
        stt_retry: Duration::from_millis(5),
        ..Opts::default()
    })
    .await;
    let (mut me, _welcome) = phone(&hub, PHONE, 0, true).await;
    hub.stt.says(503, "not ready");
    let t = id("turn", 1);
    post_turn(&hub, &t, "", "audio/ogg", &ogg(1)).await;
    let f = next_where(&mut me, "failed", turn_is(t.clone(), "failed")).await;
    assert_eq!(f["message"].as_str().unwrap(), VOICE_HELD);
    assert_eq!(
        hub.stt.count(),
        2,
        "one try and the quick retry, then it waits"
    );
    // The health probe sees the server answering again: the held recording goes by itself.
    hub.stt.says(200, "Back to you.");
    hub.bridge().stt_back(now_ms());
    let h = next_where(&mut me, "heard", turn_is(t.clone(), "heard")).await;
    assert_eq!(h["transcript"], "Back to you.");
    assert_eq!(hub.stt.count(), 3, "the held note was uploaded again");
}

#[tokio::test]
async fn the_speech_outage_names_itself_to_the_pc_once_per_gap() {
    let hub = start(Opts::default()).await;
    let mut pc = pc(&hub).await;
    let health = hub.stt_health.clone().expect("the speech line is on");
    let heal = Heal::new(health.clone(), hub.lines.clone(), 1);
    // A fine server tells nobody anything.
    heal.tick(now_ms());
    assert!(drain(&mut pc, 50).await.is_empty());
    // The outage opens with one frame; still down later in the gap, nothing new.
    let t = now_ms();
    health.note_down(t, "its health address does not answer");
    heal.tick(t);
    let f = next_where(&mut pc, "service_down", is("service_down")).await;
    assert_eq!(
        (f["service"].as_str(), f["personId"].as_str()),
        (Some(SERVICE), Some("1"))
    );
    assert!(f["detail"].as_str().unwrap().contains("health address"));
    assert_eq!(f["since"].as_str().unwrap().len(), 5, "{f}");
    heal.tick(t + FRAME_GAP_MS / 2);
    assert!(
        drain(&mut pc, 50).await.is_empty(),
        "not twice inside the gap"
    );
    // Past the gap: one more. The recovery edge asks the bridge for its held notes and tells
    // the PC the outage is over, so the alert closes itself.
    heal.tick(t + FRAME_GAP_MS + 1);
    next_where(&mut pc, "service_down again", is("service_down")).await;
    health.note_ok(t + FRAME_GAP_MS + 2);
    heal.tick(t + FRAME_GAP_MS + 2);
    let up = next_where(&mut pc, "service_up", is("service_up")).await;
    assert_eq!(up["service"].as_str(), Some(SERVICE));
    assert_eq!(up["personId"].as_str(), Some("1"));
    assert_eq!(up["since"].as_str().unwrap().len(), 5, "{up}");
    assert_eq!(up["back"].as_str().unwrap().len(), 5, "{up}");
    assert!(
        drain(&mut pc, 50).await.is_empty(),
        "one recovery frame per outage"
    );
}

/// Poll `cond` every 100 ms for 2 s (things done on another task land asynchronously).
async fn within_2s(what: &str, cond: impl Fn() -> bool) {
    for _ in 0..20 {
        if cond() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("{what} did not happen within 2 s");
}

#[tokio::test]
async fn a_pc_heartbeat_outranks_probe_misses_and_silence_opens_an_outage_after_nine_minutes() {
    let hub = start(Opts::default()).await;
    let health = hub.stt_health.clone().expect("the speech line is on");
    // The lines know the speech server: its health, and its port for every `welcome`.
    hub.lines.bind_speech(health.clone(), 18950);
    let mut pc = connect(&hub, "/relay", Some(LINE)).await.expect("the line");
    let welcome = next_where(&mut pc, "welcome", is("welcome")).await;
    assert_eq!(
        welcome["speechPort"], 18950,
        "the welcome names the health port so the PC can check its own loopback"
    );
    send(&mut pc, json!({"type": "speech_beat", "up": true})).await;
    within_2s("the heartbeat was noted", || health.beat_fresh(now_ms())).await;
    // Probe misses while a fresh up beat stands are path hints: nine and a half minutes of them
    // open nothing, and the watch sends nothing to the PC.
    let heal = Heal::new(health.clone(), hub.lines.clone(), 1).with_port(Some(18950));
    let t = now_ms();
    health.note_failed(t, "its health address does not answer");
    health.note_failed(t + 270_000, "its health address does not answer");
    health.note_failed(t + 360_000, "its health address does not answer");
    heal.tick(t + 540_000);
    assert!(
        !health.is_down(),
        "the fresh heartbeat outranks the probe misses"
    );
    assert!(drain(&mut pc, 100).await.is_empty(), "nothing is announced");
    // Past nine minutes of misses the beat has gone stale and the run spans nine: an outage opens,
    // naming the port so the PC can check for itself.
    health.note_failed(t + 600_000, "its health address does not answer");
    heal.tick(t + 600_000);
    let down = next_where(&mut pc, "service_down", is("service_down")).await;
    assert_eq!(down["port"], 18950);
    assert_eq!(down["service"].as_str(), Some(SERVICE));
    // The PC says up again: the outage ends, and the recovery frame follows.
    send(&mut pc, json!({"type": "speech_beat", "up": true})).await;
    within_2s("the up beat closed the outage", || !health.is_down()).await;
    heal.tick(now_ms());
    let up = next_where(&mut pc, "service_up", is("service_up")).await;
    assert_eq!(up["service"].as_str(), Some(SERVICE));
    // A down beat opens an outage at once, carrying the PC's own words.
    send(
        &mut pc,
        json!({"type": "speech_beat", "up": false, "detail": "x"}),
    )
    .await;
    within_2s("the down beat opened the outage", || health.is_down()).await;
    heal.tick(now_ms());
    let down = next_where(&mut pc, "service_down with the PC's words", |f| {
        f["type"] == "service_down" && f["detail"] == "x"
    })
    .await;
    assert_eq!(down["port"], 18950);
}

#[tokio::test]
async fn turns_wait_while_helm_is_offline_and_a_turn_helm_never_takes_expires() {
    let hub = start(Opts {
        queue_lifetime: Duration::from_secs(60),
        ..Opts::default()
    })
    .await;
    let (mut me, welcome) = phone(&hub, PHONE, 0, true).await;
    assert_eq!(welcome["helm"], "offline");

    let t1 = id("turn", 1);
    let r = post_turn(
        &hub,
        &t1,
        "",
        "application/json",
        &typed("Synthetic question."),
    )
    .await;
    assert_eq!(
        (r.status, r.body["helm"].clone(), r.body["queued"].clone()),
        (202, json!("offline"), json!(true))
    );
    next_where(&mut me, "queued", turn_is(t1.clone(), "queued")).await;
    let again = post_turn(
        &hub,
        &t1,
        "",
        "application/json",
        &typed("Synthetic question."),
    )
    .await;
    assert_eq!(
        (again.status, again.body["state"].clone()),
        (200, json!("queued"))
    );

    // Helm comes up: the phone hears of it, Helm gets the turn fresh, and its ack reaches the phone.
    let mut helm = pc(&hub).await;
    next_where(&mut me, "helm online", |f| {
        f["type"] == "helm" && f["state"] == "online"
    })
    .await;
    let v = next_where(&mut helm, "the turn", is("voice")).await;
    assert_eq!(
        (v["id"].as_str(), v["source"].as_str(), v["text"].as_str()),
        (
            Some(t1.as_str()),
            Some("typed"),
            Some("Synthetic question.")
        )
    );
    assert_eq!(v["ageMinutes"], Value::Null);
    send(&mut helm, json!({"type": "voice_ack", "id": t1})).await;
    next_where(&mut me, "delivered", turn_is(t1.clone(), "delivered")).await;

    // A turn Helm never acknowledges expires after the queue time. The phone is told, the state
    // is kept for a phone that reconnects, and the same id may be tried again.
    let t2 = id("turn", 2);
    post_turn(
        &hub,
        &t2,
        "",
        "application/json",
        &typed("Synthetic unanswered."),
    )
    .await;
    next_where(&mut helm, "turn 2", |f| {
        f["type"] == "voice" && f["id"] == t2.as_str()
    })
    .await;
    hub.bridge().tick(now_ms() + 61_000);
    let expired = next_where(&mut me, "expired", turn_is(t2.clone(), "expired")).await;
    assert_eq!(expired["message"], EXPIRED);
    let (mut me2, _) = phone(&hub, PHONE, 0, false).await;
    next_where(&mut me2, "expired again", turn_is(t2.clone(), "expired")).await;
    let r = post_turn(
        &hub,
        &t2,
        "",
        "application/json",
        &typed("Synthetic unanswered."),
    )
    .await;
    assert_eq!((r.status, r.body["already"].clone()), (202, json!(false)));

    // The line drops: the phone hears that too.
    drop(helm);
    next_where(&mut me2, "helm offline", |f| {
        f["type"] == "helm" && f["state"] == "offline"
    })
    .await;
    let status = http(&hub, "GET", "/voice/status", Some(PHONE), "", &[]).await;
    assert_eq!(
        status.body,
        json!({"ok": true, "helm": "offline", "version": 1, "urgency": true, "transcribe": true, "stt": true, "pc": pc_unknown()})
    );
}

/// While Helm is offline the phone is told what the PC is doing about it, and can ask the hub to
/// start Helm (a launcher is up) or wake the PC (the hub knows how and is set up to). The hub
/// picks the machine itself.
#[tokio::test]
async fn the_phone_is_told_about_the_pc_and_can_start_or_wake_it() {
    let hub = start(Opts::default()).await;
    let (mut me, welcome) = phone(&hub, PHONE, 0, true).await;
    assert_eq!(welcome["pc"], pc_unknown());
    let ask = |action: &'static str| {
        let body = json!({ "action": action }).to_string().into_bytes();
        let hub = &hub;
        async move {
            http(
                hub,
                "POST",
                "/voice/pc",
                Some(PHONE),
                "application/json",
                &body,
            )
            .await
        }
    };
    // Nothing to start or wake yet, and a request that is not one.
    for (action, status) in [("start", 409), ("wake", 409), ("dance", 400)] {
        assert_eq!(ask(action).await.status, status, "{action}");
    }
    let no_token = http(&hub, "POST", "/voice/pc", None, "application/json", b"{}").await;
    assert_eq!(no_token.status, 401);

    // A launcher comes up on the PC and says how to wake it; the phone is told it is closed.
    let mut launcher = connect(&hub, "/launcher", Some(LINE))
        .await
        .expect("the launcher line");
    let welcome = next_where(&mut launcher, "welcome", is("welcome")).await;
    assert_eq!(welcome["machine"], "helm-line");
    send(
        &mut launcher,
        json!({"type": "hello", "version": 1, "helmRunning": false,
               "wake": {"mac": "aa:bb:cc:dd:ee:ff", "broadcast": "192.168.1.255"}}),
    )
    .await;
    let closed = next_where(&mut me, "the PC is closed", |f| {
        f["type"] == "helm" && f["pc"]["state"] == "closed"
    })
    .await;
    assert_eq!(
        closed["pc"],
        json!({"state": "closed", "machine": "helm-line", "canStart": true, "canWake": false})
    );
    let status = http(&hub, "GET", "/voice/status", Some(PHONE), "", &[]).await;
    assert_eq!(status.body["pc"], closed["pc"]);

    // Start: the launcher is asked once, the answer says it is starting, and a second try
    // within two minutes is held back.
    let started = ask("start").await;
    assert_eq!(started.status, 202, "{}", started.body);
    assert_eq!(started.body["pc"]["state"], "starting");
    let launch = next_where(&mut launcher, "launch", is("launch")).await;
    assert_eq!(launch["reason"], "button");
    assert_eq!(ask("start").await.status, 429);
    next_where(&mut me, "the PC is starting", |f| {
        f["type"] == "helm" && f["pc"]["state"] == "starting"
    })
    .await;

    // The launcher goes. The hub can wake the PC only once it is set up to, and only on a tap.
    drop(launcher);
    let machine = hub
        .lines
        .registry()
        .lock()
        .unwrap()
        .find_client("helm-line", None)
        .unwrap()
        .id;
    for _ in 0..100 {
        if hub.lines.launchers().state(machine).is_none() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(ask("wake").await.status, 409, "waking is off");
    let target = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let port = target.local_addr().unwrap().port();
    hub.lines
        .launchers()
        .set_wake(Wake::udp(Some("127.0.0.1".parse().unwrap()), port));
    let woke = ask("wake").await;
    assert_eq!(woke.status, 202, "{}", woke.body);
    let mut packet = [0u8; 200];
    let (n, _) = tokio::time::timeout(Duration::from_secs(5), target.recv_from(&mut packet))
        .await
        .expect("the magic packet")
        .unwrap();
    assert_eq!(n, 102);
    assert!(packet[..6].iter().all(|b| *b == 0xff));
    assert!(packet[6..n]
        .chunks(6)
        .all(|c| c == [0xaa, 0xbb, 0xcc, 0xdd, 0xee, 0xff]));
    assert_eq!(ask("wake").await.status, 429);
}

#[tokio::test]
async fn replies_wait_for_the_phone_replay_in_order_and_acks_free_them() {
    let hub = start(Opts::default()).await;
    let mut helm = pc(&hub).await;
    // Three pieces of news while no phone is connected. The first has its attachment in time; the
    // second's waits past 60 s for a reply that comes later and is left out.
    let (r1, r2, r3) = (id("reply", 1), id("reply", 2), id("reply", 3));
    send(&mut helm, link(&r1, 1)).await;
    send(&mut helm, answer(&r1, None, "Synthetic one.", 1)).await;
    send(&mut helm, link(&r2, 1)).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    hub.bridge().tick(now_ms() + 61_000);
    send(&mut helm, answer(&r2, None, "Synthetic two.", 1)).await;
    send(&mut helm, answer(&r3, None, "Synthetic three.", 0)).await;
    send(
        &mut helm,
        answer(&r3, None, "Synthetic three, sent again.", 0),
    )
    .await;
    tokio::time::sleep(Duration::from_millis(300)).await;

    // The phone connects with nothing: it is told the newest seq and sent everything in order.
    let (mut me, welcome) = phone(&hub, PHONE, 0, false).await;
    assert_eq!(welcome["seq"], 3);
    let mut got = Vec::new();
    for _ in 0..3 {
        got.push(next_where(&mut me, "a reply", is("reply")).await);
    }
    let shape: Vec<(u64, &str, usize)> = got
        .iter()
        .map(|f| {
            (
                f["seq"].as_u64().unwrap(),
                f["id"].as_str().unwrap(),
                f["attachments"].as_array().unwrap().len(),
            )
        })
        .collect();
    assert_eq!(
        shape,
        [
            (1, r1.as_str(), 1),
            (2, r2.as_str(), 0),
            (3, r3.as_str(), 0)
        ]
    );
    assert_eq!(
        got[2]["text"], "Synthetic three. Want the details?",
        "a reply sent again is kept once"
    );
    assert!(drain(&mut me, 300).await.is_empty(), "nothing more");

    // An ack is cumulative; a reconnect names what it holds and the older socket is closed.
    send(&mut me, json!({"type": "ack", "seq": 2})).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    let (mut again, welcome) = phone(&hub, PHONE, 2, false).await;
    assert_eq!(welcome["seq"], 3);
    let replay = frames(&drain(&mut again, 300).await);
    assert_eq!(
        replay
            .iter()
            .map(|f| f["seq"].as_u64().unwrap())
            .collect::<Vec<_>>(),
        [3]
    );
    assert_eq!(
        closed_with(&drain(&mut me, 300).await),
        Some((4000, "replaced".to_owned()))
    );
    send(&mut again, json!({"type": "ack", "seq": 3})).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    let (mut empty, _) = phone(&hub, PHONE, 0, false).await;
    assert!(
        frames(&drain(&mut empty, 300).await).is_empty(),
        "everything was acknowledged"
    );

    // A hub that restarted starts its seqs from the clock, above the phone's lastSeq: the phone
    // keeps its place, and the next reply arrives above it and is sent.
    let fresh = start(Opts {
        seq_base: 5_000,
        ..Opts::default()
    })
    .await;
    let mut helm = pc(&fresh).await;
    let (mut me, welcome) = phone(&fresh, PHONE, 41, true).await;
    assert_eq!(welcome["seq"], 5_000);
    send(
        &mut helm,
        answer(&id("reply", 7), None, "Synthetic after a restart.", 0),
    )
    .await;
    let reply = next_where(&mut me, "reply", is("reply")).await;
    assert_eq!(reply["seq"], 5_001);
    // An entry the phone never acknowledges is forgotten after the outbox time (2 hours).
    fresh.bridge().tick(now_ms() + 121 * 60_000);
    let (mut late, _) = phone(&fresh, PHONE, 0, false).await;
    assert!(frames(&drain(&mut late, 300).await).is_empty());
}

#[tokio::test]
async fn two_phones_of_one_person_keep_their_own_socket_acks_and_screen() {
    let hub = start(Opts::default()).await;
    let mut helm = pc(&hub).await;
    let (mut phone_a, _) = phone(&hub, PHONE, 0, true).await;
    let (mut tablet, _) = phone(&hub, TABLET, 0, true).await;
    let quiet = drain(&mut phone_a, 300).await;
    assert!(
        quiet.is_empty(),
        "a second token did not push the first off: {quiet:?}"
    );

    // News reaches both. The phone acking it does not free it for the tablet.
    let r1 = id("reply", 1);
    send(&mut helm, answer(&r1, None, "Synthetic news.", 0)).await;
    next_where(&mut phone_a, "news", is("reply")).await;
    next_where(&mut tablet, "news", is("reply")).await;
    send(&mut phone_a, json!({"type": "ack", "seq": 1})).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    let (mut tablet2, _) = phone(&hub, TABLET, 0, true).await;
    assert_eq!(
        closed_with(&drain(&mut tablet, 300).await),
        Some((4000, "replaced".to_owned()))
    );
    next_where(&mut tablet2, "the replay", is("reply")).await;
    send(&mut tablet2, json!({"type": "ack", "seq": 1})).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    let (mut phone_b, _) = phone(&hub, PHONE, 0, true).await;
    assert!(
        frames(&drain(&mut phone_b, 300).await).is_empty(),
        "both have it now"
    );

    // Helm hears "not live" only when the last screen in front goes.
    drain(&mut helm, 300).await;
    send(
        &mut phone_b,
        json!({"type": "presence", "live": false, "mode": "chat"}),
    )
    .await;
    let seen = frames(&drain(&mut helm, 400).await);
    assert!(
        seen.iter().all(|f| f["type"] != "voice_presence"),
        "the tablet is still in front: {seen:?}"
    );
    send(
        &mut tablet2,
        json!({"type": "presence", "live": false, "mode": "chat"}),
    )
    .await;
    let presence = next_where(&mut helm, "presence", |f| {
        f["type"] == "voice_presence" && f["live"] == false
    })
    .await;
    assert_eq!(presence["mode"], "chat");
}

#[tokio::test]
async fn status_fresh_and_heard_reports() {
    let hub = start(Opts::default()).await;
    let get = |target: &'static str| http(&hub, "GET", target, Some(PHONE), "", &[]);
    assert_eq!(
        get("/voice/status").await.body,
        json!({"ok": true, "helm": "offline", "version": 1, "urgency": true, "transcribe": true, "stt": true, "pc": pc_unknown()})
    );
    let fresh = http(&hub, "POST", "/voice/fresh", Some(PHONE), "", &[]).await;
    assert_eq!(
        (
            fresh.status,
            fresh.body["error"].clone(),
            fresh.body["pc"].clone()
        ),
        (409, json!("Helm is offline."), pc_unknown())
    );

    // Reports are checked, and with Helm offline kept: the latest per reply wins (a later "all"
    // replaces an earlier "partial", an older report does not replace a newer one).
    let heard = |reports: Value| {
        let body = json!({ "reports": reports }).to_string().into_bytes();
        let hub = &hub;
        async move {
            http(
                hub,
                "POST",
                "/voice/heard",
                Some(PHONE),
                "application/json",
                &body,
            )
            .await
        }
    };
    let many: Vec<Value> = (0..51)
        .map(|_| json!({"reply": "reply-0001", "state": "all"}))
        .collect();
    for (name, bad) in [
        ("none", json!([])),
        (
            "a state that does not exist",
            json!([{"reply": "reply-0001", "state": "most"}]),
        ),
        ("a short reply id", json!([{"reply": "x", "state": "all"}])),
        ("51 of them", json!(many)),
    ] {
        assert_eq!(heard(bad).await.status, 400, "{name}");
    }
    let not_json = http(
        &hub,
        "POST",
        "/voice/heard",
        Some(PHONE),
        "application/json",
        b"nope",
    )
    .await;
    assert_eq!(not_json.status, 400);
    let huge = vec![b' '; 65 * 1024];
    let r = http(
        &hub,
        "POST",
        "/voice/heard",
        Some(PHONE),
        "application/json",
        &huge,
    )
    .await;
    assert_eq!(r.status, 413);
    for report in [
        json!({"reply": "reply-0001", "state": "partial", "sentence": 2, "at": 10}),
        json!({"reply": "reply-0001", "state": "all", "at": 20}),
        json!({"reply": "reply-0001", "state": "none", "at": 5}),
        json!({"reply": "reply-0002", "state": "none", "at": 6}),
    ] {
        let r = heard(json!([report])).await;
        assert_eq!((r.status, r.body["forwarded"].clone()), (200, json!(0)));
    }

    // The line comes up: Helm gets the two that are left, once.
    let mut helm = pc(&hub).await;
    let sent = next_where(&mut helm, "voice_heard", is("voice_heard")).await;
    let states: Vec<(&str, &str)> = sent["reports"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| (r["reply"].as_str().unwrap(), r["state"].as_str().unwrap()))
        .collect();
    assert_eq!(states, [("reply-0001", "all"), ("reply-0002", "none")]);
    assert!(frames(&drain(&mut helm, 700).await)
        .iter()
        .all(|f| f["type"] != "voice_heard"));
    let r = heard(json!([{"reply": "reply-0003", "state": "partial", "sentence": 1}])).await;
    assert_eq!(r.body["forwarded"], 1);
    next_where(&mut helm, "voice_heard", is("voice_heard")).await;

    // Now Helm is online, and "Start fresh" reaches it.
    assert_eq!(get("/voice/status").await.body["helm"], "online");
    let fresh = http(&hub, "POST", "/voice/fresh", Some(PHONE), "", &[]).await;
    assert_eq!((fresh.status, fresh.body), (202, json!({"ok": true})));
    next_where(&mut helm, "voice_fresh", is("voice_fresh")).await;
}

#[tokio::test]
async fn the_phones_ai_choice_is_kept_by_the_hub_and_followed_by_every_pc() {
    let hub = start(Opts::default()).await;
    let get = || http(&hub, "GET", "/voice/ai", Some(PHONE), "", &[]);
    let put = |body: String| {
        let hub = &hub;
        async move {
            http(
                hub,
                "PUT",
                "/voice/ai",
                Some(PHONE),
                "application/json",
                body.as_bytes(),
            )
            .await
        }
    };
    // Nothing chosen: Helm's usual, no models listed yet, and it answers with Helm offline.
    assert_eq!(
        get().await.body,
        json!({"ok": true, "model": null, "effort": null, "updatedAt": 0, "options": [],
               "efforts": [], "helm": "offline"})
    );

    // A body that is not one choice is refused, and nothing is stored.
    let long_model = "m".repeat(121);
    for (name, bad) in [
        ("not JSON", "nope".to_owned()),
        ("a list", "[]".to_owned()),
        ("a number", "3".to_owned()),
        ("a model that is a number", r#"{"model":3}"#.to_owned()),
        (
            "an effort that is a list",
            r#"{"effort":["low"]}"#.to_owned(),
        ),
        (
            "an effort that is unknown",
            r#"{"effort":"turbo"}"#.to_owned(),
        ),
        ("a model on two lines", r#"{"model":"a\nb"}"#.to_owned()),
        (
            "a model too long",
            json!({ "model": long_model }).to_string(),
        ),
        (
            "a body over 1 KiB",
            json!({ "model": "m".repeat(1100) }).to_string(),
        ),
    ] {
        assert_eq!(put(bad).await.status, 400, "{name}");
    }
    assert_eq!(get().await.body["updatedAt"], 0);

    // The choice is stored with Helm offline, trimmed, and a blank one is Helm's usual again.
    // Every write is later than the one before it.
    let first = put(r#"{"model":"  model-a ","effort":"high"}"#.into()).await;
    assert_eq!(first.status, 200);
    assert_eq!(
        (first.body["model"].clone(), first.body["effort"].clone()),
        (json!("model-a"), json!("high"))
    );
    assert_eq!(first.body["helm"], "offline");
    assert!(first.body.get("options").is_none());
    let t1 = first.body["updatedAt"].as_i64().unwrap();
    assert!(t1 > 0);
    let blank = put(r#"{"model":"","effort":""}"#.into()).await;
    assert_eq!(
        (blank.body["model"].clone(), blank.body["effort"].clone()),
        (Value::Null, Value::Null)
    );
    assert!(blank.body["updatedAt"].as_i64().unwrap() > t1);
    let kept = put(r#"{"model":"model-a","effort":"high"}"#.into()).await;
    let t2 = kept.body["updatedAt"].as_i64().unwrap();
    assert!(t2 > blank.body["updatedAt"].as_i64().unwrap());
    let read = get().await.body;
    assert_eq!(
        (
            read["model"].clone(),
            read["effort"].clone(),
            read["updatedAt"].clone()
        ),
        (json!("model-a"), json!("high"), json!(t2))
    );

    // A PC that connects is told what the hub holds, for the person it acts for.
    let mut helm = pc(&hub).await;
    let told = next_where(&mut helm, "voice_ai", is("voice_ai")).await;
    let person = told["personId"].as_str().unwrap().to_owned();
    assert_eq!(
        (
            told["model"].clone(),
            told["effort"].clone(),
            told["updatedAt"].clone()
        ),
        (json!("model-a"), json!("high"), json!(t2))
    );
    assert_eq!(get().await.body["helm"], "online");

    // A change from the phone reaches the PC at once.
    let moved = put(r#"{"model":"model-b","effort":null}"#.into()).await;
    assert_eq!(
        (moved.status, moved.body["helm"].clone()),
        (200, json!("online"))
    );
    let t3 = moved.body["updatedAt"].as_i64().unwrap();
    let told = next_where(&mut helm, "voice_ai", |f| {
        f["type"] == "voice_ai" && f["model"] == "model-b"
    })
    .await;
    assert_eq!(
        (
            told["effort"].clone(),
            told["updatedAt"].clone(),
            told["personId"].clone()
        ),
        (Value::Null, json!(t3), json!(person))
    );

    // A change the PC reports with an older `at` loses to the hub's later write, and the PC is
    // sent the hub's value again so it comes back into line.
    send(
        &mut helm,
        json!({"type": "voice_ai_set", "model": "model-old", "effort": "low", "at": 1}),
    )
    .await;
    let told = next_where(&mut helm, "voice_ai", is("voice_ai")).await;
    assert_eq!(
        (told["model"].clone(), told["updatedAt"].clone()),
        (json!("model-b"), json!(t3))
    );
    assert_eq!(get().await.body["model"], "model-b");

    // One that is not older is kept, on the hub's clock, and goes back down to every PC.
    send(
        &mut helm,
        json!({"type": "voice_ai_set", "model": "model-c", "effort": "max",
               "at": now_ms() + 60_000, "personId": person}),
    )
    .await;
    let told = next_where(&mut helm, "voice_ai", |f| {
        f["type"] == "voice_ai" && f["model"] == "model-c"
    })
    .await;
    let t4 = told["updatedAt"].as_i64().unwrap();
    assert!(t4 > t3 && told["effort"] == "max");
    // A choice the hub would refuse is ignored, and nothing is sent down for it.
    send(
        &mut helm,
        json!({"type": "voice_ai_set", "model": "model-d", "effort": "turbo", "at": now_ms() + 90_000}),
    )
    .await;
    assert!(frames(&drain(&mut helm, 700).await)
        .iter()
        .all(|f| f["type"] != "voice_ai"));
    let read = get().await.body;
    assert_eq!(
        (
            read["model"].clone(),
            read["effort"].clone(),
            read["updatedAt"].clone()
        ),
        (json!("model-c"), json!("max"), json!(t4))
    );

    // The models the PC offers are kept for the phone, an effort the PC offers becomes valid,
    // and the list is served with the PC gone.
    send(
        &mut helm,
        json!({"type": "voice_ai_options",
               "options": [{"id": "model-a", "name": "Model A"}, {"id": "model-c", "name": "Model C"}],
               "efforts": ["low", "high", "ultra"]}),
    )
    .await;
    let mut read = get().await.body;
    for _ in 0..40 {
        if !read["options"].as_array().unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
        read = get().await.body;
    }
    assert_eq!(
        read["options"],
        json!([{"id": "model-a", "name": "Model A"}, {"id": "model-c", "name": "Model C"}])
    );
    assert_eq!(read["efforts"], json!(["low", "high", "ultra"]));
    assert_eq!(
        put(r#"{"model":null,"effort":"ultra"}"#.into())
            .await
            .status,
        200
    );
    assert_eq!(
        put(r#"{"model":null,"effort":"turbo"}"#.into())
            .await
            .status,
        400
    );
    drop(helm);
    let mut read = get().await.body;
    for _ in 0..40 {
        if read["helm"] == "offline" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
        read = get().await.body;
    }
    assert_eq!(read["helm"], "offline");
    assert_eq!(read["options"].as_array().unwrap().len(), 2);

    // A choice made with no PC up waits for the next one to connect.
    let r = put(r#"{"model":"model-z","effort":"low"}"#.into()).await;
    assert_eq!((r.status, r.body["helm"].clone()), (200, json!("offline")));
    let mut helm = pc(&hub).await;
    let told = next_where(&mut helm, "voice_ai", is("voice_ai")).await;
    assert_eq!(
        (
            told["model"].clone(),
            told["effort"].clone(),
            told["updatedAt"].clone()
        ),
        (json!("model-z"), json!("low"), r.body["updatedAt"].clone())
    );

    // With nothing ever chosen a connecting PC is told so (`updatedAt` 0), which is how a PC that
    // already holds a choice of its own learns to report it.
    let fresh = start(Opts::default()).await;
    let mut helm = pc(&fresh).await;
    send(
        &mut helm,
        json!({"type": "voice_ai_options", "options": [], "efforts": []}),
    )
    .await;
    let told = next_where(&mut helm, "voice_ai", is("voice_ai")).await;
    assert_eq!(
        (
            told["model"].clone(),
            told["effort"].clone(),
            told["updatedAt"].clone()
        ),
        (Value::Null, Value::Null, json!(0))
    );
}

#[tokio::test]
async fn the_live_socket_wants_a_hello_first() {
    let hub = start(Opts::default()).await;
    // A first frame that is not a hello ends the socket, and a hello is checked.
    for first in [
        json!({"type": "ack", "seq": 1}),
        json!({"type": "hello", "live": true, "mode": "loud"}),
    ] {
        let mut ws = connect(&hub, "/voice/live", Some(PHONE)).await.unwrap();
        send(&mut ws, first).await;
        let seen = drain(&mut ws, 1000).await;
        assert!(
            closed_with(&seen).is_some_and(|(code, _)| code == 1008),
            "{seen:?}"
        );
    }
    // Frames the hub does not know are dropped quietly; a good socket stays open.
    let (mut me, _) = phone(&hub, PHONE, 0, true).await;
    send(&mut me, json!({"type": "sing"})).await;
    send(&mut me, json!({"type": "ack", "seq": -1})).await;
    assert!(drain(&mut me, 300).await.is_empty());
}

/// A rendering as Helm sends it (the hub carries it as it is).
fn rendering(word: &str) -> Value {
    json!({ "mode": "full", "spanish": format!("Hola, {word}."),
            "words": [{"s": word, "l": word, "g": "synthetic", "w": 30}],
            "fixes": [], "version": 1 })
}

#[tokio::test]
async fn the_spanish_view_reaches_the_phone_replayed_and_its_reports_reach_helm() {
    let hub = start(Opts::default()).await;
    let post = |body: Value| {
        let bytes = body.to_string().into_bytes();
        let hub = &hub;
        async move {
            http(
                hub,
                "POST",
                "/voice/es",
                Some(PHONE),
                "application/json",
                &bytes,
            )
            .await
        }
    };
    let events = json!([{"id": "reply-0001", "seen": true, "taps": ["casa"], "spans": ["la casa"], "at": 7}]);

    // Helm offline: nothing is kept, the phone is told and keeps its events.
    let r = post(json!({ "events": events })).await;
    assert_eq!(
        (r.status, r.body["error"].clone(), r.body["pc"].clone()),
        (409, json!("Helm is offline."), pc_unknown())
    );

    // A body that is neither events nor a selection, or has a bad part, is refused.
    let many: Vec<Value> = (0..51).map(|_| json!({"id": "reply-0001"})).collect();
    let long = "a".repeat(2001);
    for (name, bad) in [
        ("nothing", json!({})),
        ("no events", json!({"events": []})),
        ("events that are not a list", json!({"events": {}})),
        ("a short message id", json!({"events": [{"id": "x"}]})),
        ("51 events", json!({ "events": many })),
        (
            "seen as text",
            json!({"events": [{"id": "reply-0001", "seen": "yes"}]}),
        ),
        (
            "taps as text",
            json!({"events": [{"id": "reply-0001", "taps": "casa"}]}),
        ),
        (
            "a bad direction",
            json!({"translate": {"request": "q1", "text": "casa", "to": "fr"}}),
        ),
        (
            "a blank selection",
            json!({"translate": {"request": "q1", "text": "  ", "to": "en"}}),
        ),
        (
            "a selection over 2000",
            json!({"translate": {"request": "q1", "text": long, "to": "en"}}),
        ),
        (
            "a request with a space",
            json!({"translate": {"request": "q 1", "text": "casa", "to": "en"}}),
        ),
        (
            "no request",
            json!({"translate": {"text": "casa", "to": "en"}}),
        ),
    ] {
        assert_eq!(post(bad).await.status, 400, "{name}");
    }
    let not_json = http(
        &hub,
        "POST",
        "/voice/es",
        Some(PHONE),
        "application/json",
        b"nope",
    )
    .await;
    assert_eq!(not_json.status, 400);
    let huge = vec![b' '; 65 * 1024];
    let r = http(
        &hub,
        "POST",
        "/voice/es",
        Some(PHONE),
        "application/json",
        &huge,
    )
    .await;
    assert_eq!(r.status, 413);

    // Helm online: events, a selection, or both are passed on, for this phone's person.
    let mut helm = pc(&hub).await;
    let r = post(json!({ "events": events })).await;
    assert_eq!(
        (r.status, r.body),
        (202, json!({"ok": true, "forwarded": 1}))
    );
    let sent = next_where(&mut helm, "events", is("voice_es_events")).await;
    let person = sent["personId"].as_str().unwrap().to_owned();
    assert!(!person.is_empty());
    assert_eq!(sent["events"], events);

    let ask = json!({"request": "sel-0001", "text": " la casa ", "to": "en"});
    let r = post(json!({ "translate": ask })).await;
    assert_eq!(
        (r.status, r.body),
        (202, json!({"ok": true, "forwarded": 1}))
    );
    let sent = next_where(&mut helm, "a selection", is("voice_es_translate")).await;
    assert_eq!(
        (
            sent["personId"].as_str(),
            sent["request"].as_str(),
            sent["text"].as_str(),
            sent["to"].as_str()
        ),
        (
            Some(person.as_str()),
            Some("sel-0001"),
            Some("la casa"),
            Some("en")
        )
    );

    // Too many taps are cut, an event with no `at` gets one, and both parts go in one call.
    let taps: Vec<String> = (0..120).map(|n| format!("w{n}")).collect();
    let r = post(json!({
        "events": [{"id": "turn-0001", "taps": taps}],
        "translate": {"request": "sel-0002", "text": "casa", "to": "es"},
    }))
    .await;
    assert_eq!((r.status, r.body["forwarded"].clone()), (202, json!(2)));
    let sent = next_where(&mut helm, "events", is("voice_es_events")).await;
    let event = &sent["events"][0];
    assert_eq!(event["taps"].as_array().unwrap().len(), 100);
    assert_eq!(
        (event["seen"].clone(), event["spans"].clone()),
        (json!(false), json!([]))
    );
    assert!(event["at"].as_i64().unwrap() > 0);
    next_where(&mut helm, "a selection", is("voice_es_translate")).await;

    // Helm's frames wait in the outbox for a phone that is not there. The ones that are not well
    // formed, too big, or for a room speaker are dropped; a newer rendering of the same message
    // and a newer state replace the older ones.
    let (r1, r2) = (id("reply", 1), id("turn", 2));
    let es =
        |id: &str, word: &str| json!({"type": "voice_es", "id": id, "rendering": rendering(word)});
    send(&mut helm, es(&r1, "uno")).await;
    send(
        &mut helm,
        json!({"type": "voice_es_state", "active": true, "until": 1_900_000_000_000i64}),
    )
    .await;
    send(&mut helm, es(&r2, "dos")).await;
    send(
        &mut helm,
        json!({"type": "voice_es_state", "active": false, "until": null}),
    )
    .await;
    send(
        &mut helm,
        json!({"type": "voice_es_span", "request": "sel-0001", "text": "the house"}),
    )
    .await;
    send(
        &mut helm,
        json!({"type": "voice_es_span", "request": "sel-0002", "error": "No local model."}),
    )
    .await;
    send(&mut helm, es(&r1, "tres")).await;
    let too_big = json!({"type": "voice_es", "id": id("reply", 3),
                         "rendering": {"spanish": "a".repeat(64 * 1024)}});
    let mut speaker = es(&id("reply", 6), "uno");
    speaker["lane"] = json!("speaker");
    for bad in [
        too_big,
        es("x", "uno"),
        json!({"type": "voice_es", "id": id("reply", 4), "rendering": "text"}),
        json!({"type": "voice_es", "id": id("reply", 5)}),
        speaker,
        json!({"type": "voice_es_state", "until": 5}),
        json!({"type": "voice_es_state", "active": "yes"}),
        json!({"type": "voice_es_span", "request": "sel-0003"}),
        json!({"type": "voice_es_span", "request": "sel-0003", "text": "  "}),
        json!({"type": "voice_es_span", "request": "a b", "text": "x"}),
    ] {
        send(&mut helm, bad).await;
    }
    tokio::time::sleep(Duration::from_millis(400)).await;

    // The phone connects with nothing: it gets what is left, in order, with `seq` set.
    let (mut me, welcome) = phone(&hub, PHONE, 0, false).await;
    assert_eq!(welcome["seq"], 7);
    let got = frames(&drain(&mut me, 400).await);
    let shape: Vec<(u64, &str, Option<&str>)> = got
        .iter()
        .map(|f| {
            (
                f["seq"].as_u64().unwrap(),
                f["type"].as_str().unwrap(),
                f["id"].as_str().or(f["request"].as_str()),
            )
        })
        .collect();
    assert_eq!(
        shape,
        [
            (3, "es", Some(r2.as_str())),
            (4, "es_state", None),
            (5, "es_span", Some("sel-0001")),
            (6, "es_span", Some("sel-0002")),
            (7, "es", Some(r1.as_str())),
        ]
    );
    assert_eq!(got[0]["rendering"], rendering("dos"));
    assert_eq!(
        (got[1]["active"].clone(), got[1]["until"].clone()),
        (json!(false), Value::Null)
    );
    assert_eq!(got[2]["text"], "the house");
    assert_eq!(got[3]["error"], "No local model.");
    assert_eq!(
        got[4]["rendering"],
        rendering("tres"),
        "the newer rendering replaced the older"
    );

    // An ack is cumulative: a reconnect above it replays only what is newer.
    send(&mut me, json!({"type": "ack", "seq": 5})).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    let (mut again, _) = phone(&hub, PHONE, 5, false).await;
    let replay = frames(&drain(&mut again, 400).await);
    assert_eq!(
        replay
            .iter()
            .map(|f| f["seq"].as_u64().unwrap())
            .collect::<Vec<_>>(),
        [6, 7]
    );

    // A phone that is connected is sent a frame at once.
    send(
        &mut helm,
        json!({"type": "voice_es_state", "active": true, "until": null}),
    )
    .await;
    let live = next_where(&mut again, "a state", is("es_state")).await;
    assert_eq!(
        (live["seq"].clone(), live["active"].clone()),
        (json!(8), json!(true))
    );
}
