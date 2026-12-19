//! Audio via WASAPI su un thread COM dedicato: dispositivi, volume generale, mixer per app, profili.
//! Il polling avviene solo mentre la dashboard o il widget sono visibili.
#![allow(non_snake_case)]

use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

use crate::config::{AppLevel, AudioProfile};

use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Foundation::{CloseHandle, PROPERTYKEY, S_OK};
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Media::Audio::{
    AudioSessionStateExpired, DEVICE_STATE_ACTIVE, ERole, IAudioSessionControl2, IAudioSessionManager2, IMMDevice,
    IMMDeviceEnumerator, ISimpleAudioVolume, MMDeviceEnumerator, eCommunications, eConsole, eMultimedia, eRender,
};
use windows::Win32::System::Com::StructuredStorage::{PropVariantClear, PropVariantToStringAlloc};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree, STGM_READ,
};
use windows::Win32::System::Threading::{OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW};
#[allow(unused_imports)]
use windows::core::{GUID, HRESULT, IUnknown, IUnknown_Vtbl, Interface, PCWSTR, PWSTR, interface};

#[interface("f8679f50-850a-41cf-9c72-430f290290c8")]
unsafe trait IPolicyConfig: IUnknown {
    fn GetMixFormat(&self, id: PCWSTR, fmt: *mut *mut c_void) -> HRESULT;
    fn GetDeviceFormat(&self, id: PCWSTR, def: i32, fmt: *mut *mut c_void) -> HRESULT;
    fn ResetDeviceFormat(&self, id: PCWSTR) -> HRESULT;
    fn SetDeviceFormat(&self, id: PCWSTR, a: *mut c_void, b: *mut c_void) -> HRESULT;
    fn GetProcessingPeriod(&self, id: PCWSTR, def: i32, a: *mut i64, b: *mut i64) -> HRESULT;
    fn SetProcessingPeriod(&self, id: PCWSTR, a: *mut i64) -> HRESULT;
    fn GetShareMode(&self, id: PCWSTR, m: *mut c_void) -> HRESULT;
    fn SetShareMode(&self, id: PCWSTR, m: *mut c_void) -> HRESULT;
    fn GetPropertyValue(&self, id: PCWSTR, fx: i32, k: *const PROPERTYKEY, v: *mut c_void) -> HRESULT;
    fn SetPropertyValue(&self, id: PCWSTR, fx: i32, k: *const PROPERTYKEY, v: *mut c_void) -> HRESULT;
    fn SetDefaultEndpoint(&self, id: PCWSTR, role: ERole) -> HRESULT;
    fn SetEndpointVisibility(&self, id: PCWSTR, visible: i32) -> HRESULT;
}

const CLSID_POLICY_CONFIG: GUID = GUID::from_u128(0x870af99c_171d_4f9e_af0d_e63df40c2bc9);
const SYS_KEY: &str = "sys";

pub enum Cmd {
    Refresh,
    SetMaster(f32),
    ToggleMasterMute,
    SetApp(String, f32),
    ToggleAppMute(String),
    SetDefault(usize),
    /// Applica il profilo con questo indice nell'elenco delle impostazioni.
    ApplyProfile(usize, AudioProfile),
    /// Passa al profilo dopo quello attivo: `last` se è ancora sul suo dispositivo, altrimenti
    /// il primo profilo del dispositivo predefinito; nessuno dei due = il primo profilo.
    CycleProfiles(Vec<AudioProfile>, Option<usize>),
    /// Legge la configurazione attuale come profilo con questo nome (risposta in `State::captured`).
    Capture(String),
}

#[derive(Clone, Default)]
pub struct AppVol {
    pub key: String,
    pub name: String,
    /// Eseguibile in minuscolo senza estensione ("sys" = suoni di sistema): chiave dei profili.
    pub exe: String,
    pub vol: f32,
    pub muted: bool,
}

/// Esito dell'applicazione di un profilo, per il riquadro a comparsa.
#[derive(Clone, Debug)]
pub struct Applied {
    pub index: usize,
    pub name: String,
    pub device: String,
    /// Dispositivo del profilo non collegato: applicati solo i volumi delle app.
    pub device_missing: bool,
}

#[derive(Clone, Default)]
pub struct State {
    pub devices: Vec<String>,
    /// ID degli endpoint, nello stesso ordine di `devices`.
    pub ids: Vec<String>,
    pub default: usize,
    pub master: f32,
    pub master_mute: bool,
    pub apps: Vec<AppVol>,
    pub applied: Option<Applied>,
    pub captured: Option<AudioProfile>,
}

impl State {
    /// Configurazione attuale: dispositivo predefinito, volume generale e volume delle app aperte.
    fn profile(&self, name: String) -> AudioProfile {
        let mut apps: Vec<AppLevel> = Vec::new();
        for a in &self.apps {
            if !a.exe.is_empty() && !apps.iter().any(|l| l.exe == a.exe) {
                apps.push(AppLevel { exe: a.exe.clone(), vol: a.vol.round(), muted: a.muted });
            }
        }
        AudioProfile {
            name,
            device_id: self.ids.get(self.default).cloned().unwrap_or_default(),
            device: self.devices.get(self.default).cloned().unwrap_or_default(),
            master: self.master.round(),
            muted: self.master_mute,
            apps,
        }
    }
}

/// Volumi per app ancora da applicare: le app passano al nuovo dispositivo predefinito con qualche
/// centinaio di ms di ritardo, quindi le sessioni vengono ricontrollate per un paio di secondi.
struct Pending {
    device: IMMDevice,
    apps: Vec<AppLevel>,
    until: Instant,
}

pub fn spawn(visible: Arc<AtomicBool>, on_state: impl Fn(State) + Send + 'static) -> Sender<Cmd> {
    let (tx, rx) = mpsc::channel();
    std::thread::Builder::new()
        .name("audio".into())
        .stack_size(512 * 1024)
        .spawn(move || run(rx, visible, on_state))
        .expect("thread audio");
    tx
}

struct Ctx {
    en: IMMDeviceEnumerator,
    ids: Vec<String>,
    /// pid -> (nome mostrato, eseguibile in minuscolo)
    names: HashMap<u32, (String, String)>,
    pending: Option<Pending>,
}

fn run(rx: Receiver<Cmd>, visible: Arc<AtomicBool>, on_state: impl Fn(State)) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    let Ok(en) = (unsafe { CoCreateInstance::<_, IMMDeviceEnumerator>(&MMDeviceEnumerator, None, CLSCTX_ALL) }) else {
        return;
    };
    let mut ctx = Ctx { en, ids: Vec::new(), names: HashMap::new(), pending: None };
    loop {
        let wait = if ctx.pending.is_some() {
            Some(Duration::from_millis(250))
        } else if visible.load(Ordering::Relaxed) {
            Some(Duration::from_secs(2))
        } else {
            None
        };
        let cmd = match wait {
            Some(t) => match rx.recv_timeout(t) {
                Ok(c) => Some(c),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => return,
            },
            None => match rx.recv() {
                Ok(c) => Some(c),
                Err(_) => return,
            },
        };
        let pending_before = ctx.pending.is_some();
        ctx.reapply();
        // Coalescenza: durante il trascinamento di uno slider arrivano molti comandi.
        let mut cmds: Vec<Cmd> = cmd.into_iter().collect();
        while let Ok(c) = rx.try_recv() {
            cmds.push(c);
        }
        // Un risveglio dovuto solo ai volumi in sospeso non aggiorna la UI se nessuno la guarda.
        let mut post = cmds.is_empty() && (visible.load(Ordering::Relaxed) || !pending_before);
        let mut applied = None;
        let mut capture = None;
        let mut last_master = None;
        let mut last_app: HashMap<String, f32> = HashMap::new();
        for c in cmds {
            match c {
                Cmd::Refresh => post = true,
                Cmd::SetMaster(v) => last_master = Some(v),
                Cmd::SetApp(k, v) => {
                    last_app.insert(k, v);
                }
                Cmd::ToggleMasterMute => {
                    ctx.toggle_master_mute();
                    post = true;
                }
                Cmd::ToggleAppMute(k) => {
                    ctx.toggle_app_mute(&k);
                    post = true;
                }
                Cmd::SetDefault(i) => {
                    ctx.set_default(i);
                    post = true;
                }
                Cmd::ApplyProfile(i, p) => {
                    applied = Some(ctx.apply_profile(i, &p));
                    post = true;
                }
                Cmd::CycleProfiles(list, last) => {
                    if let Some(i) = ctx.next_profile(&list, last) {
                        applied = Some(ctx.apply_profile(i, &list[i]));
                        post = true;
                    }
                }
                Cmd::Capture(name) => {
                    capture = Some(name);
                    post = true;
                }
            }
        }
        if let Some(v) = last_master {
            ctx.set_master(v);
        }
        for (k, v) in last_app {
            ctx.set_app(&k, v);
        }
        if post && let Some(mut s) = ctx.state() {
            s.applied = applied;
            s.captured = capture.map(|name| s.profile(name));
            on_state(s);
        }
    }
}

fn pwstr_take(p: PWSTR) -> String {
    let s = unsafe { p.to_string() }.unwrap_or_default();
    unsafe { CoTaskMemFree(Some(p.0 as *const c_void)) };
    s
}

/// Sessioni audio attive di un dispositivo, con chiave = pid (o "sys" per i suoni di sistema).
fn sessions_on(d: &IMMDevice) -> Vec<(String, IAudioSessionControl2)> {
    let mut out = Vec::new();
    let Ok(mgr) = (unsafe { d.Activate::<IAudioSessionManager2>(CLSCTX_ALL, None) }) else { return out };
    let Ok(en) = (unsafe { mgr.GetSessionEnumerator() }) else { return out };
    let n = unsafe { en.GetCount() }.unwrap_or(0);
    for i in 0..n {
        let Ok(s) = (unsafe { en.GetSession(i) }) else { continue };
        let Ok(s2) = s.cast::<IAudioSessionControl2>() else { continue };
        if unsafe { s2.GetState() }.is_ok_and(|st| st == AudioSessionStateExpired) {
            continue;
        }
        let key = if unsafe { s2.IsSystemSoundsSession() } == S_OK {
            SYS_KEY.to_string()
        } else {
            unsafe { s2.GetProcessId() }.map(|p| p.to_string()).unwrap_or_default()
        };
        out.push((key, s2));
    }
    out
}

fn friendly_name(d: &IMMDevice) -> String {
    unsafe {
        d.OpenPropertyStore(STGM_READ)
            .and_then(|ps| ps.GetValue(&PKEY_Device_FriendlyName))
            .map(|mut pv| {
                let s = PropVariantToStringAlloc(&pv).map(pwstr_take).unwrap_or_default();
                let _ = PropVariantClear(&mut pv);
                s
            })
            .unwrap_or_else(|_| "Dispositivo".into())
    }
}

impl Ctx {
    fn default_device(&self) -> Option<IMMDevice> {
        unsafe { self.en.GetDefaultAudioEndpoint(eRender, eConsole) }.ok()
    }

    fn endpoint_volume(&self) -> Option<IAudioEndpointVolume> {
        let d = self.default_device()?;
        unsafe { d.Activate::<IAudioEndpointVolume>(CLSCTX_ALL, None) }.ok()
    }

    fn sessions(&self) -> Vec<(String, IAudioSessionControl2)> {
        match self.default_device() {
            Some(d) => sessions_on(&d),
            None => Vec::new(),
        }
    }
    /// (nome mostrato, eseguibile in minuscolo) di un processo; "sys" per i suoni di sistema.
    fn proc_info(&mut self, key: &str) -> (String, String) {
        if key == SYS_KEY {
            return ("Suoni di sistema".into(), SYS_KEY.into());
        }
        let pid: u32 = key.parse().unwrap_or(0);
        if let Some(n) = self.names.get(&pid) {
            return n.clone();
        }
        let mut info = (format!("Processo {pid}"), String::new());
        unsafe {
            if let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) {
                let mut buf = [0u16; 520];
                let mut len = buf.len() as u32;
                if QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len).is_ok() {
                    let full = String::from_utf16_lossy(&buf[..len as usize]);
                    if let Some(stem) = std::path::Path::new(&full).file_stem() {
                        let s = stem.to_string_lossy();
                        let mut c = s.chars();
                        info.0 = c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default();
                        info.1 = s.to_lowercase();
                    }
                }
                let _ = CloseHandle(h);
            }
        }
        // I pid vengono riusati: la cache resta piccola e si svuota a ogni profilo applicato.
        if self.names.len() > 256 {
            self.names.clear();
        }
        self.names.insert(pid, info.clone());
        info
    }

    fn state(&mut self) -> Option<State> {
        let mut st = State::default();
        let def_id = self.default_device().and_then(|d| unsafe { d.GetId() }.ok()).map(pwstr_take);
        self.ids.clear();
        if let Ok(col) = unsafe { self.en.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE) } {
            let n = unsafe { col.GetCount() }.unwrap_or(0);
            for i in 0..n {
                let Ok(d) = (unsafe { col.Item(i) }) else { continue };
                let id = unsafe { d.GetId() }.map(pwstr_take).unwrap_or_default();
                let name = friendly_name(&d);
                if def_id.as_deref() == Some(id.as_str()) {
                    st.default = self.ids.len();
                }
                self.ids.push(id);
                st.devices.push(name);
            }
        }
        if let Some(ev) = self.endpoint_volume() {
            st.master = unsafe { ev.GetMasterVolumeLevelScalar() }.unwrap_or(0.0) * 100.0;
            st.master_mute = unsafe { ev.GetMute() }.map(|b| b.as_bool()).unwrap_or(false);
        }
        let mut apps: Vec<AppVol> = Vec::new();
        for (key, s) in self.sessions() {
            if apps.iter().any(|a| a.key == key) {
                continue;
            }
            let Ok(vol) = s.cast::<ISimpleAudioVolume>() else { continue };
            if key != SYS_KEY && key.parse::<u32>().unwrap_or(0) == 0 {
                continue;
            }
            let (name, exe) = self.proc_info(&key);
            apps.push(AppVol {
                key,
                name,
                exe,
                vol: unsafe { vol.GetMasterVolume() }.unwrap_or(0.0) * 100.0,
                muted: unsafe { vol.GetMute() }.map(|b| b.as_bool()).unwrap_or(false),
            });
        }
        apps.sort_by(|a, b| (a.key == SYS_KEY).cmp(&(b.key == SYS_KEY)).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
        st.apps = apps;
        st.ids = self.ids.clone();
        Some(st)
    }

    fn set_master(&self, v: f32) {
        if let Some(ev) = self.endpoint_volume() {
            unsafe {
                let _ = ev.SetMasterVolumeLevelScalar((v / 100.0).clamp(0.0, 1.0), std::ptr::null());
            }
        }
    }

    fn toggle_master_mute(&self) {
        if let Some(ev) = self.endpoint_volume() {
            unsafe {
                let m = ev.GetMute().map(|b| b.as_bool()).unwrap_or(false);
                let _ = ev.SetMute(!m, std::ptr::null());
            }
        }
    }

    fn for_app(&self, key: &str, f: impl Fn(&ISimpleAudioVolume)) {
        for (k, s) in self.sessions() {
            if k == key
                && let Ok(v) = s.cast::<ISimpleAudioVolume>()
            {
                f(&v);
            }
        }
    }

    fn set_app(&self, key: &str, v: f32) {
        self.for_app(key, |vol| unsafe {
            let _ = vol.SetMasterVolume((v / 100.0).clamp(0.0, 1.0), std::ptr::null());
        });
    }

    fn toggle_app_mute(&self, key: &str) {
        let target = self
            .sessions()
            .into_iter()
            .find(|(k, _)| k == key)
            .and_then(|(_, s)| s.cast::<ISimpleAudioVolume>().ok())
            .map(|v| !unsafe { v.GetMute() }.map(|b| b.as_bool()).unwrap_or(false));
        if let Some(m) = target {
            self.for_app(key, |vol| unsafe {
                let _ = vol.SetMute(m, std::ptr::null());
            });
        }
    }

    fn set_default(&self, i: usize) {
        if let Some(id) = self.ids.get(i) {
            set_default_id(id);
        }
    }

    /// Dispositivo attivo del profilo: per ID, altrimenti per nome (ID cambiato dopo un aggiornamento del driver).
    fn find_device(&self, p: &AudioProfile) -> Option<(String, IMMDevice)> {
        let col = unsafe { self.en.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE) }.ok()?;
        let n = unsafe { col.GetCount() }.unwrap_or(0);
        let mut by_name = None;
        for i in 0..n {
            let Ok(d) = (unsafe { col.Item(i) }) else { continue };
            let id = unsafe { d.GetId() }.map(pwstr_take).unwrap_or_default();
            if !p.device_id.is_empty() && id == p.device_id {
                return Some((id, d));
            }
            if by_name.is_none() && !p.device.is_empty() && friendly_name(&d) == p.device {
                by_name = Some((id, d));
            }
        }
        by_name
    }

    fn next_profile(&self, list: &[AudioProfile], last: Option<usize>) -> Option<usize> {
        if list.is_empty() {
            return None;
        }
        let cur = self.default_device().and_then(|d| unsafe { d.GetId() }.ok()).map(pwstr_take).unwrap_or_default();
        let base = match last {
            Some(i) if list.get(i).is_some_and(|p| p.device_id == cur) => Some(i),
            _ => list.iter().position(|p| p.device_id == cur),
        };
        // Salta i profili il cui dispositivo non è collegato; se nessuno lo è, prende comunque il successivo.
        let (n, start) = (list.len(), base.map_or(0, |i| i + 1));
        (0..n).map(|k| (start + k) % n).find(|&i| self.find_device(&list[i]).is_some()).or(Some(start % n))
    }

    fn apply_profile(&mut self, index: usize, p: &AudioProfile) -> Applied {
        let dev = self.find_device(p);
        let device_missing = dev.is_none();
        if let Some((id, d)) = &dev {
            set_default_id(id);
            if let Ok(ev) = unsafe { d.Activate::<IAudioEndpointVolume>(CLSCTX_ALL, None) } {
                unsafe {
                    let _ = ev.SetMasterVolumeLevelScalar((p.master / 100.0).clamp(0.0, 1.0), std::ptr::null());
                    let _ = ev.SetMute(p.muted, std::ptr::null());
                }
            }
        }
        self.names.clear();
        self.pending = dev.map(|(_, d)| d).or_else(|| self.default_device()).filter(|_| !p.apps.is_empty()).map(|device| Pending {
            device,
            apps: p.apps.clone(),
            until: Instant::now() + Duration::from_secs(2),
        });
        self.reapply();
        Applied { index, name: p.name.clone(), device: p.device.clone(), device_missing }
    }

    /// Imposta i volumi del profilo sulle sessioni presenti; si ferma alla scadenza.
    fn reapply(&mut self) {
        let Some(p) = self.pending.take() else { return };
        for (key, s) in sessions_on(&p.device) {
            let (_, exe) = self.proc_info(&key);
            if let Some(l) = p.apps.iter().find(|a| !exe.is_empty() && a.exe == exe)
                && let Ok(v) = s.cast::<ISimpleAudioVolume>()
            {
                unsafe {
                    let _ = v.SetMasterVolume((l.vol / 100.0).clamp(0.0, 1.0), std::ptr::null());
                    let _ = v.SetMute(l.muted, std::ptr::null());
                }
            }
        }
        if Instant::now() < p.until {
            self.pending = Some(p);
        }
    }
}

fn set_default_id(id: &str) {
    let w = crate::util::wide(id);
    unsafe {
        if let Ok(pc) = CoCreateInstance::<_, IPolicyConfig>(&CLSID_POLICY_CONFIG, None, CLSCTX_ALL) {
            for role in [eConsole, eMultimedia, eCommunications] {
                let _ = pc.SetDefaultEndpoint(PCWSTR(w.as_ptr()), role);
            }
        }
    }
}
