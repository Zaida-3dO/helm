//! The household library over real sockets: the gates, an upload walked from the phone's
//! description to the bytes back, albums and the changes feed, delete and restore, the sweep,
//! and the `lib_changed` frame down a machine's line. Three hubs: one with the library on (a
//! day's inbox), one with a ten-byte quota, and one switched off. The rules inside
//! `src/library.rs` are its own unit tests; these walk the routes and the statuses. Time is
//! driven by sweeping against a later clock, never by waiting. All text is synthetic.

use base64::{engine::general_purpose, Engine as _};
use futures_util::StreamExt;
use helm_hub::auth::{Scope, Scopes};
use helm_hub::library::{Library, Limits, MAX_CONCURRENT_UPLOADS};
use helm_hub::lines::Lines;
use helm_hub::mcp::Options;
use helm_hub::registry::Registry;
use helm_hub::server::{router, AppState};
use helm_hub::store::Store;
use helm_hub::telegram::now_ms;
use serde_json::{json, Value};
use std::fmt::Write as _;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::Message;

/// A machine's token: the `peer` scope, so it reaches every library route.
const PC: &str = "pc-token-0123456789abcdef";
/// A phone's token: the `voice` scope.
const PHONE: &str = "phone-token-0123456789abcde";
/// The phone app's token, of the same person: the `phone` scope.
const PHONE_APP: &str = "phone-app-token-0123456789a";
/// A line token with no library scope at all: refused everywhere.
const LINE: &str = "line-token-0123456789abcdef";
/// A token that is not in the registry.
const BAD: &str = "not-a-token-0123456789xyz";

/// One day, in milliseconds.
const DAY_MS: i64 = 86_400_000;

struct Hub {
    addr: String,
    /// The library this hub runs, held so a test can sweep it directly.
    lib: Option<Arc<Library>>,
    /// The phone app's token of another person.
    other_phone: String,
}

impl Hub {
    /// A hub with the four tokens above and another person's phone. `None` switches the library off.
    async fn start(limits: Option<Limits>) -> Hub {
        let mut registry = Registry::from_legacy_spec(
            &format!(
                "pc:{PC}:relay+peer, phone:{PHONE}:voice, phone-app:{PHONE_APP}:phone, \
                 line:{LINE}:relay"
            ),
            "Sam",
        )
        .unwrap();
        let other_phone = registry
            .add_client("Kim", "phone", &Scopes::new([Scope::Phone]))
            .unwrap()
            .token;
        let registry = Arc::new(Mutex::new(registry));
        let (lines, _upstream) = Lines::new(registry.clone());
        let lines = Arc::new(lines);
        let mut state = AppState::new(
            Store::open_in_memory().unwrap(),
            registry,
            Options {
                allow_mutate: false,
            },
            lines,
            None,
        );
        let lib = limits.map(|limits| {
            let dir =
                std::env::temp_dir().join(format!("helm-library-test-{}", uuid::Uuid::new_v4()));
            Arc::new(Library::open_in_memory(dir, limits).unwrap())
        });
        if let Some(lib) = lib.clone() {
            state = state.with_library(lib.clone());
        }
        let app = router(Arc::new(state));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Hub {
            addr,
            lib,
            other_phone,
        }
    }
}

// ----- HTTP -----

struct Reply {
    status: u16,
    head: String,
    body: Vec<u8>,
}

impl Reply {
    fn header(&self, name: &str) -> Option<&str> {
        self.head.lines().skip(1).find_map(|line| {
            let (n, v) = line.split_once(':')?;
            n.eq_ignore_ascii_case(name).then(|| v.trim())
        })
    }

    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or(Value::Null)
    }
}

/// A tiny HTTP/1.1 client over the socket, so the test needs no HTTP client crate. `len` is
/// the declared Content-Length; `None` sends none (the `extra` headers may carry a
/// `transfer-encoding: chunked` instead). The connection closes after the request.
async fn send(
    hub: &Hub,
    method: &str,
    target: &str,
    token: Option<&str>,
    len: Option<usize>,
    extra: &[(&str, &str)],
    body: &[u8],
) -> Reply {
    let mut req = format!("{method} {target} HTTP/1.1\r\nhost: hub\r\nconnection: close\r\n");
    if let Some(t) = token {
        req.push_str(&format!("authorization: Bearer {t}\r\n"));
    }
    if let Some(len) = len {
        req.push_str(&format!("content-length: {len}\r\n"));
    }
    for (n, v) in extra {
        req.push_str(&format!("{n}: {v}\r\n"));
    }
    req.push_str("\r\n");
    let mut bytes = req.into_bytes();
    bytes.extend_from_slice(body);
    let mut stream = tokio::net::TcpStream::connect(&hub.addr).await.unwrap();
    stream.write_all(&bytes).await.unwrap();
    let mut out = Vec::new();
    let _ = stream.read_to_end(&mut out).await;
    let status: u16 = out
        .get(9..12)
        .and_then(|s| std::str::from_utf8(s).ok())
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let cut = out.windows(4).position(|w| w == b"\r\n\r\n").map(|i| i + 4);
    let (head, body) = match cut {
        Some(i) => (
            String::from_utf8_lossy(&out[..i]).into_owned(),
            out[i..].to_vec(),
        ),
        None => (String::from_utf8_lossy(&out).into_owned(), Vec::new()),
    };
    Reply { status, head, body }
}

/// The `X-Library-Meta` header value for one upload: base64url of the JSON.
fn meta_header(client_id: &str, part: &str, name: &str) -> String {
    general_purpose::URL_SAFE
        .encode(json!({ "clientId": client_id, "part": part, "name": name }).to_string())
}

/// `POST /library/upload` as a phone or a machine makes it.
async fn upload(
    hub: &Hub,
    token: &str,
    client_id: &str,
    part: &str,
    name: &str,
    ctype: Option<&str>,
    body: &[u8],
) -> Reply {
    let meta = meta_header(client_id, part, name);
    let ctype = ctype.unwrap_or("application/octet-stream");
    let extra = [("x-library-meta", meta.as_str()), ("content-type", ctype)];
    send(
        hub,
        "POST",
        "/library/upload",
        Some(token),
        Some(body.len()),
        &extra,
        body,
    )
    .await
}

/// A handful of bytes that start like a PNG: enough for the type, nothing more. `seed` keeps
/// two of them different.
fn png_bytes(seed: u8) -> Vec<u8> {
    let mut b = b"\x89PNG\r\n\x1a\n".to_vec();
    b.extend(std::iter::repeat_n(seed, 24));
    b
}

fn sha256_hex(b: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let mut s = String::with_capacity(64);
    for byte in Sha256::digest(b) {
        let _ = write!(s, "{byte:02x}");
    }
    s
}

fn is(kind: &'static str) -> impl Fn(&Value) -> bool {
    move |f| f["type"] == kind
}

// ----- WebSockets -----

type Ws =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

/// Helm's relay line, up: connected with the PC token, the welcome read.
async fn relay_line(hub: &Hub) -> Ws {
    let mut req = format!("ws://{}/relay", hub.addr)
        .into_client_request()
        .unwrap();
    req.headers_mut()
        .insert("authorization", format!("Bearer {PC}").parse().unwrap());
    let mut ws = match tokio_tungstenite::connect_async(req).await {
        Ok((ws, _)) => ws,
        Err(e) => panic!("the line would not open: {e}"),
    };
    next_where(&mut ws, "welcome", is("welcome")).await;
    ws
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
                skipped.push(t.to_string());
            }
            Ok(Some(Ok(_))) => {}
            Ok(other) => {
                panic!("the socket ended while waiting for {what}: {other:?}; {skipped:?}")
            }
        }
    }
}

#[tokio::test]
async fn the_household_walk() {
    let hub = Hub::start(Some(Limits {
        max_item_bytes: 100 * 1024 * 1024,
        quota_bytes: 20 * 1024 * 1024 * 1024,
        inbox_days: 1,
    }))
    .await;

    // ----- the gates: 401 first, then 404 for a switched-off hub, then 403 -----
    let r = send(&hub, "GET", "/library/status", None, None, &[], &[]).await;
    assert_eq!(r.status, 401, "no token at all");
    let r = send(&hub, "GET", "/library/status", Some(BAD), None, &[], &[]).await;
    assert_eq!(r.status, 401, "a token that is not in the registry");
    let r = send(&hub, "GET", "/library/status", Some(LINE), None, &[], &[]).await;
    assert_eq!(r.status, 403, "a line token has no library scope");
    let off = Hub::start(None).await;
    let r = send(&off, "GET", "/library/status", None, None, &[], &[]).await;
    assert_eq!(r.status, 401, "the token is checked before the library");
    let r = send(&off, "GET", "/library/status", Some(PC), None, &[], &[]).await;
    assert_eq!(r.status, 404, "the library is switched off on this hub");

    // ----- the status and the album list, as the phone sees them -----
    let r = send(&hub, "GET", "/library/status", Some(PHONE), None, &[], &[]).await;
    assert_eq!(r.status, 200);
    let v = r.json();
    assert_eq!(v["ok"], json!(true));
    assert_eq!(v["version"], json!(1));
    assert_eq!(v["maxItemBytes"], json!(100 * 1024 * 1024));
    assert_eq!(v["inboxDays"], json!(1));
    let r = send(&hub, "GET", "/library/albums", Some(PHONE), None, &[], &[]).await;
    assert_eq!(r.status, 200);
    let albums = r.json();
    let inbox = albums
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["id"] == "inbox")
        .expect("the built-in album is there");
    assert_eq!(inbox["name"], "Sent from mobile");
    // The phone may not read the feed or change anything.
    let r = send(
        &hub,
        "GET",
        "/library/changes?since=0",
        Some(PHONE),
        None,
        &[],
        &[],
    )
    .await;
    assert_eq!(r.status, 403);

    // ----- the uploads' refusals first -----
    // No declared length.
    let meta = meta_header("upload-walk-1", "original", "chunked.bin");
    let extra = [
        ("x-library-meta", meta.as_str()),
        ("transfer-encoding", "chunked"),
    ];
    let r = send(
        &hub,
        "POST",
        "/library/upload",
        Some(PHONE),
        None,
        &extra,
        b"0\r\n\r\n",
    )
    .await;
    assert_eq!(r.status, 411, "no Content-Length");
    // Declared longer than the part allows, judged before a byte is read.
    let meta = meta_header("upload-walk-1", "original", "big.bin");
    let extra = [("x-library-meta", meta.as_str())];
    let r = send(
        &hub,
        "POST",
        "/library/upload",
        Some(PHONE),
        Some(300 * 1024 * 1024),
        &extra,
        &[],
    )
    .await;
    assert_eq!(r.status, 413, "over the part's limit");

    // ----- a real upload, from the phone -----
    let png = png_bytes(7);
    let r = upload(
        &hub,
        PHONE,
        "upload-walk-1",
        "original",
        "photo.png",
        Some("image/png"),
        &png,
    )
    .await;
    assert_eq!(r.status, 201, "the upload is stored");
    let item = r.json()["item"].clone();
    let item_id = item["id"].as_str().unwrap().to_owned();
    assert_eq!(item["name"], "photo.png");
    assert_eq!(item["mime"], "image/png");
    assert_eq!(item["size"], json!(32));
    assert_eq!(item["sha256"], sha256_hex(&png));
    assert_eq!(item["sourceKind"], "phone");

    // The same upload id with the same bytes comes back as it is.
    let r = upload(
        &hub,
        PHONE,
        "upload-walk-1",
        "original",
        "photo.png",
        Some("image/png"),
        &png,
    )
    .await;
    assert_eq!(r.status, 200);
    assert_eq!(r.json()["already"], json!(true));
    assert_eq!(r.json()["item"]["id"], item["id"]);
    // With different bytes it is a conflict.
    let mut different = png.clone();
    different.push(0);
    let r = upload(
        &hub,
        PHONE,
        "upload-walk-1",
        "original",
        "photo.png",
        Some("image/png"),
        &different,
    )
    .await;
    assert_eq!(r.status, 409, "the same upload id with different bytes");

    // A preview that is not a picture: refused before it is stored.
    let r = upload(
        &hub,
        PHONE,
        "upload-walk-1",
        "preview",
        "doc.pdf",
        Some("application/pdf"),
        b"%PDF-1.4 no picture here",
    )
    .await;
    assert_eq!(r.status, 415, "a preview that is not a picture");

    // A preview for the item, then the bytes back.
    let r = upload(
        &hub,
        PHONE,
        "upload-walk-1",
        "preview",
        "photo.png",
        Some("image/png"),
        &png,
    )
    .await;
    assert_eq!(r.status, 200);
    assert!(!r.json()["item"]["previewSha"].is_null());
    let r = send(
        &hub,
        "GET",
        &format!("/library/items/{item_id}/preview"),
        Some(PC),
        None,
        &[],
        &[],
    )
    .await;
    assert_eq!(r.status, 200);
    assert_eq!(r.body, png);
    assert_eq!(r.header("content-type"), Some("image/png"));
    assert_eq!(r.header("cache-control"), Some("private, no-cache"));
    assert_eq!(r.header("x-content-type-options"), Some("nosniff"));

    // ----- the original, its hash, and a range -----
    let r = send(
        &hub,
        "GET",
        &format!("/library/items/{item_id}/original"),
        Some(PC),
        None,
        &[],
        &[],
    )
    .await;
    assert_eq!(r.status, 200);
    assert_eq!(r.body, png);
    assert_eq!(
        r.header("etag"),
        Some(format!("\"{}\"", sha256_hex(&png)).as_str())
    );
    assert_eq!(r.header("accept-ranges"), Some("bytes"));
    let r = send(
        &hub,
        "GET",
        &format!("/library/items/{item_id}/original"),
        Some(PC),
        None,
        &[("range", "bytes=4-")],
        &[],
    )
    .await;
    assert_eq!(r.status, 206);
    assert_eq!(
        r.header("content-range"),
        Some(format!("bytes 4-{}/{}", png.len() - 1, png.len()).as_str())
    );
    assert_eq!(r.body, png[4..].to_vec());
    let r = send(
        &hub,
        "GET",
        &format!("/library/items/{item_id}/original"),
        Some(PC),
        None,
        &[("range", "bytes=99999-")],
        &[],
    )
    .await;
    assert_eq!(r.status, 416, "a start past the end");
    assert_eq!(r.header("content-range"), Some("bytes */32"));
    // An item that is not there.
    let r = send(
        &hub,
        "GET",
        "/library/items/not-an-item-00/original",
        Some(PC),
        None,
        &[],
        &[],
    )
    .await;
    assert_eq!(r.status, 404);

    // ----- an album, and the item moved into it -----
    let body = serde_json::to_vec(&json!({ "name": "Trip" })).unwrap();
    let r = send(
        &hub,
        "POST",
        "/library/albums",
        Some(PC),
        Some(body.len()),
        &[("content-type", "application/json")],
        &body,
    )
    .await;
    assert_eq!(r.status, 201);
    let album = r.json()["album"].clone();
    let album_id = album["id"].as_str().unwrap().to_owned();
    // The same name twice is a conflict; a scope that is not there is refused.
    let body = serde_json::to_vec(&json!({ "name": "Trip" })).unwrap();
    let r = send(
        &hub,
        "POST",
        "/library/albums",
        Some(PC),
        Some(body.len()),
        &[("content-type", "application/json")],
        &body,
    )
    .await;
    assert_eq!(r.status, 409, "the album name is taken");
    let body = serde_json::to_vec(&json!({ "name": "Elsewhere", "scope": "somewhere" })).unwrap();
    let r = send(
        &hub,
        "POST",
        "/library/albums",
        Some(PC),
        Some(body.len()),
        &[("content-type", "application/json")],
        &body,
    )
    .await;
    assert_eq!(r.status, 400, "the scope must be everyone or me");

    let body = serde_json::to_vec(&json!({ "albums": { "add": [album_id] } })).unwrap();
    let r = send(
        &hub,
        "PATCH",
        &format!("/library/items/{item_id}"),
        Some(PC),
        Some(body.len()),
        &[("content-type", "application/json")],
        &body,
    )
    .await;
    assert_eq!(r.status, 200);
    assert_eq!(r.json()["item"]["id"], item["id"]);

    // ----- the changes feed -----
    let r = send(
        &hub,
        "GET",
        "/library/changes?since=0",
        Some(PC),
        None,
        &[],
        &[],
    )
    .await;
    assert_eq!(r.status, 200);
    let feed = r.json();
    let items = feed["items"].as_array().unwrap();
    assert!(
        items.iter().any(|i| i["id"] == item["id"]),
        "the feed carries the item"
    );
    assert!(
        feed["albums"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["id"] == album_id),
        "the feed carries the album"
    );
    assert!(
        feed["memberships"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["item"] == item["id"] && m["album"] == album_id),
        "the feed carries the move into the album"
    );
    assert_eq!(feed["more"], json!(false));
    let seq = feed["seq"].as_i64().unwrap();
    assert!(seq > 0);
    // From the feed's own number, nothing is left.
    let r = send(
        &hub,
        "GET",
        &format!("/library/changes?since={seq}"),
        Some(PC),
        None,
        &[],
        &[],
    )
    .await;
    assert_eq!(r.status, 200);
    assert!(r.json()["items"].as_array().unwrap().is_empty());

    // ----- the line hears about it -----
    let mut line = relay_line(&hub).await;
    let r = upload(
        &hub,
        PHONE,
        "upload-walk-2",
        "original",
        "second.png",
        Some("image/png"),
        &png_bytes(3),
    )
    .await;
    assert_eq!(r.status, 201);
    let frame = next_where(&mut line, "lib_changed", is("lib_changed")).await;
    assert!(
        frame["seq"].as_i64().unwrap() > 0,
        "the frame carries a number"
    );

    // ----- delete, and bring it back -----
    let r = send(
        &hub,
        "DELETE",
        &format!("/library/items/{item_id}"),
        Some(PC),
        None,
        &[],
        &[],
    )
    .await;
    assert_eq!(r.status, 200);
    let r = send(
        &hub,
        "DELETE",
        &format!("/library/items/{item_id}"),
        Some(PC),
        None,
        &[],
        &[],
    )
    .await;
    assert_eq!(
        r.status, 200,
        "deleting what is already deleted is not an error"
    );
    let r = send(
        &hub,
        "POST",
        &format!("/library/items/{item_id}/restore"),
        Some(PC),
        None,
        &[],
        &[],
    )
    .await;
    assert_eq!(r.status, 200);
    let feed = send(
        &hub,
        "GET",
        "/library/changes?since=0",
        Some(PC),
        None,
        &[],
        &[],
    )
    .await
    .json();
    let restored = feed["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["id"] == json!(item_id))
        .expect("the restored item is in the feed");
    assert!(
        restored["changedBy"].is_number(),
        "a restore records who did it"
    );
    let r = send(
        &hub,
        "POST",
        &format!("/library/items/{item_id}/restore"),
        Some(PC),
        None,
        &[],
        &[],
    )
    .await;
    assert_eq!(r.status, 409, "it is not deleted any more");

    // ----- four uploads at once fill the hub -----
    let mut held = Vec::new();
    for n in 0..MAX_CONCURRENT_UPLOADS {
        let mut stream = tokio::net::TcpStream::connect(&hub.addr).await.unwrap();
        let meta = meta_header(&format!("hold-slot-{n}"), "original", "held.bin");
        let req = format!(
            "POST /library/upload HTTP/1.1\r\nhost: hub\r\nconnection: close\r\n\
             authorization: Bearer {PHONE}\r\nx-library-meta: {meta}\r\n\
             content-length: 4096\r\n\r\n"
        );
        // Headers and a few bytes, then the socket stays open: the upload is held.
        stream.write_all(req.as_bytes()).await.unwrap();
        stream.write_all(&[0u8; 16]).await.unwrap();
        held.push(stream);
    }
    // Let the hub take the four permits, then ask for a fifth.
    tokio::time::sleep(Duration::from_millis(300)).await;
    let r = upload(
        &hub,
        PHONE,
        "hold-fifth-1",
        "original",
        "free.bin",
        None,
        b"free",
    )
    .await;
    assert_eq!(r.status, 429, "the hub holds four uploads at once");
    drop(held);
    tokio::time::sleep(Duration::from_millis(300)).await;
    // With the four gone, an upload goes through again.
    let r = upload(
        &hub,
        PHONE,
        "hold-free-2",
        "original",
        "free.bin",
        None,
        b"free again",
    )
    .await;
    assert_eq!(r.status, 201, "the permits came back");
}

#[tokio::test]
async fn the_sweep_takes_out_and_purges() {
    let hub = Hub::start(Some(Limits {
        max_item_bytes: 100 * 1024 * 1024,
        quota_bytes: 20 * 1024 * 1024 * 1024,
        inbox_days: 1,
    }))
    .await;
    let lib = hub.lib.clone().unwrap();

    // Three items: one left in the built-in album, one kept in an album, one deleted.
    let a = upload(
        &hub,
        PHONE,
        "sweep-item-a",
        "original",
        "a.png",
        None,
        &png_bytes(1),
    )
    .await;
    assert_eq!(
        a.status,
        201,
        "first upload: {}",
        String::from_utf8_lossy(&a.body)
    );
    let a_id = a.json()["item"]["id"].as_str().unwrap().to_owned();
    let b = upload(
        &hub,
        PHONE,
        "sweep-item-b",
        "original",
        "b.png",
        None,
        &png_bytes(2),
    )
    .await;
    assert_eq!(b.status, 201);
    let b_id = b.json()["item"]["id"].as_str().unwrap().to_owned();
    let c = upload(
        &hub,
        PHONE,
        "sweep-item-c",
        "original",
        "c.png",
        None,
        &png_bytes(3),
    )
    .await;
    assert_eq!(c.status, 201);
    let c_id = c.json()["item"]["id"].as_str().unwrap().to_owned();

    let body = serde_json::to_vec(&json!({ "name": "Keep" })).unwrap();
    let r = send(
        &hub,
        "POST",
        "/library/albums",
        Some(PC),
        Some(body.len()),
        &[("content-type", "application/json")],
        &body,
    )
    .await;
    assert_eq!(r.status, 201);
    let album_id = r.json()["album"]["id"].as_str().unwrap().to_owned();
    let body = serde_json::to_vec(&json!({ "albums": { "add": [album_id] } })).unwrap();
    let r = send(
        &hub,
        "PATCH",
        &format!("/library/items/{b_id}"),
        Some(PC),
        Some(body.len()),
        &[("content-type", "application/json")],
        &body,
    )
    .await;
    assert_eq!(r.status, 200);
    let r = send(
        &hub,
        "DELETE",
        &format!("/library/items/{c_id}"),
        Some(PC),
        None,
        &[],
        &[],
    )
    .await;
    assert_eq!(r.status, 200);

    // Two days on: the inbox item is out, the kept one is not, and nothing is purged yet.
    let report = lib.sweep(now_ms() + 2 * DAY_MS).unwrap();
    assert_eq!(
        report.expired, 1,
        "only the item left in the built-in album"
    );
    assert_eq!(report.purged, 0);
    assert!(lib.item(&a_id).unwrap().unwrap().deleted_at.is_some());
    assert!(lib.item(&b_id).unwrap().unwrap().deleted_at.is_none());

    // Ten days on: the deleted item and the expired one are purged, their bytes gone.
    let report = lib.sweep(now_ms() + 10 * DAY_MS).unwrap();
    assert_eq!(report.purged, 2);
    let r = send(
        &hub,
        "GET",
        &format!("/library/items/{c_id}/original"),
        Some(PC),
        None,
        &[],
        &[],
    )
    .await;
    assert_eq!(r.status, 404, "a purged item has no bytes");
    let feed = send(
        &hub,
        "GET",
        "/library/changes?since=0",
        Some(PC),
        None,
        &[],
        &[],
    )
    .await
    .json();
    assert!(
        feed["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["id"] == c_id && i["deleted"] == json!(true) && i["purged"] == json!(true)),
        "the feed says the item is purged"
    );
    assert!(lib.item(&b_id).unwrap().unwrap().deleted_at.is_none());
}

#[tokio::test]
async fn a_phone_app_reads_the_pictures_its_person_sees() {
    let hub = Hub::start(Some(Limits {
        max_item_bytes: 1024 * 1024,
        quota_bytes: 1024 * 1024,
        inbox_days: 0,
    }))
    .await;
    // Sam's phone files a shared picture and a personal one, Kim's phone a personal one; the last
    // is Sam's and deleted. Each has a preview.
    let kim = hub.other_phone.clone();
    let mut ids = Vec::new();
    for (n, (token, scope)) in [
        (PHONE_APP, "everyone"),
        (PHONE_APP, "me"),
        (kim.as_str(), "me"),
        (PHONE_APP, "me"),
    ]
    .into_iter()
    .enumerate()
    {
        let mut id = String::new();
        for part in ["original", "preview"] {
            let client = format!("upload-phone-{n}");
            let meta = general_purpose::URL_SAFE.encode(
                json!({"clientId": client, "part": part, "name": "photo.png", "scope": scope})
                    .to_string(),
            );
            let png = png_bytes(n as u8);
            let r = send(
                &hub,
                "POST",
                "/library/upload",
                Some(token),
                Some(png.len()),
                &[("x-library-meta", &meta), ("content-type", "image/png")],
                &png,
            )
            .await;
            assert!(matches!(r.status, 200 | 201), "{n} {part}: {}", r.status);
            id = r.json()["item"]["id"].as_str().unwrap().to_owned();
        }
        ids.push(id);
    }
    let gone = format!("/library/items/{}", ids[3]);
    let r = send(&hub, "DELETE", &gone, Some(PC), None, &[], &[]).await;
    assert_eq!(r.status, 200);
    ids.push("not-an-item-00".into());

    let get = |id: &str, part: &str, token: &str| {
        let (target, token) = (format!("/library/items/{id}/{part}"), token.to_owned());
        let hub = &hub;
        async move { send(hub, "GET", &target, Some(&token), None, &[], &[]).await }
    };
    let names = ["shared", "Sam's", "Kim's", "deleted", "not there"];
    // (token, what it gets for each item)
    for (who, token, want) in [
        ("Sam's phone", PHONE_APP, [200, 200, 404, 404, 404]),
        ("Kim's phone", &kim, [200, 404, 200, 404, 404]),
        ("a computer", PC, [200, 200, 200, 200, 404]),
        ("a voice token", PHONE, [403; 5]),
        ("a line token", LINE, [403; 5]),
    ] {
        for part in ["original", "preview"] {
            let missing = get("not-an-item-00", part, token).await;
            for (n, id) in ids.iter().enumerate() {
                let r = get(id, part, token).await;
                assert_eq!(r.status, want[n], "{who}, {} {part}", names[n]);
                match r.status {
                    200 => assert_eq!(r.body, png_bytes(n as u8)),
                    // Someone else's reads exactly like one that does not exist.
                    404 => {
                        let undated = |r: &Reply| -> Vec<String> {
                            let dated = |l: &&str| !l.to_ascii_lowercase().starts_with("date:");
                            r.head.lines().filter(dated).map(str::to_owned).collect()
                        };
                        assert_eq!(undated(&r), undated(&missing));
                        assert_eq!(r.body, missing.body);
                    }
                    _ => {}
                }
            }
        }
    }
    // The readable copy, the feed and every change stay with the computers.
    let shared = format!("/library/items/{}", ids[0]);
    for (method, target) in [
        ("GET", format!("{shared}/readable")),
        ("GET", "/library/changes?since=0".to_owned()),
        ("DELETE", shared),
    ] {
        let r = send(&hub, method, &target, Some(PHONE_APP), None, &[], &[]).await;
        assert_eq!(r.status, 403, "{method} {target}");
    }
}

#[tokio::test]
async fn the_full_library_refuses() {
    // A ten-byte quota: nothing fits.
    let hub = Hub::start(Some(Limits {
        max_item_bytes: 100 * 1024 * 1024,
        quota_bytes: 10,
        inbox_days: 0,
    }))
    .await;
    let r = upload(
        &hub,
        PHONE,
        "tiny-quota-1",
        "original",
        "big.bin",
        None,
        &[0u8; 64],
    )
    .await;
    assert_eq!(r.status, 507, "the library is full");
}
