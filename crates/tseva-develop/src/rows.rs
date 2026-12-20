//! The fast render path: whole rows at a time, one stage after another over plain arrays
//! (structure of arrays), so the compiler can use SSE / AVX2 for each stage.
//!
//! It does exactly what `Prepared::shade` does for one pixel, for the common settings. Spot
//! removal, masks, Defringe and the debug overlays stay on the per-pixel path (`Prepared::
//! row_ok` says which). The AVX2 version is the very same code compiled with AVX2 turned on
//! (chosen at run time), so every CPU gives the same pixels.

use crate::{fastmath, look, Grid, Prepared, SmallLut, LUT_MAX, LUT_SIZE};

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
    pub t: [Vec<f32>; 16],
    /// Integer scratch (table positions).
    pub ti: [Vec<u32>; 3],
}

impl RowBuf {
    pub(crate) fn new(cap: usize) -> Self {
        // A little extra: the straight-row colour noise lookup keeps one value per half pixel.
        let cap = cap + 8;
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
            t: std::array::from_fn(|_| v()),
            ti: [u(), u(), u()],
        }
    }
}

/// `out[i]` = the grid's bilinear value at (fx[i], fy[i]) (the same arithmetic as `Grid::at`).
/// Pass 1 works out table positions and weights (vectorises), pass 2 does the lookups.
#[inline(always)]
fn grid_row(g: &Grid, fx: &[f32], fy: &[f32], ti: &mut [Vec<u32>; 3], tx: &mut [f32], ty: &mut [f32], out: &mut [f32]) {
    let n = out.len();
    let (w, h) = (g.w, g.h);
    let (wf, hf, wm, hm) = (w as f32, h as f32, (w - 1) as f32, (h - 1) as f32);
    let d = &g.data[..w * h];
    let [base, dx, dyw] = ti;
    let (base, dx, dyw) = (&mut base[..n], &mut dx[..n], &mut dyw[..n]);
    let (fx, fy, tx, ty) = (&fx[..n], &fy[..n], &mut tx[..n], &mut ty[..n]);
    for i in 0..n {
        let gx = (fx[i] * wf - 0.5).clamp(0.0, wm);
        let gy = (fy[i] * hf - 0.5).clamp(0.0, hm);
        let (x0, y0) = (gx as i32 as u32, gy as i32 as u32);
        base[i] = y0 * w as u32 + x0;
        dx[i] = (x0 + 1 < w as u32) as u32;
        dyw[i] = if y0 + 1 < h as u32 { w as u32 } else { 0 };
        tx[i] = gx - x0 as f32;
        ty[i] = gy - y0 as f32;
    }
    for i in 0..n {
        let b = base[i] as usize;
        let (b1, b2) = (b + dx[i] as usize, b + dyw[i] as usize);
        let b3 = b2 + dx[i] as usize;
        let r0 = d[b] * (1.0 - tx[i]) + d[b1] * tx[i];
        let r1 = d[b2] * (1.0 - tx[i]) + d[b3] * tx[i];
        out[i] = r0 * (1.0 - ty[i]) + r1 * ty[i];
    }
}

/// `lut_at` for a row, in place (`pairs`: see `Prepared::lut_pairs`).
#[inline(always)]
fn lut_row(pairs: &[[f32; 2]], x: &mut [f32]) {
    let pairs: &[[f32; 2]; LUT_SIZE] = pairs.try_into().unwrap();
    for v in x.iter_mut() {
        let f = (v.max(0.0) / LUT_MAX).sqrt().min(1.0) * (LUT_SIZE - 1) as f32;
        let i = (f as i32 as usize).min(LUT_SIZE - 1);
        let p = pairs[i];
        *v = p[0] + p[1] * (f - i as f32);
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

/// What one row of the render is made from.
pub(crate) struct RowJob<'a> {
    pub img: &'a crate::Linear,
    pub g: &'a crate::Geometry,
    /// First output column and the output row.
    pub x0: usize,
    pub y: usize,
    /// 1 / photo size, 1 / output size.
    pub inv_w: f32,
    pub inv_h: f32,
    pub ow: f32,
    pub oh: f32,
}

impl Prepared<'_> {
    /// Can this render use the row path?
    pub(crate) fn row_ok(&self) -> bool {
        self.depth_view.is_none() && self.spots.is_none() && self.masks.is_empty() && self.overlay.is_none() && !self.fx.has_fringe()
    }

    /// Loads, shades and leaves in `rb.c` one output row (display values, not clamped).
    /// `rb.n` is the row's width. `avx2`: use the AVX2 build of the same code.
    pub(crate) fn render_row(&self, rb: &mut RowBuf, job: &RowJob, avx2: bool) {
        #[cfg(target_arch = "x86_64")]
        if avx2 {
            // SAFETY: the caller only passes true after `is_x86_feature_detected!` said so.
            return unsafe { self.render_row_avx2(rb, job) };
        }
        let _ = avx2;
        self.render_row_body(rb, job)
    }

    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx2,fma")]
    unsafe fn render_row_avx2(&self, rb: &mut RowBuf, job: &RowJob) {
        self.render_row_body(rb, job)
    }

    #[inline(always)]
    fn render_row_body(&self, rb: &mut RowBuf, job: &RowJob) {
        self.load_row(rb, job);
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
            lut_row(&self.lut_pairs[k], &mut rb.c[k][..n]);
        }
        self.finish_row(rb);
    }

    /// The row's source pixels, with their positions.
    #[inline(always)]
    fn load_row(&self, rb: &mut RowBuf, job: &RowJob) {
        let n = rb.n;
        let img = job.img;
        let (iw, ih) = (img.width as usize, img.height as usize);
        for i in 0..n {
            rb.ox[i] = ((job.x0 + i) as f32 + 0.5) * job.ow;
        }
        if !job.g.identity {
            rb.oy = (job.y as f32 + 0.5) * job.oh;
            job.g.sample_row(img, job.x0, job.y, rb);
            return;
        }
        let y = job.y.min(ih - 1);
        let start = (y * iw + job.x0) * 3;
        let src = &img.data[start..start + n * 3];
        let fy = (y as f32 + 0.5) * job.inv_h;
        rb.src.contig = Some(y * iw + job.x0);
        rb.any_outside = false;
        rb.oy = (y as f32 + 0.5) * job.oh;
        let [cr, cg, cb] = &mut rb.c;
        let (cr, cg, cb) = (&mut cr[..n], &mut cg[..n], &mut cb[..n]);
        for (i, px) in src.chunks_exact(3).enumerate() {
            (cr[i], cg[i], cb[i]) = (px[0], px[1], px[2]);
        }
        let s = &mut rb.src;
        for i in 0..n {
            let x = job.x0 + i;
            s.xi[i] = x as u32;
            s.yi[i] = y as u32;
            s.idx[i] = (y * iw + x) as u32;
            s.fx[i] = (x as f32 + 0.5) * job.inv_w;
            s.fy[i] = fy;
        }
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
        let [lum, coarse, tmp, fb, wx, wy, ..] = &mut rb.t;
        let (lum, coarse, tmp, fb) = (&mut lum[..n], &mut coarse[..n], &mut tmp[..n], &mut fb[..n]);
        let (fx, fy) = (&rb.src.fx[..n], &rb.src.fy[..n]);
        // Brightness (log2) of the pixel as it arrives; Texture and Clarity measure from it.
        for i in 0..n {
            lum[i] = fastmath::log2((0.2126 * cr[i] + 0.7152 * cg[i] + 0.0722 * cb[i]).max(1e-5));
        }
        if let (true, Some(c)) = (tone_on || coarse_gain.is_some(), self.coarse) {
            grid_row(c, fx, fy, &mut rb.ti, wx, wy, coarse);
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
                grid_row(&hz.dark, fx, fy, &mut rb.ti, wx, wy, tmp);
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
            self.hsl_row(shift, rb);
        }
        if let Some(pt) = &self.point {
            self.point_row(pt, rb);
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

    /// The colour mixer: hue, saturation and luminance shifts per colour band.
    #[inline(always)]
    fn hsl_row(&self, shift: &[[f32; 3]], rb: &mut RowBuf) {
        let n = rb.n;
        let [cr, cg, cb] = &mut rb.c;
        let (cr, cg, cb) = (&mut cr[..n], &mut cg[..n], &mut cb[..n]);
        let [h, s, v, a0, a1, a2, ..] = &mut rb.t;
        let (h, s, v, a0, a1, a2) = (&mut h[..n], &mut s[..n], &mut v[..n], &mut a0[..n], &mut a1[..n], &mut a2[..n]);
        let band = &mut rb.ti[0][..n];
        hsv_row(cr, cg, cb, h, s, v);
        for i in 0..n {
            band[i] = (h[i] as i32 as u32).min(359);
        }
        // The band's shifts: three table lookups per pixel.
        for i in 0..n {
            let a = shift[band[i] as usize];
            (a0[i], a1[i], a2[i]) = (a[0], a[1], a[2]);
        }
        for i in 0..n {
            // Hue ±30°, saturation ×0..2, luminance ±50%, the last two scaled by how
            // colourful the pixel is so greys stay put.
            let h2 = wrap_hue(h[i] + a0[i] * 30.0);
            let s2 = (s[i] * (1.0 + a1[i])).clamp(0.0, 1.0);
            let v2 = (v[i] * (1.0 + a2[i] * 0.5 * s[i].sqrt())).clamp(0.0, 1.0);
            let [r, g, b] = hsv_to_rgb_flat(h2, s2, v2);
            let colourful = s[i] > 0.0;
            cr[i] = if colourful { r } else { cr[i] };
            cg[i] = if colourful { g } else { cg[i] };
            cb[i] = if colourful { b } else { cb[i] };
        }
    }

    /// Point Color: moves only the colours close to the picked one.
    #[inline(always)]
    fn point_row(&self, pt: &look::PointColor, rb: &mut RowBuf) {
        let n = rb.n;
        let [cr, cg, cb] = &mut rb.c;
        let (cr, cg, cb) = (&mut cr[..n], &mut cg[..n], &mut cb[..n]);
        let [h, s, v, w, ..] = &mut rb.t;
        let (h, s, v, w) = (&mut h[..n], &mut s[..n], &mut v[..n], &mut w[..n]);
        hsv_row(cr, cg, cb, h, s, v);
        for i in 0..n {
            w[i] = pt.weight(h[i], s[i], v[i]);
        }
        // Few pixels are close to the picked colour: only those get the (slow) full treatment.
        for i in 0..n {
            if w[i] > 0.0 {
                let c = pt.shift(h[i], s[i], v[i], w[i]);
                (cr[i], cg[i], cb[i]) = (c[0], c[1], c[2]);
            }
        }
    }
}

/// [`crate::rgb_to_hsv`] for a row, without branches (hue in degrees).
#[inline(always)]
fn hsv_row(cr: &[f32], cg: &[f32], cb: &[f32], h: &mut [f32], s: &mut [f32], v: &mut [f32]) {
    let n = h.len();
    for i in 0..n {
        let (r, g, b) = (cr[i], cg[i], cb[i]);
        let mx = r.max(g).max(b);
        let mn = r.min(g).min(b);
        let d = mx - mn;
        let (num, off) = if mx == r { (g - b, 0.0) } else if mx == g { (b - r, 2.0) } else { (r - g, 4.0) };
        let q = num / d;
        let q = if mx == r && q < 0.0 { q + 6.0 } else { q };
        let grey = d <= 1e-6 || mx <= 0.0;
        h[i] = if grey { 0.0 } else { (q + off) * 60.0 };
        s[i] = if grey { 0.0 } else { d / mx };
        v[i] = mx;
    }
}

/// A hue in [-360, 720) brought into 0..360.
#[inline(always)]
fn wrap_hue(h: f32) -> f32 {
    let h = if h < 0.0 { h + 360.0 } else { h };
    if h >= 360.0 { h - 360.0 } else { h }
}

/// [`crate::hsv_to_rgb`] without branches (hue 0..360 in degrees).
#[inline(always)]
fn hsv_to_rgb_flat(h: f32, s: f32, v: f32) -> [f32; 3] {
    let hh = h / 60.0;
    let c = v * s;
    let ch = |n: f32| {
        let k = n + hh;
        let k = if k >= 6.0 { k - 6.0 } else { k };
        v - c * (k.min(4.0 - k).min(1.0)).max(0.0)
    };
    [ch(5.0), ch(3.0), ch(1.0)]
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

#[cfg(test)]
mod tests {
    use crate::{render_f32, Linear, Params, RenderPath, FORCE_PATH};

    /// A smooth, colourful test photo with a few strong edges.
    fn scene(w: u32, h: u32) -> Linear {
        let mut data = Vec::with_capacity((w * h * 3) as usize);
        for y in 0..h {
            for x in 0..w {
                let (u, v) = (x as f32 / w as f32, y as f32 / h as f32);
                let edge = if (u - 0.5).abs() < 0.12 && v > 0.3 { 0.6 } else { 0.0 };
                data.extend([0.02 + 1.4 * u * u + edge, 0.03 + 0.9 * v + 0.2 * (u * 9.0).sin().abs(), 0.01 + 0.5 * (1.0 - u) * v + 0.3 * edge]);
            }
        }
        Linear::new(w, h, data, crate::CameraLook::model())
    }

    fn cases() -> Vec<(&'static str, Params)> {
        let mut tone = Params { exposure: 0.3, contrast: 20.0, highlights: -40.0, shadows: 30.0, vibrance: 15.0, whites: 10.0, blacks: -8.0, ..Default::default() };
        tone.hsl[4] = [10.0, -20.0, 5.0];
        tone.hsl[0] = [-30.0, 25.0, -10.0];
        let mut point = tone.clone();
        for (n, v) in [("pt.hue", 50.0), ("pt.sat", 70.0), ("pt.val", 80.0), ("pt.dhue", 20.0)] {
            *point.look.get_mut(n).unwrap() = v;
        }
        let mut look = tone.clone();
        for (n, v) in [("cg.sh.hue", 220.0), ("cg.sh.sat", 40.0), ("cg.hi.hue", 40.0), ("cg.hi.sat", 30.0), ("cg.hi.lum", 10.0), ("vig.amount", -30.0), ("grain.amount", 30.0), ("cal.shadow_tint", 20.0), ("cal.red.hue", 20.0), ("sharp.masking", 20.0), ("nr.lum", 30.0)] {
            *look.look.get_mut(n).unwrap() = v;
        }
        let mut curves = Params::default();
        curves.curve.set_points(&[[0.0, 0.05], [0.3, 0.25], [0.7, 0.8], [1.0, 1.0]]);
        curves.curve_g.set_points(&[[0.0, 0.0], [0.5, 0.6], [1.0, 1.0]]);
        vec![
            ("default", Params::default()),
            ("tone+hsl", tone.clone()),
            ("local", Params { texture: 25.0, clarity: 30.0, dehaze: 20.0, ..tone.clone() }),
            ("less haze", Params { texture: -25.0, clarity: -30.0, dehaze: -20.0, ..Params::default() }),
            ("straighten", Params { angle: 3.0, ..tone.clone() }),
            ("turned+flipped", Params { rot90: 1.0, flip_h: 1.0, angle: -2.0, crop_l: 0.1, ..Params::default() }),
            ("lens", Params { lens_distortion: 20.0, lens_vignette: 30.0, ca_red: 20.0, ca_blue: -15.0, ..tone.clone() }),
            ("point colour", point),
            ("look", look),
            ("b&w", Params { bw: 1.0, ..tone }),
            ("curves", curves),
        ]
    }

    fn run(img: &Linear, p: &Params, path: RenderPath) -> Vec<f32> {
        FORCE_PATH.with(|f| f.set(Some(path)));
        let (w, h) = crate::output_size(img, p);
        let mut out = vec![0f32; (w * h * 3) as usize];
        render_f32(img, p, &mut out);
        FORCE_PATH.with(|f| f.set(None));
        out
    }

    /// The row path agrees with the per-pixel one (to a fraction of an 8-bit level), and the
    /// AVX2 build of it agrees with the plain build bit for bit.
    #[test]
    fn row_path_matches_the_pixel_path() {
        let img = scene(173, 119);
        let have_avx2 = cfg!(target_arch = "x86_64") && std::is_x86_feature_detected!("avx2") && std::is_x86_feature_detected!("fma");
        for (name, p) in cases() {
            let scalar = run(&img, &p, RenderPath::Scalar);
            let rows = run(&img, &p, RenderPath::Rows);
            assert_eq!(scalar.len(), rows.len());
            let worst = scalar.iter().zip(&rows).map(|(a, b)| (a - b).abs()).fold(0f32, f32::max);
            // 0.5 / 255 in display units, ignoring the few pixels at hard edges where a
            // tiny shift in position moves the value (lens / straighten cases).
            let big = scalar.iter().zip(&rows).filter(|(a, b)| (*a - *b).abs() > 0.5 / 255.0).count();
            assert!(big * 1000 <= scalar.len(), "{name}: {big} of {} values differ by more than half a level (worst {worst})", scalar.len());
            if have_avx2 {
                let fast = run(&img, &p, RenderPath::Avx2);
                assert!(rows == fast, "{name}: AVX2 and plain builds differ");
            }
        }
    }
}
