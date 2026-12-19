//! Modalità limitata (senza amministratore): scansione in sola lettura delle cartelle utente.

use std::os::windows::fs::MetadataExt;
use std::path::PathBuf;

use super::{NONE, Volume};
use crate::util;

const ATTR_HIDDEN: u32 = 0x2;
const ATTR_SYSTEM: u32 = 0x4;
const ATTR_REPARSE: u32 = 0x400;
const SKIP_DIRS: &[&str] = &["appdata", "node_modules", ".git", "$recycle.bin", "__pycache__", ".cache", "target"];

pub fn default_roots() -> Vec<PathBuf> {
    let mut v = Vec::new();
    if let Some(p) = util::env_path("USERPROFILE") {
        v.push(p);
    }
    if let Some(p) = util::env_path("ProgramData") {
        v.push(p.join("Microsoft").join("Windows").join("Start Menu"));
    }
    if let Some(p) = util::env_path("APPDATA") {
        v.push(p.join("Microsoft").join("Windows").join("Start Menu"));
    }
    if let Some(p) = util::env_path("PUBLIC") {
        v.push(p.join("Desktop"));
    }
    v
}

pub fn scan(roots: &[PathBuf]) -> Volume {
    let mut vol = Volume::new("", false);
    let mut next: u32 = 0;
    let mut stack: Vec<(PathBuf, u32)> = Vec::new();
    for r in roots.iter().filter(|r| r.is_dir()) {
        vol.set(next, NONE, &r.to_string_lossy(), true, false);
        stack.push((r.clone(), next));
        next += 1;
    }
    while let Some((dir, idx)) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        for de in rd.flatten() {
            let Ok(md) = de.metadata() else { continue };
            let attrs = md.file_attributes();
            let name = de.file_name().to_string_lossy().into_owned();
            let is_dir = md.is_dir();
            let hidden = attrs & (ATTR_HIDDEN | ATTR_SYSTEM) != 0;
            vol.set(next, idx, &name, is_dir, hidden);
            if is_dir && attrs & ATTR_REPARSE == 0 && !SKIP_DIRS.iter().any(|s| name.eq_ignore_ascii_case(s)) {
                stack.push((de.path(), next));
            }
            next += 1;
        }
    }
    vol.shrink();
    vol
}
