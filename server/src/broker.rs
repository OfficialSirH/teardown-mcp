//! One broker per PC, so that several sessions can run game tests at the same time.
//!
//! Every MCP server asks it before it starts a test. The broker (this same exe with `--broker`,
//! started by the first server that needs it) hands out *leases*: a slot number (log file names,
//! screen quarters), an address for a dedicated host, and the memory the test may use. A request
//! that does not fit waits in line, first come first served, and starts as soon as there is room.
//!
//! - **Owner**: a lease belongs to a session, not to a server process: the nearest `claude.exe`
//!   above the server (so `tools/mcp_call.py` run by a session shares that session's lease), or
//!   what TEARDOWN_MCP_SESSION names ("name" or "name@pid": the process it lives and dies with).
//!   An add-on program (addons.rs) that holds much memory has a lease of its own next to the
//!   session's test, which lives as long as the server that started it.
//! - **Room**: free memory (RAM, commit charge, video memory) minus a reserve for the user, minus
//!   what tests that are still loading will take. What a level really took is remembered
//!   (`mcp_costs.json`) and used the next time. `mcp_limits.json` overrides the limits.
//! - **Routing**: a test client always connects to this PC's first address, port 8000; an address
//!   on its command line is ignored. The broker listens there while a lease needs it, looks up
//!   which process the connection comes from, and joins it to the host of that process's lease.
//!   Dedicated hosts listen on 127.0.77.<slot>, port 8000 (127.0.0.x stays
//!   free for programs that pick an address themselves). The game's own test host always
//!   listens on 0.0.0.0:8000. Several can (they share the port), but a connection goes to the one
//!   that has listened longest (measured 2026-12-24), so only one of them can have clients: any
//!   others are hosts alone (players 1), started after it.
//! - **Input**: keyboard, mouse and focus exist once: `input` / `input_done` give turns, a call
//!   each. `input_hold` / `input_free` keep them for one session until a process ends
//!   (`block_input`); its calls take turns within that.
//! - **Clean-up**: a lease whose processes are all gone ends by itself. When the owner's session
//!   has ended, its test is closed: after a minute if somebody waits, else after half an hour. A
//!   test of a living session is never closed.
//!
//! Protocol: one JSON object per line each way over `\\.\pipe\teardown-mcp-broker`; a waiting
//! request gets `{"wait": "..."}` lines before its answer.

#![allow(non_snake_case, clippy::upper_case_acronyms)]

use serde_json::{json, Value};
use std::collections::HashMap;
use std::ffi::c_void;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::os::windows::io::FromRawHandle;
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

type HANDLE = *mut c_void;
const INVALID: HANDLE = -1isize as HANDLE;
const PIPE: &str = r"\\.\pipe\teardown-mcp-broker";
/// The port the game's test host listens on and its test client connects to.
pub const GAME_PORT: u16 = 8000;

#[link(name = "kernel32")]
extern "system" {
    fn CreateNamedPipeW(name: *const u16, open: u32, mode: u32, max: u32, out: u32, inb: u32, timeout: u32, sa: *mut c_void) -> HANDLE;
    fn ConnectNamedPipe(pipe: HANDLE, ov: *mut c_void) -> i32;
    fn CreateFileW(name: *const u16, access: u32, share: u32, sa: *mut c_void, disp: u32, flags: u32, template: HANDLE) -> HANDLE;
    fn GetLastError() -> u32;
    fn CloseHandle(h: HANDLE) -> i32;
    fn GlobalMemoryStatusEx(m: *mut MEMORYSTATUSEX) -> i32;
    fn CreateToolhelp32Snapshot(flags: u32, pid: u32) -> HANDLE;
    fn Process32FirstW(h: HANDLE, e: *mut PROCESSENTRY32W) -> i32;
    fn Process32NextW(h: HANDLE, e: *mut PROCESSENTRY32W) -> i32;
}

#[link(name = "iphlpapi")]
extern "system" {
    fn GetExtendedTcpTable(table: *mut u32, size: *mut u32, order: i32, af: u32, class: u32, reserved: u32) -> u32;
}

#[link(name = "ws2_32")]
extern "system" {
    fn gethostbyname(name: *const u8) -> *const HOSTENT;
}

#[link(name = "pdh")]
extern "system" {
    fn PdhOpenQueryW(source: *const u16, user: usize, query: *mut HANDLE) -> u32;
    fn PdhAddEnglishCounterW(query: HANDLE, path: *const u16, user: usize, counter: *mut HANDLE) -> u32;
    fn PdhCollectQueryData(query: HANDLE) -> u32;
    fn PdhGetFormattedCounterArrayW(counter: HANDLE, format: u32, size: *mut u32, count: *mut u32, items: *mut PDH_ITEM) -> u32;
    fn PdhCloseQuery(query: HANDLE) -> u32;
}

/// PDH_FMT_COUNTERVALUE_ITEM_W with a 64-bit integer value.
#[allow(non_camel_case_types)]
#[repr(C)]
#[derive(Clone, Copy)]
struct PDH_ITEM {
    name: *const u16,
    status: u32,
    value: i64,
}

#[repr(C)]
struct HOSTENT {
    name: *const u8,
    aliases: *const *const u8,
    addrtype: i16,
    length: i16,
    addr_list: *const *const u8,
}

#[repr(C)]
#[derive(Default)]
struct MEMORYSTATUSEX {
    len: u32,
    load: u32,
    total_phys: u64,
    avail_phys: u64,
    total_commit: u64,
    avail_commit: u64,
    total_virtual: u64,
    avail_virtual: u64,
    avail_ext: u64,
}

#[repr(C)]
struct PROCESSENTRY32W {
    size: u32,
    usage: u32,
    pid: u32,
    heap: usize,
    module: u32,
    threads: u32,
    parent: u32,
    pri: i32,
    flags: u32,
    exe: [u16; 260],
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn dir() -> PathBuf {
    std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_default().join("Teardown")
}

// ---------------------------------------------------------------- what Windows knows

/// Every process: (pid, parent pid, exe file name in lower case).
fn processes() -> Vec<(u32, u32, String)> {
    let mut out = Vec::new();
    unsafe {
        let snap = CreateToolhelp32Snapshot(2, 0); // TH32CS_SNAPPROCESS
        if snap == INVALID {
            return out;
        }
        let mut e: PROCESSENTRY32W = std::mem::zeroed();
        e.size = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        let mut ok = Process32FirstW(snap, &mut e);
        while ok != 0 {
            let n = e.exe.iter().position(|&c| c == 0).unwrap_or(e.exe.len());
            out.push((e.pid, e.parent, String::from_utf16_lossy(&e.exe[..n]).to_lowercase()));
            ok = Process32NextW(snap, &mut e);
        }
        CloseHandle(snap);
    }
    out
}

/// The process at this PC's other end of our connection from local port `mine` to `there`.
fn process_behind(there: SocketAddr, mine: u16) -> Option<u32> {
    tcp_table().iter().find(|r| r[2] as u16 == there.port().to_be() && r[4] as u16 == mine.to_be() && r[0] == 5).map(|r| r[5])
}

/// IPv4 TCP rows: (state, local address, local port, owner pid). State 2: listening.
fn tcp_rows() -> Vec<(u32, Ipv4Addr, u16, u32)> {
    tcp_table().iter().map(|r| (r[0], Ipv4Addr::from(r[1].to_ne_bytes()), u16::from_be(r[2] as u16), r[5])).collect()
}

/// Windows' rows: state, local address, local port, remote address, remote port, pid.
fn tcp_table() -> Vec<[u32; 6]> {
    let mut size = 0u32;
    for _ in 0..5 {
        let mut buf = vec![0u32; size as usize / 4 + 256];
        size = (buf.len() * 4) as u32;
        // AF_INET, TCP_TABLE_OWNER_PID_ALL
        let r = unsafe { GetExtendedTcpTable(buf.as_mut_ptr(), &mut size, 0, 2, 5, 0) };
        if r == 122 {
            continue; // too small: `size` is what it needs now
        }
        if r != 0 {
            break;
        }
        let n = buf[0] as usize;
        return buf[1..].chunks_exact(6).take(n).map(|r| [r[0], r[1], r[2], r[3], r[4], r[5]]).collect();
    }
    Vec::new()
}

/// Video memory each process has on the graphics card, in MB, from Windows' own counters.
fn vram_by_process() -> HashMap<u32, u64> {
    let mut out = HashMap::new();
    unsafe {
        let mut query = std::ptr::null_mut();
        if PdhOpenQueryW(std::ptr::null(), 0, &mut query) != 0 {
            return out;
        }
        let mut counter = std::ptr::null_mut();
        let path = wide(r"\GPU Process Memory(*)\Dedicated Usage");
        if PdhAddEnglishCounterW(query, path.as_ptr(), 0, &mut counter) == 0 && PdhCollectQueryData(query) == 0 {
            const LARGE: u32 = 0x400;
            let (mut size, mut count) = (0u32, 0u32);
            PdhGetFormattedCounterArrayW(counter, LARGE, &mut size, &mut count, std::ptr::null_mut());
            // The names lie behind the items in the same buffer.
            let empty = PDH_ITEM { name: std::ptr::null(), status: 0, value: 0 };
            let mut buf = vec![empty; size as usize / std::mem::size_of::<PDH_ITEM>() + 1];
            if size > 0 && PdhGetFormattedCounterArrayW(counter, LARGE, &mut size, &mut count, buf.as_mut_ptr()) == 0 {
                for i in &buf[..count as usize] {
                    let mut n = 0;
                    while *i.name.add(n) != 0 {
                        n += 1;
                    }
                    // pid_<pid>_luid_0x..._phys_0
                    let name = String::from_utf16_lossy(std::slice::from_raw_parts(i.name, n));
                    if let Some(pid) = name.strip_prefix("pid_").and_then(|r| r.split('_').next()).and_then(|p| p.parse().ok()) {
                        *out.entry(pid).or_insert(0) += i.value.max(0) as u64 / MB;
                    }
                }
            }
        }
        PdhCloseQuery(query);
    }
    out
}

/// The address a test client connects to: the first one `gethostbyname("")` gives.
pub fn client_address() -> Option<Ipv4Addr> {
    let _ready = std::net::UdpSocket::bind(("127.0.0.1", 0)); // starts Winsock
    unsafe {
        let h = gethostbyname(b"\0".as_ptr());
        if h.is_null() || (*h).addrtype != 2 || (*h).length != 4 {
            return None;
        }
        let mut p = (*h).addr_list;
        while !(*p).is_null() {
            let a = Ipv4Addr::from(*(*p as *const [u8; 4]));
            if !a.is_loopback() && !a.is_unspecified() {
                return Some(a);
            }
            p = p.add(1);
        }
    }
    None
}

/// Creation time of a running process (tells a reused pid apart); None when it has ended.
fn born(pid: u32) -> Option<u64> {
    crate::diag::running_since(pid)
}

const MB: u64 = 1024 * 1024;

/// Free memory in MB: (RAM, commit charge).
fn free_memory() -> (u64, u64) {
    let mut m = MEMORYSTATUSEX { len: std::mem::size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
    if unsafe { GlobalMemoryStatusEx(&mut m) } == 0 {
        return (u64::MAX / 4, u64::MAX / 4);
    }
    (m.avail_phys / MB, m.avail_commit / MB)
}

// ---------------------------------------------------------------- who asks

/// The session a server works for.
#[derive(Clone, Debug, PartialEq)]
pub struct Owner {
    pub key: String,
    pub pid: u32,
    pub label: String,
}

/// See the module comment, "Owner".
pub fn owner() -> Owner {
    let folder = std::env::current_dir()
        .ok()
        .and_then(|d| d.file_name().map(|n| n.to_string_lossy().into_owned()))
        .unwrap_or_else(|| "?".into());
    let procs = processes();
    let parent = |pid: u32| procs.iter().find(|p| p.0 == pid).map(|p| p.1);
    let name = |pid: u32| procs.iter().find(|p| p.0 == pid).map(|p| p.2.as_str()).unwrap_or("");
    // A dead parent's pid may belong to a younger process by now: such a link does not count.
    let up = |pid: u32| {
        let p = parent(pid)?;
        (p != 0 && born(p)? <= born(pid)?).then_some(p)
    };
    let me = std::process::id();
    let (mut at, mut claude, mut shell) = (me, None, None);
    for _ in 0..24 {
        let Some(p) = up(at) else { break };
        let n = name(p);
        if n == "claude.exe" {
            claude = Some(p);
            break;
        }
        // Without a Claude session: the first ancestor that is not a script runner.
        if shell.is_none() && !n.starts_with("python") && !n.starts_with("py.") && !n.starts_with("teardown-mcp") {
            shell = Some(p);
        }
        at = p;
    }
    let home = claude.or(shell).unwrap_or(me);
    if let Some(s) = std::env::var("TEARDOWN_MCP_SESSION").ok().filter(|s| !s.is_empty()) {
        let (key, pid) = match s.rsplit_once('@').and_then(|(k, p)| Some((k, p.parse::<u32>().ok()?))) {
            Some((k, p)) => (k.to_string(), p),
            None => (s.clone(), home),
        };
        return Owner { label: format!("{key} in {folder}"), key: format!("named-{key}"), pid };
    }
    let kind = if claude.is_some() { "session" } else { "terminal" };
    Owner { key: format!("{kind}-{home}-{}", born(home).unwrap_or(0)), pid: home, label: format!("{kind} in {folder} (pid {home})") }
}

// ---------------------------------------------------------------- the server's side

impl Owner {
    /// A second lease of the same session: for what an add-on program of this server holds.
    pub fn program(&self, name: &str) -> Owner {
        let pid = std::process::id();
        Owner { key: format!("{}{PART}{name}@{pid}", self.key), pid, label: self.label.clone() }
    }
}

/// Between a session's key and what is its own lease's.
const PART: &str = " + ";

/// The session a key belongs to.
fn session_of(key: &str) -> &str {
    key.split_once(PART).map_or(key, |(session, _)| session)
}

/// `Client::call`'s error when the caller did not want to wait any longer.
pub const GAVE_UP: &str = "the call was cancelled while it waited in line; nothing was started";

/// A server's connection to the broker.
pub struct Client {
    write: std::fs::File,
    read: BufReader<std::fs::File>,
}

/// When this exe was built (its file time): a newer server replaces an idle older broker.
fn build() -> u64 {
    static B: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *B.get_or_init(|| {
        std::env::current_exe()
            .and_then(std::fs::metadata)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
            .unwrap_or(0)
    })
}

impl Client {
    fn open() -> Option<Client> {
        let name = wide(PIPE);
        for _ in 0..20 {
            let h = unsafe { CreateFileW(name.as_ptr(), 0xC000_0000, 0, std::ptr::null_mut(), 3, 0, std::ptr::null_mut()) };
            if h != INVALID {
                let write = unsafe { std::fs::File::from_raw_handle(h as _) };
                let read = BufReader::new(write.try_clone().ok()?);
                return Some(Client { write, read });
            }
            if unsafe { GetLastError() } != 231 {
                return None; // not "all pipe instances are busy": there is no broker
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        None
    }

    /// Connect; with `start`, start the broker when there is none.
    pub fn connect(owner: &Owner, start: bool) -> Result<Client, String> {
        let hello = json!({"op": "hello", "key": owner.key, "pid": owner.pid, "label": owner.label, "build": build()});
        let mut started = false;
        let t0 = Instant::now();
        loop {
            if let Some(mut c) = Client::open() {
                match c.call(&hello, &mut |_| true) {
                    Ok(_) => return Ok(c),
                    // An older broker with nothing to do makes way for this build.
                    Err(e) if e == "replaced" => started = false,
                    Err(_) => {}
                }
            } else if !start {
                return Err("no broker is running".into());
            }
            if t0.elapsed() > Duration::from_secs(10) {
                return Err("the test broker (teardown-mcp.exe --broker) did not start within 10 s; mcp_broker.log in the log folder may say why".into());
            }
            if start && !started {
                spawn_broker()?;
                started = true;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// One request; `waiting` gets the reason each time the broker says the request waits, and
    /// says whether to go on waiting. After a no this connection is of no use any more.
    pub fn call(&mut self, req: &Value, waiting: &mut dyn FnMut(&str) -> bool) -> Result<Value, String> {
        self.write.write_all(format!("{req}\n").as_bytes()).map_err(|e| format!("broker: {e}"))?;
        loop {
            let mut line = String::new();
            let n = self.read.read_line(&mut line).map_err(|e| format!("broker: {e}"))?;
            if n == 0 {
                return Err("broker: the connection closed".into());
            }
            let v: Value = serde_json::from_str(&line).map_err(|e| format!("broker: bad answer: {e}"))?;
            if let Some(w) = v["wait"].as_str() {
                if !waiting(w) {
                    return Err(GAVE_UP.into());
                }
                continue;
            }
            return match v["error"].as_str() {
                Some(e) => Err(e.to_string()),
                None => Ok(v),
            };
        }
    }
}

fn spawn_broker() -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};
    crate::mptest::keep_stdio_private();
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    // CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP, and out of the caller's job when it lets go.
    let mut last = String::new();
    for flags in [0x0800_0000u32 | 0x200 | 0x0100_0000, 0x0800_0000 | 0x200] {
        let r = Command::new(&exe)
            .arg("--broker")
            .current_dir(dir())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(flags)
            .spawn();
        match r {
            Ok(_) => return Ok(()),
            Err(e) => last = e.to_string(),
        }
    }
    Err(format!("cannot start the test broker: {last}"))
}

// ---------------------------------------------------------------- the broker

/// Memory in MB.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Mem {
    ram: u64,
    commit: u64,
    vram: u64,
}

impl Mem {
    fn times(self, n: u64) -> Mem {
        Mem { ram: self.ram * n, commit: self.commit * n, vram: self.vram * n }
    }
    fn plus(self, o: Mem) -> Mem {
        Mem { ram: self.ram + o.ram, commit: self.commit + o.commit, vram: self.vram + o.vram }
    }
    fn minus(self, o: Mem) -> Mem {
        Mem {
            ram: self.ram.saturating_sub(o.ram),
            commit: self.commit.saturating_sub(o.commit),
            vram: self.vram.saturating_sub(o.vram),
        }
    }
    /// What `free` lacks for this, in words; None when it fits.
    fn lacks(self, free: Mem) -> Option<String> {
        let gb = |x: u64| format!("{:.1} GB", x as f64 / 1024.0);
        for (what, need, have) in
            [("memory", self.ram, free.ram), ("commit memory", self.commit, free.commit), ("video memory", self.vram, free.vram)]
        {
            if need > have {
                return Some(format!("not enough free {what}: it needs about {}, {} is free for tests", gb(need), gb(have)));
            }
        }
        None
    }
}

#[derive(Clone, Debug, PartialEq)]
struct Limits {
    max_windows: usize,
    max_tests: usize,
    reserve: Mem,
    window: Mem,
    host: Mem,
    /// An add-on's program.
    program: Mem,
}

impl Default for Limits {
    fn default() -> Limits {
        Limits {
            max_windows: 4,
            max_tests: 6,
            // What stays free for the user's own programs. Three tests at once with 1.1 to 1.9 GB
            // left of 16 worked (2026-12-24), but that is too close to paging.
            reserve: Mem { ram: 2500, commit: 3000, vram: 700 },
            // Villa Gordon, one window: 2.2 GB working set, 5.5 GB private, 2.9 GB video memory
            // (2026-12-03). Levels already played use what they really took.
            window: Mem { ram: 2400, commit: 5500, vram: 2900 },
            host: Mem { ram: 2000, commit: 2500, vram: 0 },
            program: Mem { ram: 5000, commit: 5500, vram: 0 },
        }
    }
}

impl Limits {
    fn from_json(v: &Value) -> Limits {
        let d = Limits::default();
        let mem = |k: &str, d: Mem| Mem {
            ram: v[k]["ram_mb"].as_u64().unwrap_or(d.ram),
            commit: v[k]["commit_mb"].as_u64().unwrap_or(d.commit),
            vram: v[k]["vram_mb"].as_u64().unwrap_or(d.vram),
        };
        Limits {
            max_windows: v["max_windows"].as_u64().map_or(d.max_windows, |n| n.max(1) as usize),
            max_tests: v["max_tests"].as_u64().map_or(d.max_tests, |n| n.max(1) as usize),
            reserve: mem("reserve", d.reserve),
            window: mem("window", d.window),
            host: mem("host", d.host),
            program: mem("program", d.program),
        }
    }
}

fn read_json(name: &str) -> Value {
    std::fs::read_to_string(dir().join(name)).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(Value::Null)
}

/// A process of a lease, with its creation time.
#[derive(Clone, Debug, PartialEq)]
struct Proc {
    pid: u32,
    born: u64,
}

impl Proc {
    fn new(pid: u32) -> Option<Proc> {
        born(pid).map(|b| Proc { pid, born: b })
    }
    fn alive(&self) -> bool {
        born(self.pid) == Some(self.born)
    }
}

/// What a request asks for.
#[derive(Clone, Debug, Default)]
struct Want {
    /// The game's own test host (fixed port: one at a time); else a dedicated host.
    game_host: bool,
    windows: usize,
    /// A game host alone (one window) that other programs will join all the same.
    joinable: bool,
    exclusive: bool,
    /// An add-on's program: no game window, no host that clients are led to.
    program: bool,
    /// Names the level, for the remembered costs.
    level: String,
    what: String,
}

#[derive(Clone, Debug)]
struct Lease {
    slot: usize,
    key: String,
    label: String,
    session: Proc,
    want: Want,
    /// Where the router takes this lease's clients.
    host_addr: SocketAddr,
    quarters: Vec<usize>,
    host: Option<Proc>,
    clients: Vec<Proc>,
    /// The server's own notes (clients, logs), given back to other servers of the session.
    state: Value,
    /// What it is expected to take in all, and the most its host / one window took so far.
    need: Mem,
    host_peak: Mem,
    window_peak: Mem,
    granted: Instant,
    /// Since when its processes are all up (the memory is then in the free numbers).
    settled: Option<Instant>,
    /// When it was up for the first time: a game's own host listens since before then.
    up: Option<Instant>,
    /// Its costs were written down (once it had been up for a while, and again at its end).
    learned: bool,
    session_gone: Option<Instant>,
    last_used: Instant,
}

#[derive(Clone, Debug)]
struct Waiting {
    ticket: u64,
    key: String,
    label: String,
    want: Want,
    since: Instant,
    /// When its caller last asked. One that gave up keeps its place for a while, but holds nobody
    /// up meanwhile.
    seen: Instant,
}

impl Waiting {
    fn asking(&self) -> bool {
        self.seen.elapsed() < Duration::from_secs(4)
    }
}

const KEEP_PLACE: Duration = Duration::from_secs(120);

struct InputTurn {
    conn: u64,
    key: String,
    label: String,
    until: Instant,
}

/// Keyboard and mouse are one session's from call to call.
struct InputHold {
    key: String,
    label: String,
    what: String,
    /// It ends with any of them: the test's process, the session's.
    processes: Vec<Proc>,
    until: Instant,
}

#[derive(Default)]
struct Inner {
    leases: Vec<Lease>,
    queue: Vec<Waiting>,
    next_ticket: u64,
    input: Option<InputTurn>,
    input_hold: Option<InputHold>,
    /// Who waits for the input turn, in order: connection, session key.
    input_queue: Vec<(u64, String)>,
    /// Free video memory in MB, as last read (None: no NVIDIA tool).
    vram: Option<(u64, Instant)>,
    /// The same per process.
    vram_of: HashMap<u32, u64>,
    idle_since: Option<Instant>,
}

struct Broker {
    inner: Mutex<Inner>,
    changed: Condvar,
    /// The router's listener, while a lease needs it.
    router: Mutex<Option<(SocketAddr, Arc<std::sync::atomic::AtomicBool>)>>,
}

fn log(s: &str) {
    let path = dir().join("mcp_broker.log");
    if std::fs::metadata(&path).is_ok_and(|m| m.len() > MB) {
        let _ = std::fs::rename(&path, dir().join("mcp_broker.old.log"));
    }
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(f, "{secs} {s}");
    }
}

/// What outside the leases matters for a grant.
struct Outside {
    free: Mem,
    /// A listener on the game's port that no lease owns: (pid, exe).
    port_taken: Option<(u32, String)>,
}

impl Inner {
    /// Forget a turn and a hold that are over.
    fn end_input(&mut self, now: Instant) {
        self.input = self.input.take().filter(|t| t.until > now);
        self.input_hold = self.input_hold.take().filter(|h| h.until > now && h.processes.iter().all(Proc::alive));
    }

    /// May this connection have the turn now? Those whom another session's hold keeps out do not
    /// stand in the way of the session that has it.
    fn input_is_free(&self, conn: u64) -> bool {
        let may = |key: &str| self.input_hold.as_ref().is_none_or(|h| h.key == key);
        self.input.is_none() && self.input_queue.iter().find(|w| may(&w.1)).is_some_and(|w| w.0 == conn)
    }

    fn lease_of(&mut self, key: &str) -> Option<&mut Lease> {
        self.leases.iter_mut().find(|l| l.key == key)
    }

    /// Memory that tests still loading are going to take on top of what they have now.
    fn outstanding(&self, now: Instant) -> Mem {
        self.leases
            .iter()
            .filter(|l| l.settled.is_none_or(|t| now.duration_since(t) < Duration::from_secs(20)))
            .fold(Mem::default(), |sum, l| sum.plus(l.need.minus(self.usage(l))))
    }

    /// May `want` start now? The reason when not. `grow`: the owner's own lease takes more.
    fn admit(&self, key: &str, want: &Want, need: Mem, limits: &Limits, out: &Outside, now: Instant) -> Result<(), String> {
        let others: Vec<&Lease> = self.leases.iter().filter(|l| l.key != key).collect();
        let who = |l: &Lease| format!("{} ({})", l.label, l.want.what);
        // A session's test and its add-on's program do not keep each other out: it would wait for
        // itself.
        let strangers: Vec<&&Lease> = others.iter().filter(|l| session_of(&l.key) != session_of(key)).collect();
        if let Some(l) = strangers.iter().find(|l| l.want.exclusive) {
            return Err(format!("{} has the PC to itself (exclusive)", who(l)));
        }
        if want.exclusive && !strangers.is_empty() {
            return Err(format!("it was asked to run alone (exclusive); running: {}", strangers.iter().map(|l| who(l)).collect::<Vec<_>>().join(", ")));
        }
        if want.game_host {
            // Clients reach the host that has listened longest: this one must be that when it has
            // clients, and must not become that when another one has.
            let up = self.leases.iter().find(|l| l.key == key).and_then(|l| l.up);
            let alone = want.windows == 1 && !want.joinable && up.is_none();
            let in_the_way = |l: &&&Lease| {
                l.want.game_host && if alone { (l.want.windows > 1 || l.want.joinable) && l.up.is_none() } else { up.is_none_or(|t| l.granted < t) }
            };
            if let Some(l) = others.iter().find(in_the_way) {
                return Err(format!(
                    "only one of the game's own test hosts can have clients at a time (fixed port {GAME_PORT}); now: {}. A host alone (players 1) or a dedicated host can run next to it",
                    who(l)
                ));
            }
        }
        if let Some((pid, exe)) = out.port_taken.as_ref().filter(|_| !want.program) {
            return Err(format!("{exe} (pid {pid}), started outside this queue, listens on port {GAME_PORT}"));
        }
        let running = |l: &Lease| l.want.windows.max(l.clients.len());
        let windows: usize = self.leases.iter().map(running).sum();
        if !others.is_empty() && windows + want.windows > limits.max_windows {
            return Err(format!("{windows} game windows are open or starting, at most {} at once", limits.max_windows));
        }
        if others.len() >= limits.max_tests {
            return Err(format!("{} tests are running, the most at once", others.len()));
        }
        // Alone on the PC, a test may use the reserve too and count on less than its peak: the
        // estimates are careful, and refusing the only test helps nobody. Not so an add-on's
        // program: it was seen to take all of its estimate (7.3 GB, 0.3 GB left, 2026-12-24).
        let free = out.free.minus(self.outstanding(now));
        let lack = if others.is_empty() && want.program {
            need.lacks(free)
        } else if others.is_empty() {
            Mem { ram: need.ram * 6 / 10, commit: need.commit * 7 / 10, vram: 0 }.lacks(free)
        } else {
            need.lacks(free.minus(limits.reserve))
        };
        match lack {
            Some(l) if others.is_empty() => Err(l),
            Some(l) => Err(format!("{l}; running: {}", others.iter().map(|l| who(l)).collect::<Vec<_>>().join(", "))),
            None => Ok(()),
        }
    }

    /// The first in line that may go on: the first one, or one behind it when everybody before
    /// it only waits for the game's one test host.
    fn my_turn(&self, ticket: u64) -> Result<(), String> {
        let host_busy = |key: &str| self.leases.iter().any(|l| l.want.game_host && l.key != key);
        let me = self.queue.iter().find(|w| w.ticket == ticket);
        let ahead: Vec<&Waiting> = self
            .queue
            .iter()
            .take_while(|w| w.ticket != ticket)
            .filter(|w| w.asking())
            .filter(|w| !(w.want.game_host && host_busy(&w.key) && me.is_some_and(|m| !m.want.game_host)))
            .collect();
        if ahead.is_empty() {
            return Ok(());
        }
        Err(format!("{} ahead in line: {}", ahead.len(), ahead.iter().map(|w| format!("{} ({})", w.label, w.want.what)).collect::<Vec<_>>().join(", ")))
    }

    fn free_slot(&self) -> usize {
        (1..).find(|n| self.leases.iter().all(|l| l.slot != *n)).unwrap_or(1)
    }

    /// `n` screen quarters that no other lease uses, as far as there are any.
    fn free_quarters(&self, n: usize) -> Vec<usize> {
        let used: Vec<usize> = self.leases.iter().flat_map(|l| l.quarters.iter().copied()).collect();
        let mut order: Vec<usize> = (1..=4).collect();
        order.sort_by_key(|q| used.iter().filter(|u| *u == q).count());
        (0..n).map(|i| order[i % 4]).collect()
    }
}

fn mem_of(pid: u32, vram_of: &HashMap<u32, u64>) -> Mem {
    crate::diag::counters(pid)
        .map(|c| Mem { ram: c.working_set as u64 / MB, commit: c.private as u64 / MB, vram: vram_of.get(&pid).copied().unwrap_or(0) })
        .unwrap_or_default()
}

impl Inner {
    /// What a lease's processes take now.
    fn usage(&self, l: &Lease) -> Mem {
        l.host.iter().chain(&l.clients).filter(|p| p.alive()).fold(Mem::default(), |s, p| s.plus(mem_of(p.pid, &self.vram_of)))
    }
}

/// What a test will take: remembered from the level's last run (plus a tenth), else the limits'
/// general numbers.
fn estimate(want: &Want, limits: &Limits, costs: &Value) -> Mem {
    let known = |kind: &str, general: Mem| {
        let c = &costs[format!("{kind} {}", want.level)];
        match (c["ram_mb"].as_u64(), c["commit_mb"].as_u64()) {
            (Some(r), Some(k)) if r > 0 && k > 0 => {
                Mem { ram: r * 11 / 10, commit: k * 11 / 10, vram: c["vram_mb"].as_u64().map_or(general.vram, |v| v * 11 / 10) }
            }
            _ => general,
        }
    };
    if want.program {
        return known("program", limits.program);
    }
    let windows = known("window", limits.window).times(want.windows as u64);
    if want.game_host {
        windows
    } else {
        windows.plus(known("host", limits.host))
    }
}

fn remember_costs(l: &Lease) {
    // A test closed while it loaded says nothing.
    if l.settled.is_none_or(|t| t.elapsed() < Duration::from_secs(10)) || l.want.level.is_empty() {
        return;
    }
    let mut costs = read_json("mcp_costs.json").as_object().cloned().unwrap_or_default();
    let host = if l.want.program { "program" } else { "host" };
    for (kind, peak) in [(host, l.host_peak), ("window", l.window_peak)] {
        if peak.ram == 0 {
            continue;
        }
        let k = format!("{kind} {}", l.want.level);
        // Up at once, down slowly: one light run does not make a heavy level look light.
        let old = |f: &str| costs.get(&k).and_then(|c| c[f].as_u64()).unwrap_or(0) * 9 / 10;
        let v = json!({"ram_mb": peak.ram.max(old("ram_mb")), "commit_mb": peak.commit.max(old("commit_mb")), "vram_mb": peak.vram.max(old("vram_mb"))});
        costs.insert(k, v);
    }
    let _ = std::fs::write(dir().join("mcp_costs.json"), serde_json::to_string_pretty(&Value::Object(costs)).unwrap_or_default());
}

/// Command files nobody has written to for an hour (bridge.rs): of games that are gone. Should one
/// be left of a running game, the next command writes it anew.
fn clean_command_files() {
    for e in std::fs::read_dir(dir()).into_iter().flatten().flatten() {
        let n = e.file_name().to_string_lossy().into_owned();
        let old = e.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).is_some_and(|d| d > Duration::from_secs(3600));
        if old && n.starts_with("mcp_inbox_") && n.ends_with(".lua") {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

fn kill(p: &Proc) {
    if p.alive() {
        crate::mptest::kill_pid(p.pid);
    }
}

fn parse_want(req: &Value) -> Want {
    Want {
        game_host: req["game_host"].as_bool().unwrap_or(false),
        windows: req["windows"].as_u64().unwrap_or(0) as usize,
        joinable: req["joinable"].as_bool().unwrap_or(false),
        exclusive: req["exclusive"].as_bool().unwrap_or(false),
        program: req["program"].as_bool().unwrap_or(false),
        level: req["level"].as_str().unwrap_or("").to_string(),
        what: req["what"].as_str().unwrap_or("a test").to_string(),
    }
}

fn lease_json(l: &Lease) -> Value {
    json!({
        "slot": l.slot, "session": l.label, "what": l.want.what, "game_host": l.want.game_host, "joinable": l.want.joinable, "exclusive": l.want.exclusive, "program": l.want.program,
        "windows": l.want.windows, "host_addr": l.host_addr.to_string(), "quarters": l.quarters,
        "host_pid": l.host.as_ref().map(|p| p.pid), "client_pids": l.clients.iter().map(|p| p.pid).collect::<Vec<_>>(),
        "running_seconds": l.granted.elapsed().as_secs(), "idle_seconds": l.last_used.elapsed().as_secs(),
        "session_ended": l.session_gone.is_some(), "state": l.state,
    })
}

impl Broker {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn outside(&self, inner: &Inner, want: &Want) -> Outside {
        let (ram, commit) = free_memory();
        let vram = inner.vram.map_or(u64::MAX / 4, |v| v.0);
        let mine: Vec<u32> = inner.leases.iter().flat_map(|l| l.host.iter().chain(&l.clients).map(|p| p.pid)).chain([std::process::id()]).collect();
        let first = client_address();
        // The game's host needs the port on every address; a dedicated one needs the router's.
        let port_taken = tcp_rows()
            .into_iter()
            .filter(|(state, addr, port, pid)| {
                *state == 2 && *port == GAME_PORT && !mine.contains(pid) && (Some(*addr) == first || (addr.is_unspecified() && want.game_host))
            })
            .map(|(_, _, _, pid)| (pid, crate::diag::exe_name(pid)))
            .find(|(_, exe)| !exe.is_empty());
        Outside { free: Mem { ram, commit, vram }, port_taken }
    }

    /// Wait in line and get a lease (or, with `grow`, more windows for the one held).
    fn acquire(&self, who: &Owner, req: &Value, out: &mut dyn FnMut(&Value) -> bool) -> Result<Value, String> {
        let grow = req["op"] == json!("grow");
        let mut want = parse_want(req);
        let limit = Duration::from_secs_f64(req["wait_secs"].as_f64().unwrap_or(600.0).clamp(0.0, 7200.0));
        let start = Instant::now();
        let mut told: Option<Instant> = None;
        let session = Proc::new(who.pid).ok_or("the asking session's process has ended")?;
        let mut inner = self.lock();
        if grow {
            let l = inner.lease_of(&who.key).ok_or("this session has no running test")?;
            want = Want { windows: want.windows, exclusive: l.want.exclusive, ..l.want.clone() };
        } else if inner.lease_of(&who.key).is_some() {
            return Err("this session already has a running test".into());
        }
        let ticket = if grow {
            0
        } else {
            let now = Instant::now();
            match inner.queue.iter_mut().find(|w| w.key == who.key) {
                Some(w) => {
                    w.want = want.clone();
                    w.seen = now;
                    w.ticket
                }
                None => {
                    inner.next_ticket += 1;
                    let ticket = inner.next_ticket;
                    inner.queue.push(Waiting { ticket, key: who.key.clone(), label: who.label.clone(), want: want.clone(), since: now, seen: now });
                    ticket
                }
            }
        };
        loop {
            let now = Instant::now();
            if !grow {
                match inner.queue.iter_mut().find(|w| w.ticket == ticket) {
                    Some(w) => w.seen = now,
                    None => return Err("the request lost its place in line; ask again".into()),
                }
            }
            if !session.alive() {
                inner.queue.retain(|w| w.ticket != ticket);
                return Err("the asking session has ended".into());
            }
            let limits = Limits::from_json(&read_json("mcp_limits.json"));
            let costs = read_json("mcp_costs.json");
            let mut need = estimate(&want, &limits, &costs);
            if grow && !want.game_host && !want.program {
                need = need.minus(estimate(&Want { windows: 0, ..want.clone() }, &limits, &costs));
            }
            let turn = if grow { Ok(()) } else { inner.my_turn(ticket) };
            let verdict = turn.and_then(|()| {
                let o = self.outside(&inner, &want);
                inner.admit(&who.key, &want, need, &limits, &o, now)
            });
            // Somebody must still be there to use it: a cancelled call has closed its connection.
            if verdict.is_ok() && told.is_some() && !out(&json!({"wait": "there is room now"})) {
                inner.queue.retain(|w| w.ticket != ticket);
                return Err("the asking server went away".into());
            }
            // The router has to listen before a client starts.
            let verdict = verdict.and_then(|()| if want.game_host || want.program { Ok(()) } else { self.open_router() });
            match verdict {
                Ok(()) if grow => {
                    let more = inner.free_quarters(want.windows);
                    let l = inner.lease_of(&who.key).ok_or("this session's test has ended")?;
                    l.want.windows += want.windows;
                    l.need = l.need.plus(need);
                    l.quarters.extend(more);
                    l.settled = None;
                    l.last_used = now;
                    let v = lease_json(l);
                    log(&format!("grow slot {} by {} window(s): {}", l.slot, want.windows, who.label));
                    self.save(&inner);
                    return Ok(v);
                }
                Ok(()) => {
                    let waited = inner.queue.iter().find(|w| w.ticket == ticket).map_or(0, |w| w.since.elapsed().as_secs());
                    inner.queue.retain(|w| w.ticket != ticket);
                    let slot = inner.free_slot();
                    let alone = inner.leases.iter().all(|l| l.quarters.is_empty() && l.want.windows == 0);
                    let quarters = if alone { Vec::new() } else { inner.free_quarters(want.windows) };
                    let ip = if want.game_host { Ipv4Addr::LOCALHOST } else { Ipv4Addr::new(127, 0, 77, slot.min(250) as u8) };
                    let l = Lease {
                        slot,
                        key: who.key.clone(),
                        label: who.label.clone(),
                        session,
                        host_addr: (ip, GAME_PORT).into(),
                        quarters,
                        host: None,
                        clients: Vec::new(),
                        state: Value::Null,
                        need,
                        host_peak: Mem::default(),
                        window_peak: Mem::default(),
                        granted: now,
                        settled: None,
                        learned: false,
                        up: None,
                        session_gone: None,
                        last_used: now,
                        want,
                    };
                    let mut v = lease_json(&l);
                    v["waited_seconds"] = json!(waited);
                    log(&format!("grant slot {slot} to {} after {waited} s: {}, about {need:?} MB", who.label, l.want.what));
                    inner.leases.push(l);
                    self.save(&inner);
                    drop(inner);
                    self.changed.notify_all();
                    return Ok(v);
                }
                Err(why) => {
                    if start.elapsed() >= limit {
                        let place = if grow { String::new() } else { format!(" Its place in line is kept for {} s: call again to go on waiting.", KEEP_PLACE.as_secs()) };
                        return Err(format!("no room for this test after waiting {} s: {why}.{place}", start.elapsed().as_secs()));
                    }
                    if told.is_none() {
                        log(&format!("{} waits with {}: {why}", who.label, want.what));
                    }
                    if told.is_none_or(|t| t.elapsed() > Duration::from_secs(3)) {
                        told = Some(now);
                        drop(inner);
                        if !out(&json!({"wait": format!("waiting for room ({} s): {why}", start.elapsed().as_secs())})) {
                            return Err("the asking server went away".into());
                        }
                        inner = self.lock();
                    }
                    inner = self.changed.wait_timeout(inner, Duration::from_millis(1000)).map(|x| x.0).unwrap_or_else(|e| e.into_inner().0);
                }
            }
        }
    }

    /// The turn for keyboard, mouse and focus; for `input_hold`, with `pid`, all turns until that
    /// process ends.
    fn input(&self, conn: u64, who: &Owner, req: &Value, out: &mut dyn FnMut(&Value) -> bool) -> Result<Value, String> {
        let hold_for = match req["pid"].as_u64() {
            Some(p) if req["op"] == json!("input_hold") => Some(Proc::new(p as u32).ok_or(format!("no process {p} is running"))?),
            _ => None,
        };
        let hold = Duration::from_secs_f64(req["hold_secs"].as_f64().unwrap_or(60.0).clamp(1.0, 7200.0));
        let limit = Duration::from_secs_f64(req["wait_secs"].as_f64().unwrap_or(300.0).clamp(0.0, 7200.0));
        let start = Instant::now();
        let mut told: Option<Instant> = None;
        let mut inner = self.lock();
        inner.input_queue.retain(|w| w.0 != conn);
        inner.input_queue.push((conn, who.key.clone()));
        loop {
            let now = Instant::now();
            inner.end_input(now);
            // The holder itself goes on at once (a chain of calls with restore_focus false).
            let mine = inner.input.as_ref().is_some_and(|t| t.key == who.key && t.conn == conn);
            if mine || inner.input_is_free(conn) {
                inner.input_queue.retain(|w| w.0 != conn);
                if let Some(p) = hold_for {
                    inner.input = None;
                    inner.input_hold = Some(InputHold {
                        key: who.key.clone(),
                        label: who.label.clone(),
                        what: req["what"].as_str().unwrap_or("a test").to_string(),
                        processes: std::iter::once(p).chain(Proc::new(who.pid)).collect(),
                        until: now + hold,
                    });
                } else {
                    inner.input = Some(InputTurn { conn, key: who.key.clone(), label: who.label.clone(), until: now + hold });
                }
                return Ok(json!({"ok": true, "waited_ms": start.elapsed().as_millis() as u64}));
            }
            let why = match (&inner.input, &inner.input_hold) {
                (_, Some(h)) if h.key != who.key => format!("{} has keyboard and mouse for a test ({})", h.label, h.what),
                (Some(t), _) => format!("{} is using keyboard and mouse", t.label),
                _ => "others are ahead in line".to_string(),
            };
            if start.elapsed() >= limit {
                inner.input_queue.retain(|w| w.0 != conn);
                return Err(format!("no turn for keyboard and mouse after {} s: {why}. No input was sent.", limit.as_secs()));
            }
            if told.is_none_or(|t| t.elapsed() > Duration::from_secs(3)) {
                told = Some(now);
                drop(inner);
                let there = out(&json!({"wait": format!("waiting for keyboard and mouse: {why}")}));
                inner = self.lock();
                if !there {
                    inner.input_queue.retain(|w| w.0 != conn);
                    return Err("the asking server went away".into());
                }
            }
            inner = self.changed.wait_timeout(inner, Duration::from_millis(200)).map(|x| x.0).unwrap_or_else(|e| e.into_inner().0);
        }
    }

    fn handle(&self, conn: u64, who: &Owner, req: &Value, out: &mut dyn FnMut(&Value) -> bool) -> Result<Value, String> {
        match req["op"].as_str().unwrap_or("") {
            "acquire" | "grow" => self.acquire(who, req, out),
            "input" | "input_hold" => self.input(conn, who, req, out),
            "input_free" => {
                let mut inner = self.lock();
                inner.input_hold = inner.input_hold.take().filter(|h| h.key != who.key);
                drop(inner);
                self.changed.notify_all();
                Ok(json!({"ok": true}))
            }
            "input_done" => {
                let mut inner = self.lock();
                if inner.input.as_ref().is_some_and(|t| t.conn == conn) {
                    let linger = req["linger_secs"].as_f64().unwrap_or(0.0).clamp(0.0, 30.0);
                    if linger > 0.0 {
                        if let Some(t) = inner.input.as_mut() {
                            t.until = Instant::now() + Duration::from_secs_f64(linger);
                        }
                    } else {
                        inner.input = None;
                    }
                }
                drop(inner);
                self.changed.notify_all();
                Ok(json!({"ok": true}))
            }
            // The session's lease, if any, and every process other leases own.
            "mine" => {
                let mut inner = self.lock();
                let waiting = inner.queue.iter().filter(|w| session_of(&w.key) != session_of(&who.key) && w.asking()).count();
                let foreign: Vec<u32> = inner.leases.iter().filter(|l| l.key != who.key).flat_map(|l| l.host.iter().chain(&l.clients).map(|p| p.pid)).collect();
                let slots: Vec<usize> = inner.leases.iter().filter(|l| l.key != who.key).map(|l| l.slot).collect();
                let lease = inner.lease_of(&who.key).map(|l| {
                    l.last_used = Instant::now();
                    lease_json(l)
                });
                inner.end_input(Instant::now());
                let held = inner.input_hold.as_ref().is_some_and(|h| h.key == who.key);
                Ok(json!({"lease": lease, "foreign_pids": foreign, "foreign_slots": slots, "waiting": waiting, "input_held": held}))
            }
            // The server's news about its test: processes, notes, another way in for its clients.
            "update" => {
                let mut inner = self.lock();
                let l = inner.lease_of(&who.key).ok_or("this session has no lease")?;
                if let Some(h) = req["host_pid"].as_u64() {
                    if l.host.as_ref().map(|p| p.pid as u64) != Some(h) {
                        l.host = Proc::new(h as u32);
                    }
                }
                if let Some(c) = req["client_pids"].as_array() {
                    let pids: Vec<u32> = c.iter().filter_map(|p| p.as_u64().map(|p| p as u32)).collect();
                    let old = std::mem::take(&mut l.clients);
                    l.clients = pids.iter().filter_map(|p| old.iter().find(|o| o.pid == *p).cloned().or_else(|| Proc::new(*p))).collect();
                }
                if req.get("state").is_some() {
                    l.state = req["state"].clone();
                }
                if let Some(a) = req["route"].as_str() {
                    l.host_addr = a.parse().map_err(|_| format!("route must be ip:port, not \"{a}\""))?;
                }
                if req["ready"] == json!(true) {
                    // Windows that closed or never came no longer count.
                    let host = l.want.game_host as usize;
                    let windows = l.clients.len() + host;
                    if l.want.windows > windows {
                        l.need.vram = l.need.vram * windows as u64 / l.want.windows as u64;
                        l.want.windows = windows;
                        l.quarters.truncate(windows);
                    }
                    l.settled.get_or_insert(Instant::now());
                    l.up.get_or_insert(Instant::now());
                }
                l.last_used = Instant::now();
                let route = req["route"].is_string();
                self.save(&inner);
                drop(inner);
                self.changed.notify_all();
                if route {
                    self.open_router()?;
                }
                Ok(json!({"ok": true}))
            }
            // The session starts its test anew in the lease it has, when that is enough for it: it
            // does not go to the end of the line. Asked before the old processes are closed.
            "renew" => {
                let want = parse_want(req);
                let mut inner = self.lock();
                let l = inner.lease_of(&who.key).ok_or("this session has no lease")?;
                if want.game_host != l.want.game_host || want.windows > l.want.windows || want.joinable != l.want.joinable || want.exclusive != l.want.exclusive || want.program != l.want.program {
                    return Err("the new test needs another lease".into());
                }
                l.want.level = want.level;
                l.want.what = want.what;
                l.host = None;
                l.clients.clear();
                l.state = Value::Null;
                l.granted = Instant::now();
                l.settled = None;
                l.learned = false;
                l.up = None;
                l.host_peak = Mem::default();
                l.window_peak = Mem::default();
                let v = lease_json(l);
                self.save(&inner);
                Ok(v)
            }
            "release" => {
                let mut inner = self.lock();
                let gone: Vec<Lease> = inner.leases.iter().filter(|l| l.key == who.key).cloned().collect();
                inner.leases.retain(|l| l.key != who.key);
                inner.queue.retain(|w| w.key != who.key);
                self.save(&inner);
                drop(inner);
                for l in &gone {
                    remember_costs(l);
                    log(&format!("release slot {} by {}", l.slot, l.label));
                }
                self.changed.notify_all();
                clean_command_files();
                Ok(json!({"released": !gone.is_empty()}))
            }
            "status" => {
                let mut inner = self.lock();
                inner.end_input(Instant::now());
                let (ram, commit) = free_memory();
                let limits = Limits::from_json(&read_json("mcp_limits.json"));
                let mem = |m: Mem| json!({"ram_mb": m.ram, "commit_mb": m.commit, "vram_mb": m.vram});
                Ok(json!({
                    "tests": inner.leases.iter().map(|l| {
                        let mut v = lease_json(l);
                        if let Some(o) = v.as_object_mut() {
                            o.remove("state");
                        }
                        v["mine"] = json!(session_of(&l.key) == session_of(&who.key));
                        v["uses_now"] = mem(inner.usage(l));
                        v["expected"] = mem(l.need);
                        v
                    }).collect::<Vec<_>>(),
                    "waiting": inner.queue.iter().map(|w| json!({
                        "session": w.label, "what": w.want.what, "mine": w.key == who.key, "waiting_seconds": w.since.elapsed().as_secs(), "gave_up": !w.asking(),
                    })).collect::<Vec<_>>(),
                    "input_turn": inner.input.as_ref().map(|t| t.label.clone()),
                    "input_held_by": inner.input_hold.as_ref().map(|h| json!({"session": h.label, "what": h.what, "mine": h.key == who.key})),
                    "free": {"ram_mb": ram, "commit_mb": commit, "vram_mb": inner.vram.map(|v| v.0)},
                    "limits": {"max_windows": limits.max_windows, "max_tests": limits.max_tests, "reserve": mem(limits.reserve),
                               "window": mem(limits.window), "host": mem(limits.host), "program": mem(limits.program)},
                    "limits_file": dir().join("mcp_limits.json"),
                    "router": self.router.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map(|r| r.0.to_string()),
                }))
            }
            op => Err(format!("unknown op \"{op}\"")),
        }
    }

    // ------------------------------------------------------------ the router

    /// Listen where test clients connect. An error says who is there already.
    fn open_router(&self) -> Result<(), String> {
        let mut r = self.router.lock().unwrap_or_else(|e| e.into_inner());
        if r.is_some() {
            return Ok(());
        }
        let ip = client_address().ok_or("this PC has no network address for test clients to connect to")?;
        let addr: SocketAddr = (ip, GAME_PORT).into();
        let listener = TcpListener::bind(addr).map_err(|e| format!("cannot listen on {addr}, where test clients connect ({e})"))?;
        listener.set_nonblocking(true).map_err(|e| e.to_string())?;
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        *r = Some((addr, stop.clone()));
        log(&format!("router listens on {addr}"));
        std::thread::spawn(move || {
            while !stop.load(std::sync::atomic::Ordering::SeqCst) {
                match listener.accept() {
                    Ok((s, peer)) => {
                        std::thread::spawn(move || route(s, peer, ip));
                    }
                    Err(_) => std::thread::sleep(Duration::from_millis(20)),
                }
            }
            log("router closed");
        });
        Ok(())
    }

    /// The host a connecting process belongs to.
    fn host_for(&self, pid: u32) -> Option<(usize, SocketAddr, Option<u32>)> {
        let inner = self.lock();
        inner.leases.iter().find(|l| l.clients.iter().any(|p| p.pid == pid)).map(|l| {
            // The process that has to answer; with another way in (`via`) that is not known.
            let direct = l.host_addr == SocketAddr::from((Ipv4Addr::LOCALHOST, GAME_PORT));
            (l.slot, l.host_addr, l.host.as_ref().filter(|_| direct).map(|p| p.pid))
        })
    }

    // ------------------------------------------------------------ once a second

    fn tick(&self) -> bool {
        let now = Instant::now();
        let want_vram = {
            let inner = self.lock();
            let measuring = inner.leases.iter().any(|l| l.want.exclusive && l.settled.is_some());
            (!inner.queue.is_empty() || !inner.leases.is_empty() || inner.vram.is_none())
                && inner.vram.is_none_or(|v| v.1.elapsed() > Duration::from_secs(if measuring { 60 } else { 4 }))
        };
        let vram = want_vram.then(|| {
            let g = crate::diag::gpu();
            match (g["memory_total_mb"].as_f64(), g["memory_used_mb"].as_f64()) {
                (Some(t), Some(u)) => (t - u).max(0.0) as u64,
                _ => u64::MAX / 4,
            }
        });
        let per_process = want_vram.then(vram_by_process);
        let mut guard = self.lock();
        let inner = &mut *guard;
        if let Some(v) = vram {
            inner.vram = Some((v, Instant::now()));
        }
        if let Some(m) = per_process {
            inner.vram_of = m;
        }
        let top = |peak: &mut Mem, pid: u32, of: &HashMap<u32, u64>| {
            let m = mem_of(pid, of);
            *peak = Mem { ram: peak.ram.max(m.ram), commit: peak.commit.max(m.commit), vram: peak.vram.max(m.vram) };
        };
        inner.queue.retain(|w| now.saturating_duration_since(w.seen) < KEEP_PLACE);
        inner.end_input(now);
        let waiting = !inner.queue.is_empty();
        let mut ended = Vec::new();
        for l in &mut inner.leases {
            let up: Vec<&Proc> = l.host.iter().chain(&l.clients).filter(|p| p.alive()).collect();
            // Peaks per process, for the next estimate.
            if let Some(h) = l.host.as_ref().filter(|p| p.alive()) {
                top(if l.want.game_host { &mut l.window_peak } else { &mut l.host_peak }, h.pid, &inner.vram_of);
            }
            for c in l.clients.iter().filter(|p| p.alive()) {
                top(&mut l.window_peak, c.pid, &inner.vram_of);
            }
            // The next test of this level, perhaps one in line now, can count on real numbers.
            if !l.learned && l.settled.is_some_and(|t| t.elapsed() > Duration::from_secs(10)) {
                l.learned = true;
                remember_costs(l);
            }
            if l.session.alive() {
                l.session_gone = None;
            } else {
                l.session_gone.get_or_insert(now);
            }
            let started = l.host.is_some() || !l.clients.is_empty();
            if up.is_empty() && (started || l.granted.elapsed() > Duration::from_secs(120) || l.session_gone.is_some()) {
                ended.push((l.slot, "all its processes have ended"));
            } else if l.session_gone.is_some_and(|t| t.elapsed() > Duration::from_secs(if waiting { 60 } else { 1800 })) {
                ended.push((l.slot, "its session has ended"));
            }
        }
        let mut gone = Vec::new();
        for (slot, why) in ended {
            if let Some(i) = inner.leases.iter().position(|l| l.slot == slot) {
                let l = inner.leases.remove(i);
                log(&format!("end slot {slot} of {}: {why}", l.label));
                gone.push(l);
            }
        }
        if !gone.is_empty() {
            self.save(inner);
        }
        // Only leases that have clients to route keep the address.
        let direct = SocketAddr::from((Ipv4Addr::LOCALHOST, GAME_PORT));
        let routed = inner.leases.iter().any(|l| !l.want.program && (!l.want.game_host || l.host_addr != direct));
        let quiet = inner.leases.is_empty() && inner.queue.is_empty() && inner.input.as_ref().is_none_or(|t| t.until < now);
        if quiet && inner.input_hold.is_none() {
            inner.idle_since.get_or_insert(now);
        } else {
            inner.idle_since = None;
        }
        let done = inner.idle_since.is_some_and(|t| t.elapsed() > Duration::from_secs(600));
        // Under the lock a grant opens it under, so a new test does not lose it.
        if !routed {
            if let Some((_, stop)) = self.router.lock().unwrap_or_else(|e| e.into_inner()).take() {
                stop.store(true, std::sync::atomic::Ordering::SeqCst);
            }
        }
        drop(guard);
        for l in &gone {
            l.clients.iter().chain(&l.host).for_each(kill);
            remember_costs(l);
        }
        if !gone.is_empty() {
            self.changed.notify_all();
        }
        !done
    }

    /// The leases, for a broker that has to take over.
    fn save(&self, inner: &Inner) {
        let p = |p: &Proc| json!([p.pid, p.born]);
        let list: Vec<Value> = inner
            .leases
            .iter()
            .map(|l| {
                let mut v = lease_json(l);
                v["key"] = json!(l.key);
                v["level"] = json!(l.want.level);
                v["session_proc"] = p(&l.session);
                v["host_proc"] = l.host.as_ref().map(p).unwrap_or(Value::Null);
                v["client_procs"] = l.clients.iter().map(p).collect();
                v["need"] = json!([l.need.ram, l.need.commit, l.need.vram]);
                v
            })
            .collect();
        let _ = std::fs::write(dir().join("mcp_leases.json"), Value::Array(list).to_string());
    }

    fn load(&self) {
        let proc_ = |v: &Value| Some(Proc { pid: v[0].as_u64()? as u32, born: v[1].as_u64()? });
        let now = Instant::now();
        let mut inner = self.lock();
        for v in read_json("mcp_leases.json").as_array().into_iter().flatten() {
            let host = proc_(&v["host_proc"]).filter(Proc::alive);
            let clients: Vec<Proc> = v["client_procs"].as_array().into_iter().flatten().filter_map(proc_).filter(Proc::alive).collect();
            let (Some(session), Some(addr)) = (proc_(&v["session_proc"]), v["host_addr"].as_str().and_then(|a| a.parse().ok())) else { continue };
            if host.is_none() && clients.is_empty() {
                continue;
            }
            let mut want = parse_want(v);
            want.windows = v["windows"].as_u64().unwrap_or(1) as usize;
            inner.leases.push(Lease {
                slot: v["slot"].as_u64().unwrap_or(1) as usize,
                key: v["key"].as_str().unwrap_or("").into(),
                label: v["session"].as_str().unwrap_or("?").into(),
                session,
                want,
                host_addr: addr,
                quarters: v["quarters"].as_array().into_iter().flatten().filter_map(|q| q.as_u64().map(|q| q as usize)).collect(),
                host,
                clients,
                state: v["state"].clone(),
                need: Mem { ram: v["need"][0].as_u64().unwrap_or(0), commit: v["need"][1].as_u64().unwrap_or(0), vram: v["need"][2].as_u64().unwrap_or(0) },
                host_peak: Mem::default(),
                window_peak: Mem::default(),
                granted: now,
                settled: Some(now),
                learned: false,
                up: Some(now),
                session_gone: None,
                last_used: now,
            });
        }
        let routed = inner.leases.iter().any(|l| !l.want.game_host && !l.want.program);
        self.save(&inner);
        drop(inner);
        if routed {
            let _ = self.open_router();
        }
    }
}

static BROKER: std::sync::OnceLock<Broker> = std::sync::OnceLock::new();

/// One test client's connection: find its process, then its lease, then join it to the host.
fn route(client: TcpStream, peer: SocketAddr, own: Ipv4Addr) {
    // Only this PC: local traffic to an own address comes from an own address.
    if peer.ip() != own && !peer.ip().is_loopback() {
        log(&format!("router: refused {peer}, not this PC"));
        return;
    }
    let Some(b) = BROKER.get() else { return };
    let _ = client.set_nonblocking(false);
    let SocketAddr::V4(p4) = peer else { return };
    let pid = tcp_rows().into_iter().find(|(_, a, p, _)| *a == *p4.ip() && *p == p4.port()).map(|r| r.3);
    let Some(pid) = pid else {
        log(&format!("router: no process found for {peer}"));
        return;
    };
    // The server tells the broker the pid right after it starts the window.
    let t0 = Instant::now();
    let (slot, addr, host_pid) = loop {
        if let Some(x) = b.host_for(pid) {
            break x;
        }
        if t0.elapsed() > Duration::from_secs(5) {
            log(&format!("router: pid {pid} ({}) belongs to no test; connection closed", crate::diag::exe_name(pid)));
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    let host = match TcpStream::connect_timeout(&addr, Duration::from_secs(5)) {
        Ok(h) => h,
        Err(e) => {
            log(&format!("router: pid {pid} (slot {slot}): host {addr} does not answer: {e}"));
            return;
        }
    };
    let behind = host.local_addr().ok().and_then(|a| process_behind(addr, a.port()));
    if host_pid.is_some() && behind.is_some() && behind != host_pid {
        log(&format!("router: pid {pid} (slot {slot}): {addr} is answered by pid {behind:?}, not by its host {host_pid:?}; connection closed"));
        return;
    }
    log(&format!("router: pid {pid} (slot {slot}) joined to {addr}, pid {behind:?}"));
    let _ = client.set_nodelay(true);
    let _ = host.set_nodelay(true);
    let (Ok(c2), Ok(h2)) = (client.try_clone(), host.try_clone()) else { return };
    let back = std::thread::spawn(move || pass(h2, c2));
    pass(client, host);
    let _ = back.join();
}

fn pass(mut from: TcpStream, mut to: TcpStream) {
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        match from.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                if to.write_all(&buf[..n]).is_err() {
                    break;
                }
            }
        }
    }
    // Either end gone: both go, as with a direct connection.
    let _ = to.shutdown(Shutdown::Both);
    let _ = from.shutdown(Shutdown::Both);
}

fn serve(conn: u64, pipe: std::fs::File) {
    let Some(b) = BROKER.get() else { return };
    let Ok(rf) = pipe.try_clone() else { return };
    let mut read = BufReader::new(rf);
    let mut write = pipe;
    let mut who: Option<Owner> = None;
    loop {
        let mut line = String::new();
        match read.read_line(&mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        let req: Value = serde_json::from_str(&line).unwrap_or(Value::Null);
        if req["op"] == json!("hello") {
            let quiet = {
                let i = b.lock();
                i.leases.is_empty() && !i.queue.iter().any(Waiting::asking)
            };
            if req["build"].as_u64().unwrap_or(0) > build() && quiet {
                let _ = write.write_all(b"{\"error\": \"replaced\"}\n");
                log("a newer build takes over");
                std::thread::sleep(Duration::from_millis(100));
                std::process::exit(0);
            }
            who = Some(Owner {
                key: req["key"].as_str().unwrap_or("?").into(),
                pid: req["pid"].as_u64().unwrap_or(0) as u32,
                label: req["label"].as_str().unwrap_or("?").into(),
            });
            if write.write_all(b"{\"ok\": true}\n").is_err() {
                break;
            }
            continue;
        }
        let answer = match &who {
            None => Err("say hello first".to_string()),
            Some(who) => {
                let mut out = |v: &Value| write.write_all(format!("{v}\n").as_bytes()).is_ok();
                b.handle(conn, who, &req, &mut out)
            }
        };
        let v = answer.unwrap_or_else(|e| json!({ "error": e }));
        if write.write_all(format!("{v}\n").as_bytes()).is_err() {
            break;
        }
    }
    let mut inner = b.lock();
    inner.input_queue.retain(|w| w.0 != conn);
    if inner.input.as_ref().is_some_and(|t| t.conn == conn) {
        inner.input = None;
    }
    drop(inner);
    b.changed.notify_all();
}

/// Did a broker leave tests behind? It should have none when it ends by itself.
pub fn left_tests() -> bool {
    read_json("mcp_leases.json").as_array().is_some_and(|l| !l.is_empty())
}

/// `teardown-mcp.exe --broker`.
pub fn run() {
    let _ = std::fs::create_dir_all(dir());
    build();
    let name = wide(PIPE);
    // Duplex; the first instance only: a second broker ends here. Byte mode, this PC only.
    let make = |first: bool| unsafe {
        CreateNamedPipeW(name.as_ptr(), 0x3 | if first { 0x0008_0000 } else { 0 }, 0x8, 255, 65536, 65536, 0, std::ptr::null_mut())
    };
    let mut pipe = make(true);
    if pipe == INVALID {
        return;
    }
    let b = BROKER.get_or_init(|| Broker { inner: Mutex::new(Inner::default()), changed: Condvar::new(), router: Mutex::new(None) });
    log(&format!("broker started (pid {})", std::process::id()));
    b.load();
    clean_command_files();
    std::thread::spawn(move || loop {
        if !b.tick() {
            log("nothing to do for 10 minutes: broker ends");
            std::process::exit(0);
        }
        std::thread::sleep(Duration::from_millis(1000));
    });
    let mut conn = 0;
    loop {
        let ok = unsafe { ConnectNamedPipe(pipe, std::ptr::null_mut()) } != 0 || unsafe { GetLastError() } == 535;
        let this = pipe;
        // The next instance before this one is served, so the name never goes away.
        pipe = make(false);
        if ok {
            conn += 1;
            let file = unsafe { std::fs::File::from_raw_handle(this as _) };
            std::thread::spawn(move || serve(conn, file));
        } else {
            unsafe { CloseHandle(this) };
        }
        if pipe == INVALID {
            log("cannot create another pipe instance: broker ends");
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn want(game_host: bool, windows: usize) -> Want {
        Want { game_host, windows, level: "l".into(), what: "test".into(), ..Default::default() }
    }

    fn lease(slot: usize, key: &str, w: Want) -> Lease {
        let now = Instant::now();
        Lease {
            slot,
            key: key.into(),
            label: key.into(),
            session: Proc { pid: 0, born: 0 },
            want: w,
            host_addr: (Ipv4Addr::LOCALHOST, GAME_PORT).into(),
            quarters: vec![],
            host: None,
            clients: vec![],
            state: Value::Null,
            need: Mem { ram: 2000, commit: 4000, vram: 1000 },
            host_peak: Mem::default(),
            window_peak: Mem::default(),
            granted: now,
            settled: None,
            learned: false,
            up: None,
            session_gone: None,
            last_used: now,
        }
    }

    fn waiting(ticket: u64, w: Want) -> Waiting {
        let now = Instant::now();
        Waiting { ticket, key: format!("w{ticket}"), label: format!("w{ticket}"), want: w, since: now, seen: now }
    }

    fn free(ram: u64) -> Outside {
        Outside { free: Mem { ram, commit: 40_000, vram: 8000 }, port_taken: None }
    }

    #[test]
    fn room_is_counted_with_what_still_loads() {
        let l = Limits::default();
        let need = Mem { ram: 2000, commit: 4000, vram: 1000 };
        let mut i = Inner::default();
        let now = Instant::now();
        // Alone: even with little memory.
        assert!(i.admit("b", &want(false, 1), need, &l, &free(1300), now).is_ok());
        assert!(i.admit("b", &want(false, 1), need, &l, &free(900), now).is_err());
        // Next to a loading test: its 2000 are still to come, and the reserve stays free.
        i.leases.push(lease(1, "a", want(false, 1)));
        assert!(i.admit("b", &want(false, 1), need, &l, &free(6600), now).is_ok());
        let e = i.admit("b", &want(false, 1), need, &l, &free(6400), now).unwrap_err();
        assert!(e.contains("not enough free memory") && e.contains("a (test)"), "{e}");
        // Once it is up, its memory is in the free number.
        i.leases[0].settled = now.checked_sub(Duration::from_secs(60));
        assert!(i.admit("b", &want(false, 1), need, &l, &free(4600), now).is_ok());
    }

    #[test]
    fn one_game_host_and_exclusive() {
        let l = Limits::default();
        let mut i = Inner::default();
        i.leases.push(lease(1, "a", want(true, 2)));
        let now = Instant::now();
        let m = Mem::default();
        assert!(i.admit("b", &want(true, 2), m, &l, &free(99_000), now).unwrap_err().contains("only one"));
        // A host alone may start once the one with clients listens, and not get clients then.
        assert!(i.admit("b", &want(true, 1), m, &l, &free(99_000), now).is_err());
        i.leases[0].up = Some(now);
        assert!(i.admit("b", &want(true, 1), m, &l, &free(99_000), now).is_ok());
        let mut b = lease(2, "b", want(true, 1));
        (b.granted, b.up) = (now + Duration::from_secs(1), Some(now + Duration::from_secs(9)));
        i.leases.push(b);
        assert!(i.admit("b", &want(true, 1), m, &l, &free(99_000), now).is_err());
        assert!(i.admit("a", &want(true, 1), m, &l, &free(99_000), now).is_ok());
        i.leases.pop();
        assert!(i.admit("b", &want(false, 2), m, &l, &free(99_000), now).is_ok());
        assert!(i.admit("b", &want(false, 3), m, &l, &free(99_000), now).unwrap_err().contains("at most 4"));
        let alone = Want { exclusive: true, ..want(false, 1) };
        assert!(i.admit("b", &alone, m, &l, &free(99_000), now).unwrap_err().contains("exclusive"));
        i.leases[0].want.exclusive = true;
        assert!(i.admit("b", &want(false, 0), m, &l, &free(99_000), now).unwrap_err().contains("to itself"));
    }

    #[test]
    fn a_sessions_own_program_is_not_in_its_way() {
        let l = Limits::default();
        let program = Want { program: true, ..want(false, 0) };
        let me = Owner { key: "a".into(), pid: 1, label: "a".into() }.program("x");
        assert_eq!((session_of(&me.key), session_of("a"), me.pid), ("a", "a", std::process::id()));
        let (now, m) = (Instant::now(), Mem::default());
        let mut i = Inner::default();
        i.leases.push(lease(1, "a", Want { exclusive: true, ..want(true, 2) }));
        // Whoever listens on the game's port is no matter to it.
        let taken = Outside { port_taken: Some((1, "x.exe".into())), ..free(99_000) };
        assert!(i.admit(&me.key, &program, m, &l, &taken, now).is_ok());
        // Alone, too, it waits until there is room for all of it.
        let need = Mem { ram: 5000, ..m };
        assert!(Inner::default().admit(&me.key, &program, need, &l, &free(5100), now).is_ok());
        assert!(Inner::default().admit(&me.key, &program, need, &l, &free(4900), now).is_err());
        assert!(Inner::default().admit("a", &want(false, 1), need, &l, &free(4900), now).is_ok());
        assert!(i.admit("b + x@1", &program, m, &l, &taken, now).unwrap_err().contains("to itself"));
        // The other way round, too; and its memory counts like any other's.
        i.leases = vec![lease(1, &me.key, program.clone())];
        assert!(i.admit("a", &Want { exclusive: true, ..want(true, 2) }, m, &l, &free(99_000), now).is_ok());
        assert!(i.admit("b", &Want { exclusive: true, ..want(true, 2) }, m, &l, &free(99_000), now).is_err());
        assert!(i.admit("a", &want(false, 1), Mem { ram: 2000, ..m }, &l, &free(6400), now).unwrap_err().contains("not enough"));
        assert_eq!(estimate(&program, &l, &Value::Null), l.program);
        let known = json!({"program l": {"ram_mb": 1000, "commit_mb": 2000}, "host l": {"ram_mb": 9, "commit_mb": 9}});
        assert_eq!(estimate(&program, &l, &known), Mem { ram: 1100, commit: 2200, vram: 0 });
    }

    #[test]
    fn first_come_first_served_but_not_behind_the_game_host() {
        let mut i = Inner::default();
        i.queue = vec![waiting(1, want(true, 2)), waiting(2, want(false, 1)), waiting(3, want(false, 1))];
        assert!(i.my_turn(1).is_ok());
        assert!(i.my_turn(2).unwrap_err().starts_with("1 ahead"));
        // The first waits for the one game host: a dedicated test may pass it, in order.
        i.leases.push(lease(1, "a", want(true, 2)));
        assert!(i.my_turn(2).is_ok());
        assert!(i.my_turn(3).unwrap_err().starts_with("1 ahead"));
        // One whose caller gave up keeps its place and holds nobody up.
        i.queue[1].seen = Instant::now().checked_sub(Duration::from_secs(30)).unwrap();
        assert!(i.my_turn(3).is_ok());
    }

    #[test]
    fn slots_and_quarters_are_not_shared() {
        let mut i = Inner::default();
        let mut a = lease(1, "a", want(false, 2));
        a.quarters = i.free_quarters(2);
        assert_eq!(a.quarters, [1, 2]);
        i.leases.push(a);
        assert_eq!(i.free_slot(), 2);
        assert_eq!(i.free_quarters(3), [3, 4, 1]);
        i.leases[0].slot = 2;
        assert_eq!(i.free_slot(), 1);
    }

    #[test]
    fn estimates_learn() {
        let l = Limits::default();
        let costs = json!({"window l": {"ram_mb": 1000, "commit_mb": 2000}});
        assert_eq!(estimate(&want(true, 2), &l, &costs), Mem { ram: 2200, commit: 4400, vram: l.window.vram * 2 });
        assert_eq!(estimate(&want(false, 0), &l, &costs), l.host);
        let lim = Limits::from_json(&json!({"max_windows": 2, "reserve": {"ram_mb": 5}}));
        assert_eq!((lim.max_windows, lim.reserve.ram, lim.reserve.commit), (2, 5, l.reserve.commit));
    }

    #[test]
    fn a_hold_keeps_others_from_keyboard_and_mouse() {
        let now = Instant::now();
        let me = Proc::new(std::process::id()).unwrap();
        let hold = |processes, until| Some(InputHold { key: "a".into(), label: "a".into(), what: "t".into(), processes, until });
        let turn = |conn, until| Some(InputTurn { conn, key: "a".into(), label: "a".into(), until });
        let mut i = Inner { input_queue: vec![(1, "b".into()), (2, "a".into()), (3, "a".into())], ..Default::default() };
        // In order while nobody has them.
        assert!(i.input_is_free(1) && !i.input_is_free(2));
        // Those of the session that has them, in their own order; the other waits.
        i.input_hold = hold(vec![me.clone()], now + Duration::from_secs(9));
        assert!(!i.input_is_free(1) && i.input_is_free(2) && !i.input_is_free(3));
        i.input = turn(2, now + Duration::from_secs(1));
        assert!(!i.input_is_free(3));
        // The turn's time is up, the hold's is not.
        i.end_input(now + Duration::from_secs(2));
        assert!(i.input.is_none() && i.input_hold.is_some());
        i.end_input(now + Duration::from_secs(9));
        assert!(i.input_hold.is_none() && i.input_is_free(1));
        // It ends with any of its processes.
        i.input_hold = hold(vec![me.clone(), Proc { born: 1, ..me }], now + Duration::from_secs(9));
        i.end_input(now);
        assert!(i.input_hold.is_none());
    }

    #[test]
    fn finds_a_connections_process() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let c = TcpStream::connect(l.local_addr().unwrap()).unwrap();
        let port = c.local_addr().unwrap().port();
        let row = tcp_rows().into_iter().find(|r| r.1 == Ipv4Addr::LOCALHOST && r.2 == port).unwrap();
        assert_eq!(row.3, std::process::id());
    }
}
