//! Keyboard and mouse input for a game window (Windows `SendInput`).
//!
//! The window is brought to the front, events are sent only while it really is the foreground
//! window, and the previous foreground window gets focus back afterwards.
//!
//! After a focus change the game resets its input state when it notices the change, which can
//! be a frame or more later. A mouse button pressed before that was wiped: a 1 s hold sent as
//! the first action sometimes never reached InputDown("usetool") (2026-11-20, multiplayer test
//! host), while the same hold after 300 ms more always did. So after taking focus we wait
//! FOCUS_SETTLE_MS, and the first button press is preceded by a 1-pixel mouse nudge and a short
//! wait.

#![allow(non_snake_case)]

use serde_json::Value;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::Duration;

type HANDLE = *mut c_void;

#[repr(C)]
#[derive(Default)]
struct RECT {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

#[repr(C)]
#[derive(Default)]
struct POINT {
    x: i32,
    y: i32,
}

#[repr(C)]
struct MouseInput {
    dx: i32,
    dy: i32,
    mouse_data: u32,
    flags: u32,
    time: u32,
    extra: usize,
}

#[repr(C)]
struct KeybdInput {
    vk: u16,
    scan: u16,
    flags: u32,
    time: u32,
    extra: usize,
}

// INPUT is a tagged union of 40 bytes on x64; these are its two layouts used here.
#[repr(C)]
struct InputMouse {
    ty: u32,
    mi: MouseInput,
}

#[repr(C)]
struct InputKey {
    ty: u32,
    ki: KeybdInput,
    pad: [u8; 8],
}

#[link(name = "user32")]
extern "system" {
    fn GetForegroundWindow() -> HANDLE;
    fn SetForegroundWindow(hwnd: HANDLE) -> i32;
    fn IsIconic(hwnd: HANDLE) -> i32;
    fn GetClientRect(hwnd: HANDLE, rect: *mut RECT) -> i32;
    fn ClientToScreen(hwnd: HANDLE, pt: *mut POINT) -> i32;
    fn SetCursorPos(x: i32, y: i32) -> i32;
    fn SendInput(count: u32, inputs: *const c_void, size: i32) -> u32;
    fn MapVirtualKeyW(code: u32, map_type: u32) -> u32;
    fn SetProcessDpiAwarenessContext(ctx: isize) -> i32;
    fn SetWindowsHookExW(id: i32, proc_: unsafe extern "system" fn(i32, usize, isize) -> isize, hmod: HANDLE, thread: u32) -> HANDLE;
    fn UnhookWindowsHookEx(hook: HANDLE) -> i32;
    fn CallNextHookEx(hook: HANDLE, code: i32, wparam: usize, lparam: isize) -> isize;
    fn GetMessageW(msg: *mut Msg, hwnd: HANDLE, min: u32, max: u32) -> i32;
    fn PostThreadMessageW(thread: u32, msg: u32, wparam: usize, lparam: isize) -> i32;
    fn CreateWindowExW(ex: u32, class: *const u16, name: *const u16, style: u32, x: i32, y: i32, w: i32, h: i32, parent: isize, menu: HANDLE, inst: HANDLE, param: *mut c_void) -> HANDLE;
    fn DestroyWindow(hwnd: HANDLE) -> i32;
    fn DispatchMessageW(msg: *const Msg) -> isize;
    fn RegisterRawInputDevices(devices: *const RawInputDevice, count: u32, size: u32) -> i32;
    fn GetAsyncKeyState(vk: i32) -> i16;
    fn GetRawInputData(raw: isize, command: u32, data: *mut c_void, size: *mut u32, header_size: u32) -> u32;
}

#[repr(C)]
struct RawInputDevice {
    usage_page: u16,
    usage: u16,
    flags: u32,
    target: HANDLE,
}

/// Physical mouse motion that still reached programs as raw input during the current or last
/// block (events, summed |dx|+|dy|): what the hooks did not stop.
static RAW_LEAK_EVENTS: AtomicU32 = AtomicU32::new(0);
static RAW_LEAK_MOTION: AtomicU32 = AtomicU32::new(0);

#[link(name = "kernel32")]
extern "system" {
    fn GetCurrentThreadId() -> u32;
}

#[repr(C)]
pub struct Msg {
    hwnd: HANDLE,
    message: u32,
    wparam: usize,
    lparam: isize,
    time: u32,
    pt: POINT,
    private: u32,
}

#[repr(C)]
struct KbdLL {
    vk: u32,
    scan: u32,
    flags: u32,
    time: u32,
    extra: usize,
}

#[repr(C)]
struct MouseLL {
    pt: POINT,
    data: u32,
    flags: u32,
    time: u32,
    extra: usize,
}

const WH_KEYBOARD_LL: i32 = 13;
const WH_MOUSE_LL: i32 = 14;
const WM_QUIT: u32 = 0x0012;
const LLKHF_INJECTED: u32 = 0x10;
/// Marker in `dwExtraInfo` of every event this program sends. During a block only events
/// carrying it pass: an "injected" flag alone is not enough, since mouse and keyboard utilities
/// (driver software, remote-desktop and tablet tools) inject the user's own input too.
const MARKER: usize = 0x4D43_5042; // "MCPB"
static SWALLOWED_KEYS: AtomicU32 = AtomicU32::new(0);
static SWALLOWED_MOUSE: AtomicU32 = AtomicU32::new(0);
/// The physical key that ends a block at once: Pause/Break (no game binding uses it).
const VK_PAUSE: u32 = 0x13;

/// Block the user's own keyboard and mouse while input is sent (default true; send_input's
/// `block_user`). Set by the caller before `send`.
pub static BLOCK_USER: AtomicBool = AtomicBool::new(true);
/// Set when the user ended a block (Pause with the hooks, Ctrl+Alt+Del in the helper): the call stops.
pub static ESCAPED: AtomicBool = AtomicBool::new(false);
static HOOK_THREAD: AtomicU32 = AtomicU32::new(0);
/// A block is in place (a caller's `hold`, or a `send` of its own): `send` then starts none.
static ACTIVE: AtomicBool = AtomicBool::new(false);

unsafe extern "system" fn kb_hook(code: i32, wparam: usize, lparam: isize) -> isize {
    if code >= 0 {
        let k = &*(lparam as *const KbdLL);
        if k.extra != MARKER {
            SWALLOWED_KEYS.fetch_add(1, Ordering::Relaxed);
            if k.vk == VK_PAUSE && k.flags & LLKHF_INJECTED == 0 {
                ESCAPED.store(true, Ordering::SeqCst);
                PostThreadMessageW(HOOK_THREAD.load(Ordering::SeqCst), WM_QUIT, 0, 0);
            }
            return 1;
        }
    }
    CallNextHookEx(std::ptr::null_mut(), code, wparam, lparam)
}

unsafe extern "system" fn mouse_hook(code: i32, wparam: usize, lparam: isize) -> isize {
    if code >= 0 {
        let m = &*(lparam as *const MouseLL);
        if m.extra != MARKER {
            SWALLOWED_MOUSE.fetch_add(1, Ordering::Relaxed);
            return 1;
        }
    }
    CallNextHookEx(std::ptr::null_mut(), code, wparam, lparam)
}

/// While alive, the user's physical keyboard and mouse events are swallowed (low-level hooks
/// on their own thread); this program's own SendInput events, marked injected, pass. Ends on
/// drop, on a press of Pause, or after `limit` whatever happens. Ctrl+Alt+Del always works.
pub struct Block {
    thread: Option<std::thread::JoinHandle<()>>,
    tid: u32,
}

impl Block {
    /// Block the user's input for a whole multi-step call (`aim`: moves and the read-backs
    /// between them), up to `limit`; every `send` inside runs under it. None when blocking is
    /// off (`BLOCK_USER`) or the hooks failed to start.
    pub fn hold(limit: Duration) -> Option<Block> {
        if BLOCK_USER.load(Ordering::SeqCst) && !ACTIVE.load(Ordering::SeqCst) {
            Block::start(limit)
        } else {
            None
        }
    }

    fn start(limit: Duration) -> Option<Block> {
        ESCAPED.store(false, Ordering::SeqCst);
        SWALLOWED_KEYS.store(0, Ordering::SeqCst);
        SWALLOWED_MOUSE.store(0, Ordering::SeqCst);
        RAW_LEAK_EVENTS.store(0, Ordering::SeqCst);
        RAW_LEAK_MOTION.store(0, Ordering::SeqCst);
        let (tx, rx) = std::sync::mpsc::channel();
        let thread = std::thread::spawn(move || unsafe {
            let tid = GetCurrentThreadId();
            HOOK_THREAD.store(tid, Ordering::SeqCst);
            // A message-only window that receives raw mouse input in the background, to count
            // physical motion that gets past the hooks.
            let class: Vec<u16> = "STATIC\0".encode_utf16().collect();
            let win = CreateWindowExW(0, class.as_ptr(), std::ptr::null(), 0, 0, 0, 0, 0, -3, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut());
            if !win.is_null() {
                let dev = RawInputDevice { usage_page: 1, usage: 2, flags: 0x100, target: win };
                RegisterRawInputDevices(&dev, 1, std::mem::size_of::<RawInputDevice>() as u32);
            }
            let k = SetWindowsHookExW(WH_KEYBOARD_LL, kb_hook, std::ptr::null_mut(), 0);
            let m = SetWindowsHookExW(WH_MOUSE_LL, mouse_hook, std::ptr::null_mut(), 0);
            let ok = !k.is_null() && !m.is_null();
            let _ = tx.send(if ok { Some(tid) } else { None });
            if ok {
                // The hard limit: a watchdog ends the loop whatever the caller does.
                std::thread::spawn(move || {
                    std::thread::sleep(limit);
                    PostThreadMessageW(tid, WM_QUIT, 0, 0);
                });
                let mut msg: Msg = std::mem::zeroed();
                while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                    if msg.message == 0x00FF {
                        let mut buf = [0u8; 64];
                        let mut size = buf.len() as u32;
                        let n = GetRawInputData(msg.lparam, 0x1000_0003, buf.as_mut_ptr() as *mut c_void, &mut size, 24);
                        if n != u32::MAX && n >= 48 && u32::from_le_bytes(buf[0..4].try_into().unwrap()) == 0 {
                            let device = usize::from_le_bytes(buf[8..16].try_into().unwrap());
                            let dx = i32::from_le_bytes(buf[36..40].try_into().unwrap());
                            let dy = i32::from_le_bytes(buf[40..44].try_into().unwrap());
                            // Our own SendInput arrives with no device.
                            if device != 0 && (dx != 0 || dy != 0) {
                                RAW_LEAK_EVENTS.fetch_add(1, Ordering::Relaxed);
                                RAW_LEAK_MOTION.fetch_add(dx.unsigned_abs() + dy.unsigned_abs(), Ordering::Relaxed);
                            }
                        }
                    }
                    DispatchMessageW(&msg);
                }
            }
            if !k.is_null() {
                UnhookWindowsHookEx(k);
            }
            if !m.is_null() {
                UnhookWindowsHookEx(m);
            }
            if !win.is_null() {
                let dev = RawInputDevice { usage_page: 1, usage: 2, flags: 0x1, target: std::ptr::null_mut() };
                RegisterRawInputDevices(&dev, 1, std::mem::size_of::<RawInputDevice>() as u32);
                DestroyWindow(win);
            }
        });
        match rx.recv_timeout(Duration::from_secs(2)) {
            Ok(Some(tid)) => {
                ACTIVE.store(true, Ordering::SeqCst);
                Some(Block { thread: Some(thread), tid })
            }
            _ => None,
        }
    }
}

impl Drop for Block {
    fn drop(&mut self) {
        unsafe {
            PostThreadMessageW(self.tid, WM_QUIT, 0, 0);
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        ACTIVE.store(false, Ordering::SeqCst);
    }
}

/// The window that had the focus before a chain of calls with restore_focus false.
static CHAIN_ORIGIN: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// What the current or last block swallowed: (key events, mouse events).
pub fn swallowed() -> (u32, u32) {
    (SWALLOWED_KEYS.load(Ordering::SeqCst), SWALLOWED_MOUSE.load(Ordering::SeqCst))
}

/// Rough length of a call's actions, for the block's hard limit.
pub fn planned_ms(actions: &[Value]) -> u64 {
    actions
        .iter()
        .map(|a| 120 + a["hold_ms"].as_u64().unwrap_or(0) + a["wait_ms"].as_u64().unwrap_or(0).min(5000))
        .sum()
}

const KEYEVENTF_EXTENDEDKEY: u32 = 0x1;
const KEYEVENTF_KEYUP: u32 = 0x2;
const KEYEVENTF_SCANCODE: u32 = 0x8;

/// Key name -> (virtual key, extended).
fn vk(name: &str) -> Option<(u32, bool)> {
    let n = name.to_lowercase();
    let b = n.as_bytes();
    if b.len() == 1 && (b[0].is_ascii_lowercase() || b[0].is_ascii_digit()) {
        return Some((b[0].to_ascii_uppercase() as u32, false));
    }
    if let Some(num) = n.strip_prefix('f').and_then(|x| x.parse::<u32>().ok()) {
        if (1..=12).contains(&num) {
            return Some((0x70 + num - 1, false));
        }
    }
    Some(match n.as_str() {
        "space" => (0x20, false),
        "enter" | "return" => (0x0D, false),
        "esc" | "escape" => (0x1B, false),
        "tab" => (0x09, false),
        "backspace" => (0x08, false),
        "shift" => (0xA0, false),
        "ctrl" | "control" => (0xA2, false),
        "alt" => (0xA4, false),
        "up" => (0x26, true),
        "down" => (0x28, true),
        "left" => (0x25, true),
        "right" => (0x27, true),
        "delete" => (0x2E, true),
        "home" => (0x24, true),
        "end" => (0x23, true),
        "pageup" => (0x21, true),
        "pagedown" => (0x22, true),
        _ => return None,
    })
}

unsafe fn key(code: u32, extended: bool, up: bool) {
    let scan = MapVirtualKeyW(code, 0) as u16;
    let mut flags = KEYEVENTF_SCANCODE;
    if extended {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    if up {
        flags |= KEYEVENTF_KEYUP;
    }
    let input = InputKey { ty: 1, ki: KeybdInput { vk: 0, scan, flags, time: 0, extra: MARKER }, pad: [0; 8] };
    SendInput(1, &input as *const _ as *const c_void, std::mem::size_of::<InputKey>() as i32);
}

unsafe fn mouse(flags: u32, dx: i32, dy: i32, data: u32) {
    let input = InputMouse { ty: 0, mi: MouseInput { dx, dy, mouse_data: data, flags, time: 0, extra: MARKER } };
    SendInput(1, &input as *const _ as *const c_void, std::mem::size_of::<InputMouse>() as i32);
}

/// What came of bringing a window to the front.
#[derive(Clone, Copy, PartialEq)]
pub enum Front {
    There,
    /// Windows agreed, but nothing is to be seen of it yet: a window gets there only once its own
    /// program handles its messages, which it does not while it waits for our answer.
    Coming,
    No,
}

/// Bring `hwnd` to the front. Windows refuses a plain SetForegroundWindow from a background
/// process; a tap of Alt lifts that restriction. `there`: whether it is in front now.
unsafe fn focus(hwnd: HANDLE, there: impl Fn() -> bool) -> Front {
    let mut agreed = false;
    for _ in 0..4 {
        if there() {
            return Front::There;
        }
        key(0xA4, false, false);
        key(0xA4, false, true);
        agreed = SetForegroundWindow(hwnd) != 0;
        std::thread::sleep(Duration::from_millis(120));
    }
    // Not there yet, but one was seen to come after this (2026-12-24): just late, or when the next
    // input came. So a little longer, with a nudge of the mouse now and then.
    for i in 0..50 {
        if there() {
            return Front::There;
        }
        if i % 10 == 0 {
            mouse(0x0001, 1, 0, 0);
            mouse(0x0001, -1, 0, 0);
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    match (there(), agreed) {
        (true, _) => Front::There,
        (_, true) => Front::Coming,
        _ => Front::No,
    }
}

/// Let go every key and mouse button that is down. What the user holds when a long block begins
/// would stay down for the game: their letting go is blocked too.
pub fn let_go() {
    for vk in 1..0xFFu32 {
        // Shift, Ctrl and Alt: their left and right have codes of their own.
        if matches!(vk, 3 | 7 | 0x10..=0x12) || unsafe { GetAsyncKeyState(vk as i32) } >= 0 {
            continue;
        }
        unsafe {
            match vk {
                1 => mouse(0x0004, 0, 0, 0),
                2 => mouse(0x0010, 0, 0, 0),
                4 => mouse(0x0040, 0, 0, 0),
                5 | 6 => mouse(0x0100, 0, 0, vk - 4),
                // Page keys and arrows, Insert, Delete, the Windows keys, Divide, right Ctrl and Alt.
                _ => key(vk, matches!(vk, 0x21..=0x28 | 0x2D | 0x2E | 0x5B..=0x5D | 0x6F | 0xA3 | 0xA5), true),
            }
        }
    }
}

/// Bring a process's window to the front, as `send` does with the game's.
/// (`AllowSetForegroundWindow`, to let the process do it by itself, is refused here: 2026-12-24.)
pub fn bring_to_front(pid: u32) -> Front {
    // Any window of it counts: a program may hand the front on to another of its own.
    let there = || crate::diag::process_of(unsafe { GetForegroundWindow() }) == pid;
    crate::diag::window_of(pid).map_or(Front::No, |w| unsafe { focus(w, there) })
}

/// Wait after the window had to be brought to the front (it already was: SETTLE_MS).
const FOCUS_SETTLE_MS: u64 = 400;
const SETTLE_MS: u64 = 60;

fn sleep_ms(ms: u64) {
    std::thread::sleep(Duration::from_millis(ms));
}

/// Run the actions. Returns a short report of what was sent.
pub fn send(actions: &[Value], window: Option<&str>, restore: bool) -> Result<String, String> {
    send_hooked(actions, window, restore, &mut |_, _| {})
}

/// `send`, calling `before_move(dx, dy)` before each `move` action (send_input uses it to move
/// the bridge's view lock by the same angle first).
pub fn send_hooked(
    actions: &[Value],
    window: Option<&str>,
    restore: bool,
    before_move: &mut dyn FnMut(i32, i32),
) -> Result<String, String> {
    if actions.is_empty() {
        return Err("no actions".into());
    }
    if actions.len() > 60 {
        return Err("at most 60 actions per call".into());
    }
    unsafe {
        SetProcessDpiAwarenessContext(-4);
        let hwnd: HANDLE = crate::diag::one(window, &["TD - Host", "Teardown"])?.hwnd;
        if IsIconic(hwnd) != 0 {
            return Err("the game window is minimized".into());
        }
        // Keep the user's own keyboard and mouse out while this runs (Pause ends it).
        let _block = if BLOCK_USER.load(Ordering::SeqCst) && !ACTIVE.load(Ordering::SeqCst) {
            Block::start(Duration::from_millis(planned_ms(actions) + FOCUS_SETTLE_MS + 5000))
        } else {
            None
        };
        let mut previous = GetForegroundWindow();
        let already = previous == hwnd;
        // A chain of calls with restore_focus false leaves the game in front: the window that
        // had the focus before the chain's first call is the one to give it back to.
        if previous != hwnd {
            CHAIN_ORIGIN.store(previous as usize, Ordering::SeqCst);
        } else {
            let o = CHAIN_ORIGIN.load(Ordering::SeqCst);
            if o != 0 {
                previous = o as HANDLE;
            }
        }
        if focus(hwnd, || GetForegroundWindow() == hwnd) != Front::There {
            return Err("could not bring the game window to the front; no input was sent".into());
        }
        sleep_ms(if already { SETTLE_MS } else { FOCUS_SETTLE_MS });
        let mut primed = already;
        // Before the first mouse button press of a call: a harmless 1-pixel nudge the game has to
        // process, then a short wait (see the module comment).
        let prime = |primed: &mut bool| {
            if !*primed {
                mouse(0x0001, 1, 0, 0);
                mouse(0x0001, -1, 0, 0);
                sleep_ms(80);
                *primed = true;
            }
        };

        let mut rc = RECT::default();
        GetClientRect(hwnd, &mut rc);
        let mut origin = POINT::default();
        ClientToScreen(hwnd, &mut origin);

        let mut done = Vec::new();
        if BLOCK_USER.load(Ordering::SeqCst) {
            done.push(if ACTIVE.load(Ordering::SeqCst) { "user input blocked".to_string() } else { "user input NOT blocked (hooks failed to start)".to_string() });
        }
        let mut failure = None;
        // Buttons and keys pressed by {"down": ...} and not yet let go by {"up": ...}: (name, release).
        let mut held: Vec<(String, Box<dyn Fn()>)> = Vec::new();
        for a in actions {
            if ESCAPED.load(Ordering::SeqCst) {
                failure = Some("stopped: the user ended the input block (Pause or Ctrl+Alt+Del)".to_string());
                break;
            }
            // Never type into another window: stop the moment the game loses focus.
            if GetForegroundWindow() != hwnd {
                failure = Some("the game window lost focus; stopped".to_string());
                break;
            }
            let hold = a["hold_ms"].as_u64().unwrap_or(60).clamp(10, 5000);
            if let Some(name) = a["key"].as_str() {
                // "shift+alt+f3": press in order, release in reverse.
                let codes: Option<Vec<(u32, bool)>> = name.split('+').map(|k| vk(k.trim())).collect();
                let Some(codes) = codes else {
                    failure = Some(format!("unknown key in \"{name}\""));
                    break;
                };
                for &(code, ext) in &codes {
                    key(code, ext, false);
                    sleep_ms(20);
                }
                sleep_ms(hold);
                for &(code, ext) in codes.iter().rev() {
                    key(code, ext, true);
                    sleep_ms(20);
                }
                done.push(format!("key {name} ({hold} ms)"));
            } else if let Some(button) = a["click"].as_str() {
                if let (Some(x), Some(y)) = (a["x"].as_f64(), a["y"].as_f64()) {
                    let px = origin.x + (x.clamp(0.0, 1.0) * (rc.right - rc.left) as f64) as i32;
                    let py = origin.y + (y.clamp(0.0, 1.0) * (rc.bottom - rc.top) as f64) as i32;
                    SetCursorPos(px, py);
                    // A small real movement so the game notices the new cursor position.
                    mouse(0x0001, 1, 0, 0);
                    mouse(0x0001, -1, 0, 0);
                    sleep_ms(80);
                }
                let (down, up) = match button {
                    "right" => (0x0008, 0x0010),
                    "middle" => (0x0020, 0x0040),
                    _ => (0x0002, 0x0004),
                };
                prime(&mut primed);
                mouse(down, 0, 0, 0);
                sleep_ms(hold);
                mouse(up, 0, 0, 0);
                done.push(format!("{button} click ({hold} ms)"));
            } else if let (Some(from), Some(to)) = (a["drag"].as_array(), a["to"].as_array()) {
                let at = |v: &Vec<Value>| -> (i32, i32) {
                    let x = v.first().and_then(Value::as_f64).unwrap_or(0.5).clamp(0.0, 1.0);
                    let y = v.get(1).and_then(Value::as_f64).unwrap_or(0.5).clamp(0.0, 1.0);
                    (
                        origin.x + (x * (rc.right - rc.left) as f64) as i32,
                        origin.y + (y * (rc.bottom - rc.top) as f64) as i32,
                    )
                };
                let (x0, y0) = at(from);
                let (x1, y1) = at(to);
                SetCursorPos(x0, y0);
                mouse(0x0001, 1, 0, 0);
                mouse(0x0001, -1, 0, 0);
                sleep_ms(80);
                prime(&mut primed);
                mouse(0x0002, 0, 0, 0);
                sleep_ms(60);
                let steps = 12;
                for i in 1..=steps {
                    SetCursorPos(x0 + (x1 - x0) * i / steps, y0 + (y1 - y0) * i / steps);
                    mouse(0x0001, 1, 0, 0);
                    mouse(0x0001, -1, 0, 0);
                    sleep_ms(hold / steps as u64 + 10);
                }
                sleep_ms(60);
                mouse(0x0004, 0, 0, 0);
                done.push("drag".to_string());
            } else if let Some(m) = a["move"].as_array() {
                let dx = m.first().and_then(Value::as_i64).unwrap_or(0) as i32;
                let dy = m.get(1).and_then(Value::as_i64).unwrap_or(0) as i32;
                before_move(dx, dy);
                // In steps: one huge jump is often clamped or ignored.
                let steps = ((dx.abs().max(dy.abs()) / 40) + 1).min(100);
                for i in 1..=steps {
                    mouse(0x0001, dx * i / steps - dx * (i - 1) / steps, dy * i / steps - dy * (i - 1) / steps, 0);
                    sleep_ms(8);
                }
                done.push(format!("mouse move {dx},{dy}"));
            } else if let Some(n) = a["scroll"].as_i64() {
                mouse(0x0800, 0, 0, (n as i32 * 120) as u32);
                done.push(format!("scroll {n}"));
            } else if let Some(name) = a["down"].as_str() {
                if held.iter().any(|h| h.0 == name) {
                    failure = Some(format!("\"{name}\" is already down"));
                    break;
                }
                let release: Box<dyn Fn()> = match name {
                    "left" | "right" | "middle" => {
                        let (down, up) = match name {
                            "right" => (0x0008, 0x0010),
                            "middle" => (0x0020, 0x0040),
                            _ => (0x0002, 0x0004),
                        };
                        prime(&mut primed);
                        mouse(down, 0, 0, 0);
                        Box::new(move || mouse(up, 0, 0, 0))
                    }
                    _ => {
                        let codes: Option<Vec<(u32, bool)>> = name.split('+').map(|k| vk(k.trim())).collect();
                        let Some(codes) = codes else {
                            failure = Some(format!("unknown key or button in \"{name}\""));
                            break;
                        };
                        for &(code, ext) in &codes {
                            key(code, ext, false);
                            sleep_ms(20);
                        }
                        Box::new(move || {
                            for &(code, ext) in codes.iter().rev() {
                                key(code, ext, true);
                                sleep_ms(20);
                            }
                        })
                    }
                };
                held.push((name.to_string(), release));
                done.push(format!("{name} down"));
            } else if let Some(name) = a["up"].as_str() {
                let Some(i) = held.iter().position(|h| h.0 == name) else {
                    failure = Some(format!("\"{name}\" is not down (only what {{\"down\"}} pressed in this call can go up)"));
                    break;
                };
                (held.remove(i).1)();
                done.push(format!("{name} up"));
            } else if let Some(ms) = a["wait_ms"].as_u64() {
                sleep_ms(ms.min(5000));
                done.push(format!("wait {ms} ms"));
            } else {
                failure = Some(format!("unknown action {a}"));
                break;
            }
            sleep_ms(40);
        }
        // Never leave a button or key down after the call.
        for (name, release) in held.drain(..).rev() {
            release();
            done.push(format!("{name} up (end of call)"));
        }
        if restore {
            CHAIN_ORIGIN.store(0, Ordering::SeqCst);
        }
        if restore && !previous.is_null() && previous != hwnd {
            sleep_ms(60);
            key(0xA4, false, false);
            key(0xA4, false, true);
            SetForegroundWindow(previous);
            // Keep the block until the game has seen the focus go: it notices a frame or more
            // later, and mouse movement in between still turned the view (3-7 degrees with
            // the block released at once, 2026-12-13).
            if _block.is_some() {
                for _ in 0..25 {
                    if GetForegroundWindow() != hwnd {
                        break;
                    }
                    sleep_ms(20);
                }
                sleep_ms(300);
            }
        }
        if BLOCK_USER.load(Ordering::SeqCst) {
            let (k, m) = swallowed();
            if k + m > 0 {
                done.push(format!("blocked {k} key and {m} mouse events of the user"));
            }
            let (le, lm) = (RAW_LEAK_EVENTS.load(Ordering::SeqCst), RAW_LEAK_MOTION.load(Ordering::SeqCst));
            if le > 0 {
                done.push(format!("{le} physical mouse events ({lm} px) still reached raw input"));
            }
        }
        match failure {
            Some(f) => Err(format!("{f}. Sent before that: {}", done.join(", "))),
            None => Ok(done.join(", ")),
        }
    }
}
