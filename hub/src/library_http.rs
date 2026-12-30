//! The library's HTTP routes: the phone's uploads, and every machine's reads and changes.
//!
//! `GET /library/status`, `GET /library/albums`, `POST /library/albums`,
//! `PATCH`/`DELETE /library/albums/{id}`, `POST /library/upload`, `GET /library/changes`,
//! `GET /library/items/{id}/original|/preview|/readable`, `PATCH`/`DELETE /library/items/{id}`
//! and `POST /library/items/{id}/restore`. The phone (a `voice` token) reaches the status, the
//! album list and an upload; the phone app (a `phone` token) also reads the `original` and the
//! `preview` of the items its person sees; every other route needs a token with the `peer` scope.
//! The rules live in [`crate::library`]; this file reads requests, answers with the statuses the
//! contract names, runs the database and file work on the blocking pool, and tells the machines on
//! their lines when something changed.
//!
//! Like the voice and speaker routes these are merged outside the hub's 4 MiB body limit: an
//! upload is streamed to disk in chunks and never held whole in memory.

use crate::auth::{Client, Scope};
use crate::images;
use crate::library::{
    clamp_chars, clean_album_name, clean_name, readable_on_phone, AlbumOutcome, FinishUpload,
    ItemDeleteOutcome, ItemRestoreOutcome, ItemRow, ItemScope, Library, Part, PatchOutcome,
    PreCheck, UploadOutcome, MAX_CAPTION_CHARS, MAX_FEED_LIMIT, MAX_SHORT_FIELD_CHARS,
    MAX_TAKEN_AT_CHARS,
};
use crate::mcp::{self, ActAsError};
use crate::server::{client_of, refused, unauthorized, AppState};
use crate::voice::valid_id;
use crate::voice_http::{query_value, read_capped, ReadError};
use axum::body::{Body, Bytes, HttpBody};
use axum::extract::{Path, RawQuery, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, patch, post};
use axum::{Json, Router};
use base64::{engine::general_purpose, Engine as _};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::fmt::Write as _;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncSeekExt, AsyncWriteExt};

/// The library's version, told by `/library/status`.
pub const VERSION: i64 = 1;
/// How long an upload may take to arrive; the contract gives it fifteen minutes.
const UPLOAD_WAIT: Duration = Duration::from_secs(15 * 60);
/// A body over the part limit is drained this far past it and then refused, so the client
/// finishes sending and gets its answer instead of a reset connection.
const DRAIN_EXTRA: u64 = 16 * 1024 * 1024;
/// The most one `X-Library-Meta` header may be.
const MAX_META_BYTES: usize = 16 * 1024;
/// The most one JSON body (a patch, an album) may be.
const MAX_JSON_BODY: usize = 16 * 1024;

/// The routes under `/library`. Like the voice and speaker routes they are merged outside the
/// hub's 4 MiB body limit: each reads its own body to its own limit, and an upload is streamed.
pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/library/status", get(get_status))
        .route("/library/albums", get(get_albums).post(make_album))
        .route(
            "/library/albums/{id}",
            patch(patch_album).delete(delete_album),
        )
        .route("/library/upload", post(post_upload))
        .route("/library/changes", get(get_changes))
        .route("/library/items/{id}/original", get(get_original))
        .route("/library/items/{id}/preview", get(get_preview))
        .route("/library/items/{id}/readable", get(get_readable))
        .route("/library/items/{id}", patch(patch_item).delete(delete_item))
        .route("/library/items/{id}/restore", post(restore_item))
}

/// Who is calling and the library they reach, or the answer to refuse them with: 401 for no or
/// a bad token, 404 when the library is switched off, 403 for a token of the wrong scope.
/// `pc_only` marks the routes a phone never calls (everything but the status, the album list
/// and an upload); those need the `peer` scope.
fn gate(
    state: &AppState,
    headers: &HeaderMap,
    pc_only: bool,
) -> Result<(Client, Arc<Library>), Box<Response>> {
    let (scopes, why): (&[Scope], _) = if pc_only {
        (
            &[Scope::Peer],
            "only a token with the peer scope may use this library route",
        )
    } else {
        (
            &[Scope::Voice, Scope::Peer],
            "only a phone or a computer may use the library",
        )
    };
    gate_any(state, headers, scopes, why)
}

/// [`gate`] for a route that any one of `scopes` opens; `why` is said to a token with none.
fn gate_any(
    state: &AppState,
    headers: &HeaderMap,
    scopes: &[Scope],
    why: &str,
) -> Result<(Client, Arc<Library>), Box<Response>> {
    let Some(client) = client_of(state, headers) else {
        return Err(Box::new(unauthorized()));
    };
    let Some(lib) = state.library.clone() else {
        return Err(Box::new(refused(
            StatusCode::NOT_FOUND,
            "The library is switched off on this hub.",
        )));
    };
    if !scopes.iter().any(|s| client.has(*s)) {
        return Err(Box::new(refused(StatusCode::FORBIDDEN, why)));
    }
    Ok((client, lib))
}

/// Whom a call acts as: the caller, or the person its `X-Helm-Person` header names — the same
/// check `/mcp` makes, with the same answers.
fn act_for(
    state: &AppState,
    client: &Client,
    headers: &HeaderMap,
) -> Result<Client, Box<Response>> {
    let named = headers
        .get(mcp::ACT_AS_HEADER)
        .map(|v| v.to_str().unwrap_or("?"));
    let Ok(registry) = state.registry.lock() else {
        return Err(Box::new(refused(
            StatusCode::INTERNAL_SERVER_ERROR,
            "the registry is unavailable",
        )));
    };
    match mcp::act_as(client, named, &registry) {
        Ok(Some(acted)) => Ok(acted),
        Ok(None) => Ok(client.clone()),
        Err(ActAsError::NeedsPeer) => Err(Box::new(refused(
            StatusCode::FORBIDDEN,
            "only a token with the peer scope may act as a person",
        ))),
        Err(ActAsError::UnknownPerson) => Err(Box::new(refused(
            StatusCode::BAD_REQUEST,
            "there is no such person to act as",
        ))),
        Err(ActAsError::NotAllowed) => Err(Box::new(refused(
            StatusCode::FORBIDDEN,
            "this machine may not act for that person (allow it on the hub with \
             `helm-hub client acts-for <machine> <person>`)",
        ))),
    }
}

/// Tells every machine that something changed.
fn broadcast(state: &AppState, seq: i64) {
    state
        .lines
        .broadcast_peers(&json!({ "type": "lib_changed", "seq": seq }));
}

/// The answer when the database or the disk failed.
fn broken() -> Response {
    refused(
        StatusCode::INTERNAL_SERVER_ERROR,
        "The library could not be reached.",
    )
}

/// What one upload's `X-Library-Meta` header says about the file that follows.
struct Meta {
    client_id: String,
    part: Part,
    name: String,
    caption: Option<String>,
    album: Option<String>,
    album_name: Option<String>,
    scope: ItemScope,
    taken_at: Option<String>,
    source_chat: Option<String>,
    source_label: Option<String>,
}

/// Why the meta could not be read: it was not well formed, or the file name cannot be stored.
enum MetaError {
    Bad,
    Name,
}

/// The upload's description: base64url of a JSON object. The id must be a valid upload id, the
/// part one of the three, the name cleaned of everything a path or a shell could use, and the
/// rest clamped to what the columns hold.
fn parse_meta(raw: &str) -> Result<Meta, MetaError> {
    if raw.len() > MAX_META_BYTES {
        return Err(MetaError::Bad);
    }
    let decoded = general_purpose::URL_SAFE
        .decode(raw)
        .or_else(|_| general_purpose::URL_SAFE_NO_PAD.decode(raw))
        .map_err(|_| MetaError::Bad)?;
    let v: Value = serde_json::from_slice(&decoded).map_err(|_| MetaError::Bad)?;
    let text = |key: &str| v.get(key).and_then(Value::as_str).map(str::to_owned);
    let client_id = text("clientId")
        .filter(|s| valid_id(s))
        .ok_or(MetaError::Bad)?;
    let part = match v.get("part").and_then(Value::as_str) {
        Some("original") => Part::Original,
        Some("preview") => Part::Preview,
        Some("readable") => Part::Readable,
        _ => return Err(MetaError::Bad),
    };
    let name = clean_name(v.get("name").and_then(Value::as_str).unwrap_or(""));
    if name.is_empty() {
        return Err(MetaError::Name);
    }
    let scope = match v.get("scope").and_then(Value::as_str) {
        None => ItemScope::Everyone,
        Some(s) => ItemScope::parse(s).ok_or(MetaError::Bad)?,
    };
    let album_name = match text("albumName") {
        None => None,
        Some(raw) => Some(clean_album_name(&raw).ok_or(MetaError::Bad)?),
    };
    let clamp = |key: &str, max: usize| {
        text(key)
            .map(|c| clamp_chars(&c, max))
            .filter(|c| !c.is_empty())
    };
    Ok(Meta {
        client_id,
        part,
        name,
        caption: clamp("caption", MAX_CAPTION_CHARS),
        album: text("album").filter(|s| !s.is_empty()),
        album_name,
        scope,
        taken_at: clamp("takenAt", MAX_TAKEN_AT_CHARS),
        source_chat: clamp("sourceChat", MAX_SHORT_FIELD_CHARS),
        source_label: clamp("sourceLabel", MAX_SHORT_FIELD_CHARS),
    })
}

/// The JSON body of a patch or an album call, or the answer to refuse it with.
#[allow(clippy::result_large_err)]
async fn json_body(body: Body) -> Result<Value, Response> {
    let bytes = match read_capped(body, MAX_JSON_BODY).await {
        Ok(b) => b,
        Err(ReadError::TooBig) => {
            return Err(refused(
                StatusCode::PAYLOAD_TOO_LARGE,
                "That request is too long.",
            ))
        }
        Err(ReadError::Broken) => {
            return Err(refused(StatusCode::BAD_REQUEST, "The request was cut off."))
        }
    };
    serde_json::from_slice(&bytes)
        .map_err(|_| refused(StatusCode::BAD_REQUEST, "Send a JSON object."))
}

/// The scope a body names, or `None` when it names none; an unknown one is refused.
#[allow(clippy::result_large_err)]
fn scope_of(v: &Value) -> Result<Option<ItemScope>, Response> {
    match v.get("scope") {
        None => Ok(None),
        Some(s) => match ItemScope::parse(s.as_str().unwrap_or("")) {
            Some(scope) => Ok(Some(scope)),
            None => Err(refused(
                StatusCode::BAD_REQUEST,
                "The scope must be `everyone` or `me`.",
            )),
        },
    }
}

/// `POST /library/upload`: one file, raw body, described by the `X-Library-Meta` header. The
/// bytes are streamed to a temporary file while they are hashed, then stored. The same
/// `clientId` with the same bytes comes back as it is (`already`); with different bytes it is a
/// conflict. A preview must be a JPEG, PNG or WebP picture. 411 without a `Content-Length`, 413
/// over the part's limit (judged by the declared length before a byte is read, and again while
/// reading), 429 when the hub already holds four uploads, 507 when the library is full.
async fn post_upload(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let (client, lib) = match gate(&state, &headers, false) {
        Ok(g) => g,
        Err(r) => return *r,
    };
    let acted = match act_for(&state, &client, &headers) {
        Ok(a) => a,
        Err(r) => return *r,
    };
    let Some(raw_meta) = headers.get("x-library-meta").and_then(|v| v.to_str().ok()) else {
        return refused(
            StatusCode::BAD_REQUEST,
            "Send an X-Library-Meta header describing the file.",
        );
    };
    let meta = match parse_meta(raw_meta) {
        Ok(m) => m,
        Err(MetaError::Name) => {
            return refused(StatusCode::BAD_REQUEST, "That file name cannot be stored.");
        }
        Err(MetaError::Bad) => {
            return refused(
                StatusCode::BAD_REQUEST,
                "That upload's description is not valid.",
            );
        }
    };
    let Some(declared) = headers
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse::<u64>().ok())
    else {
        return refused(
            StatusCode::LENGTH_REQUIRED,
            "Send a Content-Length header with the file.",
        );
    };
    let limit = lib.limits().part_limit(meta.part);
    if declared > limit {
        return refused(StatusCode::PAYLOAD_TOO_LARGE, "That file is too big.");
    }
    let Some(_permit) = lib.upload_permit() else {
        return refused(
            StatusCode::TOO_MANY_REQUESTS,
            "The hub is busy with uploads; try again in a moment.",
        );
    };
    // Before a byte is read: the album must be there, the item known, and a new original must
    // fit the quota.
    let lib2 = lib.clone();
    let (part, client_id, album, source_client, declared) = (
        meta.part,
        meta.client_id.clone(),
        meta.album.clone(),
        acted.id,
        declared,
    );
    let pre = match tokio::task::spawn_blocking(move || {
        lib2.pre_upload(part, &client_id, album.as_deref(), source_client, declared)
    })
    .await
    {
        Ok(Ok(pre)) => pre,
        _ => return broken(),
    };
    match pre {
        PreCheck::Full => {
            return refused(StatusCode::INSUFFICIENT_STORAGE, "The library is full.");
        }
        PreCheck::BadAlbum => {
            return refused(StatusCode::BAD_REQUEST, "That album doesn't exist.");
        }
        PreCheck::UnknownClient => {
            return refused(StatusCode::CONFLICT, "That item isn't in the library.");
        }
        PreCheck::New | PreCheck::Existing => {}
    }
    // The bytes, streamed to a temporary file while they are hashed.
    let tmp = lib.tmp_path();
    let declared_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let streamed = match stream_to_file(body, limit, &tmp).await {
        Ok(s) => s,
        Err(StreamError::Timeout) => {
            let _ = std::fs::remove_file(&tmp);
            return refused(
                StatusCode::REQUEST_TIMEOUT,
                "The upload did not finish in time.",
            );
        }
        Err(StreamError::TooBig) => {
            let _ = std::fs::remove_file(&tmp);
            return refused(StatusCode::PAYLOAD_TOO_LARGE, "That file is too big.");
        }
        Err(StreamError::Broken) => {
            let _ = std::fs::remove_file(&tmp);
            return refused(StatusCode::BAD_REQUEST, "The upload was cut off.");
        }
    };
    let finish = FinishUpload {
        part: meta.part,
        client_id: meta.client_id,
        name: meta.name,
        caption: meta.caption,
        album: meta.album,
        album_name: meta.album_name,
        scope: meta.scope,
        taken_at: meta.taken_at,
        source_kind: if client.has(Scope::Peer) {
            if meta.source_chat.is_some() {
                "chat".to_owned()
            } else {
                "pc".to_owned()
            }
        } else {
            "phone".to_owned()
        },
        source_chat: meta.source_chat,
        source_label: meta.source_label.unwrap_or_else(|| client.machine.clone()),
        source_client: acted.id,
        owner_person: acted.person_id,
        changed_by: acted.person_id,
        tmp,
        size: streamed.0,
        sha: streamed.1,
        declared: declared_type,
    };
    let lib2 = lib.clone();
    let outcome = match tokio::task::spawn_blocking(move || lib2.finish_upload(&finish)).await {
        Ok(outcome) => outcome,
        _ => return broken(),
    };
    match outcome {
        Ok(UploadOutcome::Created { item, seq }) => {
            let id = item["id"].as_str().unwrap_or("?").to_owned();
            broadcast(&state, seq);
            eprintln!("library: {} ({}) stored {}", client.name, client.person, id);
            (StatusCode::CREATED, Json(json!({ "item": item }))).into_response()
        }
        Ok(UploadOutcome::Already { item }) => {
            Json(json!({ "item": item, "already": true })).into_response()
        }
        Ok(UploadOutcome::Updated { item, seq }) => {
            let id = item["id"].as_str().unwrap_or("?").to_owned();
            broadcast(&state, seq);
            eprintln!(
                "library: {} ({}) updated {}",
                client.name, client.person, id
            );
            Json(json!({ "item": item })).into_response()
        }
        Ok(UploadOutcome::Unchanged { item }) => Json(json!({ "item": item })).into_response(),
        Ok(UploadOutcome::Conflict) => refused(
            StatusCode::CONFLICT,
            "That upload id is already in the library with different bytes.",
        ),
        Ok(UploadOutcome::TooBig) => {
            refused(StatusCode::PAYLOAD_TOO_LARGE, "That file is too big.")
        }
        Ok(UploadOutcome::Full) => {
            refused(StatusCode::INSUFFICIENT_STORAGE, "The library is full.")
        }
        Ok(UploadOutcome::UnknownClient) => {
            refused(StatusCode::CONFLICT, "That item isn't in the library.")
        }
        Ok(UploadOutcome::BadPreview) => refused(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "A preview must be a JPEG, PNG or WebP picture.",
        ),
        Ok(UploadOutcome::BadAlbum) => {
            refused(StatusCode::BAD_REQUEST, "That album doesn't exist.")
        }
        Err(why) => {
            eprintln!("library: the upload could not be stored: {why}");
            broken()
        }
    }
}

/// Why a streamed upload could not be stored.
enum StreamError {
    /// The body took longer than [`UPLOAD_WAIT`].
    Timeout,
    /// The body was longer than the part allows.
    TooBig,
    /// The connection was cut off, or the file could not be written.
    Broken,
}

/// The body, streamed to `tmp` and hashed, within [`UPLOAD_WAIT`]. A body over `limit` is
/// drained up to [`DRAIN_EXTRA`] past it and then refused, so the client finishes sending.
async fn stream_to_file(
    body: Body,
    limit: u64,
    tmp: &std::path::Path,
) -> Result<(u64, String), StreamError> {
    match tokio::time::timeout(UPLOAD_WAIT, stream(body, limit, tmp)).await {
        Ok(r) => r,
        Err(_) => Err(StreamError::Timeout),
    }
}

async fn stream(
    body: Body,
    limit: u64,
    tmp: &std::path::Path,
) -> Result<(u64, String), StreamError> {
    let mut file = tokio::fs::File::create(tmp)
        .await
        .map_err(|_| StreamError::Broken)?;
    let mut hasher = Sha256::new();
    let mut body = std::pin::pin!(body);
    let mut total = 0u64;
    while let Some(frame) = std::future::poll_fn(|cx| body.as_mut().poll_frame(cx)).await {
        let Ok(frame) = frame else {
            return Err(StreamError::Broken);
        };
        let Ok(data) = frame.into_data() else {
            continue;
        };
        total += data.len() as u64;
        if total > limit {
            // Over the limit: keep reading so the client finishes sending, then refuse.
            if total > limit + DRAIN_EXTRA {
                return Err(StreamError::TooBig);
            }
            continue;
        }
        hasher.update(&data);
        file.write_all(&data)
            .await
            .map_err(|_| StreamError::Broken)?;
    }
    if total > limit {
        return Err(StreamError::TooBig);
    }
    let mut sha = String::with_capacity(64);
    for byte in hasher.finalize().iter() {
        let _ = write!(sha, "{byte:02x}");
    }
    Ok((total, sha))
}

/// `GET /library/status`: proves the address and the token work, and tells the phone the knobs
/// it shows: how long an item may sit in the built-in album, the most one file may be, and how
/// much of the library is taken.
async fn get_status(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let (_client, lib) = match gate(&state, &headers, false) {
        Ok(g) => g,
        Err(r) => return *r,
    };
    let lib2 = lib.clone();
    let used = match tokio::task::spawn_blocking(move || lib2.used_bytes()).await {
        Ok(Ok(used)) => used,
        _ => return broken(),
    };
    let limits = lib.limits();
    Json(json!({
        "ok": true,
        "version": VERSION,
        "inboxDays": limits.inbox_days,
        "maxItemBytes": limits.max_item_bytes,
        "quotaBytes": limits.quota_bytes,
        "usedBytes": used,
    }))
    .into_response()
}

/// `GET /library/albums`: the albums the caller sees by default — the shared ones and their own
/// personal ones — each with the number of live items it holds. A bare array.
async fn get_albums(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let (client, lib) = match gate(&state, &headers, false) {
        Ok(g) => g,
        Err(r) => return *r,
    };
    let acted = match act_for(&state, &client, &headers) {
        Ok(a) => a,
        Err(r) => return *r,
    };
    let lib2 = lib.clone();
    let caller = acted.person_id;
    let albums = match tokio::task::spawn_blocking(move || lib2.albums_view(caller)).await {
        Ok(Ok(albums)) => albums,
        _ => return broken(),
    };
    Json(albums).into_response()
}

/// `GET /library/changes?since=<seq>&limit=<n>`: everything that changed since `seq`, in order —
/// items, albums and memberships, a page of at most 500. Deleted rows come as
/// `{id, deleted: true}` (and `purged: true` once their bytes are gone). Every row for every
/// person, unfiltered: the default view is applied by the machine, never here. The answer's `seq`
/// is the number the next page carries on from.
async fn get_changes(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    RawQuery(query): RawQuery,
) -> Response {
    let (_client, lib) = match gate(&state, &headers, true) {
        Ok(g) => g,
        Err(r) => return *r,
    };
    let since = query_value(query.as_deref(), "since")
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(0);
    let limit = query_value(query.as_deref(), "limit")
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(MAX_FEED_LIMIT)
        .clamp(1, MAX_FEED_LIMIT);
    let lib2 = lib.clone();
    let feed = match tokio::task::spawn_blocking(move || lib2.changes(since, limit)).await {
        Ok(Ok(v)) => v,
        _ => return broken(),
    };
    Json(feed).into_response()
}

/// `GET /library/items/{id}/original`: the file as it was shared.
async fn get_original(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    send_bytes(state, headers, id, Part::Original).await
}

/// `GET /library/items/{id}/preview`: the picture a machine draws as a thumbnail.
async fn get_preview(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    send_bytes(state, headers, id, Part::Preview).await
}

/// `GET /library/items/{id}/readable`: the file in a form every machine can open.
async fn get_readable(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    send_bytes(state, headers, id, Part::Readable).await
}

/// What one blob route serves: the bytes' hash, the type to answer with, and their length.
struct Blob {
    sha: String,
    mime: String,
    size: u64,
}

/// The blob an item's `part` is kept under. `None` when the item, the part or the bytes are
/// gone. An original is served as its stored type; a preview or readable copy is judged by its
/// own first bytes, so a browser never renders what they do not confirm.
fn blob_of(lib: &Library, row: &ItemRow, part: Part) -> Option<Blob> {
    let sha = match part {
        Part::Original => row.sha256.clone(),
        Part::Preview => row.preview_sha.clone()?,
        Part::Readable => row.readable_sha.clone()?,
    };
    let path = lib.blob_path(&sha);
    let size = std::fs::metadata(&path).ok()?.len();
    let mime = match part {
        Part::Original => row.mime.clone(),
        _ => {
            let mut head = [0u8; 64 * 1024];
            let mut file = std::fs::File::open(&path).ok()?;
            let n = std::io::Read::read(&mut file, &mut head).ok()?;
            images::sniff_any(&head[..n])
                .map(|found| found.mime().to_owned())
                .unwrap_or_else(|| "application/octet-stream".to_owned())
        }
    };
    Some(Blob { sha, mime, size })
}

/// The start of a single open-ended `Range: bytes=N-`, or `None` for anything else (a bounded
/// range, several ranges, or a malformed one — those are served the whole file).
fn parse_range(value: &str) -> Option<u64> {
    let spec = value.strip_prefix("bytes=")?.trim();
    let (start, rest) = spec.split_once('-')?;
    if !rest.is_empty() {
        return None;
    }
    start.trim().parse().ok()
}

async fn send_bytes(state: Arc<AppState>, headers: HeaderMap, id: String, part: Part) -> Response {
    let gated = match part {
        Part::Readable => gate(&state, &headers, true),
        Part::Original | Part::Preview => gate_any(
            &state,
            &headers,
            &[Scope::Phone, Scope::Peer],
            "only a computer or the phone app may read the library's files",
        ),
    };
    let (client, lib) = match gated {
        Ok(g) => g,
        Err(r) => return *r,
    };
    // A computer mirrors every row and applies the default view itself. A phone has no such view,
    // so it is applied here, for the token's own person.
    let viewer = (!client.has(Scope::Peer)).then_some(client.person_id);
    let lib2 = lib.clone();
    let found = match tokio::task::spawn_blocking(move || {
        let row = match lib2.item(&id) {
            Ok(Some(row)) => row,
            _ => return None,
        };
        // Not the phone's to see: answered like an item that does not exist.
        if row.purged || viewer.is_some_and(|person| !readable_on_phone(&row, person)) {
            return None;
        }
        blob_of(&lib2, &row, part)
    })
    .await
    {
        Ok(found) => found,
        _ => return broken(),
    };
    let Some(blob) = found else {
        return refused(StatusCode::NOT_FOUND, "That file isn't in the library.");
    };
    // A single open-ended range is honoured; the whole file is served otherwise.
    let start = headers
        .get(header::RANGE)
        .and_then(|v| parse_range(v.to_str().unwrap_or("")))
        .unwrap_or_default();
    if start >= blob.size {
        let mut answer = refused(
            StatusCode::RANGE_NOT_SATISFIABLE,
            "That file is not that long.",
        );
        answer.headers_mut().insert(
            header::CONTENT_RANGE,
            HeaderValue::from_str(&format!("bytes */{}", blob.size)).unwrap(),
        );
        return answer;
    }
    let path = lib.blob_path(&blob.sha);
    let mut file = match tokio::fs::File::open(&path).await {
        Ok(f) => f,
        Err(_) => {
            return refused(StatusCode::NOT_FOUND, "That file isn't in the library.");
        }
    };
    if start > 0 && file.seek(std::io::SeekFrom::Start(start)).await.is_err() {
        return refused(StatusCode::NOT_FOUND, "That file isn't in the library.");
    }
    // The bytes, streamed in chunks: nothing is ever held whole in memory.
    type Chunked = (tokio::fs::File, u64, Vec<u8>);
    let stream = futures_util::stream::try_unfold(
        (file, blob.size - start, Vec::new()),
        |(mut file, mut left, mut buf)| async move {
            let out: Result<Option<(Bytes, Chunked)>, axum::Error> = if left == 0 {
                Ok(None)
            } else {
                let want = (64 * 1024).min(left as usize);
                buf.resize(want, 0);
                match tokio::io::AsyncReadExt::read(&mut file, &mut buf[..want]).await {
                    Ok(0) | Err(_) => Ok(None),
                    Ok(n) => {
                        left -= n as u64;
                        Ok(Some((Bytes::from(buf[..n].to_vec()), (file, left, buf))))
                    }
                }
            };
            out
        },
    );
    let mut answer = Response::builder()
        .status(if start > 0 {
            StatusCode::PARTIAL_CONTENT
        } else {
            StatusCode::OK
        })
        .header(header::CONTENT_TYPE, blob.mime)
        .header(header::CONTENT_LENGTH, blob.size - start)
        .header(header::ETAG, format!("\"{}\"", blob.sha))
        .header(header::ACCEPT_RANGES, "bytes")
        // A person's own file: no shared cache keeps it, and no reader guesses another type.
        .header(header::CACHE_CONTROL, "private, no-cache")
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff");
    if start > 0 {
        answer = answer.header(
            header::CONTENT_RANGE,
            format!("bytes {}-{}/{}", start, blob.size - 1, blob.size),
        );
    }
    match answer.body(Body::from_stream(stream)) {
        Ok(response) => response,
        Err(_) => broken(),
    }
}

/// `PATCH /library/items/{id}`: `{caption?, scope?, albums?: {set?, add?, remove?}}` — change
/// what an item says, whom it is for, and which albums it is in. `set` replaces every album;
/// `add` and `remove` adjust. The answer is the item as it is now.
async fn patch_item(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    body: Body,
) -> Response {
    let (client, lib) = match gate(&state, &headers, true) {
        Ok(g) => g,
        Err(r) => return *r,
    };
    let acted = match act_for(&state, &client, &headers) {
        Ok(a) => a,
        Err(r) => return *r,
    };
    let v = match json_body(body).await {
        Ok(v) => v,
        Err(answer) => return answer,
    };
    let scope = match scope_of(&v) {
        Ok(s) => s,
        Err(answer) => return answer,
    };
    let ids = |key: &str| {
        v.get("albums")
            .and_then(|a| a.get(key))
            .and_then(Value::as_array)
            .map(|list| {
                list.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect::<Vec<String>>()
            })
    };
    let caption = v.get("caption").and_then(Value::as_str).map(str::to_owned);
    let set = ids("set");
    let add = ids("add").unwrap_or_default();
    let remove = ids("remove").unwrap_or_default();
    let lib2 = lib.clone();
    let id2 = id.clone();
    let changed_by = acted.person_id;
    let out = match tokio::task::spawn_blocking(move || {
        lib2.patch_item(
            &id2,
            caption.as_deref(),
            scope,
            set,
            add,
            remove,
            changed_by,
        )
    })
    .await
    {
        Ok(Ok(out)) => out,
        _ => return broken(),
    };
    match out {
        PatchOutcome::Updated { item, seq } => {
            let id = item["id"].as_str().unwrap_or("?").to_owned();
            broadcast(&state, seq);
            eprintln!(
                "library: {} ({}) changed {}",
                client.name, client.person, id
            );
            Json(json!({ "item": item })).into_response()
        }
        PatchOutcome::Unchanged { item } => Json(json!({ "item": item })).into_response(),
        PatchOutcome::NotFound => refused(StatusCode::NOT_FOUND, "That item isn't in the library."),
        PatchOutcome::AlreadyDeleted => {
            refused(StatusCode::CONFLICT, "That item is already deleted.")
        }
        PatchOutcome::BadAlbum => refused(StatusCode::BAD_REQUEST, "That album doesn't exist."),
    }
}

/// `DELETE /library/items/{id}`: take an item out. Its Undo window is 7 days; a sweep purges it
/// after that. Anyone in the household may delete any item.
async fn delete_item(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    let (client, lib) = match gate(&state, &headers, true) {
        Ok(g) => g,
        Err(r) => return *r,
    };
    let acted = match act_for(&state, &client, &headers) {
        Ok(a) => a,
        Err(r) => return *r,
    };
    let lib2 = lib.clone();
    let id2 = id.clone();
    let changed_by = acted.person_id;
    let out = match tokio::task::spawn_blocking(move || lib2.delete_item(&id2, changed_by)).await {
        Ok(Ok(out)) => out,
        _ => return broken(),
    };
    match out {
        ItemDeleteOutcome::Deleted { seq } => {
            broadcast(&state, seq);
            eprintln!(
                "library: {} ({}) deleted {}",
                client.name, client.person, id
            );
            Json(json!({ "ok": true })).into_response()
        }
        ItemDeleteOutcome::NotFound => {
            refused(StatusCode::NOT_FOUND, "That item isn't in the library.")
        }
        // Deleting what is already deleted is not an error: the library is as asked.
        ItemDeleteOutcome::AlreadyDeleted => Json(json!({ "ok": true })).into_response(),
    }
}

/// `POST /library/items/{id}/restore`: bring a deleted item back. The Undo window is 7 days;
/// after that the item is gone for good.
async fn restore_item(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    let (client, lib) = match gate(&state, &headers, true) {
        Ok(g) => g,
        Err(r) => return *r,
    };
    let acted = match act_for(&state, &client, &headers) {
        Ok(a) => a,
        Err(r) => return *r,
    };
    let lib2 = lib.clone();
    let id2 = id.clone();
    let changed_by = acted.person_id;
    let out = match tokio::task::spawn_blocking(move || lib2.restore_item(&id2, changed_by)).await {
        Ok(Ok(out)) => out,
        _ => return broken(),
    };
    match out {
        ItemRestoreOutcome::Restored { seq } => {
            broadcast(&state, seq);
            eprintln!(
                "library: {} ({}) restored {}",
                client.name, client.person, id
            );
            Json(json!({ "ok": true })).into_response()
        }
        ItemRestoreOutcome::NotFound => {
            refused(StatusCode::NOT_FOUND, "That item isn't in the library.")
        }
        ItemRestoreOutcome::NotDeleted => refused(StatusCode::CONFLICT, "That item isn't deleted."),
        ItemRestoreOutcome::Purged => refused(StatusCode::CONFLICT, "That item is gone for good."),
    }
}

/// `POST /library/albums`: `{name, scope?}` — make an album. 201 with the album; 409 when a live
/// album of the same scope already has the name.
async fn make_album(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let (client, lib) = match gate(&state, &headers, true) {
        Ok(g) => g,
        Err(r) => return *r,
    };
    let acted = match act_for(&state, &client, &headers) {
        Ok(a) => a,
        Err(r) => return *r,
    };
    let v = match json_body(body).await {
        Ok(v) => v,
        Err(answer) => return answer,
    };
    let scope = match scope_of(&v) {
        Ok(Some(s)) => s,
        Ok(None) => ItemScope::Everyone,
        Err(answer) => return answer,
    };
    let Some(name) = v.get("name").and_then(Value::as_str).map(str::to_owned) else {
        return refused(
            StatusCode::BAD_REQUEST,
            "Send {\"name\": \"...\"} to make an album.",
        );
    };
    let lib2 = lib.clone();
    let out =
        match tokio::task::spawn_blocking(move || lib2.create_album(&name, scope, acted.person_id))
            .await
        {
            Ok(Ok(out)) => out,
            _ => return broken(),
        };
    match out {
        AlbumOutcome::Created { album, seq } => {
            let id = album["id"].as_str().unwrap_or("?").to_owned();
            broadcast(&state, seq);
            eprintln!(
                "library: {} ({}) made album {}",
                client.name, client.person, id
            );
            (StatusCode::CREATED, Json(json!({ "album": album }))).into_response()
        }
        AlbumOutcome::NameTaken => refused(
            StatusCode::CONFLICT,
            "An album with that name already exists.",
        ),
        AlbumOutcome::BadName => {
            refused(StatusCode::BAD_REQUEST, "That album name cannot be stored.")
        }
        _ => broken(),
    }
}

/// `PATCH /library/albums/{id}`: rename or rescope an album (`{name?, scope?}`). The built-in
/// album cannot be changed.
async fn patch_album(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    body: Body,
) -> Response {
    let (client, lib) = match gate(&state, &headers, true) {
        Ok(g) => g,
        Err(r) => return *r,
    };
    let _acted = match act_for(&state, &client, &headers) {
        Ok(a) => a,
        Err(r) => return *r,
    };
    let v = match json_body(body).await {
        Ok(v) => v,
        Err(answer) => return answer,
    };
    let scope = match scope_of(&v) {
        Ok(s) => s,
        Err(answer) => return answer,
    };
    let name = v.get("name").and_then(Value::as_str).map(str::to_owned);
    let lib2 = lib.clone();
    let id2 = id.clone();
    let out =
        match tokio::task::spawn_blocking(move || lib2.patch_album(&id2, name.as_deref(), scope))
            .await
        {
            Ok(Ok(out)) => out,
            _ => return broken(),
        };
    match out {
        AlbumOutcome::Updated { album, seq } => {
            let id = album["id"].as_str().unwrap_or("?").to_owned();
            broadcast(&state, seq);
            eprintln!(
                "library: {} ({}) changed album {}",
                client.name, client.person, id
            );
            Json(json!({ "album": album })).into_response()
        }
        AlbumOutcome::Unchanged { album } => Json(json!({ "album": album })).into_response(),
        AlbumOutcome::NotFound => {
            refused(StatusCode::NOT_FOUND, "That album isn't in the library.")
        }
        AlbumOutcome::NameTaken => refused(
            StatusCode::CONFLICT,
            "An album with that name already exists.",
        ),
        AlbumOutcome::BadName => {
            refused(StatusCode::BAD_REQUEST, "That album name cannot be stored.")
        }
        AlbumOutcome::Builtin => refused(
            StatusCode::BAD_REQUEST,
            "The built-in album cannot be renamed.",
        ),
        _ => broken(),
    }
}

/// `DELETE /library/albums/{id}`: take an album out. Its items stay; the memberships go, so a
/// mirror learns the items are no longer in it. The built-in album cannot be deleted.
async fn delete_album(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    let (client, lib) = match gate(&state, &headers, true) {
        Ok(g) => g,
        Err(r) => return *r,
    };
    let _acted = match act_for(&state, &client, &headers) {
        Ok(a) => a,
        Err(r) => return *r,
    };
    let lib2 = lib.clone();
    let id2 = id.clone();
    let out = match tokio::task::spawn_blocking(move || lib2.delete_album(&id2)).await {
        Ok(Ok(out)) => out,
        _ => return broken(),
    };
    match out {
        AlbumOutcome::Deleted { seq } => {
            broadcast(&state, seq);
            eprintln!(
                "library: {} ({}) deleted album {}",
                client.name, client.person, id
            );
            Json(json!({ "ok": true })).into_response()
        }
        AlbumOutcome::NotFound => {
            refused(StatusCode::NOT_FOUND, "That album isn't in the library.")
        }
        AlbumOutcome::Builtin => refused(
            StatusCode::BAD_REQUEST,
            "The built-in album cannot be deleted.",
        ),
        _ => broken(),
    }
}
