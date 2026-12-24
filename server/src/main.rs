//! Teardown MCP server (stdio). Drives a running Teardown through the "MCP Bridge" mod.

mod addons;
mod bridge;
#[cfg(windows)]
mod broker;
mod errors;
mod mptest;
#[cfg(windows)]
mod diag;
mod exe_names;
mod name_tables;
#[cfg(windows)]
mod input;
#[cfg(windows)]
mod helper;
#[cfg(any(windows, test))]
mod block;
#[cfg(windows)]
mod notice;
#[cfg(windows)]
mod own_exe;
#[cfg(windows)]
mod profiler;
#[cfg(windows)]
mod audio;
#[cfg(windows)]
mod shot;

use bridge::{Bridge, Cmd, Timeouts};
use serde_json::{json, Map, Value};
use std::io::{BufRead, Write};
use std::path::PathBuf;
use std::time::Duration;

const INSTRUCTIONS: &str = "Drives a running Teardown game through the in-game \"MCP Bridge\" mod, for developing Teardown mods. \
The game must be inside a level with the mod enabled. Mod scripts do not run in the main menu, and in the single-player pause menu only side=client commands run (any other side answers at once that the game is paused; run_lua side=client with SetPaused(false) resumes it). Do not quit to the menu or load a level path you are not sure of. The game may have been closed since your last call: after 5 minutes without an answer the server first checks the game windows and says at once if none is open (then ask the user or use mp_test_start; do not retry). If the game stops answering, take a screenshot; in the pause menu, send_input can click Continue, otherwise ask the user. \
After editing another mod's scripts, XML or assets, call reload_scene: it restarts the level and returns only once the new scene is running (this can take minutes for heavy mods). \
Scripts are #version 2: the host has a server half and a client half with separate Lua globals; pick the half with `side`. \
World changes (spawn, delete, moving bodies, player health) belong on the server; Ui* and local-player camera/input belong on the client. \
run_lua runs in the bridge mod's own script, so it sees the engine API and the registry but not other scripts' Lua globals. \
Several sessions share this PC: a test start waits in line by itself when there is no room (test_queue shows who runs and waits), every tool sees only this session's test and the normal game, and a test you no longer need keeps others waiting, so stop it. \
No test has to wait for the user to be away: one that needs no keyboard or mouse just runs, and send_input, aim and record keep the user's own out while they send. For a test that has to keep them out from call to call, or that uses a gamepad or a window of its own, use block_input for as long as it needs it. \
reload_scene, mp_test_start and mp_test_join list the script errors they caused; script_errors looks again later. \
The message of a Lua runtime error shows only as red text on screen: use screenshot to see it.";

/// What profiler readings mean; shared by profiler_read and profiler_ab.
const PROFILER_NOTE: &str = "Values are the panel's own numbers, read exactly from its pixel font (a digit that does not match is rejected, never guessed). n is how many readings had the row (a capture identical to the one before is skipped: unchanged_skipped). The panel shows the current frame's times, not an average: neighbouring readings 100 ms apart barely correlate, so sd / sqrt(n) is about the error of the mean. sd is the spread between frames. With the profiler open the game runs one update per frame and caps at 60 FPS. The panel must stay visible: a window or menu over it hides rows.";

fn send(msg: &Value) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{}", msg);
    let _ = out.flush();
}

#[cfg(windows)]
fn host_test_window() -> bool {
    !diag::games(Some("TD - Host")).is_empty()
}

#[cfg(not(windows))]
fn host_test_window() -> bool {
    false
}

#[cfg(windows)]
fn client_test_window() -> bool {
    !diag::clients().is_empty()
}

#[cfg(not(windows))]
fn client_test_window() -> bool {
    false
}

/// How many multiplayer test client windows are open.
#[cfg(windows)]
fn client_windows() -> usize {
    diag::clients().len()
}

/// A multiplayer test window of either kind is open: replies come through the logs.
fn test_window() -> bool {
    host_test_window() || client_test_window()
}

/// What the broker gave this session (broker.rs): its place among the tests on this PC.
#[derive(Clone, Default)]
struct Lease {
    slot: usize,
    /// The game's own test host (else a dedicated one).
    game_host: bool,
    exclusive: bool,
    /// Where a dedicated host has to listen.
    host_addr: String,
    /// Screen quarters for its windows; empty: the test has the screen to itself.
    quarters: Vec<usize>,
    host_pid: Option<u32>,
}

impl Lease {
    fn quarter(&self, window: usize) -> Option<usize> {
        self.quarters.get(window).copied()
    }
}

/// A dedicated-server test: the host program this session started.
#[derive(Clone)]
struct Dedicated {
    host_pid: u32,
    /// Its output, in the log folder (read_log reads it).
    log: String,
    /// A client counts as in once the output has one more line with this text (else: once its
    /// bridge answers).
    client_ready_text: Option<String>,
}

/// A multiplayer test client this server started.
#[derive(Clone)]
struct TestClient {
    /// 1, 2, ...: numbers the clients of one kind.
    n: usize,
    /// Its log file in the log folder.
    log: String,
    pid: u32,
    /// Its player id in the session, once it joined.
    player: Option<i64>,
}

/// The ready, non-host player in a host ping whose id is not in `known`.
fn new_player(info: &Value, known: &[Value]) -> Option<i64> {
    info["players"]
        .as_array()?
        .iter()
        .find(|p| p["ready"] == json!(true) && p["host"] != json!(true) && !known.contains(&p["id"]))
        .and_then(|p| p["id"].as_i64())
}

/// One recorded expression: sample count, errors, first / last value, and min / max when the
/// values are numbers.
fn summarise(expr: &str, vals: &[&Value]) -> Value {
    let errors = vals.iter().filter(|v| v.get("error").is_some()).count();
    let nums: Vec<f64> = vals.iter().filter_map(|v| v.as_f64()).collect();
    let mut o = json!({"expr": expr, "first": vals.first().copied(), "last": vals.last().copied()});
    if errors > 0 {
        o["errors"] = json!(errors);
        o["first_error"] = vals.iter().find_map(|v| v.get("error")).cloned().unwrap_or(Value::Null);
    }
    if !nums.is_empty() && nums.len() == vals.len() {
        o["min"] = json!(nums.iter().cloned().fold(f64::INFINITY, f64::min));
        o["max"] = json!(nums.iter().cloned().fold(f64::NEG_INFINITY, f64::max));
    }
    o
}

/// The last `n` lines of a text.
fn tail_lines(s: &str, n: usize) -> String {
    let lines: Vec<&str> = s.lines().collect();
    lines[lines.len().saturating_sub(n)..].join("\n")
}

/// Player ids listed in a host ping.
fn player_ids(info: &Value) -> Vec<Value> {
    info["players"].as_array().map(|ps| ps.iter().map(|p| p["id"].clone()).collect()).unwrap_or_default()
}

fn describe_clients(cs: &[TestClient]) -> String {
    if cs.is_empty() {
        return "none".into();
    }
    cs.iter()
        .map(|c| match c.player {
            Some(p) => format!("player {p} (pid {}, {})", c.pid, c.log),
            None => format!("player ? (pid {}, {})", c.pid, c.log),
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// The request being answered, and whether its client has cancelled it: a call can wait in line for
/// long, and must not start a game nobody waits for any more.
static CURRENT: std::sync::Mutex<Option<Value>> = std::sync::Mutex::new(None);
static CANCELLED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn cancelled() -> bool {
    CANCELLED.load(std::sync::atomic::Ordering::SeqCst)
}

/// A request starts.
fn begin(id: &Value) {
    let mut c = CURRENT.lock().unwrap_or_else(|e| e.into_inner());
    *c = Some(id.clone());
    CANCELLED.store(false, std::sync::atomic::Ordering::SeqCst);
}

/// Reads stdin on a thread of its own, so that a cancellation is seen while a call runs.
fn requests() -> std::sync::mpsc::Receiver<String> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines() {
            let Ok(line) = line else { break };
            if line.contains("notifications/cancelled") {
                let msg: Value = serde_json::from_str(&line).unwrap_or(Value::Null);
                let c = CURRENT.lock().unwrap_or_else(|e| e.into_inner());
                if msg["method"] == json!("notifications/cancelled") && c.as_ref() == Some(&msg["params"]["requestId"]) {
                    CANCELLED.store(true, std::sync::atomic::Ordering::SeqCst);
                }
                continue;
            }
            if tx.send(line).is_err() {
                break;
            }
        }
    });
    rx
}

fn env_path(name: &str) -> Option<PathBuf> {
    std::env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from)
}

fn tool(name: &str, description: &str, props: Value, required: &[&str]) -> Value {
    json!({
        "name": name,
        "description": description,
        "inputSchema": { "type": "object", "properties": props, "required": required }
    })
}

/// The level a dedicated host's arguments name, for the broker's memory estimates.
fn level_of(args: &[String]) -> String {
    let is_mod = |a: &String| ["builtin-", "local-", "steam-", "dlc-"].iter().any(|p| a.starts_with(p));
    let after = |name: &str| args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned();
    let level = after("--level-mod").or_else(|| args.iter().find(|a| is_mod(a)).cloned()).unwrap_or_default();
    match after("--level") {
        Some(l) => format!("{level} {l}"),
        None => level,
    }
}

/// Every tool that works on a window or a script side also takes `client`.
fn tools() -> Value {
    let mut list = tool_list();
    let client = json!({"type": "integer", "description": "With several multiplayer test clients (mp_test_start players 3+, or more than one mp_test_join): the player id of the client whose game (side=remote) or window this is for; mp_test_start / mp_test_join list them. They all share the title \"TD - Client1\"."});
    for t in list.as_array_mut().into_iter().flatten() {
        let props = &mut t["inputSchema"]["properties"];
        if props.get("side").is_some() || props.get("window").is_some() {
            props["client"] = client.clone();
        }
    }
    list
}

/// The names of this server's own tools.
fn own_names() -> Vec<String> {
    tool_list().as_array().into_iter().flatten().filter_map(|t| t["name"].as_str().map(String::from)).collect()
}

fn tool_list() -> Value {
    let side = json!({"type": "string", "enum": ["server", "client", "draw", "remote"], "description": "Where it runs (default server). server / client: the host game's two script halves. draw: the host's client.draw callback, the only place Ui* functions exist. remote: the joined client's game (local multiplayer test only), to see what a non-host player's game sees; with several clients, `client` picks one."});
    let vec3 = |d: &str| json!({"type": "array", "items": {"type": "number"}, "minItems": 3, "maxItems": 3, "description": d});
    let rot = json!({"type": "array", "items": {"type": "number"}, "description": "Rotation: quaternion [x,y,z,w] or Euler degrees [x,y,z]."});
    let timeout = json!({"type": "number", "description": "Seconds to wait for the new scene (default 1800; heavy mods can take minutes)."});
    let queue_secs = json!({"type": "number", "description": "Seconds to wait in line for room on this PC when other sessions' tests are running (default 600). The place in line is kept for 2 minutes after that: call again to go on waiting."});
    let exclusive = json!({"type": "boolean", "description": "Run alone: wait until no other session's test runs, and let none start next to it (for performance measurements; default false). Stop the test as soon as you are done."});
    let player = json!({"type": "integer", "description": "Player id (default 0: the host on the server, the local player on the client)."});
    json!([
        tool("ping", "Check that the game answers. Returns game version, level path, scene counter, the players (on the server side each with `ready`: that player's own game has loaded the level and runs its scripts), `state` (\"PLAY\" in a level), `paused` (a pause menu is open; in the multiplayer test nothing stops) and `paused_sp` (single-player pause: only side=client commands run).", json!({"side": side}), &[]),
        tool("test_queue", "What runs on this PC for all sessions: every test with its session, windows, memory and age, who waits in line, free memory, and the limits (mcp_limits.json changes them). Starts of tests take their turn by themselves; use this to see why one waits.", json!({}), &[]),
        tool("quiet_pc", "Have the PC to yourself for work that needs it quiet but starts no test here (a benchmark, a heavy build): waits until no session's test runs, then holds every new one back until the process `pid` ends or `quiet_pc` is called with done=true.",
            json!({"pid": {"type": "integer", "description": "The process that does the work (a script passes its own): the hold ends with it."},
                   "what": {"type": "string", "description": "What it is, for the others in line."},
                   "done": {"type": "boolean", "description": "End this session's hold."}, "queue_secs": queue_secs}), &[]),
        tool("bridge_status", "Bridge state without talking to the game: file paths and the mod's saved status keys.", json!({}), &[]),
        tool("run_lua", "Run Lua code in the game and return its return values and anything it print()s. An expression works too (\"GetPlayerHealth()\"). Full Teardown API available.",
            json!({"code": {"type": "string"}, "file": {"type": "string", "description": "Absolute path of a Lua file to run instead of `code` (forward slashes). Use it for anything longer than a few lines."}, "side": side}), &[]),
        tool("call_api", "Call one Teardown API function by name with JSON arguments, e.g. fn=\"SetPlayerHealth\", args=[1].",
            json!({"fn": {"type": "string"}, "args": {"type": "array"}, "side": side}), &["fn"]),
        tool("reload_scene", "Restart the current level so changes to mods on disk take effect, then wait until the new scene is running. The answer lists what the game's log says went wrong while it loaded and in the first moments (wrong-side calls with file, line and call chain, missing includes, erring scripts); script_errors looks again later.",
            json!({"wait": {"type": "boolean", "description": "Wait for the new scene (default true)."}, "timeout_secs": timeout,
                   "side": {"type": "string", "enum": ["server", "client"], "description": "Half that calls Restart() (default server). Use client when the server half has stopped answering."}}), &[]),
        tool("start_level", "Load another level via StartLevel(mission, path, layers) and wait until it is running. RISKY: a path the engine cannot load drops the game to the main menu, where the bridge stops working until the user loads a level by hand. Built-in level paths are taken relative to data/level/ (\"data/level/hub.xml\" failed in testing). Prefer reload_scene; use this only with a path known to work.",
            json!({"path": {"type": "string"}, "mission": {"type": "string", "description": "Mission/level id (default empty)."}, "layers": {"type": "string", "description": "Space-separated layers to enable."},
                   "wait": {"type": "boolean"}, "timeout_secs": timeout}), &["path"]),
        tool("game_command", "Run an engine command via Command(), e.g. \"game.quicksave\", \"game.quickload\". Set wait_scene only if the command reloads the scene and its scripts.",
            json!({"command": {"type": "string"}, "args": {"type": "array"}, "wait_scene": {"type": "boolean"}, "timeout_secs": timeout, "side": side}), &["command"]),
        tool("batch", "Run several bridge actions in order in one go. Actions: ping, run_lua, call, restart, start_level, game_command, registry_get, registry_set, registry_clear, player_get, player_set, look_at, spawn, delete, find, describe, raycast, debug_print, perf (side client: frame counter; args.since = an earlier frame for frame-time stats), scene_stats (entity counts). Commands after a restart/start_level run in the new scene.",
            json!({"commands": {"type": "array", "items": {"type": "object", "properties": {
                        "action": {"type": "string"}, "args": {"type": "object"}, "side": side,
                        "client": {"type": "integer", "description": "side remote with several test clients: that client's player id (default the batch's `client`)."},
                        "wait_scene": {"type": "boolean", "description": "Wait for a new scene after this command (default true for restart and start_level)."}},
                        "required": ["action"]}},
                   "timeout_secs": timeout}), &["commands"]),
        tool("registry_get", "Read a registry key and its children (e.g. \"game\", \"level\", \"options\"). \"savegame.mod\" is the bridge mod's own save data, not another mod's.",
            json!({"key": {"type": "string"}, "depth": {"type": "integer", "description": "Levels of children to include (default 1)."}, "max_keys": {"type": "integer"}, "side": side}), &["key"]),
        tool("registry_set", "Write a registry key.",
            json!({"key": {"type": "string"}, "value": {}, "type": {"type": "string", "enum": ["string", "int", "float", "bool"]}, "sync": {"type": "boolean", "description": "Sync to clients (server side only)."}, "side": side}), &["key", "value"]),
        tool("registry_clear", "Delete a registry key and its children.", json!({"key": {"type": "string"}, "side": side}), &["key"]),
        tool("player_get", "Player transform, camera, velocity, health, vehicle and tool. For the game's own local player (player 0 or that id) also `local_state`: the engine's game.player.* keys (canusetool, cangrab, caninteract, grabbing, disableinput, interactive, usevehicle, usescreen, tool, character, ...), handy to see why an input test does nothing.", json!({"player": player, "side": side}), &[]),
        tool("player_set", "Teleport a player and/or set velocity and health.",
            json!({"pos": vec3("World position."), "rot": rot, "velocity": vec3("Velocity."), "health": {"type": "number", "description": "0..1"}, "player": player, "side": side}), &[]),
        tool("spawn", "Spawn a prefab XML file or an XML string at a position. Returns the new entity handles.",
            json!({"xml": {"type": "string", "description": "Prefab path or XML content."}, "pos": vec3("World position."), "rot": rot,
                   "allow_static": {"type": "boolean"}, "joint_existing": {"type": "boolean"}, "side": side}), &["xml"]),
        tool("delete_entities", "Delete entities by handle.", json!({"handles": {"type": "array", "items": {"type": "integer"}}, "side": side}), &["handles"]),
        tool("find_entities", "List entities in the scene by tag and/or type (body, shape, vehicle, light, location, joint, trigger, screen, ...).",
            json!({"tag": {"type": "string"}, "type": {"type": "string"}, "limit": {"type": "integer", "description": "Default 100."}, "side": side}), &[]),
        tool("describe_entity", "Details of one entity: type, tags, transform, and type-specific data.", json!({"handle": {"type": "integer"}, "side": side}), &["handle"]),
        tool("raycast", "Cast a ray. Without origin and dir it goes from the player's camera forward.",
            json!({"origin": vec3("Ray start."), "dir": vec3("Ray direction."), "max_dist": {"type": "number"}, "radius": {"type": "number"}, "player": player, "side": side}), &[]),
        tool("look_at", "Show a target: by default (side server) teleport a player to a spot from which they see it, facing it. With side \"client\" or \"remote\" (the default with `client`, and always in a dedicated-server test, where no game runs the server half) the player stays put and that game's camera is held at the spot instead, for `hold_secs`; take the screenshot within that time (use `client` for a test client; the screenshot then picks its window too). target is a world position [x,y,z] or an entity handle (a body's or shape's bounds' centre); from is the offset from the target (default [-5, 2, 5]): of the player's feet, or of the camera. A teleported player in mid-air falls, so keep that offset near ground level or take the screenshot right away.",
            json!({"target": {"description": "World position [x,y,z] or entity handle."}, "from": vec3("Offset of the player (or camera) from the target."), "player": player,
                   "hold_secs": {"type": "number", "description": "Camera hold (side client / remote): seconds to keep the camera there (default 10; 0 ends a hold, target not needed)."},
                   "fov": {"type": "number", "description": "Camera hold: field of view in degrees (default: the game's)."},
                   "side": side}), &[]),
        tool("aim", "Turn a player's real view at a target with mouse input, as a player would (unlike look_at, which sets the view from the server), and check whether the target is within reach: for tests of grabbing, throwing and tools. Reads the view back after each move until it is within `tolerance_deg`, then reports the eye distance, whether it is within `reach` (3 m: the engine's pick reach from the eye, measured), what the player's pick and a ray from the view hit, and what a line from the eye to the target meets first (a blocker in front of it). Works on the host or single-player game (default) and on a test client (`client`), also in a dedicated-server test. Takes keyboard focus like send_input; buttons are not held across calls, so aim first, then do grab-and-throw in one send_input call.",
            json!({"target": {"description": "Entity handle (body, shape, vehicle: its bounds' centre, or `point`; other entities: their position) or world position [x,y,z]."},
                   "point": vec3("A point in the target body's or shape's own coordinates to aim at instead of its centre."),
                   "approach": {"type": "string", "enum": ["none", "teleport", "walk"], "description": "When the target is out of reach: \"teleport\" moves the player along the ground to about reach - 0.8 m from it (server side: not in a dedicated-server test; resets the pitch, so the aim follows), \"walk\" turns towards it and holds the forward key until close enough. Default none."},
                   "tolerance_deg": {"type": "number", "description": "Largest yaw and pitch error accepted (default 0.5; one mouse pixel is 0.002 rad, 0.115 degrees, at default sensitivity)."},
                   "reach": {"type": "number", "description": "Pick reach from the eye in metres (default 3)."},
                   "px_per_degree": {"type": "number", "description": "First guess of mouse pixels per degree (default 8.73, the game's default sensitivity); corrected from the read-back."},
                   "block_user": {"type": "boolean", "description": "Block the user's own keyboard and mouse while input is sent, so they cannot disturb it (default true). Ctrl+Alt+Del ends the block at once (Pause does only where the result says that hooks block); it also ends with the call and after a hard limit."},
                   "window": {"type": "string", "description": "Game window, as send_input (normally set through `client`)."},
                   "restore_focus": {"type": "boolean", "description": "Give focus back to the window that had it (default true)."}}), &["target"]),
        tool("debug_print", "Print a line in the game's on-screen debug console.", json!({"text": {"type": "string"}, "side": side}), &["text"]),
        tool("mp_test_start", "Start Teardown's local multiplayer test: two game windows on this PC (\"TD - Host\" and \"TD - Client1\") running the given mod's level, with the MCP Bridge mod loaded, then wait until the host answers and the client's player is in the level. Use this to test a mod in multiplayer; commands then go to the host window. Several sessions can test at once: when there is no room (memory, or another session has the game's one test host), the call waits in line and starts by itself. Refuses at once, starting and closing nothing, when Steam is not running (ask the user to start it); notes it when the normal game (teardown.exe) started during the call.",
            json!({"mod": {"type": "string", "description": "Mod to start: its id (\"local-my-mod\", \"steam-<workshop id>\", \"builtin-<name>\") or its folder name under Documents/Teardown/mods (\"My Mod\")."},
                   "level": {"type": "string", "description": "Level XML, relative to the mod folder or a full path (default main.xml)."},
                   "extra_mods": {"type": "array", "items": {"type": "string"}, "description": "Ids of further global mods to load besides the bridge, e.g. [\"builtin-mpclassics\"] for its game modes."},
                   "game_mode": {"type": "string", "description": "Start with this game mode, as the mod manager's game mode choice does: \"<mod id>.<key>\", the key being the gamemodes.txt section name in lower case with spaces as '-' (\"builtin-mpclassics.deathmatch\", \"local-my-mod.my-mode\"). A content mode's `layers` are read from its mod's gamemodes.txt; a global mode needs its mod in `extra_mods` (default none)."},
                   "layers": {"type": "string", "description": "Level layers to enable. Default: the game_mode's `layers` from gamemodes.txt, else none."},
                   "players": {"type": "integer", "enum": [1, 2, 3, 4], "description": "2 (default): host and client windows. 1: the host window alone, still a multiplayer session (server and client halves, multiplayer rules), quicker to start and lighter. 3 or 4: further clients join one after another (each with its own log file, log_2.txt ...); they all have the title \"TD - Client1\", so the answer lists each one's player id and pid for `client`."},
                   "restart": {"type": "boolean", "description": "Close this session's running test and start a new one (default false). Other sessions' tests are never touched."},
                   "queue_secs": queue_secs, "exclusive": exclusive,
                   "joinable": {"type": "boolean", "description": "With players 1: other programs, or mp_test_join, will join this host at port 8000. Only one test at a time can have that; hosts that nobody joins run next to each other (default false)."},
                   "wait_for_client": {"type": "boolean", "description": "Also wait until the client window's player is in the level (default true with 2 players)."},
                   "timeout_secs": {"type": "number", "description": "Seconds to wait for the level to load (default 1800)."},
                   "mute": {"type": "boolean", "description": "Mute the test windows through Windows' per-program mute switch, so they make no sound (default true, or the last choice made with this or game_audio). Pass false when the user needs to hear the game. The game's own volume settings are not touched."}}), &["mod"]),
        tool("dedicated_start", "INTERNAL: needs the project owner's private dedicated-server host program, which is not published; without it this tool cannot be used (use mp_test_start). Start a dedicated-server test: a host program (not the game) that test clients join, then `clients` test client windows (muted; titled \"TD - Client2\", \"TD - Client3\", ... by the game; no \"TD - Host\"). Waits until the host program prints `ready_text`, then for each client until its bridge answers, and returns each client's player id and pid. Then only side=remote commands run (client: <player id> with several clients), and screenshot, send_input, game_health and the other window tools work on the clients. The host program's output goes to log_dedicated_host.txt (read_log). Refuses without Steam.",
            json!({"exe": {"type": "string", "description": "Full path of the host program (default: the TEARDOWN_TDSERVER environment variable)."},
                   "args": {"type": "array", "items": {"type": "string"}, "description": "Its arguments, passed as they are."},
                   "cwd": {"type": "string", "description": "Its working folder (default: the program's folder)."},
                   "clients": {"type": "integer", "description": "Test clients to start, one after another (default 1, 0..4)."},
                   "ready_text": {"type": "string", "description": "Text in the host program's output that says clients can join (default \"waiting for test clients\")."},
                   "client_ready_text": {"type": "string", "description": "Text the host program prints once per client that is in (e.g. a started line). Given, a client counts as in once one more such line appears, even if its bridge does not answer; otherwise the wait is for its bridge's answer."},
                   "restart": {"type": "boolean", "description": "Close this session's running test (dedicated or the game's own) first (default false). Other sessions' tests are never touched."},
                   "queue_secs": queue_secs, "exclusive": exclusive,
                   "listen_arg": {"type": "string", "description": "The host program's option for the IP address it listens on (default \"--listen\"). The server adds it with an address of this test's own (127.0.0.x, port 8000), and the test clients are routed there. If `args` has it already, clients are routed to that address."},
                   "mute": {"type": "boolean", "description": "Mute the client windows (default true, or the last choice)."},
                   "timeout_secs": {"type": "number", "description": "Seconds to wait for the host and for each client (default 300)."}}), &["args"]),
        tool("dedicated_join", "INTERNAL: needs the project owner's private dedicated-server host program, which is not published; without it this tool cannot be used (use mp_test_start). One more test client for the running dedicated-server test; waits until its bridge answers and returns its player id and pid.",
            json!({"timeout_secs": {"type": "number", "description": "Seconds to wait (default 300)."}, "queue_secs": queue_secs}), &[]),
        tool("dedicated_stop", "INTERNAL: needs the project owner's private dedicated-server host program, which is not published; without it this tool cannot be used (use mp_test_start). Close this session's dedicated-server test: its client windows and the host program (by process id).", json!({}), &[]),
        tool("wait_for_players", "Wait until at least `count` players are in the level with their game's scripts running (each client's game reports to the host once it is really in). Use this instead of guessing from logs or screenshots whether a client has finished joining. Returns the player list.",
            json!({"count": {"type": "integer", "description": "Players needed (default 2)."},
                   "timeout_secs": {"type": "number", "description": "Seconds to wait (default 300)."}}), &[]),
        tool("mp_test_stop", "Close this session's multiplayer test windows (never another session's), which makes room for a test that waits. Call it as soon as you are done with a test. With client_only, close only the client window: its player leaves and the host keeps running.",
            json!({"client_only": {"type": "boolean", "description": "Close only a client window (a player leaving; default false). With several clients, pick it with `client`."},
                   "client": {"type": "integer", "description": "With client_only: the player id of the client to close."}}), &[]),
        tool("mp_test_join", "A late join: start a multiplayer test client window, to join a host that is already running (e.g. one started with mp_test_start players: 1), and wait until its player is in the level. Clients already in stay: each call adds one (own log file log_<n>.txt). Returns its player id and pid, and the player list.",
            json!({"timeout_secs": {"type": "number", "description": "Seconds to wait for the player (default 300)."}, "queue_secs": queue_secs,
                   "via": {"type": "string", "description": "ip:port of a program in between that passes the connection on to the host (a recorder): this session's clients connect to it instead."}}), &[]),
        tool("record", "Record Lua expressions in the game over time: each side's game evaluates them every `interval` seconds (default every tick) for `seconds`, inside its own tick callback, optionally while a send_input sequence runs; then the samples are fetched, written to one JSON-lines file and summarised (per expression: samples, first / last, min / max for numbers, errors). Times are each game's own GetTime() from its recording start: the sides start up to a few hundred ms apart (they read the command file in turn), so compare shapes and events rather than exact times across sides. Interval 0 samples every tick of that game's server.tick / client.tick (about 41 a second each with host and two clients on one laptop).",
            json!({"exprs": {"type": "object", "description": "Expressions per side, e.g. {\"server\": [\"GetPlayerTransform(1).pos\"], \"client\": [\"GetPlayerCameraTransform().pos\"], \"remote\": [\"GetPlayerVelocity()\"]}. Each is a Lua expression (its first value is kept; wrap several in {}). Sides: server, client (the host's client half), remote (each joined test client)."},
                   "seconds": {"type": "number", "description": "Length of the recording (default 5, 0.5..120)."},
                   "interval": {"type": "number", "description": "Seconds of game time between samples (default 0: every tick)."},
                   "clients": {"type": "array", "items": {"type": "integer"}, "description": "For remote expressions: the clients (player ids) to record (default every test client this server started)."},
                   "input": {"type": "array", "items": {"type": "object"}, "description": "send_input actions to run once the recording started (takes keyboard focus while they run)."},
                   "input_window": {"type": "string", "description": "Window for `input` (default as send_input; \"pid:N\" for one test client)."},
                   "input_client": {"type": "integer", "description": "Player id of the test client whose window gets `input` (with several clients of a dedicated-server test: default the first)."},
                   "file": {"type": "string", "description": "Output file (default %LOCALAPPDATA%/Teardown/mcp_records/record-<time>.jsonl)."}}), &["exprs"]),
        tool("send_input", "Press keys and use the mouse in the game window, as a player would: for testing tools, vehicles driven by hand, and clickable UI. Brings the game window to the front for the duration (the user loses keyboard focus for that time) and sends nothing unless that window really has focus. Avoid esc unless you mean to open the pause menu: scripts stop while it is open. While it runs the user's own keyboard and mouse are blocked (block_user, default true; Ctrl+Alt+Del ends the block). To keep them blocked between calls too, use block_input.",
            json!({"actions": {"type": "array", "description": "Run in order. Each is one of: {\"key\": \"w\", \"hold_ms\": 500} (letters, digits, space, enter, esc, tab, shift, ctrl, alt, arrows, f1-f12; combos held together with +, e.g. \"shift+alt+f3\"); {\"click\": \"left\"|\"right\"|\"middle\", \"x\": 0.5, \"y\": 0.5, \"hold_ms\": 60} (x, y are fractions of the window, as in a screenshot; omit them to click where the cursor or crosshair is); {\"drag\": [x0, y0], \"to\": [x1, y1], \"hold_ms\": 300} (press at one window fraction, move, release at the other: sliders); {\"move\": [dx, dy]} (relative mouse movement in pixels: turns the camera; about 0.115 degrees per pixel at default sensitivity); {\"scroll\": 1}; {\"wait_ms\": 200}; {\"down\": \"right\"} and later {\"up\": \"right\"} (a mouse button left / right / middle, or a key or combo as in key, held down across the actions between, e.g. hold grab while clicking usetool or scrolling; anything still down is let go at the end of the call, so grab, view change and throw go in one call); {\"action\": \"interact\", \"hold_ms\": 60} (a game input action: the key or mouse button the player has bound to it is read from the game's registry, game.input.<action>; e.g. up, down, left, right, jump, crouch, interact, usetool, grab, flashlight, map, handbrake, vehicle_raise, vehicle_lower, vehicle_action, camera_view, pause; add \"press\": \"down\" or \"up\" to hold it as with down / up).", "items": {"type": "object"}},
                   "block_user": {"type": "boolean", "description": "Block the user's own keyboard and mouse while input is sent, so they cannot disturb it (default true). Ctrl+Alt+Del ends the block at once (Pause does only where the result says that hooks block); it also ends with the call and after a hard limit."},
                   "window": {"type": "string", "description": "Window title (default \"TD - Host\" if present, else \"Teardown\"), or \"pid:N\" for one process's window."},
                   "restore_focus": {"type": "boolean", "description": "Give focus back to the window that had it (default true)."}}), &["actions"]),
        tool("block_input", "Keep the user's own keyboard and mouse blocked for a whole test, between calls too: for a test in several steps, one with a (virtual) gamepad, or a program of its own whose window has to stay in front. A notice counts down 5 s on the user's screen, then the block begins, and the call returns. It ends with done=true, when the process `pid` ends (default: this session's test, so mp_test_stop ends it), when this session ends, after `secs`, or when the user presses Ctrl+Alt+Del. Then they want their PC: the calls that send input say so and send nothing for 5 minutes. Meanwhile send_input, aim and record work as always, and other sessions wait for keyboard and mouse. Key presses and mouse moves that a program sends by itself (SendInput) are lost in the block, a gamepad's are not. The user cannot use their PC meanwhile: start the test first, block only while input matters, and end it as soon as it no longer does.",
            json!({"secs": {"type": "number", "description": "The longest it may last (default 300, at most 1800). Calling again while it lasts prolongs it: `secs` from then on."},
                   "what": {"type": "string", "description": "What is tested, in a few words: the user reads it on the notice."},
                   "pid": {"type": "integer", "description": "The process it is for: the block ends with it (a script passes its own). Default: this session's test, else the open game."},
                   "front": {"type": "integer", "description": "A process whose window comes to the front as the block begins, for a test's own program that has to be there (for the game send_input does it). The answer says whether it did; the block holds either way."},
                   "done": {"type": "boolean", "description": "End this session's block."},
                   "queue_secs": {"type": "number", "description": "Seconds to wait while another session has keyboard and mouse (default 600)."}}), &[]),
        tool("screenshot", "Capture a Teardown window (shows the scene and red script-error text). By default the multiplayer test's host window (\"TD - Host\") if there is one, else the normal game window (\"Teardown\").",
            json!({"max_width": {"type": "integer", "description": "Downscale to this width (default 1280)."},
                   "window": {"type": "string", "description": "Exact window title, e.g. \"TD - Host\", \"TD - Client1\", \"Teardown\", or \"pid:N\" for one process's window."},
                   "region": {"type": "array", "items": {"type": "number"}, "minItems": 4, "maxItems": 4,
                              "description": "Only this part of the window: [x0, y0, x1, y1] as window fractions (0..1, same as send_input clicks), cut at full resolution before max_width applies. E.g. [0, 0, 0.3, 1] for the engine profiler panel on the left."}}), &[]),
        tool("profiler_read", "Read the engine profiler panel (Shift+Alt+F3) from the screen for some seconds and return its numbers averaged: CPU total, CPU ms per engine system (Script, Script (server), Physics, Rendering...), CPU ms per Lua script in its top-ten list, and the entity/light/particle counts. Each row has mean, sd, min, max and n (readings it was in); a script that was in the top ten for only part of the time is marked partial. Reads pixels only (no bridge command, no game input unless open is true); the panel must be open and not covered.",
            json!({"seconds": {"type": "number", "description": "How long to sample (default 4, up to 60)."},
                   "interval_ms": {"type": "integer", "description": "Time between captures (default 100; a capture takes about 30 ms)."},
                   "window": {"type": "string", "description": "Exact window title (default \"TD - Host\" if present, else \"Teardown\")."},
"rows": {"type": "array", "items": {"type": "string"}, "description": "Only these rows, by name as the panel shows it (case-insensitive): \"CPU total\", engine systems (\"Script (server)\", \"Physics\"), script file names (\"goreai_main.lua\"), stats (\"Bodies\"). Names no reading had are listed in rows_not_read."},
                   "compact": {"type": "boolean", "description": "One line per row (\"name: mean ±sd (n N)\"), counts reduced to Bodies and Simulated bodies, no note: about a fifth of the size."},
                   "image": {"type": "boolean", "description": "Also return the panel of the last reading as an image, with that reading's numbers in last_reading, to check the reading against the pixels."},
                   "scroll": {"type": "boolean", "description": "In a short window the panel shows only part of its content (scrollbar on its right): first scroll it so the CPU total line and the whole script list are on screen. Presses Esc (the panel takes the mouse only while paused), drags the scrollbar, presses Esc again: takes keyboard focus for a few seconds. Nothing is pressed when everything is already in view."},
                   "open": {"type": "boolean", "description": "If the panel is not open, press Shift+Alt+F3 first (takes keyboard focus for a moment). Default false: fail and say so."}}), &[]),
        tool("profiler_ab", "A/B comparison with the engine profiler: switch a registry key between two values, sample the profiler panel after each switch (as profiler_read), for several rounds in A B / B A order, and return the averages per value plus b - a per row; a difference smaller than the noise (readings and round-to-round movement) is marked as noise instead of given as a result. The mod under test must read the key (e.g. a level.* debug switch) and change its code path live. Sends one registry_set per switch through the bridge; restores the key's old value at the end.",
            json!({"key": {"type": "string", "description": "Registry key, e.g. \"level.mymod.fastpath\"."},
                   "a": {"description": "Value A."}, "b": {"description": "Value B."},
                   "type": {"type": "string", "enum": ["string", "int", "float", "bool"], "description": "Registry type of the values (default: bool for true/false, float for numbers, else string)."},
                   "side": {"type": "string", "enum": ["server", "client"], "description": "Where the key is written (default server)."},
                   "rounds": {"type": "integer", "description": "A/B pairs (default 3, up to 10)."},
                   "seconds": {"type": "number", "description": "Sampling time per window (default 3)."},
                   "settle_seconds": {"type": "number", "description": "Wait after each switch before sampling (default 1.5)."},
                   "window": {"type": "string", "description": "Exact window title (default as profiler_read)."},
                   "scroll": {"type": "boolean", "description": "In a short window the panel shows only part of its content (scrollbar on its right): first scroll it so the CPU total line and the whole script list are on screen. Presses Esc (the panel takes the mouse only while paused), drags the scrollbar, presses Esc again: takes keyboard focus for a few seconds. Nothing is pressed when everything is already in view."},
                   "rows": {"type": "array", "items": {"type": "string"}, "description": "Only these rows, by name as the panel shows it (case-insensitive): \"CPU total\", engine systems (\"Script (server)\", \"Physics\"), script file names (\"goreai_main.lua\"), stats (\"Bodies\"). Names no reading had are listed in rows_not_read."},
                   "compact": {"type": "boolean", "description": "Only b_minus_a (one line per row: \"name: +d ±margin (a x, b y)\", or \"within noise\"), the CPU total of each round, and Bodies / Simulated bodies per value, to spot scene drift."}}), &["key", "a", "b"]),
        tool("game_health", "Check the game from outside, without its scripts: each game window's process (responding or hung, CPU, memory, threads, uptime), game processes that ended since the last check with their exit code (a crash shows as access violation etc.), the game's own recent crash reports, and GPU load. Works while the game is hung, paused, in a menu or gone.",
            json!({"window": {"type": "string", "description": "Only this window title (default: all of \"TD - Host\", \"TD - Client1\", \"Teardown\")."}}), &[]),
        tool("game_audio", "Mute or unmute game windows through Windows' per-program mute switch (the Volume Mixer's), without touching the game's own settings. Without `window`: every multiplayer test window, now and the ones started later (the default for mp_test_start and mp_test_join). With `window`: only that window, e.g. \"TD - Client1\", or \"Teardown\" for the normal game.",
            json!({"mute": {"type": "boolean", "description": "true: silent; false: sound on. Leave it out to only report each game window's state."},
                   "window": {"type": "string", "description": "Only this window title (\"TD - Host\", \"TD - Client1\", \"Teardown\")."}}), &[]),
        tool("crash_report", "Read one of the game's own crash reports (written to %LOCALAPPDATA%/Teardown/crash/ when it crashes): message, Lua call stack, native call stack, memory use (registry, video memory, voxels), active mods, and the end of the game log up to the crash.",
            json!({"index": {"type": "integer", "description": "0 = newest (default)."}, "log_lines": {"type": "integer", "description": "Lines of the log to include (default 60)."}}), &[]),
        tool("dump_game", "For a hung or very slow game: the call stacks of its main thread and busiest other threads, read from outside (each thread is paused for a moment), and optionally a minidump file for a debugger. Use game_health first to see whether it is hung.",
            json!({"window": {"type": "string", "description": "Window title (default \"TD - Host\" if present, else \"Teardown\")."},
                   "write_dump": {"type": "boolean", "description": "Also write a .dmp file to %LOCALAPPDATA%/Teardown/mcp_dumps (default false)."},
                   "full": {"type": "boolean", "description": "With write_dump: all of the game's memory (gigabytes; default false: stacks and what they point to, a few MB)."},
                   "other_threads": {"type": "integer", "description": "How many other threads to show, busiest first (default 6)."}}), &[]),
        tool("save_game_code", "Save the running game exe's code as it is in memory (the game decrypts it at start; the file on disk is encrypted) to %LOCALAPPDATA%/Teardown/mcp_code/<exe>-<build>.exe. For tools/port_names.py, which ports engine function names to a new game build more reliably from such copies, and for disassemblers. The copy is the game's code: keep it on this machine.",
            json!({"window": {"type": "string", "description": "Window title (default \"TD - Host\" if present, else \"Teardown\"). The multiplayer test exe and the normal game exe are different builds: save each."}}), &[]),
        tool("perf_sample", "Measure performance over a few seconds while the game runs: frame times from inside the game (average, percentiles, frames over 33 / 50 ms), the game process's CPU and memory from outside, entity counts, and GPU load. Needs a running level. For which script costs what, open the engine profiler (see the skill).",
            json!({"seconds": {"type": "number", "description": "Length of the sample (default 5, 1..30)."},
                   "window": {"type": "string", "description": "\"TD - Client1\" measures the joined client's game; default the host / single-player game."}}), &[]),
        tool("script_errors", "What went wrong in the scripts since the last reload_scene, start_level, mp_test_start or mp_test_join (or since the last script_errors call), from the game's logs of both test windows: wrong-side calls (file, line, function, side, and how the code is reached, by the static checker), missing includes and scripts, scripts that raise Lua errors, missing files; repeated lines are counted once. Call it after playing or testing for a while. A Lua error's message shows only on screen (screenshot). In the normal game the log is written in bursts, so recent errors can be missing.",
            json!({"since": {"type": "string", "enum": ["reload", "last_check"], "description": "reload (default): since the last reload or start; last_check: since the previous script_errors or reload."}}), &[]),
        tool("check_mod", "Check a mod's scripts and XML without the game (tools/check_mod.py): wrong-side calls with their call chain, player functions that only mean the host, unsynced registry keys, client writes to shared, undefined functions, missing includes and more. Seconds even for a big mod. With `run`, also play every script in the mock engine as a host and joined clients. Findings are places to look at, not proof.",
            json!({"mod": {"type": "string", "description": "Mod id, folder name under Documents/Teardown/mods, or the mod folder's full path."},
                   "file": {"type": "string", "description": "Only this entry script (path inside the mod)."},
                   "exclude": {"type": "array", "items": {"type": "string"}, "description": "Globs of files to leave out, e.g. [\"dev/*\"]."},
                   "only": {"type": "array", "items": {"type": "string"}, "description": "Only these checks, e.g. [\"wrong-side\"]."},
                   "skip": {"type": "array", "items": {"type": "string"}, "description": "Leave these checks out."},
                   "info": {"type": "boolean", "description": "Also show cost hints."},
                   "max": {"type": "integer", "description": "Findings shown per check (default 25; 0 = all)."},
                   "run": {"type": "boolean", "description": "Also run every script in the mock engine (needs Lua 5.1, see tools/mock/README.md)."},
                   "seconds": {"type": "number", "description": "With run: game seconds per script (default 3)."},
                   "joiners": {"type": "integer", "description": "With run: joined players (default 2)."},
                   "list": {"type": "boolean", "description": "Only explain the checks (no mod needed)."}}), &[]),
        tool("read_log", "Read the end of Teardown's log file (level loads, missing files/prefabs/sounds, disabled scripts). log.txt is written out completely only at a normal exit, so it can lag far behind the running game; log_sentry.txt is the log of the last session that crashed (written by the crash handler, with times and tags). In the multiplayer test the windows log to log_0.txt (host) and log_1.txt (client), written in 4 KB blocks. A Lua runtime error logs only a WARNING line with the script's path, every time it happens; its message and line number show only on screen: use screenshot for those. Older sessions are in log_0.txt etc.",
            json!({"lines": {"type": "integer", "description": "Lines from the end (default 80)."}, "contains": {"type": "string", "description": "Only lines containing this text (case-insensitive)."},
                   "level": {"type": "string", "enum": ["all", "warning", "error"]}, "file": {"type": "string", "description": "Log file name (default: this session's test host's log, else log.txt). log_0.txt, log_1.txt, log_d1.txt, log_dedicated_host.txt mean this session's test, whatever its files are called."},
                   "bridge_lines": {"type": "boolean", "description": "Also show the bridge's own reply lines (\"Couldn't find sound bank .../mcpr_...\", hundreds a minute in the multiplayer test; hidden by default)."}}), &[]),
    ])
}

/// Tool name -> bridge action, for tools that pass their arguments straight through.
fn simple_action(tool: &str) -> Option<&'static str> {
    Some(match tool {
        "ping" => "ping",
        "run_lua" => "run_lua",
        "call_api" => "call",
        "registry_get" => "registry_get",
        "registry_set" => "registry_set",
        "registry_clear" => "registry_clear",
        "player_get" => "player_get",
        "player_set" => "player_set",
        "spawn" => "spawn",
        "delete_entities" => "delete",
        "find_entities" => "find",
        "describe_entity" => "describe",
        "raycast" => "raycast",
        "debug_print" => "debug_print",
        _ => return None,
    })
}

fn make_cmd(action: &str, a: &Value, wait_scene: bool) -> Cmd {
    let mut args: Map<String, Value> = a.as_object().cloned().unwrap_or_default();
    let side = match args.remove("side").as_ref().and_then(Value::as_str) {
        Some("client") => "client",
        Some("draw") => "draw",
        Some("remote") => "remote",
        _ => "server",
    };
    let client = args.remove("client").and_then(|v| v.as_i64()).filter(|_| side == "remote");
    let client_not: Vec<i64> = args
        .remove("client_not")
        .and_then(|v| v.as_array().map(|x| x.iter().filter_map(Value::as_i64).collect()))
        .filter(|_| side == "remote")
        .unwrap_or_default();
    for k in ["wait", "wait_scene", "timeout_secs", "window"] {
        args.remove(k);
    }
    if action == "call" {
        // JSON nulls would cut the Lua argument list short: pass the count.
        let n = args.get("args").and_then(Value::as_array).map(|x| x.len()).unwrap_or(0);
        args.insert("argc".into(), json!(n));
    }
    Cmd { action: action.into(), args: Value::Object(args), side: side.into(), client, client_not, wait_scene }
}

fn pretty(v: &Value) -> String {
    serde_json::to_string_pretty(v).unwrap_or_else(|_| v.to_string())
}

fn text(s: String) -> Vec<Value> {
    vec![json!({"type": "text", "text": s})]
}

/// One command's `{ok, result | error}` as a Result.
/// A dedicated test client's log that shows it cannot reach the host: at least `rounds`
/// "Change state to OFFLINE" lines and no "Change state to ONLINE". Returns the last
/// "Connecting to host" line's text.
fn unreachable_host(log: &str, rounds: usize) -> Option<String> {
    if log.contains("Change state to ONLINE") {
        return None;
    }
    let offline = log.lines().filter(|l| l.contains("Change state to OFFLINE")).count();
    if offline < rounds {
        return None;
    }
    let tried = log.lines().rev().find_map(|l| l.find("Connecting to host").map(|i| l[i..].trim().to_string()));
    Some(tried.unwrap_or_else(|| "Connecting to host".into()))
}

fn num(v: &Value) -> f64 {
    v.as_f64().unwrap_or(0.0)
}

fn unwrap_result(action: &str, r: &Value) -> Result<Value, String> {
    if r["ok"] != json!(true) {
        return Err(r["error"].as_str().unwrap_or("unknown error").to_string());
    }
    let res = r["result"].clone();
    if action == "run_lua" && res["failed"] == json!(true) {
        let mut msg = format!("Lua error: {}", res["error"].as_str().unwrap_or("?"));
        if let Some(out) = res["output"].as_str() {
            msg.push_str("\noutput before the error:\n");
            msg.push_str(out);
        }
        return Err(msg);
    }
    Ok(res)
}

#[cfg(windows)]
type AddonRoom = addons::Leases;
#[cfg(not(windows))]
type AddonRoom = addons::Always;

struct Server {
    /// Other programs whose tools are passed on, and what they have of this PC's memory.
    addons: addons::Addons,
    addon_room: AddonRoom,
    bridge: Bridge,
    log_dir: PathBuf,
    game_dir: PathBuf,
    response: Duration,
    /// This session's test, as the broker has it.
    lease: Option<Lease>,
    /// Other sessions waiting for room, as of this call.
    waiting: u64,
    #[cfg(windows)]
    owner: broker::Owner,
    #[cfg(windows)]
    broker: Option<broker::Client>,
    /// Process id of the multiplayer test client this server last started: a wait for it to
    /// join ends as soon as that process exits.
    client_pid: Option<u32>,
    /// The test clients this server started (more than one: `client` picks one).
    clients: Vec<TestClient>,
    /// A running dedicated-server test (dedicated_start).
    dedicated: Option<Dedicated>,
    /// aim: use the view lock / a lock is set (released at the end of the call).
    /// The elevated input helper (BlockInput), when reachable; when it was last tried; why not.
    #[cfg(windows)]
    helper: Option<helper::Helper>,
    #[cfg(windows)]
    helper_tried: Option<std::time::Instant>,
    #[cfg(windows)]
    helper_note: Option<String>,
    /// This session has the user's input blocked from call to call (block_input).
    #[cfg(windows)]
    input_held: bool,
    /// Whether test windows started by this server are muted (Windows' per-program mute switch).
    /// Default on (TEARDOWN_MCP_MUTE=0 turns it off); mp_test_start's `mute` and game_audio change it.
    mute: bool,
    /// Where the logs stood at the last reload / test start, and at the last script_errors.
    reload_mark: errors::Mark,
    check_mark: errors::Mark,
}

impl Server {
    /// A request to the broker. `start`: start it when it is not running (else Err).
    #[cfg(windows)]
    fn ask_broker(&mut self, req: &Value, start: bool, progress: &mut dyn FnMut(&str)) -> Result<Value, String> {
        // A connection to a broker that has ended since fails on its first use: once more.
        for again in [true, false] {
            if self.broker.is_none() {
                self.broker = Some(broker::Client::connect(&self.owner, start)?);
            }
            let Some(b) = self.broker.as_mut() else { break };
            let mut waiting = |w: &str| {
                progress(w);
                !cancelled()
            };
            match b.call(req, &mut waiting) {
                Err(e) if e == broker::GAVE_UP => {
                    self.broker = None;
                    return Err(e);
                }
                Err(e) if e.starts_with("broker:") => {
                    self.broker = None;
                    if !again {
                        return Err(e);
                    }
                }
                r => return r,
            }
        }
        Err("broker: no connection".into())
    }

    /// Before each call: which test is this session's (another server process of the session, such
    /// as tools/mcp_call.py, may have started or closed it), and which windows are others'.
    #[cfg(windows)]
    fn sync(&mut self) {
        // Without a broker nothing runs, unless it died: a new one takes over the tests it had.
        let Ok(v) = self.ask_broker(&json!({"op": "mine"}), broker::left_tests(), &mut |_| {}) else {
            self.input_held = false;
            self.apply_lease(&Value::Null, vec![], vec![]);
            return;
        };
        self.input_held = v["input_held"] == json!(true);
        let pids = v["foreign_pids"].as_array().into_iter().flatten().filter_map(|p| p.as_u64().map(|p| p as u32)).collect();
        let slots = v["foreign_slots"].as_array().into_iter().flatten().filter_map(|p| p.as_u64().map(|p| p as usize)).collect();
        self.waiting = v["waiting"].as_u64().unwrap_or(0);
        self.apply_lease(&v["lease"], pids, slots);
    }

    #[cfg(windows)]
    fn apply_lease(&mut self, v: &Value, foreign: Vec<u32>, foreign_slots: Vec<usize>) {
        let before = self.lease.as_ref().map(|l| (l.slot, l.host_pid));
        if v.is_object() {
            let l = Lease {
                slot: v["slot"].as_u64().unwrap_or(1) as usize,
                game_host: v["game_host"].as_bool().unwrap_or(false),
                exclusive: v["exclusive"].as_bool().unwrap_or(false),
                host_addr: v["host_addr"].as_str().unwrap_or("").into(),
                quarters: v["quarters"].as_array().into_iter().flatten().filter_map(|q| q.as_u64().map(|q| q as usize)).collect(),
                // quiet_pc's process is the caller's own, not a test's to close.
                host_pid: v["host_pid"].as_u64().map(|p| p as u32).filter(|_| v["state"]["quiet"] != json!(true)),
            };
            let st = &v["state"];
            self.clients = st["clients"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|c| {
                    Some(TestClient {
                        n: c["n"].as_u64()? as usize,
                        log: c["log"].as_str()?.into(),
                        pid: c["pid"].as_u64()? as u32,
                        player: c["player"].as_i64(),
                    })
                })
                .collect();
            self.dedicated = l.host_pid.filter(|_| !l.game_host).map(|host_pid| Dedicated {
                host_pid,
                log: st["host_log"].as_str().unwrap_or("log_dedicated_host.txt").into(),
                client_ready_text: st["client_ready_text"].as_str().map(String::from),
            });
            for c in &self.clients {
                diag::watch(c.pid, if l.game_host { "TD - Client1" } else { "TD - Client*" });
            }
            if let Some(p) = l.host_pid {
                diag::watch(p, if l.game_host { "TD - Host" } else { "host program" });
            }
            self.lease = Some(l);
        } else {
            if self.lease.take().is_some() {
                self.bridge.forget_games();
            }
            self.clients.clear();
            self.dedicated = None;
        }
        let after = self.lease.as_ref().map(|l| (l.slot, l.host_pid));
        if after.is_some() && after != before {
            self.bridge.forget_games();
            self.bridge.set_alive(true);
        }
        let slot = self.lease.as_ref().map(|l| l.slot);
        mptest::set_slot(slot.unwrap_or(1), self.lease.as_ref().is_some_and(|l| l.exclusive));
        diag::set_scope(self.lease.as_ref().map(|_| self.my_pids()), foreign);
        diag::set_dedicated(self.dedicated.is_some());
        self.bridge.dedicated = self.dedicated.is_some();
        self.bridge.own_log = match slot {
            Some(s) => Box::new(move |name| mptest::log_in_slot(name, s)),
            // No test: the normal game's log, and a test window somebody opened by hand.
            None => Box::new(move |name| !foreign_slots.iter().any(|s| mptest::log_in_slot(name, *s))),
        };
    }

    #[cfg(not(windows))]
    fn sync(&mut self) {}

    /// The processes of this session's test.
    fn my_pids(&self) -> Vec<u32> {
        self.lease.iter().filter_map(|l| l.host_pid).chain(self.clients.iter().map(|c| c.pid)).collect()
    }

    /// Get in line for a test and wait for room. `a`: the tool's arguments.
    #[cfg(windows)]
    fn acquire(&mut self, want: Value, a: &Value, progress: &mut dyn FnMut(&str)) -> Result<String, String> {
        let mut req = want;
        req["exclusive"] = json!(a["exclusive"].as_bool().unwrap_or(false));
        // The lease it has is kept when it is enough, so a restart does not go to the end of the
        // line; the broker is told before the old windows close.
        if self.lease.is_some() {
            req["op"] = json!("renew");
            let old = self.my_pids();
            let kept = self.ask_broker(&req, true, progress);
            self.close_processes(&old);
            match kept {
                Ok(v) => {
                    self.apply_lease(&v, vec![], vec![]);
                    self.sync();
                    self.bridge.forget_games();
                    return Ok(String::new());
                }
                Err(_) => {
                    let _ = self.ask_broker(&json!({"op": "release"}), true, progress);
                    self.sync();
                }
            }
        }
        req["op"] = json!("acquire");
        req["wait_secs"] = json!(a["queue_secs"].as_f64().unwrap_or(600.0));
        let v = self.ask_broker(&req, true, progress)?;
        self.sync();
        if cancelled() {
            self.stop_all();
            return Err(broker::GAVE_UP.into());
        }
        if self.lease.is_none() {
            return Err("the broker gave room for the test and lost it again; try once more".into());
        }
        let waited = v["waited_seconds"].as_u64().unwrap_or(0);
        Ok(if waited > 1 { format!("\n(Waited {waited} s in line for room.)") } else { String::new() })
    }

    /// More windows for the running test.
    #[cfg(windows)]
    fn grow(&mut self, windows: usize, a: &Value, progress: &mut dyn FnMut(&str)) -> Result<(), String> {
        self.ask_broker(&json!({"op": "grow", "windows": windows, "wait_secs": a["queue_secs"].as_f64().unwrap_or(600.0)}), true, progress)?;
        self.sync();
        Ok(())
    }

    /// Tell the broker this test's processes. `ready`: everything that was to start is up (or
    /// gave up).
    #[cfg(windows)]
    fn push(&mut self, ready: bool) {
        let Some(l) = self.lease.clone() else { return };
        let clients: Vec<Value> = self.clients.iter().map(|c| json!({"n": c.n, "log": c.log, "pid": c.pid, "player": c.player})).collect();
        let req = json!({
            "op": "update", "host_pid": l.host_pid, "client_pids": self.clients.iter().map(|c| c.pid).collect::<Vec<_>>(), "ready": ready,
            "state": {"clients": clients, "host_log": self.dedicated.as_ref().map(|d| &d.log),
                      "client_ready_text": self.dedicated.as_ref().and_then(|d| d.client_ready_text.as_ref())},
        });
        let _ = self.ask_broker(&req, true, &mut |_| {});
        // New windows are this session's from now on.
        let foreign = self.ask_broker(&json!({"op": "mine"}), true, &mut |_| {}).map(|v| v["foreign_pids"].clone()).unwrap_or(Value::Null);
        let foreign = foreign.as_array().into_iter().flatten().filter_map(|p| p.as_u64().map(|p| p as u32)).collect();
        diag::set_scope(Some(self.my_pids()), foreign);
    }

    /// Close these processes and wait until they are gone (their memory is then free).
    #[cfg(windows)]
    fn close_processes(&mut self, pids: &[u32]) {
        for p in pids {
            mptest::kill_pid(*p);
        }
        for _ in 0..50 {
            if pids.iter().all(|p| diag::running_since(*p).is_none()) {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// Test windows that no session's test owns (started by hand, or by an older server).
    #[cfg(windows)]
    fn stray_windows(&self) -> String {
        let mine = self.my_pids();
        let g: Vec<String> = diag::games(None)
            .iter()
            .filter(|g| g.exe.eq_ignore_ascii_case("teardown_modtest.exe") && !mine.contains(&g.pid))
            .map(|g| format!("{} (pid {})", g.title, g.pid))
            .collect();
        if g.is_empty() { String::new() } else { format!(" Test windows that no session's test owns are open and were left alone: {}.", g.join(", ")) }
    }

    /// Wait for the turn to use keyboard, mouse and focus. Whether a turn has to be given back.
    #[cfg(windows)]
    fn input_turn(&mut self, progress: &mut dyn FnMut(&str)) -> Result<bool, String> {
        match self.ask_broker(&json!({"op": "input", "hold_secs": 300}), false, progress) {
            Ok(_) => Ok(true),
            Err(e) if e.starts_with("no turn") => Err(e),
            Err(_) => Ok(false), // no broker: no other session has a test
        }
    }

    #[cfg(windows)]
    fn input_done(&mut self, had: bool, linger: f64) {
        if had {
            let _ = self.ask_broker(&json!({"op": "input_done", "linger_secs": linger}), false, &mut |_| {});
        }
    }

    /// From here on is "since the last reload"; `fresh`: log files the game is about to start anew.
    fn mark_errors(&mut self, fresh: &[&str]) {
        self.reload_mark = errors::Mark::now(&self.log_dir);
        for f in fresh {
            self.reload_mark.restart(f);
        }
        self.check_mark = self.reload_mark.clone();
    }

    /// What the logs gained since the reload (or the last check), as text to append to an answer.
    fn error_report(&mut self, since_check: bool, settle: Duration, progress: &mut dyn FnMut(&str)) -> String {
        let mut note = "";
        let mut files = vec![];
        if host_test_window() || self.dedicated.is_some() {
            std::thread::sleep(settle);
            if host_test_window() {
                // A reply pads the window's log past its 4 KB block, so what came before is on disk.
                let t = Timeouts { response: Duration::from_secs(8), scene: Duration::from_secs(8) };
                let _ = self.bridge.send(vec![make_cmd("ping", &json!({}), false)], &t, progress);
                files.push(("host".to_string(), mptest::host_log()));
            }
            let clients = self.live_clients();
            let t = Timeouts { response: self.response, scene: self.response };
            if clients.is_empty() && client_test_window() {
                // Clients this server did not start (e.g. a new tools/mcp_call.py process).
                files.push(("client".into(), mptest::client_log(1)));
                if self.bridge.send(vec![make_cmd("ping", &json!({"side": "remote"}), false)], &t, progress).is_err() {
                    note = "\n(The client's game has not answered yet, so its newest lines may be missing: script_errors looks again.)";
                }
            }
            let several = clients.len() > 1;
            for c in &clients {
                files.push((if several { format!("client {}", c.player.unwrap_or(-1)) } else { "client".into() }, c.log.clone()));
                let ping = json!({"side": "remote", "client": c.player});
                if self.bridge.send(vec![make_cmd("ping", &ping, false)], &t, progress).is_err() {
                    note = "\n(A client's game has not answered yet, so its newest lines may be missing: script_errors looks again.)";
                }
            }
        } else {
            files.push(("game".into(), "log.txt".into()));
            note = "\n(The normal game writes log.txt in bursts: newer errors may be missing; screenshot shows red error text.)";
        }
        let files: Vec<(&str, &str)> = files.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect();
        let mark = if since_check { &self.check_mark } else { &self.reload_mark };
        let r = errors::report(&self.log_dir, &files, mark, progress);
        self.check_mark = errors::Mark::now(&self.log_dir);
        if r.is_empty() {
            format!("No errors in the game's log.{note}")
        } else {
            format!("Errors in the game's log:\n{}{note}", r.trim_end())
        }
    }

    /// The same, to add to the answer of a reload or start.
    fn errors_after(&mut self, progress: &mut dyn FnMut(&str)) -> String {
        format!("\n{}", self.error_report(false, Duration::from_millis(1500), progress))
    }

    fn check_mod(&mut self, a: &Value, progress: &mut dyn FnMut(&str)) -> Result<Vec<Value>, String> {
        if a["list"].as_bool().unwrap_or(false) {
            return errors::run_checker(&["--list".into()], Duration::from_secs(30), progress).map(text);
        }
        let m = a["mod"].as_str().ok_or("mod is required")?;
        let local_mods = self.bridge.mod_dir.parent().map(PathBuf::from).unwrap_or_default();
        let folder = if std::path::Path::new(m).is_dir() {
            PathBuf::from(m)
        } else {
            mptest::find_folder(m, &self.game_dir, &local_mods, &self.log_dir)
                .ok_or_else(|| format!("no mod \"{m}\": give a mod id, a folder name in {}, or the mod folder's full path", local_mods.display()))?
        };
        let mut args = vec![folder.to_string_lossy().into_owned()];
        args.extend(["--game".to_string(), self.game_dir.to_string_lossy().into_owned()]);
        for (key, opt) in [("file", "--file"), ("max", "--max"), ("seconds", "--seconds"), ("joiners", "--joiners")] {
            match &a[key] {
                Value::String(s) => args.extend([opt.to_string(), s.clone()]),
                Value::Number(n) => args.extend([opt.to_string(), n.to_string()]),
                _ => {}
            }
        }
        for (key, opt) in [("info", "--info"), ("run", "--run")] {
            if a[key].as_bool().unwrap_or(false) {
                args.push(opt.into());
            }
        }
        let list = |v: &Value| v.as_array().into_iter().flatten().filter_map(Value::as_str).map(String::from).collect::<Vec<_>>();
        for (key, opt) in [("only", "--only"), ("skip", "--skip")] {
            let l = list(&a[key]);
            if !l.is_empty() {
                args.extend([opt.to_string(), l.join(",")]);
            }
        }
        for g in list(&a["exclude"]) {
            args.extend(["--exclude".to_string(), g]);
        }
        let mut out = errors::run_checker(&args, Duration::from_secs(900), progress)?;
        const MAX: usize = 60_000;
        if out.len() > MAX {
            let mut cut = MAX;
            while !out.is_char_boundary(cut) {
                cut -= 1;
            }
            out.truncate(cut);
            out.push_str("\n... cut here: use only / file / max to narrow it");
        }
        Ok(text(format!("{}\n{out}", folder.display())))
    }

    /// The logs the running game writes: (whose, file).
    fn log_files(&mut self) -> Vec<(String, String)> {
        if !host_test_window() && self.dedicated.is_none() {
            return vec![("game".into(), "log.txt".into())];
        }
        let mut v = Vec::new();
        if host_test_window() {
            v.push(("host".to_string(), mptest::host_log()));
        }
        let clients = self.live_clients();
        if clients.is_empty() && client_test_window() {
            v.push(("client".into(), mptest::client_log(1)));
        }
        for c in clients {
            v.push((format!("client {}", c.player.unwrap_or(-1)), c.log.clone()));
        }
        v
    }

    /// The test clients this server started that are still running.
    fn live_clients(&mut self) -> Vec<TestClient> {
        #[cfg(windows)]
        self.clients.retain(|c| diag::running_since(c.pid).is_some());
        self.clients.clone()
    }

    /// `client: <player id>` → also `window: "pid:N"` (when no window is given) for the tools
    /// that work on a window; `window: "pid:N"` of a known client → also its `client`, for the
    /// side=remote commands those tools send.
    fn with_client(&mut self, a: &Value) -> Value {
        let mut a = a.clone();
        let Some(obj) = a.as_object_mut() else { return a };
        let live = self.live_clients();
        if let Some(id) = obj.get("client").and_then(Value::as_i64) {
            let w = match live.iter().find(|c| c.player == Some(id)) {
                Some(c) => format!("pid:{}", c.pid),
                // Not started by this server: window tools then fail instead of silently
                // using the host window; side=remote commands still reach that player.
                None => format!("client:{id}"),
            };
            obj.entry("window").or_insert_with(|| json!(w));
        } else if self.dedicated.is_some() && !obj.contains_key("window") && !live.is_empty() {
            // A dedicated test has no "TD - Host": window tools mean a client's window, the first
            // client's when there are several and none was named.
            obj.insert("window".into(), json!(format!("pid:{}", live[0].pid)));
            if let Some(p) = live[0].player {
                obj.insert("client".into(), json!(p));
            }
        } else if let Some(pid) = obj.get("window").and_then(Value::as_str).and_then(|w| w.strip_prefix("pid:")).and_then(|n| n.trim().parse::<u32>().ok()) {
            if let Some(p) = live.iter().find(|c| c.pid == pid).and_then(|c| c.player) {
                obj.insert("client".into(), json!(p));
            }
        }
        a
    }

    fn timeouts(&self, a: &Value) -> Timeouts {
        let secs = a["timeout_secs"].as_f64().unwrap_or(1800.0).clamp(5.0, 7200.0);
        Timeouts { response: self.response, scene: Duration::from_secs_f64(secs) }
    }

    fn call(&mut self, name: &str, a: &Value, progress: &mut dyn FnMut(&str)) -> Result<Vec<Value>, String> {
        self.sync();
        // A script asks for no list first; and an add-on may be there only since then.
        if !self.addons.has(name) && !own_names().iter().any(|n| n == name) {
            self.addons.refresh(&own_names());
        }
        if self.addons.has(name) {
            return self.addons.call(name, a, &mut self.addon_room, &cancelled, progress);
        }
        let a = &self.with_client(a);
        // Tools that press keys, move the mouse or take the focus go one session at a time.
        #[cfg(windows)]
        {
            let flag = |k: &str| a[k].as_bool().unwrap_or(false);
            let input = match name {
                "send_input" | "aim" => true,
                "record" => a["input"].as_array().is_some_and(|x| !x.is_empty()),
                "profiler_read" | "profiler_ab" => flag("open") || flag("scroll"),
                _ => false,
            };
            if input {
                let had = self.input_turn(progress)?;
                let r = self.call_tool(name, a, progress);
                // More input follows (restore_focus false): keep the turn for it.
                self.input_done(had, if a["restore_focus"] == json!(false) { 15.0 } else { 0.0 });
                return r;
            }
        }
        self.call_tool(name, a, progress)
    }

    fn call_tool(&mut self, name: &str, a: &Value, progress: &mut dyn FnMut(&str)) -> Result<Vec<Value>, String> {
        if let Some(action) = simple_action(name) {
            let t = self.timeouts(a);
            let out = self.bridge.send(vec![make_cmd(action, a, false)], &t, progress)?;
            let res = unwrap_result(action, &out.results[0])?;
            return Ok(text(if res.is_null() { "ok".into() } else { pretty(&res) }));
        }
        match name {
            "reload_scene" | "start_level" | "game_command" => {
                let action = match name {
                    "reload_scene" => "restart",
                    "start_level" => "start_level",
                    _ => "game_command",
                };
                let wait = if name == "game_command" {
                    a["wait_scene"].as_bool().unwrap_or(false)
                } else {
                    a["wait"].as_bool().unwrap_or(true)
                };
                let t = self.timeouts(a);
                let reload = name != "game_command" || wait;
                if reload {
                    self.mark_errors(&[]);
                }
                let out = match self.bridge.send(vec![make_cmd(action, a, wait)], &t, progress) {
                    Ok(out) => out,
                    Err(e) if reload && wait => {
                        let files = self.log_files();
                        let files: Vec<(&str, &str)> = files.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect();
                        let r = errors::report(&self.log_dir, &files, &self.reload_mark, progress);
                        return Err(if r.is_empty() { e } else { format!("{e}\nErrors in the game's log since the reload:\n{}", r.trim_end()) });
                    }
                    Err(e) => return Err(e),
                };
                unwrap_result(action, &out.results[0])?;
                let tail = if wait { self.errors_after(progress) } else { String::new() };
                Ok(text(match out.scene_wait {
                    Some(d) => format!("Scene is running again after {:.1} s. Level: {}{tail}", d.as_secs_f64(), out.level),
                    None if wait => format!("Scene is running. Level: {}{tail}", out.level),
                    None => "Requested; not waiting for the scene.".into(),
                }))
            }
            "batch" => {
                let list = a["commands"].as_array().ok_or("commands must be an array")?;
                let mut cmds = Vec::new();
                let mut actions = Vec::new();
                for c in list {
                    let action = c["action"].as_str().ok_or("each command needs an action")?;
                    let default_wait = matches!(action, "restart" | "start_level");
                    let wait = c["wait_scene"].as_bool().unwrap_or(default_wait);
                    let mut args = c["args"].as_object().cloned().unwrap_or_default();
                    if let Some(s) = c.get("side") {
                        args.insert("side".into(), s.clone());
                    }
                    if let Some(p) = c.get("client").or(a.get("client")) {
                        args.insert("client".into(), p.clone());
                    }
                    cmds.push(make_cmd(action, &Value::Object(args), wait));
                    actions.push(action.to_string());
                }
                let t = self.timeouts(a);
                let out = self.bridge.send(cmds, &t, progress)?;
                let mut failed = false;
                let items: Vec<Value> = actions
                    .iter()
                    .zip(&out.results)
                    .map(|(action, r)| match unwrap_result(action, r) {
                        Ok(v) => json!({"action": action, "ok": true, "result": v}),
                        Err(e) => {
                            failed = true;
                            json!({"action": action, "ok": false, "error": e})
                        }
                    })
                    .collect();
                let mut s = pretty(&Value::Array(items));
                if let Some(d) = out.scene_wait {
                    s.push_str(&format!("\nScene load(s) took {:.1} s. Level: {}", d.as_secs_f64(), out.level));
                }
                if failed {
                    Err(s)
                } else {
                    Ok(text(s))
                }
            }
            "bridge_status" => {
                let install = self.bridge.install();
                let age = std::fs::metadata(&self.bridge.savegame)
                    .and_then(|m| m.modified())
                    .ok()
                    .and_then(|t| t.elapsed().ok())
                    .map(|d| d.as_secs());
                let mut keys = Map::new();
                if let Some(st) = self.bridge.read_state() {
                    let mut names: Vec<_> = st.keys().filter(|k| !k.starts_with('r')).collect();
                    names.sort();
                    for k in names {
                        keys.insert(k.clone(), json!(st[k]));
                    }
                }
                Ok(text(pretty(&json!({
                    "mod_dir": self.bridge.mod_dir,
                    "mod_installed": install.is_ok(),
                    "mod_problem": install.err(),
                    "savegame": self.bridge.savegame,
                    "savegame_last_written_seconds_ago": age,
                    "saved_bridge_keys": keys,
                    "note": "Keys are from the last time the game saved; use ping to check the game answers now."
                }))))
            }
            #[cfg(not(windows))]
            "mp_test_start" => Err("the multiplayer test is only available on Windows".into()),
            #[cfg(windows)]
            "test_queue" => match self.ask_broker(&json!({"op": "status"}), false, progress) {
                Ok(v) => Ok(text(pretty(&v))),
                Err(_) => Ok(text(format!("No session's test is running or waiting (the broker is not running).{}", self.stray_windows()))),
            },
            #[cfg(windows)]
            "quiet_pc" => {
                if a["done"].as_bool().unwrap_or(false) {
                    self.stop_all();
                    return Ok(text("Others may start tests again.".into()));
                }
                let pid = a["pid"].as_u64().ok_or("pid is required: the process whose end ends the hold")?;
                if self.lease.is_some() {
                    return Err("this session has a test running: stop it first".into());
                }
                let what = format!("quiet_pc: {}", a["what"].as_str().unwrap_or("something to be measured"));
                let line_note = self.acquire(json!({"windows": 0, "what": what}), &json!({"exclusive": true, "queue_secs": a["queue_secs"]}), progress)?;
                let done = self.ask_broker(&json!({"op": "update", "host_pid": pid, "ready": true, "state": {"quiet": true}}), true, progress);
                self.sync();
                done?;
                Ok(text(format!("No other session's test runs, and none starts until process {pid} ends.{line_note}")))
            }
            #[cfg(windows)]
            "block_input" => self.block_input(a, progress),
            #[cfg(windows)]
            "mp_test_start" => {
                let m = a["mod"].as_str().ok_or("mod is required")?;
                let local_mods = self.bridge.mod_dir.parent().map(PathBuf::from).unwrap_or_default();
                let (mod_id, level) = mptest::resolve(m, a["level"].as_str(), &self.game_dir, &local_mods, &self.log_dir)?;
                self.bridge.install()?;
                // Before closing running windows, so a refusal leaves everything as it was.
                mptest::require_steam()?;
                let main_before = mptest::main_game_pids();
                if self.lease.is_some() && !a["restart"].as_bool().unwrap_or(false) {
                    return Err("this session's test is already running; pass restart=true to close it and start a new one".into());
                }
                let bridge_folder = self.bridge.mod_dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                let mut global_mods = vec![format!("local-{}", mptest::slug(&bridge_folder))];
                for x in a["extra_mods"].as_array().into_iter().flatten().filter_map(Value::as_str) {
                    global_mods.push(x.to_string());
                }
                let players = a["players"].as_u64().unwrap_or(2).clamp(1, 4) as usize;
                let client = players >= 2;
                let wait_client = a["wait_for_client"].as_bool().unwrap_or(true);
                if players > 2 && !wait_client {
                    return Err("players above 2 need wait_for_client: the clients join one after another, so each one's player id is known".into());
                }
                let game_mode = a["game_mode"].as_str().unwrap_or("").to_string();
                // A content mode needs its layers; look them up like the mod manager does.
                let layers = match a["layers"].as_str() {
                    Some(l) => l.to_string(),
                    None if !game_mode.is_empty() => {
                        mptest::mode_layers(&game_mode, &self.game_dir, &local_mods)?.unwrap_or_default()
                    }
                    None => String::new(),
                };
                let launch = mptest::Launch {
                    mod_id,
                    level,
                    layers,
                    game_mode,
                    global_mods,
                    client,
                };
                if let Some(m) = a["mute"].as_bool() {
                    self.mute = m;
                }
                // Named as a dedicated host's arguments name it (level_of): both learn from each other.
                let level_name = match a["level"].as_str() {
                    Some(l) if l != "main.xml" => format!("{} /{}", launch.mod_id, l.trim_start_matches('/')),
                    _ => launch.mod_id.clone(),
                };
                let want = json!({"game_host": true, "windows": players, "level": level_name, "joinable": a["joinable"].as_bool().unwrap_or(false),
                                  "what": format!("mp_test_start {}, {players} window(s)", launch.mod_id)});
                let line_note = self.acquire(want, a, progress)?;
                self.mark_errors(&[&mptest::host_log(), &mptest::client_log(1)]);
                self.clients.clear();
                self.client_pid = None;
                let quarter = |me: &Self, n| me.lease.as_ref().and_then(|l| l.quarter(n));
                let host_pid = match mptest::start_host(&launch, &self.game_dir, &self.log_dir, quarter(self, 0)) {
                    Ok(p) => p,
                    Err(e) => {
                        self.stop_all();
                        return Err(e);
                    }
                };
                if let Some(l) = self.lease.as_mut() {
                    l.host_pid = Some(host_pid);
                }
                diag::watch(host_pid, "TD - Host");
                self.push(false);
                if client {
                    let pid = mptest::start_client(&self.game_dir, &self.log_dir, 1, quarter(self, 1))?;
                    self.client_pid = Some(pid);
                    self.clients.push(TestClient { n: 1, log: mptest::client_log(1), pid, player: None });
                    diag::watch(pid, "TD - Client1");
                    self.push(false);
                }
                // Mute (or unmute) each window as soon as it opens its audio.
                audio::hold(self.mute, self.my_pids(), 900);
                // The windows take a few seconds to get their titles; the loop below checks.
                self.bridge.set_alive(true);

                // The level is up when the bridge in the host window answers.
                let total = self.timeouts(a).scene;
                let started = std::time::Instant::now();
                let quick = Timeouts { response: Duration::from_secs(8), scene: total };
                loop {
                    std::thread::sleep(Duration::from_secs(2));
                    if diag::running_since(host_pid).is_none() {
                        self.stop_all();
                        return Err(format!(
                            "the test windows closed after {} s without the level coming up (mod {}, level {}). read_log with file=log_0.txt shows the host's log.{}",
                            started.elapsed().as_secs(), launch.mod_id, launch.level, mptest::new_main_game_note(&main_before)
                        ));
                    }
                    match self.bridge.send(vec![make_cmd("ping", &json!({}), false)], &quick, progress) {
                        Ok(out) => {
                            let mut info = unwrap_result("ping", &out.results[0]).unwrap_or(Value::Null);
                            let host_secs = started.elapsed().as_secs_f64();
                            let mut note = String::new();
                            if client && wait_client {
                                let left = total.saturating_sub(started.elapsed()).max(Duration::from_secs(30));
                                match self.wait_players(2, left, progress) {
                                    Ok(v) => {
                                        let p = new_player(&v, &[]);
                                        if let Some(c) = self.clients.first_mut() {
                                            c.player = p;
                                        }
                                        info = v;
                                        note = format!(" Client in the level after {:.0} s.", started.elapsed().as_secs_f64());
                                        for n in 2..=players - 1 {
                                            let left = total.saturating_sub(started.elapsed()).max(Duration::from_secs(60));
                                            match self.join_client(n, left, progress) {
                                                Ok(v) => info = v,
                                                Err(e) => {
                                                    self.push(true);
                                                    return Err(format!(
                                                        "the host and {} client(s) are up, but client {n} did not join: {e}{}",
                                                        n - 1,
                                                        mptest::new_main_game_note(&main_before)
                                                    ));
                                                }
                                            }
                                        }
                                        if players > 2 {
                                            note = format!(
                                                " {} clients in the level after {:.0} s: {}. They share the title \"TD - Client1\": pass client: <player id> to side=remote commands and window tools.",
                                                players - 1,
                                                started.elapsed().as_secs_f64(),
                                                describe_clients(&self.clients)
                                            );
                                        }
                                    }
                                    Err(e) => {
                                        self.push(true);
                                        return Err(format!(
                                            "the host is up after {host_secs:.0} s (mod {}, level {}), but the client did not join: {e}{}",
                                            launch.mod_id, launch.level, mptest::new_main_game_note(&main_before)
                                        ));
                                    }
                                }
                            }
                            let mode = if launch.game_mode.is_empty() {
                                String::new()
                            } else {
                                format!(" Game mode {}, layers \"{}\".", launch.game_mode, launch.layers)
                            };
                            self.push(true);
                            let tail = self.errors_after(progress);
                            let sound = if self.mute { " Sound muted (game_audio to unmute)." } else { " Sound on." };
                            return Ok(text(format!(
                                "Multiplayer test: host running after {host_secs:.0} s.{note} Mod {}, level {}, global mods {:?}.{mode}{sound}{line_note}\n{}{tail}{}",
                                launch.mod_id, launch.level, launch.global_mods, pretty(&info), mptest::new_main_game_note(&main_before)
                            )));
                        }
                        Err(e) if started.elapsed() > total => {
                            return Err(format!(
                                "the test windows started but the bridge did not answer within {} s: {e}{}",
                                total.as_secs(),
                                mptest::new_main_game_note(&main_before)
                            ));
                        }
                        Err(_) => {}
                    }
                }
            }
            "wait_for_players" => {
                let count = a["count"].as_u64().unwrap_or(2).max(1) as usize;
                let secs = a["timeout_secs"].as_f64().unwrap_or(300.0).clamp(1.0, 7200.0);
                let info = self.wait_players(count, Duration::from_secs_f64(secs), progress)?;
                Ok(text(pretty(&info)))
            }
            "mp_test_stop" if a["client_only"].as_bool().unwrap_or(false) => self.mp_client_leave(a),
            "mp_test_stop" | "dedicated_stop" => {
                let had_dedicated = self.dedicated.is_some();
                #[cfg(windows)]
                let stray = self.stray_windows();
                #[cfg(not(windows))]
                let stray = String::new();
                Ok(text(if self.stop_all() {
                    if had_dedicated { "Dedicated-server host and its test clients closed.".into() } else { "Multiplayer test windows closed.".into() }
                } else {
                    format!("This session has no test running (test_queue lists every session's).{stray}")
                }))
            }
            "dedicated_start" => self.dedicated_start(a, progress),
            "dedicated_join" => self.dedicated_join(a, progress),
            "mp_test_join" if self.dedicated.is_some() => self.dedicated_join(a, progress),
            "mp_test_join" => self.mp_client_join(a, progress),
            "game_health" | "game_audio" | "crash_report" | "dump_game" | "perf_sample" | "save_game_code" => self.diag(name, a, progress),
            "look_at" => {
                // A test client (`client`) or a dedicated test: hold that game's camera; else teleport.
                let side = a["side"].as_str().unwrap_or(if self.bridge.dedicated || a["client"].is_i64() { "remote" } else { "server" });
                let t = self.timeouts(a);
                let (action, mut args) = if side == "client" || side == "remote" {
                    let secs = a["hold_secs"].as_f64().unwrap_or(10.0);
                    if secs > 0.0 && a["target"].is_null() {
                        return Err("target is required (an entity handle or [x, y, z])".into());
                    }
                    ("camera_hold", json!({"target": a["target"], "from": a["from"], "fov": a["fov"], "seconds": secs}))
                } else {
                    if a["target"].is_null() {
                        return Err("target is required (an entity handle or [x, y, z])".into());
                    }
                    ("look_at", json!({"target": a["target"], "from": a["from"], "player": a["player"]}))
                };
                args["side"] = json!(side);
                args["client"] = a["client"].clone();
                let out = self.bridge.send(vec![make_cmd(action, &args, false)], &t, progress)?;
                let res = unwrap_result(action, &out.results[0])?;
                Ok(text(pretty(&res)))
            }
            "send_input" | "aim" => {
                #[cfg(windows)]
                input::BLOCK_USER.store(a["block_user"].as_bool().unwrap_or(true), std::sync::atomic::Ordering::SeqCst);
                let r = if name == "aim" { self.aim(a, progress) } else { self.send_input(a, progress) };
                #[cfg(windows)]
                input::BLOCK_USER.store(true, std::sync::atomic::Ordering::SeqCst);
                r
            }
            "record" => self.record(a, progress),
            "screenshot" => self.screenshot(a),
            "profiler_read" => self.profiler_read(a, progress),
            "profiler_ab" => self.profiler_ab(a, progress),
            "read_log" => self.read_log(a),
            "script_errors" => {
                let since_check = a["since"].as_str() == Some("last_check");
                Ok(text(self.error_report(since_check, Duration::ZERO, progress)))
            }
            "check_mod" => self.check_mod(a, progress),
            _ => Err(format!("unknown tool: {name}")),
        }
    }

    /// Ping the host until `count` players are in the level with their scripts running.
    /// Returns the last ping.
    fn wait_players(&mut self, count: usize, limit: Duration, progress: &mut dyn FnMut(&str)) -> Result<Value, String> {
        self.wait_players_except(count, &[], limit, progress)
    }

    /// Wait until `count` ready players are listed whose ids are not in `known`.
    fn wait_players_except(
        &mut self,
        count: usize,
        known: &[Value],
        limit: Duration,
        progress: &mut dyn FnMut(&str),
    ) -> Result<Value, String> {
        let started = std::time::Instant::now();
        let t = Timeouts { response: self.response, scene: limit };
        // Waiting for a joiner: once the test's client window has been seen, its closing (a
        // crash while loading) ends the wait at once. Online clients have no window here.
        let joiner = count >= 2 || !known.is_empty();
        let mut client_seen = false;
        loop {
            #[cfg(windows)]
            if let Some(code) = self.client_pid.filter(|_| joiner).and_then(diag::exit_code) {
                self.client_pid = None;
                return Err(format!(
                    "the multiplayer test's client (\"TD - Client1\") exited with {} after {} s of waiting for it to join. read_log with file log_1.txt shows its log, crash_report the game's own crash report if it wrote one; mp_test_join starts a new client (the host keeps running)",
                    diag::exit_text(code),
                    started.elapsed().as_secs()
                ));
            }
            if joiner {
                match (self.bridge.windows_check)(true) {
                    Ok(()) => client_seen = true,
                    Err(e) if client_seen => {
                        return Err(format!("{e}. It closed after {} s of waiting for it to join.", started.elapsed().as_secs()));
                    }
                    Err(_) => {}
                }
            }
            let out = self.bridge.send(vec![make_cmd("ping", &json!({}), false)], &t, progress)?;
            let info = unwrap_result("ping", &out.results[0])?;
            let players = info["players"].as_array().cloned().unwrap_or_default();
            let ready = players
                .iter()
                .filter(|p| p["ready"] == json!(true) && !known.contains(&p["id"]))
                .count();
            if ready >= count {
                return Ok(info);
            }
            if started.elapsed() > limit {
                let what = if known.is_empty() { "players" } else { "new players" };
                return Err(format!(
                    "{ready} of {count} {what} ready after {} s; players: {}",
                    limit.as_secs(),
                    Value::Array(players)
                ));
            }
            std::thread::sleep(Duration::from_millis(1000));
        }
    }

    #[cfg(windows)]
    fn diag(&mut self, name: &str, a: &Value, progress: &mut dyn FnMut(&str)) -> Result<Vec<Value>, String> {
        match name {
            "game_health" => Ok(text(pretty(&diag::health(&self.log_dir, a["window"].as_str())))),
            "game_audio" => {
                let Some(mute) = a["mute"].as_bool() else {
                    // No `mute`: report each game window's switch.
                    let rows: Vec<String> = audio::list()?
                        .into_iter()
                        .filter(|(_, _, id)| id.to_lowercase().contains("teardown"))
                        .map(|(_, pid, id)| {
                            let title = diag::games(None).into_iter().find(|g| g.pid == pid).map(|g| g.title).unwrap_or_else(|| "?".into());
                            let state = id.rsplit_once('[').map(|(_, s)| s.trim_end_matches(']')).unwrap_or("?");
                            format!("{title} (pid {pid}): {state}")
                        })
                        .collect();
                    return Ok(text(format!(
                        "{}
Default for test windows started by this server: {}.",
                        if rows.is_empty() { "No game window has an audio session.".to_string() } else { rows.join("
") },
                        if self.mute { "muted" } else { "sound on" }
                    )));
                };
                let state = if mute { "muted" } else { "unmuted" };
                match a["window"].as_str() {
                    // One window by title, the normal game included; the default for new test windows stays.
                    Some(title) => {
                        let pids: Vec<u32> = diag::games(Some(title)).iter().map(|g| g.pid).collect();
                        if pids.is_empty() {
                            return Err(format!("no window titled \"{title}\" is open"));
                        }
                        let n = audio::set_mute(&pids, mute)?;
                        Ok(text(if n > 0 {
                            format!("\"{title}\" {state} ({n} audio session(s)). Test windows started later follow the default ({}).", if self.mute { "muted" } else { "sound on" })
                        } else {
                            format!("\"{title}\" has no audio session yet (it opens one a few seconds after it starts); try again shortly.")
                        }))
                    }
                    // Every window of this session's test, now and the ones started later.
                    None => {
                        self.mute = mute;
                        let pids = match self.my_pids() {
                            p if p.is_empty() => diag::games(None).iter().filter(|g| g.exe.eq_ignore_ascii_case("teardown_modtest.exe")).map(|g| g.pid).collect(),
                            p => p,
                        };
                        let n = audio::set_mute(&pids, mute)?;
                        audio::hold(mute, pids, 60);
                        let mut msg = format!(
                            "Multiplayer test windows {state} ({n} audio session(s) now); test windows started from now on start {state}."
                        );
                        if n == 0 {
                            // Show what Windows does list, to tell "no sound yet" from a lookup problem.
                            let seen: Vec<String> = audio::list()?.iter().map(|(d, pid, id)| format!("device {d} pid {pid}: {id}")).collect();
                            msg += &format!("
Audio sessions Windows lists: {}", if seen.is_empty() { "none".into() } else { seen.join("
") });
                        }
                        Ok(text(msg))
                    }
                }
            }
            "crash_report" => {
                let index = a["index"].as_u64().unwrap_or(0) as usize;
                let lines = a["log_lines"].as_u64().unwrap_or(60).clamp(0, 2000) as usize;
                Ok(text(pretty(&diag::crash_report(&self.log_dir, index, lines)?)))
            }
            "dump_game" => {
                let g = self.pick_game(a["window"].as_str())?;
                let dir = a["write_dump"].as_bool().unwrap_or(false).then(|| self.log_dir.join("mcp_dumps"));
                let others = a["other_threads"].as_u64().unwrap_or(6).min(64) as usize;
                Ok(text(pretty(&diag::dump(&g, dir.as_deref(), a["full"].as_bool().unwrap_or(false), others)?)))
            }
            "save_game_code" => {
                let g = self.pick_game(a["window"].as_str())?;
                Ok(text(pretty(&diag::save_code(&g, &self.log_dir.join("mcp_code"))?)))
            }
            _ => self.perf_sample(a, progress),
        }
    }

    #[cfg(windows)]
    fn pick_game(&self, window: Option<&str>) -> Result<diag::Game, String> {
        if window.is_some() {
            return diag::one(window, &[]);
        }
        let mut gs = diag::games(window);
        if gs.is_empty() {
            return Err(match window {
                Some(w) => format!("no Teardown window titled \"{w}\""),
                None => "no Teardown window found (\"TD - Host\", \"TD - Client1\" or \"Teardown\")".into(),
            });
        }
        // Default: the host of a multiplayer test, else the normal game.
        let i = if window.is_some() { 0 } else { gs.iter().position(|g| !diag::is_client(&g.title)).unwrap_or(0) };
        Ok(gs.swap_remove(i))
    }

    #[cfg(windows)]
    fn perf_sample(&mut self, a: &Value, progress: &mut dyn FnMut(&str)) -> Result<Vec<Value>, String> {
        let secs = a["seconds"].as_f64().unwrap_or(5.0).clamp(1.0, 30.0);
        let g = self.pick_game(a["window"].as_str())?;
        let side = if diag::is_client(&g.title) { "remote" } else { "client" };
        let t = Timeouts { response: self.response, scene: self.response };
        let c0 = diag::counters(g.pid).ok_or("cannot read the game process")?;
        let out = self.bridge.send(vec![make_cmd("perf", &json!({"side": side, "client": a["client"]}), false)], &t, progress)?;
        let r0 = unwrap_result("perf", &out.results[0])?;
        let wall = std::time::Instant::now();
        std::thread::sleep(Duration::from_secs_f64(secs));
        let since = r0["frame"].as_u64().unwrap_or(0);
        let out = self.bridge.send(
            vec![make_cmd("perf", &json!({"side": side, "since": since, "client": a["client"]}), false), make_cmd("scene_stats", &json!({}), false)],
            &t,
            progress,
        )?;
        let r1 = unwrap_result("perf", &out.results[0])?;
        let scene = unwrap_result("scene_stats", &out.results[1]).unwrap_or_else(|e| json!({"error": e}));
        let wall_s = wall.elapsed().as_secs_f64();
        let c1 = diag::counters(g.pid).ok_or("cannot read the game process")?;
        let (core, all) = diag::cpu_between(&c0, &c1);
        let frames = r1["frames"].as_f64().unwrap_or(0.0);
        let sum = r1["frame_time_sum_s"].as_f64().unwrap_or(0.0);
        let round = |x: f64, d: i32| (x * 10f64.powi(d)).round() / 10f64.powi(d);
        let mut ft = r1.clone();
        if let Some(o) = ft.as_object_mut() {
            o.remove("frame");
            o.remove("time");
            for v in o.values_mut() {
                if let Some(x) = v.as_f64() {
                    *v = json!(round(x, 2));
                }
            }
        }
        Ok(text(pretty(&json!({
            "window": g.title,
            // Real frame time from the clock: dt is capped at 1/30 s, so slow frames look faster
            // in dt than they were.
            "frame_ms_wall": if frames > 0.0 { round(wall_s * 1000.0 / frames, 2) } else { 0.0 },
            "fps_wall": if wall_s > 0.0 { round(frames / wall_s, 1) } else { 0.0 },
            "fps_avg": if sum > 0.0 { round(frames / sum, 1) } else { 0.0 },
            "frame_times": ft,
            "game_seconds": round(r1["time"].as_f64().unwrap_or(0.0) - r0["time"].as_f64().unwrap_or(0.0), 2),
            "wall_seconds": round(wall_s, 2),
            "process": {
                "cpu_percent_of_one_core": core, "cpu_percent_of_machine": all,
                "working_set_mb": round(c1.working_set as f64 / 1048576.0, 1),
                "private_mb": round(c1.private as f64 / 1048576.0, 1),
                "private_change_mb": round((c1.private as f64 - c0.private as f64) / 1048576.0, 1),
            },
            "scene": scene,
            "gpu": diag::gpu(),
            "note": "frame_ms_wall / fps_wall: real time per frame, from the clock (use these to compare). frame_times and fps_avg are dt as client.tick sees it, one per rendered frame; the engine caps dt at 33.33 ms, so they understate frames slower than 30 FPS. game_seconds < wall_seconds means the game ran slower than real time. With the engine profiler open the frame rate is capped at 60. A single-player pause stops the count."
        }))))
    }

    /// A late join: start the client window alone and wait until its player is in the level.
    #[cfg(windows)]
    fn mp_client_join(&mut self, a: &Value, progress: &mut dyn FnMut(&str)) -> Result<Vec<Value>, String> {
        if self.lease.is_none() {
            return Err(format!("this session has no multiplayer test running: start one with mp_test_start (players: 1 for the host alone).{}", self.stray_windows()));
        }
        mptest::require_steam()?;
        self.live_clients();
        self.push(true); // windows that closed make room for this one
        self.grow(1, a, progress)?;
        if let Some(via) = a["via"].as_str() {
            self.ask_broker(&json!({"op": "update", "route": via}), true, progress)?;
        }
        let main_before = mptest::main_game_pids();
        let n = self.live_clients().iter().map(|c| c.n).max().unwrap_or(0) + 1;
        self.mark_errors(&[]);
        let started = std::time::Instant::now();
        let secs = a["timeout_secs"].as_f64().unwrap_or(300.0).clamp(10.0, 7200.0);
        let info = self.join_client(n, Duration::from_secs_f64(secs), progress);
        self.live_clients();
        self.push(true);
        let info = info.map_err(|e| format!("{e}{}", mptest::new_main_game_note(&main_before)))?;
        let secs = started.elapsed().as_secs_f64();
        let me = self.clients.last().map(|c| describe_clients(std::slice::from_ref(c))).unwrap_or_default();
        let all = self.live_clients();
        let several = if all.len() > 1 {
            format!(" Clients now: {}. They share the title \"TD - Client1\": pass client: <player id> to side=remote commands and window tools.", describe_clients(&all))
        } else {
            String::new()
        };
        let tail = self.errors_after(progress);
        let main_note = mptest::new_main_game_note(&main_before);
        Ok(text(format!("Client joined after {secs:.0} s as {me}.{several}\n{}{tail}{main_note}", pretty(&info))))
    }

    /// The `record` tool: a recorder on each side samples the expressions in its own tick
    /// callback; meanwhile optional input runs; then the samples are paged out, written to one
    /// JSON-lines file and summarised.
    fn record(&mut self, a: &Value, progress: &mut dyn FnMut(&str)) -> Result<Vec<Value>, String> {
        let exprs = a["exprs"].as_object().ok_or("exprs must be an object: {\"server\": [...], \"client\": [...], \"remote\": [...]}")?;
        let secs = a["seconds"].as_f64().unwrap_or(5.0).clamp(0.5, 120.0);
        let interval = a["interval"].as_f64().unwrap_or(0.0).max(0.0);
        // (side, client, expressions): one recording per side, one per client for remote.
        let mut recs: Vec<(String, Option<i64>, Vec<String>)> = Vec::new();
        for (side, list) in exprs {
            if !matches!(side.as_str(), "server" | "client" | "remote") {
                return Err(format!("unknown side \"{side}\" in exprs (server, client, remote)"));
            }
            let list: Vec<String> = list
                .as_array()
                .ok_or_else(|| format!("exprs.{side} must be an array of expressions"))?
                .iter()
                .filter_map(|v| v.as_str().map(String::from))
                .collect();
            if list.is_empty() {
                continue;
            }
            if side == "remote" {
                let wanted: Vec<i64> = a["clients"].as_array().into_iter().flatten().filter_map(Value::as_i64).collect();
                let ids: Vec<Option<i64>> = if !wanted.is_empty() {
                    wanted.into_iter().map(Some).collect()
                } else {
                    let ids: Vec<Option<i64>> = self.live_clients().iter().filter_map(|c| c.player).map(Some).collect();
                    if ids.is_empty() { vec![None] } else { ids }
                };
                for id in ids {
                    recs.push((side.clone(), id, list.clone()));
                }
            } else {
                recs.push((side.clone(), None, list));
            }
        }
        if recs.is_empty() {
            return Err("no expressions to record".into());
        }
        let label = |side: &str, client: Option<i64>| match client {
            Some(c) => format!("{side} (client {c})"),
            None => side.to_string(),
        };
        let t = Timeouts { response: self.response, scene: self.response };
        let max = ((secs / interval.max(1.0 / 240.0)).ceil() as u64 + 10).min(50_000);
        let cmds = recs
            .iter()
            .map(|(side, client, list)| {
                make_cmd("record_start", &json!({"side": side, "client": client, "exprs": list, "interval": interval, "seconds": secs, "max": max}), false)
            })
            .collect();
        let out = self.bridge.send(cmds, &t, progress)?;
        let started = std::time::Instant::now();
        for (r, (side, client, _)) in out.results.iter().zip(&recs) {
            unwrap_result("record_start", r).map_err(|e| format!("record_start on {}: {e}", label(side, *client)))?;
        }
        let mut input_note = String::new();
        if let Some(actions) = a["input"].as_array().filter(|x| !x.is_empty()) {
            #[cfg(windows)]
            {
                let mut ia = json!({"actions": actions});
                if let Some(w) = a["input_window"].as_str() {
                    ia["window"] = json!(w);
                }
                if let Some(c) = a["input_client"].as_i64() {
                    ia["client"] = json!(c);
                }
                let ia = self.with_client(&ia);
                input_note = match self.send_input(&ia, progress) {
                    Ok(v) => format!("\nInput: {}", v[0]["text"].as_str().unwrap_or("sent")),
                    Err(e) => format!("\nInput failed: {e}"),
                };
            }
            #[cfg(not(windows))]
            {
                let _ = actions;
                input_note = "\nInput is only available on Windows; none was sent.".into();
            }
        }
        let mut last_note = std::time::Instant::now();
        while started.elapsed() < Duration::from_secs_f64(secs + 0.3) {
            std::thread::sleep(Duration::from_millis(200));
            if last_note.elapsed() > Duration::from_secs(5) {
                last_note = std::time::Instant::now();
                progress(&format!("recording ({:.0} of {secs:.0} s)", started.elapsed().as_secs_f64()));
            }
        }

        // Page the samples out until each recorder has stopped and everything is fetched.
        let mut got: Vec<Vec<Value>> = vec![Vec::new(); recs.len()];
        let mut flags: Vec<Value> = vec![Value::Null; recs.len()];
        let mut done = vec![false; recs.len()];
        let fetch_start = std::time::Instant::now();
        while done.iter().any(|d| !d) {
            if fetch_start.elapsed() > Duration::from_secs(300) {
                return Err("fetching the samples took over 300 s; gave up".into());
            }
            let open: Vec<usize> = (0..recs.len()).filter(|&i| !done[i]).collect();
            let cmds = open
                .iter()
                .map(|&i| make_cmd("record_fetch", &json!({"side": recs[i].0, "client": recs[i].1, "from": got[i].len() + 1, "max": 150}), false))
                .collect();
            let out = self.bridge.send(cmds, &t, progress)?;
            let mut idle = true;
            for (r, &i) in out.results.iter().zip(&open) {
                let v = unwrap_result("record_fetch", r).map_err(|e| format!("record_fetch on {}: {e}", label(&recs[i].0, recs[i].1)))?;
                let page = v["samples"].as_array().cloned().unwrap_or_default();
                idle &= page.is_empty();
                got[i].extend(page);
                let total = v["total"].as_u64().unwrap_or(0) as usize;
                done[i] = v["done"] == json!(true) && got[i].len() >= total;
                flags[i] = v;
            }
            if idle {
                std::thread::sleep(Duration::from_millis(200));
            }
        }

        // One file: a header line, then every sample with its side and client.
        let path = match a["file"].as_str() {
            Some(f) => PathBuf::from(f),
            None => {
                let dir = self.log_dir.join("mcp_records");
                std::fs::create_dir_all(&dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
                let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
                dir.join(format!("record-{stamp}.jsonl"))
            }
        };
        let header = json!({
            "seconds": secs, "interval": interval,
            "recordings": recs.iter().zip(&flags).zip(&got).map(|(((side, client, list), f), g)| json!({
                "side": side, "client": client, "exprs": list, "samples": g.len(), "full": f["full"], "game_time_at_start": f["t0"],
            })).collect::<Vec<_>>(),
            "note": "t: seconds of that game's time since its recorder started; tick: that side's tick count since then. Sides start up to a few hundred ms apart.",
        });
        let mut body = format!("{header}\n");
        for ((side, client, _), g) in recs.iter().zip(&got) {
            for smp in g {
                body.push_str(&json!({"side": side, "client": client, "t": smp["t"], "tick": smp["tick"], "v": smp["v"]}).to_string());
                body.push('\n');
            }
        }
        std::fs::write(&path, body).map_err(|e| format!("cannot write {}: {e}", path.display()))?;

        let mut summary = Vec::new();
        for (((side, client, list), g), f) in recs.iter().zip(&got).zip(&flags) {
            let span = match (g.first(), g.last()) {
                (Some(x), Some(y)) => y["t"].as_f64().unwrap_or(0.0) - x["t"].as_f64().unwrap_or(0.0),
                _ => 0.0,
            };
            let per_expr: Vec<Value> = list
                .iter()
                .enumerate()
                .map(|(k, e)| {
                    let vals: Vec<&Value> = g.iter().map(|smp| &smp["v"][k]).collect();
                    summarise(e, &vals)
                })
                .collect();
            summary.push(json!({
                "recording": label(side, *client),
                "samples": g.len(),
                "rate_hz": if span > 0.0 { ((g.len() as f64 - 1.0) / span * 10.0).round() / 10.0 } else { 0.0 },
                "full": f["full"] == json!(true),
                "exprs": per_expr,
            }));
        }
        Ok(text(format!("Recorded {secs} s to {}\n{}{input_note}", path.display(), pretty(&Value::Array(summary)))))
    }

    /// Close this session's test: its windows, a dedicated host, and give its room back. Whether
    /// anything was running.
    fn stop_all(&mut self) -> bool {
        let any = self.lease.is_some();
        #[cfg(windows)]
        if any {
            let pids = self.my_pids();
            self.close_processes(&pids);
            let _ = self.ask_broker(&json!({"op": "release"}), false, &mut |_| {});
            self.sync();
        }
        self.bridge.set_alive(false);
        any
    }

    /// dedicated_start: a dedicated-server host program, then test clients that join it.
    #[cfg(windows)]
    fn dedicated_start(&mut self, a: &Value, progress: &mut dyn FnMut(&str)) -> Result<Vec<Value>, String> {
        let exe = a["exe"]
            .as_str()
            .map(PathBuf::from)
            .or_else(|| env_path("TEARDOWN_TDSERVER"))
            .ok_or("no host program: pass exe (its full path) or set TEARDOWN_TDSERVER in the MCP server's environment")?;
        if !exe.is_file() {
            return Err(format!("{} not found", exe.display()));
        }
        let mut args: Vec<String> = a["args"]
            .as_array()
            .ok_or("args must be an array of strings: the host program's arguments")?
            .iter()
            .filter_map(|v| v.as_str().map(String::from))
            .collect();
        let cwd = a["cwd"].as_str().map(PathBuf::from).unwrap_or_else(|| exe.parent().map(PathBuf::from).unwrap_or_default());
        let count = a["clients"].as_u64().unwrap_or(1).min(4) as usize;
        let ready_text = a["ready_text"].as_str().unwrap_or("waiting for test clients").to_string();
        let limit = Duration::from_secs_f64(a["timeout_secs"].as_f64().unwrap_or(300.0).clamp(10.0, 7200.0));
        mptest::require_steam()?;
        self.bridge.install()?;
        if let Some(l) = self.lease.as_ref().filter(|_| !a["restart"].as_bool().unwrap_or(false)) {
            let host = l.host_pid.map(|p| format!("host pid {p}, ")).unwrap_or_default();
            return Err(format!(
                "this session's test is running ({host}clients: {}); dedicated_join adds a client, restart=true closes it first",
                describe_clients(&self.clients)
            ));
        }
        let listen_arg = a["listen_arg"].as_str().unwrap_or("--listen").to_string();
        let what = format!("dedicated_start {}, {count} client(s)", level_of(&args));
        let line_note = self.acquire(json!({"game_host": false, "windows": count, "level": level_of(&args), "what": what}), a, progress)?;
        let port = broker::GAME_PORT;
        match args.iter().position(|x| *x == listen_arg).and_then(|i| args.get(i + 1)).cloned() {
            // The caller chose the address: the clients go there.
            Some(ip) => {
                let route = if ip.contains(':') { ip } else { format!("{ip}:{port}") };
                self.ask_broker(&json!({"op": "update", "route": route}), true, progress)?;
            }
            None => {
                let addr = self.lease.as_ref().map(|l| l.host_addr.clone()).unwrap_or_default();
                let ip = addr.rsplit_once(':').map(|x| x.0.to_string()).unwrap_or(addr);
                args.extend([listen_arg, ip]);
            }
        }
        if let Some(m) = a["mute"].as_bool() {
            self.mute = m;
        }
        let main_before = mptest::main_game_pids();
        let log = mptest::own_log("log_dedicated_host.txt");
        let log_path = self.log_dir.join(&log);
        let host_pid = match mptest::start_dedicated_host(&exe, &args, &cwd, &log_path) {
            Ok(h) => h.id(),
            Err(e) => {
                self.stop_all();
                return Err(e);
            }
        };
        diag::watch(host_pid, "host program");
        let client_ready_text = a["client_ready_text"].as_str().filter(|t| !t.is_empty()).map(String::from);
        self.dedicated = Some(Dedicated { host_pid, log: log.clone(), client_ready_text });
        if let Some(l) = self.lease.as_mut() {
            l.host_pid = Some(host_pid);
        }
        diag::set_dedicated(true);
        self.bridge.dedicated = true;
        self.clients.clear();
        self.push(false);
        self.mark_errors(&[]);
        let started = std::time::Instant::now();
        let mut last_note = started;
        loop {
            let out = std::fs::read_to_string(&log_path).unwrap_or_default();
            if out.contains(&ready_text) {
                break;
            }
            if diag::running_since(host_pid).is_none() {
                let st = diag::exit_code(host_pid).map(diag::exit_text).unwrap_or_else(|| "exit code unknown".into());
                self.stop_all();
                return Err(format!("the host program exited ({st}) before printing \"{ready_text}\". Its output:\n{}", tail_lines(&out, 30)));
            }
            if started.elapsed() > limit {
                return Err(format!(
                    "the host program (pid {host_pid}) has not printed \"{ready_text}\" within {} s; it is still running (dedicated_stop closes it). Its output:\n{}",
                    limit.as_secs(),
                    tail_lines(&out, 30)
                ));
            }
            if last_note.elapsed() > Duration::from_secs(5) {
                last_note = std::time::Instant::now();
                progress(&format!("waiting for the host program ({} s)", started.elapsed().as_secs()));
            }
            std::thread::sleep(Duration::from_millis(300));
        }
        let host_secs = started.elapsed().as_secs_f64();
        for n in 1..=count {
            let left = limit.saturating_sub(started.elapsed()).max(Duration::from_secs(60));
            if let Err(e) = self.dedicated_join_one(n, left, progress) {
                self.push(true);
                return Err(format!(
                    "the host is up (pid {host_pid}), {} of {count} client(s) joined; client {n}: {e}{}",
                    n - 1,
                    mptest::new_main_game_note(&main_before)
                ));
            }
        }
        self.push(true);
        let out = std::fs::read_to_string(&log_path).unwrap_or_default();
        let tail = self.errors_after(progress);
        let sound = if self.mute { " Sound muted (game_audio to unmute)." } else { " Sound on." };
        Ok(text(format!(
            "Dedicated-server test: host program (pid {host_pid}) ready after {host_secs:.0} s; clients in after {:.0} s: {}. Only side=remote commands run (client: <player id> with several clients); window tools take client too. read_log with file {log} shows the host's output; dedicated_stop closes everything.{sound}{line_note}\nHost output so far:\n{}{tail}{}",
            started.elapsed().as_secs_f64(),
            describe_clients(&self.clients),
            tail_lines(&out, 20),
            mptest::new_main_game_note(&main_before)
        )))
    }

    /// dedicated_join: one more test client for the running dedicated-server host.
    #[cfg(windows)]
    fn dedicated_join(&mut self, a: &Value, progress: &mut dyn FnMut(&str)) -> Result<Vec<Value>, String> {
        if self.dedicated.is_none() {
            return Err("this session has no dedicated-server test running: start one with dedicated_start".into());
        }
        mptest::require_steam()?;
        self.live_clients();
        self.push(true); // windows that closed make room for this one
        self.grow(1, a, progress)?;
        let main_before = mptest::main_game_pids();
        let n = self.live_clients().iter().map(|c| c.n).max().unwrap_or(0) + 1;
        let limit = Duration::from_secs_f64(a["timeout_secs"].as_f64().unwrap_or(300.0).clamp(10.0, 7200.0));
        let started = std::time::Instant::now();
        self.mark_errors(&[]);
        let info = self.dedicated_join_one(n, limit, progress);
        self.live_clients();
        self.push(true);
        let info = info.map_err(|e| format!("{e}{}", mptest::new_main_game_note(&main_before)))?;
        let me = self.clients.last().map(|c| describe_clients(std::slice::from_ref(c))).unwrap_or_default();
        let all = describe_clients(&self.live_clients());
        let tail = self.errors_after(progress);
        Ok(text(format!(
            "Client joined after {:.0} s as {me}. Clients now: {all}.\n{}{tail}{}",
            started.elapsed().as_secs_f64(),
            pretty(&info),
            mptest::new_main_game_note(&main_before)
        )))
    }

    /// Start dedicated test client `n` and wait until its bridge answers; its player id is read
    /// from that answer (a ping the known clients skip). Returns the ping.
    #[cfg(windows)]
    fn dedicated_join_one(&mut self, n: usize, limit: Duration, progress: &mut dyn FnMut(&str)) -> Result<Value, String> {
        let known: Vec<i64> = self.live_clients().iter().filter_map(|c| c.player).collect();
        let (host_log, ready_text) = match &self.dedicated {
            Some(d) => (self.log_dir.join(&d.log), d.client_ready_text.clone()),
            None => return Err("no dedicated-server test is running".into()),
        };
        let count = |text: &str| std::fs::read_to_string(&host_log).unwrap_or_default().lines().filter(|l| l.contains(text)).count();
        let ready_before = ready_text.as_deref().map(count).unwrap_or(0);
        let log = mptest::dedicated_client_log(n);
        self.reload_mark.restart(&log);
        self.check_mark.restart(&log);
        // The game writes its log in 4 KB blocks, so a new client's file can still hold the
        // last run's lines for a while: remove it first, and read it only once it is newer.
        let log_path = self.log_dir.join(&log);
        let _ = std::fs::remove_file(&log_path);
        let spawned = std::time::SystemTime::now();
        let quarter = self.lease.as_ref().and_then(|l| l.quarter(n - 1));
        let pid = mptest::start_dedicated_client(&self.game_dir, &self.log_dir, n, quarter)?;
        diag::watch(pid, "TD - Client*");
        self.client_pid = Some(pid);
        self.clients.push(TestClient { n, log: log.clone(), pid, player: None });
        // The broker has to know the process before it connects.
        self.push(false);
        audio::hold(self.mute, self.my_pids(), 900);
        self.bridge.set_alive(true);
        let started = std::time::Instant::now();
        let t = Timeouts { response: Duration::from_secs(8), scene: Duration::from_secs(8) };
        loop {
            if let Some(code) = diag::exit_code(pid) {
                self.clients.retain(|c| c.pid != pid);
                return Err(format!(
                    "the test client (pid {pid}) exited with {} after {} s. read_log with file {log} shows its log, crash_report the game's own crash report if it wrote one",
                    diag::exit_text(code),
                    started.elapsed().as_secs()
                ));
            }
            let host = self.dedicated.as_ref().map(|d| d.host_pid).unwrap_or(0);
            if diag::running_since(host).is_none() {
                let st = diag::exit_code(host).map(diag::exit_text).unwrap_or_else(|| "exit code unknown".into());
                let file = self.dedicated.as_ref().map(|d| d.log.clone()).unwrap_or_default();
                return Err(format!("the host program exited ({st}); read_log with file {file} shows its output"));
            }
            if started.elapsed() > limit {
                return Err(format!(
                    "the test client (pid {pid}) did not answer within {} s; read_log with file {log} shows how far it got",
                    limit.as_secs()
                ));
            }
            // A client that cannot reach the host logs CONNECTING then OFFLINE every 2 s and
            // never ONLINE: stop waiting after three rounds.
            let fresh = std::fs::metadata(&log_path).and_then(|m| m.modified()).is_ok_and(|t| t >= spawned);
            let client_out = if fresh { std::fs::read_to_string(&log_path).unwrap_or_default() } else { String::new() };
            if let Some(tried) = unreachable_host(&client_out, 3) {
                let host_out = std::fs::read_to_string(&host_log).unwrap_or_default();
                self.clients.retain(|c| c.pid != pid);
                mptest::kill_pid(pid);
                return Err(format!(
                    "the test client (pid {pid}, closed) cannot reach the host: its log shows \"{tried}\" followed by OFFLINE, again and again, and never ONLINE. The client connects to this PC's network address, port 8000, where the broker takes it on to this test's host ({}; mcp_broker.log has the router's lines): check which address and port the host listens on. Host output:
{}",
                    self.lease.as_ref().map(|l| l.host_addr.clone()).unwrap_or_default(),
                    tail_lines(&host_out, 15)
                ));
            }
            let host_says_in = ready_text.as_deref().is_some_and(|text| count(text) > ready_before);
            let ping = make_cmd("ping", &json!({"side": "remote", "client_not": known}), false);
            let answer = self.bridge.send(vec![ping], &t, progress);
            if host_says_in && answer.is_err() {
                // In by the host's word; its bridge does not answer (yet), so its id is unknown.
                return Ok(json!({"note": "the host program reported the client in; its bridge did not answer, so its player id is unknown and side=remote commands may not reach it"}));
            }
            if let Ok(out) = answer {
                if let Ok(info) = unwrap_result("ping", &out.results[0]) {
                    let me = info["players"]
                        .as_array()
                        .and_then(|ps| ps.iter().find(|p| p["me"] == json!(true)))
                        .and_then(|p| p["id"].as_i64())
                        .filter(|id| !known.contains(id));
                    if let Some(id) = me {
                        if let Some(c) = self.clients.iter_mut().find(|c| c.pid == pid) {
                            c.player = Some(id);
                        }
                        return Ok(info);
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(1000));
        }
    }

    /// Start test client number `n` and wait until its player is in the level; records it in
    /// `clients`. Returns the host's ping.
    #[cfg(windows)]
    fn join_client(&mut self, n: usize, limit: Duration, progress: &mut dyn FnMut(&str)) -> Result<Value, String> {
        let t = Timeouts { response: self.response, scene: self.response };
        let before = self.bridge.send(vec![make_cmd("ping", &json!({}), false)], &t, progress)?;
        // Wait for a player id that was not listed before: right after mp_test_stop client_only
        // the host can still list the player who left, and ids are never reused (a rejoin gets
        // a new one), so counting players would wait for one too many.
        let known = player_ids(&unwrap_result("ping", &before.results[0])?);
        let log = mptest::client_log(n);
        self.reload_mark.restart(&log);
        self.check_mark.restart(&log);
        let quarter = self.lease.as_ref().and_then(|l| l.quarter(n));
        let pid = mptest::start_client(&self.game_dir, &self.log_dir, n, quarter)?;
        diag::watch(pid, "TD - Client1");
        self.client_pid = Some(pid);
        self.clients.push(TestClient { n, log: log.clone(), pid, player: None });
        self.push(false);
        audio::hold(self.mute, self.my_pids(), 900);
        let info = self.wait_players_except(1, &known, limit, progress)?;
        let p = new_player(&info, &known);
        if let Some(c) = self.clients.iter_mut().find(|c| c.pid == pid) {
            c.player = p;
        }
        Ok(info)
    }

    /// Close only the client window: its player leaves, the host keeps running.
    #[cfg(windows)]
    fn mp_client_leave(&mut self, a: &Value) -> Result<Vec<Value>, String> {
        let spec = a["window"].as_str().filter(|w| w.starts_with("pid:"));
        if a["client"].is_i64() && spec.is_none() {
            return Err(format!("no running test client of this server is player {} (clients: {})", a["client"], describe_clients(&self.live_clients())));
        }
        let gs = match spec {
            Some(w) => diag::games(Some(w)),
            None => diag::clients(),
        };
        let g = match gs.len() {
            0 => return Ok(text("No client window (\"TD - Client1\") was open.".into())),
            1 => &gs[0],
            n => {
                return Err(format!(
                    "{n} client windows are open (pids {:?}; clients: {}): pass client: <player id> or window: \"pid:N\"",
                    gs.iter().map(|g| g.pid).collect::<Vec<_>>(),
                    describe_clients(&self.live_clients())
                ))
            }
        };
        let pid = g.pid;
        mptest::kill_pid(pid);
        for _ in 0..50 {
            if diag::games(Some(&format!("pid:{pid}"))).is_empty() {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        self.clients.retain(|c| c.pid != pid);
        self.push(true);
        Ok(text(format!("Client window (pid {pid}) closed; the host keeps running.")))
    }

    #[cfg(not(windows))]
    fn mp_client_join(&mut self, _a: &Value, _p: &mut dyn FnMut(&str)) -> Result<Vec<Value>, String> {
        Err("the multiplayer test is only available on Windows".into())
    }

    #[cfg(not(windows))]
    fn dedicated_start(&mut self, _a: &Value, _p: &mut dyn FnMut(&str)) -> Result<Vec<Value>, String> {
        Err("the dedicated-server test is only available on Windows".into())
    }

    #[cfg(not(windows))]
    fn dedicated_join(&mut self, _a: &Value, _p: &mut dyn FnMut(&str)) -> Result<Vec<Value>, String> {
        Err("the dedicated-server test is only available on Windows".into())
    }

    #[cfg(not(windows))]
    fn mp_client_leave(&mut self, _a: &Value) -> Result<Vec<Value>, String> {
        Err("the multiplayer test is only available on Windows".into())
    }

    #[cfg(not(windows))]
    fn diag(&mut self, _name: &str, _a: &Value, _p: &mut dyn FnMut(&str)) -> Result<Vec<Value>, String> {
        Err("diagnostics are only available on Windows".into())
    }

    #[cfg(windows)]
    fn send_input(&mut self, a: &Value, progress: &mut dyn FnMut(&str)) -> Result<Vec<Value>, String> {
        let actions = a["actions"].as_array().ok_or("actions must be an array")?;
        let window = a["window"].as_str();
        let mut note = String::new();
        let resolved;
        let actions = if actions.iter().any(|x| x["action"].is_string()) {
            let (r, n) = self.resolve_input_actions(actions, window, &a["client"], progress)?;
            resolved = r;
            note = n;
            &resolved
        } else {
            actions
        };
        let restore = a["restore_focus"].as_bool().unwrap_or(true);
        let report = self.input_send(actions, window, restore)?;
        Ok(text(format!("Sent: {report}{note}")))
    }

    /// Send input. While the user's input is to be blocked (block_user), through the elevated
    /// helper's BlockInput when it can be reached (helper.rs); otherwise here, under the
    /// low-level hooks, which let part of the user's raw input through.
    #[cfg(windows)]
    fn input_send(&mut self, actions: &[Value], window: Option<&str>, restore: bool) -> Result<String, String> {
        // By process: the helper does not know which windows are this session's.
        let window = format!("pid:{}", diag::one(window, &["TD - Host", "Teardown"])?.pid);
        let window = Some(window.as_str());
        // In a test's block only the helper's input passes.
        if input::BLOCK_USER.load(std::sync::atomic::Ordering::SeqCst) || self.input_held {
            let key = self.owner.key.clone();
            if let Some(h) = self.helper_conn() {
                match h.call(&json!({"op": "send", "actions": actions, "window": window, "restore": restore, "key": key})) {
                    Ok(v) if v["ok"] == json!(true) => {
                        let how = if v["blocked"] == json!(true) {
                            "user input blocked (BlockInput; Ctrl+Alt+Del ends it)"
                        } else {
                            "user input NOT blocked: Windows refused BlockInput (the helper is not running elevated; README, \"Input block\")"
                        };
                        return Ok(format!("{how}, {}", v["report"].as_str().unwrap_or("")));
                    }
                    Ok(v) => return Err(v["error"].as_str().unwrap_or("the input helper failed").to_string()),
                    Err(e) => {
                        self.helper = None;
                        self.helper_note = Some(e);
                    }
                }
            }
            let r = input::send(actions, window, restore)?;
            let why = self.helper_note.clone().unwrap_or_default();
            return Ok(format!("{r} (blocked by hooks only, which let part of the user's raw mouse and key input through: {why})"));
        }
        input::send(actions, window, restore)
    }

    /// Input whose own way is this process, unless a test's block lets only the helper's pass.
    #[cfg(windows)]
    fn own_send(&mut self, actions: &[Value], window: &str, restore: bool) -> Result<(), String> {
        if self.input_held { self.input_send(actions, Some(window), restore) } else { input::send(actions, Some(window), restore) }.map(|_| ())
    }

    /// The `block_input` tool. The broker gives this session keyboard and mouse, the helper blocks
    /// the user's (block.rs); both let go by themselves when a process ends or the time is up.
    #[cfg(windows)]
    fn block_input(&mut self, a: &Value, progress: &mut dyn FnMut(&str)) -> Result<Vec<Value>, String> {
        self.helper_tried = None;
        if a["done"].as_bool().unwrap_or(false) {
            let was = self.end_block();
            return Ok(text(match (was["state"].as_str(), was["why"].as_str()) {
                (Some("on" | "soon"), _) => "The user has keyboard and mouse again.".into(),
                (_, Some(why)) => format!("The block had already ended: {why}."),
                _ => "This session had no block.".into(),
            }));
        }
        let pid = match a["pid"].as_u64() {
            Some(p) => p as u32,
            None => match self.lease.as_ref().and_then(|l| l.host_pid) {
                Some(p) => p,
                None => diag::one(None, &["TD - Host", "Teardown"]).map_err(|_| "no test of this session and no game is running: start it first, or pass `pid`, the process the block is for")?.pid,
            },
        };
        let secs = a["secs"].as_f64().unwrap_or(300.0).clamp(1.0, block::MOST_MS as f64 / 1000.0);
        let what = a["what"].as_str().unwrap_or("input for a test");
        // A little longer than the block, so that nobody else begins in it.
        let turn = json!({"op": "input_hold", "pid": pid, "what": what, "hold_secs": secs + 15.0, "wait_secs": a["queue_secs"].as_f64().unwrap_or(600.0)});
        self.ask_broker(&turn, true, progress)?;
        let begun = self.begin_block(pid, what, secs, a["front"].as_u64(), progress);
        if begun.is_err() {
            self.end_block();
        }
        begun.map(text)
    }

    #[cfg(windows)]
    fn begin_block(&mut self, pid: u32, what: &str, secs: f64, front: Option<u64>, progress: &mut dyn FnMut(&str)) -> Result<String, String> {
        let (key, session) = (self.owner.key.clone(), self.owner.pid);
        if self.helper_conn().is_none() {
            return Err(format!("only the input helper can block for longer than a call: {}", self.helper_note.clone().unwrap_or_default()));
        }
        let Some(h) = self.helper.as_mut() else { return Err("no input helper".into()) };
        let mut ask = |req: Value| match h.call(&req) {
            Ok(v) if v["ok"] == json!(true) => Ok(v),
            Ok(v) => Err(v["error"].as_str().unwrap_or("the input helper failed").to_string()),
            Err(e) => Err(e),
        };
        let start = json!({"op": "test_start", "key": key, "what": what, "pids": [pid, session], "ms": (secs * 1000.0) as u64, "front": front});
        ask(start).map_err(|e| {
            if e.starts_with("unknown op") {
                format!("the input helper that runs is from an older build and cannot do this. End it with: schtasks /end /tn \"{}\" (the next call starts the new one)", helper::TASK)
            } else {
                e
            }
        })?;
        let mut told = u64::MAX;
        loop {
            let v = ask(json!({"op": "test_state", "key": key}))?;
            match v["state"].as_str() {
                Some("on") => {
                    let front = match (front, v["in_front"].as_str()) {
                        (None, _) => String::new(),
                        (Some(p), Some("there")) => format!(" The window of process {p} is in front."),
                        (Some(p), Some("coming")) => format!(" Windows gave the window of process {p} the front, but it is not there yet: it comes when its program handles its window's messages."),
                        (Some(p), _) => format!(" The window of process {p} did NOT come to the front (it has none, or Windows refused)."),
                    };
                    return Ok(format!(
                        "The user's keyboard and mouse are blocked until process {pid} ends, for {secs:.0} s at most; Ctrl+Alt+Del gives them back. Call block_input with done=true as soon as the input is over.{front}"
                    ));
                }
                Some("soon") => {
                    let left = v["in_ms"].as_u64().unwrap_or(0).div_ceil(1000);
                    if left != told {
                        told = left;
                        progress(&format!("the user's keyboard and mouse are blocked in {left} s"));
                    }
                }
                _ => return Err(format!("the block did not begin: {}", v["why"].as_str().unwrap_or("the input helper forgot it"))),
            }
            if cancelled() {
                return Err("the call was cancelled; nothing is blocked".into());
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// Give keyboard and mouse back to the user and to other sessions. How the block stood before.
    #[cfg(windows)]
    fn end_block(&mut self) -> Value {
        let key = self.owner.key.clone();
        let was = self.helper_conn().and_then(|h| h.call(&json!({"op": "test_done", "key": key})).ok()).map(|v| v["was"].clone());
        let _ = self.ask_broker(&json!({"op": "input_free"}), false, &mut |_| {});
        self.input_held = false;
        was.unwrap_or(Value::Null)
    }

    /// The helper connection, made on first use; after a failure tried again a minute later.
    #[cfg(windows)]
    fn helper_conn(&mut self) -> Option<&mut helper::Helper> {
        // It ends when a server of a newer build asks for its own: then that one is there for all.
        if self.helper.as_mut().is_some_and(|h| h.call(&json!({"op": "there"})).is_err()) {
            self.helper = None;
            self.helper_tried = None;
        }
        if self.helper.is_none() {
            if self.helper_tried.is_some_and(|t| t.elapsed() < Duration::from_secs(60)) {
                return None;
            }
            self.helper_tried = Some(std::time::Instant::now());
            match helper::Helper::connect() {
                Ok(h) => {
                    self.helper = Some(h);
                    self.helper_note = None;
                }
                Err(e) => {
                    self.helper_note = Some(e);
                    return None;
                }
            }
        }
        self.helper.as_mut()
    }

    /// Replace {"action": "<game input>"} entries by the key or mouse button the player has bound
    /// to it, read from the game's registry (game.input.<action>, e.g. interact = "e",
    /// usetool = "lmb"). The bindings are read from the game behind the window the input goes to.
    #[cfg(windows)]
    fn resolve_input_actions(
        &mut self,
        actions: &[Value],
        window: Option<&str>,
        client: &Value,
        progress: &mut dyn FnMut(&str),
    ) -> Result<(Vec<Value>, String), String> {
        let joined = window.is_some_and(|w| diag::games(Some(w)).iter().any(|g| diag::is_client(&g.title)));
        let side = if joined { "remote" } else { "client" };
        let t = Timeouts { response: self.response, scene: self.response };
        let out = self.bridge.send(
            vec![make_cmd("registry_get", &json!({"key": "game.input", "depth": 1, "side": side, "client": client}), false)],
            &t,
            progress,
        )?;
        let reg = unwrap_result("registry_get", &out.results[0])?;
        let binds = &reg["children"];
        let mut mapped = Vec::new();
        let mut out_actions = Vec::with_capacity(actions.len());
        for x in actions {
            let Some(name) = x["action"].as_str() else {
                out_actions.push(x.clone());
                continue;
            };
            // curdevice holds the current input device ("mouse"), not a binding.
            let bound = if name == "curdevice" { "" } else { binds[name]["value"].as_str().unwrap_or("") };
            if bound.is_empty() {
                let known: Vec<&str> = binds
                    .as_object()
                    .map(|o| {
                        o.iter()
                            .filter(|(k, v)| *k != "curdevice" && v["value"].as_str().is_some_and(|s| !s.is_empty()))
                            .map(|(k, _)| k.as_str())
                            .collect()
                    })
                    .unwrap_or_default();
                return Err(format!(
                    "the game has no key bound to input action \"{name}\" (game.input.{name}); bound actions: {}",
                    known.join(", ")
                ));
            }
            let mut y = x.as_object().cloned().unwrap_or_default();
            y.remove("action");
            match bound {
                "lmb" => { y.insert("click".into(), json!("left")); }
                "rmb" => { y.insert("click".into(), json!("right")); }
                "mmb" => { y.insert("click".into(), json!("middle")); }
                "wheel" => { y.insert("scroll".into(), json!(if name.contains("down") { -1 } else { 1 })); }
                k => {
                    let key = match k {
                        "uparrow" => "up",
                        "downarrow" => "down",
                        "leftarrow" => "left",
                        "rightarrow" => "right",
                        "pgup" => "pageup",
                        "pgdown" => "pagedown",
                        other => other,
                    };
                    y.insert("key".into(), json!(key));
                }
            }
            mapped.push(format!("{name} = {bound}"));
            // "press": "down" / "up": the bound button or key held as {"down": ...} / {"up": ...}.
            if let Some(press) = x["press"].as_str() {
                if press != "down" && press != "up" {
                    return Err(format!("press must be \"down\" or \"up\", not \"{press}\""));
                }
                let Some(what) = y.get("click").or_else(|| y.get("key")).cloned() else {
                    return Err(format!("input action \"{name}\" is bound to the wheel, which cannot be held"));
                };
                out_actions.push(json!({ press: what }));
                continue;
            }
            out_actions.push(Value::Object(y));
        }
        Ok((out_actions, format!(" (bindings: {})", mapped.join(", "))))
    }

    /// The `aim` tool: read the view, move the mouse, read again, until the view points at the
    /// target; optionally get within reach first.
    #[cfg(windows)]
    fn aim(&mut self, a: &Value, progress: &mut dyn FnMut(&str)) -> Result<Vec<Value>, String> {
        // Block the user's keyboard and mouse for the whole call, read-backs between moves
        // included, so nothing they do can turn the view or move the player meanwhile.
        let blocking = input::BLOCK_USER.load(std::sync::atomic::Ordering::SeqCst);
        let mut by_helper = false;
        let key = self.owner.key.clone();
        if blocking {
            if let Some(h) = self.helper_conn() {
                by_helper = match h.call(&json!({"op": "hold", "ms": 120_000, "key": key})) {
                    Ok(v) if v["ok"] == json!(true) => true,
                    Ok(v) => return Err(v["error"].as_str().unwrap_or("the input helper failed").to_string()),
                    Err(_) => false,
                };
            }
        }
        // Without the helper, the hooks (the server's own sends pass them).
        let _hooks = (blocking && !by_helper).then(|| input::Block::hold(Duration::from_secs(120))).flatten();
        let r = self.aim_inner(a, progress);
        if by_helper {
            // restore_focus false: more input follows, keep the block until then (15 s at most).
            let linger = if a["restore_focus"].as_bool().unwrap_or(true) { 0 } else { 15_000 };
            if let Some(h) = self.helper.as_mut() {
                if h.call(&json!({"op": "release", "linger_ms": linger})).is_err() {
                    self.helper = None;
                }
            }
        }
        r
    }

    #[cfg(windows)]
    fn aim_inner(&mut self, a: &Value, progress: &mut dyn FnMut(&str)) -> Result<Vec<Value>, String> {
        let client = a["client"].as_i64();
        let window_s = a["window"].as_str().map(str::to_string);
        let window = window_s.as_deref();
        let tol = a["tolerance_deg"].as_f64().unwrap_or(0.5).max(0.1);
        let reach = a["reach"].as_f64().unwrap_or(3.0);
        let approach = a["approach"].as_str().unwrap_or("none");
        if !matches!(approach, "none" | "teleport" | "walk") {
            return Err(format!("approach must be none, teleport or walk, not \"{approach}\""));
        }
        if approach == "teleport" && self.dedicated.is_some() {
            return Err("approach teleport moves the player from the game's server half, which a dedicated-server test does not have: use \"walk\"".into());
        }
        let ppd = a["px_per_degree"].as_f64().unwrap_or(8.73);
        let mut scale = (ppd, ppd);
        let mut moves: Vec<String> = Vec::new();
        let mut notes: Vec<String> = Vec::new();
        let mut info = self.aim_read(client, a, progress)?;

        // Get within reach: aim for `want` metres from the eye.
        let want = (reach - 0.8).max(0.5);
        let ground_dist = |info: &Value| -> Option<f64> {
            let dy = num(&info["target"][1]) - num(&info["eye"][1]);
            (dy.abs() < want).then(|| (want * want - dy * dy).sqrt())
        };
        if approach != "none" && num(&info["dist"]) > reach - 0.3 {
            match ground_dist(&info) {
                None => notes.push(format!(
                    "the target is {:.2} m above or below eye height: moving along the ground cannot bring it within reach",
                    num(&info["target"][1]) - num(&info["eye"][1])
                )),
                Some(hd) if approach == "teleport" => {
                    let (fx, fy, fz) = (num(&info["feet"][0]), num(&info["feet"][1]), num(&info["feet"][2]));
                    let (tx, tz) = (num(&info["target"][0]), num(&info["target"][2]));
                    let (mut dx, mut dz) = (tx - fx, tz - fz);
                    let l = (dx * dx + dz * dz).sqrt().max(1e-6);
                    dx /= l;
                    dz /= l;
                    let (nx, nz) = (tx - dx * hd, tz - dz * hd);
                    let yaw = (-dx).atan2(-dz).to_degrees();
                    let pid = info["player"].as_i64().unwrap_or(0);
                    let code = format!(
                        "SetPlayerVelocity(Vec(0, 0, 0), {pid}); SetPlayerTransform(Transform(Vec({nx}, {fy}, {nz}), QuatEuler(0, {yaw}, 0)), {pid}); return true"
                    );
                    let t = Timeouts { response: self.response, scene: self.response };
                    let out = self.bridge.send(vec![make_cmd("run_lua", &json!({"code": code}), false)], &t, progress)?;
                    unwrap_result("run_lua", &out.results[0])?;
                    std::thread::sleep(Duration::from_millis(300));
                    info = self.aim_read(client, a, progress)?;
                    notes.push(format!("teleported the player to [{nx:.2}, {fy:.2}, {nz:.2}] (the view pitch is reset by that)"));
                }
                Some(_) => {
                    let (fwd, _) = self.resolve_input_actions(&[json!({"action": "up"})], window, &a["client"], progress)?;
                    let fwd = fwd.into_iter().next().ok_or("no forward binding")?;
                    let mut speed = 7.0;
                    for _ in 0..8 {
                        self.aim_turn(client, a, window, &mut info, &mut scale, tol.max(1.0), true, &mut moves, progress)?;
                        let Some(hd) = ground_dist(&info) else { break };
                        let need = num(&info["hdist"]) - hd;
                        if need <= 0.15 {
                            break;
                        }
                        let hold = ((need / speed) * 1000.0).clamp(80.0, 4000.0);
                        let mut step = fwd.clone();
                        step["hold_ms"] = json!(hold.round() as u64);
                        let f0 = info["feet"].clone();
                        self.input_send(&[step], window, false)?;
                        moves.push(format!("forward {} ms", hold.round()));
                        std::thread::sleep(Duration::from_millis(300));
                        info = self.aim_read(client, a, progress)?;
                        let moved = ((num(&info["feet"][0]) - num(&f0[0])).powi(2) + (num(&info["feet"][2]) - num(&f0[2])).powi(2)).sqrt();
                        if moved < 0.05 {
                            notes.push("walking forward made no progress: something is in the way".into());
                            break;
                        }
                        speed = (moved / (hold / 1000.0)).max(1.0) * 1.15;
                    }
                }
            }
        }

        let aimed = self.aim_turn(client, a, window, &mut info, &mut scale, tol, false, &mut moves, progress)?;
        if a["restore_focus"].as_bool().unwrap_or(true) && !moves.is_empty() {
            let _ = self.input_send(&[json!({"wait_ms": 0})], window, true);
        }

        let wrap = |d: f64| (d + 540.0).rem_euclid(360.0) - 180.0;
        let dist = num(&info["dist"]);
        let tb = info["target_body"].as_i64().filter(|&b| b != 0);
        let pick_body = info["pick_body"].as_i64().filter(|&b| b != 0);
        let line = &info["line"];
        let blocker = if line.is_object() {
            let hit_body = line["body"].as_i64();
            let other = match tb {
                Some(b) => hit_body != Some(b),
                None => num(&line["dist"]) < dist - 0.1,
            };
            other.then(|| json!({"shape": line["shape"], "body": line["body"], "dist": line["dist"]}))
        } else {
            None
        };
        let report = json!({
            "aimed": aimed,
            "error_deg": {"yaw": wrap(num(&info["want_yaw"]) - num(&info["yaw"])), "pitch": num(&info["want_pitch"]) - num(&info["pitch"])},
            "eye_distance": dist,
            "within_reach": dist <= reach,
            "reach": reach,
            "pick": {"shape": info["pick_shape"], "body": info["pick_body"], "is_target": tb.is_some() && pick_body == tb},
            "view_ray": info["ray"],
            "blocked_by": blocker,
            "target": info["target"], "target_body": info["target_body"],
            "eye": info["eye"], "feet": info["feet"], "player": info["player"],
            "moves": moves,
            "px_per_degree": [scale.0, scale.1],
            "notes": notes,
        });
        Ok(text(pretty(&report)))
    }

    #[cfg(windows)]
    fn aim_read(&mut self, client: Option<i64>, a: &Value, progress: &mut dyn FnMut(&str)) -> Result<Value, String> {
        let side = if client.is_some() { "remote" } else { "client" };
        let args = json!({"side": side, "client": client, "target": a["target"], "point": a["point"]});
        let t = Timeouts { response: self.response, scene: self.response };
        let out = self.bridge.send(vec![make_cmd("aim_info", &args, false)], &t, progress)?;
        unwrap_result("aim_info", &out.results[0])
    }

    /// Move the mouse until yaw (and pitch unless `yaw_only`) are within `tol` degrees of the
    /// target's direction, correcting the pixels-per-degree `scale` (and its sign) from each move.
    #[cfg(windows)]
    #[allow(clippy::too_many_arguments)]
    fn aim_turn(
        &mut self,
        client: Option<i64>,
        a: &Value,
        window: Option<&str>,
        info: &mut Value,
        scale: &mut (f64, f64),
        tol: f64,
        yaw_only: bool,
        moves: &mut Vec<String>,
        progress: &mut dyn FnMut(&str),
    ) -> Result<bool, String> {
        let wrap = |d: f64| (d + 540.0).rem_euclid(360.0) - 180.0;
        for _ in 0..10 {
            let dyaw = wrap(num(&info["want_yaw"]) - num(&info["yaw"]));
            let dpitch = if yaw_only { 0.0 } else { num(&info["want_pitch"]) - num(&info["pitch"]) };
            if dyaw.abs() <= tol && dpitch.abs() <= tol {
                return Ok(true);
            }
            let dx = (-dyaw * scale.0).round() as i64;
            let dy = (-dpitch * scale.1).round() as i64;
            if dx == 0 && dy == 0 {
                return Ok(false);
            }
            self.input_send(&[json!({"move": [dx, dy]})], window, false)?;
            moves.push(format!("move {dx},{dy}"));
            let (y0, p0) = (num(&info["yaw"]), num(&info["pitch"]));
            *info = self.aim_read(client, a, progress)?;
            let oy = wrap(num(&info["yaw"]) - y0);
            let op = num(&info["pitch"]) - p0;
            if dx.abs() >= 10 && oy.abs() > 0.3 {
                scale.0 = (-(dx as f64) / oy).clamp(-50.0, 50.0);
            }
            if dy.abs() >= 10 && op.abs() > 0.3 && num(&info["want_pitch"]).abs() < 80.0 {
                scale.1 = (-(dy as f64) / op).clamp(-50.0, 50.0);
            }
        }
        Ok(false)
    }

    #[cfg(not(windows))]
    fn aim(&mut self, _a: &Value, _p: &mut dyn FnMut(&str)) -> Result<Vec<Value>, String> {
        Err("aim is only available on Windows".into())
    }

    #[cfg(not(windows))]
    fn send_input(&mut self, _a: &Value, _p: &mut dyn FnMut(&str)) -> Result<Vec<Value>, String> {
        Err("send_input is only available on Windows".into())
    }

    #[cfg(windows)]
    fn screenshot(&self, a: &Value) -> Result<Vec<Value>, String> {
        use base64::Engine;
        let max = a["max_width"].as_u64().unwrap_or(1280).clamp(160, 4096) as u32;
        let region = match &a["region"] {
            Value::Null => None,
            Value::Array(v) if v.len() == 4 && v.iter().all(|x| x.is_number()) => {
                let f: Vec<f64> = v.iter().map(|x| x.as_f64().unwrap_or(0.0)).collect();
                Some([f[0], f[1], f[2], f[3]])
            }
            _ => return Err("region must be [x0, y0, x1, y1], window fractions 0..1".into()),
        };
        let s = shot::capture(max, a["window"].as_str(), region)?;
        let what = if region.is_some() { "region" } else { "window" };
        Ok(vec![
            json!({"type": "image", "mimeType": "image/jpeg",
                   "data": base64::engine::general_purpose::STANDARD.encode(&s.jpeg)}),
            json!({"type": "text", "text": format!("{}x{} ({what}), captured from the {}", s.width, s.height, s.method)}),
        ])
    }

    #[cfg(not(windows))]
    fn screenshot(&self, _a: &Value) -> Result<Vec<Value>, String> {
        Err("screenshot is only available on Windows".into())
    }

    /// Check the profiler panel is on screen; with `open`, press Shift+Alt+F3 when it is not.
    /// Scroll the profiler panel so that the CPU total line and the whole script list are on
    /// screen (a short window shows only part of it): Esc (the panel takes the mouse only while
    /// the game is paused), drag the scrollbar thumb, check, Esc. Returns a note of what it did.
    #[cfg(windows)]
    fn fit_profiler(&mut self, window: Option<&str>) -> Result<String, String> {
        let read = || -> Result<(profiler::Layout, shot::Raw), String> {
            let raw = shot::grab_raw(window)?;
            let f = profiler::read_frame(&raw.bgra, raw.width, raw.height).ok_or_else(|| profiler::not_open(&raw.title))?;
            Ok((f.layout, raw))
        };
        let (layout, raw) = read()?;
        if layout.fits() {
            return Ok(String::new());
        }
        layout.drag()?; // too short, or no scrollbar: say so before pressing anything
        let title = raw.title.clone();
        let (w, h) = (raw.width as f64, raw.height as f64);
        // Already paused (the panel's times stand still): leave the pause menu as it is.
        let first = profiler::read_frame(&raw.bgra, raw.width, raw.height).map(|f| f.timings()).unwrap_or_default();
        let mut frozen = !first.is_empty();
        for _ in 0..4 {
            std::thread::sleep(Duration::from_millis(120));
            let r = shot::grab_raw(window)?;
            if profiler::read_frame(&r.bgra, r.width, r.height).map(|f| f.timings()) != Some(first.clone()) {
                frozen = false;
                break;
            }
        }
        if !frozen {
            self.own_send(&[json!({"key": "esc"})], &title, false)?;
            std::thread::sleep(Duration::from_millis(400));
        }
        let mut drags = 0;
        let result = (|| -> Result<(), String> {
            for _ in 0..5 {
                let (layout, _) = read()?;
                if layout.fits() {
                    return Ok(());
                }
                let dy = layout.drag()?;
                let (x, top, bottom) = layout.thumb().ok_or("the panel has no scrollbar")?;
                let mid = (top + bottom) as f64 / 2.0;
                // At least one pixel, so a small correction still moves it.
                let to = mid + if dy.abs() < 1.0 { dy.signum() } else { dy.round() };
                let f = |px: f64, size: f64| (px + 0.5) / size;
                self.own_send(
                    &[json!({"drag": [f(x as f64, w), f(mid, h)], "to": [f(x as f64, w), f(to, h)], "hold_ms": 300})],
                    &title,
                    false,
                )?;
                drags += 1;
                std::thread::sleep(Duration::from_millis(300));
            }
            let (layout, _) = read()?;
            if layout.fits() {
                Ok(())
            } else {
                Err("the panel still does not show the CPU total line and the whole script list after 5 drags of its scrollbar".into())
            }
        })();
        // Resume the game, unless it was paused before.
        let resumed = if frozen {
            self.own_send(&[json!({"move": [0, 0]})], &title, true)
        } else {
            let r = self.own_send(&[json!({"key": "esc"})], &title, true);
            std::thread::sleep(Duration::from_millis(400));
            r
        };
        result?;
        resumed?;
        let how = if frozen {
            format!("the game was already paused (left so), {drags} drag(s) of its scrollbar")
        } else {
            format!("Esc, {drags} drag(s) of its scrollbar, Esc")
        };
        Ok(format!(
            "Scrolled the profiler panel so the CPU total line and the whole script list are on screen: {how} (keyboard focus went to the game for a few seconds)."
        ))
    }

    /// Check the profiler panel is on screen; with `open`, press Shift+Alt+F3 when it is not.
    /// Returns a note when it had to be opened.
    #[cfg(windows)]
    fn ensure_profiler(&mut self, window: Option<&str>, open: bool) -> Result<String, String> {
        let raw = shot::grab_raw(window)?;
        if profiler::read_frame(&raw.bgra, raw.width, raw.height).is_some() {
            return Ok(String::new());
        }
        if !open {
            return Err(profiler::not_open(&raw.title));
        }
        self.own_send(&[json!({"key": "shift+alt+f3"})], &raw.title, true)?;
        for _ in 0..30 {
            std::thread::sleep(Duration::from_millis(100));
            let r = shot::grab_raw(Some(&raw.title))?;
            if profiler::read_frame(&r.bgra, r.width, r.height).is_some() {
                return Ok("Opened the profiler with Shift+Alt+F3 (keyboard focus went to the game for a moment). F3 closes it.".into());
            }
        }
        Err(format!("pressed Shift+Alt+F3 in \"{}\" but no profiler panel appeared within 3 s; take a screenshot to see what is on screen", raw.title))
    }

    #[cfg(windows)]
    fn profiler_read(&mut self, a: &Value, progress: &mut dyn FnMut(&str)) -> Result<Vec<Value>, String> {
        let secs = a["seconds"].as_f64().unwrap_or(4.0).clamp(0.2, 60.0);
        let interval = Duration::from_millis(a["interval_ms"].as_u64().unwrap_or(100).clamp(20, 5000));
        let window = a["window"].as_str();
        let rows = profiler::parse_rows(a)?;
        let compact = a["compact"].as_bool().unwrap_or(false);
        let mut opened = self.ensure_profiler(window, a["open"].as_bool().unwrap_or(false))?;
        if a["scroll"].as_bool().unwrap_or(false) {
            opened = format!("{opened} {}", self.fit_profiler(window)?).trim().to_string();
        }
        let s = profiler::sample(window, secs, interval, progress)?;
        let mut out = profiler::report(&s);
        let scene = profiler::scene(&out);
        let missing = rows.as_ref().map(|r| profiler::keep_rows(&mut out, r)).unwrap_or_default();
        if compact {
            out = profiler::compact_report(&out);
            out["scene"] = scene;
        }
        if !missing.is_empty() {
            out["rows_not_read"] = json!(missing);
        }
        if !compact {
            out["note"] = json!(PROFILER_NOTE);
        }
        if !opened.is_empty() {
            out["opened"] = json!(opened);
        }
        if !a["image"].as_bool().unwrap_or(false) {
            return Ok(text(pretty(&out)));
        }
        use base64::Engine;
        out["last_reading"] = profiler::last_reading(&s);
        let raw = s.last.as_ref().ok_or("no reading to show")?;
        let fx = profiler::panel_fraction(raw).unwrap_or(0.2);
        let shot = shot::encode(raw, 4096, Some([0.0, 0.0, fx, 1.0]))?;
        Ok(vec![
            json!({"type": "image", "mimeType": "image/jpeg", "data": base64::engine::general_purpose::STANDARD.encode(&shot.jpeg)}),
            json!({"type": "text", "text": pretty(&out)}),
        ])
    }

    #[cfg(windows)]
    fn profiler_ab(&mut self, a: &Value, progress: &mut dyn FnMut(&str)) -> Result<Vec<Value>, String> {
        let key = a["key"].as_str().ok_or("key is required")?.to_string();
        let (va, vb) = (a["a"].clone(), a["b"].clone());
        if va.is_null() || vb.is_null() {
            return Err("a and b are required".into());
        }
        let ty = match a["type"].as_str() {
            Some(t) => t.to_string(),
            None if va.is_boolean() && vb.is_boolean() => "bool".into(),
            None if va.is_i64() && vb.is_i64() => "int".into(),
            None if va.is_number() && vb.is_number() => "float".into(),
            None => "string".into(),
        };
        let side = if a["side"].as_str() == Some("client") { "client" } else { "server" };
        let rounds = a["rounds"].as_u64().unwrap_or(3).clamp(1, 10) as usize;
        let secs = a["seconds"].as_f64().unwrap_or(3.0).clamp(0.5, 30.0);
        let settle = Duration::from_secs_f64(a["settle_seconds"].as_f64().unwrap_or(1.5).clamp(0.0, 30.0));
        let window = a["window"].as_str();
        let rows = profiler::parse_rows(a)?;
        let compact = a["compact"].as_bool().unwrap_or(false);
        self.ensure_profiler(window, false)?;
        let scrolled = if a["scroll"].as_bool().unwrap_or(false) { self.fit_profiler(window)? } else { String::new() };

        let t = Timeouts { response: self.response, scene: self.response };
        let set = |me: &mut Self, v: &Value, ty: &str, progress: &mut dyn FnMut(&str)| -> Result<(), String> {
            let out = me.bridge.send(
                vec![make_cmd("registry_set", &json!({"key": key, "value": v, "type": ty, "side": side}), false)],
                &t,
                progress,
            )?;
            unwrap_result("registry_set", &out.results[0]).map(|_| ())
        };
        let out = self.bridge.send(vec![make_cmd("registry_get", &json!({"key": key, "depth": 0, "side": side}), false)], &t, progress)?;
        let old = unwrap_result("registry_get", &out.results[0])?;
        let old_exists = old["exists"].as_bool().unwrap_or(false);
        let old_value = old["value"].as_str().unwrap_or("").to_string();

        let mut runs: [Vec<profiler::Sampling>; 2] = [Vec::new(), Vec::new()];
        let mut per_round = Vec::new();
        let mut result = Ok(());
        'outer: for r in 0..rounds {
            let order = if r % 2 == 0 { [0, 1] } else { [1, 0] };
            for i in order {
                let v = if i == 0 { &va } else { &vb };
                if let Err(e) = set(self, v, &ty, progress) {
                    result = Err(e);
                    break 'outer;
                }
                progress(&format!("profiler_ab: round {} of {rounds}, {} = {v}", r + 1, key));
                std::thread::sleep(settle);
                match profiler::sample(window, secs, Duration::from_millis(100), progress) {
                    Ok(s) => {
                        let sum = profiler::report(&s);
                        per_round.push(json!({"round": r + 1, "value": if i == 0 { "a" } else { "b" },
                                              "cpu_total_ms": sum["cpu_total_ms"]["mean"], "readings": s.frames.len()}));
                        runs[i].push(s);
                    }
                    Err(e) => {
                        result = Err(e);
                        break 'outer;
                    }
                }
            }
        }
        // Put the key back as it was, also after a failure.
        let restore = if old_exists {
            let v = match ty.as_str() {
                "bool" => json!(old_value == "1" || old_value == "true"),
                _ => json!(old_value),
            };
            set(self, &v, &ty, progress)
        } else {
            self.bridge
                .send(vec![make_cmd("registry_clear", &json!({"key": key, "side": side}), false)], &t, progress)
                .and_then(|o| unwrap_result("registry_clear", &o.results[0]).map(|_| ()))
        };
        let restored = match &restore {
            Ok(()) if old_exists => format!("set back to \"{old_value}\""),
            Ok(()) => "cleared (it did not exist before)".to_string(),
            Err(e) => format!("NOT restored: {e}"),
        };
        result.map_err(|e| format!("{e} (the key was {restored})"))?;

        let by_round: [Vec<Value>; 2] = [0, 1].map(|i: usize| runs[i].iter().map(profiler::report).collect());
        let merge = |v: &mut Vec<profiler::Sampling>| profiler::Sampling::merge(std::mem::take(v));
        let (sa, sb) = (merge(&mut runs[0]), merge(&mut runs[1]));
        let (mut ra, mut rb) = (profiler::report(&sa), profiler::report(&sb));
        let mut diff = profiler::diff(&ra, &rb, &by_round);
        let scene = json!({"a": profiler::scene(&ra), "b": profiler::scene(&rb)});
        let mut missing = Vec::new();
        if let Some(r) = &rows {
            missing = profiler::keep_rows(&mut diff, r);
            profiler::keep_rows(&mut ra, r);
            profiler::keep_rows(&mut rb, r);
        }
        if compact {
            let rounds: Vec<String> = per_round
                .iter()
                .map(|x| format!("round {} {}: {} ms ({} readings)", x["round"], x["value"].as_str().unwrap_or("?"), x["cpu_total_ms"], x["readings"]))
                .collect();
            let mut out = json!({
                "key": key,
                "a": va,
                "b": vb,
                "b_minus_a": profiler::compact_diff(&diff),
                "rounds_cpu_total": rounds,
                "scene": scene,
                "readings": {"a": sa.frames.len(), "b": sb.frames.len()},
                "key_afterwards": restored,
                "scrolled": if scrolled.is_empty() { Value::Null } else { json!(scrolled) },
                "note": "b_minus_a: b - a ± margin: the larger of two standard errors of the readings and the 95 % margin of the per-round differences. \"within noise\": no difference was shown; more rounds narrow the margin. Compare scene Bodies / Simulated bodies under a and b for drift."
            });
            if !missing.is_empty() {
                out["rows_not_read"] = json!(missing);
            }
            for (k, r) in [("a", &ra), ("b", &rb)] {
                for w in ["names_cut", "cpu_total_missing", "timings_frozen", "rejected_lines", "unknown_glyphs"] {
                    if let Some(x) = r.get(w) {
                        out[format!("{w}_under_{k}")] = x.clone();
                    }
                }
            }
            return Ok(text(pretty(&out)));
        }
        Ok(text(pretty(&json!({
            "key": key,
            "a": va,
            "b": vb,
            "b_minus_a": diff,
            "rows_not_read": if missing.is_empty() { Value::Null } else { json!(missing) },
            "rounds": per_round,
            "scene": scene,
            "under_a": ra,
            "under_b": rb,
            "key_afterwards": restored,
            "note": format!("Rounds alternate A B, B A, ... so a slow drift (NPCs spreading out, debris settling) cancels out. plus_minus is the larger of two standard errors of the readings and, with two or more rounds, the 95 % margin of the per-round differences (which includes the scene's own movement; more rounds narrow it). noise: true means b_minus_a is inside it: no difference was shown, do not report one. {PROFILER_NOTE}")
        }))))
    }

    #[cfg(not(windows))]
    fn profiler_read(&mut self, _a: &Value, _p: &mut dyn FnMut(&str)) -> Result<Vec<Value>, String> {
        Err("profiler_read is only available on Windows".into())
    }

    #[cfg(not(windows))]
    fn profiler_ab(&mut self, _a: &Value, _p: &mut dyn FnMut(&str)) -> Result<Vec<Value>, String> {
        Err("profiler_ab is only available on Windows".into())
    }

    fn read_log(&self, a: &Value) -> Result<Vec<Value>, String> {
        let file = match (a["file"].as_str(), &self.lease) {
            (Some(f), _) => mptest::own_log(f),
            (None, Some(l)) if l.game_host => mptest::host_log(),
            (None, Some(_)) => mptest::own_log("log_dedicated_host.txt"),
            (None, None) => "log.txt".into(),
        };
        let file = file.as_str();
        if !file.starts_with("log") || !file.ends_with(".txt") || file.contains(['/', '\\']) {
            return Err("file must be a log*.txt name".into());
        }
        let path = self.log_dir.join(file);
        let bytes = std::fs::read(&path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
        if bytes.is_empty() {
            return Ok(text(format!(
                "{} is empty for now: the game writes it in bursts. Try again later, log_0.txt / log_1.txt for earlier sessions, or screenshot for on-screen errors.",
                path.display()
            )));
        }
        let content = String::from_utf8_lossy(&bytes);
        let needle = a["contains"].as_str().map(str::to_lowercase);
        let level = a["level"].as_str().unwrap_or("all");
        let want = a["lines"].as_u64().unwrap_or(80).clamp(1, 2000) as usize;
        let bridge = a["bridge_lines"].as_bool().unwrap_or(false);
        let mut hidden = 0usize;
        let keep: Vec<&str> = content
            .lines()
            .filter(|l| {
                let own = !bridge && errors::is_bridge_line(l);
                hidden += own as usize;
                !own
            })
            .filter(|l| match level {
                "error" => l.contains(" ERROR "),
                "warning" => l.contains(" ERROR ") || l.contains(" WARNING "),
                _ => true,
            })
            .filter(|l| needle.as_ref().map(|n| l.to_lowercase().contains(n)).unwrap_or(true))
            .collect();
        let from = keep.len().saturating_sub(want);
        let note = if hidden > 0 { format!("; {hidden} bridge reply lines hidden") } else { String::new() };
        Ok(text(format!("{} ({} matching lines, showing last {}{note}):\n{}", path.display(), keep.len(), keep.len() - from, keep[from..].join("\n"))))
    }
}

fn main() {
    #[cfg(windows)]
    own_exe::make_room_soon();
    #[cfg(windows)]
    if std::env::args().any(|a| a == "--input-helper") {
        helper::run_helper();
        return;
    }
    #[cfg(windows)]
    if std::env::args().any(|a| a == "--broker") {
        broker::run();
        return;
    }
    let home = std::env::var_os("USERPROFILE").map(PathBuf::from).unwrap_or_default();
    let local = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_default();
    let mod_dir = env_path("TEARDOWN_MCP_MOD_DIR")
        .unwrap_or_else(|| home.join("Documents").join("Teardown").join("mods").join("mcp-bridge"));
    let savegame = env_path("TEARDOWN_SAVEGAME").unwrap_or_else(|| local.join("Teardown").join("savegame.xml"));
    let log_dir = savegame.parent().map(PathBuf::from).unwrap_or_default();
    let response = std::env::var("TEARDOWN_MCP_RESPONSE_TIMEOUT")
        .ok()
        .and_then(|v| v.parse::<f64>().ok())
        .unwrap_or(20.0);

    let game_dir = env_path("TEARDOWN_DIR")
        .unwrap_or_else(|| PathBuf::from(r"C:\Program Files (x86)\Steam\steamapps\common\Teardown"));
    #[cfg(windows)]
    let owner = broker::owner();
    let mut server = Server {
        addons: addons::Addons::new(&log_dir),
        #[cfg(windows)]
        addon_room: addons::Leases::new(owner.clone()),
        #[cfg(not(windows))]
        addon_room: addons::Always,
        bridge: Bridge::new(mod_dir, savegame),
        log_dir,
        game_dir,
        response: Duration::from_secs_f64(response),
        lease: None,
        waiting: 0,
        #[cfg(windows)]
        owner,
        #[cfg(windows)]
        broker: None,
        client_pid: None,
        clients: Vec::new(),
        dedicated: None,
        #[cfg(windows)]
        helper: None,
        #[cfg(windows)]
        helper_tried: None,
        #[cfg(windows)]
        helper_note: None,
        #[cfg(windows)]
        input_held: false,
        // A fresh server (or tools/mcp_call.py): everything the running test has logged.
        reload_mark: errors::Mark::default(),
        check_mark: errors::Mark::default(),
        mute: !matches!(std::env::var("TEARDOWN_MCP_MUTE").as_deref(), Ok("0") | Ok("false") | Ok("off")),
    };
    // Where results come back: "save" (savegame.xml), "log" (the game's log file), or by
    // default the log whenever the multiplayer test's host window is open.
    server.bridge.detect_log = match std::env::var("TEARDOWN_MCP_REPLY").as_deref() {
        Ok("log") => || true,
        Ok("save") => || false,
        _ => test_window,
    };
    #[cfg(windows)]
    {
        server.bridge.alive_check = diag::alive_check;
        server.bridge.windows_check = diag::windows_check;
        server.bridge.client_count = client_windows;
    }
    if let Err(e) = server.bridge.install() {
        eprintln!("teardown-mcp: {e}");
    }

    // tools/mcp_call.py parses answers: notes meant for a reader stay out.
    let mut script = false;
    for line in requests() {
        if line.trim().is_empty() {
            continue;
        }
        let msg: Value = match serde_json::from_str(&line) {
            Ok(v) => v,
            Err(e) => {
                send(&json!({"jsonrpc": "2.0", "id": null, "error": {"code": -32700, "message": e.to_string()}}));
                continue;
            }
        };
        let Some(id) = msg.get("id").cloned() else { continue }; // notification
        begin(&id);
        let method = msg["method"].as_str().unwrap_or("");
        let params = &msg["params"];
        let reply = |result: Value| send(&json!({"jsonrpc": "2.0", "id": id, "result": result}));
        match method {
            "initialize" => {
                script = params["clientInfo"]["name"] == json!("mcp_call");
                if !script {
                    server.addons.refresh(&own_names());
                }
                reply(json!({
                "protocolVersion": params["protocolVersion"].as_str().unwrap_or("2025-06-18"),
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "teardown-mcp", "version": env!("CARGO_PKG_VERSION")},
                "instructions": format!("{INSTRUCTIONS}{}", server.addons.instructions())
            }))
            }
            "ping" => reply(json!({})),
            "tools/list" => {
                server.addons.refresh(&own_names());
                let mut list = tools();
                if let Some(all) = list.as_array_mut() {
                    all.extend(server.addons.tools());
                }
                reply(json!({"tools": list}));
            }
            "tools/call" => {
                let name = params["name"].as_str().unwrap_or("");
                let empty = json!({});
                let args = if params["arguments"].is_object() { &params["arguments"] } else { &empty };
                let token = params["_meta"]["progressToken"].clone();
                let mut n = 0;
                let mut progress = |m: &str| {
                    if !token.is_null() {
                        n += 1;
                        send(&json!({"jsonrpc": "2.0", "method": "notifications/progress",
                                     "params": {"progressToken": token, "progress": n, "message": m}}));
                    }
                };
                match server.call(name, args, &mut progress) {
                    Ok(mut content) => {
                        if server.waiting > 0 && server.lease.is_some() && !script {
                            content.extend(text(format!("({} other session(s) wait for room on this PC: stop this test as soon as you are done with it.)", server.waiting)));
                        }
                        let open = server.addons.open().join(", ");
                        if server.waiting > 0 && !open.is_empty() && !script {
                            content.extend(text(format!("({} other session(s) wait for room on this PC: close what you have open in {open} as soon as you are done with it.)", server.waiting)));
                        }
                        reply(json!({"content": content, "isError": false}))
                    }
                    Err(e) => reply(json!({"content": [{"type": "text", "text": e}], "isError": true})),
                }
            }
            _ => send(&json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32601, "message": format!("method not found: {method}")}})),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{level_of, unreachable_host};

    #[test]
    fn level_from_arguments() {
        let v = |s: &str| s.split(' ').map(String::from).collect::<Vec<_>>();
        assert_eq!(level_of(&v("host --level-mod builtin-a --mods local-b --level /x.xml")), "builtin-a /x.xml");
        assert_eq!(level_of(&v("host --mods local-b")), "local-b");
        assert_eq!(level_of(&v("host")), "");
    }

    #[test]
    fn unreachable_host_rounds() {
        let base = "0002 INFO [NoTag|Network] Change state to CONNECTING\n0002 INFO [NoTag|Network] Connecting to host:  : 8000\n";
        let off = "0003 INFO [NoTag|Network] Change state to OFFLINE\n";
        let stuck = format!("{base}{off}{base}{off}{base}{off}");
        assert_eq!(unreachable_host(&stuck, 3).as_deref(), Some("Connecting to host:  : 8000"));
        assert_eq!(unreachable_host(&format!("{base}{off}{base}{off}"), 3), None);
        let joined = format!("{base}{off}{base}{off}{base}{off}0005 INFO [NoTag] Change state to ONLINE\n");
        assert_eq!(unreachable_host(&joined, 3), None);
    }
}
