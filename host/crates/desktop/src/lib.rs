//! The PC's own screen for chats.
//!
//! - [`computer`]: `app_computer`, a chat looking at one window and clicking, typing and pressing
//!   keys in it, on the PC the person is at or the one the chat runs on.
//! - [`point`]: point and talk, the user showing a chat what they mean on this PC's screen.
//! - [`win`]: Windows itself. Everything above it works through [`Pc`], so the rules are tested
//!   against a made-up PC and never against the real one.

pub mod computer;
#[cfg(windows)]
mod note;
pub mod point;
#[cfg(any(windows, test))]
mod typing;
#[cfg(windows)]
mod win;

pub use computer::{register_host_tools, register_ops, register_services};

fn lock<T>(m: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Rect {
    pub fn holds(&self, x: i32, y: i32) -> bool {
        (self.x..self.x + self.w).contains(&x) && (self.y..self.y + self.h).contains(&y)
    }
    pub fn centre(&self) -> (i32, i32) {
        (self.x + self.w / 2, self.y + self.h / 2)
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct WindowInfo {
    pub id: isize,
    pub title: String,
    /// The program's file name in lower case, without `.exe`; empty when Windows will not say.
    pub app: String,
    /// One of Helm's own windows.
    pub own: bool,
    pub minimised: bool,
    pub rect: Rect,
}

/// One control in a window, as Windows' accessibility service names it.
#[derive(Clone, Debug, PartialEq)]
pub struct Control {
    pub role: &'static str,
    pub name: String,
    pub enabled: bool,
    /// A password field.
    pub secret: bool,
    pub rect: Rect,
}

/// The text field with the keyboard.
#[derive(Clone, Debug, PartialEq)]
pub struct Field {
    /// Where it is, to tell it from the next one along.
    pub at: Rect,
    pub text: String,
}

/// One key of a shortcut.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Key {
    pub vk: u16,
    /// On the grey part of the keyboard (arrows, Delete, the Windows key).
    pub extended: bool,
}

/// What this crate asks of a PC.
pub trait Pc: Send + Sync {
    fn windows(&self) -> Vec<WindowInfo>;
    fn window(&self, id: isize) -> Option<WindowInfo>;
    fn window_at(&self, x: i32, y: i32) -> Option<WindowInfo>;
    /// Whether `id` is `to`, or a dialog or menu it owns.
    fn belongs(&self, id: isize, to: isize) -> bool;
    fn pointer(&self) -> (i32, i32);
    fn screen_at(&self, x: i32, y: i32) -> Rect;
    fn picture(&self, w: &WindowInfo) -> Option<image::RgbImage>;
    fn screen_picture(&self, r: Rect) -> Option<image::RgbImage>;
    fn controls(&self, id: isize, max: usize) -> Vec<Control>;
    /// What is at a place, in words: a control's name and its window's. Empty when unknown.
    fn named_at(&self, x: i32, y: i32) -> String;
    /// A small note on top of everything, on show until what comes back is dropped. It takes no
    /// clicks and stays out of pictures.
    fn show_note(&self, text: &str) -> Box<dyn std::any::Any>;
    /// Milliseconds since the person last touched the mouse or keyboard.
    fn person_idle_ms(&self) -> u32;
    fn focus(&self, id: isize) -> bool;
    fn in_front(&self, id: isize) -> bool;
    /// Whether the keyboard is in a password field.
    fn typing_a_secret(&self) -> bool;
    /// What the field with the keyboard holds, where the program says.
    fn field(&self) -> Option<Field>;
    fn click(&self, x: i32, y: i32, right: bool, times: u32) -> bool;
    fn scroll(&self, x: i32, y: i32, lines: i32) -> bool;
    fn type_text(&self, text: &str) -> bool;
    fn press(&self, keys: &[Key]) -> bool;
}

/// The PC Helm runs on.
#[cfg(windows)]
pub struct ThisPc;

#[cfg(windows)]
impl Pc for ThisPc {
    fn windows(&self) -> Vec<WindowInfo> {
        win::windows()
    }
    fn window(&self, id: isize) -> Option<WindowInfo> {
        win::window(id)
    }
    fn window_at(&self, x: i32, y: i32) -> Option<WindowInfo> {
        win::window_at(x, y)
    }
    fn belongs(&self, id: isize, to: isize) -> bool {
        win::belongs(id, to)
    }
    fn pointer(&self) -> (i32, i32) {
        win::pointer()
    }
    fn screen_at(&self, x: i32, y: i32) -> Rect {
        win::screen_at(x, y)
    }
    fn picture(&self, w: &WindowInfo) -> Option<image::RgbImage> {
        win::picture(w)
    }
    fn screen_picture(&self, r: Rect) -> Option<image::RgbImage> {
        win::screen_picture(r)
    }
    fn controls(&self, id: isize, max: usize) -> Vec<Control> {
        win::controls(id, max)
    }
    fn named_at(&self, x: i32, y: i32) -> String {
        win::named_at(x, y)
    }
    fn show_note(&self, text: &str) -> Box<dyn std::any::Any> {
        Box::new(note::Note::show(text))
    }
    fn person_idle_ms(&self) -> u32 {
        win::person_idle_ms()
    }
    fn focus(&self, id: isize) -> bool {
        win::focus(id)
    }
    fn in_front(&self, id: isize) -> bool {
        win::in_front(id)
    }
    fn typing_a_secret(&self) -> bool {
        win::typing_a_secret()
    }
    fn field(&self) -> Option<Field> {
        win::field()
    }
    fn click(&self, x: i32, y: i32, right: bool, times: u32) -> bool {
        win::click(x, y, right, times)
    }
    fn scroll(&self, x: i32, y: i32, lines: i32) -> bool {
        win::scroll(x, y, lines)
    }
    fn type_text(&self, text: &str) -> bool {
        win::type_text(text)
    }
    fn press(&self, keys: &[Key]) -> bool {
        win::press(keys)
    }
}

/// The PC, where there is one this crate can work: Windows only.
pub fn this_pc() -> Option<&'static dyn Pc> {
    #[cfg(windows)]
    return Some(&ThisPc);
    #[cfg(not(windows))]
    None
}
