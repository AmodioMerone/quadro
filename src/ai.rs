//! Assistente AI con chiave personale (BYOK). Chiavi in Gestione credenziali di Windows,
//! TLS di sistema (SChannel), cronologia solo in RAM, risposte in streaming.

use std::io::{BufRead, BufReader};
use std::time::Duration;

use serde_json::{Value, json};
use ureq::Agent;
use ureq::tls::{TlsConfig, TlsProvider};
use windows::Win32::Security::Credentials::{
    CRED_FLAGS, CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC, CREDENTIALW, CredDeleteW, CredFree, CredReadW, CredWriteW,
};
use windows::core::{HSTRING, PWSTR};

pub const PROVIDERS: [&str; 4] = ["Anthropic", "OpenAI", "Mistral", "Ollama (locale)"];
const ANTHROPIC_VERSION: &str = "2026-10-21";

const SYSTEM_PROMPT: &str = "Sei l'assistente integrato in Quadro, una utility per Windows. \
Rispondi in italiano corretto, in modo conciso e pratico. Quando suggerisci comandi, preferisci PowerShell \
e spiega in una riga cosa fanno. Non inventare dati che non hai.";

#[derive(Clone)]
pub struct Msg {
    pub user: bool,
    pub text: String,
}

#[derive(Clone)]
pub struct Request {
    pub provider: usize,
    pub model: String,
    pub effort: String,
    pub ollama_url: String,
    pub history: Vec<Msg>,
    pub context: Option<String>,
}

fn cred_target(provider: usize) -> HSTRING {
    HSTRING::from(format!("Quadro/{}", PROVIDERS[provider.min(3)]))
}

pub fn save_key(provider: usize, key: &str) -> Result<(), String> {
    write_secret(&cred_target(provider), key)
}

pub fn load_key(provider: usize) -> Option<String> {
    read_secret(&cred_target(provider))
}

pub fn has_key(provider: usize) -> bool {
    load_key(provider).is_some()
}

pub fn delete_key(provider: usize) {
    delete_secret(&cred_target(provider));
}

/// Gestione credenziali di Windows (cifrata con DPAPI, legata all'utente).
fn write_secret(target: &HSTRING, key: &str) -> Result<(), String> {
    let key = key.trim();
    if key.is_empty() {
        return Err("chiave vuota".into());
    }
    let user = HSTRING::from("api-key");
    let mut blob = key.as_bytes().to_vec();
    let cred = CREDENTIALW {
        Flags: CRED_FLAGS(0),
        Type: CRED_TYPE_GENERIC,
        TargetName: PWSTR(target.as_ptr() as *mut _),
        CredentialBlobSize: blob.len() as u32,
        CredentialBlob: blob.as_mut_ptr(),
        Persist: CRED_PERSIST_LOCAL_MACHINE,
        UserName: PWSTR(user.as_ptr() as *mut _),
        ..Default::default()
    };
    let r = unsafe { CredWriteW(&cred, 0) }.map_err(|e| e.message());
    blob.iter_mut().for_each(|b| *b = 0);
    r
}

fn read_secret(target: &HSTRING) -> Option<String> {
    unsafe {
        let mut p: *mut CREDENTIALW = std::ptr::null_mut();
        CredReadW(target, CRED_TYPE_GENERIC, None, &mut p).ok()?;
        let c = &*p;
        let bytes = std::slice::from_raw_parts(c.CredentialBlob, c.CredentialBlobSize as usize);
        let s = String::from_utf8_lossy(bytes).into_owned();
        CredFree(p as *const _);
        Some(s)
    }
}

fn delete_secret(target: &HSTRING) {
    unsafe {
        let _ = CredDeleteW(target, CRED_TYPE_GENERIC, None);
    }
}

fn agent() -> Agent {
    Agent::config_builder()
        .tls_config(TlsConfig::builder().provider(TlsProvider::NativeTls).build())
        .http_status_as_error(false)
        .timeout_connect(Some(Duration::from_secs(10)))
        .timeout_recv_body(Some(Duration::from_secs(300)))
        .build()
        .new_agent()
}

/// Solo HTTPS, tranne Ollama su localhost.
fn check_url(url: &str) -> Result<(), String> {
    let low = url.trim().to_lowercase();
    if low.starts_with("https://") {
        return Ok(());
    }
    // HTTP solo verso questo PC: host esatto, niente "localhost.dominio" né "localhost@host".
    if let Some(rest) = low.strip_prefix("http://") {
        let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
        if !authority.contains('@') {
            let host = match authority.rsplit_once(':') {
                Some((h, port)) if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) => h,
                _ => authority,
            };
            if matches!(host, "localhost" | "127.0.0.1" | "[::1]") {
                return Ok(());
            }
        }
    }
    Err("per i server remoti è ammesso solo HTTPS".into())
}

fn api_error(status: u16, body: &str) -> String {
    let msg = serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|v| {
            v.pointer("/error/message")
                .or_else(|| v.get("message"))
                .or_else(|| v.get("error"))
                .and_then(|m| m.as_str().map(String::from))
        })
        .unwrap_or_else(|| body.chars().take(200).collect());
    match status {
        401 | 403 => format!("Chiave non valida o senza permessi ({status}): {msg}"),
        404 => format!("Modello o endpoint non trovato (404): {msg}"),
        429 => format!("Limite di richieste raggiunto (429): {msg}"),
        _ => format!("Errore {status}: {msg}"),
    }
}

fn openai_base(provider: usize) -> &'static str {
    if provider == 2 { "https://api.mistral.ai/v1" } else { "https://api.openai.com/v1" }
}

/// Elenco modelli dal provider (nessun ID inventato).
pub fn list_models(provider: usize, ollama_url: &str) -> Result<Vec<String>, String> {
    let a = agent();
    let (url, key) = match provider {
        0 => ("https://api.anthropic.com/v1/models?limit=100".to_string(), load_key(0)),
        1 | 2 => (format!("{}/models", openai_base(provider)), load_key(provider)),
        _ => {
            check_url(ollama_url)?;
            (format!("{}/api/tags", ollama_url.trim_end_matches('/')), None)
        }
    };
    if provider < 3 && key.is_none() {
        return Err("imposta prima la chiave API".into());
    }
    let mut req = a.get(&url);
    if let Some(k) = &key {
        req = if provider == 0 {
            req.header("x-api-key", k).header("anthropic-version", ANTHROPIC_VERSION)
        } else {
            req.header("Authorization", &format!("Bearer {k}"))
        };
    }
    let mut resp = req.call().map_err(|e| e.to_string())?;
    let status = resp.status().as_u16();
    let body = resp.body_mut().read_to_string().map_err(|e| e.to_string())?;
    if status >= 400 {
        return Err(api_error(status, &body));
    }
    let v: Value = serde_json::from_str(&body).map_err(|e| e.to_string())?;
    let mut ids: Vec<String> = if provider == 3 {
        v["models"].as_array().into_iter().flatten().filter_map(|m| m["name"].as_str().map(String::from)).collect()
    } else {
        v["data"].as_array().into_iter().flatten().filter_map(|m| m["id"].as_str().map(String::from)).collect()
    };
    if provider == 1 {
        ids.retain(|id| {
            !["embedding", "whisper", "tts", "dall-e", "moderation", "image", "audio", "realtime", "transcribe"]
                .iter()
                .any(|x| id.contains(x))
        });
    }
    ids.sort();
    ids.dedup();
    Ok(ids)
}

fn supports_effort(model: &str) -> bool {
    if model.contains("fable") || model.contains("mythos") {
        return true;
    }
    // claude-<famiglia>-<major>-<minor>
    let nums: Vec<u32> = model.split('-').filter_map(|p| p.parse().ok()).collect();
    match nums.as_slice() {
        [major, ..] if *major >= 5 => true,
        [4, minor, ..] => *minor >= 6,
        _ => false,
    }
}

/// Esegue la richiesta in streaming, chiamando `on_delta` per ogni frammento di testo.
pub fn ask(req: &Request, mut on_delta: impl FnMut(&str)) -> Result<(), String> {
    if req.model.trim().is_empty() {
        return Err("nessun modello selezionato: usa \"Aggiorna elenco modelli\"".into());
    }
    let mut system = SYSTEM_PROMPT.to_string();
    if let Some(c) = &req.context {
        system.push_str("\n\n");
        system.push_str(c);
    }
    let a = agent();
    let msgs: Vec<Value> = req
        .history
        .iter()
        .filter(|m| !m.text.trim().is_empty())
        .map(|m| json!({"role": if m.user { "user" } else { "assistant" }, "content": m.text}))
        .collect();

    let resp = match req.provider {
        0 => {
            let key = load_key(0).ok_or("chiave Anthropic non impostata")?;
            let model = req.model.as_str();
            let mut body = json!({
                "model": model,
                "max_tokens": 16000,
                "stream": true,
                "system": system,
                "messages": msgs,
            });
            // `effort` è supportato da 4.6 in poi; i modelli precedenti lo rifiuterebbero.
            if supports_effort(model) {
                body["output_config"] = json!({"effort": req.effort});
            }
            let fallback = ["claude-opus-5-5", "claude-sonnet-5-5", "claude-fable-5"].iter().any(|p| model.starts_with(p));
            let mut r = a
                .post("https://api.anthropic.com/v1/messages")
                .header("x-api-key", &key)
                .header("anthropic-version", ANTHROPIC_VERSION)
                .header("content-type", "application/json");
            if fallback {
                body["fallbacks"] = json!("default");
                r = r.header("anthropic-beta", "server-side-fallback-2026-07-01");
            }
            r.send(body.to_string()).map_err(|e| e.to_string())?
        }
        1 | 2 => {
            let key = load_key(req.provider).ok_or("chiave API non impostata")?;
            let mut all = vec![json!({"role": "system", "content": system})];
            all.extend(msgs);
            let body = json!({"model": req.model, "stream": true, "messages": all});
            a.post(&format!("{}/chat/completions", openai_base(req.provider)))
                .header("Authorization", &format!("Bearer {key}"))
                .header("content-type", "application/json")
                .send(body.to_string())
                .map_err(|e| e.to_string())?
        }
        _ => {
            check_url(&req.ollama_url)?;
            let mut all = vec![json!({"role": "system", "content": system})];
            all.extend(msgs);
            let body = json!({"model": req.model, "stream": true, "messages": all});
            a.post(&format!("{}/api/chat", req.ollama_url.trim_end_matches('/')))
                .header("content-type", "application/json")
                .send(body.to_string())
                .map_err(|e| e.to_string())?
        }
    };

    let status = resp.status().as_u16();
    let mut body = resp.into_body();
    if status >= 400 {
        let t = body.read_to_string().unwrap_or_default();
        return Err(api_error(status, &t));
    }
    let reader = BufReader::new(body.into_reader());
    for line in reader.lines() {
        let line = line.map_err(|e| e.to_string())?;
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if req.provider == 3 {
            let Ok(v) = serde_json::from_str::<Value>(line) else { continue };
            if let Some(t) = v.pointer("/message/content").and_then(|t| t.as_str()) {
                on_delta(t);
            }
            if let Some(e) = v.get("error").and_then(|e| e.as_str()) {
                return Err(e.to_string());
            }
            if v["done"].as_bool() == Some(true) {
                break;
            }
            continue;
        }
        let Some(data) = line.strip_prefix("data:") else { continue };
        let data = data.trim();
        if data == "[DONE]" {
            break;
        }
        let Ok(v) = serde_json::from_str::<Value>(data) else { continue };
        if req.provider == 0 {
            match v["type"].as_str() {
                Some("content_block_delta") => {
                    if v.pointer("/delta/type").and_then(|t| t.as_str()) == Some("text_delta")
                        && let Some(t) = v.pointer("/delta/text").and_then(|t| t.as_str())
                    {
                        on_delta(t);
                    }
                }
                Some("message_delta") => match v.pointer("/delta/stop_reason").and_then(|s| s.as_str()) {
                    Some("refusal") => on_delta("\n\n[Il modello ha rifiutato la richiesta.]"),
                    Some("max_tokens") => on_delta("\n\n[Risposta troncata: limite di token raggiunto.]"),
                    _ => {}
                },
                Some("error") => {
                    let m = v.pointer("/error/message").and_then(|m| m.as_str()).unwrap_or("errore di streaming");
                    return Err(m.to_string());
                }
                _ => {}
            }
        } else if let Some(t) = v.pointer("/choices/0/delta/content").and_then(|t| t.as_str()) {
            on_delta(t);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Scrive nella Gestione credenziali: solo in CI (`cargo test -- --include-ignored`).
    #[test]
    #[ignore]
    fn credential_roundtrip() {
        let target = HSTRING::from("Quadro/CI-Test");
        let secret = "sk-test-placeholder-àèì";
        write_secret(&target, &format!("  {secret}\n")).expect("scrittura");
        assert_eq!(read_secret(&target).as_deref(), Some(secret));
        delete_secret(&target);
        assert!(read_secret(&target).is_none());
        assert!(write_secret(&target, "   ").is_err());
    }

    #[test]
    fn https_only_except_localhost() {
        assert!(check_url("https://api.example.com/v1").is_ok());
        assert!(check_url("http://localhost:11434").is_ok());
        assert!(check_url("http://127.0.0.1:11434").is_ok());
        assert!(check_url("http://[::1]:11434/api").is_ok());
        assert!(check_url("http://example.com").is_err());
        assert!(check_url("ftp://example.com").is_err());
        assert!(check_url("http://localhost.example.com").is_err());
        assert!(check_url("http://localhost@example.com").is_err());
        assert!(check_url("http://127.0.0.1.example.com:80").is_err());
    }
}
