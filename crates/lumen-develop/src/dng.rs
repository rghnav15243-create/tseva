//! Export as a linear DNG: the demosaiced photo as 16-bit linear RGB (PhotometricInterpretation
//! LinearRaw), which Lightroom, Camera Raw, darktable and LibRaw open as a raw file.
//!
//! The data are linear BT.2020 (wide enough for every colour), described by a colour matrix
//! (XYZ → the data, D65) with a neutral white balance (AsShotNeutral 1, 1, 1).
//!   * Unedited: the photo as decoded (camera white balance, before any edit), scaled so
//!     its brightest value fits, with Lumen's default brightening as BaselineExposure.
//!   * With edits: the finished render, linearised, with an identity profile tone curve and
//!     no default black subtraction, so a raw editor shows it as Lumen did (approximately:
//!     each app still applies its own defaults on top).
//!
//! The pixel data are uncompressed (the DNG spec allows Deflate only for floating-point data),
//! so files are about 6 bytes per pixel. A merge (HDR / panorama) DNG writer can reuse
//! [`write_linear`].

use crate::export::{inv, io_err, metadata, rgb_to_xyz, srgb_decode, write_tiff, ColorSpace, ExportOptions, Ifds, Samples, TiffCompression, V};
use crate::hdr::BT709_TO_2020;
use crate::{Error, Linear, BASELINE_EV};
use rayon::prelude::*;
use std::path::Path;

/// Linear BT.2020 RGB → XYZ (D65).
fn bt2020_to_xyz() -> crate::export::M3 {
    // XYZ ← sRGB, then sRGB ← 2020 (the inverse of the standard 709 → 2020 matrix).
    let m709: crate::export::M3 = rgb_to_xyz(ColorSpace::Srgb);
    let to2020: crate::export::M3 = BT709_TO_2020.map(|r| r.map(|v| v as f64));
    crate::export::mul(&m709, &inv(&to2020))
}

fn srational(v: f64) -> [i32; 2] {
    [(v * 10000.0).round() as i32, 10000]
}

/// Writes 16-bit linear BT.2020 RGB (`data`, w × h × 3) as a DNG, with the metadata in
/// `ifds` (from the export) plus the DNG tags. `baseline_ev`: BaselineExposure; `baked`: the
/// data are a finished rendering (identity tone curve, no black subtraction).
pub(crate) fn write_linear(out: &Path, w: u32, h: u32, data: &[u16], o: &ExportOptions, mut ifds: Ifds, model: &str, baseline_ev: f64, baked: bool) -> Result<(), Error> {
    let cm = inv(&bt2020_to_xyz());
    let m = &mut ifds.main;
    m.retain(|e| e.0 != 0x0128 && e.0 != 0x011A && e.0 != 0x011B);
    m.push((254, V::Long(vec![0])));
    m.push((262, V::Short(vec![34892])));
    m.push((50706, V::Byte(vec![1, 4, 0, 0])));
    m.push((50707, V::Byte(vec![1, 1, 0, 0])));
    m.push((50708, V::Ascii(if model.trim().is_empty() { "Lumen Linear DNG".into() } else { model.trim().to_string() })));
    m.push((50717, V::Long(vec![65535; 3])));
    m.push((50721, V::SRational(cm.iter().flatten().map(|v| srational(*v)).collect())));
    m.push((50728, V::Rational(vec![[1, 1]; 3])));
    m.push((50730, V::SRational(vec![srational(baseline_ev)])));
    m.push((50778, V::Short(vec![21])));
    m.push((50936, V::Ascii(if baked { "Lumen Rendered" } else { "Lumen Linear" }.into())));
    m.push((50941, V::Long(vec![3])));
    if baked {
        m.push((50940, V::Float(vec![0.0, 0.0, 1.0, 1.0])));
        m.push((51110, V::Long(vec![1])));
    }
    let o = ExportOptions { tiff_compression: TiffCompression::None, ..o.clone() };
    write_tiff(out, w, h, Samples::U16(data), &o, &[], ifds, None)
}

/// The export with edits: `px` = the render (sRGB display values, w × h × 3).
pub(crate) fn write_edited(out: &Path, w: u32, h: u32, px: &[f32], o: &ExportOptions, ifds: Ifds) -> Result<(), Error> {
    let m = BT709_TO_2020;
    let data: Vec<u16> = px
        .par_chunks(3)
        .flat_map_iter(|p| {
            let l = [srgb_decode(p[0]), srgb_decode(p[1]), srgb_decode(p[2])];
            (0..3).map(move |k| ((m[k][0] * l[0] + m[k][1] * l[1] + m[k][2] * l[2]).clamp(0.0, 1.0) * 65535.0 + 0.5) as u16)
        })
        .collect();
    let model = ifds.main.iter().find(|e| e.0 == 0x0110).and_then(|e| if let V::Ascii(s) = &e.1 { Some(s.clone()) } else { None }).unwrap_or_default();
    write_linear(out, w, h, &data, o, ifds, &model, 0.0, true)
}

/// The export without edits: the decoded photo (`img`, linear sRGB, 1 = sensor white).
pub(crate) fn write_unedited(out: &Path, img: &Linear, o: &ExportOptions, info: &lumen_raw::RawInfo, meta: &lumen_raw::RawMeta) -> Result<(u32, u32), Error> {
    let (w, h) = (img.width, img.height);
    let m = BT709_TO_2020;
    let peak = img.data.par_chunks(3).map(|p| (0..3).map(|k| m[k][0] * p[0] + m[k][1] * p[1] + m[k][2] * p[2]).fold(0f32, f32::max)).reduce(|| 0.0, f32::max).max(1.0);
    let k = 65535.0 / peak;
    let data: Vec<u16> =
        img.data.par_chunks(3).flat_map_iter(|p| (0..3).map(move |c| ((m[c][0] * p[0] + m[c][1] * p[1] + m[c][2] * p[2]).max(0.0) * k + 0.5).min(65535.0) as u16)).collect();
    let o2 = ExportOptions { color: ColorSpace::Srgb, ..o.clone() };
    let ifds = metadata(&o2, info, meta, w, h);
    let model = format!("{} {}", info.make.trim(), info.model.trim());
    write_linear(out, w, h, &data, o, ifds, &model, (BASELINE_EV + peak.log2()) as f64, false)?;
    Ok((w, h))
}

/// The first directory of a little-endian TIFF / DNG file: (tag, type, count, value bytes).
/// Checks that every value and strip lies inside the file. For tests and `lumen-cli`.
pub fn read_tags(path: &Path) -> Result<Vec<(u16, u16, u32, Vec<u8>)>, Error> {
    let b = std::fs::read(path).map_err(Error::Io)?;
    let bad = |m: &str| io_err(format!("{}: {m}", path.display()));
    if b.len() < 8 || &b[0..4] != b"II*\0" {
        return Err(bad("not a little-endian TIFF"));
    }
    let u16_at = |i: usize| u16::from_le_bytes([b[i], b[i + 1]]);
    let u32_at = |i: usize| u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]);
    let start = u32_at(4) as usize;
    if start + 2 > b.len() {
        return Err(bad("directory outside the file"));
    }
    let n = u16_at(start) as usize;
    if start + 2 + n * 12 + 4 > b.len() {
        return Err(bad("directory runs past the end"));
    }
    let mut tags = Vec::with_capacity(n);
    let mut last = 0u16;
    for i in 0..n {
        let e = start + 2 + i * 12;
        let (tag, ty, count) = (u16_at(e), u16_at(e + 2), u32_at(e + 4));
        if i > 0 && tag <= last {
            return Err(bad("tags out of order"));
        }
        last = tag;
        let size = match ty {
            1 | 2 | 6 | 7 => 1,
            3 | 8 => 2,
            4 | 9 | 11 => 4,
            5 | 10 | 12 => 8,
            _ => return Err(bad("unknown tag type")),
        } * count as usize;
        let val = if size <= 4 {
            b[e + 8..e + 8 + size].to_vec()
        } else {
            let off = u32_at(e + 8) as usize;
            if off + size > b.len() {
                return Err(bad("tag value outside the file"));
            }
            b[off..off + size].to_vec()
        };
        tags.push((tag, ty, count, val));
    }
    // Strips inside the file.
    let longs = |t: u16| -> Vec<u32> {
        tags.iter().find(|e| e.0 == t).map(|e| if e.1 == 4 { e.3.chunks_exact(4).map(|c| u32::from_le_bytes(c.try_into().unwrap())).collect() } else { e.3.chunks_exact(2).map(|c| u16::from_le_bytes(c.try_into().unwrap()) as u32).collect() }).unwrap_or_default()
    };
    let (offs, counts) = (longs(273), longs(279));
    if offs.len() != counts.len() || offs.iter().zip(&counts).any(|(o, c)| *o as usize + *c as usize > b.len()) {
        return Err(bad("strips outside the file"));
    }
    Ok(tags)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dng_structure_is_valid() {
        let dir = std::env::temp_dir().join(format!("lumen-dng-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let out = dir.join("t.dng");
        let (w, h) = (40u32, 30u32);
        let px: Vec<f32> = (0..w * h * 3).map(|i| (i % 97) as f32 / 96.0).collect();
        let o = ExportOptions { format: crate::Format::Dng, ..Default::default() };
        let info = lumen_raw::RawInfo { make: "Sony".into(), model: "ILCE-7M4".into(), lens: String::new(), iso: 100.0, shutter: 0.01, aperture: 4.0, focal_len: 35.0, timestamp: 0, width: w, height: h, raw_width: w, raw_height: h, flip: 0, camera_wb: [0.0; 4], daylight_wb: [0.0; 4], duration: 0.0, crop_factor: 1.0 };
        let meta = lumen_raw::RawMeta { artist: String::new(), datetime: String::new(), gps: None };
        write_edited(&out, w, h, &px, &o, metadata(&o, &info, &meta, w, h)).unwrap();
        let tags = read_tags(&out).unwrap();
        let get = |t: u16| tags.iter().find(|e| e.0 == t).unwrap_or_else(|| panic!("missing tag {t}"));
        assert_eq!(get(262).3, 34892u16.to_le_bytes());
        assert_eq!(get(50706).3, vec![1, 4, 0, 0]);
        assert_eq!(get(277).3, 3u16.to_le_bytes());
        assert_eq!(get(259).3, 1u16.to_le_bytes());
        assert_eq!(get(50721).2, 9);
        assert!(tags.iter().all(|e| e.0 != 34675), "no ICC profile in a DNG");
        let size = std::fs::metadata(&out).unwrap().len();
        assert!(size >= (w * h * 6) as u64);
        // The colour matrix maps D65 white (XYZ) to the neutral (1, 1, 1).
        let cm = inv(&bt2020_to_xyz());
        let white = crate::export::mulv(&cm, crate::export::D65);
        assert!(white.iter().all(|v| (v - 1.0).abs() < 2e-3), "{white:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
