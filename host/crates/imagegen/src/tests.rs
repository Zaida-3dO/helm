//! Three broad tests: the workflow fill, the settings rules, and the whole `app_make_image` call
//! against an in-process stand-in for ComfyUI on an ephemeral loopback port (nothing else is
//! contacted, and no graphics card is used).

use super::*;
use crate::settings::{apply_patch, check_folder, parse_strict, Settings};
use crate::workflow::{fill, Fill};
use helm_core::db::MigrationRegistry;
use helm_hosttools::{CallOrigin, HostToolRegistry, OpInvoker, ToolCtx, ToolHandler, ToolResult};
use helm_ipc::{ApiError, OpCtx, RecordingSink};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::future::Future;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::pin::Pin;
use std::sync::Mutex;

fn fill_for<'a>(prompt: &'a str, negative: &'a str) -> Fill<'a> {
    Fill {
        prompt,
        negative,
        width: 768,
        height: 1344,
        seed: 7,
        steps: 9,
        prefix: "helm/fox",
    }
}

#[test]
fn workflow_fill() {
    // Exact placeholders become typed values; embedded text placeholders become text; unknown
    // ones stay; text that came in is never read as a placeholder.
    let graph = json!({
        "1": {"class_type": "A", "inputs": {
            "w": "{{width}}", "h": "{{height}}", "seed": "{{seed}}", "steps": "{{steps}}",
            "prefix": "{{prefix}}", "text": "{{prompt}}", "neg": "{{negative}}",
            "mixed": "style: {{prompt}}, not {{negative}}", "wide": "w={{width}}",
            "other": "{{lora}}", "num": 3, "link": ["2", 0]}}
    });
    let got = fill(&graph, &fill_for("a \"red\"\nfox {{negative}}", "blur"));
    let i = &got["1"]["inputs"];
    for (k, want) in [
        ("w", json!(768)),
        ("h", json!(1344)),
        ("seed", json!(7)),
        ("steps", json!(9)),
        ("prefix", json!("helm/fox")),
        ("text", json!("a \"red\"\nfox {{negative}}")),
        ("neg", json!("blur")),
        (
            "mixed",
            json!("style: a \"red\"\nfox {{negative}}, not blur"),
        ),
        ("wide", json!("w={{width}}")),
        ("other", json!("{{lora}}")),
        ("num", json!(3)),
        ("link", json!(["2", 0])),
    ] {
        assert_eq!(i[k], want, "{k}");
    }

    // The shape checks, each with the reason it gives.
    let big = format!(
        "{{\"1\":{{\"class_type\":\"A\",\"inputs\":{{\"t\":\"{{{{prompt}}}}\",\"pad\":\"{}\"}}}}}}",
        "x".repeat(workflow::MAX_WORKFLOW_BYTES as usize)
    );
    let dir = tempfile::tempdir().unwrap();
    for (text, want) in [
        (
            r#"{"1":{"class_type":"A","inputs":{"t":"{{prompt}}"}}}"#,
            Ok(()),
        ),
        (
            r#"{"1":{"class_type":"A","inputs":{"t":"x"}}}"#,
            Err("no {{prompt}}"),
        ),
        (r#"[1, 2]"#, Err("not a ComfyUI API workflow")),
        (r#"{}"#, Err("no nodes")),
        (
            r#"{"1":{"inputs":{"t":"{{prompt}}"}}}"#,
            Err("node 1 has no class_type"),
        ),
        ("not json", Err("not valid JSON")),
        (big.as_str(), Err("larger than 512 KB")),
    ] {
        let p = dir.path().join("w.json");
        std::fs::write(&p, text).unwrap();
        let got = workflow::read_file(&p.to_string_lossy());
        match want {
            Ok(()) => assert!(got.is_ok(), "{got:?}"),
            Err(part) => {
                let e = got.unwrap_err();
                assert!(e.contains(part) && e.contains("w.json"), "{e}");
            }
        }
    }

    // The built-in Ming graph: both size pairs, the seed, the steps and the prefix are set, and
    // every other node is as it was.
    let ming = workflow::builtin();
    assert!(workflow::mentions(&ming, "prompt") && workflow::mentions(&ming, "seed"));
    let filled = fill(&ming, &fill_for("a fox", ""));
    let changed: Vec<(&str, &str, Value)> = vec![
        ("5", "width", json!(768)),
        ("5", "height", json!(1344)),
        ("11", "width", json!(768)),
        ("11", "height", json!(1344)),
        ("10", "noise_seed", json!(7)),
        ("9", "steps", json!(9)),
        ("14", "filename_prefix", json!("helm/fox")),
        ("6", "text", json!("a fox")),
    ];
    let mut expect = ming.clone();
    for (node, input, v) in &changed {
        assert_eq!(filled[node]["inputs"][input], *v, "{node}.{input}");
        expect[node]["inputs"][input] = v.clone();
    }
    assert_eq!(filled, expect, "nothing else changed");
    assert!(!filled.to_string().contains("{{"), "no placeholder is left");
}

#[test]
fn settings_rules() {
    let dir = tempfile::tempdir().unwrap();
    let profile = dir.path().join("profile");
    std::fs::create_dir_all(&profile).unwrap();
    let private = vec![profile.clone()];
    let pics = dir.path().join("pics").to_string_lossy().into_owned();
    let flow = dir.path().join("flow.json").to_string_lossy().into_owned();
    let inside = profile.join("pics").to_string_lossy().into_owned();
    let d = Settings::default();

    // Patches over the defaults: Ok(check) or Err(part of the reason).
    type Check = fn(&Settings) -> bool;
    fn ok(c: Check) -> Result<Check, &'static str> {
        Ok(c)
    }
    let txt = dir.path().join("flow.txt").to_string_lossy().into_owned();
    let rows: Vec<(Value, Result<Check, &str>)> = vec![
        (
            json!({"enabled": true}),
            ok(|s| s.enabled && s.models.len() == 1),
        ),
        (
            json!({"baseUrl": " http://LOCALHOST:8190/ "}),
            ok(|s| s.base_url == "http://localhost:8190"),
        ),
        (
            json!({"baseUrl": "http://[::1]:8188"}),
            ok(|s| s.base_url == "http://[::1]:8188"),
        ),
        (
            json!({"baseUrl": "http://192.168.1.5:8188"}),
            Err("not on this machine"),
        ),
        (
            json!({"baseUrl": "https://127.0.0.1:8188"}),
            Err("does not start with http://"),
        ),
        (
            json!({"baseUrl": "http://127.0.0.1:8188/api"}),
            Err("has a path"),
        ),
        (
            json!({"baseUrl": "http://127.0.0.1@evil:80"}),
            Err("parts ComfyUI's does not"),
        ),
        (
            json!({"outputFolder": pics}),
            ok(|s| s.output_folder.ends_with("pics")),
        ),
        (
            json!({"outputFolder": "pictures"}),
            Err("not a complete file path"),
        ),
        (
            json!({"outputFolder": "\\\\server\\share\\pics"}),
            Err("Network shares"),
        ),
        (json!({"outputFolder": inside}), Err("Helm's own data")),
        (json!({"needGb": 0}), ok(|s| s.need_gb == 0)),
        (json!({"needGb": 48}), ok(|s| s.need_gb == 48)),
        (json!({"needGb": 49}), Err("0 to 48")),
        (json!({"needGb": -1}), Err("0 to 48")),
        (json!({"freeAfter": "no"}), Err("true or false")),
        (
            json!({"models": [{"id": "ming", "name": "Ming"}, {"id": "flux-2", "name": "Flux", "workflow": flow, "steps": 30}], "defaultModel": "flux-2"}),
            ok(|s| s.default_model == "flux-2" && s.models[1].steps == Some(30)),
        ),
        (
            json!({"models": [{"id": "Flux", "name": "F", "workflow": flow}]}),
            Err("small letters"),
        ),
        (
            json!({"models": [{"id": "a", "name": "A", "workflow": flow}, {"id": "a", "name": "B", "workflow": flow}]}),
            Err("used twice"),
        ),
        (
            json!({"models": [{"id": "flux", "name": "Flux", "workflow": ""}]}),
            Err("Export (API)"),
        ),
        (
            json!({"models": [{"id": "flux", "name": "Flux", "workflow": txt}]}),
            Err(".json file"),
        ),
        (
            json!({"models": [{"id": "ming", "name": "M", "workflow": flow}]}),
            Err("takes no workflow file"),
        ),
        (
            json!({"models": [{"id": "ming", "name": "M\u{202e}"}]}),
            Err("no hidden ones"),
        ),
        (
            json!({"models": [{"id": "ming", "name": "M", "steps": 61}]}),
            Err("1 to 60"),
        ),
        (json!({"models": []}), Err("1 to 8")),
        (json!({"defaultModel": "flux"}), Err("listed model")),
        (
            json!({"colour": "red"}),
            Err("no image generation setting called colour"),
        ),
        (json!("on"), Err("only the fields to change")),
        (Value::Null, ok(|s| *s == Settings::default())),
    ];
    let current = Settings {
        enabled: true,
        need_gb: 12,
        ..d.clone()
    };
    for (patch, want) in rows {
        let got = apply_patch(&current, &patch, &private);
        match want {
            Ok(check) => {
                let s = got.unwrap_or_else(|e| panic!("{patch}: {e}"));
                assert!(check(&s), "{patch}: {s:?}");
            }
            Err(part) => {
                let e = got.expect_err(&patch.to_string());
                assert!(e.contains(part), "{patch}: {e}");
            }
        }
    }
    // A patch keeps the other fields.
    let s = apply_patch(&current, &json!({"freeAfter": false}), &private).unwrap();
    assert_eq!((s.enabled, s.need_gb, s.free_after), (true, 12, false));
    assert_eq!(check_folder("  ", &private), Ok(String::new()));

    // Storage: garbage reads as the defaults, a damaged field reads as its default alone, and the
    // extension's change comes back with Undo.
    let mut reg = MigrationRegistry::new();
    register_migrations(&mut reg);
    let db = Database::open(&dir.path().join("t.db"), &reg).unwrap();
    let put_raw = |raw: &str| {
        db.write(|tx| {
            tx.execute(
                "INSERT INTO image_gen_settings (id, value) VALUES (1, ?1)
                 ON CONFLICT(id) DO UPDATE SET value = excluded.value",
                [raw],
            )
        })
        .unwrap();
    };
    let load = || {
        db.snapshot(|tx| Ok::<_, rusqlite::Error>(settings::load(tx)))
            .unwrap()
    };
    put_raw("{not json");
    assert_eq!(load(), Settings::default());
    put_raw(
        r#"{"enabled": true, "baseUrl": "http://example.com:1", "needGb": 500, "defaultModel": "gone"}"#,
    );
    let s = load();
    assert!(s.enabled);
    assert_eq!(
        (s.base_url.as_str(), s.need_gb, s.default_model.as_str()),
        (
            settings::DEFAULT_BASE_URL,
            settings::DEFAULT_NEED_GB,
            "ming"
        )
    );

    let ext = settings_extension_with(private.clone());
    let (before, after) = db
        .write(|tx| {
            Ok::<_, rusqlite::Error>(ext.apply(
                tx,
                SETTING_KEY,
                &json!({"needGb": 8, "enabled": false}),
            ))
        })
        .unwrap()
        .unwrap();
    assert_eq!(
        (before["needGb"].clone(), after["needGb"].clone()),
        (json!(20), json!(8))
    );
    db.write(|tx| Ok::<_, rusqlite::Error>(ext.restore(tx, SETTING_KEY, &before)))
        .unwrap()
        .unwrap();
    assert_eq!(load().to_json(), before);
    assert_eq!(
        parse_strict(&before, &private).unwrap().models,
        vec![settings::builtin_model()]
    );
    assert!(ext.describe(SETTING_KEY).unwrap()["about"]
        .as_str()
        .unwrap()
        .contains("app_make_image"));
}

// ---- the stand-in for ComfyUI -------------------------------------------------------------------

/// The smallest valid PNG: one transparent pixel.
const PNG: &[u8] = &[
    0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1F, 0x15, 0xC4,
    0x89, 0x00, 0x00, 0x00, 0x0A, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9C, 0x63, 0x00, 0x01, 0x00, 0x00,
    0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE,
    0x42, 0x60, 0x82,
];

const GIB: u64 = 1_073_741_824;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Works,
    RefusesGraph,
    FailsToRun,
}

/// What the stand-in answers with, and what it saw.
struct StubState {
    free_gb: u64,
    mode: Mode,
    posts: Vec<Value>,
    frees: usize,
    requests: usize,
    polls: HashMap<String, u32>,
}

fn respond(s: &mut std::net::TcpStream, status: u16, kind: &str, body: &[u8]) {
    let _ = write!(
        s,
        "HTTP/1.1 {status} X\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = s.write_all(body);
}

fn stub() -> (String, Arc<Mutex<StubState>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let state = Arc::new(Mutex::new(StubState {
        free_gb: 24,
        mode: Mode::Works,
        posts: Vec::new(),
        frees: 0,
        requests: 0,
        polls: HashMap::new(),
    }));
    let st = state.clone();
    std::thread::spawn(move || {
        for conn in listener.incoming() {
            let Ok(mut s) = conn else { continue };
            let (mut head, mut byte) = (Vec::new(), [0u8; 1]);
            while !head.ends_with(b"\r\n\r\n") && s.read(&mut byte).unwrap_or(0) == 1 {
                head.push(byte[0]);
            }
            let head = String::from_utf8_lossy(&head).into_owned();
            let mut first = head.lines().next().unwrap_or("").split(' ');
            let (method, target) = (
                first.next().unwrap_or("").to_owned(),
                first.next().unwrap_or("").to_owned(),
            );
            let len: usize = head
                .lines()
                .find_map(|l| {
                    let (n, v) = l.split_once(':')?;
                    n.eq_ignore_ascii_case("content-length")
                        .then(|| v.trim().parse().ok())?
                })
                .unwrap_or(0);
            let mut body = vec![0u8; len];
            let _ = s.read_exact(&mut body);
            let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
            let mut g = st.lock().unwrap();
            g.requests += 1;
            let path = target.split('?').next().unwrap_or("").to_owned();
            let json = |s: &mut std::net::TcpStream, status: u16, v: Value| {
                respond(s, status, "application/json", v.to_string().as_bytes())
            };
            match (method.as_str(), path.as_str()) {
                ("GET", "/system_stats") => json(
                    &mut s,
                    200,
                    json!({"system": {"comfyui_version": "0.9.1"}, "devices": [{
                        "name": "Test card", "type": "cuda", "vram_total": 32 * GIB,
                        "vram_free": g.free_gb * GIB, "torch_vram_total": 2 * GIB,
                        "torch_vram_free": GIB}]}),
                ),
                ("POST", "/prompt") => {
                    g.posts.push(body.clone());
                    if g.mode == Mode::RefusesGraph {
                        json(
                            &mut s,
                            400,
                            json!({"error": {"type": "prompt_outputs_failed_validation",
                                "message": "Prompt outputs failed validation", "details": ""},
                                "node_errors": {"1": {"class_type": "UNETLoader", "errors": [
                                    {"message": "Value not in list", "details": "unet_name: not found"}]}}}),
                        )
                    } else {
                        json(
                            &mut s,
                            200,
                            json!({"prompt_id": body["prompt_id"], "number": 1, "node_errors": {}}),
                        )
                    }
                }
                ("GET", p) if p.starts_with("/history/") => {
                    let id = p["/history/".len()..].to_owned();
                    let n = g.polls.entry(id.clone()).or_insert(0);
                    *n += 1;
                    let answer = if *n <= 2 {
                        json!({})
                    } else if g.mode == Mode::FailsToRun {
                        json!({id: {"outputs": {}, "status": {"status_str": "error", "completed": false,
                            "messages": [["execution_start", {}], ["execution_error",
                                {"node_type": "SamplerCustomAdvanced", "exception_message": "CUDA out of memory"}]]}}})
                    } else {
                        json!({id: {"outputs": {"14": {"images": [
                            {"filename": "helm_00001_.png", "subfolder": "helm", "type": "output"},
                            {"filename": "preview.png", "subfolder": "", "type": "temp"}]}},
                            "status": {"status_str": "success", "completed": true, "messages": []}}})
                    };
                    json(&mut s, 200, answer)
                }
                ("GET", "/view") => respond(&mut s, 200, "image/png", PNG),
                ("GET", "/queue") => json(
                    &mut s,
                    200,
                    json!({"queue_running": [], "queue_pending": []}),
                ),
                ("POST", "/free") => {
                    g.frees += 1;
                    json(&mut s, 200, json!({}))
                }
                ("GET", p) if p.starts_with("/object_info/") => {
                    let class = p["/object_info/".len()..].to_owned();
                    json(&mut s, 200, json!({class: {"input": {}}}))
                }
                _ => json(&mut s, 200, json!({})),
            }
        }
    });
    (url, state)
}

/// Answers the lock state it holds and records the galleries asked for.
struct FakeOps {
    lock: Mutex<Value>,
    shown: Mutex<Vec<Value>>,
}

impl OpInvoker for FakeOps {
    fn invoke<'a>(
        &'a self,
        op: &'a str,
        args: Value,
    ) -> Pin<Box<dyn Future<Output = Result<Value, ApiError>> + Send + 'a>> {
        Box::pin(async move {
            match op {
                "local_lock_state" => Ok(self.lock.lock().unwrap().clone()),
                "shown_images_add" => {
                    let n = args["images"].as_array().map_or(0, Vec::len);
                    self.shown.lock().unwrap().push(args);
                    Ok(json!({"galleryId": "g1", "count": n}))
                }
                _ => Err(ApiError::bad_args("no such op here")),
            }
        })
    }
}

#[tokio::test]
async fn make_image_against_a_stub_comfyui() {
    let (url, stub) = stub();
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("out");
    let mut reg = MigrationRegistry::new();
    register_migrations(&mut reg);
    let db = Arc::new(Database::open(&dir.path().join("t.db"), &reg).unwrap());
    let limits = Limits {
        reach: Duration::from_secs(2),
        poll: Duration::from_millis(5),
        deadline: Duration::from_secs(20),
    };
    let svc = Arc::new(ImageGen::for_test(
        db.clone(),
        dir.path().join("profile"),
        limits,
    ));
    let mut services = Services::new();
    services.insert(db.clone());
    services.insert(svc.clone());
    let services = Arc::new(services);
    let sink = Arc::new(RecordingSink::default());
    let fake = Arc::new(FakeOps {
        lock: Mutex::new(json!({"state": "on", "anyLocal": true})),
        shown: Mutex::new(Vec::new()),
    });
    let mut tools = HostToolRegistry::new();
    register_host_tools(&mut tools);
    let decl = &tools.get("app_make_image").unwrap().spec;
    assert!(decl.self_locking && decl.mutating && decl.group == "chats");
    let call = |args: Value| {
        let ctx = ToolCtx {
            caller_chat_id: "c1".into(),
            is_child: false,
            tool_call_id: None,
            origin: CallOrigin::Agent,
            services: services.clone(),
            events: sink.clone(),
            ops: Some(fake.clone()),
        };
        let handler = tools.get("app_make_image").unwrap().handler.clone();
        async move {
            match handler {
                ToolHandler::Async(f) => f(ctx, args).await,
                ToolHandler::Blocking(_) => unreachable!("the tool is async"),
            }
        }
    };
    let why = |r: ToolResult| r.expect_err("a refusal").text();
    let set = |patch: Value| {
        db.write(|tx| {
            let s = apply_patch(&settings::load(tx), &patch, svc.private_roots()).unwrap();
            settings::save(tx, &s)
        })
        .unwrap()
    };
    let seen = || {
        let g = stub.lock().unwrap();
        (g.requests, g.posts.len(), g.frees)
    };

    // Off: the answer names the call that switches it on, and ComfyUI is never contacted.
    set(json!({"baseUrl": url, "outputFolder": out.to_string_lossy()}));
    let m = why(call(json!({"prompt": "a red fox"})).await);
    assert!(
        m.contains("app_update_settings {imageGeneration: {enabled: true}}"),
        "{m}"
    );
    assert_eq!(seen(), (0, 0, 0));

    // The arguments are checked before anything is contacted.
    set(json!({"enabled": true}));
    for (bad, part) in [
        (json!({}), "prompt is required"),
        (
            json!({"prompt": "x", "count": 5}),
            "count is a whole number from 1 to 4",
        ),
        (json!({"prompt": "x", "width": 1000}), "multiple of 16"),
        (json!({"prompt": "x", "height": 4096}), "256 to 2048"),
        (
            json!({"prompt": "x", "model": "flux"}),
            "no image model called flux",
        ),
        (json!({"prompt": "x\u{200b}"}), "invisible"),
        (json!({"prompt": "x", "size": 3}), "size is not an argument"),
    ] {
        let m = why(call(bad.clone()).await);
        assert!(m.contains(part), "{bad}: {m}");
    }
    assert_eq!(seen(), (0, 0, 0));

    // The happy path: two pictures with seeds 41 and 42, saved, shown, and the card freed once.
    let r = call(json!({"prompt": "A red fox, in snow!", "count": 2, "seed": 41, "width": 768, "height": 1344}))
        .await
        .unwrap();
    {
        let g = stub.lock().unwrap();
        assert_eq!(g.posts.len(), 2);
        for (post, seed) in g.posts.iter().zip([41, 42]) {
            let p = &post["prompt"];
            assert_eq!(p["10"]["inputs"]["noise_seed"], seed);
            for node in ["5", "11"] {
                assert_eq!(
                    (
                        p[node]["inputs"]["width"].clone(),
                        p[node]["inputs"]["height"].clone()
                    ),
                    (json!(768), json!(1344))
                );
            }
            assert_eq!(p["9"]["inputs"]["steps"], 12, "the model's own steps");
            assert_eq!(p["6"]["inputs"]["text"], "A red fox, in snow!");
            assert_eq!(
                p["14"]["inputs"]["filename_prefix"],
                "helm/a-red-fox-in-snow"
            );
            assert!(post["prompt_id"].as_str().is_some_and(|id| id.len() == 36));
        }
        assert_eq!(g.frees, 1);
    }
    assert_eq!(r["galleryId"], "g1");
    assert_eq!(
        (r["count"].clone(), r["model"].clone()),
        (json!(2), json!("Ming-Image 0.2"))
    );
    let files = r["files"].as_array().unwrap();
    assert_eq!(files.len(), 2, "the temporary preview is not saved");
    for (f, seed) in files.iter().zip([41, 42]) {
        let path = std::path::Path::new(f["path"].as_str().unwrap());
        assert_eq!(path.parent().unwrap(), out.as_path());
        assert_eq!(
            path.file_name().unwrap().to_string_lossy(),
            format!("a-red-fox-in-snow-{seed}.png")
        );
        assert_eq!(std::fs::read(path).unwrap(), PNG);
        assert_eq!(
            (f["seed"].clone(), f["width"].clone()),
            (json!(seed), json!(768))
        );
    }
    assert!(r.get("note").is_none());
    {
        let shown = fake.shown.lock().unwrap();
        let g = &shown[0];
        assert_eq!(g["chatId"], "c1");
        assert_eq!(g["title"], "Ming-Image 0.2: A red fox, in snow!");
        assert_eq!(g["images"][0]["path"], files[0]["path"]);
        assert_eq!(g["images"][1]["caption"], "seed 42 \u{b7} 768\u{d7}1344");
    }
    // The same seed again never overwrites a picture.
    let r =
        call(json!({"prompt": "A red fox, in snow!", "seed": 41, "width": 768, "height": 1344}))
            .await
            .unwrap();
    assert!(r["files"][0]["path"]
        .as_str()
        .unwrap()
        .ends_with("a-red-fox-in-snow-41-2.png"));
    assert_eq!(seen().2, 2);

    // A game holds the card: refused before ComfyUI is contacted.
    *fake.lock.lock().unwrap() = json!({"state": "game", "anyLocal": true});
    let before = seen();
    let m = why(call(json!({"prompt": "a fox"})).await);
    assert!(m.contains("A game has the graphics card"), "{m}");
    assert_eq!(seen(), before);
    // A local model is starting or loading for a turn: its memory may not show as used yet, so
    // the picture waits rather than loading beside it.
    *fake.lock.lock().unwrap() = json!({"state": "on", "anyLocal": true, "loading": true});
    let m = why(call(json!({"prompt": "a fox"})).await);
    assert!(m.contains("A local model is loading"), "{m}");
    assert_eq!(seen(), before);
    *fake.lock.lock().unwrap() = json!({"state": "manual", "anyLocal": true});

    // Too little memory free to ComfyUI (3 GB free plus the 1 GB it holds itself): refused with
    // the figures and the route to free the card; nothing is posted or freed.
    stub.lock().unwrap().free_gb = 3;
    let before = seen();
    let m = why(call(json!({"prompt": "a fox"})).await);
    for part in [
        "4.0 GB of 32.0 GB",
        "needs about 20 GB",
        "local models are loaded",
        "app_gpu {action: unload, confirm: true}",
        "Nothing was unloaded",
    ] {
        assert!(m.contains(part), "{part}: {m}");
    }
    let after = seen();
    assert_eq!((after.1, after.2), (before.1, before.2));
    // 0 skips the check.
    set(json!({"needGb": 0}));
    call(json!({"prompt": "a fox"})).await.unwrap();
    set(json!({"needGb": 20}));
    stub.lock().unwrap().free_gb = 24;

    // ComfyUI refuses the graph: its node errors come back, and nothing more is sent.
    stub.lock().unwrap().mode = Mode::RefusesGraph;
    let before = seen();
    let m = why(call(json!({"prompt": "a fox", "count": 3})).await);
    assert!(
        m.contains("Prompt outputs failed validation")
            && m.contains("node 1 UNETLoader: Value not in list"),
        "{m}"
    );
    let after = seen();
    assert_eq!(after.1, before.1 + 1, "one post, then it stops");

    // The job fails while running: the exception comes back and the card is still freed.
    stub.lock().unwrap().mode = Mode::FailsToRun;
    let m = why(call(json!({"prompt": "a fox"})).await);
    assert!(
        m.contains("SamplerCustomAdvanced: CUDA out of memory"),
        "{m}"
    );
    assert_eq!(seen().2, after.2 + 1);
    stub.lock().unwrap().mode = Mode::Works;

    // The Settings page's Test: version, card and memory, and every node of the default model.
    let opctx = OpCtx {
        services: services.clone(),
        events: sink.clone(),
    };
    let t = ops::test(&opctx, json!({})).unwrap();
    assert_eq!(
        (t["ok"].clone(), t["version"].clone(), t["device"].clone()),
        (json!(true), json!("0.9.1"), json!("Test card"))
    );
    assert_eq!(
        (t["freeGb"].clone(), t["totalGb"].clone()),
        (json!(25.0), json!(32.0))
    );
    assert_eq!(t["missingNodes"], json!([]));
    let e = ops::save(
        &opctx,
        json!({"settings": {"baseUrl": "http://10.0.0.2:8188"}}),
    )
    .unwrap_err();
    assert!(e.message.contains("not on this machine"), "{}", e.message);
    let v = ops::save(&opctx, json!({"settings": {"freeAfter": false}})).unwrap();
    assert_eq!(v["settings"]["freeAfter"], false);
    assert!(v["defaultOutputFolder"].as_str().unwrap().ends_with("Helm"));
    assert!(sink.kinds().contains(&EVENT.to_owned()));

    // Nothing answers at the address: refused in plain words.
    let dead = {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        format!("http://{}", l.local_addr().unwrap())
    };
    set(json!({"baseUrl": dead}));
    let m = why(call(json!({"prompt": "a fox"})).await);
    assert!(
        m.contains("ComfyUI does not answer at http://127.0.0.1:")
            && m.contains("Helm does not start it"),
        "{m}"
    );
    let t = ops::test(&opctx, json!({})).unwrap();
    assert_eq!(t["ok"], false);
}
