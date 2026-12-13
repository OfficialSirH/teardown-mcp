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
//! - The block ends: with the call; after a call with restore_focus false, at the next call or
//!   after 15 s; at its deadline (the call's planned length plus 5 s) checked ten times a
//!   second; and if the worker is still busy 5 s past the deadline, the helper exits, which
//!   ends the block (Windows lifts it when the blocking thread goes). It also ends when the
//!   server's pipe closes, and Ctrl+Alt+Del always ends it.
//!
//! Protocol: one JSON object per line each way.
//!   {"op": "send", "actions": [...], "window": ..., "restore": bool}  -> {"ok", "report"|"error"}
//!   {"op": "hold", "ms": N}       block now, until "release" or N ms
//!   {"op": "release", "linger_ms": N}  end the block (or keep it N ms more for a following call)

#![allow(non_snake_case)]

use serde_json::{json, Value};
use std::ffi::c_void;
use std::io::{BufRead, BufReader, Write};
use std::os::windows::io::FromRawHandle;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

type HANDLE = *mut c_void;

#[link(name = "user32")]
extern "system" {
    fn BlockInput(block: i32) -> i32;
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
    /// Create this server's pipe, start the task, and wait up to 5 s for the helper.
    pub fn connect() -> Result<Helper, String> {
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
        let pong = h.call(&json!({"op": "ping"}))?;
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

/// Ms since the worker last finished a step, and the block's deadline (ms since start, 0: none).
static T0: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
static DEADLINE: AtomicU64 = AtomicU64::new(0);
static BLOCK_OK: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn now_ms() -> u64 {
    T0.get_or_init(Instant::now).elapsed().as_millis() as u64
}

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

fn serve_pipe(id: usize, name: String, jobs: mpsc::Sender<Job>) {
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
    now_ms();
    crate::input::BLOCK_USER.store(false, Ordering::SeqCst); // no hooks here: BlockInput does it
    let (jobs_tx, jobs) = mpsc::channel::<Job>();

    // Find servers' pipes.
    {
        let jobs_tx = jobs_tx.clone();
        std::thread::spawn(move || {
            let mut seen = std::collections::HashSet::new();
            let mut next = 0usize;
            loop {
                if let Ok(rd) = std::fs::read_dir(r"\\.\pipe\") {
                    for e in rd.flatten() {
                        let n = e.file_name().to_string_lossy().to_string();
                        if n.starts_with(PIPE_PREFIX) && seen.insert(n.clone()) {
                            next += 1;
                            let tx = jobs_tx.clone();
                            std::thread::spawn(move || serve_pipe(next, n, tx));
                        }
                    }
                }
                std::thread::sleep(Duration::from_millis(500));
            }
        });
    }

    // Watchdog: a block that outlives its deadline by 5 s (the worker is stuck) ends with the
    // process.
    std::thread::spawn(|| loop {
        std::thread::sleep(Duration::from_millis(200));
        let d = DEADLINE.load(Ordering::SeqCst);
        if d != 0 && now_ms() > d + 5000 {
            std::process::exit(3);
        }
    });

    let mut blocked = false;
    let mut owner = 0usize;
    let mut held = false;
    let mut open = 0i64;
    let mut idle_since = Instant::now();
    // `blocked`: we asked for the block; `BLOCK_OK`: Windows granted it (it refuses without
    // administrator rights).
    let set_block = |on: bool, blocked: &mut bool| {
        if on != *blocked {
            let ok = unsafe { BlockInput(on as i32) } != 0;
            if on {
                BLOCK_OK.store(ok, Ordering::SeqCst);
            }
            *blocked = on;
        }
        if !on {
            DEADLINE.store(0, Ordering::SeqCst);
        }
    };
    loop {
        match jobs.recv_timeout(Duration::from_millis(100)) {
            Ok(Job::Closed(id)) => {
                open -= 1;
                if blocked && owner == id {
                    set_block(false, &mut blocked);
                    held = false;
                }
            }
            Ok(Job::Req(id, req, answer)) => {
                if req["op"] == json!("ping") {
                    open += 1;
                    let _ = answer.send(json!({"ok": true}));
                    continue;
                }
                let r = match req["op"].as_str() {
                    Some("hold") => {
                        let ms = req["ms"].as_u64().unwrap_or(60_000).min(300_000);
                        set_block(true, &mut blocked);
                        owner = id;
                        held = true;
                        DEADLINE.store(now_ms() + ms, Ordering::SeqCst);
                        json!({"ok": true, "blocked": BLOCK_OK.load(Ordering::SeqCst)})
                    }
                    Some("release") => {
                        let linger = req["linger_ms"].as_u64().unwrap_or(0).min(30_000);
                        held = false;
                        if blocked && linger == 0 {
                            std::thread::sleep(Duration::from_millis(400));
                        }
                        if linger > 0 && blocked {
                            DEADLINE.store(now_ms() + linger, Ordering::SeqCst);
                        } else {
                            set_block(false, &mut blocked);
                        }
                        json!({"ok": true})
                    }
                    Some("send") => {
                        let Some(actions) = req["actions"].as_array() else {
                            let _ = answer.send(json!({"ok": false, "error": "actions must be an array"}));
                            continue;
                        };
                        let restore = req["restore"].as_bool().unwrap_or(true);
                        let planned = crate::input::planned_ms(actions) + 2000;
                        // Block (or keep the block of a hold or a previous call).
                        set_block(true, &mut blocked);
                        owner = id;
                        let end = now_ms() + planned + 5000;
                        if DEADLINE.load(Ordering::SeqCst) < end {
                            DEADLINE.store(end, Ordering::SeqCst);
                        }
                        let was_blocked = BLOCK_OK.load(Ordering::SeqCst);
                        let r = crate::input::send(actions, req["window"].as_str(), restore);
                        if !held {
                            if restore {
                                // The game notices the focus going a frame or more later: input
                                // let through at once still turned its view (2026-12-13).
                                std::thread::sleep(Duration::from_millis(400));
                                set_block(false, &mut blocked);
                            } else {
                                // More input follows: keep the block until the next call.
                                DEADLINE.store(now_ms() + 15_000, Ordering::SeqCst);
                            }
                        }
                        match r {
                            Ok(rep) => json!({"ok": true, "report": rep, "blocked": was_blocked}),
                            Err(e) => json!({"ok": false, "error": e}),
                        }
                    }
                    _ => json!({"ok": false, "error": format!("unknown op {}", req["op"])}),
                };
                let _ = answer.send(r);
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(_) => break,
        }
        // Deadline passed (a call that gave up, a linger after restore_focus false).
        let d = DEADLINE.load(Ordering::SeqCst);
        if blocked && d != 0 && now_ms() > d {
            set_block(false, &mut blocked);
            held = false;
        }
        if open > 0 {
            idle_since = Instant::now();
        }
        if open <= 0 && idle_since.elapsed() > Duration::from_secs(30) {
            break;
        }
    }
    set_block(false, &mut blocked);
}
