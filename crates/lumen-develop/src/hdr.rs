//! HDR editing (like Lightroom's HDR mode): highlights brighter than SDR white are kept.
//!
//! The normal render is SDR: its tone curve rolls highlights off to white. The HDR
//! rendition is built from two renders of the same edit: the normal one, and one with the
//! exposure lowered by the headroom (`hdr.headroom` stops), whose highlights are not yet
//! rolled off. Mid-tones come from the normal render; where it nears white, the darker
//! render, scaled back up, takes over, so detail the SDR render clipped reaches up to
//! 2^headroom × SDR white. Every edit (masks, local tone, colour) applies to both, so the
//! HDR rendition follows the photo's edits exactly.
//!
//! Values are linear light in sRGB primaries, 1.0 = SDR (diffuse) white. The SDR rendition
//! is the normal render with the SDR settings (`hdr.sdr_bright`, `hdr.sdr_contrast`).

use crate::export::{srgb_decode, srgb_encode};
use crate::{render_f32, render_region_f32, Linear, Params};
use rayon::prelude::*;

/// HDR editing is on for this photo.
pub fn is_on(p: &Params) -> bool {
    p.look.get("hdr.on") >= 0.5
}

/// The most headroom above SDR white, in stops (1..4).
pub fn headroom(p: &Params) -> f32 {
    p.look.get("hdr.headroom").clamp(1.0, 4.0)
}

/// The settings of the SDR rendition: the edit with the SDR brightness and contrast.
pub fn sdr_params(p: &Params) -> Params {
    let mut s = p.clone();
    let (b, c) = (p.look.get("hdr.sdr_bright"), p.look.get("hdr.sdr_contrast"));
    if b != 0.0 || c != 0.0 {
        s.exposure = (s.exposure + b / 100.0).clamp(-5.0, 5.0);
        s.contrast = (s.contrast + c).clamp(-100.0, 100.0);
    }
    s
}

#[inline]
fn smoothstep(a: f32, b: f32, x: f32) -> f32 {
    let t = ((x - a) / (b - a)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Combines the normal render `sdr` (display values) and the darker render `low` (the same
/// edit at −`stops` EV, display values) into linear HDR values, in place in `low`.
fn combine(sdr: &[f32], low: &mut [f32], stops: f32) {
    let gain = 2f32.powf(stops);
    sdr.par_chunks(3 * 1024).zip(low.par_chunks_mut(3 * 1024)).for_each(|(s, l)| {
        for (s, l) in s.chunks_exact(3).zip(l.chunks_exact_mut(3)) {
            let sl = [srgb_decode(s[0]), srgb_decode(s[1]), srgb_decode(s[2])];
            let rl = [srgb_decode(l[0]) * gain, srgb_decode(l[1]) * gain, srgb_decode(l[2]) * gain];
            let ys = 0.2126 * sl[0] + 0.7152 * sl[1] + 0.0722 * sl[2];
            let yr = 0.2126 * rl[0] + 0.7152 * rl[1] + 0.0722 * rl[2];
            // Near SDR white, and only where the darker render really is brighter.
            let near = smoothstep(0.55, 0.98, s[0].max(s[1]).max(s[2]));
            let w = near * ((yr - ys) / (0.25 * ys + 1e-4)).clamp(0.0, 1.0);
            for k in 0..3 {
                l[k] = (sl[k] + (rl[k] - sl[k]) * w).min(gain);
            }
        }
    });
}

/// The HDR rendition of the whole photo (linear, 1 = SDR white), from the normal render
/// `sdr` (display values from [`render_f32`] with `p`).
pub fn extend(img: &Linear, p: &Params, sdr: &[f32]) -> Vec<f32> {
    let stops = headroom(p);
    let mut lp = p.clone();
    lp.exposure -= stops;
    let mut low = vec![0f32; sdr.len()];
    render_f32(img, &lp, &mut low);
    combine(sdr, &mut low, stops);
    low
}

/// [`extend`] for a region (see [`render_region_f32`]); `sdr` is that region's normal render.
pub fn extend_region(img: &Linear, p: &Params, x0: u32, y0: u32, w: u32, h: u32, sdr: &[f32]) -> Vec<f32> {
    let stops = headroom(p);
    let mut lp = p.clone();
    lp.exposure -= stops;
    let mut low = vec![0f32; sdr.len()];
    render_region_f32(img, &lp, x0, y0, w, h, &mut low);
    combine(sdr, &mut low, stops);
    low
}

/// How HDR is shown on an SDR screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Preview {
    /// The HDR rendition tone-mapped into SDR (highlight detail compressed, not clipped).
    ToneMapped,
    /// The SDR rendition, as SDR screens and apps without HDR will show it.
    Sdr,
    /// Mid-tones grey, the HDR range in colour bands per stop above SDR white.
    Visualize,
}

/// Colour of each band of the HDR range: up to +1, +2, +3 and +4 stops above SDR white.
pub const BANDS: [[u8; 3]; 4] = [[70, 140, 255], [60, 200, 120], [245, 205, 60], [245, 90, 60]];

/// HDR linear values → 8-bit RGBA for an SDR screen. `peak` = 2^headroom.
pub fn to_display(lin: &[f32], peak: f32, mode: Preview, out: &mut [u8]) {
    let knee = 0.75f32;
    let a = 6.0f32;
    let norm = (1.0 + a * (peak - knee).max(1e-3)).ln();
    lin.par_chunks(3 * 1024).zip(out.par_chunks_mut(4 * 1024)).for_each(|(l, o)| {
        for (c, o) in l.chunks_exact(3).zip(o.chunks_exact_mut(4)) {
            let rgb = match mode {
                Preview::Visualize => {
                    let m = c[0].max(c[1]).max(c[2]);
                    if m <= 1.0 {
                        let y = srgb_encode((0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2]).clamp(0.0, 1.0)) * 0.55;
                        [y, y, y]
                    } else {
                        let b = BANDS[(m.log2().ceil() as usize).clamp(1, 4) - 1];
                        [b[0] as f32 / 255.0, b[1] as f32 / 255.0, b[2] as f32 / 255.0]
                    }
                }
                _ => {
                    // Luminance roll-off from the knee up to the peak, colour kept.
                    let y = (0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2]).max(0.0);
                    let k = if y > knee { (knee + (1.0 - knee) * (1.0 + a * (y - knee)).ln() / norm) / y } else { 1.0 };
                    [srgb_encode(c[0] * k), srgb_encode(c[1] * k), srgb_encode(c[2] * k)]
                }
            };
            for k in 0..3 {
                o[k] = (rgb[k].clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
            }
            o[3] = 255;
        }
    });
}

/// Histogram of the HDR rendition: `BINS` bins over the SDR range (sRGB encoded, 0..1), then
/// `BINS / 2` bins per stop above SDR white up to `stops`. Red, green, blue and luminance.
pub const BINS: usize = 64;

pub fn histogram(lin: &[f32], stops: f32) -> [Vec<u32>; 4] {
    let n = BINS + (stops.ceil() as usize) * BINS / 2;
    let bin = |v: f32| -> usize {
        if v <= 1.0 {
            ((srgb_encode(v.max(0.0)) * (BINS - 1) as f32) as usize).min(BINS - 1)
        } else {
            (BINS + (v.log2() * (BINS / 2) as f32) as usize).min(n - 1)
        }
    };
    let step = (lin.len() / 3 / 400_000).max(1);
    let mut h: [Vec<u32>; 4] = std::array::from_fn(|_| vec![0; n]);
    for c in lin.chunks_exact(3).step_by(step) {
        for k in 0..3 {
            h[k][bin(c[k])] += 1;
        }
        h[3][bin(0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2])] += 1;
    }
    h
}

// ---------- HDR transfer functions (for the files) ----------

/// Linear sRGB (BT.709) → linear BT.2020, same white.
pub(crate) const BT709_TO_2020: [[f32; 3]; 3] = [[0.627_404, 0.329_283, 0.043_313], [0.069_097, 0.919_540, 0.011_362], [0.016_391, 0.088_013, 0.895_595]];

/// SDR white in nits (BT.2408 reference white).
pub(crate) const SDR_WHITE_NITS: f32 = 203.0;

/// PQ (SMPTE ST 2084) encoding of `nits`.
pub(crate) fn pq(nits: f32) -> f32 {
    let (m1, m2, c1, c2, c3) = (0.159_301_76, 78.843_75, 0.835_937_5, 18.851_563, 18.6875);
    let y = (nits / 10000.0).clamp(0.0, 1.0).powf(m1);
    ((c1 + c2 * y) / (1.0 + c3 * y)).powf(m2)
}

/// HLG (BT.2100) OETF of scene light `e` (0..1).
pub(crate) fn hlg(e: f32) -> f32 {
    let e = e.clamp(0.0, 1.0);
    let (a, b, c) = (0.178_832_77, 0.284_668_92, 0.559_910_7);
    if e <= 1.0 / 12.0 {
        (3.0 * e).sqrt()
    } else {
        a * (12.0 * e - b).ln() + c
    }
}

/// HLG scene light of SDR white, so that it lands at 75% signal (BT.2408).
pub(crate) const HLG_WHITE: f32 = 0.2647;

/// Linear HDR (sRGB primaries, 1 = SDR white) → BT.2020 PQ or HLG signal (0..1), in place.
pub(crate) fn encode_bt2100(px: &mut [f32], hlg_curve: bool) {
    let m = BT709_TO_2020;
    px.par_chunks_mut(3 * 1024).for_each(|ch| {
        for p in ch.chunks_exact_mut(3) {
            let l = [p[0], p[1], p[2]];
            for k in 0..3 {
                let v = (m[k][0] * l[0] + m[k][1] * l[1] + m[k][2] * l[2]).max(0.0);
                p[k] = if hlg_curve { hlg(v * HLG_WHITE) } else { pq(v * SDR_WHITE_NITS) };
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hdr_transfer_functions() {
        // PQ: 100 nits ≈ 0.508, 203 nits ≈ 0.58, 10000 = 1.
        assert!((pq(100.0) - 0.508).abs() < 0.002, "{}", pq(100.0));
        assert!((pq(203.0) - 0.58).abs() < 0.003, "{}", pq(203.0));
        assert!((pq(10000.0) - 1.0).abs() < 1e-4);
        // HLG: SDR white at 75%, the top at 1.
        assert!((hlg(HLG_WHITE) - 0.75).abs() < 0.003, "{}", hlg(HLG_WHITE));
        assert!((hlg(1.0) - 1.0).abs() < 1e-4);
        // White stays white in BT.2020.
        let w: f32 = BT709_TO_2020[0].iter().sum();
        assert!((w - 1.0).abs() < 1e-3);
    }

    #[test]
    fn hdr_combine_keeps_midtones_and_extends_highlights() {
        let stops = 2.0;
        // Mid grey: the same in both (the darker render is ignored).
        let sdr = [0.5, 0.5, 0.5, 1.0, 1.0, 1.0];
        // Darker render: mid grey much darker; the clipped white still has detail (0.9).
        let mut low = [0.25, 0.25, 0.25, 0.9, 0.9, 0.9];
        combine(&sdr, &mut low, stops);
        assert!((low[0] - srgb_decode(0.5)).abs() < 1e-4, "{low:?}");
        // White → above SDR white, up to the peak.
        assert!(low[3] > 2.0 && low[3] <= 4.0, "{low:?}");
        // The display mapping keeps mid grey and doesn't clip the peak.
        let mut out = [0u8; 8];
        to_display(&low, 4.0, Preview::ToneMapped, &mut out);
        assert!((out[0] as i32 - 128).abs() <= 2 && out[4] < 255 && out[4] > 230, "{out:?}");
        let h = histogram(&low, stops);
        assert_eq!(h[0].len(), BINS + BINS);
        assert_eq!(h[0].iter().sum::<u32>(), 2);
    }
}
