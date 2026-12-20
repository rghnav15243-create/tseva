//! The fast render path: whole rows at a time, one stage after another over plain arrays
//! (structure of arrays), so the compiler can use SSE / AVX2 for each stage.
//!
//! It does exactly what `Prepared::shade` does for one pixel, for the common settings. Spot
//! removal, masks, Defringe and the debug overlays stay on the per-pixel path (`Prepared::
//! row_ok` says which). The AVX2 version is the very same code compiled with AVX2 turned on
//! (chosen at run time), so every CPU gives the same pixels.

use crate::{fastmath, hsv_to_rgb, rgb_to_hsv, Grid, Prepared, SmallLut, LUT_MAX, LUT_SIZE};

/// Where each pixel of the row comes from in the source photo.
pub(crate) struct Src {
    /// Set when the row is a straight run of source pixels: the index of the first one.
    pub contig: Option<usize>,
    /// Nearest source pixel: column, row, and index (row * width + column).
    pub xi: Vec<u32>,
    pub yi: Vec<u32>,
    pub idx: Vec<u32>,
    /// Position in the source photo, as fractions 0..1.
    pub fx: Vec<f32>,
    pub fy: Vec<f32>,
}

impl Src {
    /// `out[i] = map[source index of pixel i]` (indices past the end of the map use its last).
    #[inline(always)]
    pub(crate) fn gather(&self, map: &[f32], out: &mut [f32]) {
        let n = out.len();
        match self.contig {
            Some(s) if s + n <= map.len() => out.copy_from_slice(&map[s..s + n]),
            _ => {
                let last = map.len() - 1;
                for (o, i) in out.iter_mut().zip(&self.idx[..n]) {
                    *o = map[(*i as usize).min(last)];
                }
            }
        }
    }
}

/// Scratch space for one row (made once per thread).
pub(crate) struct RowBuf {
    /// Pixels in this row.
    pub n: usize,
    pub src: Src,
    /// Position in the output, as fractions 0..1 (for vignette and grain).
    pub ox: Vec<f32>,
    pub oy: f32,
    /// The colour, one array per channel.
    pub c: [Vec<f32>; 3],
    /// Pixels that come from outside the photo (turned or straightened edges).
    pub outside: Vec<bool>,
    pub any_outside: bool,
    pub t: [Vec<f32>; 6],
}

impl RowBuf {
    pub(crate) fn new(cap: usize) -> Self {
        let v = || vec![0f32; cap];
        let u = || vec![0u32; cap];
        Self {
            n: 0,
            src: Src { contig: None, xi: u(), yi: u(), idx: u(), fx: v(), fy: v() },
            ox: v(),
            oy: 0.0,
            c: [v(), v(), v()],
            outside: vec![false; cap],
            any_outside: false,
            t: [v(), v(), v(), v(), v(), v()],
        }
    }
}

/// `out[i]` = the grid's bilinear value at (fx[i], fy[i]) (the same arithmetic as `Grid::at`).
#[inline(always)]
fn grid_row(g: &Grid, fx: &[f32], fy: &[f32], out: &mut [f32]) {
    let n = out.len();
    let (w, h) = (g.w, g.h);
    let (wf, hf, wm, hm) = (w as f32, h as f32, (w - 1) as f32, (h - 1) as f32);
    let d = &g.data[..w * h];
    for i in 0..n {
        let gx = (fx[i] * wf - 0.5).clamp(0.0, wm);
        let gy = (fy[i] * hf - 0.5).clamp(0.0, hm);
        let (x0, y0) = (gx as usize, gy as usize);
        let (x1, y1) = ((x0 + 1).min(w - 1), (y0 + 1).min(h - 1));
        let (tx, ty) = (gx - x0 as f32, gy - y0 as f32);
        let r0 = d[y0 * w + x0] * (1.0 - tx) + d[y0 * w + x1] * tx;
        let r1 = d[y1 * w + x0] * (1.0 - tx) + d[y1 * w + x1] * tx;
        out[i] = r0 * (1.0 - ty) + r1 * ty;
    }
}

/// `lut_at` for a row, in place.
#[inline(always)]
fn lut_row(lut: &[f32], x: &mut [f32]) {
    let lut: &[f32; LUT_SIZE] = lut.try_into().unwrap();
    for v in x.iter_mut() {
        let f = (v.max(0.0) / LUT_MAX).sqrt().min(1.0) * (LUT_SIZE - 1) as f32;
        // Below 4095, so lut[i + 1] always exists (at exactly 4095 the answer is the last entry).
        let i = (f as i32 as usize).min(LUT_SIZE - 2);
        let t = f - i as f32;
        *v = lut[i] + (lut[i + 1] - lut[i]) * t;
    }
}

/// `SmallLut::at` for a row, in place.
#[inline(always)]
fn small_lut_row(lut: &SmallLut, x: &mut [f32]) {
    let lut: &[f32; SmallLut::N] = lut.0.as_slice().try_into().unwrap();
    for v in x.iter_mut() {
        let f = v.clamp(0.0, 1.0) * (SmallLut::N - 1) as f32;
        let i = (f as i32 as usize).min(SmallLut::N - 2);
        let t = f - i as f32;
        *v = lut[i] + (lut[i + 1] - lut[i]) * t;
    }
}

impl Prepared<'_> {
    /// Can this render use the row path?
    pub(crate) fn row_ok(&self) -> bool {
        self.depth_view.is_none() && self.spots.is_none() && self.masks.is_empty() && self.overlay.is_none() && !self.fx.has_fringe()
    }

    /// Shades the row in `rb` (colour in `rb.c`, positions in `rb.src`); the result, display
    /// values not clamped, replaces `rb.c`. `avx2`: use the AVX2 build of the same code.
    pub(crate) fn shade_row(&self, rb: &mut RowBuf, avx2: bool) {
        #[cfg(target_arch = "x86_64")]
        if avx2 {
            // SAFETY: the caller only passes true after `is_x86_feature_detected!` said so.
            return unsafe { self.shade_row_avx2(rb) };
        }
        let _ = avx2;
        self.shade_row_body(rb)
    }

    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx2,fma")]
    unsafe fn shade_row_avx2(&self, rb: &mut RowBuf) {
        self.shade_row_body(rb)
    }

    #[inline(always)]
    fn shade_row_body(&self, rb: &mut RowBuf) {
        self.fx.detail_row(rb);
        self.local_row(rb);
        let n = rb.n;
        for k in 0..3 {
            let w = self.wb[k];
            for v in &mut rb.c[k][..n] {
                *v *= w;
            }
        }
        self.fx.calibrate_row(rb);
        for k in 0..3 {
            lut_row(&self.luts[k], &mut rb.c[k][..n]);
        }
        self.finish_row(rb);
    }

    /// Dehaze, Texture, Clarity and Highlights / Shadows for a row (see `Prepared::local`).
    #[inline(always)]
    fn local_row(&self, rb: &mut RowBuf) {
        let n = rb.n;
        let tone_on = self.tone.on() && self.coarse.is_some();
        let haze = self.haze.filter(|_| self.dehaze != 0.0);
        let fine = self.fine.filter(|_| self.texture != 0.0);
        let coarse_gain = self.coarse.filter(|_| self.clarity != 0.0);
        if !(tone_on || haze.is_some() || fine.is_some() || coarse_gain.is_some()) {
            return;
        }
        let [cr, cg, cb] = &mut rb.c;
        let (cr, cg, cb) = (&mut cr[..n], &mut cg[..n], &mut cb[..n]);
        let [lum, coarse, tmp, fb, ..] = &mut rb.t;
        let (lum, coarse, tmp, fb) = (&mut lum[..n], &mut coarse[..n], &mut tmp[..n], &mut fb[..n]);
        let (fx, fy) = (&rb.src.fx[..n], &rb.src.fy[..n]);
        // Brightness (log2) of the pixel as it arrives; Texture and Clarity measure from it.
        for i in 0..n {
            lum[i] = fastmath::log2((0.2126 * cr[i] + 0.7152 * cg[i] + 0.0722 * cb[i]).max(1e-5));
        }
        if let (true, Some(c)) = (tone_on || coarse_gain.is_some(), self.coarse) {
            grid_row(c, fx, fy, coarse);
        }
        if tone_on {
            let t = self.tone;
            let kh = t.hl * if t.hl < 0.0 { 1.7 } else { 0.9 };
            let ks = t.sh * if t.sh > 0.0 { 1.9 } else { 1.2 };
            for i in 0..n {
                let around = 0.65 * coarse[i] + 0.35 * lum[i];
                // Stops above middle grey, after exposure.
                let s = around + t.expo + 2.47;
                let hw = smooth(-0.5, 2.2, s);
                let sw = 1.0 - smooth(-4.5, -0.3, s);
                let g = fastmath::exp2(kh * hw + ks * sw);
                cr[i] *= g;
                cg[i] *= g;
                cb[i] *= g;
            }
        }
        if let Some(hz) = haze {
            let dehaze = self.dehaze;
            if dehaze > 0.0 {
                grid_row(&hz.dark, fx, fy, tmp);
                let k = 1.0 + 0.3 * dehaze;
                for i in 0..n {
                    let y = 0.2126 * cr[i] + 0.7152 * cg[i] + 0.0722 * cb[i];
                    let d = (tmp[i] / hz.air).min(1.0);
                    let t = (1.0 - 0.95 * dehaze * d).max(0.25);
                    let veil = hz.air * (1.0 - t);
                    // Contrast around middle grey and colour, everywhere.
                    let g = fastmath::exp2(0.22 * dehaze * fastmath::log2(y.max(1e-5) / 0.18)).clamp(0.4, 2.5);
                    cr[i] = (((y + (cr[i] - y) * k) * g - veil) / t).max(0.0);
                    cg[i] = (((y + (cg[i] - y) * k) * g - veil) / t).max(0.0);
                    cb[i] = (((y + (cb[i] - y) * k) * g - veil) / t).max(0.0);
                }
            } else {
                let k = -dehaze * 0.4;
                let veil = hz.air * 0.35;
                for i in 0..n {
                    let y = 0.2126 * cr[i] + 0.7152 * cg[i] + 0.0722 * cb[i];
                    cr[i] = (y + (cr[i] - y) * (1.0 - 0.5 * k)) * (1.0 - k) + veil * k;
                    cg[i] = (y + (cg[i] - y) * (1.0 - 0.5 * k)) * (1.0 - k) + veil * k;
                    cb[i] = (y + (cb[i] - y) * (1.0 - 0.5 * k)) * (1.0 - k) + veil * k;
                }
            }
        }
        if fine.is_some() || coarse_gain.is_some() {
            // Texture and Clarity add up in stops (g), then multiply the colour once.
            let g = tmp;
            g.fill(0.0);
            if let Some(f) = fine {
                rb.src.gather(f, fb);
                for i in 0..n {
                    g[i] += self.texture * 0.8 * soft(lum[i] - fb[i]);
                }
            }
            if coarse_gain.is_some() {
                for i in 0..n {
                    g[i] += self.clarity * 0.6 * crate::clarity_weight(lum[i]) * soft(lum[i] - coarse[i]);
                }
            }
            for i in 0..n {
                let gain = fastmath::exp2(g[i]);
                cr[i] *= gain;
                cg[i] *= gain;
                cb[i] *= gain;
            }
        }
    }

    /// Curves, colour mixer, Point Color, grading, B&W / saturation, vignette and grain.
    #[inline(always)]
    fn finish_row(&self, rb: &mut RowBuf) {
        let n = rb.n;
        if let Some(cur) = &self.rgb_curves {
            for k in 0..3 {
                small_lut_row(&cur[k], &mut rb.c[k][..n]);
            }
        }
        if let Some(shift) = &self.hsl {
            let [cr, cg, cb] = &mut rb.c;
            for i in 0..n {
                let (h, s, v) = rgb_to_hsv([cr[i], cg[i], cb[i]]);
                if s > 0.0 {
                    let a = shift[(h as usize).min(359)];
                    // Hue ±30°, saturation ×0..2, luminance ±50%, the last two scaled by how
                    // colourful the pixel is so greys stay put.
                    let h2 = h + a[0] * 30.0;
                    let s2 = (s * (1.0 + a[1])).clamp(0.0, 1.0);
                    let v2 = (v * (1.0 + a[2] * 0.5 * s.sqrt())).clamp(0.0, 1.0);
                    let c = hsv_to_rgb(h2, s2, v2);
                    (cr[i], cg[i], cb[i]) = (c[0], c[1], c[2]);
                }
            }
        }
        if let Some(pt) = &self.point {
            let [cr, cg, cb] = &mut rb.c;
            for i in 0..n {
                let c = pt.apply([cr[i], cg[i], cb[i]]);
                (cr[i], cg[i], cb[i]) = (c[0], c[1], c[2]);
            }
        }
        self.fx.grade_row(rb);
        if self.bw {
            self.fx.grey_row(rb);
        } else if self.sat != 1.0 || self.vib != 0.0 {
            let [cr, cg, cb] = &mut rb.c;
            let (cr, cg, cb) = (&mut cr[..n], &mut cg[..n], &mut cb[..n]);
            for i in 0..n {
                let (r, g, b) = (cr[i], cg[i], cb[i]);
                let y = 0.2126 * r + 0.7152 * g + 0.0722 * b;
                let mx = r.max(g).max(b);
                let mn = r.min(g).min(b);
                let s_now = if mx > 0.0 { (mx - mn) / mx } else { 0.0 };
                // Vibrance boosts muted colours more than already-saturated ones.
                let f = self.sat * 1.0 * (1.0 + self.vib * (1.0 - s_now));
                cr[i] = y + (r - y) * f;
                cg[i] = y + (g - y) * f;
                cb[i] = y + (b - y) * f;
            }
        }
        self.fx.finish_row(rb);
    }
}

#[inline(always)]
fn smooth(a: f32, b: f32, x: f32) -> f32 {
    let t = ((x - a) / (b - a)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

#[inline(always)]
fn soft(d: f32) -> f32 {
    d / (1.0 + d.abs() * 0.9)
}
