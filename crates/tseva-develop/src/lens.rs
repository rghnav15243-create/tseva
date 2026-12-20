//! Lens profiles stored by the camera in the RAW file. Sony writes the lens's own
//! distortion, vignetting and lateral chromatic aberration curves into every ARW
//! (tags 0x7032, 0x7035, 0x7037), so third-party lenses that no profile database
//! knows are still corrected. DNGs (phones, Adobe DNG Converter, Leica, Pentax, …) carry
//! the same in their opcode lists: WarpRectilinear (distortion and colour fringes),
//! FixVignetteRadial, and the GainMaps phones use for lens shading (read here as a radial
//! vignetting curve). Each curve is a list of knots evenly spaced from the centre
//! (radius 0) to the corner (radius 1, half the diagonal).

use std::path::Path;

#[derive(Clone, Debug, PartialEq)]
pub struct LensProfile {
    /// Source radius ÷ output radius (distortion).
    pub dist: Vec<f32>,
    /// Extra radial scale for red and blue (chromatic aberration).
    pub ca_r: Vec<f32>,
    pub ca_b: Vec<f32>,
    /// Brightness gain that undoes vignetting (≥ 1 towards the corners).
    pub vig: Vec<f32>,
}

/// Linear interpolation of evenly spaced knots at radius r (0..1, clamped).
#[inline(always)]
pub fn knot(v: &[f32], r: f32) -> f32 {
    match v.len() {
        0 => 1.0,
        1 => v[0],
        n => {
            let t = (r.max(0.0) * (n - 1) as f32).min((n - 1) as f32);
            let i = (t as usize).min(n - 2);
            let f = t - i as f32;
            v[i] * (1.0 - f) + v[i + 1] * f
        }
    }
}

impl LensProfile {
    /// Reads the profile from a Sony ARW or a DNG; None for other files or when absent.
    pub fn from_raw(path: &Path) -> Option<Self> {
        let ext = path.extension()?.to_str()?.to_ascii_lowercase();
        if ext != "arw" && ext != "dng" {
            return None;
        }
        use std::io::{Read, Seek, SeekFrom};
        let mut head = Vec::new();
        std::fs::File::open(path).ok()?.take(4 << 20).read_to_end(&mut head).ok()?;
        if ext == "arw" {
            return Self::from_tiff(&head);
        }
        // Opcode lists may sit past the first 4 MB.
        let fetch = |off: u64, len: usize| -> Option<Vec<u8>> {
            if let Some(b) = head.get(off as usize..off as usize + len) {
                return Some(b.to_vec());
            }
            let mut f = std::fs::File::open(path).ok()?;
            f.seek(SeekFrom::Start(off)).ok()?;
            let mut b = vec![0; len];
            f.read_exact(&mut b).ok()?;
            Some(b)
        };
        Self::from_dng(&head, fetch)
    }

    /// A DNG's lens corrections from its opcode lists (OpcodeList2 and 3 of the raw IFD).
    pub fn from_dng(head: &[u8], fetch: impl Fn(u64, usize) -> Option<Vec<u8>>) -> Option<Self> {
        let le = match head.get(..2)? {
            b"II" => true,
            b"MM" => false,
            _ => return None,
        };
        let u16_at = |o: usize| head.get(o..o + 2).map(|s| if le { u16::from_le_bytes([s[0], s[1]]) } else { u16::from_be_bytes([s[0], s[1]]) });
        let u32_at = |o: usize| head.get(o..o + 4).map(|s| if le { u32::from_le_bytes([s[0], s[1], s[2], s[3]]) } else { u32::from_be_bytes([s[0], s[1], s[2], s[3]]) });
        // (offset, length) of every OpcodeList2 / OpcodeList3 found.
        let mut lists: Vec<(u64, usize)> = Vec::new();
        let mut todo = vec![u32_at(4)? as usize];
        let mut seen = 0;
        while let Some(ifd) = todo.pop() {
            seen += 1;
            if ifd == 0 || seen > 64 {
                continue;
            }
            let Some(n) = u16_at(ifd) else { continue };
            for e in 0..n.min(1000) as usize {
                let at = ifd + 2 + e * 12;
                let (Some(tag), Some(cnt), Some(val)) = (u16_at(at), u32_at(at + 4), u32_at(at + 8)) else { break };
                match tag {
                    0x14A if cnt == 1 => todo.push(val as usize),
                    0x14A => (0..cnt.min(8) as usize).filter_map(|i| u32_at(val as usize + i * 4)).for_each(|o| todo.push(o as usize)),
                    0xC741 | 0xC74E if cnt > 4 && cnt < 64 << 20 => lists.push((val as u64, cnt as usize)),
                    _ => {}
                }
            }
            if let Some(next) = u32_at(ifd + 2 + n as usize * 12) {
                todo.push(next as usize);
            }
        }
        let mut p = Self { dist: Vec::new(), ca_r: Vec::new(), ca_b: Vec::new(), vig: Vec::new() };
        let mut gain_maps: Vec<GainMap> = Vec::new();
        for (off, len) in lists {
            let Some(b) = fetch(off, len) else { continue };
            for (id, d) in opcodes(&b) {
                match id {
                    1 => warp_rectilinear(d, &mut p),
                    3 => {
                        if let Some(v) = fix_vignette_radial(d) {
                            p.vig = if p.vig.is_empty() { v } else { p.vig.iter().zip(&v).map(|(a, b)| a * b).collect() };
                        }
                    }
                    9 => gain_maps.extend(GainMap::parse(d)),
                    _ => {}
                }
            }
        }
        if let Some(v) = radial_gain(&gain_maps) {
            p.vig = if p.vig.is_empty() { v } else { p.vig.iter().zip(&v).map(|(a, b)| a * b).collect() };
        }
        if p.dist.is_empty() && p.vig.is_empty() && p.ca_r.is_empty() {
            return None;
        }
        let sane = p.dist.iter().chain(&p.ca_r).chain(&p.ca_b).all(|f| (0.6..1.4).contains(f)) && p.vig.iter().all(|g| (0.8..12.0).contains(g));
        sane.then_some(p)
    }

    pub fn from_tiff(b: &[u8]) -> Option<Self> {
        let le = match b.get(..2)? {
            b"II" => true,
            b"MM" => false,
            _ => return None,
        };
        let u16_at = |o: usize| b.get(o..o + 2).map(|s| if le { u16::from_le_bytes([s[0], s[1]]) } else { u16::from_be_bytes([s[0], s[1]]) });
        let u32_at = |o: usize| b.get(o..o + 4).map(|s| if le { u32::from_le_bytes([s[0], s[1], s[2], s[3]]) } else { u32::from_be_bytes([s[0], s[1], s[2], s[3]]) });
        let mut tags: [Option<Vec<i16>>; 3] = [None, None, None];
        let mut todo = vec![u32_at(4)? as usize];
        let mut seen = 0;
        while let Some(ifd) = todo.pop() {
            seen += 1;
            if ifd == 0 || seen > 64 {
                continue;
            }
            let Some(n) = u16_at(ifd) else { continue };
            for e in 0..n as usize {
                let at = ifd + 2 + e * 12;
                let (Some(tag), Some(typ), Some(cnt), Some(val)) = (u16_at(at), u16_at(at + 2), u32_at(at + 4), u32_at(at + 8)) else { break };
                let cnt = cnt as usize;
                match tag {
                    0x14A => {
                        if cnt == 1 {
                            todo.push(val as usize);
                        } else {
                            for i in 0..cnt.min(8) {
                                if let Some(o) = u32_at(val as usize + i * 4) {
                                    todo.push(o as usize);
                                }
                            }
                        }
                    }
                    0x7032 | 0x7035 | 0x7037 if (typ == 8 || typ == 3) && cnt >= 2 && cnt <= 64 => {
                        let off = if cnt * 2 <= 4 { at + 8 } else { val as usize };
                        let v: Option<Vec<i16>> = (0..cnt).map(|i| u16_at(off + i * 2).map(|x| x as i16)).collect();
                        let slot = match tag { 0x7032 => 0, 0x7035 => 1, _ => 2 };
                        if tags[slot].is_none() {
                            tags[slot] = v;
                        }
                    }
                    _ => {}
                }
            }
            if let Some(next) = u32_at(ifd + 2 + n as usize * 12) {
                todo.push(next as usize);
            }
        }
        let body = |v: &Option<Vec<i16>>| -> Vec<i16> {
            match v {
                Some(v) if !v.is_empty() => {
                    let n = (v[0].max(0) as usize).min(v.len() - 1);
                    v[1..=n].to_vec()
                }
                _ => Vec::new(),
            }
        };
        let (vig, ca, dist) = (body(&tags[0]), body(&tags[1]), body(&tags[2]));
        if vig.len() < 2 && ca.len() < 4 && dist.len() < 2 {
            return None;
        }
        let half = ca.len() / 2;
        let p = Self {
            dist: dist.iter().map(|&v| 1.0 + v as f32 / 16384.0).collect(),
            ca_r: ca[..half].iter().map(|&v| 1.0 + v as f32 / 2_097_152.0).collect(),
            ca_b: ca[half..].iter().map(|&v| 1.0 + v as f32 / 2_097_152.0).collect(),
            vig: vig.iter().map(|&v| 1.0 / (0.5 - (v as f32 / 8192.0 - 1.0).exp2()).exp2()).collect(),
        };
        let sane = p.dist.iter().chain(&p.ca_r).chain(&p.ca_b).all(|f| (0.7..1.3).contains(f)) && p.vig.iter().all(|g| (0.9..8.0).contains(g));
        sane.then_some(p)
    }
}

/// Knots per DNG curve (radius 0..1).
const KNOTS: usize = 33;

fn be_u32(b: &[u8], o: usize) -> Option<u32> {
    b.get(o..o + 4).map(|s| u32::from_be_bytes([s[0], s[1], s[2], s[3]]))
}

fn be_f64(b: &[u8], o: usize) -> Option<f64> {
    b.get(o..o + 8).map(|s| f64::from_be_bytes(s.try_into().unwrap()))
}

/// A DNG opcode list (always big-endian): (opcode id, its parameters).
fn opcodes(b: &[u8]) -> Vec<(u32, &[u8])> {
    let mut out = Vec::new();
    let Some(n) = be_u32(b, 0) else { return out };
    let mut at = 4;
    for _ in 0..n.min(256) {
        let (Some(id), Some(len)) = (be_u32(b, at), be_u32(b, at + 12)) else { break };
        let Some(d) = b.get(at + 16..at + 16 + len as usize) else { break };
        out.push((id, d));
        at += 16 + len as usize;
    }
    out
}

/// WarpRectilinear: per plane, source radius ÷ output radius = kr0 + kr1 r² + kr2 r⁴ + kr3 r⁶
/// (r = 1 at the farthest corner). One plane = distortion; three = red, green, blue, so
/// red and blue relative to green are the colour fringes.
fn warp_rectilinear(d: &[u8], p: &mut LensProfile) {
    let Some(planes) = be_u32(d, 0) else { return };
    if planes == 0 || planes > 4 {
        return;
    }
    let plane = |i: usize| -> Option<[f64; 4]> {
        let o = 4 + i * 48;
        Some([be_f64(d, o)?, be_f64(d, o + 8)?, be_f64(d, o + 16)?, be_f64(d, o + 24)?])
    };
    let curve = |k: [f64; 4]| -> Vec<f32> {
        (0..KNOTS)
            .map(|i| {
                let r2 = (i as f64 / (KNOTS - 1) as f64).powi(2);
                (k[0] + r2 * (k[1] + r2 * (k[2] + r2 * k[3]))) as f32
            })
            .collect()
    };
    if planes >= 3 {
        let (Some(r), Some(g), Some(b)) = (plane(0), plane(1), plane(2)) else { return };
        let (r, g, b) = (curve(r), curve(g), curve(b));
        p.ca_r = r.iter().zip(&g).map(|(r, g)| r / g).collect();
        p.ca_b = b.iter().zip(&g).map(|(b, g)| b / g).collect();
        p.dist = g;
    } else if let Some(k) = plane(0) {
        p.dist = curve(k);
    }
    if p.dist.iter().all(|v| (v - 1.0).abs() < 1e-5) {
        p.dist.clear();
    }
    if p.ca_r.iter().chain(&p.ca_b).all(|v| (v - 1.0).abs() < 1e-6) {
        p.ca_r.clear();
        p.ca_b.clear();
    }
}

/// FixVignetteRadial: gain = 1 + k0 r² + k1 r⁴ + k2 r⁶ + k3 r⁸ + k4 r¹⁰.
fn fix_vignette_radial(d: &[u8]) -> Option<Vec<f32>> {
    let k: Vec<f64> = (0..5).map(|i| be_f64(d, i * 8)).collect::<Option<_>>()?;
    Some((0..KNOTS).map(|i| {
        let r2 = (i as f64 / (KNOTS - 1) as f64).powi(2);
        (1.0 + r2 * (k[0] + r2 * (k[1] + r2 * (k[2] + r2 * (k[3] + r2 * k[4]))))) as f32
    }).collect())
}

/// A GainMap opcode: a grid of brightness gains over (part of) the raw image.
struct GainMap {
    /// Image area it covers, pixels (top, left, bottom, right).
    area: [u32; 4],
    rows: usize,
    cols: usize,
    /// Spacing and origin of the grid, as fractions of the area (v, h).
    spacing: [f64; 2],
    origin: [f64; 2],
    gains: Vec<f32>,
}

impl GainMap {
    fn parse(d: &[u8]) -> Option<Self> {
        let u = |i: usize| be_u32(d, i * 4);
        let area = [u(0)?, u(1)?, u(2)?, u(3)?];
        let (rows, cols) = (u(8)? as usize, u(9)? as usize);
        let (sv, sh, ov, oh) = (be_f64(d, 40)?, be_f64(d, 48)?, be_f64(d, 56)?, be_f64(d, 64)?);
        let planes = be_u32(d, 72)? as usize;
        if rows == 0 || cols == 0 || rows * cols > 1 << 20 || planes == 0 || sv <= 0.0 || sh <= 0.0 {
            return None;
        }
        // First map plane only (they're near equal for the colour planes).
        let gains = (0..rows * cols).map(|i| d.get(76 + i * planes * 4..80 + i * planes * 4).map(|s| f32::from_be_bytes([s[0], s[1], s[2], s[3]]))).collect::<Option<Vec<f32>>>()?;
        Some(Self { area, rows, cols, spacing: [sv, sh], origin: [ov, oh], gains })
    }

    /// Bilinear gain at (v, h), fractions of the area.
    fn at(&self, v: f64, h: f64) -> f32 {
        let gy = ((v - self.origin[0]) / self.spacing[0]).clamp(0.0, (self.rows - 1) as f64);
        let gx = ((h - self.origin[1]) / self.spacing[1]).clamp(0.0, (self.cols - 1) as f64);
        let (y0, x0) = (gy as usize, gx as usize);
        let (y1, x1) = ((y0 + 1).min(self.rows - 1), (x0 + 1).min(self.cols - 1));
        let (fy, fx) = ((gy - y0 as f64) as f32, (gx - x0 as f64) as f32);
        let g = |y: usize, x: usize| self.gains[y * self.cols + x];
        (g(y0, x0) * (1.0 - fx) + g(y0, x1) * fx) * (1.0 - fy) + (g(y1, x0) * (1.0 - fx) + g(y1, x1) * fx) * fy
    }
}

/// The gain maps (one per Bayer colour on most phones) averaged around circles: a radial
/// vignetting curve, relative to the centre.
fn radial_gain(maps: &[GainMap]) -> Option<Vec<f32>> {
    let maps: Vec<&GainMap> = maps.iter().filter(|m| m.area[2] > m.area[0] && m.area[3] > m.area[1]).collect();
    let first = maps.first()?;
    let (h, w) = ((first.area[2] - first.area[0]) as f64, (first.area[3] - first.area[1]) as f64);
    let half_diag = 0.5 * (w * w + h * h).sqrt();
    let mut curve = Vec::with_capacity(KNOTS);
    for i in 0..KNOTS {
        let r = i as f64 / (KNOTS - 1) as f64 * half_diag;
        let (mut sum, mut n) = (0.0f64, 0);
        for a in 0..48 {
            let t = a as f64 / 48.0 * std::f64::consts::TAU;
            let (v, u) = (0.5 + r * t.sin() / h, 0.5 + r * t.cos() / w);
            if !(0.0..=1.0).contains(&v) || !(0.0..=1.0).contains(&u) {
                continue;
            }
            for m in &maps {
                sum += m.at(v, u) as f64;
                n += 1;
            }
        }
        // Only the corners reach r = 1; past the last ring with samples, keep the last value.
        curve.push(if n > 0 { (sum / n as f64) as f32 } else { *curve.last().unwrap_or(&1.0) });
    }
    let c0 = curve[0];
    if c0 <= 0.0 {
        return None;
    }
    let curve: Vec<f32> = curve.iter().map(|g| g / c0).collect();
    curve.iter().any(|g| (g - 1.0).abs() > 0.01).then_some(curve)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn knots_interpolate() {
        let v = [1.0, 2.0, 4.0];
        assert_eq!(knot(&v, 0.0), 1.0);
        assert_eq!(knot(&v, 0.25), 1.5);
        assert_eq!(knot(&v, 1.0), 4.0);
        assert_eq!(knot(&v, 2.0), 4.0);
    }

    /// A big-endian opcode list with WarpRectilinear (3 planes) and FixVignetteRadial.
    #[test]
    fn dng_opcodes() {
        let mut ops = Vec::new();
        let op = |ops: &mut Vec<u8>, id: u32, d: &[u8]| {
            for v in [id, 0x01030000, 0, d.len() as u32] {
                ops.extend(v.to_be_bytes());
            }
            ops.extend(d);
        };
        let mut warp = 3u32.to_be_bytes().to_vec();
        for (i, kr0) in [1.001f64, 1.0, 0.999].iter().enumerate() {
            for v in [*kr0, 0.02 + i as f64 * 0.0, 0.0, 0.0, 0.0, 0.0] {
                warp.extend(v.to_be_bytes());
            }
        }
        warp.extend(0.5f64.to_be_bytes());
        warp.extend(0.5f64.to_be_bytes());
        let mut vig = Vec::new();
        for v in [0.8f64, 0.1, 0.0, 0.0, 0.0, 0.5, 0.5] {
            vig.extend(v.to_be_bytes());
        }
        op(&mut ops, 1, &warp);
        op(&mut ops, 3, &vig);
        let mut list = 2u32.to_be_bytes().to_vec();
        list.extend(&ops);
        // A tiny little-endian TIFF whose IFD0 holds OpcodeList3 at offset 100.
        let mut tiff = b"II\x2a\0\x08\0\0\0".to_vec();
        tiff.extend(1u16.to_le_bytes());
        tiff.extend(0xC74Eu16.to_le_bytes());
        tiff.extend(7u16.to_le_bytes());
        tiff.extend((list.len() as u32).to_le_bytes());
        tiff.extend(100u32.to_le_bytes());
        tiff.extend(0u32.to_le_bytes());
        tiff.resize(100, 0);
        tiff.extend(&list);
        let p = LensProfile::from_dng(&tiff, |o, n| tiff.get(o as usize..o as usize + n).map(|b| b.to_vec())).expect("profile");
        assert!((p.dist[0] - 1.0).abs() < 1e-6 && (p.dist.last().unwrap() - 1.02).abs() < 1e-5);
        assert!((p.ca_r[0] - 1.001).abs() < 1e-5 && (p.ca_b[0] - 0.999).abs() < 1e-5);
        assert!((p.vig.last().unwrap() - 1.9).abs() < 1e-5 && p.vig[0] == 1.0);
    }

    /// Phone DNGs downloaded for testing (skipped when absent): $TSEVA_DNG.
    #[test]
    fn reads_phone_dng() {
        let Ok(path) = std::env::var("TSEVA_DNG") else { return };
        let p = LensProfile::from_raw(Path::new(&path)).expect("profile in DNG");
        eprintln!("dist {:?}\nvig {:?}", p.dist, p.vig);
        assert!(!p.dist.is_empty() || !p.vig.is_empty());
    }

    #[test]
    fn reads_sample_arw() {
        let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../samples/DSC05825.ARW");
        if !p.exists() { return; }
        let prof = LensProfile::from_raw(&p).expect("profile in sample");
        assert!(prof.vig[0] > 0.99 && prof.vig[0] < 1.01);
        assert!(*prof.vig.last().unwrap() > 1.2, "corners brightened: {:?}", prof.vig);
        assert!(*prof.dist.last().unwrap() > 1.0);
    }
}
