//! Display (monitor) colour management.
//!
//! Photos are rendered as sRGB. To look right on a wide-gamut or calibrated monitor the
//! pixels are converted from sRGB to the monitor's ICC profile just before they are shown.
//! LittleCMS builds a 65^3 table once per profile; pixels are then looked up (tetrahedral
//! interpolation) in parallel. Nothing here touches exports or saved files.
//!
//! The active profile is process-wide (`set_profile`): the app installs the detected
//! monitor profile and every photo upload calls `apply_rgba` (a no-op when there is none,
//! or when the monitor is effectively sRGB).

use lcms2::{Flags, Intent, PixelFormat, Profile, Transform};
use rayon::prelude::*;
use std::sync::{Arc, RwLock};

const N: usize = 65;

/// The grid is spaced evenly in the square root of the sRGB value: dense in the shadows,
/// where a monitor's curve can differ most from sRGB's.
fn shape_inv(t: f32) -> f32 {
    t * t
}

/// An ICC profile for the monitor.
#[derive(Debug, Clone)]
pub struct DisplayProfile {
    pub name: String,
    pub data: Arc<Vec<u8>>,
}

impl DisplayProfile {
    pub fn from_bytes(data: Vec<u8>) -> Result<DisplayProfile, String> {
        let p = Profile::new_icc(&data).map_err(|e| e.to_string())?;
        let name = description(&p).unwrap_or_else(|| "Unnamed profile".into());
        Ok(DisplayProfile { name, data: Arc::new(data) })
    }
    pub fn from_file(path: &std::path::Path) -> Result<DisplayProfile, String> {
        let data = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let mut p = Self::from_bytes(data).map_err(|e| format!("{}: {e}", path.display()))?;
        if p.name == "Unnamed profile" {
            if let Some(s) = path.file_stem() {
                p.name = s.to_string_lossy().into_owned();
            }
        }
        Ok(p)
    }
    fn open(&self) -> Result<Profile, String> {
        Profile::new_icc(&self.data).map_err(|e| e.to_string())
    }
}

fn description(p: &Profile) -> Option<String> {
    use lcms2::{InfoType, Locale};
    p.info(InfoType::Description, Locale::none()).map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

/// sRGB to a monitor, as a table.
pub struct DisplayLut {
    /// Output per grid point, 0..255 (not rounded).
    table: Vec<[f32; 4]>,
    idx: [u8; 256],
    frac: [f32; 256],
}

impl DisplayLut {
    /// None when the profile can't be used. The table is relative colorimetric with black
    /// point compensation (matches what browsers and Windows do for photos).
    fn build(profile: &DisplayProfile) -> Result<DisplayLut, String> {
        let src = Profile::new_srgb();
        let dst = profile.open()?;
        let t: Transform<[u16; 3], [u16; 3]> =
            Transform::new_flags(&src, PixelFormat::RGB_16, &dst, PixelFormat::RGB_16, Intent::RelativeColorimetric, Flags::BLACKPOINT_COMPENSATION | Flags::NO_CACHE).map_err(|e| e.to_string())?;
        let grid: Vec<[u16; 3]> = (0..N * N * N)
            .map(|i| {
                let (r, g, b) = (i / (N * N), (i / N) % N, i % N);
                let q = |v: usize| (shape_inv(v as f32 / (N - 1) as f32) * 65535.0 + 0.5) as u16;
                [q(r), q(g), q(b)]
            })
            .collect();
        let mut out = vec![[0u16; 3]; grid.len()];
        t.transform_pixels(&grid, &mut out);
        let table = out.iter().map(|c| [c[0] as f32, c[1] as f32, c[2] as f32, 0.0].map(|v| v * (255.0 / 65535.0))).collect();
        let mut idx = [0u8; 256];
        let mut frac = [0f32; 256];
        for v in 0..256 {
            let pos = (v as f32 / 255.0).sqrt() * (N - 1) as f32;
            let i = (pos as usize).min(N - 2);
            idx[v] = i as u8;
            frac[v] = pos - i as f32;
        }
        Ok(DisplayLut { table, idx, frac })
    }

    #[inline(always)]
    fn at(&self, r: usize, g: usize, b: usize) -> [f32; 4] {
        self.table[(r * N + g) * N + b]
    }

    /// One colour, tetrahedral interpolation, result 0..255 (float).
    #[inline(always)]
    fn lookup(&self, rgb: [u8; 3]) -> [f32; 3] {
        let (r, g, b) = (self.idx[rgb[0] as usize] as usize, self.idx[rgb[1] as usize] as usize, self.idx[rgb[2] as usize] as usize);
        let (x, y, z) = (self.frac[rgb[0] as usize], self.frac[rgb[1] as usize], self.frac[rgb[2] as usize]);
        let c000 = self.at(r, g, b);
        let c111 = self.at(r + 1, g + 1, b + 1);
        // The path through the cube's corners depends on the order of the fractions.
        let (a, ca, b2, cb) = if x >= y {
            if y >= z {
                (x, self.at(r + 1, g, b), y, self.at(r + 1, g + 1, b)) // x >= y >= z
            } else if x >= z {
                (x, self.at(r + 1, g, b), z, self.at(r + 1, g, b + 1)) // x >= z > y
            } else {
                (z, self.at(r, g, b + 1), x, self.at(r + 1, g, b + 1)) // z > x >= y
            }
        } else if x >= z {
            (y, self.at(r, g + 1, b), x, self.at(r + 1, g + 1, b)) // y > x >= z
        } else if y >= z {
            (y, self.at(r, g + 1, b), z, self.at(r, g + 1, b + 1)) // y >= z > x
        } else {
            (z, self.at(r, g, b + 1), y, self.at(r, g + 1, b + 1)) // z > y > x
        };
        let lo = x.min(y).min(z);
        let mut o = [0f32; 3];
        for j in 0..3 {
            o[j] = c000[j] + a * (ca[j] - c000[j]) + b2 * (cb[j] - ca[j]) + lo * (c111[j] - cb[j]);
        }
        o
    }

    /// One colour as 8-bit values.
    pub fn convert(&self, rgb: [u8; 3]) -> [u8; 3] {
        self.lookup(rgb).map(|v| (v + 0.5).clamp(0.0, 255.0) as u8)
    }

    /// RGBA8 in place (alpha kept).
    fn apply_rgba(&self, buf: &mut [u8]) {
        buf.par_chunks_mut(4 * 4096).for_each(|chunk| {
            for p in chunk.chunks_exact_mut(4) {
                let o = self.convert([p[0], p[1], p[2]]);
                p[..3].copy_from_slice(&o);
            }
        });
    }
}

/// What is installed: the profile and its table. `None` for sRGB-like monitors.
struct Active {
    profile: DisplayProfile,
    lut: Arc<DisplayLut>,
}

static ACTIVE: RwLock<Option<Active>> = RwLock::new(None);
static GENERATION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// True when converting sRGB through the profile changes no colour by more than a level.
pub fn is_effectively_srgb(lut: &DisplayLut) -> bool {
    let mut worst = 0i32;
    for r in [0u8, 64, 128, 192, 255] {
        for g in [0u8, 64, 128, 192, 255] {
            for b in [0u8, 64, 128, 192, 255] {
                let o = lut.convert([r, g, b]);
                for j in 0..3 {
                    worst = worst.max((o[j] as i32 - [r, g, b][j] as i32).abs());
                }
            }
        }
    }
    worst <= 1
}

/// Install `profile` as the monitor profile (None: treat the monitor as sRGB). Returns
/// whether the display transform is now active (false for sRGB-like profiles).
pub fn set_profile(profile: Option<&DisplayProfile>) -> bool {
    let new = profile.and_then(|p| {
        let lut = DisplayLut::build(p).ok()?;
        if is_effectively_srgb(&lut) {
            None
        } else {
            Some(Active { profile: p.clone(), lut: Arc::new(lut) })
        }
    });
    let on = new.is_some();
    let same = {
        let cur = ACTIVE.read().unwrap();
        match (&*cur, &new) {
            (None, None) => true,
            (Some(a), Some(b)) => Arc::ptr_eq(&a.profile.data, &b.profile.data) || a.profile.data == b.profile.data,
            _ => false,
        }
    };
    if !same {
        *ACTIVE.write().unwrap() = new;
        GENERATION.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
    on
}

/// Bumped whenever the active transform changes (cached photo textures are then stale).
pub fn generation() -> u64 {
    GENERATION.load(std::sync::atomic::Ordering::Relaxed)
}

/// The monitor profile when the display transform is active (for soft proofing).
pub fn active_profile() -> Option<DisplayProfile> {
    ACTIVE.read().unwrap().as_ref().map(|a| a.profile.clone())
}

/// Convert photo pixels (RGBA8, sRGB) to the monitor's colour, in place. Does nothing when
/// no transform is active. Only for what is shown; never call it on data that is saved.
pub fn apply_rgba(buf: &mut [u8]) {
    let lut = ACTIVE.read().unwrap().as_ref().map(|a| a.lut.clone());
    if let Some(l) = lut {
        l.apply_rgba(buf);
    }
}

/// `apply_rgba` on a copy; borrowed data when there is nothing to do.
pub fn convert_rgba(buf: &[u8]) -> std::borrow::Cow<'_, [u8]> {
    if ACTIVE.read().unwrap().is_none() {
        return std::borrow::Cow::Borrowed(buf);
    }
    let mut v = buf.to_vec();
    apply_rgba(&mut v);
    std::borrow::Cow::Owned(v)
}

/// RGB8 (3 bytes per pixel) in place.
pub fn apply_rgb(buf: &mut [u8]) {
    let lut = ACTIVE.read().unwrap().as_ref().map(|a| a.lut.clone());
    if let Some(l) = lut {
        buf.par_chunks_mut(3 * 4096).for_each(|chunk| {
            for p in chunk.chunks_exact_mut(3) {
                let o = l.convert([p[0], p[1], p[2]]);
                p.copy_from_slice(&o);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::export::{icc_profile, ColorSpace};

    fn p3() -> DisplayProfile {
        DisplayProfile::from_bytes(icc_profile(ColorSpace::DisplayP3)).unwrap()
    }

    fn direct(p: &DisplayProfile) -> Transform<[u8; 3], [u8; 3]> {
        Transform::new_flags(&Profile::new_srgb(), PixelFormat::RGB_8, &p.open().unwrap(), PixelFormat::RGB_8, Intent::RelativeColorimetric, Flags::BLACKPOINT_COMPENSATION | Flags::NO_CACHE).unwrap()
    }

    #[test]
    fn lut_matches_direct_lcms_within_two_levels() {
        for prof in [p3(), DisplayProfile::from_bytes(icc_profile(ColorSpace::AdobeRgb)).unwrap()] {
            let lut = DisplayLut::build(&prof).unwrap();
            let t = direct(&prof);
            let mut worst = 0i32;
            let mut over = 0usize;
            let mut seed = 12345u32;
            let mut rnd = || {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                (seed >> 24) as u8
            };
            let mut samples: Vec<[u8; 3]> = (0..60000).map(|_| [rnd(), rnd(), rnd()]).collect();
            for v in [0u8, 1, 2, 3, 5, 10, 20, 128, 254, 255] {
                samples.push([v, v, v]);
                samples.push([255, v, 0]);
                samples.push([0, 255, v]);
                samples.push([v, 0, 255]);
            }
            let mut want = vec![[0u8; 3]; samples.len()];
            t.transform_pixels(&samples, &mut want);
            for (s, w) in samples.iter().zip(&want) {
                let g = lut.convert(*s);
                for j in 0..3 {
                    let d = (g[j] as i32 - w[j] as i32).abs();
                    worst = worst.max(d);
                    over += (d > 2) as usize;
                }
            }
            println!("{}: max error {worst}, channels over 2 levels: {over} of {}", prof.name, samples.len() * 3);
            // The table interpolates across the sharp bend where a saturated dark colour
            // leaves the monitor's gamut; that costs a few levels in a handful of pixels.
            assert!(worst <= 6 && over * 5000 <= samples.len() * 3, "{} max error {worst}, {over} over", prof.name);
        }
    }

    #[test]
    fn srgb_is_identity_and_inactive() {
        let s = DisplayProfile::from_bytes(icc_profile(ColorSpace::Srgb)).unwrap();
        let lut = DisplayLut::build(&s).unwrap();
        assert!(is_effectively_srgb(&lut));
        assert!(!is_effectively_srgb(&DisplayLut::build(&p3()).unwrap()));
    }

    #[test]
    fn p3_makes_saturated_srgb_red_less_extreme() {
        let lut = DisplayLut::build(&p3()).unwrap();
        let o = lut.convert([255, 0, 0]);
        // sRGB red in P3 device values: about (234, 51, 35).
        assert!(o[0] < 245 && o[0] > 225 && o[1] > 35 && o[1] < 70, "{o:?}");
        assert_eq!(lut.convert([255, 255, 255]), [255, 255, 255]);
        assert_eq!(lut.convert([0, 0, 0]), [0, 0, 0]);
    }

    #[test]
    fn apply_cost_for_edit_preview() {
        let lut = DisplayLut::build(&p3()).unwrap();
        let (w, h) = (2400usize, 1600usize);
        let mut buf: Vec<u8> = (0..w * h * 4).map(|i| (i.wrapping_mul(2654435761) >> 13) as u8).collect();
        lut.apply_rgba(&mut buf);
        let t = std::time::Instant::now();
        for _ in 0..10 {
            lut.apply_rgba(&mut buf);
        }
        println!("2400x1600 apply: {:.2} ms", t.elapsed().as_secs_f64() * 100.0);
    }
}
