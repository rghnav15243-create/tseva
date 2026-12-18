//! Export: a photo rendered to a file. JPEG, TIFF or PNG (8 or 16 bits per channel), AVIF,
//! JPEG XL or a linear DNG (see `formats` and `dng`), or a copy of the RAW; in sRGB, Display P3, Adobe RGB (1998) or ProPhoto RGB with a matching
//! ICC profile; resized, sharpened for screen or paper, with metadata and a text watermark.
//!
//! The render is float all the way to the file: the pipeline's display values (sRGB
//! encoding, sRGB primaries, not clamped) are resized, converted to the output colour
//! space, sharpened and watermarked as floats, then rounded once to 8 or 16 bits.

use crate::{decode_with, has_ai_denoise, load_edit, render_f32, Error, Geometry, Params};
use rayon::prelude::*;
use std::io::Write;
use std::path::Path;
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Jpeg,
    Tiff,
    Png,
    /// The RAW file itself, copied.
    Original,
    /// A linear DNG: the demosaiced photo (unedited, or with the edits applied).
    Dng,
    /// AVIF (8 or 10 bits; HDR with PQ or HLG).
    Avif,
    /// JPEG XL (lossy or lossless, 8 or 16 bits; HDR with PQ or HLG).
    Jxl,
}

/// HDR output: off (an SDR file), or HDR with the PQ or HLG transfer (BT.2020 primaries).
/// For JPEG any HDR choice writes an SDR JPEG with a gain map (Ultra HDR).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HdrOut {
    Off,
    Pq,
    Hlg,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TiffCompression {
    None,
    Deflate,
    Lzw,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColorSpace {
    Srgb,
    DisplayP3,
    AdobeRgb,
    ProPhoto,
}

impl ColorSpace {
    pub fn name(self) -> &'static str {
        match self {
            ColorSpace::Srgb => "sRGB",
            ColorSpace::DisplayP3 => "Display P3",
            ColorSpace::AdobeRgb => "Adobe RGB (1998)",
            ColorSpace::ProPhoto => "ProPhoto RGB",
        }
    }
}

/// How the output size is chosen. Sizes in pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Resize {
    Full,
    LongEdge(u32),
    ShortEdge(u32),
    /// Fit inside width × height.
    Fit(u32, u32),
    Megapixels(f32),
    Percent(f32),
}

/// What the output sharpening is tuned for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SharpenFor {
    Off,
    Screen,
    Matte,
    Glossy,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WatermarkPos {
    TopLeft,
    Top,
    TopRight,
    Left,
    Center,
    Right,
    BottomLeft,
    Bottom,
    BottomRight,
}

impl WatermarkPos {
    pub const ALL: [WatermarkPos; 9] = [
        WatermarkPos::TopLeft,
        WatermarkPos::Top,
        WatermarkPos::TopRight,
        WatermarkPos::Left,
        WatermarkPos::Center,
        WatermarkPos::Right,
        WatermarkPos::BottomLeft,
        WatermarkPos::Bottom,
        WatermarkPos::BottomRight,
    ];
}

/// A line (or lines) of white text over the photo.
#[derive(Debug, Clone, PartialEq)]
pub struct Watermark {
    pub text: String,
    /// Text height, % of the photo's short edge.
    pub size: f32,
    /// 0..1.
    pub opacity: f32,
    pub pos: WatermarkPos,
    /// Distance from the edges, % of the short edge.
    pub padding: f32,
}

#[derive(Debug, Clone)]
pub struct ExportOptions {
    pub format: Format,
    /// JPEG quality 1..100.
    pub quality: u8,
    /// JPEG: lower the quality until the file is at most this many KB (0 = no limit).
    pub max_kb: u32,
    /// TIFF/PNG: 16 bits per channel (JPEG is always 8).
    pub bits16: bool,
    pub tiff_compression: TiffCompression,
    pub color: ColorSpace,
    pub resize: Resize,
    pub dont_enlarge: bool,
    /// Pixels per inch, stored in the file.
    pub ppi: u32,
    pub sharpen: SharpenFor,
    /// 0 low, 1 standard, 2 high.
    pub sharpen_amount: u8,
    /// false: copyright only (no camera, exposure, date or location).
    pub all_metadata: bool,
    pub remove_location: bool,
    pub copyright: String,
    /// 0..5 stars (written only with all metadata).
    pub rating: u8,
    pub keywords: Vec<String>,
    pub watermark: Option<Watermark>,
    /// Font for the watermark (TrueType/OpenType bytes); None = [`find_watermark_font`].
    pub font: Option<Arc<Vec<u8>>>,
    /// AVIF, JPEG XL and JPEG (gain map): HDR output.
    pub hdr: HdrOut,
    /// JPEG XL: lossless.
    pub lossless: bool,
    /// DNG: apply the edits (else the unedited, demosaiced photo).
    pub dng_edits: bool,
}

impl Default for ExportOptions {
    fn default() -> Self {
        Self {
            format: Format::Jpeg,
            quality: 92,
            max_kb: 0,
            bits16: false,
            tiff_compression: TiffCompression::Deflate,
            color: ColorSpace::Srgb,
            resize: Resize::Full,
            dont_enlarge: true,
            ppi: 300,
            sharpen: SharpenFor::Off,
            sharpen_amount: 1,
            all_metadata: true,
            remove_location: false,
            copyright: String::new(),
            rating: 0,
            keywords: Vec::new(),
            watermark: None,
            font: None,
            hdr: HdrOut::Off,
            lossless: false,
            dng_edits: true,
        }
    }
}

impl ExportOptions {
    /// File extension (no dot) for an export of `raw`.
    pub fn extension(&self, raw: &Path) -> String {
        match self.format {
            Format::Jpeg => "jpg".into(),
            Format::Tiff => "tif".into(),
            Format::Png => "png".into(),
            Format::Dng => "dng".into(),
            Format::Avif => "avif".into(),
            Format::Jxl => "jxl".into(),
            Format::Original => raw.extension().map(|e| e.to_string_lossy().into_owned()).unwrap_or_default(),
        }
    }

    /// Output size for a w × h render.
    pub fn target_size(&self, w: u32, h: u32) -> (u32, u32) {
        let (wf, hf) = (w as f64, h as f64);
        let k = match self.resize {
            Resize::Full => 1.0,
            Resize::LongEdge(n) if n > 0 => n as f64 / wf.max(hf),
            Resize::ShortEdge(n) if n > 0 => n as f64 / wf.min(hf),
            Resize::Fit(a, b) if a > 0 && b > 0 => (a as f64 / wf).min(b as f64 / hf),
            Resize::Megapixels(mp) if mp > 0.0 => (mp as f64 * 1e6 / (wf * hf)).sqrt(),
            Resize::Percent(p) if p > 0.0 => p as f64 / 100.0,
            _ => 1.0,
        };
        let k = if self.dont_enlarge { k.min(1.0) } else { k.min(4.0) };
        if (k - 1.0).abs() < 1e-9 {
            return (w, h);
        }
        (((wf * k).round() as u32).max(1), ((hf * k).round() as u32).max(1))
    }
}

/// A font for watermarks: the system UI font (as the app uses), else a common one.
pub fn find_watermark_font() -> Option<Vec<u8>> {
    let win = std::env::var("WINDIR").unwrap_or_else(|_| "C:\\Windows".into());
    let candidates = [
        format!("{win}\\Fonts\\segoeui.ttf"),
        format!("{win}\\Fonts\\SegUIVar.ttf"),
        format!("{win}\\Fonts\\arial.ttf"),
        "/System/Library/Fonts/Helvetica.ttc".into(),
        "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf".into(),
    ];
    candidates.iter().find_map(|f| std::fs::read(f).ok())
}

/// Exports `raw` with edits `p` to `out` (folders are created). Returns the output size.
pub fn export(raw: &Path, p: &Params, out: &Path, o: &ExportOptions) -> Result<(u32, u32), Error> {
    if let Some(dir) = out.parent() {
        std::fs::create_dir_all(dir).map_err(Error::Io)?;
    }
    if o.format == Format::Original {
        let info = tseva_raw::RawFile::open(raw)?.info();
        std::fs::copy(raw, out).map_err(Error::Io)?;
        return Ok((info.width, info.height));
    }
    // Decode at half size when the output is at most half the full render.
    let mut full_target = None;
    let (img, info, meta) = if p.look.get("nr.ai") > 0.0 && has_ai_denoise(raw) {
        let img = load_edit(raw, 0, p)?;
        let f = tseva_raw::RawFile::open(raw)?;
        (img, f.info(), f.meta())
    } else {
        decode_with(raw, |info| {
            let (w, h) = if matches!(info.flip, 5 | 6) { (info.height, info.width) } else { (info.width, info.height) };
            let g = Geometry::new(w, h, p);
            let t = o.target_size(g.out_w, g.out_h);
            full_target = Some(t);
            t.0 * 2 <= g.out_w && t.1 * 2 <= g.out_h
        })?
    };
    if o.format == Format::Dng && !o.dng_edits {
        return crate::dng::write_unedited(out, &img, o, &info, &meta);
    }
    let (ow, oh) = crate::output_size(&img, p);
    let hdr = o.hdr != HdrOut::Off && matches!(o.format, Format::Avif | Format::Jxl | Format::Jpeg);
    // HDR: the extended rendition (linear, 1 = SDR white), and for a gain-map JPEG the SDR
    // rendition as its base. Both go through the same resize, sharpening and watermark,
    // as display values (sRGB encoding, extended above 1).
    let (mut px, hdr_px) = if hdr {
        let mut main = vec![0f32; ow as usize * oh as usize * 3];
        render_f32(&img, p, &mut main);
        let mut lin = crate::hdr::extend(&img, p, &main);
        lin.par_iter_mut().for_each(|v| *v = srgb_encode(*v));
        if o.format == Format::Jpeg {
            let sp = crate::hdr::sdr_params(p);
            if sp != *p {
                render_f32(&img, &sp, &mut main);
            }
            (main, Some(lin))
        } else {
            (lin, None)
        }
    } else {
        let mut v = vec![0f32; ow as usize * oh as usize * 3];
        render_f32(&img, p, &mut v);
        (v, None)
    };
    drop(img);
    let (tw, th) = full_target.unwrap_or_else(|| o.target_size(ow, oh));
    let (w, h) = (tw, th);
    let font = o.watermark.as_ref().filter(|wm| !wm.text.trim().is_empty() && wm.opacity > 0.0).and_then(|_| o.font.clone().or_else(|| find_watermark_font().map(Arc::new)));
    // HDR files are written in their own colour space (BT.2020 / sRGB / P3), handled by the writer.
    let color = if hdr { ColorSpace::Srgb } else { o.color };
    let finish = |px: Vec<f32>| -> Vec<f32> {
        let mut px = if (tw, th) != (ow, oh) { resize(&px, ow as usize, oh as usize, tw as usize, th as usize) } else { px };
        if color != ColorSpace::Srgb && !matches!(o.format, Format::Dng | Format::Avif) {
            convert_from_srgb(&mut px, color);
        }
        if o.sharpen != SharpenFor::Off {
            sharpen(&mut px, w as usize, h as usize, o.sharpen, o.sharpen_amount, o.ppi);
        }
        if let (Some(wm), Some(font)) = (o.watermark.as_ref(), &font) {
            draw_watermark(&mut px, w as usize, h as usize, wm, font);
        }
        px
    };
    px = finish(px);
    let hdr_px = hdr_px.map(finish);
    let icc = icc_profile(o.color);
    let ifds = metadata(o, &info, &meta, w, h);
    let xmp = xmp_packet(o, &info);
    match o.format {
        Format::Dng => return crate::dng::write_edited(out, w, h, &px, o, ifds).map(|_| (w, h)),
        Format::Avif => return crate::formats::write_avif(out, w, h, &px, hdr, o, ifds).map(|_| (w, h)),
        Format::Jxl => return crate::formats::write_jxl(out, w, h, &px, hdr, o, &icc, ifds, xmp.as_deref()).map(|_| (w, h)),
        Format::Jpeg if hdr => {
            let hp = hdr_px.unwrap_or_default();
            return crate::formats::write_ultra_hdr(out, w, h, &px, &hp, o, &icc, ifds, xmp.as_deref()).map(|_| (w, h));
        }
        _ => {}
    }
    let sixteen = o.bits16 && o.format != Format::Jpeg;
    if sixteen {
        let q: Vec<u16> = px.par_iter().map(|v| (v.clamp(0.0, 1.0) * 65535.0 + 0.5) as u16).collect();
        drop(px);
        match o.format {
            Format::Tiff => write_tiff(out, w, h, Samples::U16(&q), o, &icc, ifds, xmp.as_deref())?,
            _ => write_png(out, w, h, &q.iter().flat_map(|v| v.to_be_bytes()).collect::<Vec<u8>>(), true, o, &icc, ifds, xmp.as_deref())?,
        }
    } else {
        let q: Vec<u8> = px.par_iter().map(|v| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8).collect();
        drop(px);
        match o.format {
            Format::Tiff => write_tiff(out, w, h, Samples::U8(&q), o, &icc, ifds, xmp.as_deref())?,
            Format::Png => write_png(out, w, h, &q, false, o, &icc, ifds, xmp.as_deref())?,
            _ => write_jpeg_full(out, w, h, &q, o, &icc, ifds, xmp.as_deref())?,
        }
    }
    Ok((w, h))
}

// ---------- Resize ----------

/// Lanczos-3 weights for each output position: (first input index, weights).
fn lanczos_weights(src: usize, dst: usize) -> Vec<(usize, Vec<f32>)> {
    let scale = src as f64 / dst as f64;
    // Downscaling widens the filter so every input pixel counts.
    let support = 3.0 * scale.max(1.0);
    let filter_scale = scale.max(1.0);
    let sinc = |x: f64| if x.abs() < 1e-8 { 1.0 } else { (std::f64::consts::PI * x).sin() / (std::f64::consts::PI * x) };
    (0..dst)
        .map(|i| {
            let center = (i as f64 + 0.5) * scale;
            let lo = ((center - support).floor().max(0.0)) as usize;
            let hi = ((center + support).ceil() as usize).min(src);
            let mut w: Vec<f64> = (lo..hi)
                .map(|j| {
                    let x = (j as f64 + 0.5 - center) / filter_scale;
                    if x.abs() < 3.0 { sinc(x) * sinc(x / 3.0) } else { 0.0 }
                })
                .collect();
            let sum: f64 = w.iter().sum();
            if sum.abs() > 1e-12 {
                w.iter_mut().for_each(|v| *v /= sum);
            }
            (lo, w.into_iter().map(|v| v as f32).collect())
        })
        .collect()
}

/// Resizes interleaved RGB floats (separable Lanczos-3, in parallel).
fn resize(src: &[f32], sw: usize, sh: usize, dw: usize, dh: usize) -> Vec<f32> {
    let wx = lanczos_weights(sw, dw);
    let wy = lanczos_weights(sh, dh);
    // Horizontal pass: sh rows of dw pixels.
    let mut tmp = vec![0f32; dw * sh * 3];
    tmp.par_chunks_mut(dw * 3).enumerate().for_each(|(y, row)| {
        let s = &src[y * sw * 3..(y + 1) * sw * 3];
        for (x, (lo, w)) in wx.iter().enumerate() {
            let mut acc = [0f32; 3];
            for (k, &wk) in w.iter().enumerate() {
                let i = (lo + k) * 3;
                acc[0] += s[i] * wk;
                acc[1] += s[i + 1] * wk;
                acc[2] += s[i + 2] * wk;
            }
            row[x * 3..x * 3 + 3].copy_from_slice(&acc);
        }
    });
    // Vertical pass, whole rows at a time (cache friendly).
    let mut out = vec![0f32; dw * dh * 3];
    out.par_chunks_mut(dw * 3).enumerate().for_each(|(y, row)| {
        let (lo, w) = &wy[y];
        for (k, &wk) in w.iter().enumerate() {
            let s = &tmp[(lo + k) * dw * 3..(lo + k + 1) * dw * 3];
            for (o, v) in row.iter_mut().zip(s) {
                *o += v * wk;
            }
        }
    });
    out
}

// ---------- Colour ----------

pub(crate) type M3 = [[f64; 3]; 3];

pub(crate) fn mul(a: &M3, b: &M3) -> M3 {
    std::array::from_fn(|i| std::array::from_fn(|j| (0..3).map(|k| a[i][k] * b[k][j]).sum()))
}

pub(crate) fn mulv(a: &M3, v: [f64; 3]) -> [f64; 3] {
    std::array::from_fn(|i| a[i][0] * v[0] + a[i][1] * v[1] + a[i][2] * v[2])
}

pub(crate) fn inv(m: &M3) -> M3 {
    let [[a, b, c], [d, e, f], [g, h, i]] = *m;
    let det = a * (e * i - f * h) - b * (d * i - f * g) + c * (d * h - e * g);
    let k = 1.0 / det;
    [
        [(e * i - f * h) * k, (c * h - b * i) * k, (b * f - c * e) * k],
        [(f * g - d * i) * k, (a * i - c * g) * k, (c * d - a * f) * k],
        [(d * h - e * g) * k, (b * g - a * h) * k, (a * e - b * d) * k],
    ]
}

pub(crate) const D65: [f64; 3] = [0.3127 / 0.3290, 1.0, (1.0 - 0.3127 - 0.3290) / 0.3290];
/// The ICC profile connection space white.
const D50: [f64; 3] = [0.9642, 1.0, 0.8249];

/// Primaries (xy of red, green, blue) and white (XYZ) of a colour space.
pub(crate) fn space(c: ColorSpace) -> ([[f64; 2]; 3], [f64; 3]) {
    match c {
        ColorSpace::Srgb => ([[0.64, 0.33], [0.30, 0.60], [0.15, 0.06]], D65),
        ColorSpace::DisplayP3 => ([[0.680, 0.320], [0.265, 0.690], [0.150, 0.060]], D65),
        ColorSpace::AdobeRgb => ([[0.64, 0.33], [0.21, 0.71], [0.15, 0.06]], D65),
        ColorSpace::ProPhoto => ([[0.7347, 0.2653], [0.1596, 0.8404], [0.0366, 0.0001]], D50),
    }
}

/// Linear RGB → XYZ (same white).
pub(crate) fn rgb_to_xyz(c: ColorSpace) -> M3 {
    let (p, w) = space(c);
    let cols: [[f64; 3]; 3] = p.map(|[x, y]| [x / y, 1.0, (1.0 - x - y) / y]);
    let pm: M3 = std::array::from_fn(|i| std::array::from_fn(|j| cols[j][i]));
    let s = mulv(&inv(&pm), w);
    std::array::from_fn(|i| std::array::from_fn(|j| pm[i][j] * s[j]))
}

/// Bradford chromatic adaptation from white `src` to white `dst` (XYZ).
pub(crate) fn bradford(src: [f64; 3], dst: [f64; 3]) -> M3 {
    let ma: M3 = [[0.8951, 0.2664, -0.1614], [-0.7502, 1.7135, 0.0367], [0.0389, -0.0685, 1.0296]];
    let (s, d) = (mulv(&ma, src), mulv(&ma, dst));
    let diag: M3 = [[d[0] / s[0], 0.0, 0.0], [0.0, d[1] / s[1], 0.0], [0.0, 0.0, d[2] / s[2]]];
    mul(&inv(&ma), &mul(&diag, &ma))
}

/// Linear sRGB → linear `c`.
pub(crate) fn srgb_to(c: ColorSpace) -> M3 {
    let (_, w) = space(c);
    mul(&inv(&rgb_to_xyz(c)), &mul(&bradford(D65, w), &rgb_to_xyz(ColorSpace::Srgb)))
}

/// Pure gamma of a space's tone curve (None = the sRGB curve).
fn gamma(c: ColorSpace) -> Option<f32> {
    match c {
        ColorSpace::Srgb | ColorSpace::DisplayP3 => None,
        ColorSpace::AdobeRgb => Some(563.0 / 256.0),
        ColorSpace::ProPhoto => Some(1.8),
    }
}

#[inline]
pub(crate) fn srgb_decode(v: f32) -> f32 {
    let a = v.abs();
    let l = if a <= 0.04045 { a / 12.92 } else { ((a + 0.055) / 1.055).powf(2.4) };
    l.copysign(v)
}

#[inline]
pub(crate) fn srgb_encode(l: f32) -> f32 {
    let a = l.abs();
    let v = if a <= 0.003_130_8 { a * 12.92 } else { 1.055 * a.powf(1.0 / 2.4) - 0.055 };
    v.copysign(l)
}

/// sRGB display values → display values of `c`, in place. Colours beyond sRGB that the
/// render produced (very saturated ones, below 0 or above 1) are kept when `c` can hold them.
pub(crate) fn convert_from_srgb(px: &mut [f32], c: ColorSpace) {
    let m = srgb_to(c).map(|r| r.map(|v| v as f32));
    let g = gamma(c).map(|g| 1.0 / g);
    px.par_chunks_mut(3 * 1024).for_each(|chunk| {
        for p in chunk.chunks_exact_mut(3) {
            let l = [srgb_decode(p[0]), srgb_decode(p[1]), srgb_decode(p[2])];
            for k in 0..3 {
                let v = m[k][0] * l[0] + m[k][1] * l[1] + m[k][2] * l[2];
                p[k] = match g {
                    Some(g) => v.max(0.0).powf(g),
                    None => srgb_encode(v),
                };
            }
        }
    });
}

/// A minimal ICC v2 display profile: primaries (adapted to D50), white point and tone curve.
pub(crate) fn icc_profile(c: ColorSpace) -> Vec<u8> {
    fn s15(v: f64) -> [u8; 4] {
        ((v * 65536.0).round() as i32).to_be_bytes()
    }
    fn xyz(v: [f64; 3]) -> Vec<u8> {
        let mut t = b"XYZ \0\0\0\0".to_vec();
        for x in v {
            t.extend_from_slice(&s15(x));
        }
        t
    }
    let name = format!("TSEVA {}", c.name());
    let mut desc = b"desc\0\0\0\0".to_vec();
    desc.extend_from_slice(&(name.len() as u32 + 1).to_be_bytes());
    desc.extend_from_slice(name.as_bytes());
    desc.push(0);
    desc.extend_from_slice(&[0u8; 4 + 4 + 2 + 1 + 67]);
    let mut cprt = b"text\0\0\0\0".to_vec();
    cprt.extend_from_slice(b"No copyright, use freely\0");
    let (_, white) = space(c);
    let to_d50 = mul(&bradford(white, D50), &rgb_to_xyz(c));
    let col = |j: usize| xyz([to_d50[0][j], to_d50[1][j], to_d50[2][j]]);
    let mut curv = b"curv\0\0\0\0".to_vec();
    match gamma(c) {
        Some(g) => {
            curv.extend_from_slice(&1u32.to_be_bytes());
            curv.extend_from_slice(&((g * 256.0).round() as u16).to_be_bytes());
        }
        None => {
            let n = 1024u32;
            curv.extend_from_slice(&n.to_be_bytes());
            for i in 0..n {
                let v = srgb_decode(i as f32 / (n - 1) as f32);
                curv.extend_from_slice(&((v * 65535.0).round() as u16).to_be_bytes());
            }
        }
    }
    let tags: Vec<(&[u8; 4], Vec<u8>)> = vec![
        (b"desc", desc),
        (b"cprt", cprt),
        (b"wtpt", xyz(white)),
        (b"rXYZ", col(0)),
        (b"gXYZ", col(1)),
        (b"bXYZ", col(2)),
        (b"rTRC", curv),
    ];
    // gTRC and bTRC share rTRC's data.
    let count = tags.len() + 2;
    let mut data = Vec::new();
    let mut table = Vec::new();
    let mut off = 128 + 4 + 12 * count;
    let mut trc = (0, 0);
    for (sig, t) in &tags {
        table.extend_from_slice(*sig);
        table.extend_from_slice(&(off as u32).to_be_bytes());
        table.extend_from_slice(&(t.len() as u32).to_be_bytes());
        if *sig == b"rTRC" {
            trc = (off, t.len());
        }
        data.extend_from_slice(t);
        off += t.len();
        while off % 4 != 0 {
            data.push(0);
            off += 1;
        }
    }
    for sig in [b"gTRC", b"bTRC"] {
        table.extend_from_slice(sig);
        table.extend_from_slice(&(trc.0 as u32).to_be_bytes());
        table.extend_from_slice(&(trc.1 as u32).to_be_bytes());
    }
    let size = off;
    let mut h = Vec::with_capacity(size);
    h.extend_from_slice(&(size as u32).to_be_bytes());
    h.extend_from_slice(b"\0\0\0\0"); // CMM
    h.extend_from_slice(&[2, 0x10, 0, 0]); // version 2.1
    h.extend_from_slice(b"mntrRGB XYZ ");
    h.extend_from_slice(&[0x07, 0xEA, 0, 1, 0, 1, 0, 0, 0, 0, 0, 0]); // 2026-01-01
    h.extend_from_slice(b"acsp");
    h.extend_from_slice(&[0u8; 4 + 4 + 4 + 4 + 8 + 4]); // platform, flags, maker, model, attributes, intent
    for v in D50 {
        h.extend_from_slice(&s15(v));
    }
    h.extend_from_slice(&[0u8; 4 + 16 + 28]); // creator, ID, reserved
    debug_assert_eq!(h.len(), 128);
    h.extend_from_slice(&(count as u32).to_be_bytes());
    h.extend_from_slice(&table);
    h.extend_from_slice(&data);
    debug_assert_eq!(h.len(), size);
    h
}

// ---------- Output sharpening ----------

/// Unsharp mask on brightness, sized for the medium (print: also by the resolution).
fn sharpen(px: &mut [f32], w: usize, h: usize, medium: SharpenFor, amount: u8, ppi: u32) {
    let print = (ppi.max(72) as f32 / 240.0).clamp(0.6, 2.5);
    let (sigma, k) = match medium {
        SharpenFor::Off => return,
        SharpenFor::Screen => (0.6, 1.0),
        SharpenFor::Glossy => (0.75 * print, 1.1),
        SharpenFor::Matte => (0.9 * print, 1.4),
    };
    let amount = k * [0.35, 0.6, 0.95][amount.min(2) as usize];
    let r = (sigma * 3.0).ceil() as isize;
    let kern: Vec<f32> = (-r..=r).map(|i| (-(i * i) as f32 / (2.0 * sigma * sigma)).exp()).collect();
    let ks: f32 = kern.iter().sum();
    let kern: Vec<f32> = kern.iter().map(|v| v / ks).collect();
    let y: Vec<f32> = px.par_chunks(3).map(|c| 0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2]).collect();
    let mut tmp = vec![0f32; w * h];
    tmp.par_chunks_mut(w).enumerate().for_each(|(row, t)| {
        let s = &y[row * w..(row + 1) * w];
        for (x, o) in t.iter_mut().enumerate() {
            let mut acc = 0.0;
            for (i, kv) in kern.iter().enumerate() {
                let xx = (x as isize + i as isize - r).clamp(0, w as isize - 1) as usize;
                acc += s[xx] * kv;
            }
            *o = acc;
        }
    });
    px.par_chunks_mut(w * 3).enumerate().for_each(|(row, p)| {
        let mut blur = vec![0f32; w];
        for (i, kv) in kern.iter().enumerate() {
            let yy = (row as isize + i as isize - r).clamp(0, h as isize - 1) as usize;
            for (b, v) in blur.iter_mut().zip(&tmp[yy * w..(yy + 1) * w]) {
                *b += v * kv;
            }
        }
        let yrow = &y[row * w..(row + 1) * w];
        for x in 0..w {
            let d = amount * (yrow[x] - blur[x]);
            for c in &mut p[x * 3..x * 3 + 3] {
                *c += d;
            }
        }
    });
}

// ---------- Watermark ----------

fn draw_watermark(px: &mut [f32], w: usize, h: usize, wm: &Watermark, font: &[u8]) {
    use ab_glyph::{Font, FontRef, PxScale, ScaleFont};
    let Ok(font) = FontRef::try_from_slice(font) else { return };
    let short = w.min(h) as f32;
    let size = (wm.size.clamp(0.5, 50.0) / 100.0 * short).max(6.0);
    let sf = font.as_scaled(PxScale::from(size));
    let pad = wm.padding.clamp(0.0, 40.0) / 100.0 * short;
    let line_h = sf.height() + sf.line_gap();
    // Lay out each line from x = 0; then place the block.
    let mut glyphs = Vec::new();
    let mut widths = Vec::new();
    for (li, line) in wm.text.lines().enumerate() {
        let mut x = 0.0f32;
        let mut prev = None;
        let start = glyphs.len();
        for ch in line.chars() {
            let id = sf.glyph_id(ch);
            if let Some(p) = prev {
                x += sf.kern(p, id);
            }
            glyphs.push((li, id.with_scale_and_position(size, ab_glyph::point(x, sf.ascent() + li as f32 * line_h))));
            x += sf.h_advance(id);
            prev = Some(id);
        }
        widths.push((start, x));
    }
    let block_w = widths.iter().map(|w| w.1).fold(0.0, f32::max);
    let block_h = line_h * widths.len() as f32 - sf.line_gap();
    use WatermarkPos::*;
    let bx = match wm.pos {
        TopLeft | Left | BottomLeft => pad,
        Top | Center | Bottom => (w as f32 - block_w) / 2.0,
        _ => w as f32 - pad - block_w,
    };
    let by = match wm.pos {
        TopLeft | Top | TopRight => pad,
        Left | Center | Right => (h as f32 - block_h) / 2.0,
        _ => h as f32 - pad - block_h,
    };
    let align = |li: usize| -> f32 {
        let lw = widths[li].1;
        match wm.pos {
            TopLeft | Left | BottomLeft => 0.0,
            Top | Center | Bottom => (block_w - lw) / 2.0,
            _ => block_w - lw,
        }
    };
    // A soft dark shadow under white text, so it reads on light and dark photos alike.
    let shadow = (size / 18.0).max(1.0);
    let opacity = wm.opacity.clamp(0.0, 1.0);
    let mut blend = |x: i32, y: i32, a: f32, v: f32| {
        if x < 0 || y < 0 || x as usize >= w || y as usize >= h {
            return;
        }
        let i = (y as usize * w + x as usize) * 3;
        for c in &mut px[i..i + 3] {
            *c += (v - *c) * a;
        }
    };
    for pass in 0..2 {
        let (dx, value, strength) = if pass == 0 { (shadow, 0.0, 0.35) } else { (0.0, 1.0, 1.0) };
        for (li, g) in &glyphs {
            let mut g = g.clone();
            g.position.x += bx + align(*li) + dx;
            g.position.y += by + dx;
            if let Some(og) = font.outline_glyph(g) {
                let b = og.px_bounds();
                og.draw(|x, y, cov| blend(b.min.x as i32 + x as i32, b.min.y as i32 + y as i32, cov * opacity * strength, value));
            }
        }
    }
}

// ---------- Metadata ----------

/// A TIFF/EXIF value.
#[derive(Clone)]
pub(crate) enum V {
    Byte(Vec<u8>),
    Ascii(String),
    Short(Vec<u16>),
    Long(Vec<u32>),
    Rational(Vec<[u32; 2]>),
    Undefined(Vec<u8>),
    SRational(Vec<[i32; 2]>),
    Float(Vec<f32>),
}

impl V {
    fn ty(&self) -> u16 {
        match self {
            V::Byte(_) => 1,
            V::Ascii(_) => 2,
            V::Short(_) => 3,
            V::Long(_) => 4,
            V::Rational(_) => 5,
            V::Undefined(_) => 7,
            V::SRational(_) => 10,
            V::Float(_) => 11,
        }
    }
    fn count(&self) -> u32 {
        match self {
            V::Byte(v) | V::Undefined(v) => v.len() as u32,
            V::Ascii(s) => s.len() as u32 + 1,
            V::Short(v) => v.len() as u32,
            V::Long(v) => v.len() as u32,
            V::Rational(v) => v.len() as u32,
            V::SRational(v) => v.len() as u32,
            V::Float(v) => v.len() as u32,
        }
    }
    fn bytes(&self) -> Vec<u8> {
        match self {
            V::Byte(v) | V::Undefined(v) => v.clone(),
            V::Ascii(s) => s.bytes().chain([0]).collect(),
            V::Short(v) => v.iter().flat_map(|x| x.to_le_bytes()).collect(),
            V::Long(v) => v.iter().flat_map(|x| x.to_le_bytes()).collect(),
            V::Rational(v) => v.iter().flat_map(|[a, b]| a.to_le_bytes().into_iter().chain(b.to_le_bytes())).collect(),
            V::SRational(v) => v.iter().flat_map(|[a, b]| a.to_le_bytes().into_iter().chain(b.to_le_bytes())).collect(),
            V::Float(v) => v.iter().flat_map(|x| x.to_le_bytes()).collect(),
        }
    }
}

pub(crate) type Ifd = Vec<(u16, V)>;

/// Main, Exif and GPS directories.
pub(crate) struct Ifds {
    pub(crate) main: Ifd,
    pub(crate) exif: Ifd,
    pub(crate) gps: Ifd,
}

pub(crate) fn rational(v: f64, den: u32) -> [u32; 2] {
    [(v.max(0.0) * den as f64).round() as u32, den]
}

pub(crate) fn metadata(o: &ExportOptions, info: &tseva_raw::RawInfo, meta: &tseva_raw::RawMeta, w: u32, h: u32) -> Ifds {
    let ppi = o.ppi.max(1);
    let mut main: Ifd = vec![(0x0112, V::Short(vec![1])), (0x011A, V::Rational(vec![[ppi, 1]])), (0x011B, V::Rational(vec![[ppi, 1]])), (0x0128, V::Short(vec![2]))];
    let copyright = o.copyright.trim();
    if !copyright.is_empty() {
        main.push((0x8298, V::Ascii(copyright.to_string())));
    }
    let mut exif: Ifd = Vec::new();
    let mut gps: Ifd = Vec::new();
    if o.all_metadata {
        let text = |s: &str| (!s.trim().is_empty()).then(|| V::Ascii(s.trim().to_string()));
        if let Some(v) = text(&info.make) {
            main.push((0x010F, v));
        }
        if let Some(v) = text(&info.model) {
            main.push((0x0110, v));
        }
        main.push((0x0131, V::Ascii("TSEVA".into())));
        if let Some(v) = text(&meta.artist) {
            main.push((0x013B, v));
        }
        if o.rating > 0 {
            let r = o.rating.min(5) as u16;
            main.push((0x4746, V::Short(vec![r])));
            main.push((0x4749, V::Short(vec![[0, 1, 25, 50, 75, 99][r as usize]])));
        }
        if !o.keywords.is_empty() {
            let s = o.keywords.join(";");
            main.push((0x9C9E, V::Byte(s.encode_utf16().chain([0]).flat_map(|c| c.to_le_bytes()).collect())));
        }
        exif.push((0x9000, V::Undefined(b"0232".to_vec())));
        if info.shutter > 0.0 {
            let s = info.shutter as f64;
            exif.push((0x829A, V::Rational(vec![if s < 1.0 { [1, (1.0 / s).round() as u32] } else { rational(s, 10) }])));
        }
        if info.aperture > 0.0 {
            exif.push((0x829D, V::Rational(vec![rational(info.aperture as f64, 10)])));
        }
        if info.iso > 0.0 {
            exif.push((0x8827, V::Short(vec![info.iso.round().min(65535.0) as u16])));
        }
        if !meta.datetime.is_empty() {
            exif.push((0x9003, V::Ascii(meta.datetime.clone())));
            exif.push((0x9004, V::Ascii(meta.datetime.clone())));
            main.push((0x0132, V::Ascii(meta.datetime.clone())));
        }
        if info.focal_len > 0.0 {
            exif.push((0x920A, V::Rational(vec![rational(info.focal_len as f64, 10)])));
        }
        exif.push((0xA001, V::Short(vec![if o.color == ColorSpace::Srgb { 1 } else { 0xFFFF }])));
        exif.push((0xA002, V::Long(vec![w])));
        exif.push((0xA003, V::Long(vec![h])));
        if let Some(v) = text(&info.lens) {
            exif.push((0xA434, v));
        }
        if let (Some((lat, lon, alt)), false) = (meta.gps, o.remove_location) {
            let dms = |v: f64| {
                let a = v.abs();
                let d = a.floor();
                let m = ((a - d) * 60.0).floor();
                let s = (a - d - m / 60.0) * 3600.0;
                V::Rational(vec![[d as u32, 1], [m as u32, 1], rational(s, 1000)])
            };
            gps.push((0x0000, V::Byte(vec![2, 3, 0, 0])));
            gps.push((0x0001, V::Ascii(if lat < 0.0 { "S" } else { "N" }.into())));
            gps.push((0x0002, dms(lat)));
            gps.push((0x0003, V::Ascii(if lon < 0.0 { "W" } else { "E" }.into())));
            gps.push((0x0004, dms(lon)));
            if alt != 0.0 {
                gps.push((0x0005, V::Byte(vec![u8::from(alt < 0.0)])));
                gps.push((0x0006, V::Rational(vec![rational(alt.abs(), 100)])));
            }
        }
    }
    Ifds { main, exif, gps }
}

/// Lays out the directories (little-endian TIFF structure) starting at byte `start` of the
/// file; the main directory comes first. Offsets in the result are absolute.
pub(crate) fn layout_ifds(start: u32, ifds: Ifds) -> Vec<u8> {
    let Ifds { mut main, exif, gps } = ifds;
    if !exif.is_empty() {
        main.push((0x8769, V::Long(vec![0])));
    }
    if !gps.is_empty() {
        main.push((0x8825, V::Long(vec![0])));
    }
    let mut dirs: Vec<Ifd> = vec![main];
    let exif_i = (!exif.is_empty()).then(|| {
        dirs.push(exif);
        dirs.len() - 1
    });
    let gps_i = (!gps.is_empty()).then(|| {
        dirs.push(gps);
        dirs.len() - 1
    });
    for d in &mut dirs {
        d.sort_by_key(|e| e.0);
    }
    let mut pos = Vec::new();
    let mut p = start;
    for d in &dirs {
        pos.push(p);
        p += 2 + 12 * d.len() as u32 + 4;
    }
    let mut data_off = p;
    let mut tables = Vec::new();
    let mut data = Vec::new();
    for d in &dirs {
        tables.extend_from_slice(&(d.len() as u16).to_le_bytes());
        for (tag, v) in d {
            let v = match (*tag, exif_i, gps_i) {
                (0x8769, Some(i), _) => V::Long(vec![pos[i]]),
                (0x8825, _, Some(i)) => V::Long(vec![pos[i]]),
                _ => v.clone(),
            };
            tables.extend_from_slice(&tag.to_le_bytes());
            tables.extend_from_slice(&v.ty().to_le_bytes());
            tables.extend_from_slice(&v.count().to_le_bytes());
            let b = v.bytes();
            if b.len() <= 4 {
                let mut inline = [0u8; 4];
                inline[..b.len()].copy_from_slice(&b);
                tables.extend_from_slice(&inline);
            } else {
                tables.extend_from_slice(&data_off.to_le_bytes());
                data.extend_from_slice(&b);
                data_off += b.len() as u32;
                if data_off % 2 == 1 {
                    data.push(0);
                    data_off += 1;
                }
            }
        }
        tables.extend_from_slice(&0u32.to_le_bytes());
    }
    tables.extend_from_slice(&data);
    tables
}

/// An EXIF block (TIFF header + directories), as stored in JPEG APP1 and PNG eXIf.
pub(crate) fn exif_block(ifds: Ifds) -> Vec<u8> {
    let mut b = b"II*\0".to_vec();
    b.extend_from_slice(&8u32.to_le_bytes());
    b.extend_from_slice(&layout_ifds(8, ifds));
    b
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// A small XMP packet with rating, keywords, copyright and creator (None when there's none).
fn xmp_packet(o: &ExportOptions, _info: &tseva_raw::RawInfo) -> Option<String> {
    let copyright = o.copyright.trim();
    let rating = if o.all_metadata { o.rating.min(5) } else { 0 };
    let keywords: &[String] = if o.all_metadata { &o.keywords } else { &[] };
    if copyright.is_empty() && rating == 0 && keywords.is_empty() {
        return None;
    }
    let mut x = String::from("<?xpacket begin=\"\u{feff}\" id=\"W5M0MpCehiHzreSzNTczkc9d\"?>\n<x:xmpmeta xmlns:x=\"adobe:ns:meta/\">\n<rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\">\n<rdf:Description rdf:about=\"\" xmlns:xmp=\"http://ns.adobe.com/xap/1.0/\" xmlns:dc=\"http://purl.org/dc/elements/1.1/\"");
    if rating > 0 {
        x += &format!(" xmp:Rating=\"{rating}\"");
    }
    x += ">\n";
    if !copyright.is_empty() {
        x += &format!("<dc:rights><rdf:Alt><rdf:li xml:lang=\"x-default\">{}</rdf:li></rdf:Alt></dc:rights>\n", xml_escape(copyright));
    }
    if !keywords.is_empty() {
        x += "<dc:subject><rdf:Bag>";
        for k in keywords {
            x += &format!("<rdf:li>{}</rdf:li>", xml_escape(k));
        }
        x += "</rdf:Bag></dc:subject>\n";
    }
    x += "</rdf:Description>\n</rdf:RDF>\n</x:xmpmeta>\n<?xpacket end=\"w\"?>";
    Some(x)
}

// ---------- Writers ----------

pub(crate) fn io_err(e: impl std::fmt::Display) -> Error {
    Error::Io(std::io::Error::other(e.to_string()))
}

/// Writes through a temporary file, so a failed export never leaves half a file behind.
pub(crate) fn write_atomic(out: &Path, bytes: &[u8]) -> Result<(), Error> {
    let tmp = out.with_extension("lumen-tmp");
    std::fs::write(&tmp, bytes).map_err(Error::Io)?;
    std::fs::rename(&tmp, out).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        Error::Io(e)
    })
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn write_jpeg_full(out: &Path, w: u32, h: u32, rgb: &[u8], o: &ExportOptions, icc: &[u8], ifds: Ifds, xmp: Option<&str>) -> Result<(), Error> {
    let (w16, h16) = (u16::try_from(w).map_err(|_| io_err("image too wide for JPEG"))?, u16::try_from(h).map_err(|_| io_err("image too tall for JPEG"))?);
    let exif = exif_block(ifds);
    let encode = |q: u8| -> Result<Vec<u8>, Error> {
        let mut buf = Vec::with_capacity(rgb.len() / 6);
        let mut enc = jpeg_encoder::Encoder::new(&mut buf, q.clamp(1, 100));
        enc.set_sampling_factor(if q >= 90 { jpeg_encoder::SamplingFactor::F_1_1 } else { jpeg_encoder::SamplingFactor::F_2_2 });
        enc.set_density(jpeg_encoder::PixelDensity::dpi(o.ppi.clamp(1, 65535) as u16));
        enc.add_exif_metadata(&exif).map_err(io_err)?;
        if let Some(x) = xmp {
            let mut seg = b"http://ns.adobe.com/xap/1.0/\0".to_vec();
            seg.extend_from_slice(x.as_bytes());
            enc.add_app_segment(1, seg).map_err(io_err)?;
        }
        enc.add_icc_profile(icc).map_err(io_err)?;
        enc.encode(rgb, w16, h16, jpeg_encoder::ColorType::Rgb).map_err(io_err)?;
        Ok(buf)
    };
    let mut best = encode(o.quality)?;
    let limit = o.max_kb as usize * 1024;
    if limit > 0 && best.len() > limit {
        // Highest quality that fits (binary search); the lowest tried if none does.
        let (mut lo, mut hi) = (1u8, o.quality.saturating_sub(1).max(1));
        let mut fit = None;
        while lo <= hi {
            let mid = (lo + hi) / 2;
            let b = encode(mid)?;
            if b.len() <= limit {
                fit = Some(b);
                lo = mid + 1;
            } else {
                if mid == 1 {
                    best = b;
                    break;
                }
                hi = mid - 1;
            }
        }
        if let Some(b) = fit {
            best = b;
        }
    }
    write_atomic(out, &best)
}

#[allow(clippy::too_many_arguments)]
fn write_png(out: &Path, w: u32, h: u32, data: &[u8], sixteen: bool, o: &ExportOptions, icc: &[u8], ifds: Ifds, xmp: Option<&str>) -> Result<(), Error> {
    let mut info = png::Info::with_size(w, h);
    info.color_type = png::ColorType::Rgb;
    info.bit_depth = if sixteen { png::BitDepth::Sixteen } else { png::BitDepth::Eight };
    info.icc_profile = Some(icc.to_vec().into());
    info.exif_metadata = Some(exif_block(ifds).into());
    let ppm = (o.ppi.max(1) as f64 / 0.0254).round() as u32;
    info.pixel_dims = Some(png::PixelDimensions { xppu: ppm, yppu: ppm, unit: png::Unit::Meter });
    let mut buf = Vec::with_capacity(data.len() / 2);
    {
        let mut enc = png::Encoder::with_info(&mut buf, info).map_err(io_err)?;
        enc.set_compression(png::Compression::Fast);
        if let Some(x) = xmp {
            enc.add_itxt_chunk("XML:com.adobe.xmp".into(), x.into()).map_err(io_err)?;
        }
        let mut wr = enc.write_header().map_err(io_err)?;
        wr.write_image_data(data).map_err(io_err)?;
        wr.finish().map_err(io_err)?;
    }
    write_atomic(out, &buf)
}

pub(crate) enum Samples<'a> {
    U8(&'a [u8]),
    U16(&'a [u16]),
}

/// A baseline RGB TIFF (strips, optionally Deflate or LZW with the horizontal predictor),
/// with ICC profile, EXIF and XMP. Strips are compressed in parallel.
#[allow(clippy::too_many_arguments)]
pub(crate) fn write_tiff(out: &Path, w: u32, h: u32, s: Samples, o: &ExportOptions, icc: &[u8], mut ifds: Ifds, xmp: Option<&str>) -> Result<(), Error> {
    let (bits, row_bytes) = match s {
        Samples::U8(_) => (8u16, w as usize * 3),
        Samples::U16(_) => (16u16, w as usize * 6),
    };
    let rows_per_strip = (256 * 1024 / row_bytes.max(1)).clamp(1, h as usize);
    let strips = (h as usize).div_ceil(rows_per_strip);
    let compress = o.tiff_compression;
    let encoded: Vec<Vec<u8>> = (0..strips)
        .into_par_iter()
        .map(|i| -> Result<Vec<u8>, Error> {
            let (y0, y1) = (i * rows_per_strip, ((i + 1) * rows_per_strip).min(h as usize));
            let mut raw: Vec<u8> = match s {
                Samples::U8(d) => {
                    let mut v = d[y0 * row_bytes..y1 * row_bytes].to_vec();
                    if compress != TiffCompression::None {
                        for row in v.chunks_exact_mut(row_bytes) {
                            for x in (3..row_bytes).rev() {
                                row[x] = row[x].wrapping_sub(row[x - 3]);
                            }
                        }
                    }
                    v
                }
                Samples::U16(d) => {
                    let n = w as usize * 3;
                    let mut v: Vec<u16> = d[y0 * n..y1 * n].to_vec();
                    if compress != TiffCompression::None {
                        for row in v.chunks_exact_mut(n) {
                            for x in (3..n).rev() {
                                row[x] = row[x].wrapping_sub(row[x - 3]);
                            }
                        }
                    }
                    v.iter().flat_map(|x| x.to_le_bytes()).collect()
                }
            };
            Ok(match compress {
                TiffCompression::None => raw,
                TiffCompression::Deflate => {
                    let mut e = flate2::write::ZlibEncoder::new(Vec::with_capacity(raw.len() / 2), flate2::Compression::new(4));
                    e.write_all(&raw).map_err(Error::Io)?;
                    raw = e.finish().map_err(Error::Io)?;
                    raw
                }
                TiffCompression::Lzw => weezl::encode::Encoder::with_tiff_size_switch(weezl::BitOrder::Msb, 8).encode(&raw).map_err(io_err)?,
            })
        })
        .collect::<Result<_, _>>()?;
    let mut file = b"II*\0\0\0\0\0".to_vec();
    let mut offsets = Vec::with_capacity(strips);
    let mut counts = Vec::with_capacity(strips);
    for e in &encoded {
        offsets.push(file.len() as u32);
        counts.push(e.len() as u32);
        file.extend_from_slice(e);
    }
    drop(encoded);
    if file.len() % 2 == 1 {
        file.push(0);
    }
    if file.len() > u32::MAX as usize - (1 << 20) {
        return Err(io_err("image too large for TIFF"));
    }
    let m = &mut ifds.main;
    m.push((256, V::Long(vec![w])));
    m.push((257, V::Long(vec![h])));
    m.push((258, V::Short(vec![bits; 3])));
    m.push((259, V::Short(vec![match compress {
        TiffCompression::None => 1,
        TiffCompression::Deflate => 8,
        TiffCompression::Lzw => 5,
    }])));
    if !m.iter().any(|e| e.0 == 262) {
        m.push((262, V::Short(vec![2])));
    }
    m.push((273, V::Long(offsets)));
    m.push((277, V::Short(vec![3])));
    m.push((278, V::Long(vec![rows_per_strip as u32])));
    m.push((279, V::Long(counts)));
    m.push((284, V::Short(vec![1])));
    if compress != TiffCompression::None {
        m.push((317, V::Short(vec![2])));
    }
    if let Some(x) = xmp {
        m.push((700, V::Byte(x.as_bytes().to_vec())));
    }
    if !icc.is_empty() {
        m.push((34675, V::Undefined(icc.to_vec())));
    }
    let start = file.len() as u32;
    file[4..8].copy_from_slice(&start.to_le_bytes());
    let dirs = layout_ifds(start, ifds);
    file.extend_from_slice(&dirs);
    write_atomic(out, &file)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn export_colour_matrices() {
        // sRGB → XYZ matches the standard matrix.
        let m = rgb_to_xyz(ColorSpace::Srgb);
        assert!((m[0][0] - 0.4124).abs() < 1e-3 && (m[1][1] - 0.7152).abs() < 1e-3 && (m[2][2] - 0.9505).abs() < 1e-3, "{m:?}");
        // White stays white in every space; sRGB red is inside P3 and Adobe RGB.
        for c in [ColorSpace::DisplayP3, ColorSpace::AdobeRgb, ColorSpace::ProPhoto] {
            let t = srgb_to(c);
            let wht = mulv(&t, [1.0, 1.0, 1.0]);
            assert!(wht.iter().all(|v| (v - 1.0).abs() < 2e-3), "{c:?} {wht:?}");
            let red = mulv(&t, [1.0, 0.0, 0.0]);
            assert!(red.iter().all(|v| *v > -1e-6 && *v < 1.0 + 1e-6), "{c:?} {red:?}");
        }
        // Known value: sRGB red in Display P3 ≈ (0.8225, 0.0332, 0.0171) linear.
        let r = mulv(&srgb_to(ColorSpace::DisplayP3), [1.0, 0.0, 0.0]);
        assert!((r[0] - 0.8225).abs() < 2e-3 && (r[1] - 0.0332).abs() < 2e-3 && (r[2] - 0.0171).abs() < 2e-3, "{r:?}");
    }

    #[test]
    fn export_icc_and_exif_are_well_formed() {
        for c in [ColorSpace::Srgb, ColorSpace::DisplayP3, ColorSpace::AdobeRgb, ColorSpace::ProPhoto] {
            let p = icc_profile(c);
            assert_eq!(u32::from_be_bytes(p[0..4].try_into().unwrap()) as usize, p.len());
            assert_eq!(&p[36..40], b"acsp");
            let n = u32::from_be_bytes(p[128..132].try_into().unwrap()) as usize;
            assert_eq!(n, 9);
            for i in 0..n {
                let e = &p[132 + i * 12..144 + i * 12];
                let (off, len) = (u32::from_be_bytes(e[4..8].try_into().unwrap()) as usize, u32::from_be_bytes(e[8..12].try_into().unwrap()) as usize);
                assert!(off % 4 == 0 && off + len <= p.len());
            }
        }
        let o = ExportOptions { copyright: "(c) Me".into(), rating: 4, keywords: vec!["a".into()], ..Default::default() };
        let info = tseva_raw::RawInfo { make: "Sony".into(), model: "A7".into(), lens: "FE 50".into(), iso: 100.0, shutter: 1.0 / 250.0, aperture: 2.8, focal_len: 50.0, timestamp: 0, width: 10, height: 10, raw_width: 10, raw_height: 10, flip: 0, camera_wb: [0.0; 4], daylight_wb: [0.0; 4], duration: 0.0, crop_factor: 0.0 };
        let meta = tseva_raw::RawMeta { artist: String::new(), datetime: "2026:01:02 03:04:05".into(), gps: Some((51.5, -0.12, 20.0)) };
        let b = exif_block(metadata(&o, &info, &meta, 100, 50));
        assert_eq!(&b[0..4], b"II*\0");
        let n = u16::from_le_bytes([b[8], b[9]]) as usize;
        let tags: Vec<u16> = (0..n).map(|i| u16::from_le_bytes([b[10 + i * 12], b[11 + i * 12]])).collect();
        assert!(tags.windows(2).all(|t| t[0] < t[1]), "{tags:?}");
        assert!(tags.contains(&0x8769) && tags.contains(&0x8825) && tags.contains(&0x8298));
        // Copyright only: no camera, no GPS.
        let o = ExportOptions { all_metadata: false, ..o };
        let b = exif_block(metadata(&o, &info, &meta, 100, 50));
        let n = u16::from_le_bytes([b[8], b[9]]) as usize;
        let tags: Vec<u16> = (0..n).map(|i| u16::from_le_bytes([b[10 + i * 12], b[11 + i * 12]])).collect();
        assert!(!tags.contains(&0x8825) && !tags.contains(&0x010F) && tags.contains(&0x8298), "{tags:?}");
    }

    #[test]
    fn export_resize_keeps_flat_colour_and_size() {
        let (sw, sh) = (37, 23);
        let src = vec![0.5f32; sw * sh * 3];
        for (dw, dh) in [(10, 6), (80, 50), (37, 23)] {
            let out = resize(&src, sw, sh, dw, dh);
            assert_eq!(out.len(), dw * dh * 3);
            assert!(out.iter().all(|v| (v - 0.5).abs() < 1e-4));
        }
        let o = ExportOptions { resize: Resize::LongEdge(2000), ..Default::default() };
        assert_eq!(o.target_size(6000, 4000), (2000, 1333));
        assert_eq!(o.target_size(1000, 800), (1000, 800));
        let o = ExportOptions { resize: Resize::Megapixels(6.0), ..Default::default() };
        let (w, h) = o.target_size(6000, 4000);
        assert!(((w * h) as f32 - 6e6).abs() < 1e4);
        let o = ExportOptions { resize: Resize::Fit(1000, 1000), dont_enlarge: false, ..Default::default() };
        assert_eq!(o.target_size(500, 250), (1000, 500));
    }
}
