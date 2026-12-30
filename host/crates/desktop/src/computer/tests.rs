//! The rules of `app_computer`, against a made-up PC.

use super::*;

#[derive(Default)]
struct Fake {
    windows: Mutex<Vec<WindowInfo>>,
    controls: Vec<Control>,
    /// The window on top wherever a test points.
    top: Mutex<Option<isize>>,
    busy: bool,
    secret: bool,
    did: Mutex<Vec<String>>,
    /// What the focused field holds; typing writes `arrives` there in place of the text.
    field: Mutex<Option<String>>,
    arrives: Option<&'static str>,
}

impl Fake {
    fn note(&self, s: String) -> bool {
        lock(&self.did).push(s);
        true
    }
}

impl Pc for Fake {
    fn windows(&self) -> Vec<WindowInfo> {
        lock(&self.windows).clone()
    }
    fn window(&self, id: isize) -> Option<WindowInfo> {
        lock(&self.windows).iter().find(|w| w.id == id).cloned()
    }
    fn window_at(&self, x: i32, y: i32) -> Option<WindowInfo> {
        match *lock(&self.top) {
            Some(id) => self.window(id),
            None => self.windows().into_iter().find(|w| w.rect.holds(x, y)),
        }
    }
    fn belongs(&self, id: isize, to: isize) -> bool {
        id == to
    }
    fn pointer(&self) -> (i32, i32) {
        (0, 0)
    }
    fn screen_at(&self, _: i32, _: i32) -> Rect {
        Rect {
            x: 0,
            y: 0,
            w: 3_136,
            h: 1_000,
        }
    }
    fn picture(&self, w: &WindowInfo) -> Option<image::RgbImage> {
        Some(image::RgbImage::new(w.rect.w as u32, w.rect.h as u32))
    }
    fn screen_picture(&self, r: Rect) -> Option<image::RgbImage> {
        Some(image::RgbImage::new(r.w as u32, r.h as u32))
    }
    fn controls(&self, _: isize, _: usize) -> Vec<Control> {
        self.controls.clone()
    }
    fn named_at(&self, _: i32, _: i32) -> String {
        String::new()
    }
    fn show_note(&self, _: &str) -> Box<dyn std::any::Any> {
        Box::new(())
    }
    fn person_idle_ms(&self) -> u32 {
        if self.busy {
            0
        } else {
            60_000
        }
    }
    fn focus(&self, _: isize) -> bool {
        true
    }
    fn in_front(&self, _: isize) -> bool {
        true
    }
    fn typing_a_secret(&self) -> bool {
        self.secret
    }
    fn click(&self, x: i32, y: i32, right: bool, times: u32) -> bool {
        self.note(format!("click {x},{y} right={right} x{times}"))
    }
    fn scroll(&self, x: i32, y: i32, lines: i32) -> bool {
        self.note(format!("scroll {x},{y} {lines}"))
    }
    fn field(&self) -> Option<Field> {
        lock(&self.field).clone().map(|text| Field {
            at: Rect::default(),
            text,
        })
    }
    fn type_text(&self, text: &str) -> bool {
        if let Some(field) = lock(&self.field).as_mut() {
            field.push_str(self.arrives.unwrap_or(text));
        }
        self.note(format!("type {text}"))
    }
    fn press(&self, keys: &[Key]) -> bool {
        self.note(format!("press {}", keys.len()))
    }
}

fn win(id: isize, app: &str, x: i32) -> WindowInfo {
    WindowInfo {
        id,
        title: format!("Window {id}"),
        app: app.into(),
        rect: Rect {
            x,
            y: 100,
            w: 800,
            h: 600,
        },
        ..Default::default()
    }
}

fn control(role: &'static str, name: &str, secret: bool, x: i32) -> Control {
    Control {
        role,
        name: name.into(),
        enabled: true,
        secret,
        rect: Rect {
            x,
            y: 200,
            w: 100,
            h: 20,
        },
    }
}

#[test]
fn a_chat_looks_then_acts_and_only_where_it_may() {
    let mut own = win(6, "helm", 0);
    own.own = true;
    let pc = Fake {
        windows: Mutex::new(vec![
            win(1, "notepad", 100),
            win(2, "brave", 0),
            win(3, "telegram", 0),
            win(4, "keepassxc", 0),
            own,
        ]),
        controls: vec![
            control("button", "Save", false, 150),
            control("text box", "Secret", true, 300),
            control("button", "Place order", false, 450),
        ],
        ..Default::default()
    };
    let looks = Looks::default();
    let call = |v: Value| {
        let a: Args = serde_json::from_value(v).unwrap();
        act(&pc, &looks, "c", &a, Duration::ZERO)
    };
    let refused = |v: Value, why: &str| {
        let err = call(v.clone()).unwrap_err();
        assert!(err.contains(why), "{v}: {err}");
        assert_eq!(lock(&pc.did).len(), 0, "{v}: nothing may be pressed");
    };
    // Looking works everywhere, and says where acting does not.
    let listed = call(json!({"action": "windows"})).unwrap();
    let only: Vec<bool> = listed["windows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|w| w["lookOnly"] == true)
        .collect();
    assert_eq!(only, [false, true, true, true, true]);
    refused(
        json!({"action": "click", "window": "1", "control": 1}),
        "Look at it first",
    );
    refused(json!({"action": "look", "window": "4"}), "no picture");
    refused(json!({"action": "look"}), "no picture");
    for id in ["1", "2", "3", "6"] {
        call(json!({"action": "look", "window": id})).unwrap();
    }
    for (v, why) in [
        (
            json!({"action": "click", "window": "2", "x": 1, "y": 1}),
            "browser tools",
        ),
        (
            json!({"action": "type", "window": "3", "text": "ok"}),
            "approvals",
        ),
        (
            json!({"action": "press", "window": "4", "keys": "Enter"}),
            "passwords",
        ),
        (
            json!({"action": "click", "window": "6", "x": 1, "y": 1}),
            "Approve card",
        ),
        (
            json!({"action": "click", "window": "9", "x": 1, "y": 1}),
            "has closed",
        ),
        (
            json!({"action": "click", "window": "1", "control": 2}),
            "password field",
        ),
        (
            json!({"action": "click", "window": "1", "control": 3}),
            "pays, orders",
        ),
        // The same button by its place, not its number.
        (
            json!({"action": "click", "window": "1", "x": 400, "y": 110}),
            "pays, orders",
        ),
        (
            json!({"action": "click", "window": "1", "control": 9}),
            "No control",
        ),
        (
            json!({"action": "click", "window": "1", "x": 900, "y": 1}),
            "outside",
        ),
        (
            json!({"action": "press", "window": "1", "keys": "Ctrl+Hello"}),
            "not a key",
        ),
        (
            json!({"action": "type", "window": "1", "text": ""}),
            "text is required",
        ),
        (json!({"action": "type", "text": "x"}), "window is required"),
        (json!({"action": "dance"}), "action is"),
    ] {
        refused(v, why);
    }
    // Covered by something else, then moved since the look.
    *lock(&pc.top) = Some(2);
    refused(
        json!({"action": "click", "window": "1", "control": 1}),
        "covers that spot",
    );
    *lock(&pc.top) = None;
    lock(&pc.windows)[0].rect.x = 140;
    refused(
        json!({"action": "click", "window": "1", "control": 1}),
        "moved or changed size",
    );
    lock(&pc.windows)[0].rect.x = 100;

    let out = call(json!({"action": "click", "window": "1", "control": 1})).unwrap();
    assert_eq!(
        out["seen"]["window"], "1",
        "an action answers with a new look"
    );
    call(json!({"action": "click", "window": "1", "x": 10, "y": 20, "button": "right"})).unwrap();
    call(json!({"action": "press", "window": "1", "keys": "Ctrl+Shift+S"})).unwrap();
    call(json!({"action": "type", "window": "1", "text": "hello"})).unwrap();
    lock(&pc.windows)[3].minimised = true;
    // A place in a picture of the whole screen, which was shrunk to half: the window there.
    call(json!({"action": "look"})).unwrap();
    call(json!({"action": "scroll", "x": 420, "y": 340})).unwrap();
    assert_eq!(
        *lock(&pc.did),
        [
            "click 200,210 right=false x1",
            "click 110,120 right=true x1",
            "press 3",
            "type hello",
            "scroll 840,680 3",
        ]
    );
}

#[test]
fn the_person_and_their_passwords_come_first() {
    for (busy, secret, why) in [
        (true, false, "The user is using"),
        (false, true, "password field"),
    ] {
        let pc = Fake {
            windows: Mutex::new(vec![win(1, "notepad", 0)]),
            busy,
            secret,
            ..Default::default()
        };
        let a: Args =
            serde_json::from_value(json!({"action": "type", "window": "1", "text": "x"})).unwrap();
        let err = act(&pc, &Looks::default(), "c", &a, Duration::ZERO).unwrap_err();
        assert!(err.contains(why), "{err}");
        assert!(lock(&pc.did).is_empty());
    }
}

#[test]
fn a_chat_is_told_when_the_field_does_not_read_back_what_it_typed() {
    for (arrives, warned) in [(None, false), (Some("typed    aaat "), true)] {
        let pc = Fake {
            windows: Mutex::new(vec![win(1, "notepad", 0)]),
            field: Mutex::new(Some("typed by a chat \r".into())),
            arrives,
            ..Default::default()
        };
        let a: Args = serde_json::from_value(
            json!({"action": "type", "window": "1", "text": "typed by a chat "}),
        )
        .unwrap();
        let out = act(&pc, &Looks::default(), "c", &a, Duration::ZERO).unwrap();
        assert_eq!(out["warning"].is_string(), warned, "{out}");
        if warned {
            assert!(out["warning"].as_str().unwrap().contains("aaat"));
        }
    }
    let field = |y, text: &str| Field {
        at: Rect {
            y,
            ..Default::default()
        },
        text: text.into(),
    };
    for (was, now, text, warned) in [
        ((0, ""), (0, "a\rb\r"), "a\nb\n", false),
        ((0, "old"), (0, "old"), "new", true),
        // Already there once: it has to be there twice now.
        ((0, "hi "), (0, "hi ho"), "hi", true),
        // Typed over a selection that held the same.
        ((0, "same"), (0, "same"), "same", false),
        // Enter sent it, or Tab went to the next field.
        ((0, ""), (0, ""), "send\n", false),
        ((0, ""), (40, "other"), "name\t", false),
    ] {
        let got = misread(Some(&field(was.0, was.1)), Some(&field(now.0, now.1)), text);
        assert_eq!(got.is_some(), warned, "{text:?}: {got:?}");
    }
}

/// The real PC, only looked at: run by hand, `cargo test -p helm-desktop -- --ignored`.
#[test]
#[ignore]
fn this_pc_can_be_looked_at() {
    let Some(pc) = this_pc() else { return };
    let list = pc.windows();
    println!("{:#?}", list.iter().map(window_json).collect::<Vec<_>>());
    let w = list.iter().find(|w| !w.minimised).unwrap();
    let t0 = std::time::Instant::now();
    let p = pc.picture(w).unwrap();
    let distinct: std::collections::HashSet<_> = p.pixels().step_by(997).collect();
    println!(
        "{}x{} {} colours {:?}",
        p.width(),
        p.height(),
        distinct.len(),
        t0.elapsed()
    );
    println!(
        "{} controls {:?}",
        pc.controls(w.id, 150).len(),
        t0.elapsed()
    );
}
