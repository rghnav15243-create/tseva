//! Linear DNG files made by TSEVA (Photo Merge, flat-field correction).
//!
//! The pixels are demosaiced, white-balanced linear RGB with sRGB primaries, stored as
//! 16-bit floating point (so HDR merges keep every stop), in 256x256 tiles, Deflate
//! compressed with the floating-point predictor, as DNG 1.4 allows. `ColorMatrix1` is the
//! XYZ→linear sRGB matrix under D65 and `AsShotNeutral` is 1,1,1, so Adobe and darktable
//! read the colours correctly. A small JPEG preview sits in a SubIFD for thumbnails.
//!
//! TSEVA reads these files itself (LibRaw is built without Deflate), as floats, through the
//! same [`crate::RawFile`] API as any RAW.

use crate::{Error, RawInfo, RawMeta};
use rayon::prelude::*;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

const TILE: u32 = 256;
/// What `Software` starts with in every file written here.
pub const SOFTWARE: &str = "TSEVA";

/// What goes into the file besides the pixels (usually copied from the first source photo).
#[derive(Debug, Clone, Default)]
pub struct DngMeta {
    pub make: String,
    pub model: String,
    pub lens: String,
    pub iso: f32,
    pub shutter: f32,
    pub aperture: f32,
    pub focal_len: f32,
    /// Unix seconds.
    pub timestamp: i64,
    /// "YYYY:MM:DD HH:MM:SS".
    pub datetime: String,
    pub artist: String,
    pub camera_wb: [f32; 4],
    pub daylight_wb: [f32; 4],
    /// For example "TSEVA HDR Merge".
    pub software: String,
    /// The photos this was made from (file names), kept in the private data.
    pub sources: Vec<String>,
}

// ------------------------------------------------------------------ writing

struct Ifd {
    entries: Vec<(u16, u16, u32, Vec<u8>)>,
}

const BYTE: u16 = 1;
const ASCII: u16 = 2;
const SHORT: u16 = 3;
const LONG: u16 = 4;
const RATIONAL: u16 = 5;
const SRATIONAL: u16 = 10;

impl Ifd {
    fn new() -> Self {
        Self { entries: Vec::new() }
    }
    fn raw(&mut self, tag: u16, typ: u16, count: u32, bytes: Vec<u8>) {
        self.entries.push((tag, typ, count, bytes));
    }
    fn shorts(&mut self, tag: u16, v: &[u16]) {
        self.raw(tag, SHORT, v.len() as u32, v.iter().flat_map(|x| x.to_le_bytes()).collect());
    }
    fn longs(&mut self, tag: u16, v: &[u32]) {
        self.raw(tag, LONG, v.len() as u32, v.iter().flat_map(|x| x.to_le_bytes()).collect());
    }
    fn ascii(&mut self, tag: u16, s: &str) {
        if s.is_empty() {
            return;
        }
        let mut b: Vec<u8> = s.bytes().filter(|c| c.is_ascii() && *c != 0).collect();
        b.push(0);
        self.raw(tag, ASCII, b.len() as u32, b);
    }
    fn rationals(&mut self, tag: u16, v: &[f64]) {
        let b = v.iter().flat_map(|&x| {
            let d = 1_000_000u32;
            let n = (x.max(0.0) * d as f64).round().min(u32::MAX as f64) as u32;
            n.to_le_bytes().into_iter().chain(d.to_le_bytes())
        });
        self.raw(tag, RATIONAL, v.len() as u32, b.collect());
    }
    fn srationals(&mut self, tag: u16, v: &[f64]) {
        let b = v.iter().flat_map(|&x| {
            let d = 1_000_000i32;
            let n = (x * d as f64).round() as i32;
            n.to_le_bytes().into_iter().chain(d.to_le_bytes())
        });
        self.raw(tag, SRATIONAL, v.len() as u32, b.collect());
    }

    /// The IFD as bytes when placed at `at` (values over 4 bytes follow the entry table).
    fn bytes(mut self, at: u32) -> Vec<u8> {
        self.entries.sort_by_key(|e| e.0);
        let n = self.entries.len();
        let table = 2 + n * 12 + 4;
        let mut extra: Vec<u8> = Vec::new();
        let mut out = Vec::with_capacity(table);
        out.extend_from_slice(&(n as u16).to_le_bytes());
        for (tag, typ, count, val) in &self.entries {
            out.extend_from_slice(&tag.to_le_bytes());
            out.extend_from_slice(&typ.to_le_bytes());
            out.extend_from_slice(&count.to_le_bytes());
            if val.len() <= 4 {
                let mut v = val.clone();
                v.resize(4, 0);
                out.extend_from_slice(&v);
            } else {
                let off = at + table as u32 + extra.len() as u32;
                out.extend_from_slice(&off.to_le_bytes());
                extra.extend_from_slice(val);
                if extra.len() % 2 == 1 {
                    extra.push(0);
                }
            }
        }
        out.extend_from_slice(&0u32.to_le_bytes()); // no next IFD
        out.extend_from_slice(&extra);
        out
    }
}

/// TIFF Technical Note 3 floating-point predictor on one row of `wc` samples of `bps`
/// bytes each (little-endian in `row`), as libtiff does it: bytes split into planes, most
/// significant first, then each byte minus the one `stride` before it.
fn fp_encode(row: &mut [u8], bps: usize, stride: usize) {
    let wc = row.len() / bps;
    let tmp = row.to_vec();
    for i in 0..wc {
        for b in 0..bps {
            row[(bps - b - 1) * wc + i] = tmp[bps * i + b];
        }
    }
    for i in (stride..row.len()).rev() {
        row[i] = row[i].wrapping_sub(row[i - stride]);
    }
}

fn fp_decode(row: &mut [u8], bps: usize, stride: usize) {
    for i in stride..row.len() {
        row[i] = row[i].wrapping_add(row[i - stride]);
    }
    let wc = row.len() / bps;
    let tmp = row.to_vec();
    for i in 0..wc {
        for b in 0..bps {
            row[bps * i + b] = tmp[(bps - b - 1) * wc + i];
        }
    }
}

/// XYZ (D65) → linear sRGB.
const XYZ_TO_SRGB: [f64; 9] = [3.2404542, -1.5371385, -0.4985314, -0.9692660, 1.8760108, 0.0415560, 0.0556434, -0.2040259, 1.0572252];

/// Writes a linear DNG: `rgb` is `w*h*3` linear sRGB floats (1.0 = white; more is fine).
/// `preview` is a JPEG (bytes, width, height) shown as the thumbnail.
pub fn write_linear_dng(path: &Path, w: u32, h: u32, rgb: &[f32], meta: &DngMeta, preview: Option<(&[u8], u32, u32)>) -> std::io::Result<()> {
    assert_eq!(rgb.len(), (w * h * 3) as usize);
    let (tx, ty) = (w.div_ceil(TILE), h.div_ceil(TILE));
    // Each tile: 16-bit floats, predictor, Deflate; in parallel.
    let tiles: Vec<Vec<u8>> = (0..tx * ty)
        .into_par_iter()
        .map(|t| {
            let (x0, y0) = ((t % tx) * TILE, (t / tx) * TILE);
            let row_bytes = (TILE * 3 * 2) as usize;
            let mut buf = vec![0u8; row_bytes * TILE as usize];
            for r in 0..TILE {
                let y = (y0 + r).min(h - 1) as usize;
                let row = &mut buf[r as usize * row_bytes..(r as usize + 1) * row_bytes];
                for c in 0..TILE {
                    let x = (x0 + c).min(w - 1) as usize;
                    for k in 0..3 {
                        let v = rgb[(y * w as usize + x) * 3 + k];
                        let v = if v.is_finite() { v.clamp(0.0, 65000.0) } else { 0.0 };
                        let b = half::f16::from_f32(v).to_le_bytes();
                        let i = (c as usize * 3 + k) * 2;
                        row[i] = b[0];
                        row[i + 1] = b[1];
                    }
                }
                fp_encode(row, 2, 3);
            }
            let mut z = flate2::write::ZlibEncoder::new(Vec::with_capacity(buf.len() / 2), flate2::Compression::new(4));
            z.write_all(&buf).expect("in-memory write");
            z.finish().expect("in-memory write")
        })
        .collect();

    let tmp = path.with_extension("dng.part");
    let mut f = std::io::BufWriter::with_capacity(1 << 20, std::fs::File::create(&tmp)?);
    f.write_all(b"II*\0")?;
    f.write_all(&0u32.to_le_bytes())?; // IFD0 offset, filled in below
    let mut pos: u64 = 8;
    let mut offsets = Vec::with_capacity(tiles.len());
    for t in &tiles {
        offsets.push(pos as u32);
        f.write_all(t)?;
        pos += t.len() as u64;
        if pos % 2 == 1 {
            f.write_all(&[0])?;
            pos += 1;
        }
    }
    let counts: Vec<u32> = tiles.iter().map(|t| t.len() as u32).collect();
    drop(tiles);
    if pos > u32::MAX as u64 - (64 << 20) {
        return Err(std::io::Error::other("the merged photo is too large for a DNG file (over 4 GB)"));
    }
    let mut preview_at = None;
    if let Some((jpg, _, _)) = preview {
        preview_at = Some(pos as u32);
        f.write_all(jpg)?;
        pos += jpg.len() as u64;
        if pos % 2 == 1 {
            f.write_all(&[0])?;
            pos += 1;
        }
    }

    // Exif IFD.
    let mut exif = Ifd::new();
    if meta.shutter > 0.0 {
        exif.rationals(33434, &[meta.shutter as f64]);
    }
    if meta.aperture > 0.0 {
        exif.rationals(33437, &[meta.aperture as f64]);
    }
    if meta.iso > 0.0 {
        exif.shorts(34855, &[meta.iso.min(65535.0) as u16]);
    }
    exif.ascii(36867, &meta.datetime);
    if meta.focal_len > 0.0 {
        exif.rationals(37386, &[meta.focal_len as f64]);
    }
    exif.ascii(42036, &meta.lens);
    if exif.entries.is_empty() {
        exif.shorts(34855, &[0]);
    }
    let exif_at = pos as u32;
    let exif_bytes = exif.bytes(exif_at);
    f.write_all(&exif_bytes)?;
    pos += exif_bytes.len() as u64;

    let mut sub_at = None;
    if let (Some(at), Some((jpg, pw, ph))) = (preview_at, preview) {
        let mut sub = Ifd::new();
        sub.longs(254, &[1]);
        sub.longs(256, &[pw]);
        sub.longs(257, &[ph]);
        sub.shorts(258, &[8, 8, 8]);
        sub.shorts(259, &[7]);
        sub.shorts(262, &[6]);
        sub.longs(273, &[at]);
        sub.shorts(277, &[3]);
        sub.longs(278, &[ph]);
        sub.longs(279, &[jpg.len() as u32]);
        sub.shorts(284, &[1]);
        let at = pos as u32;
        let b = sub.bytes(at);
        f.write_all(&b)?;
        pos += b.len() as u64;
        sub_at = Some(at);
    }

    let mut ifd = Ifd::new();
    ifd.longs(254, &[0]);
    ifd.longs(256, &[w]);
    ifd.longs(257, &[h]);
    ifd.shorts(258, &[16, 16, 16]);
    ifd.shorts(259, &[8]);
    ifd.shorts(262, &[34892]);
    ifd.ascii(271, &meta.make);
    ifd.ascii(272, &meta.model);
    ifd.shorts(274, &[1]);
    ifd.shorts(277, &[3]);
    ifd.shorts(284, &[1]);
    let software = if meta.software.starts_with(SOFTWARE) { meta.software.clone() } else { format!("{SOFTWARE} {}", meta.software).trim().to_string() };
    ifd.ascii(305, &software);
    ifd.ascii(306, &meta.datetime);
    ifd.ascii(315, &meta.artist);
    ifd.shorts(317, &[3]);
    ifd.longs(322, &[TILE]);
    ifd.longs(323, &[TILE]);
    ifd.longs(324, &offsets);
    ifd.longs(325, &counts);
    if let Some(s) = sub_at {
        ifd.longs(330, &[s]);
    }
    ifd.shorts(339, &[3, 3, 3]);
    ifd.longs(34665, &[exif_at]);
    ifd.raw(50706, BYTE, 4, vec![1, 4, 0, 0]);
    ifd.raw(50707, BYTE, 4, vec![1, 4, 0, 0]);
    let unique = format!("{} {}", meta.make, meta.model).trim().to_string();
    ifd.ascii(50708, if unique.is_empty() { "TSEVA" } else { &unique });
    ifd.srationals(50721, &XYZ_TO_SRGB);
    ifd.rationals(50728, &[1.0, 1.0, 1.0]);
    ifd.srationals(50730, &[0.0]);
    let private = private_text(meta);
    ifd.raw(50740, BYTE, private.len() as u32, private);
    ifd.shorts(50778, &[21]);
    let ifd0_at = pos as u32;
    let b = ifd.bytes(ifd0_at);
    f.write_all(&b)?;
    f.seek(SeekFrom::Start(4))?;
    f.write_all(&ifd0_at.to_le_bytes())?;
    f.flush()?;
    drop(f);
    std::fs::rename(&tmp, path)
}

fn private_text(m: &DngMeta) -> Vec<u8> {
    let mut s = String::from("TSEVA\0");
    let wb = |v: [f32; 4]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>().join(",");
    s += &format!("timestamp={}\ncamera_wb={}\ndaylight_wb={}\n", m.timestamp, wb(m.camera_wb), wb(m.daylight_wb));
    for src in &m.sources {
        s += &format!("source={}\n", src.replace('\n', " "));
    }
    s.into_bytes()
}

// ------------------------------------------------------------------ reading

/// A TSEVA-made linear DNG, opened (only its tags are read until pixels are asked for).
pub(crate) struct LinearDng {
    path: PathBuf,
    pub info: RawInfo,
    pub meta: RawMeta,
    preview: Option<(u32, u32, u32, u32)>, // offset, length, width, height
    bps: u32,
    compression: u16,
    predictor: u16,
    tile_w: u32,
    tile_h: u32,
    tiles: Vec<(u32, u32)>,
    pub sources: Vec<String>,
}

struct Reader<'a> {
    b: &'a [u8],
}

impl Reader<'_> {
    fn u16(&self, at: usize) -> Option<u16> {
        Some(u16::from_le_bytes(self.b.get(at..at + 2)?.try_into().ok()?))
    }
    fn u32(&self, at: usize) -> Option<u32> {
        Some(u32::from_le_bytes(self.b.get(at..at + 4)?.try_into().ok()?))
    }
    /// Tag → (type, count, value bytes) of the IFD at `at`.
    fn ifd(&self, at: usize) -> Option<Vec<(u16, u16, u32, Vec<u8>)>> {
        let n = self.u16(at)? as usize;
        let mut out = Vec::with_capacity(n);
        for i in 0..n {
            let e = at + 2 + i * 12;
            let (tag, typ, count) = (self.u16(e)?, self.u16(e + 2)?, self.u32(e + 4)?);
            let size = match typ {
                1 | 2 | 6 | 7 => 1,
                3 | 8 => 2,
                4 | 9 | 11 | 13 => 4,
                5 | 10 | 12 => 8,
                _ => 1,
            } * count as usize;
            let val = if size <= 4 {
                self.b.get(e + 8..e + 8 + size)?.to_vec()
            } else {
                let off = self.u32(e + 8)? as usize;
                match self.b.get(off..off + size) {
                    Some(v) => v.to_vec(),
                    None => continue, // outside what was read
                }
            };
            out.push((tag, typ, count, val));
        }
        Some(out)
    }
}

type Entries = Vec<(u16, u16, u32, Vec<u8>)>;

fn find(e: &Entries, tag: u16) -> Option<&(u16, u16, u32, Vec<u8>)> {
    e.iter().find(|x| x.0 == tag)
}
fn ints(e: &Entries, tag: u16) -> Vec<u32> {
    let Some((_, typ, _, v)) = find(e, tag) else { return Vec::new() };
    match typ {
        3 => v.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]]) as u32).collect(),
        4 | 13 => v.chunks_exact(4).map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect(),
        1 => v.iter().map(|&c| c as u32).collect(),
        _ => Vec::new(),
    }
}
fn int(e: &Entries, tag: u16) -> Option<u32> {
    ints(e, tag).first().copied()
}
fn text(e: &Entries, tag: u16) -> String {
    find(e, tag).map(|x| String::from_utf8_lossy(&x.3).trim_end_matches('\0').trim().to_string()).unwrap_or_default()
}
fn rational(e: &Entries, tag: u16) -> f32 {
    let Some((_, typ, _, v)) = find(e, tag) else { return 0.0 };
    match (typ, v.get(..8)) {
        (5, Some(c)) => {
            let (n, d) = (u32::from_le_bytes([c[0], c[1], c[2], c[3]]), u32::from_le_bytes([c[4], c[5], c[6], c[7]]));
            if d == 0 { 0.0 } else { (n as f64 / d as f64) as f32 }
        }
        (3, _) | (4, _) => int(e, tag).unwrap_or(0) as f32,
        _ => 0.0,
    }
}

/// Opens `path` if it is a linear DNG written by TSEVA; `None` for any other file.
pub(crate) fn sniff(path: &Path) -> Option<LinearDng> {
    let mut f = std::fs::File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    let mut head = [0u8; 8];
    f.read_exact(&mut head).ok()?;
    if &head[..4] != b"II*\0" {
        return None;
    }
    let ifd0 = u32::from_le_bytes(head[4..8].try_into().ok()?) as u64;
    // TSEVA writes the IFDs at the end of the file: read from the first one to the end.
    if ifd0 < 8 || ifd0 >= len || len - ifd0 > (16 << 20) {
        return None;
    }
    let start = ifd0.saturating_sub(4 << 20).max(8);
    f.seek(SeekFrom::Start(start)).ok()?;
    let mut tail = vec![0u8; (len - start) as usize];
    f.read_exact(&mut tail).ok()?;
    // Offsets in the file are absolute: pad the front so indices match.
    let mut b = vec![0u8; start as usize];
    b.extend_from_slice(&tail);
    let r = Reader { b: &b };
    let e = r.ifd(ifd0 as usize)?;
    let sw = text(&e, 305);
    // Files merged before the rename say "Lumen".
    if !(sw.starts_with(SOFTWARE) || sw.starts_with("Lumen")) || int(&e, 262)? != 34892 || find(&e, 50706).is_none() {
        return None;
    }
    let (w, h) = (int(&e, 256)?, int(&e, 257)?);
    let bps = int(&e, 258)?;
    if int(&e, 277)? != 3 || int(&e, 339)? != 3 || !matches!(bps, 16 | 32) {
        return None;
    }
    let offs = ints(&e, 324);
    let counts = ints(&e, 325);
    let (tile_w, tile_h) = (int(&e, 322)?, int(&e, 323)?);
    if offs.len() != counts.len() || offs.len() as u32 != w.div_ceil(tile_w) * h.div_ceil(tile_h) {
        return None;
    }
    let preview = int(&e, 330).and_then(|at| {
        let s = r.ifd(at as usize)?;
        (int(&s, 259)? == 7).then_some(())?;
        Some((int(&s, 273)?, int(&s, 279)?, int(&s, 256)?, int(&s, 257)?))
    });
    let exif = int(&e, 34665).and_then(|at| r.ifd(at as usize)).unwrap_or_default();
    let mut info = RawInfo {
        make: text(&e, 271),
        model: text(&e, 272),
        lens: text(&exif, 42036),
        iso: rational(&exif, 34855),
        shutter: rational(&exif, 33434),
        aperture: rational(&exif, 33437),
        focal_len: rational(&exif, 37386),
        timestamp: 0,
        width: w,
        height: h,
        raw_width: w,
        raw_height: h,
        flip: 0,
        camera_wb: [0.0; 4],
        daylight_wb: [0.0; 4],
        duration: 0.0,
        crop_factor: 1.0,
    };
    info.crop_factor = crate::crop_factor_guess(&format!("{} {}", info.make, info.model));
    let mut sources = Vec::new();
    if let Some((_, _, _, p)) = find(&e, 50740) {
        let s = String::from_utf8_lossy(p);
        for line in s.split(['\n', '\0']) {
            let Some((k, v)) = line.split_once('=') else { continue };
            let wb = |v: &str| {
                let n: Vec<f32> = v.split(',').filter_map(|x| x.trim().parse().ok()).collect();
                let mut o = [0f32; 4];
                for (i, x) in n.into_iter().take(4).enumerate() {
                    o[i] = x;
                }
                o
            };
            match k {
                "timestamp" => info.timestamp = v.trim().parse().unwrap_or(0),
                "camera_wb" => info.camera_wb = wb(v),
                "daylight_wb" => info.daylight_wb = wb(v),
                "source" => sources.push(v.to_string()),
                _ => {}
            }
        }
    }
    let meta = RawMeta { artist: text(&e, 315), datetime: text(&exif, 36867), gps: None };
    Some(LinearDng {
        path: path.to_path_buf(),
        info,
        meta,
        preview,
        bps,
        compression: int(&e, 259).unwrap_or(1) as u16,
        predictor: int(&e, 317).unwrap_or(1) as u16,
        tile_w,
        tile_h,
        tiles: offs.into_iter().zip(counts).collect(),
        sources,
    })
}

impl LinearDng {
    pub fn preview_jpeg(&self) -> Result<Vec<u8>, Error> {
        let (off, len, _, _) = self.preview.ok_or_else(|| Error::Decode("no preview in this DNG".into()))?;
        let mut f = std::fs::File::open(&self.path)?;
        f.seek(SeekFrom::Start(off as u64))?;
        let mut v = vec![0u8; len as usize];
        f.read_exact(&mut v)?;
        Ok(v)
    }

    pub fn preview_size(&self) -> (u32, u32) {
        self.preview.map(|p| (p.2, p.3)).unwrap_or((self.info.width, self.info.height))
    }

    /// The pixels as linear floats (interleaved RGB); `half` = half size (2x2 average).
    pub fn linear(&self, half: bool) -> Result<(u32, u32, Vec<f32>), Error> {
        let bytes = std::fs::read(&self.path)?;
        let (w, h) = (self.info.width as usize, self.info.height as usize);
        let (tw, th) = (self.tile_w as usize, self.tile_h as usize);
        let tx = w.div_ceil(tw);
        let bps = self.bps as usize / 8;
        let row_bytes = tw * 3 * bps;
        // Decode tiles in parallel, then copy each tile's rows into place.
        let decoded: Vec<Result<Vec<f32>, Error>> = self
            .tiles
            .par_iter()
            .map(|&(off, len)| {
                let src = bytes.get(off as usize..off as usize + len as usize).ok_or_else(|| Error::Decode("DNG tile outside the file".into()))?;
                let mut buf = match self.compression {
                    1 => src.to_vec(),
                    8 | 32946 => {
                        let mut out = Vec::with_capacity(row_bytes * th);
                        flate2::read::ZlibDecoder::new(src).read_to_end(&mut out).map_err(|e| Error::Decode(format!("DNG tile: {e}")))?;
                        out
                    }
                    c => return Err(Error::Decode(format!("DNG compression {c} not supported"))),
                };
                if buf.len() < row_bytes * th {
                    return Err(Error::Decode("DNG tile too short".into()));
                }
                if self.predictor == 3 {
                    for row in buf.chunks_exact_mut(row_bytes).take(th) {
                        fp_decode(row, bps, 3);
                    }
                }
                Ok(match bps {
                    2 => buf[..row_bytes * th].chunks_exact(2).map(|c| half::f16::from_le_bytes([c[0], c[1]]).to_f32()).collect(),
                    _ => buf[..row_bytes * th].chunks_exact(4).map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect(),
                })
            })
            .collect();
        drop(bytes);
        let mut img = vec![0f32; w * h * 3];
        for (t, tile) in decoded.into_iter().enumerate() {
            let tile = tile?;
            let (x0, y0) = ((t % tx) * tw, (t / tx) * th);
            let cw = tw.min(w - x0);
            for r in 0..th.min(h.saturating_sub(y0)) {
                let dst = ((y0 + r) * w + x0) * 3;
                img[dst..dst + cw * 3].copy_from_slice(&tile[r * tw * 3..r * tw * 3 + cw * 3]);
            }
        }
        if !half {
            return Ok((w as u32, h as u32, img));
        }
        let (hw, hh) = (w / 2, h / 2);
        let mut out = vec![0f32; hw * hh * 3];
        out.par_chunks_mut(hw * 3).enumerate().for_each(|(y, row)| {
            for x in 0..hw {
                for k in 0..3 {
                    let a = |yy: usize, xx: usize| img[(yy * w + xx) * 3 + k];
                    row[x * 3 + k] = 0.25 * (a(2 * y, 2 * x) + a(2 * y, 2 * x + 1) + a(2 * y + 1, 2 * x) + a(2 * y + 1, 2 * x + 1));
                }
            }
        });
        Ok((hw as u32, hh as u32, out))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn predictor_round_trip() {
        let mut row: Vec<u8> = (0..600u32).map(|i| (i * 37 % 251) as u8).collect();
        let orig = row.clone();
        fp_encode(&mut row, 2, 3);
        assert_ne!(row, orig);
        fp_decode(&mut row, 2, 3);
        assert_eq!(row, orig);
    }

    #[test]
    fn dng_round_trip() {
        let (w, h) = (300u32, 270u32);
        let rgb: Vec<f32> = (0..w * h * 3).map(|i| ((i % 997) as f32 / 997.0) * 6.0).collect();
        let meta = DngMeta { make: "Sony".into(), model: "ILCE-7M4".into(), lens: "FE 24-70".into(), iso: 100.0, shutter: 0.01, aperture: 8.0, focal_len: 35.0, timestamp: 1_700_000_000, datetime: "2026:12:17 10:00:00".into(), camera_wb: [2.0, 1.0, 1.5, 0.0], daylight_wb: [2.2, 1.0, 1.4, 0.0], software: "TSEVA HDR Merge".into(), sources: vec!["a.arw".into()], ..Default::default() };
        let dir = std::env::temp_dir().join(format!("tseva-dng-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("t.dng");
        let jpg = [0xFFu8, 0xD8, 0xFF, 0xD9];
        write_linear_dng(&p, w, h, &rgb, &meta, Some((&jpg, 4, 3))).unwrap();
        let d = sniff(&p).expect("our own DNG");
        assert_eq!((d.info.width, d.info.height), (w, h));
        assert_eq!(d.info.model, "ILCE-7M4");
        assert_eq!(d.info.lens, "FE 24-70");
        assert_eq!(d.info.timestamp, 1_700_000_000);
        assert!((d.info.shutter - 0.01).abs() < 1e-6 && (d.info.aperture - 8.0).abs() < 1e-6);
        assert_eq!(d.info.camera_wb[0], 2.0);
        assert_eq!(d.sources, vec!["a.arw".to_string()]);
        assert_eq!(d.preview_jpeg().unwrap(), jpg);
        let (rw, rh, px) = d.linear(false).unwrap();
        assert_eq!((rw, rh), (w, h));
        for (a, b) in rgb.iter().zip(&px) {
            assert!((a - b).abs() <= a.abs() * 1e-3 + 1e-4, "{a} vs {b}");
        }
        let (hw, hh, _) = d.linear(true).unwrap();
        assert_eq!((hw, hh), (w / 2, h / 2));
        std::fs::remove_dir_all(&dir).ok();
    }
}
