//! Noise reduction that measures the photo's own noise, like Lightroom's.
//!
//! Each channel (brightness; and two colour channels) is split into layers of detail, from
//! single pixels to ~30-60 px (an "à trous" wavelet). In each layer, noise is small wiggles
//! of a known size: how big is measured from the photo itself, separately for each layer
//! and each brightness (noise grows with brightness in a raw file, and demosaicing makes it
//! blotchy across a few pixels). Wiggles around that size are taken out, bigger ones (edges,
//! texture, real colour changes) are kept. The sliders set how many multiples of the
//! measured noise count as noise, so the same setting looks the same on a quiet ISO 100
//! shot, a noisy ISO 6400 one, the small editing copy and the full-size export.
//!
//! Everything works on square roots of linear values, which makes raw noise roughly the
//! same size from shadows to highlights.

use rayon::prelude::*;

/// Layers for brightness and for colour (colour noise is blotchier).
pub(crate) const LUMA_LEVELS: usize = 5;
pub(crate) const CHROMA_LEVELS: usize = 6;
const MAX_LEVELS: usize = 6;
const BINS: usize = 12;
/// Added before the square root so black stays well-behaved.
const FLOOR: f32 = 1e-4;

/// Measured noise per layer and brightness bin (square-root units).
#[derive(Clone)]
pub(crate) struct Profile {
    sigma: [[f32; BINS]; MAX_LEVELS],
}

fn bin(v: f32) -> usize {
    // v = sqrt(luma): 0..~1.4 for normal photos.
    ((v * BINS as f32 / 1.2) as usize).min(BINS - 1)
}

#[inline(always)]
pub(crate) fn root(v: f32) -> f32 {
    (v.max(0.0) + FLOOR).sqrt()
}

#[inline(always)]
pub(crate) fn unroot(v: f32) -> f32 {
    (v.max(0.0) * v.max(0.0) - FLOOR).max(0.0)
}

/// One smoothing step of the à trous transform: a 1-4-6-4-1 filter with holes of `step`.
fn smooth(src: &[f32], dst: &mut [f32], tmp: &mut [f32], w: usize, h: usize, step: usize) {
    const K: [f32; 5] = [1.0 / 16.0, 4.0 / 16.0, 6.0 / 16.0, 4.0 / 16.0, 1.0 / 16.0];
    let clampi = |i: isize, n: usize| i.clamp(0, n as isize - 1) as usize;
    tmp.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
        let s = &src[y * w..y * w + w];
        for (x, o) in row.iter_mut().enumerate() {
            let mut acc = 0.0;
            for (k, kv) in K.iter().enumerate() {
                acc += kv * s[clampi(x as isize + (k as isize - 2) * step as isize, w)];
            }
            *o = acc;
        }
    });
    dst.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
        let rs: [usize; 5] = std::array::from_fn(|k| clampi(y as isize + (k as isize - 2) * step as isize, h) * w);
        for (x, o) in row.iter_mut().enumerate() {
            let mut acc = 0.0;
            for k in 0..5 {
                acc += K[k] * tmp[rs[k] + x];
            }
            *o = acc;
        }
    });
}

/// The three channels in square-root units: brightness, red − brightness, blue − brightness.
pub(crate) fn channels(data: &[f32]) -> [Vec<f32>; 3] {
    let y: Vec<f32> = data.par_chunks_exact(3).map(|p| root(0.2126 * p[0] + 0.7152 * p[1] + 0.0722 * p[2])).collect();
    let u: Vec<f32> = data.par_chunks_exact(3).zip(y.par_iter()).map(|(p, &y)| root(p[0]) - y).collect();
    let v: Vec<f32> = data.par_chunks_exact(3).zip(y.par_iter()).map(|(p, &y)| root(p[2]) - y).collect();
    [y, u, v]
}

/// Linear RGB at half size (2×2 averages): colour noise is coarse, and our eyes see colour
/// at lower resolution than brightness, so colour is cleaned at half size (4× less work).
pub(crate) fn half(data: &[f32], w: usize, h: usize) -> (Vec<f32>, usize, usize) {
    let (hw, hh) = ((w / 2).max(1), (h / 2).max(1));
    let mut out = vec![0f32; hw * hh * 3];
    out.par_chunks_mut(hw * 3).enumerate().for_each(|(y, row)| {
        let (y0, y1) = ((2 * y).min(h - 1), (2 * y + 1).min(h - 1));
        for x in 0..hw {
            let (x0, x1) = ((2 * x).min(w - 1), (2 * x + 1).min(w - 1));
            for k in 0..3 {
                row[x * 3 + k] = 0.25 * (data[(y0 * w + x0) * 3 + k] + data[(y0 * w + x1) * 3 + k] + data[(y1 * w + x0) * 3 + k] + data[(y1 * w + x1) * 3 + k]);
            }
        }
    });
    (out, hw, hh)
}

/// Up to six square patches from across the photo, stacked into one strip: enough to
/// measure the noise, at a fraction of the work of the whole photo.
pub(crate) fn patches(data: &[f32], w: usize, h: usize) -> (Vec<f32>, usize, usize) {
    let s = 384.min(w).min(h);
    if w * h <= s * s * 6 {
        return (data.to_vec(), w, h);
    }
    let spots = [(0.25, 0.3), (0.5, 0.3), (0.75, 0.3), (0.25, 0.7), (0.5, 0.7), (0.75, 0.7)];
    let mut out = Vec::with_capacity(s * s * 6 * 3);
    for (fx, fy) in spots {
        let x0 = ((w as f32 * fx) as usize).saturating_sub(s / 2).min(w - s);
        let y0 = ((h as f32 * fy) as usize).saturating_sub(s / 2).min(h - s);
        for y in y0..y0 + s {
            out.extend_from_slice(&data[(y * w + x0) * 3..(y * w + x0 + s) * 3]);
        }
    }
    (out, s, s * 6)
}

/// Measures one channel's noise; `guide` is the brightness (square-root units) for the bins.
/// A low percentile of the detail in each layer and bin is used rather than the median: real
/// texture only adds big values, so the quiet part of the distribution is the noise.
pub(crate) fn measure(chan: &[f32], guide: Option<&[f32]>, w: usize, h: usize, levels: usize) -> Profile {
    let mut c = chan.to_vec();
    let (mut next, mut tmp) = (vec![0f32; w * h], vec![0f32; w * h]);
    let mut sigma = [[0f32; BINS]; MAX_LEVELS];
    let stride = ((w * h) / 400_000).max(1);
    for (j, level) in sigma.iter_mut().enumerate().take(levels) {
        smooth(&c, &mut next, &mut tmp, w, h, 1 << j);
        let mut by_bin: Vec<Vec<f32>> = vec![Vec::new(); BINS];
        for i in (0..w * h).step_by(stride) {
            by_bin[bin(guide.map_or(next[i], |g| g[i]))].push((c[i] - next[i]).abs());
        }
        // The 20th percentile of |x| for Gaussian noise is 0.2533 σ.
        let p20 = |v: &mut [f32]| *v.select_nth_unstable_by(v.len() / 5, f32::total_cmp).1 / 0.2533;
        let mut all: Vec<f32> = Vec::new();
        for (b, v) in by_bin.iter_mut().enumerate() {
            all.extend_from_slice(v);
            if v.len() >= 200 {
                level[b] = p20(v);
            }
        }
        let overall = if all.len() >= 200 { p20(&mut all) } else { 0.0 };
        for s in level.iter_mut() {
            if *s == 0.0 {
                *s = overall;
            }
        }
        std::mem::swap(&mut c, &mut next);
    }
    // Coarse layers: texture creeps into the measurement, so they're capped by what the
    // finest layer implies (noise shrinks with each layer; a bit more slowly than for
    // pixel-by-pixel noise, because demosaicing makes it blotchy).
    const CAP: [f32; MAX_LEVELS] = [1.0, 0.6, 0.35, 0.2, 0.12, 0.07];
    for j in 1..levels {
        for b in 0..BINS {
            sigma[j][b] = sigma[j][b].min(sigma[0][b] * CAP[j]);
        }
    }
    Profile { sigma }
}

/// One channel with the noise taken out: in layer `j`, wiggles up to about
/// `k × weights[j] × measured noise` go (a garrote shrink: big ones barely change).
/// Brightness bins: from `guide` (the brightness) if given, else the channel's own smoothed value.
pub(crate) fn denoise(chan: &[f32], guide: Option<&[f32]>, w: usize, h: usize, prof: &Profile, k: f32, weights: &[f32]) -> Vec<f32> {
    if w * h >= crate::gpu::MIN_PIXELS {
        let t2: Vec<[f32; BINS]> = weights.iter().enumerate().map(|(j, wt)| std::array::from_fn(|b| (k * wt * prof.sigma[j][b]).powi(2))).collect();
        if let Some(v) = crate::gpu::gpu().and_then(|g| g.denoise(chan, guide, w, h, &t2)) {
            return v;
        }
    }
    denoise_cpu(chan, guide, w, h, prof, k, weights)
}

/// [`denoise`] on the CPU.
pub(crate) fn denoise_cpu(chan: &[f32], guide: Option<&[f32]>, w: usize, h: usize, prof: &Profile, k: f32, weights: &[f32]) -> Vec<f32> {
    let mut c = chan.to_vec();
    let (mut next, mut tmp) = (vec![0f32; w * h], vec![0f32; w * h]);
    let mut out = vec![0f32; w * h];
    for (j, wt) in weights.iter().enumerate() {
        smooth(&c, &mut next, &mut tmp, w, h, 1 << j);
        let t2: [f32; BINS] = std::array::from_fn(|b| (k * wt * prof.sigma[j][b]).powi(2));
        out.par_chunks_mut(4096).enumerate().for_each(|(ci, o)| {
            let s = ci * 4096;
            for (q, o) in o.iter_mut().enumerate() {
                let i = s + q;
                let d = c[i] - next[i];
                let d2 = d * d;
                let tt = t2[bin(guide.map_or(next[i], |g| g[i]))];
                *o += if d2 > tt { d * (1.0 - tt / d2) } else { 0.0 };
            }
        });
        std::mem::swap(&mut c, &mut next);
    }
    out.par_iter_mut().zip(c.par_iter()).for_each(|(o, &base)| *o += base);
    out
}

/// Luminance slider (`amount` 0..1) and Detail (0..1, higher keeps more fine texture and
/// more of the finest noise) → per-layer strength.
pub(crate) fn luma_weights(amount: f32, detail: f32) -> (f32, [f32; LUMA_LEVELS]) {
    (amount * 3.0, [1.25 - 0.6 * detail, 1.0 - 0.2 * detail, 0.85, 0.6 - 0.2 * detail, 0.4 - 0.2 * detail])
}

/// Color slider (`amount` 0..1) and its Detail → per-layer strength. Colour noise is
/// blotchy, so the coarse layers matter as much as the fine ones; even a low setting takes
/// out ordinary colour speckle (Lightroom's default of 25 does too).
pub(crate) fn chroma_weights(amount: f32, detail: f32) -> (f32, [f32; CHROMA_LEVELS]) {
    (1.0 + amount * 4.0, [1.3 - 0.5 * detail, 1.2 - 0.4 * detail, 1.1 - 0.2 * detail, 1.0, 0.9, 0.8])
}

/// How noisy the photo is: the finest layer's noise in mid-tones, in square-root units.
pub(crate) fn level(prof: &Profile) -> f32 {
    prof.sigma[0][bin(0.18f32.sqrt())]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn removes_noise_and_keeps_an_edge() {
        let (w, h) = (128usize, 96usize);
        let mut seed = 7u32;
        let mut rnd = || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            (seed as f32 / u32::MAX as f32) - 0.5
        };
        let clean = |x: usize| if x < w / 2 { 0.05f32 } else { 0.4 };
        let data: Vec<f32> = (0..w * h)
            .flat_map(|i| {
                let v = (clean(i % w) * (1.0 + 0.3 * rnd())).max(0.0);
                [v, v, v]
            })
            .collect();
        let [y, ..] = channels(&data);
        let prof = measure(&y, None, w, h, LUMA_LEVELS);
        let (k, wts) = luma_weights(0.6, 0.5);
        let out: Vec<f32> = denoise(&y, None, w, h, &prof, k, &wts).into_iter().map(unroot).collect();
        let err = |f: &dyn Fn(usize) -> f32| (0..w * h).filter(|i| (i % w).abs_diff(w / 2) > 8).map(|i| (f(i) - clean(i % w)).powi(2)).sum::<f32>();
        let before = err(&|i| data[i * 3]);
        let after = err(&|i| out[i]);
        assert!(after < before * 0.35, "{before} {after}");
        // The edge is still sharp: two pixels either side differ by most of the step.
        let r = h / 2 * w;
        assert!(out[r + w / 2 + 1] - out[r + w / 2 - 2] > 0.25);
    }
}
