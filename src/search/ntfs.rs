//! Lettura della MFT NTFS tramite FSCTL_ENUM_USN_DATA e aggiornamenti dal journal USN.
//! Solo letture: nessun journal viene creato o modificato.

use std::sync::Arc;
use std::time::Duration;

use windows::Win32::Foundation::{CloseHandle, ERROR_HANDLE_EOF, ERROR_JOURNAL_ENTRY_DELETED, GENERIC_READ, HANDLE};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE, GetDriveTypeW, GetLogicalDriveStringsW,
    GetVolumeInformationW, OPEN_EXISTING,
};
use windows::Win32::System::IO::DeviceIoControl;
use windows::Win32::System::Ioctl::{
    FSCTL_ENUM_USN_DATA, FSCTL_QUERY_USN_JOURNAL, FSCTL_READ_USN_JOURNAL, MFT_ENUM_DATA_V0, READ_USN_JOURNAL_DATA_V0,
    USN_JOURNAL_DATA_V0,
};
use windows::core::HSTRING;

use super::{Index, Volume};
use crate::util;

const DRIVE_FIXED: u32 = 3;
const ATTR_DIR: u32 = 0x10;
const ATTR_HIDDEN: u32 = 0x2;
const ATTR_SYSTEM: u32 = 0x4;
const REASON_FILE_CREATE: u32 = 0x0000_0100;
const REASON_FILE_DELETE: u32 = 0x0000_0200;
const REASON_RENAME_NEW: u32 = 0x0000_2000;
const REC_MASK: u64 = 0x0000_FFFF_FFFF_FFFF;

#[derive(Clone, Copy)]
pub struct Journal {
    id: u64,
    next: i64,
}

struct Vol(HANDLE);
impl Drop for Vol {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}
// SAFETY: un HANDLE di volume può essere usato da qualsiasi thread.
unsafe impl Send for Vol {}

pub fn ntfs_drives() -> Vec<char> {
    let mut buf = [0u16; 256];
    let n = unsafe { GetLogicalDriveStringsW(Some(&mut buf)) } as usize;
    let mut out = Vec::new();
    for root in String::from_utf16_lossy(&buf[..n.min(buf.len())]).split('\0').filter(|s| !s.is_empty()) {
        let h = HSTRING::from(root);
        if unsafe { GetDriveTypeW(&h) } != DRIVE_FIXED {
            continue;
        }
        let mut fs = [0u16; 32];
        let ok = unsafe { GetVolumeInformationW(&h, None, None, None, None, Some(&mut fs)) }.is_ok();
        if ok && util::from_wide(&fs).eq_ignore_ascii_case("NTFS")
            && let Some(c) = root.chars().next()
        {
            out.push(c.to_ascii_uppercase());
        }
    }
    out
}

fn open(letter: char) -> windows::core::Result<Vol> {
    let path = HSTRING::from(format!("\\\\.\\{letter}:"));
    let h = unsafe {
        CreateFileW(
            &path,
            GENERIC_READ.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_FLAGS_AND_ATTRIBUTES(0),
            None,
        )
    }?;
    Ok(Vol(h))
}

fn query_journal(v: &Vol) -> windows::core::Result<USN_JOURNAL_DATA_V0> {
    let mut jd = USN_JOURNAL_DATA_V0::default();
    let mut ret = 0u32;
    unsafe {
        DeviceIoControl(
            v.0,
            FSCTL_QUERY_USN_JOURNAL,
            None,
            0,
            Some(&mut jd as *mut _ as *mut _),
            std::mem::size_of::<USN_JOURNAL_DATA_V0>() as u32,
            Some(&mut ret),
            None,
        )
    }?;
    Ok(jd)
}

struct Rec<'a> {
    frn: u64,
    parent: u64,
    reason: u32,
    attrs: u32,
    name: &'a [u8],
}

#[inline]
fn rd_u16(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([b[o], b[o + 1]])
}
#[inline]
fn rd_u32(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}
#[inline]
fn rd_u64(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(b[o..o + 8].try_into().unwrap())
}

/// Itera sui record USN_RECORD_V2/V3 di un buffer (dopo gli 8 byte iniziali).
fn records(buf: &[u8], mut f: impl FnMut(Rec)) {
    let mut off = 8;
    while off + 60 <= buf.len() {
        let len = rd_u32(buf, off) as usize;
        if len == 0 || off + len > buf.len() {
            break;
        }
        let r = &buf[off..off + len];
        let major = rd_u16(r, 4);
        let rec = match major {
            2 => {
                let nl = rd_u16(r, 56) as usize;
                let no = rd_u16(r, 58) as usize;
                (no + nl <= r.len()).then(|| Rec {
                    frn: rd_u64(r, 8),
                    parent: rd_u64(r, 16),
                    reason: rd_u32(r, 40),
                    attrs: rd_u32(r, 52),
                    name: &r[no..no + nl],
                })
            }
            3 if r.len() >= 76 => {
                let nl = rd_u16(r, 72) as usize;
                let no = rd_u16(r, 74) as usize;
                (no + nl <= r.len()).then(|| Rec {
                    frn: rd_u64(r, 8),
                    parent: rd_u64(r, 24),
                    reason: rd_u32(r, 56),
                    attrs: rd_u32(r, 68),
                    name: &r[no..no + nl],
                })
            }
            _ => None,
        };
        if let Some(rec) = rec {
            f(rec);
        }
        off += len;
    }
}

fn utf16_name(b: &[u8]) -> String {
    let w: Vec<u16> = b.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
    String::from_utf16_lossy(&w)
}

fn apply(vol: &mut Volume, r: &Rec) {
    let idx = (r.frn & REC_MASK) as u32;
    let parent = (r.parent & REC_MASK) as u32;
    let name = utf16_name(r.name);
    let hidden = r.attrs & (ATTR_HIDDEN | ATTR_SYSTEM) != 0 || name.starts_with('$');
    vol.set(idx, parent, &name, r.attrs & ATTR_DIR != 0, hidden);
}

pub fn enumerate(letter: char) -> Result<(Volume, Journal), String> {
    let v = open(letter).map_err(|e| e.message())?;
    let jd = query_journal(&v).map_err(|e| format!("journal USN non attivo: {}", e.message()))?;
    let mut vol = Volume::new(&format!("{letter}:"), true);
    let mut med = MFT_ENUM_DATA_V0 { StartFileReferenceNumber: 0, LowUsn: 0, HighUsn: jd.NextUsn };
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let mut ret = 0u32;
        let r = unsafe {
            DeviceIoControl(
                v.0,
                FSCTL_ENUM_USN_DATA,
                Some(&med as *const _ as *const _),
                std::mem::size_of::<MFT_ENUM_DATA_V0>() as u32,
                Some(buf.as_mut_ptr() as *mut _),
                buf.len() as u32,
                Some(&mut ret),
                None,
            )
        };
        if let Err(e) = r {
            if e.code() == ERROR_HANDLE_EOF.to_hresult() {
                break;
            }
            return Err(e.message());
        }
        let ret = ret as usize;
        if ret <= 8 {
            break;
        }
        med.StartFileReferenceNumber = rd_u64(&buf, 0);
        records(&buf[..ret], |r| apply(&mut vol, &r));
    }
    vol.shrink();
    Ok((vol, Journal { id: jd.UsnJournalID, next: jd.NextUsn }))
}

/// Segue il journal USN del volume. La chiamata è bloccante: il thread dorme nel kernel
/// finché non avvengono creazioni, eliminazioni o rinomini (le sole modifiche ai dati non lo svegliano).
pub fn watch(index: Arc<Index>, slot: usize, letter: char, mut j: Journal, generation: u64) {
    let Ok(v) = open(letter) else { return };
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        if index.current_gen() != generation {
            return;
        }
        let rd = READ_USN_JOURNAL_DATA_V0 {
            StartUsn: j.next,
            ReasonMask: REASON_FILE_CREATE | REASON_FILE_DELETE | REASON_RENAME_NEW,
            ReturnOnlyOnClose: 0,
            Timeout: 0,
            BytesToWaitFor: 1,
            UsnJournalID: j.id,
        };
        let mut ret = 0u32;
        let r = unsafe {
            DeviceIoControl(
                v.0,
                FSCTL_READ_USN_JOURNAL,
                Some(&rd as *const _ as *const _),
                std::mem::size_of::<READ_USN_JOURNAL_DATA_V0>() as u32,
                Some(buf.as_mut_ptr() as *mut _),
                buf.len() as u32,
                Some(&mut ret),
                None,
            )
        };
        if let Err(e) = r {
            if e.code() == ERROR_JOURNAL_ENTRY_DELETED.to_hresult() {
                // Il journal è stato riciclato: serve una nuova lettura completa.
                index.build(true);
            }
            return;
        }
        let ret = ret as usize;
        if ret < 8 || index.current_gen() != generation {
            continue;
        }
        j.next = rd_u64(&buf, 0) as i64;
        let data = &buf[..ret];
        index.with_volume(slot, |vol| {
            records(data, |r| {
                if r.reason & REASON_FILE_DELETE != 0 {
                    vol.remove((r.frn & REC_MASK) as u32);
                } else if r.reason & (REASON_FILE_CREATE | REASON_RENAME_NEW) != 0 {
                    apply(vol, &r);
                }
            });
            vol.maybe_compact();
        });
        // Raggruppa le raffiche di modifiche: al massimo un risveglio al secondo.
        std::thread::sleep(Duration::from_secs(1));
    }
}
