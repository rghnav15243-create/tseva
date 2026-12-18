//! The newer export formats: AVIF, JPEG XL and JPEG with an HDR gain map (Ultra HDR).
//!
//! * AVIF: rav1e (pure Rust, BSD-2; built without its assembly so no NASM is needed) and
//!   avif-serialize for the container. 8 or 10 bits, 4:4:4, full range. SDR in sRGB or
//!   Display P3 (signalled with CICP; AVIF readers don't all honour ICC profiles, so Adobe
//!   RGB and ProPhoto exports are written as Display P3). HDR: BT.2020 with PQ or HLG, 10-bit.
//! * JPEG XL: jixel (pure Rust, BSD-3 / Apache-2.0). libjxl through jpegxl-rs needs CMake
//!   and a C++ build, which this toolchain lacks. Lossy (quality → Butteraugli distance) or
//!   lossless, 8 or 16 bits, any of the export colour spaces (sRGB / P3 as enums, Adobe RGB
//!   and ProPhoto as ICC); HDR as 16-bit BT.2020 PQ or HLG.
//! * Ultra HDR JPEG: an SDR JPEG (the SDR rendition) plus a gain-map JPEG, joined with MPF and
//!   described by Adobe's hdrgm XMP (Ultra HDR v1), which Android, Chrome, Lightroom and
//!   Camera Raw read. The ISO 21496-1 binary metadata is not written.

use crate::export::{convert_from_srgb, exif_block, io_err, srgb_decode, write_atomic, ColorSpace, ExportOptions, HdrOut, Ifds};
use crate::hdr::encode_bt2100;
use crate::Error;
use rayon::prelude::*;
use std::path::Path;

// ---------- AVIF ----------

/// rav1e's quantizer for a 1..100 quality (the same mapping as ravif / cavif).
fn quantizer(quality: u8) -> usize {
    let q = quality.clamp(1, 100) as f32 / 100.0;
    let x = if q >= 0.82 { (1.0 - q) * 2.6 } else if q > 0.25 { 1.0 - 0.125 - q * 0.5 } else { 1.0 - q };
    (x * 255.0).round() as usize
}

/// RGB (0..1, w × h × 3) → full-range Y, Cb, Cr planes with luma weights (kr, kb), `bits` deep.
fn ycbcr(px: &[f32], kr: f32, kb: f32, bits: u32) -> [Vec<u16>; 3] {
    let max = ((1u32 << bits) - 1) as f32;
    let kg = 1.0 - kr - kb;
    let n = px.len() / 3;
    let mut planes = [vec![0u16; n], vec![0u16; n], vec![0u16; n]];
    let [yp, cbp, crp] = &mut planes;
    yp.par_iter_mut().zip(cbp.par_iter_mut()).zip(crp.par_iter_mut()).zip(px.par_chunks(3)).for_each(|(((y, cb), cr), p)| {
        let (r, g, b) = (p[0].clamp(0.0, 1.0), p[1].clamp(0.0, 1.0), p[2].clamp(0.0, 1.0));
        let l = kr * r + kg * g + kb * b;
        let u = (b - l) / (2.0 * (1.0 - kb)) + 0.5;
        let v = (r - l) / (2.0 * (1.0 - kr)) + 0.5;
        *y = (l * max + 0.5) as u16;
        *cb = (u.clamp(0.0, 1.0) * max + 0.5) as u16;
        *cr = (v.clamp(0.0, 1.0) * max + 0.5) as u16;
    });
    planes
}

fn encode_av1<P: rav1e::Pixel>(cfg: rav1e::prelude::EncoderConfig, planes: &[Vec<u16>; 3], w: usize) -> Result<Vec<u8>, Error> {
    use rav1e::prelude::*;
    let threads = rayon::current_num_threads();
    let mut ctx: Context<P> = Config::new().with_encoder_config(cfg).with_threads(threads).new_context().map_err(io_err)?;
    let mut frame = ctx.new_frame();
    let wide = std::mem::size_of::<P>() == 2;
    for (plane, data) in frame.planes.iter_mut().zip(planes) {
        if wide {
            let bytes: Vec<u8> = data.iter().flat_map(|v| v.to_le_bytes()).collect();
            plane.copy_from_raw_u8(&bytes, w * 2, 2);
        } else {
            let bytes: Vec<u8> = data.iter().map(|v| *v as u8).collect();
            plane.copy_from_raw_u8(&bytes, w, 1);
        }
    }
    ctx.send_frame(frame).map_err(io_err)?;
    ctx.flush();
    let mut out = Vec::new();
    loop {
        match ctx.receive_packet() {
            Ok(mut p) => out.append(&mut p.data),
            Err(EncoderStatus::Encoded) => continue,
            Err(EncoderStatus::LimitReached) => break,
            Err(e) => return Err(io_err(e)),
        }
    }
    Ok(out)
}

/// AVIF. `px`: SDR = sRGB display values; HDR (`hdr`) = sRGB-encoded extended values (above
/// 1 = brighter than SDR white).
pub(crate) fn write_avif(out: &Path, w: u32, h: u32, px: &[f32], hdr: bool, o: &ExportOptions, ifds: Ifds) -> Result<(), Error> {
    use avif_serialize::constants as c;
    use rav1e::prelude::{ChromaSampling, ColorDescription, ColorPrimaries, EncoderConfig, MatrixCoefficients, PixelRange, TransferCharacteristics};
    let mut v = px.to_vec();
    let (prim, trc, mc, kr, kb, aprim, atrc, amc) = if hdr {
        v.par_iter_mut().for_each(|x| *x = srgb_decode(*x));
        let hlg = o.hdr == HdrOut::Hlg;
        encode_bt2100(&mut v, hlg);
        let (t, at) = if hlg { (TransferCharacteristics::HLG, c::TransferCharacteristics::Hlg) } else { (TransferCharacteristics::SMPTE2084, c::TransferCharacteristics::Smpte2084) };
        (ColorPrimaries::BT2020, t, MatrixCoefficients::BT2020NCL, 0.2627, 0.0593, c::ColorPrimaries::Bt2020, at, c::MatrixCoefficients::Bt2020Ncl)
    } else if o.color == ColorSpace::Srgb {
        (ColorPrimaries::BT709, TransferCharacteristics::SRGB, MatrixCoefficients::BT709, 0.2126, 0.0722, c::ColorPrimaries::Bt709, c::TransferCharacteristics::Srgb, c::MatrixCoefficients::Bt709)
    } else {
        convert_from_srgb(&mut v, ColorSpace::DisplayP3);
        (ColorPrimaries::SMPTE432, TransferCharacteristics::SRGB, MatrixCoefficients::BT709, 0.2126, 0.0722, c::ColorPrimaries::DisplayP3, c::TransferCharacteristics::Srgb, c::MatrixCoefficients::Bt709)
    };
    let bits = if hdr || o.bits16 { 10 } else { 8 };
    let planes = ycbcr(&v, kr, kb, bits);
    drop(v);
    let q = quantizer(o.quality);
    // Speed 7: about 2-4× faster than the default 6 for a small size cost on photos.
    let mut cfg = EncoderConfig::with_speed_preset(7);
    cfg.width = w as usize;
    cfg.height = h as usize;
    cfg.bit_depth = bits as usize;
    cfg.chroma_sampling = ChromaSampling::Cs444;
    cfg.pixel_range = PixelRange::Full;
    cfg.color_description = Some(ColorDescription { color_primaries: prim, transfer_characteristics: trc, matrix_coefficients: mc });
    cfg.still_picture = true;
    cfg.quantizer = q;
    cfg.min_quantizer = q as u8;
    cfg.tune = rav1e::prelude::Tune::Psychovisual;
    let tiles = (w as usize * h as usize / (128 * 128)).clamp(1, rayon::current_num_threads());
    cfg.tiles = tiles;
    let av1 = if bits == 8 { encode_av1::<u8>(cfg, &planes, w as usize)? } else { encode_av1::<u16>(cfg, &planes, w as usize)? };
    let mut a = avif_serialize::Aviffy::new();
    a.set_color_primaries(aprim).set_transfer_characteristics(atrc).set_matrix_coefficients(amc).set_full_color_range(true);
    a.set_exif(exif_block(ifds));
    let file = a.to_vec(&av1, None, w, h, bits as u8);
    write_atomic(out, &file)
}

// ---------- JPEG XL ----------

/// JPEG XL. `px` as for [`write_avif`]; SDR values are already in `o.color` (with `icc`).
#[allow(clippy::too_many_arguments)]
pub(crate) fn write_jxl(out: &Path, w: u32, h: u32, px: &[f32], hdr: bool, o: &ExportOptions, icc: &[u8], ifds: Ifds, xmp: Option<&str>) -> Result<(), Error> {
    use jixel::{distance_from_quality, ColorEncoding, EncodeConfig};
    let mut cfg = EncodeConfig::default();
    cfg.distance = distance_from_quality(o.quality as f32);
    cfg.lossless = o.lossless;
    cfg.exif = Some(exif_block(ifds));
    cfg.xmp = xmp.map(|x| x.as_bytes().to_vec());
    let (w, h) = (w as usize, h as usize);
    let jerr = |e: jixel::EncodeError| io_err(format!("JPEG XL: {e:?}"));
    let bytes = if hdr {
        let mut v: Vec<f32> = px.par_iter().map(|x| srgb_decode(*x)).collect();
        let hlg = o.hdr == HdrOut::Hlg;
        encode_bt2100(&mut v, hlg);
        cfg.color_encoding = if hlg { ColorEncoding::bt2020_hlg() } else { ColorEncoding::bt2020_pq() };
        cfg.intensity_target = Some(if hlg { 1000.0 } else { 10000.0 });
        let q: Vec<u16> = v.par_iter().map(|x| (x.clamp(0.0, 1.0) * 65535.0 + 0.5) as u16).collect();
        jixel::encode_image_16bit(&q, w, h, &cfg).map_err(jerr)?
    } else {
        match o.color {
            ColorSpace::Srgb => cfg.color_encoding = ColorEncoding::srgb(),
            ColorSpace::DisplayP3 => cfg.color_encoding = ColorEncoding::display_p3(),
            _ => cfg.icc_profile = Some(icc.to_vec()),
        }
        if o.bits16 {
            let q: Vec<u16> = px.par_iter().map(|x| (x.clamp(0.0, 1.0) * 65535.0 + 0.5) as u16).collect();
            jixel::encode_image_16bit(&q, w, h, &cfg).map_err(jerr)?
        } else {
            let q: Vec<u8> = px.par_iter().map(|x| (x.clamp(0.0, 1.0) * 255.0 + 0.5) as u8).collect();
            jixel::encode_image(&q, w, h, &cfg).map_err(jerr)?
        }
    };
    write_atomic(out, &bytes)
}

// ---------- JPEG with a gain map (Ultra HDR) ----------

const GM_OFFSET: f32 = 1.0 / 64.0;

/// The gain map: log2 of HDR ÷ SDR luminance per block of `scale` × `scale` pixels, as 8-bit
/// grey over [min, max]. Returns (map, map width, map height, min, max) (log2 units).
fn gain_map(sdr: &[f32], hdr: &[f32], w: usize, h: usize, scale: usize) -> (Vec<u8>, usize, usize, f32, f32) {
    let (gw, gh) = (w.div_ceil(scale), h.div_ceil(scale));
    let lum = |p: &[f32]| 0.2126 * srgb_decode(p[0]) + 0.7152 * srgb_decode(p[1]) + 0.0722 * srgb_decode(p[2]);
    let logs: Vec<f32> = (0..gw * gh)
        .into_par_iter()
        .map(|i| {
            let (bx, by) = (i % gw, i / gw);
            let (mut ys, mut yh, mut n) = (0f32, 0f32, 0f32);
            for y in by * scale..((by + 1) * scale).min(h) {
                for x in bx * scale..((bx + 1) * scale).min(w) {
                    let k = (y * w + x) * 3;
                    ys += lum(&sdr[k..k + 3]).max(0.0);
                    yh += lum(&hdr[k..k + 3]).max(0.0);
                    n += 1.0;
                }
            }
            ((yh / n + GM_OFFSET) / (ys / n + GM_OFFSET)).log2()
        })
        .collect();
    let min = logs.iter().copied().fold(0f32, f32::min);
    let max = logs.iter().copied().fold(0f32, f32::max).max(min + 0.01);
    let map = logs.iter().map(|v| (((v - min) / (max - min)).clamp(0.0, 1.0) * 255.0 + 0.5) as u8).collect();
    (map, gw, gh, min, max)
}

fn xmp_segment(xml: &str) -> Vec<u8> {
    let mut seg = b"http://ns.adobe.com/xap/1.0/\0".to_vec();
    seg.extend_from_slice(xml.as_bytes());
    seg
}

/// The MPF segment (APP2) listing the primary image and the gain map; sizes and offset
/// are filled in once the files are made.
fn mpf_segment(primary_len: u32, gm_len: u32, gm_offset: u32) -> Vec<u8> {
    let mut b = b"MPF\0".to_vec();
    b.extend_from_slice(b"MM\0\x2A");
    b.extend_from_slice(&8u32.to_be_bytes());
    b.extend_from_slice(&3u16.to_be_bytes());
    // MPFVersion, NumberOfImages, MPEntry (offset 50 from the TIFF header).
    b.extend_from_slice(&[0xB0, 0x00, 0, 7, 0, 0, 0, 4]);
    b.extend_from_slice(b"0100");
    b.extend_from_slice(&[0xB0, 0x01, 0, 4, 0, 0, 0, 1]);
    b.extend_from_slice(&2u32.to_be_bytes());
    b.extend_from_slice(&[0xB0, 0x02, 0, 7, 0, 0, 0, 32]);
    b.extend_from_slice(&50u32.to_be_bytes());
    b.extend_from_slice(&0u32.to_be_bytes());
    for (attr, len, off) in [(0x0003_0000u32, primary_len, 0u32), (0, gm_len, gm_offset)] {
        b.extend_from_slice(&attr.to_be_bytes());
        b.extend_from_slice(&len.to_be_bytes());
        b.extend_from_slice(&off.to_be_bytes());
        b.extend_from_slice(&[0, 0, 0, 0]);
    }
    debug_assert_eq!(b.len(), 4 + 50 + 32);
    b
}

/// JPEG with a gain map: `sdr` = the SDR rendition, `hdr` = the HDR rendition (both
/// sRGB-encoded, `hdr` extended above 1), w × h × 3.
#[allow(clippy::too_many_arguments)]
pub(crate) fn write_ultra_hdr(out: &Path, w: u32, h: u32, sdr: &[f32], hdr: &[f32], o: &ExportOptions, icc: &[u8], ifds: Ifds, xmp: Option<&str>) -> Result<(), Error> {
    let (w16, h16) = (u16::try_from(w).map_err(|_| io_err("image too wide for JPEG"))?, u16::try_from(h).map_err(|_| io_err("image too tall for JPEG"))?);
    let scale = if w.max(h) >= 1024 { 4 } else { 1 };
    let (map, gw, gh, min, max) = gain_map(sdr, hdr, w as usize, h as usize, scale);
    // Gain map JPEG with its hdrgm metadata.
    let gm_xmp = format!(
        "<x:xmpmeta xmlns:x=\"adobe:ns:meta/\" x:xmptk=\"Lumen\"><rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\"><rdf:Description rdf:about=\"\" xmlns:hdrgm=\"http://ns.adobe.com/hdr-gain-map/1.0/\" hdrgm:Version=\"1.0\" hdrgm:GainMapMin=\"{min:.6}\" hdrgm:GainMapMax=\"{max:.6}\" hdrgm:Gamma=\"1.0\" hdrgm:OffsetSDR=\"{GM_OFFSET:.6}\" hdrgm:OffsetHDR=\"{GM_OFFSET:.6}\" hdrgm:HDRCapacityMin=\"0.0\" hdrgm:HDRCapacityMax=\"{:.6}\" hdrgm:BaseRenditionIsHDR=\"False\"/></rdf:RDF></x:xmpmeta>",
        max.max(0.01)
    );
    let mut gm = Vec::new();
    {
        let mut enc = jpeg_encoder::Encoder::new(&mut gm, 90);
        enc.add_app_segment(1, xmp_segment(&gm_xmp)).map_err(io_err)?;
        enc.encode(&map, gw as u16, gh as u16, jpeg_encoder::ColorType::Luma).map_err(io_err)?;
    }
    // Primary: the SDR rendition, with the container directory in its XMP (merged with the
    // export's own XMP, if any) and an MPF segment pointing at the gain map.
    let extra = xmp.and_then(|x| {
        let a = x.find("<rdf:Description")?;
        let b = x.rfind("</rdf:Description>")? + "</rdf:Description>".len();
        Some(x[a..b].to_string())
    });
    let primary_xmp = format!(
        "<?xpacket begin=\"\u{feff}\" id=\"W5M0MpCehiHzreSzNTczkc9d\"?><x:xmpmeta xmlns:x=\"adobe:ns:meta/\" x:xmptk=\"Lumen\"><rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\"><rdf:Description rdf:about=\"\" xmlns:Container=\"http://ns.google.com/photos/1.0/container/\" xmlns:Item=\"http://ns.google.com/photos/1.0/container/item/\" xmlns:hdrgm=\"http://ns.adobe.com/hdr-gain-map/1.0/\" hdrgm:Version=\"1.0\"><Container:Directory><rdf:Seq><rdf:li rdf:parseType=\"Resource\"><Container:Item Item:Semantic=\"Primary\" Item:Mime=\"image/jpeg\"/></rdf:li><rdf:li rdf:parseType=\"Resource\"><Container:Item Item:Semantic=\"GainMap\" Item:Mime=\"image/jpeg\" Item:Length=\"{}\"/></rdf:li></rdf:Seq></Container:Directory></rdf:Description>{}</rdf:RDF></x:xmpmeta><?xpacket end=\"w\"?>",
        gm.len(),
        extra.unwrap_or_default()
    );
    let rgb: Vec<u8> = sdr.par_iter().map(|v| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8).collect();
    let mut primary = Vec::with_capacity(rgb.len() / 6);
    {
        let q = o.quality.clamp(1, 100);
        let mut enc = jpeg_encoder::Encoder::new(&mut primary, q);
        enc.set_sampling_factor(if q >= 90 { jpeg_encoder::SamplingFactor::F_1_1 } else { jpeg_encoder::SamplingFactor::F_2_2 });
        enc.set_density(jpeg_encoder::PixelDensity::dpi(o.ppi.clamp(1, 65535) as u16));
        enc.add_exif_metadata(&exif_block(ifds)).map_err(io_err)?;
        enc.add_app_segment(1, xmp_segment(&primary_xmp)).map_err(io_err)?;
        enc.add_app_segment(2, mpf_segment(0, 0, 0)).map_err(io_err)?;
        enc.add_icc_profile(icc).map_err(io_err)?;
        enc.encode(&rgb, w16, h16, jpeg_encoder::ColorType::Rgb).map_err(io_err)?;
    }
    let at = primary.windows(8).position(|s| s == b"MPF\0MM\0\x2A").ok_or_else(|| io_err("MPF segment missing"))?;
    let tiff = at + 4;
    let seg = mpf_segment(primary.len() as u32, gm.len() as u32, (primary.len() - tiff) as u32);
    primary[at..at + seg.len()].copy_from_slice(&seg);
    primary.extend_from_slice(&gm);
    write_atomic(out, &primary)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::export::metadata;

    fn info() -> (lumen_raw::RawInfo, lumen_raw::RawMeta) {
        (
            lumen_raw::RawInfo { make: "Canon".into(), model: "EOS R10".into(), lens: String::new(), iso: 100.0, shutter: 0.01, aperture: 4.0, focal_len: 35.0, timestamp: 0, width: 1, height: 1, raw_width: 1, raw_height: 1, flip: 0, camera_wb: [0.0; 4], daylight_wb: [0.0; 4], duration: 0.0, crop_factor: 1.0 },
            lumen_raw::RawMeta { artist: String::new(), datetime: String::new(), gps: None },
        )
    }

    fn gradient(w: usize, h: usize, peak: f32) -> Vec<f32> {
        (0..w * h).flat_map(|i| {
            let (x, y) = ((i % w) as f32 / w as f32, (i / w) as f32 / h as f32);
            [x * peak, y * peak, (x + y) * 0.5 * peak]
        }).collect()
    }

    #[test]
    fn formats_write_valid_files() {
        let dir = std::env::temp_dir().join(format!("lumen-formats-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (w, h) = (96u32, 64u32);
        let (inf, meta) = info();
        let enc = |v: Vec<f32>| -> Vec<f32> { v.iter().map(|x| crate::export::srgb_encode(*x)).collect() };
        let sdr = enc(gradient(w as usize, h as usize, 1.0));
        let hdr = enc(gradient(w as usize, h as usize, 2.0));
        for (name, hdr_on, mode, bits16) in [("a8.avif", false, HdrOut::Off, false), ("a10.avif", false, HdrOut::Off, true), ("pq.avif", true, HdrOut::Pq, false), ("hlg.avif", true, HdrOut::Hlg, false)] {
            let o = ExportOptions { hdr: mode, bits16, quality: 80, ..Default::default() };
            let out = dir.join(name);
            write_avif(&out, w, h, if hdr_on { &hdr } else { &sdr }, hdr_on, &o, metadata(&o, &inf, &meta, w, h)).unwrap();
            let b = std::fs::read(&out).unwrap();
            assert_eq!(&b[4..12], b"ftypavif", "{name}");
            assert!(b.windows(4).any(|s| s == b"av1C") && b.windows(4).any(|s| s == b"colr"), "{name}");
        }
        for (name, hdr_on, lossless, bits16) in [("l.jxl", false, false, false), ("ll.jxl", false, true, true), ("pq.jxl", true, false, false)] {
            let o = ExportOptions { hdr: if hdr_on { HdrOut::Pq } else { HdrOut::Off }, lossless, bits16, quality: 90, ..Default::default() };
            let out = dir.join(name);
            let icc = crate::export::icc_profile(ColorSpace::Srgb);
            write_jxl(&out, w, h, if hdr_on { &hdr } else { &sdr }, hdr_on, &o, &icc, metadata(&o, &inf, &meta, w, h), None).unwrap();
            let b = std::fs::read(&out).unwrap();
            assert!(b.starts_with(&[0xFF, 0x0A]) || b.starts_with(&[0, 0, 0, 0x0C, b'J', b'X', b'L', b' ']), "{name}: {:?}", &b[..12]);
        }
        let o = ExportOptions { hdr: HdrOut::Pq, ..Default::default() };
        let out = dir.join("u.jpg");
        let icc = crate::export::icc_profile(ColorSpace::Srgb);
        let hdr_enc = hdr.clone();
        write_ultra_hdr(&out, w, h, &sdr, &hdr_enc, &o, &icc, metadata(&o, &inf, &meta, w, h), Some("<x><rdf:Description rdf:about=\"\" xmp:Rating=\"3\"></rdf:Description></x>")).unwrap();
        let b = std::fs::read(&out).unwrap();
        // Two JPEGs: the MPF entry's offset (from the TIFF header) lands on the second SOI.
        let at = b.windows(8).position(|s| s == b"MPF\0MM\0\x2A").unwrap();
        let tiff = at + 4;
        let e2 = tiff + 50 + 16;
        let len2 = u32::from_be_bytes(b[e2 + 4..e2 + 8].try_into().unwrap()) as usize;
        let off2 = u32::from_be_bytes(b[e2 + 8..e2 + 12].try_into().unwrap()) as usize;
        assert_eq!(&b[tiff + off2..tiff + off2 + 2], &[0xFF, 0xD8]);
        assert_eq!(tiff + off2 + len2, b.len());
        let text = String::from_utf8_lossy(&b);
        assert!(text.contains("hdrgm:GainMapMax") && text.contains("Item:Semantic=\"GainMap\"") && text.contains("xmp:Rating"));
        // The gain map's max is about 1 stop (HDR = 2 × SDR).
        let (_, _, _, min, max) = gain_map(&sdr, &hdr_enc, w as usize, h as usize, 4);
        assert!(min.abs() < 0.05 && (max - 1.0).abs() < 0.1, "{min} {max}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
