//! When the user's keyboard and mouse are blocked: the rules, without Windows. helper.rs asks ten
//! times a second and does what they say. There are two kinds of block:
//!
//! - **A call's** (`send_input`, `aim`): ends with the call, or a little later when more input is
//!   to follow, and when the server that asked goes away.
//! - **A test's** (`block_input`): stays between calls, whichever server of the session makes them,
//!   until the session says so, one of its processes ends (the test's, the session's), its time is
//!   up, or the user presses Ctrl+Alt+Del. The user sees it coming (`LEAD_MS`) and sees a notice
//!   for as long as it lasts. After Ctrl+Alt+Del the PC is theirs for a while (`THEIRS_MS`).
//!
//! Times are ms on the caller's clock.

use serde_json::{json, Value};

/// How long the notice stands on the screen before a test's block begins.
pub const LEAD_MS: u64 = 5_000;
/// The longest a test's block may be asked for at once (asking again prolongs it).
pub const MOST_MS: u64 = 30 * 60_000;
/// After the user ended a test's block: no other begins for so long, and the session whose block it
/// was sends no input.
const THEIRS_MS: u64 = 5 * 60_000;
/// How long a call's block waits for the next call when more input is to follow.
const NEXT_CALL_MS: u64 = 15_000;

/// A process: its id and when it was started (tells a reused id apart).
pub type Process = (u32, u64);

struct Call {
    by: usize,
    until: u64,
    /// Asked for by `hold`: the sends in it do not end it.
    held: bool,
}

struct Test {
    key: String,
    what: String,
    processes: Vec<Process>,
    from: u64,
    until: u64,
}

#[derive(Default)]
pub struct Blocks {
    call: Option<Call>,
    test: Option<Test>,
    /// Whose test's block ended last, and why.
    ended: Option<(String, String)>,
    /// Whose test's block the user ended, and when.
    taken: Option<(String, u64)>,
}

impl Blocks {
    /// Is the user's input to be blocked?
    pub fn wanted(&self, now: u64) -> bool {
        self.call.is_some() || self.test_on(now)
    }

    /// Has a test's block begun?
    pub fn test_on(&self, now: u64) -> bool {
        self.test.as_ref().is_some_and(|t| t.from <= now)
    }

    /// The process a test's block is for.
    pub fn test_process(&self) -> Option<u32> {
        self.test.as_ref().and_then(|t| t.processes.first()).map(|p| p.0)
    }

    /// Something here outlives the servers' connections.
    pub fn busy(&self, now: u64) -> bool {
        self.test.is_some() || self.theirs(now).is_some()
    }

    // ------------------------------------------------------------ a call's block

    /// A block without input of its own, for several sends.
    pub fn hold(&mut self, by: usize, ms: u64, now: u64) {
        self.call = Some(Call { by, until: now + ms, held: true });
    }

    pub fn release(&mut self, linger_ms: u64, now: u64) {
        self.call = self.call.take().filter(|_| linger_ms > 0).map(|c| Call { until: now + linger_ms, held: false, ..c });
    }

    /// Input is sent now, for about `ms`.
    pub fn send_begins(&mut self, by: usize, ms: u64, now: u64) {
        let (until, held) = self.call.as_ref().map_or((0, false), |c| (c.until, c.held));
        self.call = Some(Call { by, until: until.max(now + ms), held });
    }

    /// `more`: the next call goes on where this one ended.
    pub fn send_ends(&mut self, more: bool, now: u64) {
        match &mut self.call {
            Some(c) if c.held => {}
            Some(c) if more => c.until = now + NEXT_CALL_MS,
            _ => self.call = None,
        }
    }

    /// May this session send input? Not after the user took the PC back from its test.
    pub fn may_send(&self, key: &str, now: u64) -> Result<(), String> {
        match self.theirs(now) {
            Some((k, ago, _)) if k == key => Err(format!(
                "The user ended this test's input block with Ctrl+Alt+Del {} s ago, so they want their PC now. No input was sent. \
                 Stop what needs keyboard and mouse and tell them what is left to do.",
                ago / 1000
            )),
            _ => Ok(()),
        }
    }

    /// A server went away.
    pub fn closed(&mut self, by: usize) {
        self.call = self.call.take().filter(|c| c.by != by);
    }

    // ------------------------------------------------------------ a test's block

    /// Begin a test's block, or prolong the one the session has. The first process is the test's.
    pub fn test_start(&mut self, key: &str, what: &str, processes: Vec<Process>, ms: u64, now: u64) -> Result<(), String> {
        if let Some((_, ago, left)) = self.theirs(now) {
            return Err(format!(
                "the user ended a test's input block with Ctrl+Alt+Del {} s ago, so they want their PC now: no other begins for {} s",
                ago / 1000,
                left.div_ceil(1000)
            ));
        }
        // On one line, and no longer than the notice has room for.
        let what: String = what.split_whitespace().collect::<Vec<_>>().join(" ").chars().filter(|c| !c.is_control()).take(70).collect();
        let ms = ms.min(MOST_MS);
        let from = match &self.test {
            Some(t) if t.key != key => return Err(format!("another session's test has the input block ({})", t.what)),
            Some(t) => t.from,
            None => now + LEAD_MS,
        };
        self.test = Some(Test { key: key.into(), what, processes, from, until: from.max(now) + ms });
        self.ended = None;
        Ok(())
    }

    pub fn test_done(&mut self, key: &str) {
        if self.test.as_ref().is_some_and(|t| t.key == key) {
            self.end_test("it was no longer needed");
        }
    }

    pub fn end_test(&mut self, why: &str) {
        if let Some(t) = self.test.take() {
            self.ended = Some((t.key, why.into()));
        }
    }

    pub fn test_state(&self, key: &str, now: u64) -> Value {
        match &self.test {
            Some(t) if t.key == key && t.from > now => json!({"state": "soon", "in_ms": t.from - now}),
            Some(t) if t.key == key => json!({"state": "on", "left_ms": t.until.saturating_sub(now)}),
            _ => json!({"state": "off", "why": self.ended.as_ref().filter(|e| e.0 == key).map(|e| &e.1)}),
        }
    }

    /// What the user reads while a test has, or is about to take, their keyboard and mouse.
    pub fn notice(&self, now: u64) -> Option<String> {
        let t = self.test.as_ref()?;
        Some(if t.from > now {
            format!("Teardown test: {}\r\nKeyboard and mouse will be blocked in {} s. Ctrl+Alt+Del stops that.", t.what, (t.from - now).div_ceil(1000))
        } else {
            let left = t.until.saturating_sub(now).div_ceil(1000);
            format!("Teardown test: {}\r\nKeyboard and mouse are blocked, for {}:{:02} at most. Ctrl+Alt+Del gives them back.", t.what, left / 60, left % 60)
        })
    }

    // ------------------------------------------------------------ time and the user

    /// End what is over. `born`: when the process with this id was started, None when it has ended.
    pub fn tick(&mut self, now: u64, born: &dyn Fn(u32) -> Option<u64>) {
        self.call = self.call.take().filter(|c| now <= c.until);
        let Some(t) = &self.test else { return };
        if let Some(p) = t.processes.iter().find(|p| born(p.0) != Some(p.1)) {
            let why = format!("process {} ended", p.0);
            self.end_test(&why);
        } else if now >= t.until {
            self.end_test("its time was up");
        }
    }

    /// The user pressed Ctrl+Alt+Del (or Windows took the screen itself).
    pub fn taken_back(&mut self, now: u64) {
        self.call = None;
        if let Some(t) = &self.test {
            self.taken = Some((t.key.clone(), now));
            self.end_test("the user ended it with Ctrl+Alt+Del, or Windows locked the screen or asked for an administrator");
        }
    }

    /// While the PC is the user's after they ended a test's block: whose, how long ago, how much longer.
    fn theirs(&self, now: u64) -> Option<(&str, u64, u64)> {
        let (key, at) = self.taken.as_ref()?;
        let ago = now.saturating_sub(*at);
        (ago < THEIRS_MS).then(|| (key.as_str(), ago, THEIRS_MS - ago))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL_RUN: fn(u32) -> Option<u64> = |_| Some(1);

    fn started() -> Blocks {
        let mut b = Blocks::default();
        b.test_start("a", "gamepad\n steps", vec![(10, 1), (20, 1)], 60_000, 1_000).unwrap();
        b
    }

    #[test]
    fn a_calls_block_ends_with_the_call() {
        let mut b = Blocks::default();
        b.send_begins(1, 5_000, 0);
        assert!(b.wanted(0));
        b.send_ends(false, 100);
        assert!(!b.wanted(100));
        // More input follows: until the next call, or 15 s.
        b.send_begins(1, 5_000, 200);
        b.send_ends(true, 300);
        b.tick(15_300, &ALL_RUN);
        assert!(b.wanted(15_300));
        b.tick(15_301, &ALL_RUN);
        assert!(!b.wanted(15_301));
        // Several sends in one hold.
        b.hold(1, 120_000, 0);
        b.send_begins(1, 5_000, 100);
        b.send_ends(false, 200);
        assert!(b.wanted(200));
        b.release(0, 300);
        assert!(!b.wanted(300));
        // The server goes away; another one's going does nothing.
        b.hold(1, 120_000, 400);
        b.closed(2);
        assert!(b.wanted(400));
        b.closed(1);
        assert!(!b.wanted(400));
    }

    #[test]
    fn a_tests_block_stays_between_calls() {
        let mut b = started();
        assert!(!b.wanted(1_000));
        assert_eq!(b.test_state("a", 2_000), json!({"state": "soon", "in_ms": 4_000}));
        assert_eq!(b.notice(1_001).unwrap(), "Teardown test: gamepad steps\r\nKeyboard and mouse will be blocked in 5 s. Ctrl+Alt+Del stops that.");
        assert!(b.wanted(6_000) && b.test_on(6_000));
        assert!(b.notice(6_000).unwrap().contains("for 1:00 at most"));
        // Calls of any server of the session begin and end in it.
        b.send_begins(7, 5_000, 7_000);
        b.send_ends(false, 8_000);
        b.closed(7);
        assert!(b.wanted(8_000));
        assert!(b.may_send("a", 8_000).is_ok());
        // Another session's cannot take its place.
        assert!(b.test_start("b", "x", vec![(30, 1)], 1_000, 8_000).unwrap_err().contains("gamepad steps"));
        b.test_done("b");
        assert!(b.wanted(8_000));
        b.test_done("a");
        assert!(!b.wanted(8_000) && !b.busy(8_000) && b.notice(8_000).is_none());
        assert_eq!(b.test_state("a", 8_000)["why"], json!("it was no longer needed"));
        assert_eq!(b.test_state("b", 8_000), json!({"state": "off", "why": null}));
    }

    #[test]
    fn a_tests_block_ends_by_itself() {
        let mut b = started();
        b.tick(65_999, &ALL_RUN);
        assert!(b.wanted(65_999));
        b.tick(66_000, &ALL_RUN);
        assert!(!b.wanted(66_000));
        assert_eq!(b.test_state("a", 66_000)["why"], json!("its time was up"));
        // Either process: gone, or its id given to another.
        for of_20 in [None, Some(2)] {
            let mut b = started();
            b.tick(10_000, &|p| if p == 20 { of_20 } else { Some(1) });
            assert!(!b.wanted(10_000));
            assert_eq!(b.test_state("a", 10_000)["why"], json!("process 20 ended"));
        }
        // Nobody blocks for longer than half an hour at once.
        let mut b = Blocks::default();
        b.test_start("a", "x", vec![], u64::MAX, 0).unwrap();
        assert_eq!(b.test_state("a", LEAD_MS)["left_ms"], json!(MOST_MS));
    }

    #[test]
    fn asking_again_prolongs_it() {
        let mut b = started();
        b.test_start("a", "more", vec![(11, 1)], 60_000, 50_000).unwrap();
        // Without another wait.
        assert!(b.wanted(50_000));
        assert_eq!(b.test_state("a", 50_000)["left_ms"], json!(60_000));
        assert_eq!(b.test_process(), Some(11));
        // Before it has begun it still begins when the notice said.
        let mut b = started();
        b.test_start("a", "more", vec![(11, 1)], 60_000, 2_000).unwrap();
        assert_eq!(b.test_state("a", 2_000)["in_ms"], json!(4_000));
        assert_eq!(b.test_state("a", 6_000)["left_ms"], json!(60_000));
    }

    #[test]
    fn the_user_takes_the_pc_back() {
        // While it is on, and before it has begun.
        for at in [30_000, 2_000] {
            let mut b = started();
            b.send_begins(1, 5_000, at);
            b.taken_back(at);
            assert!(!b.wanted(at) && b.notice(at).is_none() && b.busy(at));
            assert!(b.test_state("a", at)["why"].as_str().unwrap().contains("Ctrl+Alt+Del"));
            assert!(b.may_send("a", at + 1_000).is_err());
            assert!(b.may_send("b", at + 1_000).is_ok());
            for key in ["a", "b"] {
                assert!(b.test_start(key, "x", vec![], 1_000, at + 1_000).unwrap_err().contains("for 299 s"));
            }
            let later = at + THEIRS_MS;
            assert!(b.may_send("a", later).is_ok() && !b.busy(later));
            assert!(b.test_start("b", "x", vec![], 1_000, later).is_ok());
        }
        // Without a test's block it only ends the call's, as before.
        let mut b = Blocks::default();
        b.send_begins(1, 5_000, 0);
        b.taken_back(10);
        assert!(!b.wanted(10) && !b.busy(10) && b.may_send("a", 10).is_ok());
    }
}
