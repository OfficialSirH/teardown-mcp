//! The notice on the user's screen while a test has their keyboard and mouse (block.rs): without it
//! a blocked PC looks like a broken one. It takes no focus, lets clicks through to the game below
//! it, and is left out of screen captures, so pictures of the game do not show it.

use crate::input::Msg;
use std::ffi::c_void;
use std::sync::Mutex;
use std::time::Duration;

type HANDLE = *mut c_void;

#[link(name = "user32")]
extern "system" {
    fn CreateWindowExW(ex: u32, class: *const u16, name: *const u16, style: u32, x: i32, y: i32, w: i32, h: i32, parent: isize, menu: HANDLE, inst: HANDLE, param: *mut c_void) -> HANDLE;
    fn DestroyWindow(hwnd: HANDLE) -> i32;
    fn SetWindowTextW(hwnd: HANDLE, text: *const u16) -> i32;
    fn SetLayeredWindowAttributes(hwnd: HANDLE, key: u32, alpha: u8, flags: u32) -> i32;
    fn SetWindowDisplayAffinity(hwnd: HANDLE, affinity: u32) -> i32;
    fn SetWindowPos(hwnd: HANDLE, after: isize, x: i32, y: i32, w: i32, h: i32, flags: u32) -> i32;
    fn SendMessageW(hwnd: HANDLE, msg: u32, wparam: usize, lparam: isize) -> isize;
    fn PeekMessageW(msg: *mut Msg, hwnd: HANDLE, min: u32, max: u32, remove: u32) -> i32;
    fn DispatchMessageW(msg: *const Msg) -> isize;
    fn GetSystemMetrics(index: i32) -> i32;
    fn GetDpiForSystem() -> u32;
}

#[link(name = "gdi32")]
extern "system" {
    fn CreateFontW(h: i32, w: i32, esc: i32, orient: i32, weight: i32, italic: u32, underline: u32, strike: u32, charset: u32, out: u32, clip: u32, quality: u32, pitch: u32, face: *const u16) -> HANDLE;
    fn DeleteObject(object: HANDLE) -> i32;
}

struct State {
    text: Option<String>,
    /// The window's thread is at work.
    up: bool,
}

static STATE: Mutex<State> = Mutex::new(State { text: None, up: false });

fn state() -> std::sync::MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

/// What to show now; None: the window's thread is to end.
fn current() -> Option<String> {
    let mut s = state();
    s.up = s.text.is_some();
    s.text.clone()
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Show this, or nothing. Returns at once; the window has a thread of its own.
pub fn show(text: Option<String>) {
    let mut s = state();
    s.text = text;
    if s.text.is_some() && !s.up {
        s.up = true;
        std::thread::spawn(window);
    }
}

fn window() {
    unsafe {
        let scale = |v: i32| v * GetDpiForSystem().max(96) as i32 / 96;
        let (w, h) = (scale(780), scale(46));
        // Topmost, clicks go through (layered and transparent), not in the taskbar, never active.
        const EX: u32 = 0x8 | 0x8_0000 | 0x20 | 0x80 | 0x0800_0000;
        // A popup with a border and centred text.
        const STYLE: u32 = 0x8000_0000 | 0x0080_0000 | 0x1;
        let none = std::ptr::null_mut();
        let x = (GetSystemMetrics(0) - w) / 2;
        let win = CreateWindowExW(EX, wide("STATIC").as_ptr(), std::ptr::null(), STYLE, x, 0, w, h, 0, none, none, none);
        if win.is_null() {
            return;
        }
        let font = CreateFontW(-scale(17), 0, 0, 0, 600, 0, 0, 0, 1, 0, 0, 5, 0, wide("Segoe UI").as_ptr());
        SendMessageW(win, 0x30, font as usize, 0); // WM_SETFONT
        SetLayeredWindowAttributes(win, 0, 235, 0x2);
        SetWindowDisplayAffinity(win, 0x11); // WDA_EXCLUDEFROMCAPTURE
        let mut shown = String::new();
        while let Some(t) = current() {
            if t != shown {
                SetWindowTextW(win, wide(&t).as_ptr());
                // In front again too: the game's window may be topmost itself. No move, no size, no activation.
                SetWindowPos(win, -1, 0, 0, 0, 0, 0x1 | 0x2 | 0x10 | 0x40);
                shown = t;
            }
            let mut msg: Msg = std::mem::zeroed();
            while PeekMessageW(&mut msg, none, 0, 0, 1) != 0 {
                DispatchMessageW(&msg);
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        DestroyWindow(win);
        DeleteObject(font);
    }
}
