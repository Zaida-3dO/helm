//! `app_computer`: a chat uses a program on a PC the way a person does.
//!
//! - **Look first.** A click names a place in the last picture this chat took of that window, or
//!   a control from its list. A window that has moved or changed size since is looked at again
//!   before anything is pressed.
//! - **Only the window named.** Input goes nowhere unless that window is in front and nothing
//!   covers the spot, so a dialog that jumps up never takes a click meant for something else.
//! - **The person comes first.** While they use the mouse or keyboard Helm waits, and gives up
//!   rather than fight them for it.
//! - **Closed doors.** Helm's own windows (an Approve card is the user's answer), the programs
//!   approvals also arrive in, web browsers (their tools know which sites may be acted on),
//!   password managers and Windows' own sign-in, password fields, and a control that pays or
//!   orders.
//!
//! A picture comes back as a file to read, so any model that sees pictures can look at it, and
//! the controls come as text for one that does not.

use crate::{lock, this_pc, Control, Field, Key, Pc, Rect, WindowInfo};
use base64::Engine as _;
use helm_hosttools::{HostToolRegistry, ToolCtx, ToolError, ToolResult, ToolSpec};
use helm_ipc::{ApiError, OpCtx, OpRegistry, Services};
use helm_mcp::owner_step::{class_of, StepClass};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

pub const TOOL: &str = "app_computer";
/// The op behind the tool, asked on this PC or on another one of the household.
pub const OP: &str = "desktop_act";

/// The longest side of a picture: what a model reads without shrinking it again.
const PICTURE_SIDE: u32 = 1_568;
const PICTURE_BYTES: usize = 420 * 1024;
/// Controls listed with a look.
const MAX_CONTROLS: usize = 150;
/// Typed a key at a time, this much takes about twenty seconds, and a call for another PC is
/// given up after thirty.
const MAX_TEXT: usize = 500;
/// The person counts as away from the mouse and keyboard after this long, and Helm waits this
/// long for that.
const QUIET_MS: u32 = 1_500;
const WAIT_QUIET: Duration = Duration::from_secs(8);
/// How long a window gets to react before the picture that comes back with an action.
const SETTLE: Duration = Duration::from_millis(450);
/// Pictures are for reading right away: older ones are cleared when a new one is saved.
const KEEP_PICTURES: Duration = Duration::from_secs(24 * 60 * 60);

const BROWSERS: &[&str] = &[
    "brave", "chrome", "msedge", "firefox", "opera", "vivaldi", "arc", "chromium", "iexplore",
];
const APPROVALS: &[&str] = &["telegram"];
const SECRETS: &[&str] = &[
    "1password",
    "bitwarden",
    "keepass",
    "keepassxc",
    "lastpass",
    "dashlane",
    "consent",
    "credentialuibroker",
    "logonui",
    "lockapp",
];

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields, default)]
struct Args {
    action: String,
    window: Option<String>,
    x: Option<i32>,
    y: Option<i32>,
    control: Option<usize>,
    button: Option<String>,
    double: bool,
    text: Option<String>,
    keys: Option<String>,
    lines: Option<i32>,
}

/// What a chat last saw of a window: where it was, how much the picture shrank, and its controls.
#[derive(Clone)]
struct Look {
    rect: Rect,
    /// Screen pixels for each picture pixel.
    scale: f64,
    controls: Vec<Control>,
}

/// The last look of each chat at each window. Window 0 is the whole screen.
#[derive(Default)]
pub struct Looks(Mutex<HashMap<(String, isize), Look>>);

const LOOKS_KEPT: usize = 200;

fn listed(w: &WindowInfo, list: &[&str]) -> bool {
    list.contains(&w.app.as_str())
}

/// Whether a password manager or a Windows sign-in is on show somewhere.
pub(crate) fn secrets_open(pc: &dyn Pc) -> bool {
    pc.windows()
        .iter()
        .any(|w| !w.minimised && listed(w, SECRETS))
}

/// Why no chat may act in a window.
fn closed(w: &WindowInfo) -> Option<&'static str> {
    let is = |list| listed(w, list);
    if w.own {
        Some("Helm's own windows take no clicks from a chat, because an Approve card there is the user's answer. Looking is fine. To do something in Helm, find its tool with app_list_tools.")
    } else if is(APPROVALS) {
        Some("the user answers approvals in this program, so a chat does not act in it. To write to them, use app_telegram_send.")
    } else if is(BROWSERS) {
        Some("web pages are worked with the browser tools (browser_claim, found with app_mcp_tools), which know the sites chats may click on.")
    } else if is(SECRETS) {
        Some("this window holds passwords or a Windows sign-in, so a chat does not act in it.")
    } else {
        None
    }
}

fn window_json(w: &WindowInfo) -> Value {
    let mut v = json!({"window": w.id.to_string(), "title": w.title, "app": w.app});
    if w.minimised {
        v["minimised"] = json!(true);
    }
    if closed(w).is_some() {
        v["lookOnly"] = json!(true);
    }
    v
}

pub(crate) fn shrink(p: image::RgbImage) -> (image::RgbImage, f64) {
    let side = p.width().max(p.height());
    if side <= PICTURE_SIDE {
        return (p, 1.0);
    }
    let scale = f64::from(side) / f64::from(PICTURE_SIDE);
    let to = |n: u32| ((f64::from(n) / scale).round() as u32).max(1);
    let (w, h) = (to(p.width()), to(p.height()));
    let small = image::imageops::resize(&p, w, h, image::imageops::FilterType::Triangle);
    (small, scale)
}

/// The picture as a JPEG small enough to cross to another PC in one answer.
pub(crate) fn jpeg(p: &image::RgbImage) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    for quality in [82, 60, 35] {
        out.clear();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, quality)
            .encode_image(p)
            .map_err(|e| format!("The picture could not be made: {e}"))?;
        if out.len() <= PICTURE_BYTES {
            break;
        }
    }
    Ok(out)
}

fn window_named(pc: &dyn Pc, name: &str) -> Result<WindowInfo, String> {
    let id: isize = name
        .trim()
        .parse()
        .map_err(|_| "window is an id from action windows.".to_owned())?;
    pc.window(id)
        .ok_or_else(|| "That window has closed. List the open ones with action windows.".into())
}

/// Look at a window, or at the whole screen the pointer is on, and remember it for this chat.
fn look(pc: &dyn Pc, looks: &Looks, chat: &str, w: Option<&WindowInfo>) -> Result<Value, String> {
    let secret =
        "Passwords or a Windows sign-in are on show there, so a chat gets no picture of it.";
    let (rect, picture, controls) = match w {
        Some(w) if listed(w, SECRETS) => return Err(secret.into()),
        Some(w) if w.minimised => {
            return Err(
                "That window is minimised, so there is nothing to see. Use action show first."
                    .into(),
            )
        }
        Some(w) => (w.rect, pc.picture(w), pc.controls(w.id, MAX_CONTROLS)),
        None => {
            if secrets_open(pc) {
                return Err(format!("{secret} Look at one window instead."));
            }
            let (x, y) = pc.pointer();
            let r = pc.screen_at(x, y);
            (r, pc.screen_picture(r), Vec::new())
        }
    };
    let picture = picture.ok_or("Windows gave no picture of it. The screen may be locked.")?;
    let (picture, scale) = shrink(picture);
    let at = |r: &Rect| {
        let (x, y) = r.centre();
        [
            (f64::from(x - rect.x) / scale).round(),
            (f64::from(y - rect.y) / scale).round(),
        ]
    };
    let listed: Vec<Value> = controls
        .iter()
        .enumerate()
        .map(|(i, c)| {
            let mut v = json!({"control": i + 1, "is": c.role, "name": c.name, "at": at(&c.rect)});
            if !c.enabled {
                v["disabled"] = json!(true);
            }
            v
        })
        .collect();
    let data = base64::engine::general_purpose::STANDARD.encode(jpeg(&picture)?);
    let mut out = json!({
        "picture": {"width": picture.width(), "height": picture.height(), "data": data},
        "controls": listed,
    });
    if let Some(w) = w {
        out["seen"] = window_json(w);
    }
    let mut all = lock(&looks.0);
    if all.len() >= LOOKS_KEPT {
        all.clear();
    }
    all.insert(
        (chat.to_owned(), w.map_or(0, |w| w.id)),
        Look {
            rect,
            scale,
            controls,
        },
    );
    Ok(out)
}

/// Where on the screen a click goes, and the control there if the look listed one.
fn target(a: &Args, l: &Look) -> Result<((i32, i32), Option<Control>), String> {
    if let Some(n) = a.control {
        let c = n
            .checked_sub(1)
            .and_then(|i| l.controls.get(i))
            .ok_or("No control has that number in the last look at this window.")?;
        return Ok((c.rect.centre(), Some(c.clone())));
    }
    let (Some(x), Some(y)) = (a.x, a.y) else {
        return Err("Say where: x and y in the last picture, or a control's number.".into());
    };
    let to = |n: i32| (f64::from(n) * l.scale).round() as i32;
    let p = (l.rect.x + to(x), l.rect.y + to(y));
    if !l.rect.holds(p.0, p.1) {
        return Err("That spot is outside the picture.".into());
    }
    // The smallest control around the spot is the one a click there presses.
    let hit = l
        .controls
        .iter()
        .filter(|c| c.role != "text" && c.rect.holds(p.0, p.1))
        .min_by_key(|c| i64::from(c.rect.w) * i64::from(c.rect.h));
    Ok((p, hit.cloned()))
}

/// Why a chat leaves this control alone.
fn never(c: &Control) -> Option<&'static str> {
    match class_of(&c.name, c.role, None, false) {
        StepClass::Never => Some("this one pays, orders or closes an account, which is always the user's own step. Leave it ready for them and say so."),
        _ if c.secret => Some("this is a password field, which stays with the user."),
        _ => None,
    }
}

/// The keys of a shortcut such as `Ctrl+Shift+S`.
fn keys(s: &str) -> Result<Vec<Key>, String> {
    let parts: Vec<&str> = s.split('+').map(str::trim).collect();
    let mut out = Vec::new();
    for p in &parts {
        let name = p.to_ascii_lowercase();
        let plain = |vk: u16| Key {
            vk,
            extended: false,
        };
        let grey = |vk: u16| Key { vk, extended: true };
        let one = name.chars().next().filter(|_| name.chars().count() == 1);
        let key = match (name.as_str(), one) {
            ("ctrl" | "control", _) => plain(0x11),
            ("shift", _) => plain(0x10),
            ("alt", _) => plain(0x12),
            ("win" | "windows" | "super", _) => grey(0x5b),
            ("enter" | "return", _) => plain(0x0d),
            ("tab", _) => plain(0x09),
            ("esc" | "escape", _) => plain(0x1b),
            ("space", _) => plain(0x20),
            ("backspace", _) => plain(0x08),
            ("delete" | "del", _) => grey(0x2e),
            ("insert" | "ins", _) => grey(0x2d),
            ("home", _) => grey(0x24),
            ("end", _) => grey(0x23),
            ("pageup" | "pgup", _) => grey(0x21),
            ("pagedown" | "pgdn", _) => grey(0x22),
            ("left", _) => grey(0x25),
            ("up", _) => grey(0x26),
            ("right", _) => grey(0x27),
            ("down", _) => grey(0x28),
            (_, Some(c)) if c.is_ascii_alphanumeric() => {
                plain(u16::from(c.to_ascii_uppercase() as u8))
            }
            (f, _) => match f.strip_prefix('f').and_then(|n| n.parse::<u16>().ok()) {
                Some(n @ 1..=24) => plain(0x6f + n),
                _ => return Err(format!("\"{p}\" is not a key: write keys like Enter, Ctrl+S or Alt+F4, and use action type for text.")),
            },
        };
        out.push(key);
    }
    if out.len() > 4 {
        return Err("A shortcut has at most four keys.".into());
    }
    Ok(out)
}

/// Wait until the person has let go of the mouse and keyboard.
fn quiet(pc: &dyn Pc, wait: Duration) -> Result<(), String> {
    let t0 = std::time::Instant::now();
    while pc.person_idle_ms() < QUIET_MS {
        if t0.elapsed() >= wait {
            return Err("The user is using the mouse or keyboard, so nothing was pressed. Try again in a little while.".into());
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    Ok(())
}

/// What to tell the chat when the field typed into does not read back the text.
fn misread(before: Option<&Field>, after: Option<&Field>, text: &str) -> Option<String> {
    // Programs keep line ends and spaces in their own ways.
    let plain = |s: &str| {
        s.replace("\r\n", "\n")
            .replace('\r', "\n")
            .replace('\u{a0}', " ")
    };
    let (before, after) = (before?, after?);
    // Enter and Tab may have gone on to another field.
    if text.contains(['\n', '\t']) && before.at != after.at {
        return None;
    }
    let (was, now, typed) = (plain(&before.text), plain(&after.text), plain(text));
    let wanted = typed.trim_end_matches('\n');
    let arrived = wanted.is_empty()
        || now.matches(wanted).count() > was.matches(wanted).count()
        || now.trim_end_matches('\n') == wanted
        // Enter sent it off and left the field empty.
        || (typed.contains('\n') && now.trim().is_empty());
    if arrived {
        return None;
    }
    let same = was
        .chars()
        .zip(now.chars())
        .take_while(|(a, b)| a == b)
        .count();
    let there: String = now
        .chars()
        .skip(same.saturating_sub(20))
        .take((wanted.chars().count() + 60).min(300))
        .collect();
    Some(format!("The field does not read back what was typed, so check it before going on. Where it changed, it holds: {there:?}"))
}

/// Only one chat has the mouse and keyboard at a time.
static HANDS: Mutex<()> = Mutex::new(());

fn act(pc: &dyn Pc, looks: &Looks, chat: &str, a: &Args, wait: Duration) -> Result<Value, String> {
    let named = a
        .window
        .as_deref()
        .map(|w| window_named(pc, w))
        .transpose()?;
    match a.action.as_str() {
        "windows" => {
            let list: Vec<Value> = pc.windows().iter().map(window_json).collect();
            return Ok(json!({ "windows": list }));
        }
        "look" => return look(pc, looks, chat, named.as_ref()),
        "show" | "click" | "type" | "press" | "scroll" => {}
        _ => {
            return Err("action is windows, look, show, click, type, press or scroll.".into());
        }
    }
    let last = lock(&looks.0)
        .get(&(chat.to_owned(), named.as_ref().map_or(0, |w| w.id)))
        .cloned();
    let placed = matches!(a.action.as_str(), "click" | "scroll") || a.control.is_some();
    // A place named in a picture of the whole screen belongs to whatever window is there.
    let (spot, w) = if placed {
        let l =
            last.ok_or("Look at it first with action look: a place is named in the last picture.")?;
        if named
            .as_ref()
            .is_some_and(|w| w.minimised || w.rect != l.rect)
        {
            return Err(
                "The window has moved or changed size since you looked. Look again.".into(),
            );
        }
        let (p, control) = target(a, &l)?;
        if let Some(why) = control.as_ref().and_then(never) {
            return Err(format!("Nothing was pressed: {why}"));
        }
        let w = match named {
            Some(w) => w,
            None => pc.window_at(p.0, p.1).ok_or("There is no window there.")?,
        };
        (Some(p), w)
    } else {
        let w = named.ok_or("window is required: an id from action windows.")?;
        (None, w)
    };
    // Bringing a window to the front presses nothing in it.
    if let Some(why) = closed(&w).filter(|_| a.action != "show") {
        return Err(format!("Nothing was pressed: {why}"));
    }
    // Checked before the mouse moves, so a call that cannot work changes nothing.
    let text = a.text.as_deref().unwrap_or("");
    if a.action == "type" && (text.is_empty() || text.chars().count() > MAX_TEXT) {
        return Err(format!(
            "text is required, at most {MAX_TEXT} characters: type a longer one in parts."
        ));
    }
    let combo = match a.action.as_str() {
        "press" => Some(keys(a.keys.as_deref().unwrap_or(""))?),
        _ => None,
    };
    let _hands = lock(&HANDS);
    quiet(pc, wait)?;
    if !pc.focus(w.id) {
        return Err("Windows would not bring that window to the front, so nothing was pressed. It may be running as administrator.".into());
    }
    if let Some((x, y)) = spot {
        if !pc
            .window_at(x, y)
            .is_some_and(|top| top.id == w.id || pc.belongs(top.id, w.id))
        {
            return Err("Something else covers that spot now. Look again.".into());
        }
    }
    // The field before and after typing, to check what arrived.
    let mut before = None;
    let done = match a.action.as_str() {
        "show" => true,
        "click" => {
            let (x, y) = spot.unwrap_or_default();
            pc.click(
                x,
                y,
                a.button.as_deref() == Some("right"),
                1 + u32::from(a.double),
            )
        }
        "scroll" => {
            let (x, y) = spot.unwrap_or_default();
            pc.scroll(x, y, a.lines.unwrap_or(3).clamp(-50, 50))
        }
        "press" => pc.press(&combo.unwrap_or_default()),
        _ => {
            if let Some((x, y)) = spot {
                pc.click(x, y, false, 1);
                std::thread::sleep(Duration::from_millis(120));
            }
            if pc.typing_a_secret() {
                return Err("Nothing was typed: the keyboard is in a password field, which stays with the user.".into());
            }
            if !pc.in_front(w.id) {
                return Err(
                    "Another window came to the front, so nothing was typed. Look again.".into(),
                );
            }
            before = pc.field();
            pc.type_text(text)
        }
    };
    if !done {
        if a.action == "type" && !pc.in_front(w.id) {
            return Err("Another program came to the front while typing, so the rest was not typed. Look at the window before going on.".into());
        }
        return Err("Windows did not take the input. The window may be running as administrator, or the screen is locked.".into());
    }
    std::thread::sleep(SETTLE);
    let check = || misread(before.as_ref(), pc.field().as_ref(), text);
    let wrong = before.is_some().then(check).flatten().and_then(|_| {
        // A slow program may still be writing.
        std::thread::sleep(SETTLE);
        check()
    });
    // What it did is best seen: the same window, or what took its place.
    let after = pc.window(w.id).filter(|w| !w.minimised);
    let mut out = look(pc, looks, chat, after.as_ref())
        .unwrap_or_else(|e| json!({"note": format!("It was done, but there is no picture: {e}")}));
    if after.is_none() {
        out["note"] = json!("It was done, and the window has closed. This is the whole screen.");
    }
    if let Some(wrong) = wrong {
        out["warning"] = json!(wrong);
    }
    Ok(out)
}

/// `desktop_act`: `{chatId, ...}`, everything else as the tool takes it.
fn desktop_act(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    let bad = |m: String| ApiError::new("refused", m);
    let pc = this_pc().ok_or_else(|| bad("This PC does not run Windows.".into()))?;
    let looks = ctx
        .services
        .get::<Looks>()
        .ok_or_else(|| bad("The screen is not available here.".into()))?;
    let mut args = args;
    let chat = args
        .as_object_mut()
        .and_then(|o| o.remove("chatId"))
        .and_then(|v| v.as_str().map(str::to_owned))
        .ok_or_else(|| ApiError::bad_args("chatId is required."))?;
    let a: Args = serde_json::from_value(args).map_err(|e| ApiError::bad_args(e.to_string()))?;
    act(pc, &looks, &chat, &a, WAIT_QUIET).map_err(bad)
}

/// Save the picture a call brought back, and name its file instead.
fn keep_picture(out: &mut Value) -> Result<(), String> {
    let Some(data) = out["picture"]["data"].as_str() else {
        return Ok(());
    };
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(data)
        .map_err(|_| "The picture arrived damaged.")?;
    let dir: PathBuf = std::env::temp_dir().join("helm-screen");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    for old in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
        let age = old.metadata().and_then(|m| m.modified()).ok();
        if age.and_then(|t| t.elapsed().ok()) > Some(KEEP_PICTURES) {
            let _ = std::fs::remove_file(old.path());
        }
    }
    let path = dir.join(format!("{}.jpg", uuid::Uuid::new_v4()));
    std::fs::write(&path, bytes).map_err(|e| e.to_string())?;
    out["picture"] = json!({
        "file": path.to_string_lossy(),
        "width": out["picture"]["width"],
        "height": out["picture"]["height"],
    });
    Ok(())
}

async fn computer(ctx: ToolCtx, a: Value) -> ToolResult {
    let mut args = a;
    let pc = args
        .as_object_mut()
        .and_then(|o| o.remove("pc"))
        .and_then(|v| v.as_str().map(|s| s.trim().to_owned()))
        .filter(|s| !s.is_empty());
    args["chatId"] = json!(ctx.caller_chat_id);
    // The PC the person last typed to this chat from is the one they are at. A phone is not a PC,
    // and neither is a schedule: those leave the chat's own.
    let there = match pc.as_deref() {
        Some("here") => Value::Null,
        Some(name) => json!({ "name": name }),
        None => ctx
            .op("devices_typed_on", json!({"chatId": ctx.caller_chat_id}))
            .await
            .unwrap_or(Value::Null),
    };
    let far = if there.is_null() {
        Value::Null
    } else {
        let mut ask = json!({"name": there["name"], "args": args});
        if there["deviceUid"].is_string() {
            ask["device"] = there["deviceUid"].clone();
        }
        ctx.op("devices_computer", ask).await?
    };
    let here = far.is_null();
    let mut out = if here { ctx.op(OP, args).await? } else { far };
    keep_picture(&mut out).map_err(ToolError::refused)?;
    if let Some(name) = there["name"].as_str().filter(|_| !here) {
        out["pc"] = json!(name);
    }
    Ok(out)
}

/// What the op needs shared: call once when the host starts.
pub fn register_services(services: &mut Services) {
    services.insert(std::sync::Arc::new(Looks::default()));
    services.insert(std::sync::Arc::new(crate::point::Pointing::default()));
}

pub fn register_ops(reg: &mut OpRegistry) {
    reg.blocking(OP, helm_ipc::OpClass::Blocking, desktop_act);
    crate::point::register_ops(reg);
}

pub fn register_host_tools(r: &mut HostToolRegistry) {
    r.async_tool(
        ToolSpec::write(
            TOOL,
            "See and use the programs open on a Windows PC, for work no other tool reaches. action windows lists the open windows; look takes a picture of one (picture.file: open it with Read) and lists its buttons and fields; click, type, press and scroll act in it, and show brings it to the front. Each action answers with a new look. Web pages go through the browser tools instead, and a program with files or a command line is better worked through those.",
            json!({
                "type": "object",
                "properties": {
                    "action": {"type": "string", "enum": ["windows", "look", "show", "click", "type", "press", "scroll"]},
                    "window": {"type": "string", "description": "A window's id from action windows. look without it shows the whole screen."},
                    "control": {"type": "integer", "minimum": 1, "description": "click, type, scroll: a control's number from the last look, surer than x and y."},
                    "x": {"type": "integer", "minimum": 0, "description": "A place in the last picture, in its own pixels."},
                    "y": {"type": "integer", "minimum": 0},
                    "button": {"type": "string", "enum": ["left", "right"]},
                    "double": {"type": "boolean"},
                    "text": {"type": "string", "maxLength": MAX_TEXT, "description": "type: the text; type a longer one in parts. With control, that field is clicked first."},
                    "keys": {"type": "string", "description": "press: Enter, Ctrl+S, Alt+F4."},
                    "lines": {"type": "integer", "description": "scroll: down when positive, up when negative (default 3)."},
                    "pc": {"type": "string", "description": "Another PC of the household by name, or here for the one this chat runs on. Left out: the PC the user last wrote to you from."}
                },
                "required": ["action"],
                "additionalProperties": false
            }),
        )
        // Room to wait for the user to let go, and then to type.
        .timeout_ms(150_000),
        computer,
    );
}

#[cfg(test)]
mod tests;
