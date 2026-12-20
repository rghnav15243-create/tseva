//! Geometry: 90° turns and flip, lens corrections (distortion, chromatic aberration,
//! vignetting), Transform (perspective, scale, aspect, offset), Straighten and Crop.
//!
//! Rendering works backwards: for every output pixel we find where it comes from in the
//! source and sample it (bilinear). All settings are resolution-independent, so the
//! editing preview, the zoomed view and the export agree exactly.
//!
//! Coordinates: "canvas" = the photo after 90° turns (same size as the source, or swapped).
//! Points are centred and divided by the half-diagonal, so corners are at radius 1.

use crate::{fastmath, lens::{knot, LensProfile}, rows::RowBuf, Linear, Params};
use std::sync::Arc;

#[derive(Clone, Debug)]
pub struct Geometry {
    sw: f32,
    sh: f32,
    cw: f32,
    ch: f32,
    rn: f32,
    rot: u8,
    flip: bool,
    cos: f32,
    sin: f32,
    persp: [f32; 2],
    scale: f32,
    aspect: f32,
    offset: [f32; 2],
    k1: f32,
    /// Radial scale per channel (lateral chromatic aberration).
    ca: [f32; 3],
    has_ca: bool,
    vig: f32,
    vig_m0: f32,
    /// The lens's own profile from the RAW file, when enabled.
    prof: Option<Arc<LensProfile>>,
    /// Effective crop insets (left, top, right, bottom) as fractions of the canvas.
    pub crop: [f32; 4],
    pub out_w: u32,
    pub out_h: u32,
    pub identity: bool,
}

impl Geometry {
    pub fn new(w: u32, h: u32, p: &Params) -> Self {
        Self::with_crop(w, h, p, p.no_constrain < 0.5, None)
    }

    /// Geometry for this photo, with its embedded lens profile when enabled.
    pub fn of(img: &Linear, p: &Params) -> Self {
        Self::with_crop(img.width, img.height, p, p.no_constrain < 0.5, Self::profile(img, p))
    }

    /// The whole canvas for this photo, uncropped (for the crop tool).
    pub fn canvas_of(img: &Linear, p: &Params) -> Self {
        let q = Params { crop_l: 0.0, crop_t: 0.0, crop_r: 0.0, crop_b: 0.0, masks: Vec::new(), ..p.clone() };
        Self::with_crop(img.width, img.height, &q, false, Self::profile(img, p))
    }

    fn profile(img: &Linear, p: &Params) -> Option<Arc<LensProfile>> {
        if p.lens_profile >= 0.5 { img.lens.clone() } else { None }
    }

    /// The whole turned + straightened canvas, uncropped (for the crop tool).
    pub fn canvas(w: u32, h: u32, p: &Params) -> Self {
        let q = Params { crop_l: 0.0, crop_t: 0.0, crop_r: 0.0, crop_b: 0.0, masks: Vec::new(), ..p.clone() };
        Self::with_crop(w, h, &q, false, None)
    }

    fn with_crop(w: u32, h: u32, p: &Params, constrain: bool, prof: Option<Arc<LensProfile>>) -> Self {
        let rot = (p.rot90.round() as i32).rem_euclid(4) as u8;
        let (sw, sh) = (w as f32, h as f32);
        let (cw, ch) = if rot % 2 == 1 { (sh, sw) } else { (sw, sh) };
        let a = p.angle.to_radians();
        let ca = [1.0 + p.ca_red * 0.00025, 1.0, 1.0 + p.ca_blue * 0.00025];
        let mut g = Self {
            sw,
            sh,
            cw,
            ch,
            rn: 0.5 * (sw * sw + sh * sh).sqrt(),
            rot,
            flip: p.flip_h >= 0.5,
            cos: a.cos(),
            sin: a.sin(),
            // Vertical: negative widens the top (fixes buildings leaning back).
            persp: [p.tr_horizontal / 100.0 * 0.45, p.tr_vertical / 100.0 * 0.45],
            scale: 1.0 + p.tr_scale / 100.0,
            aspect: 2f32.powf(p.tr_aspect / 100.0 * 0.5),
            offset: [p.tr_x / 100.0 * 0.3, p.tr_y / 100.0 * 0.3],
            k1: -p.lens_distortion / 100.0 * 0.25,
            ca,
            has_ca: ca != [1.0; 3] || prof.as_ref().is_some_and(|l| !l.ca_r.is_empty()),
            vig: p.lens_vignette / 100.0,
            vig_m0: (0.45 - 0.35 * p.lens_vig_mid / 100.0).clamp(0.02, 0.9),
            prof,
            crop: [p.crop_l, p.crop_t, p.crop_r, p.crop_b].map(|v| v.clamp(0.0, 0.95)),
            out_w: w,
            out_h: h,
            identity: false,
        };
        let warped = p.angle != 0.0 || g.persp != [0.0; 2] || g.scale != 1.0 || g.aspect != 1.0 || g.offset != [0.0; 2] || g.k1 != 0.0 || g.has_ca || g.prof.is_some();
        if constrain && warped {
            g.constrain();
        }
        let [l, t, r, b] = g.crop;
        g.out_w = ((cw * (1.0 - l - r)).round() as u32).max(1);
        g.out_h = ((ch * (1.0 - t - b)).round() as u32).max(1);
        g.identity = !warped && rot == 0 && !g.flip && g.crop == [0.0; 4] && g.vig == 0.0 && g.prof.is_none();
        g
    }

    /// Shrinks the crop about its centre until every edge point comes from inside the photo
    /// (no empty corners after straightening, perspective or distortion).
    fn constrain(&mut self) {
        let base = self.crop;
        let fits = |g: &Self, k: f32| {
            let [l, t, r, b] = base;
            let (cx, cy) = ((l + 1.0 - r) / 2.0, (t + 1.0 - b) / 2.0);
            let (hw, hh) = ((1.0 - l - r) / 2.0 * k, (1.0 - t - b) / 2.0 * k);
            (0..=16).all(|i| {
                let s = i as f32 / 16.0;
                [(cx - hw + 2.0 * hw * s, cy - hh), (cx - hw + 2.0 * hw * s, cy + hh), (cx - hw, cy - hh + 2.0 * hh * s), (cx + hw, cy - hh + 2.0 * hh * s)]
                    .iter()
                    .all(|&(fx, fy)| {
                        let (x, y) = g.source_xy(g.canvas_point(fx, fy), 1);
                        (-0.5..=g.sw - 0.5).contains(&x) && (-0.5..=g.sh - 0.5).contains(&y)
                    })
            })
        };
        if fits(self, 1.0) {
            return;
        }
        let (mut lo, mut hi) = (0.05f32, 1.0f32);
        for _ in 0..18 {
            let mid = (lo + hi) / 2.0;
            if fits(self, mid) { lo = mid } else { hi = mid }
        }
        let [l, t, r, b] = base;
        let (cx, cy) = ((l + 1.0 - r) / 2.0, (t + 1.0 - b) / 2.0);
        let (hw, hh) = ((1.0 - l - r) / 2.0 * lo, (1.0 - t - b) / 2.0 * lo);
        self.crop = [cx - hw, cy - hh, 1.0 - (cx + hw), 1.0 - (cy + hh)];
    }

    /// Canvas fraction (0..1) → centred, normalised point.
    #[inline]
    fn canvas_point(&self, fx: f32, fy: f32) -> [f32; 2] {
        [(fx - 0.5) * self.cw / self.rn, (fy - 0.5) * self.ch / self.rn]
    }

    /// Undo straighten and Transform: canvas point → lens-corrected point.
    #[inline]
    fn unview(&self, c: [f32; 2]) -> [f32; 2] {
        let (x, y) = (c[0] * self.cos - c[1] * self.sin, c[0] * self.sin + c[1] * self.cos);
        let (x, y) = ((x - self.offset[0]) / self.scale, (y - self.offset[1]) / self.scale);
        let (x, y) = (x / self.aspect, y * self.aspect);
        let w = 1.0 + self.persp[0] * x + self.persp[1] * y;
        let w = if w.abs() < 0.05 { 0.05 } else { w };
        [x / w, y / w]
    }

    /// Lens-corrected point → source pixel position, for channel `k`.
    #[inline]
    fn source_from(&self, q: [f32; 2], k: usize) -> (f32, f32) {
        let r2 = q[0] * q[0] + q[1] * q[1];
        let mut f = (1.0 + self.k1 * r2) * self.ca[k];
        if let Some(l) = &self.prof {
            let r = r2.sqrt();
            f *= knot(&l.dist, r)
                * match k {
                    0 if !l.ca_r.is_empty() => knot(&l.ca_r, r),
                    2 if !l.ca_b.is_empty() => knot(&l.ca_b, r),
                    _ => 1.0,
                };
        }
        let (mut x, mut y) = (q[0] * f, q[1] * f);
        if self.flip {
            x = -x;
        }
        for _ in 0..self.rot {
            (x, y) = (y, -x);
        }
        (x * self.rn + self.sw / 2.0 - 0.5, y * self.rn + self.sh / 2.0 - 0.5)
    }

    #[inline]
    fn source_xy(&self, c: [f32; 2], k: usize) -> (f32, f32) {
        self.source_from(self.unview(c), k)
    }

    /// Output pixel → canvas fraction.
    #[inline]
    pub fn out_to_canvas(&self, ox: f32, oy: f32) -> (f32, f32) {
        let [l, t, r, b] = self.crop;
        (l + ox / self.out_w as f32 * (1.0 - l - r), t + oy / self.out_h as f32 * (1.0 - t - b))
    }

    /// Output fraction (0..1) → source fraction (0..1), for sampling under the mouse.
    pub fn out_frac_to_source(&self, fx: f32, fy: f32) -> (f32, f32) {
        let (cx, cy) = self.out_to_canvas(fx * self.out_w as f32, fy * self.out_h as f32);
        let (x, y) = self.source_xy(self.canvas_point(cx, cy), 1);
        ((x + 0.5) / self.sw, (y + 0.5) / self.sh)
    }

    /// Source fraction → output fraction: the inverse of `out_frac_to_source`, by a few Newton
    /// steps (exact for crops, turns and rotation; converges fast with lens distortion).
    pub fn source_to_out_frac(&self, sx: f32, sy: f32) -> (f32, f32) {
        if self.identity {
            return (sx, sy);
        }
        let (mut x, mut y) = (0.5f32, 0.5f32);
        const H: f32 = 1e-3;
        for _ in 0..8 {
            let (fx, fy) = self.out_frac_to_source(x, y);
            let (ex, ey) = (fx - sx, fy - sy);
            if ex.abs() < 1e-5 && ey.abs() < 1e-5 {
                break;
            }
            let (ax, ay) = self.out_frac_to_source(x + H, y);
            let (bx, by) = self.out_frac_to_source(x, y + H);
            let (j00, j10, j01, j11) = ((ax - fx) / H, (ay - fy) / H, (bx - fx) / H, (by - fy) / H);
            let det = j00 * j11 - j01 * j10;
            if det.abs() < 1e-9 {
                break;
            }
            x -= (j11 * ex - j01 * ey) / det;
            y -= (-j10 * ex + j00 * ey) / det;
        }
        (x, y)
    }

    /// The source position (in pixels) of lens-corrected points, for colour channel `k`: one
    /// pass over a row (see `sample_row`). `scale`: the lens profile's distortion at each
    /// point's radius, and `ca`: its chromatic aberration for this channel (when it has any).
    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    fn source_row(&self, k: usize, qx: &[f32], qy: &[f32], r2: &[f32], scale: &[f32], ca: Option<&[f32]>, sx: &mut [f32], sy: &mut [f32]) {
        let n = sx.len();
        for i in 0..n {
            let mut f = (1.0 + self.k1 * r2[i]) * self.ca[k];
            if self.prof.is_some() {
                f *= scale[i] * ca.map_or(1.0, |c| c[i]);
            }
            let (mut x, mut y) = (qx[i] * f, qy[i] * f);
            if self.flip {
                x = -x;
            }
            // Quarter turns: (x, y) -> (y, -x), `rot` times.
            (x, y) = match self.rot {
                0 => (x, y),
                1 => (y, -x),
                2 => (-x, -y),
                _ => (-y, x),
            };
            sx[i] = x * self.rn + self.sw / 2.0 - 0.5;
            sy[i] = y * self.rn + self.sh / 2.0 - 0.5;
        }
    }

    /// [`Geometry::sample`] for the `rb.n` pixels of output row `oy` starting at column `x0`:
    /// fills the colour, the source positions and the "outside the photo" flags of `rb`.
    /// Works in passes over the whole row (the arithmetic ones vectorise).
    #[inline(always)]
    pub(crate) fn sample_row(&self, img: &Linear, x0: usize, oy: usize, rb: &mut RowBuf) {
        let n = rb.n;
        let [l, t, r, b] = self.crop;
        let (out_w, out_h) = (self.out_w as f32, self.out_h as f32);
        let cy = t + (oy as f32 + 0.5) / out_h * (1.0 - t - b);
        let py = (cy - 0.5) * self.ch / self.rn;
        let [qx, qy, r2, sx0, sy0, sx1, sy1, sx2, sy2, gain, rr, fd, cr_, cb_, tf, ta, ..] = &mut rb.t;
        let (qx, qy, r2, gain) = (&mut qx[..n], &mut qy[..n], &mut r2[..n], &mut gain[..n]);
        let (rr, fd, cr_, cb_) = (&mut rr[..n], &mut fd[..n], &mut cr_[..n], &mut cb_[..n]);
        let (sx0, sy0, sx1, sy1, sx2, sy2) = (&mut sx0[..n], &mut sy0[..n], &mut sx1[..n], &mut sy1[..n], &mut sx2[..n], &mut sy2[..n]);
        // Output pixel -> canvas -> undo straighten and Transform (see `unview`).
        for i in 0..n {
            let cx = l + ((x0 + i) as f32 + 0.5) / out_w * (1.0 - l - r);
            let (px, py) = ((cx - 0.5) * self.cw / self.rn, py);
            let (x, y) = (px * self.cos - py * self.sin, px * self.sin + py * self.cos);
            let (x, y) = ((x - self.offset[0]) / self.scale, (y - self.offset[1]) / self.scale);
            let (x, y) = (x / self.aspect, y * self.aspect);
            let w = 1.0 + self.persp[0] * x + self.persp[1] * y;
            let w = if w.abs() < 0.05 { 0.05 } else { w };
            (qx[i], qy[i]) = (x / w, y / w);
            r2[i] = qx[i] * qx[i] + qy[i] * qy[i];
        }
        // The lens profile's tables, once for the row.
        let (mut ca_r, mut ca_b) = (None, None);
        if let Some(l) = &self.prof {
            for i in 0..n {
                rr[i] = r2[i].sqrt();
            }
            let mut sc = KnotScratch { pos: &mut rb.ti[1][..n], frac: &mut tf[..n], a: &mut ta[..n] };
            knot_row(&l.dist, rr, fd, &mut sc);
            if !l.ca_r.is_empty() {
                knot_row(&l.ca_r, rr, cr_, &mut sc);
                ca_r = Some(&*cr_);
            }
            if !l.ca_b.is_empty() {
                knot_row(&l.ca_b, rr, cb_, &mut sc);
                ca_b = Some(&*cb_);
            }
        }
        self.source_row(1, qx, qy, r2, fd, None, sx1, sy1);
        if self.has_ca {
            self.source_row(0, qx, qy, r2, fd, ca_r, sx0, sy0);
            self.source_row(2, qx, qy, r2, fd, ca_b, sx2, sy2);
        }
        let (iw, ih) = (img.width as usize, img.height as usize);
        let d = &img.data;
        let cl = |v: f32, m: f32| v.clamp(0.0, m - 1.0) as usize;
        let outside = &mut rb.outside[..n];
        outside.fill(false);
        if self.has_ca {
            // Each colour channel at its own position.
            for (k, (sx, sy)) in [(&*sx0, &*sy0), (&*sx1, &*sy1), (&*sx2, &*sy2)].into_iter().enumerate() {
                let col = &mut rb.c[k][..n];
                for i in 0..n {
                    let (x, y) = (sx[i], sy[i]);
                    let (xf, yf) = (floor_f(x), floor_f(y));
                    if xf < -1.0 || yf < -1.0 || xf >= self.sw || yf >= self.sh {
                        outside[i] = true;
                        continue;
                    }
                    let (tx, ty) = (x - xf, y - yf);
                    let (xa, xb, ya, yb) = (cl(xf, self.sw), cl(xf + 1.0, self.sw), cl(yf, self.sh), cl(yf + 1.0, self.sh));
                    let a = d[(ya * iw + xa) * 3 + k] * (1.0 - tx) + d[(ya * iw + xb) * 3 + k] * tx;
                    let c = d[(yb * iw + xa) * 3 + k] * (1.0 - tx) + d[(yb * iw + xb) * 3 + k] * tx;
                    col[i] = a * (1.0 - ty) + c * ty;
                }
            }
        } else {
            let [cr, cg, cb] = &mut rb.c;
            let (cr, cg, cb) = (&mut cr[..n], &mut cg[..n], &mut cb[..n]);
            for i in 0..n {
                let (x, y) = (sx1[i], sy1[i]);
                let (xf, yf) = (floor_f(x), floor_f(y));
                if xf < -1.0 || yf < -1.0 || xf >= self.sw || yf >= self.sh {
                    outside[i] = true;
                    continue;
                }
                let (tx, ty) = (x - xf, y - yf);
                let (xa, xb, ya, yb) = (cl(xf, self.sw), cl(xf + 1.0, self.sw), cl(yf, self.sh), cl(yf + 1.0, self.sh));
                // The four neighbours, three channels each.
                let (p00, p01, p10, p11) = (&d[(ya * iw + xa) * 3..][..3], &d[(ya * iw + xb) * 3..][..3], &d[(yb * iw + xa) * 3..][..3], &d[(yb * iw + xb) * 3..][..3]);
                let lerp = |k: usize| (p00[k] * (1.0 - tx) + p01[k] * tx) * (1.0 - ty) + (p10[k] * (1.0 - tx) + p11[k] * tx) * ty;
                (cr[i], cg[i], cb[i]) = (lerp(0), lerp(1), lerp(2));
            }
        }
        let mut any_outside = false;
        for i in 0..n {
            if outside[i] {
                (rb.c[0][i], rb.c[1][i], rb.c[2][i]) = (0.0, 0.0, 0.0);
                (sx1[i], sy1[i]) = (0.5, 0.5);
                any_outside = true;
            }
        }
        rb.any_outside = any_outside;
        if self.vig != 0.0 || self.prof.as_ref().is_some_and(|l| !l.vig.is_empty()) {
            // Lens vignetting: brighten (or darken) towards the corners of the original frame.
            // (`rr` and `fd` hold the radius and the profile's distortion when there is a profile.)
            if self.prof.is_none() {
                for i in 0..n {
                    rr[i] = r2[i].sqrt();
                }
            }
            for i in 0..n {
                let f = ((rr[i] - self.vig_m0) / (1.0 - self.vig_m0)).clamp(0.0, 1.0);
                gain[i] = fastmath::exp2(self.vig * 1.5 * f * f);
            }
            if let Some(l) = self.prof.as_ref().filter(|l| !l.vig.is_empty()) {
                for i in 0..n {
                    cr_[i] = rr[i] * fd[i];
                }
                let mut sc = KnotScratch { pos: &mut rb.ti[1][..n], frac: &mut tf[..n], a: &mut ta[..n] };
                knot_row(&l.vig, cr_, cb_, &mut sc);
                for i in 0..n {
                    gain[i] *= cb_[i];
                }
            }
            for k in 0..3 {
                for (v, g) in rb.c[k][..n].iter_mut().zip(gain.iter()) {
                    *v *= g;
                }
            }
        }
        // Where each pixel sits in the source (for the local effects and the maps).
        let (inv_w, inv_h) = (1.0 / iw as f32, 1.0 / ih as f32);
        let (xm, ym) = ((iw - 1) as f32, (ih - 1) as f32);
        for i in 0..n {
            let (x, y) = (sx1[i], sy1[i]);
            // Nearest source pixel (x, y are not negative once clamped, so +0.5 and truncate rounds).
            let (xi, yi) = ((x.clamp(0.0, xm) + 0.5) as u32 as usize, (y.clamp(0.0, ym) + 0.5) as u32 as usize);
            let (xi, yi) = (xi.min(iw - 1), yi.min(ih - 1));
            rb.src.xi[i] = xi as u32;
            rb.src.yi[i] = yi as u32;
            rb.src.idx[i] = (yi * iw + xi) as u32;
            rb.src.fx[i] = (x + 0.5) * inv_w;
            rb.src.fy[i] = (y + 0.5) * inv_h;
        }
        rb.src.contig = None;
    }

    /// Samples the source for output pixel (ox, oy): linear colour, the main source position
    /// (for local effects), or None outside the photo.
    #[inline]
    pub(crate) fn sample(&self, img: &Linear, ox: usize, oy: usize) -> Option<([f32; 3], f32, f32)> {
        let (cx, cy) = self.out_to_canvas(ox as f32 + 0.5, oy as f32 + 0.5);
        let q = self.unview(self.canvas_point(cx, cy));
        let (x, y) = self.source_from(q, 1);
        let mut px = [0f32; 3];
        if self.has_ca {
            for k in 0..3 {
                let (xk, yk) = if k == 1 { (x, y) } else { self.source_from(q, k) };
                px[k] = bilinear(img, xk, yk, k)?;
            }
        } else {
            let w = img.width as usize;
            let (x0, y0) = (x.floor(), y.floor());
            if x0 < -1.0 || y0 < -1.0 || x0 >= self.sw || y0 >= self.sh {
                return None;
            }
            let (tx, ty) = (x - x0, y - y0);
            let cl = |v: f32, m: f32| v.clamp(0.0, m - 1.0) as usize;
            let (xa, xb, ya, yb) = (cl(x0, self.sw), cl(x0 + 1.0, self.sw), cl(y0, self.sh), cl(y0 + 1.0, self.sh));
            let d = &img.data;
            for k in 0..3 {
                let a = d[(ya * w + xa) * 3 + k] * (1.0 - tx) + d[(ya * w + xb) * 3 + k] * tx;
                let b = d[(yb * w + xa) * 3 + k] * (1.0 - tx) + d[(yb * w + xb) * 3 + k] * tx;
                px[k] = a * (1.0 - ty) + b * ty;
            }
        }
        if self.vig != 0.0 || self.prof.as_ref().is_some_and(|l| !l.vig.is_empty()) {
            // Lens vignetting: brighten (or darken) towards the corners of the original frame.
            let r = (q[0] * q[0] + q[1] * q[1]).sqrt();
            let f = ((r - self.vig_m0) / (1.0 - self.vig_m0)).clamp(0.0, 1.0);
            let mut gain = fastmath::exp2(self.vig * 1.5 * f * f);
            if let Some(l) = &self.prof {
                if !l.vig.is_empty() {
                    gain *= knot(&l.vig, r * knot(&l.dist, r));
                }
            }
            for v in &mut px {
                *v *= gain;
            }
        }
        Some((px, x, y))
    }
}

/// Scratch for [`knot_row`].
struct KnotScratch<'a> {
    pos: &'a mut [u32],
    frac: &'a mut [f32],
    a: &'a mut [f32],
}

/// [`knot`] for a whole row of radii. Three passes, so the arithmetic runs on whole vectors
/// and only the table lookups are scalar.
#[inline(always)]
fn knot_row(v: &[f32], r: &[f32], out: &mut [f32], s: &mut KnotScratch) {
    let n = out.len();
    match v.len() {
        0 => out.fill(1.0),
        1 => out.fill(v[0]),
        m => {
            let top = (m - 1) as f32;
            for i in 0..n {
                let t = (r[i].max(0.0) * top).min(top);
                let p = (t as i32 as u32).min(m as u32 - 2);
                s.pos[i] = p;
                s.frac[i] = t - p as f32;
            }
            for i in 0..n {
                let p = s.pos[i] as usize;
                (s.a[i], out[i]) = (v[p], v[p + 1]);
            }
            for i in 0..n {
                out[i] = s.a[i] * (1.0 - s.frac[i]) + out[i] * s.frac[i];
            }
        }
    }
}

/// floor(x) for the sizes of photos, without a library call.
#[inline(always)]
fn floor_f(x: f32) -> f32 {
    let t = x as i32 as f32;
    if t > x { t - 1.0 } else { t }
}

#[inline(always)]
fn bilinear(img: &Linear, x: f32, y: f32, k: usize) -> Option<f32> {
    let (w, h) = (img.width as f32, img.height as f32);
    let (x0, y0) = (x.floor(), y.floor());
    if x0 < -1.0 || y0 < -1.0 || x0 >= w || y0 >= h {
        return None;
    }
    let (tx, ty) = (x - x0, y - y0);
    let cl = |v: f32, m: f32| v.clamp(0.0, m - 1.0) as usize;
    let iw = img.width as usize;
    let (xa, xb, ya, yb) = (cl(x0, w), cl(x0 + 1.0, w), cl(y0, h), cl(y0 + 1.0, h));
    let d = &img.data;
    let a = d[(ya * iw + xa) * 3 + k] * (1.0 - tx) + d[(ya * iw + xb) * 3 + k] * tx;
    let b = d[(yb * iw + xa) * 3 + k] * (1.0 - tx) + d[(yb * iw + xb) * 3 + k] * tx;
    Some(a * (1.0 - ty) + b * ty)
}

/// Upright: what to straighten. Level = horizon only (rotation); Vertical = rotation and
/// converging verticals; Full = rotation, vertical and horizontal perspective; Auto = Full
/// held back to a natural-looking amount.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Upright {
    Auto,
    Level,
    Vertical,
    Full,
}

/// Upright: the Angle, Vertical and Horizontal settings that make the photo's straight lines
/// level and plumb, or None when there aren't enough clear lines.
pub fn upright(img: &Linear, p: &Params, mode: Upright) -> Option<(f32, f32, f32)> {
    use rayon::prelude::*;
    let step = (img.width.max(img.height) / 1000).max(1) as usize;
    let (w, h) = (img.width as usize / step, img.height as usize / step);
    if w < 32 || h < 32 {
        return None;
    }
    let iw = img.width as usize;
    let g: Vec<f32> = (0..w * h)
        .into_par_iter()
        .map(|i| {
            let (x, y) = ((i % w) * step, (i / w) * step);
            let j = (y * iw + x) * 3;
            (0.2126 * img.data[j] + 0.7152 * img.data[j + 1] + 0.0722 * img.data[j + 2]).max(0.0).powf(1.0 / 2.2)
        })
        .collect();
    // Gradients, then the structure tensor over a 7×7 window: straight edges are strong and
    // point the same way all along (coherent); leaves and grass are not.
    let mut gxx = vec![0f32; w * h];
    let mut gyy = vec![0f32; w * h];
    let mut gxy = vec![0f32; w * h];
    let mut grad = vec![(0f32, 0f32); w * h];
    for y in 1..h - 1 {
        for x in 1..w - 1 {
            let a = |dx: isize, dy: isize| g[(y as isize + dy) as usize * w + (x as isize + dx) as usize];
            let gx = a(1, -1) + 2.0 * a(1, 0) + a(1, 1) - a(-1, -1) - 2.0 * a(-1, 0) - a(-1, 1);
            let gy = a(-1, 1) + 2.0 * a(0, 1) + a(1, 1) - a(-1, -1) - 2.0 * a(0, -1) - a(1, -1);
            let k = y * w + x;
            (gxx[k], gyy[k], gxy[k], grad[k]) = (gx * gx, gy * gy, gx * gy, (gx, gy));
        }
    }
    let sum = |v: &[f32]| box_sum(v, w, h, 3);
    let (sxx, syy, sxy) = (sum(&gxx), sum(&gyy), sum(&gxy));
    // Edge points: position (source pixels) and line direction (unit), with a weight.
    let mut pts: Vec<([f32; 2], [f32; 2], f32)> = Vec::new();
    for y in 4..h - 4 {
        for x in 4..w - 4 {
            let k = y * w + x;
            let (gx, gy) = grad[k];
            let m = gx.hypot(gy);
            if m < 0.12 {
                continue;
            }
            let (a, b, c) = (sxx[k], syy[k], sxy[k]);
            let tr = a + b;
            let coh = ((a - b).powi(2) + 4.0 * c * c).sqrt() / tr.max(1e-6);
            if coh < 0.9 {
                continue;
            }
            // Keep only local maxima across the edge (one point per edge, not a band).
            let (nx, ny) = (gx / m, gy / m);
            let at = |d: f32| {
                let (xx, yy) = ((x as f32 + nx * d).round() as usize, (y as f32 + ny * d).round() as usize);
                let (u, v) = grad[yy * w + xx];
                u.hypot(v)
            };
            if at(1.0) > m || at(-1.0) > m {
                continue;
            }
            // Direction from the smoothed tensor (steadier than one pixel's gradient).
            let th = 0.5 * (2.0 * c).atan2(a - b);
            let (tx, ty) = (-th.sin(), th.cos());
            pts.push(([(x * step) as f32, (y * step) as f32], [tx, ty], m.min(1.5)));
        }
    }
    if std::env::var_os("TSEVA_DEBUG_UPRIGHT").is_some() {
        eprintln!("upright: {} edge points", pts.len());
    }
    if pts.len() < 300 {
        return None;
    }
    if pts.len() > 30000 {
        let keep = pts.len() / 30000 + 1;
        pts = pts.into_iter().step_by(keep).collect();
    }
    // Source pixel → canvas-oriented, centred, normalised point (before Transform).
    let (sw, sh) = (img.width as f32, img.height as f32);
    let rn = 0.5 * (sw * sw + sh * sh).sqrt();
    let rot = (p.rot90.round() as i32).rem_euclid(4) as u8;
    let flip = p.flip_h >= 0.5;
    let to_q = |s: [f32; 2]| {
        let (mut x, mut y) = ((s[0] + 0.5 - sw / 2.0) / rn, (s[1] + 0.5 - sh / 2.0) / rn);
        for _ in 0..rot {
            (x, y) = (-y, x);
        }
        if flip {
            x = -x;
        }
        [x, y]
    };
    let aspect = 2f32.powf(p.tr_aspect / 100.0 * 0.5);
    let base: Vec<([f32; 2], [f32; 2], f32)> = pts.iter().map(|(s, d, m)| (to_q(*s), to_q([s[0] + d[0] * 4.0, s[1] + d[1] * 4.0]), *m)).collect();
    // The forward of `Geometry::unview` for the settings (angle°, vertical, horizontal).
    let fwd = move |q: [f32; 2], a: f32, pv: f32, ph: f32| {
        let (px, py) = (ph / 100.0 * 0.45, pv / 100.0 * 0.45);
        let wq = 1.0 / (1.0 - px * q[0] - py * q[1]).max(0.05);
        let (x, y) = (q[0] * wq * aspect, q[1] * wq / aspect);
        let (s, c) = a.to_radians().sin_cos();
        [x * c + y * s, -x * s + y * c]
    };
    let (use_v, use_h) = match mode {
        Upright::Level => (false, false),
        Upright::Vertical => (true, false),
        Upright::Full | Upright::Auto => (true, true),
    };
    // Robust cost: each line pulls towards level or plumb, whichever it's near; texture that
    // is far from both adds a constant, so it doesn't steer.
    let cost_s = |a: f32, pv: f32, ph: f32, sigma: f32| -> f32 {
        let c: f32 = base
            .par_iter()
            .map(|(q0, q1, m)| {
                let (p0, p1) = (fwd(*q0, a, pv, ph), fwd(*q1, a, pv, ph));
                let (dx, dy) = (p1[0] - p0[0], p1[1] - p0[1]);
                // Same sign for both: a turn by θ tilts horizontals by +θ and verticals by −θ.
                let (dev, vertical) = if dy.abs() > dx.abs() { ((-dx / dy).atan(), true) } else { ((dy / dx).atan(), false) };
                // Level mode: only the horizon-like lines and the clearest verticals count the same.
                let wgt = if vertical && !use_v && mode != Upright::Level { 0.3 } else { 1.0 };
                let d2 = dev * dev;
                m * wgt * d2 / (d2 + sigma * sigma)
            })
            .sum();
        // Auto: perspective costs a little, so it's used only where lines clearly need it.
        let reg = if mode == Upright::Auto { 0.0006 * (pv * pv + ph * ph) * base.len() as f32 / 1000.0 } else { 0.0 };
        c + reg
    };
    // Coarse search over the angle, then a shrinking pattern search over all settings.
    let mut best = (0f32, 0f32, 0f32);
    let wide = 2.5f32.to_radians();
    let cost = |a: f32, pv: f32, ph: f32| cost_s(a, pv, ph, wide);
    let mut bc = cost(0.0, 0.0, 0.0);
    let start = bc;

    for i in -40..=40 {
        let a = i as f32 * 0.5;
        let c = cost(a, 0.0, 0.0);
        if c < bc {
            (bc, best) = (c, (a, 0.0, 0.0));
        }
    }
    // Then tighten: a narrower tolerance lets the exact lines decide, not the near-misses.
    let mut final_cost = bc;
    for (k, sd) in [2.5f32, 1.0, 0.4].into_iter().enumerate() {
        let sigma = sd.to_radians();
        let mut bc = cost_s(best.0, best.1, best.2, sigma);
        let mut steps = if k == 0 { (0.5f32, 16.0f32) } else { (0.1, 4.0) };
        while steps.0 > 0.02 {
            let mut moved = false;
            let (a, v, hh) = best;
            let mut cands = vec![(a + steps.0, v, hh), (a - steps.0, v, hh)];
            if use_v {
                cands.extend([(a, v + steps.1, hh), (a, v - steps.1, hh)]);
            }
            if use_h {
                cands.extend([(a, v, hh + steps.1), (a, v, hh - steps.1)]);
            }
            for (a, v, hh) in cands {
                if v.abs() > 100.0 || hh.abs() > 100.0 || a.abs() > 25.0 {
                    continue;
                }
                let c = cost_s(a, v, hh, sigma);
                if c < bc {
                    (bc, best, moved) = (c, (a, v, hh), true);
                }
            }
            if !moved {
                steps = (steps.0 / 2.0, steps.1 / 2.0);
            }
        }
        if k == 0 {
            final_cost = bc;
        }
    }
    let bc = final_cost;
    if std::env::var_os("TSEVA_DEBUG_UPRIGHT").is_some() {
        eprintln!("upright: start {start:.1} best {bc:.1} at {best:?}");
    }
    // Nothing clearly straight to fix.
    if bc > start * 0.97 && best.0.abs() < 0.05 {
        return None;
    }
    let r = |v: f32, k: f32| (v * k).round() / k;
    Some((r(best.0, 100.0), r(best.1, 1.0), r(best.2, 1.0)))
}

/// Sum over a (2r+1)² box (edges clamped), via an integral image.
fn box_sum(v: &[f32], w: usize, h: usize, r: usize) -> Vec<f32> {
    let mut s = vec![0f64; (w + 1) * (h + 1)];
    for y in 0..h {
        let mut row = 0f64;
        for x in 0..w {
            row += v[y * w + x] as f64;
            s[(y + 1) * (w + 1) + x + 1] = s[y * (w + 1) + x + 1] + row;
        }
    }
    let mut out = vec![0f32; w * h];
    for y in 0..h {
        let (y0, y1) = (y.saturating_sub(r), (y + r + 1).min(h));
        for x in 0..w {
            let (x0, x1) = (x.saturating_sub(r), (x + r + 1).min(w));
            out[y * w + x] = (s[y1 * (w + 1) + x1] - s[y0 * (w + 1) + x1] - s[y1 * (w + 1) + x0] + s[y0 * (w + 1) + x0]) as f32;
        }
    }
    out
}
