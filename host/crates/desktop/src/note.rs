//! A small line of text on top of everything, for as long as something watches the screen. It
//! takes no clicks and never gets the keyboard, and Windows leaves it out of pictures.

use crate::win;
use std::sync::Once;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateFontW, CreateRoundRectRgn, CreateSolidBrush, DeleteObject, DrawTextW,
    EndPaint, FillRect, SelectObject, SetBkMode, SetTextColor, SetWindowRgn, CLIP_DEFAULT_PRECIS,
    DEFAULT_CHARSET, DEFAULT_QUALITY, DT_CENTER, DT_SINGLELINE, DT_VCENTER, FW_SEMIBOLD, HFONT,
    OUT_DEFAULT_PRECIS, PAINTSTRUCT, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetClientRect, GetMessageW,
    GetWindowTextW, PostThreadMessageW, RegisterClassW, SetLayeredWindowAttributes,
    SetWindowDisplayAffinity, ShowWindow, LWA_ALPHA, MSG, SW_SHOWNOACTIVATE,
    WDA_EXCLUDEFROMCAPTURE, WM_PAINT, WM_QUIT, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};

const CLASS: PCWSTR = w!("HelmScreenNote");

pub struct Note {
    id: u32,
    thread: Option<std::thread::JoinHandle<()>>,
}

unsafe extern "system" fn proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg != WM_PAINT {
        return unsafe { DefWindowProcW(h, msg, wp, lp) };
    }
    unsafe {
        let mut ps = PAINTSTRUCT::default();
        let dc = BeginPaint(h, &mut ps);
        let mut r = RECT::default();
        let _ = GetClientRect(h, &mut r);
        let back = CreateSolidBrush(COLORREF(0x0028_2828));
        FillRect(dc, &r, back);
        let _ = DeleteObject(back.into());
        let font = font((r.bottom - r.top) * 4 / 10);
        let old = SelectObject(dc, font.into());
        SetBkMode(dc, TRANSPARENT);
        SetTextColor(dc, COLORREF(0x00ff_ffff));
        let mut text = [0u16; 256];
        let n = GetWindowTextW(h, &mut text).max(0) as usize;
        let how = DT_CENTER | DT_VCENTER | DT_SINGLELINE;
        DrawTextW(dc, &mut text[..n], &mut r, how);
        SelectObject(dc, old);
        let _ = DeleteObject(font.into());
        let _ = EndPaint(h, &ps);
    }
    LRESULT(0)
}

fn font(height: i32) -> HFONT {
    unsafe {
        CreateFontW(
            -height,
            0,
            0,
            0,
            FW_SEMIBOLD.0 as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            DEFAULT_QUALITY,
            0,
            w!("Segoe UI"),
        )
    }
}

/// Put the note at the top of the screen the pointer is on, on this thread.
fn open(text: &str) -> windows::core::Result<HWND> {
    static ONCE: Once = Once::new();
    unsafe {
        let module = GetModuleHandleW(None)?;
        ONCE.call_once(|| {
            RegisterClassW(&WNDCLASSW {
                lpfnWndProc: Some(proc),
                hInstance: module.into(),
                lpszClassName: CLASS,
                ..Default::default()
            });
        });
        let (x, y) = win::pointer();
        let s = win::screen_at(x, y);
        let h = (s.h / 28).clamp(36, 80);
        let w = (text.chars().count() as i32 * h * 24 / 100 + h).min(s.w);
        let wide: Vec<u16> = text.encode_utf16().chain([0]).collect();
        let hwnd = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT | WS_EX_LAYERED,
            CLASS,
            PCWSTR(wide.as_ptr()),
            WS_POPUP,
            s.x + (s.w - w) / 2,
            s.y + s.h / 60,
            w,
            h,
            None,
            None,
            Some(module.into()),
            None,
        )?;
        let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 235, LWA_ALPHA);
        let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
        SetWindowRgn(hwnd, Some(CreateRoundRectRgn(0, 0, w, h, h, h)), false);
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        Ok(hwnd)
    }
}

impl Note {
    /// On show until dropped, on a thread of its own that answers Windows' messages.
    pub fn show(text: &str) -> Self {
        let text = text.to_owned();
        let (tx, rx) = std::sync::mpsc::channel();
        let thread = std::thread::spawn(move || unsafe {
            let made = open(&text);
            let _ = tx.send(GetCurrentThreadId());
            match made {
                Ok(hwnd) => {
                    let mut m = MSG::default();
                    while GetMessageW(&mut m, None, 0, 0).as_bool() {
                        DispatchMessageW(&m);
                    }
                    let _ = DestroyWindow(hwnd);
                }
                Err(e) => log::warn!("desktop: the note could not be shown: {e}"),
            }
        });
        Self {
            id: rx.recv().unwrap_or_default(),
            thread: Some(thread),
        }
    }
}

impl Drop for Note {
    fn drop(&mut self) {
        // Fails only when the thread has already ended.
        let _ = unsafe { PostThreadMessageW(self.id, WM_QUIT, WPARAM(0), LPARAM(0)) };
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}
