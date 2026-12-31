//! The window that reads a login from a share link (`login_import_open`). It opens only when the
//! user presses the card: a web page in its own empty web view, with no way to call Helm, whose
//! data is deleted when it closes. Helm presses "I accept" once, after the page's own check has
//! let it, reads the fields and hands them to [`helm_logins`]; the page is all the window ever
//! shows, and nothing of it, the link included, is logged.
//!
//! What keeps the page from Helm: no capability names this window, so Tauri refuses every command
//! from it, and the dispatcher knows only the main window. The host asks the page for its fields
//! by running a script and taking the result; the page has nothing to call.
//!
//! In debug builds `HELM_TEST_SHARE_PAGE=http://127.0.0.1:<port>` puts a local copy of the page
//! where the real one is, for the end-to-end check. A release build does not read it.

use helm_chats::remote::RemoteSlot;
use helm_ipc::{ApiError, OpClass, OpCtx, OpRegistry};
use helm_logins::import::{Sent, Stage};
use helm_logins::secret::Password;
use helm_logins::service::Logins;
use serde::Deserialize;
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tauri::{AppHandle, Manager, Url, WebviewUrl, WebviewWindow, WebviewWindowBuilder};
use zeroize::Zeroizing;

const WINDOW: &str = "login-import";
/// The profile folder the window's web data lives in while it is open.
const DATA: &str = "login-import";
const SHARE: &str = "https://share.dashlane.com";
/// The frames of the page's human check.
const CHECK: &str = "https://challenges.cloudflare.com";

/// Read what the page shows, by the labels of its fields. Fields it does not have come back empty.
const READ: &str = r#"(() => {
  const shown = document.querySelector('[data-testid$="copy-btn"]');
  if (shown) {
    const field = (name) => {
      const label = [...document.querySelectorAll('label')].find((l) => l.textContent.trim() === name);
      const box = label && document.getElementById(label.htmlFor);
      return box ? box.value : '';
    };
    return { stage: 'shown', email: field('Email'), username: field('Username'), password: field('Password'), website: field('Website') };
  }
  if (/no longer valid/i.test(document.body ? document.body.innerText : '')) return { stage: 'gone' };
  const accept = [...document.querySelectorAll('button')].find((b) => b.textContent.trim() === 'I accept');
  return { stage: accept && !accept.disabled ? 'ready' : 'waiting' };
})()"#;

/// Press "I accept". This spends the link's one view.
const ACCEPT: &str = r#"(() => {
  const accept = [...document.querySelectorAll('button')].find((b) => b.textContent.trim() === 'I accept');
  if (accept && !accept.disabled) accept.click();
  return true;
})()"#;

/// What [`READ`] answers.
#[derive(Deserialize)]
struct Page {
    stage: String,
    #[serde(default)]
    email: String,
    #[serde(default)]
    username: String,
    #[serde(default)]
    password: String,
    #[serde(default)]
    website: String,
}

/// The service the op needs.
pub struct ImportWindow {
    pub app: AppHandle,
    /// The profile folder.
    pub profile: PathBuf,
    pub debug: bool,
}

/// Where the share page is: the real one, or in a debug build a local copy.
fn share_origin(debug: bool) -> Url {
    #[cfg(debug_assertions)]
    if let Some(url) = std::env::var("HELM_TEST_SHARE_PAGE")
        .ok()
        .and_then(|s| Url::parse(&s).ok())
        .filter(|u| debug && u.host_str() == Some("127.0.0.1"))
    {
        return url;
    }
    let _ = debug;
    Url::parse(SHARE).expect("a fixed address")
}

/// Whether the window itself may go to `url`: the share page alone.
fn top_allowed(url: &str, share: &Url) -> bool {
    Url::parse(url).is_ok_and(|u| u.origin() == share.origin())
}

/// Whether a frame in the page may go to `url`: the page's own, the human check's, and the empty
/// frames a page makes for itself.
fn frame_allowed(url: &str, share: &Url) -> bool {
    if url == "about:blank" || url == "about:srcdoc" {
        return true;
    }
    Url::parse(url.strip_prefix("blob:").unwrap_or(url))
        .is_ok_and(|u| u.origin() == share.origin() || u.origin().ascii_serialization() == CHECK)
}

/// Delete the web data an import left, which a web view that is still closing may hold a moment.
fn delete_data(dir: PathBuf) {
    for _ in 0..40 {
        match std::fs::remove_dir_all(&dir) {
            Ok(()) => return,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
            Err(_) => std::thread::sleep(Duration::from_millis(250)),
        }
    }
    log::warn!("login import: its web data is still there; it goes at the next start");
}

/// At startup: what an import the app was closed during left behind.
pub fn clear_leftovers(profile: &std::path::Path) {
    let dir = profile.join(DATA);
    if dir.exists() {
        std::thread::spawn(move || delete_data(dir));
    }
}

/// Lock the page down before it loads anything of its own: frames held, every permission refused.
#[cfg(windows)]
fn guard(window: &WebviewWindow, share: Url) -> tauri::Result<()> {
    use webview2_com::Microsoft::Web::WebView2::Win32::COREWEBVIEW2_PERMISSION_STATE_DENY;
    use webview2_com::{
        take_pwstr, NavigationStartingEventHandler, PermissionRequestedEventHandler,
    };
    let unguarded = window.clone();
    window.with_webview(move |platform| {
        // SAFETY: COM calls on the controller Tauri created, made on the thread that owns it.
        let done = unsafe {
            (|| {
                let core = platform.controller().CoreWebView2()?;
                let frames = NavigationStartingEventHandler::create(Box::new(move |_, args| {
                    let Some(args) = args else { return Ok(()) };
                    let mut uri = Default::default();
                    args.Uri(&mut uri)?;
                    if !frame_allowed(&take_pwstr(uri), &share) {
                        args.SetCancel(true)?;
                    }
                    Ok(())
                }));
                let mut token = 0i64;
                core.add_FrameNavigationStarting(&frames, &mut token)?;
                let permissions =
                    PermissionRequestedEventHandler::create(Box::new(move |_, args| {
                        if let Some(args) = args {
                            args.SetState(COREWEBVIEW2_PERMISSION_STATE_DENY)?;
                        }
                        Ok(())
                    }));
                core.add_PermissionRequested(&permissions, &mut token)
            })()
        };
        if let Err(e) = done {
            log::warn!("login import: the window was not locked down, so it is closed: {e}");
            let _ = unguarded.destroy();
        }
    })
}

/// Run `script` in the page, if the window is still on the share page, and answer its result as
/// JSON. The result comes to the host alone.
#[cfg(windows)]
fn run(window: &WebviewWindow, share: &Url, script: &'static str) -> Option<Zeroizing<String>> {
    use webview2_com::{take_pwstr, CoTaskMemPWSTR, ExecuteScriptCompletedHandler};
    let (tx, rx) = std::sync::mpsc::channel();
    let share = share.clone();
    window
        .with_webview(move |platform| {
            // SAFETY: COM calls on the controller Tauri created, made on the thread that owns it;
            // the script's text outlives the call that copies it.
            let _ = unsafe {
                (|| {
                    let core = platform.controller().CoreWebView2()?;
                    let mut uri = Default::default();
                    core.Source(&mut uri)?;
                    if !top_allowed(&take_pwstr(uri), &share) {
                        return Ok(());
                    }
                    let text = CoTaskMemPWSTR::from(script);
                    let done =
                        ExecuteScriptCompletedHandler::create(Box::new(move |result, json| {
                            if result.is_ok() {
                                let _ = tx.send(Zeroizing::new(json));
                            }
                            Ok(())
                        }));
                    core.ExecuteScript(*text.as_ref().as_pcwstr(), &done)
                })()
            };
        })
        .ok()?;
    rx.recv_timeout(Duration::from_secs(5)).ok()
}

#[cfg(windows)]
fn build(import: &ImportWindow, link: &str) -> Result<(WebviewWindow, Url, PathBuf), String> {
    let share = share_origin(import.debug);
    let mut url = Url::parse(link).map_err(|_| "the link is not an address".to_owned())?;
    // The local copy stands in for the share page; the path and key stay the link's.
    if url.origin() != share.origin() {
        let _ = url.set_scheme(share.scheme());
        let _ = url.set_host(share.host_str());
        let _ = url.set_port(share.port());
    }
    let dir = import
        .profile
        .join(DATA)
        .join(uuid::Uuid::new_v4().simple().to_string());
    helm_core::privfs::create_private_dir_all(&dir).map_err(|e| e.to_string())?;
    let held = share.clone();
    let window = WebviewWindowBuilder::new(&import.app, WINDOW, WebviewUrl::External(url))
        .title("Helm: shared login")
        .inner_size(520.0, 760.0)
        .center()
        .data_directory(dir.clone())
        .incognito(true)
        .content_protected(true)
        .additional_browser_args(crate::shell::BROWSER_ARGS)
        .on_navigation(move |url| top_allowed(url.as_str(), &held))
        .on_new_window(|_url, _features| tauri::webview::NewWindowResponse::Deny)
        .on_download(|_webview, _event| false)
        .build()
        .map_err(|e| e.to_string())?;
    if let Err(e) = guard(&window, share.clone()) {
        let _ = window.destroy();
        return Err(e.to_string());
    }
    Ok((window, share, dir))
}

/// Watch the page until it has given its login, said the link is dead, or been closed.
#[cfg(windows)]
fn drive(import: Arc<ImportWindow>, logins: Arc<Logins>, id: String, share: Url, dir: PathBuf) {
    // "I accept" is pressed once and never again: the press is what spends the link.
    let mut pressed = false;
    loop {
        std::thread::sleep(Duration::from_millis(400));
        let Some(window) = import.app.get_webview_window(WINDOW) else {
            if pressed {
                settle(logins.read_nothing(&id, Stage::Gone));
            }
            break;
        };
        // Refused or expired meanwhile.
        if logins.card(&id).is_err() {
            break;
        }
        let Some(page) =
            run(&window, &share, READ).and_then(|json| serde_json::from_str::<Page>(&json).ok())
        else {
            continue;
        };
        match page.stage.as_str() {
            "shown" => {
                let username = if page.email.trim().is_empty() {
                    &page.username
                } else {
                    &page.email
                };
                match Password::new(page.password) {
                    Ok(password) => {
                        settle(logins.read_login(&id, &page.website, username, &password))
                    }
                    Err(_) => settle(logins.read_nothing(&id, Stage::Empty)),
                }
                break;
            }
            "gone" => {
                settle(logins.read_nothing(&id, Stage::Gone));
                break;
            }
            "ready" if !pressed => {
                pressed = true;
                let _ = run(&window, &share, ACCEPT);
            }
            _ => {}
        }
    }
    crate::pet::close(&import.app, WINDOW);
    delete_data(dir);
    if let Some(main) = import.app.get_webview_window(helm_ipc::MAIN_WINDOW) {
        if !crate::shell::test_background(import.debug) {
            let _ = main.set_focus();
        }
    }
}

#[cfg(windows)]
fn settle(done: Result<(), ApiError>) {
    if let Err(e) = done {
        log::warn!("login import: {}", e.message);
    }
}

#[cfg(windows)]
fn open(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    let import = ctx.services.need::<ImportWindow>()?;
    let logins = ctx.services.need::<Logins>()?;
    let id = args
        .get("id")
        .and_then(Value::as_str)
        .ok_or_else(|| ApiError::bad_args("id is needed."))?
        .to_owned();
    // One at a time; pressing again shows the one that is open.
    if let Some(window) = import.app.get_webview_window(WINDOW) {
        let _ = window.set_focus();
        return Ok(json!({}));
    }
    let link = logins.link(&id)?;
    let (_, share, dir) = build(&import, &link)
        .map_err(|e| ApiError::internal(format!("The window could not be opened: {e}")))?;
    std::thread::spawn(move || drive(import, logins, id, share, dir));
    Ok(json!({}))
}

#[cfg(not(windows))]
fn open(_ctx: &OpCtx, _args: Value) -> Result<Value, ApiError> {
    Err(ApiError::new(
        "unsupported",
        "Shared logins are read on Windows only. Add it in Settings, Passwords.",
    ))
}

/// Carry links pasted into a chat of another PC to that PC, trying again while it is away.
pub fn start_carrying(runtime: &helm_chats::ChatRuntime, services: &helm_ipc::Services) {
    let (Some(logins), Some(slot)) = (services.get::<Logins>(), services.get::<RemoteSlot>())
    else {
        return;
    };
    runtime.handle().spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(5)).await;
            let Some(remote) = slot.get() else { continue };
            logins
                .carry(
                    |chat| remote.owns(chat).is_some(),
                    |chat, link| {
                        let remote = remote.clone();
                        async move {
                            let name = remote.owns(&chat).map(|d| remote.device_name(&d));
                            let args = json!({"chatId": chat, "links": [link.as_str()]});
                            match remote.chat_op("login_link_keep", args).await {
                                Ok(_) => Sent::Arrived,
                                Err(e) => refusal(&e, name.as_deref().unwrap_or("That PC")),
                            }
                        }
                    },
                )
                .await;
        }
    });
}

/// What a failed hand-over says: a PC that answered and refused, or one not reached.
fn refusal(e: &ApiError, pc: &str) -> Sent {
    match e.code.as_str() {
        // An older Helm does not know the op and calls it bad arguments.
        "bad_args" | "refused" => Sent::Refused(format!(
            "{pc} needs a newer Helm before it can save this login. Update it there."
        )),
        "not_allowed" => Sent::Refused(e.message.clone()),
        _ => Sent::Away,
    }
}

pub fn register_ops(reg: &mut OpRegistry) {
    reg.blocking("login_import_open", OpClass::Blocking, open);
    reg.window_only("login_import_open");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pc_that_refuses_a_link_is_told_apart_from_one_away() {
        for (code, refused) in [
            ("bad_args", true),
            ("refused", true),
            ("not_allowed", true),
            ("offline", false),
            ("reconnecting", false),
            ("unconfirmed", false),
        ] {
            let got = refusal(&ApiError::new(code, "why"), "Laptop");
            assert_eq!(matches!(got, Sent::Refused(_)), refused, "{code}");
        }
    }

    #[test]
    fn the_window_stays_on_the_share_page_and_its_check() {
        let share = share_origin(false);
        for (url, top, frame) in [
            ("https://share.dashlane.com/abc#def", true, true),
            ("https://share.dashlane.com.example/", false, false),
            ("http://share.dashlane.com/", false, false),
            ("https://www.dashlane.com/", false, false),
            (
                "https://challenges.cloudflare.com/turnstile/v0/x",
                false,
                true,
            ),
            ("blob:https://challenges.cloudflare.com/1", false, true),
            ("about:blank", false, true),
            ("data:text/html,x", false, false),
            ("file:///c:/x", false, false),
        ] {
            assert_eq!(top_allowed(url, &share), top, "{url}");
            assert_eq!(frame_allowed(url, &share), frame, "{url}");
        }
    }
}
