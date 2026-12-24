//! Blocking the user's keyboard and mouse while the server sends input, with Windows'
//! `BlockInput`. Low-level hooks cannot do it: the game reads raw input, and part of the user's
//! raw mouse and keyboard input gets past them (2026-12-13: 462 of about 3900 mouse events,
//! and a key press). `BlockInput` stops hardware input before raw input is made (2026-12-13:
//! 232 raw mouse events in 3 s unblocked, 1 in 5 s blocked), lets through only `SendInput` from
//! the thread that blocked, and is always ended by Ctrl+Alt+Del.
//!
//! It needs administrator rights, so it runs in a helper: this same exe started with
//! `--input-helper` by the scheduled task "Teardown MCP input" (run with highest privileges;
//! the user creates it once, README "Input block"). The MCP server itself stays unelevated.
//!
//! - Each server creates the pipe `\\.\pipe\teardown-mcp-input-<pid>` and starts the task; one
//!   helper serves every server's pipe (it looks for new ones twice a second) on one worker
//!   thread, which owns the block and sends all input.
//! - The helper serves only a pipe created by an exe in its own folder, and sends input only to
//!   game windows (`diag::one`): an elevated sender must not be usable to drive other windows.
//! - When there is a block is for block.rs to say: a call's, or a test's, which stays between calls
//!   and shows a notice (notice.rs). The worker asks it ten times a second. If the worker itself is
//!   stuck (5 s, or 10 s past the planned length of what it sends), the helper exits, which ends
//!   the block: Windows lifts it when the blocking thread goes.
//! - Ctrl+Alt+Del always ends a block: Windows does that by itself. The helper sees it by the
//!   desktop that Windows shows then, and lets the test's block go for good. No other key can do
//!   it: nothing of what the user presses in a block reaches any program (Pause ends only the
//!   blocks with hooks, input.rs).
//! - What another program sends with `SendInput` in a block is lost like the user's own; a gamepad,
//!   a virtual one too, is not a matter of `BlockInput`.
//!
//! Protocol: one JSON object per line each way. `key` is the session's (broker.rs, "Owner").
//!   {"op": "ping", "build": N}    the first one; an idle helper of an older build answers "replaced" and ends
//!   {"op": "send", "actions": [...], "window": ..., "restore": bool, "key"}  -> {"ok", "report"|"error"}
//!   {"op": "hold", "ms": N, "key"}  block now, until "release" or N ms
//!   {"op": "release", "linger_ms": N}  end the block (or keep it N ms more for a following call)
//!   {"op": "test_start", "key", "what", "pids": [the test's, ...], "ms": N, "front": pid}  a test's block
//!   {"op": "test_state", "key"}  -> {"state": "soon" | "on" | "off", ...}
//!   {"op": "test_done", "key"}

#![allow(non_snake_case)]

use crate::block::Blocks;
use crate::input::Front;
use crate::own_exe::build;
use serde_json::{json, Value};
use std::collections::HashSet;
use std::ffi::c_void;
use std::io::{BufRead, BufReader, Write};
use std::os::windows::io::FromRawHandle;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, LazyLock, Mutex, MutexGuard};
use std::time::{Duration, Instant};

type HANDLE = *mut c_void;

#[link(name = "user32")]
extern "system" {
    fn BlockInput(block: i32) -> i32;
    fn OpenInputDesktop(flags: u32, inherit: i32, access: u32) -> HANDLE;
    fn CloseDesktop(desktop: HANDLE) -> i32;
    fn GetUserObjectInformationW(object: HANDLE, index: i32, info: *mut c_void, len: u32, needed: *mut u32) -> i32;
    fn SetProcessDpiAwarenessContext(ctx: isize) -> i32;
}

#[link(name = "kernel32")]
extern "system" {
    fn CreateNamedPipeW(name: *const u16, open: u32, mode: u32, max: u32, out: u32, inb: u32, timeout: u32, sa: *mut c_void) -> HANDLE;
    fn ConnectNamedPipe(pipe: HANDLE, ov: *mut c_void) -> i32;
    fn CreateFileW(name: *const u16, access: u32, share: u32, sa: *mut c_void, disp: u32, flags: u32, template: HANDLE) -> HANDLE;
    fn GetNamedPipeServerProcessId(pipe: HANDLE, pid: *mut u32) -> i32;
    fn OpenProcess(access: u32, inherit: i32, pid: u32) -> HANDLE;
    fn QueryFullProcessImageNameW(p: HANDLE, flags: u32, name: *mut u16, size: *mut u32) -> i32;
    fn CloseHandle(h: HANDLE) -> i32;
    fn GetLastError() -> u32;
}

const INVALID: HANDLE = -1isize as HANDLE;
pub const TASK: &str = "Teardown MCP input";
const PIPE_PREFIX: &str = "teardown-mcp-input-";
/// The answer of a helper that makes way for the server's newer build: the task starts that one.
const REPLACED: &str = "replaced";

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

// ---------------------------------------------------------------- server side (unelevated)

/// The server's connection to the helper.
pub struct Helper {
    write: std::fs::File,
    read: BufReader<std::fs::File>,
}

impl Helper {
    pub fn connect() -> Result<Helper, String> {
        match Self::connect_once() {
            Err(e) if e == REPLACED => Self::connect_once(),
            r => r,
        }
    }

    /// Create this server's pipe, start the task, and wait up to 5 s for the helper.
    fn connect_once() -> Result<Helper, String> {
        let name = format!(r"\\.\pipe\{PIPE_PREFIX}{}", std::process::id());
        let wname = wide(&name);
        // Duplex, first instance only (nobody else may own this name), byte mode, one instance.
        let pipe = unsafe { CreateNamedPipeW(wname.as_ptr(), 0x3 | 0x0008_0000, 0, 1, 65536, 65536, 0, std::ptr::null_mut()) };
        if pipe == INVALID {
            return Err(format!("could not create the helper pipe (error {})", unsafe { GetLastError() }));
        }
        let (tx, rx) = mpsc::channel();
        let p = pipe as usize;
        std::thread::spawn(move || {
            let ok = unsafe { ConnectNamedPipe(p as HANDLE, std::ptr::null_mut()) } != 0 || unsafe { GetLastError() } == 535;
            let _ = tx.send(ok);
        });
        // A helper already running (serving another server) finds the pipe within 0.5 s.
        let early = rx.recv_timeout(Duration::from_millis(700)).ok();
        if early.is_none() {
            Self::start_task(&wname, pipe)?;
        }
        match early.map(Ok).unwrap_or_else(|| rx.recv_timeout(Duration::from_secs(5))) {
            Ok(true) => {}
            _ => {
                unsafe {
                    let c = CreateFileW(wname.as_ptr(), 0xC000_0000, 0, std::ptr::null_mut(), 3, 0, std::ptr::null_mut());
                    if c != INVALID {
                        CloseHandle(c);
                    }
                    CloseHandle(pipe);
                }
                return Err("the input helper did not connect within 5 s".into());
            }
        }
        let file = unsafe { std::fs::File::from_raw_handle(pipe as _) };
        let read = BufReader::new(file.try_clone().map_err(|e| e.to_string())?);
        let mut h = Helper { write: file, read };
        let pong = h.call(&json!({"op": "ping", "build": build()}))?;
        if pong["error"] == json!(REPLACED) {
            // The pipe closes when that helper has ended.
            let _ = h.read.read_line(&mut String::new());
            return Err(REPLACED.into());
        }
        if pong["ok"] != json!(true) {
            return Err(format!("the input helper answered {pong}"));
        }
        Ok(h)
    }

    fn start_task(wname: &[u16], pipe: HANDLE) -> Result<(), String> {
        use std::os::windows::process::CommandExt;
        let run = std::process::Command::new("schtasks")
            .args(["/run", "/tn", TASK])
            .creation_flags(0x0800_0000)
            .output().map_err(|e| format!("schtasks: {e}"))?;
        if !run.status.success() {
            // Unblock the waiting thread, then give up.
            unsafe {
                let c = CreateFileW(wname.as_ptr(), 0xC000_0000, 0, std::ptr::null_mut(), 3, 0, std::ptr::null_mut());
                if c != INVALID {
                    CloseHandle(c);
                }
                CloseHandle(pipe);
            }
            return Err(format!(
                "the scheduled task \"{TASK}\" is not set up (README, \"Input block\"): {}",
                String::from_utf8_lossy(&run.stderr).trim()
            ));
        }
        Ok(())
    }

    /// One request, one answer. An I/O error means the helper is gone.
    pub fn call(&mut self, req: &Value) -> Result<Value, String> {
        let mut line = req.to_string();
        line.push('\n');
        self.write.write_all(line.as_bytes()).map_err(|e| format!("input helper: {e}"))?;
        let mut answer = String::new();
        let n = self.read.read_line(&mut answer).map_err(|e| format!("input helper: {e}"))?;
        if n == 0 {
            return Err("input helper: the pipe closed".into());
        }
        serde_json::from_str(&answer).map_err(|e| format!("input helper: bad answer: {e}"))
    }
}

// ---------------------------------------------------------------- the helper (elevated)

enum Job {
    Req(usize, Value, mpsc::Sender<Value>),
    Closed(usize),
}

static T0: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
/// While there is a block: when the worker counts as stuck (`now_ms`; 0: no block).
static STUCK_AT: AtomicU64 = AtomicU64::new(0);
/// There is a block, or a test's is about to begin: watch for the user's Ctrl+Alt+Del.
static WATCH: AtomicBool = AtomicBool::new(false);
static USER_BACK: AtomicBool = AtomicBool::new(false);

fn now_ms() -> u64 {
    T0.get_or_init(Instant::now).elapsed().as_millis() as u64
}

/// Does Windows show the user's own desktop? Not the one of Ctrl+Alt+Del, of the locked screen or
/// of a question for an administrator: no input of ours reaches a game there.
fn users_desktop() -> bool {
    unsafe {
        let d = OpenInputDesktop(0, 0, 0x1);
        if d.is_null() {
            return false;
        }
        let mut name = [0u16; 64];
        let ok = GetUserObjectInformationW(d, 2, name.as_mut_ptr() as *mut c_void, std::mem::size_of_val(&name) as u32, std::ptr::null_mut());
        CloseDesktop(d);
        let len = name.iter().position(|c| *c == 0).unwrap_or(0);
        ok != 0 && String::from_utf16_lossy(&name[..len]).eq_ignore_ascii_case("Default")
    }
}

/// The worker's block: `Blocks` says when, this does it.
#[derive(Default)]
struct Blocker {
    blocks: Blocks,
    blocked: bool,
    /// Windows granted the block (it refuses without administrator rights).
    granted: bool,
    /// The test's block has begun and its first steps are done.
    test_on: bool,
    /// The process whose window is to come to the front once the test's block is on.
    front: Option<u32>,
    /// What came of that.
    in_front: Option<Front>,
    /// Until when to lift the block again: behind another desktop the first time may do nothing.
    lift_until: u64,
}

impl Blocker {
    /// Block or lift, as things stand now.
    fn apply(&mut self) {
        let now = now_ms();
        if USER_BACK.swap(false, Ordering::SeqCst) {
            self.blocks.taken_back(now);
        }
        self.blocks.tick(now, &crate::diag::running_since);
        let on = self.blocks.wanted(now);
        if on && !self.blocked {
            self.granted = unsafe { BlockInput(1) } != 0;
        } else if !on && (self.blocked || now < self.lift_until) {
            unsafe { BlockInput(0) };
            if self.blocked {
                self.lift_until = now + 3_000;
            }
        }
        self.blocked = on;
        STUCK_AT.store(if on { now + 5_000 } else { 0 }, Ordering::SeqCst);
        let test_on = self.blocks.test_on(now);
        if test_on && !self.granted {
            self.blocks.end_test("Windows refused BlockInput: the helper does not run with administrator rights (README, \"Input block\")");
            return self.apply();
        }
        if test_on && !self.test_on {
            crate::input::let_go();
        }
        if test_on {
            if let Some(p) = self.front.take() {
                self.in_front = Some(crate::input::bring_to_front(p));
            }
        }
        self.test_on = test_on;
        let notice = self.blocks.notice(now);
        WATCH.store(on || notice.is_some(), Ordering::SeqCst);
        crate::notice::show(notice);
    }

    fn answer(&mut self, id: usize, req: &Value) -> Value {
        let now = now_ms();
        let key = req["key"].as_str().unwrap_or("");
        let op = req["op"].as_str().unwrap_or("");
        if op == "send" || op == "hold" {
            if let Err(e) = self.blocks.may_send(key, now) {
                return json!({"ok": false, "error": e});
            }
        }
        match op {
            "hold" => {
                self.blocks.hold(id, req["ms"].as_u64().unwrap_or(60_000).min(300_000), now);
                self.apply();
                json!({"ok": true, "blocked": self.granted})
            }
            "release" => {
                let linger = req["linger_ms"].as_u64().unwrap_or(0).min(30_000);
                if linger == 0 && self.blocked && !self.test_on {
                    std::thread::sleep(FOCUS_GONE);
                }
                self.blocks.release(linger, now_ms());
                self.apply();
                json!({"ok": true})
            }
            "send" => {
                let Some(actions) = req["actions"].as_array() else {
                    return json!({"ok": false, "error": "actions must be an array"});
                };
                let restore = req["restore"].as_bool().unwrap_or(true);
                let ms = crate::input::planned_ms(actions) + 7_000;
                self.blocks.send_begins(id, ms, now);
                self.apply();
                let blocked = self.granted;
                STUCK_AT.store(now_ms() + ms + 5_000, Ordering::SeqCst);
                crate::input::ESCAPED.store(false, Ordering::SeqCst);
                let r = crate::input::send(actions, req["window"].as_str(), restore);
                self.blocks.send_ends(!restore, now_ms());
                if !self.blocks.wanted(now_ms()) {
                    std::thread::sleep(FOCUS_GONE);
                }
                self.apply();
                match r {
                    Ok(rep) => json!({"ok": true, "report": rep, "blocked": blocked}),
                    Err(e) => json!({"ok": false, "error": e}),
                }
            }
            "test_start" => {
                if !users_desktop() {
                    return json!({"ok": false, "error": "Windows shows its lock screen, the Ctrl+Alt+Del screen or a question for an administrator: no input reaches a game there"});
                }
                let mut processes = Vec::new();
                for p in req["pids"].as_array().into_iter().flatten().filter_map(|p| p.as_u64().map(|p| p as u32)) {
                    match crate::diag::running_since(p) {
                        Some(born) => processes.push((p, born)),
                        None => return json!({"ok": false, "error": format!("no process {p} is running")}),
                    }
                }
                let ms = req["ms"].as_u64().unwrap_or(60_000);
                match self.blocks.test_start(key, req["what"].as_str().unwrap_or(""), processes, ms, now) {
                    Ok(()) => {
                        self.front = req["front"].as_u64().map(|p| p as u32);
                        self.in_front = None;
                        self.apply();
                        json!({"ok": true})
                    }
                    Err(e) => json!({"ok": false, "error": e}),
                }
            }
            "test_state" => {
                let mut v = self.blocks.test_state(key, now);
                v["ok"] = json!(true);
                v["in_front"] = json!(self.in_front.map(|f| match f {
                    Front::There => "there",
                    Front::Coming => "coming",
                    Front::No => "no",
                }));
                v
            }
            "test_done" => {
                let v = self.blocks.test_state(key, now);
                if self.test_on && v["state"] == json!("on") {
                    std::thread::sleep(FOCUS_GONE);
                }
                self.blocks.test_done(key);
                self.apply();
                json!({"ok": true, "was": v})
            }
            _ => json!({"ok": false, "error": format!("unknown op \"{op}\"")}),
        }
    }
}

/// Between giving the focus back and lifting the block. The game notices the focus going a frame or
/// more later: input let through at once still turned its view (2026-12-13).
const FOCUS_GONE: Duration = Duration::from_millis(400);

/// Folder of a process's exe, by pid.
fn exe_dir_of(pid: u32) -> Option<std::path::PathBuf> {
    unsafe {
        let h = OpenProcess(0x1000, 0, pid);
        if h.is_null() {
            return None;
        }
        let mut buf = [0u16; 1024];
        let mut n = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(h, 0, buf.as_mut_ptr(), &mut n);
        CloseHandle(h);
        (ok != 0).then(|| std::path::PathBuf::from(String::from_utf16_lossy(&buf[..n as usize])).parent().map(|p| p.to_path_buf()))?
    }
}

/// The pipes being served. A name comes again: a server whose helper has ended asks the next one by
/// the same name, and its old pipe may still be there when that one starts, though nobody can open it.
fn served() -> MutexGuard<'static, HashSet<String>> {
    static SERVED: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(Default::default);
    SERVED.lock().unwrap_or_else(|e| e.into_inner())
}

fn serve_pipe(id: usize, name: &str, jobs: mpsc::Sender<Job>) {
    let wname = wide(&format!(r"\\.\pipe\{name}"));
    let h = unsafe { CreateFileW(wname.as_ptr(), 0xC000_0000, 0, std::ptr::null_mut(), 3, 0, std::ptr::null_mut()) };
    if h == INVALID {
        return;
    }
    // Only a server run from this exe's folder.
    let mut pid = 0u32;
    let mine = std::env::current_exe().ok().and_then(|p| p.parent().map(|p| p.to_path_buf()));
    let ok = unsafe { GetNamedPipeServerProcessId(h, &mut pid) } != 0 && exe_dir_of(pid).is_some() && exe_dir_of(pid) == mine;
    let file = unsafe { std::fs::File::from_raw_handle(h as _) };
    if !ok {
        return;
    }
    let Ok(rf) = file.try_clone() else { return };
    let mut read = BufReader::new(rf);
    let mut write = file;
    loop {
        let mut line = String::new();
        match read.read_line(&mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        let req: Value = serde_json::from_str(&line).unwrap_or(Value::Null);
        let (tx, rx) = mpsc::channel();
        if jobs.send(Job::Req(id, req, tx)).is_err() {
            break;
        }
        let answer = rx.recv().unwrap_or(json!({"ok": false, "error": "helper worker stopped"}));
        if write.write_all(format!("{answer}\n").as_bytes()).is_err() {
            break;
        }
    }
    let _ = jobs.send(Job::Closed(id));
}

/// `teardown-mcp.exe --input-helper`: serve every server's pipe until none is left for 30 s.
pub fn run_helper() {
    #[link(name = "kernel32")]
    extern "system" {
        fn FreeConsole() -> i32;
    }
    // Started by the task in a console window of its own: drop it.
    unsafe { FreeConsole() };
    unsafe { SetProcessDpiAwarenessContext(-4) }; // the notice's size and place are in real pixels
    now_ms();
    crate::input::BLOCK_USER.store(false, Ordering::SeqCst); // no hooks here: BlockInput does it
    let (jobs_tx, jobs) = mpsc::channel::<Job>();

    // Find servers' pipes.
    {
        let jobs_tx = jobs_tx.clone();
        std::thread::spawn(move || {
            let mut next = 0usize;
            loop {
                if let Ok(rd) = std::fs::read_dir(r"\\.\pipe\") {
                    for e in rd.flatten() {
                        let n = e.file_name().to_string_lossy().to_string();
                        if n.starts_with(PIPE_PREFIX) && served().insert(n.clone()) {
                            next += 1;
                            let tx = jobs_tx.clone();
                            std::thread::spawn(move || {
                                serve_pipe(next, &n, tx);
                                served().remove(&n);
                            });
                        }
                    }
                }
                std::thread::sleep(Duration::from_millis(500));
            }
        });
    }

    // Watchdog: a worker that is stuck in a block ends with the process. And the user's Ctrl+Alt+Del
    // is seen while the worker sends input.
    std::thread::spawn(|| loop {
        std::thread::sleep(Duration::from_millis(100));
        let d = STUCK_AT.load(Ordering::SeqCst);
        if d != 0 && now_ms() > d {
            std::process::exit(3);
        }
        if WATCH.load(Ordering::SeqCst) && !users_desktop() {
            USER_BACK.store(true, Ordering::SeqCst);
            crate::input::ESCAPED.store(true, Ordering::SeqCst);
        }
    });

    let mut b = Blocker::default();
    let mut open = 0i64;
    let mut idle_since = Instant::now();
    loop {
        match jobs.recv_timeout(Duration::from_millis(100)) {
            Ok(Job::Closed(id)) => {
                open -= 1;
                b.blocks.closed(id);
            }
            Ok(Job::Req(_, req, answer)) if req["op"] == json!("ping") && req["build"].as_u64() > Some(build()) && !b.blocks.busy(now_ms()) => {
                let _ = answer.send(json!({"ok": false, "error": REPLACED}));
                std::thread::sleep(Duration::from_millis(100)); // for the answer to go out
                break;
            }
            Ok(Job::Req(_, req, answer)) if req["op"] == json!("ping") => {
                open += 1;
                let _ = answer.send(json!({"ok": true}));
            }
            Ok(Job::Req(id, req, answer)) => {
                let _ = answer.send(b.answer(id, &req));
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(_) => break,
        }
        b.apply();
        if open > 0 || b.blocks.busy(now_ms()) {
            idle_since = Instant::now();
        }
        if idle_since.elapsed() > Duration::from_secs(30) {
            break;
        }
    }
    unsafe { BlockInput(0) };
}
