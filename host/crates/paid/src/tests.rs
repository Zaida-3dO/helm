//! Four broad tests against an in-process stand-in for both services on an ephemeral port. Every
//! key here is an obviously fake value; nothing leaves this computer and nothing costs money.

use crate::budget::usd;
use crate::keys::{self, Service};
use crate::media;
use crate::net::Bases;
use crate::openrouter::{parse, Model};
use crate::router::Router;
use crate::service::Paid;
use crate::store::{self, Settings};
use crate::types::{PaidItemState as S, PaidRun, PaidRunState};
use helm_chats::local::{
    CardBusy, CardHeld, GpuHold, Lane, LocalModels, LocalServer, LocalTurn, QueueInfo,
};
use helm_chats::types::{ChatSource, LocalModelInfo, LocalServerKind, OffServer};
use helm_consent::{AllowKinds, ConsentDecideArgs, Decision};
use helm_core::credentials::CredentialStore;
use helm_core::db::{Database, MigrationRegistry};
use helm_core::plan_limits::Who;
use helm_hosttools::{CallOrigin, HostToolRegistry, ToolCtx, ToolHandler};
use helm_ipc::{EventSink, RecordingSink, Services};
use helm_platform::keychain::MemoryKeychain;
use helm_platform::private::PrivateRoots;
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const TEXT_KEY: &str = "sk-or-fake-test-key-0000";
const FAL_KEY: &str = "fake-fal-key:0000-test";

const MODELS: &str = r#"{"data":[
 {"id":"maker/good","name":"Maker: Good","created":5,"context_length":100000,
  "pricing":{"prompt":"0.000001","completion":"0.00001","input_cache_read":"0.0000001"},
  "architecture":{"input_modalities":["text","image"],"output_modalities":["text"]},
  "top_provider":{"max_completion_tokens":1000},
  "supported_parameters":["tools"],"endpoints":["/api/v1/messages"]},
 {"id":"maker/good:batch","name":"b","context_length":100000,"pricing":{"prompt":"0","completion":"0"},
  "architecture":{"output_modalities":["text"]},"supported_parameters":["tools"],"endpoints":["/api/v1/messages"]},
 {"id":"anthropic/claude","name":"c","context_length":100000,"pricing":{"prompt":"1","completion":"1"},
  "architecture":{"output_modalities":["text"]},"supported_parameters":["tools"],"endpoints":["/api/v1/messages"]},
 {"id":"maker/unpriced","name":"u","context_length":100000,"pricing":{"prompt":"-1","completion":"1"},
  "architecture":{"output_modalities":["text"]},"supported_parameters":["tools"],"endpoints":["/api/v1/messages"]},
 {"id":"maker/fee","name":"f","context_length":100000,"pricing":{"prompt":"1","completion":"1","request":"0.01"},
  "architecture":{"output_modalities":["text"]},"supported_parameters":["tools"],"endpoints":["/api/v1/messages"]},
 {"id":"maker/notools","name":"n","context_length":100000,"pricing":{"prompt":"1","completion":"1"},
  "architecture":{"output_modalities":["text"]},"supported_parameters":[],"endpoints":["/api/v1/messages"]}]}"#;

struct Seen {
    line: String,
    auth: String,
    body: Value,
}

/// The stand-in: what it was asked, and whether clips may finish yet.
struct Stub {
    url: String,
    seen: Mutex<Vec<Seen>>,
    finish: AtomicBool,
    tickets: AtomicUsize,
    /// What a unit of Kling 4 costs, as fal tells it.
    kling: Mutex<f64>,
}

impl Stub {
    fn start() -> Arc<Stub> {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let stub = Arc::new(Stub {
            url: format!("http://{}", listener.local_addr().unwrap()),
            seen: Mutex::default(),
            finish: AtomicBool::new(false),
            tickets: AtomicUsize::new(0),
            kling: Mutex::new(0.157),
        });
        let me = stub.clone();
        std::thread::spawn(move || {
            for conn in listener.incoming().flatten() {
                let me = me.clone();
                std::thread::spawn(move || me.answer(conn));
            }
        });
        stub
    }

    fn answer(&self, mut s: TcpStream) {
        let (mut head, mut byte) = (Vec::new(), [0u8; 1]);
        while !head.ends_with(b"\r\n\r\n") && s.read(&mut byte).unwrap_or(0) == 1 {
            head.push(byte[0]);
        }
        let head = String::from_utf8_lossy(&head).into_owned();
        let header = |name: &str| {
            head.lines()
                .filter_map(|l| l.split_once(':'))
                .find(|(n, _)| n.eq_ignore_ascii_case(name))
                .map(|(_, v)| v.trim().to_owned())
        };
        let mut body = vec![0u8; header("content-length").map_or(0, |n| n.parse().unwrap())];
        s.read_exact(&mut body).unwrap();
        let line = head.lines().next().unwrap_or("").replace(" HTTP/1.1", "");
        let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
        self.seen.lock().unwrap().push(Seen {
            line: line.clone(),
            auth: header("authorization").unwrap_or_default(),
            body: body.clone(),
        });
        let said = body.to_string();
        let (status, kind, out) = if line.ends_with("/models") {
            (200, "application/json", MODELS.to_owned())
        } else if line.ends_with("/messages") {
            let usage = if said.contains("with cost") {
                r#""usage":{"input_tokens":10,"output_tokens":100,"cost":0.5}"#
            } else {
                r#""usage":{"output_tokens":100}"#
            };
            let usage = format!("data: {{\"type\":\"message_delta\",{usage}}}\n\n");
            let end = if said.contains("cut off") { "" } else { &usage };
            if said.contains("no credit") {
                (
                    402,
                    "application/json",
                    r#"{"error":{"message":"Insufficient credits"}}"#.to_owned(),
                )
            } else if said.contains("busy") {
                (
                    429,
                    "application/json",
                    format!(
                        r#"{{"error":{{"message":"slow down {TEXT_KEY} https://x.example/signed"}}}}"#
                    ),
                )
            } else {
                (200, "text/event-stream", format!(
                    "event: message_start\ndata: {{\"type\":\"message_start\",\"message\":{{\"usage\":{{\"input_tokens\":1000,\"cache_read_input_tokens\":10000}}}}}}\n\ndata: {{\"type\":\"content_block_delta\",\"delta\":{{\"text\":\"hi\"}}}}\n\n{end}"
                ))
            }
        } else if line.contains("/models/pricing") {
            let prices: Vec<Value> = line
                .split_once("endpoint_id=")
                .map_or("", |(_, l)| l)
                .split(',')
                .map(|e| json!({"endpoint_id": e, "unit_price": *self.kling.lock().unwrap(), "unit": "second", "currency": "USD"}))
                .collect();
            (
                200,
                "application/json",
                json!({ "prices": prices }).to_string(),
            )
        } else if line.contains("/upload/initiate") {
            (200, "application/json", json!({"file_url": format!("{}/given/0", self.url), "upload_url": format!("{}/put/0", self.url)}).to_string())
        } else if line.starts_with("POST /fal/queue/") {
            if said.contains("lost") {
                return; // the line drops: it may have been taken
            }
            if said.contains("refused") {
                (
                    422,
                    "application/json",
                    r#"{"detail":[{"loc":["body","prompt"],"msg":"not allowed"}]}"#.to_owned(),
                )
            } else {
                let n = self.tickets.fetch_add(1, Ordering::SeqCst);
                let at = |w: &str| format!("{}/fal/{w}/{n}", self.url);
                (200, "application/json", json!({"status_url": at("status"), "response_url": at("result"), "cancel_url": at("cancel")}).to_string())
            }
        } else if line.contains("/fal/status/") {
            let s = if self.finish.load(Ordering::SeqCst) {
                "COMPLETED"
            } else {
                "IN_PROGRESS"
            };
            (200, "application/json", json!({ "status": s }).to_string())
        } else if line.contains("/fal/result/") {
            (
                200,
                "application/json",
                json!({"video": {"url": format!("{}/files/a.mp4", self.url)}}).to_string(),
            )
        } else if line.contains("/files/") {
            (200, "video/mp4", "the clip".to_owned())
        } else {
            (200, "application/json", "{}".to_owned())
        };
        let _ = write!(
            s,
            "HTTP/1.1 {status} X\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{out}",
            out.len()
        );
    }

    fn lines(&self, with: &str) -> usize {
        self.seen
            .lock()
            .unwrap()
            .iter()
            .filter(|s| s.line.contains(with))
            .count()
    }
}

struct Env {
    dir: tempfile::TempDir,
    stub: Arc<Stub>,
    db: Arc<Database>,
    keychain: Arc<MemoryKeychain>,
    sink: Arc<RecordingSink>,
}

impl Env {
    fn new() -> Env {
        let dir = tempfile::tempdir().unwrap();
        let mut migrations = MigrationRegistry::new();
        helm_chats::register_migrations(&mut migrations);
        helm_consent::register_migrations(&mut migrations);
        crate::register_migrations(&mut migrations);
        let db = Arc::new(Database::open(&dir.path().join("t.db"), &migrations).unwrap());
        let out = dir.path().join("out");
        db.write(|tx| {
            tx.execute_batch(
                "INSERT INTO projects(id, name, created_at) VALUES ('p', 'P', 0);
                 INSERT INTO chats(id, project_id, provider, model, created_at, updated_at)
                     VALUES ('chat', 'p', 'openrouter', 'maker/good', 0, 0),
                            ('other', 'p', 'openrouter', 'maker/good', 0, 0);",
            )?;
            store::save(
                tx,
                &Settings {
                    output_folder: out.to_string_lossy().into_owned(),
                    models: vec!["maker/good".into()],
                    ..Settings::default()
                },
            )
        })
        .unwrap();
        Env {
            dir,
            stub: Stub::start(),
            db,
            keychain: Arc::default(),
            sink: Arc::new(RecordingSink::default()),
        }
    }

    /// The service as a start of Helm makes it: a second one is a restart.
    fn paid(&self) -> Arc<Paid> {
        let home = self.dir.path().join("profile");
        let creds = CredentialStore::new(&home.join("credentials"), "test", self.keychain.clone());
        Paid::new(
            self.db.clone(),
            creds,
            Bases::resolve(Some(&self.stub.url)),
            &home,
            vec![home.clone()],
            self.sink.clone() as Arc<dyn EventSink>,
        )
    }

    fn limit(&self, usd: f64) {
        self.db
            .write(|tx| {
                let s = Settings {
                    monthly_limit_usd: usd,
                    ..store::load(tx)
                };
                store::save(tx, &s)
            })
            .unwrap();
    }

    fn spent(&self) -> f64 {
        self.db.snapshot(|tx| store::spent_since(tx, 0)).unwrap()
    }

    fn picture(&self, name: &str, w: u32, h: u32) -> String {
        let mut b = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR".to_vec();
        b.extend(w.to_be_bytes());
        b.extend(h.to_be_bytes());
        b.extend([8, 2, 0, 0, 0, 0, 0, 0, 0]);
        self.file(name, &b)
    }

    fn file(&self, name: &str, bytes: &[u8]) -> String {
        let p = self.dir.path().join(name);
        std::fs::write(&p, bytes).unwrap();
        p.to_string_lossy().into_owned()
    }

    /// An MP4 as far as its length is concerned.
    fn video(&self, name: &str, seconds: f64) -> String {
        let mut mvhd = vec![0u8; 12];
        mvhd.extend(1000u32.to_be_bytes());
        mvhd.extend(((seconds * 1000.0) as u32).to_be_bytes());
        let mut b = b"\x00\x00\x00\x10ftypisomxxxx".to_vec();
        b.extend((mvhd.len() as u32 + 16).to_be_bytes());
        b.extend(b"moov");
        b.extend((mvhd.len() as u32 + 8).to_be_bytes());
        b.extend(b"mvhd");
        b.extend(mvhd);
        self.file(name, &b)
    }
}

fn until(what: &str, f: impl Fn() -> bool) {
    let end = Instant::now() + Duration::from_secs(20);
    while !f() {
        assert!(Instant::now() < end, "{what}");
        std::thread::sleep(Duration::from_millis(30));
    }
}

#[test]
fn the_table_prices_what_is_asked_and_refuses_what_a_model_does_not_take() {
    let env = Env::new();
    let inner = env.dir.path().join("profile");
    std::fs::create_dir_all(&inner).unwrap();
    let private = PrivateRoots::new(&[inner]);
    let a = env.picture("a.png", 1280, 720);
    let small = env.picture("small.png", 200, 200);
    let long = env.picture("long.png", 3000, 400);
    let hidden = env.picture("profile/x.png", 1280, 720);
    let clip = env.video("walk.mp4", 7.2);
    let fake = env.file("no.mp4", b"not a video at all");
    for (ask, usd, endpoint) in [
        (
            json!({"model": "kling-4", "startImage": a}),
            1.175,
            "kling/v4/image-to-video",
        ),
        (
            json!({"model": "kling-4", "prompt": "x", "seconds": 10, "resolution": "4k"}),
            5.49,
            "kling/v4/text-to-video",
        ),
        (
            json!({"model": "kling-4-flash", "prompt": "x"}),
            0.47,
            "kling/v4/flash/text-to-video",
        ),
        (
            json!({"model": "kling-4.5-preview", "prompt": "x", "seconds": 45, "resolution": "480p"}),
            2.97,
            "kling/v4.5-preview/text-to-video",
        ),
        (
            json!({"model": "kling-3", "startImage": a}),
            0.84,
            "fal-ai/kling-video/v3/pro/image-to-video",
        ),
        (
            json!({"model": "kling-3", "startImage": a, "sound": false}),
            0.56,
            "fal-ai/kling-video/v3/pro/image-to-video",
        ),
        (
            json!({"model": "kling-3-standard", "prompt": "x", "sound": false}),
            0.42,
            "fal-ai/kling-video/v3/standard/text-to-video",
        ),
        // 7.2 seconds are billed as 8.
        (
            json!({"model": "kling-3-motion", "startImage": a, "sourceVideo": clip}),
            1.344,
            "fal-ai/kling-video/v3/pro/motion-control",
        ),
        (
            json!({"model": "kling-3-motion-standard", "startImage": a, "sourceVideo": clip}),
            1.008,
            "fal-ai/kling-video/v3/standard/motion-control",
        ),
        (
            json!({"model": "seedance-2.6", "startImage": a}),
            2.5272,
            "bytedance/seedance-2.6/image-to-video",
        ),
        (
            json!({"model": "seedream-5.5", "prompt": "x"}),
            0.0525,
            "bytedance/seedream/v5.5/text-to-image",
        ),
        (
            json!({"model": "seedream-5.5", "prompt": "x", "images": [a, a], "resolution": "1k"}),
            0.054,
            "bytedance/seedream/v5.5/edit",
        ),
        (
            json!({"model": "kling-image-4", "prompt": "x", "resolution": "8K", "aspect": "3:2"}),
            0.157,
            "kling/v4/text-to-image",
        ),
    ] {
        let (item, files) = media::plan(0, &ask, &private).unwrap_or_else(|e| panic!("{ask}: {e}"));
        assert!((item.price - usd).abs() < 1e-9, "{ask}: {}", item.price);
        assert_eq!(item.endpoint, endpoint, "{ask}");
        assert_eq!(files.len(), item.inputs.len());
    }
    let body = |v: Value| media::plan(0, &v, &private).unwrap().0.body;
    assert_eq!(
        body(json!({"model": "kling-4", "prompt": "x"})),
        json!({"prompt": "x", "duration": 5, "resolution": "1080p"})
    );
    assert_eq!(
        body(json!({"model": "seedance-2.6", "prompt": "x"}))["duration"],
        "5",
        "as text"
    );
    for (ask, why) in [
        (json!({}), "model is required"),
        (json!({"model": "sora"}), "no model sora"),
        (
            json!({"model": "kling-4", "prompt": "x", "colour": 1}),
            "colour is not a field",
        ),
        (json!({"model": "kling-4"}), "a prompt is needed"),
        (
            json!({"model": "kling-4", "prompt": "x", "seconds": 31}),
            "3 to 30",
        ),
        (
            json!({"model": "kling-4", "prompt": "x", "resolution": "480p"}),
            "720p, 1080p, 4k",
        ),
        (
            json!({"model": "kling-4", "prompt": "x", "sound": true}),
            "does not take sound",
        ),
        (
            json!({"model": "kling-4", "startImage": a, "aspect": "1:1"}),
            "leave aspect out",
        ),
        (
            json!({"model": "kling-4-flash", "startImage": a, "endImage": a}),
            "does not take endImage",
        ),
        (
            json!({"model": "kling-4.5-preview", "startImage": a, "endImage": a}),
            "a prompt is needed",
        ),
        (
            json!({"model": "kling-4", "startImage": small}),
            "at least 300",
        ),
        (
            json!({"model": "kling-4", "startImage": long}),
            "too long and narrow",
        ),
        (
            json!({"model": "kling-4", "startImage": hidden}),
            "Helm's own data",
        ),
        (
            json!({"model": "kling-4", "startImage": "a.png"}),
            "startImage:",
        ),
        (
            json!({"model": "kling-3-motion", "startImage": a}),
            "needs startImage and sourceVideo",
        ),
        (
            json!({"model": "kling-3-motion", "startImage": a, "sourceVideo": fake}),
            "MP4 or MOV",
        ),
        (
            json!({"model": "seedream-5.5", "prompt": "x", "startImage": a}),
            "go in images",
        ),
    ] {
        let e = media::plan(0, &ask, &private)
            .map(|_| ())
            .expect_err(&ask.to_string());
        assert!(e.contains(why), "{ask}: {e}");
    }
    // A price fal writes by the token or by thousands of them is the same price.
    assert!(media::price_known(
        "bytedance/seedance-2.6/image-to-video",
        0.0000234
    ));
    assert!(media::price_known("kling/v4/image-to-video", 0.157));
    assert!(!media::price_known("kling/v4/image-to-video", 0.2));

    // The settings a chat sends, strict; and which addresses a key or a file may go to.
    let base = Settings::default();
    for bad in [
        json!({"monthlyLimitUsd": -1}),
        json!({"monthlyLimitUsd": 1001}),
        json!({"models": ["anthropic/claude"]}),
        json!({"models": ["a/b:batch"]}),
        json!({"chatsMayUse": 1}),
        json!({"key": "x"}),
        json!([]),
    ] {
        assert!(crate::ext::apply_patch(&base, &bad, &[]).is_err(), "{bad}");
    }
    let s =
        crate::ext::apply_patch(&base, &json!({"models": ["openrouter/a/b", "a/b"]}), &[]).unwrap();
    assert_eq!(s.models, ["a/b"]);
    let live = Bases::resolve(Some("http://example.com"));
    assert_eq!(live, Bases::default(), "only this computer stands in");
    for (url, ok) in [
        ("https://queue.fal.run/x", true),
        ("http://queue.fal.run/x", false),
        ("https://queue.fal.run.evil.example/x", false),
        ("https://a@queue.fal.run/x", false),
    ] {
        assert_eq!(live.is_queue(url), ok, "{url}");
    }
    for (url, ok) in [
        ("https://v3.fal.media/a.mp4", true),
        ("https://storage.googleapis.com/falserverless/a", true),
        ("https://storage.googleapis.com/other/a", false),
        ("https://127.0.0.1/a", false),
    ] {
        assert_eq!(live.is_result(url), ok, "{url}");
    }

    // The list of text models: only what a chat can use, at a price that is known.
    let list = parse(MODELS).unwrap();
    assert_eq!(
        list.iter()
            .map(|m: &Model| m.id.as_str())
            .collect::<Vec<_>>(),
        ["maker/good"]
    );
    assert_eq!(
        (
            list[0].name.as_str(),
            list[0].vision,
            list[0].answer_limit()
        ),
        ("Good", true, 1000)
    );
}

#[test]
fn a_chats_answers_go_through_the_relay_and_are_booked_within_the_limit() {
    let env = Env::new();
    let paid = env.paid();
    assert!(
        paid.server("maker/good", Some("chat"))
            .unwrap_err()
            .starts_with("Pay as you go:"),
        "no key yet"
    );
    keys::set(&paid.creds, Service::OpenRouter, TEXT_KEY).unwrap();
    assert!(keys::set(&paid.creds, Service::OpenRouter, "${NAME}").is_err());
    paid.catalogue.refresh(0).unwrap();
    assert!(
        paid.server("maker/good", None).is_err(),
        "small jobs never run on it"
    );
    let at = paid.server("maker/good", Some("chat")).unwrap();
    assert!(at.paid && at.base_url.starts_with("http://127.0.0.1:") && at.key != TEXT_KEY);

    let ask = |token: &str, path: &str, words: &str, origin: bool| {
        let mut r = crate::net::agent(Duration::from_secs(10))
            .post(format!("{}{path}", at.base_url))
            .header("authorization", format!("Bearer {token}"))
            .header("anthropic-version", "2023-06-01")
            .header("x-secret", "stays here");
        if origin {
            r = r.header("origin", "https://page.example");
        }
        let body = json!({"model": "something/dearer", "max_tokens": 500_000, "stream": true, "metadata": {"user_id": "who"},
            "messages": [{"role": "user", "content": words}], "tools": [{"name": "Read"}, {"type": "web_search_1", "name": "w"}]});
        let mut res = r.send(body.to_string()).unwrap();
        (
            res.status().as_u16(),
            res.body_mut().read_to_string().unwrap(),
        )
    };
    for (token, path, origin, want) in [
        ("wrong", "/v1/messages", false, 401),
        (at.key.as_str(), "/v1/models", false, 404),
        (at.key.as_str(), "/v1/messages", true, 403),
    ] {
        assert_eq!(ask(token, path, "x", origin).0, want, "{path}");
    }
    assert_eq!(
        env.stub.lines("/messages"),
        0,
        "none of those was passed on"
    );

    // Tokens at list price: 1,000 in, 10,000 from the cache, 100 out.
    let (status, text) = ask(&at.key, "/v1/messages?beta=true", "hello", false);
    assert_eq!(status, 200);
    assert!(
        text.contains("\"text\":\"hi\"") && !text.contains(TEXT_KEY),
        "{text}"
    );
    until("booked", || env.spent() > 0.0);
    assert!((env.spent() - 0.003).abs() < 1e-9, "{}", env.spent());
    {
        let seen = env.stub.seen.lock().unwrap();
        let sent = seen.iter().find(|s| s.line.contains("/messages")).unwrap();
        assert_eq!(sent.auth, format!("Bearer {TEXT_KEY}"));
        assert_eq!(
            (&sent.body["model"], &sent.body["max_tokens"]),
            (&json!("maker/good"), &json!(1000))
        );
        assert_eq!(
            sent.body["tools"],
            json!([{"name": "Read"}]),
            "no tool the service would bill for"
        );
        assert!(sent.body.get("metadata").is_none());
        assert_eq!(
            sent.body["provider"]["max_price"],
            json!({"prompt": "1.000000", "completion": "10.000000", "request": "0"}),
            "nobody dearer than the price it is booked at may answer"
        );
    }
    // The service's own figure wins when it gives one.
    ask(&at.key, "/v1/messages", "with cost", false);
    until("booked", || (env.spent() - 0.503).abs() < 1e-9);

    // One that stops before its last figures may be charged to its full length: 1,000 tokens.
    ask(&at.key, "/v1/messages", "cut off", false);
    until("booked", || (env.spent() - 0.515).abs() < 1e-9);
    env.db
        .write(|tx| tx.execute("DELETE FROM paid_spend WHERE usd = 0.012", []))
        .unwrap();

    let (status, text) = ask(&at.key, "/v1/messages", "no credit", false);
    assert!(
        status == 400 && text.contains("Pay as you go:") && text.contains("no credit left"),
        "{text}"
    );
    let (status, text) = ask(&at.key, "/v1/messages", "busy", false);
    assert!(
        status == 429 && !text.contains(TEXT_KEY) && !text.contains("signed"),
        "{text}"
    );
    assert!(
        (env.spent() - 0.503).abs() < 1e-9,
        "a refusal costs nothing"
    );
    assert_eq!(paid.budget.month().unwrap().held, 0.0);

    // An answer Helm stopped in the middle of counts at the next start, once, at what was held.
    let under_way = store::Spend {
        id: "under-way".into(),
        service: Service::OpenRouter,
        chat_id: Some("chat".into()),
        what: "Good".into(),
        usd: 0.25,
        estimated: true,
    };
    std::mem::forget(env.paid().budget.reserve_open(&under_way).unwrap());
    drop(
        paid.budget
            .reserve_open(&store::Spend {
                id: "free".into(),
                ..under_way
            })
            .unwrap(),
    );
    assert!((env.spent() - 0.503).abs() < 1e-9);
    for _ in 0..2 {
        let _ = env.paid();
        assert!((env.spent() - 0.753).abs() < 1e-9, "{}", env.spent());
    }
    env.db
        .write(|tx| tx.execute("DELETE FROM paid_spend WHERE id = 'under-way'", []))
        .unwrap();

    let before = env.stub.lines("/messages");
    env.limit(0.505);
    let (status, text) = ask(&at.key, "/v1/messages", "hello", false);
    assert!(status == 400 && text.contains("monthly limit"), "{text}");
    assert_eq!(
        env.stub.lines("/messages"),
        before,
        "refused before it was sent"
    );
    assert!(paid.can_run("maker/good"), "a little is left");
    env.limit(0.5);
    assert!(!paid.can_run("maker/good"));
    env.limit(25.0);

    // A chat that moved to another model, and a launch that was replaced, are both turned away.
    let newer = paid.server("maker/good", Some("chat")).unwrap();
    assert_eq!(ask(&at.key, "/v1/messages", "x", false).0, 401);
    env.db
        .write(|tx| tx.execute("UPDATE chats SET provider = NULL WHERE id = 'chat'", []))
        .unwrap();
    let (status, text) = ask(&newer.key, "/v1/messages", "x", false);
    assert!(
        status == 400 && text.contains("no longer on that model"),
        "{text}"
    );
    let view = serde_json::to_string(&paid.view().unwrap()).unwrap();
    assert!(
        !view.contains(TEXT_KEY) && view.contains("\"hasTextKey\":true"),
        "{view}"
    );
}

struct Chat<'a> {
    env: &'a Env,
    services: Arc<Services>,
    tools: HostToolRegistry,
}

impl<'a> Chat<'a> {
    fn new(env: &'a Env, paid: &Arc<Paid>) -> Self {
        let mut kinds = AllowKinds::new();
        crate::register_allow_kinds(&mut kinds);
        let mut services = Services::default();
        services.insert(env.db.clone());
        services.insert(paid.clone());
        services.insert(Arc::new(kinds));
        let mut tools = HostToolRegistry::new();
        crate::register_host_tools(&mut tools);
        Chat {
            env,
            services: Arc::new(services),
            tools,
        }
    }

    fn call(&self, id: &str, args: Value) -> Result<Value, String> {
        let ctx = ToolCtx {
            caller_chat_id: "chat".into(),
            is_child: false,
            tool_call_id: Some(id.into()),
            origin: CallOrigin::Agent,
            services: self.services.clone(),
            events: self.env.sink.clone(),
            ops: None,
        };
        let ToolHandler::Blocking(f) = &self.tools.get("app_make_media").unwrap().handler else {
            panic!("blocking")
        };
        f(&ctx, args).map_err(|e| e.text())
    }

    fn make(&self, id: &str, prompts: &[&str]) -> String {
        let items: Vec<Value> = prompts
            .iter()
            .map(|p| json!({"model": "kling-4", "prompt": p, "startImage": self.env.picture("start.png", 1280, 720)}))
            .collect();
        let r = self
            .call(
                id,
                json!({"action": "make", "title": "Harbour: at/dawn", "items": items}),
            )
            .unwrap();
        assert_eq!(r["state"], "waiting");
        r["runId"].as_str().unwrap().to_owned()
    }

    /// Answer the card of `run`; what the chat is told.
    fn decide(&self, run: &str, decision: Decision) -> String {
        let request: String = self
            .env
            .db
            .snapshot(|tx| {
                tx.query_row(
                    "SELECT request_id FROM paid_runs WHERE id = ?1",
                    [run],
                    |r| r.get(0),
                )
            })
            .map_err(|e: rusqlite::Error| e)
            .unwrap();
        let events: Arc<dyn EventSink> = self.env.sink.clone();
        let args = ConsentDecideArgs {
            request_id: request.clone(),
            decision,
            grant_minutes: None,
            note: None,
        };
        let d = helm_consent::decide_and_apply(&self.services, &events, &args, "app").unwrap();
        if let Some(h) = d.applying {
            h.join().unwrap();
        }
        self.env
            .db
            .snapshot(|tx| {
                tx.query_row(
                    "SELECT COALESCE(outcome, '') FROM consent_requests WHERE id = ?1",
                    [&request],
                    |r| r.get(0),
                )
            })
            .map_err(|e: rusqlite::Error| e)
            .unwrap()
    }

    fn run(&self, id: &str) -> PaidRun {
        let v = self
            .call("s", json!({"action": "status", "runId": id}))
            .unwrap();
        serde_json::from_value(v).unwrap()
    }

    fn ended(&self, id: &str) -> PaidRun {
        until("the run ends", || {
            !matches!(self.run(id).state, PaidRunState::Making)
        });
        self.run(id)
    }
}

#[test]
fn clips_are_made_only_after_a_yes_and_are_never_paid_for_twice() {
    let env = Env::new();
    let paid = env.paid();
    let chat = Chat::new(&env, &paid);
    let ask =
        json!({"action": "make", "title": "x", "items": [{"model": "kling-4", "prompt": "x"}]});
    assert!(
        chat.call("k", ask.clone())
            .unwrap_err()
            .contains("\"payg\""),
        "no key: names the page"
    );
    keys::set(&paid.creds, Service::Fal, FAL_KEY).unwrap();
    env.limit(1.0);
    assert!(
        chat.call("k", ask)
            .unwrap_err()
            .contains("\"monthlyLimitUsd\": 2"),
        "over the limit: names the call"
    );
    env.limit(25.0);

    // One card for all of them, with each price; the same call again is the same card.
    let run = chat.make(
        "1",
        &["pans over the harbour", "is lost on the way", "is refused"],
    );
    assert_eq!(chat.make("1", &["something else"]), run);
    let card: String = env
        .db
        .snapshot(|tx| tx.query_row("SELECT summary FROM consent_requests", [], |r| r.get(0)))
        .map_err(|e: rusqlite::Error| e)
        .unwrap();
    assert!(
        card.starts_with("Spend about $3.53 on 3 clips: Harbour: at/dawn"),
        "{card}"
    );
    assert!(
        card.contains("1. Kling 4, 5 s, 1080p, from start.png: $1.18. pans over"),
        "{card}"
    );
    assert_eq!(
        (env.stub.lines("/fal/queue/"), env.stub.lines("initiate")),
        (0, 0),
        "nothing was sent before the yes"
    );

    let said = chat.decide(&run, Decision::Allow);
    assert!(said.starts_with("The 3 clips are being made now"), "{said}");
    until("the first is under way", || {
        chat.run(&run).items[0].state == S::Making
    });
    assert!(
        (paid.budget.month().unwrap().held - 1.175).abs() < 1e-9
            || paid.budget.month().unwrap().held > 1.0
    );
    env.stub.finish.store(true, Ordering::SeqCst);
    let done = chat.ended(&run);
    assert_eq!(
        done.items.iter().map(|i| i.state).collect::<Vec<_>>(),
        [S::Ready, S::Failed, S::Failed]
    );
    let made = PathBuf::from(done.items[0].path.as_ref().unwrap());
    assert_eq!(made.file_name().unwrap(), "Harbour at dawn 1.mp4");
    assert_eq!(std::fs::read(&made).unwrap(), b"the clip");
    assert!(done.items[1]
        .error
        .as_ref()
        .unwrap()
        .contains("may have been charged"));
    assert_eq!(
        done.items[2].error.as_deref(),
        Some("fal.ai: prompt: not allowed")
    );
    assert!(
        (env.spent() - 2.35).abs() < 1e-9,
        "the made one and the lost one, {}",
        usd(env.spent())
    );
    assert_eq!(
        env.stub.lines("POST /fal/queue/"),
        3,
        "each was asked for once"
    );
    {
        let seen = env.stub.seen.lock().unwrap();
        let sent = seen
            .iter()
            .find(|s| s.line.starts_with("POST /fal/queue/kling"))
            .unwrap();
        assert_eq!(sent.auth, format!("Key {FAL_KEY}"));
        assert_eq!(
            sent.body["start_image_url"],
            format!("{}/given/0", env.stub.url)
        );
        for s in seen
            .iter()
            .filter(|s| s.line.contains("/put/") || s.line.contains("/files/"))
        {
            assert_eq!(
                s.auth, "",
                "{}: the key goes only to fal's own doors",
                s.line
            );
        }
    }
    assert!(
        !env.dir
            .path()
            .join("profile/paid-media")
            .join(&run)
            .exists(),
        "the copies are gone"
    );

    // No; a changed price; called off before the answer; over the limit by then.
    let no = chat.make("2", &["a"]);
    chat.decide(&no, Decision::Deny);
    assert_eq!(chat.run(&no).state, PaidRunState::Declined);
    let dearer = chat.make("3", &["a"]);
    *env.stub.kling.lock().unwrap() = 0.2;
    assert!(chat
        .decide(&dearer, Decision::Allow)
        .contains("another price for Kling 4"));
    // Asked at that price, the card and the limit go by it (0.2 for 0.157); a yes to that price is
    // no yes to the next one, nor is a yes to a card fal had not confirmed.
    let price = |run: &str| chat.run(run).price_usd;
    let told = chat.make("3b", &["a"]);
    assert!((price(&told) - 1.4968).abs() < 1e-9, "{}", price(&told));
    *env.stub.kling.lock().unwrap() = 0.3;
    assert!(chat
        .decide(&told, Decision::Allow)
        .contains("another price for Kling 4"));
    *env.stub.kling.lock().unwrap() = 0.0;
    let unsure = chat.make("3c", &["a"]);
    *env.stub.kling.lock().unwrap() = 0.3;
    assert!(chat
        .decide(&unsure, Decision::Allow)
        .contains("another price for Kling 4"));
    *env.stub.kling.lock().unwrap() = 0.157;
    let off = chat.make("4", &["a"]);
    chat.call("5", json!({"action": "stop", "runId": off}))
        .unwrap();
    let cards: i64 = env
        .db
        .snapshot(|tx| {
            tx.query_row(
                "SELECT COUNT(*) FROM consent_requests WHERE state = 'pending'",
                [],
                |r| r.get(0),
            )
        })
        .map_err(|e: rusqlite::Error| e)
        .unwrap();
    assert_eq!(
        (chat.run(&off).state, cards),
        (PaidRunState::Stopped, 0),
        "its card went with it"
    );
    let late = chat.make("6", &["a"]);
    env.limit(3.0);
    assert!(chat
        .decide(&late, Decision::Allow)
        .contains("monthly limit"));
    env.limit(25.0);
    assert_eq!(
        env.stub.lines("POST /fal/queue/"),
        3,
        "none of them was sent"
    );

    // A restart: what fal took is followed, what was being sent is not sent again.
    env.stub.finish.store(false, Ordering::SeqCst);
    let run = chat.make("7", &["a", "b"]);
    let waiting = chat.make("8", &["a"]);
    let url = |w: &str| format!("{}/fal/{w}/9", env.stub.url);
    env.db
        .write(|tx| {
            tx.execute(
                "UPDATE paid_runs SET state = 'making' WHERE id = ?1",
                [&run],
            )?;
            tx.execute(
                "UPDATE paid_run_items SET state = 'submitting' WHERE run_id = ?1 AND idx = 1",
                [&run],
            )?;
            store::set_ticket(
                tx,
                &run,
                0,
                &store::Ticket {
                    status_url: url("status"),
                    response_url: url("result"),
                    cancel_url: url("cancel"),
                },
            )
        })
        .unwrap();
    std::fs::create_dir_all(env.dir.path().join("profile/paid-media/old")).unwrap();
    let paid = env.paid();
    let chat = Chat::new(&env, &paid);
    paid.resume();
    assert!(!env.dir.path().join("profile/paid-media/old").exists());
    assert_eq!(
        chat.run(&waiting).state,
        PaidRunState::Waiting,
        "its card can still be answered"
    );
    env.stub.finish.store(true, Ordering::SeqCst);
    let done = chat.ended(&run);
    assert_eq!(
        (done.items[0].state, done.items[1].state),
        (S::Ready, S::Failed)
    );
    assert!(Path::new(done.items[0].path.as_ref().unwrap()).ends_with("Harbour at dawn 1 (2).mp4"));
    assert_eq!(
        env.stub.lines("POST /fal/queue/"),
        3,
        "nothing was sent again"
    );
    assert!((env.spent() - 4.70).abs() < 1e-9, "{}", env.spent());

    // After a roll-over the next session can still see and stop it; another chat cannot.
    assert!(paid.run_view("other", &run).is_err());
    env.db
        .write(|tx| {
            tx.execute(
                "UPDATE chats SET next_session_id = 'other' WHERE id = 'chat'",
                [],
            )
        })
        .unwrap();
    assert_eq!(paid.run_view("other", &run).unwrap().run_id, run);

    // Stopped while it is being made: counted, and said so.
    env.stub.finish.store(false, Ordering::SeqCst);
    chat.decide(&waiting, Decision::Allow);
    until("under way", || {
        chat.run(&waiting).items[0].state == S::Making
    });
    chat.call("9", json!({"action": "stop", "runId": waiting}))
        .unwrap();
    let done = chat.ended(&waiting);
    assert_eq!(
        (done.state, done.items[0].state),
        (PaidRunState::Stopped, S::Stopped)
    );
    assert_eq!(env.stub.lines("/fal/cancel/"), 1);
    assert!((env.spent() - 5.875).abs() < 1e-9, "{}", env.spent());

    // The chat is deleted while four of six are made: the other two are never sent.
    let run = chat.make("10", &["a", "b", "c", "d", "e", "f"]);
    chat.decide(&run, Decision::Allow);
    until("four are under way", || {
        chat.run(&run)
            .items
            .iter()
            .filter(|i| i.state == S::Making)
            .count()
            == 4
    });
    let sent = env.stub.lines("POST /fal/queue/");
    env.db
        .write(|tx| tx.execute("DELETE FROM chats WHERE id = 'chat'", []))
        .unwrap();
    env.stub.finish.store(true, Ordering::SeqCst);
    until("the work is over", || {
        paid.working.lock().unwrap().is_empty()
    });
    assert_eq!(env.stub.lines("POST /fal/queue/"), sent);
    assert!((env.spent() - 10.575).abs() < 1e-9, "{}", env.spent());
    assert_eq!(paid.budget.month().unwrap().held, 0.0);
}

/// A local service that gives every question an answer no default gives, and counts them.
#[derive(Default)]
struct Recorder(AtomicUsize);

impl Recorder {
    fn hit<T>(&self, v: T) -> T {
        self.0.fetch_add(1, Ordering::SeqCst);
        v
    }
}

fn row() -> LocalModelInfo {
    LocalModelInfo {
        id: "local/s/m".into(),
        name: "M".into(),
        model: "m".into(),
        server: "S".into(),
        kind: LocalServerKind::Strata,
        context_tokens: None,
        comfort_tokens: None,
        step_up: None,
        size_bytes: None,
        loaded: None,
        reachable: true,
        startable: false,
        hidden: false,
        best_for: String::new(),
    }
}

impl LocalModels for Recorder {
    fn label(&self, _: &str, _: &str) -> String {
        self.hit("L".into())
    }
    fn knows(&self, _: &str) -> bool {
        self.hit(true)
    }
    fn available(&self, _: &str) -> bool {
        self.hit(true)
    }
    fn server(&self, _: &str, _: &str, _: Option<&str>) -> Result<LocalServer, String> {
        self.hit(Err("local".into()))
    }
    fn prepare(&self, _: &LocalTurn, _: &dyn Fn(&str)) -> Result<String, String> {
        self.hit(Ok("p".into()))
    }
    fn finished(&self, _: &str, _: &str, _: &str) {
        self.hit(())
    }
    fn catalogue(&self, _: bool) -> Vec<LocalModelInfo> {
        self.hit(vec![row()])
    }
    fn checked_catalogue(&self) -> Vec<LocalModelInfo> {
        self.hit(vec![row(), row()])
    }
    fn sees_pictures(&self, _: &str, _: &str) -> Option<bool> {
        self.hit(Some(false))
    }
    fn window(&self, _: &str, _: &str) -> Option<u64> {
        self.hit(Some(1))
    }
    fn ceiling(&self, _: &str, _: &str) -> Option<u64> {
        self.hit(Some(2))
    }
    fn refresh_server(&self, _: &str) {
        self.hit(())
    }
    fn off_servers(&self) -> Vec<OffServer> {
        self.hit(vec![OffServer {
            id: "o".into(),
            name: "O".into(),
        }])
    }
    fn queue(&self, _: &str) -> Option<QueueInfo> {
        self.hit(Some(QueueInfo {
            busy: true,
            queued: None,
        }))
    }
    fn answers(&self, _: &str) -> Option<bool> {
        self.hit(Some(true))
    }
    fn unloaded(&self) -> bool {
        self.hit(true)
    }
    fn gpu_hold(&self) -> Option<GpuHold> {
        self.hit(Some(GpuHold {
            reason: "r".into(),
            until: 1,
            owner: None,
        }))
    }
    fn source_pick(&self, _: ChatSource, _: Who) -> Option<(String, Option<String>)> {
        self.hit(Some(("m".into(), None)))
    }
    fn small_job_model(&self, _: bool) -> Option<(String, String)> {
        self.hit(Some(("s".into(), "m".into())))
    }
    fn can_run(&self, _: &str) -> bool {
        self.hit(true)
    }
    fn source_list(&self, _: ChatSource) -> Vec<String> {
        self.hit(vec!["a".into()])
    }
    fn automatic_source_models(&self) -> Vec<String> {
        self.hit(vec!["b".into()])
    }
    fn picture_in_progress(&self) -> bool {
        self.hit(true)
    }
    fn make_room_for_pictures(&self, _: &str, _: &str) -> Vec<String> {
        self.hit(vec!["u".into()])
    }
    fn card_for_pictures(
        &self,
        _: &str,
        _: u32,
        _: &AtomicBool,
        _: &dyn Fn(&str),
    ) -> Result<Option<CardHeld>, String> {
        self.hit(Ok(Some(Box::new(()))))
    }
    fn card_busy(&self, _: &str, _: &str) -> Option<CardBusy> {
        self.hit(Some(CardBusy {
            chat_id: "c".into(),
            title: "t".into(),
            model: "m".into(),
        }))
    }
    fn stand_in(&self, _: &str, _: &str, _: bool) -> Option<String> {
        self.hit(Some("x".into()))
    }
    fn missing(&self, _: &str, _: &str) -> bool {
        self.hit(true)
    }
}

#[test]
fn every_question_about_a_local_server_reaches_it_and_none_about_a_paid_model_does() {
    let env = Env::new();
    let paid = env.paid();
    let local = Arc::new(Recorder::default());
    let r = Router::new(local.clone(), paid.clone());
    let turn = |server: &str, model: &str| LocalTurn {
        chat_id: "chat".into(),
        server_id: server.into(),
        model: model.into(),
        launched: None,
        in_use: Vec::new(),
        lane: Lane::Typed,
    };
    let stop = AtomicBool::new(false);
    let reached = [
        r.label("s", "m") == "L",
        r.knows("s"),
        r.available("s"),
        r.server("s", "m", None).is_err_and(|e| e == "local"),
        r.prepare(&turn("s", "m"), &|_| {}) == Ok("p".into()),
        {
            r.finished("c", "s", "m");
            true
        },
        r.catalogue(false).len() == 1,
        r.checked_catalogue().len() == 2,
        r.sees_pictures("s", "m") == Some(false),
        r.window("s", "m") == Some(1),
        r.ceiling("s", "m") == Some(2),
        {
            r.refresh_server("s");
            true
        },
        r.off_servers().len() == 1,
        r.queue("s").is_some(),
        r.answers("s") == Some(true),
        r.unloaded(),
        r.gpu_hold().is_some(),
        r.source_pick(ChatSource::App, Who::Person).is_some(),
        r.small_job_model(true).is_some(),
        r.can_run("local/s/m"),
        r.source_list(ChatSource::App).len() == 1,
        r.automatic_source_models().len() == 1,
        r.picture_in_progress(),
        r.make_room_for_pictures("c", "i").len() == 1,
        r.card_for_pictures("c", 1, &stop, &|_| {})
            .is_ok_and(|c| c.is_some()),
        r.card_busy("c", "s").is_some(),
        r.stand_in("s", "m", true).is_some(),
        r.missing("s", "m"),
    ];
    assert_eq!(reached, [true; 28]);
    assert_eq!(local.0.load(Ordering::SeqCst), 28);

    // The paid service answers for itself, and holds no card, queue or stand-in.
    assert!(
        !r.knows("openrouter") && !r.can_run("openrouter/maker/good"),
        "no key"
    );
    keys::set(&paid.creds, Service::OpenRouter, TEXT_KEY).unwrap();
    assert!(
        !r.missing("openrouter", "maker/good"),
        "nobody knows before the list is read"
    );
    paid.catalogue.refresh(0).unwrap();
    assert!(
        r.knows("openrouter") && r.available("openrouter") && r.can_run("openrouter/maker/good")
    );
    assert_eq!(r.label("openrouter", "maker/good"), "Good");
    assert_eq!(
        r.prepare(&turn("openrouter", "maker/good"), &|_| {}),
        Ok("maker/good".into())
    );
    assert_eq!(
        (
            r.window("openrouter", "maker/good"),
            r.ceiling("openrouter", "maker/good")
        ),
        (Some(100_000), Some(100_000))
    );
    assert_eq!(r.sees_pictures("openrouter", "maker/good"), Some(true));
    assert!(
        r.missing("openrouter", "maker/gone")
            && r.queue("openrouter").is_none()
            && r.answers("openrouter").is_none()
    );
    assert!(
        r.card_busy("chat", "openrouter").is_none()
            && r.stand_in("openrouter", "maker/good", true).is_none()
    );
    r.finished("chat", "openrouter", "maker/good");
    r.refresh_server("openrouter");
    assert!(r
        .paid_catalogue()
        .iter()
        .all(|m| m.ready && m.id == "openrouter/maker/good"));
    assert!(!r.chats_may_pay());
    assert_eq!(
        local.0.load(Ordering::SeqCst),
        28,
        "none of it was asked of the local service"
    );
}
