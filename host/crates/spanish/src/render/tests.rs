//! The rendering part, as tables: each test is one table of cases or one flow.

use super::check::{adds_markup, choose, judge, Aim, Facts, Verdict};
use super::phone::PhoneOut;
use super::plan::{chunks, clip, own_text, plan, Kind};
use super::protect::{placeholders, protect, restore, RestoreError, Span, SpanKind};
use super::service::{Config, RenderOpts, Renderer};
use super::translator::{
    claude_route, is_claude, FixtureTranslator, Offline, Translator, NO_LOCAL_MODEL,
};
use super::types::{EsFix, EsMode, EsOffline, EsRenderState};
use crate::learner::types::{Band, EsChatMode, Lang, LongReplies};
use crate::learner::{load_cell, Learner};
use crate::settings::{self, FixedZone};
use helm_core::db::{Database, MigrationRegistry};
use helm_ipc::{EventSink, RecordingSink};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

// ---- Taking pieces out and putting them back ----

#[test]
fn pieces_that_must_stay_are_taken_out_and_put_back() {
    type Row = (&'static str, &'static str, &'static str, Vec<&'static str>);
    let rows: Vec<Row> = vec![
        (
            "a fenced block",
            "Run this:\n\n```rust\nfn main() {}\n```\n\nThen wait.",
            "Run this:\n\n⟦1⟧\n\nThen wait.",
            vec!["```rust\nfn main() {}\n```"],
        ),
        (
            "a tilde fence",
            "~~~\nx = 1\n~~~",
            "⟦1⟧",
            vec!["~~~\nx = 1\n~~~"],
        ),
        (
            "inline code",
            "Use `cargo test` now",
            "Use ⟦1⟧ now",
            vec!["`cargo test`"],
        ),
        (
            "a link keeps its text for the translator and its address for us",
            "See [the docs](https://example.com/a) here",
            "See [the docs](⟦1⟧) here",
            vec!["https://example.com/a"],
        ),
        (
            "a bare address, without the comma after it",
            "Open https://example.com/x?y=1, then go.",
            "Open ⟦1⟧, then go.",
            vec!["https://example.com/x?y=1"],
        ),
        (
            "an autolink",
            "Mail <https://example.com> now",
            "Mail ⟦1⟧ now",
            vec!["<https://example.com>"],
        ),
        (
            "a Windows path",
            "Edit C:\\Users\\me\\a.txt please",
            "Edit ⟦1⟧ please",
            vec!["C:\\Users\\me\\a.txt"],
        ),
        (
            "slash paths, two segments with an extension and three segments",
            "Look in src/main.rs and host/crates/spanish now.",
            "Look in ⟦1⟧ and ⟦2⟧ now.",
            vec!["src/main.rs", "host/crates/spanish"],
        ),
        (
            "a slash between plain words is not a path",
            "Use this and/or that.",
            "Use this and/or that.",
            vec![],
        ),
        (
            "a Windows path goes on through a folder name with a space",
            "Open C:\\Program Files\\Helm\\helm.exe or D:\\x\\y.txt now",
            "Open ⟦1⟧ or ⟦2⟧ now",
            vec!["C:\\Program Files\\Helm\\helm.exe", "D:\\x\\y.txt"],
        ),
        (
            "a relative backslash path, without the full stop after it",
            "Edit host\\crates\\spanish\\src\\lib.rs.",
            "Edit ⟦1⟧.",
            vec!["host\\crates\\spanish\\src\\lib.rs"],
        ),
        (
            "two plain names joined by a slash are a path",
            "See host/crates and src/tests first.",
            "See ⟦1⟧ and ⟦2⟧ first.",
            vec!["host/crates", "src/tests"],
        ),
        (
            "everyday words joined by a slash stay prose",
            "He/she said yes/no, and s/he agreed.",
            "He/she said yes/no, and s/he agreed.",
            vec![],
        ),
        (
            "file names with a known extension, not the full stop after",
            "Open Cargo.toml and README.md.",
            "Open ⟦1⟧ and ⟦2⟧.",
            vec!["Cargo.toml", "README.md"],
        ),
        (
            "a uuid",
            "id 123e4567-e89b-12d3-a456-426614174000 ok",
            "id ⟦1⟧ ok",
            vec!["123e4567-e89b-12d3-a456-426614174000"],
        ),
        (
            "a short hash",
            "commit a1b2c3d fixed it",
            "commit ⟦1⟧ fixed it",
            vec!["a1b2c3d"],
        ),
        (
            "an issue number",
            "Fixes #12 today",
            "Fixes ⟦1⟧ today",
            vec!["#12"],
        ),
        (
            "a mention",
            "Ask @sam about it",
            "Ask ⟦1⟧ about it",
            vec!["@sam"],
        ),
        (
            "a version",
            "Upgrade to v1.2.3 soon",
            "Upgrade to ⟦1⟧ soon",
            vec!["v1.2.3"],
        ),
        (
            "numbers with their unit or percent sign",
            "It took 30ms and 5 GB and 80%.",
            "It took ⟦1⟧ and ⟦2⟧ and ⟦3⟧.",
            vec!["30ms", "5 GB", "80%"],
        ),
        (
            "a list marker stays, a number in the sentence goes",
            "1. First step\n2. Second step with 3 retries",
            "1. First step\n2. Second step with ⟦1⟧ retries",
            vec!["3"],
        ),
        (
            "html tags",
            "Use <b>bold</b> text",
            "Use ⟦1⟧bold⟦2⟧ text",
            vec!["<b>", "</b>"],
        ),
        (
            "a table, whole",
            "Results:\n\n| a | b |\n|---|---|\n| 1 | 2 |\n\nDone",
            "Results:\n\n⟦1⟧\n\nDone",
            vec!["| a | b |\n|---|---|\n| 1 | 2 |"],
        ),
        (
            "the placeholder brackets in the original are themselves protected",
            "x ⟦1⟧ y",
            "x ⟦1⟧⟦2⟧⟦3⟧ y",
            vec!["⟦", "1", "⟧"],
        ),
        (
            "plain words are left alone",
            "No code here, just words.",
            "No code here, just words.",
            vec![],
        ),
    ];
    for (name, input, want_text, want_spans) in rows {
        let p = protect(input);
        assert_eq!(p.text, want_text, "{name}: the text sent");
        let spans: Vec<&str> = p.spans.iter().map(|s| s.text.as_str()).collect();
        assert_eq!(spans, want_spans, "{name}: what was taken out");
        assert_eq!(
            restore(&p.text, &p.spans, false).unwrap(),
            input,
            "{name}: put back as it was"
        );
    }
}

#[test]
fn a_rendering_that_loses_repeats_or_makes_up_a_placeholder_is_refused() {
    let spans = vec![
        Span {
            text: "a".into(),
            kind: SpanKind::Inline,
        },
        Span {
            text: "b".into(),
            kind: SpanKind::Inline,
        },
    ];
    let rows: Vec<(&str, &str, bool, Result<&str, RestoreError>)> = vec![
        ("in order", "⟦1⟧ ⟦2⟧", false, Ok("a b")),
        ("in another order", "⟦2⟧ y ⟦1⟧", false, Ok("b y a")),
        ("spaces inside the brackets", "⟦ 2 ⟧⟦1⟧", false, Ok("ba")),
        ("one lost", "⟦1⟧", false, Err(RestoreError::Lost(2))),
        ("one left out, allowed", "⟦1⟧", true, Ok("a")),
        (
            "one repeated",
            "⟦1⟧ ⟦1⟧ ⟦2⟧",
            false,
            Err(RestoreError::Duplicated(1)),
        ),
        (
            "one repeated, left out allowed",
            "⟦1⟧ ⟦1⟧",
            true,
            Err(RestoreError::Duplicated(1)),
        ),
        (
            "one made up",
            "⟦1⟧ ⟦2⟧ ⟦3⟧",
            false,
            Err(RestoreError::Invented(3)),
        ),
        (
            "number zero",
            "⟦0⟧ ⟦1⟧ ⟦2⟧",
            false,
            Err(RestoreError::Invented(0)),
        ),
        (
            "not a number",
            "⟦x⟧ ⟦1⟧ ⟦2⟧",
            false,
            Err(RestoreError::Mangled),
        ),
        ("never closed", "⟦1 ⟦2⟧", false, Err(RestoreError::Mangled)),
        (
            "a stray closing bracket",
            "1⟧ ⟦1⟧ ⟦2⟧",
            false,
            Err(RestoreError::Mangled),
        ),
    ];
    for (name, rendered, allow, want) in rows {
        let want: Result<String, RestoreError> = want.map(str::to_owned);
        assert_eq!(restore(rendered, &spans, allow), want, "{name}");
    }
    // A block goes on lines of its own, whatever the translator put around it.
    let block = vec![Span {
        text: "```\nx\n```".into(),
        kind: SpanKind::Fence,
    }];
    assert_eq!(
        restore("Código:⟦1⟧fin", &block, false).unwrap(),
        "Código:\n\n```\nx\n```\n\nfin"
    );
    assert_eq!(placeholders("a ⟦2⟧ b ⟦1⟧"), Some(vec![2, 1]));
    assert_eq!(placeholders("a ⟦x"), None);
}

// ---- Which messages, and in which mode ----

#[test]
fn only_his_plain_messages_and_finished_replies_are_shown_in_spanish() {
    let none = Value::Null;
    let kind_note = json!({"kind": "nudge"});
    let origin = |o: &str| json!({ "origin": o });
    type Row<'a> = (
        &'a str,
        &'a str,
        &'a str,
        &'a str,
        Value,
        Option<(Kind, &'a str)>,
    );
    let rows: Vec<Row> = vec![
        ("a finished reply", "assistant", "complete", "Done.", none.clone(), Some((Kind::Reply, "Done."))),
        ("a reply still streaming", "assistant", "streaming", "Do", none.clone(), None),
        ("an empty reply", "assistant", "complete", "  ", none.clone(), None),
        ("a quiet reply", "assistant", "complete", " [ quiet ] ", none.clone(), None),
        ("a tool result", "toolResult", "complete", "ok", none.clone(), None),
        ("a context row", "context", "complete", "ok", none.clone(), None),
        ("his message", "user", "complete", " Hello there ", none.clone(), Some((Kind::Own, "Hello there"))),
        ("typed", "user", "complete", "Hello", origin("typed"), Some((Kind::Own, "Hello"))),
        (
            "telegram, notes taken off",
            "user",
            "complete",
            "[Sent from Telegram: Ann, 10:00]\n[Sent to the user on Telegram by other chats: x]\nHi",
            origin("telegram"),
            Some((Kind::Own, "Hi")),
        ),
        (
            "voice, primer and notes taken off",
            "user",
            "complete",
            "[Voice chat: you are a helper. If not, answer exactly [quiet].]\n[Voice · phone]\n[Not heard by the user: a]\nHi there",
            origin("voice"),
            Some((Kind::Own, "Hi there")),
        ),
        (
            "speaker",
            "user",
            "complete",
            "[Speaker · kitchen]\nTurn on the light",
            origin("speaker"),
            Some((Kind::Own, "Turn on the light")),
        ),
        (
            "typed on another PC",
            "user",
            "complete",
            "[Typed on Laptop]\nHello",
            origin("remote"),
            Some((Kind::Own, "Hello")),
        ),
        ("another chat", "user", "complete", "Hello", origin("other_chat"), None),
        ("a page", "user", "complete", "Hello", origin("page"), None),
        ("the app itself", "user", "complete", "Hello", origin("app"), None),
        ("a schedule", "user", "complete", "Hello", origin("schedule"), None),
        ("a note with a kind", "user", "complete", "Hello", kind_note, None),
    ];
    for (name, role, status, text, details, want) in rows {
        let got = own_text(role, status, text, &details);
        let want = want.map(|(k, t)| (k, t.to_owned()));
        assert_eq!(got, want, "{name}");
    }
}

#[test]
fn the_mode_follows_the_length_the_code_and_who_wrote_it() {
    let long = "word ".repeat(300);
    let two_blocks = "Here:\n\n```\na\n```\n\nand\n\n```\nb\n```\n";
    let table = "See:\n\n| a | b |\n|---|---|\n| x | y |\n";
    let technical = "text `code` ".repeat(40);
    let huge = "word ".repeat(8000);
    let own_long = "word ".repeat(2500);
    use Kind::{Own, Reply};
    use Lang::{English, Mixed, Spanish};
    use LongReplies::{Full, Summary};
    type Row<'a> = (
        &'a str,
        Kind,
        &'a str,
        Lang,
        LongReplies,
        bool,
        Option<EsMode>,
    );
    let rows: Vec<Row> = vec![
        (
            "a short reply",
            Reply,
            "Done. I fixed the bug in the parser.",
            English,
            Summary,
            false,
            Some(EsMode::Full),
        ),
        (
            "a long reply",
            Reply,
            long.as_str(),
            English,
            Summary,
            false,
            Some(EsMode::Summary),
        ),
        (
            "a long reply, the reader wants it whole",
            Reply,
            long.as_str(),
            English,
            Full,
            false,
            Some(EsMode::Full),
        ),
        (
            "a long reply, translate all",
            Reply,
            long.as_str(),
            English,
            Summary,
            true,
            Some(EsMode::Full),
        ),
        (
            "two code blocks",
            Reply,
            two_blocks,
            English,
            Summary,
            false,
            Some(EsMode::Summary),
        ),
        (
            "a table",
            Reply,
            table,
            English,
            Summary,
            false,
            Some(EsMode::Summary),
        ),
        (
            "a short sentence with one command",
            Reply,
            "Run `cargo test` and tell me.",
            English,
            Summary,
            false,
            Some(EsMode::Full),
        ),
        (
            "mostly code",
            Reply,
            technical.as_str(),
            English,
            Summary,
            false,
            Some(EsMode::Summary),
        ),
        (
            "only code",
            Reply,
            "```\nx\n```",
            English,
            Summary,
            false,
            None,
        ),
        (
            "far too long to translate whole",
            Reply,
            huge.as_str(),
            English,
            Full,
            true,
            Some(EsMode::Summary),
        ),
        (
            "his English",
            Own,
            "Please fix the bug",
            English,
            Summary,
            false,
            Some(EsMode::Own),
        ),
        (
            "his Spanish",
            Own,
            "Quiero comer una manzana",
            Spanish,
            Summary,
            false,
            Some(EsMode::OwnSpanish),
        ),
        (
            "his mixed words",
            Own,
            "Quiero fix the bug",
            Mixed,
            Summary,
            false,
            Some(EsMode::Own),
        ),
        (
            "his message, too long",
            Own,
            own_long.as_str(),
            English,
            Summary,
            false,
            None,
        ),
    ];
    for (name, kind, text, lang, long_replies, all, want) in rows {
        let got = plan(kind, text, lang, long_replies, all).map(|p| p.mode);
        assert_eq!(got, want, "{name}");
    }
}

#[test]
fn long_texts_are_cut_at_paragraphs_and_a_huge_one_keeps_its_start_and_end() {
    let (a, b, c) = ("a".repeat(1000), "b".repeat(1000), "c".repeat(1000));
    let text = format!("{a}\n\n{b}\n\n{c}");
    assert_eq!(chunks(&text, 1800), vec![a.clone(), b.clone(), c.clone()]);
    assert_eq!(chunks("one\n\ntwo", 1800), vec!["one\n\ntwo".to_owned()]);
    let one_line = "w ".repeat(2000);
    let pieces = chunks(&one_line, 1800);
    assert!(pieces.len() >= 3);
    assert!(pieces
        .iter()
        .all(|p| !p.is_empty() && p.chars().count() <= 1800));
    let big = "line\n".repeat(5000);
    let cut = clip(&big, 12_000);
    assert!(cut.contains('…') && cut.starts_with("line") && cut.chars().count() <= 12_010);
    assert_eq!(clip("short", 12_000), "short");
}

// ---- The self-check ----

fn facts(known: f32, new: u32, ratio: Option<f32>, placeholders_ok: bool) -> Facts {
    Facts {
        placeholders_ok,
        known,
        new,
        length_ratio: ratio,
    }
}

#[test]
fn a_rendering_passes_when_it_is_known_enough_and_whole() {
    let aim = Aim {
        coverage: 0.95,
        max_new: 3,
    };
    let rows = vec![
        ("on target", facts(0.96, 2, Some(1.0), true), true),
        (
            "a little under, inside the margin",
            facts(0.93, 4, Some(1.0), true),
            true,
        ),
        ("too hard", facts(0.91, 1, Some(1.0), true), false),
        (
            "one new word too many",
            facts(0.97, 5, Some(1.0), true),
            false,
        ),
        (
            "far shorter than the English",
            facts(0.97, 1, Some(0.4), true),
            false,
        ),
        (
            "far longer than the English",
            facts(0.97, 1, Some(3.0), true),
            false,
        ),
        (
            "length does not matter for a summary",
            facts(0.97, 1, None, true),
            true,
        ),
        (
            "a placeholder lost",
            facts(0.99, 0, Some(1.0), false),
            false,
        ),
    ];
    for (name, f, want) in rows {
        assert_eq!(judge(f, aim).passed, want, "{name}");
    }
    // A rendering that adds live Markdown the English never had is broken, like a lost
    // placeholder; the original's own code and links travel inside the placeholders.
    for (text, adds) in [
        ("Ejecuta ⟦1⟧ en ⟦2⟧, por favor.", false),
        ("Si a es menor, sigue: 3 < 4 y ¡listo!", false),
        ("Haz [clic aquí](https://ejemplo.invalid) ahora.", true),
        ("Mira https://ejemplo.invalid ahora.", true),
        ("Mira www.ejemplo.invalid ahora.", true),
        ("Escribe a nadie@ejemplo.invalid hoy.", true),
        ("Hola <img src=x> amigo.", true),
        ("Hola </b> amigo.", true),
        ("Usa `rm` con cuidado.", true),
        ("~~~\ncódigo\n~~~", true),
    ] {
        assert_eq!(adds_markup(text, "Plain words."), adds, "{text}");
    }
    // What the original says too is not added by the rendering.
    for (original, text, adds) in [
        ("Open [the page](⟦1⟧).", "Abre [la página](⟦1⟧).", false),
        ("It speaks HTTP.", "Habla HTTP.", false),
        ("It speaks HTTP.", "Habla http://ejemplo.invalid.", true),
        ("Open [it](⟦1⟧).", "Abre [eso](ejemplo) ⟦1⟧.", true),
    ] {
        assert_eq!(adds_markup(text, original), adds, "{text}");
    }
}

#[test]
fn the_first_whole_attempt_is_kept_and_broken_ones_never() {
    let v = |known: f32, ok: bool| Verdict {
        placeholders_ok: ok,
        passed: false,
        known,
        new: 0,
    };
    let rows: Vec<(&str, Vec<Verdict>, Option<usize>)> = vec![
        ("hard, but whole", vec![v(0.4, true)], Some(0)),
        (
            "the first is broken, however easy",
            vec![v(0.99, false), v(0.4, true)],
            Some(1),
        ),
        ("both broken", vec![v(0.9, false), v(0.99, false)], None),
        ("nothing", vec![], None),
    ];
    for (name, verdicts, want) in rows {
        assert_eq!(choose(&verdicts), want, "{name}");
    }
}

// ---- The test translator ----

#[test]
fn the_test_translator_answers_from_its_rules_and_contacts_nothing() {
    let t = FixtureTranslator::from_json(
        r#"{"rules": [
            {"contains": "hello", "answer": {"spanish": "hola", "words": []}},
            {"contains": "x", "task": "check", "answer": {"fixed": "y"}}
        ]}"#,
    )
    .unwrap();
    assert_eq!(
        t.run(&json!({"task": "render", "text": "say hello"}))
            .unwrap(),
        json!({"spanish": "hola", "words": []})
    );
    assert!(t.run(&json!({"task": "render", "text": "x"})).is_err());
    assert_eq!(
        t.run(&json!({"task": "check", "text": "x"})).unwrap(),
        json!({"fixed": "y"})
    );
    assert!(FixtureTranslator::from_json("nope").is_err());
}

// ---- The whole service, with a scripted translator ----

const WAIT: Duration = Duration::from_secs(20);

/// A translator that answers from the text of the job and remembers what it was asked.
#[derive(Default)]
struct Script {
    calls: Mutex<Vec<Value>>,
    no_model: AtomicBool,
    /// The idle slots the server says it has; `None`, as here at first, when it does not say.
    free: Mutex<Option<usize>>,
    /// The model's server does not answer, or every job sent to it fails.
    gone: AtomicBool,
    fails: AtomicBool,
    /// Claude does not answer.
    claude_down: AtomicBool,
    /// There is an offline translator, and its files are here.
    offline: AtomicBool,
}

impl Offline for Script {
    fn ready(&self) -> bool {
        true
    }

    /// The text with a word in front of it; `SHEDS` loses its placeholders on the way.
    fn translate(&self, text: &str, _to: &str, mark: Option<&str>) -> Result<Value, String> {
        if text.contains("SHEDS") {
            return Ok(json!({ "text": "Rápido" }));
        }
        let text = format!("Rápido: {text}");
        Ok(match mark {
            Some(m) => json!({ "text": text, "meaning": format!("quick {m}"), "marked": text }),
            None => json!({ "text": text }),
        })
    }

    fn state(&self) -> EsOffline {
        EsOffline::default()
    }

    fn fetch(&self, _again: bool) {}

    fn on_change(&self, _told: Arc<dyn Fn() + Send + Sync>) {}
}

impl Script {
    fn calls(&self) -> Vec<Value> {
        self.calls.lock().unwrap().clone()
    }

    fn asked(&self, needle: &str) -> usize {
        self.calls()
            .iter()
            .filter(|j| j["text"].as_str().is_some_and(|t| t.contains(needle)))
            .count()
    }
}

impl Translator for Script {
    fn free_slots(&self, _route: &Value) -> Option<usize> {
        *self.free.lock().unwrap()
    }

    fn reachable(&self, _route: &Value) -> bool {
        !self.gone.load(Ordering::SeqCst)
    }

    fn offline(&self) -> Option<&dyn Offline> {
        let here = self.offline.load(Ordering::SeqCst);
        here.then_some(self as &dyn Offline)
    }

    fn route(&self, _preferred: Option<&str>) -> Result<Value, String> {
        if self.no_model.load(Ordering::SeqCst) {
            return Err(NO_LOCAL_MODEL.into());
        }
        Ok(json!({"model": "m", "localBaseUrl": "http://127.0.0.1:1"}))
    }

    fn route_chat(&self, provider: Option<&str>, model: Option<&str>) -> Result<Value, String> {
        match provider {
            Some(helm_chats::local::PAID_PROVIDER) => panic!("a paid model was asked"),
            Some(_) => self.route(None),
            None => Ok(claude_route(model)),
        }
    }

    fn run(&self, job: &Value) -> Result<Value, String> {
        self.calls.lock().unwrap().push(job.clone());
        if self.fails.load(Ordering::SeqCst)
            || (is_claude(job) && self.claude_down.load(Ordering::SeqCst))
        {
            return Err("timed out".into());
        }
        let text = job["text"].as_str().unwrap_or("");
        match job["task"].as_str().unwrap_or("") {
            "span" => Ok(json!({"text": "la casa"})),
            "english" => Ok(json!({ "text": match text {
                _ if text.contains("SLIPS") => "I lost it".to_owned(),
                _ if text.contains("emparejado") => text.to_owned(),
                _ => format!("In English {}", if text.contains('⟦') { "⟦1⟧" } else { "it is" }),
            }})),
            "check" => Ok(json!({
                "fixed": "¿Yo quiero café, por favor?",
                "words": [
                    {"written": "Yo", "lemma": "yo", "ok": true, "correct": "Yo"},
                    {"written": "quiro", "lemma": "querer", "ok": false, "correct": "quiero"},
                    {"written": "cafe", "lemma": "café", "ok": false, "correct": "café"},
                    {"written": "por", "lemma": "por", "ok": true, "correct": "por"},
                    {"written": "favor", "lemma": "favor", "ok": true, "correct": "favor"}
                ],
                "grammar": ["present"]
            })),
            // The job carries the protected text, so match on its prose, never on the code.
            _ if text.contains("tests passed") => Ok(json!({
                "spanish": "Hoy gracias ⟦1⟧ psicolingüística epistemológica ⟦2⟧.",
                "words": []
            })),
            // Loses the placeholder, until it is told so.
            _ if text.contains("SLIPS") => Ok(if job.get("feedback").is_some() {
                json!({"spanish": "Hola ⟦1⟧, gracias.", "words": []})
            } else {
                json!({"spanish": "Hola, gracias.", "words": []})
            }),
            _ if text.contains("BROKEN") => Ok(json!({"spanish": "Hola ⟦1⟧", "words": []})),
            // A Spanish with a word below the known line, for the prepared word-card answers.
            _ if text.contains("psychologist") => {
                Ok(json!({"spanish": "El psicólogo habló.", "words": []}))
            }
            // The word call: one entry per word asked about, the unit being the word itself.
            "word" => {
                let units: Vec<Value> = job["words"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default()
                    .iter()
                    .filter_map(Value::as_str)
                    .map(|w| {
                        json!({"key": w, "unit": w, "meaning": format!("meaning of {w}"), "other": [], "en": null})
                    })
                    .collect();
                Ok(json!({"words": units}))
            }
            // The lesson's parts: the selection split in two when it has enough words, and the
            // whole selection when it does not.
            "lesson_parts" => {
                if text.contains("NOPARTS") {
                    return Err("timed out".into());
                }
                let words: Vec<&str> = text.split_whitespace().collect();
                let parts: Vec<Value> = if words.len() >= 3 {
                    let half = words.len().div_ceil(2);
                    vec![
                        json!({"text": words[..half].join(" "), "kind": "unit"}),
                        json!({"text": words[half..].join(" "), "kind": "phrase"}),
                    ]
                } else {
                    vec![json!({"text": text, "kind": "word"})]
                };
                Ok(json!({"parts": parts}))
            }
            // The lesson's sections: a meaning, and examples that use the selection. A selection
            // naming a problem gets the answer with that problem, for the checks' tests.
            "lesson_section" => {
                let selection = job["selection"].as_str().unwrap_or("");
                let mut blocks = vec![
                    json!({"kind": "meaning", "text": "It means this here, in this sentence."}),
                ];
                if selection.contains("BADTABLE") {
                    blocks.push(json!({"kind": "table", "lemma": "zzqq", "forms": [
                        {"form": "zzqq", "marked": false},
                        {"form": "zzqqx", "marked": false}
                    ]}));
                }
                if selection.contains("NOEX") {
                    blocks.push(json!({"kind": "examples", "items": [
                        {"es": "La casa es grande hoy.", "en": "The house is big today."},
                        {"es": "El coche es rojo siempre.", "en": "The car is red always."}
                    ]}));
                }
                if !selection.contains("NOEX") {
                    blocks.push(json!({"kind": "examples", "items": [
                        {"es": format!("{selection} hoy."), "en": "It happens today."},
                        {"es": format!("{selection} siempre."), "en": "It happens always."}
                    ]}));
                }
                Ok(json!({"blocks": blocks}))
            }
            _ => Ok(json!({"spanish": "Hola, gracias.", "words": []})),
        }
    }
}

#[derive(Default)]
struct FakePhone {
    up: AtomicBool,
    frames: Mutex<Vec<(String, Value)>>,
    states: Mutex<Vec<(bool, Option<i64>)>>,
    spans: Mutex<Vec<(String, Value)>>,
}

impl PhoneOut for FakePhone {
    fn rendering(&self, _hub: Option<&str>, phone_id: &str, frame: &Value) -> bool {
        let up = self.up.load(Ordering::SeqCst);
        if up {
            self.frames
                .lock()
                .unwrap()
                .push((phone_id.to_owned(), frame.clone()));
        }
        up
    }

    fn state(&self, _hub: Option<&str>, active: bool, until: Option<i64>) -> bool {
        let up = self.up.load(Ordering::SeqCst);
        if up {
            self.states.lock().unwrap().push((active, until));
        }
        up
    }

    fn span(&self, _hub: Option<&str>, request: &str, answer: &Value) -> bool {
        self.spans
            .lock()
            .unwrap()
            .push((request.to_owned(), answer.clone()));
        true
    }
}

struct World {
    _dir: tempfile::TempDir,
    db: Arc<Database>,
    r: Arc<Renderer>,
    script: Arc<Script>,
    events: Arc<RecordingSink>,
    pid: String,
    /// The chat's five messages, oldest first: a reply with code, a reply that cannot be put
    /// into Spanish whole, a short reply, his English and his Spanish.
    ids: [i64; 5],
    /// The moment the person's record was first saved: the messages above arrive after it.
    t0: i64,
}

impl World {
    fn wait(&self) -> bool {
        self.r.wait_idle(WAIT)
    }

    fn render(&self, id: i64, opts: RenderOpts) -> super::types::EsRendering {
        self.r.render(&self.pid, "c1", &[id], opts).remove(0)
    }

    /// Ask for a message until its rendering is as wanted.
    fn until(
        &self,
        id: i64,
        opts: RenderOpts,
        what: &str,
        wanted: impl Fn(&super::types::EsRendering) -> bool,
    ) -> super::types::EsRendering {
        let start = std::time::Instant::now();
        loop {
            let got = self.render(id, opts);
            if wanted(&got) {
                return got;
            }
            assert!(start.elapsed() < WAIT, "{what}: still {got:?}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn events_of(&self, what: &str) -> Vec<Value> {
        self.events
            .events
            .lock()
            .unwrap()
            .iter()
            .map(|e| e.to_value())
            .filter(|e| e["kind"] == "spanish" && e["what"] == what)
            .collect()
    }

    fn set(&self, settings: Value) {
        let s = settings::parse_strict(&settings).unwrap();
        self.db
            .write(|tx| settings::save(tx, &self.pid, &s))
            .unwrap();
    }

    /// One more message of the chat, with its own arrival moment.
    fn msg(&self, role: &str, text: &str, at: i64) -> i64 {
        self.db
            .write(|tx| {
                let n: i64 = tx
                    .query_row(
                        "SELECT COUNT(*) FROM messages WHERE chat_id = 'c1'",
                        [],
                        |r| r.get(0),
                    )
                    .unwrap();
                tx.execute(
                    "INSERT INTO messages (chat_id, source_key, role, text, timestamp)
                     VALUES ('c1', ?1, ?2, ?3, ?4)",
                    rusqlite::params![format!("k-extra-{n}"), role, text, at],
                )
                .unwrap();
                Ok::<i64, rusqlite::Error>(tx.last_insert_rowid())
            })
            .unwrap()
    }

    fn count(&self, sql: &str) -> i64 {
        self.db
            .snapshot(|tx| tx.query_row(sql, [], |r| r.get::<_, i64>(0)))
            .unwrap()
    }

    /// What the chat holds: the number of rows and all their text.
    fn history(&self) -> (i64, String) {
        self.db
            .snapshot(|tx| {
                tx.query_row(
                    "SELECT COUNT(*), COALESCE(group_concat(text, '|'), '') FROM messages",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
            })
            .unwrap()
    }
}

fn world() -> World {
    world_with(false)
}

/// A world that prepares the marked words' in-sentence answers behind each finished translation.
fn world_with(prepare: bool) -> World {
    world_of(prepare, Duration::from_millis(60))
}

/// A world with an offline translator, where work behind waits long enough for the model to come
/// back in the middle of it.
fn offline_world() -> World {
    let w = world_of(false, WAIT);
    w.script.offline.store(true, Ordering::SeqCst);
    w
}

fn world_of(prepare: bool, busy_max: Duration) -> World {
    let dir = tempfile::tempdir().unwrap();
    let mut reg = MigrationRegistry::new();
    helm_chats::register_migrations(&mut reg);
    helm_profiles::register_migrations(&mut reg);
    reg.initializer("spanish", crate::learner::schema::init);
    reg.initializer("spanish-render", super::schema::init);
    let db = Arc::new(Database::open(&dir.path().join("t.sqlite3"), &reg).unwrap());
    let pid = db
        .write(|tx| helm_profiles::store::ensure_home(tx, 0))
        .unwrap()
        .id;
    let texts: [(&str, &str); 5] = [
        (
            "assistant",
            "The tests passed. Please run `cargo build` in src/main.rs now.",
        ),
        ("assistant", "Check `x` and `y` BROKEN"),
        ("assistant", "Hello again"),
        ("user", "Hello there"),
        ("user", "¿Yo quiro cafe por favor?"),
    ];
    let t0 = helm_core::now_ms();
    let mut ids = [0i64; 5];
    db.write(|tx| {
        tx.execute(
            "INSERT INTO projects(id, name, created_at) VALUES ('p', 'P', 0)",
            [],
        )?;
        tx.execute(
            "INSERT INTO chats(id, project_id, created_at, updated_at) VALUES ('c1', 'p', 0, 0)",
            [],
        )?;
        let on = settings::parse_strict(&json!({"enabled": true, "window": null})).unwrap();
        settings::save(tx, &pid, &on)?;
        // The messages arrive after the record above: the layer was on when they did.
        for (i, (role, text)) in texts.iter().enumerate() {
            tx.execute(
                "INSERT INTO messages (chat_id, source_key, role, text, timestamp)
                 VALUES ('c1', ?1, ?2, ?3, ?4)",
                rusqlite::params![format!("k{i}"), role, text, helm_core::now_ms() + i as i64],
            )?;
            ids[i] = tx.last_insert_rowid();
        }
        Ok::<_, rusqlite::Error>(())
    })
    .unwrap();
    let script = Arc::new(Script::default());
    let events = Arc::new(RecordingSink::default());
    let sink: Arc<dyn EventSink> = events.clone();
    let translator: Arc<dyn Translator> = script.clone();
    let r = Renderer::with_config(
        db.clone(),
        sink,
        Arc::new(Learner::new(db.clone())),
        Arc::new(FixedZone(0)),
        translator,
        Config {
            busy_every: Duration::from_millis(5),
            busy_max,
            grace: Duration::from_millis(10),
            card_wait: busy_max,
            struck_ms: 30,
            snapshot_ttl_ms: 0,
            prepare,
        },
    );
    World {
        _dir: dir,
        db,
        r,
        script,
        events,
        pid,
        ids,
        t0,
    }
}

#[test]
fn only_what_arrived_while_the_layer_was_on_is_translated_on_its_own() {
    let w = world();
    let opts = RenderOpts::default();
    // A message from before the record was first saved: it stays in English, and no job is made.
    // Its own text: a rendering is kept by text, so a repeat of a fixture message would find one.
    let old = w.msg("assistant", "Something older", w.t0 - 60_000);
    let first = w.render(old, opts);
    assert_eq!(
        first.state,
        EsRenderState::Off,
        "an old message is not put into Spanish on its own"
    );
    assert!(first.askable, "the reader can still ask for it");
    assert!(w.wait());
    assert!(w.script.calls().is_empty(), "it never enters the line");
    // Asking for it by hand works on any message.
    let forced = w.render(
        old,
        RenderOpts {
            force: true,
            ..Default::default()
        },
    );
    assert_eq!(forced.state, EsRenderState::Pending);
    assert!(w.wait());
    assert!(!w.script.calls().is_empty(), "the ask puts it into Spanish");
    // A message that arrived while the layer was on is translated on its own.
    assert_eq!(w.render(w.ids[2], opts).state, EsRenderState::Pending);
    assert!(w.wait());
}

#[test]
fn a_placeholder_lost_once_is_asked_for_again_and_the_whole_text_kept() {
    let w = world();
    let opts = RenderOpts::default();
    let slips = w.msg("assistant", "It SLIPS on `cargo build`", w.t0 + 5_000);
    w.render(slips, opts);
    assert!(w.wait());
    let mended = w.render(slips, opts);
    assert_eq!(
        mended.spanish.as_deref(),
        Some("Hola `cargo build`, gracias.")
    );
    assert_eq!(mended.check.unwrap().attempts, 2);
}

#[test]
fn a_reply_is_translated_once_checked_cached_and_the_chat_is_left_alone() {
    let w = world();
    let [code_reply, broken, _short_reply, his_english, his_spanish] = w.ids;
    let history = w.history();
    let opts = RenderOpts::default();

    // Asking never waits: the answer is "pending", and an event says when the Spanish is there.
    let first = w.render(code_reply, opts);
    assert_eq!(
        (first.state, first.mode),
        (EsRenderState::Pending, Some(EsMode::Full))
    );
    assert!(w.wait());
    assert!(w
        .events_of("rendering")
        .iter()
        .any(|e| e["chatId"] == "c1" && e["ids"] == json!([code_reply])));

    // Far too hard, and kept: it is never asked for easier words, which would cost the meaning.
    // The code and the path are exactly as written.
    let ready = w.render(code_reply, opts);
    assert_eq!(ready.state, EsRenderState::Ready);
    assert_eq!(
        ready.spanish.as_deref(),
        Some("Hoy gracias `cargo build` psicolingüística epistemológica src/main.rs.")
    );
    let check = ready.check.clone().unwrap();
    assert_eq!((check.attempts, check.passed), (1, false));
    assert!(!ready.words.is_empty(), "the hard words are marked");
    let calls = w.script.calls();
    assert_eq!(calls.len(), 1);
    assert!(calls
        .iter()
        .all(|j| j["localBaseUrl"] == "http://127.0.0.1:1" && j["model"] == "m"));
    // The translator sees placeholders, never the code itself.
    let asked = calls[0]["text"].as_str().unwrap();
    assert!(
        asked.contains("⟦1⟧") && !asked.contains("cargo build"),
        "{asked}"
    );
    assert!(calls[0].get("feedback").is_none());
    assert!(calls[0]["known"].as_array().is_some_and(|k| !k.is_empty()));

    // Asked again, it comes from the cache: no new call.
    assert_eq!(w.render(code_reply, opts).state, EsRenderState::Ready);
    assert_eq!(w.script.calls().len(), 1);

    // Placeholders lost in every attempt: the message stays in English, and it is not asked
    // again at once.
    assert_eq!(w.render(broken, opts).state, EsRenderState::Pending);
    assert!(w.wait());
    let before = w.script.calls().len();
    assert_eq!(w.script.asked("BROKEN"), 2);
    // The second try was told the placeholders were the trouble.
    let retry = w.script.calls().into_iter().rev().find(|j| {
        j["text"].as_str().is_some_and(|t| t.contains("BROKEN")) && j.get("feedback").is_some()
    });
    assert_eq!(retry.unwrap()["feedback"]["placeholders"], true);
    let lost = w.render(broken, opts);
    assert_eq!(lost.state, EsRenderState::Failed);
    assert!(lost.spanish.is_none() && lost.reason.is_some());
    assert_eq!(w.script.calls().len(), before);

    // His English message is shown as Spanish.
    assert_eq!(w.render(his_english, opts).state, EsRenderState::Pending);
    assert!(w.wait());
    let own = w.render(his_english, opts);
    assert_eq!(
        (own.state, own.mode),
        (EsRenderState::Ready, Some(EsMode::Own))
    );
    assert_eq!(own.spanish.as_deref(), Some("Hola, gracias."));

    // His own Spanish: accents restored, the wrong word marked, the right ones scored. A word
    // that differs only by its accent is right.
    assert_eq!(w.render(his_spanish, opts).state, EsRenderState::Pending);
    assert!(w.wait());
    let spanish = w.render(his_spanish, opts);
    assert_eq!(spanish.mode, Some(EsMode::OwnSpanish));
    assert_eq!(
        spanish.spanish.as_deref(),
        Some("¿Yo quiero café, por favor?")
    );
    assert_eq!(
        spanish.fixes,
        vec![EsFix {
            written: "quiro".into(),
            fixed: "quiero".into()
        }]
    );
    let wrong = w.count("SELECT COUNT(*) FROM es_event WHERE kind LIKE 'produced%wrong'");
    let right = w.count(
        "SELECT COUNT(*) FROM es_event WHERE kind LIKE 'produced%' AND kind NOT LIKE '%wrong'",
    );
    assert_eq!(wrong, 1);
    assert!(right >= 1);
    // Translate again does not score the same message twice.
    let again = RenderOpts {
        again: true,
        ..opts
    };
    assert_eq!(w.render(his_spanish, again).state, EsRenderState::Pending);
    assert!(w.wait());
    assert_eq!(
        w.count("SELECT COUNT(*) FROM es_event WHERE kind LIKE 'produced%wrong'"),
        wrong
    );
    assert_eq!(
        w.count(
            "SELECT COUNT(*) FROM es_event WHERE kind LIKE 'produced%' AND kind NOT LIKE '%wrong'"
        ),
        right
    );

    // The reader's level moves: the newest messages are made again for the new level, while
    // the old Spanish stays on screen.
    let v1 = ready.version;
    w.set(json!({"enabled": true, "window": null, "level": "A2"}));
    let stale = w.render(code_reply, opts);
    assert_eq!((stale.state, stale.version), (EsRenderState::Ready, v1));
    assert!(w.wait());
    let fresh = w.render(code_reply, opts);
    assert!(fresh.version > v1);
    assert_eq!(fresh.band, Some(Band::A2));

    // What he did with it is learned from: a lookup of a word that is in the message counts, a
    // word that is not in it does not.
    let hovered = vec!["hoy".to_owned(), "zebra".to_owned()];
    w.r.view(
        &w.pid,
        "c1",
        code_reply,
        true,
        &hovered,
        &[],
        crate::learner::types::Source::Desktop,
    )
    .unwrap();
    let hoy =
        w.db.snapshot(|tx| load_cell(tx, &w.pid, "hoy"))
            .unwrap()
            .unwrap();
    assert_eq!(hoy.looked_up, 1);
    assert_eq!(
        w.count("SELECT COUNT(*) FROM es_strength WHERE lemma = 'zebra'"),
        0
    );
    // The rows on screen are asked again only when a word crossed the known line, not after
    // every view.
    let asked_again = w.events_of("words").len();
    w.r.view(
        &w.pid,
        "c1",
        code_reply,
        false,
        &hovered,
        &[],
        crate::learner::types::Source::Desktop,
    )
    .unwrap();
    assert_eq!(w.events_of("words").len(), asked_again);

    // Nothing of any of it is in the chat.
    assert_eq!(w.history(), history);
}

#[test]
fn the_view_is_off_by_setting_and_by_chat_and_a_missing_model_keeps_english() {
    let w = world();
    let [code_reply, _broken, short_reply, ..] = w.ids;
    let opts = RenderOpts::default();
    let force = RenderOpts {
        force: true,
        ..opts
    };
    let history = w.history();

    // Off: nothing is asked of the model, unless it is forced for one look.
    w.set(json!({"enabled": false}));
    let off = w.render(code_reply, opts);
    assert_eq!(off.state, EsRenderState::Off);
    assert!(off.reason.is_some() && w.script.calls().is_empty());
    assert_eq!(w.render(code_reply, force).state, EsRenderState::Pending);
    assert!(w.wait());
    assert_eq!(w.render(code_reply, force).state, EsRenderState::Ready);
    // A chat can switch it on or off for itself.
    let set_chat = |mode| {
        w.db.write(|tx| {
            settings::set_chat_mode(tx, "c1", mode).map_err(rusqlite::Error::InvalidParameterName)
        })
        .unwrap()
    };
    set_chat(EsChatMode::On);
    assert_eq!(w.render(code_reply, opts).state, EsRenderState::Ready);
    set_chat(EsChatMode::Off);
    assert_eq!(
        w.render(code_reply, force).state,
        EsRenderState::Ready,
        "forced, from the cache"
    );
    assert_eq!(w.render(code_reply, opts).state, EsRenderState::Off);
    set_chat(EsChatMode::On);
    w.set(json!({"enabled": true, "window": null}));

    // No local model: the message stays in English with the reason, and the model is not asked.
    w.script.no_model.store(true, Ordering::SeqCst);
    let calls = w.script.calls().len();
    assert_eq!(w.render(short_reply, opts).state, EsRenderState::Pending);
    assert!(w.wait());
    let waiting = w.render(short_reply, opts);
    assert_eq!(waiting.state, EsRenderState::Waiting);
    assert_eq!(waiting.reason.as_deref(), Some(NO_LOCAL_MODEL));
    assert_eq!(w.script.calls().len(), calls);

    // A local chat answering a turn goes first: the job waits a while, then gives up.
    w.script.no_model.store(false, Ordering::SeqCst);
    w.db.write(|tx| {
        tx.execute(
            "INSERT INTO chats(id, project_id, created_at, updated_at, provider, model, status)
             VALUES ('loc', 'p', 0, 0, 'ollama', 'm', 'running')",
            [],
        )
    })
    .unwrap();
    let again = RenderOpts {
        again: true,
        ..opts
    };
    assert_eq!(w.render(short_reply, again).state, EsRenderState::Pending);
    assert!(w.wait());
    let busy = w.render(short_reply, opts);
    assert_eq!(busy.state, EsRenderState::Waiting);
    assert!(busy.reason.as_deref().is_some_and(|r| r.contains("busy")));
    assert_eq!(w.script.calls().len(), calls);

    // A server that says a slot is free is believed, a local chat mid-turn or not; one that says
    // none is keeps the message waiting.
    *w.script.free.lock().unwrap() = Some(0);
    let again_busy = w.render(short_reply, again);
    assert_eq!(again_busy.state, EsRenderState::Pending);
    assert!(w.wait());
    assert_eq!(w.script.calls().len(), calls);
    // A selection is being looked at, so it never waits.
    let asked = w.r.span(&w.pid, "the dog", "en", None, None).unwrap();
    assert!(w.wait());
    assert_eq!(
        w.r.span_get(&w.pid, asked.id).unwrap().state,
        EsRenderState::Ready
    );
    let calls = w.script.calls().len();
    *w.script.free.lock().unwrap() = Some(1);
    assert_eq!(w.render(short_reply, again).state, EsRenderState::Pending);
    assert!(w.wait());
    assert_eq!(w.script.calls().len(), calls + 1, "the free slot is taken");
    *w.script.free.lock().unwrap() = None;

    // Once it is free, a new ask goes through.
    w.db.write(|tx| tx.execute("UPDATE chats SET status = 'idle' WHERE id = 'loc'", []))
        .unwrap();
    assert_eq!(w.render(short_reply, again).state, EsRenderState::Pending);
    assert!(w.wait());
    let done = w.render(short_reply, opts);
    assert_eq!(
        (done.state, done.spanish.as_deref()),
        (EsRenderState::Ready, Some("Hola, gracias."))
    );
    assert_eq!(w.history(), history);

    // Switched off while messages wait in the line: only those already being made are, one
    // message and one piece of his own Spanish at most.
    let [.., his_english, his_spanish] = w.ids;
    let more = w.msg("assistant", "Good morning to you", w.t0 + 20);
    let calls = w.script.calls().len();
    *w.script.free.lock().unwrap() = Some(0);
    assert_eq!(w.render(his_english, opts).state, EsRenderState::Pending);
    assert_eq!(w.render(more, opts).state, EsRenderState::Pending);
    assert_eq!(w.render(his_spanish, opts).state, EsRenderState::Pending);
    set_chat(EsChatMode::Off);
    *w.script.free.lock().unwrap() = Some(1);
    assert!(w.wait());
    assert!(w.script.calls().len() <= calls + 2);
}

// ---- The offline translator ----

#[test]
fn the_offline_translator_stands_in_until_the_model_can_be_asked() {
    let opts = RenderOpts::default();
    let whole = RenderOpts {
        translate_all: true,
        ..opts
    };
    let ready = |r: &super::types::EsRendering| r.state == EsRenderState::Ready;
    type Set = fn(&Script, bool);
    let ways: [(&str, Set); 4] = [
        ("every slot is taken", |s, away| {
            *s.free.lock().unwrap() = Some(usize::from(!away));
        }),
        ("there is no model", |s, away| {
            s.no_model.store(away, Ordering::SeqCst)
        }),
        ("its server is gone", |s, away| {
            s.gone.store(away, Ordering::SeqCst)
        }),
        ("it does not answer", |s, away| {
            s.fails.store(away, Ordering::SeqCst)
        }),
    ];
    for (name, set) in ways {
        let w = offline_world();
        set(&w.script, true);
        // His own Spanish waits for the model, and holds nothing up meanwhile.
        assert_eq!(w.render(w.ids[4], opts).state, EsRenderState::Pending);
        let rough = w.until(w.ids[0], opts, name, ready);
        assert!(rough.rough, "{name}");
        assert_eq!(
            rough.spanish.as_deref(),
            Some("Rápido: The tests passed. Please run `cargo build` in src/main.rs now."),
            "{name}: its code is kept"
        );
        assert_ne!(w.render(w.ids[4], opts).state, EsRenderState::Ready);
        set(&w.script, false);
        let good = w.until(w.ids[0], opts, name, |r| ready(r) && !r.rough);
        assert!(good.spanish.is_some_and(|s| s.starts_with("Hoy gracias")));
        // (Without a model he is told so, and it is asked about again only after a while.)
        if name == "every slot is taken" {
            assert!(!w.until(w.ids[4], opts, name, ready).rough);
        } else {
            let own = w.render(w.ids[4], opts);
            assert!(own.state != EsRenderState::Pending && own.reason.is_some());
        }
    }

    // A long reply has a rough whole one until its summary is made, and the whole of it asked
    // for after that is rough too, until the model makes that.
    let w = offline_world();
    let long = "The server speaks HTTP to everyone who asks it. ".repeat(120);
    let id = w.msg("assistant", &long, w.t0 + 10);
    let slots = |n| *w.script.free.lock().unwrap() = Some(n);
    let is = |mode, rough| {
        move |r: &super::types::EsRendering| {
            (r.state, r.mode, r.rough) == (EsRenderState::Ready, Some(mode), rough)
        }
    };
    slots(0);
    let rough = w.until(id, opts, "long", is(EsMode::Full, true));
    assert_eq!(rough.spanish.unwrap(), format!("Rápido: {}", long.trim()));
    slots(1);
    w.until(id, opts, "its summary", is(EsMode::Summary, false));
    slots(0);
    w.until(id, whole, "all of it", is(EsMode::Full, true));
    w.until(id, opts, "what was asked for stays", is(EsMode::Full, true));
    slots(1);
    w.until(id, opts, "all of it, well", is(EsMode::Full, false));
}

#[test]
fn a_message_made_again_holds_up_no_other() {
    let w = offline_world();
    let opts = RenderOpts::default();
    let again = RenderOpts {
        again: true,
        ..opts
    };
    let slots = |n| *w.script.free.lock().unwrap() = Some(n);
    let is = |rough| {
        move |r: &super::types::EsRendering| r.state == EsRenderState::Ready && r.rough == rough
    };
    slots(1);
    w.until(w.ids[2], opts, "made", is(false));
    slots(0);
    let asked = w.script.asked("Hello there");
    w.until(w.ids[3], opts, "a rough one", is(true));
    // One with the model's own and one with a rough one: both wait for the model, behind.
    w.render(w.ids[2], again);
    w.render(w.ids[3], again);
    let id = w.msg("assistant", "Good morning", w.t0 + 12);
    w.until(id, opts, "one that came after", is(true));
    assert!(w.render(w.ids[2], opts).spanish.is_some());
    slots(1);
    w.until(id, opts, "the better one", is(false));
    w.until(w.ids[3], opts, "the better one, again", is(false));
    assert!(w.script.asked("Hello there") > asked);
}

#[test]
fn a_rough_rendering_never_takes_the_place_of_a_better_one() {
    let w = world();
    w.script.offline.store(true, Ordering::SeqCst);
    let opts = RenderOpts::default();
    let again = RenderOpts {
        again: true,
        ..opts
    };
    let slots = |n| *w.script.free.lock().unwrap() = Some(n);

    // The model's own stays when it is asked for anew and cannot be made.
    slots(1);
    w.render(w.ids[2], opts);
    assert!(w.wait());
    slots(0);
    w.render(w.ids[2], again);
    assert!(w.wait());
    let kept = w.render(w.ids[2], opts);
    assert_eq!(
        (kept.rough, kept.spanish.as_deref()),
        (false, Some("Hola, gracias."))
    );

    // A model that fails again and again leaves the rough one alone, and tells nobody of it.
    w.script.fails.store(true, Ordering::SeqCst);
    slots(1);
    let before = w.events_of("rendering").len();
    w.render(w.ids[3], opts);
    assert!(w.wait());
    assert!(w.render(w.ids[3], opts).rough);
    assert_eq!(w.events_of("rendering").len(), before + 1);
    assert!(w.script.asked("Hello there") > 1, "it was asked again");

    // A link is kept: its address was never the translator's to lose.
    let link = w.msg(
        "assistant",
        "See [the page](https://example.com) again",
        w.t0 + 9,
    );
    w.render(link, opts);
    assert!(w.wait());
    assert_eq!(
        w.render(link, opts).spanish.as_deref(),
        Some("Rápido: See [the page](https://example.com) again")
    );

    // One that lost its code is not shown, nor is any when the reader does without it.
    let sheds = w.msg("assistant", "SHEDS `x` somewhere", w.t0 + 10);
    w.render(sheds, opts);
    assert!(w.wait());
    let none = w.render(sheds, opts);
    assert!(none.state != EsRenderState::Ready && none.reason.is_some());
    w.set(json!({"enabled": true, "window": null, "offline": false}));
    let id = w.msg("assistant", "Good morning", w.t0 + 11);
    w.render(id, opts);
    assert!(w.wait());
    assert_ne!(w.render(id, opts).state, EsRenderState::Ready);
}

#[test]
fn a_card_and_the_phone_get_the_rough_answer_first_and_the_better_one_after() {
    let w = offline_world();
    let slots = |n| *w.script.free.lock().unwrap() = Some(n);
    let wait_for = |what: &str, done: &dyn Fn() -> bool| {
        let start = std::time::Instant::now();
        while !done() {
            assert!(start.elapsed() < WAIT, "{what}");
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    slots(0);

    // A selection: the quick answer at once, and then the model's in its place.
    let asked =
        w.r.span(&w.pid, "the `big` house", "es", None, None)
            .unwrap();
    let span = |id| w.r.span_get(&w.pid, id).unwrap();
    wait_for("a quick answer", &|| span(asked.id).rough);
    let got = span(asked.id);
    assert_eq!(
        (got.improving, got.text.as_deref()),
        (true, Some("Rápido: the `big` house"))
    );
    slots(1);
    wait_for("the better answer", &|| !span(asked.id).rough);
    assert!(w.wait());
    let got = span(asked.id);
    assert_eq!(
        (got.improving, got.text.as_deref()),
        (false, Some("la casa"))
    );

    // A word: the same.
    slots(0);
    let word = |sentence: &str, word: &str, chat: Option<&str>| {
        w.r.word_meaning(&w.pid, sentence, &[word.to_owned()], None, chat)
            .unwrap()
    };
    let spoke = || word("El psicólogo habló.", "habló", None);
    assert_eq!(spoke().state, EsRenderState::Pending);
    wait_for("a quick word", &|| spoke().state == EsRenderState::Ready);
    let got = spoke();
    assert!(got.improving && got.units[0].rough);
    assert_eq!(got.units[0].meaning, "quick habló");
    slots(1);
    wait_for("the better word", &|| !spoke().units[0].rough);
    assert!(w.wait());
    assert!(!spoke().improving);
    assert_eq!(spoke().units[0].meaning, "meaning of habló");

    // One the model cannot do better is asked once and then left as it is for a while: an open
    // card would ask again each time it looks.
    w.script.fails.store(true, Ordering::SeqCst);
    let calls = w.script.calls().len();
    let came = || word("El tren llegó.", "llegó", None);
    came();
    for _ in 0..3 {
        assert!(w.wait());
        let got = came();
        assert!(got.units[0].rough && !got.improving);
    }
    assert_eq!(w.script.calls().len(), calls + 1);
    w.script.fails.store(false, Ordering::SeqCst);

    // In a chat on Claude the better answer is Claude's, however busy the local model is: the job
    // names the chat's model and no server.
    slots(0);
    let rain = || word("Ayer llovió.", "llovió", Some("c1"));
    rain();
    assert!(w.wait());
    assert_eq!(rain().units[0].meaning, "meaning of llovió");
    let asked = w.r.span(&w.pid, "the cat", "es", Some("c1"), None).unwrap();
    assert!(w.wait());
    assert_eq!(span(asked.id).text.as_deref(), Some("la casa"));
    for job in w.script.calls().iter().rev().take(2) {
        assert_eq!(
            (&job["claude"], &job["model"]),
            (&json!(true), &json!("default"))
        );
        assert!(job.get("localBaseUrl").is_none());
    }
    // Claude does not answer: the quick one stays. With no offline translator the local model is
    // asked instead, and with that gone too the card says why.
    w.script.claude_down.store(true, Ordering::SeqCst);
    let asked =
        w.r.span(&w.pid, "the bird", "es", Some("c1"), None)
            .unwrap();
    assert!(w.wait());
    let got = span(asked.id);
    assert!(got.rough && !got.improving);
    w.script.offline.store(false, Ordering::SeqCst);
    let snow = || word("Ayer nevó.", "nevó", Some("c1"));
    snow();
    assert!(w.wait());
    assert_eq!(snow().units[0].meaning, "meaning of nevó");
    w.script.no_model.store(true, Ordering::SeqCst);
    let hail = || word("Ayer granizó.", "granizó", Some("c1"));
    hail();
    assert!(w.wait());
    let got = hail();
    assert_eq!(got.state, EsRenderState::Waiting);
    assert_eq!(
        got.reason.as_deref(),
        Some("Claude did not answer in time.")
    );
    w.script.no_model.store(false, Ordering::SeqCst);
    w.script.claude_down.store(false, Ordering::SeqCst);
    w.script.offline.store(true, Ordering::SeqCst);

    // A chat billed for each answer is never asked: the local model is.
    slots(1);
    let billed = |provider: Option<&str>| {
        let sql = "UPDATE chats SET provider = ?1, model = ?1 WHERE id = 'c1'";
        w.db.write(|tx| tx.execute(sql, [provider])).unwrap();
    };
    billed(Some(helm_chats::local::PAID_PROVIDER));
    let wind = || word("Ayer sopló.", "sopló", Some("c1"));
    wind();
    assert!(w.wait());
    assert_eq!(wind().units[0].meaning, "meaning of sopló");
    assert_eq!(w.script.calls().last().unwrap()["model"], json!("m"));
    billed(None);

    // The phone is sent both, and the better one once.
    let phone = Arc::new(FakePhone::default());
    phone.up.store(true, Ordering::SeqCst);
    w.r.set_phone_out(phone.clone());
    let sent = || -> Vec<String> {
        let frames = phone.frames.lock().unwrap();
        let said = |f: &Value| f["spanish"].as_str().unwrap().to_owned();
        frames.iter().map(|(_, f)| said(f)).collect()
    };
    slots(0);
    let note = || {
        w.r.note_phone_message(None, "ph1", Kind::Reply, None, None, "Hello phone")
    };
    note();
    wait_for("the rough one", &|| sent() == ["Rápido: Hello phone"]);
    slots(1);
    wait_for("the better one", &|| sent().len() == 2);
    note();
    assert!(w.wait());
    assert_eq!(sent(), ["Rápido: Hello phone", "Hola, gracias."]);
}

#[test]
fn the_offline_files_are_kept_only_when_they_are_the_ones_asked_for() {
    use super::offline::{OfflineFiles, Pinned};
    use std::io::{Read, Write};
    // sha256 of "good" and of something else.
    static FILES: [Pinned; 2] = [
        Pinned {
            name: "a",
            path: "a",
            size: 4,
            sha256: "770e607624d689265ca6c44884d0807d9b054d23c473c106c72be9de08b7376c",
        },
        Pinned {
            name: "b",
            path: "b",
            size: 4,
            sha256: "0000000000000000000000000000000000000000000000000000000000000000",
        },
    ];
    let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}/", server.local_addr().unwrap());
    std::thread::spawn(move || {
        for s in server.incoming() {
            let mut s = s.unwrap();
            let _ = s.read(&mut [0; 2048]);
            let _ = s.write_all(
                b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\nConnection: close\r\n\r\ngood",
            );
        }
    });
    for (name, files, reason) in [
        ("the right one", &FILES[..1], None),
        (
            "one that was changed",
            &FILES[..],
            Some("A file that arrived is not the one Helm asked for."),
        ),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let store = OfflineFiles::with(dir.path().join("o"), &origin, files);
        store.fetch(false);
        let start = std::time::Instant::now();
        while store.state().downloading && start.elapsed() < WAIT {
            std::thread::sleep(Duration::from_millis(5));
        }
        let state = store.state();
        assert_eq!(
            (state.ready, state.reason.as_deref()),
            (reason.is_none(), reason),
            "{name}"
        );
        let left: Vec<_> = std::fs::read_dir(store.dir())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(left, ["a"], "{name}: only what checked out is kept");
    }
}

#[test]
fn a_slot_is_free_when_one_is_idle_and_nothing_is_queued() {
    let live = |slots: &[&str], queued: u64, waiting: u64| {
        let slots: Vec<Value> = slots.iter().map(|s| json!({ "state": s })).collect();
        json!({"live": {"parallel": 3, "slots": slots, "queued": queued, "waiting": waiting}})
    };
    for (name, metrics, want) in [
        ("one idle", live(&["reading", "idle"], 0, 0), Some(1)),
        (
            "two idle",
            live(&["idle", "reading", "idle"], 0, 0),
            Some(2),
        ),
        ("all taken", live(&["reading", "generating"], 0, 0), Some(0)),
        ("one queued", live(&["idle"], 1, 0), Some(0)),
        ("one waiting its turn", live(&["idle"], 0, 1), Some(0)),
        (
            "no slots",
            json!({"live": {"parallel": 0, "slots": []}}),
            None,
        ),
        ("another server", json!({"status": "ok"}), None),
    ] {
        assert_eq!(super::translator::free_slots(&metrics), want, "{name}");
    }
}

#[test]
fn what_the_reader_types_in_spanish_goes_out_in_english() {
    let w = offline_world();
    let down = |on| w.script.claude_down.store(on, Ordering::SeqCst);
    let sent = |text: &str| {
        let e = w.r.to_english(&w.pid, "c1", text);
        (e.english, e.rough, e.failed)
    };
    let said = |t: &str| Some(t.to_owned());
    let spanish = "¿Yo quiero un café por favor?";
    let code = "Por favor ejecuta `cargo test` para mí ahora";
    for (name, claude_gone, text, want) in [
        (
            "Spanish",
            false,
            spanish,
            (said("In English it is"), false, false),
        ),
        (
            "its code stays",
            false,
            code,
            (said("In English `cargo test`"), false, false),
        ),
        (
            "a command in front stays",
            false,
            "/review por favor revisa la casa",
            (said("/review In English it is"), false, false),
        ),
        (
            "English",
            false,
            "Please run the tests now",
            (None, false, false),
        ),
        ("only a command", false, "/compact", (None, false, false)),
        (
            "nothing but code",
            false,
            "`cargo test`",
            (None, false, false),
        ),
        (
            "what comes back the same",
            false,
            "¿Qué significa la palabra emparejado?",
            (None, false, false),
        ),
        // The quick one only when the chat's model gives none, or loses a part of the message.
        (
            "no answer",
            true,
            spanish,
            (said("Rápido: ¿Yo quiero un café por favor?"), true, false),
        ),
        (
            "a part lost",
            false,
            "SLIPS por favor ejecuta `x` para mí ahora",
            (
                said("Rápido: SLIPS por favor ejecuta `x` para mí ahora"),
                true,
                false,
            ),
        ),
        (
            "neither",
            true,
            "SHEDS por favor ejecuta `x` para mí ahora",
            (None, false, true),
        ),
    ] {
        down(claude_gone);
        assert_eq!(sent(text), want, "{name}");
    }
    down(false);
    // Not in a chat where the view is off.
    w.set(json!({"enabled": false}));
    let calls = w.script.calls().len();
    assert_eq!(sent(spanish), (None, false, false));
    assert_eq!(w.script.calls().len(), calls);
}

#[test]
fn selections_and_the_phone_ride_the_same_cache() {
    let w = world();
    let history = w.history();

    // A selection: pending, then its answer, then from the cache.
    let first = w.r.span(&w.pid, "the house", "es", None, None).unwrap();
    assert_eq!(first.state, EsRenderState::Pending);
    assert!(w.wait());
    let got = w.r.span_get(&w.pid, first.id).unwrap();
    assert_eq!(
        (got.state, got.text.as_deref()),
        (EsRenderState::Ready, Some("la casa"))
    );
    assert!(w.events_of("span").iter().any(|e| e["id"] == first.id));
    let cached = w.r.span(&w.pid, "the house", "es", None, None).unwrap();
    assert_eq!((cached.id, cached.state), (first.id, EsRenderState::Ready));
    assert_eq!(w.script.asked("the house"), 1);
    for (name, text, to) in [
        ("empty", "  ", "es"),
        ("too long", &"x".repeat(2001)[..], "es"),
        ("a language", "hola", "fr"),
    ] {
        assert!(w.r.span(&w.pid, text, to, None, None).is_err(), "{name}");
    }
    // No model: the answer says so.
    w.script.no_model.store(true, Ordering::SeqCst);
    let lost = w.r.span(&w.pid, "a dog", "en", None, None).unwrap();
    assert!(w.wait());
    let lost = w.r.span_get(&w.pid, lost.id).unwrap();
    assert_eq!(
        (lost.state, lost.reason.as_deref()),
        (EsRenderState::Waiting, Some(NO_LOCAL_MODEL))
    );
    w.script.no_model.store(false, Ordering::SeqCst);

    // The phone: a reply is rendered and sent once, only while the layer is on for the person.
    let phone = Arc::new(FakePhone::default());
    phone.up.store(true, Ordering::SeqCst);
    w.r.set_phone_out(phone.clone());
    w.r.phone_span(None, "req1", "the house", "es");
    assert_eq!(
        phone.spans.lock().unwrap().clone(),
        vec![("req1".to_owned(), json!({"text": "la casa"}))]
    );
    w.r.note_phone_message(None, "ph1", Kind::Reply, None, None, "Hello phone friend");
    assert!(w.wait());
    let frames = phone.frames.lock().unwrap().clone();
    assert_eq!(frames.len(), 1);
    assert_eq!(frames[0].0, "ph1");
    assert_eq!(frames[0].1["mode"], "full");
    assert_eq!(frames[0].1["spanish"], "Hola, gracias.");
    assert!(frames[0].1["version"].is_number() && frames[0].1["words"].is_array());
    w.r.note_phone_message(None, "ph1", Kind::Reply, None, None, "Hello phone friend");
    assert!(w.wait());
    assert_eq!(phone.frames.lock().unwrap().len(), 1, "sent once");

    // What the phone reports is learned from, like the desktop's.
    let looked = |w: &World| {
        w.db.snapshot(|tx| load_cell(tx, &w.pid, "hola"))
            .unwrap()
            .map_or(0, |c| c.looked_up)
    };
    let before = looked(&w);
    w.r.phone_events(
        None,
        &[json!({"id": "ph1", "seen": true, "taps": ["hola"], "spans": [], "at": 1})],
    );
    assert!(looked(&w) > before);

    // The line is down while a message is shown; it is sent when the line comes back.
    phone.up.store(false, Ordering::SeqCst);
    w.r.note_phone_message(None, "ph3", Kind::Reply, None, None, "Hello third friend");
    assert!(w.wait());
    assert_eq!(phone.frames.lock().unwrap().len(), 1);
    phone.up.store(true, Ordering::SeqCst);
    w.r.phone_state_now(None);
    assert_eq!(phone.frames.lock().unwrap().len(), 2);
    assert_eq!(
        phone.states.lock().unwrap().last().copied(),
        Some((true, None))
    );

    // Switched off: nothing is queued for the phone and its state says so.
    w.set(json!({"enabled": false}));
    let calls = w.script.calls().len();
    w.r.note_phone_message(None, "ph4", Kind::Reply, None, None, "Hello fourth friend");
    assert!(w.wait());
    assert_eq!(w.script.calls().len(), calls);
    assert_eq!(
        w.count("SELECT COUNT(*) FROM es_phone WHERE phone_id = 'ph4'"),
        0
    );
    w.r.phone_state_now(None);
    assert_eq!(
        phone.states.lock().unwrap().last().copied(),
        Some((false, None))
    );
    assert_eq!(w.history(), history);
}

#[test]
fn a_finished_translation_prepares_its_marked_words_and_the_sentence_is_not_asked_twice() {
    let w = world_with(true);
    let id = w.msg("assistant", "The psychologist spoke.", w.t0 + 10);
    let opts = RenderOpts::default();
    assert_eq!(w.render(id, opts).state, EsRenderState::Pending);
    assert!(w.wait());
    let ready = w.render(id, opts);
    assert_eq!(ready.state, EsRenderState::Ready);
    let word = ready
        .words
        .iter()
        .find(|x| x.key == "psicólogo")
        .expect("a marked word below the known line");
    // The preparation ran behind the translation, so the hover finds the answer already stored.
    let asked = || {
        w.script
            .calls()
            .iter()
            .filter(|j| j["task"] == "word")
            .count()
    };
    assert!(
        asked() >= 1,
        "the marked word's sentence was asked about once"
    );
    let got =
        w.r.word_meaning(
            &w.pid,
            "El psicólogo habló.",
            std::slice::from_ref(&word.surface),
            None,
            None,
        )
        .unwrap();
    assert_eq!(got.state, EsRenderState::Ready);
    assert_eq!(got.units.len(), 1);
    assert_eq!(got.units[0].meaning, "meaning of psicólogo");
    let again =
        w.r.word_meaning(
            &w.pid,
            "El psicólogo habló.",
            std::slice::from_ref(&word.surface),
            None,
            None,
        )
        .unwrap();
    assert_eq!(again.state, EsRenderState::Ready);
    assert_eq!(
        asked(),
        1,
        "the stored answer means the sentence is never asked twice"
    );
    // A word the answer does not carry is asked about, and the stored entry stays.
    let other =
        w.r.word_meaning(
            &w.pid,
            "El psicólogo habló.",
            &["habló".to_owned()],
            None,
            None,
        )
        .unwrap();
    assert_eq!(other.state, EsRenderState::Pending);
    assert!(w.wait());
    let both =
        w.r.word_meaning(
            &w.pid,
            "El psicólogo habló.",
            &["psicólogo".to_owned(), "habló".to_owned()],
            None,
            None,
        )
        .unwrap();
    assert_eq!(both.state, EsRenderState::Ready);
    assert_eq!(both.units.len(), 2, "the new entry joins the stored one");
    // A deleted chat takes the answers about its sentences with it.
    assert!(w.count("SELECT COUNT(*) FROM es_word") > 0);
    w.db.write(|tx| tx.execute("DELETE FROM chats WHERE id = 'c1'", []))
        .unwrap();
    assert_eq!(w.count("SELECT COUNT(*) FROM es_word"), 0);
}

#[test]
fn sentences_are_cut_at_stops_that_end_a_sentence() {
    let rows: [(&str, Vec<&str>); 6] = [
        (
            "Dos frases aquí. Otra después.",
            vec!["Dos frases aquí.", "Otra después."],
        ),
        (
            "El dr. García llegó. Luego comimos.",
            vec!["El dr. García llegó.", "Luego comimos."],
        ),
        (
            "Hay pan, agua, etc. Y más.",
            vec!["Hay pan, agua, etc. Y más."],
        ),
        ("1. Uno. 2. Dos.", vec!["1. Uno.", "2. Dos."]),
        (
            "Ejecuta `cargo build. test` y listo.",
            vec!["Ejecuta `cargo build. test` y listo."],
        ),
        (
            "La casa y la casa son casas.",
            vec!["La casa y la casa son casas."],
        ),
    ];
    for (text, want) in rows {
        let got = super::service::split_sentences(text);
        assert_eq!(got, want, "{text}");
    }
    // A placeholder is not a sentence end, and the tail after a split keeps its own sentence.
    assert_eq!(
        super::service::split_sentences("Corre ⟦1⟧. Luego."),
        vec!["Corre ⟦1⟧.", "Luego."]
    );
}

// ---- The lesson ("Learn more") ----

#[test]
fn the_lesson_blocks_are_checked_before_they_are_shown() {
    use super::types::EsLessonBlock;
    // A good section: the meaning, a table whose forms are in the word list, and examples that
    // use the selection.
    let good = json!({"blocks": [
        {"kind": "meaning", "text": "It slipped from you."},
        {"kind": "table", "lemma": "casa", "forms": [
            {"form": "casa", "marked": false},
            {"form": "casas", "marked": true}
        ]},
        {"kind": "examples", "items": [
            {"es": "Se me ha olvidado la llave.", "en": "I forgot the key."},
            {"es": "Se me ha olvidado el coche.", "en": "I forgot the car."}
        ]}
    ]});
    let check = super::lesson::parse_section(&good, "se me ha olvidado");
    assert!(check.dropped.is_empty(), "{:?}", check.dropped);
    assert_eq!(check.blocks.len(), 3);
    assert!(check.blocks.iter().any(|b| b.drawn()), "the table draws");

    // The meaning keeps the sentence's person; quoted words do not count, and an original with
    // both persons says nothing.
    for (meaning, english, kept) in [
        ("You forgot the key.", "I forgot the key.", false),
        ("I forgot the key, not \"you\".", "I forgot the key.", true),
        ("I am to be told.", "You have to tell me.", true),
        ("I have to tell.", "You have to tell us.", false),
        ("That is not a word you say.", "I forgot the key.", true),
    ] {
        let one = json!({"blocks": [{"kind": "meaning", "text": meaning}]});
        let mut check = super::lesson::parse_section(&one, "olvidar");
        super::lesson::keep_person(&mut check, Some(english));
        assert_eq!(check.blocks.len() == 1, kept, "{meaning} / {english}");
        assert_eq!(check.dropped.is_empty(), kept, "{meaning} / {english}");
    }

    // A compare is kept where it shows something: another order, or a word with no partner. One
    // that only goes word for word says nothing and is left out without complaint; one with
    // Spanish from somewhere else is wrong.
    let compare = |es: &[&str], en: &[(&str, &str)]| {
        let en: Vec<Value> = en
            .iter()
            .map(|(en, of)| json!({"en": en, "of": of}))
            .collect();
        json!({"blocks": [{"kind": "compare", "es": es, "en": en}]})
    };
    for (name, es, en, sentence, left, told) in [
        (
            "another order",
            ["casas", "grandes"],
            vec![("big", "grandes"), ("houses", "casas")],
            "Casas grandes.",
            1,
            0,
        ),
        (
            "a word with no partner",
            ["darme", "cuenta"],
            vec![("realize", "darme"), ("it", "")],
            "Darme cuenta.",
            1,
            0,
        ),
        (
            "word for word",
            ["casas", "rojas"],
            vec![("houses", "casas"), ("red", "rojas")],
            "Casas rojas.",
            0,
            0,
        ),
        (
            "not the sentence's",
            ["la", "mesa"],
            vec![("table", "mesa"), ("the", "la")],
            "Casas grandes.",
            0,
            1,
        ),
    ] {
        let mut check = super::lesson::parse_section(&compare(&es, &en), "olvidar");
        super::lesson::keep_to_text(&mut check, sentence, None);
        assert_eq!(check.blocks.len(), left, "{name}");
        assert_eq!(check.dropped.len(), told, "{name}");
    }

    // Several sentences are a part each and a short clause is its own, without asking; a longer
    // single sentence is split by the model.
    for (selection, parts) in [
        ("cuando llegue", 1),
        ("Me gustan los perros.", 1),
        ("por el parque para comprar pan", 0),
        ("Ven. Ya está lista la comida de hoy.", 2),
    ] {
        let got = super::lesson::own_parts(selection).map_or(0, |p| p.len());
        assert_eq!(got, parts, "{selection}");
    }

    // A bad section: a block nobody wrote, a table form outside the word list, and examples that
    // never use the selection. All of them are dropped, each with its reason.
    let bad = json!({"blocks": [
        {"kind": "nonsense", "text": "x"},
        {"kind": "table", "lemma": "zzqq", "forms": [
            {"form": "zzqq", "marked": false},
            {"form": "zzqqx", "marked": false}
        ]},
        {"kind": "examples", "items": [
            {"es": "La casa es grande.", "en": "The house is big."},
            {"es": "El coche es rojo.", "en": "The car is red."}
        ]}
    ]});
    let check = super::lesson::parse_section(&bad, "se me ha olvidado");
    assert!(check.blocks.is_empty());
    assert_eq!(check.dropped.len(), 3);

    // Half: the meaning stays, the bad table goes, and the reason names the word list.
    let half = json!({"blocks": [
        {"kind": "meaning", "text": "It slipped from you."},
        {"kind": "table", "lemma": "zzqq", "forms": [
            {"form": "zzqq", "marked": false},
            {"form": "zzqqx", "marked": false}
        ]}
    ]});
    let check = super::lesson::parse_section(&half, "olvidar");
    assert_eq!(check.blocks.len(), 1);
    assert!(matches!(&check.blocks[0], EsLessonBlock::Meaning { .. }));
    assert_eq!(check.dropped.len(), 1);
    assert!(
        check.dropped[0].contains("word list"),
        "{}",
        check.dropped[0]
    );

    // The meaning goes first, always.
    let order = json!({"blocks": [
        {"kind": "examples", "items": [
            {"es": "olvidar hoy.", "en": "to forget today."},
            {"es": "olvidar siempre.", "en": "to forget always."}
        ]},
        {"kind": "meaning", "text": "It slipped from you."}
    ]});
    let check = super::lesson::parse_section(&order, "olvidar");
    assert!(matches!(&check.blocks[0], EsLessonBlock::Meaning { .. }));

    // The marked form is the one the part says, not the one the model picked.
    let table = json!({"blocks": [{"kind": "table", "lemma": "casa", "forms": [
        {"form": "casa", "marked": true},
        {"form": "casas"}
    ]}]});
    let check = super::lesson::parse_section(&table, "casas grandes");
    assert!(
        matches!(&check.blocks[0], EsLessonBlock::Table { forms, .. }
            if forms.iter().map(|f| f.marked).eq([false, true])),
        "{:?}",
        check.blocks
    );

    // A warning that rules out a correct way of saying "forget" goes; other warnings stay.
    for (text, kept) in [
        ("“Yo me he olvidado la llave” does not work.", false),
        ("Never say “yo gusto los perros”.", true),
        ("With several keys it is “se me han olvidado”.", true),
    ] {
        let one = json!({"blocks": [{"kind": "watch_out", "text": text}]});
        let check = super::lesson::parse_section(&one, "olvidar");
        assert_eq!(check.blocks.len() == 1, kept, "{text}");
    }

    // A Spanish word that slips into an English sentence is wrong; a quoted one is not.
    for (meaning, kept) in [
        (
            "The me stays: sin it the phrase means something else.",
            false,
        ),
        ("Here “sin” means without.", true),
    ] {
        let one = json!({"blocks": [{"kind": "meaning", "text": meaning}]});
        let check = super::lesson::parse_section(&one, "olvidar");
        assert_eq!(check.blocks.len() == 1, kept, "{meaning}");
    }

    // Too long is never a reason to ask again: it is cut down, the drawings and the spare
    // examples first, never the meaning, the watch-out or the last example.
    let long = json!({"blocks": [
        {"kind": "meaning", "text": "palabra ".repeat(60)},
        {"kind": "pieces", "parts": [
            {"es": "a b c d e", "en": "f g h i"},
            {"es": "j k l m n", "en": "o p q r"}
        ]},
        {"kind": "scene", "icons": ["🏠"]},
        {"kind": "watch_out", "text": "palabra ".repeat(60)},
        {"kind": "examples", "items": [
            {"es": "olvidar uno.", "en": "one."},
            {"es": "olvidar dos.", "en": "two."},
            {"es": "olvidar tres.", "en": "three."}
        ]}
    ]});
    let check = super::lesson::parse_section(&long, "olvidar");
    assert!(check.dropped.is_empty(), "{:?}", check.dropped);
    assert!(!check.needs_another());
    let trimmed = super::lesson::trim_too_long(check.blocks, 110);
    assert!(
        matches!(
            trimmed.as_slice(),
            [
                EsLessonBlock::Meaning { .. },
                EsLessonBlock::WatchOut { .. },
                EsLessonBlock::Examples { items },
            ] if items.len() == 1
        ),
        "{trimmed:?}"
    );

    // A picture outside the bundled set is dropped.
    let scene = json!({"blocks": [{"kind": "scene", "icons": ["🏠", "🐉"]}]});
    assert!(super::lesson::parse_section(&scene, "casa")
        .blocks
        .is_empty());
    let scene_ok = json!({"blocks": [{"kind": "scene", "icons": ["🏠", "🚗"]}]});
    assert_eq!(
        super::lesson::parse_section(&scene_ok, "casa").blocks.len(),
        1
    );

    // A compare with nothing matched does not compare; an answer with no blocks is no answer.
    let compare = json!({"blocks": [{"kind": "compare", "es": ["a", "b"], "en": [
        {"en": "a", "of": ""}
    ]}]});
    assert!(super::lesson::parse_section(&compare, "casa")
        .blocks
        .is_empty());
    let none = json!({"blocks": []});
    let check = super::lesson::parse_section(&none, "casa");
    assert!(check.blocks.is_empty());
    assert_eq!(
        check.dropped.len(),
        0,
        "an empty list is not a dropped block"
    );
}

#[test]
fn the_examples_must_use_the_phrase_or_a_form_of_it() {
    use super::types::EsLessonBlock;
    // The phrase as written, and inflected forms of it.
    let ex = |es: &str| {
        json!({"blocks": [{"kind": "examples", "items": [
            {"es": es, "en": "x"},
            {"es": format!("{es} hoy."), "en": "y"}
        ]}]})
    };
    let carried = [
        "Se me ha olvidado la llave.",
        "Olvidé la llave.",
        "Se te había olvidado.",
    ];
    for e in carried {
        let check = super::lesson::parse_section(&ex(e), "se me ha olvidado");
        assert!(check.blocks.len() == 1, "{e}: {:?}", check.dropped);
    }
    // A sentence that never uses the phrase goes.
    let check = super::lesson::parse_section(&ex("La casa es grande."), "se me ha olvidado");
    assert!(check.blocks.is_empty(), "{:?}", check.dropped);
    // With none that passes, the one nearest the part is taken rather than showing none.
    let near = super::lesson::nearest_example(&ex("Voy a comprar leche."), "para comprar pan");
    assert!(near.is_some());
    assert!(super::lesson::nearest_example(&ex("La casa."), "para comprar pan").is_none());
    // A single word: its dictionary form carries it, in any of its forms.
    let one = json!({"blocks": [{"kind": "examples", "items": [
        {"es": "Las casas son grandes.", "en": "x"},
        {"es": "La casa es grande.", "en": "y"}
    ]}]});
    assert_eq!(super::lesson::parse_section(&one, "casa").blocks.len(), 1);
    // The placeholder marks the model sometimes echoes are not drawn.
    let marked = json!({"blocks": [
        {"kind": "meaning", "text": "⟦It⟧ slipped from you."}
    ]});
    let check = super::lesson::parse_section(&marked, "olvidar");
    assert!(
        matches!(&check.blocks[0], EsLessonBlock::Meaning { text } if text == "It slipped from you.")
    );
}

#[test]
fn the_parts_are_the_selection_split_into_what_is_worth_explaining() {
    use super::types::{EsLessonPart, EsLessonPartKind};
    // A single word is its own part, whatever the model answered.
    let one = json!({"parts": [
        {"text": "olvi", "kind": "word"},
        {"text": "dado", "kind": "word"}
    ]});
    assert_eq!(
        super::lesson::parse_parts(&one, "olvidado").unwrap(),
        vec![EsLessonPart {
            text: "olvidado".into(),
            kind: EsLessonPartKind::Word
        }]
    );
    // Several sentences: the parts in order, a repeat dropped, one that is not in the selection
    // dropped, and a kind nobody wrote becoming a phrase.
    let many = json!({"parts": [
        {"text": "me gustan", "kind": "verb"},
        {"text": "ME GUSTAN", "kind": "unit"},
        {"text": "los perros", "kind": "phrase"},
        {"text": "no está aquí", "kind": "phrase"}
    ]});
    let got = super::lesson::parse_parts(&many, "me gustan los perros").unwrap();
    assert_eq!(got.len(), 2);
    assert_eq!(got[0].text, "me gustan");
    assert!(matches!(got[0].kind, EsLessonPartKind::Phrase));
    assert_eq!(got[1].text, "los perros");
    // At most six parts: the rest is not explained.
    let sel = "uno dos tres cuatro cinco seis siete ocho";
    let eight: Vec<Value> = [
        "uno", "dos", "tres", "cuatro", "cinco", "seis", "siete", "ocho",
    ]
    .iter()
    .map(|w| json!({"text": w, "kind": "word"}))
    .collect();
    let capped = json!({"parts": eight});
    assert_eq!(
        super::lesson::parse_parts(&capped, sel).unwrap().len(),
        super::lesson::MAX_PARTS
    );
    // A joining word is not a part of its own.
    let joined = json!({"parts": [
        {"text": "me gustan", "kind": "unit"},
        {"text": "pero", "kind": "word"}
    ]});
    let got = super::lesson::parse_parts(&joined, "me gustan pero no").unwrap();
    assert_eq!(got.len(), 1);
    // Nothing left is no answer. (A single word is its own part whatever the model answered,
    // so these are several words.)
    assert!(super::lesson::parse_parts(&json!({"parts": []}), "me gustan").is_none());
    assert!(super::lesson::parse_parts(&json!({"nope": 1}), "me gustan").is_none());
}

#[test]
fn the_grammar_guide_is_picked_by_simple_matching() {
    assert_eq!(super::lesson::guide_version(), "3");
    let topics = super::lesson::guide_topics("se me ha olvidado", None);
    assert!(topics.contains(&"se"), "{topics:?}");
    assert!(super::lesson::guide_entries(&topics).contains("## se"));
    let gustar = super::lesson::guide_topics("me gustan los perros", None);
    assert!(gustar.contains(&"gustar-type verbs"), "{gustar:?}");
    // An ending matches the past tenses, accents and all: "olvidó".
    assert!(super::lesson::guide_topics("se me olvidó la llave", None).contains(&"past tenses"));
    // At most three topics, however much matches.
    assert!(
        super::lesson::guide_topics(
            "se me ha olvidado la llave porque no la encuentro por nada",
            None
        )
        .len()
            <= 3
    );
    // The extra guidance is the file beside the built-in one, with its version.
    let dir = tempfile::tempdir().unwrap();
    assert!(super::lesson::extra_guidance(dir.path()).is_none());
    std::fs::write(
        dir.path().join(super::lesson::GUIDANCE_FILE),
        "version: 3\n\nSay the things first.\n",
    )
    .unwrap();
    let (text, version) = super::lesson::extra_guidance(dir.path()).unwrap();
    assert_eq!(version, "3");
    assert!(text.contains("Say the things first."));
    assert_eq!(
        super::lesson::guide_version_with(Some("3")),
        format!("{}+3", super::lesson::guide_version())
    );
}

#[test]
fn a_lesson_is_made_stored_and_asked_for_again() {
    let w = world();
    let ask = |again: bool| {
        w.r.lesson(
            &w.pid,
            "Se me ha olvidado la llave.",
            Some("Se me ha olvidado la llave."),
            Some("I forgot the key."),
            again,
            None,
        )
        .unwrap()
    };
    // A lesson is pending at once and made behind the scenes: the chips, then a section per part.
    let first = ask(false);
    assert_eq!(first.state, EsRenderState::Pending);
    assert!(first.sections.is_empty());
    assert!(w.wait());
    let after = ask(false);
    assert_eq!(after.state, EsRenderState::Ready, "{:?}", after.reason);
    assert_eq!(after.parts.len(), 2, "the selection split in two");
    assert_eq!(after.parts_total, 2);
    assert_eq!(after.sections.len(), 2, "one section per part");
    assert!(after.sections.iter().all(|s| !s.blocks.is_empty()));
    assert!(after.model.is_some());
    assert!(after.guide_version.is_some());
    // The events say it moved: the chips, a section, and done.
    let evs = w.events_of("lesson");
    assert!(evs.iter().any(|e| e["stage"] == "chips"), "{evs:?}");
    assert!(evs.iter().any(|e| e["stage"] == "section"));
    assert!(evs.iter().any(|e| e["stage"] == "done"));
    // Opening it again is instant: no new call to the model.
    let calls = w.script.calls().len();
    assert_eq!(ask(false).state, EsRenderState::Ready);
    assert_eq!(w.script.calls().len(), calls);
    // "Make it again" leaves the stored lesson behind and makes it anew, two sections at a time
    // where the server has room, still in the order of the parts.
    *w.script.free.lock().unwrap() = Some(3);
    let made = ask(true);
    assert_eq!(made.state, EsRenderState::Pending);
    assert!(made.sections.is_empty());
    assert!(w.wait());
    let done = ask(false);
    assert_eq!(done.state, EsRenderState::Ready);
    assert_eq!(done.sections.len(), 2);
    assert!(done
        .sections
        .iter()
        .zip(&done.parts)
        .all(|(s, p)| s.heading == p.text));
    assert!(w.script.calls().len() > calls);
    // A single word is its own lesson: one part, no chips.
    let one =
        w.r.lesson(&w.pid, "olvidado", None, None, false, None)
            .unwrap();
    assert_eq!(one.state, EsRenderState::Pending);
    assert!(w.wait());
    let one =
        w.r.lesson(&w.pid, "olvidado", None, None, false, None)
            .unwrap();
    assert_eq!(one.state, EsRenderState::Ready);
    assert_eq!(one.parts.len(), 1);
    assert_eq!(one.sections.len(), 1);
}

#[test]
fn a_bad_block_is_dropped_and_a_missing_one_is_asked_for_again() {
    let w = world();
    // The table's word is not in the word list: it is left out, and one bad block asks nothing.
    let first =
        w.r.lesson(&w.pid, "BADTABLE favor", None, None, false, None)
            .unwrap();
    assert_eq!(first.state, EsRenderState::Pending);
    assert!(w.wait());
    let after =
        w.r.lesson(&w.pid, "BADTABLE favor", None, None, false, None)
            .unwrap();
    assert_eq!(after.state, EsRenderState::Ready, "{:?}", after.reason);
    let section = &after.sections[0];
    assert!(
        section
            .blocks
            .iter()
            .all(|b| !matches!(b, super::types::EsLessonBlock::Table { .. })),
        "the bad table is not shown"
    );
    let sections = |w: &World| {
        let calls = w.script.calls();
        calls
            .into_iter()
            .filter(|c| c["task"] == "lesson_section")
            .collect::<Vec<Value>>()
    };
    assert_eq!(sections(&w).len(), 1);

    // Parts that never come leave the selection as one part, not a failed lesson.
    let sel = "NOPARTS por favor y gracias";
    w.r.lesson(&w.pid, sel, None, None, false, None).unwrap();
    assert!(w.wait());
    let whole = w.r.lesson(&w.pid, sel, None, None, false, None).unwrap();
    assert_eq!(whole.state, EsRenderState::Ready, "{:?}", whole.reason);
    assert_eq!(whole.parts.len(), 1);
    assert_eq!(sections(&w).len(), 2);

    // Examples that never use the phrase: asked once more with the reasons, then the block goes
    // and the meaning stays.
    let noex =
        w.r.lesson(&w.pid, "NOEX favor", None, None, false, None)
            .unwrap();
    assert_eq!(noex.state, EsRenderState::Pending);
    assert!(w.wait());
    let noex =
        w.r.lesson(&w.pid, "NOEX favor", None, None, false, None)
            .unwrap();
    assert_eq!(noex.state, EsRenderState::Ready, "{:?}", noex.reason);
    assert!(noex.sections[0]
        .blocks
        .iter()
        .all(|b| !matches!(b, super::types::EsLessonBlock::Examples { .. })));
    assert!(noex.sections[0]
        .blocks
        .iter()
        .any(|b| matches!(b, super::types::EsLessonBlock::Meaning { .. })));
    let asked = sections(&w);
    assert_eq!(asked.len(), 4, "one try, and one retry");
    assert!(asked[2].get("feedback").is_none());
    assert!(asked[3].get("feedback").is_some());
}

#[test]
fn the_votes_are_stored_with_everything_an_agent_reads() {
    let w = world();
    let lesson =
        w.r.lesson(&w.pid, "me gustan los perros", None, None, false, None)
            .unwrap();
    assert_eq!(lesson.state, EsRenderState::Pending);
    assert!(w.wait());
    let lesson =
        w.r.lesson(&w.pid, "me gustan los perros", None, None, false, None)
            .unwrap();
    assert_eq!(lesson.state, EsRenderState::Ready);
    let id = lesson.id;

    // A vote on the first section, then changed to a down with reasons and their own words.
    w.r.vote(&w.pid, id, 0, true, &[], None).unwrap();
    let votes =
        w.db.snapshot(|tx| super::schema::lesson_votes(tx, id))
            .unwrap();
    assert_eq!((votes.len(), votes[0].0, votes[0].2), (1, 0, true));
    w.r.vote(
        &w.pid,
        id,
        0,
        false,
        &["wrong".to_owned(), "too_long".to_owned()],
        Some("the table was wrong"),
    )
    .unwrap();
    let rows =
        w.db.snapshot(|tx| super::schema::votes_since(tx, &w.pid, 0, 10, true))
            .unwrap();
    assert_eq!(rows.len(), 1, "a changed vote is one row");
    let v = &rows[0];
    assert!(!v.up);
    assert_eq!(v.reasons, vec!["wrong", "too_long"]);
    assert_eq!(v.note.as_deref(), Some("the table was wrong"));
    assert_eq!(v.selection, "me gustan los perros");
    assert!(v.sentence.is_none());
    assert!(!v.section.blocks.is_empty(), "the whole section is stored");
    assert!(v.model.is_some());
    assert!(v.guide_version.is_some());
    assert!(!v.handled);
    // The section as plain text, for the review to read.
    let text = super::lesson::section_text(&v.section.heading, &v.section.blocks);
    assert!(text.contains(&v.section.heading));
    // Marked handled, and only the ones named that a review has read.
    let n =
        w.db.write(|tx| super::schema::votes_mark_handled(tx, &w.pid, &[v.id]))
            .unwrap();
    assert_eq!(n, 0, "never read");
    w.db.write(|tx| super::schema::votes_mark_read(tx, &[v.id], 1))
        .unwrap();
    let n =
        w.db.write(|tx| super::schema::votes_mark_handled(tx, &w.pid, &[v.id]))
            .unwrap();
    assert_eq!(n, 1);
    let rows =
        w.db.snapshot(|tx| super::schema::votes_since(tx, &w.pid, 0, 10, true))
            .unwrap();
    assert!(rows[0].handled);
    // The review's own tool leaves the handled ones out, unless asked for them.
    let mut services = helm_ipc::Services::new();
    services.insert(w.db.clone());
    let ctx = helm_hosttools::ToolCtx {
        caller_chat_id: "c1".into(),
        is_child: false,
        tool_call_id: None,
        origin: helm_hosttools::CallOrigin::Agent,
        services: Arc::new(services),
        events: Arc::new(RecordingSink::default()),
        ops: None,
    };
    let mut tools = helm_hosttools::HostToolRegistry::new();
    crate::tools::register_host_tools(&mut tools);
    let helm_hosttools::ToolHandler::Blocking(read) =
        tools.get("app_spanish_votes").unwrap().handler.clone()
    else {
        panic!("blocking tool")
    };
    assert_eq!(read(&ctx, json!({})).unwrap()["count"], 0);
    assert_eq!(
        read(&ctx, json!({"includeHandled": true})).unwrap()["count"],
        1
    );
    // Changing a handled vote makes it new again.
    w.r.vote(&w.pid, id, 0, false, &["wrong".to_owned()], None)
        .unwrap();
    let again = read(&ctx, json!({})).unwrap();
    assert_eq!(again["count"], 1);
    assert_eq!(again["votes"][0]["handled"], false);
    // Changed again after that read: marking it leaves it for the next review.
    let id_read = again["votes"][0]["id"].clone();
    w.r.vote(&w.pid, id, 0, false, &["too_long".to_owned()], None)
        .unwrap();
    let kept = read(&ctx, json!({ "markHandled": [id_read] })).unwrap();
    assert_eq!((&kept["marked"], &kept["count"]), (&json!(0), &json!(1)));
    // Another person's are read by naming them.
    assert_eq!(read(&ctx, json!({"person": w.pid})).unwrap()["count"], 1);
    assert!(read(&ctx, json!({"person": "nobody"})).is_err());
    // The votes are those of the chat's own person, whoever the sidebar shows.
    w.db.write(|tx| {
        let other = helm_profiles::store::create(tx, "Other", None, None, 0).unwrap();
        helm_profiles::store::set_active(tx, Some(&other.id)).unwrap();
        tx.execute("UPDATE chats SET profile_id = ?1 WHERE id = 'c1'", [&w.pid])
    })
    .unwrap();
    assert_eq!(read(&ctx, json!({})).unwrap()["count"], 1);
    // A reason nobody wrote, a missing section and a missing lesson are refused.
    assert!(w
        .r
        .vote(&w.pid, id, 0, false, &["nope".to_owned()], None)
        .is_err());
    assert!(w.r.vote(&w.pid, id, 9, true, &[], None).is_err());
    assert!(w.r.vote(&w.pid, id + 999, 0, true, &[], None).is_err());
    // The answer carries the vote, so the dialog draws it.
    let answer =
        w.r.lesson(&w.pid, "me gustan los perros", None, None, false, None)
            .unwrap();
    assert_eq!(
        answer.votes,
        vec![super::types::EsLessonVote {
            section: 0,
            up: false
        }]
    );
    // Made again with other words, the section has no vote yet, and the one on the old words stays
    // for the review.
    w.db.write(|tx| {
        tx.execute(
            "UPDATE es_vote SET section_json = replace(section_json, '{', '{ ')",
            [],
        )
    })
    .unwrap();
    w.r.vote(&w.pid, id, 0, true, &[], None).unwrap();
    let answer =
        w.r.lesson(&w.pid, "me gustan los perros", None, None, false, None)
            .unwrap();
    assert_eq!((answer.votes.len(), answer.votes[0].up), (1, true));
    let kept =
        w.db.snapshot(|tx| super::schema::votes_since(tx, &w.pid, 0, 10, true))
            .unwrap();
    assert_eq!(kept.len(), 2);
}

#[test]
fn the_lesson_model_is_a_setting_of_its_own() {
    let w = world();
    // The record takes it, and the bad ones are refused.
    assert!(settings::parse_strict(&json!({"lessonModel": "https://elsewhere.example"})).is_err());
    assert!(settings::parse_strict(&json!({"lessonModel": 3})).is_err());
    let s = settings::parse_strict(&json!({"lessonModel": "local/s/m"})).unwrap();
    assert_eq!(s.lesson_model.as_deref(), Some("local/s/m"));
    w.set(json!({"enabled": true, "window": null, "lessonModel": "local/s/m"}));
    let loaded =
        w.db.snapshot(|tx| Ok::<_, rusqlite::Error>(settings::load(tx, &w.pid)))
            .unwrap();
    assert_eq!(loaded.lesson_model.as_deref(), Some("local/s/m"));
    // The default is automatic: the same pick as the renderings.
    assert!(settings::parse_strict(&json!({}))
        .unwrap()
        .lesson_model
        .is_none());
}

/// Two servers share the graphics card. `stale` is the list as last seen, `now` what they answer.
struct TwoServers {
    stale: Vec<helm_chats::types::LocalModelInfo>,
    now: Vec<helm_chats::types::LocalModelInfo>,
    asked: AtomicBool,
}

impl helm_chats::local::LocalModels for TwoServers {
    fn knows(&self, _: &str) -> bool {
        true
    }
    fn server(
        &self,
        _: &str,
        _: &str,
        _: Option<&str>,
    ) -> Result<helm_chats::local::LocalServer, String> {
        Err("off".into())
    }
    fn prepare(
        &self,
        _: &helm_chats::local::LocalTurn,
        _: &dyn Fn(&str),
    ) -> Result<String, String> {
        Err("off".into())
    }
    fn finished(&self, _: &str, _: &str, _: &str) {}
    fn catalogue(&self, _: bool) -> Vec<helm_chats::types::LocalModelInfo> {
        self.stale.clone()
    }
    fn checked_catalogue(&self) -> Vec<helm_chats::types::LocalModelInfo> {
        self.asked.store(true, Ordering::SeqCst);
        self.now.clone()
    }
}

#[test]
fn a_job_goes_to_the_model_on_the_card_and_never_calls_up_another() {
    let row = |id: &str, kind: &str, loaded: Option<bool>| -> helm_chats::types::LocalModelInfo {
        serde_json::from_value(json!({
            "id": id, "name": id, "model": id, "server": "s", "kind": kind,
            "contextTokens": null, "comfortTokens": null, "stepUp": null, "sizeBytes": null,
            "loaded": loaded, "reachable": true, "startable": false, "hidden": false,
            "bestFor": "",
        }))
        .unwrap()
    };
    let list = |big: Option<bool>, small: Option<bool>| {
        vec![
            row("local/strata/big", "strata", big),
            row("local/llama/small", "llamacpp", small),
        ]
    };
    let pick = |stale, now, preferred: Option<&str>| {
        let lm = TwoServers {
            stale,
            now,
            asked: AtomicBool::new(false),
        };
        let id = super::translator::choose_model(&lm, preferred).map(|m| m.id);
        (id.unwrap_or_default(), lm.asked.load(Ordering::SeqCst))
    };
    let small_on = || list(Some(false), Some(true));
    // An old list does not say which is loaded: the servers are asked, and the loaded one is it.
    assert_eq!(
        pick(list(None, None), small_on(), None),
        ("local/llama/small".to_owned(), true)
    );
    // A list that says it is believed, and nobody is asked again.
    assert_eq!(
        pick(small_on(), vec![], None),
        ("local/llama/small".to_owned(), false)
    );
    // The reader's own choice stands, loaded or not.
    assert_eq!(
        pick(list(None, None), small_on(), Some("local/strata/big")),
        ("local/strata/big".to_owned(), true)
    );
}
