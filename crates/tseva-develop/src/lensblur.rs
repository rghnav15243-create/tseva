//! Lens Blur, like Lightroom's: background (and foreground) blur from the AI depth map.
//!
//! Each pixel gets a blur circle from how far its depth is outside the in-focus range, plus
//! the Focus / Blur brush. The blur gathers neighbours over a bokeh shape (circle, bubble,
//! 5-blade, ring); a neighbour counts when its own circle reaches this pixel, and something
//! behind a pixel can't spread over it more than the pixel's own blur, so a sharp subject
//! keeps a clean edge while a blurred foreground still spills over it. Bright highlights can
//! be boosted into bokeh balls.
//!
//! The blur runs on a copy small enough that the largest circle is ~14 pixels (the same copy
//! size for the preview and the export, so they match), then is blended back over the
//! full-size photo by each pixel's own blur: in-focus areas keep every detail.

use crate::{masks, Grid, Linear, Params};
use rayon::prelude::*;

pub const BOKEH_SHAPES: [&str; 4] = ["Circle", "Bubble", "5-Blade", "Ring"];

/// The look settings of Lens Blur.
pub(crate) const NAMES: [&str; 5] = ["lb.amount", "lb.shape", "lb.lo", "lb.hi", "lb.boost"];

/// Largest blur radius at Amount 100, as a fraction of the long side.
const MAX_RADIUS: f32 = 0.022;
/// The working copy's largest radius in pixels.
const WORK_RADIUS: f32 = 14.0;
/// Depth difference (0..1) at which the blur is full.
const FULL_AT: f32 = 0.35;

/// On, with a depth map to work from.
pub(crate) fn active(img: &Linear, p: &Params) -> bool {
    p.look.get("lb.amount") > 0.0 && !crate::depth::depth_view() && img.depth_map().is_some()
}

/// Everything the result depends on, as text (for the cache key).
pub(crate) fn key_text(p: &Params) -> String {
    let mut s: String = NAMES.iter().map(|n| format!("{}", p.look.get(n))).collect::<Vec<_>>().join(",");
    s += &masks::dabs_to_text(&p.lens_blur_dabs);
    s
}

/// The automatic focus range (0..1 depth, far..near): around the nearest large thing in the
/// middle of the photo, which is usually the subject. None until the depth map is made.
pub fn auto_focus_range(img: &Linear) -> Option<(f32, f32)> {
    let g = img.depth.get()?.as_ref()?;
    let mut v: Vec<f32> = Vec::new();
    for y in g.h / 4..g.h * 3 / 4 {
        for x in g.w / 4..g.w * 3 / 4 {
            v.push(g.data[y * g.w + x]);
        }
    }
    if v.is_empty() {
        return None;
    }
    v.sort_by(f32::total_cmp);
    let d = v[v.len() * 95 / 100];
    Some(((d - 0.12).max(0.0), (d + 0.12).min(1.0)))
}

/// The in-focus range (0..1) the settings ask for.
pub(crate) fn focus_range(img: &Linear, p: &Params) -> (f32, f32) {
    let (lo, hi) = (p.look.get("lb.lo"), p.look.get("lb.hi"));
    if lo < 0.0 || hi < 0.0 {
        return auto_focus_range(img).unwrap_or((0.8, 1.0));
    }
    (lo.min(hi) / 100.0, lo.max(hi) / 100.0)
}

/// Kernel taps over the unit shape: (x, y, weight), and the spacing between them.
fn kernel(shape: usize, radius: f32) -> (Vec<[f32; 3]>, f32) {
    // About one tap per 1.7 pixels at this radius (the most ~200).
    let n = (std::f32::consts::PI * radius * radius / 3.0).clamp(12.0, 200.0);
    let step = (std::f32::consts::PI / n).sqrt();
    let k = (1.0 / step).ceil() as i32;
    let mut taps = Vec::new();
    // Pentagon: inside all five edges (apothem cos 36°), one corner up.
    let apo = (36f32).to_radians().cos();
    for j in -k..=k {
        for i in -k..=k {
            let (x, y) = (i as f32 * step, j as f32 * step);
            let r = (x * x + y * y).sqrt();
            if r > 1.0 {
                continue;
            }
            let w = match shape {
                1 => 0.35 + 0.9 * r * r,
                2 => {
                    let inside = (0..5).all(|e| {
                        let a = (e as f32 * 72.0 + 90.0 + 36.0).to_radians();
                        x * a.cos() - y * a.sin() <= apo
                    });
                    if inside { 1.0 } else { 0.0 }
                }
                3 => {
                    if r > 0.62 { 1.0 } else { 0.06 }
                }
                _ => 1.0,
            };
            if w > 0.0 {
                taps.push([x, y, w]);
            }
        }
    }
    (taps, step)
}

/// The Focus (keep sharp) and Blur brushes as two grids, if painted.
fn brushes(img: &Linear, p: &Params) -> (Option<Grid>, Option<Grid>) {
    let long = img.width.max(img.height) as f32;
    let (aw, ah) = (img.width as f32 / long, img.height as f32 / long);
    let focus: Vec<masks::Dab> = p.lens_blur_dabs.iter().filter(|d| !d.erase).copied().collect();
    let blur: Vec<masks::Dab> = p.lens_blur_dabs.iter().filter(|d| d.erase).map(|d| masks::Dab { erase: false, ..*d }).collect();
    let g = |d: &[masks::Dab]| (!d.is_empty()).then(|| masks::rasterize(d, 50.0, aw, ah, img));
    (g(&focus), g(&blur))
}

/// Blur radius (in units of the largest radius, 0..1) at a photo point.
#[inline]
fn coc_at(depth: &Grid, focus: &Option<Grid>, blur: &Option<Grid>, lo: f32, hi: f32, fx: f32, fy: f32) -> (f32, f32) {
    let d = depth.at(fx, fy);
    let mut c = ((lo - d).max(d - hi).max(0.0) / FULL_AT).min(1.0);
    if let Some(f) = focus {
        c *= 1.0 - f.at(fx, fy);
    }
    if let Some(b) = blur {
        c = c.max(b.at(fx, fy));
    }
    (c, d)
}

/// Applies Lens Blur to `data` (the photo's linear RGB, `img`'s size) in place.
pub(crate) fn apply(img: &Linear, p: &Params, data: &mut [f32]) {
    let Some(depth) = img.depth_map() else { return };
    let amount = (p.look.get("lb.amount") / 100.0).clamp(0.0, 1.0);
    if amount <= 0.0 {
        return;
    }
    let (lo, hi) = focus_range(img, p);
    let shape = p.look.get("lb.shape").round().clamp(0.0, 3.0) as usize;
    let boost = (p.look.get("lb.boost") / 100.0).clamp(0.0, 1.0);
    let (w, h) = (img.width as usize, img.height as usize);
    let long = w.max(h);
    let rmax = MAX_RADIUS * amount;
    // Working copy: the largest radius ~14 px there.
    let work_long = ((WORK_RADIUS / rmax).round() as usize).clamp(256, long);
    let f = long as f32 / work_long as f32;
    let (ww, wh) = (((w as f32 / f).round() as usize).max(1), ((h as f32 / f).round() as usize).max(1));
    let r = rmax * work_long as f32;
    let (focus, blur) = brushes(img, p);

    // Area-average down to the working copy.
    let mut work = vec![0f32; ww * wh * 3];
    work.par_chunks_mut(ww * 3).enumerate().for_each(|(y, row)| {
        let (sy0, sy1) = (((y as f32 * h as f32 / wh as f32) as usize).min(h - 1), (((y + 1) as f32 * h as f32 / wh as f32).ceil() as usize).clamp(1, h));
        for x in 0..ww {
            let (sx0, sx1) = (((x as f32 * w as f32 / ww as f32) as usize).min(w - 1), (((x + 1) as f32 * w as f32 / ww as f32).ceil() as usize).clamp(1, w));
            let mut acc = [0f32; 3];
            for sy in sy0..sy1.max(sy0 + 1) {
                for sx in sx0..sx1.max(sx0 + 1) {
                    let i = (sy * w + sx) * 3;
                    acc[0] += data[i];
                    acc[1] += data[i + 1];
                    acc[2] += data[i + 2];
                }
            }
            let n = ((sy1.max(sy0 + 1) - sy0) * (sx1.max(sx0 + 1) - sx0)) as f32;
            row[x * 3..x * 3 + 3].copy_from_slice(&acc.map(|v| v / n));
        }
    });
    // Blur radius (working pixels) and depth per working pixel; highlights boosted.
    let mut coc = vec![0f32; ww * wh];
    let mut dep = vec![0f32; ww * wh];
    coc.par_chunks_mut(ww).zip(dep.par_chunks_mut(ww)).enumerate().for_each(|(y, (cr, dr))| {
        let fy = (y as f32 + 0.5) / wh as f32;
        for x in 0..ww {
            let (c, d) = coc_at(depth, &focus, &blur, lo, hi, (x as f32 + 0.5) / ww as f32, fy);
            cr[x] = c * r;
            dr[x] = d;
        }
    });
    let lit: Vec<f32> = if boost > 0.0 {
        work.par_chunks(3)
            .zip(coc.par_iter())
            .flat_map_iter(|(c, k)| {
                let y = 0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2];
                let t = ((y - 0.45) / 0.55).clamp(0.0, 1.0);
                let g = 1.0 + boost * 5.0 * t * t * (k / r).min(1.0);
                [c[0] * g, c[1] * g, c[2] * g]
            })
            .collect()
    } else {
        work.clone()
    };
    // The largest radius near each 16×16 tile: tiles with nothing blurred nearby are skipped.
    const T: usize = 16;
    let (tw, th) = (ww.div_ceil(T), wh.div_ceil(T));
    let mut tmax = vec![0f32; tw * th];
    for y in 0..wh {
        for x in 0..ww {
            let t = &mut tmax[(y / T) * tw + x / T];
            *t = t.max(coc[y * ww + x]);
        }
    }
    let reach = (r / T as f32).ceil() as usize + 1;
    let near: Vec<f32> = (0..tw * th)
        .map(|i| {
            let (tx, ty) = (i % tw, i / tw);
            let mut m = 0f32;
            for y in ty.saturating_sub(reach)..(ty + reach + 1).min(th) {
                for x in tx.saturating_sub(reach)..(tx + reach + 1).min(tw) {
                    m = m.max(tmax[y * tw + x]);
                }
            }
            m
        })
        .collect();
    let (taps, step) = kernel(shape, r);
    let tap_area = (step * r) * (step * r);
    let mut out = work.clone();
    out.par_chunks_mut(ww * 3).enumerate().for_each(|(y, row)| {
        for x in 0..ww {
            if near[(y / T) * tw + x / T] < 0.5 {
                continue;
            }
            let i = y * ww + x;
            let (ci, di) = (coc[i], dep[i]);
            // This pixel itself.
            let w0 = 1.0 / (std::f32::consts::PI * ci.max(0.5).powi(2));
            let mut acc = [lit[i * 3] * w0, lit[i * 3 + 1] * w0, lit[i * 3 + 2] * w0];
            let mut wsum = w0;
            for t in &taps {
                let dist = (t[0] * t[0] + t[1] * t[1]).sqrt() * r;
                let qx = (x as f32 + t[0] * r).round() as isize;
                let qy = (y as f32 + t[1] * r).round() as isize;
                if qx < 0 || qy < 0 || qx >= ww as isize || qy >= wh as isize {
                    continue;
                }
                let q = qy as usize * ww + qx as usize;
                // Behind this pixel: can't spread over it more than its own blur.
                let cq = if dep[q] < di { coc[q].min(ci) } else { coc[q] };
                let cover = (cq - dist + 0.5).clamp(0.0, 1.0);
                if cover <= 0.0 {
                    continue;
                }
                let wq = cover * t[2] * tap_area / (std::f32::consts::PI * cq.max(0.5).powi(2));
                acc[0] += lit[q * 3] * wq;
                acc[1] += lit[q * 3 + 1] * wq;
                acc[2] += lit[q * 3 + 2] * wq;
                wsum += wq;
            }
            row[x * 3..x * 3 + 3].copy_from_slice(&acc.map(|v| v / wsum));
        }
    });
    // Back to full size, blended over the photo by each pixel's own blur.
    let sample = |fx: f32, fy: f32, k: usize| {
        let gx = (fx * ww as f32 - 0.5).clamp(0.0, (ww - 1) as f32);
        let gy = (fy * wh as f32 - 0.5).clamp(0.0, (wh - 1) as f32);
        let (x0, y0) = (gx as usize, gy as usize);
        let (x1, y1) = ((x0 + 1).min(ww - 1), (y0 + 1).min(wh - 1));
        let (tx, ty) = (gx - x0 as f32, gy - y0 as f32);
        let v = |x: usize, y: usize| out[(y * ww + x) * 3 + k];
        (v(x0, y0) * (1.0 - tx) + v(x1, y0) * tx) * (1.0 - ty) + (v(x0, y1) * (1.0 - tx) + v(x1, y1) * tx) * ty
    };
    data.par_chunks_mut(w * 3).enumerate().for_each(|(y, row)| {
        let fy = (y as f32 + 0.5) / h as f32;
        for x in 0..w {
            let fx = (x as f32 + 0.5) / w as f32;
            let (c, _) = coc_at(depth, &focus, &blur, lo, hi, fx, fy);
            let c = c * r;
            if c < 0.25 {
                continue;
            }
            let t = ((c - 0.25) / 1.0).min(1.0);
            let t = t * t * (3.0 - 2.0 * t);
            for k in 0..3 {
                let v = &mut row[x * 3 + k];
                *v += (sample(fx, fy, k) - *v) * t;
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kernels_have_taps() {
        for s in 0..4 {
            let (t, step) = kernel(s, 14.0);
            assert!(t.len() > 30, "shape {s}: {}", t.len());
            assert!(step > 0.0 && step < 0.3);
        }
        // The pentagon is smaller than the circle.
        assert!(kernel(2, 14.0).0.len() < kernel(0, 14.0).0.len());
    }

    #[test]
    fn blurs_the_far_half_and_keeps_the_near_half_sharp() {
        let (w, h) = (300usize, 200usize);
        // Fine checkerboard everywhere; left half near (1), right half far (0).
        let data: Vec<f32> = (0..w * h).flat_map(|i| {
            let (x, y) = (i % w, i / w);
            let v = if (x / 2 + y / 2) % 2 == 0 { 0.6 } else { 0.1 };
            [v; 3]
        }).collect();
        let img = Linear::new(w as u32, h as u32, data.clone(), crate::CameraLook::srgb());
        let depth = Grid { w: 60, h: 40, data: (0..60 * 40).map(|i| if i % 60 < 30 { 1.0 } else { 0.0 }).collect() };
        let _ = img.depth.set(Some(depth));
        let mut p = Params::default();
        for (n, v) in [("lb.amount", 100.0), ("lb.lo", 80.0), ("lb.hi", 100.0)] {
            *p.look.get_mut(n).unwrap() = v;
        }
        assert!(active(&img, &p));
        let mut out = data.clone();
        apply(&img, &p, &mut out);
        let spread = |x0: usize, x1: usize, d: &[f32]| {
            let v: Vec<f32> = (40..160).flat_map(|y| (x0..x1).map(move |x| (y, x))).map(|(y, x)| d[(y * w + x) * 3]).collect();
            let m = v.iter().sum::<f32>() / v.len() as f32;
            (v.iter().map(|a| (a - m).powi(2)).sum::<f32>() / v.len() as f32).sqrt()
        };
        // Near half untouched (up to a pixel from the edge), far half smooth.
        assert!((spread(10, 145, &out) - spread(10, 145, &data)).abs() < 1e-4);
        assert!(spread(170, 290, &out) < spread(170, 290, &data) * 0.2, "{} vs {}", spread(170, 290, &out), spread(170, 290, &data));
        // The Focus brush keeps part of the far half sharp.
        p.lens_blur_dabs = vec![masks::Dab { x: 0.8, y: 0.5, r: 0.08, flow: 1.0, density: 1.0, erase: false, auto: false }];
        let mut out2 = data.clone();
        apply(&img, &p, &mut out2);
        let i = (100 * w + 240) * 3;
        assert!((out2[i] - data[i]).abs() < 0.02, "{} vs {}", out2[i], data[i]);
    }
}
