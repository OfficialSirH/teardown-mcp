//! Add-ons: programs on this PC whose tools this server passes on as if they were its own.
//!
//! An add-on is an MCP server itself, over its own standard input and output. `mcp_addons.json` in
//! the log folder (or the file TEARDOWN_MCP_ADDONS names) says which there are:
//!
//! ```json
//! {"<name>": {"command": ["C:/path/program.exe", "argument"], "env": {"NAME": "value"}}}
//! ```
//!
//! So tools that need something only some PCs have, such as a private program, need not be known
//! here at all. Where nothing is registered, or the program is not there, nobody hears of them;
//! where they are, their descriptions begin with `INTERNAL (<name>)`.
//!
//! The program is started when it is needed. An add-on that shares this PC's memory with the tests
//! says so in `_meta` (all of it optional):
//!
//! - of a tool, `"teardown-mcp/room": ["argument", ...]`: a call may take much memory, and these
//!   arguments decide how much. It waits in line like a test (broker.rs) and has a lease of its own.
//! - of a result, `"teardown-mcp/open": bool`: whether the program holds something for the next
//!   call. When it does not, it is ended and its room given back; without the note it stays.

use serde_json::{json, Map, Value};
#[cfg(windows)]
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant, SystemTime};

const ROOM: &str = "teardown-mcp/room";
const OPEN: &str = "teardown-mcp/open";
/// How long a program may take to say which tools it has.
const HELLO: Duration = Duration::from_secs(15);
/// How long it may go on after a cancellation, and after it was told to end.
const LETS_GO: Duration = Duration::from_secs(60);
const ENDS: Duration = Duration::from_secs(3);

/// Room on this PC for an add-on's program (the broker's side of it).
pub trait Room {
    /// Waits for it. `level`: what decides how much it is; `what`: for the others in line.
    fn take(&mut self, addon: &str, level: &str, what: &str, progress: &mut dyn FnMut(&str)) -> Result<(), String>;
    /// The program that has it. `ready`: it has taken what it needs.
    fn used_by(&mut self, addon: &str, pid: u32, ready: bool);
    fn give_back(&mut self, addon: &str);
}

/// A tool as the add-on has it.
#[derive(Clone)]
struct Tool {
    name: String,
    /// What a client of this server is shown.
    shown: Value,
    /// The arguments that decide how much memory a call takes; None: it takes none worth a wait.
    room: Option<Vec<String>>,
}

struct Addon {
    name: String,
    command: Vec<String>,
    env: Map<String, Value>,
    /// Its tools and what it says of itself, for the program with this file time.
    known: Option<(SystemTime, Vec<Tool>, String)>,
    running: Option<Running>,
    /// It has room from the broker.
    has_room: bool,
}

/// The program, while it runs.
struct Running {
    child: Child,
    input: Option<ChildStdin>,
    lines: Receiver<Value>,
    calls: u64,
}

#[derive(Default)]
pub struct Addons {
    file: PathBuf,
    log_dir: PathBuf,
    read: Option<SystemTime>,
    all: Vec<Addon>,
}

fn changed(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}

impl Addons {
    pub fn new(log_dir: &Path) -> Addons {
        let file = std::env::var_os("TEARDOWN_MCP_ADDONS").filter(|v| !v.is_empty()).map_or_else(|| log_dir.join("mcp_addons.json"), PathBuf::from);
        Addons { file, log_dir: log_dir.into(), ..Default::default() }
    }

    /// Reads which there are, when the file has changed, and asks each for its tools. What does not
    /// work is left out, with a line on the error output. `taken`: names that others have already.
    pub fn refresh(&mut self, taken: &[String]) {
        let now = changed(&self.file);
        if now != self.read || now.is_none() {
            self.read = now;
            self.all = now.and_then(|_| std::fs::read_to_string(&self.file).ok()).map_or_else(Vec::new, |text| match parse(&text) {
                Ok(all) => all,
                Err(e) => {
                    eprintln!("teardown-mcp: {}: {e}", self.file.display());
                    Vec::new()
                }
            });
        }
        let mut names = taken.to_vec();
        for a in &mut self.all {
            let Some(built) = changed(Path::new(&a.command[0])) else {
                a.known = None;
                continue;
            };
            if a.known.as_ref().is_none_or(|k| k.0 != built) {
                a.known = None;
                match a.ask_tools(&self.log_dir) {
                    Ok((tools, about)) => a.known = Some((built, tools, about)),
                    Err(e) => eprintln!("teardown-mcp: add-on {}: {e}", a.name),
                }
            }
            if let Some((_, tools, _)) = &mut a.known {
                tools.retain(|t| {
                    let free = !names.contains(&t.name);
                    if free {
                        names.push(t.name.clone());
                    } else {
                        eprintln!("teardown-mcp: add-on {}: there is another tool called {}", a.name, t.name);
                    }
                    free
                });
            }
        }
    }

    /// Their tools, for tools/list.
    pub fn tools(&self) -> impl Iterator<Item = Value> + '_ {
        self.all.iter().filter_map(|a| a.known.as_ref()).flat_map(|k| k.1.iter().map(|t| t.shown.clone()))
    }

    /// What they say of themselves, for this server's instructions.
    pub fn instructions(&self) -> String {
        let told = |a: &Addon| a.known.as_ref().filter(|k| !k.2.is_empty()).map(|k| format!("\n\nInternal add-on \"{}\", on this PC only: {}", a.name, k.2));
        self.all.iter().filter_map(told).collect()
    }

    pub fn has(&self, tool: &str) -> bool {
        self.of(tool).is_some()
    }

    fn of(&self, tool: &str) -> Option<usize> {
        self.all.iter().position(|a| a.known.as_ref().is_some_and(|k| k.1.iter().any(|t| t.name == tool)))
    }

    /// The add-ons that hold something open.
    pub fn open(&self) -> Vec<&str> {
        self.all.iter().filter(|a| a.has_room).map(|a| a.name.as_str()).collect()
    }

    pub fn call(
        &mut self,
        tool: &str,
        args: &Value,
        room: &mut dyn Room,
        cancelled: &dyn Fn() -> bool,
        progress: &mut dyn FnMut(&str),
    ) -> Result<Vec<Value>, String> {
        let i = self.of(tool).ok_or_else(|| format!("unknown tool: {tool}"))?;
        let a = &mut self.all[i];
        let of = a.known.iter().flat_map(|k| &k.1).find(|t| t.name == tool).and_then(|t| t.room.clone());
        // What was open went with the program: its room is free, and the next one begins anew.
        let ended = a.running.as_mut().and_then(|r| r.child.try_wait().ok().flatten());
        if let Some(status) = ended {
            a.stop(room);
            if of.is_none() {
                return Err(format!("the add-on {} has ended ({status}), and what it had open with it.{}", a.name, a.last_words(&self.log_dir)));
            }
        }
        if let Some(names) = of {
            let level = cost_key(&a.name, &names, args);
            room.take(&a.name, &level, &format!("{tool} {}", level.split_once(' ').map_or("", |l| l.1)), progress)?;
            a.has_room = true;
        }
        let done = a.start(&self.log_dir).and_then(|()| {
            if let Some(r) = a.running.as_ref().filter(|_| a.has_room) {
                room.used_by(&a.name, r.child.id(), false);
            }
            a.request("tools/call", json!({"name": tool, "arguments": args, "_meta": {"progressToken": 1}}), None, cancelled, progress)
        });
        let result = match done {
            Ok(result) => result,
            Err(e) => {
                a.stop(room);
                return Err(format!("{e}{}", a.last_words(&self.log_dir)));
            }
        };
        match (result["_meta"][OPEN].as_bool(), &a.running) {
            (Some(false), _) => a.stop(room),
            (_, Some(r)) if a.has_room => room.used_by(&a.name, r.child.id(), true),
            _ => {}
        }
        let content = result["content"].as_array().cloned().unwrap_or_default();
        if result["isError"] == json!(true) {
            let texts: Vec<&str> = content.iter().filter_map(|c| c["text"].as_str()).collect();
            return Err(texts.join("\n"));
        }
        Ok(content)
    }
}

/// What the broker remembers a call's memory by.
fn cost_key(addon: &str, names: &[String], args: &Value) -> String {
    let word = |v: &Value| match v {
        Value::Null => None,
        Value::String(s) => Some(s.clone()),
        Value::Array(all) => Some(all.iter().map(|v| v.as_str().map_or_else(|| v.to_string(), String::from)).collect::<Vec<_>>().join(" ")),
        v => Some(v.to_string()),
    };
    let words = std::iter::once(addon.to_string()).chain(names.iter().filter_map(|n| word(&args[n.as_str()])));
    words.collect::<Vec<_>>().join(" ").chars().take(200).collect()
}

fn parse(text: &str) -> Result<Vec<Addon>, String> {
    let v: Value = serde_json::from_str(text).map_err(|e| e.to_string())?;
    let mut all = Vec::new();
    for (name, a) in v.as_object().ok_or("it has to be an object: a name, and what it is")? {
        if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
            return Err(format!("the name {name:?} may have letters, digits, - and _ only"));
        }
        let command: Vec<String> = a["command"].as_array().into_iter().flatten().filter_map(|c| c.as_str().map(String::from)).collect();
        if command.is_empty() {
            return Err(format!("{name}: \"command\" is a list, the program first"));
        }
        all.push(Addon { name: name.clone(), command, env: a["env"].as_object().cloned().unwrap_or_default(), known: None, running: None, has_room: false });
    }
    Ok(all)
}

/// A tool as clients of this server see it.
fn shown(addon: &str, mut tool: Value) -> Option<Tool> {
    let name = tool["name"].as_str()?.to_string();
    tool["description"] = json!(format!("INTERNAL ({addon}): {}", tool["description"].as_str().unwrap_or_default()));
    let mut room = None;
    if let Some(meta) = tool.get_mut("_meta").and_then(Value::as_object_mut) {
        room = meta.remove(ROOM).map(|v| v.as_array().into_iter().flatten().filter_map(|n| n.as_str().map(String::from)).collect());
    }
    if tool["_meta"].as_object().is_some_and(Map::is_empty) {
        tool.as_object_mut()?.remove("_meta");
    }
    Some(Tool { name, shown: tool, room })
}

impl Addon {
    fn log_file(&self, log_dir: &Path) -> PathBuf {
        log_dir.join(format!("mcp_addon_{}.log", self.name))
    }

    /// Starts the program, if it does not run.
    fn start(&mut self, log_dir: &Path) -> Result<(), String> {
        if self.running.is_some() {
            return Ok(());
        }
        crate::mptest::keep_stdio_private();
        let path = self.log_file(log_dir);
        // Several sessions write to it: each start goes on where it is, until it is long.
        let long = std::fs::metadata(&path).is_ok_and(|m| m.len() > 2_000_000);
        let log = std::fs::OpenOptions::new().create(true).append(!long).write(true).truncate(long).open(&path);
        let mut command = Command::new(&self.command[0]);
        command.args(&self.command[1..]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(log.map_or_else(|_| Stdio::null(), Stdio::from));
        command.envs(self.env.iter().filter_map(|(k, v)| Some((k, v.as_str()?))));
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            // CREATE_NO_WINDOW, and BELOW_NORMAL_PRIORITY_CLASS as for the tests' windows.
            command.creation_flags(0x0800_0000 | 0x4000);
        }
        let mut child = command.spawn().map_err(|e| format!("cannot start {}: {e}", self.command[0]))?;
        let input = child.stdin.take();
        let output = child.stdout.take().ok_or("it has no output")?;
        let (tx, lines) = channel();
        std::thread::spawn(move || {
            for line in BufReader::new(output).lines().map_while(Result::ok) {
                if serde_json::from_str(&line).is_ok_and(|v| tx.send(v).is_err()) {
                    break;
                }
            }
        });
        self.running = Some(Running { child, input, lines, calls: 0 });
        let hello = json!({"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "teardown-mcp", "version": env!("CARGO_PKG_VERSION")}});
        let about = self.request("initialize", hello, Some(HELLO), &|| false, &mut |_| {});
        let about = about.and_then(|about| self.send(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"})).map(|()| about));
        match about {
            Ok(about) => {
                if let Some(k) = &mut self.known {
                    k.2 = about["instructions"].as_str().unwrap_or_default().into();
                }
                Ok(())
            }
            Err(e) => {
                self.end();
                Err(e)
            }
        }
    }

    fn ask_tools(&mut self, log_dir: &Path) -> Result<(Vec<Tool>, String), String> {
        // `start` notes what the program says of itself beside what is known of it.
        self.known = Some((SystemTime::UNIX_EPOCH, Vec::new(), String::new()));
        let was_running = self.running.is_some();
        let list = self.start(log_dir).and_then(|()| self.request("tools/list", json!({}), Some(HELLO), &|| false, &mut |_| {}));
        if !was_running {
            self.end();
        }
        let about = self.known.take().map(|k| k.2).unwrap_or_default();
        let tools = list?["tools"].as_array().into_iter().flatten().filter_map(|t| shown(&self.name, t.clone())).collect();
        Ok((tools, about))
    }

    fn send(&mut self, message: &Value) -> Result<(), String> {
        let input = self.running.as_mut().and_then(|r| r.input.as_mut()).ok_or("it does not run")?;
        writeln!(input, "{message}").and_then(|()| input.flush()).map_err(|e| format!("the add-on {} does not listen: {e}", self.name))
    }

    /// Asks the program, and waits for its answer; `limit`: no longer than that.
    fn request(
        &mut self,
        method: &str,
        params: Value,
        limit: Option<Duration>,
        cancelled: &dyn Fn() -> bool,
        progress: &mut dyn FnMut(&str),
    ) -> Result<Value, String> {
        let id = self.running.as_mut().map_or(0, |r| {
            r.calls += 1;
            r.calls
        });
        self.send(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))?;
        let begun = Instant::now();
        let mut told: Option<Instant> = None;
        loop {
            let Some(r) = &self.running else { return Err("it does not run".into()) };
            match r.lines.recv_timeout(Duration::from_millis(100)) {
                Ok(v) if v["id"] == json!(id) && v.get("method").is_none() => {
                    return match v.get("error") {
                        Some(e) => Err(e["message"].as_str().map_or_else(|| e.to_string(), String::from)),
                        None => Ok(v["result"].clone()),
                    };
                }
                Ok(v) if v["method"] == json!("notifications/progress") => progress(v["params"]["message"].as_str().unwrap_or("...")),
                // It may ask something itself; nothing of that is offered here.
                Ok(v) if v.get("method").is_some() && v.get("id").is_some() => {
                    let answer = json!({"jsonrpc": "2.0", "id": v["id"], "error": {"code": -32601, "message": "not offered"}});
                    self.send(&answer)?;
                }
                Ok(_) | Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return Err(format!("the add-on {} ended without an answer", self.name)),
            }
            if limit.is_some_and(|l| begun.elapsed() > l) {
                return Err(format!("the add-on {} did not answer within {} s", self.name, begun.elapsed().as_secs()));
            }
            match told {
                None if cancelled() => {
                    told = Some(Instant::now());
                    self.send(&json!({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": id}}))?;
                }
                Some(t) if t.elapsed() > LETS_GO => {
                    return Err(format!("the add-on {} went on after the call was cancelled, and was ended with what it had open", self.name));
                }
                _ => {}
            }
        }
    }

    /// Ends the program, and gives its room back.
    fn stop(&mut self, room: &mut dyn Room) {
        self.end();
        if std::mem::take(&mut self.has_room) {
            room.give_back(&self.name);
        }
    }

    fn end(&mut self) {
        let Some(mut r) = self.running.take() else { return };
        // The end of its input tells it to end.
        r.input = None;
        let begun = Instant::now();
        while begun.elapsed() < ENDS {
            if !matches!(r.child.try_wait(), Ok(None)) {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let _ = r.child.kill();
        let _ = r.child.wait();
    }

    /// The last lines of its log.
    fn last_words(&self, log_dir: &Path) -> String {
        let path = self.log_file(log_dir);
        let bytes = std::fs::read(&path).unwrap_or_default();
        let text = String::from_utf8_lossy(&bytes);
        let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
        if lines.is_empty() {
            return String::new();
        }
        format!("\nThe end of {}:\n{}", path.display(), lines[lines.len().saturating_sub(8)..].join("\n"))
    }
}

impl Drop for Addon {
    fn drop(&mut self) {
        self.end();
    }
}

/// Room on a system without the broker: always.
#[cfg_attr(windows, allow(dead_code))]
#[derive(Default)]
pub struct Always;

impl Room for Always {
    fn take(&mut self, _: &str, _: &str, _: &str, _: &mut dyn FnMut(&str)) -> Result<(), String> {
        Ok(())
    }
    fn used_by(&mut self, _: &str, _: u32, _: bool) {}
    fn give_back(&mut self, _: &str) {}
}

/// Room from the broker: for each add-on a lease beside the session's test.
#[cfg(windows)]
pub struct Leases {
    owner: crate::broker::Owner,
    of: HashMap<String, (crate::broker::Client, String)>,
}

#[cfg(windows)]
impl Leases {
    pub fn new(owner: crate::broker::Owner) -> Leases {
        Leases { owner, of: HashMap::new() }
    }
}

#[cfg(windows)]
impl Room for Leases {
    fn take(&mut self, addon: &str, level: &str, what: &str, progress: &mut dyn FnMut(&str)) -> Result<(), String> {
        let mut req = json!({"op": "renew", "program": true, "level": level, "what": format!("{addon}: {what}")});
        if let Some((client, had)) = self.of.get_mut(addon) {
            if had == level || client.call(&req, &mut |_| true).is_ok() {
                *had = level.into();
                return Ok(());
            }
            self.give_back(addon);
        }
        let mut client = crate::broker::Client::connect(&self.owner.program(addon), true)?;
        req["op"] = json!("acquire");
        req["wait_secs"] = json!(600);
        client.call(&req, &mut |w| {
            progress(w);
            !crate::cancelled()
        })?;
        self.of.insert(addon.into(), (client, level.into()));
        Ok(())
    }

    fn used_by(&mut self, addon: &str, pid: u32, ready: bool) {
        if let Some((client, _)) = self.of.get_mut(addon) {
            let _ = client.call(&json!({"op": "update", "host_pid": pid, "ready": ready}), &mut |_| true);
        }
    }

    fn give_back(&mut self, addon: &str) {
        if let Some((mut client, _)) = self.of.remove(addon) {
            let _ = client.call(&json!({"op": "release"}), &mut |_| true);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PRETEND: &str = "TEARDOWN_MCP_PRETENDS_TO_BE_AN_ADDON";

    /// Not a test: the add-on of the tests below, which start this program again for it. The test
    /// runner's own lines on the output are no JSON and are passed over.
    #[test]
    fn pretends_to_be_an_addon() {
        if std::env::var_os(PRETEND).is_none() {
            return;
        }
        let say = |v: Value| println!("{v}");
        let mut open = false;
        let mut lines = std::io::stdin().lines().map_while(Result::ok).filter_map(|l| serde_json::from_str::<Value>(&l).ok());
        while let Some(m) = lines.next() {
            let answer = |result: Value| say(json!({"jsonrpc": "2.0", "id": m["id"], "result": result}));
            let tool = |name: &str, meta: Value| json!({"name": name, "description": "Does it.", "inputSchema": {"type": "object"}, "_meta": meta});
            match m["method"].as_str() {
                Some("initialize") => answer(json!({"instructions": "Be kind."})),
                Some("tools/list") => {
                    let plain = json!({"name": "x_say", "description": "Says it.", "inputSchema": {"type": "object"}});
                    let close = tool("x_close", json!({"other": 1}));
                    answer(json!({"tools": [plain, tool("x_open", json!({ROOM: ["level", "mods"]})), close, tool("x_wait", json!({})), tool("x_die", json!({})), tool("ping", json!({}))]}));
                }
                Some("tools/call") => {
                    let name = m["params"]["name"].as_str().unwrap_or_default();
                    match name {
                        "x_open" => open = true,
                        "x_close" => open = false,
                        "x_die" => {
                            eprintln!("it was too much");
                            std::process::exit(3);
                        }
                        "x_wait" => {
                            say(json!({"jsonrpc": "2.0", "method": "notifications/progress", "params": {"message": "half of it"}}));
                            let stop = lines.next().unwrap_or_default();
                            assert_eq!((&stop["method"], &stop["params"]["requestId"]), (&json!("notifications/cancelled"), &m["id"]));
                        }
                        _ => {}
                    }
                    let text = json!([{"type": "text", "text": m["params"]["arguments"]["text"].as_str().unwrap_or("done")}]);
                    answer(json!({"content": text, "isError": m["params"]["arguments"]["fail"] == json!(true), "_meta": {OPEN: open}}));
                }
                _ => {}
            }
        }
    }

    /// Writes down what is asked of it.
    #[derive(Default)]
    struct Noted(Vec<String>);

    impl Room for Noted {
        fn take(&mut self, addon: &str, level: &str, what: &str, _: &mut dyn FnMut(&str)) -> Result<(), String> {
            self.0.push(format!("take {addon}: {level}: {what}"));
            Ok(())
        }
        fn used_by(&mut self, _: &str, _: u32, ready: bool) {
            self.0.push(format!("used, ready {ready}"));
        }
        fn give_back(&mut self, addon: &str) {
            self.0.push(format!("back {addon}"));
        }
    }

    /// The add-ons of a file, in a folder of its own that is removed at the end.
    struct Fixture {
        addons: Addons,
        dir: PathBuf,
    }

    impl Fixture {
        fn new(name: &str, file: &Value) -> Fixture {
            let dir = std::env::temp_dir().join(format!("teardown-mcp-addons-{}-{name}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("mcp_addons.json"), file.to_string()).unwrap();
            let addons = Addons { file: dir.join("mcp_addons.json"), log_dir: dir.clone(), ..Default::default() };
            Fixture { addons, dir }
        }

        fn call(&mut self, tool: &str, args: Value, room: &mut Noted) -> Result<Vec<Value>, String> {
            self.addons.call(tool, &args, room, &|| false, &mut |_| {})
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            self.addons.all.clear();
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn pretend() -> Value {
        let me = std::env::current_exe().unwrap();
        json!({"command": [me, "--exact", "addons::tests::pretends_to_be_an_addon", "--nocapture"], "env": {PRETEND: "1"}})
    }

    #[test]
    fn where_there_is_none_nobody_hears_of_it() {
        let mut f = Fixture::new("none", &json!({"x": {"command": ["/no/such/program", "mcp"]}}));
        f.addons.refresh(&[]);
        assert_eq!((f.addons.tools().count(), f.addons.instructions().as_str(), f.addons.has("x_say")), (0, "", false));
        f.addons.file = f.dir.join("nothing.json");
        f.addons.refresh(&[]);
        assert!(f.addons.all.is_empty());
        assert!(parse("[]").is_err() && parse(r#"{"x": {}}"#).is_err() && parse(r#"{"a b": {"command": ["x"]}}"#).is_err());
    }

    #[test]
    fn its_tools_are_passed_on_as_internal_ones() {
        let mut f = Fixture::new("tools", &json!({"x": pretend()}));
        f.addons.refresh(&["ping".into()]);
        let tools: Vec<Value> = f.addons.tools().collect();
        let names: Vec<&str> = tools.iter().filter_map(|t| t["name"].as_str()).collect();
        // This server's own ping stays the only one.
        assert_eq!(names, ["x_say", "x_open", "x_close", "x_wait", "x_die"]);
        assert_eq!((&tools[0]["description"], tools[1].get("_meta")), (&json!("INTERNAL (x): Says it."), None));
        assert_eq!(tools[2]["_meta"], json!({"other": 1}));
        assert!(f.addons.instructions().contains("Be kind."));
        assert!(f.addons.all[0].running.is_none());
    }

    #[test]
    fn it_runs_while_it_has_something_open() {
        let mut f = Fixture::new("open", &json!({"x": pretend()}));
        f.addons.refresh(&[]);
        let mut room = Noted::default();
        assert_eq!(f.call("x_say", json!({"text": "hello"}), &mut room).unwrap()[0]["text"], "hello");
        assert_eq!(f.call("x_say", json!({"text": "no", "fail": true}), &mut room).unwrap_err(), "no");
        assert!(f.addons.all[0].running.is_none() && room.0.is_empty());
        f.call("x_open", json!({"level": "yard", "mods": ["a", "b"], "size": 3}), &mut room).unwrap();
        assert_eq!(room.0, ["take x: x yard a b: x_open yard a b", "used, ready false", "used, ready true"]);
        assert!(f.addons.all[0].running.is_some() && f.addons.open() == ["x"]);
        room.0.clear();
        f.call("x_close", json!({}), &mut room).unwrap();
        assert_eq!(room.0.last().map(String::as_str), Some("back x"));
        assert!(f.addons.all[0].running.is_none() && f.addons.open().is_empty());
    }

    #[test]
    fn its_end_is_told_with_its_last_words() {
        let mut f = Fixture::new("end", &json!({"x": pretend()}));
        f.addons.refresh(&[]);
        let mut room = Noted::default();
        f.call("x_open", json!({}), &mut room).unwrap();
        let e = f.call("x_die", json!({}), &mut room).unwrap_err();
        assert!(e.contains("ended without an answer") && e.contains("it was too much"), "{e}");
        assert_eq!(room.0.last().map(String::as_str), Some("back x"));
        // The next one begins anew.
        assert_eq!(f.call("x_say", json!({"text": "again"}), &mut room).unwrap()[0]["text"], "again");
    }

    #[test]
    fn a_cancellation_and_the_progress_go_through() {
        let mut f = Fixture::new("cancel", &json!({"x": pretend()}));
        f.addons.refresh(&[]);
        let heard = std::cell::RefCell::new(Vec::new());
        let done = f.addons.call("x_wait", &json!({}), &mut Noted::default(), &|| !heard.borrow().is_empty(), &mut |m| heard.borrow_mut().push(m.to_string()));
        assert_eq!(done.unwrap()[0]["text"], "done");
        assert_eq!(*heard.borrow(), ["half of it"]);
    }
}
