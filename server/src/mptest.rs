//! Start and stop Teardown's local multiplayer test: two `teardown_modtest.exe` windows
//! (host + client), the same way the game's mod manager launches them:
//!
//!   teardown_modtest.exe -half_screen 1 -mod_test_host "<mod id>" "<level xml>" "<layers>"
//!                        "<game mode id>" "<global mod ids, space-separated, one argument>"
//!                        -logfile <appdata>/log_0.txt
//!   teardown_modtest.exe -half_screen 2 -mod_test_client -logfile <appdata>/log_1.txt

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

const EXE: &str = "teardown_modtest.exe";
const STEAM_APP_ID: &str = "1167630";

pub struct Launch {
    pub mod_id: String,
    pub level: String,
    /// Level layers to enable ("" = none), as the mod manager passes for a content game mode.
    pub layers: String,
    /// Game mode id "<mod id>.<Name from gamemodes.txt>" ("" = none).
    pub game_mode: String,
    pub global_mods: Vec<String>,
    /// Also start the client window (false: the host plays alone, still a multiplayer session).
    pub client: bool,
}

/// Mod id the way the game derives it from a folder name: lower case, anything that is
/// not a letter or digit becomes '-'.
pub fn slug(folder: &str) -> String {
    folder
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '-' })
        .collect()
}

fn fwd(p: &Path) -> String {
    p.to_string_lossy().replace('\\', "/")
}

/// Ids the game knows, from its mods.xml.
fn known_ids(appdata: &Path) -> Vec<String> {
    let text = std::fs::read_to_string(appdata.join("mods.xml")).unwrap_or_default();
    text.split("<mod id=\"").skip(1).filter_map(|s| s.split('"').next()).map(str::to_string).collect()
}

/// Folder of a mod id: local mods, built-in mods, Workshop mods.
fn mod_folder(id: &str, game_dir: &Path, local_mods: &Path) -> Option<PathBuf> {
    let find = |dir: &Path, want: &str| -> Option<PathBuf> {
        std::fs::read_dir(dir).ok()?.flatten().map(|e| e.path()).find(|p| {
            let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            // The game sometimes appends a digit to the id (seen: "...--release-0").
            p.is_dir() && want.starts_with(&slug(&name)) && want.len() <= slug(&name).len() + 1
        })
    };
    if let Some(rest) = id.strip_prefix("local-") {
        find(local_mods, rest)
    } else if let Some(rest) = id.strip_prefix("builtin-") {
        find(&game_dir.join("mods"), rest)
    } else if let Some(rest) = id.strip_prefix("dlc-") {
        // The DLCs and expansions: `dlc-rally` is `expansions/rally`, the others `dlcs/<name>`.
        ["dlcs", "expansions"].iter().map(|d| game_dir.join(d).join(rest)).find(|p| p.is_dir())
    } else if let Some(rest) = id.strip_prefix("steam-") {
        // <library>/steamapps/common/Teardown -> <library>/steamapps/workshop/content/<app>/<id>
        let p = game_dir.parent()?.parent()?.join("workshop").join("content").join(STEAM_APP_ID).join(rest);
        p.is_dir().then_some(p)
    } else {
        None
    }
}

/// A game mode's `layers` from its mod's gamemodes.txt, as the mod manager looks them up
/// before it starts a test (`gamemodes.<id>.layers`). `mode` is "<mod id>.<key>"; the key is
/// matched the way the game makes registry keys: section name in lower case, other characters
/// as '-' ("MCP probe" and "mcp-probe" both match `[MCP probe]`). Ok(None): a global mode
/// (no `layers`). Err: the mod or the mode was not found.
pub fn mode_layers(mode: &str, game_dir: &Path, local_mods: &Path) -> Result<Option<String>, String> {
    let (mod_id, key) = mode
        .split_once('.')
        .ok_or_else(|| format!("game_mode \"{mode}\" must look like \"<mod id>.<mode>\""))?;
    let folder = mod_folder(mod_id, game_dir, local_mods)
        .ok_or_else(|| format!("cannot find the folder of mod {mod_id} (from game_mode \"{mode}\")"))?;
    let text = std::fs::read_to_string(folder.join("gamemodes.txt"))
        .map_err(|e| format!("{}: {e}", folder.join("gamemodes.txt").display()))?;
    let want = slug(key);
    let mut names = Vec::new();
    let mut current: Option<String> = None;
    let mut layers: Option<String> = None;
    let mut found = false;
    for line in text.lines() {
        let line = line.trim();
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            if found {
                break;
            }
            names.push(name.to_string());
            found = slug(name) == want;
            current = Some(name.to_string());
            continue;
        }
        if found && current.is_some() {
            if let Some((k, v)) = line.split_once('=') {
                if k.trim() == "layers" {
                    let v = v.trim();
                    layers = (!v.is_empty()).then(|| v.to_string());
                }
            }
        }
    }
    if !found {
        return Err(format!(
            "mod {mod_id} has no game mode \"{key}\" in its gamemodes.txt; it has: {}",
            names.iter().map(|n| format!("{mod_id}.{}", slug(n))).collect::<Vec<_>>().join(", ")
        ));
    }
    Ok(layers)
}

/// Turn what the caller gave (a mod id, or a folder name under the local mods folder) into
/// the id and level file to start.
pub fn resolve(
    mod_arg: &str,
    level: Option<&str>,
    game_dir: &Path,
    local_mods: &Path,
    appdata: &Path,
) -> Result<(String, String), String> {
    let ids = known_ids(appdata);
    let id = if ids.iter().any(|i| i == mod_arg) {
        mod_arg.to_string()
    } else {
        let want = format!("local-{}", slug(mod_arg));
        match ids.iter().find(|i| **i == want).or_else(|| {
            ids.iter().find(|i| i.starts_with(&want) && i.len() == want.len() + 1)
        }) {
            Some(i) => i.clone(),
            // Not in mods.xml yet (the main game has not seen it), but the folder is there.
            None if mod_folder(&want, game_dir, local_mods).is_some() => want.clone(),
            None if mod_folder(mod_arg, game_dir, local_mods).is_some() => mod_arg.to_string(),
            None => {
                let mut local: Vec<&String> = ids.iter().filter(|i| i.starts_with("local-")).collect();
                local.sort();
                return Err(format!(
                    "no mod \"{mod_arg}\" known to the game. Give a mod id (local-..., steam-<workshop id>, builtin-...) or a folder name in {}. Local mods: {:?}",
                    local_mods.display(),
                    local
                ));
            }
        }
    };
    let level = match level {
        Some(l) if Path::new(l).is_absolute() => fwd(Path::new(l)),
        other => {
            let folder = mod_folder(&id, game_dir, local_mods)
                .ok_or_else(|| format!("cannot find the folder of mod {id}; pass `level` as a full path"))?;
            fwd(&folder.join(other.unwrap_or("main.xml")))
        }
    };
    // A DLC map ships no level XML, only the mission's scene stream `bin/<mission>.bin` next to where the XML
    // would be; the game takes the mission id from the level file's name and loads that stream.
    if !Path::new(&level).is_file() && !mission_bin(Path::new(&level)).is_file() {
        return Err(format!("level file not found: {level}"));
    }
    Ok((id, level))
}

/// Where a level's mission stream would be: `<folder of the level>/bin/<level file name without .xml>.bin`.
fn mission_bin(level: &Path) -> PathBuf {
    let stem = level.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    level.parent().unwrap_or(Path::new(".")).join("bin").join(format!("{stem}.bin"))
}

/// The folder of a mod given as `resolve` takes it (id or local folder name), level or not.
pub fn find_folder(mod_arg: &str, game_dir: &Path, local_mods: &Path, appdata: &Path) -> Option<PathBuf> {
    let ids = known_ids(appdata);
    let want = format!("local-{}", slug(mod_arg));
    let known = ids.iter().find(|i| **i == mod_arg || **i == want);
    known
        .and_then(|i| mod_folder(i, game_dir, local_mods))
        .or_else(|| mod_folder(&want, game_dir, local_mods))
        .or_else(|| mod_folder(mod_arg, game_dir, local_mods))
}

/// Process ids of every running process with this image name (`tasklist`, CSV rows
/// `"name","pid",...`; no match prints an INFO line instead).
fn pids(image: &str) -> Vec<u32> {
    let Ok(o) = Command::new("tasklist")
        .args(["/FI", &format!("IMAGENAME eq {image}"), "/NH", "/FO", "CSV"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
    else {
        return Vec::new();
    };
    parse_tasklist(&String::from_utf8_lossy(&o.stdout), image)
}

fn parse_tasklist(out: &str, image: &str) -> Vec<u32> {
    out.lines()
        .filter_map(|l| {
            let mut f = l.trim().trim_matches('"').split("\",\"");
            let name = f.next()?;
            if !name.eq_ignore_ascii_case(image) {
                return None;
            }
            f.next()?.parse().ok()
        })
        .collect()
}

/// Seen 2026-12-08: with Steam closed the test exe asks Steam to launch the app and exits (the
/// call reported the windows closing after ~2 s); Steam then came up and started the normal
/// game next to the following test host. The server never starts Steam itself.
pub fn require_steam() -> Result<(), String> {
    if pids("steam.exe").is_empty() {
        return Err("Steam is not running: ask the user to start Steam first. Nothing was started or closed. (Starting the test without Steam makes Steam start up and open the normal game next to the test window.)".into());
    }
    Ok(())
}

/// The normal game's processes (`teardown.exe`), to notice one that Steam started next to a
/// test window.
pub fn main_game_pids() -> Vec<u32> {
    pids("teardown.exe")
}

/// A note for the tool's answer when a normal game process appeared since `before`; empty
/// otherwise. The process is left alone: it may be the user's own.
pub fn new_main_game_note(before: &[u32]) -> String {
    let new: Vec<u32> = main_game_pids().into_iter().filter(|p| !before.contains(p)).collect();
    if new.is_empty() {
        return String::new();
    }
    format!(
        "\nNote: the normal game (teardown.exe, pid {new:?}) started during this call, probably launched by Steam next to the test window. It was left open; tell the user (close it in its window, not by image name)."
    )
}

#[cfg(windows)]
pub fn keep_stdio_private() {
    // A started game inherits every inheritable handle of ours, including the pipes an MCP
    // client talks to us through; the client would then wait on the game for end-of-output.
    #[link(name = "kernel32")]
    extern "system" {
        fn GetStdHandle(which: u32) -> *mut std::ffi::c_void;
        fn SetHandleInformation(handle: *mut std::ffi::c_void, mask: u32, flags: u32) -> i32;
    }
    for which in [-10i32 as u32, -11i32 as u32, -12i32 as u32] {
        unsafe {
            let h = GetStdHandle(which);
            if !h.is_null() {
                SetHandleInformation(h, 1, 0); // HANDLE_FLAG_INHERIT off
            }
        }
    }
}

#[cfg(not(windows))]
pub fn keep_stdio_private() {}

/// This server's lease: its slot (which log files are its own) and whether it runs alone.
static SLOT: AtomicUsize = AtomicUsize::new(1);
static EXCLUSIVE: AtomicBool = AtomicBool::new(false);

pub fn set_slot(slot: usize, exclusive: bool) {
    SLOT.store(slot, Ordering::SeqCst);
    EXCLUSIVE.store(exclusive, Ordering::SeqCst);
}

/// A log file's name in slot `slot`: slot 1 has the plain names (log_0.txt, log_d1.txt,
/// log_dedicated_host.txt), the others log_s2_0.txt, log_s2_d1.txt, ...
fn in_slot(slot: usize, plain: &str) -> String {
    match plain.strip_prefix("log_") {
        Some(rest) if slot > 1 => format!("log_s{slot}_{rest}"),
        _ => plain.to_string(),
    }
}

/// The file of this server's own test for a plain log name (read_log's `file`); names that are
/// not a test's stay as they are.
pub fn own_log(name: &str) -> String {
    let test = name.strip_prefix("log_").and_then(|r| r.strip_suffix(".txt")).is_some_and(|r| {
        r == "dedicated_host" || (!r.is_empty() && r.strip_prefix('d').unwrap_or(r).chars().all(|c| c.is_ascii_digit()))
    });
    if test { in_slot(SLOT.load(Ordering::SeqCst), name) } else { name.to_string() }
}

/// Does a log file belong to the test in slot `slot`?
pub fn log_in_slot(name: &str, slot: usize) -> bool {
    match name.strip_prefix("log_s").and_then(|r| r.split_once('_')).and_then(|(n, _)| n.parse::<usize>().ok()) {
        Some(n) => n == slot,
        None => slot == 1 && name != "log.txt",
    }
}

/// Tests give way to what the user does on the PC, unless one was asked to run alone (to be
/// measured).
#[cfg(windows)]
fn priority(c: &mut Command) {
    use std::os::windows::process::CommandExt;
    if !EXCLUSIVE.load(Ordering::SeqCst) {
        c.creation_flags(0x4000); // BELOW_NORMAL_PRIORITY_CLASS
    }
}

#[cfg(not(windows))]
fn priority(_c: &mut Command) {}

/// Start the test exe; returns its process id.
fn spawn_exe(game_dir: &Path, args: Vec<String>) -> Result<u32, String> {
    keep_stdio_private();
    let exe = game_dir.join(EXE);
    if !exe.is_file() {
        return Err(format!("{} not found (set TEARDOWN_DIR to the game folder)", exe.display()));
    }
    require_steam()?;
    let mut c = Command::new(&exe);
    priority(&mut c);
    c.args(&args)
        .current_dir(game_dir)
        // Started outside Steam's own launch, the game needs to be told which app it is.
        .env("SteamAppId", STEAM_APP_ID)
        .env("SteamGameId", STEAM_APP_ID)
        // Never let the game write into our stdout: that is the MCP channel.
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(|c| c.id())
        .map_err(|e| format!("cannot start {}: {e}", exe.display()))
}

/// The log file of the test's client number `n` (1, 2, ...): `log_<n>.txt`.
pub fn client_log(n: usize) -> String {
    own_log(&format!("log_{n}.txt"))
}

/// The log file of the game's own test host.
pub fn host_log() -> String {
    own_log("log_0.txt")
}

/// Where a window goes: a quarter of the screen (1..4), or its half when the test has the
/// screen to itself.
fn place(quarter: Option<usize>, half: &str) -> [String; 2] {
    match quarter {
        Some(q) => ["-quarter_screen".into(), q.to_string()],
        None => ["-half_screen".into(), half.into()],
    }
}

/// One client window, to join a host that is already running (a late join). `n` numbers the
/// client and picks its log file; every client is named "Client1" in the game and its window
/// titled "TD - Client1" (measured 2026-12-09), so only the process id tells them apart.
/// Returns the client's process id.
pub fn start_client(game_dir: &Path, appdata: &Path, n: usize, quarter: Option<usize>) -> Result<u32, String> {
    let log = appdata.join(client_log(n));
    let _ = std::fs::remove_file(&log);
    let mut args = place(quarter, "2").to_vec();
    args.extend(["-mod_test_client".into(), "-logfile".into(), fwd(&log)]);
    spawn_exe(game_dir, args)
}

/// A dedicated-server test's client number `n`: its log file.
pub fn dedicated_client_log(n: usize) -> String {
    own_log(&format!("log_d{n}.txt"))
}

/// A test client for a dedicated-server host: the broker's router takes it to its test's host.
/// The window is put in a quarter of the screen (1..4) and titled "TD - Client<member>" by the
/// game.
pub fn start_dedicated_client(game_dir: &Path, appdata: &Path, n: usize, quarter: Option<usize>) -> Result<u32, String> {
    let quarter = quarter.unwrap_or((n - 1) % 4 + 1).to_string();
    spawn_exe(
        game_dir,
        ["-quarter_screen", &quarter, "-mod_test_client", "-logfile", &fwd(&appdata.join(dedicated_client_log(n)))]
            .iter()
            .map(|s| s.to_string())
            .collect(),
    )
}

/// Start a dedicated-server host program (`exe` with `args`, in `cwd`), its output (stdout and
/// stderr) going to `log`.
pub fn start_dedicated_host(exe: &Path, args: &[String], cwd: &Path, log: &Path) -> Result<std::process::Child, String> {
    keep_stdio_private();
    let out = std::fs::File::create(log).map_err(|e| format!("cannot create {}: {e}", log.display()))?;
    let err = out.try_clone().map_err(|e| e.to_string())?;
    let mut c = Command::new(exe);
    priority(&mut c);
    c.args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::from(out))
        .stderr(Stdio::from(err))
        .spawn()
        .map_err(|e| format!("cannot start {}: {e}", exe.display()))
}

/// Close one test window's process (the client, to make a player leave).
pub fn kill_pid(pid: u32) {
    let _ = Command::new("taskkill")
        .args(["/PID", &pid.to_string(), "/F"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

/// Start the host window; returns its process id. `quarter`: as `place`.
pub fn start_host(l: &Launch, game_dir: &Path, appdata: &Path, quarter: Option<usize>) -> Result<u32, String> {
    // Alone, the host gets a normal window instead of the left half of the screen.
    let mut host: Vec<String> = Vec::new();
    if l.client || quarter.is_some() {
        host.extend(place(quarter, "1"));
    }
    // An old log would hold the last game's lines, its bridge's address among them.
    let log = appdata.join(host_log());
    let _ = std::fs::remove_file(&log);
    // The two slots after the level take what the mod manager's Command("mods.testplay", n,
    // mod, layers, gameModeId) passes: layers, then the game mode.
    host.extend(["-mod_test_host", &l.mod_id, &l.level, &l.layers, &l.game_mode].iter().map(|s| s.to_string()));
    // All global mods go in ONE argument, separated by spaces, as the game's own launcher
    // passes them ("local-mcp-bridge builtin-mpclassics"). As separate arguments the host
    // takes only the first and drops the rest (a global game mode then never starts). The
    // host's "Args:" log line joins arguments with spaces and hides the difference.
    host.push(l.global_mods.join(" "));
    host.push("-logfile".into());
    host.push(fwd(&log));
    spawn_exe(game_dir, host)
}

#[cfg(test)]
mod tests {
    use super::{in_slot, log_in_slot, parse_tasklist};

    #[test]
    fn logs_by_slot() {
        assert_eq!(in_slot(1, "log_0.txt"), "log_0.txt");
        assert_eq!(in_slot(3, "log_d1.txt"), "log_s3_d1.txt");
        assert!(log_in_slot("log_s2_0.txt", 2) && !log_in_slot("log_s2_0.txt", 1) && !log_in_slot("log_0.txt", 2));
        assert!(log_in_slot("log_0.txt", 1) && !log_in_slot("log.txt", 1));
    }

    #[test]
    fn tasklist_rows() {
        let out = "\r\n\"steam.exe\",\"17632\",\"Console\",\"1\",\"142.380 K\"\r\n\"Steam.exe\",\"9\",\"Console\",\"1\",\"1 K\"\r\n";
        assert_eq!(parse_tasklist(out, "steam.exe"), vec![17632, 9]);
        assert!(parse_tasklist("INFO: No tasks are running which match the specified criteria.\r\n", "steam.exe").is_empty());
        assert!(parse_tasklist(out, "teardown.exe").is_empty());
    }
}
