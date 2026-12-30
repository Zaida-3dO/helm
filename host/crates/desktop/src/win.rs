//! Windows itself: which windows are open, what one looks like, the controls in it, and input.
//!
//! Every coordinate here is a physical screen pixel (the app is per-monitor DPI aware).

use crate::typing::{self, Layout, Stroke};
use crate::{Control, Field, Key, Rect, WindowInfo};
use std::cell::Cell;
use std::sync::atomic::{AtomicU32, Ordering};
use windows::core::{BOOL, PWSTR};
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, POINT, RECT};
use windows::Win32::Graphics::Dwm::{
    DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS,
};
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, GetDC, GetDIBits,
    GetMonitorInfoW, MonitorFromPoint, ReleaseDC, SelectObject, BITMAPINFO, BITMAPINFOHEADER,
    BI_RGB, CAPTUREBLT, DIB_RGB_COLORS, HBITMAP, HDC, MONITORINFO, MONITOR_DEFAULTTONEAREST,
    SRCCOPY,
};
use windows::Win32::Storage::Xps::{PrintWindow, PRINT_WINDOW_FLAGS};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};
use windows::Win32::System::SystemInformation::GetTickCount;
use windows::Win32::System::Threading::{
    AttachThreadInput, GetCurrentThreadId, OpenProcess, QueryFullProcessImageNameW,
    PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::Accessibility::{
    CUIAutomation8, IUIAutomation2, IUIAutomationTextPattern, IUIAutomationValuePattern,
    TreeScope_Descendants, UIA_BoundingRectanglePropertyId, UIA_ButtonControlTypeId,
    UIA_CheckBoxControlTypeId, UIA_ComboBoxControlTypeId, UIA_ControlTypePropertyId,
    UIA_DocumentControlTypeId, UIA_EditControlTypeId, UIA_HyperlinkControlTypeId,
    UIA_IsEnabledPropertyId, UIA_IsOffscreenPropertyId, UIA_IsPasswordPropertyId,
    UIA_ListItemControlTypeId, UIA_MenuItemControlTypeId, UIA_NamePropertyId,
    UIA_RadioButtonControlTypeId, UIA_SliderControlTypeId, UIA_SplitButtonControlTypeId,
    UIA_TabItemControlTypeId, UIA_TextControlTypeId, UIA_TextPatternId, UIA_TreeItemControlTypeId,
    UIA_ValuePatternId, UIA_CONTROLTYPE_ID,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, GetKeyboardLayout, GetLastInputInfo, MapVirtualKeyExW, SendInput, ToUnicodeEx,
    VkKeyScanExW, HKL, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT, KEYBD_EVENT_FLAGS,
    KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, KEYEVENTF_UNICODE, LASTINPUTINFO, MAPVK_VK_TO_VSC,
    MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP,
    MOUSEEVENTF_WHEEL, MOUSEINPUT, MOUSE_EVENT_FLAGS, VIRTUAL_KEY, VK_CAPITAL, VK_CONTROL,
    VK_LCONTROL, VK_MENU, VK_RETURN, VK_RMENU, VK_SHIFT, VK_TAB,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetAncestor, GetClassNameW, GetCursorPos, GetForegroundWindow, GetGUIThreadInfo,
    GetWindowRect, GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindow, IsWindowVisible,
    PeekMessageW, SetCursorPos, SetForegroundWindow, ShowWindow, WindowFromPoint, GA_ROOT,
    GA_ROOTOWNER, GUITHREADINFO, MSG, PM_NOREMOVE, SW_RESTORE,
};

fn hwnd(id: isize) -> HWND {
    HWND(id as *mut _)
}

fn text_of(f: impl Fn(&mut [u16]) -> i32) -> String {
    let mut buf = [0u16; 512];
    let n = f(&mut buf).max(0) as usize;
    String::from_utf16_lossy(&buf[..n.min(buf.len())])
}

fn pid_of(h: HWND) -> u32 {
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
    pid
}

/// The program that owns a window: its file name in lower case, without `.exe`.
fn app_of(pid: u32) -> String {
    let path = unsafe {
        let Ok(p) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return String::new();
        };
        let mut buf = [0u16; 1024];
        let mut n = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(p, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut n);
        let _ = CloseHandle(p);
        if ok.is_err() {
            return String::new();
        }
        String::from_utf16_lossy(&buf[..n as usize])
    };
    std::path::Path::new(&path)
        .file_stem()
        .map(|s| s.to_string_lossy().to_lowercase())
        .unwrap_or_default()
}

/// The window's own edge, without the invisible border Windows adds for resizing.
fn frame(h: HWND) -> Rect {
    let mut r = RECT::default();
    unsafe {
        if DwmGetWindowAttribute(
            h,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            (&mut r as *mut RECT).cast(),
            size_of::<RECT>() as u32,
        )
        .is_err()
        {
            let _ = GetWindowRect(h, &mut r);
        }
    }
    rect(r)
}

fn rect(r: RECT) -> Rect {
    Rect {
        x: r.left,
        y: r.top,
        w: r.right - r.left,
        h: r.bottom - r.top,
    }
}

fn describe(h: HWND) -> WindowInfo {
    let pid = pid_of(h);
    WindowInfo {
        id: h.0 as isize,
        title: text_of(|b| unsafe { GetWindowTextW(h, b) }),
        app: app_of(pid),
        own: pid == std::process::id(),
        minimised: unsafe { IsIconic(h) }.as_bool(),
        rect: frame(h),
    }
}

/// The open windows a person would see on the taskbar, front to back.
pub fn windows() -> Vec<WindowInfo> {
    unsafe extern "system" fn each(h: HWND, out: LPARAM) -> BOOL {
        let out = &mut *(out.0 as *mut Vec<isize>);
        out.push(h.0 as isize);
        BOOL(1)
    }
    let mut all: Vec<isize> = Vec::new();
    unsafe {
        let _ = EnumWindows(Some(each), LPARAM(&mut all as *mut _ as isize));
    }
    all.into_iter()
        .map(hwnd)
        .filter(|h| unsafe { IsWindowVisible(*h) }.as_bool())
        .filter(|h| {
            // Windows keeps closed store apps and other desktops' windows "visible" but cloaked.
            let mut cloaked = 0u32;
            let _ = unsafe {
                DwmGetWindowAttribute(*h, DWMWA_CLOAKED, (&mut cloaked as *mut u32).cast(), 4)
            };
            cloaked == 0
        })
        .filter(|h| {
            !matches!(
                text_of(|b| unsafe { GetClassNameW(*h, b) }).as_str(),
                "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd"
            )
        })
        .map(describe)
        .filter(|w| !w.title.trim().is_empty() && (w.minimised || (w.rect.w > 1 && w.rect.h > 1)))
        .collect()
}

pub fn window(id: isize) -> Option<WindowInfo> {
    let h = hwnd(id);
    unsafe { IsWindow(Some(h)) }.as_bool().then(|| describe(h))
}

/// The window under a point, as its top-level window.
pub fn window_at(x: i32, y: i32) -> Option<WindowInfo> {
    let h = unsafe { GetAncestor(WindowFromPoint(POINT { x, y }), GA_ROOT) };
    (!h.is_invalid()).then(|| describe(h))
}

/// Whether two windows are one app window: the same one, or a dialog or menu it owns.
pub fn belongs(id: isize, to: isize) -> bool {
    id == to || unsafe { GetAncestor(hwnd(id), GA_ROOTOWNER) }.0 as isize == to
}

pub fn pointer() -> (i32, i32) {
    let mut p = POINT::default();
    let _ = unsafe { GetCursorPos(&mut p) };
    (p.x, p.y)
}

/// The screen a point is on.
pub fn screen_at(x: i32, y: i32) -> Rect {
    unsafe {
        let m = MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST);
        let mut i = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let _ = GetMonitorInfoW(m, &mut i);
        rect(i.rcMonitor)
    }
}

/// A bitmap drawn by `draw`, as RGB rows.
fn bitmap(w: i32, h: i32, draw: impl FnOnce(HDC, HDC) -> bool) -> Option<image::RgbImage> {
    if w <= 0 || h <= 0 || w > 16_384 || h > 16_384 {
        return None;
    }
    unsafe {
        let screen = GetDC(None);
        let mem = CreateCompatibleDC(Some(screen));
        let bmp: HBITMAP = CreateCompatibleBitmap(screen, w, h);
        let old = SelectObject(mem, bmp.into());
        let ok = draw(screen, mem);
        SelectObject(mem, old);
        let mut info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut raw = vec![0u8; (w * h * 4) as usize];
        let rows = GetDIBits(
            mem,
            bmp,
            0,
            h as u32,
            Some(raw.as_mut_ptr().cast()),
            &mut info,
            DIB_RGB_COLORS,
        );
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(mem);
        ReleaseDC(None, screen);
        if !ok || rows == 0 {
            return None;
        }
        let rgb = raw
            .as_chunks::<4>()
            .0
            .iter()
            .flat_map(|p| [p[2], p[1], p[0]])
            .collect();
        image::RgbImage::from_raw(w as u32, h as u32, rgb)
    }
}

/// A picture of one window, whether or not another window covers it.
pub fn picture(w: &WindowInfo) -> Option<image::RgbImage> {
    // The whole window is drawn, invisible border included, then cut to its own edge.
    const RENDER_FULL_CONTENT: PRINT_WINDOW_FLAGS = PRINT_WINDOW_FLAGS(2);
    let mut outer = RECT::default();
    unsafe { GetWindowRect(hwnd(w.id), &mut outer) }.ok()?;
    let outer = rect(outer);
    let whole = bitmap(outer.w, outer.h, |_, mem| {
        unsafe { PrintWindow(hwnd(w.id), mem, RENDER_FULL_CONTENT) }.as_bool()
    })?;
    let (x, y) = (
        (w.rect.x - outer.x).clamp(0, outer.w - 1),
        (w.rect.y - outer.y).clamp(0, outer.h - 1),
    );
    let (cw, ch) = (w.rect.w.min(outer.w - x), w.rect.h.min(outer.h - y));
    Some(image::imageops::crop_imm(&whole, x as u32, y as u32, cw as u32, ch as u32).to_image())
}

/// A picture of a part of the screen, as it is on show.
pub fn screen_picture(r: Rect) -> Option<image::RgbImage> {
    bitmap(r.w, r.h, |screen, mem| {
        unsafe {
            BitBlt(
                mem,
                0,
                0,
                r.w,
                r.h,
                Some(screen),
                r.x,
                r.y,
                SRCCOPY | CAPTUREBLT,
            )
        }
        .is_ok()
    })
}

fn role(t: UIA_CONTROLTYPE_ID) -> Option<&'static str> {
    #[allow(non_upper_case_globals)]
    Some(match t {
        UIA_ButtonControlTypeId | UIA_SplitButtonControlTypeId => "button",
        UIA_CheckBoxControlTypeId => "checkbox",
        UIA_ComboBoxControlTypeId => "list box",
        UIA_EditControlTypeId => "text box",
        UIA_DocumentControlTypeId => "document",
        UIA_HyperlinkControlTypeId => "link",
        UIA_ListItemControlTypeId => "item",
        UIA_MenuItemControlTypeId => "menu item",
        UIA_RadioButtonControlTypeId => "radio button",
        UIA_SliderControlTypeId => "slider",
        UIA_TabItemControlTypeId => "tab",
        UIA_TextControlTypeId => "text",
        UIA_TreeItemControlTypeId => "tree item",
        _ => return None,
    })
}

thread_local! {
    static COM: Cell<bool> = const { Cell::new(false) };
}

/// COM, once for each thread that asks the accessibility service something.
fn com() {
    COM.with(|c| {
        if !c.replace(true) {
            let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        }
    });
}

/// The controls on show in a window, in reading order, at most `max`.
pub fn controls(id: isize, max: usize) -> Vec<Control> {
    read_controls(id, max).unwrap_or_else(|e| {
        log::info!("desktop: a window's controls could not be read: {e}");
        Vec::new()
    })
}

fn read_controls(id: isize, max: usize) -> windows::core::Result<Vec<Control>> {
    com();
    unsafe {
        let ui: IUIAutomation2 = CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER)?;
        // A program that has stopped answering must not hold the call up.
        let _ = ui.SetConnectionTimeout(2_000);
        let _ = ui.SetTransactionTimeout(4_000);
        let root = ui.ElementFromHandle(hwnd(id))?;
        let ask = ui.CreateCacheRequest()?;
        for p in [
            UIA_NamePropertyId,
            UIA_ControlTypePropertyId,
            UIA_BoundingRectanglePropertyId,
            UIA_IsOffscreenPropertyId,
            UIA_IsEnabledPropertyId,
            UIA_IsPasswordPropertyId,
        ] {
            ask.AddProperty(p)?;
        }
        let found =
            root.FindAllBuildCache(TreeScope_Descendants, &ui.ControlViewCondition()?, &ask)?;
        let mut out = Vec::new();
        for i in 0..found.Length()?.min(4_000) {
            let Ok(e) = found.GetElement(i) else { continue };
            let Some(role) = e.CachedControlType().ok().and_then(role) else {
                continue;
            };
            if e.CachedIsOffscreen().is_ok_and(|b| b.as_bool()) {
                continue;
            }
            let r = rect(e.CachedBoundingRectangle().unwrap_or_default());
            let name = e.CachedName().map(|n| n.to_string()).unwrap_or_default();
            let secret = e.CachedIsPassword().is_ok_and(|b| b.as_bool());
            if r.w < 2
                || r.h < 2
                || (name.trim().is_empty() && !matches!(role, "text box" | "document"))
            {
                continue;
            }
            out.push(Control {
                role,
                name: name.trim().chars().take(120).collect(),
                enabled: e.CachedIsEnabled().is_ok_and(|b| b.as_bool()),
                secret,
                rect: r,
            });
            if out.len() >= max {
                break;
            }
        }
        Ok(out)
    }
}

/// What is at a place: `Save (button) in "Notes"`.
pub fn named_at(x: i32, y: i32) -> String {
    let ask = || unsafe {
        let ui: IUIAutomation2 = CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER)?;
        let _ = ui.SetConnectionTimeout(300);
        let _ = ui.SetTransactionTimeout(500);
        let e = ui.ElementFromPoint(POINT { x, y })?;
        let name = e.CurrentName()?.to_string();
        Ok::<_, windows::core::Error>((name, role(e.CurrentControlType()?)))
    };
    com();
    let title = window_at(x, y).map(|w| w.title).unwrap_or_default();
    let short: String = title.chars().take(80).collect();
    match ask() {
        // A long name is a whole document's text, not a thing's name.
        Ok((name, Some(role))) if !name.is_empty() && name.chars().count() <= 80 => {
            format!("{name} ({role}) in \"{short}\"")
        }
        _ if short.is_empty() => String::new(),
        _ => format!("in \"{short}\""),
    }
}

/// Whether the keyboard is in a password field, as far as the program says.
pub fn typing_a_secret() -> bool {
    let ask = || unsafe {
        let ui: IUIAutomation2 = CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER)?;
        ui.GetFocusedElement()?.CurrentIsPassword()
    };
    com();
    ask().is_ok_and(|b| b.as_bool())
}

/// When Helm last made an input itself, on Windows' own clock.
static OURS: AtomicU32 = AtomicU32::new(0);

/// How long ago the person last used the mouse or keyboard, leaving out Helm's own input.
pub fn person_idle_ms() -> u32 {
    let mut i = LASTINPUTINFO {
        cbSize: size_of::<LASTINPUTINFO>() as u32,
        dwTime: 0,
    };
    let (now, ours) = unsafe {
        let _ = GetLastInputInfo(&mut i);
        (GetTickCount(), OURS.load(Ordering::Relaxed))
    };
    // Windows stamps an input a tick or two after it was sent.
    if ours != 0 && i.dwTime.wrapping_sub(ours) as i32 <= 50 {
        return u32::MAX;
    }
    now.wrapping_sub(i.dwTime)
}

fn send(inputs: &[INPUT]) -> bool {
    let n = unsafe { SendInput(inputs, size_of::<INPUT>() as i32) };
    OURS.store(unsafe { GetTickCount() }, Ordering::Relaxed);
    n as usize == inputs.len()
}

fn key(vk: u16, scan: u16, flags: KEYBD_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(vk),
                wScan: scan,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

fn mouse(flags: MOUSE_EVENT_FLAGS, data: i32) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx: 0,
                dy: 0,
                mouseData: data as u32,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

/// Bring a window to the front. False when Windows kept another one there.
pub fn focus(id: isize) -> bool {
    let h = hwnd(id);
    let front = || belongs(unsafe { GetForegroundWindow() }.0 as isize, id);
    unsafe {
        if IsIconic(h).as_bool() {
            let _ = ShowWindow(h, SW_RESTORE);
        }
        if front() {
            return true;
        }
        // Windows lets a program take the front only just after an input of its own; a tap of Alt
        // is one that does nothing else.
        send(&[
            key(VK_MENU.0, 0, KEYBD_EVENT_FLAGS(0)),
            key(VK_MENU.0, 0, KEYEVENTF_KEYUP),
        ]);
        let _ = SetForegroundWindow(h);
    }
    for _ in 0..20 {
        if front() {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    false
}

pub fn in_front(id: isize) -> bool {
    belongs(unsafe { GetForegroundWindow() }.0 as isize, id)
}

pub fn click(x: i32, y: i32, right: bool, times: u32) -> bool {
    let (down, up) = if right {
        (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP)
    } else {
        (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP)
    };
    if unsafe { SetCursorPos(x, y) }.is_err() {
        return false;
    }
    std::thread::sleep(std::time::Duration::from_millis(30));
    (0..times).all(|_| send(&[mouse(down, 0), mouse(up, 0)]))
}

pub fn scroll(x: i32, y: i32, lines: i32) -> bool {
    const NOTCH: i32 = 120;
    unsafe { SetCursorPos(x, y) }.is_ok() && send(&[mouse(MOUSEEVENTF_WHEEL, -lines * NOTCH)])
}

/// Whether Caps Lock is on, as the thread typed into sees it. A thread of Helm's own only knows
/// after it has joined that one's input.
fn caps_on(thread: u32) -> bool {
    unsafe {
        let me = GetCurrentThreadId();
        // Joining needs a message queue, which asking for a message makes.
        let _ = PeekMessageW(&mut MSG::default(), None, 0, 0, PM_NOREMOVE);
        let joined = thread != me && AttachThreadInput(me, thread, true).as_bool();
        let on = GetKeyState(i32::from(VK_CAPITAL.0)) & 1 != 0;
        if joined {
            let _ = AttachThreadInput(me, thread, false);
        }
        on
    }
}

/// The keyboard layout of the program in front.
struct Keyboard {
    layout: HKL,
    caps: bool,
}

impl Keyboard {
    fn in_front() -> Self {
        unsafe {
            let mut thread = GetWindowThreadProcessId(GetForegroundWindow(), None);
            // The field with the keyboard may be on another thread than its window.
            let mut at = GUITHREADINFO {
                cbSize: size_of::<GUITHREADINFO>() as u32,
                ..Default::default()
            };
            if GetGUIThreadInfo(thread, &mut at).is_ok() && !at.hwndFocus.is_invalid() {
                thread = GetWindowThreadProcessId(at.hwndFocus, None);
            }
            let mut layout = GetKeyboardLayout(thread);
            if layout.is_invalid() {
                // A console window does not say: the one Helm's own thread has is the best guess.
                layout = GetKeyboardLayout(0);
            }
            Keyboard {
                layout,
                caps: caps_on(thread),
            }
        }
    }

    fn scan_code(&self, vk: u16) -> u16 {
        unsafe { MapVirtualKeyExW(u32::from(vk), MAPVK_VK_TO_VSC, Some(self.layout)) as u16 }
    }
}

impl Layout for Keyboard {
    fn scan(&self, unit: u16) -> Option<(u8, u8)> {
        // Chinese, Japanese and Korean keys go through an input method, which would compose them
        // into other words.
        if matches!(self.layout.0 as usize & 0x3ff, 0x04 | 0x11 | 0x12) {
            return None;
        }
        let found = unsafe { VkKeyScanExW(unit, self.layout) };
        (found != -1).then(|| {
            let [vk, mods] = found.to_le_bytes();
            (vk, mods)
        })
    }

    fn gives(&self, vk: u8, mods: u8) -> Option<u16> {
        /// Ask without touching the dead key that may be waiting.
        const LEAVE_STATE: u32 = 4;
        let mut state = [0u8; 256];
        for (held, key) in [
            (typing::SHIFT, VK_SHIFT),
            (typing::CTRL, VK_CONTROL),
            (typing::ALT, VK_MENU),
        ] {
            if mods & held != 0 {
                state[usize::from(key.0)] = 0x80;
            }
        }
        state[usize::from(VK_CAPITAL.0)] = u8::from(self.caps);
        let scan = self.scan_code(u16::from(vk));
        let mut out = [0u16; 8];
        let n = unsafe {
            ToUnicodeEx(
                u32::from(vk),
                u32::from(scan),
                &state,
                &mut out,
                LEAVE_STATE,
                Some(self.layout),
            )
        };
        (n == 1).then_some(out[0])
    }
}

/// Between one key going down or up and the next. At 10 ms Windows 11's Notepad still lost a key
/// now and then.
const KEY_GAP_MS: u64 = 15;

pub fn type_text(text: &str) -> bool {
    let keyboard = Keyboard::in_front();
    let press = |vk: u16, up: bool| {
        let mut flags = KEYBD_EVENT_FLAGS(0);
        if vk == VK_RMENU.0 {
            flags |= KEYEVENTF_EXTENDEDKEY;
        }
        if up {
            flags |= KEYEVENTF_KEYUP;
        }
        key(vk, keyboard.scan_code(vk), flags)
    };
    // Typing takes long enough for the user to turn to something else: what is left stays unsent.
    let program = || pid_of(unsafe { GetForegroundWindow() });
    let into = program();
    let mut moved_on = false;
    typing::plan(text, &keyboard).into_iter().all(|stroke| {
        if !moved_on && program() != into {
            return false;
        }
        let (inputs, rest): (Vec<INPUT>, u64) = match stroke {
            Stroke::Key { vk, mods } => {
                // Enter and Tab may rightly lead into another program.
                moved_on |= matches!(u16::from(vk), v if v == VK_RETURN.0 || v == VK_TAB.0);
                let mut held = Vec::new();
                if mods & typing::SHIFT != 0 {
                    held.push(VK_SHIFT.0);
                }
                if mods & typing::ALT_GR == typing::ALT_GR {
                    held.extend([VK_LCONTROL.0, VK_RMENU.0]);
                }
                let down = held.iter().copied().chain([u16::from(vk)]);
                let up = down.clone().rev();
                let inputs = down
                    .map(|vk| press(vk, false))
                    .chain(up.map(|vk| press(vk, true)))
                    .collect();
                (inputs, 0)
            }
            Stroke::Packet(units) => {
                let inputs = units
                    .iter()
                    .flat_map(|u| {
                        [
                            key(0, *u, KEYEVENTF_UNICODE),
                            key(0, *u, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP),
                        ]
                    })
                    .collect();
                // A program that reads a packet late needs longer still.
                (inputs, 30)
            }
        };
        // Some programs read what is held as they get to a key, not as it was when the key was
        // sent, and drop keys that arrive together: each event goes on its own, a moment apart.
        let sent = inputs.iter().all(|one| {
            let sent = send(std::slice::from_ref(one));
            std::thread::sleep(std::time::Duration::from_millis(KEY_GAP_MS));
            sent
        });
        std::thread::sleep(std::time::Duration::from_millis(rest));
        sent
    })
}

/// The most of a field that is read back. A longer one is not read: what was typed may be past it.
const MAX_FIELD: i32 = 200_000;

fn read_field() -> windows::core::Result<Option<Field>> {
    com();
    unsafe {
        let ui: IUIAutomation2 = CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER)?;
        let _ = ui.SetConnectionTimeout(1_000);
        let _ = ui.SetTransactionTimeout(2_000);
        let e = ui.GetFocusedElement()?;
        #[allow(non_upper_case_globals)]
        let writes = matches!(
            e.CurrentControlType()?,
            UIA_EditControlTypeId | UIA_DocumentControlTypeId | UIA_ComboBoxControlTypeId
        );
        if !writes || e.CurrentIsPassword()?.as_bool() {
            return Ok(None);
        }
        let text = match e.GetCurrentPatternAs::<IUIAutomationTextPattern>(UIA_TextPatternId) {
            Ok(p) => p.DocumentRange()?.GetText(MAX_FIELD)?,
            Err(_) => e
                .GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)?
                .CurrentValue()?,
        };
        Ok((text.len() < MAX_FIELD as usize).then(|| Field {
            at: rect(e.CurrentBoundingRectangle().unwrap_or_default()),
            text: text.to_string(),
        }))
    }
}

/// The text field with the keyboard, where the program says what it holds.
pub fn field() -> Option<Field> {
    read_field().ok().flatten()
}

pub fn press(keys: &[Key]) -> bool {
    let flags = |k: &Key, up: bool| {
        let mut f = KEYBD_EVENT_FLAGS(0);
        if k.extended {
            f |= KEYEVENTF_EXTENDEDKEY;
        }
        if up {
            f |= KEYEVENTF_KEYUP;
        }
        f
    };
    let down = keys.iter().map(|k| key(k.vk, 0, flags(k, false)));
    let up = keys.iter().rev().map(|k| key(k.vk, 0, flags(k, true)));
    send(&down.chain(up).collect::<Vec<_>>())
}
