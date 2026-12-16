//! Thumbnails and screen-size previews built from the JPEGs embedded in RAW files.
//! No RAW decoding happens here, which is what keeps browsing fast.

use std::path::{Path, PathBuf};

use image::{imageops, DynamicImage, ImageFormat, RgbaImage};
use lumen_raw::{Preview, RawFile};

/// Long edge of grid thumbnails, in pixels.
pub const THUMB_EDGE: u32 = 384;

#[derive(Debug)]
pub struct Error(pub String);

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

impl From<lumen_raw::Error> for Error {
    fn from(e: lumen_raw::Error) -> Self {
        Error(e.to_string())
    }
}

impl From<image::ImageError> for Error {
    fn from(e: image::ImageError) -> Self {
        Error(format!("image: {e}"))
    }
}

/// What a thumbnail is made from; size + mtime invalidate the cache when a file changes.
#[derive(Debug, Clone)]
pub struct Source {
    pub path: PathBuf,
    pub file_size: u64,
    pub mtime: i64,
    /// LibRaw flip code.
    pub flip: i32,
}

fn decode(preview: Preview) -> Result<DynamicImage, Error> {
    match preview {
        Preview::Jpeg(bytes) => Ok(image::load_from_memory_with_format(&bytes, ImageFormat::Jpeg)?),
        Preview::Rgb8 { width, height, data } => image::RgbImage::from_raw(width, height, data)
            .map(DynamicImage::ImageRgb8)
            .ok_or_else(|| Error("bad bitmap preview".into())),
    }
}

/// Embedded previews are stored in sensor orientation; apply the camera's rotation.
fn orient(img: DynamicImage, flip: i32) -> DynamicImage {
    match flip {
        3 => img.rotate180(),
        5 => img.rotate270(),
        6 => img.rotate90(),
        _ => img,
    }
}

fn shrink(img: &DynamicImage, max_edge: u32) -> RgbaImage {
    let (w, h) = (img.width(), img.height());
    if w.max(h) <= max_edge {
        return img.to_rgba8();
    }
    let scale = max_edge as f64 / w.max(h) as f64;
    let (nw, nh) = (((w as f64 * scale).round() as u32).max(1), ((h as f64 * scale).round() as u32).max(1));
    // Area-averaging downscale: fast and alias-free for large reductions.
    imageops::thumbnail(&img.to_rgba8(), nw, nh)
}

/// Screen-size preview from the largest embedded JPEG.
pub fn load_display(src: &Source, max_edge: u32) -> Result<RgbaImage, Error> {
    let mut raw = RawFile::open(&src.path)?;
    let img = orient(decode(raw.preview()?)?, src.flip);
    Ok(shrink(&img, max_edge))
}

/// Full-resolution embedded preview, for 1:1 zoom.
pub fn load_full(src: &Source) -> Result<RgbaImage, Error> {
    let mut raw = RawFile::open(&src.path)?;
    Ok(orient(decode(raw.preview()?)?, src.flip).to_rgba8())
}

/// Thumbnails cached on disk as small JPEGs, so reopening a folder is instant.
pub struct ThumbCache {
    dir: PathBuf,
}

/// FNV-1a: stable across Rust versions, unlike `DefaultHasher`.
fn fnv1a(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in bytes {
        h ^= *b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

impl ThumbCache {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        let dir = dir.into();
        let _ = std::fs::create_dir_all(&dir);
        Self { dir }
    }

    fn cache_path(&self, src: &Source) -> PathBuf {
        let key = format!("{}|{}|{}|{}|{}", src.path.to_string_lossy(), src.file_size, src.mtime, src.flip, THUMB_EDGE);
        let h = fnv1a(key.as_bytes());
        // Two-level fan-out keeps directories small for big catalogs.
        self.dir.join(format!("{:02x}", h >> 56)).join(format!("{h:016x}.jpg"))
    }

    /// Returns (thumbnail, came_from_cache).
    pub fn get(&self, src: &Source) -> Result<(RgbaImage, bool), Error> {
        let cached = self.cache_path(src);
        if let Ok(bytes) = std::fs::read(&cached) {
            if let Ok(img) = image::load_from_memory_with_format(&bytes, ImageFormat::Jpeg) {
                return Ok((img.to_rgba8(), true));
            }
        }
        let thumb = generate_thumbnail(&src.path, src.flip)?;
        if let Some(dir) = cached.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        // Best effort: a failed cache write only costs speed next time.
        let tmp = cached.with_extension("tmp");
        let rgb = DynamicImage::ImageRgba8(thumb.clone()).to_rgb8();
        if rgb.save_with_format(&tmp, ImageFormat::Jpeg).is_ok() {
            let _ = std::fs::rename(&tmp, &cached);
        }
        Ok((thumb, false))
    }
}

/// Builds a thumbnail from the cheapest embedded preview that is big enough.
pub fn generate_thumbnail(path: &Path, flip: i32) -> Result<RgbaImage, Error> {
    let mut raw = RawFile::open(path)?;
    let img = orient(decode(raw.preview_for_width(THUMB_EDGE)?)?, flip);
    Ok(shrink(&img, THUMB_EDGE))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn orientation() {
        let img = DynamicImage::ImageRgba8(RgbaImage::new(30, 20));
        assert_eq!(orient(img.clone(), 6).width(), 20);
        assert_eq!(orient(img.clone(), 5).width(), 20);
        assert_eq!(orient(img, 3).width(), 30);
    }

    #[test]
    fn shrink_keeps_aspect() {
        let img = DynamicImage::ImageRgba8(RgbaImage::new(6000, 4000));
        let s = shrink(&img, 384);
        assert_eq!((s.width(), s.height()), (384, 256));
    }
}
