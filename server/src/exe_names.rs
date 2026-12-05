//! Turning bare teardown.exe offsets into "inside function X".
//!
//! A teardown.exe's exception table (.pdata, not encrypted on disk) gives each offset's enclosing
//! function. Names come from per-build tables in server/names/<exe>-<PE timestamp>.tsv (compiled
//! in through name_tables.rs, which tools/port_names.py regenerates). A table is used only for
//! the exact exe and build it was made for; any other build gets function starts only.
//!
//! A table line is: RVA, name, how it got to this build ("found" when named in this build, "same"
//! or "changed ..." when ported from another build), and where the name came from (method tag and
//! a note). The first table (teardown.exe 0x6ae468bd) is Teardown-PhysX's reverse-engineered list
//! (https://github.com/slopkhayzo/Teardown-PhysX, MIT licence); the 0x6afda5ed / 0x6afda615
//! tables add names found in this repository (see README, "Function names").

use crate::name_tables::TABLES;
use std::path::Path;

pub struct Exe {
    pub stamp: u32,
    funcs: Vec<(u32, u32, u32)>, // begin, end, start of the function it belongs to (chained unwind info), sorted
    names: Vec<(u32, String, bool)>, // rva, name, matched unchanged (false: ported to changed code)
    pub table: Option<&'static str>,
}

fn u16_at(d: &[u8], o: usize) -> Option<u32> {
    d.get(o..o + 2).map(|b| u16::from_le_bytes([b[0], b[1]]) as u32)
}
fn u32_at(d: &[u8], o: usize) -> Option<u32> {
    d.get(o..o + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

/// The table for an exe file name and build, if there is one.
fn table_for(file: &str, stamp: u32) -> Option<&'static str> {
    TABLES.iter().find(|t| t.0.eq_ignore_ascii_case(file) && t.1 == stamp).map(|t| t.2)
}

/// Builds that have a table: "teardown.exe 0x6ae468bd", ...
pub fn known_builds() -> Vec<String> {
    TABLES.iter().map(|t| format!("{} {:#010x}", t.0, t.1)).collect()
}

pub fn load(path: &Path) -> Option<Exe> {
    let d = std::fs::read(path).ok()?;
    let pe = u32_at(&d, 0x3c)? as usize;
    let stamp = u32_at(&d, pe + 8)?;
    let nsec = u16_at(&d, pe + 6)? as usize;
    let opt_size = u16_at(&d, pe + 20)? as usize;
    let opt = pe + 24;
    let (exc_rva, exc_size) = (u32_at(&d, opt + 112 + 3 * 8)?, u32_at(&d, opt + 116 + 3 * 8)?);
    let mut file_off = None;
    for i in 0..nsec {
        let s = opt + opt_size + i * 40;
        let (vsize, va, rsize, rptr) = (u32_at(&d, s + 8)?, u32_at(&d, s + 12)?, u32_at(&d, s + 16)?, u32_at(&d, s + 20)?);
        if exc_rva >= va && exc_rva < va + vsize.max(rsize) {
            file_off = Some((rptr + exc_rva - va) as usize);
        }
    }
    let base = file_off?;
    let rva_off = |rva: u32| -> Option<usize> {
        (0..nsec).find_map(|i| {
            let s = opt + opt_size + i * 40;
            let (vsize, va, rsize, rptr) = (u32_at(&d, s + 8)?, u32_at(&d, s + 12)?, u32_at(&d, s + 16)?, u32_at(&d, s + 20)?);
            (rva >= va && rva < va + vsize.max(rsize)).then(|| (rptr + rva - va) as usize)
        })
    };
    let entries: Vec<(u32, u32, u32)> = (0..exc_size as usize / 12)
        .filter_map(|i| Some((u32_at(&d, base + i * 12)?, u32_at(&d, base + i * 12 + 4)?, u32_at(&d, base + i * 12 + 8)?)))
        .filter(|e| e.0 != 0)
        .collect();
    // A function split into chunks has one entry per chunk; a later chunk's unwind info ends with
    // the entry it continues (UNW_FLAG_CHAININFO). Follow those back to the function's start.
    let parent = |unwind: u32| -> Option<u32> {
        if unwind & 1 != 0 {
            return u32_at(&d, rva_off(unwind & !1)?);
        }
        let o = rva_off(unwind)?;
        let (flags, ncodes) = (*d.get(o)? >> 3, *d.get(o + 2)? as usize);
        (flags & 4 != 0).then(|| u32_at(&d, o + 4 + 2 * ((ncodes + 1) & !1))).flatten()
    };
    let by_start: std::collections::HashMap<u32, u32> = entries.iter().map(|e| (e.0, e.2)).collect();
    let mut funcs: Vec<(u32, u32, u32)> = entries
        .iter()
        .map(|&(b, e, u)| {
            let (mut root, mut unwind) = (b, u);
            for _ in 0..8 {
                match parent(unwind) {
                    Some(p) if p != root && by_start.contains_key(&p) => {
                        root = p;
                        unwind = by_start[&p];
                    }
                    _ => break,
                }
            }
            (b, e, root)
        })
        .collect();
    funcs.sort();
    // A crash report's copy is named teardown.exe whichever exe crashed; try the file's own name first.
    let file = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let table = table_for(&file, stamp).or_else(|| table_for("teardown.exe", stamp)).or_else(|| table_for("teardown_modtest.exe", stamp));
    let mut names: Vec<(u32, String, bool)> = table
        .map(|t| {
            t.lines()
                .filter(|l| !l.starts_with('#') && !l.trim().is_empty())
                .filter_map(|l| {
                    let mut p = l.split('\t');
                    let rva = u32::from_str_radix(p.next()?.trim_start_matches("0x"), 16).ok()?;
                    let name = p.next()?.to_string();
                    // "found" (named in this build) or "same": the code the name was given to
                    let same = p.next().map(|h| !h.starts_with("changed")).unwrap_or(true);
                    Some((rva, name, same))
                })
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    Some(Exe { stamp, funcs, names, table })
}

impl Exe {
    /// "in ShapeInterpTransform+0x1a", "in fn 0x2dd20", or "" outside every function.
    pub fn describe(&self, rva: u32) -> String {
        let i = self.funcs.partition_point(|f| f.0 <= rva);
        let ported = |same: bool| if same { "" } else { ", name ported to changed code" };
        if i == 0 || rva >= self.funcs[i - 1].1 {
            // No unwind entry: a leaf function (no calls, no saved registers) between two others.
            // Named leaf functions start after the previous entry and before rva.
            let after = if i == 0 { 0 } else { self.funcs[i - 1].1 };
            let j = self.names.partition_point(|n| n.0 <= rva);
            if j > 0 {
                let (start, name, same) = &self.names[j - 1];
                if *start >= after && rva - start < 0x400 {
                    return format!("in {name}+{:#x}, a leaf function{}", rva - start, ported(*same));
                }
            }
            return String::new();
        }
        let (begin, _, root) = self.funcs[i - 1];
        let j = self.names.partition_point(|n| n.0 < root);
        if let Some((start, name, same)) = self.names.get(j).filter(|n| n.0 == root) {
            if *start == begin {
                return format!("in {name}+{:#x}{}", rva - start, ported(*same));
            }
            // A chunk can sit anywhere (cold code is moved away): count from the chunk's start.
            return format!("in {name}, a later chunk ({begin:#x}+{:#x}){}", rva - begin, ported(*same));
        }
        if root != begin {
            return format!("in fn {root:#x} (chunk {begin:#x})");
        }
        format!("in fn {begin:#x}")
    }
}

#[cfg(test)]
mod tests {
    // Uses the save_game_code copy of the multiplayer test exe when this machine has one.
    #[test]
    fn describes_starts_chunks_and_leaf_functions() {
        let Ok(dir) = std::env::var("LOCALAPPDATA") else { return };
        let p = std::path::Path::new(&dir).join("Teardown/mcp_code/teardown_modtest-6afda615.exe");
        let Some(e) = super::load(&p) else { return };
        assert!(e.table.is_some());
        assert_eq!(e.describe(0x2da40 + 0x10), "in ApplyBodyImpulseImpl+0x10");
        assert_eq!(e.describe(0x2da6f + 4), "in ApplyBodyImpulseImpl, a later chunk (0x2da6f+0x4)");
        assert_eq!(e.describe(0x171d10 + 2), "in InputSlotMerge+0x2, a leaf function");
        assert_eq!(e.describe(0x855e0 + 1), "in fn 0x855e0");
    }
}
