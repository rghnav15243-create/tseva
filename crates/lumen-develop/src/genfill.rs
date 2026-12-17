//! Generative Remove: paint over a person, an object, a reflection or dust, and an
//! inpainting model (run by the app through `set_inpainter`) fills it with what could have
//! been behind it.
//!
//! Each fill works on a square around the stroke, at least 512 full-size pixels wide, so a
//! small stroke is filled at the photo's full resolution. The result is kept in memory and
//! on disk (by photo and stroke), so it's made once and every size of the photo, and the
//! export, use the same fill. Positions are photo fractions, like masks and spots.
//!
//! Also here: the dust-spot finder for "Detect dust spots" (no AI: small dark round blobs
//! on smooth areas such as sky).

use crate::{masks::Dab, Linear};
use rayon::prelude::*;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

/// Model input/output size.
const N: usize = 512;

/// (512² RGB display values 0..1 interleaved, 512² hole mask 1 = fill) → 512² RGB.
pub type Inpaint = Box<dyn Fn(&[f32], &[f32]) -> Option<Vec<f32>> + Send + Sync>;

static MODEL: OnceLock<Inpaint> = OnceLock::new();

/// Registers the inpainting model runner (once, at startup).
pub fn set_inpainter(f: Inpaint) {
    let _ = MODEL.set(f);
}

/// True when Generative Remove can run.
pub fn inpainter_available() -> bool {
    MODEL.get().is_some()
}

/// One Generative Remove stroke: the painted dabs.
#[derive(Debug, Clone, PartialEq)]
pub struct Fill {
    pub dabs: Vec<Dab>,
}

impl Fill {
    pub(crate) fn to_text(&self) -> String {
        crate::masks::dabs_to_text(&self.dabs)
    }
    pub(crate) fn from_text(s: &str) -> Option<Self> {
        let dabs = crate::masks::dabs_from_text(s);
        (!dabs.is_empty()).then_some(Self { dabs })
    }

    /// Middle of the stroke (photo fractions), for drawing its pin.
    pub fn centre(&self) -> [f32; 2] {
        let n = self.dabs.len().max(1) as f32;
        [self.dabs.iter().map(|d| d.x).sum::<f32>() / n, self.dabs.iter().map(|d| d.y).sum::<f32>() / n]
    }
}

/// A finished fill: where it is (fractions x0, y0, x1, y1) and the filled square (linear RGB).
struct Patch {
    rect: [f32; 4],
    data: Vec<f32>,
}

type Cache = Mutex<HashMap<String, Option<Arc<Patch>>>>;
static CACHE: OnceLock<Cache> = OnceLock::new();

fn cache() -> &'static Cache {
    CACHE.get_or_init(Default::default)
}

fn key(img: &Linear, f: &Fill) -> String {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in f.to_text().bytes() {
        h = (h ^ b as u64).wrapping_mul(0x100000001b3);
    }
    let file = img.source.as_ref().and_then(|p| crate::file_key(p)).unwrap_or_else(|| format!("mem{:x}", img.width as u64 * 7919 + img.height as u64));
    format!("{file}-fill-{h:016x}")
}

/// The fill is made (and worked).
pub(crate) fn ready(img: &Linear, f: &Fill) -> bool {
    cache().lock().is_ok_and(|c| c.get(&key(img, f)).is_some_and(|p| p.is_some()))
}

impl Linear {
    /// True once this fill is made, or found impossible (no model).
    pub fn fill_done(&self, f: &Fill) -> bool {
        cache().lock().is_ok_and(|c| c.contains_key(&key(self, f)))
    }

    /// Makes this fill now (for a background thread; seconds), or reads it from disk. Use
    /// the full-size photo when you can: small strokes are filled at its resolution.
    pub fn prepare_fill(&self, f: &Fill) -> bool {
        let k = key(self, f);
        if let Some(p) = cache().lock().ok().and_then(|c| c.get(&k).cloned()) {
            return p.is_some();
        }
        let path = crate::MASK_DIR.get().filter(|_| self.source.is_some()).map(|d| d.join(format!("{k}.lumfill")));
        let patch = path.as_ref().and_then(|p| read_patch(p)).or_else(|| {
            let p = make(self, f)?;
            if let Some(path) = &path {
                write_patch(path, &p);
            }
            Some(p)
        });
        let ok = patch.is_some();
        if let Ok(mut c) = cache().lock() {
            c.insert(k, patch.map(Arc::new));
        }
        ok
    }
}

/// The square around the stroke (fractions x0, y0, x1, y1).
fn region(img: &Linear, f: &Fill) -> [f32; 4] {
    let long = img.width.max(img.height) as f32;
    let (aw, ah) = (img.width as f32 / long, img.height as f32 / long);
    let (mut x0, mut y0, mut x1, mut y1) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
    for d in &f.dabs {
        let (rx, ry) = (d.r / aw, d.r / ah);
        (x0, y0, x1, y1) = (x0.min(d.x - rx), y0.min(d.y - ry), x1.max(d.x + rx), y1.max(d.y + ry));
    }
    // Side in long-side units: the stroke and as much around it again, at least 512 pixels
    // of the full-size photo.
    let full = img.full_long.max(img.width.max(img.height)) as f32;
    let side = ((x1 - x0) * aw).max((y1 - y0) * ah) * 2.0;
    let side = side.max(N as f32 / full).min(1.0);
    let (hx, hy) = ((side / aw / 2.0).min(0.5), (side / ah / 2.0).min(0.5));
    let (cx, cy) = (((x0 + x1) / 2.0).clamp(hx, 1.0 - hx), ((y0 + y1) / 2.0).clamp(hy, 1.0 - hy));
    [cx - hx, cy - hy, cx + hx, cy + hy]
}

/// The stroke on the patch's N×N grid: 1 inside the dabs.
fn stroke_grid(img: &Linear, f: &Fill, rect: [f32; 4]) -> Vec<f32> {
    let long = img.width.max(img.height) as f32;
    let (aw, ah) = (img.width as f32 / long, img.height as f32 / long);
    let (rw, rh) = (rect[2] - rect[0], rect[3] - rect[1]);
    let mut g = vec![0f32; N * N];
    for d in &f.dabs {
        // The dab in grid cells (it may be an ellipse when the region isn't square).
        let (cx, cy) = ((d.x - rect[0]) / rw * N as f32, (d.y - rect[1]) / rh * N as f32);
        let (rx, ry) = (d.r / aw / rw * N as f32, d.r / ah / rh * N as f32);
        let (gx0, gx1) = (((cx - rx).floor().max(0.0)) as usize, ((cx + rx).ceil().max(0.0) as usize).min(N));
        let (gy0, gy1) = (((cy - ry).floor().max(0.0)) as usize, ((cy + ry).ceil().max(0.0) as usize).min(N));
        for y in gy0..gy1 {
            for x in gx0..gx1 {
                let (u, v) = ((x as f32 + 0.5 - cx) / rx.max(0.5), (y as f32 + 0.5 - cy) / ry.max(0.5));
                if u * u + v * v <= 1.0 {
                    g[y * N + x] = 1.0;
                }
            }
        }
    }
    g
}

/// Grows (r > 0) a 0/1 grid by `r` cells.
fn dilate(g: &[f32], r: usize) -> Vec<f32> {
    let mut h = vec![0f32; N * N];
    for y in 0..N {
        for x in 0..N {
            let mut m = 0f32;
            for xx in x.saturating_sub(r)..(x + r + 1).min(N) {
                m = m.max(g[y * N + xx]);
            }
            h[y * N + x] = m;
        }
    }
    let mut o = vec![0f32; N * N];
    for y in 0..N {
        for x in 0..N {
            let mut m = 0f32;
            for yy in y.saturating_sub(r)..(y + r + 1).min(N) {
                m = m.max(h[yy * N + x]);
            }
            o[y * N + x] = m;
        }
    }
    o
}

#[inline]
fn to_display(v: f32) -> f32 {
    let v = v.clamp(0.0, 1.0);
    if v <= 0.0031308 { v * 12.92 } else { 1.055 * v.powf(1.0 / 2.4) - 0.055 }
}

#[inline]
fn to_linear(v: f32) -> f32 {
    let v = v.clamp(0.0, 1.0);
    if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
}

fn make(img: &Linear, f: &Fill) -> Option<Patch> {
    let model = MODEL.get()?;
    if f.dabs.is_empty() {
        return None;
    }
    let rect = region(img, f);
    let (w, h) = (img.width as usize, img.height as usize);
    // The square, area-averaged (or interpolated when the photo has fewer pixels there).
    let (px0, py0) = (rect[0] * w as f32, rect[1] * h as f32);
    let (sx, sy) = ((rect[2] - rect[0]) * w as f32 / N as f32, (rect[3] - rect[1]) * h as f32 / N as f32);
    let taps = sx.max(sy).ceil().max(1.0) as usize;
    let mut crop = vec![0f32; N * N * 3];
    crop.par_chunks_mut(N * 3).enumerate().for_each(|(y, row)| {
        for x in 0..N {
            let mut acc = [0f32; 3];
            for j in 0..taps {
                for i in 0..taps {
                    let fx = px0 + (x as f32 + (i as f32 + 0.5) / taps as f32) * sx - 0.5;
                    let fy = py0 + (y as f32 + (j as f32 + 0.5) / taps as f32) * sy - 0.5;
                    let c = bilinear(img, fx, fy);
                    for k in 0..3 {
                        acc[k] += c[k];
                    }
                }
            }
            let n = (taps * taps) as f32;
            row[x * 3..x * 3 + 3].copy_from_slice(&acc.map(|v| v / n));
        }
    });
    // Display-like values for the model: scaled so the bright end fits, then the sRGB curve.
    let mut peak: Vec<f32> = crop.chunks(3).map(|c| c[0].max(c[1]).max(c[2])).collect();
    peak.sort_by(f32::total_cmp);
    let scale = peak[peak.len() * 995 / 1000].max(1.0);
    let disp: Vec<f32> = crop.iter().map(|v| to_display(v / scale)).collect();
    // The hole a little bigger than the stroke (the model needs all of the thing covered).
    let hole = dilate(&stroke_grid(img, f, rect), 3);
    let t = std::time::Instant::now();
    let out = model(&disp, &hole)?;
    if std::env::var_os("LUMEN_TIMING").is_some() {
        eprintln!("  generative fill {} ms", t.elapsed().as_millis());
    }
    let data: Vec<f32> = out.iter().zip(&crop).map(|(o, c)| if o.is_finite() { to_linear(*o) * scale } else { *c }).collect();
    Some(Patch { rect, data })
}

#[inline]
fn bilinear(img: &Linear, x: f32, y: f32) -> [f32; 3] {
    let (w, h) = (img.width as usize, img.height as usize);
    let x = x.clamp(0.0, (w - 1) as f32);
    let y = y.clamp(0.0, (h - 1) as f32);
    let (x0, y0) = (x as usize, y as usize);
    let (x1, y1) = ((x0 + 1).min(w - 1), (y0 + 1).min(h - 1));
    let (tx, ty) = (x - x0 as f32, y - y0 as f32);
    let p = |xx: usize, yy: usize, k: usize| img.data[(yy * w + xx) * 3 + k];
    std::array::from_fn(|k| (p(x0, y0, k) * (1.0 - tx) + p(x1, y0, k) * tx) * (1.0 - ty) + (p(x0, y1, k) * (1.0 - tx) + p(x1, y1, k) * tx) * ty)
}

/// Puts the finished fills into `data` (the photo's linear RGB at `img`'s size).
pub(crate) fn apply(img: &Linear, fills: &[&Fill], data: &mut [f32]) {
    let (w, h) = (img.width as usize, img.height as usize);
    for f in fills {
        let Some(Some(p)) = cache().lock().ok().and_then(|c| c.get(&key(img, f)).cloned()) else { continue };
        // Soft-edged stroke for blending: the hole the model filled, its edge softened inward
        // a little so the seam doesn't show.
        let hard = dilate(&stroke_grid(img, f, p.rect), 2);
        let mut soft = hard.clone();
        crate::blur_cpu(&mut soft, N, N, 2);
        let blend: Vec<f32> = soft.iter().zip(&hard).map(|(s, h)| (s * h).min(1.0)).collect();
        let at = |g: &[f32], gx: f32, gy: f32, k: usize, ch: usize| {
            let gx = gx.clamp(0.0, (N - 1) as f32);
            let gy = gy.clamp(0.0, (N - 1) as f32);
            let (x0, y0) = (gx as usize, gy as usize);
            let (x1, y1) = ((x0 + 1).min(N - 1), (y0 + 1).min(N - 1));
            let (tx, ty) = (gx - x0 as f32, gy - y0 as f32);
            let v = |x: usize, y: usize| g[(y * N + x) * ch + k];
            (v(x0, y0) * (1.0 - tx) + v(x1, y0) * tx) * (1.0 - ty) + (v(x0, y1) * (1.0 - tx) + v(x1, y1) * tx) * ty
        };
        let (x0, y0) = (((p.rect[0] * w as f32).floor() as usize).min(w), ((p.rect[1] * h as f32).floor() as usize).min(h));
        let (x1, y1) = (((p.rect[2] * w as f32).ceil() as usize).min(w), ((p.rect[3] * h as f32).ceil() as usize).min(h));
        let (rw, rh) = ((p.rect[2] - p.rect[0]) * w as f32, (p.rect[3] - p.rect[1]) * h as f32);
        data[y0 * w * 3..y1 * w * 3].par_chunks_mut(w * 3).enumerate().for_each(|(j, row)| {
            let y = y0 + j;
            let gy = ((y as f32 + 0.5) - p.rect[1] * h as f32) / rh * N as f32 - 0.5;
            for x in x0..x1 {
                let gx = ((x as f32 + 0.5) - p.rect[0] * w as f32) / rw * N as f32 - 0.5;
                let a = at(&blend, gx, gy, 0, 1);
                if a <= 0.002 {
                    continue;
                }
                for k in 0..3 {
                    let v = &mut row[x * 3 + k];
                    *v += (at(&p.data, gx, gy, k, 3) - *v) * a;
                }
            }
        });
    }
}

/// File: "LUMFL1", rect (4 × f32), scale (f32), then N² RGB as u16 of value / scale.
fn write_patch(path: &std::path::Path, p: &Patch) {
    let scale = p.data.iter().cloned().fold(1e-6f32, f32::max);
    let mut b = b"LUMFL1".to_vec();
    for v in p.rect.iter().chain(std::iter::once(&scale)) {
        b.extend_from_slice(&v.to_le_bytes());
    }
    for v in &p.data {
        b.extend_from_slice(&(((v / scale).clamp(0.0, 1.0) * 65535.0).round() as u16).to_le_bytes());
    }
    if let Some(d) = path.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    let tmp = path.with_extension("tmp");
    if std::fs::write(&tmp, &b).is_ok() {
        let _ = std::fs::rename(&tmp, path);
    }
}

fn read_patch(path: &std::path::Path) -> Option<Patch> {
    let b = std::fs::read(path).ok()?;
    let rest = b.strip_prefix(b"LUMFL1")?;
    if rest.len() != 20 + N * N * 3 * 2 {
        return None;
    }
    let f = |i: usize| f32::from_le_bytes(rest[i * 4..i * 4 + 4].try_into().unwrap());
    let rect = [f(0), f(1), f(2), f(3)];
    let scale = f(4);
    let data = rest[20..].chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]]) as f32 / 65535.0 * scale).collect();
    Some(Patch { rect, data })
}

/// Dust spots: small dark round blobs on smooth areas (sky, walls, studio backdrops), as
/// (centre in photo fractions, radius as a fraction of the long side), most obvious first.
pub fn find_dust(img: &Linear) -> Vec<([f32; 2], f32)> {
    let small;
    let src = if img.width.max(img.height) > 2000 {
        small = crate::small_copy(img, 2000);
        &small
    } else {
        img
    };
    let (w, h) = (src.width as usize, src.height as usize);
    if w < 64 || h < 64 {
        return Vec::new();
    }
    let lum: Vec<f32> = src.data.par_chunks(3).map(|c| (0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2] + 1e-3).ln()).collect();
    let mut fine = lum.clone();
    crate::blur_cpu(&mut fine, w, h, 1);
    let r = (w.max(h) / 120).max(6);
    let mut around = lum.clone();
    crate::blur_cpu(&mut around, w, h, r);
    let diff: Vec<f32> = fine.iter().zip(&around).map(|(a, b)| a - b).collect();
    // How busy the area is: the typical size of the differences around (clipped, so a spot
    // doesn't count as texture around itself).
    let mut busy: Vec<f32> = diff.iter().map(|d| d.clamp(-0.03, 0.03).powi(2)).collect();
    crate::blur_cpu(&mut busy, w, h, r * 2);
    let cand: Vec<bool> = (0..w * h).map(|i| {
        let noise = busy[i].sqrt();
        // Dark against the surroundings, the surroundings smooth and not in deep shadow.
        diff[i] < -0.025 && diff[i] < -4.0 * noise && noise < 0.02 && around[i] > (0.04f32).ln()
    }).collect();
    let mut seen = vec![false; w * h];
    let mut found: Vec<([f32; 2], f32, f32)> = Vec::new();
    for start in 0..w * h {
        if !cand[start] || seen[start] {
            continue;
        }
        // One blob: its pixels, box and strength.
        let mut stack = vec![start];
        seen[start] = true;
        let (mut n, mut sx, mut sy, mut depth) = (0usize, 0f32, 0f32, 0f32);
        let (mut x0, mut y0, mut x1, mut y1) = (w, h, 0, 0);
        while let Some(i) = stack.pop() {
            let (x, y) = (i % w, i / w);
            n += 1;
            sx += x as f32;
            sy += y as f32;
            depth = depth.min(diff[i]);
            (x0, y0, x1, y1) = (x0.min(x), y0.min(y), x1.max(x), y1.max(y));
            if n > 2000 {
                break;
            }
            for (dx, dy) in [(-1i32, 0i32), (1, 0), (0, -1), (0, 1)] {
                let (nx, ny) = (x as i32 + dx, y as i32 + dy);
                if nx >= 0 && ny >= 0 && (nx as usize) < w && (ny as usize) < h {
                    let j = ny as usize * w + nx as usize;
                    if cand[j] && !seen[j] {
                        seen[j] = true;
                        stack.push(j);
                    }
                }
            }
        }
        let (bw, bh) = ((x1 - x0 + 1) as f32, (y1 - y0 + 1) as f32);
        let round = bw.max(bh) / bw.min(bh) < 2.5 && n as f32 >= 0.4 * bw * bh;
        if (3..=(r * r) * 2).contains(&n) && round {
            let rad = ((n as f32 / std::f32::consts::PI).sqrt() * 2.2 + 2.0) / w.max(h) as f32;
            found.push(([(sx / n as f32 + 0.5) / w as f32, (sy / n as f32 + 0.5) / h as f32], rad, depth));
        }
    }
    found.sort_by(|a, b| a.2.total_cmp(&b.2));
    found.truncate(60);
    found.into_iter().map(|(c, r, _)| (c, r)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fill_text_round_trip() {
        let f = Fill { dabs: vec![Dab { x: 0.25, y: 0.5, r: 0.01, flow: 1.0, density: 1.0, erase: false, auto: false }] };
        assert_eq!(Fill::from_text(&f.to_text()), Some(f));
    }

    #[test]
    fn finds_a_dust_spot_on_a_smooth_sky() {
        let (w, h) = (600usize, 400usize);
        let mut data = vec![0f32; w * h * 3];
        for y in 0..h {
            for x in 0..w {
                let i = (y * w + x) * 3;
                let v = 0.35 + 0.1 * y as f32 / h as f32;
                data[i..i + 3].copy_from_slice(&[v * 0.8, v * 0.9, v]);
                // A soft dark spot at (400, 120), radius 4.
                let d = (((x as f32 - 400.0).powi(2) + (y as f32 - 120.0).powi(2)).sqrt() / 4.0).min(1.0);
                for k in 0..3 {
                    data[i + k] *= 0.75 + 0.25 * d;
                }
            }
        }
        let img = Linear::new(w as u32, h as u32, data, crate::CameraLook::srgb());
        let spots = find_dust(&img);
        assert!(!spots.is_empty(), "no spot found");
        let (c, _) = spots[0];
        assert!((c[0] - 400.0 / w as f32).abs() < 0.01 && (c[1] - 120.0 / h as f32).abs() < 0.01, "{c:?}");
    }
}
