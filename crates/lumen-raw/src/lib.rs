//! Safe Rust API over LibRaw, through Lumen's own C shim. JPEG, PNG, TIFF and HEIC files
//! open through the same [`RawFile`] (see `bitmap`), so the rest of Lumen treats every
//! photo alike.

mod bitmap;
pub mod video;
pub use bitmap::HEIC_HELP;
pub use video::{is_video_extension, is_video_path};
mod dng;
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
    crop_factor: f32,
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
struct FfiAfExtra {
    fuji: [u16; 2],
    olympus: [f64; 5],
    nikon_version: c_uint,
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
    fn lumen_raw_camera_count() -> c_int;
    fn lumen_raw_camera_name(i: c_int) -> *const c_char;
    fn lumen_raw_strerror(code: c_int) -> *const c_char;
    fn lumen_raw_open_buffer(buf: *const u8, len: usize, out: *mut *mut c_void) -> c_int;
    fn lumen_raw_open_path(path: *const c_void, out: *mut *mut c_void) -> c_int;
    fn lumen_raw_preview_index(h: *mut c_void, index: c_int, out: *mut FfiImage) -> c_int;
    fn lumen_raw_close(h: *mut c_void);
    fn lumen_raw_info(h: *mut c_void, out: *mut FfiInfo) -> c_int;
    fn lumen_raw_meta(h: *mut c_void, out: *mut FfiMeta) -> c_int;
    fn lumen_raw_af(h: *mut c_void, sony: *mut u16, data: *mut *const u8, tag: *mut u32, order: *mut i16) -> u32;
    fn lumen_raw_af_extra(h: *mut c_void, out: *mut FfiAfExtra);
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

/// The cameras LibRaw (and so Lumen) can decode, as "Make Model".
pub fn supported_cameras() -> Vec<String> {
    let n = unsafe { lumen_raw_camera_count() }.max(0);
    (0..n)
        .filter_map(|i| {
            let p = unsafe { lumen_raw_camera_name(i) };
            (!p.is_null()).then(|| unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned())
        })
        .collect()
}

/// Sensor crop factor from the camera's name, for photos read before the catalog stored
/// it (and files that don't say). 1.0 when unknown (full frame).
pub fn crop_factor_guess(camera: &str) -> f32 {
    let c = camera.to_ascii_uppercase();
    let has = |s: &str| c.contains(s);
    // The model after the brand, e.g. "R6 MARK II" for "Canon EOS R6 Mark II".
    let after = |brand: &str| -> String {
        let i = c.find(brand).map_or(0, |i| i + brand.len());
        c[i..].trim().to_string()
    };
    // "R5" matches "R5" and "R5 C" but not "R50".
    let model_is = |m: &str, p: &str| m.strip_prefix(p).is_some_and(|r| !r.starts_with(|ch: char| ch.is_ascii_digit()));
    if has("GFX") || has("X1D") || has("X2D") || has("907X") || has("HASSELBLAD") || has("PENTAX 645") || has("PHASE ONE") || has("LEAF") {
        return 0.79;
    }
    if has("CANON") {
        let m = after("CANON");
        let m = m.trim_start_matches("EOS").trim_start_matches(['-', ' ']).to_string();
        if has("POWERSHOT") {
            return if has("G1 X") { 1.85 } else if has("G5 X") || has("G7 X") || has("G9 X") { 2.7 } else { 4.6 };
        }
        if m.starts_with("1DS") || m.starts_with("1D X") || m.starts_with("1DX") {
            return 1.0;
        }
        if m.starts_with("1D") {
            return 1.3;
        }
        let full = ["R1", "R3", "R5", "R6", "R8", "RP", "5D", "6D"];
        if m == "R" || full.iter().any(|f| model_is(&m, f)) {
            return 1.0;
        }
        return 1.6;
    }
    if has("SONY") || c.starts_with("ILCE") || c.starts_with("DSC") || c.starts_with("ILME") {
        if has("RX100") || has("RX10") || has("ZV-1") || has("RX0") {
            return 2.7;
        }
        let full = has("ILCE-7") || has("ILCE-9") || has("ILCE-1") || has("DSC-RX1") || has("ILCA-99") || has("SLT-A99") || has("DSLR-A900") || has("DSLR-A850")
            || (has("ZV-E1") && !has("ZV-E10")) || (has("FX3") && !has("FX30")) || has("FX6") || has("FX9");
        return if full { 1.0 } else { 1.5 };
    }
    if has("NIKON") {
        let m = after("NIKON").trim_start_matches("CORPORATION").trim().to_string();
        if m.starts_with("COOLPIX") {
            return if has("COOLPIX A") && !has("COOLPIX A1") { 1.5 } else { 5.6 };
        }
        if m.starts_with("1 ") {
            return 2.7;
        }
        if let Some(z) = m.strip_prefix('Z') {
            let z = z.trim().replace('_', " ");
            // Z 5/6/7/8/9 and Zf are full frame; Z 30, Z 50 and Z fc are DX.
            let fx = z.starts_with(['5', '6', '7', '8', '9']) && !z.starts_with("50") && !z.starts_with("30") || z == "F";
            return if fx { 1.0 } else { 1.5 };
        }
        if m == "DF" {
            return 1.0;
        }
        if let Some(d) = m.strip_prefix('D') {
            let num: String = d.chars().take_while(|ch| ch.is_ascii_digit()).collect();
            let fx = matches!(num.as_str(), "3" | "4" | "5" | "6" | "600" | "610" | "700" | "750" | "780" | "800" | "810" | "850");
            return if fx { 1.0 } else { 1.5 };
        }
        return 1.5;
    }
    if has("FUJIFILM") || has("FUJI") {
        return 1.5;
    }
    if has("OLYMPUS") || has("OM DIGITAL") || has("OM SYSTEM") {
        return if has("TG-") || has("STYLUS") { 5.6 } else { 2.0 };
    }
    if has("PANASONIC") || has("LUMIX") {
        if has("DC-S") || has(" S1") || has(" S5") || has(" S9") {
            return 1.0;
        }
        if has("LX100") {
            return 2.2;
        }
        if has("FZ1000") || has("FZ2500") || has("TZ100") || has("TZ200") || has("ZS100") || has("ZS200") || has("LX10") || has("LX15") {
            return 2.7;
        }
        if has("FZ") || has("TZ") || has("ZS") || has("LX") {
            return 5.6;
        }
        return 2.0;
    }
    if has("PENTAX") || has("RICOH") {
        if has("K-1") {
            return 1.0;
        }
        return 1.5;
    }
    if has("LEICA") {
        if has("D-LUX") || has("V-LUX") || has("C-LUX") {
            return 2.2;
        }
        if has(" CL") || has(" TL") || has(" T ") || c.ends_with(" T") || has(" X ") || has("X-") || has("X1") || has("X2") || has("X VARIO") {
            return 1.5;
        }
        if has(" S ") || has(" S2") || has(" S3") || c.ends_with(" S") {
            return 0.8;
        }
        return 1.0;
    }
    if has("SIGMA") {
        return if has("FP") { 1.0 } else if has("QUATTRO H") { 1.35 } else { 1.5 };
    }
    if has("APPLE") || has("IPHONE") || has("PIXEL") || has("SAMSUNG SM-") || has("ONEPLUS") || has("XIAOMI") || has("HUAWEI") {
        return 5.0;
    }
    if has("DJI") || has("GOPRO") {
        return 5.6;
    }
    1.0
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
    /// Videos: length in seconds (0 for photos).
    pub duration: f32,
    /// Sensor crop factor (35 mm diagonal ÷ this sensor's), from the 35 mm focal length or
    /// the sensor format LibRaw knows; 0 when the file doesn't say.
    pub crop_factor: f32,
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

/// Nikon AFInfo2 (LibRaw drops its 4-byte version): where the AF area is in image pixels,
/// for the versions whose layout is known (live view / mirrorless). The offsets are
/// ExifTool's, less 4.
fn nikon_af(b: &[u8], le: bool, version: u32) -> Vec<FocusArea> {
    let word = |o: usize| -> Option<f32> {
        let p = b.get(o..o + 2)?;
        Some(if le { u16::from_le_bytes([p[0], p[1]]) } else { u16::from_be_bytes([p[0], p[1]]) } as f32)
    };
    let at = match version {
        100 => 0x10,
        101 => 0x2c,
        300 => 0x2a,
        400 => 0x3e,
        _ => return Vec::new(),
    } - 4;
    let (Some(w), Some(h), Some(x), Some(y), Some(aw), Some(ah)) = (word(at), word(at + 2), word(at + 4), word(at + 6), word(at + 8), word(at + 10)) else { return Vec::new() };
    if w < 640.0 || h < 480.0 || x <= 0.0 || y <= 0.0 || x > w || y > h || aw <= 0.0 || ah <= 0.0 || aw > w || ah > h {
        return Vec::new();
    }
    vec![FocusArea { x: x / w, y: y / h, w: aw / w, h: ah / h, in_focus: true }]
}

/// Panasonic RW2: AFPointPosition (maker note tag 0x4d, two rationals: x, y as fractions).
/// The maker notes are in the EXIF of the JPEG embedded in the RW2.
fn panasonic_af(path: &Path) -> Vec<FocusArea> {
    use std::io::Read;
    let mut file = Vec::new();
    if std::fs::File::open(path).and_then(|f| f.take(4 << 20).read_to_end(&mut file)).is_err() {
        return Vec::new();
    }
    let Some(start) = file.windows(6).position(|w| w == b"Exif\0\0") else { return Vec::new() };
    let b = &file[start + 6..];
    let le = match b.get(..2) {
        Some(b"II") => true,
        Some(b"MM") => false,
        _ => return Vec::new(),
    };
    let u16_at = |o: usize| b.get(o..o + 2).map(|s| if le { u16::from_le_bytes([s[0], s[1]]) } else { u16::from_be_bytes([s[0], s[1]]) });
    let u32_at = |o: usize| b.get(o..o + 4).map(|s| if le { u32::from_le_bytes([s[0], s[1], s[2], s[3]]) } else { u32::from_be_bytes([s[0], s[1], s[2], s[3]]) });
    let find = |ifd: usize, want: u16| -> Option<(u32, u32)> {
        let n = u16_at(ifd)? as usize;
        (0..n.min(500)).find_map(|e| {
            let at = ifd + 2 + e * 12;
            (u16_at(at)? == want).then(|| Some((u32_at(at + 4)?, u32_at(at + 8)?))).flatten()
        })
    };
    let area = || -> Option<FocusArea> {
        let (_, exif) = find(u32_at(4)? as usize, 0x8769)?;
        let (_, mn) = find(exif as usize, 0x927c)?;
        let mn = mn as usize;
        if b.get(mn..mn + 9)? != b"Panasonic" {
            return None;
        }
        let (cnt, off) = find(mn + 12, 0x4d)?;
        let rat = |o: usize| -> Option<f32> {
            let (n, d) = (u32_at(o)?, u32_at(o + 4)?);
            (d > 0).then(|| n as f32 / d as f32)
        };
        let (x, y) = (rat(off as usize)?, rat(off as usize + 8)?);
        (cnt == 2 && (0.0..=1.0).contains(&x) && (0.0..=1.0).contains(&y) && (x, y) != (0.0, 0.0)).then_some(FocusArea { x, y, w: 0.06, h: 0.08, in_focus: true })
    };
    area().into_iter().collect()
}

pub struct RawFile {
    handle: *mut c_void,
    // When opened from memory, LibRaw reads from this buffer, so it must outlive the handle.
    _buf: Option<Box<[u8]>>,
    /// Set for JPEG/PNG/TIFF/HEIC files and videos (then `handle` is null).
    bitmap: Option<Box<bitmap::Bitmap>>,
    /// Where it was opened from (None from memory).
    path: Option<std::path::PathBuf>,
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
            return Ok(Self { handle: std::ptr::null_mut(), _buf: None, bitmap: Some(Box::new(b)), path: Some(path.to_path_buf()), linear: None });
        }
        if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("dng")) {
            if let Some(d) = dng::sniff(path) {
                return Ok(Self { handle: std::ptr::null_mut(), _buf: None, bitmap: None, path: Some(path.to_path_buf()), linear: Some(Box::new(d)) });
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
        Ok(Self { handle, _buf: None, bitmap: None, path: Some(path.to_path_buf()), linear: None })
    }

    pub fn from_bytes(bytes: Vec<u8>) -> Result<Self, Error> {
        let buf = bytes.into_boxed_slice();
        let mut handle = std::ptr::null_mut();
        check(unsafe { lumen_raw_open_buffer(buf.as_ptr(), buf.len(), &mut handle) })?;
        Ok(Self { handle, _buf: Some(buf), bitmap: None, path: None, linear: None })
    }

    /// True for JPEG/PNG/TIFF/HEIC files and videos (no RAW data, no camera white balance).
    pub fn is_bitmap(&self) -> bool {
        self.bitmap.is_some()
    }

    /// True for videos (MP4, MOV, …): view only, never edited.
    pub fn is_video(&self) -> bool {
        self.bitmap.as_ref().is_some_and(|b| b.kind == bitmap::Kind::Video)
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
            duration: 0.0,
            crop_factor: i.crop_factor,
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
    /// in `info().flip` is applied). Sony, Fujifilm, Olympus/OM and Panasonic give one point
    /// or area; Canon gives its AF areas, those in focus marked; Nikon its AF area when the
    /// file records it in image coordinates (mirrorless and live view). Empty when the file
    /// doesn't say.
    pub fn focus_areas(&self) -> Vec<FocusArea> {
        if self.bitmap.is_some() || self.linear.is_some() {
            return Vec::new();
        }
        let mut sony = [0u16; 4];
        let mut data: *const u8 = std::ptr::null();
        let (mut tag, mut order) = (0u32, 0i16);
        let len = unsafe { lumen_raw_af(self.handle, sony.as_mut_ptr(), &mut data, &mut tag, &mut order) } as usize;
        // A square box of 4.5% of the long side around a point.
        let point = |x: f32, y: f32, w: f32, h: f32| {
            let s = 0.045 * w.max(h);
            FocusArea { x: x / w, y: y / h, w: s / w, h: s / h, in_focus: true }
        };
        if sony[0] > 0 && sony[1] > 0 && (sony[2] > 0 || sony[3] > 0) {
            return vec![point(sony[2] as f32, sony[3] as f32, sony[0] as f32, sony[1] as f32)];
        }
        let bytes = if data.is_null() { &[][..] } else { unsafe { std::slice::from_raw_parts(data, len) } };
        let le = order != 0x4d4d;
        if len >= 16 && matches!(tag, 0x26 | 0x3c) {
            return canon_af(bytes, le);
        }
        let mut x: FfiAfExtra = unsafe { std::mem::zeroed() };
        unsafe { lumen_raw_af_extra(self.handle, &mut x) };
        if len >= 16 && tag == 0xb7 {
            return nikon_af(bytes, le, x.nikon_version);
        }
        let make = self.info().make.to_ascii_lowercase();
        if make.starts_with("fuji") && x.fuji[0] != 0xffff && x.fuji[1] != 0xffff && (x.fuji[0] > 0 || x.fuji[1] > 0) {
            // Pixel position in the full-size JPEG, whose size the largest preview gives.
            let (w, h) = self
                .thumbnails()
                .iter()
                .filter(|t| t.format == 4 && t.width > 0)
                .max_by_key(|t| t.width)
                .map(|t| (t.width as f32, t.height as f32))
                .unwrap_or_else(|| {
                    let i = self.info();
                    (i.width as f32, i.height as f32)
                });
            if (x.fuji[0] as f32) < w && (x.fuji[1] as f32) < h {
                return vec![point(x.fuji[0] as f32, x.fuji[1] as f32, w, h)];
            }
        }
        let o = x.olympus;
        if (make.starts_with("olympus") || make.starts_with("om digital")) && o[1..].iter().all(|v| (0.0..=1.0).contains(v)) && o[1..].iter().any(|&v| v > 0.0) {
            let (l, t, r, b) = (o[1] as f32, o[2] as f32, o[3] as f32, o[4] as f32);
            let (w, h) = ((r - l).abs().max(0.04), (b - t).abs().max(0.05));
            return vec![FocusArea { x: (l + r) / 2.0, y: (t + b) / 2.0, w, h, in_focus: true }];
        }
        if make.starts_with("panasonic") || make.starts_with("leica") {
            if let Some(p) = &self.path {
                return panasonic_af(p);
            }
        }
        Vec::new()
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
        if let Some(b) = self.bitmap.as_ref().filter(|b| b.kind == bitmap::Kind::Video) {
            // A small frame decodes (and scales) much faster than a full-size one.
            let (width, height, data) = b.video_frame(min_width.max(256))?;
            return Ok(Preview::Rgb8 { width, height, data });
        }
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
    fn crop_factor_by_name() {
        for (cam, cf) in [
            ("Canon EOS R10", 1.6), ("Canon EOS R5", 1.0), ("Canon EOS R50", 1.6), ("Canon EOS R6 Mark II", 1.0), ("Canon EOS R100", 1.6),
            ("Canon EOS 90D", 1.6), ("Canon EOS 5D Mark IV", 1.0), ("Canon EOS-1D Mark IV", 1.3), ("Canon EOS-1D X Mark III", 1.0),
            ("Sony ILCE-7M4", 1.0), ("Sony ILCE-7M3", 1.0), ("Sony ILCE-6400", 1.5), ("Sony ZV-E10", 1.5), ("Sony ZV-E1", 1.0), ("Sony DSC-RX100M7", 2.7),
            ("Nikon Z 6_2", 1.0), ("Nikon Z 50", 1.5), ("Nikon Z fc", 1.5), ("Nikon Z f", 1.0), ("Nikon D850", 1.0), ("Nikon D3500", 1.5), ("Nikon D3", 1.0), ("Nikon D500", 1.5),
            ("Fujifilm X-T5", 1.5), ("Fujifilm GFX 100S", 0.79), ("OM Digital Solutions OM-1", 2.0), ("Olympus E-M1MarkIII", 2.0),
            ("Panasonic DC-G9", 2.0), ("Panasonic DC-S5M2", 1.0), ("Pentax K-3 Mark III", 1.5), ("Pentax K-1 Mark II", 1.0), ("Leica M11", 1.0), ("Leica Q2", 1.0), ("Apple iPhone 15 Pro", 5.0),
        ] {
            assert_eq!(crop_factor_guess(cam), cf, "{cam}");
        }
    }

    #[test]
    fn camera_list() {
        let cams = supported_cameras();
        assert!(cams.len() > 1000, "{}", cams.len());
        assert!(cams.iter().any(|c| c.contains("ILCE-7M4")) && cams.iter().any(|c| c.contains("EOS R10")));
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
