//! Reads the engine profiler panel (Shift+Alt+F3) from captures of the game window and
//! averages its numbers over time.
//!
//! The panel is drawn in a pixel font: white glyphs on a dark background, 7 pixels per
//! character, no smoothing. Every character therefore looks the same wherever it is drawn, and
//! each 7 x 12 cell is matched exactly against `profiler_glyphs.txt`. A cell that matches no
//! glyph becomes '?': a name keeps it, a number with one is rejected. Nothing is guessed.

use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

const CW: usize = 7;
const CH: usize = 12;

fn glyphs() -> &'static HashMap<u128, char> {
    static G: OnceLock<HashMap<u128, char>> = OnceLock::new();
    G.get_or_init(|| parse_glyphs(include_str!("profiler_glyphs.txt")))
}

/// "= c" followed by 12 rows of 7 '#' / '.'; lines starting with "# " are comments.
fn parse_glyphs(s: &str) -> HashMap<u128, char> {
    let mut map = HashMap::new();
    let mut cur: Option<(char, Vec<&str>)> = None;
    for line in s.lines() {
        if let Some(rest) = line.strip_prefix("= ") {
            cur = rest.chars().next().map(|c| (c, Vec::new()));
        } else if line.len() == CW && line.chars().all(|c| c == '#' || c == '.') {
            if let Some((c, rows)) = cur.as_mut() {
                rows.push(line);
                if rows.len() == CH {
                    let mut bits = 0u128;
                    for (y, r) in rows.iter().enumerate() {
                        for (x, ch) in r.chars().enumerate() {
                            if ch == '#' {
                                bits |= 1 << (y * CW + x);
                            }
                        }
                    }
                    map.insert(bits, *c);
                    cur = None;
                }
            }
        }
    }
    map
}

fn art(bits: u128) -> String {
    (0..CH)
        .map(|y| (0..CW).map(|x| if bits >> (y * CW + x) & 1 == 1 { '#' } else { '.' }).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n")
}

/// White pixels of the panel area.
struct Ink {
    w: usize,
    h: usize,
    px: Vec<bool>,
}

impl Ink {
    fn at(&self, x: usize, y: usize) -> bool {
        x < self.w && y < self.h && self.px[y * self.w + x]
    }
    fn cell(&self, x: usize, y: usize) -> u128 {
        let mut bits = 0u128;
        for j in 0..CH {
            for i in 0..CW {
                if self.at(x + i, y + j) {
                    bits |= 1 << (j * CW + i);
                }
            }
        }
        bits
    }
}

/// Where the panel is: its title bar (blue) runs along the top from the left edge.
/// Returns the panel's width in pixels.
fn panel_width(bgra: &[u8], w: usize, h: usize) -> Option<usize> {
    if h < 40 {
        return None;
    }
    let y = 2;
    let blue = |x: usize| {
        let p = &bgra[(y * w + x) * 4..][..4];
        p[0] as i32 > p[2] as i32 + 30 && p[0] > 60
    };
    let n = (1..w).take_while(|&x| blue(x)).count();
    if n >= 150 {
        return Some(n + 1);
    }
    // An unfocused ImGui window has a dark title bar (not verified for this panel): find the
    // right border instead, a column the colour of the left border (x = 0) on most rows.
    let px = |x: usize, y: usize| &bgra[(y * w + x) * 4..][..3];
    let rows: Vec<usize> = (0..40).map(|i| 30 + i * (h - 60) / 40).collect();
    let near = |a: &[u8], b: &[u8]| a.iter().zip(b).all(|(p, q)| p.abs_diff(*q) <= 10);
    (150..w.min(1200))
        .find(|&x| rows.iter().filter(|&&y| near(px(x, y), px(0, y)) && px(0, y)[0] > 40).count() >= 36)
        .map(|x| x + 1)
}

/// Where the panel ends: its left border (x = 0) runs down its whole height; below the panel
/// that column is the game's picture. A short window cuts the panel off mid-list.
fn panel_bottom(bgra: &[u8], w: usize, h: usize) -> usize {
    let px = |y: usize| &bgra[(y * w) * 4..][..3];
    let c0 = px(30);
    let near = |a: &[u8]| a.iter().zip(c0).all(|(p, q)| p.abs_diff(*q) <= 12);
    let mut misses = 0;
    for y in 30..h {
        if near(px(y)) {
            misses = 0;
        } else {
            misses += 1;
            if misses == 3 {
                return y - 2;
            }
        }
    }
    h
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Section {
    Stat,
    Engine,
    Lua,
}

/// One decoded text line: its cells left to right. '?' = ink that matched no glyph, with
/// its bits (the bits of known glyphs are not kept).
struct Line {
    cells: Vec<(usize, char, u128)>,
}

/// Runs of cells with at most one space between them.
fn fields(cells: &[(usize, char, u128)]) -> Vec<(usize, String)> {
    let mut out: Vec<(usize, String)> = Vec::new();
    let mut end = 0usize;
    for &(x, c, _) in cells {
        match out.last_mut() {
            Some(f) if x >= end && x - end <= CW => {
                if x - end == CW {
                    f.1.push(' ');
                }
                f.1.push(c);
            }
            _ => out.push((x, c.to_string())),
        }
        end = x + CW;
    }
    out
}

impl Line {
    fn fields(&self) -> Vec<(usize, String)> {
        fields(&self.cells)
    }
    fn text(&self) -> String {
        self.fields().into_iter().map(|f| f.1).collect::<Vec<_>>().join(" | ")
    }
}

fn decode_band(ink: &Ink, a: usize, b: usize) -> Line {
    let g = glyphs();
    // The cell's top row is not the band's: lines without tall letters start lower. Try every
    // top that keeps the band inside one cell and keep the one that matches the most glyphs.
    let mut best: (usize, Vec<(usize, char, u128)>) = (a, Vec::new());
    for t in (b + 1).saturating_sub(CH)..=a {
        let mut got = Vec::new();
        let mut x = 0;
        while x + 1 < ink.w {
            if let Some(&c) = g.get(&ink.cell(x, t)) {
                got.push((x, c, 0));
                x += CW;
            } else {
                x += 1;
            }
        }
        if got.len() > best.1.len() {
            best = (t, got);
        }
    }
    let (t, mut cells) = best;
    // Ink not covered by a known glyph: an unknown character, on the grid of its neighbours.
    let mut covered = vec![false; ink.w];
    for &(x, _, _) in &cells {
        covered[x..(x + CW).min(ink.w)].iter_mut().for_each(|c| *c = true);
    }
    for x in 0..ink.w {
        if covered[x] || !(a..=b).any(|y| ink.at(x, y)) {
            continue;
        }
        let origin = match cells.iter().filter(|c| c.1 != '?').min_by_key(|c| c.0.abs_diff(x)) {
            Some(&(m, _, _)) if m.abs_diff(x) < 40 * CW => {
                if x >= m {
                    m + (x - m) / CW * CW
                } else {
                    m - (m - x).div_ceil(CW) * CW
                }
            }
            _ => x.saturating_sub(1),
        };
        cells.push((origin, '?', ink.cell(origin, t)));
        for c in covered.iter_mut().skip(origin).take(CW) {
            *c = true;
        }
    }
    cells.sort_by_key(|c| c.0);
    Line { cells }
}

/// The numbers of one capture.
#[derive(Default, PartialEq)]
pub struct Frame {
    pub cpu_total: Option<f64>,
    /// (section, name, value) in panel order. A name ending in '…' was cut off by the panel.
    rows: Vec<(&'static str, String, f64)>,
    /// Lines in a table that did not read as "name  number".
    rejected: Vec<String>,
    unknown: Vec<u128>,
    duplicate_names: bool,
    /// Characters the name column shows when names were cut.
    cut_at: Option<usize>,
    pub layout: Layout,
}

impl Frame {
    /// The times on the panel (CPU total and the engine rows): all equal between two readings
    /// means the panel is not updating them (the game is paused).
    pub fn timings(&self) -> Vec<f64> {
        self.cpu_total.into_iter().chain(self.rows.iter().filter(|r| r.0 == "engine").map(|r| r.2)).collect()
    }
}

/// Where things are on the panel, in window pixels (y of a line = its top ink row).
#[derive(Default, PartialEq, Clone, Debug)]
pub struct Layout {
    cpu_y: Option<usize>,
    /// Table headers: Stat, Engine, Lua scripts.
    headers: [Option<usize>; 3],
    /// Bottom row of the "..." line that ends the script list.
    list_end: Option<usize>,
    /// The panel's last row.
    bottom: usize,
    /// Scrollbar thumb: x of its middle, top and bottom row.
    thumb: Option<(usize, usize, usize)>,
}

// Distances between the panel's lines, the same in a 2560 and a 1280 px window (2026-11-29):
// from the CPU total line to the Stat / Engine / Lua headers, and from the Lua header to the
// bottom of "...".
const TO_HEADER: [usize; 3] = [57, 268, 471];
const LUA_TO_END: usize = 207;
/// The title bar's height plus a margin: a CPU total line above this is under the title.
const TOP: usize = 24;

impl Layout {
    /// The CPU total line and the whole script list are on screen.
    pub fn fits(&self) -> bool {
        self.cpu_y.is_some() && self.list_end.is_some()
    }

    /// Where the CPU total line and the list end are (y may be off screen: < 0 or > bottom).
    fn span(&self) -> Option<(f64, f64)> {
        let from_headers = || (0..3).find_map(|i| self.headers[i].map(|y| y as f64 - TO_HEADER[i] as f64));
        let cpu = self.cpu_y.map(|y| y as f64).or_else(from_headers)?;
        let end = self
            .list_end
            .map(|y| y as f64)
            .or_else(|| self.headers[2].map(|y| (y + LUA_TO_END) as f64))
            .unwrap_or(cpu + (TO_HEADER[2] + LUA_TO_END) as f64);
        Some((cpu, end))
    }

    /// How far to drag the scrollbar thumb (pixels, + = down) to bring both into view.
    /// Err when the panel is too short for both.
    pub fn drag(&self) -> Result<f64, String> {
        let (cpu, end) = self.span().ok_or("the panel shows none of its tables")?;
        let (lo, hi) = (end - (self.bottom as f64 - 3.0), cpu - TOP as f64);
        if lo > hi {
            return Err(format!(
                "the panel is too short to show the CPU total line and the whole script list at once ({:.0} px needed, {} px shown): use a taller window",
                end - cpu + 3.0,
                self.bottom.saturating_sub(TOP)
            ));
        }
        let shift = (lo + hi) / 2.0;
        let (_, top, bottom) = self.thumb.ok_or("the panel has no scrollbar")?;
        let view = self.bottom.saturating_sub(19).max(1) as f64;
        Ok(shift * (bottom - top + 1) as f64 / view)
    }

    pub fn thumb(&self) -> Option<(usize, usize, usize)> {
        self.thumb
    }
}

/// The scrollbar thumb: a run of plain gray in the column 8 px inside the panel's right edge.
fn find_thumb(bgra: &[u8], w: usize, pw: usize, bottom: usize) -> Option<(usize, usize, usize)> {
    let x = pw.checked_sub(9)?;
    let gray = |y: usize| {
        let p = &bgra[(y * w + x) * 4..][..3];
        (60..=200).contains(&p[1]) && p[0].abs_diff(p[1]) < 8 && p[1].abs_diff(p[2]) < 8
    };
    let (mut best, mut run) = (None, None::<usize>);
    for y in 19..bottom {
        match (gray(y), run) {
            (true, None) => run = Some(y),
            (false, Some(t)) => {
                if y - t >= 20 && best.is_none_or(|(_, a, b): (usize, usize, usize)| y - t > b - a) {
                    best = Some((x, t, y - 1));
                }
                run = None;
            }
            _ => {}
        }
    }
    if let Some(t) = run.filter(|t| bottom - t >= 20) {
        best = Some((x, t, bottom - 1));
    }
    best
}

fn number(s: &str, decimals: Option<usize>) -> Option<f64> {
    let (int, frac) = match s.split_once('.') {
        Some((i, f)) => (i, Some(f)),
        None => (s, None),
    };
    let digits = |t: &str| !t.is_empty() && t.bytes().all(|b| b.is_ascii_digit());
    if !digits(int) || frac.is_some_and(|f| !digits(f)) || frac.map(str::len) != decimals {
        return None;
    }
    s.parse().ok()
}

/// The rows of the two fixed tables, in panel order (Teardown 2.2.0).
const STAT_ROWS: [&str; 10] = [
    "Bodies",
    "Simulated bodies",
    "Shapes",
    "Visibles shapes",
    "Visible SPHERE lights",
    "Visible CAPSULE lights",
    "Visible CONE lights",
    "Visible AREA lights",
    "Visible AREA_SCREEN lights",
    "Particles",
];
const ENGINE_ROWS: [&str; 9] = ["Destruction", "Particle", "Path planning", "Physics", "Rendering", "Screen", "Script (server)", "Script", "Water"];

/// A name the narrow panel cut ("Script (", "Visible") back to its full name: the row at the
/// same place in the fixed table if it starts that way, else the only row that does.
fn full_name(cut: &str, index: usize, known: &[&str]) -> Option<String> {
    if known.contains(&cut) {
        return Some(cut.to_string());
    }
    if known.get(index).is_some_and(|k| k.starts_with(cut)) {
        return known.get(index).map(|k| k.to_string());
    }
    let mut m = known.iter().filter(|k| k.starts_with(cut));
    match (m.next(), m.next()) {
        (Some(k), None) => Some(k.to_string()),
        _ => None,
    }
}

/// Read the panel from one capture. None when no profiler panel is on screen.
pub fn read_frame(bgra: &[u8], width: u32, height: u32) -> Option<Frame> {
    let (w, h) = (width as usize, height as usize);
    let pw = panel_width(bgra, w, h)?;
    let h = panel_bottom(bgra, w, h);
    let mut px = vec![false; pw * h];
    for y in 0..h {
        for x in 0..pw {
            let p = &bgra[(y * w + x) * 4..][..4];
            px[y * pw + x] = p[0] > 128 && p[1] > 128 && p[2] > 128;
        }
    }
    let ink = Ink { w: pw, h, px };
    let mut f = Frame::default();
    f.layout.bottom = h;
    f.layout.thumb = find_thumb(bgra, w, pw, h);
    let mut titled = false;
    let mut tables = false;
    // Section, x where its number column starts, rows read so far.
    let mut section: Option<(Section, usize, usize)> = None;
    let mut seen: HashMap<String, usize> = HashMap::new();
    let mut y = 0;
    while y < h {
        if !(0..pw).any(|x| ink.at(x, y)) {
            y += 1;
            continue;
        }
        let a = y;
        while y < h && (0..pw).any(|x| ink.at(x, y)) {
            y += 1;
        }
        let b = y - 1;
        if b - a + 1 > CH {
            if section.is_some() {
                f.rejected.push(format!("(unreadable block {} px tall)", b - a + 1));
            }
            continue;
        }
        // A row the panel's bottom edge cuts through (its descenders missing): not readable.
        if b + 2 >= h && section.is_some() {
            break;
        }
        let line = decode_band(&ink, a, b);
        let fl = line.fields();
        if a < 20 && fl.first().is_some_and(|f| f.1.starts_with("Profiler")) {
            titled = true;
            continue;
        }
        if let Some(rest) = fl.first().and_then(|s| s.1.strip_prefix("CPU total ")) {
            match rest.strip_suffix(" ms").and_then(|n| number(n, Some(2))) {
                Some(v) if fl.len() == 1 => {
                    f.cpu_total = Some(v);
                    f.layout.cpu_y = Some(a);
                }
                _ => f.rejected.push(line.text()),
            }
            continue;
        }
        // A table header: a name ("Stat", "Engine", "Lua scripts", cut in a narrow panel) and
        // the number column's title, whose x is where that column's numbers start.
        if let Some(last) = fl.last().filter(|l| fl.len() >= 2 && (l.1 == "Count" || l.1 == "CPU (ms)")) {
            let head = &fl[0].1;
            let sec = if last.1 == "Count" {
                Section::Stat
            } else if head.starts_with("Eng") {
                Section::Engine
            } else if head.starts_with("Lua") {
                Section::Lua
            } else {
                match section {
                    Some((Section::Stat, _, _)) => Section::Engine,
                    _ => Section::Lua,
                }
            };
            section = Some((sec, last.0, 0));
            f.layout.headers[sec as usize] = Some(a);
            tables = true;
            continue;
        }
        let Some((s, vx, index)) = section else { continue };
        // Name: the cells left of the number column; number: the cells from it on. In a narrow
        // panel the name column is cut and its last letter drawn only in part (ink that matches
        // nothing just left of the numbers): drop that, and mark the name as cut.
        let name_cells: Vec<_> = line.cells.iter().filter(|c| c.0 + 3 < vx).cloned().collect();
        let value_cells: Vec<_> = line.cells.iter().filter(|c| c.0 + 3 >= vx).cloned().collect();
        let near_edge = |x: usize| x + 2 * CW > vx;
        let mut cut = name_cells.last().is_some_and(|c| near_edge(c.0));
        let kept: Vec<_> = name_cells.iter().filter(|c| !(c.1 == '?' && near_edge(c.0))).cloned().collect();
        let name_fields = fields(&kept);
        let value_fields = fields(&value_cells);
        // The script list ends with "..." (opens the full list), then the help text.
        if s == Section::Lua && value_fields.is_empty() {
            if name_fields.first().is_some_and(|n| n.1.starts_with("...")) {
                f.layout.list_end = Some(b);
            }
            break;
        }
        for c in kept.iter().chain(value_cells.iter()).filter(|c| c.1 == '?') {
            if !f.unknown.contains(&c.2) {
                f.unknown.push(c.2);
            }
        }
        let (sec, decimals) = match s {
            Section::Stat => ("stat", None),
            Section::Engine => ("engine", Some(2)),
            Section::Lua => ("lua", Some(2)),
        };
        let value = match value_fields.as_slice() {
            [(_, v)] => number(v, decimals),
            _ => None,
        };
        // Count every line, read or not: the fixed tables are matched by position.
        section = Some((s, vx, index + 1));
        let (Some(v), [(_, name)]) = (value, name_fields.as_slice()) else {
            f.rejected.push(line.text());
            continue;
        };
        let name = name.trim_end();
        // Script names end in ".lua": one that does was not cut, even if it fills the column.
        if s == Section::Lua && name.ends_with(".lua") && !kept.iter().any(|c| c.1 == '?') && kept.len() == name_cells.len() {
            cut = false;
        }
        let name = match s {
            Section::Stat => full_name(name, index, &STAT_ROWS),
            Section::Engine => full_name(name, index, &ENGINE_ROWS),
            Section::Lua => None,
        }
        .unwrap_or_else(|| if cut { format!("{name}…") } else { name.to_string() });
        if cut {
            f.cut_at = Some(vx.saturating_sub(8) / CW);
        }
        let n = seen.entry(format!("{sec}/{name}")).or_insert(0);
        *n += 1;
        let name = if *n > 1 {
            f.duplicate_names = true;
            format!("{name} #{n}")
        } else {
            name
        };
        f.rows.push((sec, name, v));
    }
    // The panel: its title or its CPU total line, and something read.
    ((titled || f.cpu_total.is_some()) && (tables || f.cpu_total.is_some())).then_some(f)
}

#[derive(Default)]
struct Acc {
    v: Vec<f64>,
    order: usize,
}

fn stats(v: &[f64], decimals: i32) -> Value {
    let n = v.len() as f64;
    let mean = v.iter().sum::<f64>() / n;
    let sd = if v.len() > 1 { (v.iter().map(|x| (x - mean).powi(2)).sum::<f64>() / (n - 1.0)).sqrt() } else { 0.0 };
    let r = |x: f64| {
        let k = 10f64.powi(decimals);
        (x * k).round() / k
    };
    let min = v.iter().cloned().fold(f64::INFINITY, f64::min);
    let max = v.iter().cloned().fold(f64::NEG_INFINITY, f64::max);
    json!({"mean": r(mean), "sd": r(sd), "min": r(min), "max": r(max), "n": v.len()})
}

/// Averages over frames. `frames` must not be empty.
fn summarize(frames: &[Frame]) -> Value {
    let mut acc: HashMap<(&'static str, String), Acc> = HashMap::new();
    let mut i = 0;
    for f in frames {
        for (sec, name, v) in &f.rows {
            let e = acc.entry((sec, name.clone())).or_insert_with(|| {
                i += 1;
                Acc { v: Vec::new(), order: i }
            });
            e.v.push(*v);
        }
    }
    let total = frames.len();
    let section = |sec: &str, by_mean: bool| {
        let mut rows: Vec<(&(&str, String), &Acc)> = acc.iter().filter(|(k, _)| k.0 == sec).collect();
        rows.sort_by_key(|(_, a)| a.order);
        if by_mean {
            rows.sort_by(|x, y| {
                let m = |a: &Acc| a.v.iter().sum::<f64>() / a.v.len() as f64;
                m(y.1).partial_cmp(&m(x.1)).unwrap_or(std::cmp::Ordering::Equal)
            });
        }
        rows.iter()
            .map(|((_, name), a)| {
                let mut s = stats(&a.v, if sec == "stat" { 1 } else { 3 });
                s["name"] = json!(name);
                if sec == "lua" && a.v.len() < total {
                    s["partial"] = json!(true);
                }
                s
            })
            .collect::<Vec<_>>()
    };
    let cpu: Vec<f64> = frames.iter().filter_map(|f| f.cpu_total).collect();
    json!({
        "cpu_total_ms": if cpu.is_empty() { Value::Null } else { stats(&cpu, 3) },
        "engine_ms": section("engine", false),
        "lua_scripts_ms": section("lua", true),
        "stats": section("stat", false),
    })
}

#[derive(Default)]
pub struct Sampling {
    pub frames: Vec<Frame>,
    pub captures: usize,
    pub unchanged: usize,
    pub without_panel: usize,
    pub capture_ms: f64,
    pub read_ms: f64,
    pub title: String,
    /// The last capture that had the panel, for showing it next to its reading.
    pub last: Option<crate::shot::Raw>,
}

impl Sampling {
    /// One sampling made of several runs (the windows of one value in profiler_ab).
    pub fn merge(runs: Vec<Sampling>) -> Sampling {
        let mut m = Sampling::default();
        let (mut busy, mut reading) = (0.0, 0.0);
        for s in runs {
            busy += s.capture_ms * s.captures as f64;
            reading += s.read_ms * s.captures as f64;
            m.captures += s.captures;
            m.unchanged += s.unchanged;
            m.without_panel += s.without_panel;
            m.frames.extend(s.frames);
            m.title = s.title;
            // Keep the newest capture with the panel: the report reads the window width from it.
            if s.last.is_some() {
                m.last = s.last;
            }
        }
        if m.captures > 0 {
            m.capture_ms = busy / m.captures as f64;
            m.read_ms = reading / m.captures as f64;
        }
        m
    }
}

/// Capture and read the panel every `interval` for `secs` seconds. Fails at once when the first
/// capture shows no panel.
#[cfg(windows)]
pub fn sample(window: Option<&str>, secs: f64, interval: Duration, progress: &mut dyn FnMut(&str)) -> Result<Sampling, String> {
    let start = Instant::now();
    let mut s = Sampling::default();
    let (mut busy, mut reading) = (0.0, 0.0);
    let mut last_note = Instant::now();
    loop {
        let t0 = Instant::now();
        let raw = crate::shot::grab_raw(window)?;
        s.title = raw.title.clone();
        let t1 = Instant::now();
        let frame = read_frame(&raw.bgra, raw.width, raw.height);
        busy += (t1 - t0).as_secs_f64() * 1000.0;
        reading += t1.elapsed().as_secs_f64() * 1000.0;
        s.captures += 1;
        match frame {
            None if s.captures == 1 => return Err(not_open(&raw.title)),
            None => s.without_panel += 1,
            // The panel may redraw the same numbers for several frames: count each reading once.
            Some(f) if s.frames.last() == Some(&f) => s.unchanged += 1,
            Some(f) => {
                s.frames.push(f);
                s.last = Some(raw);
            }
        }
        if start.elapsed().as_secs_f64() >= secs {
            break;
        }
        if last_note.elapsed() > Duration::from_secs(2) {
            progress(&format!("profiler: {} readings in {:.0} s", s.frames.len(), start.elapsed().as_secs_f64()));
            last_note = Instant::now();
        }
        if let Some(rest) = interval.checked_sub(t0.elapsed()) {
            std::thread::sleep(rest);
        }
    }
    s.capture_ms = busy / s.captures as f64;
    s.read_ms = reading / s.captures as f64;
    Ok(s)
}

pub fn not_open(title: &str) -> String {
    format!(
        "no engine profiler panel in the \"{title}\" window (expected its blue title bar at the top left and a \"CPU total\" line). Open it with send_input {{\"actions\": [{{\"key\": \"shift+alt+f3\"}}]}} (takes keyboard focus), or pass open: true"
    )
}

/// The tool's answer for one sampling run.
pub fn report(s: &Sampling) -> Value {
    if s.frames.is_empty() {
        return json!({"error": "no readable profiler frames", "captures": s.captures, "without_panel": s.without_panel});
    }
    let mut out = summarize(&s.frames);
    let mut rejected: Vec<(String, usize)> = Vec::new();
    let mut unknown: Vec<u128> = Vec::new();
    for f in &s.frames {
        for r in &f.rejected {
            match rejected.iter_mut().find(|x| &x.0 == r) {
                Some(x) => x.1 += 1,
                None => rejected.push((r.clone(), 1)),
            }
        }
        for u in &f.unknown {
            if !unknown.contains(u) {
                unknown.push(*u);
            }
        }
    }
    rejected.sort_by(|a, b| b.1.cmp(&a.1));
    out["window"] = json!(s.title);
    out["readings"] = json!(s.frames.len());
    out["captures"] = json!(s.captures);
    out["unchanged_skipped"] = json!(s.unchanged);
    if s.without_panel > 0 {
        out["captures_without_panel"] = json!(s.without_panel);
    }
    out["capture_ms_avg"] = json!((s.capture_ms * 10.0).round() / 10.0);
    out["read_ms_avg"] = json!((s.read_ms * 10.0).round() / 10.0);
    if !rejected.is_empty() {
        out["rejected_lines"] = json!(rejected.iter().take(12).map(|(t, n)| json!({"text": t, "times": n})).collect::<Vec<_>>());
    }
    if !unknown.is_empty() {
        out["unknown_glyphs"] = json!(unknown.iter().take(8).map(|u| art(*u)).collect::<Vec<_>>());
    }
    if out["cpu_total_ms"].is_null() {
        out.as_object_mut().map(|o| o.remove("cpu_total_ms"));
        out["cpu_total_missing"] = json!("the \"CPU total\" line was not visible: the panel is scrolled down (it gets a scrollbar in a short window). Pause the game and scroll the panel to the top with the mouse wheel over it; the tables below were still read");
    }
    if let Some(n) = s.frames.iter().filter_map(|f| f.cut_at).max() {
        out["names_cut"] = json!(format!(
            "the panel is narrow (this window is {} px wide): its name column shows {n} characters, so script names are cut and end in \"…\" (\"inventor…\"). A cut name can stand for more than one script; rows matches it by prefix. Engine and Stat rows are matched to their full names by position. For full script names use a wider window: mp_test_start with players: 1, or the normal game",
            s.last.as_ref().map(|r| r.width).unwrap_or(0)
        ));
    }
    // Every time the same in every reading: the panel is not updating them.
    let timing_rows: Vec<&Value> = out["engine_ms"].as_array().into_iter().flatten().chain(out.get("cpu_total_ms")).collect();
    if s.frames.len() >= 5 && !timing_rows.is_empty() && timing_rows.iter().all(|r| r["sd"].as_f64() == Some(0.0)) {
        out["timings_frozen"] = json!("no time changed over these readings: the panel is showing old timings (seen with the pause menu open on the multiplayer test host, while the counts still changed). Close the menu and read again");
    }
    if s.frames.iter().any(|f| f.duplicate_names) {
        out["duplicate_names"] = json!("two scripts in the top ten have the same file name: the second is listed as \"<name> #2\" in panel order, which may swap between readings");
    }
    out
}

/// The last reading's numbers as read, to compare with its image.
pub fn last_reading(s: &Sampling) -> Value {
    let Some(f) = s.frames.last() else { return Value::Null };
    let mut rows = serde_json::Map::new();
    rows.insert("CPU total".into(), json!(f.cpu_total));
    for (sec, name, v) in &f.rows {
        rows.insert(format!("{sec}: {name}"), json!(v));
    }
    Value::Object(rows)
}

/// Width of the panel in a capture (for cropping its image).
pub fn panel_fraction(raw: &crate::shot::Raw) -> Option<f64> {
    panel_width(&raw.bgra, raw.width as usize, raw.height as usize).map(|w| w as f64 / raw.width as f64)
}

/// The 95 % margin of the mean of paired differences (Student's t); None with fewer than two.
fn paired_margin(d: &[f64]) -> Option<f64> {
    const T: [f64; 10] = [12.71, 4.30, 3.18, 2.78, 2.57, 2.45, 2.36, 2.31, 2.26, 2.23];
    let n = d.len();
    if n < 2 {
        return None;
    }
    let mean = d.iter().sum::<f64>() / n as f64;
    let var = d.iter().map(|x| (x - mean).powi(2)).sum::<f64>() / (n - 1) as f64;
    Some(T[(n - 2).min(T.len() - 1)] * (var / n as f64).sqrt())
}

/// Per-row difference b - a of two summaries (cpu total, engine and Lua rows). `rounds`: the
/// summaries of each round under a and under b, in order.
pub fn diff(a: &Value, b: &Value, rounds: &[Vec<Value>; 2]) -> Value {
    let mean = |v: &Value| v["mean"].as_f64();
    let r3 = |x: f64| (x * 1000.0).round() / 1000.0;
    // A difference inside this is noise: two standard errors of the readings, or, if larger, what
    // the differences of the single rounds allow (readings of one round are not independent).
    let pm = |x: &Value, y: &Value, row: &dyn Fn(&Value) -> Option<f64>| {
        let v = |r: &Value| r["sd"].as_f64().unwrap_or(0.0).powi(2) / r["n"].as_f64().unwrap_or(1.0).max(1.0);
        let per_round: Option<Vec<f64>> =
            rounds[0].iter().zip(&rounds[1]).map(|(p, q)| Some(row(q)? - row(p)?)).collect();
        let by_round = per_round.and_then(|d| paired_margin(&d)).unwrap_or(0.0);
        r3((2.0 * (v(x) + v(y)).sqrt()).max(by_round))
    };
    let entry = |mut base: Value, x: f64, y: f64, m: f64| {
        base["a"] = json!(x);
        base["b"] = json!(y);
        base["b_minus_a"] = json!(r3(y - x));
        base["plus_minus"] = json!(m);
        if (y - x).abs() <= m {
            base["noise"] = json!(true);
        }
        base
    };
    let mut out = serde_json::Map::new();
    if let (Some(x), Some(y)) = (mean(&a["cpu_total_ms"]), mean(&b["cpu_total_ms"])) {
        out.insert("cpu_total_ms".into(), entry(json!({}), x, y, pm(&a["cpu_total_ms"], &b["cpu_total_ms"], &|r| mean(&r["cpu_total_ms"]))));
    }
    for sec in ["engine_ms", "lua_scripts_ms"] {
        let mut rows = Vec::new();
        for rb in b[sec].as_array().into_iter().flatten() {
            let name = &rb["name"];
            let ra = a[sec].as_array().into_iter().flatten().find(|r| &r["name"] == name);
            match (ra.and_then(mean), mean(rb)) {
                (Some(x), Some(y)) => {
                    let row = |r: &Value| r[sec].as_array().into_iter().flatten().find(|q| &q["name"] == name).and_then(mean);
                    let m = pm(ra.unwrap(), rb, &row);
                    rows.push(entry(json!({"name": name}), x, y, m));
                }
                _ => rows.push(json!({"name": name, "b": mean(rb), "note": "not read under a"})),
            }
        }
        for ra in a[sec].as_array().into_iter().flatten() {
            if !b[sec].as_array().into_iter().flatten().any(|r| r["name"] == ra["name"]) {
                rows.push(json!({"name": ra["name"], "a": mean(ra), "note": "not read under b"}));
            }
        }
        out.insert(sec.into(), json!(rows));
    }
    Value::Object(out)
}

const SECTIONS: [&str; 3] = ["engine_ms", "lua_scripts_ms", "stats"];

/// The `rows` argument: names to keep (case-insensitive; "CPU total" for the total). None = all.
pub fn parse_rows(a: &Value) -> Result<Option<Vec<String>>, String> {
    match &a["rows"] {
        Value::Null => Ok(None),
        Value::Array(v) => v
            .iter()
            .map(|x| x.as_str().map(|s| s.trim().to_lowercase()).ok_or_else(|| "rows must be a list of row names".to_string()))
            .collect::<Result<Vec<_>, _>>()
            .map(Some),
        _ => Err("rows must be a list of row names, e.g. [\"CPU total\", \"Script (server)\", \"goreai_main.lua\"]".into()),
    }
}

/// The asked names a row stands for: its own, or, for a name the narrow panel cut
/// ("inventor…"), every asked name that starts that way.
fn matches(name: &str, rows: &[String]) -> Vec<String> {
    let n = name.to_lowercase();
    // "main.lua #2" (a second script with that file name) goes with "main.lua".
    let base = n.split(" #").next().unwrap_or(&n).to_string();
    let stem = base.strip_suffix('…');
    rows.iter()
        .filter(|r| **r == n || **r == base || stem.is_some_and(|s| r.starts_with(s)))
        .cloned()
        .collect()
}

fn wanted(name: &str, rows: &[String]) -> bool {
    !matches(name, rows).is_empty()
}

/// Keep only the named rows of a report or a diff. Returns the asked names no row had.
pub fn keep_rows(v: &mut Value, rows: &[String]) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    if v.get("cpu_total_ms").is_some() {
        if wanted("CPU total", rows) || wanted("cpu_total", rows) {
            found.push("cpu total".into());
            found.push("cpu_total".into());
        } else if let Some(o) = v.as_object_mut() {
            o.remove("cpu_total_ms");
        }
    }
    for sec in SECTIONS {
        if let Some(arr) = v.get_mut(sec).and_then(Value::as_array_mut) {
            arr.retain(|r| {
                let name = r["name"].as_str().unwrap_or("");
                let m = matches(name, rows);
                let keep = !m.is_empty();
                found.extend(m);
                keep
            });
            if arr.is_empty() {
                v.as_object_mut().map(|o| o.remove(sec));
            }
        }
    }
    rows.iter().filter(|r| !found.contains(r)).cloned().collect()
}

/// Mean of the scene counts that show drift (bodies spawned or settling).
pub fn scene(r: &Value) -> Value {
    let mut out = serde_json::Map::new();
    for row in r["stats"].as_array().into_iter().flatten() {
        if let Some(name @ ("Bodies" | "Simulated bodies")) = row["name"].as_str() {
            out.insert(name.into(), row["mean"].clone());
        }
    }
    Value::Object(out)
}

fn line(name: &str, r: &Value) -> String {
    let mut s = format!("{name}: {} ±{} (n {}", r["mean"], r["sd"], r["n"]);
    if r["partial"] == json!(true) {
        s.push_str(", partial");
    }
    s + ")"
}

/// A report as one line per row ("name: mean ±sd (n N)"); counts reduced to `scene`.
pub fn compact_report(r: &Value) -> Value {
    let mut out = serde_json::Map::new();
    if let Some(c) = r.get("cpu_total_ms") {
        out.insert("cpu_total_ms".into(), json!(line("CPU total", c)));
    }
    for sec in ["engine_ms", "lua_scripts_ms"] {
        if let Some(arr) = r[sec].as_array() {
            out.insert(sec.into(), json!(arr.iter().map(|x| line(x["name"].as_str().unwrap_or("?"), x)).collect::<Vec<_>>()));
        }
    }
    out.insert("scene".into(), scene(r));
    for k in ["window", "readings", "names_cut", "cpu_total_missing", "timings_frozen", "rejected_lines", "unknown_glyphs", "duplicate_names"] {
        if let Some(x) = r.get(k) {
            out.insert(k.into(), x.clone());
        }
    }
    Value::Object(out)
}

/// A diff as one line per row: "name: +0.428 ±0.300 (a 2.130, b 2.558)", or "name: within noise
/// ±0.300 (a 2.130, b 2.258)".
pub fn compact_diff(d: &Value) -> Vec<String> {
    let one = |name: &str, r: &Value| -> String {
        if r["noise"] == json!(true) {
            format!("{name}: within noise ±{:.3} (a {}, b {})", r["plus_minus"].as_f64().unwrap_or(0.0), r["a"], r["b"])
        } else if let Some(x) = r["b_minus_a"].as_f64() {
            format!("{name}: {x:+.3} ±{:.3} (a {}, b {})", r["plus_minus"].as_f64().unwrap_or(0.0), r["a"], r["b"])
        } else if r.get("a").is_some() {
            format!("{name}: only read under a ({})", r["a"])
        } else {
            format!("{name}: only read under b ({})", r["b"])
        }
    };
    let mut out = Vec::new();
    if let Some(c) = d.get("cpu_total_ms") {
        out.push(one("CPU total", c));
    }
    for sec in ["engine_ms", "lua_scripts_ms"] {
        for r in d[sec].as_array().into_iter().flatten() {
            out.push(one(r["name"].as_str().unwrap_or("?"), r));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn glyph_table_is_complete_and_unique() {
        let g = glyphs();
        let chars: std::collections::HashSet<char> = g.values().cloned().collect();
        assert_eq!(chars.len(), g.len(), "two glyphs with one bitmap");
        for c in "0123456789.CPUtotalms()_".chars() {
            assert!(chars.contains(&c), "missing {c}");
        }
    }

    #[test]
    fn no_panel_reads_as_none() {
        let (w, h) = (640u32, 400u32);
        // A plain dark game frame.
        let dark = vec![20u8; (w * h * 4) as usize];
        assert!(read_frame(&dark, w, h).is_none());
        // A blue title bar but no "CPU total" line (another ImGui window, say).
        let mut bar = dark.clone();
        for y in 0..19 {
            for x in 0..466 {
                bar[((y * w + x) * 4) as usize..][..3].copy_from_slice(&[122, 74, 41]);
            }
        }
        assert!(read_frame(&bar, w, h).is_none());
    }

    #[test]
    fn rows_filter_and_compact() {
        let r = json!({
            "cpu_total_ms": {"mean": 20.0, "sd": 4.0, "n": 40},
            "engine_ms": [{"name": "Physics", "mean": 2.0, "sd": 1.0, "n": 40}, {"name": "Script", "mean": 8.0, "sd": 2.0, "n": 40}],
            "lua_scripts_ms": [{"name": "main.lua", "mean": 1.0, "sd": 0.5, "n": 40}, {"name": "main.lua #2", "mean": 0.5, "sd": 0.1, "n": 10, "partial": true}],
            "stats": [{"name": "Bodies", "mean": 1300.0, "sd": 1.0, "n": 40}, {"name": "Shapes", "mean": 9000.0, "sd": 0.0, "n": 40}],
        });
        let mut f = r.clone();
        let missing = keep_rows(&mut f, &["physics".into(), "main.lua".into(), "nope.lua".into()]);
        assert_eq!(missing, vec!["nope.lua".to_string()]);
        assert!(f.get("cpu_total_ms").is_none());
        assert_eq!(f["engine_ms"].as_array().unwrap().len(), 1);
        assert_eq!(f["lua_scripts_ms"].as_array().unwrap().len(), 2);
        // A name cut by a narrow panel matches the asked names it could be.
        let mut g = json!({"lua_scripts_ms": [{"name": "inventor…", "mean": 1.0, "sd": 0.1, "n": 9}, {"name": "goreai_m…", "mean": 2.0, "sd": 0.1, "n": 9}]});
        assert!(keep_rows(&mut g, &["inventory.lua".into()]).is_empty());
        assert_eq!(g["lua_scripts_ms"].as_array().unwrap().len(), 1);
        assert_eq!(full_name("Script (", 6, &ENGINE_ROWS).as_deref(), Some("Script (server)"));
        assert_eq!(full_name("Script", 7, &ENGINE_ROWS).as_deref(), Some("Script"));
        assert_eq!(full_name("Visible", 6, &STAT_ROWS).as_deref(), Some("Visible CONE lights"));
        assert_eq!(full_name("Particle", 9, &STAT_ROWS).as_deref(), Some("Particles"));
        let c = compact_report(&r);
        assert_eq!(c["cpu_total_ms"], json!("CPU total: 20.0 ±4.0 (n 40)"));
        assert_eq!(c["lua_scripts_ms"][1], json!("main.lua #2: 0.5 ±0.1 (n 10, partial)"));
        assert_eq!(c["scene"], json!({"Bodies": 1300.0}));
        let d = json!({"cpu_total_ms": {"a": 20.0, "b": 21.0, "b_minus_a": 1.0, "plus_minus": 0.5},
                       "engine_ms": [{"name": "Script", "b": 3.0, "note": "not read under a"}], "lua_scripts_ms": []});
        assert_eq!(compact_diff(&d), vec!["CPU total: +1.000 ±0.500 (a 20.0, b 21.0)".to_string(), "Script: only read under b (3.0)".to_string()]);
    }

    #[test]
    fn diff_marks_noise() {
        let r = |cpu: f64, phys: f64| json!({"cpu_total_ms": {"mean": cpu, "sd": 1.0, "n": 100},
            "engine_ms": [{"name": "Physics", "mean": phys, "sd": 0.1, "n": 100}], "lua_scripts_ms": []});
        let one: [Vec<Value>; 2] = [vec![], vec![]];
        // Physics moves by more than the readings' error, CPU total by less.
        let d = diff(&r(20.0, 2.0), &r(20.1, 2.5), &one);
        assert_eq!(d["cpu_total_ms"]["noise"], json!(true));
        assert!(d["engine_ms"][0].get("noise").is_none());
        assert_eq!(compact_diff(&d), vec!["CPU total: within noise ±0.283 (a 20.0, b 20.1)".to_string(), "Physics: +0.500 ±0.028 (a 2.0, b 2.5)".to_string()]);
        // The rounds disagree about Physics (+1.5, -0.5): the same difference is noise.
        let d = diff(&r(20.0, 2.0), &r(20.1, 2.5), &[vec![r(20.0, 1.0), r(20.0, 3.0)], vec![r(20.1, 2.5), r(20.1, 2.5)]]);
        assert_eq!(d["engine_ms"][0]["noise"], json!(true));
        // Two rounds that agree keep it.
        let d = diff(&r(20.0, 2.0), &r(20.1, 2.5), &[vec![r(20.0, 2.0), r(20.0, 2.0)], vec![r(20.1, 2.5), r(20.1, 2.5)]]);
        assert!(d["engine_ms"][0].get("noise").is_none());
    }

    /// Prints what each capture in $PROFILER_FIXTURES reads as: raw top-down BGRA files named
    /// <name>_<width>x<height>.bgra (game captures are not kept in the repository).
    #[test]
    #[ignore]
    fn fixtures() {
        let Some(dir) = std::env::var_os("PROFILER_FIXTURES") else { return };
        for e in std::fs::read_dir(dir).unwrap().flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            let Some(dims) = name.strip_suffix(".bgra").and_then(|n| n.rsplit('_').next()) else { continue };
            let (w, h) = dims.split_once('x').unwrap();
            let (w, h): (u32, u32) = (w.parse().unwrap(), h.parse().unwrap());
            let f = read_frame(&std::fs::read(e.path()).unwrap(), w, h);
            println!("== {name}");
            let Some(f) = f else {
                println!("no panel");
                continue;
            };
            println!("cpu_total {:?}, cut_at {:?}, rejected {:?}, unknown {}", f.cpu_total, f.cut_at, f.rejected, f.unknown.len());
            println!("layout {:?} fits {} drag {:?}", f.layout, f.layout.fits(), f.layout.drag());
            for (s, n, v) in &f.rows {
                println!("  {s:6} {n:30} {v}");
            }
        }
    }

    #[test]
    fn numbers_are_strict() {
        assert_eq!(number("12.34", Some(2)), Some(12.34));
        assert_eq!(number("888", None), Some(888.0));
        assert_eq!(number("1.2", Some(2)), None);
        assert_eq!(number("1?.20", Some(2)), None);
        assert_eq!(number("12", Some(2)), None);
        assert_eq!(number("", None), None);
    }
}
