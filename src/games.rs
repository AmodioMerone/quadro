//! Giochi installati (Steam, Epic, GOG) e app del menu Start. Solo letture.

use std::path::{Path, PathBuf};

use winreg::RegKey;
use winreg::enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_32KEY};

use crate::util;

#[derive(Clone)]
pub struct Game {
    pub name: String,
    pub source: &'static str,
    pub launch: String,
    pub folder: Option<String>,
    pub last_played: u64,
}

#[derive(Clone)]
pub struct App {
    pub name: String,
    pub path: String,
}

pub fn scan_games() -> Vec<Game> {
    let mut v = steam();
    v.extend(epic());
    v.extend(gog());
    v.sort_by(|a, b| b.last_played.cmp(&a.last_played).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
    v.dedup_by(|a, b| a.name.eq_ignore_ascii_case(&b.name));
    v
}

/// Valori `"chiave"  "valore"` di un file VDF/ACF di Steam.
fn vdf_values<'a>(text: &'a str, key: &str) -> Vec<&'a str> {
    let mut out = Vec::new();
    for line in text.lines() {
        let mut parts = line.split('"').filter(|s| !s.trim().is_empty());
        if let (Some(k), Some(v)) = (parts.next(), parts.next())
            && k.eq_ignore_ascii_case(key)
        {
            out.push(v);
        }
    }
    out
}

fn steam() -> Vec<Game> {
    let Ok(key) = RegKey::predef(HKEY_CURRENT_USER).open_subkey(r"Software\Valve\Steam") else { return vec![] };
    let Ok(root) = key.get_value::<String, _>("SteamPath") else { return vec![] };
    let root = PathBuf::from(root.replace('/', "\\"));
    let mut libs = vec![root.clone()];
    if let Ok(t) = std::fs::read_to_string(root.join("steamapps").join("libraryfolders.vdf")) {
        for p in vdf_values(&t, "path") {
            let p = PathBuf::from(p.replace("\\\\", "\\"));
            if !libs.contains(&p) {
                libs.push(p);
            }
        }
    }
    let mut out = Vec::new();
    for lib in libs {
        let apps = lib.join("steamapps");
        let Ok(rd) = std::fs::read_dir(&apps) else { continue };
        for de in rd.flatten() {
            let fname = de.file_name().to_string_lossy().to_lowercase();
            if !(fname.starts_with("appmanifest_") && fname.ends_with(".acf")) {
                continue;
            }
            let Ok(t) = std::fs::read_to_string(de.path()) else { continue };
            let (Some(id), Some(name)) = (vdf_values(&t, "appid").first().copied(), vdf_values(&t, "name").first().copied()) else {
                continue;
            };
            let low = name.to_lowercase();
            if id == "228980" || low.contains("redistributable") || low.starts_with("proton") || low.contains("steam linux runtime") {
                continue;
            }
            let last = vdf_values(&t, "LastPlayed").first().and_then(|s| s.parse().ok()).unwrap_or(0);
            let folder = vdf_values(&t, "installdir").first().map(|d| apps.join("common").join(d).to_string_lossy().into_owned());
            out.push(Game {
                name: name.to_string(),
                source: "Steam",
                launch: format!("steam://rungameid/{id}"),
                folder,
                last_played: last,
            });
        }
    }
    out
}

fn epic() -> Vec<Game> {
    let Some(pd) = util::env_path("ProgramData") else { return vec![] };
    let dir = pd.join("Epic").join("EpicGamesLauncher").join("Data").join("Manifests");
    let Ok(rd) = std::fs::read_dir(dir) else { return vec![] };
    let mut out = Vec::new();
    for de in rd.flatten() {
        if de.path().extension().is_none_or(|e| !e.eq_ignore_ascii_case("item")) {
            continue;
        }
        let Ok(b) = std::fs::read(de.path()) else { continue };
        let Ok(j) = serde_json::from_slice::<serde_json::Value>(&b) else { continue };
        let s = |k: &str| j.get(k).and_then(|v| v.as_str()).unwrap_or_default().to_string();
        let (name, ns, item, app) = (s("DisplayName"), s("CatalogNamespace"), s("CatalogItemId"), s("AppName"));
        if name.is_empty() || app.is_empty() {
            continue;
        }
        let is_app = j.get("bIsApplication").and_then(|v| v.as_bool()).unwrap_or(true);
        if !is_app {
            continue;
        }
        let loc = s("InstallLocation");
        out.push(Game {
            name,
            source: "Epic Games",
            launch: format!("com.epicgames.launcher://apps/{ns}%3A{item}%3A{app}?action=launch&silent=true"),
            folder: (!loc.is_empty()).then_some(loc),
            last_played: 0,
        });
    }
    out
}

fn gog() -> Vec<Game> {
    let hklm = RegKey::predef(HKEY_LOCAL_MACHINE);
    let Ok(games) = hklm.open_subkey_with_flags(r"SOFTWARE\GOG.com\Games", KEY_READ | KEY_WOW64_32KEY) else { return vec![] };
    let mut out = Vec::new();
    for id in games.enum_keys().flatten() {
        let Ok(k) = games.open_subkey(&id) else { continue };
        let name: String = k.get_value("gameName").unwrap_or_default();
        let exe: String = k.get_value("exe").unwrap_or_default();
        if name.is_empty() || exe.is_empty() || !Path::new(&exe).exists() {
            continue;
        }
        let folder: Option<String> = k.get_value("path").ok();
        out.push(Game { name, source: "GOG", launch: exe, folder, last_played: 0 });
    }
    out
}

pub fn scan_apps() -> Vec<App> {
    let mut roots = Vec::new();
    if let Some(p) = util::env_path("ProgramData") {
        roots.push(p.join(r"Microsoft\Windows\Start Menu\Programs"));
    }
    if let Some(p) = util::env_path("APPDATA") {
        roots.push(p.join(r"Microsoft\Windows\Start Menu\Programs"));
    }
    let mut out: Vec<App> = Vec::new();
    let mut stack = roots;
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        for de in rd.flatten() {
            let p = de.path();
            if p.is_dir() {
                stack.push(p);
                continue;
            }
            let is_link = p.extension().is_some_and(|e| e.eq_ignore_ascii_case("lnk") || e.eq_ignore_ascii_case("url"));
            if !is_link {
                continue;
            }
            let name = p.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
            let low = name.to_lowercase();
            if ["uninstall", "disinstalla", "readme", "leggimi", "help", "guida", "website", "sito web"]
                .iter()
                .any(|w| low.contains(w))
            {
                continue;
            }
            if out.iter().any(|a| a.name.eq_ignore_ascii_case(&name)) {
                continue;
            }
            out.push(App { name, path: p.to_string_lossy().into_owned() });
        }
    }
    out.sort_by_key(|a| a.name.to_lowercase());
    out
}

/// Tutti i termini della query sono contenuti nel nome (case-insensitive). Restituisce un punteggio.
pub fn fuzzy(name: &str, q: &str) -> Option<u8> {
    let n = name.to_lowercase();
    let q = q.trim().to_lowercase();
    if q.is_empty() {
        return Some(5);
    }
    if n.starts_with(&q) {
        return Some(0);
    }
    if n.split(|c: char| !c.is_alphanumeric()).any(|w| w.starts_with(&q)) {
        return Some(1);
    }
    if n.contains(&q) {
        return Some(2);
    }
    // Acronimo: "gta" → "Grand Theft Auto"
    let initials: String = n.split(|c: char| !c.is_alphanumeric()).filter_map(|w| w.chars().next()).collect();
    if initials.starts_with(&q) {
        return Some(2);
    }
    if q.split_whitespace().all(|t| n.contains(t)) {
        return Some(3);
    }
    None
}
