//! Geometry: 90° turns and flip, lens corrections (distortion, chromatic aberration,
//! vignetting), Transform (perspective, scale, aspect, offset), Straighten and Crop.
//!
//! Rendering works backwards: for every output pixel we find where it comes from in the
//! source and sample it (bilinear). All settings are resolution-independent, so the
//! editing preview, the zoomed view and the export agree exactly.
//!
//! Coordinates: "canvas" = the photo after 90° turns (same size as the source, or swapped).
//! Points are centred and divided by the half-diagonal, so corners are at radius 1.

use crate::{Linear, Params};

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
    /// Effective crop insets (left, top, right, bottom) as fractions of the canvas.
    pub crop: [f32; 4],
    pub out_w: u32,
    pub out_h: u32,
    pub identity: bool,
}

impl Geometry {
    pub fn new(w: u32, h: u32, p: &Params) -> Self {
        Self::with_crop(w, h, p, p.no_constrain < 0.5)
    }

    /// The whole turned + straightened canvas, uncropped (for the crop tool).
    pub fn canvas(w: u32, h: u32, p: &Params) -> Self {
        let q = Params { crop_l: 0.0, crop_t: 0.0, crop_r: 0.0, crop_b: 0.0, masks: Vec::new(), ..p.clone() };
        Self::with_crop(w, h, &q, false)
    }

    fn with_crop(w: u32, h: u32, p: &Params, constrain: bool) -> Self {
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
            has_ca: ca != [1.0; 3],
            vig: p.lens_vignette / 100.0,
            vig_m0: (0.45 - 0.35 * p.lens_vig_mid / 100.0).clamp(0.02, 0.9),
            crop: [p.crop_l, p.crop_t, p.crop_r, p.crop_b].map(|v| v.clamp(0.0, 0.95)),
            out_w: w,
            out_h: h,
            identity: false,
        };
        let warped = p.angle != 0.0 || g.persp != [0.0; 2] || g.scale != 1.0 || g.aspect != 1.0 || g.offset != [0.0; 2] || g.k1 != 0.0 || g.has_ca;
        if constrain && warped {
            g.constrain();
        }
        let [l, t, r, b] = g.crop;
        g.out_w = ((cw * (1.0 - l - r)).round() as u32).max(1);
        g.out_h = ((ch * (1.0 - t - b)).round() as u32).max(1);
        g.identity = !warped && rot == 0 && !g.flip && g.crop == [0.0; 4] && g.vig == 0.0;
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
        let f = (1.0 + self.k1 * r2) * self.ca[k];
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
        if self.vig != 0.0 {
            // Lens vignetting: brighten (or darken) towards the corners of the original frame.
            let r = (q[0] * q[0] + q[1] * q[1]).sqrt();
            let f = ((r - self.vig_m0) / (1.0 - self.vig_m0)).clamp(0.0, 1.0);
            let gain = (self.vig * 1.5 * f * f).exp2();
            for v in &mut px {
                *v *= gain;
            }
        }
        Some((px, x, y))
    }
}

#[inline]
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
