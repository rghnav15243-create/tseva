//! Printer ICC profiles: converting art to what the printer expects, and soft proofing.

use std::path::Path;

use image::RgbImage;
use lcms2::{Flags, Intent, PixelFormat, Profile, Transform};

/// sRGB art converted to the printer profile's device values (relative colorimetric, black point
/// compensation). The driver must then print without its own colour management.
pub fn to_profile(img: &mut RgbImage, profile: &Path) -> Result<(), String> {
    let dest = Profile::new_file(profile).map_err(|e| format!("{}: {e}", profile.display()))?;
    let t: Transform<[u8; 3], [u8; 3]> = Transform::new_flags(&Profile::new_srgb(), PixelFormat::RGB_8, &dest, PixelFormat::RGB_8, Intent::RelativeColorimetric, Flags::BLACKPOINT_COMPENSATION).map_err(|e| e.to_string())?;
    run(img, |src, out| t.transform_pixels(src, out));
    Ok(())
}

/// How the art will look on that printer, shown on the monitor (sRGB in, sRGB out, through the profile).
pub fn soft_proof(img: &mut RgbImage, profile: &Path) -> Result<(), String> {
    let proof = Profile::new_file(profile).map_err(|e| format!("{}: {e}", profile.display()))?;
    let srgb = Profile::new_srgb();
    let t: Transform<[u8; 3], [u8; 3]> =
        Transform::new_proofing(&srgb, PixelFormat::RGB_8, &srgb, PixelFormat::RGB_8, &proof, Intent::RelativeColorimetric, Intent::RelativeColorimetric, Flags::SOFT_PROOFING | Flags::BLACKPOINT_COMPENSATION).map_err(|e| e.to_string())?;
    run(img, |src, out| t.transform_pixels(src, out));
    Ok(())
}

fn run(img: &mut RgbImage, f: impl Fn(&[[u8; 3]], &mut [[u8; 3]])) {
    let src: Vec<[u8; 3]> = img.as_raw().chunks_exact(3).map(|c| [c[0], c[1], c[2]]).collect();
    let mut out = vec![[0u8; 3]; src.len()];
    f(&src, &mut out);
    for (d, o) in img.as_mut().chunks_exact_mut(3).zip(out) {
        d.copy_from_slice(&o);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_profile_is_an_error_not_a_crash() {
        let mut img = RgbImage::from_pixel(4, 4, image::Rgb([10, 20, 30]));
        assert!(to_profile(&mut img, Path::new("does-not-exist.icc")).is_err());
        assert!(soft_proof(&mut img, Path::new("does-not-exist.icc")).is_err());
    }
}
