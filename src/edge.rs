//! Widget ai bordi dello schermo.
//!
//! Una striscia invisibile di 1 px (finestra layered con alpha 1/255, quindi ancora colpibile dal mouse)
//! copre il lato scelto, angoli esclusi. Nessun hook globale del mouse e nessun polling a riposo: il thread
//! dorme in `GetMessageW` e si sveglia solo quando il cursore tocca la striscia. A quel punto la striscia
//! sparisce (i clic successivi arrivano alla finestra sottostante) e un timer da 25 ms misura la sosta.

use std::cell::RefCell;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use windows::Win32::Devices::Display::{
    DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME, DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME, DISPLAYCONFIG_MODE_INFO,
    DISPLAYCONFIG_OUTPUT_TECHNOLOGY_INTERNAL, DISPLAYCONFIG_PATH_INFO, DISPLAYCONFIG_SOURCE_DEVICE_NAME,
    DISPLAYCONFIG_TARGET_DEVICE_NAME, DisplayConfigGetDeviceInfo, GetDisplayConfigBufferSizes, QDC_ONLY_ACTIVE_PATHS,
    QueryDisplayConfig,
};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BLACK_BRUSH, EnumDisplayMonitors, GetMonitorInfoW, GetStockObject, HBRUSH, HDC, HMONITOR, MONITOR_DEFAULTTONULL,
    MONITORINFO, MONITORINFOEXW, MonitorFromPoint,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForMonitor, MDT_EFFECTIVE_DPI, SetThreadDpiAwarenessContext,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON, VK_MBUTTON, VK_RBUTTON};
use windows::Win32::UI::Shell::{QUNS_PRESENTATION_MODE, SHQueryUserNotificationState};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetClassNameW, GetCursorPos, GetForegroundWindow, GetMessageW,
    GetShellWindow, GetWindowRect, HWND_TOPMOST, IDC_ARROW, IsZoomed, KillTimer, LWA_ALPHA, LoadCursorW, MA_NOACTIVATE,
    MONITORINFOF_PRIMARY, MSG, PostMessageW, RegisterClassW, SPI_SETWORKAREA, SW_HIDE, SWP_NOACTIVATE, SWP_SHOWWINDOW,
    SetLayeredWindowAttributes, SetTimer, SetWindowPos, ShowWindow, WM_APP, WM_DISPLAYCHANGE, WM_MOUSEACTIVATE,
    WM_MOUSEMOVE, WM_SETTINGCHANGE, WM_TIMER, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::{BOOL, w};

use crate::util;

pub const DELAYS_MS: [u32; 5] = [0, 150, 300, 500, 800];

#[derive(Clone, Debug)]
pub struct Monitor {
    /// Nome GDI, es. `\\.\DISPLAY1`: è la chiave salvata nella configurazione.
    pub key: String,
    /// Nome commerciale letto dall'EDID, se disponibile.
    pub name: String,
    pub rect: RECT,
    pub work: RECT,
    pub primary: bool,
    pub scale: f32,
}

impl Monitor {
    pub fn label(&self) -> String {
        let name = if self.name.is_empty() { self.key.trim_start_matches(r"\\.\").replace("DISPLAY", "Schermo ") } else { self.name.clone() };
        let (w, h) = (self.rect.right - self.rect.left, self.rect.bottom - self.rect.top);
        format!("{name} · {w}×{h}{}", if self.primary { " · principale" } else { "" })
    }
}

/// Monitor attivi: il principale per primo, poi da sinistra a destra.
pub fn monitors() -> Vec<Monitor> {
    unsafe extern "system" fn cb(h: HMONITOR, _: HDC, _: *mut RECT, data: LPARAM) -> BOOL {
        // SAFETY: `data` è il &mut Vec passato a EnumDisplayMonitors, valido per tutta la chiamata.
        let v = unsafe { &mut *(data.0 as *mut Vec<Monitor>) };
        let mut mi = MONITORINFOEXW::default();
        mi.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
        if unsafe { GetMonitorInfoW(h, &mut mi as *mut MONITORINFOEXW as *mut MONITORINFO) }.as_bool() {
            let (mut dx, mut dy) = (96u32, 96u32);
            let _ = unsafe { GetDpiForMonitor(h, MDT_EFFECTIVE_DPI, &mut dx, &mut dy) };
            v.push(Monitor {
                key: util::from_wide(&mi.szDevice),
                name: String::new(),
                rect: mi.monitorInfo.rcMonitor,
                work: mi.monitorInfo.rcWork,
                primary: mi.monitorInfo.dwFlags & MONITORINFOF_PRIMARY != 0,
                scale: dx.max(96) as f32 / 96.0,
            });
        }
        BOOL(1)
    }
    let mut v: Vec<Monitor> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(cb), LPARAM(&mut v as *mut Vec<Monitor> as isize));
    }
    let names = friendly_names();
    for m in &mut v {
        if let Some((_, n)) = names.iter().find(|(k, _)| k.eq_ignore_ascii_case(&m.key)) {
            m.name = n.clone();
        }
    }
    v.sort_by_key(|m| (!m.primary, m.rect.left, m.rect.top));
    v
}

/// Nome GDI della sorgente -> nome del monitor (QueryDisplayConfig).
fn friendly_names() -> Vec<(String, String)> {
    let mut out = Vec::new();
    unsafe {
        let (mut np, mut nm) = (0u32, 0u32);
        if GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut np, &mut nm).0 != 0 {
            return out;
        }
        let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); np as usize];
        let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); nm as usize];
        if QueryDisplayConfig(QDC_ONLY_ACTIVE_PATHS, &mut np, paths.as_mut_ptr(), &mut nm, modes.as_mut_ptr(), None).0 != 0 {
            return out;
        }
        for p in paths.iter().take(np as usize) {
            let mut src = DISPLAYCONFIG_SOURCE_DEVICE_NAME::default();
            src.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME;
            src.header.size = std::mem::size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32;
            src.header.adapterId = p.sourceInfo.adapterId;
            src.header.id = p.sourceInfo.id;
            let mut tgt = DISPLAYCONFIG_TARGET_DEVICE_NAME::default();
            tgt.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME;
            tgt.header.size = std::mem::size_of::<DISPLAYCONFIG_TARGET_DEVICE_NAME>() as u32;
            tgt.header.adapterId = p.targetInfo.adapterId;
            tgt.header.id = p.targetInfo.id;
            if DisplayConfigGetDeviceInfo(&mut src.header) != 0 || DisplayConfigGetDeviceInfo(&mut tgt.header) != 0 {
                continue;
            }
            let mut name = util::from_wide(&tgt.monitorFriendlyDeviceName);
            if name.is_empty() && tgt.outputTechnology == DISPLAYCONFIG_OUTPUT_TECHNOLOGY_INTERNAL {
                name = "Schermo integrato".into();
            }
            if !name.is_empty() {
                out.push((util::from_wide(&src.viewGdiDeviceName), name));
            }
        }
    }
    out
}

/// Monitor per chiave; chiave vuota o non trovata (schermo scollegato) = principale.
pub fn pick<'a>(mons: &'a [Monitor], key: &str) -> Option<&'a Monitor> {
    mons.iter()
        .find(|m| !key.is_empty() && m.key.eq_ignore_ascii_case(key))
        .or_else(|| mons.iter().find(|m| m.primary))
        .or(mons.first())
}

/// Avviso sul lato scelto, mostrato nelle Impostazioni.
pub fn side_note(m: &Monitor, side: u8) -> Option<&'static str> {
    let r = m.rect;
    let (cx, cy) = ((r.left + r.right) / 2, (r.top + r.bottom) / 2);
    let beyond = match side {
        0 => POINT { x: r.left - 1, y: cy },
        1 => POINT { x: r.right, y: cy },
        2 => POINT { x: cx, y: r.top - 1 },
        _ => POINT { x: cx, y: r.bottom },
    };
    if !unsafe { MonitorFromPoint(beyond, MONITOR_DEFAULTTONULL) }.0.is_null() {
        return Some("Questo lato confina con un altro schermo: il cursore lo attraversa invece di fermarsi. Scegli un lato esterno.");
    }
    let wk = m.work;
    let taskbar = match side {
        0 => wk.left > r.left,
        1 => wk.right < r.right,
        2 => wk.top > r.top,
        _ => wk.bottom < r.bottom,
    };
    taskbar.then_some("Su questo lato c'è la barra delle applicazioni: il widget potrebbe aprirsi mentre la usi.")
}

/// Striscia lungo il lato, con gli angoli esclusi (1/8 per estremità): pulsante Chiudi, Start, angoli attivi.
fn strip_rect(r: &RECT, side: u8) -> RECT {
    let (mx, my) = ((r.right - r.left) / 8, (r.bottom - r.top) / 8);
    match side {
        0 => RECT { left: r.left, top: r.top + my, right: r.left + 1, bottom: r.bottom - my },
        1 => RECT { left: r.right - 1, top: r.top + my, right: r.right, bottom: r.bottom - my },
        2 => RECT { left: r.left + mx, top: r.top, right: r.right - mx, bottom: r.top + 1 },
        _ => RECT { left: r.left + mx, top: r.bottom - 1, right: r.right - mx, bottom: r.bottom },
    }
}

/// Fascia di 2 px lungo il bordo, limitata al segmento della striscia.
fn in_zone(seg: &RECT, side: u8, pt: POINT) -> bool {
    let s = seg;
    match side {
        0 => pt.x >= s.left && pt.x <= s.left + 1 && pt.y >= s.top && pt.y < s.bottom,
        1 => pt.x <= s.left && pt.x >= s.left - 1 && pt.y >= s.top && pt.y < s.bottom,
        2 => pt.y >= s.top && pt.y <= s.top + 1 && pt.x >= s.left && pt.x < s.right,
        _ => pt.y <= s.top && pt.y >= s.top - 1 && pt.x >= s.left && pt.x < s.right,
    }
}

pub fn buttons_down() -> bool {
    [VK_LBUTTON, VK_RBUTTON, VK_MBUTTON].iter().any(|k| unsafe { GetAsyncKeyState(k.0 as i32) } < 0)
}

/// App a schermo intero sullo schermo del widget (gioco, video, presentazione): niente apertura.
fn fullscreen_on(m: &Monitor) -> bool {
    fullscreen_covers(m.rect)
}

/// L'app in primo piano copre tutto il monitor indicato (pixel fisici) o Windows è in modalità presentazione.
pub fn fullscreen_covers(rect: RECT) -> bool {
    unsafe {
        if SHQueryUserNotificationState().is_ok_and(|s| s == QUNS_PRESENTATION_MODE) {
            return true;
        }
        let fg = GetForegroundWindow();
        if fg.0.is_null() || fg == GetShellWindow() || IsZoomed(fg).as_bool() {
            return false;
        }
        let mut cls = [0u16; 32];
        let n = GetClassNameW(fg, &mut cls).max(0) as usize;
        let cls = String::from_utf16_lossy(&cls[..n.min(cls.len())]);
        if cls == "WorkerW" || cls == "Progman" {
            return false;
        }
        let mut r = RECT::default();
        GetWindowRect(fg, &mut r).is_ok()
            && r.left <= rect.left
            && r.top <= rect.top
            && r.right >= rect.right
            && r.bottom >= rect.bottom
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    pub enabled: bool,
    pub monitor: String,
    pub side: u8,
    pub delay_ms: u32,
}

pub struct Trigger {
    pub mon: Monitor,
    pub side: u8,
    /// Posizione del cursore lungo il bordo (y per i lati verticali, x per quelli orizzontali).
    pub along: i32,
}

impl Trigger {
    /// Apertura manuale (menu o "Prova ora"): centro del lato.
    pub fn centered(mon: Monitor, side: u8) -> Self {
        let r = mon.rect;
        let along = if side < 2 { (r.top + r.bottom) / 2 } else { (r.left + r.right) / 2 };
        Self { mon, side, along }
    }
}

struct Shared {
    settings: Settings,
    paused: bool,
    hwnd: isize,
}

/// Controllo della striscia dal thread UI.
pub struct Edge {
    shared: Arc<Mutex<Shared>>,
}

const WM_RECONFIG: u32 = WM_APP + 1;
const RECONF_FULL: usize = 0;
const RECONF_PAUSE: usize = 1;
const TIMER_ID: usize = 1;

impl Edge {
    pub fn spawn(settings: Settings, on_trigger: impl Fn(Trigger) + Send + 'static) -> Self {
        let shared = Arc::new(Mutex::new(Shared { settings, paused: false, hwnd: 0 }));
        let sh = shared.clone();
        let _ = std::thread::Builder::new()
            .name("edge".into())
            .stack_size(128 * 1024)
            .spawn(move || run(sh, Box::new(on_trigger)));
        Self { shared }
    }

    /// Nuove impostazioni (nessun effetto se invariate).
    pub fn set(&self, s: Settings) {
        let mut g = self.shared.lock().unwrap();
        if g.settings != s {
            g.settings = s;
            notify(g.hwnd, RECONF_FULL);
        }
    }

    /// Sospende la striscia mentre il widget è aperto.
    pub fn pause(&self, p: bool) {
        let mut g = self.shared.lock().unwrap();
        if g.paused != p {
            g.paused = p;
            notify(g.hwnd, RECONF_PAUSE);
        }
    }
}

fn notify(hwnd: isize, kind: usize) {
    if hwnd != 0 {
        unsafe {
            let _ = PostMessageW(Some(HWND(hwnd as *mut _)), WM_RECONFIG, WPARAM(kind), LPARAM(0));
        }
    }
}

#[derive(Clone, Copy)]
enum St {
    Off,
    /// Striscia visibile, in attesa del cursore.
    Armed,
    /// Cursore sul bordo: misura la sosta.
    Dwell(Instant),
    /// Aperto o annullato: attende che il cursore lasci il bordo (controlli sempre più radi).
    Wait(u32),
}

struct Strip {
    hwnd: HWND,
    shared: Arc<Mutex<Shared>>,
    on_trigger: Box<dyn Fn(Trigger)>,
    mon: Option<Monitor>,
    side: u8,
    delay: Duration,
    seg: RECT,
    state: St,
}

thread_local! {
    static STRIP: RefCell<Option<Strip>> = const { RefCell::new(None) };
}

fn with_strip(f: impl FnOnce(&mut Strip)) {
    STRIP.with(|s| {
        if let Ok(mut g) = s.try_borrow_mut()
            && let Some(st) = g.as_mut()
        {
            f(st)
        }
    });
}

fn run(shared: Arc<Mutex<Shared>>, on_trigger: Box<dyn Fn(Trigger)>) {
    unsafe {
        // Coordinate fisiche anche se il thread parte prima che winit imposti la DPI awareness del processo.
        let _ = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let Ok(hmod) = GetModuleHandleW(None) else { return };
        let class = w!("QuadroEdgeStrip");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: hmod.into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hbrBackground: HBRUSH(GetStockObject(BLACK_BRUSH).0),
            lpszClassName: class,
            ..Default::default()
        };
        if RegisterClassW(&wc) == 0 {
            return;
        }
        let Ok(hwnd) = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_LAYERED,
            class,
            w!(""),
            WS_POPUP,
            0,
            0,
            1,
            1,
            None,
            None,
            Some(hmod.into()),
            None,
        ) else {
            return;
        };
        // Alpha 1/255: invisibile ma riceve il mouse (con alpha 0 Windows farebbe passare i messaggi oltre).
        let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 1, LWA_ALPHA);
        // hwnd pubblicato sotto lock: da qui in poi ogni modifica arriva come WM_RECONFIG.
        shared.lock().unwrap().hwnd = hwnd.0 as isize;
        STRIP.with(|s| {
            *s.borrow_mut() = Some(Strip {
                hwnd,
                shared,
                on_trigger,
                mon: None,
                side: 0,
                delay: Duration::ZERO,
                seg: RECT::default(),
                state: St::Off,
            })
        });
        with_strip(|s| s.reconfigure(true));
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            DispatchMessageW(&msg);
        }
    }
}

unsafe extern "system" fn wndproc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_MOUSEMOVE => with_strip(Strip::touched),
        WM_TIMER if wp.0 == TIMER_ID => with_strip(Strip::tick),
        WM_RECONFIG => with_strip(|s| s.reconfigure(wp.0 == RECONF_FULL)),
        // Monitor collegati/scollegati, risoluzione, barra delle applicazioni spostata.
        WM_DISPLAYCHANGE => with_strip(|s| s.reconfigure(true)),
        WM_SETTINGCHANGE if wp.0 == SPI_SETWORKAREA.0 as usize => with_strip(|s| s.reconfigure(true)),
        WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
        _ => return unsafe { DefWindowProcW(h, msg, wp, lp) },
    }
    LRESULT(0)
}

impl Strip {
    fn reconfigure(&mut self, full: bool) {
        let (settings, paused) = {
            let g = self.shared.lock().unwrap();
            (g.settings.clone(), g.paused)
        };
        self.stop_timer();
        if full {
            self.mon = None;
            if settings.enabled {
                let mons = monitors();
                if let Some(m) = pick(&mons, &settings.monitor) {
                    self.side = settings.side.min(3);
                    self.delay = Duration::from_millis(settings.delay_ms.min(5000) as u64);
                    self.seg = strip_rect(&m.rect, self.side);
                    self.mon = Some(m.clone());
                }
            }
        }
        if self.mon.is_none() || paused {
            self.hide();
            self.state = St::Off;
        } else if in_zone(&self.seg, self.side, cursor()) {
            // Es. widget appena chiuso con il cursore ancora sul bordo: si riarma quando lo lascia.
            self.hide();
            self.wait();
        } else {
            self.arm();
        }
    }

    fn arm(&mut self) {
        self.stop_timer();
        self.state = St::Armed;
        let s = self.seg;
        unsafe {
            let _ = SetWindowPos(
                self.hwnd,
                Some(HWND_TOPMOST),
                s.left,
                s.top,
                s.right - s.left,
                s.bottom - s.top,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
        }
    }

    fn hide(&self) {
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_HIDE);
        }
    }

    fn wait(&mut self) {
        self.state = St::Wait(0);
        self.timer(100);
    }

    fn timer(&self, ms: u32) {
        unsafe {
            SetTimer(Some(self.hwnd), TIMER_ID, ms, None);
        }
    }

    fn stop_timer(&self) {
        unsafe {
            let _ = KillTimer(Some(self.hwnd), TIMER_ID);
        }
    }

    /// Il cursore ha toccato la striscia.
    fn touched(&mut self) {
        if !matches!(self.state, St::Armed) {
            return;
        }
        // Via la striscia: i clic successivi (barre di scorrimento, pulsanti) arrivano alla finestra sotto.
        self.hide();
        self.state = St::Dwell(Instant::now());
        self.timer(25);
        self.tick();
    }

    fn tick(&mut self) {
        let pt = cursor();
        let inside = in_zone(&self.seg, self.side, pt);
        match self.state {
            St::Dwell(t0) => {
                if !inside {
                    self.arm();
                } else if buttons_down() {
                    // Trascinamento (barra di scorrimento, Aero Snap): non è una richiesta di apertura.
                    self.wait();
                } else if t0.elapsed() >= self.delay {
                    self.wait();
                    if let Some(m) = &self.mon
                        && !fullscreen_on(m)
                    {
                        let along = if self.side < 2 { pt.y } else { pt.x };
                        (self.on_trigger)(Trigger { mon: m.clone(), side: self.side, along });
                    }
                }
            }
            St::Wait(n) => {
                if !inside {
                    if self.shared.lock().unwrap().paused {
                        self.stop_timer();
                        self.state = St::Off;
                    } else {
                        self.arm();
                    }
                } else {
                    // Cursore fermo sul bordo: da 10 a ~1 controllo al secondo.
                    self.state = St::Wait(n + 1);
                    match n {
                        10 => self.timer(300),
                        30 => self.timer(1000),
                        _ => {}
                    }
                }
            }
            St::Off | St::Armed => self.stop_timer(),
        }
    }
}

fn cursor() -> POINT {
    let mut pt = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut pt);
    }
    pt
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strip_and_zone() {
        let r = RECT { left: 0, top: 0, right: 1920, bottom: 1080 };
        let s = strip_rect(&r, 1);
        assert_eq!((s.left, s.right, s.top, s.bottom), (1919, 1920, 135, 945));
        assert!(in_zone(&s, 1, POINT { x: 1919, y: 500 }));
        assert!(in_zone(&s, 1, POINT { x: 1918, y: 500 }));
        assert!(!in_zone(&s, 1, POINT { x: 1917, y: 500 }));
        // angoli esclusi
        assert!(!in_zone(&s, 1, POINT { x: 1919, y: 20 }));
        let t = strip_rect(&r, 2);
        assert!(in_zone(&t, 2, POINT { x: 960, y: 0 }));
        assert!(!in_zone(&t, 2, POINT { x: 100, y: 0 }));
        // schermo secondario a coordinate negative
        let l = RECT { left: -2560, top: -200, right: 0, bottom: 1240 };
        let s = strip_rect(&l, 0);
        assert!(in_zone(&s, 0, POINT { x: -2560, y: 500 }));
        assert!(!in_zone(&s, 0, POINT { x: -2557, y: 500 }));
    }

    #[test]
    fn monitors_are_consistent() {
        // Su un runner senza display l'elenco può essere vuoto: qui si verifica solo la coerenza.
        let mons = monitors();
        for m in &mons {
            assert!(m.rect.right > m.rect.left && m.rect.bottom > m.rect.top, "{m:?}");
            assert!(m.work.left >= m.rect.left && m.work.right <= m.rect.right, "{m:?}");
            assert!(m.scale >= 1.0);
            assert!(!m.label().is_empty());
        }
        assert!(mons.iter().filter(|m| m.primary).count() <= 1);
        if !mons.is_empty() {
            assert!(pick(&mons, "").is_some_and(|m| m.primary || mons.len() == 1));
            assert!(pick(&mons, r"\\.\DISPLAY99").is_some());
        }
    }
}
