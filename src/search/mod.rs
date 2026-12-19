//! Indice dei nomi di file in RAM, stile Everything.
//! - Con privilegi di amministratore: lettura diretta della MFT (FSCTL_ENUM_USN_DATA) e
//!   aggiornamento incrementale dal journal USN, senza mai scrivere un indice su disco.
//! - Senza privilegi: scansione delle cartelle utente (sola lettura).

mod ntfs;
#[cfg(test)]
mod tests;
mod walk;

use std::collections::BinaryHeap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

pub const NONE: u32 = u32::MAX;
const F_USED: u16 = 1;
const F_DIR: u16 = 2;
const F_HIDDEN: u16 = 4;

#[derive(Clone, Copy, Default)]
struct Entry {
    parent: u32,
    name_off: u32,
    name_len: u16,
    flags: u16,
}

pub struct Volume {
    /// "C:" per NTFS; per la scansione ogni radice è un'entry con il percorso completo.
    label: String,
    ntfs: bool,
    entries: Vec<Entry>,
    names: Vec<u8>,
    garbage: usize,
    count: usize,
}

impl Volume {
    fn new(label: &str, ntfs: bool) -> Self {
        Self { label: label.into(), ntfs, entries: Vec::new(), names: Vec::new(), garbage: 0, count: 0 }
    }

    fn set(&mut self, idx: u32, parent: u32, name: &str, dir: bool, hidden: bool) {
        let i = idx as usize;
        if i >= self.entries.len() {
            self.entries.resize(i + 1, Entry::default());
        }
        let flags = F_USED | if dir { F_DIR } else { 0 } | if hidden { F_HIDDEN } else { 0 };
        let e = self.entries[i];
        let bytes = name.as_bytes();
        let len = bytes.len().min(u16::MAX as usize);
        if e.flags & F_USED != 0 {
            if self.name_of(&e) == &bytes[..len] {
                self.entries[i].parent = parent;
                self.entries[i].flags = flags;
                return;
            }
            self.garbage += e.name_len as usize;
        } else {
            self.count += 1;
        }
        let off = self.names.len() as u32;
        self.names.extend_from_slice(&bytes[..len]);
        self.entries[i] = Entry { parent, name_off: off, name_len: len as u16, flags };
    }

    fn remove(&mut self, idx: u32) {
        if let Some(e) = self.entries.get_mut(idx as usize)
            && e.flags & F_USED != 0
        {
            self.garbage += e.name_len as usize;
            e.flags = 0;
            self.count -= 1;
        }
    }

    /// Ricompatta l'arena dei nomi quando i rinomini/eliminazioni ne hanno sprecato un terzo.
    fn maybe_compact(&mut self) {
        if self.garbage < 1 << 20 || self.garbage * 3 < self.names.len() {
            return;
        }
        let mut names = Vec::with_capacity(self.names.len() - self.garbage);
        for e in self.entries.iter_mut().filter(|e| e.flags & F_USED != 0) {
            let s = e.name_off as usize;
            let off = names.len() as u32;
            names.extend_from_slice(&self.names[s..s + e.name_len as usize]);
            e.name_off = off;
        }
        self.names = names;
        self.garbage = 0;
    }

    fn shrink(&mut self) {
        self.entries.shrink_to_fit();
        self.names.shrink_to_fit();
    }

    #[inline]
    fn name_of(&self, e: &Entry) -> &[u8] {
        let s = e.name_off as usize;
        &self.names[s..s + e.name_len as usize]
    }

    fn path(&self, idx: u32) -> String {
        let mut parts: Vec<&[u8]> = Vec::with_capacity(16);
        let mut cur = idx;
        for _ in 0..512 {
            let Some(e) = self.entries.get(cur as usize) else { break };
            if e.flags & F_USED == 0 {
                break;
            }
            // Radice NTFS: record 5, nome "."
            if self.ntfs && (cur == 5 || e.parent == cur) {
                break;
            }
            parts.push(self.name_of(e));
            if e.parent == NONE {
                break;
            }
            cur = e.parent;
        }
        let mut out = if self.ntfs { self.label.clone() } else { String::new() };
        for (i, p) in parts.iter().rev().enumerate() {
            if self.ntfs || i > 0 {
                out.push('\\');
            }
            out.push_str(&String::from_utf8_lossy(p));
        }
        out
    }
}

pub struct Hit {
    pub name: String,
    pub path: String,
    pub dir: bool,
}

#[derive(Default, Clone, Copy, PartialEq)]
pub enum Kind {
    #[default]
    All,
    Documents,
}

const DOC_EXT: &[&str] = &[
    "pdf", "doc", "docx", "odt", "rtf", "txt", "md", "xls", "xlsx", "ods", "csv", "ppt", "pptx", "odp", "epub",
];

struct Query {
    terms: Vec<Vec<u8>>,
    globs: Vec<Vec<u8>>,
    lower_unicode: Vec<String>,
    exts: Vec<Vec<u8>>,
    only_dirs: bool,
    only_files: bool,
    whole: Vec<u8>,
}

impl Query {
    fn parse(q: &str, kind: Kind) -> Self {
        let mut s = Query {
            terms: vec![],
            globs: vec![],
            lower_unicode: vec![],
            exts: vec![],
            only_dirs: false,
            only_files: false,
            whole: vec![],
        };
        let mut plain = Vec::new();
        for tok in split_quoted(q) {
            let lt = tok.to_lowercase();
            if let Some(e) = lt.strip_prefix("ext:") {
                s.exts.extend(e.split([';', ',']).filter(|x| !x.is_empty()).map(|x| x.trim_start_matches('.').as_bytes().to_vec()));
            } else if lt == "dir:" || lt == "folder:" || lt == "cartella:" {
                s.only_dirs = true;
            } else if lt == "file:" {
                s.only_files = true;
            } else if lt.contains('*') || lt.contains('?') {
                s.globs.push(lt.into_bytes());
            } else if lt.is_ascii() {
                plain.push(lt.clone());
                s.terms.push(lt.into_bytes());
            } else {
                plain.push(lt.clone());
                s.lower_unicode.push(lt);
            }
        }
        if kind == Kind::Documents && s.exts.is_empty() {
            s.exts = DOC_EXT.iter().map(|e| e.as_bytes().to_vec()).collect();
            s.only_files = true;
        }
        s.whole = plain.join(" ").into_bytes();
        s
    }

    fn is_empty(&self) -> bool {
        self.terms.is_empty() && self.globs.is_empty() && self.lower_unicode.is_empty() && self.exts.is_empty()
    }

    /// Restituisce la classe di rilevanza (più bassa = migliore) o None se non corrisponde.
    #[inline]
    fn matches(&self, name: &[u8], dir: bool) -> Option<u8> {
        if (self.only_dirs && !dir) || (self.only_files && dir) {
            return None;
        }
        if !self.exts.is_empty() {
            if dir {
                return None;
            }
            let ext = {
                let p = memchr::memrchr(b'.', name)?;
                &name[p + 1..]
            };
            if !self.exts.iter().any(|e| e.eq_ignore_ascii_case(ext)) {
                return None;
            }
        }
        let mut class = 3u8;
        for (i, t) in self.terms.iter().enumerate() {
            let pos = find_ci(name, t)?;
            if i == 0 {
                class = if pos == 0 {
                    if name.len() == t.len() || stem_len(name) == t.len() { 0 } else { 1 }
                } else if !name[pos - 1].is_ascii_alphanumeric() {
                    2
                } else {
                    3
                };
            }
        }
        for g in &self.globs {
            if !glob_ci(g, name) {
                return None;
            }
            class = class.min(2);
        }
        if !self.lower_unicode.is_empty() {
            let low = String::from_utf8_lossy(name).to_lowercase();
            for t in &self.lower_unicode {
                let p = low.find(t.as_str())?;
                if self.terms.is_empty() {
                    class = if p == 0 { 1 } else { 3 };
                }
            }
        }
        if self.terms.len() > 1 && find_ci(name, &self.whole).is_some() {
            class = class.min(1);
        }
        Some(class)
    }
}

fn stem_len(name: &[u8]) -> usize {
    memchr::memrchr(b'.', name).unwrap_or(name.len())
}

fn split_quoted(q: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    for c in q.chars() {
        match c {
            '"' => quoted = !quoted,
            c if c.is_whitespace() && !quoted => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            }
            c => cur.push(c),
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// Ricerca case-insensitive ASCII; `needle` è già minuscolo.
#[inline]
fn find_ci(hay: &[u8], needle: &[u8]) -> Option<usize> {
    let n = needle.len();
    if n == 0 {
        return Some(0);
    }
    if n > hay.len() {
        return None;
    }
    let f = needle[0];
    let fu = f.to_ascii_uppercase();
    let last = hay.len() - n;
    let mut i = 0;
    while i <= last {
        let p = memchr::memchr2(f, fu, &hay[i..=last])?;
        let at = i + p;
        if hay[at + 1..at + n].eq_ignore_ascii_case(&needle[1..]) {
            return Some(at);
        }
        i = at + 1;
    }
    None
}

fn glob_ci(p: &[u8], s: &[u8]) -> bool {
    let (mut pi, mut si) = (0, 0);
    let (mut star, mut mark) = (usize::MAX, 0);
    while si < s.len() {
        if pi < p.len() && (p[pi] == b'?' || p[pi].eq_ignore_ascii_case(&s[si])) {
            pi += 1;
            si += 1;
        } else if pi < p.len() && p[pi] == b'*' {
            star = pi;
            pi += 1;
            mark = si;
        } else if star != usize::MAX {
            pi = star + 1;
            mark += 1;
            si = mark;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == b'*' {
        pi += 1;
    }
    pi == p.len()
}

const NOISY: &[&str] = &[
    "\\windows\\",
    "\\appdata\\",
    "\\$recycle.bin",
    "\\node_modules\\",
    "\\.git\\",
    "\\programdata\\",
    "\\system volume information",
    "\\windows.old\\",
];

pub struct Index {
    vols: RwLock<Vec<RwLock<Volume>>>,
    pub status: Mutex<String>,
    pub building: AtomicBool,
    generation: AtomicU64,
    built_at: Mutex<Option<Instant>>,
    full: AtomicBool,
}

impl Index {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            vols: RwLock::new(Vec::new()),
            status: Mutex::new("Indice non ancora avviato".into()),
            building: AtomicBool::new(false),
            generation: AtomicU64::new(0),
            built_at: Mutex::new(None),
            full: AtomicBool::new(false),
        })
    }

    pub fn total(&self) -> usize {
        self.vols.read().unwrap().iter().map(|v| v.read().unwrap().count).sum()
    }

    pub fn is_full(&self) -> bool {
        self.full.load(Ordering::Relaxed)
    }

    fn set_status(&self, s: String) {
        *self.status.lock().unwrap() = s;
    }

    /// Avvia (o riavvia) la costruzione dell'indice in background.
    pub fn build(self: &Arc<Self>, elevated: bool) {
        if self.building.swap(true, Ordering::SeqCst) {
            return;
        }
        let gen_ = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
        let me = self.clone();
        std::thread::Builder::new()
            .name("index-build".into())
            .spawn(move || {
                let t0 = Instant::now();
                me.set_status("Indicizzazione in corso…".into());
                let mut vols = Vec::new();
                let mut watchers = Vec::new();
                let mut full = false;
                if elevated {
                    for letter in ntfs::ntfs_drives() {
                        me.set_status(format!("Lettura MFT di {letter}:…"));
                        match ntfs::enumerate(letter) {
                            Ok((vol, journal)) => {
                                watchers.push((vols.len(), letter, journal));
                                vols.push(vol);
                                full = true;
                            }
                            Err(e) => me.set_status(format!("{letter}: lettura MFT non riuscita ({e})")),
                        }
                    }
                }
                if !full {
                    vols.push(walk::scan(&walk::default_roots()));
                }
                *me.vols.write().unwrap() = vols.into_iter().map(RwLock::new).collect();
                me.full.store(full, Ordering::Relaxed);
                *me.built_at.lock().unwrap() = Some(Instant::now());
                let total = me.total();
                let mode = if full { "MFT + journal USN, aggiornamento in tempo reale" } else { "cartelle utente" };
                me.set_status(format!(
                    "{} elementi indicizzati in {:.1} s ({mode})",
                    crate::util::it_int(total as u64),
                    t0.elapsed().as_secs_f32()
                ));
                me.building.store(false, Ordering::SeqCst);
                for (slot, letter, journal) in watchers {
                    let me2 = me.clone();
                    let _ = std::thread::Builder::new()
                        .name(format!("usn-{letter}"))
                        .stack_size(256 * 1024)
                        .spawn(move || ntfs::watch(me2, slot, letter, journal, gen_));
                }
            })
            .ok();
    }

    /// In modalità limitata riscansiona se l'indice ha più di 10 minuti (sola lettura).
    pub fn refresh_if_stale(self: &Arc<Self>) {
        if self.is_full() || self.building.load(Ordering::Relaxed) {
            return;
        }
        let stale = self.built_at.lock().unwrap().is_none_or(|t| t.elapsed() > Duration::from_secs(600));
        if stale {
            self.build(false);
        }
    }

    fn current_gen(&self) -> u64 {
        self.generation.load(Ordering::SeqCst)
    }

    fn with_volume<R>(&self, slot: usize, f: impl FnOnce(&mut Volume) -> R) -> Option<R> {
        let vols = self.vols.read().unwrap();
        let v = vols.get(slot)?;
        let mut g = v.write().unwrap();
        Some(f(&mut g))
    }

    pub fn search(&self, q: &str, kind: Kind, limit: usize) -> Vec<Hit> {
        let query = Query::parse(q, kind);
        if query.is_empty() {
            return Vec::new();
        }
        const K: usize = 400;
        let vols = self.vols.read().unwrap();
        // (classe, lunghezza nome, volume, indice): heap dei K migliori
        let mut best: BinaryHeap<(u8, u16, u16, u32)> = BinaryHeap::new();
        let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(2).clamp(1, 4);
        for (vi, v) in vols.iter().enumerate() {
            let v = v.read().unwrap();
            let n = v.entries.len();
            let chunk = n.div_ceil(threads).max(1);
            let partials: Vec<BinaryHeap<(u8, u16, u16, u32)>> = std::thread::scope(|s| {
                let hs: Vec<_> = (0..threads)
                    .map(|t| {
                        let v = &*v;
                        let query = &query;
                        s.spawn(move || {
                            let mut h = BinaryHeap::new();
                            let lo = (t * chunk).min(n);
                            let hi = ((t + 1) * chunk).min(n);
                            for i in lo..hi {
                                let e = &v.entries[i];
                                if e.flags & F_USED == 0 {
                                    continue;
                                }
                                let name = v.name_of(e);
                                if let Some(c) = query.matches(name, e.flags & F_DIR != 0) {
                                    let c = c + if e.flags & F_HIDDEN != 0 { 4 } else { 0 };
                                    let key = (c, e.name_len, vi as u16, i as u32);
                                    if h.len() < K {
                                        h.push(key);
                                    } else if key < *h.peek().unwrap() {
                                        h.pop();
                                        h.push(key);
                                    }
                                }
                            }
                            h
                        })
                    })
                    .collect();
                hs.into_iter().map(|h| h.join().unwrap_or_default()).collect()
            });
            for h in partials {
                for key in h {
                    if best.len() < K {
                        best.push(key);
                    } else if key < *best.peek().unwrap() {
                        best.pop();
                        best.push(key);
                    }
                }
            }
        }
        let mut scored: Vec<(u8, u16, Hit)> = best
            .into_iter()
            .map(|(c, len, vi, i)| {
                let v = vols[vi as usize].read().unwrap();
                let e = v.entries[i as usize];
                let path = v.path(i);
                let low = path.to_lowercase();
                let penalty = if NOISY.iter().any(|n| low.contains(n)) { 3 } else { 0 };
                let hit = Hit { name: String::from_utf8_lossy(v.name_of(&e)).into_owned(), path, dir: e.flags & F_DIR != 0 };
                (c + penalty, len, hit)
            })
            .collect();
        scored.sort_by_key(|a| (a.0, a.1));
        scored.into_iter().take(limit).map(|x| x.2).collect()
    }
}
