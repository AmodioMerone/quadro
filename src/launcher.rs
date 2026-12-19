//! Composizione dei risultati del launcher.

use slint::{Color, SharedString};

use crate::LaunchItem;
use crate::games::{self, App, Game};
use crate::search::Hit;

#[derive(Clone, Copy, PartialEq)]
pub enum Command {
    Dashboard,
    Scratch,
    Settings,
    Lock,
    Rebuild,
    Quit,
}

pub const COMMANDS: &[(Command, &str, &str)] = &[
    (Command::Dashboard, "Apri dashboard", "Audio, risorse e assistente"),
    (Command::Scratch, "Nuova nota", "Apre lo Scratchpad"),
    (Command::Settings, "Impostazioni", "Scorciatoie, indice, avvio automatico"),
    (Command::Lock, "Blocca il PC", "Win+L"),
    (Command::Rebuild, "Ricostruisci indice file", "Rilegge MFT o cartelle utente"),
    (Command::Quit, "Esci da Quadro", "Chiude l'app e l'icona nell'area di notifica"),
];

#[derive(Clone)]
pub enum Action {
    Game(Game),
    App(App),
    File { path: String, dir: bool },
    Cmd(Command),
    AskAi,
}

const TILES: [(u8, u8, u8); 4] = [(0xFF, 0xB4, 0x54), (0x3F, 0xD0, 0xB6), (0xA9, 0x8B, 0xFF), (0x8F, 0xC1, 0xFF)];

fn tile(i: usize) -> Color {
    let (r, g, b) = TILES[i % TILES.len()];
    Color::from_rgb_u8(r, g, b)
}

fn initials(name: &str) -> String {
    let words: Vec<&str> = name.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).collect();
    let s: String = match words.as_slice() {
        [] => "?".into(),
        [w] => w.chars().take(2).collect(),
        [a, b, ..] => a.chars().take(1).chain(b.chars().take(1)).collect(),
    };
    s.to_uppercase()
}

fn neutral() -> Color {
    Color::from_rgb_u8(0x1F, 0x24, 0x30)
}

pub struct Builder {
    pub items: Vec<LaunchItem>,
    pub actions: Vec<Action>,
    y: f32,
}

impl Builder {
    pub fn new() -> Self {
        Self { items: Vec::new(), actions: Vec::new(), y: 0.0 }
    }

    #[allow(clippy::too_many_arguments)]
    fn push(&mut self, header: &str, kind: &str, title: &str, sub: &str, badge: &str, tile: Color, hint: &str, a: Action) {
        let h = if header.is_empty() { 52.0 } else { 80.0 };
        self.items.push(LaunchItem {
            kind: kind.into(),
            title: title.into(),
            sub: sub.into(),
            badge: badge.into(),
            tile,
            header: SharedString::from(header),
            hint: hint.into(),
            y: self.y,
            h,
        });
        self.y += h;
        self.actions.push(a);
    }

    pub fn games(&mut self, list: &[&Game]) {
        for (i, g) in list.iter().enumerate() {
            let meta = if g.last_played > 0 { format!("{} · giocato di recente", g.source) } else { format!("{} · installato", g.source) };
            self.push(if i == 0 { "GIOCHI" } else { "" }, "game", &g.name, &meta, &initials(&g.name), tile(i), "", Action::Game((*g).clone()));
        }
    }

    pub fn apps(&mut self, list: &[&App]) {
        for (i, a) in list.iter().enumerate() {
            self.push(if i == 0 { "APP" } else { "" }, "app", &a.name, "Menu Start", &initials(&a.name), tile(i + 3), "", Action::App((*a).clone()));
        }
    }

    pub fn files(&mut self, header: &str, hits: &[Hit]) {
        for (i, h) in hits.iter().enumerate() {
            let parent = h.path.rsplit_once('\\').map(|(p, _)| p).unwrap_or("");
            let badge = if h.dir {
                "DIR".to_string()
            } else {
                h.name.rsplit_once('.').map(|(_, e)| e.chars().take(4).collect::<String>().to_uppercase()).unwrap_or_else(|| "FILE".into())
            };
            let kind = if h.dir { "dir" } else { "doc" };
            self.push(
                if i == 0 { header } else { "" },
                kind,
                &h.name,
                parent,
                &badge,
                neutral(),
                "",
                Action::File { path: h.path.clone(), dir: h.dir },
            );
        }
    }

    pub fn commands(&mut self, list: &[(Command, &str, &str)]) {
        for (i, (c, t, s)) in list.iter().enumerate() {
            self.push(if i == 0 { "COMANDI" } else { "" }, "cmd", t, s, "›", neutral(), "", Action::Cmd(*c));
        }
    }

    pub fn ask_ai(&mut self, q: &str) {
        self.push("ASSISTENTE AI", "ai", &format!("Chiedi all'AI: “{q}”"), "", "AI", Color::from_rgb_u8(0x1A, 0x2A, 0x44), "Tab", Action::AskAi);
    }
}

pub fn match_games<'a>(games: &'a [Game], q: &str, max: usize) -> Vec<&'a Game> {
    let mut v: Vec<(u8, &Game)> = games.iter().filter_map(|g| games::fuzzy(&g.name, q).map(|s| (s, g))).collect();
    v.sort_by_key(|(s, g)| (*s, std::cmp::Reverse(g.last_played)));
    v.into_iter().take(max).map(|(_, g)| g).collect()
}

pub fn match_apps<'a>(apps: &'a [App], q: &str, max: usize) -> Vec<&'a App> {
    if q.trim().is_empty() {
        return apps.iter().take(max).collect();
    }
    let mut v: Vec<(u8, &App)> = apps.iter().filter_map(|a| games::fuzzy(&a.name, q).map(|s| (s, a))).collect();
    v.sort_by_key(|(s, a)| (*s, a.name.len()));
    v.into_iter().take(max).map(|(_, a)| a).collect()
}

pub fn match_commands(q: &str, max: usize) -> Vec<(Command, &'static str, &'static str)> {
    COMMANDS
        .iter()
        .filter(|(_, t, _)| games::fuzzy(t, q).is_some())
        .take(max)
        .copied()
        .collect()
}
