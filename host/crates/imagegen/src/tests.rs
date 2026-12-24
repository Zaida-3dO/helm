//! Four broad tests: the workflow fill, the settings rules, reading ComfyUI's websocket messages,
//! and a picture chat's whole round (and the picker's status) against an in-process stand-in for
//! ComfyUI on an ephemeral loopback port. Nothing else is contacted and no graphics card is used;
//! the only processes started are a harmless system program standing in for a ComfyUI Helm
//! started, so Stop can be seen to end it.

use super::*;
use crate::picture::{CardState, SIDE};
use crate::settings::{apply_patch, check_folder, parse_strict, Settings};
use crate::workflow::{fill, Fill};
use helm_chats::pictures::{PictureAsk, PictureEvents, PicturePlan};
use helm_core::db::MigrationRegistry;
use helm_ipc::{OpCtx, RecordingSink};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

/// What a round told its chat, in order.
#[derive(Default)]
struct Heard {
    notes: Mutex<Vec<String>>,
    plans: Mutex<Vec<PicturePlan>>,
    landed: Mutex<Vec<(usize, PathBuf)>>,
    previews: Mutex<Vec<(usize, String, usize)>>,
}

impl PictureEvents for Heard {
    fn note(&self, line: &str) {
        self.notes.lock().unwrap().push(line.to_owned());
    }
    fn planned(&self, plan: &PicturePlan) {
        self.plans.lock().unwrap().push(plan.clone());
    }
    fn landed(&self, index: usize, path: &Path) {
        self.landed
            .lock()
            .unwrap()
            .push((index, path.to_path_buf()));
    }
    fn preview(&self, index: usize, mime: &str, bytes: &[u8]) {
        self.previews
            .lock()
            .unwrap()
            .push((index, mime.to_owned(), bytes.len()));
    }
}

/// A harmless program that runs for a while, standing in for a ComfyUI Helm started.
fn sleeper() -> (PathBuf, &'static str) {
    if cfg!(windows) {
        let root = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into());
        (
            Path::new(&root).join("System32").join("PING.EXE"),
            "-n 60 127.0.0.1",
        )
    } else {
        (PathBuf::from("/bin/sleep"), "60")
    }
}

/// Whether the process `rec` names is still the one recorded.
fn alive(rec: &helm_localmodels::launched::Launched) -> bool {
    helm_localmodels::launched::identify(rec.pid).is_some_and(|now| now.created == rec.created)
}

/// ComfyUI's websocket messages: which job runs, and the frames of both kinds, read by their
/// first bytes; anything else is not a frame.
#[test]
fn preview_messages() {
    use crate::preview::{frame, mime_of, running_job};
    for (text, want) in [
        (
            r#"{"type":"execution_start","data":{"prompt_id":"a"}}"#,
            Some(Some("a")),
        ),
        (
            r#"{"type":"executing","data":{"node":"3","prompt_id":"a"}}"#,
            Some(Some("a")),
        ),
        (
            r#"{"type":"progress","data":{"value":2,"max":9,"prompt_id":"b"}}"#,
            Some(Some("b")),
        ),
        (
            r#"{"type":"executing","data":{"node":null,"prompt_id":"a"}}"#,
            Some(None),
        ),
        (r#"{"type":"status","data":{"status":{}}}"#, None),
        ("not json", None),
    ] {
        assert_eq!(
            running_job(text),
            want.map(|w| w.map(str::to_owned)),
            "{text}"
        );
    }
    let word = |n: u32| n.to_be_bytes().to_vec();
    let meta = br#"{"prompt_id":"m","image_type":"image/png"}"#;
    let kind4 = [
        word(4),
        word(meta.len() as u32),
        meta.to_vec(),
        PNG.to_vec(),
    ]
    .concat();
    let short4 = [word(4), word(500), meta.to_vec()].concat();
    let kind1 = [word(1), word(2), PNG.to_vec()].concat();
    let rows: [(&[u8], Option<&str>, Option<&str>); 6] = [
        (&kind1, Some("r"), Some("r")),
        (&kind1, None, None),
        (&kind4, Some("r"), Some("m")),
        (&short4, Some("r"), None),
        (&[word(3), word(2), PNG.to_vec()].concat(), Some("r"), None),
        (&[word(1), word(2)].concat(), Some("r"), None),
    ];
    for (i, (bytes, running, want)) in rows.into_iter().enumerate() {
        let got = frame(bytes, running);
        assert_eq!(got.as_ref().map(|(j, _)| j.as_str()), want, "row {i}");
        if let Some((_, b)) = got {
            assert_eq!(b, PNG, "row {i}");
        }
    }
    assert_eq!(mime_of(PNG), Some("image/png"));
    assert_eq!(mime_of(&[0xFF, 0xD8, 0xFF, 0]), Some("image/jpeg"));
    assert_eq!(mime_of(b"GIF89a"), None);
}

fn fill_for<'a>(prompt: &'a str, negative: &'a str) -> Fill<'a> {
    Fill {
        prompt,
        negative,
        width: 768,
        height: 1344,
        seed: 7,
        steps: 9,
        prefix: "helm/fox",
        image: "helm/start.png",
        denoise: 0.6,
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
            "img": "{{image}}", "den": "{{denoise}}", "img_in": "x {{image}}",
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
        ("img", json!("helm/start.png")),
        ("den", json!(0.6)),
        ("img_in", json!("x {{image}}")),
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

    // The built-in edit graph: the same graph, but the latent is the loaded picture, scaled to
    // the picture size and encoded with Ming's VAE, and the scheduler redraws only part of it.
    let edit = workflow::builtin_edit();
    for name in ["prompt", "seed", "image", "denoise"] {
        assert!(workflow::mentions(&edit, name), "{name}");
    }
    let filled = fill(&edit, &fill_for("a fox", ""));
    assert_eq!(filled["15"]["class_type"], "LoadImage");
    assert_eq!(filled["15"]["inputs"]["image"], "helm/start.png");
    assert_eq!(
        (
            filled["16"]["inputs"]["image"].clone(),
            filled["16"]["inputs"]["width"].clone(),
            filled["16"]["inputs"]["height"].clone()
        ),
        (json!(["15", 0]), json!(768), json!(1344))
    );
    assert_eq!(
        (
            filled["11"]["class_type"].clone(),
            filled["11"]["inputs"].clone()
        ),
        (
            json!("VAEEncode"),
            json!({"pixels": ["16", 0], "vae": ["3", 0]})
        )
    );
    assert_eq!(filled["9"]["inputs"]["denoise"], 0.6);
    assert_eq!(filled["12"]["inputs"]["latent_image"], json!(["11", 0]));
    for node in ["1", "2", "3", "4", "6", "7", "8", "10", "13", "14"] {
        assert_eq!(
            filled[node],
            fill(&ming, &fill_for("a fox", ""))[node],
            "node {node}"
        );
    }
    assert!(!filled.to_string().contains("{{"), "no placeholder is left");
    // An edit workflow file needs somewhere for the picture to go.
    let plain = dir.path().join("plain.json");
    std::fs::write(
        &plain,
        r#"{"1":{"class_type":"A","inputs":{"t":"{{prompt}}"}}}"#,
    )
    .unwrap();
    let e = workflow::read_edit_file(&plain.to_string_lossy()).unwrap_err();
    assert!(
        e.contains("no {{image}} placeholder") && e.contains("plain.json"),
        "{e}"
    );
    let with_image = dir.path().join("edit.json");
    std::fs::write(
        &with_image,
        r#"{"1":{"class_type":"A","inputs":{"t":"{{prompt}}","i":"{{image}}"}}}"#,
    )
    .unwrap();
    assert!(workflow::read_edit_file(&with_image.to_string_lossy()).is_ok());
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
            json!({"models": [{"id": "ming", "name": "Ming", "bestFor": "Draws things"}, {"id": "flux-2", "name": "Flux", "bestFor": "Draws things", "workflow": flow, "steps": 30}], "defaultModel": "flux-2"}),
            ok(|s| s.default_model == "flux-2" && s.models[1].steps == Some(30)),
        ),
        (
            json!({"models": [{"id": "Flux", "name": "F", "bestFor": "Draws things", "workflow": flow}]}),
            Err("small letters"),
        ),
        (
            json!({"models": [{"id": "a", "name": "A", "bestFor": "Draws things", "workflow": flow}, {"id": "a", "name": "B", "bestFor": "Draws things", "workflow": flow}]}),
            Err("used twice"),
        ),
        (
            json!({"models": [{"id": "flux", "name": "Flux", "bestFor": "Draws things", "workflow": ""}]}),
            Err("Export (API)"),
        ),
        (
            json!({"models": [{"id": "flux", "name": "Flux", "bestFor": "Draws things", "workflow": txt}]}),
            Err(".json file"),
        ),
        (
            json!({"models": [{"id": "ming", "name": "M", "bestFor": "Draws things", "workflow": flow}]}),
            Err("takes no workflow file"),
        ),
        (
            json!({"models": [{"id": "ming", "name": "M\u{202e}", "bestFor": "Draws things"}]}),
            Err("no hidden ones"),
        ),
        (
            json!({"models": [{"id": "ming", "name": "M", "bestFor": "Draws things"}, {"id": "flux", "name": "Flux", "bestFor": "Draws things", "workflow": flow, "editWorkflow": flow}]}),
            ok(|s| {
                s.models[1].edit_workflow.ends_with("flow.json")
                    && s.models[0].edit_workflow.is_empty()
            }),
        ),
        (
            json!({"models": [{"id": "ming", "name": "M", "bestFor": "Draws things", "editWorkflow": flow}]}),
            Err("has its own edit workflow"),
        ),
        (
            json!({"models": [{"id": "flux", "name": "Flux", "bestFor": "Draws things", "workflow": flow, "editWorkflow": txt}]}),
            Err("editWorkflow: workflow must be a .json file"),
        ),
        (
            json!({"models": [{"id": "ming", "name": "M", "bestFor": "Draws things", "steps": 61}]}),
            Err("1 to 60"),
        ),
        (json!({"models": []}), Err("1 to 8")),
        (
            json!({"models": [{"id": "ming", "name": "Ming"}]}),
            Err("bestFor is one line"),
        ),
        (
            json!({"models": [{"id": "ming", "name": "Ming", "bestFor": "   "}]}),
            Err("bestFor is one line"),
        ),
        (
            json!({"models": [{"id": "ming", "name": "Ming", "bestFor": "x".repeat(81)}]}),
            Err("bestFor is one line"),
        ),
        (
            json!({"models": [{"id": "ming", "name": "Ming", "bestFor": " Paints "}]}),
            ok(|s| s.models[0].best_for == "Paints"),
        ),
        (json!({"defaultModel": "flux"}), Err("listed model")),
        // The program Helm may start: the llama.cpp server's rule.
        (json!({"program": ""}), ok(|s| s.program.is_empty())),
        (
            json!({"program": if cfg!(windows) { " C:/ComfyUI/python_embeded/python.exe " } else { "/opt/comfy/python" }, "args": " -s C:/ComfyUI/main.py --port 8188 "}),
            ok(|s| s.program.ends_with("python.exe") || s.program.ends_with("python")),
        ),
        (
            json!({"program": "C:/ComfyUI/run_nvidia_gpu.bat"}),
            Err("program must be a full path"),
        ),
        (
            json!({"program": "python.exe"}),
            Err("program must be a full path"),
        ),
        (json!({"program": 3}), Err("program is text")),
        (json!({"args": "--listen \"127.0.0.1"}), Err("double quote")),
        (json!({"args": "a\nb"}), Err("one line")),
        (
            json!({"args": " --port 8188 "}),
            ok(|s| s.args == "--port 8188"),
        ),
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
    assert_eq!(
        load().models[0].best_for,
        settings::BUILTIN_BEST_FOR,
        "the built-in model says what it is best for"
    );
    // A stored model with no line of its own still loads, with a plain one.
    put_raw(r#"{"models": [{"id": "old", "name": "Old", "workflow": ""}]}"#);
    assert_eq!(
        load().models,
        [settings::builtin_model()],
        "a bad record is the default"
    );
    put_raw(&json!({"models": [{"id": "old", "name": "Old", "workflow": flow}]}).to_string());
    assert_eq!(load().models[0].best_for, settings::FALLBACK_BEST_FOR);
    // The built-in model saved before the line existed keeps its own line.
    put_raw(r#"{"models": [{"id": "ming", "name": "Ming-Image 0.2", "workflow": ""}]}"#);
    assert_eq!(load().models[0].best_for, settings::BUILTIN_BEST_FOR);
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
        (json!(settings::DEFAULT_NEED_GB), json!(8))
    );
    assert_eq!(settings::DEFAULT_NEED_GB, 28, "the measured default");
    db.write(|tx| Ok::<_, rusqlite::Error>(ext.restore(tx, SETTING_KEY, &before)))
        .unwrap()
        .unwrap();
    assert_eq!(load().to_json(), before);
    assert_eq!(
        parse_strict(&before, &private).unwrap().models,
        vec![settings::builtin_model()]
    );
    let about = ext.describe(SETTING_KEY).unwrap()["about"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(
        about.contains("picture chats") && about.contains("program"),
        "{about}"
    );
    // Helm starts the program with its words, so a chat's change to either is staged for the
    // user, while the output folder and the rest a chat applies itself.
    let touched = |patch: Value| {
        db.write(|tx| {
            Ok::<_, rusqlite::Error>(helm_hosttools::settings::touched_part(
                tx,
                ext.as_ref(),
                SETTING_KEY,
                &patch,
            ))
        })
        .unwrap()
        .unwrap()
        .map(|p| p.path)
    };
    assert_eq!(touched(json!({"args": "--listen 0.0.0.0"})), Some("args"));
    assert_eq!(touched(json!({"needGb": 12})), None);
    let route = |part: Option<&'static str>| {
        let p = part.and_then(|p| ext.staged_parts(SETTING_KEY).iter().find(|s| s.path == p));
        helm_hosttools::settings_allow::route(helm_hosttools::settings_allow::Access::Direct, p)
    };
    assert!(matches!(
        route(Some("program")),
        helm_hosttools::settings_allow::Route::Stage {
            part: Some("program"),
            ..
        }
    ));
    assert_eq!(route(None), helm_hosttools::settings_allow::Route::Apply);
    // A stored program that breaks the rule reads as none; the rest stays.
    put_raw(r#"{"enabled": true, "program": "C:/x/start.cmd", "args": "--port 1"}"#);
    let s = load();
    assert_eq!(
        (s.enabled, s.program.as_str(), s.args.as_str()),
        (true, "", "--port 1")
    );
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
    /// Never finishes, ignores an interrupt and keeps the job running (a model still loading).
    Stuck,
}

/// What the stand-in answers with, and what it saw.
struct StubState {
    free_gb: u64,
    mode: Mode,
    posts: Vec<Value>,
    frees: usize,
    requests: usize,
    polls: HashMap<String, u32>,
    /// How many looks at a job's history answer "not yet" before it is done.
    empty_polls: u32,
    interrupts: usize,
    /// The client ids websockets were opened for.
    sockets: Vec<String>,
    /// Pictures put in the input folder: the file name, and whether the body held the picture
    /// and the input folder's fields.
    uploads: Vec<(String, bool)>,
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
        free_gb: 30,
        mode: Mode::Works,
        posts: Vec::new(),
        frees: 0,
        requests: 0,
        polls: HashMap::new(),
        empty_polls: 2,
        interrupts: 0,
        sockets: Vec::new(),
        uploads: Vec::new(),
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
            let mut raw = vec![0u8; len];
            let _ = s.read_exact(&mut raw);
            let body: Value = serde_json::from_slice(&raw).unwrap_or(Value::Null);
            let path = target.split('?').next().unwrap_or("").to_owned();
            if path == "/ws" {
                // The websocket: once the round's first job is in, say it runs and send one frame
                // of it, then hold the line until the client closes it.
                let key = head
                    .lines()
                    .find_map(|l| {
                        let (n, v) = l.split_once(':')?;
                        n.eq_ignore_ascii_case("sec-websocket-key")
                            .then(|| v.trim().to_owned())
                    })
                    .unwrap_or_default();
                let client = target.split("clientId=").nth(1).unwrap_or("").to_owned();
                st.lock().unwrap().sockets.push(client.clone());
                let _ = write!(
                    s,
                    "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {}\r\n\r\n",
                    tungstenite::handshake::derive_accept_key(key.as_bytes())
                );
                let st = st.clone();
                std::thread::spawn(move || {
                    let mut ws = tungstenite::WebSocket::from_raw_socket(
                        s,
                        tungstenite::protocol::Role::Server,
                        None,
                    );
                    // The round's first job (a round that posts none gets no frame).
                    let until = std::time::Instant::now() + Duration::from_secs(5);
                    let first = loop {
                        let found = st
                            .lock()
                            .unwrap()
                            .posts
                            .iter()
                            .find(|p| p["client_id"].as_str() == Some(client.as_str()))
                            .map(|p| p["prompt_id"].as_str().unwrap_or("").to_owned());
                        if let Some(id) = found {
                            break id;
                        }
                        if std::time::Instant::now() >= until {
                            return;
                        }
                        std::thread::sleep(Duration::from_millis(2));
                    };
                    let running =
                        json!({"type": "executing", "data": {"node": "9", "prompt_id": first}});
                    let _ = ws.send(tungstenite::Message::text(running.to_string()));
                    let frame = [
                        1u32.to_be_bytes().to_vec(),
                        2u32.to_be_bytes().to_vec(),
                        PNG.to_vec(),
                    ]
                    .concat();
                    let _ = ws.send(tungstenite::Message::binary(frame));
                    while ws.read().is_ok() {}
                });
                continue;
            }
            let mut g = st.lock().unwrap();
            g.requests += 1;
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
                        // A refused job never reaches the queue.
                        let id = body["prompt_id"].as_str().unwrap_or_default().to_owned();
                        g.polls.insert(id, u32::MAX);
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
                    let answer = if *n <= g.empty_polls || g.mode == Mode::Stuck {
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
                ("POST", "/upload/image") => {
                    let text = String::from_utf8_lossy(&raw).into_owned();
                    let name = text
                        .split("filename=\"")
                        .nth(1)
                        .and_then(|r| r.split('"').next())
                        .unwrap_or("")
                        .to_owned();
                    let whole = raw.windows(PNG.len()).any(|w| w == PNG)
                        && text.contains("name=\"type\"\r\n\r\ninput\r\n")
                        && text.contains("name=\"subfolder\"\r\n\r\nhelm\r\n");
                    g.uploads.push((name.clone(), whole));
                    json(
                        &mut s,
                        200,
                        json!({"name": name, "subfolder": "helm", "type": "input"}),
                    )
                }
                ("GET", "/queue") => {
                    // A posted job stays listed until its history says it is done, as in a real
                    // ComfyUI (a stuck one never leaves).
                    let running: Vec<Value> = g
                        .posts
                        .iter()
                        .filter(|p| {
                            let id = p["prompt_id"].as_str().unwrap_or_default();
                            g.mode == Mode::Stuck
                                || g.polls.get(id).copied().unwrap_or(0) <= g.empty_polls
                        })
                        .map(|p| json!([1, p["prompt_id"]]))
                        .collect();
                    json(
                        &mut s,
                        200,
                        json!({"queue_running": running, "queue_pending": []}),
                    )
                }
                ("POST", "/interrupt") => {
                    g.interrupts += 1;
                    json(&mut s, 200, json!({}))
                }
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

#[test]
fn a_picture_against_a_stub_comfyui() {
    let (url, stub) = stub();
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("out");
    let mut reg = MigrationRegistry::new();
    register_migrations(&mut reg);
    // The record of a ComfyUI Helm started lives in the local model servers' table.
    helm_localmodels::register_migrations(&mut reg);
    let db = Arc::new(Database::open(&dir.path().join("t.db"), &reg).unwrap());
    let limits = Limits {
        reach: Duration::from_secs(2),
        poll: Duration::from_millis(5),
        deadline: Duration::from_secs(20),
        stop_grace: Duration::from_millis(100),
    };
    let card = Arc::new(Mutex::new(CardState {
        any_local: true,
        ..CardState::default()
    }));
    let probe = card.clone();
    let svc = Arc::new(
        ImageGen::for_test(db.clone(), dir.path().join("profile"), limits)
            .with_card(Arc::new(move || *probe.lock().unwrap())),
    );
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
    let stop = AtomicBool::new(false);
    let heard = Heard::default();
    let make_n = |model: &str, prompt: &str, count: u32| {
        svc.make_picture(
            PictureAsk {
                model,
                prompt,
                count,
                start: None,
            },
            &stop,
            &heard,
        )
    };
    let make = |model: &str, prompt: &str| make_n(model, prompt, 1);
    let status = || svc.catalogue().iter().map(|m| m.status).collect::<Vec<_>>();

    // Off: the picker lists the model as off, a chat cannot pick it, and a message says so
    // without ComfyUI ever being contacted.
    set(json!({"baseUrl": url, "outputFolder": out.to_string_lossy()}));
    assert_eq!(status(), vec![helm_chats::types::ImageStatus::Off]);
    assert_eq!(svc.catalogue()[0].id, "image/ming");
    assert!(svc
        .check_model("ming")
        .unwrap_err()
        .contains("switched off"));
    let m = make("ming", "a red fox").unwrap_err();
    assert!(m.contains("switched off"), "{m}");
    assert_eq!(seen(), (0, 0, 0));

    // The message is checked before anything is contacted.
    set(json!({"enabled": true}));
    assert!(svc.check_model("ming").is_ok());
    assert!(svc
        .check_model("flux")
        .unwrap_err()
        .contains("no image model called flux"));
    for (model, prompt, part) in [
        ("flux", "x", "no image model called flux"),
        ("ming", "   ", "nothing to make a picture of"),
        ("ming", "x\u{200b}", "invisible"),
    ] {
        let m = make(model, prompt).unwrap_err();
        assert!(m.contains(part), "{prompt}: {m}");
    }
    let long = "x".repeat(picture::MAX_PROMPT + 1);
    assert!(make("ming", &long).unwrap_err().contains("longer than"));
    assert_eq!(seen(), (0, 0, 0));

    // Front matter is not the prompt: a message another chat or Helm sent carries its header in
    // front, and the picture is made of the words after it. Shapes the host never writes stay.
    for (msg, want) in [
        (
            "[Message from another chat: \"Fox ideas\" (kid-1)]\nThis message was sent by another Helm chat acting for the user; the user did not write it. Act within this chat's own permissions.\n\na red fox in snow",
            "a red fox in snow",
        ),
        (
            "[Wait finished] Wait w1 on chat kid-1: chat idle.\nThis message is from Helm's wait watcher, not typed by the user.\nDetail: done.\n\na blue fox",
            "a blue fox",
        ),
        (
            "[Attention] Fox ideas: a question waits.\n\nan orange fox",
            "an orange fox",
        ),
        ("[Message from another chat:", "[Message from another chat:"),
        ("a fox [not Helm's]", "a fox [not Helm's]"),
    ] {
        assert_eq!(picture::prompt_words(msg), want, "{msg}");
    }
    let before = seen();
    let made = make(
        "ming",
        "[Message from another chat: \"Fox ideas\" (kid-1)]\nHelm's fixed paragraph here.\n\na red kite over the moor",
    )
    .unwrap();
    {
        let g = stub.lock().unwrap();
        let p = &g.posts.last().unwrap()["prompt"];
        assert_eq!(p["6"]["inputs"]["text"], "a red kite over the moor");
    }
    assert_eq!(
        made.title, "Ming-Image 0.2: a red kite over the moor",
        "the title follows the words, not the header"
    );
    assert!(seen().1 > before.1, "the picture was posted");

    // ComfyUI answers: the picker says running.
    assert_eq!(status(), vec![helm_chats::types::ImageStatus::Running]);

    // The happy path: a round of three. The words go to the workflow as they are, the chat hears
    // the plan (three different seeds) before the jobs go in, each picture is saved and handed
    // over in order as it lands, a preview frame of the first comes over the websocket, and the
    // card is freed once.
    let before = seen();
    heard.plans.lock().unwrap().clear();
    heard.landed.lock().unwrap().clear();
    heard.previews.lock().unwrap().clear();
    stub.lock().unwrap().empty_polls = 40;
    let made = make_n("ming", "A red fox, in snow!", 3).unwrap();
    stub.lock().unwrap().empty_polls = 2;
    {
        let g = stub.lock().unwrap();
        assert_eq!(g.posts.len(), before.1 + 3);
        let seeds: Vec<Value> = g.posts[before.1..]
            .iter()
            .map(|p| p["prompt"]["10"]["inputs"]["noise_seed"].clone())
            .collect();
        let plans = heard.plans.lock().unwrap();
        assert_eq!(plans.len(), 1);
        assert_eq!(
            seeds,
            plans[0].seeds.iter().map(|s| json!(s)).collect::<Vec<_>>(),
            "each job has its own seed, as planned"
        );
        assert!(plans[0].seeds[0] != plans[0].seeds[1] && plans[0].seeds[1] != plans[0].seeds[2]);
        assert_eq!(
            (
                plans[0].prompt.as_str(),
                plans[0].title.as_str(),
                plans[0].width
            ),
            (
                "A red fox, in snow!",
                "Ming-Image 0.2: A red fox, in snow!",
                SIDE
            )
        );
        let client = g.posts.last().unwrap()["client_id"]
            .as_str()
            .unwrap()
            .to_owned();
        assert!(client.starts_with("helm-"));
        assert_eq!(
            g.sockets.last(),
            Some(&client),
            "the socket listens for this round"
        );
        let p = &g.posts.last().unwrap()["prompt"];
        for node in ["5", "11"] {
            assert_eq!(
                (
                    p[node]["inputs"]["width"].clone(),
                    p[node]["inputs"]["height"].clone()
                ),
                (json!(SIDE), json!(SIDE))
            );
        }
        assert_eq!(p["9"]["inputs"]["steps"], 12, "the model's own steps");
        assert_eq!(p["6"]["inputs"]["text"], "A red fox, in snow!");
        assert_eq!(
            p["14"]["inputs"]["filename_prefix"],
            "helm/a-red-fox-in-snow"
        );
        assert_eq!(g.frees, before.2 + 1);
    }
    assert_eq!(made.title, "Ming-Image 0.2: A red fox, in snow!");
    assert_eq!(
        made.pictures.len(),
        3,
        "one per job; the temporary preview is not saved"
    );
    assert_eq!(
        *heard.landed.lock().unwrap(),
        made.pictures
            .iter()
            .cloned()
            .enumerate()
            .collect::<Vec<_>>()
    );
    for path in &made.pictures {
        assert_eq!(path.parent().unwrap(), out.as_path());
        assert!(path
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("a-red-fox-in-snow-"));
        assert_eq!(std::fs::read(path).unwrap(), PNG);
    }
    assert_eq!(
        *heard.previews.lock().unwrap(),
        [(0, "image/png".to_owned(), PNG.len())]
    );
    assert_eq!(made.note, None);
    // The count stays within 1 to 6.
    let before = seen();
    make_n("ming", "a fox", 40).unwrap();
    assert_eq!(seen().1, before.1 + 6);

    // A round that starts from a picture: Ming's own edit workflow. The picture goes to
    // ComfyUI's input folder first, and every job loads it and redraws part of it, each with its
    // own new seed (a kept seed is only for a model that cannot start from a picture).
    let start_file = dir.path().join("start.png");
    std::fs::write(&start_file, PNG).unwrap();
    let start = |seed: Option<u64>, attached: bool| helm_chats::pictures::PictureStart {
        file: &start_file,
        denoise: 0.6,
        seed,
        attached,
    };
    let make_from = |model: &str, s: helm_chats::pictures::PictureStart<'_>| {
        svc.make_picture(
            PictureAsk {
                model,
                prompt: "a fox at night",
                count: 2,
                start: Some(s),
            },
            &stop,
            &heard,
        )
    };
    heard.plans.lock().unwrap().clear();
    let before = seen();
    let made = make_from("ming", start(Some(77), true)).unwrap();
    {
        let g = stub.lock().unwrap();
        assert_eq!(g.uploads.last(), Some(&("start.png".to_owned(), true)));
        assert_eq!(g.posts.len(), before.1 + 2);
        for p in &g.posts[before.1..] {
            let p = &p["prompt"];
            assert_eq!(p["15"]["inputs"]["image"], "helm/start.png");
            assert_eq!(p["9"]["inputs"]["denoise"], 0.6);
            assert_eq!(p["11"]["class_type"], "VAEEncode");
            assert_ne!(p["10"]["inputs"]["noise_seed"], 77);
        }
        assert!(heard.plans.lock().unwrap()[0].started);
    }
    assert_eq!((made.pictures.len(), made.note), (2, None));
    // A picture that is not one cannot be started from, and nothing is contacted.
    let not_png = dir.path().join("start.txt");
    std::fs::write(&not_png, "hello").unwrap();
    let before = seen();
    let m = svc
        .make_picture(
            PictureAsk {
                model: "ming",
                prompt: "a fox",
                count: 1,
                start: Some(helm_chats::pictures::PictureStart {
                    file: &not_png,
                    denoise: 0.6,
                    seed: None,
                    attached: true,
                }),
            },
            &stop,
            &heard,
        )
        .unwrap_err();
    assert!(m.contains("not a PNG, JPEG or WebP"), "{m}");
    assert_eq!(seen(), before);
    // A model with no edit workflow: the words alone, the picture's seed for the first picture,
    // and a line when the person had attached the picture. Nothing is uploaded.
    let flow = dir.path().join("flow.json");
    std::fs::write(&flow, workflow::builtin().to_string()).unwrap();
    set(json!({"models": [
        {"id": "ming", "name": "Ming-Image 0.2", "bestFor": "Makes pictures"},
        {"id": "flux", "name": "Flux", "bestFor": "Makes pictures", "workflow": flow.to_string_lossy()},
    ]}));
    heard.plans.lock().unwrap().clear();
    let (before, uploads) = (seen(), stub.lock().unwrap().uploads.len());
    let made = make_from("flux", start(Some(77), true)).unwrap();
    {
        let g = stub.lock().unwrap();
        assert_eq!(g.uploads.len(), uploads, "nothing uploaded");
        let seeds: Vec<Value> = g.posts[before.1..]
            .iter()
            .map(|p| p["prompt"]["10"]["inputs"]["noise_seed"].clone())
            .collect();
        assert_eq!(seeds[0], 77);
        assert_ne!(seeds[1], 77);
        assert!(g.posts[before.1]["prompt"].get("15").is_none());
        assert!(!heard.plans.lock().unwrap()[0].started);
    }
    assert!(
        made.note
            .as_deref()
            .is_some_and(|n| n.contains("Flux cannot start from a picture")),
        "{:?}",
        made.note
    );
    // A picture of an earlier round (not attached): no line, and with an edit workflow of its own
    // the model starts from it like Ming does.
    assert_eq!(
        make_from("flux", start(Some(77), false)).unwrap().note,
        None
    );
    let flow_edit = dir.path().join("flow-edit.json");
    std::fs::write(&flow_edit, workflow::builtin_edit().to_string()).unwrap();
    set(json!({"models": [
        {"id": "ming", "name": "Ming-Image 0.2", "bestFor": "Makes pictures"},
        {"id": "flux", "name": "Flux", "bestFor": "Makes pictures", "workflow": flow.to_string_lossy(),
         "editWorkflow": flow_edit.to_string_lossy()},
    ]}));
    let uploads = stub.lock().unwrap().uploads.len();
    make_from("flux", start(None, false)).unwrap();
    assert_eq!(stub.lock().unwrap().uploads.len(), uploads + 1);
    set(json!({"models": [{"id": "ming", "name": "Ming-Image 0.2", "bestFor": "Makes pictures"}]}));

    // Stop while ComfyUI keeps a job it was told to drop (still loading a model): it is told to
    // interrupt and drop the jobs, and when it still holds one after the grace time the ComfyUI
    // Helm started is closed. One Helm did not start is left running.
    stub.lock().unwrap().mode = Mode::Stuck;
    let stop_after_post = |posts: usize| {
        let stub = stub.clone();
        let stop = &stop;
        move || {
            while stub.lock().unwrap().posts.len() < posts {
                std::thread::sleep(Duration::from_millis(2));
            }
            stop.store(true, Ordering::SeqCst);
        }
    };
    let posts = seen().1;
    let m = std::thread::scope(|sc| {
        sc.spawn(stop_after_post(posts + 2));
        make_n("ming", "a fox", 2).unwrap_err()
    });
    assert_eq!(m, picture::STOPPED);
    assert!(stub.lock().unwrap().interrupts >= 2);
    assert!(!heard
        .notes
        .lock()
        .unwrap()
        .iter()
        .any(|n| n.contains("closing it")));
    stop.store(false, Ordering::SeqCst);
    let (program, words) = sleeper();
    let mut child = std::process::Command::new(&program)
        .args(words.split(' '))
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let rec = helm_localmodels::launched::identify(child.id()).unwrap();
    db.write(|tx| helm_localmodels::launched::record(tx, managed::LAUNCH_KEY, &rec))
        .unwrap();
    let posts = seen().1;
    let m = std::thread::scope(|sc| {
        sc.spawn(stop_after_post(posts + 1));
        make("ming", "a fox").unwrap_err()
    });
    assert_eq!(m, picture::STOPPED);
    assert!(heard
        .notes
        .lock()
        .unwrap()
        .iter()
        .any(|n| n.contains("closing it")));
    assert!(!alive(&rec), "the ComfyUI Helm started was closed");
    let _ = child.wait();
    assert!(db
        .snapshot(|tx| helm_localmodels::launched::get(tx, managed::LAUNCH_KEY))
        .unwrap()
        .is_none());
    stop.store(false, Ordering::SeqCst);
    stub.lock().unwrap().mode = Mode::Works;

    // A game holds the card: said before ComfyUI is contacted.
    card.lock().unwrap().game = true;
    let before = seen();
    let m = make("ming", "a fox").unwrap_err();
    assert!(m.contains("A game has the graphics card"), "{m}");
    assert_eq!(seen(), before);
    card.lock().unwrap().game = false;
    // A local model being made ready: the picture waits for it, and a Stop ends the wait.
    card.lock().unwrap().loading = true;
    stop.store(true, Ordering::SeqCst);
    let m = make("ming", "a fox").unwrap_err();
    assert_eq!(m, picture::STOPPED);
    assert_eq!(seen(), before);
    stop.store(false, Ordering::SeqCst);
    card.lock().unwrap().loading = false;

    // Too little memory free to ComfyUI (3 GB free plus the 1 GB it holds itself): said with the
    // figures; nothing is posted or freed.
    stub.lock().unwrap().free_gb = 3;
    let before = seen();
    let m = make("ming", "a fox").unwrap_err();
    for part in [
        "4.0 GB of 32.0 GB",
        "needs about 28 GB",
        "Settings > Image generation",
    ] {
        assert!(m.contains(part), "{part}: {m}");
    }
    let after = seen();
    assert_eq!((after.1, after.2), (before.1, before.2));
    // 0 skips the check.
    set(json!({"needGb": 0}));
    make("ming", "a fox").unwrap();
    set(json!({"needGb": 28}));
    stub.lock().unwrap().free_gb = 30;

    // ComfyUI refuses the graph: its node errors come back.
    stub.lock().unwrap().mode = Mode::RefusesGraph;
    let m = make("ming", "a fox").unwrap_err();
    assert!(
        m.contains("Prompt outputs failed validation")
            && m.contains("node 1 UNETLoader: Value not in list"),
        "{m}"
    );

    // The job fails while running: the exception comes back and the card is still freed.
    stub.lock().unwrap().mode = Mode::FailsToRun;
    let frees = seen().2;
    let m = make("ming", "a fox").unwrap_err();
    assert!(
        m.contains("SamplerCustomAdvanced: CUDA out of memory"),
        "{m}"
    );
    assert_eq!(seen().2, frees + 1);
    stub.lock().unwrap().mode = Mode::Works;

    // The Settings page's Test: version, card and memory, and every node of the default model.
    let services = {
        let mut s = Services::new();
        s.insert(db.clone());
        s.insert(svc.clone());
        Arc::new(s)
    };
    let sink = Arc::new(RecordingSink::default());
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
        (json!(31.0), json!(32.0))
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

    // Nothing answers at the address and no program is set: said in plain words, and the picker
    // says stopped. With a program set (one that is not there, so nothing starts) it says
    // startable, and the message says the program could not be started.
    let dead = {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        format!("http://{}", l.local_addr().unwrap())
    };
    set(json!({"baseUrl": dead}));
    let m = make("ming", "a fox").unwrap_err();
    assert!(
        m.contains("ComfyUI does not answer at http://127.0.0.1:")
            && m.contains("set its program in Settings > Image generation"),
        "{m}"
    );
    *svc.look.lock().unwrap() = None;
    assert_eq!(status(), vec![helm_chats::types::ImageStatus::Stopped]);
    let missing =
        dir.path()
            .join("nothing")
            .join(if cfg!(windows) { "comfy.exe" } else { "comfy" });
    set(json!({"program": missing.to_string_lossy()}));
    assert_eq!(status(), vec![helm_chats::types::ImageStatus::Startable]);
    let m = make("ming", "a fox").unwrap_err();
    assert!(
        m.contains("ComfyUI could not be started") && m.contains("is not there"),
        "{m}"
    );
    assert!(heard
        .notes
        .lock()
        .unwrap()
        .iter()
        .any(|n| n == "Starting ComfyUI…"));
    let t = ops::test(&opctx, json!({})).unwrap();
    assert_eq!(t["ok"], false);

    // A Stop while the ComfyUI it started is still starting cancels the start: the process ends
    // and its record goes.
    let (program, words) = sleeper();
    set(json!({"program": program.to_string_lossy(), "args": words}));
    let started = std::thread::scope(|sc| {
        let watcher = sc.spawn(|| {
            let rec = loop {
                let got = db
                    .snapshot(|tx| helm_localmodels::launched::get(tx, managed::LAUNCH_KEY))
                    .unwrap();
                if let Some(rec) = got {
                    break rec;
                }
                std::thread::sleep(Duration::from_millis(20));
            };
            stop.store(true, Ordering::SeqCst);
            rec
        });
        let m = make("ming", "a fox").unwrap_err();
        assert_eq!(m, picture::STOPPED);
        watcher.join().unwrap()
    });
    stop.store(false, Ordering::SeqCst);
    assert!(!alive(&started), "the start was cancelled");
    assert!(db
        .snapshot(|tx| helm_localmodels::launched::get(tx, managed::LAUNCH_KEY))
        .unwrap()
        .is_none());
}
