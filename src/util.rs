use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::core::{HSTRING, w};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

pub fn from_wide(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

/// Data locale (anno, mese, giorno).
pub fn today() -> (u16, u16, u16) {
    let st = unsafe { GetLocalTime() };
    (st.wYear, st.wMonth, st.wDay)
}

pub fn today_iso() -> String {
    let (y, m, d) = today();
    format!("{y:04}-{m:02}-{d:02}")
}

pub fn today_human() -> String {
    const MESI: [&str; 12] = ["gen", "feb", "mar", "apr", "mag", "giu", "lug", "ago", "set", "ott", "nov", "dic"];
    let (y, m, d) = today();
    format!("{d} {} {y}", MESI[(m.clamp(1, 12) - 1) as usize])
}

pub fn env_path(var: &str) -> Option<PathBuf> {
    std::env::var_os(var).map(PathBuf::from)
}

pub fn documents_dir() -> PathBuf {
    env_path("USERPROFILE").unwrap_or_else(|| PathBuf::from("C:\\")).join("Documents")
}

pub fn is_elevated() -> bool {
    unsafe {
        let mut token = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
            return false;
        }
        let mut elev = TOKEN_ELEVATION::default();
        let mut len = 0u32;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            Some(&mut elev as *mut _ as *mut _),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut len,
        )
        .is_ok();
        let _ = CloseHandle(token);
        ok && elev.TokenIsElevated != 0
    }
}

/// Rilancia l'eseguibile corrente con UAC. Restituisce true se l'utente ha accettato.
pub fn relaunch_elevated() -> bool {
    let Ok(exe) = std::env::current_exe() else { return false };
    let exe = HSTRING::from(exe.as_os_str());
    let r = unsafe { ShellExecuteW(None, w!("runas"), &exe, w!("--restart"), None, SW_SHOWNORMAL) };
    r.0 as isize > 32
}

/// Apre file, cartelle o URI (steam://, com.epicgames…) con l'applicazione associata.
/// Se Quadro è elevato, passa da explorer.exe così il programma avviato NON eredita i privilegi.
pub fn shell_open(target: &str) {
    if crate::ELEVATED.load(std::sync::atomic::Ordering::Relaxed) {
        let _ = Command::new("explorer.exe").raw_arg(quote(target)).creation_flags(CREATE_NO_WINDOW).spawn();
    } else {
        let t = HSTRING::from(target);
        unsafe {
            ShellExecuteW(None, w!("open"), &t, None, None, SW_SHOWNORMAL);
        }
    }
}

/// Apre Esplora risorse con l'elemento selezionato.
pub fn reveal(path: &str) {
    let _ = Command::new("explorer.exe")
        .raw_arg(format!("/select,{}", quote(path)))
        .creation_flags(CREATE_NO_WINDOW)
        .spawn();
}

pub fn open_folder(path: &Path) {
    let _ = Command::new("explorer.exe")
        .raw_arg(quote(&path.to_string_lossy()))
        .creation_flags(CREATE_NO_WINDOW)
        .spawn();
}

fn quote(s: &str) -> String {
    format!("\"{}\"", s.replace('"', ""))
}

/// Scrive un file solo se il contenuto è cambiato (preserva l'SSD).
pub fn write_if_changed(path: &Path, data: &[u8]) -> std::io::Result<bool> {
    if let Ok(old) = std::fs::read(path)
        && old == data
    {
        return Ok(false);
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(path, data)?;
    Ok(true)
}

pub fn human_bytes(b: u64) -> String {
    const U: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = b as f64;
    let mut i = 0;
    while v >= 1024.0 && i < U.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 { format!("{b} B") } else { format!("{} {}", it_num(v, 1), U[i]) }
}

/// Numero con virgola decimale italiana.
pub fn it_num(v: f64, decimals: usize) -> String {
    format!("{v:.decimals$}").replace('.', ",")
}

/// Separatore delle migliaia italiano.
pub fn it_int(v: u64) -> String {
    let s = v.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push('.');
        }
        out.push(c);
    }
    out
}
