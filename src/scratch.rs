//! Scratchpad: tre buffer Markdown in RAM, scritti su disco solo quando serve
//! (chiusura finestra, cambio scheda, 5 s di inattività) e solo se cambiati.

use std::path::{Path, PathBuf};

use crate::util;

pub const TABS: usize = 3;

pub struct Scratch {
    pub dir: PathBuf,
    texts: [String; TABS],
    saved: [String; TABS],
    loaded: [bool; TABS],
    pub tab: usize,
}

impl Scratch {
    pub fn new(dir: &str) -> Self {
        Self {
            dir: PathBuf::from(dir),
            texts: Default::default(),
            saved: Default::default(),
            loaded: [false; TABS],
            tab: 0,
        }
    }

    pub fn file_name(&self, tab: usize) -> String {
        match tab {
            0 => format!("{}.md", util::today_iso()),
            1 => "snippet.md".into(),
            _ => "calcoli.md".into(),
        }
    }

    pub fn display_name(&self, tab: usize) -> String {
        match tab {
            0 => format!("{}.md", util::today_human()),
            _ => self.file_name(tab),
        }
    }

    pub fn path(&self, tab: usize) -> PathBuf {
        self.dir.join(self.file_name(tab))
    }

    /// Caricamento pigro: il file viene letto solo la prima volta che la scheda è aperta.
    pub fn text(&mut self, tab: usize) -> &str {
        if !self.loaded[tab] {
            let t = std::fs::read_to_string(self.path(tab)).unwrap_or_default();
            self.saved[tab] = t.clone();
            self.texts[tab] = t;
            self.loaded[tab] = true;
        }
        &self.texts[tab]
    }

    pub fn set_text(&mut self, tab: usize, t: String) {
        self.loaded[tab] = true;
        self.texts[tab] = t;
    }

    pub fn is_dirty(&self, tab: usize) -> bool {
        self.loaded[tab] && self.texts[tab] != self.saved[tab]
    }

    pub fn any_dirty(&self) -> bool {
        (0..TABS).any(|t| self.is_dirty(t))
    }

    /// Salva solo i buffer modificati. Un buffer vuoto mai esistito su disco non crea file.
    pub fn flush(&mut self) -> std::io::Result<()> {
        for t in 0..TABS {
            if !self.is_dirty(t) {
                continue;
            }
            let path = self.path(t);
            if self.texts[t].trim().is_empty() && !path.exists() {
                self.saved[t] = self.texts[t].clone();
                continue;
            }
            util::write_if_changed(&path, self.texts[t].as_bytes())?;
            self.saved[t] = self.texts[t].clone();
        }
        Ok(())
    }

    pub fn change_dir(&mut self, dir: &str) -> std::io::Result<()> {
        if Path::new(dir) == self.dir {
            return Ok(());
        }
        self.flush()?;
        *self = Scratch::new(dir);
        Ok(())
    }

    /// Il buffer "Appunti" è legato alla data: a mezzanotte si passa al file del nuovo giorno.
    pub fn roll_day(&mut self, last_day: &mut String) {
        let today = util::today_iso();
        if *last_day != today {
            let _ = self.flush();
            self.loaded[0] = false;
            self.texts[0].clear();
            self.saved[0].clear();
            *last_day = today;
        }
    }
}

/// Blocchi per l'anteprima: 0 paragrafo, 1-3 titoli, 4 checkbox, 5 elenco, 6 codice, 7 citazione.
pub struct Block {
    pub kind: i32,
    pub text: String,
    pub checked: bool,
}

pub fn markdown_blocks(src: &str) -> Vec<Block> {
    let mut out: Vec<Block> = Vec::new();
    let mut in_code = false;
    let mut code = String::new();
    for line in src.lines() {
        let t = line.trim_end();
        if t.trim_start().starts_with("```") {
            if in_code {
                out.push(Block { kind: 6, text: std::mem::take(&mut code), checked: false });
            }
            in_code = !in_code;
            continue;
        }
        if in_code {
            if !code.is_empty() {
                code.push('\n');
            }
            code.push_str(t);
            continue;
        }
        let s = t.trim_start();
        if s.is_empty() {
            continue;
        }
        let block = if let Some(h) = s.strip_prefix("### ") {
            Block { kind: 3, text: h.into(), checked: false }
        } else if let Some(h) = s.strip_prefix("## ") {
            Block { kind: 2, text: h.into(), checked: false }
        } else if let Some(h) = s.strip_prefix("# ") {
            Block { kind: 1, text: h.into(), checked: false }
        } else if let Some(r) = s.strip_prefix("- [ ] ").or_else(|| s.strip_prefix("* [ ] ")) {
            Block { kind: 4, text: r.into(), checked: false }
        } else if let Some(r) = s
            .strip_prefix("- [x] ")
            .or_else(|| s.strip_prefix("- [X] "))
            .or_else(|| s.strip_prefix("* [x] "))
        {
            Block { kind: 4, text: r.into(), checked: true }
        } else if let Some(r) = s.strip_prefix("- ").or_else(|| s.strip_prefix("* ")) {
            Block { kind: 5, text: r.into(), checked: false }
        } else if let Some(r) = s.strip_prefix("> ") {
            Block { kind: 7, text: r.into(), checked: false }
        } else {
            Block { kind: 0, text: strip_inline(s), checked: false }
        };
        out.push(block);
    }
    if in_code && !code.is_empty() {
        out.push(Block { kind: 6, text: code, checked: false });
    }
    out
}

fn strip_inline(s: &str) -> String {
    s.replace("**", "").replace('`', "")
}
