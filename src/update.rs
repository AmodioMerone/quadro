//! Aggiornamenti dalle release GitHub del repository da cui la CI ha compilato questa build.
//! Nessuna richiesta di rete senza consenso: all'avvio solo se attivato nelle Impostazioni,
//! altrimenti solo con "Controlla ora". Prima di sostituire l'eseguibile il file scaricato è
//! verificato con SHA-256 (CNG di Windows) contro SHA256SUMS.txt della release e, se GitHub lo
//! fornisce, contro il digest calcolato da GitHub stesso. Senza firma del codice la verifica
//! garantisce l'integrità del download, non l'identità di chi ha pubblicato la release.

use std::path::{Path, PathBuf};
use std::time::Duration;

use ureq::Agent;
use ureq::tls::{TlsConfig, TlsProvider};
use windows::Win32::Security::Cryptography::{BCRYPT_SHA256_ALG_HANDLE, BCryptHash};

/// "proprietario/repository" impostato dalla CI (`QUADRO_UPDATE_REPO`); assente nelle build locali.
pub const REPO: Option<&str> = option_env!("QUADRO_UPDATE_REPO");
pub const CURRENT: &str = env!("CARGO_PKG_VERSION");

const MAX_EXE: u64 = 128 * 1024 * 1024;
const MAX_JSON: u64 = 1024 * 1024;
const MAX_SUMS: u64 = 64 * 1024;

#[derive(Clone, Debug)]
pub struct Release {
    /// Versione senza "v", es. 0.2.0.
    pub version: String,
    /// Pagina della release su github.com (note di rilascio).
    pub page: String,
    exe_name: String,
    exe_url: String,
    exe_size: u64,
    exe_digest: Option<String>,
    sums_url: String,
}

fn agent() -> Agent {
    Agent::config_builder()
        .tls_config(TlsConfig::builder().provider(TlsProvider::NativeTls).build())
        // Anche i redirect verso i server dei file di GitHub devono restare su HTTPS.
        .https_only(true)
        .user_agent(concat!("Quadro/", env!("CARGO_PKG_VERSION")))
        .timeout_connect(Some(Duration::from_secs(10)))
        .timeout_global(Some(Duration::from_secs(300)))
        .build()
        .new_agent()
}

/// Ultima release stabile più recente della versione in uso, se esiste.
pub fn check() -> Result<Option<Release>, String> {
    let repo = REPO.ok_or("questa build non è collegata a un repository")?;
    let url = format!("https://api.github.com/repos/{repo}/releases/latest");
    let mut resp = agent()
        .get(&url)
        .header("Accept", "application/vnd.github+json")
        .header("X-GitHub-Api-Version", "2022-11-28")
        .call()
        .map_err(|e| match e {
            // GitHub risponde 404 anche per i repository privati: l'app non usa credenziali.
            ureq::Error::StatusCode(404) => "nessuna release pubblica trovata (repository privato o senza release)".to_string(),
            e => net_error(&e),
        })?;
    let body = resp.body_mut().with_config().limit(MAX_JSON).read_to_vec().map_err(|e| net_error(&e))?;
    let json: serde_json::Value = serde_json::from_slice(&body).map_err(|_| "risposta di GitHub non valida".to_string())?;
    let r = parse_release(repo, &json)?;
    Ok(newer(&r.version, CURRENT).then_some(r))
}

/// Scarica, verifica e sostituisce l'eseguibile; restituisce il percorso da riavviare.
pub fn install(r: &Release) -> Result<PathBuf, String> {
    let agent = agent();
    let sums = download(&agent, &r.sums_url, MAX_SUMS)?;
    let expected = expected_hash(&String::from_utf8_lossy(&sums), &r.exe_name)?;
    if r.exe_digest.as_deref().is_some_and(|d| d != expected) {
        return Err("il digest di GitHub non corrisponde a SHA256SUMS.txt".into());
    }
    let data = download(&agent, &r.exe_url, MAX_EXE)?;
    if r.exe_size != 0 && data.len() as u64 != r.exe_size {
        return Err("download incompleto".into());
    }
    if hex(&sha256(&data)?) != expected {
        return Err("SHA-256 diverso da quello pubblicato: aggiornamento annullato".into());
    }
    if !data.starts_with(b"MZ") {
        return Err("il file scaricato non è un eseguibile Windows".into());
    }
    replace_exe(&data)
}

/// Dopo un aggiornamento elimina la versione precedente, appena il vecchio processo l'ha rilasciata.
pub fn cleanup() {
    let Ok(exe) = std::env::current_exe() else { return };
    let old = with_suffix(&exe, ".old");
    if !old.exists() {
        return;
    }
    let _ = std::thread::Builder::new().name("cleanup".into()).stack_size(64 * 1024).spawn(move || {
        for _ in 0..15 {
            if std::fs::remove_file(&old).is_ok() || !old.exists() {
                return;
            }
            std::thread::sleep(Duration::from_secs(2));
        }
    });
}

fn net_error(e: &ureq::Error) -> String {
    match e {
        ureq::Error::StatusCode(403 | 429) => "limite di richieste di GitHub raggiunto, riprova più tardi".into(),
        ureq::Error::StatusCode(c) => format!("GitHub ha risposto con il codice {c}"),
        e => format!("connessione non riuscita ({e})"),
    }
}

fn download(agent: &Agent, url: &str, limit: u64) -> Result<Vec<u8>, String> {
    let mut resp = agent.get(url).call().map_err(|e| net_error(&e))?;
    resp.body_mut().with_config().limit(limit).read_to_vec().map_err(|e| net_error(&e))
}

fn parse_release(repo: &str, v: &serde_json::Value) -> Result<Release, String> {
    let tag = v["tag_name"].as_str().ok_or("release senza tag")?;
    // Il tag finisce negli URL: solo "v" + versione semplice.
    let version = tag.strip_prefix('v').filter(|s| parse_version(s).is_some()).ok_or_else(|| format!("tag non valido: {tag}"))?;
    let page = v["html_url"]
        .as_str()
        .filter(|u| u.starts_with(&format!("https://github.com/{repo}/releases/")))
        .ok_or("indirizzo della release non valido")?;
    let assets = v["assets"].as_array().ok_or("release senza file")?;
    let asset = |name: &str| assets.iter().find(|a| a["name"].as_str() == Some(name));
    let prefix = format!("https://github.com/{repo}/releases/download/{tag}/");
    let url = |a: &serde_json::Value| {
        a["browser_download_url"]
            .as_str()
            .filter(|u| u.starts_with(&prefix))
            .map(str::to_string)
            .ok_or_else(|| "indirizzo di download non valido".to_string())
    };
    let exe_name = format!("quadro-{tag}-windows-x64.exe");
    let exe = asset(&exe_name).ok_or_else(|| format!("nella release manca {exe_name}"))?;
    let sums = asset("SHA256SUMS.txt").ok_or("nella release manca SHA256SUMS.txt")?;
    Ok(Release {
        version: version.to_string(),
        page: page.to_string(),
        exe_url: url(exe)?,
        exe_size: exe["size"].as_u64().unwrap_or(0),
        exe_digest: exe["digest"].as_str().and_then(|d| d.strip_prefix("sha256:")).map(str::to_ascii_lowercase),
        sums_url: url(sums)?,
        exe_name,
    })
}

/// Riga "hash  nome" (formato di sha256sum) per il file indicato.
fn expected_hash(sums: &str, name: &str) -> Result<String, String> {
    let hash = sums
        .lines()
        .find_map(|l| {
            let mut it = l.split_whitespace();
            let (h, n) = (it.next()?, it.next()?);
            (n.trim_start_matches('*') == name).then(|| h.to_ascii_lowercase())
        })
        .ok_or("SHA256SUMS.txt non elenca l'eseguibile")?;
    if hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()) { Ok(hash) } else { Err("SHA256SUMS.txt non valido".into()) }
}

/// (major, minor, patch, pre-release) di "1.2.3" o "1.2.3-rc.1".
fn parse_version(s: &str) -> Option<(u32, u32, u32, bool)> {
    let (core, pre) = match s.split_once('-') {
        Some((c, p)) if !p.is_empty() && p.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.') => (c, true),
        Some(_) => return None,
        None => (s, false),
    };
    let mut it = core.split('.').map(|p| p.parse::<u32>().ok());
    let v = (it.next()??, it.next()??, it.next()??, pre);
    it.next().is_none().then_some(v)
}

/// `a` è più recente di `b` (a parità di numeri una versione stabile batte una pre-release).
fn newer(a: &str, b: &str) -> bool {
    match (parse_version(a), parse_version(b)) {
        (Some(x), Some(y)) => (x.0, x.1, x.2) > (y.0, y.1, y.2) || ((x.0, x.1, x.2) == (y.0, y.1, y.2) && !x.3 && y.3),
        _ => false,
    }
}

fn sha256(data: &[u8]) -> Result<[u8; 32], String> {
    let mut out = [0u8; 32];
    // SAFETY: pseudo-handle dell'algoritmo fornito dal sistema (Windows 10+), buffer della dimensione del digest.
    unsafe { BCryptHash(BCRYPT_SHA256_ALG_HANDLE, None, data, &mut out) }.ok().map_err(|e| format!("SHA-256: {e}"))?;
    Ok(out)
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn with_suffix(p: &Path, suffix: &str) -> PathBuf {
    let mut s = p.as_os_str().to_owned();
    s.push(suffix);
    PathBuf::from(s)
}

/// Windows permette di rinominare l'eseguibile in uso ma non di sovrascriverlo: il vecchio diventa
/// `.old` (eliminato al prossimo avvio), il nuovo prende il suo posto. In caso di errore si torna indietro.
fn replace_exe(data: &[u8]) -> Result<PathBuf, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let (new, old) = (with_suffix(&exe, ".new"), with_suffix(&exe, ".old"));
    let explain = |e: std::io::Error| match e.kind() {
        std::io::ErrorKind::PermissionDenied => "cartella non scrivibile: scarica la nuova versione dalla pagina della release".to_string(),
        _ => e.to_string(),
    };
    std::fs::write(&new, data).map_err(explain)?;
    let _ = std::fs::remove_file(&old);
    if let Err(e) = std::fs::rename(&exe, &old) {
        let _ = std::fs::remove_file(&new);
        return Err(explain(e));
    }
    if let Err(e) = std::fs::rename(&new, &exe) {
        let _ = std::fs::rename(&old, &exe);
        let _ = std::fs::remove_file(&new);
        return Err(explain(e));
    }
    Ok(exe)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions() {
        assert!(newer("0.2.0", "0.1.9"));
        assert!(newer("1.0.0", "1.0.0-rc.1"));
        assert!(!newer("1.0.0-rc.1", "1.0.0"));
        assert!(!newer("0.1.0", "0.1.0"));
        assert!(!newer("0.10.0", "0.10.1"));
        assert!(newer("0.10.0", "0.9.9"));
        for bad in ["1.2", "1.2.3.4", "1.x.3", "1.2.3-", "1.2.3-rc/1", "../1.2.3", ""] {
            assert!(parse_version(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn release_parsing_rejects_foreign_urls() {
        let repo = "esempio/quadro";
        let ok = serde_json::json!({
            "tag_name": "v0.2.0",
            "html_url": "https://github.com/esempio/quadro/releases/tag/v0.2.0",
            "assets": [
                { "name": "quadro-v0.2.0-windows-x64.exe", "size": 3, "digest": "sha256:ABC",
                  "browser_download_url": "https://github.com/esempio/quadro/releases/download/v0.2.0/quadro-v0.2.0-windows-x64.exe" },
                { "name": "SHA256SUMS.txt", "size": 1,
                  "browser_download_url": "https://github.com/esempio/quadro/releases/download/v0.2.0/SHA256SUMS.txt" }
            ]
        });
        let r = parse_release(repo, &ok).unwrap();
        assert_eq!((r.version.as_str(), r.exe_size, r.exe_digest.as_deref()), ("0.2.0", 3, Some("abc")));

        let mut foreign = ok.clone();
        foreign["assets"][0]["browser_download_url"] = "https://example.com/quadro.exe".into();
        assert!(parse_release(repo, &foreign).is_err());
        let mut tag = ok.clone();
        tag["tag_name"] = "v0.2.0/../../x".into();
        assert!(parse_release(repo, &tag).is_err());
        let mut page = ok;
        page["html_url"] = "https://github.com/altro/repo/releases/tag/v0.2.0".into();
        assert!(parse_release(repo, &page).is_err());
    }

    #[test]
    fn checksums_and_sha256() {
        let h = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        assert_eq!(hex(&sha256(b"abc").unwrap()), h);
        let sums = format!("{}  altro.exe\n{h}  quadro-v1.0.0-windows-x64.exe\n", "0".repeat(64));
        assert_eq!(expected_hash(&sums, "quadro-v1.0.0-windows-x64.exe").unwrap(), h);
        assert!(expected_hash("abc  quadro.exe", "quadro.exe").is_err());
        assert!(expected_hash(&sums, "manca.exe").is_err());
    }
}
