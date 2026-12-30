//! The desktop pet's window: a small transparent always-on-top window that shows the same page as
//! the main window with `?window=pet`, so the renderer draws a creature instead of the app.
//!
//! The `desktopPet` preference decides everything: `sync_pet` shows nothing, this window, or (on
//! Windows, when the pet is set to walk around) the `petworld` one instead, on every change and
//! once at start-up. A second companion makes the window twice as wide. The pet may also be the
//! user's own pictures, read from `pets/<name>` in the profile folder. The window may call only
//! the few ops listed in `allow_ops`, and it gets only the events its page draws from (the
//! attention summary, finished replies, chat records and preferences). Its position is the user's:
//! the page reports where the window was dragged and the host stores it, clamped to a visible
//! monitor whenever the window is made again.

use crate::petworld;
use crate::shell::{
    guard_permissions, show_without_activating, watch_process_failures, BROWSER_ARGS,
};
use base64::Engine;
use helm_core::db::Database;
use helm_core::lifecycle::Shell;
use helm_core::prefs;
use helm_core::profile::Profile;
use helm_ipc::authority::main_window_may_navigate;
use helm_ipc::{
    ApiError, AppEvent, Dispatcher, EventSink, OpClass, OpCtx, OpRegistry, EVENT_CHANNEL,
};
use serde_json::{json, Map, Value};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use tauri::{AppHandle, Emitter, Manager, WebviewUrl, WebviewWindowBuilder};

pub const PET_WINDOW: &str = "pet";

/// The window's size in logical pixels: room for the largest creature and its speech bubble.
/// The width is for one companion.
const WIDTH: f64 = 168.0;
const HEIGHT: f64 = 196.0;
/// The gap to the screen edges when the pet has no saved place.
const MARGIN: f64 = 24.0;

/// The events the pet's page draws from. Chat streaming and everything else stays in the main
/// window.
const FORWARDED: &[&str] = &["attention", "completion", "chat", "preferences"];

/// What making the window needs, set once at start-up.
struct Config {
    data_dir: PathBuf,
    debug: bool,
}

static CONFIG: OnceLock<Config> = OnceLock::new();
static APP: OnceLock<AppHandle> = OnceLock::new();
/// One window change at a time: two quick preference changes must not both make the window.
static SYNC: Mutex<()> = Mutex::new(());

// --- pure helpers -------------------------------------------------------------------------------

/// A rectangle on the desktop in physical pixels: x, y, width, height.
type Area = (i32, i32, i32, i32);

/// Whether the preference asks for the pet.
pub fn wants_pet(pet: &Value) -> bool {
    pet.get("enabled").and_then(Value::as_bool) == Some(true)
}

/// What the preference puts on the desktop.
#[derive(Debug, PartialEq, Eq)]
enum Show {
    Nothing,
    Window,
    Walking,
}

fn shows(pet: &Value, can_walk: bool) -> Show {
    if !wants_pet(pet) {
        Show::Nothing
    } else if can_walk && pet.get("roams").and_then(Value::as_bool) == Some(true) {
        Show::Walking
    } else {
        Show::Window
    }
}

/// How many companions sit in the window: one, or two.
fn companions(pet: &Value) -> u32 {
    1 + u32::from(pet.get("second").is_some_and(Value::is_string))
}

fn width(companions: u32) -> f64 {
    WIDTH * f64::from(companions)
}

/// The window's saved top-left corner.
pub fn saved_position(pet: &Value) -> Option<(i32, i32)> {
    let p = pet.get("position")?;
    let coord = |name: &str| i32::try_from(p.get(name)?.as_i64()?).ok();
    Some((coord("x")?, coord("y")?))
}

/// Where the window goes: the saved corner kept fully inside the screen it was on, or, when that
/// screen is gone (or nothing is saved), the bottom-right of the primary work area with `margin`
/// to the edges. `areas` are the monitors' work areas.
fn place(
    saved: Option<(i32, i32)>,
    size: (i32, i32),
    margin: i32,
    areas: &[Area],
    primary: usize,
) -> (i32, i32) {
    let Some(&home) = areas.get(primary).or(areas.first()) else {
        return saved.unwrap_or((0, 0));
    };
    let keep = |(ax, ay, aw, ah): Area, (x, y): (i32, i32)| {
        (
            x.clamp(ax, (ax + aw - size.0).max(ax)),
            y.clamp(ay, (ay + ah - size.1).max(ay)),
        )
    };
    if let Some((x, y)) = saved {
        let (cx, cy) = (x + size.0 / 2, y + size.1 / 2);
        let on = areas
            .iter()
            .find(|&&(ax, ay, aw, ah)| cx >= ax && cx < ax + aw && cy >= ay && cy < ay + ah);
        if let Some(&area) = on {
            return keep(area, (x, y));
        }
    }
    keep(
        home,
        (
            home.0 + home.2 - size.0 - margin,
            home.1 + home.3 - size.1 - margin,
        ),
    )
}

/// The stored preference with `change` applied to its fields (a missing one starts empty).
fn changed_pref(stored: Option<Value>, change: impl FnOnce(&mut Map<String, Value>)) -> Value {
    let mut fields = match stored {
        Some(Value::Object(o)) => o,
        _ => Map::new(),
    };
    change(&mut fields);
    Value::Object(fields)
}

// --- the user's own pets ------------------------------------------------------------------------

/// Bounds on what is read from the profile's `pets` folder.
const PICTURE_MAX: u64 = 2 * 1024 * 1024;
const SIDE_MAX: u32 = 1024;
const PETS_MAX: usize = 40;
const POSES: [&str; 6] = [
    "idle",
    "working",
    "waiting",
    "celebrate",
    "failed",
    "sleeping",
];

/// The type and pixel size a picture's first bytes claim: PNG, GIF or WebP, else nothing.
fn sniff(b: &[u8]) -> Option<(&'static str, u32, u32)> {
    let le = |at: usize, n: usize| {
        b.get(at..at + n)
            .map(|s| s.iter().rev().fold(0u32, |v, &x| (v << 8) | u32::from(x)))
    };
    if b.starts_with(b"\x89PNG\r\n\x1a\n") && b.get(12..16)? == b"IHDR" {
        let be = |at: usize| Some(u32::from_be_bytes(b.get(at..at + 4)?.try_into().ok()?));
        return Some(("image/png", be(16)?, be(20)?));
    }
    if b.starts_with(b"GIF87a") || b.starts_with(b"GIF89a") {
        return Some(("image/gif", le(6, 2)?, le(8, 2)?));
    }
    if !(b.starts_with(b"RIFF") && b.get(8..12)? == b"WEBP") {
        return None;
    }
    let (w, h) = match b.get(12..16)? {
        b"VP8X" => (le(24, 3)? + 1, le(27, 3)? + 1),
        b"VP8L" => {
            let bits = le(21, 4)?;
            ((bits & 0x3fff) + 1, ((bits >> 14) & 0x3fff) + 1)
        }
        b"VP8 " => (le(26, 2)? & 0x3fff, le(28, 2)? & 0x3fff),
        _ => return None,
    };
    Some(("image/webp", w, h))
}

/// One picture as a data address, when it is an ordinary file (no link) of a bounded size that
/// really is a picture.
fn picture(path: &Path) -> Option<String> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    if !meta.is_file() || meta.len() > PICTURE_MAX {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    let (mime, w, h) = sniff(&bytes)?;
    if bytes.len() as u64 > PICTURE_MAX || !(1..=SIDE_MAX).contains(&w.max(h)) {
        return None;
    }
    let data = base64::engine::general_purpose::STANDARD.encode(bytes);
    Some(format!("data:{mime};base64,{data}"))
}

/// The pictures of the pet in `root/<name>`, or nothing when the name is not a plain folder name
/// or there is no usable `idle.png`.
fn custom_pictures(root: &Path, name: &str) -> Option<Map<String, Value>> {
    if !prefs::custom_pet_name(name) {
        return None;
    }
    let dir = root.join(name);
    if !std::fs::symlink_metadata(&dir).ok()?.is_dir() {
        return None;
    }
    let idle = picture(&dir.join("idle.png")).filter(|p| p.starts_with("data:image/png"))?;
    let mut all = Map::new();
    all.insert("idle".into(), idle.into());
    for pose in &POSES[1..] {
        let found = ["png", "gif", "webp"]
            .iter()
            .find_map(|ext| picture(&dir.join(format!("{pose}.{ext}"))));
        if let Some(found) = found {
            all.insert((*pose).into(), found.into());
        }
    }
    Some(all)
}

/// The usable pets under `root`, by name; a folder that is not one is left out.
fn custom_names(root: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(root) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .filter_map(|e| e.ok()?.file_name().into_string().ok())
        .filter(|n| prefs::custom_pet_name(n))
        .filter(|n| {
            let dir = root.join(n);
            std::fs::symlink_metadata(&dir).is_ok_and(|m| m.is_dir())
                && picture(&dir.join("idle.png")).is_some_and(|p| p.starts_with("data:image/png"))
        })
        .collect();
    names.sort_by_key(|n| n.to_lowercase());
    names.truncate(PETS_MAX);
    names
}

fn pets_dir(ctx: &OpCtx) -> Result<PathBuf, ApiError> {
    Ok(ctx.services.need::<Profile>()?.path("pets"))
}

fn pet_custom_list(ctx: &OpCtx, _args: Value) -> Result<Value, ApiError> {
    Ok(json!({ "names": custom_names(&pets_dir(ctx)?) }))
}

/// `{name}`: the pet's pictures by pose, or null when there is no such pet.
fn pet_custom(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    let name = args
        .get("name")
        .and_then(Value::as_str)
        .ok_or_else(|| ApiError::bad_args("name must be a pet's folder name"))?;
    Ok(custom_pictures(&pets_dir(ctx)?, name).map_or(Value::Null, Value::Object))
}

// --- the window ---------------------------------------------------------------------------------

fn rect(r: &tauri::PhysicalRect<i32, u32>) -> Area {
    (
        r.position.x,
        r.position.y,
        r.size.width as i32,
        r.size.height as i32,
    )
}

/// The monitors' work areas and which one is the primary.
fn desktop(app: &AppHandle) -> (Vec<Area>, usize) {
    let areas: Vec<Area> = app
        .available_monitors()
        .unwrap_or_default()
        .iter()
        .map(|m| rect(m.work_area()))
        .collect();
    let primary = app
        .primary_monitor()
        .ok()
        .flatten()
        .map(|m| rect(m.work_area()))
        .and_then(|p| areas.iter().position(|a| *a == p))
        .unwrap_or(0);
    (areas, primary)
}

/// The pet's page failed (WebView2 reported a failed process). The same loop guard as the main
/// window's decides; the pet never asks the user anything, so where the main window would offer a
/// reload, the pet is closed until the next start or the next change to its preference.
fn on_failed(app: &AppHandle, kind: i32) {
    use helm_shell::uiwatch::{CrashGuard, Failure, Recovery};
    static GUARD: Mutex<Option<CrashGuard>> = Mutex::new(None);
    let failure = Failure::from_kind(kind);
    let recovery = GUARD
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .get_or_insert_with(CrashGuard::new)
        .on_failure(std::time::Instant::now(), failure);
    log::warn!("the desktop pet's page reported {failure:?}; {recovery:?}");
    let app = app.clone();
    // Off the web view's own event: closing and making a window both wait on its thread.
    std::thread::spawn(move || {
        let Some(window) = app.get_webview_window(PET_WINDOW) else {
            return;
        };
        match recovery {
            Recovery::Ignore => {}
            Recovery::Reload => {
                let _ = window.reload();
            }
            Recovery::Rebuild | Recovery::Offer => {
                let at = window.outer_position().ok().map(|p| (p.x, p.y));
                let wide = match (window.inner_size(), window.scale_factor()) {
                    (Ok(s), Ok(f)) if f64::from(s.width) / f > WIDTH * 1.5 => 2,
                    _ => 1,
                };
                let _one_at_a_time = SYNC.lock().unwrap_or_else(|p| p.into_inner());
                let _ = window.destroy();
                if recovery == Recovery::Rebuild {
                    // The old window's label is free a moment after it is destroyed.
                    std::thread::sleep(std::time::Duration::from_millis(300));
                    if let Err(e) = build(&app, at, wide) {
                        log::warn!("the desktop pet window could not be made again: {e}");
                    }
                }
            }
        }
    });
}

fn build(app: &AppHandle, saved: Option<(i32, i32)>, companions: u32) -> tauri::Result<()> {
    let Some(config) = CONFIG.get() else {
        return Ok(());
    };
    let debug = config.debug;
    // Hidden until the page has drawn its first frame and says `pet_ready`.
    let window = WebviewWindowBuilder::new(
        app,
        PET_WINDOW,
        WebviewUrl::App("index.html?window=pet".into()),
    )
    .title("Helm pet")
    .inner_size(width(companions), HEIGHT)
    .transparent(true)
    .decorations(false)
    .always_on_top(true)
    .skip_taskbar(true)
    .focused(false)
    .resizable(false)
    .shadow(false)
    .visible(false)
    // The same data folder and browser switches as the main window, so both share one web view
    // environment.
    .data_directory(config.data_dir.clone())
    .additional_browser_args(BROWSER_ARGS)
    .on_navigation(move |url| main_window_may_navigate(url.as_str(), debug))
    .on_new_window(|_url, _features| tauri::webview::NewWindowResponse::Deny)
    .build()?;
    // The pet never dictates, so it gets no microphone.
    guard_permissions(&window, debug, false);
    watch_process_failures(&window, on_failed);
    let scale = window.scale_factor().unwrap_or(1.0);
    let (areas, primary) = desktop(app);
    let size = (
        (width(companions) * scale).round() as i32,
        (HEIGHT * scale).round() as i32,
    );
    let (x, y) = place(
        saved,
        size,
        (MARGIN * scale).round() as i32,
        &areas,
        primary,
    );
    let _ = window.set_position(tauri::PhysicalPosition::new(x, y));
    Ok(())
}

/// Close a window and wait for its label to be free again. Never call it on the main thread.
pub(crate) fn close(app: &AppHandle, label: &str) {
    let Some(window) = app.get_webview_window(label) else {
        return;
    };
    let _ = window.destroy();
    for _ in 0..100 {
        if app.get_webview_window(label).is_none() {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

/// Widen or narrow the window for the number of companions. The right edge stays put, so the
/// first companion does not move.
fn fit(app: &AppHandle, window: &tauri::WebviewWindow, companions: u32) {
    let (Ok(now), Ok(scale), Ok(at)) = (
        window.inner_size(),
        window.scale_factor(),
        window.outer_position(),
    ) else {
        return;
    };
    let size = (
        (width(companions) * scale).round() as i32,
        (HEIGHT * scale).round() as i32,
    );
    let grown = size.0 - now.width as i32;
    if grown.abs() <= 2 {
        return;
    }
    let (areas, primary) = desktop(app);
    let margin = (MARGIN * scale).round() as i32;
    let (x, y) = place(Some((at.x - grown, at.y)), size, margin, &areas, primary);
    let _ = window.set_size(tauri::LogicalSize::new(width(companions), HEIGHT));
    let _ = window.set_position(tauri::PhysicalPosition::new(x, y));
}

/// Make the desktop match the preference: nothing, the pet's window, or the walking pet. What
/// already matches is left alone (a position-only change never moves the window).
pub fn sync_pet(app: &AppHandle, pet: &Value) {
    let Some(config) = CONFIG.get() else { return };
    // A test run in the background window never opens a second, visible window.
    if crate::shell::test_background(config.debug) {
        return;
    }
    let _one_at_a_time = SYNC.lock().unwrap_or_else(|p| p.into_inner());
    match shows(pet, cfg!(windows)) {
        Show::Nothing => {
            petworld::stop(app);
            close(app, PET_WINDOW);
        }
        Show::Walking => {
            close(app, PET_WINDOW);
            petworld::start(app, config.data_dir.clone(), config.debug);
        }
        Show::Window => {
            petworld::stop(app);
            match app.get_webview_window(PET_WINDOW) {
                Some(window) => fit(app, &window, companions(pet)),
                None => {
                    if let Err(e) = build(app, saved_position(pet), companions(pet)) {
                        log::warn!("the desktop pet window could not be made: {e}");
                    }
                }
            }
        }
    }
}

/// Read the preference once and show the pet if it is on. Called from setup.
pub fn start(app: &AppHandle, db: &Database, data_dir: PathBuf, debug: bool) {
    let _ = CONFIG.set(Config { data_dir, debug });
    let _ = APP.set(app.clone());
    let pet = db
        .snapshot(|tx| Ok::<_, prefs::PrefError>(prefs::read(tx, "desktopPet")))
        .ok()
        .flatten();
    if let Some(pet) = pet.filter(wants_pet) {
        let app = app.clone();
        // Making a window waits on the event loop, which setup is still inside.
        std::thread::spawn(move || sync_pet(&app, &pet));
    }
}

/// Every event on its way out also reaches the pet's page when it has one, and a change to the
/// `desktopPet` preference shows or closes the pet.
pub struct PetEvents {
    inner: Arc<dyn EventSink>,
    app: AppHandle,
}

impl PetEvents {
    pub fn wrap(inner: Arc<dyn EventSink>, app: AppHandle) -> Arc<dyn EventSink> {
        Arc::new(Self { inner, app })
    }
}

impl EventSink for PetEvents {
    fn emit(&self, event: AppEvent) {
        if FORWARDED.contains(&event.kind.as_str()) {
            for label in [PET_WINDOW, petworld::LABEL] {
                if self.app.get_webview_window(label).is_some() {
                    let _ = self.app.emit_to(label, EVENT_CHANNEL, event.to_value());
                }
            }
        }
        if event.kind == "preferences" {
            let pet = event
                .fields
                .get("changed")
                .and_then(|c| c.get("desktopPet"));
            if let Some(pet) = pet {
                let (app, pet) = (self.app.clone(), pet.clone());
                std::thread::spawn(move || sync_pet(&app, &pet));
            }
        }
        self.inner.emit(event);
    }
}

// --- ops the pet's page may call ------------------------------------------------------------------

/// The only ops the pet's window may call: the attention summary and preference reads its page
/// draws from, the user's own pictures, and its own four.
pub fn allow_ops(dispatcher: &mut Dispatcher) {
    dispatcher.allow_window_ops(
        PET_WINDOW,
        &[
            "attention_get",
            "preference_get",
            "pet_custom",
            "pet_ready",
            "pet_moved",
            "pet_open",
            "pet_hide",
        ],
    );
}

pub fn register_ops(reg: &mut OpRegistry) {
    reg.blocking("pet_ready", OpClass::Blocking, pet_ready)
        .blocking("pet_moved", OpClass::Blocking, pet_moved)
        .blocking("pet_open", OpClass::Blocking, pet_open)
        .blocking("pet_hide", OpClass::Blocking, pet_hide)
        .blocking("pet_custom", OpClass::Blocking, pet_custom)
        .blocking("pet_custom_list", OpClass::Blocking, pet_custom_list)
        .blocking("intro_allowed", OpClass::Blocking, intro_allowed);
}

/// Store a change to the pet's preference and tell the windows.
fn update(ctx: &OpCtx, change: impl FnOnce(&mut Map<String, Value>)) -> Result<Value, ApiError> {
    let db = ctx.services.need::<Database>()?;
    let pet = db
        .write(|tx| {
            let pet = changed_pref(prefs::read(tx, "desktopPet"), change);
            prefs::set(tx, prefs::DESKTOP_PET, &pet)?;
            Ok::<_, prefs::PrefError>(pet)
        })
        .map_err(|e| ApiError::internal(e.to_string()))?;
    ctx.events
        .emit(AppEvent::new("preferences").with("changed", json!({ "desktopPet": pet })));
    Ok(Value::Null)
}

/// The page drew its first frame: show the window, without taking focus.
fn pet_ready(_ctx: &OpCtx, _args: Value) -> Result<Value, ApiError> {
    if let Some(app) = APP.get() {
        if let Some(window) = app.get_webview_window(PET_WINDOW) {
            let shown = window.clone();
            let _ = app.run_on_main_thread(move || show_without_activating(&shown));
        }
    }
    Ok(Value::Null)
}

/// `{x, y}`: where the user dragged the window (the page throttles these).
fn pet_moved(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    let coord = |name: &str| {
        args.get(name)
            .and_then(Value::as_i64)
            .filter(|n| n.abs() <= 100_000)
            .ok_or_else(|| ApiError::bad_args(format!("{name} must be a whole number")))
    };
    let (x, y) = (coord("x")?, coord("y")?);
    update(ctx, |pet| {
        pet.insert("position".into(), json!({ "x": x, "y": y }));
    })
}

/// `{chatId}` opens that chat in Helm, `{chatId: null}` opens the Needs attention list,
/// `{settings: true}` opens Settings on the Appearance pane, and no arguments just bring Helm to
/// the front (every form does that).
fn pet_open(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    let event = if args.get("settings").and_then(Value::as_bool) == Some(true) {
        Some(AppEvent::new("shell_open_settings").with("pane", "appearance"))
    } else {
        match args.get("chatId") {
            None => None,
            Some(Value::Null) => Some(AppEvent::new("shell_open_attention")),
            Some(Value::String(id)) if !id.is_empty() && id.len() <= 200 => {
                Some(AppEvent::new("shell_open_chat").with("chatId", id.as_str()))
            }
            _ => return Err(ApiError::bad_args("chatId must be a chat id or null")),
        }
    };
    ctx.services.need::<Shell>()?.0.show_main();
    if let Some(event) = event {
        ctx.events.emit(event);
    }
    Ok(Value::Null)
}

/// Turn the pet off from its own menu; the window closes through the preference change.
fn pet_hide(ctx: &OpCtx, _args: Value) -> Result<Value, ApiError> {
    update(ctx, |pet| {
        pet.insert("enabled".into(), Value::Bool(false));
    })
}

/// Whether the first-run intro may play. Not in a test run in the background window (debug builds
/// only), where it would sit over the screen the checks click on.
fn intro_allowed(_ctx: &OpCtx, _args: Value) -> Result<Value, ApiError> {
    Ok(json!({"allowed": !crate::shell::test_background(cfg!(debug_assertions))}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_preference_decides_whether_there_is_a_pet() {
        for (pet, want) in [
            (json!(null), false),
            (json!({}), false),
            (json!({"enabled": false, "kind": "crab"}), false),
            (json!({"enabled": "yes"}), false),
            (json!({"enabled": true}), true),
        ] {
            assert_eq!(wants_pet(&pet), want, "{pet}");
        }
        for (pet, can_walk, want, count) in [
            (json!({"roams": true}), true, Show::Nothing, 1),
            (json!({"enabled": true}), true, Show::Window, 1),
            (
                json!({"enabled": true, "roams": true}),
                true,
                Show::Walking,
                1,
            ),
            (
                json!({"enabled": true, "roams": true}),
                false,
                Show::Window,
                1,
            ),
            (
                json!({"enabled": true, "second": "crab"}),
                true,
                Show::Window,
                2,
            ),
            (
                json!({"enabled": true, "second": null}),
                true,
                Show::Window,
                1,
            ),
        ] {
            assert_eq!(shows(&pet, can_walk), want, "{pet}");
            assert_eq!(companions(&pet), count, "{pet}");
        }
        assert_eq!(
            saved_position(&json!({"position": {"x": -40, "y": 90}})),
            Some((-40, 90))
        );
        for pet in [
            json!({}),
            json!({"position": null}),
            json!({"position": {"x": 1}}),
            json!({"position": {"x": "1", "y": 2}}),
            json!({"position": {"x": 1e12, "y": 2}}),
        ] {
            assert_eq!(saved_position(&pet), None, "{pet}");
        }
    }

    #[test]
    fn the_window_stays_on_a_visible_screen() {
        // Two screens side by side; the second is the primary.
        let areas: [Area; 2] = [(0, 0, 1920, 1040), (1920, 0, 1280, 720)];
        let size = (168, 196);
        // No saved place: the primary's bottom-right corner with the margin.
        assert_eq!(
            place(None, size, 24, &areas, 1),
            (1920 + 1280 - 168 - 24, 720 - 196 - 24)
        );
        // A saved place that is on a screen is kept; one hanging off an edge is pulled back in.
        assert_eq!(place(Some((300, 200)), size, 24, &areas, 1), (300, 200));
        assert_eq!(place(Some((1700, 900)), size, 24, &areas, 1), (1700, 844));
        assert_eq!(place(Some((-5, -5)), size, 24, &areas, 1), (0, 0));
        // A screen that is gone: back to the default on the primary.
        assert_eq!(
            place(Some((5000, 100)), size, 24, &areas, 1),
            (1920 + 1280 - 168 - 24, 720 - 196 - 24)
        );
        // No monitors known: the saved place as it is, or the origin.
        assert_eq!(place(Some((7, 8)), size, 24, &[], 0), (7, 8));
        assert_eq!(place(None, size, 24, &[], 0), (0, 0));
        // A screen smaller than the window never makes the clamp panic.
        assert_eq!(place(None, size, 24, &[(0, 0, 100, 100)], 0), (0, 0));
    }

    #[test]
    fn only_bounded_pictures_in_a_plain_folder_make_a_pet() {
        // The smallest headers that say what they are and how big.
        let png = |w: u32| {
            let mut b = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
            b.extend(w.to_be_bytes());
            b.extend(32u32.to_be_bytes());
            b
        };
        let gif = b"GIF89a\x20\0\x20\0".to_vec();
        let root = std::env::temp_dir().join(format!("helm-pets-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for (file, bytes) in [
            ("Rex/idle.png", png(64)),
            ("Rex/working.gif", gif.clone()),
            ("Rex/failed.png", b"not a picture".to_vec()),
            ("Huge/idle.png", png(SIDE_MAX + 1)),
            ("Heavy/idle.png", {
                let mut b = png(64);
                b.resize(PICTURE_MAX as usize + 1, 0);
                b
            }),
            ("Wrong/idle.png", gif.clone()),
            ("No idle/working.png", png(64)),
            ("loose.png", png(64)),
            ("idle.png", png(64)),
        ] {
            let path = root.join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, bytes).unwrap();
        }
        assert_eq!(custom_names(&root), ["Rex"]);
        let rex = custom_pictures(&root, "Rex").unwrap();
        assert_eq!(rex.keys().collect::<Vec<_>>(), ["idle", "working"]);
        assert!(rex["working"]
            .as_str()
            .unwrap()
            .starts_with("data:image/gif;base64,"));
        // Names that are paths reach nothing, even where a picture waits.
        for name in [
            "", ".", "..", "Rex/..", "../Rex", "Rex\\..", "Huge", "Nobody",
        ] {
            assert!(custom_pictures(&root.join("Rex"), name).is_none(), "{name}");
            assert!(custom_pictures(&root, name).is_none(), "{name}");
        }
        assert_eq!(custom_names(&root.join("missing")), Vec::<String>::new());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_change_keeps_the_fields_it_leaves_alone() {
        let stored = Some(json!({"enabled": true, "kind": "crab", "position": {"x": 1, "y": 2}}));
        let moved = changed_pref(stored.clone(), |p| {
            p.insert("position".into(), json!({"x": 9, "y": 8}));
        });
        assert_eq!(
            moved,
            json!({"enabled": true, "kind": "crab", "position": {"x": 9, "y": 8}})
        );
        let hidden = changed_pref(stored, |p| {
            p.insert("enabled".into(), Value::Bool(false));
        });
        assert_eq!(hidden["kind"], "crab");
        assert_eq!(hidden["enabled"], false);
        // Nothing stored yet, or something that is not an object, starts from empty.
        assert_eq!(
            changed_pref(None, |p| {
                p.insert("enabled".into(), Value::Bool(false));
            }),
            json!({"enabled": false})
        );
        assert_eq!(changed_pref(Some(json!(3)), |_| {}), json!({}));
    }
}
