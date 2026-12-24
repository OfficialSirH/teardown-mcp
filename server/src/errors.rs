//! What the game's logs say went wrong since a moment (a reload, a test start), and the mod
//! checker (tools/check_mod.py) that explains it.

use regex::Regex;
use serde_json::Value;
use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// How far each log file had been written at a moment.
#[derive(Default, Clone)]
pub struct Mark(HashMap<String, u64>);

impl Mark {
    pub fn now(log_dir: &Path) -> Mark {
        let mut m = Mark::default();
        // Every log*.txt: the game's, each test window's (log_0, log_1, ...; log_d1, ... under a
        // dedicated server).
        let names = std::fs::read_dir(log_dir)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with("log") && n.ends_with(".txt"));
        for f in names {
            // An open file's size, not the directory's (which lags for a file being written).
            let len = std::fs::File::open(log_dir.join(&f)).and_then(|f| f.metadata()).map(|m| m.len()).unwrap_or(0);
            m.0.insert(f, len);
        }
        m
    }

    /// This file is about to be started anew (a test window is being started).
    pub fn restart(&mut self, file: &str) {
        self.0.insert(file.into(), 0);
    }

    /// The text a log gained since the mark; all of it if it is shorter than then (started anew).
    fn gained(&self, log_dir: &Path, file: &str) -> String {
        let bytes = std::fs::read(log_dir.join(file)).unwrap_or_default();
        let from = self.0.get(file).copied().unwrap_or(0) as usize;
        let from = if from > bytes.len() { 0 } else { from };
        String::from_utf8_lossy(&bytes[from..]).into_owned()
    }
}

/// The bridge's replies in the multiplayer test: failed LoadSound calls on <bridge
/// folder>/mcps_..., mcpr_..., mcpp_..., mcpi_... (mod/main.lua), hundreds a minute.
pub fn is_bridge_line(l: &str) -> bool {
    l.contains("Couldn't find sound") && ["/mcps_", "/mcpr_", "/mcpp_", "/mcpi_"].iter().any(|p| l.contains(p))
}

/// A call the engine refused: it stopped that half of the script.
#[derive(Debug, PartialEq)]
pub struct WrongSide {
    pub file: String,
    pub line: u64,
    pub func: String,
    pub side: String,
    pub count: usize,
}

#[derive(Debug, Default)]
pub struct Found {
    pub wrong_side: Vec<WrongSide>,
    /// Lines about scripts (not found, include missing, switched off, erring), with counts.
    pub scripts: Vec<(String, usize)>,
    /// Other ERROR lines (missing sounds, vox files, ...), with counts.
    pub other: Vec<(String, usize)>,
}

fn add(list: &mut Vec<(String, usize)>, s: String) {
    match list.iter_mut().find(|x| x.0 == s) {
        Some(x) => x.1 += 1,
        None => list.push((s, 1)),
    }
}

pub fn scan(text: &str) -> Found {
    let line_re = Regex::new(r"^\d+ [\d:.]+ (ERROR|WARNING) \S+ (?:\[[^\]]*\] ?)?(.*)$").unwrap();
    let side_re = Regex::new(r"^(?:(.+):(\d+): )?(\w+) is not available in (client|server) script").unwrap();
    let mut out = Found::default();
    for l in text.lines() {
        if is_bridge_line(l) {
            continue;
        }
        let Some(c) = line_re.captures(l) else { continue };
        let (level, msg) = (&c[1], c[2].trim());
        if let Some(s) = side_re.captures(msg) {
            let w = WrongSide {
                file: s.get(1).map(|m| m.as_str().to_string()).unwrap_or_default(),
                line: s.get(2).and_then(|m| m.as_str().parse().ok()).unwrap_or(0),
                func: s[3].to_string(),
                side: s[4].to_string(),
                count: 1,
            };
            match out.wrong_side.iter_mut().find(|x| (&x.file, x.line, &x.func, &x.side) == (&w.file, w.line, &w.func, &w.side)) {
                Some(x) => x.count += 1,
                None => out.wrong_side.push(w),
            }
        } else if msg == "Script not found:" || msg.ends_with("Invalid DDS file") && msg.contains("data/env/ ") {
            // logged in every session, by the game's own files
        } else if msg.contains("env/CGSkies_0061_8k.dds") {
            // a joined client looks for the default sky in a folder named like the level
        } else if msg.ends_with(".lua") && level == "WARNING" && !msg.contains(": ") {
            add(&mut out.scripts, format!("Lua error (or a callback set to nil; the message shows only on screen) in {msg}"));
        } else if msg.contains(".lua") {
            // "Script not found: x" comes just before "Error loading include: x from: y".
            add(&mut out.scripts, msg.to_string());
        } else if level == "ERROR" {
            add(&mut out.other, msg.to_string());
        }
    }
    let includes: Vec<String> = out.scripts.iter().filter_map(|(s, _)| s.strip_prefix("Error loading include: ").map(String::from)).collect();
    out.scripts.retain(|(s, _)| match s.strip_prefix("Script not found: ") {
        Some(p) => !includes.iter().any(|i| i.starts_with(&format!("{p} from: "))),
        None => true,
    });
    out
}

/// "a/b/../c" -> "a/c" (the game's paths keep the dots, and links must not be resolved).
fn tidy(p: &str) -> String {
    let mut out: Vec<&str> = Vec::new();
    let p = p.replace('\\', "/");
    for part in p.split('/') {
        match part {
            "." => {}
            ".." if out.last().is_some_and(|x| *x != "..") => {
                out.pop();
            }
            _ => out.push(part),
        }
    }
    out.join("/")
}

/// The chunk name Lua gives a script, cut to its end when long: `[string "...ound/script/x.lua"]`.
/// Returns the end of the path and whether it was cut.
fn chunk_path(name: &str) -> (String, bool) {
    let inner = name.strip_prefix("[string \"").and_then(|s| s.strip_suffix("\"]")).unwrap_or(name);
    match inner.strip_prefix("...") {
        Some(end) => (end.replace('\\', "/"), true),
        None => (inner.replace('\\', "/"), false),
    }
}

/// The folders of the mods a log names (".../mods/<name>/...", ".../content/1167630/<id>/...").
fn mods_in(text: &str) -> Vec<PathBuf> {
    let re = Regex::new(r#"[A-Za-z]:/[^"\r\n]*?/(?:mods|1167630)/[^/"\r\n]+/[^"\r\n]*"#).unwrap();
    let root = Regex::new(r"^.*?/(?:mods|1167630)/[^/]+").unwrap();
    let mut out: Vec<PathBuf> = Vec::new();
    for m in re.find_iter(text).filter(|m| !m.as_str().contains("/mcp-bridge/mcp")) {
        if let Some(r) = root.find(&tidy(m.as_str())) {
            let r = PathBuf::from(r.as_str());
            if !out.contains(&r) {
                out.push(r);
            }
        }
    }
    out
}

/// The scripts under `dir` whose path ends like this.
fn ending_with(dir: &Path, end: &str, depth: usize, out: &mut Vec<String>) {
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let p = e.path();
        if p.is_dir() {
            if depth < 12 && e.file_name() != ".git" {
                ending_with(&p, end, depth + 1, out);
            }
        } else {
            let s = p.to_string_lossy().replace('\\', "/");
            if s.ends_with(end) {
                out.push(s);
            }
        }
    }
}

/// The full path of a script named in a log line, when exactly one script of the log's mods fits.
fn full_path(name: &str, mods: &[PathBuf]) -> Option<String> {
    let (path, cut) = chunk_path(name);
    if !cut {
        return Some(tidy(&path));
    }
    let mut hits = Vec::new();
    for m in mods {
        ending_with(m, &path, 0, &mut hits);
    }
    hits.dedup();
    (hits.len() == 1).then(|| hits.remove(0))
}

/// A script's mod folder (the nearest one up with an info.txt) and its path inside it.
fn mod_root(file: &str) -> Option<(PathBuf, String)> {
    let file = tidy(file);
    let path = Path::new(&file);
    let root = path.ancestors().skip(1).find(|d| d.join("info.txt").is_file())?;
    let rel = path.strip_prefix(root).ok()?.to_string_lossy().replace('\\', "/");
    Some((root.to_path_buf(), rel))
}

/// How each wrong-side call is reached, by tools/check_mod.py: (log file path, line) -> "server.tick > f".
fn chains(calls: &[&WrongSide], progress: &mut dyn FnMut(&str)) -> HashMap<(String, u64), String> {
    let mut by_root: HashMap<PathBuf, Vec<(&WrongSide, String)>> = HashMap::new();
    for w in calls {
        if let Some((root, rel)) = mod_root(&w.file) {
            by_root.entry(root).or_default().push((w, rel));
        }
    }
    let mut out = HashMap::new();
    for (root, ws) in by_root {
        let json = std::env::temp_dir().join(format!("teardown_mcp_check_{}.json", std::process::id()));
        let args = vec![
            root.to_string_lossy().into_owned(),
            "--only".into(),
            "wrong-side,wrong-side-flag".into(),
            "--max".into(),
            "1".into(),
            "--json".into(),
            json.to_string_lossy().into_owned(),
        ];
        if run_checker(&args, Duration::from_secs(60), progress).is_ok() {
            let data: Value = std::fs::read_to_string(&json).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or(Value::Null);
            for f in data["findings"].as_array().into_iter().flatten() {
                for (w, rel) in &ws {
                    let same = f["file"].as_str().is_some_and(|x| x.eq_ignore_ascii_case(rel)) && f["line"].as_u64() == Some(w.line)
                        && f["message"].as_str().is_some_and(|m| m.starts_with(&w.func));
                    if same {
                        out.insert((w.file.clone(), w.line), f["via"].as_str().unwrap_or("").to_string());
                    }
                }
            }
        }
        let _ = std::fs::remove_file(&json);
    }
    out
}

/// The report for some logs: (label, file name). Empty when nothing was logged.
pub fn report(log_dir: &Path, files: &[(&str, &str)], mark: &Mark, progress: &mut dyn FnMut(&str)) -> String {
    const MAX_SCRIPT: usize = 25;
    const MAX_OTHER: usize = 10;
    let mut found: Vec<(&str, &str, Found)> = files.iter().map(|(label, f)| (*label, *f, scan(&mark.gained(log_dir, f)))).collect();
    for (_, file, f) in &mut found {
        if !f.wrong_side.is_empty() {
            let mods = mods_in(&String::from_utf8_lossy(&std::fs::read(log_dir.join(*file)).unwrap_or_default()));
            for w in &mut f.wrong_side {
                w.file = full_path(&w.file, &mods).unwrap_or_else(|| w.file.clone());
            }
        }
    }
    let calls: Vec<&WrongSide> = found.iter().flat_map(|x| &x.2.wrong_side).collect();
    let via = if calls.is_empty() { HashMap::new() } else { chains(&calls, progress) };
    let times = |n: usize| if n > 1 { format!("  (x{n})") } else { String::new() };
    let mut out = String::new();
    for (label, file, f) in &found {
        let mut part = String::new();
        for w in &f.wrong_side {
            let at = if w.file.is_empty() { "(no path)".to_string() } else { format!("{}:{}", tidy(&w.file), w.line) };
            let chain = via.get(&(w.file.clone(), w.line)).map(|c| format!("\n      reached by {c}")).unwrap_or_default();
            part.push_str(&format!(
                "  WRONG SIDE {at}  {} called in {} code: that half of the script has stopped until the level reloads{}{chain}\n",
                w.func, w.side, times(w.count)
            ));
        }
        for (s, n) in f.scripts.iter().take(MAX_SCRIPT) {
            part.push_str(&format!("  {s}{}\n", times(*n)));
        }
        if f.scripts.len() > MAX_SCRIPT {
            part.push_str(&format!("  ... {} more script lines\n", f.scripts.len() - MAX_SCRIPT));
        }
        for (s, n) in f.other.iter().take(MAX_OTHER) {
            part.push_str(&format!("  {s}{}\n", times(*n)));
        }
        if f.other.len() > MAX_OTHER {
            part.push_str(&format!("  ... {} more file errors (read_log level error)\n", f.other.len() - MAX_OTHER));
        }
        if !part.is_empty() {
            out.push_str(&format!("{label} ({file}):\n{part}"));
        }
    }
    out
}

/// tools/check_mod.py: TEARDOWN_MCP_TOOLS, else next to this program's repository.
fn checker_path() -> Option<PathBuf> {
    if let Some(d) = std::env::var_os("TEARDOWN_MCP_TOOLS").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(d).join("check_mod.py")).filter(|p| p.is_file());
    }
    let exe = std::env::current_exe().ok()?;
    exe.ancestors()
        .map(|d| d.join("tools").join("check_mod.py"))
        .find(|p| p.is_file())
        .or_else(|| Some(Path::new(env!("CARGO_MANIFEST_DIR")).parent()?.join("tools").join("check_mod.py")).filter(|p| p.is_file()))
}

/// Run the checker; Ok(its output) for exit codes 0 and 1 (1: it found errors).
pub fn run_checker(args: &[String], limit: Duration, progress: &mut dyn FnMut(&str)) -> Result<String, String> {
    let script = checker_path().ok_or("tools/check_mod.py not found (set TEARDOWN_MCP_TOOLS to the tools folder)")?;
    let own = std::env::var("TEARDOWN_PYTHON").ok().filter(|s| !s.is_empty());
    let names: Vec<String> = own.into_iter().chain(["python", "py", "python3"].map(String::from)).collect();
    let mut last = String::new();
    for python in &names {
        let mut cmd = Command::new(python);
        cmd.arg("-I").arg(&script).args(args).env("PYTHONIOENCODING", "utf-8");
        cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                last = format!("{python}: {e}");
                continue;
            }
        };
        let reader = |r: Option<Box<dyn Read + Send>>| {
            std::thread::spawn(move || {
                let mut b = Vec::new();
                if let Some(mut r) = r {
                    let _ = r.read_to_end(&mut b);
                }
                String::from_utf8_lossy(&b).replace("\r\n", "\n")
            })
        };
        let out = reader(child.stdout.take().map(|r| Box::new(r) as Box<dyn Read + Send>));
        let err = reader(child.stderr.take().map(|r| Box::new(r) as Box<dyn Read + Send>));
        let start = Instant::now();
        let mut note = start;
        let status = loop {
            match child.try_wait() {
                Ok(Some(s)) => break s,
                Ok(None) if start.elapsed() > limit => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(format!("the checker was still running after {} s and was stopped", limit.as_secs()));
                }
                Ok(None) => {}
                Err(e) => return Err(format!("the checker: {e}")),
            }
            if note.elapsed() > Duration::from_secs(5) {
                note = Instant::now();
                progress(&format!("checking the mod ({} s)", start.elapsed().as_secs()));
            }
            std::thread::sleep(Duration::from_millis(50));
        };
        let (out, err) = (out.join().unwrap_or_default(), err.join().unwrap_or_default());
        return match status.code() {
            Some(0) => Ok(out),
            Some(1) if err.is_empty() => Ok(out),
            // The Windows Store's "python" stand-in: try the next name.
            Some(9009) => {
                last = format!("{python} is not installed");
                continue;
            }
            c => Err(format!("the checker failed (exit {}): {}", c.unwrap_or(-1), err.trim())),
        };
    }
    Err(format!("no Python found to run tools/check_mod.py ({last}); set TEARDOWN_PYTHON"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scans_engine_lines() {
        let f = scan("6018 00:01:36.987602 ERROR f2e3 [NoTag|LocalMod] C:/x/getters.lua:300: GetCameraTransform is not available in server script\n\
            6019 00:01:37.000000 ERROR f2e3 [NoTag|LocalMod] C:/x/getters.lua:300: GetCameraTransform is not available in server script\n\
            0029 00:00:06.6 ERROR 6356 [NoTag|Loading] Script not found: \n\
            0029 00:00:06.6 ERROR 6356 [NoTag|Loading|LocalMod] Script not found: data/common.lua\n\
            0029 00:00:06.6 ERROR 6356 [NoTag|Loading|LocalMod] Error loading include: data/common.lua from: C:/x/bare.lua\n\
            0030 00:00:06.7 WARNING 6356 [NoTag|LocalMod] C:/x/Mors Longa/tmp_err.lua\n\
            0030 00:00:06.7 WARNING 6356 [NoTag|LocalMod] Single player script disabled: C:/x/main.lua\n\
            0031 00:00:06.8 ERROR 6356 [NoTag|LocalMod] Couldn't find sound bank C:/m/mcp-bridge/mcpr_12-3_1_1_1_7b.ogg\n\
            0031 00:00:06.8 ERROR 6356 [NoTag|LocalMod] Couldn't find sound bank C:/x/snd/a.ogg\n\
            0031 00:00:06.8 INFO 6356 [NoTag] Loading: data/bin/menu.bin\n");
        assert_eq!(f.wrong_side, vec![WrongSide { file: "C:/x/getters.lua".into(), line: 300, func: "GetCameraTransform".into(), side: "server".into(), count: 2 }]);
        let s: Vec<&str> = f.scripts.iter().map(|x| x.0.as_str()).collect();
        assert_eq!(s, vec![
            "Error loading include: data/common.lua from: C:/x/bare.lua",
            "Lua error (or a callback set to nil; the message shows only on screen) in C:/x/Mors Longa/tmp_err.lua",
            "Single player script disabled: C:/x/main.lua",
        ]);
        assert_eq!(f.other, vec![("Couldn't find sound bank C:/x/snd/a.ogg".to_string(), 1)]);
    }

    #[test]
    fn finds_cut_paths() {
        let f = scan("1 00:00:01.0 ERROR 1 [NoTag|LocalMod] [string \"...mp_err/cwrong.lua\"]:2: SetPlayerVelocity is not available in client script");
        assert_eq!((f.wrong_side[0].file.as_str(), f.wrong_side[0].line), ("[string \"...mp_err/cwrong.lua\"]", 2));
        let dir = std::env::temp_dir().join(format!("tdmcp_mods_{}", std::process::id()));
        let m = dir.join("mods").join("My Mod");
        std::fs::create_dir_all(m.join("tmp_err")).unwrap();
        std::fs::write(m.join("tmp_err").join("cwrong.lua"), "").unwrap();
        let d = dir.to_string_lossy().replace('\\', "/");
        let mods = mods_in(&format!("1 INFO Loading: {d}/mods/My Mod/main.xml ()
from: {d}/mods/mcp-bridge/../My Mod/a.lua
"));
        assert_eq!(mods, vec![PathBuf::from(format!("{d}/mods/My Mod"))]);
        assert_eq!(full_path(&f.wrong_side[0].file, &mods), Some(format!("{d}/mods/My Mod/tmp_err/cwrong.lua")));
        assert_eq!(full_path("[string \"...nope.lua\"]", &mods), None);
        assert_eq!(full_path("C:/x/a.lua", &mods), Some("C:/x/a.lua".into()));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn tidies_paths() {
        assert_eq!(tidy("C:/m/mcp-bridge/../play/./s/x.lua"), "C:/m/play/s/x.lua");
        assert_eq!(tidy("../../a.lua"), "../../a.lua");
    }

    #[test]
    fn mark_handles_a_new_log() {
        let dir = std::env::temp_dir().join(format!("tdmcp_mark_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("log_0.txt"), "aaaaaaaaaa\n").unwrap();
        let m = Mark::now(&dir);
        std::fs::write(dir.join("log_0.txt"), "aaaaaaaaaa\nnew\n").unwrap();
        assert_eq!(m.gained(&dir, "log_0.txt"), "new\n");
        std::fs::write(dir.join("log_0.txt"), "b\n").unwrap();
        assert_eq!(m.gained(&dir, "log_0.txt"), "b\n");
        assert_eq!(m.gained(&dir, "log_1.txt"), "");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
