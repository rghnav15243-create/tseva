//! HDR Merge: 2–9 brackets aligned (features, then sub-pixel patch matching at half size;
//! shift, small rotation and scale), weighted by how well exposed each pixel is and by
//! exposure, with optional deghosting.

use crate::features;
use crate::geom::{self, M3, P2};
use crate::image::{lum, smoothstep, Gray, Img};
use crate::{check, load_full, load_half, Progress, Source, SMALL_EDGE};
use lumen_develop::CameraLook;
use rayon::prelude::*;
use std::sync::atomic::AtomicBool;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Deghost {
    None,
    Low,
    Medium,
    High,
}

impl Deghost {
    pub const ALL: [Deghost; 4] = [Deghost::None, Deghost::Low, Deghost::Medium, Deghost::High];

    pub fn label(self) -> &'static str {
        match self {
            Deghost::None => "None",
            Deghost::Low => "Low",
            Deghost::Medium => "Medium",
            Deghost::High => "High",
        }
    }

    /// Brightness difference (stops) from the reference that counts as movement.
    fn threshold(self) -> Option<f32> {
        match self {
            Deghost::None => None,
            Deghost::Low => Some(0.9),
            Deghost::Medium => Some(0.55),
            Deghost::High => Some(0.3),
        }
    }
}

pub struct HdrFrame {
    pub src: Source,
    /// Brightness relative to the reference frame (2 = one stop brighter).
    pub gain: f32,
    /// Value of a clipped pixel.
    pub white: f32,
    small: Img,
    /// Reference pixel → this frame's pixel, at small and at half size.
    to_small: M3,
    to_half: M3,
}

/// The analysed brackets, ready for previews and the full-size merge.
pub struct HdrPlan {
    /// Darkest first.
    pub frames: Vec<HdrFrame>,
    pub reference: usize,
    pub look: CameraLook,
    /// Small size ÷ half size.
    shrink: usize,
    half_w: usize,
    pub small_w: usize,
    pub small_h: usize,
    /// Things worth telling (a frame that couldn't be aligned…).
    pub notes: Vec<String>,
}

/// Grey image for matching: brightness in reference units, limited to the range both
/// frames saw (so clipped and noisy parts look alike), gamma 2.2.
fn match_gray(img: &Img, gain: f32, lo: f32, hi: f32) -> Gray {
    let mut g = img.luminance();
    g.data.par_iter_mut().for_each(|v| *v = ((*v / gain).clamp(lo, hi) / hi).powf(1.0 / 2.2));
    g
}

/// Matching range shared by two frames (reference units).
fn shared_range(a: (f32, f32), b: (f32, f32)) -> (f32, f32) {
    let clip = |(white, gain): (f32, f32)| 0.85 * white / gain;
    let floor = |(white, gain): (f32, f32)| 0.004 * white / gain;
    let (lo, hi) = (floor(a).max(floor(b)), clip(a).min(clip(b)));
    (lo, hi.max(lo * 4.0))
}

/// Similarity from reference to frame at small size, from features. `None` if too few.
fn align_small(r: &Img, f: &Img, rp: (f32, f32), fp: (f32, f32)) -> Option<M3> {
    let (lo, hi) = shared_range(rp, fp);
    let (gr, gf) = (match_gray(r, rp.1, lo, hi), match_gray(f, fp.1, lo, hi));
    let fr = features::detect(&gr, 2500, &|x, y| (0.02..0.98).contains(&gr.at(x, y)));
    let ff = features::detect(&gf, 2500, &|x, y| (0.02..0.98).contains(&gf.at(x, y)));
    let m = features::match_features(&fr, &ff);
    let src: Vec<P2> = m.iter().map(|&(i, _)| fr.point(i)).collect();
    let dst: Vec<P2> = m.iter().map(|&(_, j)| ff.point(j)).collect();
    let (t, inl) = geom::ransac(&src, &dst, 2, 1500, 2.0, geom::similarity)?;
    (inl.len() >= 12).then_some(t)
}

/// Sub-pixel refinement at half size: patches around corners of the reference are found in
/// the frame by normalised cross-correlation near where `t` puts them, then a similarity is
/// fitted to those positions (outliers dropped).
fn refine(gr: &Gray, gf: &Gray, t: &M3) -> Option<M3> {
    const R: i32 = 7;
    const S: i32 = 4;
    let ok = |x: usize, y: usize| {
        let v = gr.at(x, y);
        v > 0.03 && v < 0.97
    };
    let kps = features::corners(gr, 600, &ok);
    let pairs: Vec<(P2, P2)> = kps
        .par_iter()
        .filter_map(|k| {
            let (px, py) = (k.x.round() as i32, k.y.round() as i32);
            if px < R + 1 || py < R + 1 || px + R + 1 >= gr.w as i32 || py + R + 1 >= gr.h as i32 {
                return None;
            }
            let n = ((2 * R + 1) * (2 * R + 1)) as usize;
            let mut a = Vec::with_capacity(n);
            for dy in -R..=R {
                for dx in -R..=R {
                    a.push(gr.at((px + dx) as usize, (py + dy) as usize));
                }
            }
            let ma = a.iter().sum::<f32>() / n as f32;
            let va: f32 = a.iter().map(|v| (v - ma) * (v - ma)).sum();
            if va < 1e-4 {
                return None;
            }
            let mut score = vec![[0f32; (2 * S + 1) as usize]; (2 * S + 1) as usize];
            for sy in -S..=S {
                for sx in -S..=S {
                    let mut b = Vec::with_capacity(n);
                    for dy in -R..=R {
                        for dx in -R..=R {
                            let (x, y) = geom::apply(t, ((px + dx) as f64, (py + dy) as f64));
                            b.push(gf.sample(x + sx as f64, y + sy as f64));
                        }
                    }
                    let mb = b.iter().sum::<f32>() / n as f32;
                    let (mut cov, mut vb) = (0f32, 0f32);
                    for i in 0..n {
                        cov += (a[i] - ma) * (b[i] - mb);
                        vb += (b[i] - mb) * (b[i] - mb);
                    }
                    score[(sy + S) as usize][(sx + S) as usize] = if vb > 1e-6 { cov / (va * vb).sqrt() } else { -1.0 };
                }
            }
            let (mut bx, mut by, mut best) = (0usize, 0usize, -2f32);
            for (y, row) in score.iter().enumerate() {
                for (x, &v) in row.iter().enumerate() {
                    if v > best {
                        (bx, by, best) = (x, y, v);
                    }
                }
            }
            let e = (2 * S) as usize;
            if best < 0.85 || bx == 0 || by == 0 || bx == e || by == e {
                return None;
            }
            let sub = |a: f32, b: f32, c: f32| {
                let d = a - 2.0 * b + c;
                if d.abs() > 1e-9 { (0.5 * (a - c) / d).clamp(-0.5, 0.5) } else { 0.0 }
            };
            let fx = bx as f32 - S as f32 + sub(score[by][bx - 1], best, score[by][bx + 1]);
            let fy = by as f32 - S as f32 + sub(score[by - 1][bx], best, score[by + 1][bx]);
            let q = geom::apply(t, (px as f64, py as f64));
            Some(((px as f64, py as f64), (q.0 + fx as f64, q.1 + fy as f64)))
        })
        .collect();
    let mut keep = pairs;
    let mut m = None;
    for _ in 0..3 {
        if keep.len() < 20 {
            return m;
        }
        let (s, d): (Vec<P2>, Vec<P2>) = keep.iter().cloned().unzip();
        let fit = geom::similarity(&s, &d)?;
        let mut res: Vec<f64> = keep.iter().map(|(a, b)| {
            let p = geom::apply(&fit, *a);
            ((p.0 - b.0).powi(2) + (p.1 - b.1).powi(2)).sqrt()
        }).collect();
        let mut sorted = res.clone();
        sorted.sort_by(f64::total_cmp);
        let lim = (3.0 * sorted[sorted.len() / 2]).max(0.35);
        let mut i = 0;
        keep.retain(|_| {
            let ok = res[i] <= lim;
            i += 1;
            ok
        });
        res.clear();
        m = Some(fit);
    }
    m
}

/// log2 of how much brighter `b` is than `a`, measured where both are well exposed.
fn measured_ratio(a: &HdrFrame, b: &HdrFrame, w: usize, h: usize) -> Option<f32> {
    let mut logs: Vec<f32> = (0..h)
        .into_par_iter()
        .step_by(2)
        .flat_map_iter(|y| {
            (0..w).step_by(2).filter_map(move |x| {
                let p = (x as f64, y as f64);
                let pa = geom::apply(&a.to_small, p);
                let pb = geom::apply(&b.to_small, p);
                let (ca, cb) = (a.small.sample(pa.0, pa.1)?, b.small.sample(pb.0, pb.1)?);
                let (ma, mb) = (ca.iter().cloned().fold(0.0, f32::max) / a.white, cb.iter().cloned().fold(0.0, f32::max) / b.white);
                (ma > 0.04 && ma < 0.85 && mb > 0.04 && mb < 0.85).then(|| (lum(&cb) / lum(&ca).max(1e-9)).log2())
            })
        })
        .collect();
    if logs.len() < 300 {
        return None;
    }
    let mid = logs.len() / 2;
    logs.select_nth_unstable_by(mid, f32::total_cmp);
    Some(logs[mid])
}

impl HdrPlan {
    /// Reads small copies of the brackets, aligns them and measures their exposures.
    pub fn analyse(paths: &[std::path::PathBuf], align: bool, progress: Progress, cancel: &AtomicBool) -> Result<HdrPlan, String> {
        if paths.len() < 2 || paths.len() > 9 {
            return Err("HDR Merge needs 2 to 9 photos".into());
        }
        let mut srcs: Vec<Source> = paths.iter().map(|p| Source::read(p)).collect::<Result<_, _>>()?;
        srcs.sort_by(|a, b| a.ev().total_cmp(&b.ev()));
        let n = srcs.len();
        let (lo_ev, hi_ev) = (srcs[0].ev(), srcs[n - 1].ev());
        let reference = n / 2;
        let ev_ref = srcs[reference].ev();
        let mut notes = Vec::new();
        if hi_ev - lo_ev < 0.5 {
            notes.push("These photos have almost the same exposure; the merge mainly reduces noise".into());
        }
        let mut halves: Vec<(Img, f32)> = Vec::with_capacity(n);
        let mut look = None;
        for (i, s) in srcs.iter().enumerate() {
            check(cancel)?;
            progress(i as f32 / (n as f32 + 2.0), &format!("Reading {}", crate::name(&s.path)));
            let (img, l) = load_half(s)?;
            let white = img.data.par_iter().cloned().reduce(|| 0.0, f32::max).max(1e-6);
            if i == reference {
                look = Some(l);
            }
            if let Some((first, _)) = halves.first() {
                let first: &Img = first;
                if (first.w, first.h) != (img.w, img.h) {
                    return Err(format!("{} is a different size from the other photos", crate::name(&s.path)));
                }
            }
            halves.push((img, white));
        }
        let (hw, hh) = (halves[0].0.w, halves[0].0.h);
        let shrink = hw.max(hh).div_ceil(SMALL_EDGE).max(1);
        let mut frames: Vec<HdrFrame> = srcs
            .into_iter()
            .zip(&halves)
            .map(|(src, (img, white))| HdrFrame { gain: 2f32.powf(src.ev() - ev_ref), white: *white, small: img.shrink(SMALL_EDGE), src, to_small: geom::IDENTITY, to_half: geom::IDENTITY })
            .collect();
        let (sw, sh) = (frames[0].small.w, frames[0].small.h);
        if align {
            progress(n as f32 / (n as f32 + 2.0), "Aligning");
            let rp = (frames[reference].white, frames[reference].gain);
            for i in 0..n {
                check(cancel)?;
                if i == reference {
                    continue;
                }
                let fp = (frames[i].white, frames[i].gain);
                match align_small(&frames[reference].small, &frames[i].small, rp, fp) {
                    Some(t) => {
                        let coarse = geom::rescale(&t, shrink as f64);
                        let (lo, hi) = shared_range(rp, fp);
                        let gr = match_gray(&halves[reference].0, rp.1, lo, hi);
                        let gf = match_gray(&halves[i].0, fp.1, lo, hi);
                        let fine = refine(&gr, &gf, &coarse).unwrap_or(coarse);
                        frames[i].to_half = fine;
                        frames[i].to_small = geom::rescale(&fine, 1.0 / shrink as f64);
                    }
                    None => notes.push(format!("Couldn't align {}; it was merged as it is", crate::name(&frames[i].src.path))),
                }
            }
        }
        drop(halves);
        // Exposures as measured (camera settings are only nominal), chained outwards.
        for i in reference + 1..n {
            let nominal = (frames[i].src.ev() - frames[i - 1].src.ev()).clamp(-8.0, 8.0);
            let r = measured_ratio(&frames[i - 1], &frames[i], sw, sh).map(|m| m.clamp(nominal - 1.0, nominal + 1.0)).unwrap_or(nominal);
            frames[i].gain = frames[i - 1].gain * 2f32.powf(r);
        }
        for i in (0..reference).rev() {
            let nominal = (frames[i].src.ev() - frames[i + 1].src.ev()).clamp(-8.0, 8.0);
            let r = measured_ratio(&frames[i + 1], &frames[i], sw, sh).map(|m| m.clamp(nominal - 1.0, nominal + 1.0)).unwrap_or(nominal);
            frames[i].gain = frames[i + 1].gain * 2f32.powf(r);
        }
        progress(1.0, "Ready");
        Ok(HdrPlan { frames, reference, look: look.unwrap_or_else(CameraLook::model), shrink, half_w: hw, small_w: sw, small_h: sh, notes })
    }

    /// Per frame, how much of it to use (0..1) on the reference's small grid, and where
    /// anything was removed (for the overlay). `None` without deghosting.
    fn ghost_masks(&self, d: Deghost) -> Option<(Vec<Gray>, Gray)> {
        let thr = d.threshold()?;
        let (w, h, n) = (self.small_w, self.small_h, self.frames.len());
        let e = 0.003 * self.frames[self.reference].white;
        // Per pixel: the consensus frame and every frame's ghost amount.
        let rows: Vec<(Vec<u8>, Vec<f32>)> = (0..h)
            .into_par_iter()
            .map(|y| {
                let mut cons = vec![0u8; w];
                let mut ghost = vec![0f32; w * n];
                let mut r = vec![0f32; n];
                let mut valid = vec![false; n];
                for x in 0..w {
                    let p = (x as f64, y as f64);
                    for (i, f) in self.frames.iter().enumerate() {
                        let q = geom::apply(&f.to_small, p);
                        valid[i] = false;
                        if let Some(c) = f.small.sample(q.0, q.1) {
                            let m = c.iter().cloned().fold(0.0, f32::max) / f.white;
                            r[i] = lum(&c) / f.gain;
                            valid[i] = m > 0.008 && m < 0.9;
                        }
                    }
                    // Closest to the reference that saw this place well (brighter on a tie).
                    let c = (0..n).filter(|&i| valid[i]).min_by_key(|&i| ((i as isize - self.reference as isize).abs() * 2 - (i > self.reference) as isize, i));
                    let c = c.unwrap_or(self.reference);
                    cons[x] = c as u8;
                    if valid[c] {
                        for i in 0..n {
                            if i != c && valid[i] {
                                let diff = ((r[i] + e) / (r[c] + e)).log2().abs();
                                ghost[x * n + i] = smoothstep(0.5 * thr, thr, diff);
                            }
                        }
                    }
                }
                (cons, ghost)
            })
            .collect();
        let mut masks = Vec::with_capacity(n);
        let mut overlay = Gray::new(w, h);
        for i in 0..n {
            let mut g = Gray::new(w, h);
            for (y, (_, ghost)) in rows.iter().enumerate() {
                for x in 0..w {
                    g.data[y * w + x] = 1.0 - ghost[x * n + i];
                }
            }
            let g = g.erode(2).box_blur(3);
            for (o, v) in overlay.data.iter_mut().zip(&g.data) {
                *o = o.max(1.0 - v);
            }
            masks.push(g);
        }
        for (y, (cons, _)) in rows.iter().enumerate() {
            for x in 0..w {
                masks[cons[x] as usize].data[y * w + x] = 1.0;
            }
        }
        Some((masks, overlay))
    }

    /// Adds one frame into the sums. `to_frame` maps output pixels to the frame's pixels
    /// (`None` = same grid); `mask` is the frame's deghost map on the small grid, which is
    /// `scale` times smaller than the output.
    #[allow(clippy::too_many_arguments)]
    fn accumulate(sum: &mut [f32], wsum: &mut [f32], ow: usize, img: &Img, to_frame: Option<&M3>, f: &HdrFrame, darkest: bool, mask: Option<(&Gray, f64)>) {
        sum.par_chunks_mut(ow * 3).zip(wsum.par_chunks_mut(ow)).enumerate().for_each(|(y, (srow, wrow))| {
            for x in 0..ow {
                let c = match to_frame {
                    None => {
                        let i = (y * img.w + x) * 3;
                        [img.data[i], img.data[i + 1], img.data[i + 2]]
                    }
                    Some(t) => {
                        let q = geom::apply(t, (x as f64, y as f64));
                        match img.sample(q.0, q.1) {
                            Some(c) => c,
                            None => continue,
                        }
                    }
                };
                let m = c.iter().cloned().fold(0.0, f32::max) / f.white;
                // Well-exposed pixels count fully, fading out towards clipping and black;
                // brighter exposures have less noise, so they count more.
                let hat = (1.0 - smoothstep(0.8, 0.96, m)) * smoothstep(0.0, 0.004, m).max(0.05);
                let mut wgt = hat * f.gain;
                if let Some((g, s)) = mask {
                    wgt *= g.sample((x as f64 + 0.5) / s - 0.5, (y as f64 + 0.5) / s - 0.5);
                }
                if darkest {
                    wgt += 1e-6 * f.gain; // clipped in every frame: the darkest decides
                }
                if wgt <= 0.0 {
                    continue;
                }
                let k = wgt / f.gain;
                srow[x * 3] += c[0] * k;
                srow[x * 3 + 1] += c[1] * k;
                srow[x * 3 + 2] += c[2] * k;
                wrow[x] += wgt;
            }
        });
    }

    fn finish(mut sum: Vec<f32>, wsum: &[f32]) -> Vec<f32> {
        sum.par_chunks_exact_mut(3).zip(wsum.par_iter()).for_each(|(c, &w)| {
            let k = if w > 0.0 { 1.0 / w } else { 0.0 };
            c[0] *= k;
            c[1] *= k;
            c[2] *= k;
        });
        sum
    }

    /// The merge at small size (for the preview) and, with deghosting, where it acted.
    pub fn preview(&self, d: Deghost) -> (Img, Option<Gray>) {
        let (w, h) = (self.small_w, self.small_h);
        let ghosts = self.ghost_masks(d);
        let mut sum = vec![0f32; w * h * 3];
        let mut wsum = vec![0f32; w * h];
        for (i, f) in self.frames.iter().enumerate() {
            let mask = ghosts.as_ref().map(|(m, _)| (&m[i], 1.0));
            let t = (i != self.reference).then_some(&f.to_small);
            Self::accumulate(&mut sum, &mut wsum, w, &f.small, t, f, i == 0, mask);
        }
        (Img { w, h, data: Self::finish(sum, &wsum) }, ghosts.map(|g| g.1))
    }

    /// The full-size merge (each photo read in turn).
    pub fn merge_full(&self, d: Deghost, progress: Progress, cancel: &AtomicBool) -> Result<Img, String> {
        let ghosts = self.ghost_masks(d);
        let n = self.frames.len();
        let order: Vec<usize> = std::iter::once(self.reference).chain((0..n).filter(|&i| i != self.reference)).collect();
        let mut acc: Option<(usize, usize, Vec<f32>, Vec<f32>)> = None;
        for (k, &i) in order.iter().enumerate() {
            check(cancel)?;
            let f = &self.frames[i];
            progress(k as f32 / n as f32, &format!("Merging {}", crate::name(&f.src.path)));
            let img = load_full(&f.src)?;
            let (ow, oh, sum, wsum) = acc.get_or_insert_with(|| (img.w, img.h, vec![0f32; img.w * img.h * 3], vec![0f32; img.w * img.h]));
            if (img.w, img.h) != (*ow, *oh) {
                return Err(format!("{} is a different size from the other photos", crate::name(&f.src.path)));
            }
            // Half size → full size: LibRaw's half decode takes one pixel per 2x2 block.
            let s_half = *ow as f64 / self.half_w as f64;
            let t = geom::rescale(&f.to_half, s_half);
            let scale = *ow as f64 / self.small_w as f64;
            let mask = ghosts.as_ref().map(|(m, _)| (&m[i], scale));
            Self::accumulate(sum, wsum, *ow, &img, (i != self.reference).then_some(&t), f, i == 0, mask);
        }
        let (w, h, sum, wsum) = acc.ok_or("Nothing to merge")?;
        Ok(Img { w, h, data: Self::finish(sum, &wsum) })
    }

    pub fn paths(&self) -> Vec<std::path::PathBuf> {
        self.frames.iter().map(|f| f.src.path.clone()).collect()
    }

    pub fn reference_source(&self) -> &Source {
        &self.frames[self.reference].src
    }

    /// Exposure of each frame relative to the reference, in stops (for the dialog).
    pub fn stops(&self) -> Vec<f32> {
        self.frames.iter().map(|f| f.gain.log2()).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(img: Img, gain: f32, white: f32, t: M3) -> HdrFrame {
        let src = Source { path: "x.arw".into(), info: empty_info(), meta: Default::default() };
        HdrFrame { src, gain, white, small: img, to_small: t, to_half: t }
    }

    fn empty_info() -> lumen_raw::RawInfo {
        lumen_raw::RawInfo { make: String::new(), model: String::new(), lens: String::new(), iso: 100.0, shutter: 0.01, aperture: 8.0, focal_len: 0.0, timestamp: 0, width: 0, height: 0, raw_width: 0, raw_height: 0, flip: 0, camera_wb: [0.0; 4], daylight_wb: [0.0; 4] }
    }

    /// A scene with 12 stops of range, "shot" at three exposures with clipping at 1.0.
    #[test]
    fn merge_recovers_scene_radiance() {
        let (w, h) = (64, 48);
        let scene: Vec<f32> = (0..w * h).map(|i| 2f32.powf((i % w) as f32 / w as f32 * 12.0 - 8.0)).collect();
        let shot = |gain: f32| Img { w, h, data: scene.iter().flat_map(|&v| [(v * gain).min(1.0); 3]).collect() };
        let frames = vec![frame(shot(0.25), 0.25, 1.0, geom::IDENTITY), frame(shot(1.0), 1.0, 1.0, geom::IDENTITY), frame(shot(4.0), 4.0, 1.0, geom::IDENTITY)];
        let plan = HdrPlan { frames, reference: 1, look: CameraLook::model(), shrink: 1, half_w: w, small_w: w, small_h: h, notes: vec![] };
        let (out, _) = plan.preview(Deghost::None);
        for x in 0..w {
            let v = out.data[(10 * w + x) * 3];
            let s = scene[10 * w + x];
            // Up to 4 stops over the reference's white is recovered (darkest frame clips at 4).
            if s < 3.5 {
                assert!((v / s - 1.0).abs() < 0.02, "x={x}: {v} vs {s}");
            }
        }
    }

    #[test]
    fn deghost_drops_moving_object() {
        let (w, h) = (80, 60);
        let base: Vec<f32> = vec![0.2; w * h * 3];
        let mut moved = base.clone();
        for y in 20..40 {
            for x in 30..50 {
                for k in 0..3 {
                    moved[(y * w + x) * 3 + k] = 0.4; // something bright passed in the bright frame
                }
            }
        }
        let frames = vec![
            frame(Img { w, h, data: base.iter().map(|v| v * 0.5).collect() }, 0.5, 1.0, geom::IDENTITY),
            frame(Img { w, h, data: base.clone() }, 1.0, 1.0, geom::IDENTITY),
            frame(Img { w, h, data: moved.iter().map(|v| (v * 2.0).min(1.0)).collect() }, 2.0, 1.0, geom::IDENTITY),
        ];
        let plan = HdrPlan { frames, reference: 1, look: CameraLook::model(), shrink: 1, half_w: w, small_w: w, small_h: h, notes: vec![] };
        let (ghosty, _) = plan.preview(Deghost::None);
        let (clean, overlay) = plan.preview(Deghost::High);
        let at = |img: &Img| img.data[(30 * w + 40) * 3];
        assert!(at(&ghosty) > 0.25, "without deghosting the object shows: {}", at(&ghosty));
        assert!((at(&clean) - 0.2).abs() < 0.01, "deghosted: {}", at(&clean));
        assert!(overlay.unwrap().data[30 * w + 40] > 0.5);
    }
}
