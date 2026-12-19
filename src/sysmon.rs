//! Monitor risorse: campiona solo mentre la dashboard o il widget sono visibili; in background il thread
//! dorme (park) e rilascia le query PDH e il buffer dei processi.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use windows::Wdk::System::SystemInformation::{NtQuerySystemInformation, SystemProcessInformation};
use windows::Win32::Foundation::{CloseHandle, FILETIME, STATUS_INFO_LENGTH_MISMATCH};
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, IDXGIFactory1};
use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
use windows::Win32::System::Performance::{
    PDH_FMT_COUNTERVALUE, PDH_FMT_COUNTERVALUE_ITEM_W, PDH_FMT_DOUBLE, PDH_HCOUNTER, PDH_HQUERY, PdhAddEnglishCounterW,
    PdhCloseQuery, PdhCollectQueryData, PdhGetFormattedCounterArrayW, PdhGetFormattedCounterValue, PdhOpenQueryW,
};
use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows::Win32::System::Threading::{
    GetActiveProcessorCount, GetSystemTimes, OpenProcess, PROCESS_TERMINATE, TerminateProcess,
};
use windows::Win32::System::WindowsProgramming::SYSTEM_PROCESS_INFORMATION;
use windows::core::{PCWSTR, w};

use crate::util;

pub const HIST: usize = 30;

#[derive(Clone, Default)]
pub struct ProcInfo {
    pub name: String,
    pub count: u32,
    pub cpu: f32,
    pub ram: u64,
    pub gpu: f32,
    pub pids: Vec<u32>,
}

#[derive(Clone, Default)]
pub struct Snapshot {
    pub cpu: f32,
    pub threads: u32,
    pub ram_used: u64,
    pub ram_total: u64,
    pub gpu: f32,
    pub vram_used: u64,
    pub vram_total: u64,
    /// Temperatura della GPU principale in °C (NVIDIA e AMD; assente se il driver non la fornisce).
    pub gpu_temp: Option<f32>,
    pub disk_used: u64,
    pub disk_total: u64,
    pub disk_active: f32,
    pub hist: [Vec<f32>; 4],
    pub procs: Vec<ProcInfo>,
}

impl Snapshot {
    /// Riassunto testuale per l'assistente AI (inviato solo se l'utente lo abilita).
    pub fn summary(&self) -> String {
        let mut s = format!(
            "Stato del PC: CPU {:.0}% ({} thread logici), RAM {} / {} ({:.0}%), GPU {:.0}% (VRAM {} / {}), disco C: {} / {}.",
            self.cpu,
            self.threads,
            util::human_bytes(self.ram_used),
            util::human_bytes(self.ram_total),
            pct(self.ram_used, self.ram_total),
            self.gpu,
            util::human_bytes(self.vram_used),
            util::human_bytes(self.vram_total),
            util::human_bytes(self.disk_used),
            util::human_bytes(self.disk_total),
        );
        if let Some(t) = self.gpu_temp {
            s += &format!(" Temperatura GPU {t:.0} °C.");
        }
        s += "\nProcessi più pesanti:\n";
        for p in self.procs.iter().take(10) {
            s += &format!("- {} ×{}: CPU {:.1}%, RAM {}, GPU {:.0}%\n", p.name, p.count, p.cpu, util::human_bytes(p.ram), p.gpu);
        }
        s
    }
}

pub fn pct(a: u64, b: u64) -> f32 {
    if b == 0 { 0.0 } else { a as f32 * 100.0 / b as f32 }
}

fn ft(f: FILETIME) -> u64 {
    ((f.dwHighDateTime as u64) << 32) | f.dwLowDateTime as u64
}

struct Pdh {
    q: PDH_HQUERY,
    gpu_engine: PDH_HCOUNTER,
    gpu_mem: PDH_HCOUNTER,
    disk_idle: PDH_HCOUNTER,
}

impl Pdh {
    fn new() -> Option<Self> {
        unsafe {
            let mut q = PDH_HQUERY::default();
            if PdhOpenQueryW(PCWSTR::null(), 0, &mut q) != 0 {
                return None;
            }
            let mut p = Pdh { q, gpu_engine: Default::default(), gpu_mem: Default::default(), disk_idle: Default::default() };
            PdhAddEnglishCounterW(q, w!("\\GPU Engine(*)\\Utilization Percentage"), 0, &mut p.gpu_engine);
            PdhAddEnglishCounterW(q, w!("\\GPU Adapter Memory(*)\\Dedicated Usage"), 0, &mut p.gpu_mem);
            PdhAddEnglishCounterW(q, w!("\\PhysicalDisk(_Total)\\% Idle Time"), 0, &mut p.disk_idle);
            PdhCollectQueryData(q);
            Some(p)
        }
    }

    fn array(&self, c: PDH_HCOUNTER) -> Vec<(String, f64)> {
        if c.is_invalid() {
            return vec![];
        }
        unsafe {
            let (mut size, mut count) = (0u32, 0u32);
            PdhGetFormattedCounterArrayW(c, PDH_FMT_DOUBLE, &mut size, &mut count, None);
            if size == 0 {
                return vec![];
            }
            let n = (size as usize).div_ceil(std::mem::size_of::<PDH_FMT_COUNTERVALUE_ITEM_W>());
            let mut buf = vec![PDH_FMT_COUNTERVALUE_ITEM_W::default(); n + 1];
            if PdhGetFormattedCounterArrayW(c, PDH_FMT_DOUBLE, &mut size, &mut count, Some(buf.as_mut_ptr())) != 0 {
                return vec![];
            }
            buf.iter()
                .take(count as usize)
                .filter(|it| it.FmtValue.CStatus == 0)
                .map(|it| (it.szName.to_string().unwrap_or_default(), it.FmtValue.Anonymous.doubleValue))
                .collect()
        }
    }

    fn single(&self, c: PDH_HCOUNTER) -> Option<f64> {
        if c.is_invalid() {
            return None;
        }
        unsafe {
            let mut v = PDH_FMT_COUNTERVALUE::default();
            (PdhGetFormattedCounterValue(c, PDH_FMT_DOUBLE, None, &mut v) == 0 && v.CStatus == 0).then_some(v.Anonymous.doubleValue)
        }
    }
}

impl Drop for Pdh {
    fn drop(&mut self) {
        unsafe {
            PdhCloseQuery(self.q);
        }
    }
}

/// Processo letto da `NtQuerySystemInformation`.
struct RawProc {
    pid: u32,
    name: String,
    create: u64,
    /// Tempo kernel + utente, in unità da 100 ns.
    cpu: u64,
    /// Working set privato: la colonna "Memoria" di Gestione attività.
    private_ws: u64,
}

/// Tutti i processi con una sola chiamata di sistema: nessun handle aperto e dati completi anche senza admin
/// (Toolhelp + `OpenProcess` escludeva i servizi di sistema, es. l'antivirus).
fn read_processes(buf: &mut Vec<u64>, out: &mut Vec<RawProc>) -> bool {
    out.clear();
    if buf.is_empty() {
        buf.resize(64 * 1024, 0); // 512 KB, riusati a ogni campione
    }
    let mut ok = false;
    for _ in 0..4 {
        let mut need = 0u32;
        let st = unsafe { NtQuerySystemInformation(SystemProcessInformation, buf.as_mut_ptr().cast(), (buf.len() * 8) as u32, &mut need) };
        if st == STATUS_INFO_LENGTH_MISMATCH {
            buf.resize((need as usize + 64 * 1024).div_ceil(8), 0);
            continue;
        }
        ok = st.0 >= 0;
        break;
    }
    if !ok {
        return false;
    }
    let total = buf.len() * 8;
    let base = buf.as_ptr() as *const u8;
    let size = std::mem::size_of::<SYSTEM_PROCESS_INFORMATION>();
    let mut off = 0usize;
    while off + size <= total {
        // SAFETY: voce interamente nel buffer; gli offset del kernel sono allineati a 8 byte come il Vec<u64>.
        let p = unsafe { &*(base.add(off) as *const SYSTEM_PROCESS_INFORMATION) };
        // Reserved1 = WorkingSetPrivateSize(0) HardFaultCount(8) ThreadsHighWatermark(12) CycleTime(16)
        //             CreateTime(24) UserTime(32) KernelTime(40)
        let r = &p.Reserved1;
        let rd = |o: usize| u64::from_le_bytes(r[o..o + 8].try_into().unwrap());
        let name = if p.ImageName.Buffer.is_null() || p.ImageName.Length == 0 {
            String::new()
        } else {
            // Il nome punta dentro lo stesso buffer.
            String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(p.ImageName.Buffer.0, p.ImageName.Length as usize / 2) })
        };
        out.push(RawProc {
            pid: p.UniqueProcessId.0 as usize as u32,
            name,
            create: rd(24),
            cpu: rd(32).wrapping_add(rd(40)),
            private_ws: rd(0),
        });
        if p.NextEntryOffset == 0 {
            break;
        }
        off += p.NextEntryOffset as usize;
    }
    true
}

struct Sampler {
    prev_sys: (u64, u64, u64),
    prev_t: Instant,
    /// pid -> (istante di creazione, tempo CPU): l'istante distingue i pid riutilizzati.
    prev_cpu: HashMap<u32, (u64, u64)>,
    buf: Vec<u64>,
    raw: Vec<RawProc>,
    pdh: Option<Pdh>,
    vram_total: u64,
    gpu_temp: Option<crate::gputemp::GpuTemp>,
    threads: u32,
}

impl Sampler {
    fn new() -> Self {
        let gpu = main_gpu();
        Self {
            prev_sys: sys_times(),
            prev_t: Instant::now(),
            prev_cpu: HashMap::new(),
            buf: Vec::new(),
            raw: Vec::new(),
            pdh: Pdh::new(),
            vram_total: gpu.vram,
            gpu_temp: crate::gputemp::GpuTemp::open(gpu.vendor, gpu.device),
            threads: unsafe { GetActiveProcessorCount(0xFFFF) },
        }
    }

    fn sample(&mut self, snap: &mut Snapshot) {
        let now = Instant::now();
        let wall = now.duration_since(self.prev_t).as_nanos() as f64 / 100.0;
        self.prev_t = now;

        let (idle, kernel, user) = sys_times();
        let (pi, pk, pu) = self.prev_sys;
        self.prev_sys = (idle, kernel, user);
        let total = (kernel - pk) + (user - pu);
        snap.cpu = if total > 0 { (100.0 * (1.0 - (idle - pi) as f64 / total as f64)).clamp(0.0, 100.0) as f32 } else { 0.0 };
        snap.threads = self.threads;

        unsafe {
            let mut m = MEMORYSTATUSEX { dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
            if GlobalMemoryStatusEx(&mut m).is_ok() {
                snap.ram_total = m.ullTotalPhys;
                snap.ram_used = m.ullTotalPhys - m.ullAvailPhys;
            }
            let (mut free, mut tot) = (0u64, 0u64);
            if GetDiskFreeSpaceExW(w!("C:\\"), None, Some(&mut tot), Some(&mut free)).is_ok() {
                snap.disk_total = tot;
                snap.disk_used = tot - free;
            }
        }

        let mut gpu_by_pid: HashMap<u32, f64> = HashMap::new();
        snap.gpu = 0.0;
        snap.vram_used = 0;
        snap.vram_total = self.vram_total;
        snap.gpu_temp = self.gpu_temp.as_mut().and_then(|t| t.read());
        if let Some(p) = &self.pdh {
            unsafe {
                PdhCollectQueryData(p.q);
            }
            let mut by_type: HashMap<String, f64> = HashMap::new();
            for (inst, v) in p.array(p.gpu_engine) {
                let pid = inst.strip_prefix("pid_").and_then(|r| r.split('_').next()).and_then(|s| s.parse::<u32>().ok());
                let ty = inst.rsplit("engtype_").next().unwrap_or("").to_string();
                *by_type.entry(ty).or_default() += v;
                if let Some(pid) = pid {
                    let e = gpu_by_pid.entry(pid).or_default();
                    *e = e.max(v);
                }
            }
            snap.gpu = by_type.values().copied().fold(0.0, f64::max).min(100.0) as f32;
            snap.vram_used = p.array(p.gpu_mem).iter().map(|(_, v)| *v as u64).sum();
            snap.disk_active = p.single(p.disk_idle).map(|i| (100.0 - i).clamp(0.0, 100.0) as f32).unwrap_or(0.0);
        }

        // Processi
        let ncpu = self.threads.max(1) as f64;
        let mut groups: HashMap<String, ProcInfo> = HashMap::new();
        let mut next = HashMap::with_capacity(self.raw.len().max(256));
        if read_processes(&mut self.buf, &mut self.raw) {
            for p in &self.raw {
                // 0 = Idle, 4 = System
                if p.pid <= 4 || p.name.is_empty() {
                    continue;
                }
                let cpu = match self.prev_cpu.get(&p.pid) {
                    Some(&(created, prev)) if created == p.create && wall > 0.0 => {
                        (p.cpu.saturating_sub(prev) as f64 / wall / ncpu * 100.0) as f32
                    }
                    _ => 0.0,
                };
                next.insert(p.pid, (p.create, p.cpu));
                let g = groups.entry(p.name.to_lowercase()).or_insert_with(|| ProcInfo { name: p.name.clone(), ..Default::default() });
                g.count += 1;
                g.cpu += cpu;
                g.ram += p.private_ws;
                g.gpu += gpu_by_pid.get(&p.pid).copied().unwrap_or(0.0) as f32;
                g.pids.push(p.pid);
            }
        }
        self.prev_cpu = next;
        let mut list: Vec<ProcInfo> = groups.into_values().collect();
        for p in &mut list {
            p.cpu = p.cpu.min(100.0);
            p.gpu = p.gpu.min(100.0);
        }
        list.sort_by(|a, b| {
            let sa = a.cpu as f64 * 4.0 + a.gpu as f64 * 2.0 + a.ram as f64 / 1e8;
            let sb = b.cpu as f64 * 4.0 + b.gpu as f64 * 2.0 + b.ram as f64 / 1e8;
            sb.total_cmp(&sa)
        });
        list.truncate(60);
        snap.procs = list;

        let vals = [snap.cpu, pct(snap.ram_used, snap.ram_total), snap.gpu, snap.disk_active];
        for (h, v) in snap.hist.iter_mut().zip(vals) {
            if h.len() >= HIST {
                h.remove(0);
            }
            h.push(v);
        }
    }
}

fn sys_times() -> (u64, u64, u64) {
    let (mut i, mut k, mut u) = (FILETIME::default(), FILETIME::default(), FILETIME::default());
    unsafe {
        let _ = GetSystemTimes(Some(&mut i), Some(&mut k), Some(&mut u));
    }
    (ft(i), ft(k), ft(u))
}

#[derive(Default)]
struct MainGpu {
    vram: u64,
    vendor: u32,
    device: u32,
}

/// GPU principale: quella hardware con più memoria dedicata (la discreta, se presente).
fn main_gpu() -> MainGpu {
    let mut best = MainGpu::default();
    unsafe {
        let Ok(f) = CreateDXGIFactory1::<IDXGIFactory1>() else { return best };
        let mut i = 0;
        while let Ok(a) = f.EnumAdapters1(i) {
            if let Ok(d) = a.GetDesc1()
                && d.Flags & (DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32) == 0
                && (d.DedicatedVideoMemory as u64 > best.vram || best.vendor == 0)
            {
                best = MainGpu { vram: d.DedicatedVideoMemory as u64, vendor: d.VendorId, device: d.DeviceId };
            }
            i += 1;
        }
    }
    best
}

/// Avvia il thread di campionamento. `visible` controlla quando campionare.
pub fn spawn(visible: Arc<AtomicBool>, on_sample: impl Fn(&Snapshot) + Send + 'static) -> std::thread::Thread {
    let h = std::thread::Builder::new()
        .name("sysmon".into())
        .stack_size(256 * 1024)
        .spawn(move || {
            let mut snap = Snapshot::default();
            loop {
                if !visible.load(Ordering::Relaxed) {
                    std::thread::park();
                    continue;
                }
                let mut s = Sampler::new();
                // Primo campione dopo un breve intervallo: CPU e processi misurati su un tempo significativo.
                std::thread::park_timeout(Duration::from_millis(300));
                while visible.load(Ordering::Relaxed) {
                    s.sample(&mut snap);
                    on_sample(&snap);
                    std::thread::park_timeout(Duration::from_millis(1000));
                }
                // Nessuna finestra visibile: chiude le query PDH e libera il buffer dei processi.
                drop(s);
            }
        })
        .expect("thread sysmon");
    h.thread().clone()
}

const PROTECTED: &[&str] = &[
    "system", "smss.exe", "csrss.exe", "wininit.exe", "winlogon.exe", "services.exe", "lsass.exe", "svchost.exe",
    "fontdrvhost.exe", "dwm.exe", "registry", "memory compression",
];

pub fn kill(name: &str, pids: &[u32]) -> Result<usize, String> {
    if PROTECTED.iter().any(|p| name.eq_ignore_ascii_case(p)) {
        return Err(format!("{name} è un processo di sistema protetto"));
    }
    let me = std::process::id();
    let mut n = 0;
    for &pid in pids.iter().filter(|&&p| p > 4 && p != me) {
        unsafe {
            if let Ok(h) = OpenProcess(PROCESS_TERMINATE, false, pid) {
                if TerminateProcess(h, 1).is_ok() {
                    n += 1;
                }
                let _ = CloseHandle(h);
            }
        }
    }
    if n == 0 { Err(format!("impossibile terminare {name} (permessi insufficienti?)")) } else { Ok(n) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn samples_all_processes_without_handles() {
        let mut s = Sampler::new();
        let mut snap = Snapshot::default();
        std::thread::sleep(Duration::from_millis(200));
        s.sample(&mut snap);
        // Carico CPU misurabile per questo processo.
        let t = Instant::now();
        let mut x = 1u64;
        while t.elapsed() < Duration::from_millis(400) {
            x = std::hint::black_box(x.wrapping_mul(6364136223846793005).wrapping_add(1));
        }
        s.sample(&mut snap);

        assert!(snap.ram_total > 0 && snap.ram_used <= snap.ram_total);
        assert!((0.0..=100.0).contains(&snap.cpu));
        assert!(snap.threads > 0);
        // Processi di sistema inclusi anche senza handle (prima venivano scartati senza admin).
        assert!(s.raw.iter().any(|p| p.name.eq_ignore_ascii_case("csrss.exe")));
        let me = std::process::id();
        let mine = snap.procs.iter().find(|p| p.pids.contains(&me)).expect("processo di test assente");
        assert!(mine.ram > 0, "memoria privata nulla");
        assert!(mine.cpu > 1.0, "CPU del processo di test: {}", mine.cpu);
        assert_eq!(snap.hist[0].len(), 2);
    }
}
