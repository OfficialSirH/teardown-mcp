//! The program's own file: a new build can take its place while this one runs.
//!
//! Windows lets nobody write or delete the file of a running program, and every session of an MCP
//! client keeps a server running, so `cargo build` could put a new build in place only once all of
//! them, the broker and the input helper had ended. But a running program's file may get a second
//! name, and another file may then take the first one. So each of the three soon gives its own file
//! the name `teardown-mcp.running-<pid>.exe` and puts a copy where it was. A build replaces the copy,
//! and what is started from then on, by a client that reconnects too, is the new build. The next
//! program that starts deletes the files of those that have ended.
//!
//! cargo writes a new build to `deps\teardown_mcp.exe` and then makes the program's file a hard
//! link to it, one file with two names. So that one gets a copy in its place too.
//!
//! Measured on Windows 11 (10.0.26300), 2026-12-24. Wine 9 refuses to put a file in the place of a
//! running program's, so the test below fails there.

use std::io;
use std::path::Path;
use std::time::Duration;

/// Scripts start a server for a single call (tools/mcp_call.py): one that ends sooner than this
/// leaves its file as it is.
const SETTLED: Duration = Duration::from_secs(2);

/// Between the program's name and the process id in the name of a running program's file.
const RUNNING: &str = ".running-";

/// When this program was built (its file's time), as it was when it started: later there may be a
/// newer one at its path. A newer server replaces an idle older broker or input helper.
pub fn build() -> u64 {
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

/// For the start of the program: soon a new build can take its file's place.
pub fn make_room_soon() {
    build();
    std::thread::spawn(|| {
        std::thread::sleep(SETTLED);
        if let Err(e) = make_room() {
            eprintln!("teardown-mcp: a new build cannot take the place of this program's file while it runs: {e}");
        }
    });
}

fn make_room() -> io::Result<()> {
    let exe = std::env::current_exe()?;
    let (Some(dir), Some(name)) = (exe.parent(), exe.file_stem().and_then(|s| s.to_str())) else {
        return Err(io::Error::other("its path has no folder or name"));
    };
    clean_up(dir, name);
    let mine = |end: &str| dir.join(format!("{name}{RUNNING}{}{end}", std::process::id()));
    if in_use(&exe) {
        step_aside(&exe, &mine(".exe"), &mine(".new"))?;
    }
    let cargos = dir.join("deps").join(concat!(env!("CARGO_CRATE_NAME"), ".exe"));
    if in_use(&cargos) {
        let aside = mine(".deps.exe");
        step_aside(&cargos, &aside, &mine(".new"))?;
        // The same file as above has a name already; Windows keeps one that has only this.
        let _ = std::fs::remove_file(aside);
    }
    Ok(())
}

/// Is there a file that nobody can write, as it is a running program's?
fn in_use(path: &Path) -> bool {
    path.is_file() && std::fs::OpenOptions::new().write(true).open(path).is_err()
}

/// Give the file at `path` the name `aside` and put a copy of it, made as `copy`, in its place.
fn step_aside(path: &Path, aside: &Path, copy: &Path) -> io::Result<()> {
    std::fs::copy(path, copy)?;
    let done = std::fs::hard_link(path, aside).and_then(|()| replace(path, copy));
    if done.is_err() {
        let _ = std::fs::remove_file(copy);
    }
    done
}

/// Put `copy` in the place of the file at `path`, unless a build has come in since it was made.
fn replace(path: &Path, copy: &Path) -> io::Result<()> {
    let which = |p: &Path| std::fs::metadata(p).and_then(|m| Ok((m.len(), m.modified()?)));
    if which(path)? == which(copy)? { std::fs::rename(copy, path) } else { std::fs::remove_file(copy) }
}

/// Delete the files that programs which have ended ran from.
fn clean_up(dir: &Path, name: &str) {
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let file = e.file_name();
        let pid = file.to_str().and_then(|f| f.strip_prefix(name)?.strip_prefix(RUNNING)?.split('.').next()?.parse::<u32>().ok());
        // This process has none yet: one with its number is an earlier one's.
        if pid.is_some_and(|p| p == std::process::id() || crate::diag::running_since(p).is_none()) {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::path::PathBuf;
    use std::process::{Child, Command, Stdio};

    const RUN: &str = "TEARDOWN_MCP_TEST_OWN_EXE";

    /// Not a test: the running program of the test below.
    #[test]
    fn runs_from_its_file() {
        if std::env::var_os(RUN).is_none() {
            return;
        }
        println!("\nroom: {:?}", make_room());
        let _ = io::stdin().read_line(&mut String::new());
    }

    /// Start the program at `exe`; its line about the room it made.
    fn start(exe: &Path) -> (Child, String) {
        let mut child = Command::new(exe)
            .args(["--exact", "own_exe::tests::runs_from_its_file", "--nocapture"])
            .env(RUN, "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut lines = BufReader::new(child.stdout.take().unwrap()).lines().map_while(Result::ok);
        let line = lines.find(|l| l.starts_with("room: ")).unwrap_or_default();
        (child, line)
    }

    fn end(mut c: Child) {
        let _ = c.kill();
        let _ = c.wait();
    }

    /// The files next to the program that belong to running ones.
    fn asides(dir: &Path) -> Vec<PathBuf> {
        let all = std::fs::read_dir(dir).unwrap().flatten().map(|e| e.path());
        all.filter(|p| p.to_string_lossy().contains(RUNNING)).collect()
    }

    #[test]
    fn a_build_takes_the_place_of_running_programs() {
        let dir = std::env::temp_dir().join(format!("teardown-mcp-own-exe-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("deps")).unwrap();
        let (exe, cargos) = (dir.join("teardown-mcp.exe"), dir.join("deps").join("teardown_mcp.exe"));
        // As cargo does it: the linker writes one name, the other becomes a link to it.
        let build = |what: &Path| {
            std::fs::write(&cargos, std::fs::read(what).unwrap()).unwrap();
            if exe.exists() {
                std::fs::remove_file(&exe).unwrap();
            }
            std::fs::hard_link(&cargos, &exe).unwrap();
        };
        let me = std::env::current_exe().unwrap();
        build(&me);
        let (one, said) = start(&exe);
        assert_eq!(said, "room: Ok(())");
        assert_eq!(asides(&dir), [dir.join(format!("teardown-mcp.running-{}.exe", one.id()))]);
        assert!(!in_use(&exe) && !in_use(&cargos));
        // The next one runs from the copy, and makes room as well.
        let (two, said) = start(&exe);
        assert_eq!((said.as_str(), asides(&dir).len()), ("room: Ok(())", 2));
        build(&me);
        end(one);
        let (three, said) = start(&exe);
        // The first one's file is gone, the others' are there.
        assert_eq!((said.as_str(), asides(&dir).len()), ("room: Ok(())", 2));
        end(two);
        end(three);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_build_that_came_in_meanwhile_stays() {
        let dir = std::env::temp_dir().join(format!("teardown-mcp-own-exe-b-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (exe, copy) = (dir.join("a.exe"), dir.join("a.new"));
        std::fs::write(&exe, "the new build").unwrap();
        std::fs::write(&copy, "the old one").unwrap();
        replace(&exe, &copy).unwrap();
        assert_eq!(std::fs::read_to_string(&exe).unwrap(), "the new build");
        assert!(!copy.exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
