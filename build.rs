//! Compila l'interfaccia Slint e, per Windows, incorpora nell'eseguibile l'icona disegnata da
//! `src/icon.rs` (nessun file immagine nel repository) e le informazioni di versione.

#[path = "src/icon.rs"]
#[allow(dead_code)]
mod icon;

use std::env;
use std::path::PathBuf;

/// Dimensioni nel file .ico: titolo e area di notifica ai vari DPI (16–40), Esplora file (48–256).
const SIZES: [u32; 8] = [16, 20, 24, 32, 40, 48, 64, 256];
/// L'eseguibile usa sempre il blu; solo l'area di notifica segue l'accento scelto.
const BLUE: [u8; 3] = [0x4C, 0x9A, 0xFF];

fn main() {
    let config = slint_build::CompilerConfiguration::new().with_style("fluent-dark".into());
    slint_build::compile_with_config("ui/app.slint", config).expect("compilazione UI Slint");

    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=src/icon.rs");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        windows_resources();
    }
}

fn windows_resources() {
    let out = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
    std::fs::write(out.join("quadro.ico"), ico()).expect("scrittura di quadro.ico");

    let num = |k: &str| env::var(k).ok().and_then(|s| s.parse::<u16>().ok()).unwrap_or(0);
    let (major, minor, patch) = (num("CARGO_PKG_VERSION_MAJOR"), num("CARGO_PKG_VERSION_MINOR"), num("CARGO_PKG_VERSION_PATCH"));
    let version = env::var("CARGO_PKG_VERSION").unwrap_or_default();
    // Il file .ico è cercato in OUT_DIR, che embed-resource passa al compilatore di risorse
    // (rc.exe o windres) come cartella di inclusione: niente percorsi assoluti nel file .rc.
    // FileDescription è il nome mostrato da Gestione attività. Lingua: italiano (0x0410), Unicode.
    let rc = format!(
        r#"1 ICON "quadro.ico"
1 VERSIONINFO
FILEVERSION {major},{minor},{patch},0
PRODUCTVERSION {major},{minor},{patch},0
FILEFLAGSMASK 0x3F
FILEFLAGS 0x0
FILEOS 0x40004
FILETYPE 0x1
FILESUBTYPE 0x0
BEGIN
  BLOCK "StringFileInfo"
  BEGIN
    BLOCK "041004B0"
    BEGIN
      VALUE "FileDescription", "Quadro"
      VALUE "FileVersion", "{version}"
      VALUE "InternalName", "quadro"
      VALUE "OriginalFilename", "quadro.exe"
      VALUE "ProductName", "Quadro"
      VALUE "ProductVersion", "{version}"
    END
  END
  BLOCK "VarFileInfo"
  BEGIN
    VALUE "Translation", 0x0410, 1200
  END
END
"#
    );
    let rc_path = out.join("quadro.rc");
    std::fs::write(&rc_path, rc).expect("scrittura di quadro.rc");
    // Obbligatorio: meglio una build fallita che un eseguibile senza icona né versione.
    if let Err(e) = embed_resource::compile(&rc_path, embed_resource::NONE).manifest_required() {
        panic!("risorse Windows non compilate ({e}): serve rc.exe (Windows SDK) o windres (MinGW)");
    }
}

/// File .ico a 32 bit: BMP fino a 64 px (letti da qualsiasi componente di Windows), PNG a 256 px.
fn ico() -> Vec<u8> {
    let images: Vec<(u32, Vec<u8>)> = SIZES.iter().map(|&s| (s, if s >= 256 { png(s) } else { dib(s) })).collect();
    let mut f = Vec::new();
    f.extend_from_slice(&0u16.to_le_bytes()); // riservato
    f.extend_from_slice(&1u16.to_le_bytes()); // tipo: icona
    f.extend_from_slice(&(images.len() as u16).to_le_bytes());
    let mut offset = 6 + 16 * images.len() as u32;
    for (size, data) in &images {
        let side = if *size >= 256 { 0 } else { *size as u8 }; // 0 = 256
        f.extend_from_slice(&[side, side, 0, 0]);
        f.extend_from_slice(&1u16.to_le_bytes()); // piani
        f.extend_from_slice(&32u16.to_le_bytes()); // bit per pixel
        f.extend_from_slice(&(data.len() as u32).to_le_bytes());
        f.extend_from_slice(&offset.to_le_bytes());
        offset += data.len() as u32;
    }
    for (_, data) in &images {
        f.extend_from_slice(data);
    }
    f
}

/// Immagine DIB: BITMAPINFOHEADER, pixel BGRA dal basso, maschera AND a 1 bit (1 = trasparente).
fn dib(size: u32) -> Vec<u8> {
    let px = icon::rgba(size, BLUE);
    let mask_row = size.div_ceil(32) * 4;
    let mut d = Vec::with_capacity(40 + (size * size * 4 + mask_row * size) as usize);
    for v in [40u32, size, size * 2] {
        d.extend_from_slice(&v.to_le_bytes());
    }
    d.extend_from_slice(&1u16.to_le_bytes());
    d.extend_from_slice(&32u16.to_le_bytes());
    for v in [0u32, size * size * 4 + mask_row * size, 0, 0, 0, 0] {
        d.extend_from_slice(&v.to_le_bytes());
    }
    for y in (0..size).rev() {
        for x in 0..size {
            let i = ((y * size + x) * 4) as usize;
            d.extend_from_slice(&[px[i + 2], px[i + 1], px[i], px[i + 3]]);
        }
    }
    for y in (0..size).rev() {
        let mut row = vec![0u8; mask_row as usize];
        for x in 0..size {
            if px[((y * size + x) * 4 + 3) as usize] == 0 {
                row[(x / 8) as usize] |= 0x80 >> (x % 8);
            }
        }
        d.extend_from_slice(&row);
    }
    d
}

fn png(size: u32) -> Vec<u8> {
    let mut buf = Vec::new();
    let mut enc = png::Encoder::new(&mut buf, size, size);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    enc.set_compression(png::Compression::High);
    let mut w = enc.write_header().expect("intestazione PNG");
    w.write_image_data(&icon::rgba(size, BLUE)).expect("dati PNG");
    w.finish().expect("chiusura PNG");
    buf
}
