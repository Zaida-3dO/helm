//! The phone's side of the voice line: the HTTP routes and the live socket.
//!
//! `POST /voice/turn`, `POST /voice/transcribe`, `POST /voice/heard`, `POST /voice/es`,
//! `GET /voice/status`, `POST /voice/fresh`, `POST /voice/pc`, `GET`/`PUT /voice/ai` and the
//! WebSocket `GET /voice/live`. All of them need a token with the `voice` scope and speak for that
//! token's person. The state and the rules live in `voice.rs` ([`VoiceBridge`]); this file reads
//! requests, answers with the statuses the protocol names, and runs the socket loop (the hello,
//! the pings and the silence timeout). The protocol is described in `hub/README.md` (The voice
//! line) and the frame table in `relay.rs`.

use crate::auth::{Client, Scope};
use crate::launcher::{LaunchOutcome, Reason, WakeOutcome};
use crate::relay::Channel;
use crate::server::{client_of, refused, unauthorized, AppState, REVALIDATE_EVERY};
use crate::telegram::now_ms;
use crate::voice::{
    self, AiRefused, AiView, AudioPermit, Begin, DictateError, EsPost, Hello, Mode, NewTurn, Out,
    PhoneFrame, Reject, Report, VoiceBridge,
};
use axum::body::{Body, HttpBody};
use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Request, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// A recording: the hub's global 4 MiB limit is lifted for the two routes that take one.
pub const MAX_TURN_BODY: usize = 8 * 1024 * 1024;
/// A typed turn is at most 8000 characters; 4 bytes each plus the JSON around them fits.
pub const MAX_TYPED_BODY: usize = 64 * 1024;
/// A batch of heard reports.
pub const MAX_HEARD_BODY: usize = 64 * 1024;
/// A `POST /voice/es` body: up to 50 messages' events and one selection.
pub const MAX_ES_BODY: usize = 64 * 1024;
/// A `POST /voice/pc` body is one small object.
pub const MAX_PC_BODY: usize = 1024;
/// A `PUT /voice/ai` body is one small object.
pub const MAX_AI_BODY: usize = 1024;
/// A body over its limit is still read this far past it and thrown away, so the client finishes
/// sending and gets its answer instead of a reset connection.
const DRAIN_EXTRA: usize = 16 * 1024 * 1024;
/// How long an upload may take to arrive; a slower one is dropped, so a stalled phone cannot hold
/// a request open.
pub const UPLOAD_WAIT: Duration = Duration::from_secs(120);
/// How long a new socket may take to send its `hello`.
pub const HELLO_WAIT: Duration = Duration::from_secs(10);
/// The hub pings the phone this often. In production a reverse proxy closes a WebSocket that is
/// idle for 60 s, so this stays well under that.
pub const LIVE_PING_EVERY: Duration = Duration::from_secs(20);
/// A socket that sends nothing (not even a pong) for this long is dropped.
pub const LIVE_SILENCE: Duration = Duration::from_secs(90);

/// The routes under `/voice`. They are not behind the hub's 4 MiB limit: each reads its own body
/// to its own limit.
pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/voice/turn", post(post_turn))
        .route("/voice/transcribe", post(post_transcribe))
        .route("/voice/heard", post(post_heard))
        .route("/voice/es", post(post_es))
        .route("/voice/status", get(get_status))
        .route("/voice/fresh", post(post_fresh))
        .route("/voice/pc", post(post_pc))
        .route("/voice/ai", get(get_ai).put(put_ai))
        .route("/voice/live", get(live))
}

/// Who is calling and the voice line they speak to, or the answer to refuse them with: 401 for no
/// or a bad token, 403 for a token of another scope, 404 when the voice line is switched off.
fn gate(
    state: &AppState,
    headers: &HeaderMap,
) -> Result<(Client, Arc<VoiceBridge>), Box<Response>> {
    let Some(client) = client_of(state, headers) else {
        return Err(Box::new(unauthorized()));
    };
    if !client.has(Scope::Voice) {
        return Err(Box::new(refused(
            StatusCode::FORBIDDEN,
            "only a voice token may use /voice",
        )));
    }
    match state.voice.clone() {
        Some(bridge) => Ok((client, bridge)),
        None => Err(Box::new(refused(
            StatusCode::NOT_FOUND,
            "The voice line is switched off on this hub.",
        ))),
    }
}

pub(crate) enum ReadError {
    TooBig,
    Broken,
}

/// The body, up to `max` bytes, within [`UPLOAD_WAIT`]. See [`DRAIN_EXTRA`] for what happens to
/// one that is longer; one that takes longer counts as cut off.
pub(crate) async fn read_capped(body: Body, max: usize) -> Result<Vec<u8>, ReadError> {
    tokio::time::timeout(UPLOAD_WAIT, read_body(body, max))
        .await
        .unwrap_or(Err(ReadError::Broken))
}

async fn read_body(body: Body, max: usize) -> Result<Vec<u8>, ReadError> {
    let mut body = std::pin::pin!(body);
    let mut out: Vec<u8> = Vec::new();
    let mut total = 0usize;
    while let Some(frame) = std::future::poll_fn(|cx| body.as_mut().poll_frame(cx)).await {
        let Ok(frame) = frame else {
            return Err(ReadError::Broken);
        };
        let Ok(data) = frame.into_data() else {
            continue;
        };
        total += data.len();
        if total <= max {
            out.extend_from_slice(&data);
        } else if total > max.saturating_add(DRAIN_EXTRA) {
            return Err(ReadError::TooBig);
        } else {
            out = Vec::new();
        }
    }
    if total > max {
        Err(ReadError::TooBig)
    } else {
        Ok(out)
    }
}

/// The value of `key` in a query string. Ids and modes need no percent-decoding.
pub(crate) fn query_value<'a>(query: Option<&'a str>, key: &str) -> Option<&'a str> {
    query?
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .find(|(k, _)| *k == key)
        .map(|(_, v)| v)
}

fn bad_request(why: &str) -> Response {
    refused(StatusCode::BAD_REQUEST, why)
}

/// The hub holds as many recordings as it may until some are transcribed.
fn busy() -> Response {
    refused(StatusCode::TOO_MANY_REQUESTS, voice::BUSY)
}

/// A recording over the body limit, or over 130 seconds.
fn too_long() -> Response {
    refused(StatusCode::PAYLOAD_TOO_LARGE, "That recording is too long.")
}

/// The type a body says it is, without its parameters.
fn content_type(headers: &HeaderMap) -> String {
    headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(';').next())
        .map(|v| v.trim().to_ascii_lowercase())
        .unwrap_or_default()
}

/// The recording type `content_type` names, or `None` when it is not one the hub takes.
fn recording_type(content_type: &str) -> Option<&'static str> {
    ["audio/ogg", "audio/wav"]
        .into_iter()
        .find(|t| *t == content_type)
}

/// A recording and its share of the hub's budget, or the answer to refuse it with. The share is
/// taken before the body is read (as much as it says it is, or the whole limit when it does not
/// say) and is given back when the permit drops, so keep it until the recording is transcribed.
async fn read_recording(
    bridge: &VoiceBridge,
    headers: &HeaderMap,
    body: Body,
) -> Result<(Vec<u8>, AudioPermit), Box<Response>> {
    if !bridge.has_stt() {
        return Err(Box::new(refused(
            StatusCode::SERVICE_UNAVAILABLE,
            voice::STT_OFF,
        )));
    }
    let declared = headers
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse::<usize>().ok())
        .map_or(MAX_TURN_BODY, |n| n.min(MAX_TURN_BODY));
    let Some(mut permit) = bridge.reserve_audio(declared) else {
        return Err(Box::new(busy()));
    };
    let bytes = match read_capped(body, MAX_TURN_BODY).await {
        Ok(b) => b,
        Err(ReadError::TooBig) => return Err(Box::new(too_long())),
        Err(ReadError::Broken) => return Err(Box::new(bad_request("The upload was cut off."))),
    };
    if !permit.resize(bytes.len()) {
        return Err(Box::new(busy()));
    }
    if bytes.is_empty() {
        return Err(Box::new(bad_request("That recording is empty.")));
    }
    if voice::audio_seconds(&bytes).is_some_and(|s| s > voice::MAX_AUDIO_SECONDS) {
        return Err(Box::new(too_long()));
    }
    Ok((bytes, permit))
}

/// `POST /voice/turn?turn=<id>&mode=conversation|chat[&continues=<id>][&urgency=quick|deep]`:
/// a new turn, as audio (`audio/ogg` or `audio/wav`) or as typed text (`application/json`,
/// `{"text": "..."}`).
async fn post_turn(State(state): State<Arc<AppState>>, req: Request) -> Response {
    let (parts, body) = req.into_parts();
    let (client, bridge) = match gate(&state, &parts.headers) {
        Ok(x) => x,
        Err(refusal) => return *refusal,
    };
    let query = parts.uri.query();
    let Some(turn) = query_value(query, "turn").filter(|t| voice::valid_id(t)) else {
        return bad_request("That turn id isn't valid.");
    };
    let Some(mode) = query_value(query, "mode").and_then(Mode::parse) else {
        return bad_request("The mode must be conversation or chat.");
    };
    let continues = query_value(query, "continues")
        .filter(|c| !c.is_empty())
        .map(str::to_owned);
    // The lane the phone asks for. Absent means deep (an older phone sends no urgency); any other
    // value is refused, never guessed at. The hub does not read it: it rides along to Helm.
    let urgency = match query_value(query, "urgency") {
        None => None,
        Some(u @ ("quick" | "deep")) => Some(u.to_owned()),
        Some(_) => return bad_request("The urgency must be quick or deep."),
    };
    let content_type = content_type(&parts.headers);
    // `Some(type)` for a recording, `None` for a typed turn.
    let audio_type = recording_type(&content_type);
    if audio_type.is_none() && content_type != "application/json" {
        return refused(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "Send audio/ogg, audio/wav or JSON.",
        );
    }
    let (text, recording) = if let Some(mime) = audio_type {
        match read_recording(&bridge, &parts.headers, body).await {
            Ok((audio, permit)) => (None, Some((audio, permit, mime))),
            Err(refusal) => return *refusal,
        }
    } else {
        let bytes = match read_capped(body, MAX_TYPED_BODY).await {
            Ok(b) => b,
            Err(ReadError::TooBig) => return bad_request("That message is too long."),
            Err(ReadError::Broken) => return bad_request("The upload was cut off."),
        };
        let typed = serde_json::from_slice::<Value>(&bytes)
            .ok()
            .and_then(|v| v.get("text").and_then(Value::as_str).map(str::to_owned));
        let Some(typed) = typed else {
            return bad_request("Send {\"text\": \"...\"}.");
        };
        (Some(typed), None)
    };
    let empty_text = text.as_deref().is_some_and(|t| t.trim().is_empty());

    let new = NewTurn {
        pointed: None,
        id: turn.to_owned(),
        mode,
        continues,
        text,
        urgency,
    };
    match bridge.begin_turn(client.person_id, new, now_ms()) {
        Begin::New { helm_online } => {
            if let Some((audio, permit, mime)) = recording {
                let (bridge, person, id) = (bridge.clone(), client.person_id, turn.to_owned());
                tokio::spawn(async move {
                    bridge.transcribe_turn(person, &id, audio, mime).await;
                    drop(permit);
                });
            }
            eprintln!(
                "voice: {} sent a {} turn ({})",
                client.name,
                if audio_type.is_some() {
                    "spoken"
                } else {
                    "typed"
                },
                mode.as_str()
            );
            let mut body = json!({
                "ok": true,
                "turn": turn,
                "already": false,
                "helm": if helm_online { "online" } else { "offline" },
                "queued": true,
            });
            // While Helm is offline: what the PC is doing about it.
            if let Some(pc) = bridge.pc(client.person_id, now_ms()) {
                body["pc"] = pc;
            }
            (StatusCode::ACCEPTED, Json(body)).into_response()
        }
        Begin::Already(now_state) => Json(json!({
            "ok": true,
            "turn": turn,
            "already": true,
            "state": now_state,
        }))
        .into_response(),
        Begin::Rejected(Reject::BadId) => bad_request("That turn id isn't valid."),
        Begin::Rejected(Reject::BadText) if empty_text => bad_request("There is nothing to send."),
        Begin::Rejected(Reject::BadText) => bad_request("That message is too long."),
        Begin::Rejected(Reject::UnknownContinues) => {
            bad_request("The turn this one carries on isn't known.")
        }
        Begin::Rejected(Reject::QueueFull { helm_online }) => {
            let mut body = json!({
                "error": if helm_online {
                    voice::QUEUE_FULL
                } else {
                    voice::QUEUE_FULL_OFFLINE
                },
            });
            if let Some(pc) = bridge.pc(client.person_id, now_ms()) {
                body["pc"] = pc;
            }
            (StatusCode::TOO_MANY_REQUESTS, Json(body)).into_response()
        }
    }
}

/// `POST /voice/transcribe`: a recording in (`audio/ogg` or `audio/wav`, the limits and the budget
/// of a spoken turn), its words out: `200 {"ok": true, "text"}`, the text empty when nothing was
/// heard. It is not a turn: Helm is told nothing, and the hub keeps and logs none of it. 503
/// without a speech-to-text server that works, 504 when it takes longer than
/// [`voice::DICTATE_LIMIT`]. A phone that hangs up drops this whole call, and the recording and
/// its share of the budget with it.
async fn post_transcribe(State(state): State<Arc<AppState>>, req: Request) -> Response {
    let (parts, body) = req.into_parts();
    let (client, bridge) = match gate(&state, &parts.headers) {
        Ok(x) => x,
        Err(refusal) => return *refusal,
    };
    let Some(mime) = recording_type(&content_type(&parts.headers)) else {
        return refused(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "Send audio/ogg or audio/wav.",
        );
    };
    let (audio, _permit) = match read_recording(&bridge, &parts.headers, body).await {
        Ok(x) => x,
        Err(refusal) => return *refusal,
    };
    match bridge.dictate(&audio, mime).await {
        Ok(text) => {
            eprintln!("voice: {} had a recording transcribed", client.name);
            Json(json!({ "ok": true, "text": text })).into_response()
        }
        Err(DictateError::Unavailable(why)) => refused(StatusCode::SERVICE_UNAVAILABLE, &why),
        Err(DictateError::TooSlow) => refused(StatusCode::GATEWAY_TIMEOUT, voice::STT_SLOW),
    }
}

/// `POST /voice/heard {"reports": [...]}`: what the phone did and didn't play.
async fn post_heard(State(state): State<Arc<AppState>>, req: Request) -> Response {
    let (parts, body) = req.into_parts();
    let (client, bridge) = match gate(&state, &parts.headers) {
        Ok(x) => x,
        Err(refusal) => return *refusal,
    };
    let bytes = match read_capped(body, MAX_HEARD_BODY).await {
        Ok(b) => b,
        Err(ReadError::TooBig) => {
            return refused(StatusCode::PAYLOAD_TOO_LARGE, "That report is too big.")
        }
        Err(ReadError::Broken) => return bad_request("The upload was cut off."),
    };
    let now = now_ms();
    let reports = serde_json::from_slice::<Value>(&bytes)
        .ok()
        .and_then(|v| Report::parse_all(&v, now));
    let Some(reports) = reports else {
        return bad_request("Send {\"reports\": [...]} with 1 to 50 reports.");
    };
    let forwarded = bridge.record_heard(client.person_id, reports, now);
    Json(json!({ "ok": true, "forwarded": forwarded })).into_response()
}

/// `POST /voice/es {"events": [...], "translate": {...}}`: what the reader did with Spanish
/// messages (`events`, at most 50 of `{id, seen, taps, spans, at}`) and a selection to translate
/// (`translate`: `{request, text, to}`), passed on to Helm. `202 {ok, forwarded}`; 409 `{error}`
/// while Helm is offline (nothing is kept: the phone keeps its events and tries again); 400 for a
/// body that is neither; 413 for one over 64 KiB.
async fn post_es(State(state): State<Arc<AppState>>, req: Request) -> Response {
    let (parts, body) = req.into_parts();
    let (client, bridge) = match gate(&state, &parts.headers) {
        Ok(x) => x,
        Err(refusal) => return *refusal,
    };
    let bytes = match read_capped(body, MAX_ES_BODY).await {
        Ok(b) => b,
        Err(ReadError::TooBig) => {
            return refused(StatusCode::PAYLOAD_TOO_LARGE, "That report is too big.")
        }
        Err(ReadError::Broken) => return bad_request("The upload was cut off."),
    };
    let post = serde_json::from_slice::<Value>(&bytes)
        .ok()
        .and_then(|v| EsPost::parse(&v, now_ms()));
    let Some(post) = post else {
        return bad_request(
            "Send {\"events\": [...]} (1 to 50 messages) or {\"translate\": {\"request\", \"text\", \"to\"}}.",
        );
    };
    if bridge.forward_es(client.person_id, &post) {
        let forwarded = post.events.len() + usize::from(post.translate.is_some());
        (
            StatusCode::ACCEPTED,
            Json(json!({ "ok": true, "forwarded": forwarded })),
        )
            .into_response()
    } else {
        let mut body = json!({ "error": "Helm is offline." });
        if let Some(pc) = bridge.pc(client.person_id, now_ms()) {
            body["pc"] = pc;
        }
        (StatusCode::CONFLICT, Json(body)).into_response()
    }
}

/// `GET /voice/status`: proves the address and the token work. Never touches speech-to-text.
async fn get_status(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let (client, bridge) = match gate(&state, &headers) {
        Ok(x) => x,
        Err(refusal) => return *refusal,
    };
    let status = bridge.status(client.person_id);
    let mut body = json!({
        "ok": true,
        "helm": if status.helm_online { "online" } else { "offline" },
        "version": voice::VERSION,
        "stt": status.stt,
        // This hub takes an urgency on each turn. A phone shows the quick/deep choice only when
        // it sees this; an older hub has no such field at all.
        "urgency": true,
        // This hub has `POST /voice/transcribe`; whether it can transcribe now is `stt`.
        "transcribe": true,
    });
    if let Some(pc) = bridge.pc(client.person_id, now_ms()) {
        body["pc"] = pc;
    }
    Json(body).into_response()
}

/// `POST /voice/fresh`: start a new conversation in Helm's voice chat. Not queued: with no line
/// up it answers 409.
async fn post_fresh(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let (client, bridge) = match gate(&state, &headers) {
        Ok(x) => x,
        Err(refusal) => return *refusal,
    };
    if bridge.fresh(client.person_id) {
        (StatusCode::ACCEPTED, Json(json!({ "ok": true }))).into_response()
    } else {
        // The phone can offer to start or wake the PC from what the answer says about it.
        let mut body = json!({ "error": "Helm is offline." });
        if let Some(pc) = bridge.pc(client.person_id, now_ms()) {
            body["pc"] = pc;
        }
        (StatusCode::CONFLICT, Json(body)).into_response()
    }
}

/// The AI choice as the phone is answered: `updatedAt` is the hub clock's, 0 when nothing was
/// ever chosen. The list of models rides along on a read only.
fn ai_json(v: &AiView, with_options: bool) -> Value {
    let mut body = json!({
        "ok": true,
        "model": v.model,
        "effort": v.effort,
        "updatedAt": v.updated_at,
        "helm": if v.helm_online { "online" } else { "offline" },
    });
    if with_options {
        body["options"] = v
            .options
            .iter()
            .map(|(id, name)| json!({ "id": id, "name": name }))
            .collect();
        body["efforts"] = json!(v.efforts);
    }
    body
}

/// `GET /voice/ai`: the AI that answers the voice line and opens new Telegram chats, and the
/// models and efforts the PC offered to pick from (`[]` until a PC has said). It reads what the
/// hub holds, so it answers while the PC is asleep.
async fn get_ai(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let (client, bridge) = match gate(&state, &headers) {
        Ok(x) => x,
        Err(refusal) => return *refusal,
    };
    Json(ai_json(&bridge.ai_view(client.person_id, now_ms()), true)).into_response()
}

/// `PUT /voice/ai {"model": text|null, "effort": text|null}`: choose the AI. A blank or missing
/// one is Helm's usual. The hub stores it first and answers 200 whether or not a PC is up; a PC
/// that is up is sent it at once, and one that is not is sent it when it connects.
async fn put_ai(State(state): State<Arc<AppState>>, req: Request) -> Response {
    let (parts, body) = req.into_parts();
    let (client, bridge) = match gate(&state, &parts.headers) {
        Ok(x) => x,
        Err(refusal) => return *refusal,
    };
    let bytes = match read_capped(body, MAX_AI_BODY).await {
        Ok(b) => b,
        Err(ReadError::TooBig) => return bad_request("That request is too long."),
        Err(ReadError::Broken) => return bad_request("The upload was cut off."),
    };
    let sent = serde_json::from_slice::<Value>(&bytes).ok().and_then(|v| {
        let field = |k: &str| match v.get(k) {
            None | Some(Value::Null) => Some(None),
            Some(Value::String(s)) => Some(Some(s.clone())),
            Some(_) => None,
        };
        v.is_object().then(|| (field("model"), field("effort")))
    });
    let Some((Some(model), Some(effort))) = sent else {
        return bad_request("Send {\"model\": text or null, \"effort\": text or null}.");
    };
    match bridge.ai_put(
        client.person_id,
        model.as_deref(),
        effort.as_deref(),
        now_ms(),
    ) {
        Ok(view) => {
            eprintln!("voice: {} chose the AI", client.name);
            Json(ai_json(&view, false)).into_response()
        }
        Err(AiRefused::Invalid(why)) => bad_request(why),
        Err(AiRefused::Store) => refused(
            StatusCode::INTERNAL_SERVER_ERROR,
            "The hub could not store that.",
        ),
    }
}

/// The error answer of `POST /voice/pc`, with what the PC is doing.
fn pc_refusal(code: StatusCode, why: &str, pc: Option<Value>) -> Response {
    let mut body = json!({ "error": why });
    if let Some(pc) = pc {
        body["pc"] = pc;
    }
    (code, Json(body)).into_response()
}

/// `POST /voice/pc {"action": "start" | "wake"}`: the phone's Start Helm and Wake PC buttons.
/// 202 `{ok, pc}` once it is done, 409 `{error}` when it cannot be, 429 when the PC was asked a
/// moment ago. The hub picks the machine: the one the plan would, never one the phone names.
async fn post_pc(State(state): State<Arc<AppState>>, req: Request) -> Response {
    let (parts, body) = req.into_parts();
    let (client, bridge) = match gate(&state, &parts.headers) {
        Ok(x) => x,
        Err(refusal) => return *refusal,
    };
    let bytes = match read_capped(body, MAX_PC_BODY).await {
        Ok(b) => b,
        Err(ReadError::TooBig) => return bad_request("That request is too long."),
        Err(ReadError::Broken) => return bad_request("The upload was cut off."),
    };
    let action = serde_json::from_slice::<Value>(&bytes)
        .ok()
        .and_then(|v| v.get("action").and_then(Value::as_str).map(str::to_owned));
    let Some(action) = action.filter(|a| a == "start" || a == "wake") else {
        return bad_request("Send {\"action\": \"start\"} or {\"action\": \"wake\"}.");
    };
    let (person, now) = (client.person_id, now_ms());
    let lines = &state.lines;
    // Helm is up: nothing to start or wake.
    if lines.route_for(person, Channel::Voice).is_some() {
        return refused(StatusCode::CONFLICT, "Helm is already connected.");
    }
    let machines = lines.pc_machines(person, Channel::Voice);
    let pc = || bridge.pc(person, now_ms());
    if action == "start" {
        let pick = machines
            .iter()
            .find(|m| m.launcher.is_some_and(|l| !l.helm_running))
            .or_else(|| machines.iter().find(|m| m.launcher.is_some()));
        let Some(m) = pick else {
            return pc_refusal(
                StatusCode::CONFLICT,
                "The hub can't start Helm: no launcher is connected.",
                pc(),
            );
        };
        return match lines
            .launchers()
            .try_launch(m.client_id, Reason::Button, None, now, true)
        {
            LaunchOutcome::Sent => {
                eprintln!("voice: {} asked the hub to start Helm", client.name);
                (
                    StatusCode::ACCEPTED,
                    Json(json!({ "ok": true, "pc": pc() })),
                )
                    .into_response()
            }
            LaunchOutcome::RateLimited => pc_refusal(
                StatusCode::TOO_MANY_REQUESTS,
                "Helm was asked to start a moment ago. Give it a minute.",
                pc(),
            ),
            LaunchOutcome::Already => pc_refusal(
                StatusCode::CONFLICT,
                "Helm is running on the PC and connects by itself.",
                pc(),
            ),
            LaunchOutcome::NoLauncher | LaunchOutcome::GaveUp => pc_refusal(
                StatusCode::CONFLICT,
                "The hub can't start Helm: no launcher is connected.",
                pc(),
            ),
        };
    }
    let pick = machines
        .iter()
        .find(|m| m.wake_ready && m.launcher.is_none())
        .or_else(|| machines.iter().find(|m| m.wake_ready));
    let Some(m) = pick else {
        return pc_refusal(
            StatusCode::CONFLICT,
            "The hub doesn't know how to wake the PC.",
            pc(),
        );
    };
    match lines.launchers().wake(m.client_id, now).await {
        WakeOutcome::Sent => {
            eprintln!("voice: {} asked the hub to wake the PC", client.name);
            (
                StatusCode::ACCEPTED,
                Json(json!({ "ok": true, "pc": pc() })),
            )
                .into_response()
        }
        WakeOutcome::RateLimited => pc_refusal(
            StatusCode::TOO_MANY_REQUESTS,
            "The PC was woken a moment ago. Give it a minute.",
            pc(),
        ),
        WakeOutcome::Off | WakeOutcome::NoInfo => pc_refusal(
            StatusCode::CONFLICT,
            "The hub doesn't know how to wake the PC.",
            pc(),
        ),
        WakeOutcome::Failed(why) => pc_refusal(StatusCode::CONFLICT, &format!("{why}."), pc()),
    }
}

/// `GET /voice/live`: the WebSocket the phone's replies and turn states arrive on.
async fn live(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Response {
    let (client, bridge) = match gate(&state, &headers) {
        Ok(x) => x,
        Err(refusal) => return *refusal,
    };
    ws.max_message_size(voice::MAX_PHONE_FRAME)
        .max_frame_size(voice::MAX_PHONE_FRAME)
        .on_upgrade(move |socket| run_live(socket, state, bridge, client))
}

/// The first frame must be a well-formed `hello`.
async fn first_hello(socket: &mut WebSocket) -> Option<Hello> {
    loop {
        match socket.recv().await? {
            Ok(Message::Text(t)) => {
                return match PhoneFrame::parse(t.as_str()) {
                    Some(PhoneFrame::Hello(h)) => Some(h),
                    _ => None,
                }
            }
            Ok(Message::Ping(_) | Message::Pong(_)) => {}
            _ => return None,
        }
    }
}

async fn close_with(socket: &mut WebSocket, code: u16, reason: &'static str) {
    let _ = socket
        .send(Message::Close(Some(CloseFrame {
            code,
            reason: reason.into(),
        })))
        .await;
}

/// One phone's socket. The hub pings every 20 s and drops a socket that has been silent for 90 s;
/// a revoked token drops it within seconds. A newer socket of the same token replaces it (the
/// bridge asks it to close with code 4000).
async fn run_live(
    mut socket: WebSocket,
    state: Arc<AppState>,
    bridge: Arc<VoiceBridge>,
    client: Client,
) {
    let hello = match tokio::time::timeout(HELLO_WAIT, first_hello(&mut socket)).await {
        Ok(Some(h)) => h,
        _ => {
            close_with(&mut socket, 1008, "send hello first").await;
            return;
        }
    };
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Out>();
    let (person, phone) = (client.person_id, client.id);
    let gen = bridge.attach_live(person, phone, &hello, tx, now_ms());
    if let Ok(r) = state.registry.lock() {
        r.touch(client.id);
    }
    eprintln!(
        "voice: {} is live ({})",
        client.name,
        if hello.live { "talk screen" } else { "sync" }
    );
    let mut ping = tokio::time::interval(LIVE_PING_EVERY);
    ping.tick().await;
    let mut revalidate = tokio::time::interval(REVALIDATE_EVERY);
    revalidate.tick().await;
    let mut last_heard = Instant::now();
    loop {
        tokio::select! {
            out = rx.recv() => match out {
                Some(Out::Frame(frame)) => {
                    if socket.send(Message::Text(frame.into())).await.is_err() {
                        break;
                    }
                }
                Some(Out::Close(code, reason)) => {
                    close_with(&mut socket, code, reason).await;
                    break;
                }
                None => break,
            },
            incoming = socket.recv() => match incoming {
                Some(Ok(Message::Text(t))) => {
                    last_heard = Instant::now();
                    let now = now_ms();
                    match PhoneFrame::parse(t.as_str()) {
                        Some(PhoneFrame::Ack(seq)) => bridge.live_ack(person, phone, seq, now),
                        Some(PhoneFrame::Presence { live, mode }) => {
                            bridge.live_presence(person, phone, gen, live, mode, now);
                        }
                        Some(PhoneFrame::Cancel(turn)) => {
                            bridge.cancel(person, &turn, now);
                        }
                        // Only the first frame is a hello, and unknown frames are dropped.
                        Some(PhoneFrame::Hello(_)) | None => {}
                    }
                }
                Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                Some(Ok(_)) => last_heard = Instant::now(),
            },
            _ = ping.tick() => {
                if last_heard.elapsed() > LIVE_SILENCE {
                    eprintln!("voice: {} was silent, dropping its socket", client.name);
                    break;
                }
                if socket.send(Message::Ping(Vec::new().into())).await.is_err() {
                    break;
                }
            }
            _ = revalidate.tick() => {
                let active = state
                    .registry
                    .lock()
                    .map(|r| r.is_active(client.id))
                    .unwrap_or(false);
                if !active {
                    eprintln!("voice: {} was revoked, dropping its socket", client.name);
                    break;
                }
            }
        }
    }
    bridge.detach_live(person, phone, gen, now_ms());
    if let Ok(r) = state.registry.lock() {
        r.touch(client.id);
    }
}
