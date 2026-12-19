//! Temperatura della GPU principale dalle librerie dei driver: NVML (NVIDIA) e ADL (AMD).
//! Le DLL si caricano solo da System32 (mai dalla cartella corrente o dal PATH) e solo mentre il
//! campionamento è attivo. Se una funzione manca o fallisce, la temperatura non viene mostrata.
//! Le GPU Intel non hanno un'interfaccia pubblica equivalente nel driver: nessuna lettura.

use std::ffi::c_void;
use std::ptr::null_mut;

use windows::Win32::Foundation::{FreeLibrary, HMODULE};
use windows::Win32::System::Com::CoTaskMemAlloc;
use windows::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};
use windows::core::{HSTRING, PCSTR, s};

pub const NVIDIA: u32 = 0x10DE;
pub const AMD: u32 = 0x1002;

type NvmlVoid = unsafe extern "C" fn() -> i32;
type NvmlCount = unsafe extern "C" fn(*mut u32) -> i32;
type NvmlHandle = unsafe extern "C" fn(u32, *mut *mut c_void) -> i32;
type NvmlPciInfo = unsafe extern "C" fn(*mut c_void, *mut u32) -> i32;
type NvmlTemp = unsafe extern "C" fn(*mut c_void, u32, *mut u32) -> i32;

type AdlAlloc = unsafe extern "system" fn(i32) -> *mut c_void;
type AdlCreate = unsafe extern "C" fn(AdlAlloc, i32, *mut *mut c_void) -> i32;
type AdlDestroy = unsafe extern "C" fn(*mut c_void) -> i32;
type AdlCount = unsafe extern "C" fn(*mut c_void, *mut i32) -> i32;
type AdlInfo = unsafe extern "C" fn(*mut c_void, *mut u32, i32) -> i32;
type AdlCaps = unsafe extern "C" fn(*mut c_void, i32, *mut i32, *mut i32, *mut i32) -> i32;
type AdlPmLog = unsafe extern "C" fn(*mut c_void, i32, *mut i32) -> i32;
type AdlOdnTemp = unsafe extern "C" fn(*mut c_void, i32, i32, *mut i32) -> i32;

/// `AdapterInfo` dell'SDK ADL su Windows: 1572 byte.
const ADL_INFO: usize = 1572;
/// `ADLPMLogDataOutput`: un int seguito da 256 coppie (supportato, valore).
const PMLOG_SENSORS: usize = 256;
const PMLOG_TEMPERATURE_EDGE: usize = 8;
const ODN_TEMPERATURE_EDGE: i32 = 1;

pub struct GpuTemp(Backend);

enum Backend {
    Nvml { _lib: Lib, dev: *mut c_void, temp: NvmlTemp, shutdown: NvmlVoid },
    Adl { _lib: Lib, ctx: *mut c_void, index: i32, pmlog: Option<AdlPmLog>, odn: Option<AdlOdnTemp>, destroy: AdlDestroy },
}

impl GpuTemp {
    /// `vendor` e `device`: identificativi PCI della GPU principale (da DXGI).
    pub fn open(vendor: u32, device: u32) -> Option<Self> {
        match vendor {
            NVIDIA => nvml(device),
            AMD => adl(device),
            _ => None,
        }
        .map(GpuTemp)
    }

    /// Gradi Celsius; `None` se il driver non risponde o il valore non è plausibile.
    pub fn read(&mut self) -> Option<f32> {
        match &self.0 {
            Backend::Nvml { dev, temp, .. } => {
                let mut t = 0u32;
                // SAFETY: `dev` è un handle valido finché NVML è inizializzato (fino a Drop).
                let ok = unsafe { temp(*dev, 0, &mut t) } == 0;
                (ok && (1..150).contains(&t)).then_some(t as f32)
            }
            Backend::Adl { ctx, index, pmlog, odn, .. } => {
                if let Some(q) = pmlog {
                    let mut out = [0i32; 1 + 2 * PMLOG_SENSORS];
                    // SAFETY: il buffer ha la dimensione di ADLPMLogDataOutput; `ctx` vale fino a Drop.
                    if unsafe { q(*ctx, *index, out.as_mut_ptr()) } == 0 {
                        let (supported, value) = (out[1 + 2 * PMLOG_TEMPERATURE_EDGE], out[2 + 2 * PMLOG_TEMPERATURE_EDGE]);
                        if supported != 0 && (1..150).contains(&value) {
                            return Some(value as f32);
                        }
                    }
                }
                let t = (*odn)?;
                let mut milli = 0i32;
                // SAFETY: come sopra; la temperatura OverdriveN è in millesimi di grado.
                let ok = unsafe { t(*ctx, *index, ODN_TEMPERATURE_EDGE, &mut milli) } == 0;
                (ok && (1000..150_000).contains(&milli)).then_some(milli as f32 / 1000.0)
            }
        }
    }
}

impl Drop for GpuTemp {
    fn drop(&mut self) {
        // La DLL (`_lib`) viene scaricata dopo, quando il campo viene distrutto.
        unsafe {
            match &self.0 {
                Backend::Nvml { shutdown, .. } => {
                    shutdown();
                }
                Backend::Adl { ctx, destroy, .. } => {
                    destroy(*ctx);
                }
            }
        }
    }
}

struct Lib(HMODULE);

impl Lib {
    fn system32(name: &str) -> Option<Self> {
        unsafe { LoadLibraryExW(&HSTRING::from(name), None, LOAD_LIBRARY_SEARCH_SYSTEM32) }.ok().map(Lib)
    }

    /// Percorso assoluto: le dipendenze della DLL si cercano nella sua cartella e in System32.
    fn absolute(path: &std::path::Path) -> Option<Self> {
        let flags = LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32;
        unsafe { LoadLibraryExW(&HSTRING::from(path.as_os_str()), None, flags) }.ok().map(Lib)
    }

    /// SAFETY: `T` deve essere il tipo di puntatore a funzione corretto per il simbolo.
    unsafe fn sym<T: Copy>(&self, name: PCSTR) -> Option<T> {
        const { assert!(size_of::<T>() == size_of::<usize>()) };
        let f = unsafe { GetProcAddress(self.0, name) }?;
        Some(unsafe { std::mem::transmute_copy(&f) })
    }
}

impl Drop for Lib {
    fn drop(&mut self) {
        unsafe {
            let _ = FreeLibrary(self.0);
        }
    }
}

fn nvml(device: u32) -> Option<Backend> {
    // Driver DCH: System32. Driver più vecchi: cartella NVSMI.
    let lib = Lib::system32("nvml.dll").or_else(|| {
        let pf = std::env::var_os("ProgramW6432").or_else(|| std::env::var_os("ProgramFiles"))?;
        Lib::absolute(&std::path::Path::new(&pf).join("NVIDIA Corporation").join("NVSMI").join("nvml.dll"))
    })?;
    unsafe {
        let init: NvmlVoid = lib.sym(s!("nvmlInit_v2"))?;
        let shutdown: NvmlVoid = lib.sym(s!("nvmlShutdown"))?;
        let count: NvmlCount = lib.sym(s!("nvmlDeviceGetCount_v2"))?;
        let handle: NvmlHandle = lib.sym(s!("nvmlDeviceGetHandleByIndex_v2"))?;
        let temp: NvmlTemp = lib.sym(s!("nvmlDeviceGetTemperature"))?;
        let pci: Option<NvmlPciInfo> = lib.sym(s!("nvmlDeviceGetPciInfo_v3"));
        if init() != 0 {
            return None;
        }
        let mut n = 0u32;
        let mut chosen = None;
        if count(&mut n) == 0 {
            for i in 0..n.min(64) {
                let mut d = null_mut();
                if handle(i, &mut d) != 0 {
                    continue;
                }
                chosen.get_or_insert(d);
                // nvmlPciInfo_t (68 byte): pciDeviceId = (device << 16) | vendor, al byte 28.
                let mut info = [0u32; 32];
                if let Some(pci) = pci
                    && pci(d, info.as_mut_ptr()) == 0
                    && info[7] == ((device << 16) | NVIDIA)
                {
                    chosen = Some(d);
                    break;
                }
            }
        }
        match chosen {
            Some(dev) => Some(Backend::Nvml { _lib: lib, dev, temp, shutdown }),
            None => {
                shutdown();
                None
            }
        }
    }
}

/// Memoria per ADL: la libreria la usa solo per i dati che restituisce, e qui non ne vengono chiesti.
unsafe extern "system" fn adl_alloc(size: i32) -> *mut c_void {
    unsafe { CoTaskMemAlloc(size.max(0) as usize) }
}

fn adl(device: u32) -> Option<Backend> {
    let lib = Lib::system32("atiadlxx.dll")?;
    unsafe {
        let create: AdlCreate = lib.sym(s!("ADL2_Main_Control_Create"))?;
        let destroy: AdlDestroy = lib.sym(s!("ADL2_Main_Control_Destroy"))?;
        let count: AdlCount = lib.sym(s!("ADL2_Adapter_NumberOfAdapters_Get"))?;
        let info: AdlInfo = lib.sym(s!("ADL2_Adapter_AdapterInfo_Get"))?;
        let caps: Option<AdlCaps> = lib.sym(s!("ADL2_Overdrive_Caps"));
        let pmlog: Option<AdlPmLog> = lib.sym(s!("ADL2_New_QueryPMLogData_Get"));
        let odn: Option<AdlOdnTemp> = lib.sym(s!("ADL2_OverdriveN_Temperature_Get"));
        let mut ctx = null_mut();
        if create(adl_alloc, 1, &mut ctx) != 0 || ctx.is_null() {
            return None;
        }
        let Some(index) = adl_adapter(ctx, count, info, device) else {
            destroy(ctx);
            return None;
        };
        // Overdrive 8 (Vega 20, RDNA): sensori PMLog. Prima (Polaris, Vega): OverdriveN.
        let mut version = 0;
        if let Some(caps) = caps {
            let (mut supported, mut enabled) = (0, 0);
            let _ = caps(ctx, index, &mut supported, &mut enabled, &mut version);
        }
        Some(Backend::Adl { _lib: lib, ctx, index, pmlog: pmlog.filter(|_| version >= 8), odn, destroy })
    }
}

/// Indice ADL della GPU con l'ID dispositivo PCI dato (la prima AMD se nessuna corrisponde).
unsafe fn adl_adapter(ctx: *mut c_void, count: AdlCount, info: AdlInfo, device: u32) -> Option<i32> {
    let mut n = 0;
    if unsafe { count(ctx, &mut n) } != 0 || !(1..=256).contains(&n) {
        return None;
    }
    let mut buf = vec![0u32; n as usize * ADL_INFO / 4];
    if unsafe { info(ctx, buf.as_mut_ptr(), (n as usize * ADL_INFO) as i32) } != 0 {
        return None;
    }
    let bytes: Vec<u8> = buf.iter().flat_map(|v| v.to_le_bytes()).collect();
    let needle = format!("DEV_{device:04X}");
    let mut first = None;
    for e in bytes.as_chunks::<ADL_INFO>().0 {
        let int = |o: usize| i32::from_le_bytes([e[o], e[o + 1], e[o + 2], e[o + 3]]);
        let text = |o: usize| {
            let raw = &e[o..o + 256];
            String::from_utf8_lossy(&raw[..raw.iter().position(|&b| b == 0).unwrap_or(raw.len())]).to_uppercase()
        };
        // iVendorID: oltre a filtrare le schede AMD verifica che il layout sia quello atteso.
        if int(276) != AMD as i32 {
            continue;
        }
        let index = int(4);
        first.get_or_insert(index);
        // strUDID (byte 8) e strPNPString (byte 1312): "PCI\VEN_1002&DEV_73BF&…"
        if text(8).contains(&needle) || text(1312).contains(&needle) {
            return Some(index);
        }
    }
    first
}
