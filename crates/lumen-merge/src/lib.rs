//! Photo Merge: HDR, Panorama (and HDR Panorama) and Flat-Field Correction.
//!
//! Every merge works in two passes. The first reads small copies of the photos (LibRaw's
//! fast half-size decode, then shrunk), aligns them and makes the preview shown in the
//! dialog. The second, when Merge is pressed, reads each photo at full size one at a time
//! and adds it into the result, so memory stays at about one photo plus the result. The
//! result is a linear 16-bit float DNG next to the sources (see `lumen_raw::write_linear_dng`)
//! that Lumen edits like a RAW.

pub mod features;
pub mod flatfield;
pub mod geom;
pub mod hdr;
pub mod image;
pub mod pano;

use image::Img;
use lumen_develop::{CameraLook, Linear, Params};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

/// Long side of the small copies used for alignment and the preview.
pub const SMALL_EDGE: usize = 1600;

/// `progress(fraction 0..1, what is happening)`, called from worker threads.
pub type Progress<'a> = &'a (dyn Fn(f32, &str) + Sync);

/// One source photo's metadata.
#[derive(Clone, Debug)]
pub struct Source {
    pub path: PathBuf,
    pub info: lumen_raw::RawInfo,
    pub meta: lumen_raw::RawMeta,
}

impl Source {
    pub fn read(path: &Path) -> Result<Self, String> {
        let raw = lumen_raw::RawFile::open(path).map_err(|e| format!("{}: {e}", name(path)))?;
        Ok(Self { path: path.to_path_buf(), info: raw.info(), meta: raw.meta() })
    }

    /// Exposure as log2(time × ISO ÷ f²): one more = one stop brighter.
    pub fn ev(&self) -> f32 {
        let i = &self.info;
        let t = if i.shutter > 0.0 { i.shutter } else { 1.0 / 60.0 };
        let iso = if i.iso > 0.0 { i.iso } else { 100.0 };
        let n = if i.aperture > 0.0 { i.aperture } else { 8.0 };
        (t * iso / (n * n)).log2()
    }

    pub fn long_side(&self) -> usize {
        self.info.width.max(self.info.height) as usize
    }
}

pub fn name(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

/// A photo at half size (the fast decode), with its default look.
pub fn load_half(src: &Source) -> Result<(Img, CameraLook), String> {
    let edge = (src.long_side() / 2).max(1) as u32;
    let lin = lumen_develop::load(&src.path, if src.long_side() < 2400 { 0 } else { edge }).map_err(|e| format!("{}: {e}", name(&src.path)))?;
    let look = lin.look.clone();
    Ok((Img { w: lin.width as usize, h: lin.height as usize, data: lin.data }, look))
}

/// A photo at full size.
pub fn load_full(src: &Source) -> Result<Img, String> {
    let lin = lumen_develop::load(&src.path, 0).map_err(|e| format!("{}: {e}", name(&src.path)))?;
    Ok(Img { w: lin.width as usize, h: lin.height as usize, data: lin.data })
}

pub fn check(cancel: &AtomicBool) -> Result<(), String> {
    if cancel.load(Ordering::Relaxed) {
        Err("Cancelled".into())
    } else {
        Ok(())
    }
}

/// Renders a linear image with a look and settings to 8-bit RGBA (for previews).
pub fn render_rgba(img: &Img, look: &CameraLook, p: &Params) -> (usize, usize, Vec<u8>) {
    let lin = Linear::new(img.w as u32, img.h as u32, img.data.clone(), look.clone());
    let (w, h) = lumen_develop::output_size(&lin, p);
    let mut out = vec![0u8; (w * h * 4) as usize];
    lumen_develop::render(&lin, p, &mut out);
    (w as usize, h as usize, out)
}

/// Auto Settings for a merged result (Lightroom's Auto tone), as saved settings text.
pub fn auto_settings(small: &Img, look: &CameraLook) -> String {
    let lin = Linear::new(small.w as u32, small.h as u32, small.data.clone(), look.clone());
    lumen_develop::auto_tone(&lin, &Params::default()).to_text()
}

/// "IMG_0001-HDR.dng" next to the first source; "-2", "-3"… when taken.
pub fn output_path(first: &Path, suffix: &str) -> PathBuf {
    let dir = first.parent().unwrap_or(Path::new("."));
    let stem = first.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "Merged".into());
    let mut p = dir.join(format!("{stem}-{suffix}.dng"));
    let mut n = 2;
    while p.exists() {
        p = dir.join(format!("{stem}-{suffix}-{n}.dng"));
        n += 1;
    }
    p
}

/// What a finished merge made.
#[derive(Debug, Clone)]
pub struct Merged {
    pub path: PathBuf,
    /// Auto Settings to store for the new photo, when asked for.
    pub settings: Option<String>,
    pub width: usize,
    pub height: usize,
}

/// Writes the result as a linear DNG with a preview made with `look`.
pub fn write_result(img: &Img, look: &CameraLook, src: &Source, software: &str, sources: &[PathBuf], out: &Path, auto: bool) -> Result<Merged, String> {
    let small = img.shrink(SMALL_EDGE);
    let (pw, ph, rgba) = render_rgba(&small, look, &Params::default());
    let rgb: Vec<u8> = rgba.chunks_exact(4).flat_map(|c| [c[0], c[1], c[2]]).collect();
    let mut jpg = Vec::new();
    jpeg_encoder::Encoder::new(&mut jpg, 90).encode(&rgb, pw as u16, ph as u16, jpeg_encoder::ColorType::Rgb).map_err(|e| e.to_string())?;
    let i = &src.info;
    let meta = lumen_raw::DngMeta {
        make: i.make.clone(),
        model: i.model.clone(),
        lens: i.lens.clone(),
        iso: i.iso,
        shutter: i.shutter,
        aperture: i.aperture,
        focal_len: i.focal_len,
        timestamp: i.timestamp,
        datetime: src.meta.datetime.clone(),
        artist: src.meta.artist.clone(),
        camera_wb: i.camera_wb,
        daylight_wb: i.daylight_wb,
        software: format!("Lumen {software}"),
        sources: sources.iter().map(|p| name(p)).collect(),
    };
    lumen_raw::write_linear_dng(out, img.w as u32, img.h as u32, &img.data, &meta, Some((&jpg, pw as u32, ph as u32))).map_err(|e| format!("Couldn't write {}: {e}", out.display()))?;
    Ok(Merged { path: out.to_path_buf(), settings: auto.then(|| auto_settings(&small, look)), width: img.w, height: img.h })
}
