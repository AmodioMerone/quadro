#![cfg_attr(not(test), windows_subsystem = "windows")]

slint::include_modules!();

mod ai;
mod audio;
mod calc;
mod config;
mod edge;
mod games;
mod gputemp;
mod icon;
mod launcher;
mod scratch;
mod search;
mod sysmon;
mod update;
mod util;

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use global_hotkey::hotkey::HotKey;
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use slint::winit_030::{EventResult, WinitWindowAccessor, winit};
use slint::{CloseRequestResponse, Color, ComponentHandle, Model, ModelRc, SharedString, Timer, TimerMode, VecModel};
use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};
use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DwmSetWindowAttribute};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint};
use windows::Win32::System::Shutdown::LockWorkStation;
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, GetDpiForSystem, GetSystemMetricsForDpi, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    GWL_EXSTYLE, GetCursorPos, GetWindowLongPtrW, MA_NOACTIVATE, SM_CXICON, SM_CXSMICON, SWP_NOACTIVATE, SetForegroundWindow,
    SetWindowLongPtrW, WINDOWPOS, WM_MOUSEACTIVATE, WM_WINDOWPOSCHANGING, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
};
use windows::core::w;

use config::Config;
use launcher::{Action, Builder, Command};
use scratch::Scratch;

pub static ELEVATED: AtomicBool = AtomicBool::new(false);

thread_local! {
    static APP: RefCell<Option<AppState>> = const { RefCell::new(None) };
    /// Finestra in creazione: popup (launcher, Scratchpad, widget) senza pulsante sulla barra delle applicazioni.
    static POPUP_NEXT: Cell<bool> = const { Cell::new(false) };
}

const WIDGET_W: f32 = 340.0;
const WIDGET_H: f32 = 640.0;
/// Dimensioni logiche di `OsdWindow` (ui/osd.slint).
const OSD_W: f32 = 340.0;
const OSD_H: f32 = 72.0;
const MAX_PROFILES: usize = 20;

/// Esegue `f` sullo stato dell'app; se lo stato è già in uso (rientranza) rimanda al prossimo giro del loop.
fn with_app(f: impl FnOnce(&mut AppState) + 'static) {
    let deferred = APP.with(|a| match a.try_borrow_mut() {
        Ok(mut g) => {
            if let Some(app) = g.as_mut() {
                f(app);
            }
            None
        }
        Err(_) => Some(f),
    });
    if let Some(f) = deferred {
        Timer::single_shot(Duration::ZERO, move || with_app(f));
    }
}

/// Da thread di lavoro: accoda `f` sul thread UI.
fn post(f: impl FnOnce(&mut AppState) + Send + 'static) {
    let _ = slint::invoke_from_event_loop(move || with_app(f));
}

fn ss(s: impl AsRef<str>) -> SharedString {
    SharedString::from(s.as_ref())
}

struct SearchReq {
    seq: u64,
    query: String,
    kind: search::Kind,
    limit: usize,
}

struct AppState {
    main: MainWindow,
    launcher_win: LauncherWindow,
    scratch_win: ScratchWindow,
    widget_win: WidgetWindow,
    cfg: Config,
    cfg_dirty: bool,

    m_res: Rc<VecModel<ResStat>>,
    m_procs: Rc<VecModel<Proc>>,
    m_procs_top: Rc<VecModel<Proc>>,
    m_procs_mini: Rc<VecModel<Proc>>,
    m_devices: Rc<VecModel<SharedString>>,
    m_audio: Rc<VecModel<AudioApp>>,
    m_profiles: Rc<VecModel<AudioProfileRow>>,
    m_chat: Rc<VecModel<ChatMsg>>,
    m_models: Rc<VecModel<SharedString>>,
    m_items: Rc<VecModel<LaunchItem>>,
    m_blocks: Rc<VecModel<MdBlock>>,
    m_calc: Rc<VecModel<CalcLine>>,

    snapshot: sysmon::Snapshot,
    /// Campionamento di risorse e audio attivo (dashboard o widget visibili).
    visible: Arc<AtomicBool>,
    dash_shown: bool,
    dash_min: bool,
    sysmon_thread: std::thread::Thread,
    audio_tx: Sender<audio::Cmd>,
    last_audio_input: Instant,
    /// Endpoint audio dall'ultimo stato: tutti e quello predefinito.
    audio_ids: Vec<String>,
    audio_default_id: String,
    /// Ultimo profilo audio applicato o salvato (indice in `cfg.audio_profiles`).
    last_profile: Option<usize>,
    profile_via_hotkey: bool,
    profile_timer: Timer,
    osd_win: OsdWindow,
    osd_styled: bool,
    osd_timer: Timer,

    index: Arc<search::Index>,
    search_tx: Sender<SearchReq>,
    search_seq: u64,
    search_timer: Timer,
    games: Arc<Mutex<Vec<games::Game>>>,
    apps: Arc<Mutex<Vec<games::App>>>,
    sources_at: Arc<Mutex<Option<Instant>>>,
    actions: Vec<Action>,
    launcher_open: bool,

    chat_hist: Vec<ai::Msg>,
    ai_gen: u64,
    launcher_ai_gen: u64,

    scratch: Scratch,
    save_timer: Timer,
    last_day: String,

    edge: edge::Edge,
    edge_mons: Vec<edge::Monitor>,
    edge_keys: Vec<String>,
    widget_open: bool,
    widget_styled: bool,
    widget_timer: Timer,

    hotkeys: Option<GlobalHotKeyManager>,
    hk_launcher: Option<HotKey>,
    hk_scratch: Option<HotKey>,
    hk_audio: Option<HotKey>,
    tray: Option<TrayIcon>,
    tray_ids: [tray_icon::menu::MenuId; 5],
    tray_menu: Option<Menu>,
    tray_update: Option<MenuItem>,

    update: Option<update::Release>,
    update_busy: bool,

    kill_timer: Timer,
    toast_timer: Timer,
    status_timer: Timer,
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if !single_instance(args.iter().any(|a| a == "--restart")) {
        return;
    }
    ELEVATED.store(util::is_elevated(), Ordering::Relaxed);
    update::cleanup();

    select_backend();
    let main = MainWindow::new().expect("finestra principale");
    let launcher_win = popup(LauncherWindow::new);
    let scratch_win = popup(ScratchWindow::new);
    let widget_win = popup(WidgetWindow::new);
    let osd_win = popup(OsdWindow::new);
    let cfg = Config::load();
    let edge = edge::Edge::spawn(cfg.edge_settings(), |t| post(move |a| a.reveal_widget(t, Duration::from_millis(1500))));

    let visible = Arc::new(AtomicBool::new(false));
    let sysmon_thread = sysmon::spawn(visible.clone(), |snap| {
        let snap = snap.clone();
        post(move |a| a.on_snapshot(snap));
    });
    let audio_tx = audio::spawn(visible.clone(), |st| post(move |a| a.on_audio(st)));

    let index = search::Index::new();
    index.build(ELEVATED.load(Ordering::Relaxed));
    let search_tx = spawn_search_worker(index.clone());

    let games = Arc::new(Mutex::new(Vec::new()));
    let apps = Arc::new(Mutex::new(Vec::new()));
    let sources_at = Arc::new(Mutex::new(None));
    refresh_sources(games.clone(), apps.clone(), sources_at.clone(), Duration::from_secs(2));

    let tray_ids = [
        tray_icon::menu::MenuId::new("open"),
        tray_icon::menu::MenuId::new("launcher"),
        tray_icon::menu::MenuId::new("scratch"),
        tray_icon::menu::MenuId::new("widget"),
        tray_icon::menu::MenuId::new("quit"),
    ];

    let state = AppState {
        scratch: Scratch::new(&cfg.scratch_dir),
        cfg,
        cfg_dirty: false,
        m_res: Rc::new(VecModel::default()),
        m_procs: Rc::new(VecModel::default()),
        m_procs_top: Rc::new(VecModel::default()),
        m_procs_mini: Rc::new(VecModel::default()),
        m_devices: Rc::new(VecModel::default()),
        m_audio: Rc::new(VecModel::default()),
        m_profiles: Rc::new(VecModel::default()),
        m_chat: Rc::new(VecModel::default()),
        m_models: Rc::new(VecModel::default()),
        m_items: Rc::new(VecModel::default()),
        m_blocks: Rc::new(VecModel::default()),
        m_calc: Rc::new(VecModel::default()),
        snapshot: sysmon::Snapshot::default(),
        visible,
        dash_shown: false,
        dash_min: false,
        sysmon_thread,
        audio_tx,
        last_audio_input: Instant::now() - Duration::from_secs(10),
        audio_ids: Vec::new(),
        audio_default_id: String::new(),
        last_profile: None,
        profile_via_hotkey: false,
        profile_timer: Timer::default(),
        osd_win,
        osd_styled: false,
        osd_timer: Timer::default(),
        index,
        search_tx,
        search_seq: 0,
        search_timer: Timer::default(),
        games,
        apps,
        sources_at,
        actions: Vec::new(),
        launcher_open: false,
        chat_hist: Vec::new(),
        ai_gen: 0,
        launcher_ai_gen: 0,
        save_timer: Timer::default(),
        last_day: util::today_iso(),
        edge,
        edge_mons: Vec::new(),
        edge_keys: Vec::new(),
        widget_open: false,
        widget_styled: false,
        widget_timer: Timer::default(),
        hotkeys: None,
        hk_launcher: None,
        hk_scratch: None,
        hk_audio: None,
        tray: None,
        tray_ids,
        tray_menu: None,
        tray_update: None,
        update: None,
        update_busy: false,
        kill_timer: Timer::default(),
        toast_timer: Timer::default(),
        status_timer: Timer::default(),
        main,
        launcher_win,
        scratch_win,
        widget_win,
    };
    APP.with(|a| *a.borrow_mut() = Some(state));

    with_app(|a| {
        a.bind_models();
        a.bind_main();
        a.bind_launcher();
        a.bind_scratch();
        a.bind_widget();
        a.load_settings_into_ui();
        a.apply_accent();
        a.setup_hotkeys();
        a.setup_tray();
        a.render_res();
    });

    if !args.iter().any(|a| a == "--tray") {
        with_app(|a| a.show_main());
    }
    // Controllo automatico solo con il consenso dato nelle Impostazioni, a avvio ormai concluso.
    with_app(|a| {
        if a.cfg.update_check && update::REPO.is_some() {
            Timer::single_shot(Duration::from_secs(20), || with_app(|a| a.check_updates(false)));
        }
    });

    let _ = slint::run_event_loop_until_quit();
    with_app(|a| a.shutdown());
}

/// Mutex di istanza singola. Con `--restart` attende che l'istanza precedente si chiuda.
fn single_instance(wait: bool) -> bool {
    for _ in 0..if wait { 50 } else { 1 } {
        let h = unsafe { CreateMutexW(None, true, w!("Local\\Quadro.SingleInstance")) };
        if let Ok(h) = h {
            // L'handle resta aperto per tutta la vita del processo.
            if unsafe { GetLastError() } != ERROR_ALREADY_EXISTS {
                return true;
            }
            unsafe {
                let _ = windows::Win32::Foundation::CloseHandle(h);
            }
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    false
}

fn select_backend() {
    let _ = slint::BackendSelector::new()
        .backend_name("winit".into())
        .with_winit_window_attributes_hook(|a| {
            use winit::platform::windows::{CornerPreference, IconExtWindows, WindowAttributesExtWindows};
            // Nessuna finestra si attiva da sola al primo show: dashboard, launcher e Scratchpad prendono il
            // focus in modo esplicito (bring_to_front), il widget mai (non deve toglierlo all'app in uso).
            let a = a.with_active(false);
            // Titolo, barra delle applicazioni e Alt+Tab: l'icona dell'eseguibile (risorsa 1, vedi build.rs)
            // alla dimensione esatta per i DPI, senza ridimensionamenti.
            let (small, big) = icon_sizes();
            let load = |s: u32| winit::window::Icon::from_resource(1, Some(winit::dpi::PhysicalSize::new(s, s))).ok();
            let a = a.with_window_icon(load(small)).with_taskbar_icon(load(big));
            if POPUP_NEXT.get() { a.with_skip_taskbar(true).with_corner_preference(CornerPreference::Round) } else { a }
        })
        .select();
}

/// Crea una finestra popup: l'adapter nasce subito, così l'hook del backend vede `POPUP_NEXT`.
fn popup<T: ComponentHandle>(make: impl FnOnce() -> Result<T, slint::PlatformError>) -> T {
    POPUP_NEXT.set(true);
    let w = make().expect("finestra popup");
    let _ = w.window();
    POPUP_NEXT.set(false);
    w
}

fn spawn_search_worker(index: Arc<search::Index>) -> Sender<SearchReq> {
    let (tx, rx) = mpsc::channel::<SearchReq>();
    std::thread::Builder::new()
        .name("search".into())
        .spawn(move || {
            while let Ok(mut req) = rx.recv() {
                // Esegue solo la richiesta più recente.
                while let Ok(r) = rx.try_recv() {
                    req = r;
                }
                let hits = index.search(&req.query, req.kind, req.limit);
                let seq = req.seq;
                post(move |a| a.on_file_hits(seq, hits));
            }
        })
        .expect("thread ricerca");
    tx
}

fn refresh_sources(
    games: Arc<Mutex<Vec<games::Game>>>,
    apps: Arc<Mutex<Vec<games::App>>>,
    at: Arc<Mutex<Option<Instant>>>,
    delay: Duration,
) {
    let _ = std::thread::Builder::new().name("sources".into()).spawn(move || {
        std::thread::sleep(delay);
        let g = games::scan_games();
        let a = games::scan_apps();
        *games.lock().unwrap() = g;
        *apps.lock().unwrap() = a;
        *at.lock().unwrap() = Some(Instant::now());
        post(|app| {
            if app.launcher_open {
                app.run_search();
            }
        });
    });
}

fn hwnd_of(w: &winit::window::Window) -> Option<HWND> {
    match w.window_handle().ok()?.as_raw() {
        RawWindowHandle::Win32(h) => Some(HWND(h.hwnd.get() as *mut _)),
        _ => None,
    }
}

/// Monitor del cursore: area completa, area di lavoro (senza barra delle applicazioni) e scala DPI.
fn cursor_monitor() -> Option<(RECT, RECT, f32)> {
    unsafe {
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let mon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        if !GetMonitorInfoW(mon, &mut mi).as_bool() {
            return None;
        }
        let (mut dx, mut dy) = (96u32, 96u32);
        let _ = GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
        Some((mi.rcMonitor, mi.rcWork, dx as f32 / 96.0))
    }
}

/// Centra una finestra sul monitor del cursore, a un quarto dall'alto.
fn place_on_cursor_monitor(win: &slint::Window, w_log: f32, h_log: f32) {
    let Some((_, r, scale)) = cursor_monitor() else { return };
    let w = (w_log * scale) as i32;
    let h = (h_log * scale) as i32;
    let x = r.left + ((r.right - r.left) - w) / 2;
    let y = r.top + ((r.bottom - r.top) - h) / 4;
    win.set_position(slint::PhysicalPosition::new(x, y));
}

fn style_popup(win: &slint::Window) {
    win.with_winit_window(|w| {
        use winit::platform::windows::WindowExtWindows;
        w.set_skip_taskbar(true);
        if let Some(h) = hwnd_of(w) {
            unsafe {
                let pref = DWMWCP_ROUND;
                let _ = DwmSetWindowAttribute(
                    h,
                    DWMWA_WINDOW_CORNER_PREFERENCE,
                    &pref as *const _ as *const _,
                    std::mem::size_of_val(&pref) as u32,
                );
            }
        }
    });
}

fn bring_to_front(win: &slint::Window) {
    win.with_winit_window(|w| {
        w.focus_window();
        if let Some(h) = hwnd_of(w) {
            unsafe {
                let _ = SetForegroundWindow(h);
            }
        }
    });
}

/// Il widget non deve mai togliere il focus all'app in uso: show e clic avvengono senza attivazione.
unsafe extern "system" fn no_activate_proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM, _: usize, _: usize) -> LRESULT {
    match msg {
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_WINDOWPOSCHANGING => {
            // SAFETY: con WM_WINDOWPOSCHANGING lParam punta a una WINDOWPOS valida e modificabile.
            unsafe { (*(lp.0 as *mut WINDOWPOS)).flags |= SWP_NOACTIVATE };
            unsafe { DefSubclassProc(h, msg, wp, lp) }
        }
        _ => unsafe { DefSubclassProc(h, msg, wp, lp) },
    }
}

fn no_activate(win: &slint::Window) {
    win.with_winit_window(|w| {
        if let Some(h) = hwnd_of(w) {
            unsafe {
                let _ = SetWindowSubclass(h, Some(no_activate_proc), 1, 0);
                // Fuori anche da Alt+Tab.
                let ex = GetWindowLongPtrW(h, GWL_EXSTYLE);
                SetWindowLongPtrW(h, GWL_EXSTYLE, ex | (WS_EX_NOACTIVATE.0 | WS_EX_TOOLWINDOW.0) as isize);
            }
        }
    });
}

fn cursor_in(win: &slint::Window) -> bool {
    let mut pt = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut pt);
    }
    let (p, s) = (win.position(), win.size());
    pt.x >= p.x && pt.y >= p.y && pt.x < p.x + s.width as i32 && pt.y < p.y + s.height as i32
}

fn sparkline(hist: &[f32]) -> SharedString {
    let n = sysmon::HIST;
    if hist.len() < 2 {
        return ss("M 0 39 L 200 39");
    }
    let step = 200.0 / (n - 1) as f32;
    let start = 200.0 - (hist.len() - 1) as f32 * step;
    let mut s = String::with_capacity(hist.len() * 14);
    for (i, v) in hist.iter().enumerate() {
        let x = start + i as f32 * step;
        let y = 39.0 - v.clamp(0.0, 100.0) * 0.37;
        s += &format!("{} {x:.1} {y:.1} ", if i == 0 { "M" } else { "L" });
    }
    ss(s)
}

fn parse_hotkey(s: &str) -> Result<HotKey, String> {
    let norm = s
        .split('+')
        .map(|p| match p.trim().to_lowercase().as_str() {
            "win" | "windows" => "super".to_string(),
            "spazio" => "space".to_string(),
            o => o.to_string(),
        })
        .collect::<Vec<_>>()
        .join("+");
    HotKey::from_str(&norm).map_err(|e| format!("scorciatoia \"{s}\" non valida: {e}"))
}

/// Lato in pixel delle icone piccole (titolo, area di notifica) e grandi (Alt+Tab) ai DPI del sistema.
fn icon_sizes() -> (u32, u32) {
    // SAFETY: funzioni senza puntatori; ai DPI di sistema l'area di notifica usa SM_CXSMICON.
    let (small, big) = unsafe {
        let dpi = GetDpiForSystem();
        (GetSystemMetricsForDpi(SM_CXSMICON, dpi), GetSystemMetricsForDpi(SM_CXICON, dpi))
    };
    (small.clamp(16, 256) as u32, big.clamp(32, 256) as u32)
}

/// Icona dell'area di notifica nel colore d'accento, disegnata alla dimensione esatta (niente sfocature).
fn tray_icon(accent: (u8, u8, u8)) -> Option<tray_icon::Icon> {
    let s = icon_sizes().0;
    tray_icon::Icon::from_rgba(icon::rgba(s, [accent.0, accent.1, accent.2]), s, s).ok()
}

impl AppState {
    fn bind_models(&self) {
        self.main.set_res(ModelRc::from(self.m_res.clone()));
        self.main.set_procs(ModelRc::from(self.m_procs.clone()));
        self.main.set_procs_top(ModelRc::from(self.m_procs_top.clone()));
        self.main.set_devices(ModelRc::from(self.m_devices.clone()));
        self.main.set_audio_apps(ModelRc::from(self.m_audio.clone()));
        self.main.set_audio_profiles(ModelRc::from(self.m_profiles.clone()));
        self.main.set_chat(ModelRc::from(self.m_chat.clone()));
        self.main.set_models(ModelRc::from(self.m_models.clone()));
        self.main.set_providers(ModelRc::new(VecModel::from(ai::PROVIDERS.iter().map(ss).collect::<Vec<_>>())));
        self.launcher_win.set_items(ModelRc::from(self.m_items.clone()));
        self.scratch_win.set_blocks(ModelRc::from(self.m_blocks.clone()));
        self.scratch_win.set_calc(ModelRc::from(self.m_calc.clone()));
        let w = &self.widget_win;
        w.set_res(ModelRc::from(self.m_res.clone()));
        w.set_procs(ModelRc::from(self.m_procs_mini.clone()));
        w.set_devices(ModelRc::from(self.m_devices.clone()));
        w.set_audio_apps(ModelRc::from(self.m_audio.clone()));
    }

    // ------------------------------------------------------------------ Dashboard

    fn bind_main(&self) {
        let m = &self.main;
        m.window().on_close_requested(|| {
            with_app(|a| a.on_main_hidden());
            CloseRequestResponse::HideWindow
        });
        m.window().on_winit_window_event(|_, ev| {
            // Ridotta a icona: Windows invia WM_SIZE 0×0 (winit 0.30 non emette Occluded su Windows).
            if let winit::event::WindowEvent::Resized(sz) = ev {
                let min = sz.width == 0 || sz.height == 0;
                with_app(move |a| {
                    if a.dash_min != min {
                        a.dash_min = min;
                        a.update_sampling();
                    }
                });
            }
            EventResult::Propagate
        });
        m.on_open_launcher(|| with_app(|a| a.toggle_launcher(true)));
        m.on_open_scratch(|| with_app(|a| a.show_scratch()));
        m.on_open_scratch_folder(|| {
            with_app(|a| {
                let dir = std::path::PathBuf::from(a.main.get_scratch_dir().as_str());
                let _ = std::fs::create_dir_all(&dir);
                util::open_folder(&dir);
            })
        });

        m.on_kill(|key| {
            with_app(move |a| {
                if a.main.get_kill_armed() == key {
                    a.main.set_kill_armed(ss(""));
                    let Some(p) = a.snapshot.procs.iter().find(|p| p.name.to_lowercase() == key.as_str()).cloned() else { return };
                    match sysmon::kill(&p.name, &p.pids) {
                        Ok(n) => a.toast(format!("{} terminato ({n} processi)", p.name)),
                        Err(e) => a.toast(e),
                    }
                    a.sysmon_thread.unpark();
                } else {
                    a.main.set_kill_armed(key);
                    a.kill_timer.start(TimerMode::SingleShot, Duration::from_secs(4), || {
                        with_app(|a| a.main.set_kill_armed(ss("")))
                    });
                }
            })
        });

        // Audio
        m.on_device_selected(|i| {
            with_app(move |a| {
                let _ = a.audio_tx.send(audio::Cmd::SetDefault(i.max(0) as usize));
            })
        });
        m.on_master_changed(|v| {
            with_app(move |a| {
                a.last_audio_input = Instant::now();
                let _ = a.audio_tx.send(audio::Cmd::SetMaster(v));
            })
        });
        m.on_master_mute_toggled(|| with_app(|a| drop(a.audio_tx.send(audio::Cmd::ToggleMasterMute))));
        m.on_app_vol(|k, v| {
            with_app(move |a| {
                a.last_audio_input = Instant::now();
                let _ = a.audio_tx.send(audio::Cmd::SetApp(k.to_string(), v));
            })
        });
        m.on_app_mute(|k| with_app(move |a| drop(a.audio_tx.send(audio::Cmd::ToggleAppMute(k.to_string())))));
        m.on_profile_save(|name| with_app(move |a| a.save_profile(&name)));
        m.on_profile_apply(|i| with_app(move |a| a.apply_profile(i)));
        m.on_profile_delete(|i| with_app(move |a| a.delete_profile(i)));

        // AI
        m.on_provider_selected(|i| with_app(move |a| a.select_provider(i.max(0) as usize)));
        m.on_model_chosen(|t| {
            with_app(move |a| {
                let p = a.cfg.ai_provider.min(3);
                a.cfg.ai_models[p] = t.trim().to_string();
                a.cfg_dirty = true;
            })
        });
        m.on_effort_chosen(|t| {
            with_app(move |a| {
                a.cfg.ai_effort = t.to_string();
                a.cfg_dirty = true;
            })
        });
        m.on_ai_context_toggled(|b| {
            with_app(move |a| {
                a.cfg.ai_send_context = b;
                a.cfg_dirty = true;
            })
        });
        m.on_ollama_url_changed(|t| {
            with_app(move |a| {
                a.cfg.ollama_url = t.trim().to_string();
                a.cfg_dirty = true;
            })
        });
        m.on_save_key(|k| {
            with_app(move |a| {
                let p = a.cfg.ai_provider;
                match ai::save_key(p, &k) {
                    Ok(()) => {
                        a.main.set_key_input(ss(""));
                        a.main.set_key_saved(true);
                        a.main.set_ai_status(ss("Chiave salvata in Gestione credenziali di Windows."));
                    }
                    Err(e) => a.main.set_ai_status(ss(format!("Impossibile salvare la chiave: {e}"))),
                }
            })
        });
        m.on_delete_key(|| {
            with_app(|a| {
                ai::delete_key(a.cfg.ai_provider);
                a.main.set_key_saved(false);
                a.main.set_ai_status(ss("Chiave eliminata."));
            })
        });
        m.on_refresh_models(|| with_app(|a| a.refresh_models()));
        m.on_ai_send(|t| with_app(move |a| a.ai_send(t.to_string())));
        m.on_ai_clear(|| {
            with_app(|a| {
                a.ai_gen += 1;
                a.chat_hist.clear();
                a.m_chat.set_vec(Vec::new());
                a.main.set_ai_busy(false);
                a.main.set_ai_status(ss(""));
            })
        });

        // Impostazioni
        m.on_edge_changed(|| with_app(|a| a.update_edge_note()));
        m.on_edge_test(|| {
            with_app(|a| {
                let key = a.edge_keys.get(a.main.get_edge_monitor_index().max(0) as usize).cloned().unwrap_or_default();
                let side = a.main.get_edge_side().clamp(0, 3) as u8;
                a.show_widget_manual(&key, side);
            })
        });
        m.on_apply_settings(|| with_app(|a| a.apply_settings()));
        m.on_update_check_toggled(|on| {
            with_app(move |a| {
                a.cfg.update_check = on;
                let msg = match a.cfg.save() {
                    Ok(()) if on => "Controllo all'avvio attivato.".to_string(),
                    Ok(()) => "Controllo all'avvio disattivato: Quadro non contatta GitHub se non premi Controlla ora.".to_string(),
                    Err(e) => format!("Impostazione non salvata: {e}"),
                };
                a.main.set_update_status(ss(msg));
            })
        });
        m.on_update_check_now(|| with_app(|a| a.check_updates(true)));
        m.on_update_install(|| with_app(|a| a.install_update()));
        m.on_update_notes(|| {
            with_app(|a| {
                if let Some(r) = &a.update {
                    util::shell_open(&r.page);
                }
            })
        });
        m.on_relaunch_admin(|| {
            with_app(|a| {
                a.flush_all();
                if util::relaunch_elevated() {
                    slint::quit_event_loop().ok();
                } else {
                    a.main.set_settings_msg(ss("Elevazione annullata."));
                }
            })
        });
        m.on_rebuild_index(|| {
            with_app(|a| {
                a.index.build(ELEVATED.load(Ordering::Relaxed));
                a.update_index_status();
            })
        });
    }

    fn show_main(&mut self) {
        let was_shown = self.dash_shown;
        let _ = self.main.show();
        self.main.window().set_minimized(false);
        bring_to_front(self.main.window());
        self.dash_shown = true;
        self.dash_min = false;
        self.update_sampling();
        if !was_shown {
            self.refresh_monitors();
        }
        self.update_index_status();
        self.status_timer.start(TimerMode::Repeated, Duration::from_secs(2), || with_app(|a| a.update_index_status()));
    }

    /// Campiona risorse e audio solo con la dashboard (non ridotta a icona) o il widget visibili.
    fn update_sampling(&mut self) {
        let on = (self.dash_shown && !self.dash_min) || self.widget_open;
        if !self.visible.swap(on, Ordering::Relaxed) && on {
            self.sysmon_thread.unpark();
            let _ = self.audio_tx.send(audio::Cmd::Refresh);
        }
    }

    fn on_main_hidden(&mut self) {
        self.dash_shown = false;
        self.update_sampling();
        self.status_timer.stop();
        self.flush_all();
    }

    fn toast(&self, msg: String) {
        self.main.set_toast(ss(msg));
        self.toast_timer.start(TimerMode::SingleShot, Duration::from_secs(5), || with_app(|a| a.main.set_toast(ss(""))));
    }

    fn update_index_status(&self) {
        let s = self.index.status.lock().unwrap().clone();
        self.main.set_index_status(ss(&s));
        self.main.set_elevated(ELEVATED.load(Ordering::Relaxed));
    }

    fn on_snapshot(&mut self, s: sysmon::Snapshot) {
        self.snapshot = s;
        self.render_res();
    }

    fn render_res(&self) {
        let s = &self.snapshot;
        let accent = self.accent_color();
        let gb = |b: u64| util::it_num(b as f64 / 1073741824.0, 1);
        let ram_pct = sysmon::pct(s.ram_used, s.ram_total);
        let disk_pct = sysmon::pct(s.disk_used, s.disk_total);
        let mut vram = if s.vram_total > 0 { format!("{} / {} GB VRAM", gb(s.vram_used), gb(s.vram_total)) } else { "VRAM n/d".into() };
        if let Some(t) = s.gpu_temp {
            vram += &format!(" · {t:.0} °C");
        }
        let rows = vec![
            ResStat {
                name: ss("CPU"),
                detail: ss(format!("{} thread logici", s.threads)),
                value: ss(format!("{:.0}%", s.cpu)),
                pct: s.cpu / 100.0,
                color: accent,
                spark: sparkline(&s.hist[0]),
            },
            ResStat {
                name: ss("RAM"),
                detail: ss(format!("{} / {} GB", gb(s.ram_used), gb(s.ram_total))),
                value: ss(format!("{ram_pct:.0}%")),
                pct: ram_pct / 100.0,
                color: Color::from_rgb_u8(0xFF, 0xB4, 0x54),
                spark: sparkline(&s.hist[1]),
            },
            ResStat {
                name: ss("GPU"),
                detail: ss(vram),
                value: ss(format!("{:.0}%", s.gpu)),
                pct: s.gpu / 100.0,
                color: Color::from_rgb_u8(0x3F, 0xD0, 0xB6),
                spark: sparkline(&s.hist[2]),
            },
            ResStat {
                name: ss("Disco"),
                detail: ss(format!("C: · {:.0} / {:.0} GB · attività {:.0}%", s.disk_used as f64 / 1073741824.0, s.disk_total as f64 / 1073741824.0, s.disk_active)),
                value: ss(format!("{disk_pct:.0}%")),
                pct: disk_pct / 100.0,
                color: Color::from_rgb_u8(0xA9, 0x8B, 0xFF),
                spark: sparkline(&s.hist[3]),
            },
        ];
        if self.m_res.row_count() == rows.len() {
            for (i, r) in rows.into_iter().enumerate() {
                self.m_res.set_row_data(i, r);
            }
        } else {
            self.m_res.set_vec(rows);
        }
        let procs: Vec<Proc> = s
            .procs
            .iter()
            .map(|p| Proc {
                key: ss(p.name.to_lowercase()),
                name: ss(if p.count > 1 { format!("{} ({})", p.name, p.count) } else { p.name.clone() }),
                cpu: ss(format!("{}%", util::it_num(p.cpu as f64, 1))),
                ram: ss(util::human_bytes(p.ram)),
                gpu: ss(format!("{:.0}%", p.gpu)),
            })
            .collect();
        sync_model(&self.m_procs_top, procs.iter().take(6).cloned().collect());
        sync_model(&self.m_procs_mini, procs.iter().take(4).cloned().collect());
        sync_model(&self.m_procs, procs);
    }

    fn on_audio(&mut self, mut st: audio::State) {
        let devs: Vec<SharedString> = st.devices.iter().map(ss).collect();
        if self.m_devices.iter().collect::<Vec<_>>() != devs {
            self.m_devices.set_vec(devs);
        }
        self.audio_default_id = st.ids.get(st.default).cloned().unwrap_or_default();
        self.audio_ids = std::mem::take(&mut st.ids);
        if let Some(p) = st.captured.take() {
            self.on_profile_captured(p);
        }
        if let Some(r) = st.applied.take() {
            self.on_profile_applied(r);
        }
        self.refresh_profiles();
        self.main.set_device_index(st.default as i32);
        self.main.set_master_mute(st.master_mute);
        self.widget_win.set_device_index(st.default as i32);
        self.widget_win.set_master_mute(st.master_mute);
        // Non sovrascrive gli slider mentre l'utente li sta trascinando.
        if self.last_audio_input.elapsed() < Duration::from_millis(1500) {
            return;
        }
        self.main.set_master_vol(st.master.round());
        self.widget_win.set_master_vol(st.master.round());
        let apps: Vec<AudioApp> = st
            .apps
            .into_iter()
            .map(|a| AudioApp { key: ss(a.key), name: ss(a.name), vol: a.vol.round(), muted: a.muted })
            .collect();
        sync_model(&self.m_audio, apps);
    }

    // ------------------------------------------------------------------ AI

    fn select_provider(&mut self, p: usize) {
        self.cfg.ai_provider = p.min(3);
        self.cfg_dirty = true;
        self.main.set_model_id(ss(self.cfg.model()));
        self.main.set_needs_key(p < 3);
        self.main.set_key_saved(p < 3 && ai::has_key(p));
        self.main.set_key_input(ss(""));
        self.main.set_ai_status(ss(""));
        self.m_models.set_vec(Vec::new());
    }

    fn refresh_models(&mut self) {
        let p = self.cfg.ai_provider;
        let url = self.cfg.ollama_url.clone();
        self.main.set_ai_status(ss("Recupero elenco modelli…"));
        std::thread::spawn(move || {
            let r = ai::list_models(p, &url);
            post(move |a| {
                if a.cfg.ai_provider != p {
                    return;
                }
                match r {
                    Ok(list) => {
                        a.main.set_ai_status(ss(format!("{} modelli disponibili.", list.len())));
                        a.m_models.set_vec(list.into_iter().map(SharedString::from).collect::<Vec<_>>());
                    }
                    Err(e) => a.main.set_ai_status(ss(e)),
                }
            });
        });
    }

    fn ai_request(&self, history: Vec<ai::Msg>) -> ai::Request {
        ai::Request {
            provider: self.cfg.ai_provider,
            model: self.cfg.model().to_string(),
            effort: self.cfg.ai_effort.clone(),
            ollama_url: self.cfg.ollama_url.clone(),
            history,
            context: (self.cfg.ai_send_context && self.snapshot.ram_total > 0).then(|| self.snapshot.summary()),
        }
    }

    fn ai_send(&mut self, text: String) {
        let text = text.trim().to_string();
        if text.is_empty() || self.main.get_ai_busy() {
            return;
        }
        self.main.set_ai_input(ss(""));
        self.main.set_page(3);
        self.chat_hist.push(ai::Msg { user: true, text: text.clone() });
        self.m_chat.push(ChatMsg { user: true, text: ss(&text) });
        self.m_chat.push(ChatMsg { user: false, text: ss("…") });
        self.main.set_ai_busy(true);
        self.main.set_ai_status(ss(""));
        self.main.invoke_scroll_chat_end();
        self.ai_gen += 1;
        let gen_ = self.ai_gen;
        let req = self.ai_request(self.chat_hist.clone());
        std::thread::spawn(move || {
            let mut acc = String::new();
            let mut last_post = Instant::now() - Duration::from_secs(1);
            let r = ai::ask(&req, |d| {
                acc.push_str(d);
                // Aggiorna la UI al massimo ~20 volte al secondo.
                if last_post.elapsed() > Duration::from_millis(50) {
                    last_post = Instant::now();
                    let t = acc.clone();
                    post(move |a| a.chat_update(gen_, t, false));
                }
            });
            post(move |a| match r {
                Ok(()) => a.chat_update(gen_, acc, true),
                Err(e) => {
                    a.chat_update(gen_, acc, true);
                    if a.ai_gen == gen_ {
                        a.main.set_ai_status(ss(format!("Errore: {e}")));
                    }
                }
            });
        });
    }

    fn chat_update(&mut self, gen_: u64, text: String, done: bool) {
        if gen_ != self.ai_gen {
            return;
        }
        let last = self.m_chat.row_count().saturating_sub(1);
        let shown = if text.is_empty() && !done { "…".to_string() } else { text.clone() };
        self.m_chat.set_row_data(last, ChatMsg { user: false, text: ss(&shown) });
        self.main.invoke_scroll_chat_end();
        if done {
            self.main.set_ai_busy(false);
            if text.is_empty() {
                let _ = self.m_chat.remove(last);
            } else {
                self.chat_hist.push(ai::Msg { user: false, text });
            }
        }
    }

    // ------------------------------------------------------------------ Launcher

    fn bind_launcher(&self) {
        let l = &self.launcher_win;
        l.window().on_close_requested(|| {
            with_app(|a| a.launcher_open = false);
            CloseRequestResponse::HideWindow
        });
        l.window().on_winit_window_event(|_, ev| {
            if let winit::event::WindowEvent::Focused(false) = ev {
                with_app(|a| a.toggle_launcher(false));
            }
            EventResult::Propagate
        });
        l.on_dismiss(|| with_app(|a| a.toggle_launcher(false)));
        l.on_query_edited(|_| {
            with_app(|a| {
                a.search_timer.start(TimerMode::SingleShot, Duration::from_millis(70), || with_app(|a| a.run_search()));
            })
        });
        l.on_chip_changed(|_| with_app(|a| a.run_search()));
        l.on_activate(|i, ctrl| with_app(move |a| a.activate(i, ctrl)));
        l.on_ask_ai(|q| with_app(move |a| a.launcher_ask(q.to_string())));
    }

    fn toggle_launcher(&mut self, show: bool) {
        if !show {
            if self.launcher_open {
                self.launcher_open = false;
                let _ = self.launcher_win.hide();
            }
            return;
        }
        if self.launcher_open {
            bring_to_front(self.launcher_win.window());
            self.launcher_win.invoke_focus_input();
            return;
        }
        self.launcher_open = true;
        place_on_cursor_monitor(self.launcher_win.window(), 760.0, 600.0);
        let _ = self.launcher_win.show();
        style_popup(self.launcher_win.window());
        bring_to_front(self.launcher_win.window());
        self.launcher_win.invoke_focus_input();
        self.index.refresh_if_stale();
        let stale = self.sources_at.lock().unwrap().is_some_and(|t| t.elapsed() > Duration::from_secs(600));
        if stale {
            refresh_sources(self.games.clone(), self.apps.clone(), self.sources_at.clone(), Duration::ZERO);
        }
        self.run_search();
    }

    fn launcher_status(&self) -> String {
        if self.index.building.load(Ordering::Relaxed) {
            return "Indicizzazione in corso…".into();
        }
        let n = self.index.total();
        let mode = if self.index.is_full() { "tempo reale" } else { "cartelle utente" };
        format!("{} file · {mode}", util::it_int(n as u64))
    }

    fn run_search(&mut self) {
        self.search_seq += 1;
        let q = self.launcher_win.get_query().to_string();
        let chip = self.launcher_win.get_chip();
        self.launcher_win.set_status(ss(self.launcher_status()));
        let (kind, limit) = match chip {
            0 => (search::Kind::All, 20),
            2 => (search::Kind::Documents, 100),
            4 => (search::Kind::All, 200),
            _ => (search::Kind::All, 0),
        };
        if q.trim().is_empty() || limit == 0 {
            self.on_file_hits(self.search_seq, Vec::new());
        } else {
            let _ = self.search_tx.send(SearchReq { seq: self.search_seq, query: q, kind, limit });
        }
    }

    fn on_file_hits(&mut self, seq: u64, hits: Vec<search::Hit>) {
        if seq != self.search_seq {
            return;
        }
        let q = self.launcher_win.get_query().to_string();
        let empty = q.trim().is_empty();
        let chip = self.launcher_win.get_chip();
        let games = self.games.lock().unwrap();
        let apps = self.apps.lock().unwrap();
        let mut b = Builder::new();
        match chip {
            1 => b.games(&launcher::match_games(&games, &q, 100)),
            2 => b.files("DOCUMENTI", &hits),
            3 => b.apps(&launcher::match_apps(&apps, &q, 100)),
            4 => b.files("FILE E CARTELLE", &hits),
            5 => b.commands(&launcher::match_commands(&q, 20)),
            _ => {
                if empty {
                    b.games(&launcher::match_games(&games, "", 5));
                    b.commands(&launcher::match_commands("", 4));
                } else {
                    b.games(&launcher::match_games(&games, &q, 4));
                    b.apps(&launcher::match_apps(&apps, &q, 4));
                    b.files("FILE E CARTELLE", &hits);
                    b.commands(&launcher::match_commands(&q, 3));
                }
            }
        }
        if !empty && chip == 0 {
            b.ask_ai(q.trim());
        }
        drop(games);
        drop(apps);
        self.actions = b.actions;
        self.m_items.set_vec(b.items);
        let sel = self.launcher_win.get_selected();
        if sel >= self.m_items.row_count() as i32 || sel < 0 {
            self.launcher_win.set_selected(0);
        }
    }

    fn activate(&mut self, i: i32, ctrl: bool) {
        let Some(action) = self.actions.get(i.max(0) as usize).cloned() else { return };
        match action {
            Action::AskAi => {
                let q = self.launcher_win.get_query().to_string();
                self.launcher_ask(q);
                return;
            }
            Action::Game(g) => match (&g.folder, ctrl) {
                (Some(f), true) => util::open_folder(std::path::Path::new(f)),
                _ => util::shell_open(&g.launch),
            },
            Action::App(a) => {
                if ctrl {
                    util::reveal(&a.path)
                } else {
                    util::shell_open(&a.path)
                }
            }
            Action::File { path, dir } => {
                if ctrl && !dir {
                    util::reveal(&path)
                } else {
                    util::shell_open(&path)
                }
            }
            Action::Cmd(c) => {
                self.toggle_launcher(false);
                self.run_command(c);
                return;
            }
        }
        self.toggle_launcher(false);
    }

    fn run_command(&mut self, c: Command) {
        match c {
            Command::Dashboard => {
                self.main.set_page(0);
                self.show_main();
            }
            Command::Scratch => self.show_scratch(),
            Command::Settings => {
                self.main.set_page(4);
                self.show_main();
            }
            Command::Lock => unsafe {
                let _ = LockWorkStation();
            },
            Command::Rebuild => self.index.build(ELEVATED.load(Ordering::Relaxed)),
            Command::Quit => {
                self.flush_all();
                slint::quit_event_loop().ok();
            }
        }
    }

    fn launcher_ask(&mut self, q: String) {
        let q = q.trim().to_string();
        if q.is_empty() {
            return;
        }
        self.launcher_win.set_ai_mode(true);
        self.launcher_win.set_ai_busy(true);
        self.launcher_win.set_ai_answer(ss(""));
        self.launcher_ai_gen += 1;
        let gen_ = self.launcher_ai_gen;
        let req = self.ai_request(vec![ai::Msg { user: true, text: q }]);
        std::thread::spawn(move || {
            let mut acc = String::new();
            let mut last = Instant::now() - Duration::from_secs(1);
            let r = ai::ask(&req, |d| {
                acc.push_str(d);
                if last.elapsed() > Duration::from_millis(50) {
                    last = Instant::now();
                    let t = acc.clone();
                    post(move |a| {
                        if a.launcher_ai_gen == gen_ {
                            a.launcher_win.set_ai_answer(ss(t));
                        }
                    });
                }
            });
            post(move |a| {
                if a.launcher_ai_gen != gen_ {
                    return;
                }
                a.launcher_win.set_ai_busy(false);
                match r {
                    Ok(()) => a.launcher_win.set_ai_answer(ss(acc)),
                    Err(e) => a.launcher_win.set_ai_answer(ss(format!("{acc}\n\nErrore: {e}"))),
                }
            });
        });
    }

    // ------------------------------------------------------------------ Scratchpad

    fn bind_scratch(&self) {
        let s = &self.scratch_win;
        s.window().on_close_requested(|| {
            with_app(|a| a.hide_scratch());
            CloseRequestResponse::HideWindow
        });
        s.on_dismiss(|| with_app(|a| a.hide_scratch()));
        s.on_start_drag(|| {
            with_app(|a| {
                a.scratch_win.window().with_winit_window(|w| {
                    let _ = w.drag_window();
                });
            })
        });
        s.on_open_folder(|| {
            with_app(|a| {
                let _ = std::fs::create_dir_all(&a.scratch.dir);
                util::open_folder(&a.scratch.dir);
            })
        });
        s.on_tab_changed(|t| with_app(move |a| a.scratch_tab(t.clamp(0, 2) as usize)));
        s.on_preview_toggled(|_| with_app(|a| a.scratch_derived()));
        s.on_edited(|t| {
            with_app(move |a| {
                let tab = a.scratch.tab;
                a.scratch.set_text(tab, t.to_string());
                a.scratch_win.set_saved(false);
                if tab == 2 {
                    a.scratch_derived();
                }
                a.save_timer.start(TimerMode::SingleShot, Duration::from_secs(5), || with_app(|a| a.flush_scratch()));
            })
        });
        s.on_pin_toggled(|_| {});
    }

    fn show_scratch(&mut self) {
        self.scratch.roll_day(&mut self.last_day);
        self.scratch_win.set_hotkey(ss(&self.cfg.hotkey_scratch));
        self.scratch_tab(self.scratch.tab);
        if !self.scratch_win.window().is_visible() {
            place_on_cursor_monitor(self.scratch_win.window(), 720.0, 560.0);
        }
        let _ = self.scratch_win.show();
        style_popup(self.scratch_win.window());
        bring_to_front(self.scratch_win.window());
        self.scratch_win.invoke_focus_editor();
    }

    fn hide_scratch(&mut self) {
        let _ = self.scratch_win.hide();
        self.flush_scratch();
    }

    fn scratch_tab(&mut self, t: usize) {
        if t != self.scratch.tab {
            self.flush_scratch();
        }
        self.scratch.tab = t;
        let text = self.scratch.text(t).to_string();
        self.scratch_win.set_tab(t as i32);
        self.scratch_win.set_text(ss(&text));
        self.scratch_win.set_file_name(ss(self.scratch.display_name(t)));
        self.scratch_win.set_file_path(ss(self.scratch.path(t).to_string_lossy()));
        self.scratch_win.set_saved(!self.scratch.is_dirty(t));
        self.scratch_derived();
    }

    /// Anteprima Markdown e risultati dei calcoli, calcolati solo quando visibili.
    fn scratch_derived(&mut self) {
        let t = self.scratch.tab;
        let text = self.scratch.text(t).to_string();
        if t == 2 {
            let lines: Vec<CalcLine> = calc::eval_document(&text)
                .into_iter()
                .map(|r| CalcLine { expr: ss(r.expr), result: ss(r.result), error: r.error })
                .collect();
            self.m_calc.set_vec(lines);
        } else if self.scratch_win.get_preview() {
            let blocks: Vec<MdBlock> = scratch::markdown_blocks(&text)
                .into_iter()
                .map(|b| MdBlock { kind: b.kind, text: ss(b.text), checked: b.checked })
                .collect();
            self.m_blocks.set_vec(blocks);
        }
    }

    fn flush_scratch(&mut self) {
        self.save_timer.stop();
        if !self.scratch.any_dirty() {
            return;
        }
        match self.scratch.flush() {
            Ok(()) => self.scratch_win.set_saved(true),
            Err(e) => self.toast(format!("Scratchpad non salvato: {e}")),
        }
    }

    // ------------------------------------------------------------------ Widget dal bordo

    fn bind_widget(&self) {
        let w = &self.widget_win;
        w.window().on_close_requested(|| {
            with_app(|a| a.hide_widget());
            CloseRequestResponse::HideWindow
        });
        w.window().on_winit_window_event(|_, ev| {
            use winit::event::WindowEvent;
            match ev {
                WindowEvent::CursorLeft { .. } => with_app(|a| a.widget_leave(Duration::from_millis(450))),
                WindowEvent::CursorEntered { .. } => with_app(|a| a.widget_timer.stop()),
                WindowEvent::Focused(false) => with_app(|a| a.widget_leave(Duration::from_millis(150))),
                _ => {}
            }
            EventResult::Propagate
        });
        w.on_device_selected(|i| with_app(move |a| drop(a.audio_tx.send(audio::Cmd::SetDefault(i.max(0) as usize)))));
        w.on_master_changed(|v| {
            with_app(move |a| {
                a.last_audio_input = Instant::now();
                let _ = a.audio_tx.send(audio::Cmd::SetMaster(v));
            })
        });
        w.on_master_mute_toggled(|| with_app(|a| drop(a.audio_tx.send(audio::Cmd::ToggleMasterMute))));
        w.on_app_vol(|k, v| {
            with_app(move |a| {
                a.last_audio_input = Instant::now();
                let _ = a.audio_tx.send(audio::Cmd::SetApp(k.to_string(), v));
            })
        });
        w.on_app_mute(|k| with_app(move |a| drop(a.audio_tx.send(audio::Cmd::ToggleAppMute(k.to_string())))));
        w.on_open_dashboard(|| {
            with_app(|a| {
                a.hide_widget();
                a.main.set_page(0);
                a.show_main();
            })
        });
        w.on_open_ai(|| {
            with_app(|a| {
                a.hide_widget();
                a.main.set_page(3);
                a.show_main();
            })
        });
        w.on_open_launcher(|| {
            with_app(|a| {
                a.hide_widget();
                a.toggle_launcher(true);
            })
        });
        w.on_open_scratch(|| {
            with_app(|a| {
                a.hide_widget();
                a.show_scratch();
            })
        });
        w.on_lock(|| {
            with_app(|a| {
                a.hide_widget();
                unsafe {
                    let _ = LockWorkStation();
                }
            })
        });
        w.on_pin_toggled(|pinned| {
            with_app(move |a| {
                if pinned {
                    a.widget_timer.stop();
                } else if !cursor_in(a.widget_win.window()) {
                    a.widget_leave(Duration::from_millis(450));
                }
            })
        });
        w.on_dismiss(|| with_app(|a| a.hide_widget()));
    }

    /// Mostra il widget accanto al bordo, centrato sul punto toccato dal cursore.
    fn reveal_widget(&mut self, t: edge::Trigger, grace: Duration) {
        if self.widget_open {
            return;
        }
        let (s, wk) = (t.mon.scale, t.mon.work);
        let margin = (8.0 * s).round() as i32;
        let h_log = WIDGET_H.min((wk.bottom - wk.top) as f32 / s - 16.0).max(360.0);
        let (w, h) = ((WIDGET_W * s).round() as i32, (h_log * s).round() as i32);
        let fit = |v: i32, lo: i32, hi: i32| v.min(hi).max(lo);
        let (x, y) = match t.side {
            0 => (wk.left + margin, fit(t.along - h / 2, wk.top + margin, wk.bottom - margin - h)),
            1 => (wk.right - margin - w, fit(t.along - h / 2, wk.top + margin, wk.bottom - margin - h)),
            2 => (fit(t.along - w / 2, wk.left + margin, wk.right - margin - w), wk.top + margin),
            _ => (fit(t.along - w / 2, wk.left + margin, wk.right - margin - w), wk.bottom - margin - h),
        };
        let pos = slint::PhysicalPosition::new(x, y);
        let ww = &self.widget_win;
        ww.set_side(t.side as i32);
        ww.set_panel_height(h_log);
        ww.set_shown(false);
        ww.set_pinned(false);
        ww.window().set_position(pos);
        self.widget_open = true;
        self.edge.pause(true);
        self.update_sampling();
        let _ = self.widget_win.show();
        if !self.widget_styled {
            self.widget_styled = true;
            no_activate(self.widget_win.window());
            style_popup(self.widget_win.window());
        }
        // Dopo lo show: riposiziona (schermi con DPI diversi) e avvia l'animazione d'entrata.
        Timer::single_shot(Duration::ZERO, move || {
            with_app(move |a| {
                if a.widget_open {
                    a.widget_win.window().set_position(pos);
                    a.widget_win.set_shown(true);
                }
            })
        });
        // Cursore non sopra il widget (margine, barra delle applicazioni): si richiude se non ci entra.
        if !cursor_in(self.widget_win.window()) {
            self.widget_leave(grace);
        }
    }

    fn hide_widget(&mut self) {
        if !self.widget_open {
            return;
        }
        self.widget_open = false;
        self.widget_timer.stop();
        self.widget_win.set_shown(false);
        self.widget_win.set_pinned(false);
        let _ = self.widget_win.hide();
        self.update_sampling();
        self.edge.pause(false);
    }

    fn widget_leave(&mut self, delay: Duration) {
        if !self.widget_open || self.widget_win.get_pinned() {
            return;
        }
        self.widget_timer.start(TimerMode::SingleShot, delay, || with_app(|a| a.widget_autohide()));
    }

    fn widget_autohide(&mut self) {
        if !self.widget_open || self.widget_win.get_pinned() || cursor_in(self.widget_win.window()) {
            return;
        }
        if edge::buttons_down() {
            // Slider trascinato oltre il bordo del widget: riprova dopo il rilascio.
            self.widget_leave(Duration::from_millis(300));
            return;
        }
        self.hide_widget();
    }

    /// Apertura dal menu dell'area di notifica o con "Prova ora".
    fn show_widget_manual(&mut self, monitor: &str, side: u8) {
        let mons = edge::monitors();
        let Some(m) = edge::pick(&mons, monitor).cloned() else { return };
        self.hide_widget();
        self.reveal_widget(edge::Trigger::centered(m, side.min(3)), Duration::from_secs(4));
    }

    /// Elenco degli schermi per le Impostazioni (aggiornato a ogni apertura della dashboard).
    fn refresh_monitors(&mut self) {
        let mons = edge::monitors();
        let mut labels = vec![ss("Schermo principale (automatico)")];
        let mut keys = vec![String::new()];
        for m in &mons {
            labels.push(ss(m.label()));
            keys.push(m.key.clone());
        }
        let saved = self.cfg.edge_monitor.clone();
        let idx = match keys.iter().position(|k| k.eq_ignore_ascii_case(&saved)) {
            Some(i) => i,
            None => {
                // Schermo salvato ma scollegato: resta selezionato, si usa il principale finché non torna.
                labels.push(ss(format!("{} (non collegato)", saved.trim_start_matches(r"\\.\"))));
                keys.push(saved);
                keys.len() - 1
            }
        };
        self.main.set_edge_monitors(ModelRc::new(VecModel::from(labels)));
        self.main.set_edge_monitor_index(idx as i32);
        self.edge_keys = keys;
        self.edge_mons = mons;
        self.update_edge_note();
    }

    fn update_edge_note(&self) {
        let m = &self.main;
        let key = self.edge_keys.get(m.get_edge_monitor_index().max(0) as usize).cloned().unwrap_or_default();
        let note = if m.get_edge_enabled() {
            edge::pick(&self.edge_mons, &key).and_then(|mon| edge::side_note(mon, m.get_edge_side().clamp(0, 3) as u8))
        } else {
            None
        };
        m.set_edge_note(ss(note.unwrap_or("")));
    }

    // ------------------------------------------------------------------ Impostazioni, hotkey, tray

    fn load_settings_into_ui(&mut self) {
        let c = self.cfg.clone();
        let m = &self.main;
        m.set_hk_launcher(ss(&c.hotkey_launcher));
        m.set_hk_scratch(ss(&c.hotkey_scratch));
        m.set_hk_audio(ss(&c.hotkey_audio));
        m.set_autostart(c.autostart);
        m.set_scratch_dir(ss(&c.scratch_dir));
        m.set_accent_index(c.accent as i32);
        m.set_provider_index(c.ai_provider.min(3) as i32);
        m.set_model_id(ss(c.model()));
        m.set_effort_index(match c.ai_effort.as_str() {
            "medium" => 1,
            "high" => 2,
            _ => 0,
        });
        m.set_ai_context(c.ai_send_context);
        m.set_ollama_url(ss(&c.ollama_url));
        m.set_needs_key(c.ai_provider < 3);
        m.set_key_saved(c.ai_provider < 3 && ai::has_key(c.ai_provider));
        m.set_elevated(ELEVATED.load(Ordering::Relaxed));
        m.set_edge_enabled(c.edge_enabled);
        m.set_edge_side(c.edge_side.min(3) as i32);
        let delay = edge::DELAYS_MS.iter().enumerate().min_by_key(|(_, d)| d.abs_diff(c.edge_delay_ms)).map_or(2, |(i, _)| i);
        m.set_edge_delay_index(delay as i32);
        m.set_app_version(ss(update::CURRENT));
        m.set_update_enabled(update::REPO.is_some());
        m.set_update_check(c.update_check);
        self.scratch_win.set_hotkey(ss(&c.hotkey_scratch));
        self.refresh_monitors();
        self.refresh_profiles();
    }

    fn accent_color(&self) -> Color {
        let (r, g, b) = config::ACCENTS[self.cfg.accent.min(3)];
        Color::from_rgb_u8(r, g, b)
    }

    fn apply_accent(&self) {
        let c = self.accent_color();
        self.main.global::<Theme>().set_accent(c);
        self.launcher_win.global::<Theme>().set_accent(c);
        self.scratch_win.global::<Theme>().set_accent(c);
        self.widget_win.global::<Theme>().set_accent(c);
        if let Some(t) = &self.tray {
            let _ = t.set_icon(tray_icon(config::ACCENTS[self.cfg.accent.min(3)]));
        }
    }

    fn apply_settings(&mut self) {
        let m = &self.main;
        let mut errors = Vec::new();
        let hl = m.get_hk_launcher().trim().to_string();
        let hs = m.get_hk_scratch().trim().to_string();
        let ha = m.get_hk_audio().trim().to_string();
        let mut parsed: Vec<(&str, HotKey)> = Vec::new();
        let mut hk_errors = Vec::new();
        for (label, text) in [("Launcher", &hl), ("Scratchpad", &hs), ("Profilo audio", &ha)] {
            // Solo la scorciatoia del profilo audio può restare vuota (disattivata).
            if text.is_empty() && label == "Profilo audio" {
                continue;
            }
            match parse_hotkey(text) {
                Ok(hk) => match parsed.iter().find(|(_, p)| p.id() == hk.id()) {
                    Some((other, _)) => hk_errors.push(format!("{label} e {other} usano la stessa scorciatoia")),
                    None => parsed.push((label, hk)),
                },
                Err(e) => hk_errors.push(format!("{label}: {e}")),
            }
        }
        if hk_errors.is_empty() {
            self.cfg.hotkey_launcher = hl;
            self.cfg.hotkey_scratch = hs;
            self.cfg.hotkey_audio = ha;
        } else {
            errors.extend(hk_errors);
        }
        self.cfg.update_check = m.get_update_check();
        let autostart = m.get_autostart();
        if autostart != self.cfg.autostart {
            match config::set_autostart(autostart) {
                Ok(()) => self.cfg.autostart = autostart,
                Err(e) => errors.push(format!("avvio automatico: {e}")),
            }
        }
        let dir = m.get_scratch_dir().trim().to_string();
        if !dir.is_empty() && dir != self.cfg.scratch_dir {
            match self.scratch.change_dir(&dir) {
                Ok(()) => self.cfg.scratch_dir = dir,
                Err(e) => errors.push(format!("cartella Scratchpad: {e}")),
            }
        }
        self.cfg.edge_enabled = m.get_edge_enabled();
        self.cfg.edge_side = m.get_edge_side().clamp(0, 3) as u8;
        self.cfg.edge_delay_ms = edge::DELAYS_MS[m.get_edge_delay_index().clamp(0, 4) as usize];
        self.cfg.edge_monitor = self.edge_keys.get(m.get_edge_monitor_index().max(0) as usize).cloned().unwrap_or_default();
        self.edge.set(self.cfg.edge_settings());
        self.cfg.accent = m.get_accent_index().clamp(0, 3) as usize;
        self.apply_accent();
        self.render_res();
        self.setup_hotkeys();
        self.cfg_dirty = false;
        if let Err(e) = self.cfg.save() {
            errors.push(format!("salvataggio: {e}"));
        }
        self.scratch_win.set_hotkey(ss(&self.cfg.hotkey_scratch));
        let msg = if errors.is_empty() { "Impostazioni salvate.".to_string() } else { format!("Attenzione: {}", errors.join("; ")) };
        self.main.set_settings_msg(ss(msg));
    }

    fn setup_hotkeys(&mut self) {
        if self.hotkeys.is_none() {
            match GlobalHotKeyManager::new() {
                Ok(m) => self.hotkeys = Some(m),
                Err(e) => {
                    self.main.set_settings_msg(ss(format!("Scorciatoie globali non disponibili: {e}")));
                    return;
                }
            }
            GlobalHotKeyEvent::set_event_handler(Some(|e: GlobalHotKeyEvent| {
                if e.state == HotKeyState::Pressed {
                    let id = e.id;
                    post(move |a| a.on_hotkey(id));
                }
            }));
        }
        let mgr = self.hotkeys.as_ref().unwrap();
        for hk in [self.hk_launcher.take(), self.hk_scratch.take(), self.hk_audio.take()].into_iter().flatten() {
            let _ = mgr.unregister(hk);
        }
        let mut errs = Vec::new();
        let wanted = [self.cfg.hotkey_launcher.clone(), self.cfg.hotkey_scratch.clone(), self.cfg.hotkey_audio.clone()];
        for (slot, s) in wanted.into_iter().enumerate() {
            if slot == 2 && s.trim().is_empty() {
                continue;
            }
            match parse_hotkey(&s) {
                Ok(hk) => match mgr.register(hk) {
                    Ok(()) => {
                        *match slot {
                            0 => &mut self.hk_launcher,
                            1 => &mut self.hk_scratch,
                            _ => &mut self.hk_audio,
                        } = Some(hk);
                    }
                    Err(e) => errs.push(format!("{s}: già in uso ({e})")),
                },
                Err(e) => errs.push(e),
            }
        }
        if !errs.is_empty() {
            self.main.set_settings_msg(ss(format!("Scorciatoie: {}", errs.join("; "))));
        }
    }

    fn on_hotkey(&mut self, id: u32) {
        if self.hk_launcher.is_some_and(|h| h.id() == id) {
            let open = self.launcher_open;
            self.toggle_launcher(!open);
        } else if self.hk_scratch.is_some_and(|h| h.id() == id) {
            if self.scratch_win.window().is_visible() {
                self.hide_scratch();
            } else {
                self.show_scratch();
            }
        } else if self.hk_audio.is_some_and(|h| h.id() == id) {
            if self.cfg.audio_profiles.is_empty() {
                self.show_osd("Nessun profilo audio", "Creane uno in Quadro › Audio › Profili audio", true);
            } else {
                self.profile_via_hotkey = true;
                let _ = self.audio_tx.send(audio::Cmd::CycleProfiles(self.cfg.audio_profiles.clone(), self.last_profile));
            }
        }
    }

    fn setup_tray(&mut self) {
        let menu = Menu::new();
        let [open, launch, scratch, widget, quit] = self.tray_ids.clone();
        let i_open = MenuItem::with_id(open, "Apri Quadro", true, None);
        let i_launch = MenuItem::with_id(launch, format!("Launcher\t{}", self.cfg.hotkey_launcher), true, None);
        let i_scratch = MenuItem::with_id(scratch, format!("Scratchpad\t{}", self.cfg.hotkey_scratch), true, None);
        let i_widget = MenuItem::with_id(widget, "Widget", true, None);
        let i_quit = MenuItem::with_id(quit, "Esci", true, None);
        let _ = menu.append_items(&[&i_open, &i_launch, &i_scratch, &i_widget, &PredefinedMenuItem::separator(), &i_quit]);
        let icon = tray_icon(config::ACCENTS[self.cfg.accent.min(3)]);
        // Il menu resta condiviso con la tray: serve per aggiungere la voce di aggiornamento.
        let mut b = TrayIconBuilder::new().with_menu(Box::new(menu.clone())).with_tooltip("Quadro").with_menu_on_left_click(false);
        self.tray_menu = Some(menu);
        if let Some(i) = icon {
            b = b.with_icon(i);
        }
        self.tray = b.build().ok();
        TrayIconEvent::set_event_handler(Some(|e: TrayIconEvent| {
            if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = e {
                post(|a| a.show_main());
            }
        }));
        MenuEvent::set_event_handler(Some(Arc::new(|e: MenuEvent| {
            let id = e.id.0.clone();
            post(move |a| match id.as_str() {
                "open" => a.show_main(),
                "launcher" => a.toggle_launcher(true),
                "scratch" => a.show_scratch(),
                "widget" => {
                    let (key, side) = (a.cfg.edge_monitor.clone(), a.cfg.edge_side);
                    a.show_widget_manual(&key, side);
                }
                "update" => {
                    a.show_main();
                    a.main.set_page(4);
                }
                "quit" => {
                    a.flush_all();
                    slint::quit_event_loop().ok();
                }
                _ => {}
            });
        })));
    }

    // ------------------------------------------------------------------ Profili audio

    fn refresh_profiles(&self) {
        let known = !self.audio_ids.is_empty();
        let rows: Vec<AudioProfileRow> = self
            .cfg
            .audio_profiles
            .iter()
            .enumerate()
            .map(|(i, p)| {
                let mut detail = format!("{} · {:.0}%", if p.device.is_empty() { "Dispositivo" } else { &p.device }, p.master);
                if p.muted {
                    detail += " · muto";
                }
                match p.apps.len() {
                    0 => {}
                    1 => detail += " · 1 app",
                    n => detail += &format!(" · {n} app"),
                }
                let present = self.audio_ids.contains(&p.device_id) || self.m_devices.iter().any(|d| d.as_str() == p.device);
                if known && !present {
                    detail += " · non collegato";
                }
                AudioProfileRow {
                    name: ss(&p.name),
                    detail: ss(detail),
                    active: self.last_profile == Some(i) && p.device_id == self.audio_default_id,
                }
            })
            .collect();
        sync_model(&self.m_profiles, rows);
    }

    fn save_profile(&mut self, name: &str) {
        let name: String = name.trim().chars().take(40).collect();
        let exists = self.cfg.audio_profiles.iter().any(|p| p.name.eq_ignore_ascii_case(&name));
        let msg = if name.is_empty() {
            "Dai un nome al profilo."
        } else if !exists && self.cfg.audio_profiles.len() >= MAX_PROFILES {
            "Hai già 20 profili: eliminane uno per salvarne un altro."
        } else {
            // Il thread audio legge i valori reali dopo aver applicato le modifiche ancora in coda.
            let _ = self.audio_tx.send(audio::Cmd::Capture(name));
            return;
        };
        self.main.set_profile_msg(ss(msg));
    }

    fn on_profile_captured(&mut self, p: config::AudioProfile) {
        if p.device_id.is_empty() {
            self.main.set_profile_msg(ss("Nessun dispositivo di uscita attivo: profilo non salvato."));
            return;
        }
        let summary = format!("{}, volume {:.0}%, {} app", p.device, p.master, p.apps.len());
        let list = &mut self.cfg.audio_profiles;
        let (i, verb) = match list.iter().position(|q| q.name.eq_ignore_ascii_case(&p.name)) {
            Some(i) => {
                list[i] = p;
                (i, "aggiornato")
            }
            None => {
                list.push(p);
                (list.len() - 1, "salvato")
            }
        };
        // La configurazione attuale è questo profilo: la scorciatoia passerà al successivo.
        self.last_profile = Some(i);
        let name = self.cfg.audio_profiles[i].name.clone();
        let msg = match self.cfg.save() {
            Ok(()) => format!("Profilo «{name}» {verb}: {summary}."),
            Err(e) => format!("Profilo «{name}» creato ma non salvato su disco: {e}"),
        };
        self.main.set_profile_name(ss(""));
        self.main.set_profile_msg(ss(msg));
    }

    fn apply_profile(&mut self, i: i32) {
        let Some(p) = usize::try_from(i).ok().and_then(|i| self.cfg.audio_profiles.get(i)).cloned() else { return };
        self.profile_via_hotkey = false;
        self.main.set_profile_armed(-1);
        let _ = self.audio_tx.send(audio::Cmd::ApplyProfile(i as usize, p));
    }

    /// Eliminazione in due passi: il primo clic arma il pulsante ("Conferma") per 4 secondi.
    fn delete_profile(&mut self, i: i32) {
        let Some(idx) = usize::try_from(i).ok().filter(|&x| x < self.cfg.audio_profiles.len()) else { return };
        if self.main.get_profile_armed() != i {
            self.main.set_profile_armed(i);
            self.profile_timer.start(TimerMode::SingleShot, Duration::from_secs(4), || with_app(|a| a.main.set_profile_armed(-1)));
            return;
        }
        self.profile_timer.stop();
        self.main.set_profile_armed(-1);
        let p = self.cfg.audio_profiles.remove(idx);
        self.last_profile = match self.last_profile {
            Some(l) if l == idx => None,
            Some(l) if l > idx => Some(l - 1),
            l => l,
        };
        let msg = match self.cfg.save() {
            Ok(()) => format!("Profilo «{}» eliminato.", p.name),
            Err(e) => format!("Profilo «{}» eliminato, ma il salvataggio non è riuscito: {e}", p.name),
        };
        self.main.set_profile_msg(ss(msg));
        self.refresh_profiles();
    }

    fn on_profile_applied(&mut self, r: audio::Applied) {
        // L'indice si riferisce all'elenco inviato: vale solo se il profilo è ancora lì.
        if self.cfg.audio_profiles.get(r.index).is_some_and(|p| p.name == r.name) {
            self.last_profile = Some(r.index);
        }
        let detail = if r.device_missing {
            format!("{} non collegato: applicati solo i volumi delle app", r.device)
        } else {
            r.device.clone()
        };
        if std::mem::take(&mut self.profile_via_hotkey) {
            self.show_osd(&r.name, &detail, r.device_missing);
        } else if r.device_missing {
            self.main.set_profile_msg(ss(format!("«{}»: {detail}.", r.name)));
        } else {
            self.main.set_profile_msg(ss(format!("Profilo «{}» applicato.", r.name)));
        }
    }

    /// Avviso in basso al centro dello schermo del cursore; non prende il focus e sparisce da solo.
    /// Non compare sopra un'app a schermo intero (gioco, video, presentazione), come il widget.
    fn show_osd(&mut self, heading: &str, detail: &str, warn: bool) {
        let Some((mon, r, s)) = cursor_monitor() else { return };
        if edge::fullscreen_covers(mon) {
            return;
        }
        let o = &self.osd_win;
        o.set_heading(ss(heading));
        o.set_detail(ss(detail));
        o.set_warn(warn);
        let (w, h) = ((OSD_W * s).round() as i32, (OSD_H * s).round() as i32);
        let pos = slint::PhysicalPosition::new(r.left + ((r.right - r.left) - w) / 2, r.bottom - h - (48.0 * s).round() as i32);
        o.window().set_position(pos);
        let _ = o.show();
        if !self.osd_styled {
            self.osd_styled = true;
            no_activate(o.window());
            style_popup(o.window());
        }
        // Dopo lo show: riposiziona (schermi con DPI diversi).
        Timer::single_shot(Duration::ZERO, move || with_app(move |a| a.osd_win.window().set_position(pos)));
        self.osd_timer.start(TimerMode::SingleShot, Duration::from_millis(1800), || {
            with_app(|a| {
                let _ = a.osd_win.hide();
            })
        });
    }

    // ------------------------------------------------------------------ Aggiornamenti

    fn set_update_busy(&mut self, busy: bool, status: &str) {
        self.update_busy = busy;
        self.main.set_update_busy(busy);
        self.main.set_update_status(ss(status));
    }

    fn check_updates(&mut self, manual: bool) {
        if self.update_busy || update::REPO.is_none() {
            return;
        }
        self.set_update_busy(true, "Controllo degli aggiornamenti…");
        let spawned = std::thread::Builder::new().name("update".into()).spawn(move || {
            let r = update::check();
            post(move |a| a.on_update_checked(r, manual));
        });
        if let Err(e) = spawned {
            self.set_update_busy(false, &format!("Controllo non avviato: {e}"));
        }
    }

    fn on_update_checked(&mut self, r: Result<Option<update::Release>, String>, manual: bool) {
        match r {
            Ok(Some(rel)) => {
                self.set_update_busy(false, &format!("Disponibile la versione {} (in uso: {}).", rel.version, update::CURRENT));
                self.main.set_update_version(ss(&rel.version));
                self.announce_update(&rel.version);
                self.update = Some(rel);
            }
            Ok(None) => {
                self.set_update_busy(false, &format!("Quadro è aggiornato (versione {}).", update::CURRENT));
                self.main.set_update_version(ss(""));
                self.update = None;
            }
            Err(e) if manual => self.set_update_busy(false, &format!("Controllo non riuscito: {e}.")),
            Err(e) => self.set_update_busy(false, &format!("Controllo automatico non riuscito: {e}.")),
        }
    }

    /// Voce in cima al menu della tray e tooltip: l'aggiornamento non interrompe mai l'utente.
    fn announce_update(&mut self, version: &str) {
        let text = format!("Aggiorna Quadro alla versione {version}…");
        if let Some(item) = &self.tray_update {
            item.set_text(text);
        } else if let Some(menu) = &self.tray_menu {
            let item = MenuItem::with_id("update", text, true, None);
            if menu.insert_items(&[&item, &PredefinedMenuItem::separator()], 0).is_ok() {
                self.tray_update = Some(item);
            }
        }
        if let Some(t) = &self.tray {
            let _ = t.set_tooltip(Some(format!("Quadro · aggiornamento {version} disponibile")));
        }
    }

    fn install_update(&mut self) {
        let Some(rel) = self.update.clone() else { return };
        if self.update_busy {
            return;
        }
        self.set_update_busy(true, &format!("Download e verifica della versione {}…", rel.version));
        let spawned = std::thread::Builder::new().name("update".into()).spawn(move || {
            let r = update::install(&rel);
            post(move |a| a.on_update_installed(r));
        });
        if let Err(e) = spawned {
            self.set_update_busy(false, &format!("Aggiornamento non avviato: {e}"));
        }
    }

    fn on_update_installed(&mut self, r: Result<std::path::PathBuf, String>) {
        match r {
            Ok(exe) => {
                self.set_update_busy(true, "Aggiornamento installato: riavvio…");
                self.flush_all();
                // La nuova istanza attende che questa rilasci il mutex di istanza singola (--restart).
                match std::process::Command::new(&exe).arg("--restart").spawn() {
                    Ok(_) => {
                        slint::quit_event_loop().ok();
                    }
                    Err(e) => self.set_update_busy(false, &format!("Aggiornamento installato: riavvia Quadro per usarlo ({e}).")),
                }
            }
            Err(e) => self.set_update_busy(false, &format!("Aggiornamento non riuscito: {e}.")),
        }
    }

    fn flush_all(&mut self) {
        self.flush_scratch();
        if self.cfg_dirty {
            self.cfg_dirty = false;
            let _ = self.cfg.save();
        }
    }

    fn shutdown(&mut self) {
        self.flush_all();
        self.tray = None;
    }
}

/// Aggiorna un VecModel riga per riga quando la struttura non cambia (evita di ricreare le righe).
fn sync_model<T: Clone + PartialEq + 'static>(m: &VecModel<T>, v: Vec<T>) {
    if m.row_count() != v.len() {
        m.set_vec(v);
        return;
    }
    for (i, r) in v.into_iter().enumerate() {
        if m.row_data(i).as_ref() != Some(&r) {
            m.set_row_data(i, r);
        }
    }
}
