use serde::{Deserialize, Serialize};
use std::path::PathBuf;

use crate::util;

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct Config {
    pub hotkey_launcher: String,
    pub hotkey_scratch: String,
    pub ai_provider: usize,
    pub ai_models: [String; 4],
    pub ai_effort: String,
    pub ai_send_context: bool,
    pub ollama_url: String,
    pub scratch_dir: String,
    pub accent: usize,
    pub autostart: bool,
    pub edge_enabled: bool,
    /// Nome GDI del monitor (`\\.\DISPLAY1`); vuoto = schermo principale.
    pub edge_monitor: String,
    /// 0 sinistra, 1 destra, 2 alto, 3 basso.
    pub edge_side: u8,
    pub edge_delay_ms: u32,
    /// Passa al profilo audio successivo; vuota = disattivata.
    pub hotkey_audio: String,
    pub audio_profiles: Vec<AudioProfile>,
    /// Controllo aggiornamenti all'avvio: una richiesta a api.github.com, quindi solo con consenso.
    pub update_check: bool,
}

/// Dispositivo di uscita con volume generale e volumi per app, applicabili insieme.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct AudioProfile {
    pub name: String,
    /// ID dell'endpoint WASAPI (stabile per dispositivo); il nome serve se l'ID cambia (driver reinstallato).
    pub device_id: String,
    pub device: String,
    pub master: f32,
    pub muted: bool,
    pub apps: Vec<AppLevel>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct AppLevel {
    /// Nome dell'eseguibile in minuscolo senza estensione ("sys" = suoni di sistema).
    pub exe: String,
    pub vol: f32,
    pub muted: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            hotkey_launcher: "Alt+Space".into(),
            hotkey_scratch: "Alt+Shift+Space".into(),
            ai_provider: 0,
            // Tier minimo sufficiente per domande rapide; modificabile dall'utente.
            ai_models: ["claude-haiku-5-5".into(), String::new(), String::new(), String::new()],
            ai_effort: "low".into(),
            ai_send_context: false,
            ollama_url: "http://localhost:11434".into(),
            scratch_dir: util::documents_dir().join("Quadro").join("scratch").to_string_lossy().into_owned(),
            accent: 0,
            autostart: false,
            // Come i Widget di Windows 11: dal lato sinistro dello schermo principale.
            edge_enabled: true,
            edge_monitor: String::new(),
            edge_side: 0,
            edge_delay_ms: 300,
            // Come i programmi di cambio dispositivo più diffusi; Ctrl+Alt+lettera sarebbe AltGr sulle tastiere italiane.
            hotkey_audio: "Ctrl+Alt+F11".into(),
            audio_profiles: Vec::new(),
            update_check: false,
        }
    }
}

pub const ACCENTS: [(u8, u8, u8); 4] = [(0x4C, 0x9A, 0xFF), (0x7C, 0x8C, 0xFF), (0x3F, 0xD0, 0xB6), (0xFF, 0xB4, 0x54)];

fn path() -> PathBuf {
    util::env_path("APPDATA").unwrap_or_else(|| PathBuf::from(".")).join("Quadro").join("config.json")
}

impl Config {
    pub fn load() -> Self {
        std::fs::read(path())
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    /// Scrive su disco solo se il contenuto differisce da quello salvato.
    pub fn save(&self) -> std::io::Result<()> {
        let data = serde_json::to_vec_pretty(self).map_err(std::io::Error::other)?;
        util::write_if_changed(&path(), &data).map(|_| ())
    }

    pub fn edge_settings(&self) -> crate::edge::Settings {
        crate::edge::Settings {
            enabled: self.edge_enabled,
            monitor: self.edge_monitor.clone(),
            side: self.edge_side.min(3),
            delay_ms: self.edge_delay_ms,
        }
    }

    pub fn model(&self) -> &str {
        &self.ai_models[self.ai_provider.min(3)]
    }
}

const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";

const TASK_NAME: &str = "Quadro";

fn schtasks(args: &[&str]) -> std::io::Result<bool> {
    use std::os::windows::process::CommandExt;
    let st = std::process::Command::new("schtasks.exe").args(args).creation_flags(0x0800_0000).status()?;
    Ok(st.success())
}

/// Avvio con Windows. Se Quadro è elevato usa un'attività pianificata "con privilegi più elevati"
/// (la chiave Run non può avviare app elevate senza prompt UAC), altrimenti la chiave Run di HKCU.
pub fn set_autostart(on: bool) -> std::io::Result<()> {
    let elevated = crate::ELEVATED.load(std::sync::atomic::Ordering::Relaxed);
    if elevated {
        if on {
            let exe = std::env::current_exe()?;
            let tr = format!("\"{}\" --tray", exe.display());
            let ok = schtasks(&["/Create", "/F", "/TN", TASK_NAME, "/TR", &tr, "/SC", "ONLOGON", "/RL", "HIGHEST", "/DELAY", "0000:15"])?;
            if !ok {
                return Err(std::io::Error::other("creazione attività pianificata non riuscita"));
            }
            return set_run_key(false);
        }
        let _ = schtasks(&["/Delete", "/F", "/TN", TASK_NAME]);
    }
    set_run_key(on)
}

fn set_run_key(on: bool) -> std::io::Result<()> {
    let hkcu = winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER);
    let (key, _) = hkcu.create_subkey(RUN_KEY)?;
    let current: Option<String> = key.get_value("Quadro").ok();
    if on {
        let exe = std::env::current_exe()?;
        let val = format!("\"{}\" --tray", exe.display());
        if current.as_deref() != Some(val.as_str()) {
            key.set_value("Quadro", &val)?;
        }
    } else if current.is_some() {
        key.delete_value("Quadro")?;
    }
    Ok(())
}
