//! Soft proofing (like Lightroom's): how the photo will look in another colour space or on
//! a printer, with out-of-gamut warnings for that destination and for the monitor.
//!
//! The ICC work is LittleCMS (the `lcms2` crate). A proofing transform is slow to run per
//! pixel and can't be shared between threads, so it is sampled once into a 33³ table over
//! ProPhoto RGB (wide enough for every colour the render makes); pixels are then looked up
//! (trilinear) in parallel. Each table entry holds the proofed monitor colour (linear,
//! unclamped, so colours beyond the monitor can be flagged) and whether the colour is out
//! of the destination's gamut. The monitor is taken as sRGB: that is what the app shows
//! (it does not colour-manage the display).

use crate::export::{convert_from_srgb, icc_profile, srgb_encode, ColorSpace};
use lcms2::{ColorSpaceSignature, Flags, InfoType, Intent, Locale, PixelFormat, Profile, ProfileClassSignature, Transform};
use rayon::prelude::*;
use std::path::PathBuf;
use std::sync::OnceLock;

/// A profile to proof against.
#[derive(Debug, Clone, PartialEq)]
pub enum ProofProfile {
    Builtin(ColorSpace),
    /// An ICC file (e.g. a printer profile installed in Windows).
    File { name: String, path: PathBuf },
}

impl ProofProfile {
    pub fn name(&self) -> String {
        match self {
            ProofProfile::Builtin(c) => c.name().to_string(),
            ProofProfile::File { name, .. } => name.clone(),
        }
    }
    fn open(&self) -> Result<Profile, String> {
        match self {
            ProofProfile::Builtin(c) => Profile::new_icc(&icc_profile(*c)).map_err(|e| e.to_string()),
            ProofProfile::File { path, .. } => Profile::new_file(path).map_err(|e| format!("{}: {e}", path.display())),
        }
    }
}

/// Folders searched for ICC profiles.
fn profile_dirs() -> Vec<PathBuf> {
    let win = std::env::var("WINDIR").unwrap_or_else(|_| "C:\\Windows".into());
    let mut v = vec![PathBuf::from(format!("{win}\\System32\\spool\\drivers\\color"))];
    if let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")) {
        v.push(PathBuf::from(home).join(".color").join("icc"));
    }
    v.push("/Library/ColorSync/Profiles".into());
    v.push("/usr/share/color/icc".into());
    v
}

/// The profiles soft proofing offers: sRGB, Display P3 and Adobe RGB, then the RGB, CMYK
/// and grey output / display / colour-space profiles installed on this computer (read once).
pub fn profiles() -> &'static [ProofProfile] {
    static LIST: OnceLock<Vec<ProofProfile>> = OnceLock::new();
    LIST.get_or_init(|| {
        let mut v: Vec<ProofProfile> = [ColorSpace::Srgb, ColorSpace::DisplayP3, ColorSpace::AdobeRgb].into_iter().map(ProofProfile::Builtin).collect();
        let mut files = Vec::new();
        for dir in profile_dirs() {
            let Ok(rd) = std::fs::read_dir(&dir) else { continue };
            for e in rd.flatten() {
                let p = e.path();
                let ext = p.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
                if ext != "icc" && ext != "icm" {
                    continue;
                }
                let Ok(prof) = Profile::new_file(&p) else { continue };
                let class_ok = matches!(prof.device_class(), ProfileClassSignature::OutputClass | ProfileClassSignature::DisplayClass | ProfileClassSignature::ColorSpaceClass);
                let space_ok = matches!(prof.color_space(), ColorSpaceSignature::RgbData | ColorSpaceSignature::CmykData | ColorSpaceSignature::GrayData);
                if !class_ok || !space_ok {
                    continue;
                }
                let name = prof.info(InfoType::Description, Locale::none()).filter(|s| !s.trim().is_empty()).unwrap_or_else(|| p.file_stem().unwrap_or_default().to_string_lossy().into_owned());
                files.push(ProofProfile::File { name: name.trim().to_string(), path: p });
            }
        }
        files.sort_by_key(|f| f.name().to_lowercase());
        files.dedup_by_key(|f| f.name());
        v.extend(files);
        v
    })
}

/// How colours outside the destination are brought in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RenderIntent {
    Perceptual,
    Relative,
}

/// Soft-proofing settings.
#[derive(Debug, Clone, PartialEq)]
pub struct ProofSettings {
    pub profile: ProofProfile,
    pub intent: RenderIntent,
    /// Simulate Paper & Ink: the paper's white and the ink's black (absolute colorimetric).
    pub paper_ink: bool,
}

const N: usize = 33;

/// A soft-proofing table, made from [`ProofSettings`].
pub struct Proof {
    /// Proofed monitor colour per grid point (linear sRGB, unclamped).
    color: Vec<[f32; 3]>,
    /// 1 where the destination can't print / show the colour.
    out: Vec<f32>,
    /// The paper's colour on the monitor (sRGB, display values 0..1).
    pub paper: [f32; 3],
    /// The table holds the monitor profile's own (encoded) values instead of linear sRGB.
    pub native: bool,
}

impl Proof {
    pub fn new(s: &ProofSettings) -> Result<Proof, String> {
        let input = Profile::new_icc(&icc_profile(ColorSpace::ProPhoto)).map_err(|e| e.to_string())?;
        let proof = s.profile.open()?;
        // The display end of the proof: the monitor's own profile when colour management is on.
        let native_monitor = crate::display::active_profile().and_then(|p| p.open().ok());
        let native = native_monitor.is_some();
        let monitor = native_monitor.unwrap_or_else(Profile::new_srgb);
        let intent = match s.intent {
            RenderIntent::Perceptual => Intent::Perceptual,
            RenderIntent::Relative => Intent::RelativeColorimetric,
        };
        let proof_intent = if s.paper_ink { Intent::AbsoluteColorimetric } else { Intent::RelativeColorimetric };
        let mut flags = Flags::SOFT_PROOFING;
        if !s.paper_ink {
            flags = flags | Flags::BLACKPOINT_COMPENSATION;
        }
        let grid: Vec<[u16; 3]> = (0..N * N * N)
            .map(|i| {
                let (r, g, b) = (i / (N * N), (i / N) % N, i % N);
                let q = |v: usize| (v * 65535 / (N - 1)) as u16;
                [q(r), q(g), q(b)]
            })
            .collect();
        let t: Transform<[u16; 3], [f32; 3]> = Transform::new_proofing(&input, PixelFormat::RGB_16, &monitor, PixelFormat::RGB_FLT, &proof, intent, proof_intent, flags).map_err(|e| e.to_string())?;
        let mut color = vec![[0f32; 3]; grid.len()];
        t.transform_pixels(&grid, &mut color);
        // sRGB-encoded → linear (lcms float output is the encoded value, unbounded).
        if !native {
            for c in &mut color {
                for v in c.iter_mut() {
                    *v = crate::export::srgb_decode(*v);
                }
            }
        }
        // Gamut check: lcms replaces out-of-gamut colours by the alarm colour.
        let alarm = [1u16, 2, 3];
        let mut codes = [0u16; 16];
        codes[..3].copy_from_slice(&alarm);
        #[allow(deprecated)]
        Transform::<[u16; 3], [u16; 3]>::set_global_alarm_codes(codes);
        let g: Transform<[u16; 3], [u16; 3]> =
            Transform::new_proofing(&input, PixelFormat::RGB_16, &monitor, PixelFormat::RGB_16, &proof, intent, proof_intent, flags | Flags::GAMUT_CHECK).map_err(|e| e.to_string())?;
        let mut checked = vec![[0u16; 3]; grid.len()];
        g.transform_pixels(&grid, &mut checked);
        let out = checked.iter().map(|c| if *c == alarm { 1.0 } else { 0.0 }).collect();
        let white = color[N * N * N - 1];
        let paper = if s.paper_ink { white.map(|v| if native { v } else { srgb_encode(v) }.clamp(0.0, 1.0)) } else { [1.0; 3] };
        Ok(Proof { color, out, paper, native })
    }

    /// Trilinear lookup of ProPhoto display values (0..1): (linear monitor colour, out of gamut 0..1).
    #[inline]
    fn lookup(&self, p: [f32; 3]) -> ([f32; 3], f32) {
        let f = p.map(|v| v.clamp(0.0, 1.0) * (N - 1) as f32);
        let i = f.map(|v| (v as usize).min(N - 2));
        let t = [f[0] - i[0] as f32, f[1] - i[1] as f32, f[2] - i[2] as f32];
        let mut c = [0f32; 3];
        let mut o = 0f32;
        for corner in 0..8 {
            let (dr, dg, db) = (corner >> 2 & 1, corner >> 1 & 1, corner & 1);
            let w = (if dr == 1 { t[0] } else { 1.0 - t[0] }) * (if dg == 1 { t[1] } else { 1.0 - t[1] }) * (if db == 1 { t[2] } else { 1.0 - t[2] });
            if w == 0.0 {
                continue;
            }
            let k = ((i[0] + dr) * N + i[1] + dg) * N + i[2] + db;
            for j in 0..3 {
                c[j] += w * self.color[k][j];
            }
            o += w * self.out[k];
        }
        (c, o)
    }

    /// Render output (`px`: sRGB display values, not clamped, 3 per pixel) → the proofed photo
    /// as 8-bit RGBA, with the warnings: destination gamut in red, monitor gamut in blue.
    pub fn apply(&self, px: &[f32], out: &mut [u8], dest_warning: bool, monitor_warning: bool) {
        px.par_chunks(3 * 1024).zip(out.par_chunks_mut(4 * 1024)).for_each(|(src, o)| {
            let mut wide = src.to_vec();
            convert_from_srgb(&mut wide, ColorSpace::ProPhoto);
            for (p, o) in wide.chunks_exact(3).zip(o.chunks_exact_mut(4)) {
                let (c, oog) = self.lookup([p[0], p[1], p[2]]);
                let rgb = if dest_warning && oog > 0.5 {
                    [255, 40, 40]
                } else if monitor_warning && c.iter().any(|v| *v < -0.002 || *v > 1.002) {
                    [40, 110, 255]
                } else {
                    c.map(|v| (if self.native { v } else { srgb_encode(v) }.clamp(0.0, 1.0) * 255.0 + 0.5) as u8)
                };
                o[..3].copy_from_slice(&rgb);
                o[3] = 255;
            }
        });
    }
}

/// No proofing table: the render as is, with (`warn`) colours the sRGB monitor can't show in blue.
pub fn monitor_warning(px: &[f32], out: &mut [u8], warn: bool) {
    px.par_chunks(3 * 1024).zip(out.par_chunks_mut(4 * 1024)).for_each(|(src, o)| {
        for (p, o) in src.chunks_exact(3).zip(o.chunks_exact_mut(4)) {
            let outside = warn && p.iter().any(|v| *v < -0.002) && p.iter().any(|v| *v > 0.002);
            let rgb = if outside { [40, 110, 255] } else { [p[0], p[1], p[2]].map(|v| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8) };
            o[..3].copy_from_slice(&rgb);
            o[3] = 255;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proof_srgb_is_nearly_identity_and_flags_wide_colours() {
        let s = ProofSettings { profile: ProofProfile::Builtin(ColorSpace::Srgb), intent: RenderIntent::Relative, paper_ink: false };
        let p = Proof::new(&s).unwrap();
        // Grey and an in-gamut colour come back (within 8-bit rounding of the table).
        let px = [0.5f32, 0.5, 0.5, 0.8, 0.3, 0.2];
        let mut out = [0u8; 8];
        p.apply(&px, &mut out, true, false);
        assert!((out[0] as i32 - 128).abs() <= 2 && (out[1] as i32 - 128).abs() <= 2, "{out:?}");
        assert!((out[4] as i32 - 204).abs() <= 3 && (out[5] as i32 - 77).abs() <= 3 && (out[6] as i32 - 51).abs() <= 3, "{out:?}");
        // A colour beyond sRGB (negative blue in sRGB) is out of the destination's gamut.
        let px = [0.0f32, 0.9, -0.3];
        let mut out = [0u8; 4];
        p.apply(&px, &mut out, true, false);
        assert_eq!(&out[..3], &[255, 40, 40]);
        // Paper & ink: sRGB's own white is still white.
        let s = ProofSettings { paper_ink: true, ..s };
        let p = Proof::new(&s).unwrap();
        assert!(p.paper.iter().all(|v| *v > 0.97), "{:?}", p.paper);
    }

    #[test]
    fn proof_lists_builtin_profiles() {
        let l = profiles();
        assert!(l.len() >= 3);
        assert_eq!(l[0].name(), "sRGB");
    }
}
