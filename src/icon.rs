//! Icona di Quadro disegnata in codice, senza file binari nel repository: `build.rs` ne ricava il
//! file .ico dell'eseguibile, il programma l'icona dell'area di notifica nel colore d'accento.
//! Ogni dimensione ha misure intere in pixel, quindi niente ridimensionamenti sfocati a 16–24 px.

/// Colore delle celle: lo sfondo dell'app (`Theme.bg`).
const CELL: [f32; 3] = [15.0, 17.0, 21.0];

/// Misure in pixel di una dimensione dell'icona.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Geometry {
    /// Distanza fra il bordo dell'icona e la piastra.
    pub margin: u32,
    /// Lato della piastra.
    pub plate: u32,
    /// Margine interno fra piastra e celle.
    pub pad: u32,
    /// Spazio fra le celle (mai sotto 2 px).
    pub gap: u32,
    /// Lato di ogni cella.
    pub cell: u32,
}

/// Proporzioni: margine 1/16, margine interno 18% e spazio 8% della piastra, arrotondati in modo
/// che le due celle abbiano lo stesso lato intero.
pub fn geometry(size: u32) -> Geometry {
    let margin = size / 16;
    let plate = size - 2 * margin;
    let pad = plate * 18 / 100;
    let inner = plate.saturating_sub(2 * pad);
    let mut gap = ((plate * 8 + 50) / 100).max(2);
    if inner.saturating_sub(gap) % 2 == 1 {
        gap += 1;
    }
    let cell = inner.saturating_sub(gap) / 2;
    Geometry { margin, plate, pad, gap, cell }
}

/// Pixel RGBA non premoltiplicati, righe dall'alto. Piastra nel colore d'accento (da 32 px con una
/// leggera sfumatura verticale), celle 2×2: diagonale principale piena, l'altra al 50%.
pub fn rgba(size: u32, accent: [u8; 3]) -> Vec<u8> {
    let g = geometry(size);
    let m = g.margin as f32;
    let p = g.plate as f32;
    let plate = Rect { x: m, y: m, w: p, h: p, r: p * 0.22 };
    let acc = accent.map(f32::from);
    let (top, bottom) = if size >= 32 { (acc.map(|v| v + (255.0 - v) * 0.08), acc.map(|v| v * 0.94)) } else { (acc, acc) };
    let c0 = m + g.pad as f32;
    let c1 = c0 + (g.cell + g.gap) as f32;
    let cell = |x: f32, y: f32| Rect { x, y, w: g.cell as f32, h: g.cell as f32, r: g.cell as f32 * 0.22 };
    let cells = [(cell(c0, c0), 1.0), (cell(c1, c0), 0.5), (cell(c0, c1), 0.5), (cell(c1, c1), 1.0)];

    let mut out = Vec::with_capacity((size * size * 4) as usize);
    for y in 0..size {
        let py = y as f32 + 0.5;
        let t = ((py - m) / p).clamp(0.0, 1.0);
        let base: [f32; 3] = std::array::from_fn(|i| top[i] + (bottom[i] - top[i]) * t);
        for x in 0..size {
            let px = x as f32 + 0.5;
            let a = plate.coverage(px, py);
            if a <= 0.0 {
                out.extend_from_slice(&[0, 0, 0, 0]);
                continue;
            }
            let mut rgb = base;
            for (r, opacity) in &cells {
                let k = r.coverage(px, py) * opacity;
                if k > 0.0 {
                    for (c, dark) in rgb.iter_mut().zip(CELL) {
                        *c += (dark - *c) * k;
                    }
                }
            }
            out.extend_from_slice(&[byte(rgb[0]), byte(rgb[1]), byte(rgb[2]), byte(a * 255.0)]);
        }
    }
    out
}

struct Rect {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    r: f32,
}

impl Rect {
    /// Frazione del pixel con centro (px, py) coperta dal rettangolo arrotondato, ricavata dalla
    /// distanza con segno: i bordi su coordinate intere restano netti, gli angoli sfumano.
    fn coverage(&self, px: f32, py: f32) -> f32 {
        let (hw, hh) = (self.w / 2.0, self.h / 2.0);
        let qx = (px - (self.x + hw)).abs() - (hw - self.r);
        let qy = (py - (self.y + hh)).abs() - (hh - self.r);
        let d = qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - self.r;
        (0.5 - d).clamp(0.0, 1.0)
    }
}

fn byte(v: f32) -> u8 {
    v.round().clamp(0.0, 255.0) as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    const BLUE: [u8; 3] = [0x4C, 0x9A, 0xFF];

    #[test]
    fn geometry_is_pixel_exact() {
        for size in 16..=256 {
            let g = geometry(size);
            assert_eq!(2 * g.margin + g.plate, size, "{size}");
            assert_eq!(2 * g.pad + 2 * g.cell + g.gap, g.plate, "{size}");
            assert!(g.gap >= 2 && g.cell >= 4, "{size}: {g:?}");
        }
        assert_eq!(geometry(16), Geometry { margin: 1, plate: 14, pad: 2, gap: 2, cell: 4 });
        assert_eq!(geometry(256), Geometry { margin: 16, plate: 224, pad: 40, gap: 18, cell: 63 });
    }

    #[test]
    fn pixels_match_the_design() {
        for size in [16, 20, 24, 32, 48, 256] {
            let g = geometry(size);
            let px = rgba(size, BLUE);
            assert_eq!(px.len(), (size * size * 4) as usize);
            let at = |x: u32, y: u32| -> [u8; 4] { px[((y * size + x) * 4) as usize..][..4].try_into().unwrap() };
            // Angoli trasparenti, bordo della piastra pieno.
            assert_eq!(at(0, 0)[3], 0, "{size}");
            assert_eq!(at(size / 2, g.margin)[3], 255, "{size}");
            // Centro delle celle: piena in alto a sinistra, al 50% in alto a destra.
            let c = g.margin + g.pad + g.cell / 2;
            assert_eq!(at(c, c), [15, 17, 21, 255], "{size}");
            let half = at(c + g.cell + g.gap, c);
            assert!(half[2] > 100 && half[2] < 160 && half[3] == 255, "{size}: {half:?}");
            // Spazio fra le celle: colore della piastra.
            let gap = at(g.margin + g.pad + g.cell + g.gap / 2, c);
            assert!(gap[2] > 230, "{size}: {gap:?}");
        }
        // Sotto i 32 px la piastra è a tinta unita, quindi esattamente il colore d'accento.
        let g = geometry(16);
        let px = rgba(16, BLUE);
        let i = ((g.margin + 1) * 16 + 8) as usize * 4;
        assert_eq!(&px[i..i + 3], &BLUE);
    }
}
