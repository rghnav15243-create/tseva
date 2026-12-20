//! Display (monitor) colour management.
//!
//! Photos are rendered as sRGB. To look right on a wide-gamut or calibrated monitor the
//! pixels are converted from sRGB to the monitor's ICC profile just before they are shown.
//! LittleCMS builds a 33^3 table once per profile; pixels are then looked up (tetrahedral
//! interpolation) in parallel. Nothing here touches exports or saved files.
//!
//! The active profile is process-wide (`set_profile`): the app installs the detected
//! monitor profile and every photo upload calls `apply_rgba` (a no-op when there is none,
//! or when the monitor is effectively sRGB).

use lcms2::{Flags, Intent, PixelFormat, Profile, Transform};
use rayon::prelude::*;
use std::sync::{Arc, RwLock};

const N: usize = 33;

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
    pub(crate) fn open(&self) -> Result<Profile, String> {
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

    /// One colour, tetrahedral interpolation, result 0..255 (float). Branch-free: the
    /// fractions are sorted with compare-and-select, then the path c0 -> c1 -> c2 -> c3
    /// through the cell follows that order.
    #[inline(always)]
    fn lookup(&self, rgb: [u8; 3]) -> [f32; 3] {
        let (ir, ig, ib) = (rgb[0] as usize, rgb[1] as usize, rgb[2] as usize);
        let base = (self.idx[ir] as usize * N + self.idx[ig] as usize) * N + self.idx[ib] as usize;
        // Keys: fraction bits (non-negative floats order like integers) over the index step.
        let ka = (self.frac[ir].to_bits() as u64) << 32 | (N * N) as u64;
        let kb = (self.frac[ig].to_bits() as u64) << 32 | N as u64;
        let kc = (self.frac[ib].to_bits() as u64) << 32 | 1;
        let hi = ka.max(kb).max(kc);
        let lo = ka.min(kb).min(kc);
        let mid = ka.wrapping_add(kb).wrapping_add(kc).wrapping_sub(hi).wrapping_sub(lo);
        let f = |k: u64| (f32::from_bits((k >> 32) as u32), (k & 0xffff_ffff) as usize);
        let (a, b, c) = (f(hi), f(mid), f(lo));
        let i1 = base + a.1;
        let i2 = i1 + b.1;
        let i3 = i2 + c.1;
        debug_assert!(i3 < self.table.len());
        // SAFETY: idx <= N-2 so every corner is inside the N^3 table.
        let (c0, c1, c2, c3) = unsafe { (*self.table.get_unchecked(base), *self.table.get_unchecked(i1), *self.table.get_unchecked(i2), *self.table.get_unchecked(i3)) };
        let mut o = [0f32; 3];
        for j in 0..3 {
            o[j] = c0[j] + a.0 * (c1[j] - c0[j]) + b.0 * (c2[j] - c1[j]) + c.0 * (c3[j] - c2[j]);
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

    fn direct(p: &DisplayProfile) -> Transform<[u16; 3], [u16; 3]> {
        Transform::new_flags(&Profile::new_srgb(), PixelFormat::RGB_16, &p.open().unwrap(), PixelFormat::RGB_16, Intent::RelativeColorimetric, Flags::BLACKPOINT_COMPENSATION | Flags::NO_CACHE).unwrap()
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
            let wide: Vec<[u16; 3]> = samples.iter().map(|s| s.map(|v| v as u16 * 257)).collect();
            let mut want16 = vec![[0u16; 3]; samples.len()];
            t.transform_pixels(&wide, &mut want16);
            let want: Vec<[u8; 3]> = want16.iter().map(|c| c.map(|v| ((v as u32 + 128) / 257) as u8)).collect();
            for (s, w) in samples.iter().zip(&want) {
                let g = lut.convert(*s);
                for j in 0..3 {
                    let d = (g[j] as i32 - w[j] as i32).abs();
                    worst = worst.max(d);
                    over += (d > 2) as usize;
                }
            }
            println!("{}: max error {worst}, channels over 2 levels: {over} of {}", prof.name, samples.len() * 3);
            assert!(worst <= 2, "{} max error {worst}, {over} over", prof.name);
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
        // A photo-like image: smooth gradients with some noise.
        let mut buf: Vec<u8> = (0..w * h * 4)
            .map(|i| {
                let (px, c) = (i / 4, i % 4);
                let (x, y) = (px % w, px / w);
                ((x * 255 / w + y * 90 / h + c * 20) as u32 + (i as u32).wrapping_mul(2654435761) % 6) as u8
            })
            .collect();
        lut.apply_rgba(&mut buf);
        let mut best = f64::MAX;
        for _ in 0..20 {
            let t = std::time::Instant::now();
            lut.apply_rgba(&mut buf);
            best = best.min(t.elapsed().as_secs_f64() * 1000.0);
        }
        let t = std::time::Instant::now();
        for p in buf[..4 * 400_000].chunks_exact_mut(4) {
            let o = lut.convert([p[0], p[1], p[2]]);
            p[..3].copy_from_slice(&o);
        }
        println!("single thread: {:.1} Mpx/s", 0.4 / t.elapsed().as_secs_f64());
        println!("2400x1600 apply (best of 20): {best:.2} ms");
    }

    /// Writes the built-in Display P3 / Adobe RGB profiles to $TSEVA_WRITE_ICC_DIR (for manual tests).
    #[test]
    fn write_test_profiles() {
        let Some(dir) = std::env::var_os("TSEVA_WRITE_ICC_DIR") else { return };
        let dir = std::path::PathBuf::from(dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("DisplayP3.icc"), icc_profile(ColorSpace::DisplayP3)).unwrap();
        std::fs::write(dir.join("AdobeRGB.icc"), icc_profile(ColorSpace::AdobeRgb)).unwrap();
    }
}
