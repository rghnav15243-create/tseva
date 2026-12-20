//! The "look" panels after the basics (Lightroom Classic's names): the parametric Tone Curve
//! (Highlights / Lights / Darks / Shadows and their splits), Color Grading (Shadows,
//! Midtones, Highlights and Global wheels with Blending and Balance), Detail (Sharpening and
//! Noise Reduction), Effects (post-crop Vignetting and Grain), Calibration and the B&W mix.
//!
//! Everything is per pixel, inside the one render pass. What needs neighbours (sharpening,
//! noise reduction) uses blurred copies made once per photo and kept.

use rayon::prelude::*;
use crate::{blur, hsv_to_rgb, rgb_to_hsv, rows::RowBuf, Linear, HSL_CENTRES};
use std::sync::{Arc, Mutex, OnceLock};

/// Every setting: (name in the text format, default). Defaults are Lightroom's.
pub const LOOK_NAMES: [(&str, f32); 76] = [
    ("pc.highlights", 0.0),
    ("pc.lights", 0.0),
    ("pc.darks", 0.0),
    ("pc.shadows", 0.0),
    ("pc.split1", 25.0),
    ("pc.split2", 50.0),
    ("pc.split3", 75.0),
    ("cg.sh.hue", 0.0),
    ("cg.sh.sat", 0.0),
    ("cg.sh.lum", 0.0),
    ("cg.mid.hue", 0.0),
    ("cg.mid.sat", 0.0),
    ("cg.mid.lum", 0.0),
    ("cg.hi.hue", 0.0),
    ("cg.hi.sat", 0.0),
    ("cg.hi.lum", 0.0),
    ("cg.all.hue", 0.0),
    ("cg.all.sat", 0.0),
    ("cg.all.lum", 0.0),
    ("cg.blend", 50.0),
    ("cg.balance", 0.0),
    ("sharp.amount", 40.0),
    ("sharp.radius", 1.0),
    ("sharp.detail", 25.0),
    ("sharp.masking", 0.0),
    ("nr.lum", 0.0),
    ("nr.lum_detail", 50.0),
    ("nr.color", 25.0),
    ("nr.color_detail", 50.0),
    // AI Denoise amount (0 = off); needs the result made by `ai_denoise_file`.
    ("nr.ai", 0.0),
    // Defringe (Lens Corrections): amounts 0..20 and hue ranges 0..100, as in Lightroom.
    ("fringe.purple", 0.0),
    ("fringe.purple_lo", 30.0),
    ("fringe.purple_hi", 70.0),
    ("fringe.green", 0.0),
    ("fringe.green_lo", 40.0),
    ("fringe.green_hi", 60.0),
    ("vig.amount", 0.0),
    ("vig.mid", 50.0),
    ("vig.round", 0.0),
    ("vig.feather", 50.0),
    ("vig.highlights", 0.0),
    ("grain.amount", 0.0),
    ("grain.size", 25.0),
    ("grain.rough", 50.0),
    ("cal.shadow_tint", 0.0),
    ("cal.red.hue", 0.0),
    ("cal.red.sat", 0.0),
    ("cal.green.hue", 0.0),
    ("cal.green.sat", 0.0),
    ("cal.blue.hue", 0.0),
    ("cal.blue.sat", 0.0),
    ("bw.red", 0.0),
    ("bw.orange", 0.0),
    ("bw.yellow", 0.0),
    ("bw.green", 0.0),
    ("bw.aqua", 0.0),
    ("bw.blue", 0.0),
    ("bw.purple", 0.0),
    ("bw.magenta", 0.0),
    // Point Color: the picked colour (hue 0..360, saturation and brightness 0..100), its
    // hue / saturation / luminance shifts (-100..100) and how wide a range it affects.
    ("pt.hue", 0.0),
    ("pt.sat", 0.0),
    ("pt.val", 0.0),
    ("pt.dhue", 0.0),
    ("pt.dsat", 0.0),
    ("pt.dlum", 0.0),
    ("pt.range", 50.0),
    // HDR editing (see `hdr`): on/off, the most headroom above SDR white (stops) and the SDR
    // rendition's own brightness and contrast (-100..100).
    ("hdr.on", 0.0),
    ("hdr.headroom", 3.0),
    ("hdr.sdr_bright", 0.0),
    ("hdr.sdr_contrast", 0.0),
    // Lens Blur: amount 0..100 (0 = off), bokeh shape (see `BOKEH_SHAPES`), the in-focus
    // depth range 0 (far) .. 100 (near) with -1 = found automatically, and highlight boost.
    ("lb.amount", 0.0),
    ("lb.shape", 0.0),
    ("lb.lo", -1.0),
    ("lb.hi", -1.0),
    ("lb.boost", 0.0),
    ("lut.amount", 100.0),
];

/// The values of [`LOOK_NAMES`], in the same order.
#[derive(Debug, Clone, PartialEq)]
pub struct Look(pub [f32; 76]);

impl Default for Look {
    fn default() -> Self {
        Look(LOOK_NAMES.map(|(_, d)| d))
    }
}

impl Look {
    pub fn get(&self, name: &str) -> f32 {
        LOOK_NAMES.iter().position(|(n, _)| *n == name).map_or(0.0, |i| self.0[i])
    }
    pub fn get_mut(&mut self, name: &str) -> Option<&mut f32> {
        LOOK_NAMES.iter().position(|(n, _)| *n == name).map(|i| &mut self.0[i])
    }
    pub fn default_of(name: &str) -> f32 {
        LOOK_NAMES.iter().find(|(n, _)| *n == name).map_or(0.0, |(_, d)| *d)
    }
    /// (name, value) of the settings that differ from the default.
    pub(crate) fn changed(&self) -> impl Iterator<Item = (&'static str, f32)> + '_ {
        LOOK_NAMES.iter().zip(&self.0).filter(|((_, d), v)| *v != d).map(|((n, _), v)| (*n, *v))
    }
    /// All the settings whose name starts with `prefix`, back to their defaults.
    pub fn reset(&mut self, prefix: &str) {
        for (i, (n, d)) in LOOK_NAMES.iter().enumerate() {
            if n.starts_with(prefix) {
                self.0[i] = *d;
            }
        }
    }
}

/// Point Color: shifts one picked colour and its neighbours (in hue, saturation and
/// brightness), fading smoothly to nothing at the edge of the range.
pub(crate) struct PointColor {
    h: f32,
    s: f32,
    v: f32,
    dh: f32,
    ds: f32,
    dl: f32,
    hw: f32,
    sw: f32,
    vw: f32,
}

impl PointColor {
    pub(crate) fn new(l: &Look) -> Option<Self> {
        let (dh, ds, dl) = (l.get("pt.dhue"), l.get("pt.dsat"), l.get("pt.dlum"));
        if (dh == 0.0 && ds == 0.0 && dl == 0.0) || l.get("pt.sat") <= 0.0 {
            return None;
        }
        let r = l.get("pt.range") / 100.0;
        Some(Self {
            h: l.get("pt.hue"),
            s: l.get("pt.sat") / 100.0,
            v: l.get("pt.val") / 100.0,
            dh: dh / 100.0 * 60.0,
            ds: ds / 100.0,
            dl: dl / 100.0,
            hw: 6.0 + 54.0 * r,
            sw: 0.3 + 0.9 * r,
            vw: 0.6 + 1.4 * r,
        })
    }

    /// How much a colour (hue in degrees, saturation and brightness 0..1) is affected, 0..1.
    #[inline(always)]
    pub(crate) fn weight(&self, h: f32, s: f32, v: f32) -> f32 {
        let mut dh = (h - self.h).abs();
        if dh > 180.0 {
            dh = 360.0 - dh;
        }
        let d2 = (dh / self.hw).powi(2) + ((s - self.s) / self.sw).powi(2) + ((v - self.v) / self.vw).powi(2);
        if d2 >= 1.0 {
            return 0.0;
        }
        let t = 1.0 - d2.sqrt();
        // Greys have no hue to match: fade out below a little colour.
        t * t * (3.0 - 2.0 * t) * (s / 0.06).min(1.0)
    }

    #[inline(always)]
    pub(crate) fn apply(&self, c: [f32; 3]) -> [f32; 3] {
        let (h, s, v) = rgb_to_hsv(c);
        let w = self.weight(h, s, v);
        if w <= 0.0 {
            return c;
        }
        self.shift(h, s, v, w)
    }

    /// The moved colour, for one that `weight` gave `w` > 0.
    #[inline(always)]
    pub(crate) fn shift(&self, h: f32, s: f32, v: f32, w: f32) -> [f32; 3] {
        let s2 = (s * (1.0 + self.ds * w)).clamp(0.0, 1.0);
        let v2 = (v * (1.0 + self.dl * 0.5 * w)).max(0.0);
        hsv_to_rgb(h + self.dh * w, s2, v2)
    }
}

#[inline(always)]
fn smooth(a: f32, b: f32, x: f32) -> f32 {
    let t = ((x - a) / (b - a)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

// ---------------------------------------------------------------- parametric curve

/// The parametric Tone Curve: four regions, each lifted or lowered by its slider.
pub(crate) struct ParamCurve {
    amp: [f32; 4],
    bounds: [f32; 5],
}

impl ParamCurve {
    pub(crate) fn new(l: &Look) -> Self {
        let s1 = (l.get("pc.split1") / 100.0).clamp(0.05, 0.9);
        let s2 = (l.get("pc.split2") / 100.0).clamp(s1 + 0.02, 0.95);
        let s3 = (l.get("pc.split3") / 100.0).clamp(s2 + 0.02, 0.98);
        Self {
            amp: [l.get("pc.shadows"), l.get("pc.darks"), l.get("pc.lights"), l.get("pc.highlights")].map(|v| v / 100.0),
            bounds: [0.0, s1, s2, s3, 1.0],
        }
    }
    pub(crate) fn is_identity(&self) -> bool {
        self.amp.iter().all(|a| *a == 0.0)
    }
    /// Display value → adjusted display value.
    pub(crate) fn apply(&self, u: f32) -> f32 {
        if self.is_identity() {
            return u;
        }
        let mut d = 0.0;
        for k in 0..4 {
            if self.amp[k] == 0.0 {
                continue;
            }
            let (lo, hi) = (self.bounds[k], self.bounds[k + 1]);
            let w = hi - lo;
            // A smooth bump over the region, spilling half a region either side (never past
            // black or white, which stay put).
            let (a, b) = ((lo - w * 0.5).max(0.0), (hi + w * 0.5).min(1.0));
            let t = ((u - a) / (b - a)).clamp(0.0, 1.0);
            let bump = (std::f32::consts::PI * t).sin().powi(2);
            d += self.amp[k] * 0.16 * bump;
        }
        // Keep the very ends fixed.
        (u + d * (u * (1.0 - u) * 4.0).min(1.0).sqrt()).clamp(0.0, 1.0)
    }
}

// ---------------------------------------------------------------- caches per photo

/// Blurred copies of a photo for Detail, made on first use and kept.
#[derive(Default)]
pub(crate) struct LookCache {
    /// Luminance blurred at the sharpening radius (radius × 10 as the key).
    sharp: Mutex<Option<(u32, Arc<Vec<f32>>)>>,
    /// The photo's measured noise, and the last denoised luminance (settings as the key).
    nr_profile: OnceLock<[crate::denoise::Profile; 3]>,
    nr: Mutex<Option<(u32, Arc<Vec<f32>>)>>,
    /// The last denoised colour (red − brightness, blue − brightness, square-root units).
    chroma: Mutex<Option<(u32, Arc<Chroma>)>>,
    /// How close each pixel is to a strong edge (0..1): where fringes can be.
    edges: OnceLock<Vec<f32>>,
}

/// Purple slider range 0..100 → hue degrees (blue through magenta).
pub fn purple_hue(v: f32) -> f32 {
    220.0 + v * 1.2
}
/// Green slider range 0..100 → hue degrees (yellow-green through cyan-green).
pub fn green_hue(v: f32) -> f32 {
    60.0 + v * 1.2
}

#[inline(always)]
fn luma(p: &[f32]) -> f32 {
    0.2126 * p[0] + 0.7152 * p[1] + 0.0722 * p[2]
}

fn blurred_luma(img: &Linear, r: usize) -> Vec<f32> {
    let (w, h) = (img.width as usize, img.height as usize);
    let mut l: Vec<f32> = img.data.chunks(3).map(luma).collect();
    blur(&mut l, w, h, r);
    l
}

impl Linear {
    fn sharp_base(&self, radius: f32) -> Arc<Vec<f32>> {
        let key = (radius * 10.0).round() as u32;
        let mut c = self.look_cache.sharp.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((k, v)) = c.as_ref() {
            if *k == key {
                return v.clone();
            }
        }
        // Radius in pixels of the photo as edited; box blurs twice ≈ a Gaussian.
        let v = Arc::new(crate::timed("sharpen map", || blurred_luma(self, (radius * 0.9).round().max(1.0) as usize)));
        *c = Some((key, v.clone()));
        v
    }
    /// The photo's measured noise: brightness, then the two colour channels.
    fn nr_profile(&self) -> &[crate::denoise::Profile; 3] {
        use crate::denoise::*;
        self.look_cache.nr_profile.get_or_init(|| crate::timed("noise measure", || {
            let (w, h) = (self.width as usize, self.height as usize);
            let (p, pw, ph) = patches(&self.data, w, h);
            let [y, ..] = channels(&p);
            // Colour is measured at the half size it's cleaned at.
            let (hd, hw, hh) = half(&self.data, w, h);
            let (p, cw, chh) = patches(&hd, hw, hh);
            let [cy, u, v] = channels(&p);
            [measure(&y, None, pw, ph, LUMA_LEVELS), measure(&u, Some(&cy), cw, chh, CHROMA_LEVELS), measure(&v, Some(&cy), cw, chh, CHROMA_LEVELS)]
        }))
    }

    /// Denoised linear luminance for Luminance `amount` and Detail `detail` (0..1 each).
    fn nr_base(&self, amount: f32, detail: f32) -> Arc<Vec<f32>> {
        use crate::denoise::*;
        let key = ((amount * 100.0).round() as u32) << 8 | (detail * 100.0).round() as u32;
        let mut c = self.look_cache.nr.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((k, v)) = c.as_ref() {
            if *k == key {
                return v.clone();
            }
        }
        let (w, h) = (self.width as usize, self.height as usize);
        let prof = &self.nr_profile()[0];
        let y: Vec<f32> = self.data.par_chunks_exact(3).map(|p| root(luma(p))).collect();
        let (k, wts) = luma_weights(amount, detail);
        let v: Arc<Vec<f32>> = crate::timed("luma denoise", || Arc::new(denoise(&y, None, w, h, prof, k, &wts).into_par_iter().map(unroot).collect()));
        *c = Some((key, v.clone()));
        v
    }

    /// Denoised colour channels for Color `amount` and its Detail (0..1 each).
    fn chroma_base(&self, amount: f32, detail: f32) -> Arc<Chroma> {
        use crate::denoise::*;
        let key = ((amount * 100.0).round() as u32) << 8 | (detail * 100.0).round() as u32;
        let mut c = self.look_cache.chroma.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((k, v)) = c.as_ref() {
            if *k == key {
                return v.clone();
            }
        }
        let (w, h) = (self.width as usize, self.height as usize);
        let prof = self.nr_profile();
        let (hd, hw, hh) = crate::timed("colour half", || half(&self.data, w, h));
        let [y, u, v] = crate::timed("colour channels", || channels(&hd));
        let (k, wts) = chroma_weights(amount, detail);
        let (du, dv) = crate::timed("colour denoise", || rayon::join(|| denoise(&u, Some(&y), hw, hh, &prof[1], k, &wts), || denoise(&v, Some(&y), hw, hh, &prof[2], k, &wts)));
        // Keep only what was taken out: each pixel keeps its own colour detail minus the noise.
        let diff = |d: Vec<f32>, o: &[f32]| d.into_iter().zip(o).map(|(d, o)| d - o).collect();
        let out = Arc::new(Chroma { w: hw, h: hh, full_w: w, u: diff(du, &u), v: diff(dv, &v) });
        *c = Some((key, out.clone()));
        out
    }

    /// How noisy this copy of the photo is (mid-tone noise, square-root units).
    pub fn noise_level(&self) -> f32 {
        crate::denoise::level(&self.nr_profile()[0])
    }
    fn edges(&self) -> &[f32] {
        self.look_cache.edges.get_or_init(|| {
            let (w, h) = (self.width as usize, self.height as usize);
            let l: Vec<f32> = self.data.chunks(3).map(|p| luma(p).max(1e-4).log2()).collect();
            let mut e = vec![0f32; w * h];
            for y in 1..h.saturating_sub(1) {
                for x in 1..w.saturating_sub(1) {
                    let i = y * w + x;
                    let g = (l[i + 1] - l[i - 1]).abs().max((l[i + w] - l[i - w]).abs());
                    e[i] = (g / 1.5).min(1.0);
                }
            }
            // Spread a few pixels: fringes sit beside the edge, not on it.
            let r = (w.max(h) / 800).clamp(2, 6);
            for _ in 0..2 {
                let mut m = e.clone();
                for y in 0..h {
                    for x in 0..w {
                        let mut v = 0f32;
                        for d in 1..=r {
                            if x >= d { v = v.max(e[y * w + x - d]); }
                            if x + d < w { v = v.max(e[y * w + x + d]); }
                            if y >= d { v = v.max(e[(y - d) * w + x]); }
                            if y + d < h { v = v.max(e[(y + d) * w + x]); }
                        }
                        m[y * w + x] = m[y * w + x].max(v);
                    }
                }
                e = m;
            }
            e
        })
    }
}

/// Colour noise found at half size: the change to red − brightness and blue − brightness
/// (square-root units) that takes it out.
pub(crate) struct Chroma {
    w: usize,
    h: usize,
    full_w: usize,
    u: Vec<f32>,
    v: Vec<f32>,
}

impl Chroma {
    /// Smoothly sampled at a full-size pixel.
    #[inline(always)]
    fn at(&self, idx: usize) -> (f32, f32) {
        self.at_xy(idx % self.full_w, idx / self.full_w)
    }

    /// [`Chroma::at`] for a row of pixels given by column and row: (u, v) shifts.
    /// `straight`: the row is a run of neighbouring pixels of one source row, so the vertical
    /// blend is done once per map column (into `scratch`) instead of once per pixel.
    #[inline(always)]
    pub(crate) fn row(&self, straight: bool, xi: &[u32], yi: &[u32], du: &mut [f32], dv: &mut [f32], scratch: [&mut [f32]; 2]) {
        let n = du.len();
        if !straight || n == 0 {
            for i in 0..n {
                (du[i], dv[i]) = self.at_xy(xi[i] as usize, yi[i] as usize);
            }
            return;
        }
        let [vu, vv] = scratch;
        let y = yi[0] as f32 * 0.5 - 0.25;
        let y0f = y.floor().max(0.0);
        let ty = (y - y0f).clamp(0.0, 1.0);
        let y0 = (y0f as usize).min(self.h - 1);
        let y1 = (y0 + 1).min(self.h - 1);
        // The map columns this row reads: from one before the first pixel's half to one past the last's.
        let k0 = (xi[0] as usize / 2).saturating_sub(1);
        let k1 = (xi[n - 1] as usize / 2 + 2).min(self.w);
        for k in k0..k1 {
            let (a, b) = (y0 * self.w + k, y1 * self.w + k);
            vu[k - k0] = self.u[a] + (self.u[b] - self.u[a]) * ty;
            vv[k - k0] = self.v[a] + (self.v[b] - self.v[a]) * ty;
        }
        for i in 0..n {
            let x = xi[i] as f32 * 0.5 - 0.25;
            let x0f = x.floor().max(0.0);
            let tx = (x - x0f).clamp(0.0, 1.0);
            let x0 = (x0f as usize).min(self.w - 1);
            let x1 = (x0 + 1).min(self.w - 1);
            let (a, b) = (x0 - k0, x1 - k0);
            du[i] = vu[a] + (vu[b] - vu[a]) * tx;
            dv[i] = vv[a] + (vv[b] - vv[a]) * tx;
        }
    }

    /// [`Chroma::at`] for a pixel given by column and row.
    #[inline(always)]
    pub(crate) fn at_xy(&self, px: usize, py: usize) -> (f32, f32) {
        let (x, y) = (px as f32 * 0.5 - 0.25, py as f32 * 0.5 - 0.25);
        let (x0, y0) = (x.floor().max(0.0), y.floor().max(0.0));
        let (tx, ty) = ((x - x0).clamp(0.0, 1.0), (y - y0).clamp(0.0, 1.0));
        let (x0, y0) = ((x0 as usize).min(self.w - 1), (y0 as usize).min(self.h - 1));
        let (x1, y1) = ((x0 + 1).min(self.w - 1), (y0 + 1).min(self.h - 1));
        let lerp = |c: &[f32]| {
            let a = c[y0 * self.w + x0] + (c[y0 * self.w + x1] - c[y0 * self.w + x0]) * tx;
            let b = c[y1 * self.w + x0] + (c[y1 * self.w + x1] - c[y1 * self.w + x0]) * tx;
            a + (b - a) * ty
        };
        (lerp(&self.u), lerp(&self.v))
    }
}

// ---------------------------------------------------------------- per render

/// One colour-grading zone: tint offset (added) and brightness factor.
#[derive(Clone, Copy)]
struct Zone {
    off: [f32; 3],
    lum: f32,
}

impl Zone {
    fn new(hue: f32, sat: f32, lum: f32) -> Option<Self> {
        if sat == 0.0 && lum == 0.0 {
            return None;
        }
        let t = hsv_to_rgb(hue.rem_euclid(360.0), 1.0, 1.0);
        let m = (t[0] + t[1] + t[2]) / 3.0;
        let s = sat / 100.0 * 0.2;
        Some(Self { off: [0, 1, 2].map(|k| (t[k] - m) * s), lum: lum / 100.0 })
    }
}

/// Everything in this module, ready for one render.
pub(crate) struct LookPrep {
    sharp: Option<(Arc<Vec<f32>>, f32, f32, f32)>,
    nr: Option<Arc<Vec<f32>>>,
    chroma: Option<Arc<Chroma>>,
    /// (amount 0..1, hue from, hue to) for purple and green.
    fringe: [Option<(f32, f32, f32)>; 2],
    grading: Option<([Option<Zone>; 4], f32, f32)>,
    cal: Option<[[f32; 3]; 3]>,
    shadow_tint: f32,
    vignette: Option<[f32; 5]>,
    grain: Option<[f32; 3]>,
    bw_mix: Option<Vec<f32>>,
    /// Output size in pixels (vignette shape, grain scale).
    pub(crate) out_w: f32,
    pub(crate) out_h: f32,
}

impl LookPrep {
    pub(crate) fn new(img: &Linear, l: &Look, bw: bool) -> Self {
        let g = |n: &str| l.get(n);
        let amount = g("sharp.amount") / 100.0;
        let sharp = (amount > 0.0).then(|| {
            // Detail: how much of the finest contrast gets through before it's softened
            // (low = fewer halos). Masking: only edges get sharpened.
            (img.sharp_base(g("sharp.radius").clamp(0.5, 3.0)), amount * 1.1, 0.03 + g("sharp.detail") / 100.0 * 0.5, g("sharp.masking") / 100.0 * 0.12)
        });
        let fringe = [("purple", purple_hue as fn(f32) -> f32), ("green", green_hue)].map(|(k, f)| {
            let a = g(&format!("fringe.{k}"));
            (a > 0.0).then(|| (a / 20.0, f(g(&format!("fringe.{k}_lo"))), f(g(&format!("fringe.{k}_hi")))))
        });
        if fringe.iter().any(Option::is_some) {
            img.edges();
        }
        let zones = [("sh", 0), ("mid", 1), ("hi", 2), ("all", 3)].map(|(z, _)| Zone::new(g(&format!("cg.{z}.hue")), g(&format!("cg.{z}.sat")), g(&format!("cg.{z}.lum"))));
        let grading = zones.iter().any(Option::is_some).then(|| (zones, g("cg.blend") / 100.0, g("cg.balance") / 100.0));
        let cal = calibration(l);
        let va = g("vig.amount") / 100.0;
        let ga = g("grain.amount") / 100.0;
        let bw_mix = (bw && LOOK_NAMES.iter().zip(&l.0).any(|((n, _), v)| n.starts_with("bw.") && *v != 0.0)).then(|| {
            let mix = ["red", "orange", "yellow", "green", "aqua", "blue", "purple", "magenta"].map(|b| g(&format!("bw.{b}")) / 100.0);
            (0..360)
                .map(|deg| {
                    let h = deg as f32;
                    let mut acc = 0.0;
                    for b in 0..8 {
                        let c = HSL_CENTRES[b];
                        let next = HSL_CENTRES[(b + 1) % 8] + if b == 7 { 360.0 } else { 0.0 };
                        let prev = HSL_CENTRES[(b + 7) % 8] - if b == 0 { 360.0 } else { 0.0 };
                        let mut d = h - c;
                        if d > 180.0 {
                            d -= 360.0;
                        }
                        if d < -180.0 {
                            d += 360.0;
                        }
                        let w = if d >= 0.0 { 1.0 - d / (next - c) } else { 1.0 - (-d) / (c - prev) };
                        if w > 0.0 {
                            acc += w * mix[b];
                        }
                    }
                    acc
                })
                .collect()
        });
        Self {
            sharp,
            nr: (g("nr.lum") > 0.0).then(|| img.nr_base(g("nr.lum") / 100.0, g("nr.lum_detail") / 100.0)),
            chroma: (g("nr.color") > 0.0).then(|| img.chroma_base(g("nr.color") / 100.0, g("nr.color_detail") / 100.0)),
            fringe,
            grading,
            cal,
            shadow_tint: g("cal.shadow_tint") / 100.0,
            vignette: (va != 0.0).then(|| [va, g("vig.mid") / 100.0, g("vig.round") / 100.0, g("vig.feather") / 100.0, g("vig.highlights") / 100.0]),
            grain: (ga > 0.0).then(|| [ga, g("grain.size") / 100.0, g("grain.rough") / 100.0]),
            bw_mix,
            out_w: 1500.0,
            out_h: 1000.0,
        }
    }

    /// Detail on the linear pixel: noise reduction, then sharpening. `idx`: the source pixel.
    #[inline]
    pub(crate) fn detail(&self, img: &Linear, px: &[f32], idx: usize, _fx: f32, _fy: f32) -> [f32; 3] {
        let mut c = [px[0], px[1], px[2]];
        if self.fringe.iter().any(Option::is_some) {
            if let Some(e) = img.look_cache.edges.get() {
                let edge = e[idx.min(e.len() - 1)];
                if edge > 0.05 {
                    let (hue, sat, _) = rgb_to_hsv(c);
                    let mut k = 0f32;
                    for (amt, lo, hi) in self.fringe.iter().flatten() {
                        // Soft 12° shoulders around the range.
                        let inside = |h: f32| smooth(*lo - 12.0, *lo, h) * (1.0 - smooth(*hi, *hi + 12.0, h));
                        let w = inside(hue).max(inside(hue + 360.0)).max(inside(hue - 360.0));
                        k = k.max((amt * 1.6 * w * smooth(0.05, 0.4, edge) * smooth(0.04, 0.15, sat)).min(1.0));
                    }
                    if k > 0.0 {
                        // Take the colour out, keep the brightness.
                        let y = luma(&c);
                        for v in &mut c {
                            *v += (y - *v) * k;
                        }
                    }
                }
            }
        }
        if self.sharp.is_none() && self.nr.is_none() && self.chroma.is_none() {
            return c;
        }
        let y = luma(&c).max(1e-5);
        let mut gain = 1.0f32;
        if let Some(den) = &self.nr {
            // The denoised brightness, the pixel's own colour.
            gain *= den[idx.min(den.len() - 1)].max(1e-6) / y;
        }
        if let Some((base, amt, detail, mask)) = &self.sharp {
            let b = base[idx.min(base.len() - 1)].max(1e-5);
            let d = crate::fastmath::log2(y / b);
            // Soft limit keeps halos down (Detail), and Masking leaves flat areas alone.
            let lim = d / (1.0 + d.abs() / detail);
            let m = if *mask > 0.0 { smooth(mask * 0.4, *mask, d.abs()) } else { 1.0 };
            gain *= crate::fastmath::exp2(amt * lim * m);
        }
        if gain != 1.0 {
            for v in &mut c {
                *v *= gain;
            }
        }
        if let Some(ch) = &self.chroma {
            // Colour noise: taken out of the pixel's colour; its brightness stays.
            use crate::denoise::{root, unroot};
            let (du, dv) = ch.at(idx);
            let y = luma(&c);
            let (r, b) = (unroot(root(c[0]) + du), unroot(root(c[2]) + dv));
            // Green from luminance: y = .2126 r + .7152 g + .0722 b.
            let gch = ((y - 0.2126 * r - 0.0722 * b) / 0.7152).max(0.0);
            c = [r, gch, b];
        }
        c
    }

    /// Calibration matrix on white-balanced linear colour.
    #[inline]
    pub(crate) fn calibrate(&self, c: [f32; 3]) -> [f32; 3] {
        match &self.cal {
            Some(m) => [0, 1, 2].map(|i| (m[i][0] * c[0] + m[i][1] * c[1] + m[i][2] * c[2]).max(0.0)),
            None => c,
        }
    }

    /// Colour grading and Calibration's shadow tint, on display colour.
    #[inline]
    pub(crate) fn grade(&self, mut c: [f32; 3]) -> [f32; 3] {
        let y = luma(&c);
        if self.shadow_tint != 0.0 {
            let w = 1.0 - smooth(0.0, 0.45, y);
            c[1] -= self.shadow_tint * 0.08 * w;
            c[0] += self.shadow_tint * 0.03 * w;
            c[2] += self.shadow_tint * 0.03 * w;
        }
        let Some((zones, blend, balance)) = &self.grading else { return c };
        // Where shadows end and highlights begin: Balance moves it, Blending widens the overlap.
        let m = (0.5 - 0.3 * balance).clamp(0.2, 0.8);
        let k = 0.12 + 0.38 * blend;
        let ws = 1.0 - smooth(m - k, m, y);
        let wh = smooth(m, m + k, y);
        let wm = (1.0 - ws - wh).max(0.0);
        for (z, w) in zones.iter().zip([ws, wm, wh, 1.0]) {
            if let (Some(z), true) = (z, w > 0.001) {
                for i in 0..3 {
                    c[i] = (c[i] + z.off[i] * w) * (1.0 + z.lum * 0.4 * w);
                }
            }
        }
        c
    }

    /// The B&W grey of a colour, with the B&W mix.
    #[inline(always)]
    pub(crate) fn grey(&self, c: [f32; 3]) -> f32 {
        let y = luma(&c);
        match &self.bw_mix {
            Some(t) => {
                let (h, s, _) = rgb_to_hsv(c);
                (y * (1.0 + t[(h as usize).min(359)] * 1.2 * s.sqrt())).max(0.0)
            }
            None => y,
        }
    }

    /// Post-crop vignetting and grain, by output position (0..1).
    #[inline(always)]
    pub(crate) fn finish(&self, mut c: [f32; 3], ox: f32, oy: f32) -> [f32; 3] {
        if let Some([amt, mid, round, feather, hl]) = self.vignette {
            // Distance from the centre: an ellipse with the frame's shape, or a circle as
            // Roundness goes up (and a rounded rectangle as it goes down).
            let (mut u, mut v) = ((ox - 0.5) * 2.0, (oy - 0.5) * 2.0);
            let a = self.out_w / self.out_h.max(1.0);
            if round > 0.0 {
                if a > 1.0 {
                    v /= 1.0 + (a - 1.0) * round;
                } else {
                    u /= 1.0 + (1.0 / a - 1.0) * round;
                }
            }
            let p = 2.0 + (-round).max(0.0) * 4.0;
            let d = if p == 2.0 { (u * u + v * v).sqrt() } else { fpow(fpow(u.abs(), p) + fpow(v.abs(), p), 1.0 / p) };
            let start = 0.15 + mid * 0.9;
            let w = smooth(start, start + 0.05 + feather * 0.9, d);
            if amt < 0.0 {
                // Darker edges; Highlights keeps bright things there bright.
                let y = luma(&c);
                let keep = hl * smooth(0.55, 0.95, y);
                let f = 1.0 + amt * 0.85 * w * (1.0 - keep);
                for x in &mut c {
                    *x *= f;
                }
            } else {
                for x in &mut c {
                    *x += (1.0 - *x) * amt * 0.85 * w;
                }
            }
        }
        if let Some([amt, size, rough]) = self.grain {
            // Value noise on a grid of `cell` pixels; Roughness adds a finer, uneven layer.
            let long = self.out_w.max(self.out_h);
            let cell = (0.6 + size * 3.0) * (long / 1500.0).max(0.25);
            let (x, y) = (ox * self.out_w, oy * self.out_h);
            let n = value_noise(x / cell, y / cell) * (1.0 - rough * 0.5) + value_noise(x / cell * 2.3 + 17.0, y / cell * 2.3 + 5.0) * rough * 0.7;
            let yl = luma(&c);
            let s = amt * 0.16 * (0.25 + 3.0 * yl * (1.0 - yl));
            for v in &mut c {
                *v += n * s;
            }
        }
        c
    }

    /// [`LookPrep::detail`] for a whole row (without Defringe, which the row path leaves to
    /// the per-pixel one): noise reduction, sharpening, colour noise.
    #[inline(always)]
    pub(crate) fn detail_row(&self, rb: &mut RowBuf) {
        if self.sharp.is_none() && self.nr.is_none() && self.chroma.is_none() {
            return;
        }
        let n = rb.n;
        let [cr, cg, cb] = &mut rb.c;
        let [y, gain, tmp, du, dv, vu, vv, ..] = &mut rb.t;
        let (cr, cg, cb) = (&mut cr[..n], &mut cg[..n], &mut cb[..n]);
        let (y, gain, tmp) = (&mut y[..n], &mut gain[..n], &mut tmp[..n]);
        for i in 0..n {
            y[i] = (0.2126 * cr[i] + 0.7152 * cg[i] + 0.0722 * cb[i]).max(1e-5);
            gain[i] = 1.0;
        }
        if let Some(den) = &self.nr {
            rb.src.gather(den, tmp);
            for i in 0..n {
                gain[i] *= tmp[i].max(1e-6) / y[i];
            }
        }
        if let Some((base, amt, detail, mask)) = &self.sharp {
            rb.src.gather(base, tmp);
            for i in 0..n {
                let d = crate::fastmath::log2(y[i] / tmp[i].max(1e-5));
                // Soft limit keeps halos down (Detail), and Masking leaves flat areas alone.
                let lim = d / (1.0 + d.abs() / detail);
                let m = if *mask > 0.0 { smooth(mask * 0.4, *mask, d.abs()) } else { 1.0 };
                gain[i] *= crate::fastmath::exp2(amt * lim * m);
            }
        }
        for i in 0..n {
            cr[i] *= gain[i];
            cg[i] *= gain[i];
            cb[i] *= gain[i];
        }
        if let Some(ch) = &self.chroma {
            use crate::denoise::{root, unroot};
            ch.row(rb.src.contig.is_some(), &rb.src.xi[..n], &rb.src.yi[..n], &mut du[..n], &mut dv[..n], [&mut vu[..], &mut vv[..]]);
            for i in 0..n {
                // Colour noise: taken out of the pixel's colour; its brightness stays.
                let y = 0.2126 * cr[i] + 0.7152 * cg[i] + 0.0722 * cb[i];
                let (r, b) = (unroot(root(cr[i]) + du[i]), unroot(root(cb[i]) + dv[i]));
                // Green from luminance: y = .2126 r + .7152 g + .0722 b.
                cg[i] = ((y - 0.2126 * r - 0.0722 * b) / 0.7152).max(0.0);
                cr[i] = r;
                cb[i] = b;
            }
        }
    }

    /// [`LookPrep::calibrate`] for a row.
    #[inline(always)]
    pub(crate) fn calibrate_row(&self, rb: &mut RowBuf) {
        let Some(m) = &self.cal else { return };
        let n = rb.n;
        let [cr, cg, cb] = &mut rb.c;
        let (cr, cg, cb) = (&mut cr[..n], &mut cg[..n], &mut cb[..n]);
        for i in 0..n {
            let (r, g, b) = (cr[i], cg[i], cb[i]);
            cr[i] = (m[0][0] * r + m[0][1] * g + m[0][2] * b).max(0.0);
            cg[i] = (m[1][0] * r + m[1][1] * g + m[1][2] * b).max(0.0);
            cb[i] = (m[2][0] * r + m[2][1] * g + m[2][2] * b).max(0.0);
        }
    }

    pub(crate) fn has_grade(&self) -> bool {
        self.shadow_tint != 0.0 || self.grading.is_some()
    }

    /// [`LookPrep::grade`] for a row.
    #[inline(always)]
    pub(crate) fn grade_row(&self, rb: &mut RowBuf) {
        if !self.has_grade() {
            return;
        }
        let n = rb.n;
        let [cr, cg, cb] = &mut rb.c;
        let (cr, cg, cb) = (&mut cr[..n], &mut cg[..n], &mut cb[..n]);
        let st = self.shadow_tint;
        for i in 0..n {
            let (mut r, mut g, mut b) = (cr[i], cg[i], cb[i]);
            let y = 0.2126 * r + 0.7152 * g + 0.0722 * b;
            if st != 0.0 {
                let w = 1.0 - smooth(0.0, 0.45, y);
                g -= st * 0.08 * w;
                r += st * 0.03 * w;
                b += st * 0.03 * w;
            }
            if let Some((zones, blend, balance)) = &self.grading {
                let m = (0.5 - 0.3 * balance).clamp(0.2, 0.8);
                let k = 0.12 + 0.38 * blend;
                let ws = 1.0 - smooth(m - k, m, y);
                let wh = smooth(m, m + k, y);
                let wm = (1.0 - ws - wh).max(0.0);
                for (z, w) in zones.iter().zip([ws, wm, wh, 1.0]) {
                    if let (Some(z), true) = (z, w > 0.001) {
                        let lum = 1.0 + z.lum * 0.4 * w;
                        r = (r + z.off[0] * w) * lum;
                        g = (g + z.off[1] * w) * lum;
                        b = (b + z.off[2] * w) * lum;
                    }
                }
            }
            cr[i] = r;
            cg[i] = g;
            cb[i] = b;
        }
    }

    /// B&W: every pixel becomes its grey (see [`LookPrep::grey`]).
    #[inline(always)]
    pub(crate) fn grey_row(&self, rb: &mut RowBuf) {
        let n = rb.n;
        let [cr, cg, cb] = &mut rb.c;
        for i in 0..n {
            let g = self.grey([cr[i], cg[i], cb[i]]);
            (cr[i], cg[i], cb[i]) = (g, g, g);
        }
    }

    /// [`LookPrep::finish`] (vignette, grain) for a row at output row fraction `oy`.
    #[inline(always)]
    pub(crate) fn finish_row(&self, rb: &mut RowBuf) {
        if !self.has_finish() {
            return;
        }
        let n = rb.n;
        let [cr, cg, cb] = &mut rb.c;
        for i in 0..n {
            let c = self.finish([cr[i], cg[i], cb[i]], rb.ox[i], rb.oy);
            (cr[i], cg[i], cb[i]) = (c[0], c[1], c[2]);
        }
    }

    pub(crate) fn has_fringe(&self) -> bool {
        self.fringe.iter().any(Option::is_some)
    }

    pub(crate) fn has_finish(&self) -> bool {
        self.vignette.is_some() || self.grain.is_some()
    }
}

/// x^p for x >= 0 (cheap, no library call).
#[inline(always)]
fn fpow(x: f32, p: f32) -> f32 {
    crate::fastmath::exp2(p * crate::fastmath::log2(x.max(1e-30)))
}

#[inline(always)]
fn hash(x: i32, y: i32) -> f32 {
    let mut h = (x as u32).wrapping_mul(0x8da6_b343) ^ (y as u32).wrapping_mul(0xd816_3841);
    h ^= h >> 13;
    h = h.wrapping_mul(0x85eb_ca6b);
    h ^= h >> 16;
    (h & 0xffff) as f32 / 32767.5 - 1.0
}

#[inline(always)]
fn value_noise(x: f32, y: f32) -> f32 {
    let (xi, yi) = (x.floor() as i32, y.floor() as i32);
    let (tx, ty) = (x - xi as f32, y - yi as f32);
    let (sx, sy) = (tx * tx * (3.0 - 2.0 * tx), ty * ty * (3.0 - 2.0 * ty));
    let a = hash(xi, yi) + (hash(xi + 1, yi) - hash(xi, yi)) * sx;
    let b = hash(xi, yi + 1) + (hash(xi + 1, yi + 1) - hash(xi, yi + 1)) * sx;
    a + (b - a) * sy
}

/// Calibration: each primary's hue and saturation, as a 3×3 matrix that keeps white white.
fn calibration(l: &Look) -> Option<[[f32; 3]; 3]> {
    let v = ["red", "green", "blue"].map(|c| (l.get(&format!("cal.{c}.hue")) / 100.0, l.get(&format!("cal.{c}.sat")) / 100.0));
    if v.iter().all(|(h, s)| *h == 0.0 && *s == 0.0) {
        return None;
    }
    const Y: [f32; 3] = [0.2126, 0.7152, 0.0722];
    // Columns: where pure red / green / blue go. Hue moves a primary towards a neighbour:
    // red + → yellow (adds green), − → magenta (adds blue); green + → cyan (adds blue),
    // − → yellow (adds red); blue + → magenta (adds red), − → cyan (adds green).
    let toward = [(1usize, 2usize), (2, 0), (0, 1)];
    let mut cols = [[0f32; 3]; 3];
    for p in 0..3 {
        let (h, s) = v[p];
        let mut col = [0f32; 3];
        col[p] = 1.0;
        let (plus, minus) = toward[p];
        col[plus] += 0.35 * h.max(0.0);
        col[minus] += 0.35 * (-h).max(0.0);
        // Saturation: away from (or towards) a grey of the same brightness.
        let yc = Y[0] * col[0] + Y[1] * col[1] + Y[2] * col[2];
        let k = 1.0 + 0.6 * s;
        cols[p] = col.map(|x| yc + (x - yc) * k);
    }
    let mut m = [[0f32; 3]; 3];
    for i in 0..3 {
        for j in 0..3 {
            m[i][j] = cols[j][i];
        }
        let sum: f32 = m[i].iter().sum();
        if sum.abs() > 1e-4 {
            for j in 0..3 {
                m[i][j] /= sum;
            }
        }
    }
    Some(m)
}

/// Noise reduction for a shot's ISO: none at base ISO, rising about 8 per stop (the noise
/// reduction itself measures how noisy the photo is, so this only sets how clean to make it).
/// `crop_factor` > 1 (APS-C) counts as more gain.
pub fn auto_noise(look: &mut Look, iso: f32, crop_factor: f32) {
    let stops = ((iso.max(50.0) / 100.0).log2() + 2.0 * crop_factor.max(1.0).log2()).max(0.0);
    let lum = ((stops - 1.0) * 8.0).clamp(0.0, 60.0);
    let color = (25.0 + (stops - 4.0).max(0.0) * 5.0).clamp(25.0, 45.0);
    if let Some(v) = look.get_mut("nr.lum") {
        *v = lum.round();
    }
    if let Some(v) = look.get_mut("nr.color") {
        *v = color.round();
    }
    // Strong noise reduction softens; keep a bit more detail and sharpen edges only.
    if let Some(v) = look.get_mut("nr.lum_detail") {
        *v = 50.0;
    }
    if let Some(v) = look.get_mut("sharp.masking") {
        *v = (lum * 0.5).round().min(30.0);
    }
}

#[cfg(test)]
mod point_tests {
    use super::*;

    #[test]
    fn point_color_moves_only_the_picked_colour() {
        let mut l = Look::default();
        for (n, v) in [("pt.hue", 120.0), ("pt.sat", 80.0), ("pt.val", 60.0), ("pt.dhue", 100.0), ("pt.range", 30.0)] {
            *l.get_mut(n).unwrap() = v;
        }
        let pt = PointColor::new(&l).unwrap();
        let green = hsv_to_rgb(120.0, 0.8, 0.6);
        let (h, _, _) = rgb_to_hsv(pt.apply(green));
        assert!((h - 180.0).abs() < 1.0, "picked colour shifted by 60 degrees: {h}");
        let red = hsv_to_rgb(0.0, 0.8, 0.6);
        assert_eq!(pt.apply(red), red);
        let grey = [0.4, 0.4, 0.4];
        assert_eq!(pt.apply(grey), grey);
        *l.get_mut("pt.dhue").unwrap() = 0.0;
        assert!(PointColor::new(&l).is_none());
    }
}
