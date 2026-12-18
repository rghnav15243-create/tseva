//! JPEG, PNG, TIFF and HEIC/HEIF photos, behind the same [`crate::RawFile`] API as RAWs:
//! metadata from EXIF, the file itself as its "embedded preview", and a decode to linear
//! light for editing (the sRGB curve undone), so thumbnails, culling, the loupe, Develop and
//! export all work on them unchanged.

use crate::{Error, RawInfo, RawMeta};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// Shown instead of the photo when Windows can't decode HEIC.
pub const HEIC_HELP: &str = "HEIC needs the HEIF Image Extensions from the Microsoft Store";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Jpeg,
    Png,
    Tiff,
    Heif,
    /// MP4, MOV, … (a frame stands in for the picture; see `video`).
    Video,
}

impl Kind {
    pub(crate) fn of(ext: &str) -> Option<Kind> {
        Some(match ext.to_ascii_lowercase().as_str() {
            "jpg" | "jpeg" | "jpe" => Kind::Jpeg,
            "png" => Kind::Png,
            "tif" | "tiff" => Kind::Tiff,
            "heic" | "heif" | "hif" => Kind::Heif,
            e if crate::video::is_video_extension(e) => Kind::Video,
            _ => return None,
        })
    }
}

pub(crate) struct Bitmap {
    path: PathBuf,
    pub kind: Kind,
    pub info: RawInfo,
    pub meta: RawMeta,
}

extern "C" {
    fn lumen_mktime_local(y: i32, mo: i32, d: i32, h: i32, mi: i32, s: i32) -> i64;
}

/// "YYYY:MM:DD HH:MM:SS" (local time) → Unix seconds, like LibRaw does for RAWs.
fn exif_time(s: &str) -> Option<i64> {
    let n: Vec<i32> = s.split(|c: char| !c.is_ascii_digit()).filter(|p| !p.is_empty()).take(6).filter_map(|p| p.parse().ok()).collect();
    if n.len() < 6 || n[0] < 1900 || !(1..=12).contains(&n[1]) || !(1..=31).contains(&n[2]) {
        return None;
    }
    let t = unsafe { lumen_mktime_local(n[0], n[1], n[2], n[3], n[4], n[5]) };
    (t > 0).then_some(t)
}

/// EXIF orientation → LibRaw flip code (mirrored orientations are shown unmirrored).
fn flip_of(orientation: u32) -> i32 {
    match orientation {
        3 | 4 => 3,
        6 | 5 => 6,
        8 | 7 => 5,
        _ => 0,
    }
}

struct Exif(exif::Exif);

impl Exif {
    fn read(path: &Path) -> Option<Self> {
        let f = std::fs::File::open(path).ok()?;
        exif::Reader::new().read_from_container(&mut std::io::BufReader::new(f)).ok().map(Exif)
    }
    fn field(&self, tag: exif::Tag) -> Option<&exif::Field> {
        self.0.get_field(tag, exif::In::PRIMARY)
    }
    fn text(&self, tag: exif::Tag) -> String {
        match self.field(tag).map(|f| &f.value) {
            Some(exif::Value::Ascii(v)) => v.first().map(|s| String::from_utf8_lossy(s).trim_matches(|c: char| c == '\0' || c.is_whitespace()).to_string()).unwrap_or_default(),
            _ => String::new(),
        }
    }
    fn num(&self, tag: exif::Tag) -> Option<f64> {
        Some(match &self.field(tag)?.value {
            exif::Value::Rational(v) => v.first()?.to_f64(),
            exif::Value::SRational(v) => v.first()?.to_f64(),
            exif::Value::Short(v) => *v.first()? as f64,
            exif::Value::Long(v) => *v.first()? as f64,
            exif::Value::Byte(v) => *v.first()? as f64,
            _ => return None,
        })
    }
    fn degrees(&self, tag: exif::Tag) -> Option<f64> {
        match &self.field(tag)?.value {
            exif::Value::Rational(v) if v.len() >= 3 => Some(v[0].to_f64() + v[1].to_f64() / 60.0 + v[2].to_f64() / 3600.0),
            _ => None,
        }
    }
}

fn mtime(path: &Path) -> i64 {
    std::fs::metadata(path).and_then(|m| m.modified()).ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs() as i64)
}

fn img_err(e: image::ImageError) -> Error {
    Error::Decode(e.to_string())
}

impl Bitmap {
    /// Reads only the header and EXIF; pixels are decoded when asked for.
    pub(crate) fn open(path: &Path, kind: Kind) -> Result<Self, Error> {
        if kind == Kind::Video {
            return Self::open_video(path);
        }
        let exif = Exif::read(path);
        let (width, height) = match kind {
            Kind::Heif => heif_size(path).ok().or_else(|| {
                let e = exif.as_ref()?;
                Some((e.num(exif::Tag::PixelXDimension)? as u32, e.num(exif::Tag::PixelYDimension)? as u32))
            }).unwrap_or((0, 0)),
            _ => image::ImageReader::open(path)?.with_guessed_format()?.into_dimensions().map_err(img_err)?,
        };
        let mut info = RawInfo {
            make: String::new(),
            model: String::new(),
            lens: String::new(),
            iso: 0.0,
            shutter: 0.0,
            aperture: 0.0,
            focal_len: 0.0,
            timestamp: 0,
            width,
            height,
            raw_width: width,
            raw_height: height,
            flip: 0,
            // No camera multipliers: white balance on these is a relative shift.
            camera_wb: [0.0; 4],
            daylight_wb: [0.0; 4],
            duration: 0.0,
            crop_factor: 0.0,
        };
        let mut meta = RawMeta::default();
        if let Some(e) = &exif {
            use exif::Tag;
            info.make = e.text(Tag::Make);
            info.model = e.text(Tag::Model);
            // Many cameras repeat the brand in the model name; LibRaw strips it, so do we.
            if !info.make.is_empty() {
                let brand = info.make.split_whitespace().next().unwrap_or("").to_string();
                if let Some(rest) = info.model.strip_prefix(&brand) {
                    info.model = rest.trim().to_string();
                }
            }
            info.lens = e.text(Tag::LensModel);
            info.iso = e.num(Tag::PhotographicSensitivity).unwrap_or(0.0) as f32;
            info.shutter = e.num(Tag::ExposureTime).unwrap_or(0.0) as f32;
            info.aperture = e.num(Tag::FNumber).unwrap_or(0.0) as f32;
            info.focal_len = e.num(Tag::FocalLength).unwrap_or(0.0) as f32;
            // 35 mm equivalent focal length gives the sensor size (phones, compacts).
            if let Some(f35) = e.num(Tag::FocalLengthIn35mmFilm).filter(|&v| v > 0.0) {
                if info.focal_len > 0.0 {
                    info.crop_factor = (f35 as f32 / info.focal_len).clamp(0.5, 12.0);
                }
            }
            info.flip = flip_of(e.num(Tag::Orientation).unwrap_or(1.0) as u32);
            let date = [Tag::DateTimeOriginal, Tag::DateTimeDigitized, Tag::DateTime].into_iter().map(|t| e.text(t)).find(|s| exif_time(s).is_some()).unwrap_or_default();
            info.timestamp = exif_time(&date).unwrap_or(0);
            meta.datetime = if info.timestamp > 0 { date.chars().take(19).collect() } else { String::new() };
            meta.artist = e.text(Tag::Artist);
            if let (Some(lat), Some(lon)) = (e.degrees(Tag::GPSLatitude), e.degrees(Tag::GPSLongitude)) {
                let lat = if e.text(Tag::GPSLatitudeRef).starts_with('S') { -lat } else { lat };
                let lon = if e.text(Tag::GPSLongitudeRef).starts_with('W') { -lon } else { lon };
                let alt = e.num(Tag::GPSAltitude).unwrap_or(0.0);
                let alt = if e.num(Tag::GPSAltitudeRef) == Some(1.0) { -alt } else { alt };
                if lat != 0.0 || lon != 0.0 {
                    meta.gps = Some((lat, lon, alt));
                }
            }
        }
        if info.timestamp == 0 {
            // No capture date (a screenshot, a scan): the file's date keeps it in order.
            info.timestamp = mtime(path);
        }
        Ok(Self { path: path.to_path_buf(), kind, info, meta })
    }

    /// A video: its length, size and capture time (the file's date when the header has none).
    fn open_video(path: &Path) -> Result<Self, Error> {
        let v = crate::video::probe(path)?;
        let timestamp = if v.timestamp > 0 { v.timestamp } else { mtime(path) };
        let info = RawInfo {
            make: v.make,
            model: v.model,
            lens: String::new(),
            iso: 0.0,
            shutter: 0.0,
            aperture: 0.0,
            focal_len: 0.0,
            timestamp,
            width: v.width,
            height: v.height,
            raw_width: v.width,
            raw_height: v.height,
            flip: 0,
            camera_wb: [0.0; 4],
            daylight_wb: [0.0; 4],
            duration: v.duration as f32,
            crop_factor: 0.0,
        };
        Ok(Self { path: path.to_path_buf(), kind: Kind::Video, info, meta: RawMeta::default() })
    }

    /// A video's poster frame (10% in), RGB, at most `max_edge` pixels long.
    pub(crate) fn video_frame(&self, max_edge: u32) -> Result<(u32, u32, Vec<u8>), Error> {
        let f = crate::video::poster(&self.path, 0.1, max_edge)?;
        let rgb = f.rgba.chunks_exact(4).flat_map(|p| [p[0], p[1], p[2]]).collect();
        Ok((f.width, f.height, rgb))
    }

    /// The file itself for JPEGs (decoded by whoever shows it), else 8-bit RGB. As stored:
    /// the orientation in `info.flip` is not applied, as with a RAW's embedded preview.
    pub(crate) fn preview(&self) -> Result<crate::Preview, Error> {
        if self.kind == Kind::Jpeg {
            return Ok(crate::Preview::Jpeg(std::fs::read(&self.path)?));
        }
        let (width, height, data) = self.rgb8()?;
        Ok(crate::Preview::Rgb8 { width, height, data })
    }

    fn rgb8(&self) -> Result<(u32, u32, Vec<u8>), Error> {
        if self.kind == Kind::Video {
            return self.video_frame(1920);
        }
        if self.kind == Kind::Heif {
            return heif_decode(&self.path);
        }
        let img = image::ImageReader::open(&self.path)?.with_guessed_format()?.decode().map_err(img_err)?.into_rgb8();
        Ok((img.width(), img.height(), img.into_raw()))
    }

    /// Linear-light sRGB, interleaved RGB, 0..1, turned upright (like a developed RAW).
    /// `half`: half size (2×2 average), for fast previews.
    pub(crate) fn linear(&self, half: bool) -> Result<(u32, u32, Vec<f32>), Error> {
        let (w, h, data) = if matches!(self.kind, Kind::Heif | Kind::Video) {
            let (w, h, px) = self.rgb8()?;
            let lut = srgb_lut8();
            (w, h, px.iter().map(|&v| lut[v as usize]).collect::<Vec<f32>>())
        } else {
            let img = image::ImageReader::open(&self.path)?.with_guessed_format()?.decode().map_err(img_err)?;
            let deep = matches!(img.color(), image::ColorType::Rgb16 | image::ColorType::Rgba16 | image::ColorType::L16 | image::ColorType::La16 | image::ColorType::Rgb32F | image::ColorType::Rgba32F);
            if deep {
                let img = img.into_rgb16();
                let lut = srgb_lut16();
                (img.width(), img.height(), img.as_raw().iter().map(|&v| lut[v as usize]).collect())
            } else {
                let img = img.into_rgb8();
                let lut = srgb_lut8();
                (img.width(), img.height(), img.as_raw().iter().map(|&v| lut[v as usize]).collect())
            }
        };
        let (w, h, data) = if half { halve(w, h, &data) } else { (w, h, data) };
        Ok(orient(w, h, data, self.info.flip))
    }
}

pub(crate) fn srgb_to_linear(v: f32) -> f32 {
    if v <= 0.04045 {
        v / 12.92
    } else {
        ((v + 0.055) / 1.055).powf(2.4)
    }
}

pub(crate) fn linear_to_srgb(v: f32) -> f32 {
    let v = v.clamp(0.0, 1.0);
    if v <= 0.003_130_8 {
        v * 12.92
    } else {
        1.055 * v.powf(1.0 / 2.4) - 0.055
    }
}

fn srgb_lut8() -> &'static [f32] {
    static LUT: OnceLock<Vec<f32>> = OnceLock::new();
    LUT.get_or_init(|| (0..256).map(|i| srgb_to_linear(i as f32 / 255.0)).collect())
}

fn srgb_lut16() -> &'static [f32] {
    static LUT: OnceLock<Vec<f32>> = OnceLock::new();
    LUT.get_or_init(|| (0..65536).map(|i| srgb_to_linear(i as f32 / 65535.0)).collect())
}

fn halve(w: u32, h: u32, src: &[f32]) -> (u32, u32, Vec<f32>) {
    let (nw, nh) = ((w / 2).max(1) as usize, (h / 2).max(1) as usize);
    let sw = w as usize;
    let mut out = vec![0f32; nw * nh * 3];
    for y in 0..nh {
        let (y0, y1) = ((2 * y).min(h as usize - 1), (2 * y + 1).min(h as usize - 1));
        for x in 0..nw {
            let (x0, x1) = ((2 * x).min(sw - 1), (2 * x + 1).min(sw - 1));
            for c in 0..3 {
                let s = src[(y0 * sw + x0) * 3 + c] + src[(y0 * sw + x1) * 3 + c] + src[(y1 * sw + x0) * 3 + c] + src[(y1 * sw + x1) * 3 + c];
                out[(y * nw + x) * 3 + c] = s * 0.25;
            }
        }
    }
    (nw as u32, nh as u32, out)
}

/// Turns interleaved RGB upright by a LibRaw flip code (3 = 180°, 5 = 90° CCW, 6 = 90° CW).
pub(crate) fn orient<T: Copy + Default>(w: u32, h: u32, src: Vec<T>, flip: i32) -> (u32, u32, Vec<T>) {
    let (w, h) = (w as usize, h as usize);
    match flip {
        3 => {
            let mut out = vec![T::default(); src.len()];
            for i in 0..w * h {
                let j = w * h - 1 - i;
                out[j * 3..j * 3 + 3].copy_from_slice(&src[i * 3..i * 3 + 3]);
            }
            (w as u32, h as u32, out)
        }
        5 | 6 => {
            let mut out = vec![T::default(); src.len()];
            // Output is h wide, w tall.
            for y in 0..h {
                for x in 0..w {
                    let (nx, ny) = if flip == 6 { (h - 1 - y, x) } else { (y, w - 1 - x) };
                    let (s, d) = ((y * w + x) * 3, (ny * h + nx) * 3);
                    out[d..d + 3].copy_from_slice(&src[s..s + 3]);
                }
            }
            (h as u32, w as u32, out)
        }
        _ => (w as u32, h as u32, src),
    }
}

// ------------------------------------------------------------------ HEIC through WIC

#[cfg(windows)]
mod wic {
    use super::HEIC_HELP;
    use crate::Error;
    use std::path::Path;
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::GENERIC_READ;
    use windows::Win32::Graphics::Imaging::*;
    use windows::Win32::System::Com::*;

    fn wide(path: &Path) -> Vec<u16> {
        use std::os::windows::ffi::OsStrExt;
        path.as_os_str().encode_wide().chain(std::iter::once(0)).collect()
    }

    fn frame(path: &Path) -> Result<(IWICImagingFactory, IWICBitmapFrameDecode), Error> {
        unsafe {
            // Already initialised (in either mode) is fine: COM works either way.
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let factory: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).map_err(|e| Error::Decode(format!("Windows Imaging: {e}")))?;
            let name = wide(path);
            // A failure means no HEIF decoder unless Windows has one (then the file is bad).
            let fail = |e: windows::core::Error| match factory.CreateDecoder(&GUID_ContainerFormatHeif, std::ptr::null()) {
                Ok(_) => Error::Decode(e.message()),
                Err(_) => Error::Unsupported(HEIC_HELP.into()),
            };
            let decoder = factory.CreateDecoderFromFilename(PCWSTR(name.as_ptr()), None, GENERIC_READ, WICDecodeMetadataCacheOnDemand).map_err(fail)?;
            let frame = decoder.GetFrame(0).map_err(fail)?;
            Ok((factory, frame))
        }
    }

    pub fn size(path: &Path) -> Result<(u32, u32), Error> {
        let (_, f) = frame(path)?;
        let (mut w, mut h) = (0u32, 0u32);
        unsafe { f.GetSize(&mut w, &mut h) }.map_err(|e| Error::Decode(e.to_string()))?;
        Ok((w, h))
    }

    pub fn decode(path: &Path) -> Result<(u32, u32, Vec<u8>), Error> {
        let (factory, f) = frame(path)?;
        unsafe {
            let (mut w, mut h) = (0u32, 0u32);
            f.GetSize(&mut w, &mut h).map_err(|e| Error::Decode(e.to_string()))?;
            let conv = factory.CreateFormatConverter().map_err(|e| Error::Decode(e.to_string()))?;
            conv.Initialize(&f, &GUID_WICPixelFormat24bppRGB, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom)
                .map_err(|e| Error::Decode(e.to_string()))?;
            let stride = w * 3;
            let mut buf = vec![0u8; stride as usize * h as usize];
            // Without the HEVC Video Extensions the file opens but its pixels don't decode.
            conv.CopyPixels(std::ptr::null(), stride, &mut buf)
                .map_err(|_| Error::Unsupported(format!("{HEIC_HELP} (and the HEVC Video Extensions)")))?;
            Ok((w, h, buf))
        }
    }
}

#[cfg(windows)]
fn heif_size(path: &Path) -> Result<(u32, u32), Error> {
    wic::size(path)
}

#[cfg(windows)]
fn heif_decode(path: &Path) -> Result<(u32, u32, Vec<u8>), Error> {
    wic::decode(path)
}

#[cfg(not(windows))]
fn heif_size(_: &Path) -> Result<(u32, u32), Error> {
    Err(Error::Unsupported("HEIC photos can't be opened on this system yet".into()))
}

#[cfg(not(windows))]
fn heif_decode(_: &Path) -> Result<(u32, u32, Vec<u8>), Error> {
    Err(Error::Unsupported("HEIC photos can't be opened on this system yet".into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn srgb_round_trip() {
        for i in 0..=255 {
            let v = i as f32 / 255.0;
            assert!((linear_to_srgb(srgb_to_linear(v)) - v).abs() < 1e-4);
        }
        assert!((srgb_to_linear(0.5) - 0.214).abs() < 1e-3);
    }

    #[test]
    fn orientation_codes() {
        assert_eq!(flip_of(1), 0);
        assert_eq!(flip_of(6), 6);
        assert_eq!(flip_of(8), 5);
        assert_eq!(flip_of(3), 3);
        // 2x1 image: red, green. 90° CW → 1 wide, 2 tall, red on top.
        let (w, h, d) = orient(2, 1, vec![1, 0, 0, 0, 1, 0], 6);
        assert_eq!((w, h), (1, 2));
        assert_eq!(d, vec![1, 0, 0, 0, 1, 0]);
        // 90° CCW → green on top.
        let (_, _, d) = orient(2, 1, vec![1, 0, 0, 0, 1, 0], 5);
        assert_eq!(d, vec![0, 1, 0, 1, 0, 0]);
        let (_, _, d) = orient(2, 1, vec![1, 0, 0, 0, 1, 0], 3);
        assert_eq!(d, vec![0, 1, 0, 1, 0, 0]);
    }

    /// Encodes a small HEIC with Windows' own encoder (when this PC has the HEIF and HEVC
    /// extensions) and reads it back through the same path the app uses.
    #[cfg(windows)]
    #[test]
    fn heic_round_trip() {
        use windows::core::PCWSTR;
        use windows::Win32::Foundation::GENERIC_WRITE;
        use windows::Win32::Graphics::Imaging::*;
        use windows::Win32::System::Com::*;
        let dir = std::env::temp_dir().join(format!("lumen-heic-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("t.heic");
        let (w, h) = (64u32, 48u32);
        // BGR: a flat orange-ish colour.
        let px: Vec<u8> = (0..w * h).flat_map(|_| [40u8, 120, 220]).collect();
        let made = unsafe {
            (|| -> windows::core::Result<()> {
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                let f: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
                let stream = f.CreateStream()?;
                let name: Vec<u16> = path.to_string_lossy().encode_utf16().chain(std::iter::once(0)).collect();
                stream.InitializeFromFilename(PCWSTR(name.as_ptr()), GENERIC_WRITE.0)?;
                let enc = f.CreateEncoder(&GUID_ContainerFormatHeif, std::ptr::null())?;
                enc.Initialize(&stream, WICBitmapEncoderNoCache)?;
                let mut frame = None;
                let mut props = None;
                enc.CreateNewFrame(&mut frame, &mut props)?;
                let frame = frame.unwrap();
                frame.Initialize(props.as_ref())?;
                frame.SetSize(w, h)?;
                let src = f.CreateBitmapFromMemory(w, h, &GUID_WICPixelFormat24bppBGR, w * 3, &px)?;
                frame.WriteSource(&src, std::ptr::null())?;
                frame.Commit()?;
                enc.Commit()?;
                Ok(())
            })()
        };
        if let Err(e) = made {
            eprintln!("no HEIF encoder here, skipped: {e}");
            let _ = std::fs::remove_dir_all(&dir);
            return;
        }
        let b = Bitmap::open(&path, Kind::Heif).unwrap();
        assert_eq!((b.info.width, b.info.height), (w, h));
        let (lw, lh, lin) = b.linear(false).unwrap();
        assert_eq!((lw, lh), (w, h));
        let n = (w * h) as f32;
        let avg = |k: usize| lin.chunks_exact(3).map(|c| c[k]).sum::<f32>() / n;
        // RGB = (220, 120, 40) in sRGB, give or take the lossy encoding.
        assert!((linear_to_srgb(avg(0)) * 255.0 - 220.0).abs() < 12.0, "{}", linear_to_srgb(avg(0)) * 255.0);
        assert!((linear_to_srgb(avg(2)) * 255.0 - 40.0).abs() < 12.0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn exif_dates() {
        assert!(exif_time("2024:06:01 12:30:00").is_some());
        assert!(exif_time("0000:00:00 00:00:00").is_none());
        assert!(exif_time("").is_none());
    }
}
