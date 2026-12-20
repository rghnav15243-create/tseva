//! TSEVA's editing pipeline (Phase 3: the basic panel).
//!
//! RAW → LibRaw (demosaic, camera white balance, camera matrix to linear sRGB, 16-bit, no
//! auto-brightening) → [`Linear`] float image → [`render`]:
//!   1. white balance tweak (temperature / tint, relative to as-shot) in linear light
//!   2. exposure (+ a fixed baseline, see [`BASELINE_EV`])
//!   3. one tone curve, as a lookup table: blacks/whites levels, shadows, highlights,
//!      contrast and a soft highlight shoulder, in a perceptual (gamma 2.2) scale
//!   4. vibrance / saturation
//!
//! Edits are non-destructive: a [`Params`] per photo, stored as text in the catalog.
//! Rendering is on the CPU with rayon; a 2-megapixel screen preview takes a few ms.

use rayon::prelude::*;
use std::path::Path;
use std::sync::OnceLock;

mod geometry;
pub mod lens;
mod ai;
mod depth;
mod lensblur;
mod genfill;
mod masks;
mod look;
mod spots;
mod denoise;
mod fastmath;
mod rows;
mod export;
mod presets;
pub mod matchlook;
pub use presets::{from_lightroom_settings, from_lightroom_xmp, lerp_params, params_for_iso, LrPreset, LrSettings};
pub use export::{export, ColorSpace, ExportOptions, Format, HdrOut, Resize, SharpenFor, TiffCompression, Watermark, WatermarkPos, find_watermark_font};
mod dng;
mod formats;
pub mod hdr;
pub mod proof;
pub mod display;
pub use dng::read_tags as read_tiff_tags;
mod nafnet;
pub use nafnet::{ai_denoise_available, denoise_planar, set_denoise_model};
mod gpu;
pub use gpu::{adapter_score, compute_device, compute_gpu_name, pick_adapter, use_gpu};
/// The GPU library, for sharing a device with [`use_gpu`].
pub use wgpu;
pub use spots::{find_source, Spot, SpotKind};
pub use look::{auto_noise, green_hue, purple_hue, Look, LOOK_NAMES};
mod cube;
pub use cube::{bake as bake_lut, display_name as lut_display_name, forget as forget_lut, import as import_lut, list as list_luts, lut_dir, named as named_lut, set_lut_dir, Cube, NOT_IN_LUT};
pub use ai::{set_ai_no_wait, set_landscape_model, set_object_segmenter, set_segmenter, Person, Segmenter, AI_KINDS, INDIVIDUAL_COLORS, LANDSCAPE_FIRST};
pub use depth::{depth_model_available, set_depth_model, set_depth_view};
pub use genfill::{find_dust, inpainter_available, set_inpainter, Fill};
pub use lensblur::{auto_focus_range, BOKEH_SHAPES};
pub use geometry::{upright, Geometry, Upright};
pub use lens::LensProfile;
pub use masks::{Dab, LocalAdj, Mask, MaskKind, Op, Part, LOCAL_NAMES};

/// Brightness added to every photo before the tone curve. A RAW file's linear data is
/// darker than the camera's own JPEG (cameras keep ~1-3 stops of highlight headroom and
/// brighten when making the JPEG); this puts our default rendering close to the camera's.
/// Calibrated against the embedded JPEGs of the test photos (`calibrate` test below).
pub const BASELINE_EV: f32 = 1.0;
const BASE_SATURATION: f32 = 1.12;

/// A point curve on 0..1 → 0..1 (display values), up to [`Curve::MAX`] points, sorted by x.
/// Interpolated with a monotone cubic, so it never overshoots between points.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Curve {
    n: u8,
    pts: [[f32; 2]; Curve::MAX],
}

impl Default for Curve {
    fn default() -> Self {
        let mut pts = [[0.0; 2]; Curve::MAX];
        pts[1] = [1.0, 1.0];
        Self { n: 2, pts }
    }
}

impl Curve {
    pub const MAX: usize = 16;

    pub fn points(&self) -> &[[f32; 2]] {
        &self.pts[..self.n as usize]
    }

    pub fn is_identity(&self) -> bool {
        self.points().iter().all(|p| (p[0] - p[1]).abs() < 1e-4)
    }

    /// Replaces the points (sorted, clamped to 0..1, at most MAX; at least two).
    pub fn set_points(&mut self, pts: &[[f32; 2]]) {
        let mut v: Vec<[f32; 2]> = pts.iter().map(|p| [p[0].clamp(0.0, 1.0), p[1].clamp(0.0, 1.0)]).collect();
        v.sort_by(|a, b| a[0].total_cmp(&b[0]));
        v.dedup_by(|a, b| (a[0] - b[0]).abs() < 1e-3);
        if v.len() < 2 {
            *self = Self::default();
            return;
        }
        v.truncate(Self::MAX);
        self.n = v.len() as u8;
        self.pts[..v.len()].copy_from_slice(&v);
    }

    /// Evaluates the curve (Fritsch–Carlson monotone cubic Hermite).
    pub fn eval(&self, x: f32) -> f32 {
        let p = self.points();
        if x <= p[0][0] {
            return p[0][1];
        }
        if x >= p[p.len() - 1][0] {
            return p[p.len() - 1][1];
        }
        let k = p.windows(2).position(|w| x < w[1][0]).unwrap_or(p.len() - 2);
        let slope = |i: usize| (p[i + 1][1] - p[i][1]) / (p[i + 1][0] - p[i][0]).max(1e-6);
        let tangent = |i: usize| -> f32 {
            if i == 0 {
                return slope(0);
            }
            if i == p.len() - 1 {
                return slope(i - 1);
            }
            let (a, b) = (slope(i - 1), slope(i));
            if a * b <= 0.0 {
                0.0
            } else {
                // Harmonic mean keeps the curve monotone.
                2.0 * a * b / (a + b)
            }
        };
        let (x0, y0, x1, y1) = (p[k][0], p[k][1], p[k + 1][0], p[k + 1][1]);
        let h = (x1 - x0).max(1e-6);
        let t = (x - x0) / h;
        let (m0, m1) = (tangent(k) * h, tangent(k + 1) * h);
        let (t2, t3) = (t * t, t * t * t);
        let y = (2.0 * t3 - 3.0 * t2 + 1.0) * y0 + (t3 - 2.0 * t2 + t) * m0 + (-2.0 * t3 + 3.0 * t2) * y1 + (t3 - t2) * m1;
        y.clamp(0.0, 1.0)
    }

    fn to_text(&self) -> String {
        self.points().iter().map(|p| format!("{}:{}", p[0], p[1])).collect::<Vec<_>>().join(",")
    }

    fn from_text(s: &str) -> Option<Self> {
        let pts: Option<Vec<[f32; 2]>> = s
            .split(',')
            .map(|xy| {
                let (x, y) = xy.split_once(':')?;
                Some([x.trim().parse().ok()?, y.trim().parse().ok()?])
            })
            .collect();
        let mut c = Self::default();
        c.set_points(&pts?);
        Some(c)
    }
}

/// The colour mixer's eight hue bands, in order around the colour wheel.
pub const HSL_BANDS: [&str; 8] = ["Red", "Orange", "Yellow", "Green", "Aqua", "Blue", "Purple", "Magenta"];
/// Band centres in degrees.
const HSL_CENTRES: [f32; 8] = [0.0, 30.0, 60.0, 120.0, 180.0, 240.0, 270.0, 300.0];

/// All develop settings. `Params::default()` = the default rendering.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Params {
    /// −100..100: cooler..warmer, relative to the camera's white balance.
    pub temp: f32,
    /// −100..100: greener..more magenta.
    pub tint: f32,
    /// Stops, −5..5.
    pub exposure: f32,
    /// −100..100 each.
    pub contrast: f32,
    pub highlights: f32,
    pub shadows: f32,
    pub whites: f32,
    pub blacks: f32,
    pub vibrance: f32,
    pub saturation: f32,
    /// Point curves: overall brightness, then red, green, blue.
    pub curve: Curve,
    pub curve_r: Curve,
    pub curve_g: Curve,
    pub curve_b: Curve,
    /// Colour mixer per band: [hue shift, saturation, luminance], each −100..100.
    pub hsl: [[f32; 3]; 8],
    /// Presence: fine detail, mid-tone local contrast, haze removal, −100..100 each.
    pub texture: f32,
    pub clarity: f32,
    pub dehaze: f32,
    /// Look: see [`PROFILES`] (stored as a number).
    pub profile: f32,
    /// 1 = black & white.
    pub bw: f32,
    /// Crop insets from each edge, as fractions of the (turned) photo.
    pub crop_l: f32,
    pub crop_t: f32,
    pub crop_r: f32,
    pub crop_b: f32,
    /// Straighten, degrees (−45..45).
    pub angle: f32,
    /// Quarter turns clockwise (0..3) and horizontal flip (0/1).
    pub rot90: f32,
    pub flip_h: f32,
    /// 1 = let the crop show empty corners instead of shrinking it to fit.
    pub no_constrain: f32,
    /// Transform, −100..100 each.
    pub tr_vertical: f32,
    pub tr_horizontal: f32,
    pub tr_aspect: f32,
    pub tr_scale: f32,
    pub tr_x: f32,
    pub tr_y: f32,
    /// Lens corrections: distortion (+ fixes barrel), vignetting (+ brightens corners) and its
    /// midpoint, red/cyan and blue/yellow fringe (lateral chromatic aberration).
    pub lens_distortion: f32,
    pub lens_vignette: f32,
    pub lens_vig_mid: f32,
    pub ca_red: f32,
    pub ca_blue: f32,
    /// 1 = apply the lens profile stored in the RAW file.
    pub lens_profile: f32,
    /// Parametric curve, Color Grading, Detail, Effects, Calibration, B&W mix.
    pub look: Look,
    /// Local adjustments.
    pub masks: Vec<Mask>,
    /// Remove / Heal / Clone / Red Eye spots.
    pub spots: Vec<Spot>,
    /// Generative Remove: painted areas filled by the inpainting model.
    pub fills: Vec<Fill>,
    /// Lens Blur brush: dabs that keep an area sharp, or (erase) blur it fully.
    pub lens_blur_dabs: Vec<masks::Dab>,
    /// A 3D LUT (`.cube` file name in the LUT folder) applied as the last colour step, at
    /// strength `lut.amount`; empty for none.
    pub lut: String,
}

/// Names of the geometry settings, in the order used by the text format.
const GEOMETRY_NAMES: [&str; 20] = [
    "crop.l", "crop.t", "crop.r", "crop.b", "angle", "rot90", "flip", "no_constrain", "tr.vertical", "tr.horizontal", "tr.aspect", "tr.scale",
    "tr.x", "tr.y", "lens.distortion", "lens.vignette", "lens.vig_mid", "ca.red", "ca.blue", "lens.profile",
];

/// Profiles: the starting look. "Camera" = learned from the camera's own JPEG.
pub const PROFILES: [&str; 4] = ["Camera", "Standard", "Vivid", "Flat"];

impl Params {
    /// (name, value) for every scalar setting, in a fixed order.
    fn scalars(&self) -> Vec<(String, f32)> {
        let mut v: Vec<(String, f32)> = [
            ("temp", self.temp),
            ("tint", self.tint),
            ("exposure", self.exposure),
            ("contrast", self.contrast),
            ("highlights", self.highlights),
            ("shadows", self.shadows),
            ("whites", self.whites),
            ("blacks", self.blacks),
            ("vibrance", self.vibrance),
            ("saturation", self.saturation),
            ("texture", self.texture),
            ("clarity", self.clarity),
            ("dehaze", self.dehaze),
            ("profile", self.profile),
            ("bw", self.bw),
        ]
        .into_iter()
        .map(|(n, v)| (n.to_string(), v))
        .collect();
        for (b, name) in HSL_BANDS.iter().enumerate() {
            for (k, kind) in ["hue", "sat", "lum"].iter().enumerate() {
                v.push((format!("{kind}.{}", name.to_ascii_lowercase()), self.hsl[b][k]));
            }
        }
        let mut me = self.clone();
        for n in GEOMETRY_NAMES {
            let val = *me.geometry_mut(n).unwrap();
            v.push((n.to_string(), val));
        }
        v
    }

    /// The unedited photo framed like this edit (same crop, turns, transform and lens
    /// corrections), so the two line up in a before/after view.
    pub fn original_framing(&self) -> Params {
        let mut o = Params::default();
        let mut me = self.clone();
        for n in GEOMETRY_NAMES {
            *o.geometry_mut(n).unwrap() = *me.geometry_mut(n).unwrap();
        }
        o
    }

    fn geometry_mut(&mut self, name: &str) -> Option<&mut f32> {
        Some(match name {
            "crop.l" => &mut self.crop_l,
            "crop.t" => &mut self.crop_t,
            "crop.r" => &mut self.crop_r,
            "crop.b" => &mut self.crop_b,
            "angle" => &mut self.angle,
            "rot90" => &mut self.rot90,
            "flip" => &mut self.flip_h,
            "no_constrain" => &mut self.no_constrain,
            "tr.vertical" => &mut self.tr_vertical,
            "tr.horizontal" => &mut self.tr_horizontal,
            "tr.aspect" => &mut self.tr_aspect,
            "tr.scale" => &mut self.tr_scale,
            "tr.x" => &mut self.tr_x,
            "tr.y" => &mut self.tr_y,
            "lens.distortion" => &mut self.lens_distortion,
            "lens.vignette" => &mut self.lens_vignette,
            "lens.vig_mid" => &mut self.lens_vig_mid,
            "ca.red" => &mut self.ca_red,
            "ca.blue" => &mut self.ca_blue,
            "lens.profile" => &mut self.lens_profile,
            _ => return None,
        })
    }

    fn scalar_mut(&mut self, name: &str) -> Option<&mut f32> {
        Some(match name {
            "temp" => &mut self.temp,
            "tint" => &mut self.tint,
            "exposure" => &mut self.exposure,
            "contrast" => &mut self.contrast,
            "highlights" => &mut self.highlights,
            "shadows" => &mut self.shadows,
            "whites" => &mut self.whites,
            "blacks" => &mut self.blacks,
            "vibrance" => &mut self.vibrance,
            "saturation" => &mut self.saturation,
            "texture" => &mut self.texture,
            "clarity" => &mut self.clarity,
            "dehaze" => &mut self.dehaze,
            "profile" => &mut self.profile,
            "bw" => &mut self.bw,
            n if GEOMETRY_NAMES.contains(&n) => return self.geometry_mut(n),
            _ => {
                let (kind, band) = name.split_once('.')?;
                let k = ["hue", "sat", "lum"].iter().position(|x| *x == kind)?;
                let b = HSL_BANDS.iter().position(|x| x.eq_ignore_ascii_case(band))?;
                &mut self.hsl[b][k]
            }
        })
    }

    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    fn curves_mut(&mut self) -> [(&'static str, &mut Curve); 4] {
        [("curve", &mut self.curve), ("curve.r", &mut self.curve_r), ("curve.g", &mut self.curve_g), ("curve.b", &mut self.curve_b)]
    }

    /// Compact text for the catalog, e.g. `exposure=0.5;shadows=30;curve=0:0,0.5:0.6,1:1`.
    /// Only settings that differ from the default.
    pub fn to_text(&self) -> String {
        let mut parts: Vec<String> = self.scalars().into_iter().filter(|(_, v)| *v != 0.0).map(|(n, v)| format!("{n}={v}")).collect();
        let mut me = self.clone();
        for (name, c) in me.curves_mut() {
            if *c != Curve::default() {
                parts.push(format!("{name}={}", c.to_text()));
            }
        }
        for (n, v) in self.look.changed() {
            parts.push(format!("{n}={v}"));
        }
        for m in &self.masks {
            parts.push(format!("mask={}", m.to_text()));
        }
        for s in &self.spots {
            parts.push(format!("spot={}", s.to_text()));
        }
        for f in &self.fills {
            parts.push(format!("fill={}", f.to_text()));
        }
        if !self.lens_blur_dabs.is_empty() {
            parts.push(format!("lbdabs={}", masks::dabs_to_text(&self.lens_blur_dabs)));
        }
        if !self.lut.is_empty() {
            parts.push(format!("lut={}", self.lut.replace([';', '='], "_")));
        }
        parts.join(";")
    }

    /// Unknown names are ignored, so older versions can read newer edits.
    pub fn from_text(s: &str) -> Self {
        let mut p = Self::default();
        for kv in s.split(';') {
            let Some((k, v)) = kv.split_once('=') else { continue };
            let k = k.trim();
            if k == "mask" {
                if let Some(m) = Mask::from_text(v) {
                    p.masks.push(m);
                }
            } else if k == "spot" {
                if let Some(s) = Spot::from_text(v) {
                    p.spots.push(s);
                }
            } else if k == "fill" {
                if let Some(f) = Fill::from_text(v) {
                    p.fills.push(f);
                }
            } else if k == "lbdabs" {
                p.lens_blur_dabs = masks::dabs_from_text(v);
            } else if k == "lut" {
                p.lut = v.trim().to_string();
            } else if k.starts_with("curve") {
                if let (Some(c), Some((_, slot))) = (Curve::from_text(v), p.curves_mut().into_iter().find(|(n, _)| *n == k)) {
                    *slot = c;
                }
            } else if let (Some(f), Ok(v)) = (p.scalar_mut(k), v.trim().parse::<f32>()) {
                *f = v;
            } else if let (Some(f), Ok(v)) = (p.look.get_mut(k), v.trim().parse::<f32>()) {
                *f = v;
            }
        }
        p
    }

    fn has_hsl(&self) -> bool {
        self.hsl.iter().flatten().any(|v| *v != 0.0)
    }
}

/// Linear-light sRGB image, interleaved RGB, 1.0 = sensor white, plus the camera look
/// used as the starting point for this photo.
pub struct Linear {
    pub width: u32,
    pub height: u32,
    pub data: Vec<f32>,
    pub look: CameraLook,
    /// log2 of (as-shot red/blue gain ÷ daylight red/blue gain), for Kelvin display.
    pub wb_delta: Option<f32>,
    /// The RAW file this came from (for the saved AI masks).
    pub source: Option<std::path::PathBuf>,
    /// The lens's own correction profile from the RAW file (Sony ARW).
    pub lens: Option<std::sync::Arc<lens::LensProfile>>,
    // Computed on first use of Texture / Clarity / Dehaze, then reused for every render.
    fine: OnceLock<Vec<f32>>,
    coarse: OnceLock<Grid>,
    haze: OnceLock<Haze>,
    /// Long side of the full-size photo (0 when unknown), for Generative Remove's detail.
    pub full_long: u32,
    /// AI masks (Subject, People, Sky, Animals, the landscape kinds), made on first use.
    ai: [OnceLock<Option<Grid>>; ai::N_KINDS],
    /// Depth map (1 = near), made on first use.
    depth: OnceLock<Option<Grid>>,
    /// The photo after Generative Remove and Lens Blur, for the settings it was made with.
    pre: std::sync::Mutex<Option<(u64, std::sync::Arc<Linear>)>>,
    extra: ai::AiExtra,
    look_cache: look::LookCache,
}

impl Linear {
    pub fn new(width: u32, height: u32, data: Vec<f32>, look: CameraLook) -> Self {
        Self { width, height, data, look, wb_delta: None, source: None, lens: None, full_long: 0, fine: OnceLock::new(), coarse: OnceLock::new(), haze: OnceLock::new(), ai: Default::default(), depth: OnceLock::new(), pre: Default::default(), extra: Default::default(), look_cache: Default::default() }
    }

    /// A copy without the cached effect maps.
    pub fn copy(&self) -> Self {
        let mut c = Self::new(self.width, self.height, self.data.clone(), self.look.clone());
        c.wb_delta = self.wb_delta;
        c.source = self.source.clone();
        c.lens = self.lens.clone();
        c.full_long = self.full_long;
        c
    }

    /// Average linear colour (before white balance) around (fx, fy), 0..1 of the image.
    pub fn sample_at(&self, fx: f32, fy: f32, radius: u32) -> [f32; 3] {
        let (w, h) = (self.width as i64, self.height as i64);
        let (cx, cy) = ((fx * w as f32) as i64, (fy * h as f32) as i64);
        let r = radius as i64;
        let mut acc = [0f32; 3];
        let mut n = 0.0;
        for y in (cy - r).max(0)..=(cy + r).min(h - 1) {
            for x in (cx - r).max(0)..=(cx + r).min(w - 1) {
                let i = ((y * w + x) * 3) as usize;
                for k in 0..3 {
                    acc[k] += self.data[i + k];
                }
                n += 1.0;
            }
        }
        acc.map(|v| v / f32::max(n, 1.0))
    }
}

/// The photo's default rendering: per channel, linear value → display value (0..1).
///
/// Learned from the camera's own JPEG embedded in the RAW, so "no edits" looks exactly like
/// the photo in the Library (same contrast, colour and brightness as the camera made it).
/// The two images don't need to line up: each channel's *distribution* of values is matched
/// (histogram matching), so it works with any preview size, crop or orientation.
/// Above the point where the camera JPEG clips, the curve keeps rising gently towards white
/// instead of going flat, so Highlights can still bring back detail the JPEG lost.
#[derive(Clone)]
pub struct CameraLook {
    luts: [Vec<f32>; 3],
    /// Extra saturation on top (only for the fallback model, which lacks the camera's).
    base_sat: f32,
    pub from_camera: bool,
}

impl CameraLook {
    /// Fallback when there's no embedded JPEG: a generic filmic curve.
    pub fn model() -> Self {
        let gain = 2f32.powf(BASELINE_EV);
        let lut: Vec<f32> = (0..LUT_SIZE).map(|i| model_tone(lut_x(i) * gain)).collect();
        Self { luts: [lut.clone(), lut.clone(), lut], base_sat: BASE_SATURATION, from_camera: false }
    }

    /// For JPEG/PNG/TIFF/HEIC photos: plain sRGB encoding, so "no edits" shows the file
    /// exactly as it is (its pixels are the sRGB-decoded file, see `decode_with`).
    pub fn srgb() -> Self {
        let lut: Vec<f32> = (0..LUT_SIZE)
            .map(|i| {
                let v = lut_x(i).min(1.0);
                if v <= 0.003_130_8 { v * 12.92 } else { 1.055 * v.powf(1.0 / 2.4) - 0.055 }
            })
            .collect();
        Self { luts: [lut.clone(), lut.clone(), lut], base_sat: 1.0, from_camera: true }
    }

    /// Matches `img`'s per-channel distribution to the camera JPEG (`rgb`, 8-bit RGB).
    pub fn from_jpeg(img_data: &[f32], rgb: &[u8]) -> Option<Self> {
        let step_a = (img_data.len() / 3 / 200_000).max(1);
        let step_b = (rgb.len() / 3 / 200_000).max(1);
        let mut luts: [Vec<f32>; 3] = Default::default();
        for k in 0..3 {
            let mut xs: Vec<f32> = img_data.chunks_exact(3).step_by(step_a).map(|c| c[k]).collect();
            let mut js: Vec<f32> = rgb.chunks_exact(3).step_by(step_b).map(|c| c[k] as f32 / 255.0).collect();
            if xs.len() < 1000 || js.len() < 1000 {
                return None;
            }
            xs.sort_by(f32::total_cmp);
            js.sort_by(f32::total_cmp);
            // Quantile pairs (x rising, j never falling).
            const Q: usize = 400;
            let mut pairs: Vec<(f32, f32)> = Vec::with_capacity(Q + 2);
            for q in 0..=Q {
                let x = xs[(xs.len() - 1) * q / Q];
                let j = js[(js.len() - 1) * q / Q];
                match pairs.last() {
                    Some(&(px, pj)) if x <= px * 1.0005 + 1e-6 => {
                        // Same input value: keep the highest output seen for it.
                        let last = pairs.len() - 1;
                        pairs[last].1 = pj.max(j);
                    }
                    _ => pairs.push((x, j.max(pairs.last().map_or(0.0, |p| p.1)))),
                }
            }
            // Cut where the camera clipped; above that, a soft shoulder of our own.
            let clip = pairs.iter().position(|p| p.1 >= 0.985).unwrap_or(pairs.len());
            pairs.truncate(clip.max(2));
            if pairs.len() < 8 {
                return None;
            }
            let (xa, ja) = *pairs.last().unwrap();
            let (xb, jb) = pairs[pairs.len().saturating_sub(6)];
            // Slope in log2(x) at the end point, carried into the shoulder.
            let slope = ((ja - jb) / (xa / xb.max(1e-6)).log2().max(1e-3)).max(0.02);
            let c = (slope / (1.0 - ja).max(0.01)).clamp(0.3, 8.0);
            let eval = |x: f32| -> f32 {
                if x >= xa {
                    let t = (x / xa).log2();
                    return 1.0 - (1.0 - ja) * (-c * t).exp();
                }
                let i = pairs.partition_point(|p| p.0 <= x);
                if i == 0 {
                    let (x0, j0) = pairs[0];
                    return j0 * (x / x0.max(1e-6)).clamp(0.0, 1.0);
                }
                let (x0, j0) = pairs[i - 1];
                let (x1, j1) = pairs[i];
                j0 + (j1 - j0) * (x - x0) / (x1 - x0).max(1e-9)
            };
            luts[k] = (0..LUT_SIZE).map(|i| eval(lut_x(i)).clamp(0.0, 1.0)).collect();
        }
        Some(Self { luts, base_sat: 1.0, from_camera: true })
    }

    #[inline]
    fn at(&self, k: usize, x: f32) -> f32 {
        lut_at(&self.luts[k], x)
    }
}

/// Decodes the camera's embedded JPEG (a small one is plenty) to 8-bit RGB.
fn embedded_rgb(raw: &mut tseva_raw::RawFile) -> Option<Vec<u8>> {
    match raw.preview_for_width(800).ok()? {
        tseva_raw::Preview::Jpeg(bytes) => Some(image::load_from_memory(&bytes).ok()?.to_rgb8().into_raw()),
        tseva_raw::Preview::Rgb8 { data, .. } => Some(data),
    }
}

#[derive(Debug)]
pub enum Error {
    Raw(tseva_raw::Error),
    Image(image::ImageError),
    Io(std::io::Error),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Raw(e) => write!(f, "{e}"),
            Error::Image(e) => write!(f, "{e}"),
            Error::Io(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<tseva_raw::Error> for Error {
    fn from(e: tseva_raw::Error) -> Self {
        Error::Raw(e)
    }
}

/// Decodes a RAW file to linear light. `max_edge`: shrink so the long side is at most this
/// (0 = full size). Anything up to ~3000 px uses LibRaw's fast half-size mode.
pub fn load(path: &Path, max_edge: u32) -> Result<Linear, Error> {
    let lin = decode(path, max_edge)?;
    Ok(if max_edge != 0 { shrink(lin, max_edge) } else { lin })
}

/// Like [`load`], with this photo's AI Denoise (if any) mixed in. Editing and export use this.
pub fn load_edit(path: &Path, max_edge: u32, p: &Params) -> Result<Linear, Error> {
    let amount = p.look.get("nr.ai") / 100.0;
    if amount > 0.0 {
        if let Some((gain, net)) = ai_cache_read(path) {
            let mut lin = decode(path, 0)?;
            if net.len() == lin.data.len() {
                nafnet::mix(&mut lin.data, &net, gain, amount);
                return Ok(if max_edge != 0 { shrink(lin, max_edge) } else { lin });
            }
        }
    }
    load(path, max_edge)
}

static AI_DIR: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();

/// Where AI Denoise results are kept (set once by the app).
pub fn set_ai_denoise_dir(dir: std::path::PathBuf) {
    let _ = AI_DIR.set(dir);
}

/// The AI Denoise result file for a RAW: named from its path, size and date, so an edited
/// or replaced file isn't matched with an old result.
fn ai_cache_path(raw: &Path) -> Option<std::path::PathBuf> {
    Some(AI_DIR.get()?.join(format!("{}.lumdn", file_key(raw)?)))
}

/// A name for a RAW file's saved results: from its path, size and date.
fn file_key(raw: &Path) -> Option<String> {
    let meta = std::fs::metadata(raw).ok()?;
    let mtime = meta.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs();
    let mut h: u64 = 0xcbf29ce484222325;
    for b in raw.to_string_lossy().bytes().chain(meta.len().to_le_bytes()).chain(mtime.to_le_bytes()) {
        h = (h ^ b as u64).wrapping_mul(0x100000001b3);
    }
    Some(format!("{h:016x}"))
}

static MASK_DIR: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();

/// Where found AI masks (Subject, People, Sky, Animals) are saved, so reopening a photo
/// doesn't search it again (set once by the app).
pub fn set_ai_mask_dir(dir: std::path::PathBuf) {
    let _ = MASK_DIR.set(dir);
}

/// The saved AI mask file for this image's RAW and a mask kind.
pub(crate) fn ai_mask_path(img: &Linear, kind: u8) -> Option<std::path::PathBuf> {
    Some(MASK_DIR.get()?.join(format!("{}-{kind}.lumai", file_key(img.source.as_ref()?)?)))
}

/// A saved AI result for this image's RAW, by name (depth map, objects, fills).
pub(crate) fn ai_file(img: &Linear, name: &str) -> Option<std::path::PathBuf> {
    Some(MASK_DIR.get()?.join(format!("{}-{name}.lumai", file_key(img.source.as_ref()?)?)))
}

/// True when this RAW already has an AI Denoise result.
pub fn has_ai_denoise(raw: &Path) -> bool {
    ai_cache_path(raw).is_some_and(|p| p.is_file())
}

/// Deletes this RAW's AI Denoise result.
pub fn remove_ai_denoise(raw: &Path) {
    if let Some(p) = ai_cache_path(raw) {
        let _ = std::fs::remove_file(p);
    }
}

fn ai_cache_read(raw: &Path) -> Option<(f32, Vec<f32>)> {
    let bytes = std::fs::read(ai_cache_path(raw)?).ok()?;
    if bytes.len() < 12 || &bytes[..6] != b"LUMDN1" {
        return None;
    }
    let gain = f32::from_le_bytes(bytes[8..12].try_into().ok()?);
    let v = bytes[12..].par_chunks_exact(2).map(|b| u16::from_le_bytes([b[0], b[1]]) as f32 / 65535.0).collect();
    Some((gain, v))
}

/// Runs AI Denoise on a RAW (full size, on the graphics card) and keeps the result for
/// [`load_edit`] and export. `progress(done, total)` is called per tile.
pub fn ai_denoise_file(raw: &Path, progress: &dyn Fn(usize, usize)) -> Result<(), Error> {
    let lin = decode(raw, 0)?;
    let (gain, out) = nafnet::denoise_image(&lin.data, lin.width as usize, lin.height as usize, progress)
        .ok_or_else(|| Error::Io(std::io::Error::other("AI Denoise needs a graphics card that can run it")))?;
    let path = ai_cache_path(raw).ok_or_else(|| Error::Io(std::io::Error::other("no place to keep the result")))?;
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d).map_err(Error::Io)?;
    }
    let mut bytes = Vec::with_capacity(12 + out.len() * 2);
    bytes.extend_from_slice(b"LUMDN1\0\0");
    bytes.extend_from_slice(&gain.to_le_bytes());
    let q: Vec<u8> = out.par_iter().flat_map_iter(|v| ((v.clamp(0.0, 1.0) * 65535.0).round() as u16).to_le_bytes()).collect();
    bytes.extend_from_slice(&q);
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, &bytes).map_err(Error::Io)?;
    std::fs::rename(&tmp, &path).map_err(Error::Io)?;
    Ok(())
}

/// Like [`load`] but without the final shrink (half size only when that's still ≥ `max_edge`).
fn decode(path: &Path, max_edge: u32) -> Result<Linear, Error> {
    decode_with(path, |info| max_edge != 0 && max_edge * 2 <= info.width.max(info.height)).map(|d| d.0)
}

/// Decodes at half size when `half(info)` says so; also returns the file's metadata.
fn decode_with(path: &Path, half: impl FnOnce(&tseva_raw::RawInfo) -> bool) -> Result<(Linear, tseva_raw::RawInfo, tseva_raw::RawMeta), Error> {
    let mut raw = tseva_raw::RawFile::open(path)?;
    let info = raw.info();
    let meta = raw.meta();
    if raw.is_bitmap() {
        // JPEG/PNG/TIFF/HEIC: already rendered, so no camera look and no baseline; white
        // balance is relative (no `wb_delta`), as in Lightroom.
        let (w, h, data) = raw.bitmap_linear(half(&info))?;
        let mut lin = Linear::new(w, h, data, CameraLook::srgb());
        lin.source = Some(path.to_path_buf());
        lin.full_long = info.width.max(info.height);
        return Ok((lin, info, meta));
    }
    if raw.is_linear() {
        // A merged photo (TSEVA's linear DNG): already linear, white-balanced floats with
        // highlights above 1.0 kept; its look is learned from its preview, like a RAW's.
        let (w, h, data) = raw.linear_rgb(half(&info)).expect("linear DNG")?;
        let look = embedded_rgb(&mut raw).and_then(|j| CameraLook::from_jpeg(&data, &j)).unwrap_or_else(CameraLook::model);
        let mut lin = Linear::new(w, h, data, look);
        lin.source = Some(path.to_path_buf());
        let (c, d) = (info.camera_wb, info.daylight_wb);
        if c[0] > 0.0 && c[2] > 0.0 && d[0] > 0.0 && d[2] > 0.0 {
            lin.wb_delta = Some(((c[0] / c[2]) / (d[0] / d[2])).log2());
        }
        return Ok((lin, info, meta));
    }
    let jpeg = embedded_rgb(&mut raw);
    let half = half(&info);
    let img = raw.develop(&tseva_raw::DevelopOptions {
        half_size: half,
        linear: true,
        color_space: tseva_raw::ColorSpace::Srgb,
        use_camera_wb: true,
    })?;
    let k = 2f32.powf(camera_offset_ev(&info.make)) / 65535.0;
    let data: Vec<f32> = img.data.par_iter().map(|&v| v as f32 * k).collect();
    let look = jpeg.and_then(|j| CameraLook::from_jpeg(&data, &j)).unwrap_or_else(CameraLook::model);
    let mut lin = Linear::new(img.width, img.height, data, look);
    lin.source = Some(path.to_path_buf());
    lin.full_long = info.width.max(info.height);
    lin.lens = lens::LensProfile::from_raw(path).map(std::sync::Arc::new);
    let (c, d) = (info.camera_wb, info.daylight_wb);
    if c[0] > 0.0 && c[2] > 0.0 && d[0] > 0.0 && d[2] > 0.0 {
        lin.wb_delta = Some(((c[0] / c[2]) / (d[0] / d[2])).log2());
    }
    Ok((lin, info, meta))
}

/// Extra brightness per camera brand, on top of [`BASELINE_EV`], so the default rendering
/// matches the camera's JPEG. Measured on test photos: Canon R10 files came out ~0.5 stop
/// darker than Sony's relative to their own JPEGs (Canon keeps more highlight headroom).
fn camera_offset_ev(make: &str) -> f32 {
    if make.to_ascii_lowercase().contains("canon") {
        0.5
    } else {
        0.0
    }
}

/// Box-filter downscale by a whole factor so the long side is ≤ `max_edge`.
pub fn shrink(img: Linear, max_edge: u32) -> Linear {
    let f = img.width.max(img.height).div_ceil(max_edge.max(1)) as usize;
    if f <= 1 {
        return img;
    }
    let (w, h) = (img.width as usize / f, img.height as usize / f);
    let src_w = img.width as usize;
    let mut data = vec![0f32; w * h * 3];
    data.par_chunks_mut(w * 3).enumerate().for_each(|(y, row)| {
        let inv = 1.0 / (f * f) as f32;
        for x in 0..w {
            let mut acc = [0f32; 3];
            for dy in 0..f {
                let base = ((y * f + dy) * src_w + x * f) * 3;
                for dx in 0..f {
                    let i = base + dx * 3;
                    acc[0] += img.data[i];
                    acc[1] += img.data[i + 1];
                    acc[2] += img.data[i + 2];
                }
            }
            row[x * 3] = acc[0] * inv;
            row[x * 3 + 1] = acc[1] * inv;
            row[x * 3 + 2] = acc[2] * inv;
        }
    });
    let mut out = Linear::new(w as u32, h as u32, data, img.look);
    out.wb_delta = img.wb_delta;
    out.source = img.source.clone();
    out.lens = img.lens.clone();
    out.full_long = img.full_long;
    out
}

/// Per-channel multipliers for the temperature/tint sliders, normalised so neutral
/// greys keep their brightness.
pub fn wb_gains(temp: f32, tint: f32) -> [f32; 3] {
    // ±100 temperature = ±1 stop between red and blue; ±100 tint = ±0.5 stop of green.
    let t = temp / 100.0;
    let g = 2f32.powf(-tint / 100.0 * 0.5);
    let (r, b) = (2f32.powf(t * 0.5), 2f32.powf(-t * 0.5));
    let y = 0.2126 * r + 0.7152 * g + 0.0722 * b;
    [r / y, g / y, b / y]
}

const LUT_SIZE: usize = 4096;
/// Lookup tables cover linear values 0..LUT_MAX, indexed by sqrt for precision in the shadows.
const LUT_MAX: f32 = 16.0;

#[inline]
fn lut_x(i: usize) -> f32 {
    let s = i as f32 / (LUT_SIZE - 1) as f32;
    s * s * LUT_MAX
}

/// The fallback look: linear value → display value with a filmic shoulder.
fn model_tone(x: f32) -> f32 {
    let mut u = x.max(0.0).powf(1.0 / 2.2);
    let pivot = 0.45;
    let g = 1.12;
    if u > 0.0 && u < pivot {
        u = pivot * (u / pivot).powf(g);
    } else if (pivot..1.0).contains(&u) {
        u = 1.0 - (1.0 - pivot) * ((1.0 - u) / (1.0 - pivot)).powf(g);
    }
    let knee = 0.8;
    if u > knee {
        u = knee + (1.0 - knee) * ((u - knee) / (1.0 - knee)).tanh();
    }
    u.clamp(0.0, 1.0)
}

/// The Tone sliders and the master curve, on display values: all zero = no change.
fn adjust(mut u: f32, p: &Params, pc: &look::ParamCurve) -> f32 {
    // Whites and Blacks set the ends of the range, as in Lightroom: Whites works on the top
    // tones (up: more clip to white; down: whites turn grey), Blacks on the bottom ones
    // (down: more clip to black; up: blacks lift). Mid-tones barely move.
    // (Highlights and Shadows are local, in `Prepared::local`.)
    let uc = u.clamp(0.0, 1.0);
    let w = p.whites / 100.0;
    u += if w > 0.0 { 0.32 } else { 0.28 } * w * uc * uc * uc;
    let b = p.blacks / 100.0;
    let d = 1.0 - uc;
    u += if b < 0.0 { 0.16 } else { 0.10 } * b * d * d * d;
    // Contrast: power curves around a pivot near middle grey.
    if p.contrast != 0.0 {
        let pivot = 0.45;
        let g = 2f32.powf(p.contrast / 100.0 * 0.7);
        if u > 0.0 && u < pivot {
            u = pivot * (u / pivot).powf(g);
        } else if (pivot..1.0).contains(&u) {
            u = 1.0 - (1.0 - pivot) * ((1.0 - u) / (1.0 - pivot)).powf(g);
        }
    }
    p.curve.eval(pc.apply(u.clamp(0.0, 1.0)))
}

fn lut_pairs(luts: &[Vec<f32>; 3]) -> [Vec<[f32; 2]>; 3] {
    std::array::from_fn(|k| (0..LUT_SIZE).map(|i| [luts[k][i], luts[k].get(i + 1).map_or(0.0, |n| n - luts[k][i])]).collect())
}

/// Per channel: linear value (before exposure) → final display value.
fn channel_luts(look: &CameraLook, p: &Params) -> [Vec<f32>; 3] {
    let gain = 2f32.powf(p.exposure);
    let pc = look::ParamCurve::new(&p.look);
    let plain = p.whites == 0.0 && p.blacks == 0.0 && p.contrast == 0.0 && p.curve.is_identity() && pc.is_identity();
    std::array::from_fn(|k| {
        (0..LUT_SIZE)
            .map(|i| {
                let u = look.at(k, lut_x(i) * gain);
                if plain { u } else { adjust(u, p, &pc) }
            })
            .collect()
    })
}

#[inline]
fn lut_at(lut: &[f32], x: f32) -> f32 {
    let f = (x.max(0.0) / LUT_MAX).sqrt().min(1.0) * (LUT_SIZE - 1) as f32;
    let i = f as usize;
    if i + 1 >= LUT_SIZE {
        return lut[LUT_SIZE - 1];
    }
    let t = f - i as f32;
    lut[i] + (lut[i + 1] - lut[i]) * t
}

/// A 0..1 → 0..1 curve sampled for per-pixel lookup.
struct SmallLut(Vec<f32>);

impl SmallLut {
    const N: usize = 1024;
    fn new(c: &Curve) -> Self {
        Self((0..Self::N).map(|i| c.eval(i as f32 / (Self::N - 1) as f32)).collect())
    }
    #[inline]
    fn at(&self, v: f32) -> f32 {
        let f = v.clamp(0.0, 1.0) * (Self::N - 1) as f32;
        let i = (f as usize).min(Self::N - 2);
        let t = f - i as f32;
        self.0[i] + (self.0[i + 1] - self.0[i]) * t
    }
}

/// Precomputed per-band weights over the hue circle (in 1° steps): for each degree, the
/// band(s) it belongs to, blending linearly between neighbouring band centres.
fn hsl_shift(p: &Params) -> Vec<[f32; 3]> {
    (0..360)
        .map(|deg| {
            let h = deg as f32;
            let mut acc = [0f32; 3];
            for b in 0..8 {
                let c = HSL_CENTRES[b];
                let next = HSL_CENTRES[(b + 1) % 8] + if b == 7 { 360.0 } else { 0.0 };
                let prev = HSL_CENTRES[(b + 7) % 8] - if b == 0 { 360.0 } else { 0.0 };
                // Signed distance on the circle.
                let mut d = h - c;
                if d > 180.0 {
                    d -= 360.0;
                }
                if d < -180.0 {
                    d += 360.0;
                }
                let w = if d >= 0.0 { 1.0 - d / (next - c) } else { 1.0 - (-d) / (c - prev) };
                if w > 0.0 {
                    for k in 0..3 {
                        acc[k] += w * p.hsl[b][k] / 100.0;
                    }
                }
            }
            acc
        })
        .collect()
}

#[inline(always)]
pub(crate) fn rgb_to_hsv(c: [f32; 3]) -> (f32, f32, f32) {
    let mx = c[0].max(c[1]).max(c[2]);
    let mn = c[0].min(c[1]).min(c[2]);
    let d = mx - mn;
    if d <= 1e-6 || mx <= 0.0 {
        return (0.0, 0.0, mx);
    }
    // (g - b) / d is in -1..1, so "rem_euclid(6)" is just "add 6 if negative".
    let h = if mx == c[0] {
        let v = (c[1] - c[2]) / d;
        if v < 0.0 { v + 6.0 } else { v }
    } else if mx == c[1] {
        (c[2] - c[0]) / d + 2.0
    } else {
        (c[0] - c[1]) / d + 4.0
    };
    (h * 60.0, d / mx, mx)
}

#[inline(always)]
fn hsv_to_rgb(h: f32, s: f32, v: f32) -> [f32; 3] {
    // Hue is nearly always in range already: skip the (slow) remainder then.
    let h = if (0.0..360.0).contains(&h) { h } else { h.rem_euclid(360.0) } / 60.0;
    let c = v * s;
    let sector = (h as u32).min(5);
    // h % 2 without a library call (the integer part of h is below 6, so this is exact).
    let x = c * (1.0 - (h - (sector & !1) as f32 - 1.0).abs());
    let m = v - c;
    let (r, g, b) = match sector {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    [r + m, g + m, b + m]
}

// ---------- Local adjustments: Texture, Clarity, Dehaze ----------

/// A small, smooth map over the image (bilinear lookup with 0..1 coordinates).
#[derive(Clone)]
pub(crate) struct Grid {
    pub(crate) w: usize,
    pub(crate) h: usize,
    pub(crate) data: Vec<f32>,
}

impl Grid {
    #[inline]
    pub(crate) fn at(&self, fx: f32, fy: f32) -> f32 {
        let gx = (fx * self.w as f32 - 0.5).clamp(0.0, (self.w - 1) as f32);
        let gy = (fy * self.h as f32 - 0.5).clamp(0.0, (self.h - 1) as f32);
        let (x0, y0) = (gx as usize, gy as usize);
        let (x1, y1) = ((x0 + 1).min(self.w - 1), (y0 + 1).min(self.h - 1));
        let (tx, ty) = (gx - x0 as f32, gy - y0 as f32);
        let r0 = self.data[y0 * self.w + x0] * (1.0 - tx) + self.data[y0 * self.w + x1] * tx;
        let r1 = self.data[y1 * self.w + x0] * (1.0 - tx) + self.data[y1 * self.w + x1] * tx;
        r0 * (1.0 - ty) + r1 * ty
    }
}

struct Haze {
    /// Local "dark channel" (how much grey veil there is), smoothed.
    dark: Grid,
    /// Brightness of the haze / sky.
    air: f32,
}

#[inline(always)]
fn log_lum(px: &[f32]) -> f32 {
    fastmath::log2((0.2126 * px[0] + 0.7152 * px[1] + 0.0722 * px[2]).max(1e-5))
}

/// Clarity works mostly on the mid-tones (deep shadows and bright highlights less).
#[inline(always)]
fn clarity_weight(lum: f32) -> f32 {
    let t = (lum + 2.5) / 3.0;
    fastmath::exp2(-(t * t) * std::f32::consts::LOG2_E)
}

/// Two passes of a box blur with radius `r` (close to a Gaussian).
pub(crate) fn blur(data: &mut [f32], w: usize, h: usize, r: usize) {
    if w == 0 || h == 0 {
        return;
    }
    if w * h >= gpu::MIN_PIXELS {
        if let Some(v) = gpu::gpu().and_then(|g| g.blur(data, w, h, r)) {
            data.copy_from_slice(&v);
            return;
        }
    }
    blur_cpu(data, w, h, r);
}

/// [`blur`] on the CPU.
pub(crate) fn blur_cpu(data: &mut [f32], w: usize, h: usize, r: usize) {
    if w == 0 || h == 0 {
        return;
    }
    // Box blur twice ≈ Gaussian. Running sums, so the cost doesn't grow with the radius;
    // rows in parallel, then columns in parallel strips (cache-friendly).
    for _ in 0..2 {
        data.par_chunks_mut(w).for_each_init(
            || vec![0f32; w + 1],
            |pre, row| {
                for (x, &v) in row.iter().enumerate() {
                    pre[x + 1] = pre[x] + v;
                }
                for x in 0..w {
                    let (a, b) = (x.saturating_sub(r), (x + r).min(w - 1));
                    row[x] = (pre[b + 1] - pre[a]) / (b - a + 1) as f32;
                }
            },
        );
        const STRIP: usize = 64;
        let src = &*data;
        let cols: Vec<(usize, Vec<f32>)> = (0..w.div_ceil(STRIP))
            .into_par_iter()
            .map(|s| {
                let (x0, x1) = (s * STRIP, ((s + 1) * STRIP).min(w));
                let n = x1 - x0;
                let mut out = vec![0f32; n * h];
                let mut sum = vec![0f32; n];
                // Window [y - r, y + r], clamped to the image.
                for y in 0..r.min(h - 1) + 1 {
                    for (k, s) in sum.iter_mut().enumerate() {
                        *s += src[y * w + x0 + k];
                    }
                }
                for y in 0..h {
                    let (a, b) = (y.saturating_sub(r), (y + r).min(h - 1));
                    let inv = 1.0 / (b - a + 1) as f32;
                    for k in 0..n {
                        out[y * n + k] = sum[k] * inv;
                    }
                    // Slide: add row b + 1, drop row a (if y + 1 - r > a).
                    if b + 1 < h {
                        for (k, s) in sum.iter_mut().enumerate() {
                            *s += src[(b + 1) * w + x0 + k];
                        }
                    }
                    if y + 1 > r {
                        for (k, s) in sum.iter_mut().enumerate() {
                            *s -= src[a * w + x0 + k];
                        }
                    }
                }
                (x0, out)
            })
            .collect();
        for (x0, out) in cols {
            let n = out.len() / h;
            for y in 0..h {
                data[y * w + x0..y * w + x0 + n].copy_from_slice(&out[y * n..y * n + n]);
            }
        }
    }
}

/// Runs `f`, printing how long it took when $TSEVA_TIMING is set (for profiling).
pub(crate) fn timed<T>(what: &str, f: impl FnOnce() -> T) -> T {
    if std::env::var_os("TSEVA_TIMING").is_none() {
        return f();
    }
    let t = std::time::Instant::now();
    let v = f();
    eprintln!("  {what}: {:?}", t.elapsed());
    v
}

/// Averages `f(pixel)` over cells so the long side is ~320 cells.
fn to_grid(img: &Linear, f: impl Fn(&[f32]) -> f32 + Sync) -> Grid {
    let (iw, ih) = (img.width as usize, img.height as usize);
    let c = iw.max(ih).div_ceil(320).max(1);
    let (w, h) = (iw.div_ceil(c), ih.div_ceil(c));
    let mut data = vec![0f32; w * h];
    data.par_chunks_mut(w).enumerate().for_each(|(gy, row)| {
        for (gx, o) in row.iter_mut().enumerate() {
            let (mut acc, mut n) = (0.0, 0.0);
            for y in gy * c..((gy + 1) * c).min(ih) {
                for x in gx * c..((gx + 1) * c).min(iw) {
                    let i = (y * iw + x) * 3;
                    acc += f(&img.data[i..i + 3]);
                    n += 1.0;
                }
            }
            *o = acc / f32::max(n, 1.0);
        }
    });
    Grid { w, h, data }
}

impl Linear {
    /// Blurred log-luminance at full resolution (radius ~0.12% of the long side).
    fn fine(&self) -> &[f32] {
        self.fine.get_or_init(|| timed("texture map", || {
            let (w, h) = (self.width as usize, self.height as usize);
            let mut l: Vec<f32> = self.data.par_chunks(3).map(log_lum).collect();
            let r = ((w.max(h) as f32 * 0.0012).round() as usize).max(1);
            blur(&mut l, w, h, r);
            l
        }))
    }

    /// Strongly blurred log-luminance (radius ~2% of the long side), as a small grid.
    fn coarse(&self) -> &Grid {
        self.coarse.get_or_init(|| timed("tone map", || {
            let mut g = to_grid(self, log_lum);
            blur(&mut g.data, g.w, g.h, 4);
            g
        }))
    }

    fn haze(&self) -> &Haze {
        self.haze.get_or_init(|| timed("haze map", || {
            let mut g = to_grid(self, |p| p[0].min(p[1]).min(p[2]));
            // Local minimum, then smooth: the veil, without the objects' own colour.
            let src = g.data.clone();
            for y in 0..g.h {
                for x in 0..g.w {
                    let mut m = f32::MAX;
                    for yy in y.saturating_sub(2)..=(y + 2).min(g.h - 1) {
                        for xx in x.saturating_sub(2)..=(x + 2).min(g.w - 1) {
                            m = m.min(src[yy * g.w + xx]);
                        }
                    }
                    g.data[y * g.w + x] = m;
                }
            }
            blur(&mut g.data, g.w, g.h, 3);
            let mut bright = to_grid(self, |p| p[0].max(p[1]).max(p[2])).data;
            bright.sort_by(f32::total_cmp);
            let air = bright[(bright.len() - 1) * 997 / 1000].max(0.05);
            Haze { dark: g, air }
        }))
    }
}

/// Soft limit for local-contrast boosts (in stops), so strong edges don't get halos.
#[inline(always)]
fn soft(d: f32) -> f32 {
    d / (1.0 + d.abs() * 0.9)
}

// ---------- White balance in Kelvin ----------

/// log2(red / blue) of a black-body light of `k` kelvin, in linear sRGB.
fn planck_rb(k: f32) -> f32 {
    let k = k.clamp(1667.0, 25000.0) as f64;
    let (t, t2, t3) = (1e3 / k, 1e6 / (k * k), 1e9 / (k * k * k));
    // Kim et al. cubic approximation of the Planckian locus.
    let x = if k <= 4000.0 { -0.2661239 * t3 - 0.2343589 * t2 + 0.8776956 * t + 0.179910 } else { -3.0258469 * t3 + 2.1070379 * t2 + 0.2226347 * t + 0.240390 };
    let (x2, x3) = (x * x, x * x * x);
    let y = if k <= 2222.0 {
        -1.1063814 * x3 - 1.34811020 * x2 + 2.18555832 * x - 0.20219683
    } else if k <= 4000.0 {
        -0.9549476 * x3 - 1.37418593 * x2 + 2.09137015 * x - 0.16748867
    } else {
        3.0817580 * x3 - 5.87338670 * x2 + 3.75112997 * x - 0.37001483
    };
    let (xx, zz) = (x / y, (1.0 - x - y) / y);
    let r = 3.2404542 * xx - 1.5371385 - 0.4985314 * zz;
    let b = 0.0556434 * xx - 0.2040259 + 1.0572252 * zz;
    (r.max(1e-4) / b.max(1e-4)).log2() as f32
}

/// The as-shot light's log2(r/b), estimated from the camera's multipliers.
fn as_shot_rb(img: &Linear) -> Option<f32> {
    // Camera channels overlap more than sRGB's, so the camera-space ratio understates the
    // difference; 1.6× matches sRGB on typical sensors.
    img.wb_delta.map(|d| planck_rb(6504.0) - d * 1.6)
}

/// The Kelvin value the Temperature setting corresponds to (None if the file doesn't say).
pub fn kelvin(img: &Linear, temp: f32) -> Option<f32> {
    let target = as_shot_rb(img)? - temp / 100.0;
    let (mut lo, mut hi) = (1667.0f32, 25000.0f32);
    if target >= planck_rb(lo) {
        return Some(lo);
    }
    if target <= planck_rb(hi) {
        return Some(hi);
    }
    for _ in 0..30 {
        let mid = (lo * hi).sqrt();
        if planck_rb(mid) > target { lo = mid } else { hi = mid }
    }
    Some((lo * hi).sqrt())
}

/// The Temperature setting for a light of `k` kelvin.
pub fn temp_for_kelvin(img: &Linear, k: f32) -> Option<f32> {
    Some(((as_shot_rb(img)? - planck_rb(k)) * 100.0).clamp(-600.0, 600.0).round())
}

/// (temp, tint) that make this linear colour (before white balance) neutral grey.
pub fn wb_for_neutral(c: [f32; 3]) -> (f32, f32) {
    let [r, g, b] = c.map(|v| v.max(1e-5));
    let (sr, sb) = (-(r / g).log2(), -(b / g).log2());
    (((sr - sb) * 100.0).clamp(-600.0, 600.0).round(), ((sr + sb) * 100.0).clamp(-100.0, 100.0).round())
}

// ---------- Rendering ----------

/// Everything precomputed for one render.
struct Prepared<'a> {
    /// The LUT and its strength (0..1), when one is set and found.
    cube: Option<(std::sync::Arc<cube::Cube>, f32)>,
    luts: [Vec<f32>; 3],
    /// The same tables as (value, step to the next value) pairs: one load per lookup.
    lut_pairs: [Vec<[f32; 2]>; 3],
    wb: [f32; 3],
    sat: f32,
    vib: f32,
    bw: bool,
    rgb_curves: Option<[SmallLut; 3]>,
    hsl: Option<Vec<[f32; 3]>>,
    point: Option<look::PointColor>,
    texture: f32,
    clarity: f32,
    dehaze: f32,
    /// Highlights / Shadows (-1..1) and exposure (stops): local tone, see `local`.
    tone: Tone,
    fine: Option<&'a [f32]>,
    coarse: Option<&'a Grid>,
    haze: Option<&'a Haze>,
    masks: Vec<PMask<'a>>,
    img: &'a Linear,
    fx: look::LookPrep,
    spots: Option<spots::PreparedSpots>,
    /// Mask shown as a coloured overlay, and its colour.
    overlay: Option<(PMask<'a>, [f32; 3])>,
    /// How the overlay is shown (see [`set_mask_overlay_mode`]).
    overlay_mode: u8,
    /// People (1) or animals (3): each found one in its own colour.
    overlay_each: Option<u8>,
    /// Lens Blur's Visualize Depth: the depth map and the in-focus range.
    depth_view: Option<(&'a Grid, f32, f32)>,
    aw: f32,
    ah: f32,
}

/// A mask ready to render: its shape and its own lookup tables.
struct PMask<'a> {
    /// Parts: shape, inverted, how it combines.
    parts: Vec<(masks::Shape<'a>, bool, Op)>,
    invert: bool,
    /// Hue shift (degrees) and colour tint multiplier, applied to the mask's rendering.
    hue: f32,
    tint: Option<[f32; 3]>,
    luts: [Vec<f32>; 3],
    wb: [f32; 3],
    sat: f32,
    texture: f32,
    clarity: f32,
    dehaze: f32,
    tone: Tone,
    /// Uses Texture/Clarity/Dehaze/Highlights/Shadows differently from the global settings.
    own_local: bool,
}

/// Highlights and Shadows (-1..1), with the exposure they're measured after.
#[derive(Clone, Copy, PartialEq)]
struct Tone {
    hl: f32,
    sh: f32,
    expo: f32,
}

impl Tone {
    fn on(&self) -> bool {
        self.hl != 0.0 || self.sh != 0.0
    }
}

impl PMask<'_> {
    /// The mask's weight: parts combined in order (Add = union, Subtract, Intersect).
    #[inline]
    fn weight(&self, fx: f32, fy: f32, aw: f32, ah: f32, c: [f32; 3]) -> f32 {
        let mut w = 0.0f32;
        for (i, (shape, inv, op)) in self.parts.iter().enumerate() {
            let mut p = shape.weight(fx, fy, aw, ah, c);
            if *inv {
                p = 1.0 - p;
            }
            w = if i == 0 {
                p
            } else {
                match op {
                    Op::Add => w.max(p),
                    Op::Subtract => w * (1.0 - p),
                    Op::Intersect => w * p,
                }
            };
        }
        if self.invert { 1.0 - w } else { w }
    }
}

impl<'a> Prepared<'a> {
    fn new(img: &'a Linear, p: &Params) -> Self {
        // Profiles: the camera look, a neutral generic one, or the camera look with more
        // or less punch.
        let mut q = p.clone();
        q.masks = Vec::new();
        let model;
        let (look, psat) = match p.profile.round() as i32 {
            1 => {
                model = CameraLook::model();
                (&model, 1.0)
            }
            2 => {
                q.contrast += 15.0;
                (&img.look, 1.18)
            }
            3 => {
                q.contrast -= 30.0;
                (&img.look, 0.85)
            }
            _ => (&img.look, 1.0),
        };
        let (texture, clarity, dehaze) = (p.texture / 100.0, p.clarity / 100.0, p.dehaze / 100.0);
        let long = img.width.max(img.height) as f32;
        let (aw, ah) = (img.width as f32 / long, img.height as f32 / long);
        let prep_mask = |m: &Mask| {
            let a = &m.adj.scaled(m.amount);
            let mq = Params {
                exposure: q.exposure + a.exposure,
                contrast: q.contrast + a.contrast,
                highlights: q.highlights + a.highlights,
                shadows: q.shadows + a.shadows,
                whites: q.whites + a.whites,
                blacks: q.blacks + a.blacks,
                ..q.clone()
            };
            let (t, c, d) = (texture + a.texture / 100.0, clarity + a.clarity / 100.0, dehaze + a.dehaze / 100.0);
            PMask {
                parts: m.parts.iter().map(|pt| (masks::Shape::new(&pt.kind, img, aw, ah), pt.invert, pt.op)).collect(),
                invert: m.invert,
                hue: a.hue,
                tint: (a.color_sat > 0.0).then(|| {
                    // Tint colour scaled to keep brightness, mixed in by its strength.
                    let t = hsv_to_rgb(m.adj.color_hue.rem_euclid(360.0), 1.0, 1.0);
                    let y = 0.2126 * t[0] + 0.7152 * t[1] + 0.0722 * t[2];
                    let k = (a.color_sat / 100.0).min(1.0);
                    [0, 1, 2].map(|i| 1.0 + (t[i] / y.max(1e-3) - 1.0) * k * 0.6)
                }),
                luts: channel_luts(look, &mq),
                wb: wb_gains(p.temp + a.temp, p.tint + a.tint),
                sat: 1.0 + a.saturation / 100.0,
                texture: t,
                clarity: c,
                dehaze: d,
                tone: Tone { hl: (p.highlights + a.highlights) / 100.0, sh: (p.shadows + a.shadows) / 100.0, expo: p.exposure + a.exposure },
                own_local: a.texture != 0.0 || a.clarity != 0.0 || a.dehaze != 0.0 || a.highlights != 0.0 || a.shadows != 0.0 || a.exposure != 0.0,
            }
        };
        let masks: Vec<PMask<'a>> = p.masks.iter().filter(|m| !m.hidden && m.adj != LocalAdj::default()).map(prep_mask).collect();
        let overlay = OVERLAY.with(|o| o.get()).and_then(|(i, col)| p.masks.get(i).map(|m| (prep_mask(m), col)));
        let any = |f: &dyn Fn(&PMask) -> bool| masks.iter().any(f);
        let need_fine = texture != 0.0 || any(&|m| m.texture != 0.0);
        let tone = Tone { hl: p.highlights / 100.0, sh: p.shadows / 100.0, expo: p.exposure };
        let need_coarse = clarity != 0.0 || tone.on() || any(&|m| m.clarity != 0.0 || m.tone.on());
        let need_haze = dehaze != 0.0 || any(&|m| m.dehaze != 0.0);
        let luts = channel_luts(look, &q);
        Self {
            cube: cube::named(&p.lut).map(|c| (c, (p.look.get("lut.amount") / 100.0).clamp(0.0, 1.0))).filter(|(_, a)| *a > 0.0),
            masks,
            img,
            fx: look::LookPrep::new(img, &p.look, p.bw >= 0.5),
            spots: spots::PreparedSpots::new(img, &p.spots),
            overlay,
            overlay_mode: OVERLAY_MODE.with(|o| o.get()),
            overlay_each: OVERLAY_EACH.with(|o| o.get()),
            depth_view: if depth::depth_view() {
                let (lo, hi) = lensblur::focus_range(img, p);
                img.depth_map().map(|g| (g, lo, hi))
            } else {
                None
            },
            aw,
            ah,
            lut_pairs: lut_pairs(&luts),
            luts,
            wb: wb_gains(p.temp, p.tint),
            sat: look.base_sat * psat * (1.0 + p.saturation / 100.0),
            vib: p.vibrance / 100.0,
            bw: p.bw >= 0.5,
            rgb_curves: (!(p.curve_r.is_identity() && p.curve_g.is_identity() && p.curve_b.is_identity()))
                .then(|| [SmallLut::new(&p.curve_r), SmallLut::new(&p.curve_g), SmallLut::new(&p.curve_b)]),
            hsl: p.has_hsl().then(|| hsl_shift(p)),
            point: look::PointColor::new(&p.look),
            texture,
            clarity,
            dehaze,
            tone,
            fine: need_fine.then(|| img.fine()),
            coarse: need_coarse.then(|| img.coarse()),
            haze: need_haze.then(|| img.haze()),
        }
    }

    /// One pixel: linear colour `px` from source position (fx, fy) (0..1), `idx` = the
    /// nearest source pixel's index.
    #[inline]
    #[allow(clippy::too_many_arguments)]
    fn shade(&self, px: &[f32], fx: f32, fy: f32, idx: usize, ox: f32, oy: f32) -> [f32; 3] {
        if let Some((g, lo, hi)) = self.depth_view {
            return depth::view_colour(g.at(fx, fy), lo, hi);
        }
        let px = &match &self.spots {
            Some(s) => {
                let (w, h) = (self.img.width as f32, self.img.height as f32);
                match s.apply(self.img, fx * w - 0.5, fy * h - 0.5, [px[0], px[1], px[2]]) {
                    // Inside a spot the blurred copies still hold the spot: no Detail there.
                    (c, true) => c,
                    (_, false) => self.fx.detail(self.img, px, idx, fx, fy),
                }
            }
            None => self.fx.detail(self.img, px, idx, fx, fy),
        };
        let l = self.local(px, fx, fy, idx, self.texture, self.clarity, self.dehaze, self.tone);
        let lw = self.fx.calibrate([l[0] * self.wb[0], l[1] * self.wb[1], l[2] * self.wb[2]]);
        let mut c = [0f32; 3];
        for k in 0..3 {
            c[k] = lut_at(&self.luts[k], lw[k]);
        }
        // Masks: blend towards each mask's own rendering by its weight.
        let mut sat_local = 1.0;
        if !self.masks.is_empty() {
            let base = c;
            for m in &self.masks {
                let w = m.weight(fx, fy, self.aw, self.ah, base);
                if w < 0.002 {
                    continue;
                }
                let lm = if m.own_local { self.local(px, fx, fy, idx, m.texture, m.clarity, m.dehaze, m.tone) } else { l };
                let lmw = self.fx.calibrate([lm[0] * m.wb[0], lm[1] * m.wb[1], lm[2] * m.wb[2]]);
                let mut cm = [0f32; 3];
                for k in 0..3 {
                    cm[k] = lut_at(&m.luts[k], lmw[k]);
                }
                if m.hue != 0.0 {
                    let (h, s, v) = rgb_to_hsv(cm);
                    cm = hsv_to_rgb((h + m.hue).rem_euclid(360.0), s, v);
                }
                if let Some(t) = m.tint {
                    for k in 0..3 {
                        cm[k] *= t[k];
                    }
                }
                for k in 0..3 {
                    c[k] += w * (cm[k] - c[k]);
                }
                sat_local *= 1.0 + w * (m.sat - 1.0);
            }
        }
        let overlay_w = self.overlay.as_ref().map(|(m, col)| {
            let col = self.overlay_each.and_then(|k| self.img.individual_colour(k, fx, fy)).unwrap_or(*col);
            (m.weight(fx, fy, self.aw, self.ah, c), col)
        });
        self.finish(c, sat_local, overlay_w, ox, oy)
    }

    /// Dehaze, Texture and Clarity with the given amounts (linear light).
    #[inline]
    #[allow(clippy::too_many_arguments)]
    fn local(&self, px: &[f32], fx: f32, fy: f32, idx: usize, texture: f32, clarity: f32, dehaze: f32, tone: Tone) -> [f32; 3] {
        let mut l = [px[0], px[1], px[2]];
        // Highlights / Shadows, like Lightroom's: by the brightness of the area around the
        // pixel (mostly) rather than the pixel itself, so bright skies come down and dark
        // corners open up while their texture stays.
        if let (true, Some(c)) = (tone.on(), self.coarse) {
            let around = 0.65 * c.at(fx, fy) + 0.35 * log_lum(px);
            // Stops above middle grey, after exposure.
            let s = around + tone.expo + 2.47;
            let smooth = |a: f32, b: f32, x: f32| {
                let t = ((x - a) / (b - a)).clamp(0.0, 1.0);
                t * t * (3.0 - 2.0 * t)
            };
            let hw = smooth(-0.5, 2.2, s);
            let sw = 1.0 - smooth(-4.5, -0.3, s);
            let stops = tone.hl * if tone.hl < 0.0 { 1.7 } else { 0.9 } * hw + tone.sh * if tone.sh > 0.0 { 1.9 } else { 1.2 } * sw;
            let g = fastmath::exp2(stops);
            for v in &mut l {
                *v *= g;
            }
        }
        if dehaze != 0.0 || texture != 0.0 || clarity != 0.0 {
            if let (Some(hz), true) = (self.haze, dehaze != 0.0) {
                let y = 0.2126 * l[0] + 0.7152 * l[1] + 0.0722 * l[2];
                if dehaze > 0.0 {
                    // Remove the veil: subtract the local haze and stretch back. Some of it
                    // works everywhere (as in Lightroom: more depth and colour even
                    // without haze), the rest where the dark channel says there's haze.
                    let d = (hz.dark.at(fx, fy) / hz.air).min(1.0);
                    let t = (1.0 - 0.95 * dehaze * d).max(0.25);
                    let veil = hz.air * (1.0 - t);
                    // Contrast around middle grey and colour, everywhere.
                    let g = fastmath::exp2(0.22 * dehaze * fastmath::log2(y.max(1e-5) / 0.18)).clamp(0.4, 2.5);
                    let k = 1.0 + 0.3 * dehaze;
                    for v in &mut l {
                        let sat = (y + (*v - y) * k) * g;
                        *v = ((sat - veil) / t).max(0.0);
                    }
                } else {
                    // Add haze: a milky veil the colour of the light, lower contrast and colour.
                    let k = -dehaze * 0.4;
                    let veil = hz.air * 0.35;
                    for v in &mut l {
                        let sat = y + (*v - y) * (1.0 - 0.5 * k);
                        *v = sat * (1.0 - k) + veil * k;
                    }
                }
            }
            if texture != 0.0 || clarity != 0.0 {
                let lum = log_lum(px);
                let mut g = 0.0;
                if let (Some(fine), true) = (self.fine, texture != 0.0) {
                    g += texture * 0.8 * soft(lum - fine[idx.min(fine.len() - 1)]);
                }
                if let (Some(c), true) = (self.coarse, clarity != 0.0) {
                    // Mostly the mid-tones (deep shadows and bright highlights less).
                    let m = clarity_weight(lum);
                    g += clarity * 0.6 * m * soft(lum - c.at(fx, fy));
                }
                let gain = fastmath::exp2(g);
                for v in &mut l {
                    *v *= gain;
                }
            }
        }
        l
    }

    /// Curves, colour mixer, B&W / saturation. Returns display values (sRGB encoding, sRGB
    /// primaries), not clamped: very saturated colours can fall outside 0..1.
    #[inline]
    #[allow(clippy::too_many_arguments)]
    fn finish(&self, mut c: [f32; 3], sat_local: f32, overlay: Option<(f32, [f32; 3])>, ox: f32, oy: f32) -> [f32; 3] {
        if let Some(cur) = &self.rgb_curves {
            for k in 0..3 {
                c[k] = cur[k].at(c[k]);
            }
        }
        if let Some(shift) = &self.hsl {
            let (h, s, v) = rgb_to_hsv(c);
            if s > 0.0 {
                let a = shift[(h as usize).min(359)];
                // Hue ±30°, saturation ×0..2, luminance ±50%, the last two scaled by how
                // colourful the pixel is so greys stay put.
                let h2 = h + a[0] * 30.0;
                let s2 = (s * (1.0 + a[1])).clamp(0.0, 1.0);
                let v2 = (v * (1.0 + a[2] * 0.5 * s.sqrt())).clamp(0.0, 1.0);
                c = hsv_to_rgb(h2, s2, v2);
            }
        }
        if let Some(pt) = &self.point {
            c = pt.apply(c);
        }
        // B&W first, then colour grading on the grey, as in Lightroom: that's how a black and
        // white photo is toned (sepia, split toning).
        if self.bw {
            c = self.fx.grade([self.fx.grey(c); 3]);
        } else {
            c = self.fx.grade(c);
        }
        if !self.bw && (self.sat != 1.0 || self.vib != 0.0 || sat_local != 1.0) {
            let y = 0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2];
            let mx = c[0].max(c[1]).max(c[2]);
            let mn = c[0].min(c[1]).min(c[2]);
            let s_now = if mx > 0.0 { (mx - mn) / mx } else { 0.0 };
            // Vibrance boosts muted colours more than already-saturated ones.
            let f = self.sat * sat_local * (1.0 + self.vib * (1.0 - s_now));
            for v in &mut c {
                *v = y + (*v - y) * f;
            }
        }
        if let Some((lut, amount)) = &self.cube {
            let l = lut.at(c);
            for k in 0..3 {
                c[k] = c[k].clamp(0.0, 1.0) + amount * (l[k] - c[k].clamp(0.0, 1.0));
            }
        }
        if self.fx.has_finish() {
            c = self.fx.finish(c, ox, oy);
        }
        if let Some((w, col)) = overlay {
            let grey = 0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2];
            c = match self.overlay_mode {
                // On black and white: the colour over a grey photo (shows brightness clearly).
                1 => {
                    let a = w * 0.55;
                    [0, 1, 2].map(|k| grey * (1.0 - a) + col[k] * a)
                }
                // The masked part of the photo on black / on white.
                2 => c.map(|v| v * w),
                3 => c.map(|v| v * w + (1.0 - w)),
                // The mask itself: white on black.
                4 => [w; 3],
                // The overlay colour, half strength where the mask is full.
                _ => {
                    let a = w * 0.55;
                    [0, 1, 2].map(|k| c[k] * (1.0 - a) + col[k] * a)
                }
            };
        }
        c
    }
}

thread_local! {
    static OVERLAY: std::cell::Cell<Option<(usize, [f32; 3])>> = const { std::cell::Cell::new(None) };
}

thread_local! {
    static OVERLAY_MODE: std::cell::Cell<u8> = const { std::cell::Cell::new(0) };
}

/// How the mask overlay looks: 0 colour over the photo, 1 colour over black and white,
/// 2 the photo on black, 3 the photo on white, 4 white on black.
pub fn set_mask_overlay_mode(mode: u8) {
    OVERLAY_MODE.with(|o| o.set(mode));
}

thread_local! {
    static OVERLAY_EACH: std::cell::Cell<Option<u8>> = const { std::cell::Cell::new(None) };
}

/// Colour each found person (1) or animal (3) differently in the overlay; None for one colour.
pub fn set_mask_overlay_each(kind: Option<u8>) {
    OVERLAY_EACH.with(|o| o.set(kind));
}

/// Shows mask `i` as an overlay of colour (RGB 0..1) in renders from this thread (None = off).
pub fn set_mask_overlay(i: Option<(usize, [f32; 3])>) {
    OVERLAY.with(|o| o.set(i));
}

/// Size of the rendered photo (after crop, turns and straightening).
pub fn output_size(img: &Linear, p: &Params) -> (u32, u32) {
    let g = Geometry::of(img, p);
    (g.out_w, g.out_h)
}

/// Renders to 8-bit RGBA; `out.len()` must be `output_size` w × h × 4.
pub fn render(img: &Linear, p: &Params, out: &mut [u8]) {
    let (w, h) = output_size(img, p);
    render_region(img, p, 0, 0, w, h, out);
}

/// Renders a w×h region of the output starting at (x0, y0) (`out.len() == w * h * 4`).
/// Used when zoomed in: only what's on screen is rendered at full resolution.
pub fn render_region(img: &Linear, p: &Params, x0: u32, y0: u32, w: u32, h: u32, out: &mut [u8]) {
    render_with(img, p, &Geometry::of(img, p), x0, y0, w, h, out, 4, put_rgba8, &[34, 34, 36, 255]);
}

#[inline]
fn put_rgba8(c: [f32; 3], o: &mut [u8]) {
    o[0] = (c[0].clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
    o[1] = (c[1].clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
    o[2] = (c[2].clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
    o[3] = 255;
}

/// Renders to float RGB display values (sRGB encoding, not clamped; see `finish`), for
/// export at full precision. `out.len()` must be `output_size` w × h × 3.
pub fn render_f32(img: &Linear, p: &Params, out: &mut [f32]) {
    let g = Geometry::of(img, p);
    let bg = 34.0 / 255.0;
    render_with(img, p, &g, 0, 0, g.out_w, g.out_h, out, 3, |c, o: &mut [f32]| o.copy_from_slice(&c), &[bg, bg, bg]);
}

/// [`render_f32`] for a w×h region of the output starting at (x0, y0) (`out.len() == w * h * 3`).
pub fn render_region_f32(img: &Linear, p: &Params, x0: u32, y0: u32, w: u32, h: u32, out: &mut [f32]) {
    let bg = 34.0 / 255.0;
    render_with(img, p, &Geometry::of(img, p), x0, y0, w, h, out, 3, |c, o: &mut [f32]| o.copy_from_slice(&c), &[bg, bg, bg]);
}

/// The whole turned and straightened photo without the crop (for the crop tool), and its
/// geometry (`crop` there = where the crop sits).
pub fn render_canvas(img: &Linear, p: &Params, out: &mut Vec<u8>) -> (Geometry, Geometry) {
    let canvas = Geometry::canvas_of(img, p);
    out.resize((canvas.out_w * canvas.out_h * 4) as usize, 0);
    render_with(img, p, &canvas, 0, 0, canvas.out_w, canvas.out_h, out, 4, put_rgba8, &[34, 34, 36, 255]);
    (canvas, Geometry::of(img, p))
}

#[allow(clippy::too_many_arguments)]
fn render_with<T: Copy + Send + Sync>(img: &Linear, p: &Params, g: &Geometry, x0: u32, y0: u32, w: u32, h: u32, out: &mut [T], n: usize, put: impl Fn([f32; 3], &mut [T]) + Sync, bg: &[T]) {
    debug_assert_eq!(out.len(), (w * h) as usize * n);
    // Generative Remove and Lens Blur change the photo itself: render from that copy.
    if let Some((src, q)) = prepass(img, p) {
        return render_with(&src, &q, g, x0, y0, w, h, out, n, put, bg);
    }
    let mut prep = timed("render setup", || Prepared::new(img, p));
    (prep.fx.out_w, prep.fx.out_h) = (g.out_w as f32, g.out_h as f32);
    let (ow, oh) = (1.0 / g.out_w as f32, 1.0 / g.out_h as f32);
    let (iw, ih, w, x0) = (img.width as usize, img.height as usize, w as usize, x0 as usize);
    let (inv_w, inv_h) = (1.0 / iw as f32, 1.0 / ih as f32);
    let path = render_path();
    if path != RenderPath::Scalar && prep.row_ok() {
        let avx2 = path == RenderPath::Avx2;
        out.par_chunks_mut(w * n).enumerate().for_each_init(
            || rows::RowBuf::new(w),
            |rb, (row, o)| {
                rb.n = w;
                let job = rows::RowJob { img, g, x0, y: y0 as usize + row, inv_w, inv_h, ow, oh };
                prep.render_row(rb, &job, avx2);
                let [cr, cg, cb] = &rb.c;
                for (i, o) in o.chunks_exact_mut(n).enumerate() {
                    if rb.any_outside && rb.outside[i] {
                        o.copy_from_slice(bg);
                    } else {
                        put([cr[i], cg[i], cb[i]], o);
                    }
                }
            },
        );
        return;
    }
    if g.identity {
        out.par_chunks_mut(w * n).enumerate().for_each(|(row, o)| {
            let y = (y0 as usize + row).min(ih - 1);
            let start = (y * iw + x0) * 3;
            let src = &img.data[start..start + w * 3];
            let fy = (y as f32 + 0.5) * inv_h;
            for (i, (o, px)) in o.chunks_exact_mut(n).zip(src.chunks_exact(3)).enumerate() {
                let x = x0 + i;
                put(prep.shade(px, (x as f32 + 0.5) * inv_w, fy, y * iw + x, (x as f32 + 0.5) * ow, (y as f32 + 0.5) * oh), o);
            }
        });
        return;
    }
    out.par_chunks_mut(w * n).enumerate().for_each(|(row, o)| {
        let oy = y0 as usize + row;
        for (i, o) in o.chunks_exact_mut(n).enumerate() {
            match g.sample(img, x0 + i, oy) {
                Some((px, x, y)) => {
                    let (xi, yi) = (x.round().clamp(0.0, (iw - 1) as f32) as usize, y.round().clamp(0.0, (ih - 1) as f32) as usize);
                    put(prep.shade(&px, (x + 0.5) * inv_w, (y + 0.5) * inv_h, yi * iw + xi, ((x0 + i) as f32 + 0.5) * ow, (oy as f32 + 0.5) * oh), o);
                }
                None => o.copy_from_slice(bg),
            }
        }
    });
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum RenderPath {
    /// One pixel at a time, everything (spots, masks...).
    Scalar,
    /// Rows at a time, plain build.
    Rows,
    /// Rows at a time, built for AVX2 + FMA CPUs.
    Avx2,
}

#[cfg(test)]
thread_local! {
    /// Tests pick the path with this.
    static FORCE_PATH: std::cell::Cell<Option<RenderPath>> = const { std::cell::Cell::new(None) };
}

/// Which render path to use: the best this CPU can run, or the one named by the
/// `TSEVA_RENDER_PATH` environment variable (scalar, rows, avx2) for testing.
fn render_path() -> RenderPath {
    #[cfg(test)]
    if let Some(p) = FORCE_PATH.with(|f| f.get()) {
        return p;
    }
    static PATH: OnceLock<RenderPath> = OnceLock::new();
    *PATH.get_or_init(|| {
        #[cfg(target_arch = "x86_64")]
        let fast = std::is_x86_feature_detected!("avx2") && std::is_x86_feature_detected!("fma");
        #[cfg(not(target_arch = "x86_64"))]
        let fast = false;
        match std::env::var("TSEVA_RENDER_PATH").ok().as_deref() {
            Some("scalar") => RenderPath::Scalar,
            Some("rows") => RenderPath::Rows,
            _ if fast => RenderPath::Avx2,
            _ => RenderPath::Rows,
        }
    })
}

/// The photo with Generative Remove fills and Lens Blur applied (kept while the settings
/// stay the same), and the settings without them. None when neither is on (or ready).
fn prepass(img: &Linear, p: &Params) -> Option<(std::sync::Arc<Linear>, Params)> {
    let blur = lensblur::active(img, p);
    let fills: Vec<&Fill> = p.fills.iter().filter(|f| genfill::ready(img, f)).collect();
    if !blur && fills.is_empty() {
        return None;
    }
    let mut key: u64 = 0xcbf29ce484222325;
    let mut mix = |b: &[u8]| {
        for x in b {
            key = (key ^ *x as u64).wrapping_mul(0x100000001b3);
        }
    };
    for f in &fills {
        mix(f.to_text().as_bytes());
    }
    if blur {
        mix(lensblur::key_text(p).as_bytes());
    }
    let mut q = p.clone();
    q.fills.clear();
    q.lens_blur_dabs.clear();
    for n in lensblur::NAMES {
        if let Some(v) = q.look.get_mut(n) {
            *v = look::Look::default_of(n);
        }
    }
    let mut cache = img.pre.lock().ok()?;
    if let Some((k, src)) = cache.as_ref() {
        if *k == key {
            src.copy_ai_masks(img);
            return Some((src.clone(), q));
        }
    }
    let mut src = img.copy();
    timed("generative remove", || genfill::apply(img, &fills, &mut src.data));
    if blur {
        timed("lens blur", || lensblur::apply(img, p, &mut src.data));
    }
    let src = std::sync::Arc::new(src);
    src.copy_ai_masks(img);
    *cache = Some((key, src.clone()));
    Some((src, q))
}

/// Linear colour (before white balance) around a point of the output (0..1).
pub fn sample_output(img: &Linear, p: &Params, fx: f32, fy: f32, radius: u32) -> [f32; 3] {
    let g = Geometry::of(img, p);
    let (sx, sy) = if g.identity { (fx, fy) } else { g.out_frac_to_source(fx, fy) };
    img.sample_at(sx.clamp(0.0, 1.0), sy.clamp(0.0, 1.0), radius)
}

/// A small copy (long side ≤ `max_edge`) for quick measurements; the original is untouched.
pub fn small_copy(img: &Linear, max_edge: u32) -> Linear {
    let f = img.width.max(img.height).div_ceil(max_edge.max(1)) as usize;
    if f <= 1 {
        return img.copy();
    }
    let (w, h) = (img.width as usize / f, img.height as usize / f);
    let src_w = img.width as usize;
    let mut data = vec![0f32; w * h * 3];
    data.par_chunks_mut(w * 3).enumerate().for_each(|(y, row)| {
        let inv = 1.0 / (f * f) as f32;
        for x in 0..w {
            let mut acc = [0f32; 3];
            for dy in 0..f {
                let base = ((y * f + dy) * src_w + x * f) * 3;
                for dx in 0..f {
                    let i = base + dx * 3;
                    acc[0] += img.data[i];
                    acc[1] += img.data[i + 1];
                    acc[2] += img.data[i + 2];
                }
            }
            row[x * 3..x * 3 + 3].copy_from_slice(&acc.map(|v| v * inv));
        }
    });
    let mut out = Linear::new(w as u32, h as u32, data, img.look.clone());
    out.wb_delta = img.wb_delta;
    out.source = img.source.clone();
    out.lens = img.lens.clone();
    out.full_long = img.full_long;
    out
}

/// Auto white balance: (temp, tint) that make the light neutral, like Lightroom's Auto.
///
/// Two estimates of the light's colour, averaged: the median colour of bright surfaces that
/// are already near grey (walls, shirts, clouds), and "grey edges" (the colour of contrast
/// at edges, which a single big coloured surface like grass or a gold wall barely moves).
/// Only the correction both agree on is applied (most of it), so a sunset or a big green
/// lawn isn't "corrected" away.
pub fn auto_wb(img: &Linear) -> (f32, f32) {
    let s = small_copy(img, 640);
    let (w, h) = (s.width as usize, s.height as usize);
    // Estimate 1: bright near-neutral surfaces (ln r/g, ln b/g).
    let mut cands: Vec<(f32, f32, f32)> = s
        .data
        .chunks_exact(3)
        .filter_map(|c| {
            let (r, g, b) = (c[0], c[1], c[2]);
            let y = 0.2126 * r + 0.7152 * g + 0.0722 * b;
            if y < 0.02 || r.max(g).max(b) > 0.95 || r.min(g).min(b) <= 1e-4 {
                return None;
            }
            let (a, c) = ((r / g).ln(), (b / g).ln());
            (a.abs() < 0.45 && c.abs() < 0.45).then_some((y, a, c))
        })
        .collect();
    let bright = (cands.len() >= 150).then(|| {
        cands.sort_by(|x, y| y.0.total_cmp(&x.0));
        cands.truncate((cands.len() / 5).max(150));
        let median = |mut v: Vec<f32>| {
            v.sort_by(f32::total_cmp);
            v[v.len() / 2]
        };
        (median(cands.iter().map(|c| c.1).collect()), median(cands.iter().map(|c| c.2).collect()))
    });
    // Estimate 2: grey edges (Minkowski norm p = 6 of the gradients, per channel).
    let mut e = [0f64; 3];
    let mut n = 0usize;
    for y in 1..h.saturating_sub(1) {
        for x in 1..w.saturating_sub(1) {
            let i = (y * w + x) * 3;
            if (0..3).any(|k| s.data[i + k] > 0.95 || s.data[i + 3 + k] > 0.95 || s.data[i + w * 3 + k] > 0.95) {
                continue;
            }
            for k in 0..3 {
                let gx = s.data[i + 3 + k] - s.data[i - 3 + k];
                let gy = s.data[i + w * 3 + k] - s.data[i - w * 3 + k];
                e[k] += ((gx * gx + gy * gy) as f64).powi(3);
            }
            n += 1;
        }
    }
    let edges = (n > 1000 && e.iter().all(|&v| v > 0.0)).then(|| {
        let m = e.map(|v| v.powf(1.0 / 6.0) as f32);
        ((m[0] / m[1]).ln(), (m[2] / m[1]).ln())
    });
    // Only what both agree on: each colour axis moves as far as the smaller of the two says,
    // and not at all when they point opposite ways (a sunset, a green lawn, a gold wall).
    let agree = |a: f32, b: f32| if a * b <= 0.0 { 0.0 } else if a.abs() < b.abs() { a } else { b };
    let (mr, mb) = match (bright, edges) {
        (Some(a), Some(b)) => (agree(a.0, b.0), agree(a.1, b.1)),
        (Some(a), None) | (None, Some(a)) => (a.0 * 0.5, a.1 * 0.5),
        (None, None) => return (0.0, 0.0),
    };
    // Gains that neutralise it, in stops; wb_gains: log2(r/b) = temp/100, green = -tint/200.
    let (sr, sb) = (-mr / std::f32::consts::LN_2, -mb / std::f32::consts::LN_2);
    let temp = (sr - sb) * 100.0 * 0.8;
    let tint = (sr + sb) * 100.0 * 0.8;
    // Warm light is often wanted (sunsets, candles): cooling is held back more than warming.
    (temp.clamp(-25.0, 40.0).round(), tint.clamp(-15.0, 15.0).round())
}

/// What Auto tone looks at in a rendered preview.
struct ToneStats {
    /// Centre-weighted mean brightness, bright areas (sky, windows) counting less.
    key: f32,
    /// Brightness of the top of the range (the 99.5th percentile, above sensor-clipped areas).
    top: f32,
    /// Brightness of the bottom of the range (0.3rd percentile).
    bottom: f32,
    /// Mean brightness of the darkest tenth.
    dark: f32,
    /// Spread of brightness (standard deviation).
    spread: f32,
}

fn tone_stats(img: &Linear, p: &Params, clipped: f32) -> ToneStats {
    let (w, h) = output_size(img, p);
    let mut rgba = vec![0u8; (w * h * 4) as usize];
    render(img, p, &mut rgba);
    let mut v: Vec<f32> = Vec::with_capacity((w * h) as usize);
    let (mut sum, mut wsum) = (0f32, 0f32);
    for (i, px) in rgba.chunks_exact(4).enumerate() {
        let l = (0.2126 * px[0] as f32 + 0.7152 * px[1] as f32 + 0.0722 * px[2] as f32) / 255.0;
        let (x, y) = ((i as u32 % w) as f32 / w as f32 - 0.5, (i as u32 / w) as f32 / h as f32 - 0.55);
        let centre = 0.3 + (-(x * x + y * y) / (2.0 * 0.3 * 0.3)).exp();
        let wt = centre * if l > 0.85 { 0.35 } else { 1.0 };
        sum += l * wt;
        wsum += wt;
        v.push(l);
    }
    v.sort_by(f32::total_cmp);
    let pct = |f: f32| v[((v.len() - 1) as f32 * f.clamp(0.0, 1.0)) as usize];
    let mean = v.iter().sum::<f32>() / v.len() as f32;
    let tenth = &v[..(v.len() / 10).max(1)];
    ToneStats {
        key: sum / wsum.max(1e-6),
        top: pct(0.995 - clipped),
        bottom: pct(0.003),
        dark: tenth.iter().sum::<f32>() / tenth.len() as f32,
        spread: (v.iter().map(|l| (l - mean).powi(2)).sum::<f32>() / v.len() as f32).sqrt(),
    }
}

/// Finds `x` in lo..hi where `f(x)` reaches `target`; `f` must rise with `x`.
fn solve(mut lo: f32, mut hi: f32, iters: usize, target: f32, f: impl Fn(f32) -> f32) -> f32 {
    if f(hi) <= target {
        return hi;
    }
    if f(lo) >= target {
        return lo;
    }
    for _ in 0..iters {
        let mid = 0.5 * (lo + hi);
        if f(mid) < target { lo = mid } else { hi = mid }
    }
    0.5 * (lo + hi)
}

/// Auto tone, like Lightroom's Auto: exposure, contrast, highlights, shadows, whites and
/// blacks (and a little vibrance), starting from the camera's look.
///
/// Each setting is found by rendering a small copy of the photo and measuring the result,
/// so the local Highlights / Shadows are judged as you'll see them:
/// 1. exposure: the subject area (centre-weighted, bright sky counting less) to a pleasant
///    middle brightness, so backlit people come up instead of the sky pulling them down;
/// 2. highlights: bright areas brought back below white (sensor-clipped areas left alone);
/// 3. shadows: the darkest tenth opened up so it holds detail;
/// 4. exposure again, then contrast if the result looks flat;
/// 5. whites and blacks: the range stretched to nearly white and nearly black.
pub fn auto_tone(img: &Linear, p: &Params) -> Params {
    let mut q = Params { exposure: 0.0, contrast: 0.0, highlights: 0.0, shadows: 0.0, whites: 0.0, blacks: 0.0, masks: Vec::new(), spots: Vec::new(), ..p.clone() };
    let s = small_copy(img, 480);
    if s.width < 16 || s.height < 16 {
        return p.clone();
    }
    // Sensor-clipped share: nothing can bring those back, so they don't count as "too bright".
    let peak = s.data.iter().cloned().fold(0f32, f32::max);
    let clipped = s.data.chunks_exact(3).filter(|c| c[0].max(c[1]).max(c[2]) >= peak * 0.995).count() as f32 / (s.data.len() / 3) as f32;
    let clipped = if clipped > 0.002 { clipped.min(0.3) } else { 0.0 };
    let st = |q: &Params| tone_stats(&s, q, clipped);
    let round = |v: f32, step: f32| (v / step).round() * step;

    // 1. Exposure: dark photos up to KEY; bright, airy ones only down to BRIGHT.
    const KEY: f32 = 0.44;
    const BRIGHT: f32 = 0.58;
    let k0 = st(&q).key;
    let aim = if k0 < KEY { KEY } else if k0 > BRIGHT { BRIGHT } else { k0 };
    if aim != k0 {
        q.exposure = round(solve(-3.0, 3.0, 9, aim, |e| st(&Params { exposure: e, ..q.clone() }).key), 0.05);
    }
    // 2. Highlights.
    if st(&q).top > 0.94 {
        q.highlights = round(solve(-100.0, 0.0, 7, -0.94, |hl| -st(&Params { highlights: hl, ..q.clone() }).top) * 0.9, 1.0);
    }
    // 3. Shadows.
    if st(&q).dark < 0.10 {
        q.shadows = round(solve(0.0, 80.0, 7, 0.10, |sh| st(&Params { shadows: sh, ..q.clone() }).dark), 1.0);
    }
    // 4. Exposure again (Highlights / Shadows move the middle a little), then contrast.
    if q.highlights != 0.0 || q.shadows != 0.0 {
        let (e0, k1) = (q.exposure, st(&q).key);
        let aim = if k1 < KEY { KEY } else if k1 > BRIGHT { BRIGHT } else { k1 };
        if aim != k1 {
            q.exposure = round(solve(e0 - 1.0, e0 + 1.0, 7, aim, |e| st(&Params { exposure: e, ..q.clone() }).key), 0.05);
        }
    }
    let spread = st(&q).spread;
    if spread < 0.20 {
        q.contrast = round(((0.20 - spread) * 250.0).min(30.0), 1.0);
    }
    // 5. Whites and blacks.
    // Soft-focus photos (bokeh, fog) have no true black: blacks are limited so they don't
    // get crushed.
    q.whites = round(solve(-40.0, 50.0, 7, 0.965, |w| st(&Params { whites: w, ..q.clone() }).top), 1.0);
    q.blacks = round(solve(-40.0, 30.0, 7, 0.03, |b| st(&Params { blacks: b, ..q.clone() }).bottom), 1.0);
    if p.vibrance == 0.0 {
        q.vibrance = 10.0;
    }
    // Measured without masks and spots (they're local); the photo keeps them.
    q.masks = p.masks.clone();
    q.spots = p.spots.clone();
    q
}

/// Auto straighten: the angle that levels the photo's strongest near-horizontal and
/// near-vertical lines (horizon, walls, door frames), or None if there are no clear lines.
/// Result is for the `angle` setting, taking 90° turns and flip into account.
pub fn auto_straighten(img: &Linear, p: &Params) -> Option<f32> {
    let step = (img.width.max(img.height) / 900).max(1) as usize;
    let (w, h) = (img.width as usize / step, img.height as usize / step);
    if w < 16 || h < 16 {
        return None;
    }
    let iw = img.width as usize;
    let g: Vec<f32> = (0..w * h)
        .map(|i| {
            let (x, y) = ((i % w) * step, (i / w) * step);
            let j = (y * iw + x) * 3;
            (0.2126 * img.data[j] + 0.7152 * img.data[j + 1] + 0.0722 * img.data[j + 2]).max(0.0).powf(1.0 / 2.2)
        })
        .collect();
    // Sobel gradients; keep the strongest edges.
    let mut edges: Vec<(f32, f32)> = Vec::new();
    for y in 1..h - 1 {
        for x in 1..w - 1 {
            let a = |dx: isize, dy: isize| g[(y as isize + dy) as usize * w + (x as isize + dx) as usize];
            let gx = a(1, -1) + 2.0 * a(1, 0) + a(1, 1) - a(-1, -1) - 2.0 * a(-1, 0) - a(-1, 1);
            let gy = a(-1, 1) + 2.0 * a(0, 1) + a(1, 1) - a(-1, -1) - 2.0 * a(0, -1) - a(1, -1);
            let m = gx.hypot(gy);
            if m > 0.08 {
                // Line direction is across the gradient; fold to the nearest axis (−45..45°).
                let mut d = (gy.atan2(gx).to_degrees() + 90.0).rem_euclid(90.0);
                if d > 45.0 {
                    d -= 90.0;
                }
                edges.push((d, m));
            }
        }
    }
    if edges.len() < 200 {
        return None;
    }
    // Weighted histogram, 0.1° bins within ±20°, smoothed.
    const B: usize = 400;
    let mut hist = vec![0f32; B + 1];
    let mut total = 0.0;
    for (d, m) in &edges {
        if d.abs() < 20.0 {
            hist[((d + 20.0) * 10.0).round() as usize] += m * m;
        }
        total += m * m;
    }
    let sm: Vec<f32> = (0..=B).map(|i| (i.saturating_sub(4)..=(i + 4).min(B)).map(|j| hist[j]).sum()).collect();
    let (best, peak) = sm.iter().enumerate().max_by(|a, b| a.1.total_cmp(b.1))?;
    // A real line shows as a sharp peak well above the spread of random texture.
    let mean = sm.iter().sum::<f32>() / sm.len() as f32;
    if *peak < mean * 3.0 || *peak < total * 0.02 {
        return None;
    }
    // Refine: weighted average around the peak.
    let (mut num, mut den) = (0.0, 0.0);
    for j in best.saturating_sub(6)..=(best + 6).min(B) {
        num += hist[j] * (j as f32 / 10.0 - 20.0);
        den += hist[j];
    }
    let d = num / den.max(1e-6);
    let sign = if p.flip_h >= 0.5 { -1.0 } else { 1.0 };
    Some(((d * sign) * 100.0).round() / 100.0)
}

/// Renders a RAW to an sRGB JPEG file. `long_edge` = 0 for full size, else the long side
/// in pixels (never enlarged). Returns the output size. See [`export`] for all the options.
pub fn export_jpeg(raw: &Path, p: &Params, out: &Path, quality: u8, long_edge: u32) -> Result<(u32, u32), Error> {
    let resize = if long_edge > 0 { Resize::LongEdge(long_edge) } else { Resize::Full };
    export(raw, p, out, &ExportOptions { quality, resize, ..Default::default() })
}

/// Writes an 8-bit RGB (or RGBA, alpha ignored) JPEG. Uses a SIMD encoder (several times
/// faster than a plain one); full colour resolution (4:4:4) at quality 90 and up, as for prints.
pub fn write_jpeg(out: &Path, px: &[u8], w: u32, h: u32, rgba: bool, quality: u8) -> Result<(), Error> {
    let file = std::fs::File::create(out).map_err(Error::Io)?;
    let mut enc = jpeg_encoder::Encoder::new(std::io::BufWriter::new(file), quality.clamp(1, 100));
    enc.set_sampling_factor(if quality >= 90 { jpeg_encoder::SamplingFactor::F_1_1 } else { jpeg_encoder::SamplingFactor::F_2_2 });
    let ct = if rgba { jpeg_encoder::ColorType::Rgba } else { jpeg_encoder::ColorType::Rgb };
    let (w, h) = (u16::try_from(w).map_err(|_| Error::Io(std::io::Error::other("image too wide for JPEG")))?, u16::try_from(h).map_err(|_| Error::Io(std::io::Error::other("image too tall for JPEG")))?);
    enc.encode(px, w, h, ct).map_err(|e| Error::Io(std::io::Error::other(e.to_string())))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn black_and_white_can_be_toned() {
        // Colourful input: toning must come from Colour Grading, not leak from the photo.
        let data: Vec<f32> = (0..40 * 20).flat_map(|i| [0.05 + (i % 40) as f32 * 0.01, 0.1, 0.3]).collect();
        let img = Linear::new(40, 20, data, CameraLook::model());
        let mut out = vec![0u8; 40 * 20 * 4];
        render(&img, &Params::from_text("bw=1"), &mut out);
        assert!(out.chunks(4).all(|c| c[0] == c[1] && c[1] == c[2]), "plain B&W is grey");
        for path in [RenderPath::Scalar, RenderPath::Rows, RenderPath::Avx2] {
            FORCE_PATH.with(|f| f.set(Some(path)));
            render(&img, &Params::from_text("bw=1;cg.all.hue=35;cg.all.sat=40"), &mut out);
            let (r, b) = out.chunks(4).fold((0u32, 0u32), |(r, b), c| (r + c[0] as u32, b + c[2] as u32));
            assert!(r > b + 40 * 20 * 8, "{path:?}: sepia toning warms the grey ({r} vs {b})");
        }
        FORCE_PATH.with(|f| f.set(None));
    }

    /// A JPEG opens for editing as linear light with an sRGB "look": with no edits it renders
    /// back to the same pixels, and edits (exposure, relative white balance) work on it.
    #[test]
    fn jpeg_edits_like_a_raw() {
        let dir = std::env::temp_dir().join(format!("tseva-dev-jpeg-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("g.jpg");
        let (w, h) = (96u32, 64u32);
        let mut px = Vec::new();
        for y in 0..h {
            for x in 0..w {
                px.extend([(x * 255 / (w - 1)) as u8, (y * 255 / (h - 1)) as u8, 90]);
            }
        }
        image::RgbImage::from_raw(w, h, px).unwrap().save(&path).unwrap();
        let file = image::open(&path).unwrap().to_rgb8();
        let img = load(&path, 0).unwrap();
        assert_eq!((img.width, img.height), (w, h));
        assert!(img.wb_delta.is_none() && kelvin(&img, 0.0).is_none());
        let p = Params { look: { let mut l = Look::default(); *l.get_mut("sharp.amount").unwrap() = 0.0; *l.get_mut("nr.color").unwrap() = 0.0; l }, ..Params::default() };
        let mut out = vec![0u8; (w * h * 4) as usize];
        render(&img, &p, &mut out);
        let diff: f32 = out.chunks_exact(4).zip(file.as_raw().chunks_exact(3)).map(|(a, b)| (0..3).map(|k| (a[k] as f32 - b[k] as f32).abs()).sum::<f32>()).sum::<f32>() / (w * h * 3) as f32;
        assert!(diff < 1.5, "mean difference {diff}");
        let mut bright = vec![0u8; out.len()];
        render(&img, &Params { exposure: 1.0, ..p.clone() }, &mut bright);
        let sum = |v: &[u8]| v.iter().map(|&x| x as u64).sum::<u64>();
        assert!(sum(&bright) > sum(&out));
        let mut warm = vec![0u8; out.len()];
        render(&img, &Params { temp: 50.0, ..p }, &mut warm);
        let (r0, b0) = (out.chunks_exact(4).map(|c| c[0] as i64 - c[2] as i64).sum::<i64>(), warm.chunks_exact(4).map(|c| c[0] as i64 - c[2] as i64).sum::<i64>());
        assert!(b0 > r0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn blur_matches_a_plain_box_blur() {
        for (w, h, r) in [(150usize, 97usize, 5usize), (70, 3, 4), (5, 200, 9), (1, 1, 2)] {
            let data: Vec<f32> = (0..w * h).map(|i| ((i * 7919) % 101) as f32 / 101.0).collect();
            let mut fast = data.clone();
            blur(&mut fast, w, h, r);
            let mut slow = data;
            for _ in 0..2 {
                let src = slow.clone();
                for y in 0..h {
                    for x in 0..w {
                        let (a, b) = (x.saturating_sub(r), (x + r).min(w - 1));
                        slow[y * w + x] = (a..=b).map(|xx| src[y * w + xx]).sum::<f32>() / (b - a + 1) as f32;
                    }
                }
                let src = slow.clone();
                for y in 0..h {
                    for x in 0..w {
                        let (a, b) = (y.saturating_sub(r), (y + r).min(h - 1));
                        slow[y * w + x] = (a..=b).map(|yy| src[yy * w + x]).sum::<f32>() / (b - a + 1) as f32;
                    }
                }
            }
            let worst = fast.iter().zip(&slow).map(|(a, b)| (a - b).abs()).fold(0f32, f32::max);
            assert!(worst < 1e-4, "{w}x{h} r{r}: {worst}");
        }
    }

    #[test]
    fn params_text_round_trip() {
        let p = Params { exposure: 0.35, shadows: 40.0, temp: -12.0, ..Default::default() };
        let t = p.to_text();
        assert_eq!(Params::from_text(&t), p);
        assert_eq!(Params::default().to_text(), "");
        assert_eq!(Params::from_text("bogus=1;exposure=x;whites=5"), Params { whites: 5.0, ..Default::default() });
    }

    #[test]
    fn curves_and_hsl_round_trip_and_behave() {
        let mut p = Params { exposure: 0.5, ..Default::default() };
        p.curve.set_points(&[[0.0, 0.0], [0.25, 0.18], [0.75, 0.82], [1.0, 1.0]]);
        p.curve_b.set_points(&[[0.0, 0.05], [1.0, 0.95]]);
        p.hsl[5] = [10.0, -40.0, 20.0];
        let t = p.to_text();
        assert_eq!(Params::from_text(&t), p, "{t}");
        // Monotone between points, and through them.
        let mut last = -1.0;
        for i in 0..=200 {
            let y = p.curve.eval(i as f32 / 200.0);
            assert!(y >= last - 1e-6);
            last = y;
        }
        assert!((p.curve.eval(0.25) - 0.18).abs() < 1e-4);
        // Colour mixer: a blue pixel desaturates, a grey one doesn't move.
        let img = Linear::new(2, 1, vec![0.05, 0.1, 0.4, 0.2, 0.2, 0.2], CameraLook::model());
        let mut a = vec![0u8; 8];
        let mut b = vec![0u8; 8];
        // (Detail off: on a 2-pixel image colour noise reduction mixes the two.)
        let mut base = Params::default();
        *base.look.get_mut("nr.color").unwrap() = 0.0;
        *base.look.get_mut("sharp.amount").unwrap() = 0.0;
        render(&img, &base, &mut a);
        let mut q = base.clone();
        q.hsl[5][1] = -100.0;
        render(&img, &q, &mut b);
        let spread = |o: &[u8]| o[..3].iter().max().unwrap() - o[..3].iter().min().unwrap();
        assert!(spread(&b[..4]) < spread(&a[..4]) / 2, "{a:?} {b:?}");
        assert_eq!(a[4..], b[4..]);
    }

    #[test]
    fn camera_look_matches_the_jpeg() {
        // A "camera" that renders linear x as sqrt(x) with a blue boost: after matching,
        // our default render must reproduce its values.
        let n = 20_000;
        let data: Vec<f32> = (0..n).flat_map(|i| {
            let x = (i % 1000) as f32 / 1000.0 * 0.8;
            [x, x * 0.9, x * 0.7]
        }).collect();
        let cam = |x: f32| (x.sqrt() * 255.0).round().min(255.0) as u8;
        let rgb: Vec<u8> = data.chunks_exact(3).flat_map(|c| [cam(c[0]), cam(c[1]), cam(c[2] * 1.2)]).collect();
        let look = CameraLook::from_jpeg(&data, &rgb).expect("look");
        assert!(look.from_camera);
        let img = Linear::new(n as u32, 1, data.clone(), look);
        let mut out = vec![0u8; n * 4];
        render(&img, &Params::default(), &mut out);
        let mut worst = 0i32;
        for (o, c) in out.chunks_exact(4).zip(rgb.chunks_exact(3)) {
            for k in 0..3 {
                if c[k] < 245 {
                    worst = worst.max((o[k] as i32 - c[k] as i32).abs());
                }
            }
        }
        assert!(worst <= 4, "max difference {worst}");
    }

    #[test]
    fn kelvin_round_trips_and_local_effects_run() {
        let mut img = Linear::new(64, 48, (0..64 * 48 * 3).map(|i| (i % 97) as f32 / 120.0).collect(), CameraLook::model());
        img.wb_delta = Some(0.0);
        let k0 = kelvin(&img, 0.0).unwrap();
        assert!((k0 - 6504.0).abs() < 60.0, "{k0}");
        let t = temp_for_kelvin(&img, 3000.0).unwrap();
        assert!(t < -50.0, "tungsten should be much cooler than daylight: {t}");
        assert!((kelvin(&img, t).unwrap() - 3000.0).abs() < 60.0, "t={t} k={:?} rb3000={} rb6504={}", kelvin(&img, t), planck_rb(3000.0), planck_rb(6504.0));
        assert!(planck_rb(3000.0) > planck_rb(5000.0) && planck_rb(5000.0) > planck_rb(9000.0));
        let (temp, tint) = wb_for_neutral([0.5, 0.4, 0.3]);
        let g = wb_gains(temp, tint);
        let c = [0.5 * g[0], 0.4 * g[1], 0.3 * g[2]];
        assert!((c[0] / c[1] - 1.0).abs() < 0.03 && (c[2] / c[1] - 1.0).abs() < 0.03, "{c:?}");
        let mut out = vec![0u8; 64 * 48 * 4];
        for p in [Params { texture: 60.0, clarity: 60.0, dehaze: 50.0, ..Default::default() }, Params { dehaze: -50.0, bw: 1.0, profile: 2.0, ..Default::default() }] {
            render(&img, &p, &mut out);
        }
        assert!(out.chunks_exact(4).all(|c| c[0] == c[1] && c[1] == c[2]), "B&W must be grey");
    }

    #[test]
    fn geometry_crops_turns_and_round_trips() {
        let img = Linear::new(60, 40, (0..60 * 40 * 3).map(|i| ((i / 3) % 60) as f32 / 60.0).collect(), CameraLook::model());
        // Quarter turn swaps the size; crop halves the width.
        assert_eq!(output_size(&img, &Params { rot90: 1.0, ..Default::default() }), (40, 60));
        assert_eq!(output_size(&img, &Params { crop_l: 0.25, crop_r: 0.25, ..Default::default() }), (30, 40));
        // Straightening shrinks the crop so no empty corners show.
        let p = Params { angle: 10.0, ..Default::default() };
        let (w, h) = output_size(&img, &p);
        assert!(w < 60 && h < 40 && w > 30, "{w}x{h}");
        let mut out = vec![0u8; (w * h * 4) as usize];
        render(&img, &p, &mut out);
        assert!(!out.chunks_exact(4).any(|c| c == [34, 34, 36, 255]), "no empty pixels");
        // Text format keeps geometry.
        let q = Params { crop_l: 0.1, angle: -3.5, rot90: 3.0, tr_vertical: -20.0, lens_distortion: 12.0, ca_red: 5.0, ..Default::default() };
        assert_eq!(Params::from_text(&q.to_text()), q);
        // A crop of an identity render equals the same pixels of the full render.
        let mut full = vec![0u8; 60 * 40 * 4];
        render(&img, &Params::default(), &mut full);
        let mut part = vec![0u8; 30 * 40 * 4];
        render(&img, &Params { crop_l: 0.5, ..Default::default() }, &mut part);
        assert_eq!(&part[0..4], &full[30 * 4..30 * 4 + 4]);
    }

    #[test]
    fn masks_apply_locally_and_round_trip() {
        let img = Linear::new(40, 20, vec![0.18; 40 * 20 * 3], CameraLook::model());
        let mut p = Params::default();
        let mut m = Mask::new(MaskKind::Linear { a: [0.0, 0.5], b: [0.5, 0.5] });
        m.adj.exposure = 1.0;
        p.masks.push(m);
        let mut brush = Mask::new(MaskKind::Brush { dabs: vec![Dab { x: 0.9, y: 0.5, r: 0.05, flow: 1.0, density: 1.0, erase: false, auto: false }], feather: 0.0 });
        brush.adj.saturation = -100.0;
        brush.adj.temp = 30.0;
        p.masks.push(brush);
        p.masks.push(Mask::new(MaskKind::Radial { c: [0.3, 0.3], r: [0.1, 0.2], angle: 10.0, feather: 40.0 }));
        p.masks.push(Mask::new(MaskKind::Color { samples: vec![[30.0, 0.5], [200.0, 0.4]], tolerance: 40.0 }));
        // A second part subtracting a radial from the gradient, at half Amount, renamed.
        p.masks[0].parts.push(Part { kind: MaskKind::Radial { c: [0.05, 0.5], r: [0.04, 0.2], angle: 0.0, feather: 0.0 }, invert: false, op: Op::Subtract });
        p.masks[0].name = "Left side".into();
        assert_eq!(Mask::from_text("linear:ax=0,ay=0.5,bx=0.5,by=0.5,invert=1,hidden=0|adj:exposure=1").unwrap().parts[0].invert, true, "old format still reads");
        assert_eq!(Params::from_text(&p.to_text()), p);
        let mut out = vec![0u8; 40 * 20 * 4];
        render(&img, &p, &mut out);
        let px = |x: usize| out[(10 * 40 + x) * 4];
        assert!(px(5) > px(30) + 20, "gradient brightens the left: {} vs {}", px(5), px(30));
        assert!(px(1) + 10 < px(5), "the subtracted radial is not brightened: {} vs {}", px(1), px(5));
        let mut half = p.clone();
        half.masks[0].amount = 50.0;
        let mut out2 = vec![0u8; 40 * 20 * 4];
        render(&img, &half, &mut out2);
        let b = out2[(10 * 40 + 5) * 4];
        assert!(b > px(30) && b < px(5), "half Amount is in between: {b}");
        assert_eq!(out[(10 * 40 + 36) * 4], out[(10 * 40 + 36) * 4 + 2], "brush made it grey");
    }

    #[test]
    fn upright_levels_like_auto_straighten() {
        let (w, h) = (600u32, 400u32);
        let a = 3f32.to_radians();
        let mut lin = vec![0.05f32; (w * h * 3) as usize];
        for y in 0..h {
            for x in 0..w {
                // A few long lines tilted by 3°, horizontal and vertical.
                let (fx, fy) = (x as f32 - 300.0, y as f32 - 200.0);
                let (u, v) = (fx * a.cos() + fy * a.sin(), -fx * a.sin() + fy * a.cos());
                // Soft-edged, like a real photo's lines.
                let near = |t: f32, period: f32| {
                    let r = t.rem_euclid(period);
                    r.min(period - r)
                };
                let d = near(v, 80.0).min(near(u, 120.0)) - 1.0;
                let i = ((y * w + x) * 3) as usize;
                lin[i..i + 3].copy_from_slice(&[0.05 + 0.75 * ((3.5 - d) / 2.5).clamp(0.0, 1.0); 3]);
            }
        }
        let img = Linear::new(w, h, lin, CameraLook::model());
        let p = Params::default();
        let (ang, _, _) = upright(&img, &p, Upright::Level).expect("lines");
        let st = auto_straighten(&img, &p).expect("lines");
        assert!((ang - st).abs() < 0.3, "upright {ang} vs straighten {st}");
        assert!((ang.abs() - 3.0).abs() < 0.3, "{ang}");
        // Full on a plain tilt: little or no perspective.
        let (_, v, hh) = upright(&img, &p, Upright::Full).expect("lines");
        assert!(v.abs() <= 8.0 && hh.abs() <= 8.0, "{v} {hh}");
    }

    #[test]
    fn auto_straighten_finds_a_tilted_horizon() {
        let (w, h) = (300usize, 200usize);
        let t = 4f32.to_radians().tan();
        let data: Vec<f32> = (0..w * h).flat_map(|i| {
            let (x, y) = ((i % w) as f32, (i / w) as f32);
            // Smooth stripes tilted 4° (y down), like a horizon and parallel lines.
            let v = 0.35 + 0.3 * ((y - t * x) / 24.0 * std::f32::consts::TAU).sin();
            [v, v, v]
        }).collect();
        let img = Linear::new(w as u32, h as u32, data, CameraLook::model());
        let a = auto_straighten(&img, &Params::default()).expect("lines");
        assert!((a - 4.0).abs() < 0.4, "{a}");
        // Applying it levels the lines: detecting again on the result finds ~0.
        for flip in [0.0, 1.0] {
            let p = Params { flip_h: flip, ..Default::default() };
            let a = auto_straighten(&img, &p).unwrap();
            let p = Params { angle: a, ..p };
            let (ow, oh) = output_size(&img, &p);
            let mut out = vec![0u8; (ow * oh * 4) as usize];
            render(&img, &p, &mut out);
            let lin: Vec<f32> = out.chunks(4).flat_map(|c| [c[0], c[1], c[2]].map(|v| (v as f32 / 255.0).powf(2.2))).collect();
            let again = auto_straighten(&Linear::new(ow, oh, lin, CameraLook::model()), &Params::default());
            assert!(again.is_none_or(|x| x.abs() < 0.5), "flip {flip}: still {again:?} after {a}");
        }
        let flat = Linear::new(64, 64, vec![0.2; 64 * 64 * 3], CameraLook::model());
        assert_eq!(auto_straighten(&flat, &Params::default()), None);
    }

    #[test]
    fn tone_curve_is_monotonic_and_bounded() {
        for p in [
            Params::default(),
            Params { contrast: 100.0, highlights: -100.0, shadows: 100.0, whites: 100.0, blacks: -100.0, ..Default::default() },
            Params { contrast: -100.0, highlights: 100.0, shadows: -100.0, whites: -100.0, blacks: 100.0, ..Default::default() },
        ] {
            let lut = channel_luts(&CameraLook::model(), &p)[0].clone();
            for w in lut.windows(2) {
                assert!(w[1] >= w[0] - 1e-6, "{p:?}");
            }
            assert!(lut.iter().all(|v| (0.0..=1.0).contains(v)));
        }
    }

    #[test]
    fn neutral_stays_neutral_and_wb_round_trips() {
        let g = wb_gains(0.0, 0.0);
        assert!(g.iter().all(|v| (v - 1.0).abs() < 1e-5));
        // A grey card shot under light that auto WB should fix: tint it, then auto-correct.
        let cast = wb_gains(40.0, -20.0);
        let data: Vec<f32> = (0..200 * 200).flat_map(|i| {
            let y = 0.05 + 0.4 * (i % 200) as f32 / 200.0;
            [y * cast[0], y * cast[1], y * cast[2]]
        }).collect();
        let img = Linear::new(200, 200, data, CameraLook::model());
        let (t, ti) = auto_wb(&img);
        // Corrected towards neutral (cooling is capped: warm light is often wanted).
        assert!(t <= -20.0, "temp {t}");
        assert!(ti >= 8.0, "tint {ti}");
    }

    #[test]
    fn auto_tone_brightens_a_dark_image() {
        let data: Vec<f32> = (0..300 * 200).flat_map(|i| {
            let y = 0.002 + 0.03 * ((i * 7919) % 1000) as f32 / 1000.0;
            [y, y, y]
        }).collect();
        let img = Linear::new(300, 200, data, CameraLook::model());
        let q = auto_tone(&img, &Params::default());
        assert!(q.exposure > 0.5, "{q:?}");
        // Masks are kept.
        let p = Params { masks: vec![Mask::new(MaskKind::Ai { what: 0, exclude: Vec::new() })], ..Default::default() };
        assert_eq!(auto_tone(&img, &p).masks.len(), 1);
    }

    #[test]
    fn auto_wb_corrects_a_colour_cast_but_not_a_sunset_glow() {
        // Grey scene with texture under bluish light: warmed back.
        let tex = |i: usize| 0.05 + 0.4 * ((i * 7919) % 997) as f32 / 997.0;
        let cast: Vec<f32> = (0..300 * 200).flat_map(|i| { let y = tex(i); [y * 0.8, y, y * 1.25] }).collect();
        let (t, _) = auto_wb(&Linear::new(300, 200, cast, CameraLook::model()));
        assert!(t > 15.0, "{t}");
        // Neutral scene: left alone.
        let grey: Vec<f32> = (0..300 * 200).flat_map(|i| { let y = tex(i); [y, y, y] }).collect();
        let (t, n) = auto_wb(&Linear::new(300, 200, grey, CameraLook::model()));
        assert!(t.abs() < 3.0 && n.abs() < 3.0, "{t} {n}");
    }

    #[test]
    fn noise_reduction_measures_and_removes_noise() {
        let mut seed = 11u32;
        let mut rnd = || { seed ^= seed << 13; seed ^= seed >> 17; seed ^= seed << 5; seed as f32 / u32::MAX as f32 - 0.5 };
        let data: Vec<f32> = (0..400 * 300).flat_map(|_| { let n = 0.18 * (1.0 + 0.4 * rnd()); [n * (1.0 + 0.2 * rnd()), n, n * (1.0 + 0.2 * rnd())] }).collect();
        let img = Linear::new(400, 300, data, CameraLook::model());
        assert!(img.noise_level() > 0.005, "{}", img.noise_level());
        let spread = |p: &Params| {
            let mut o = vec![0u8; 400 * 300 * 4];
            render(&img, p, &mut o);
            let v: Vec<f32> = o.chunks(4).map(|c| c[1] as f32).collect();
            let m = v.iter().sum::<f32>() / v.len() as f32;
            (v.iter().map(|x| (x - m).powi(2)).sum::<f32>() / v.len() as f32).sqrt()
        };
        let mut p = Params::default();
        *p.look.get_mut("nr.color").unwrap() = 0.0;
        let before = spread(&p);
        *p.look.get_mut("nr.lum").unwrap() = 50.0;
        *p.look.get_mut("nr.color").unwrap() = 25.0;
        assert!(spread(&p) < before * 0.5, "{before} {}", spread(&p));
    }

    #[test]
    fn people_can_be_taken_out_of_a_people_mask() {
        // A stand-in for the models: two "people", one on the left, one on the right.
        set_segmenter(Box::new(|_, w, h, kind| {
            (kind == 1).then(|| {
                let (w, h) = (w as usize, h as usize);
                let blob = |cx: usize| (w, h, (0..w * h).map(|i| if (i % w).abs_diff(cx) < w / 8 && (i / w).abs_diff(h / 2) < h / 4 { 1.0 } else { 0.0 }).collect());
                vec![blob(w / 4), blob(3 * w / 4)]
            })
        }));
        let data: Vec<f32> = (0..400 * 200).flat_map(|i| { let v = 0.1 + 0.3 * ((i % 400) as f32 / 400.0); [v, v, v] }).collect();
        let img = Linear::new(400, 200, data, CameraLook::model());
        let mut m = Mask::new(MaskKind::Ai { what: 1, exclude: Vec::new() });
        m.adj.exposure = 2.0;
        let mut p = Params::default();
        p.masks = vec![m];
        let mut out = vec![0u8; 400 * 200 * 4];
        let luma = |o: &[u8], x: usize| o[(100 * 400 + x) * 4] as i32;
        render(&img, &Params::default(), &mut out);
        let base = (luma(&out, 100), luma(&out, 300));
        render(&img, &p, &mut out);
        assert!(luma(&out, 100) > base.0 + 30 && luma(&out, 300) > base.1 + 30, "both people brighter");
        let people = img.people().expect("people found");
        assert_eq!(people.len(), 2);
        let left = people.iter().find(|q| q.centre[0] < 0.5).unwrap().centre;
        // Take the left person out; the text form keeps it.
        let MaskKind::Ai { exclude, .. } = &mut p.masks[0].parts[0].kind else { unreachable!() };
        exclude.push(left);
        let p = Params::from_text(&p.to_text());
        render(&img, &p, &mut out);
        assert!((luma(&out, 100) - base.0).abs() < 6, "left person back to normal");
        assert!(luma(&out, 300) > base.1 + 30, "right person still brighter");
        assert_eq!(img.person_under([0.75, 0.5]), people.iter().position(|q| q.centre[0] > 0.5));
    }

    #[test]
    fn look_panels_round_trip_and_act() {
        let data: Vec<f32> = (0..64 * 48).flat_map(|i| { let x = (i % 64) as f32 / 64.0; [0.05 + 0.3 * x, 0.05 + 0.25 * x, 0.04 + 0.2 * x] }).collect();
        let img = Linear::new(64, 48, data, CameraLook::model());
        let mut p = Params::default();
        for (n, v) in [("pc.lights", 40.0), ("cg.sh.hue", 220.0), ("cg.sh.sat", 60.0), ("vig.amount", -60.0), ("grain.amount", 30.0), ("cal.red.hue", 30.0), ("nr.lum", 40.0), ("sharp.amount", 90.0)] {
            *p.look.get_mut(n).unwrap() = v;
        }
        let t = p.to_text();
        assert_eq!(Params::from_text(&t), p, "{t}");
        assert!(!Params::default().to_text().contains("sharp"), "defaults aren't written");
        let render_px = |p: &Params| {
            let mut o = vec![0u8; 64 * 48 * 4];
            render(&img, p, &mut o);
            o
        };
        let base = render_px(&Params::default());
        let all = render_px(&p);
        assert_ne!(base, all);
        // Vignette: corners darker than before, the middle about the same.
        let mut v = Params::default();
        *v.look.get_mut("vig.amount").unwrap() = -80.0;
        let vo = render_px(&v);
        let at = |o: &[u8], x: usize, y: usize| o[(y * 64 + x) * 4 + 1] as i32;
        assert!(at(&vo, 0, 0) + 10 < at(&base, 0, 0));
        assert!((at(&vo, 32, 24) - at(&base, 32, 24)).abs() <= 3);
        // Shadow grading towards blue: the dark side gets bluer than it was.
        let mut g = Params::default();
        *g.look.get_mut("cg.sh.hue").unwrap() = 230.0;
        *g.look.get_mut("cg.sh.sat").unwrap() = 80.0;
        let go = render_px(&g);
        let blue = |o: &[u8]| o[(24 * 64 + 2) * 4 + 2] as i32 - o[(24 * 64 + 2) * 4] as i32;
        assert!(blue(&go) > blue(&base) + 5);
        // Parametric curve: Lights up brightens the upper middle.
        let mut c = Params::default();
        *c.look.get_mut("pc.lights").unwrap() = 80.0;
        assert!(at(&render_px(&c), 50, 24) > at(&base, 50, 24));
    }

    #[test]
    fn spots_cover_a_blemish_and_round_trip() {
        // Smooth grey gradient with a dark dot at (0.3, 0.5).
        let (w, h) = (120u32, 80u32);
        let mut data = Vec::with_capacity((w * h * 3) as usize);
        for y in 0..h {
            for x in 0..w {
                let base = 0.15 + 0.1 * x as f32 / w as f32;
                let d = ((x as f32 - 36.0).powi(2) + (y as f32 - 40.0).powi(2)).sqrt();
                let v = if d < 3.0 { 0.01 } else { base };
                data.extend_from_slice(&[v, v * 0.95, v * 0.9]);
            }
        }
        let img = Linear::new(w, h, data, CameraLook::model());
        let mut p = Params::default();
        let r = 5.0 / 120.0;
        let src = find_source(&img, [0.3, 0.5], r);
        assert!(((src[0] - 0.3) * 120.0).hypot((src[1] - 0.5) * 80.0) > 8.0, "source away from the dot: {src:?}");
        p.spots.push(Spot { kind: SpotKind::Remove, dst: [0.3, 0.5], src, r, feather: 0.5, opacity: 1.0 });
        let t = p.to_text();
        assert_eq!(Params::from_text(&t), p, "{t}");
        let px = |p: &Params| {
            let mut o = vec![0u8; (w * h * 4) as usize];
            render(&img, p, &mut o);
            o[((40 * w + 36) * 4) as usize] as i32
        };
        let (before, after, around) = (px(&Params::default()), px(&p), {
            let mut o = vec![0u8; (w * h * 4) as usize];
            render(&img, &Params::default(), &mut o);
            o[((40 * w + 46) * 4) as usize] as i32
        });
        assert!(before + 20 < around, "the dot is dark: {before} vs {around}");
        assert!((after - around).abs() <= 8, "covered: {after} vs {around}");
    }

    #[test]
    fn lasso_fills_its_outline_and_round_trips() {
        let mut p = Params::default();
        let mut m = Mask::new(MaskKind::Lasso { pts: vec![[0.2, 0.2], [0.6, 0.2], [0.6, 0.7], [0.2, 0.7]], feather: 10.0 });
        m.adj.exposure = 2.0;
        p.masks.push(m);
        let t = p.to_text();
        assert_eq!(Params::from_text(&t), p, "{t}");
        let img = Linear::new(50, 50, vec![0.1; 50 * 50 * 3], CameraLook::model());
        let mut a = vec![0u8; 50 * 50 * 4];
        let mut b = vec![0u8; 50 * 50 * 4];
        render(&img, &Params::default(), &mut a);
        render(&img, &p, &mut b);
        let at = |o: &[u8], x: usize, y: usize| o[(y * 50 + x) * 4] as i32;
        assert!(at(&b, 20, 22) > at(&a, 20, 22) + 30, "inside brighter");
        assert!((at(&b, 45, 45) - at(&a, 45, 45)).abs() <= 2, "outside unchanged");
    }

    #[test]
    fn defringe_takes_purple_out_along_edges_only() {
        // Left half dark, right half bright, a purple column at the edge and one far away.
        let (w, h) = (40usize, 10usize);
        let mut data = vec![0f32; w * h * 3];
        for y in 0..h {
            for x in 0..w {
                let v = if x < 20 { 0.02 } else { 0.8 };
                let c = if x == 19 || (2..15).contains(&x) { [0.25, 0.05, 0.35] } else { [v, v, v] };
                data[(y * w + x) * 3..(y * w + x) * 3 + 3].copy_from_slice(&c);
            }
        }
        let img = Linear::new(w as u32, h as u32, data, CameraLook::model());
        let mut p = Params::default();
        if let Some(v) = p.look.get_mut("fringe.purple") {
            *v = 20.0;
        }
        let t = p.to_text();
        assert_eq!(Params::from_text(&t), p, "{t}");
        let mut a = vec![0u8; w * h * 4];
        let mut b = vec![0u8; w * h * 4];
        render(&img, &Params::default(), &mut a);
        render(&img, &p, &mut b);
        let spread = |o: &[u8], x: usize| {
            let i = (5 * w + x) * 4;
            let c = [o[i] as i32, o[i + 1] as i32, o[i + 2] as i32];
            c.iter().max().unwrap() - c.iter().min().unwrap()
        };
        assert!(spread(&b, 19) < spread(&a, 19) / 2, "edge fringe greyed: {} vs {}", spread(&b, 19), spread(&a, 19));
        assert!(spread(&b, 8) >= spread(&a, 8) - 3, "purple away from edges kept");
    }
}
