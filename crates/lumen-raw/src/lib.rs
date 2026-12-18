//! Safe Rust API over LibRaw, through Lumen's own C shim. JPEG, PNG, TIFF and HEIC files
//! open through the same [`RawFile`] (see `bitmap`), so the rest of Lumen treats every
//! photo alike.

mod bitmap;
mod dng;
pub use bitmap::HEIC_HELP;
pub use dng::{write_linear_dng, DngMeta};

use std::ffi::{c_char, c_int, c_uint, c_void, CStr};
use std::fmt;
use std::path::Path;

#[repr(C)]
struct FfiInfo {
    make: [c_char; 64],
    model: [c_char; 64],
    lens: [c_char; 128],
    iso: f32,
    shutter: f32,
    aperture: f32,
    focal_len: f32,
    timestamp: i64,
    width: c_int,
    height: c_int,
    raw_width: c_int,
    raw_height: c_int,
    flip: c_int,
    cam_mul: [f32; 4],
    pre_mul: [f32; 4],
}

#[repr(C)]
struct FfiMeta {
    artist: [c_char; 64],
    datetime: [c_char; 20],
    has_gps: c_int,
    lat: f64,
    lon: f64,
    alt: f64,
}

#[repr(C)]
struct FfiImage {
    kind: c_int,
    width: c_int,
    height: c_int,
    colors: c_int,
    bits: c_int,
    data: *const u8,
    data_size: c_uint,
    opaque: *mut c_void,
}

#[repr(C)]
struct FfiDevelopOpts {
    half_size: c_int,
    linear: c_int,
    output_color: c_int,
    demosaic: c_int,
    use_camera_wb: c_int,
}

extern "C" {
    fn lumen_raw_version() -> *const c_char;
    fn lumen_raw_strerror(code: c_int) -> *const c_char;
    fn lumen_raw_open_buffer(buf: *const u8, len: usize, out: *mut *mut c_void) -> c_int;
    fn lumen_raw_open_path(path: *const c_void, out: *mut *mut c_void) -> c_int;
    fn lumen_raw_preview_index(h: *mut c_void, index: c_int, out: *mut FfiImage) -> c_int;
    fn lumen_raw_close(h: *mut c_void);
    fn lumen_raw_info(h: *mut c_void, out: *mut FfiInfo) -> c_int;
    fn lumen_raw_meta(h: *mut c_void, out: *mut FfiMeta) -> c_int;
    fn lumen_raw_af(h: *mut c_void, sony: *mut u16, data: *mut *const u8, tag: *mut u32, order: *mut i16) -> u32;
    fn lumen_raw_preview(h: *mut c_void, out: *mut FfiImage) -> c_int;
    fn lumen_raw_develop(h: *mut c_void, opts: *const FfiDevelopOpts, out: *mut FfiImage) -> c_int;
    fn lumen_raw_free_image(img: *mut FfiImage);
    fn lumen_raw_thumb_list(
        h: *mut c_void,
        formats: *mut c_int,
        widths: *mut c_int,
        heights: *mut c_int,
        lengths: *mut c_uint,
        cap: c_int,
    ) -> c_int;
}

/// One embedded preview as listed in the file (LibRaw internal format code).
#[derive(Debug, Clone, Copy)]
pub struct ThumbEntry {
    pub format: i32,
    pub width: u32,
    pub height: u32,
    pub bytes: u32,
}

/// LibRaw version string, e.g. "0.21.3-Release".
pub fn libraw_version() -> String {
    unsafe { CStr::from_ptr(lumen_raw_version()) }.to_string_lossy().into_owned()
}

#[derive(Debug)]
pub enum Error {
    Io(std::io::Error),
    LibRaw { code: i32, message: String },
    /// A JPEG/PNG/TIFF/HEIC that could not be decoded.
    Decode(String),
    /// The system can't decode this kind of file (HEIC without the Windows extension).
    Unsupported(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Io(e) => write!(f, "I/O error: {e}"),
            Error::LibRaw { code, message } => write!(f, "LibRaw error {code}: {message}"),
            Error::Decode(m) => write!(f, "cannot decode: {m}"),
            Error::Unsupported(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Io(e)
    }
}

fn check(code: c_int) -> Result<(), Error> {
    if code == 0 {
        return Ok(());
    }
    let message = unsafe { CStr::from_ptr(lumen_raw_strerror(code)) }
        .to_string_lossy()
        .into_owned();
    Err(Error::LibRaw { code, message })
}

fn cstr_field(buf: &[c_char]) -> String {
    let bytes: Vec<u8> = buf.iter().take_while(|&&c| c != 0).map(|&c| c as u8).collect();
    String::from_utf8_lossy(&bytes).trim().to_string()
}

#[derive(Debug, Clone)]
pub struct RawInfo {
    pub make: String,
    pub model: String,
    pub lens: String,
    pub iso: f32,
    /// Seconds.
    pub shutter: f32,
    pub aperture: f32,
    pub focal_len: f32,
    /// Unix seconds.
    pub timestamp: i64,
    pub width: u32,
    pub height: u32,
    pub raw_width: u32,
    pub raw_height: u32,
    /// LibRaw flip code: 0 none, 3 = 180°, 5 = 90° CCW, 6 = 90° CW.
    pub flip: i32,
    pub camera_wb: [f32; 4],
    /// Daylight (D65) multipliers, for converting the camera's white balance to Kelvin.
    pub daylight_wb: [f32; 4],
}

/// Extra metadata, for export.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RawMeta {
    pub artist: String,
    /// Capture time as the camera wrote it ("YYYY:MM:DD HH:MM:SS"), empty if unknown.
    pub datetime: String,
    /// Latitude, longitude (signed degrees) and altitude (metres), when the file has them.
    pub gps: Option<(f64, f64, f64)>,
}

/// Embedded preview, as stored in the file.
pub enum Preview {
    Jpeg(Vec<u8>),
    Rgb8 { width: u32, height: u32, data: Vec<u8> },
}

/// Output colour space for developed images.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColorSpace {
    Srgb,
    ProPhoto,
}

#[derive(Debug, Clone, Copy)]
pub struct DevelopOptions {
    pub half_size: bool,
    /// Linear light with no auto-brightening (input to our own pipeline).
    /// When false, LibRaw applies its default display gamma and brightening.
    pub linear: bool,
    pub color_space: ColorSpace,
    pub use_camera_wb: bool,
}

impl Default for DevelopOptions {
    fn default() -> Self {
        Self { half_size: false, linear: false, color_space: ColorSpace::Srgb, use_camera_wb: true }
    }
}

/// 16-bit interleaved RGB image.
pub struct Image16 {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u16>,
}

/// An opened RAW file. Not `Sync`: use one per thread.
/// One autofocus area: centre and size as fractions of the stored image.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FocusArea {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub in_focus: bool,
}

/// Canon AFInfo2/AFInfo3 (int16s): size, area mode, N, valid, canon w/h, AF image w/h, then
/// N widths, N heights, N x and N y (from the centre, y up), then the in-focus bits.
fn canon_af(b: &[u8], le: bool) -> Vec<FocusArea> {
    let word = |i: usize| -> Option<i16> {
        let p = b.get(i * 2..i * 2 + 2)?;
        Some(if le { i16::from_le_bytes([p[0], p[1]]) } else { i16::from_be_bytes([p[0], p[1]]) })
    };
    let (Some(n), Some(aw), Some(ah)) = (word(2), word(6), word(7)) else { return Vec::new() };
    let (n, aw, ah) = (n.max(0) as usize, aw as f32, ah as f32);
    if n == 0 || n > 2000 || aw <= 0.0 || ah <= 0.0 {
        return Vec::new();
    }
    let bits = 8 + 4 * n;
    let mut out = Vec::new();
    for i in 0..n {
        let (Some(w), Some(h), Some(x), Some(y)) = (word(8 + i), word(8 + n + i), word(8 + 2 * n + i), word(8 + 3 * n + i)) else { break };
        if w <= 0 || h <= 0 {
            continue;
        }
        let in_focus = word(bits + i / 16).is_some_and(|m| (m as u16) >> (i % 16) & 1 == 1);
        out.push(FocusArea { x: 0.5 + x as f32 / aw, y: 0.5 - y as f32 / ah, w: w as f32 / aw, h: h as f32 / ah, in_focus });
    }
    // Only the areas that were in focus, when the camera says which.
    if out.iter().any(|a| a.in_focus) {
        out.retain(|a| a.in_focus);
    }
    out
}

pub struct RawFile {
    handle: *mut c_void,
    // When opened from memory, LibRaw reads from this buffer, so it must outlive the handle.
    _buf: Option<Box<[u8]>>,
    /// Set for JPEG/PNG/TIFF/HEIC files (then `handle` is null).
    bitmap: Option<Box<bitmap::Bitmap>>,
    /// Set for linear DNGs written by Lumen (Photo Merge): read here, not by LibRaw.
    linear: Option<Box<dng::LinearDng>>,
}

unsafe impl Send for RawFile {}

impl RawFile {
    /// Opens from disk. Only the needed parts of the file are read, so metadata
    /// and previews are cheap even for 40 MB RAWs.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, Error> {
        let path = path.as_ref();
        if !path.is_file() {
            return Err(Error::Io(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!("{} not found", path.display()),
            )));
        }
        if let Some(kind) = path.extension().and_then(|e| e.to_str()).and_then(bitmap::Kind::of) {
            let b = bitmap::Bitmap::open(path, kind)?;
            return Ok(Self { handle: std::ptr::null_mut(), _buf: None, bitmap: Some(Box::new(b)), linear: None });
        }
        if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("dng")) {
            if let Some(d) = dng::sniff(path) {
                return Ok(Self { handle: std::ptr::null_mut(), _buf: None, bitmap: None, linear: Some(Box::new(d)) });
            }
        }
        #[cfg(windows)]
        let encoded: Vec<u16> = {
            use std::os::windows::ffi::OsStrExt;
            path.as_os_str().encode_wide().chain(std::iter::once(0)).collect()
        };
        #[cfg(not(windows))]
        let encoded: Vec<u8> = {
            use std::os::unix::ffi::OsStrExt;
            path.as_os_str().as_bytes().iter().copied().chain(std::iter::once(0)).collect()
        };
        let mut handle = std::ptr::null_mut();
        check(unsafe { lumen_raw_open_path(encoded.as_ptr() as *const c_void, &mut handle) })?;
        Ok(Self { handle, _buf: None, bitmap: None, linear: None })
    }

    pub fn from_bytes(bytes: Vec<u8>) -> Result<Self, Error> {
        let buf = bytes.into_boxed_slice();
        let mut handle = std::ptr::null_mut();
        check(unsafe { lumen_raw_open_buffer(buf.as_ptr(), buf.len(), &mut handle) })?;
        Ok(Self { handle, _buf: Some(buf), bitmap: None, linear: None })
    }

    /// True for JPEG/PNG/TIFF/HEIC files (no RAW data, no camera white balance).
    pub fn is_bitmap(&self) -> bool {
        self.bitmap.is_some()
    }

    /// For linear DNGs made by Lumen (merged photos): the pixels as linear sRGB floats,
    /// white-balanced, 1.0 = white and more for HDR; `half` = half size. `None` for any
    /// other file (use [`RawFile::develop`]).
    pub fn linear_rgb(&self, half: bool) -> Option<Result<(u32, u32, Vec<f32>), Error>> {
        self.linear.as_ref().map(|d| d.linear(half))
    }

    /// True for linear DNGs made by Lumen (see [`RawFile::linear_rgb`]).
    pub fn is_linear(&self) -> bool {
        self.linear.is_some()
    }

    /// The photos a Lumen-made DNG was merged from (file names), if it says.
    pub fn merge_sources(&self) -> Vec<String> {
        self.linear.as_ref().map(|d| d.sources.clone()).unwrap_or_default()
    }

    /// For JPEG/PNG/TIFF/HEIC files: the pixels in linear-light sRGB (0..1, interleaved RGB),
    /// turned upright; `half` = half size. Errors for RAWs (use [`RawFile::develop`]).
    pub fn bitmap_linear(&self, half: bool) -> Result<(u32, u32, Vec<f32>), Error> {
        match &self.bitmap {
            Some(b) => b.linear(half),
            None => Err(Error::Decode("not a bitmap file".into())),
        }
    }

    pub fn info(&self) -> RawInfo {
        if let Some(b) = &self.bitmap {
            return b.info.clone();
        }
        if let Some(d) = &self.linear {
            return d.info.clone();
        }
        let mut i: FfiInfo = unsafe { std::mem::zeroed() };
        unsafe { lumen_raw_info(self.handle, &mut i) };
        RawInfo {
            make: cstr_field(&i.make),
            model: cstr_field(&i.model),
            lens: cstr_field(&i.lens),
            iso: i.iso,
            shutter: i.shutter,
            aperture: i.aperture,
            focal_len: i.focal_len,
            timestamp: i.timestamp,
            width: i.width as u32,
            height: i.height as u32,
            raw_width: i.raw_width as u32,
            raw_height: i.raw_height as u32,
            flip: i.flip,
            camera_wb: i.cam_mul,
            daylight_wb: i.pre_mul,
        }
    }

    /// Artist and GPS position.
    pub fn meta(&self) -> RawMeta {
        if let Some(b) = &self.bitmap {
            return b.meta.clone();
        }
        if let Some(d) = &self.linear {
            return d.meta.clone();
        }
        let mut m: FfiMeta = unsafe { std::mem::zeroed() };
        unsafe { lumen_raw_meta(self.handle, &mut m) };
        RawMeta { artist: cstr_field(&m.artist), datetime: cstr_field(&m.datetime), gps: (m.has_gps != 0).then_some((m.lat, m.lon, m.alt)) }
    }

    /// Where the camera focused: boxes as fractions of the image as stored (before the flip
    /// in `info().flip` is applied). Sony gives one point; Canon gives its AF areas, those
    /// in focus marked. Empty when the file doesn't say.
    pub fn focus_areas(&self) -> Vec<FocusArea> {
        if self.bitmap.is_some() || self.linear.is_some() {
            return Vec::new();
        }
        let mut sony = [0u16; 4];
        let mut data: *const u8 = std::ptr::null();
        let (mut tag, mut order) = (0u32, 0i16);
        let len = unsafe { lumen_raw_af(self.handle, sony.as_mut_ptr(), &mut data, &mut tag, &mut order) } as usize;
        if sony[0] > 0 && sony[1] > 0 && (sony[2] > 0 || sony[3] > 0) {
            let (w, h) = (sony[0] as f32, sony[1] as f32);
            let s = 0.045;
            return vec![FocusArea { x: sony[2] as f32 / w, y: sony[3] as f32 / h, w: s * w.max(h) / w, h: s * w.max(h) / h, in_focus: true }];
        }
        if data.is_null() || len < 16 || !matches!(tag, 0x26 | 0x3c) {
            return Vec::new();
        }
        let bytes = unsafe { std::slice::from_raw_parts(data, len) };
        canon_af(bytes, order != 0x4d4d)
    }

    /// All embedded previews LibRaw found in the file.
    pub fn thumbnails(&self) -> Vec<ThumbEntry> {
        if let Some(b) = &self.bitmap {
            let jpeg = b.kind == bitmap::Kind::Jpeg;
            return vec![ThumbEntry { format: if jpeg { 4 } else { 0 }, width: b.info.width, height: b.info.height, bytes: 0 }];
        }
        if let Some(d) = &self.linear {
            let (width, height) = d.preview_size();
            return vec![ThumbEntry { format: 4, width, height, bytes: 0 }];
        }
        const CAP: usize = 8;
        let (mut f, mut w, mut h, mut l) = ([0; CAP], [0; CAP], [0; CAP], [0; CAP]);
        let n = unsafe {
            lumen_raw_thumb_list(self.handle, f.as_mut_ptr(), w.as_mut_ptr(), h.as_mut_ptr(), l.as_mut_ptr(), CAP as c_int)
        };
        (0..(n.max(0) as usize).min(CAP))
            .map(|i| ThumbEntry { format: f[i], width: w[i] as u32, height: h[i] as u32, bytes: l[i] })
            .collect()
    }

    /// Largest embedded preview. Fast: no RAW decoding.
    pub fn preview(&mut self) -> Result<Preview, Error> {
        if let Some(b) = &self.bitmap {
            return b.preview();
        }
        if let Some(d) = &self.linear {
            return Ok(Preview::Jpeg(d.preview_jpeg()?));
        }
        let mut img: FfiImage = unsafe { std::mem::zeroed() };
        check(unsafe { lumen_raw_preview(self.handle, &mut img) })?;
        Ok(to_preview(OwnedImage(img)))
    }

    /// A specific embedded preview, by index in [`RawFile::thumbnails`].
    pub fn preview_at(&mut self, index: usize) -> Result<Preview, Error> {
        if self.bitmap.is_some() || self.linear.is_some() {
            return self.preview();
        }
        let mut img: FfiImage = unsafe { std::mem::zeroed() };
        check(unsafe { lumen_raw_preview_index(self.handle, index as c_int, &mut img) })?;
        Ok(to_preview(OwnedImage(img)))
    }

    /// Cheapest preview that is still at least `min_width` wide (falls back to the largest).
    /// Used for grid thumbnails: the ~1620x1080 preview decodes ~20x faster than full size.
    pub fn preview_for_width(&mut self, min_width: u32) -> Result<Preview, Error> {
        if self.bitmap.is_some() || self.linear.is_some() {
            return self.preview();
        }
        let thumbs = self.thumbnails();
        let pick = thumbs
            .iter()
            .enumerate()
            .filter(|(_, t)| t.format == 4 && t.width.max(t.height) >= min_width)
            .min_by_key(|(_, t)| t.bytes)
            .map(|(i, _)| i);
        match pick {
            Some(i) => self.preview_at(i),
            None => self.preview(),
        }
    }

    /// Full RAW decode + demosaic to 16-bit RGB.
    pub fn develop(&mut self, opts: &DevelopOptions) -> Result<Image16, Error> {
        if let Some(b) = &self.bitmap {
            // Always sRGB primaries (the file's own colour profile is not read).
            let (width, height, lin) = b.linear(opts.half_size)?;
            let enc = |v: f32| if opts.linear { v.clamp(0.0, 1.0) } else { bitmap::linear_to_srgb(v) };
            let data = lin.iter().map(|&v| (enc(v) * 65535.0 + 0.5) as u16).collect();
            return Ok(Image16 { width, height, data });
        }
        if let Some(d) = &self.linear {
            let (width, height, lin) = d.linear(opts.half_size)?;
            let enc = |v: f32| if opts.linear { v.clamp(0.0, 1.0) } else { bitmap::linear_to_srgb(v.clamp(0.0, 1.0)) };
            let data = lin.iter().map(|&v| (enc(v) * 65535.0 + 0.5) as u16).collect();
            return Ok(Image16 { width, height, data });
        }
        let ffi_opts = FfiDevelopOpts {
            half_size: opts.half_size as c_int,
            linear: opts.linear as c_int,
            output_color: match opts.color_space {
                ColorSpace::Srgb => 1,
                ColorSpace::ProPhoto => 4,
            },
            demosaic: -1,
            use_camera_wb: opts.use_camera_wb as c_int,
        };
        let mut img: FfiImage = unsafe { std::mem::zeroed() };
        check(unsafe { lumen_raw_develop(self.handle, &ffi_opts, &mut img) })?;
        let owned = OwnedImage(img);
        assert!(owned.0.bits == 16 && owned.0.colors == 3, "unexpected LibRaw output format");
        let data: Vec<u16> = owned
            .bytes()
            .chunks_exact(2)
            .map(|b| u16::from_ne_bytes([b[0], b[1]]))
            .collect();
        Ok(Image16 { width: owned.0.width as u32, height: owned.0.height as u32, data })
    }
}

impl Drop for RawFile {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            unsafe { lumen_raw_close(self.handle) };
        }
    }
}

fn to_preview(owned: OwnedImage) -> Preview {
    let bytes = owned.bytes().to_vec();
    if owned.0.kind == 1 {
        Preview::Jpeg(bytes)
    } else {
        Preview::Rgb8 { width: owned.0.width as u32, height: owned.0.height as u32, data: bytes }
    }
}

struct OwnedImage(FfiImage);

impl OwnedImage {
    fn bytes(&self) -> &[u8] {
        if self.0.data.is_null() {
            return &[];
        }
        unsafe { std::slice::from_raw_parts(self.0.data, self.0.data_size as usize) }
    }
}

impl Drop for OwnedImage {
    fn drop(&mut self) {
        unsafe { lumen_raw_free_image(&mut self.0) };
    }
}

/// File extensions Lumen treats as RAW.
pub fn is_raw_extension(ext: &str) -> bool {
    matches!(ext.to_ascii_lowercase().as_str(), "arw" | "cr3" | "cr2" | "dng" | "nef" | "raf")
}

/// Non-RAW photo formats Lumen opens: JPEG, PNG, TIFF, HEIC/HEIF.
pub fn is_image_extension(ext: &str) -> bool {
    bitmap::Kind::of(ext).is_some()
}

/// Every file extension Lumen lists as a photo (RAW or not).
pub fn is_photo_extension(ext: &str) -> bool {
    is_raw_extension(ext) || is_image_extension(ext)
}

/// The photos in `files`, leaving out a JPEG/HEIC that has a RAW of the same name next
/// to it (a RAW+JPEG pair counts once, as the RAW, like Lightroom's default).
pub fn photo_files(files: impl IntoIterator<Item = std::path::PathBuf>) -> Vec<std::path::PathBuf> {
    let ext = |p: &Path| p.extension().and_then(|e| e.to_str()).map(str::to_string).unwrap_or_default();
    let all: Vec<std::path::PathBuf> = files.into_iter().filter(|p| is_photo_extension(&ext(p))).collect();
    let raws: std::collections::HashSet<std::path::PathBuf> =
        all.iter().filter(|p| is_raw_extension(&ext(p))).map(|p| p.with_extension("").to_path_buf()).collect();
    let sidecar = |p: &Path| matches!(bitmap::Kind::of(&ext(p)), Some(bitmap::Kind::Jpeg | bitmap::Kind::Heif));
    all.into_iter().filter(|p| !(sidecar(p) && raws.contains(&p.with_extension("")))).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_is_available() {
        assert!(libraw_version().starts_with("0."));
    }

    /// A big-endian EXIF block: Make, Orientation 6, ISO 800, a capture date.
    fn test_exif() -> Vec<u8> {
        let mut b: Vec<u8> = b"MM\0\x2a\0\0\0\x08".to_vec();
        let ent = |b: &mut Vec<u8>, tag: u16, typ: u16, n: u32, val: u32| {
            b.extend(tag.to_be_bytes());
            b.extend(typ.to_be_bytes());
            b.extend(n.to_be_bytes());
            b.extend(val.to_be_bytes());
        };
        // IFD0 at 8: 3 entries (2 + 3*12 + 4 = 42 bytes) → data from 50.
        let make_at = 50u32;
        let exif_at = make_at + 8;
        b.extend(3u16.to_be_bytes());
        ent(&mut b, 0x010F, 2, 6, make_at);
        ent(&mut b, 0x0112, 3, 1, 6 << 16);
        ent(&mut b, 0x8769, 4, 1, exif_at);
        b.extend(0u32.to_be_bytes());
        b.extend(b"Canon\0\0\0");
        // Exif IFD: 2 entries (2 + 24 + 4 = 30) → date at exif_at + 30.
        b.extend(2u16.to_be_bytes());
        ent(&mut b, 0x8827, 3, 1, 800 << 16);
        ent(&mut b, 0x9003, 2, 20, exif_at + 30);
        b.extend(0u32.to_be_bytes());
        b.extend(b"2024:06:01 12:30:00\0");
        b
    }

    /// JPEGs open like RAWs: EXIF metadata, the file as its preview, linear decode upright.
    #[test]
    fn jpeg_decode_path() {
        use image::ImageEncoder;
        let dir = std::env::temp_dir().join(format!("lumen-jpeg-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("t.jpg");
        // 64x32, flat mid grey (sRGB 128).
        let px = vec![128u8; 64 * 32 * 3];
        let mut out = Vec::new();
        let mut enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 100);
        enc.set_exif_metadata(test_exif()).unwrap();
        enc.write_image(&px, 64, 32, image::ExtendedColorType::Rgb8).unwrap();
        std::fs::write(&path, &out).unwrap();

        assert!(is_photo_extension("JPG") && !is_raw_extension("jpg") && is_image_extension("heic"));
        let mut f = RawFile::open(&path).unwrap();
        assert!(f.is_bitmap());
        let i = f.info();
        assert_eq!((i.width, i.height, i.flip), (64, 32, 6));
        assert_eq!(i.make, "Canon");
        assert_eq!(i.iso, 800.0);
        assert!(i.timestamp > 1_700_000_000);
        assert_eq!(f.meta().datetime, "2024:06:01 12:30:00");
        assert!(matches!(f.preview().unwrap(), Preview::Jpeg(_)));
        // Upright (turned 90°), linear: sRGB 128 ≈ 0.216.
        let (w, h, lin) = f.bitmap_linear(false).unwrap();
        assert_eq!((w, h), (32, 64));
        assert_eq!(lin.len(), 32 * 64 * 3);
        let mean = lin.iter().sum::<f32>() / lin.len() as f32;
        assert!((mean - 0.216).abs() < 0.01, "{mean}");
        let (w, h, _) = f.bitmap_linear(true).unwrap();
        assert_eq!((w, h), (16, 32));
        let img = f.develop(&DevelopOptions { half_size: true, linear: true, ..Default::default() }).unwrap();
        assert_eq!(img.data.len(), (img.width * img.height * 3) as usize);

        // A JPEG next to a RAW of the same name is its sidecar; a lone one is a photo.
        let files = photo_files(["a.ARW", "a.JPG", "b.jpg", "c.png", "a.tif", "x.txt"].map(std::path::PathBuf::from));
        let names: Vec<String> = files.iter().map(|p| p.to_string_lossy().into_owned()).collect();
        assert_eq!(names, ["a.ARW", "b.jpg", "c.png", "a.tif"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn garbage_is_rejected() {
        assert!(RawFile::from_bytes(vec![0u8; 4096]).is_err());
    }

    /// Decodes every RAW in $LUMEN_SAMPLES (skipped when unset).
    #[test]
    fn samples_decode() {
        let Ok(dir) = std::env::var("LUMEN_SAMPLES") else { return };
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
            if !is_raw_extension(ext) {
                continue;
            }
            let mut raw = RawFile::open(&path).unwrap();
            let info = raw.info();
            assert!(info.width > 0 && info.height > 0, "{}", path.display());
            assert!(matches!(raw.preview().unwrap(), Preview::Jpeg(_)), "{}", path.display());
            let img = raw
                .develop(&DevelopOptions { half_size: true, ..Default::default() })
                .unwrap();
            assert_eq!(img.data.len(), (img.width * img.height * 3) as usize);
        }
    }
}
