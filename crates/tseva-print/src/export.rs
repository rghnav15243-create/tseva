//! PDF and image-file export.

use crate::*;
use image::codecs::jpeg::{JpegEncoder, PixelDensity};
use image::{ExtendedColorType, ImageEncoder, RgbImage};
use std::io::{self, BufWriter, Write};

fn io_err(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, msg.to_string())
}

fn other(e: impl ToString) -> io::Error {
    io::Error::new(io::ErrorKind::Other, e.to_string())
}

fn jpeg_bytes(img: &RgbImage, quality: u8, dpi: Option<f32>) -> io::Result<Vec<u8>> {
    let mut out = Vec::with_capacity((img.width() as usize * img.height() as usize) / 6 + 1024);
    let mut enc = JpegEncoder::new_with_quality(&mut out, quality);
    if let Some(d) = dpi {
        enc.set_pixel_density(PixelDensity::dpi(d.round().clamp(1.0, 65535.0) as u16));
    }
    enc.encode(img.as_raw(), img.width(), img.height(), ExtendedColorType::Rgb8).map_err(other)?;
    Ok(out)
}

struct Counting<W: Write> {
    inner: W,
    pos: u64,
}

impl<W: Write> Write for Counting<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = self.inner.write(buf)?;
        self.pos += n as u64;
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

pub(crate) fn export_pdf(layout: &Layout, opts: &LayoutOptions, dpi: f32, art: &dyn ArtSource, path: &Path, progress: &(dyn Fn(usize, usize) + Sync)) -> io::Result<()> {
    let n = layout.sheets.len();
    if n == 0 {
        return Err(io_err("no sheets to export"));
    }
    let size = opts.paper.oriented();
    let (wpt, hpt) = (size.w as f64 * 72.0 / 25.4, size.h as f64 * 72.0 / 25.4);
    let mut w = Counting { inner: BufWriter::new(std::fs::File::create(path)?), pos: 0 };
    let mut offsets: Vec<u64> = Vec::with_capacity(2 + 3 * n);
    w.write_all(b"%PDF-1.4\n%\xE2\xE3\xCF\xD3\n")?;
    offsets.push(w.pos);
    w.write_all(b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n")?;
    offsets.push(w.pos);
    let kids: Vec<String> = (0..n).map(|i| format!("{} 0 R", 3 + 3 * i)).collect();
    write!(w, "2 0 obj\n<< /Type /Pages /Count {} /Kids [{}] >>\nendobj\n", n, kids.join(" "))?;
    for i in 0..n {
        let (page, content, image) = (3 + 3 * i, 4 + 3 * i, 5 + 3 * i);
        offsets.push(w.pos);
        write!(
            w,
            "{page} 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {wpt:.3} {hpt:.3}] /Resources << /XObject << /Im0 {image} 0 R >> >> /Contents {content} 0 R >>\nendobj\n"
        )?;
        let stream = format!("q {wpt:.3} 0 0 {hpt:.3} 0 0 cm /Im0 Do Q\n");
        offsets.push(w.pos);
        write!(w, "{content} 0 obj\n<< /Length {} >>\nstream\n{stream}endstream\nendobj\n", stream.len())?;
        let img = render_sheet(layout, i, opts, dpi, art);
        let jpg = jpeg_bytes(&img, 92, None)?;
        offsets.push(w.pos);
        write!(
            w,
            "{image} 0 obj\n<< /Type /XObject /Subtype /Image /Width {} /Height {} /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /DCTDecode /Length {} >>\nstream\n",
            img.width(),
            img.height(),
            jpg.len()
        )?;
        drop(img);
        w.write_all(&jpg)?;
        w.write_all(b"\nendstream\nendobj\n")?;
        progress(i + 1, n);
    }
    let xref = w.pos;
    write!(w, "xref\n0 {}\n0000000000 65535 f \n", offsets.len() + 1)?;
    for o in &offsets {
        write!(w, "{:010} 00000 n \n", o)?;
    }
    write!(w, "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{}\n%%EOF\n", offsets.len() + 1, xref)?;
    w.flush()
}

fn crc32(data: &[u8]) -> u32 {
    let mut table = [0u32; 256];
    for (i, t) in table.iter_mut().enumerate() {
        let mut c = i as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
        }
        *t = c;
    }
    let mut c = 0xFFFF_FFFFu32;
    for &b in data {
        c = table[((c ^ b as u32) & 0xFF) as usize] ^ (c >> 8);
    }
    !c
}

fn png_bytes(img: &RgbImage, dpi: f32) -> io::Result<Vec<u8>> {
    let mut raw = Vec::new();
    image::codecs::png::PngEncoder::new_with_quality(&mut raw, image::codecs::png::CompressionType::Fast, image::codecs::png::FilterType::Sub)
        .write_image(img.as_raw(), img.width(), img.height(), ExtendedColorType::Rgb8)
        .map_err(other)?;
    if raw.len() < 33 {
        return Err(io_err("unexpected PNG data"));
    }
    // pHYs chunk (pixels per metre) right after IHDR (8 byte signature + 25 byte chunk).
    let ppm = (dpi as f64 / 0.0254).round() as u32;
    let mut body = Vec::with_capacity(13);
    body.extend_from_slice(b"pHYs");
    body.extend_from_slice(&ppm.to_be_bytes());
    body.extend_from_slice(&ppm.to_be_bytes());
    body.push(1);
    let mut chunk = Vec::with_capacity(21);
    chunk.extend_from_slice(&9u32.to_be_bytes());
    chunk.extend_from_slice(&body);
    chunk.extend_from_slice(&crc32(&body).to_be_bytes());
    raw.splice(33..33, chunk);
    Ok(raw)
}

/// Uncompressed baseline RGB TIFF with resolution tags (per inch).
fn write_tiff<W: Write>(mut w: W, img: &RgbImage, dpi: f32) -> io::Result<()> {
    let data = img.as_raw();
    let pad = data.len() % 2;
    let off_bits = 8 + data.len() as u32 + pad as u32;
    let off_xres = off_bits + 6;
    let off_yres = off_xres + 8;
    let off_ifd = off_yres + 8;
    let den = 100u32;
    let num = (dpi as f64 * den as f64).round() as u32;
    w.write_all(b"II\x2A\x00")?;
    w.write_all(&off_ifd.to_le_bytes())?;
    w.write_all(data)?;
    if pad == 1 {
        w.write_all(&[0])?;
    }
    for v in [8u16, 8, 8] {
        w.write_all(&v.to_le_bytes())?;
    }
    for _ in 0..2 {
        w.write_all(&num.to_le_bytes())?;
        w.write_all(&den.to_le_bytes())?;
    }
    // (tag, type, count, value); type 3 = SHORT, 4 = LONG, 5 = RATIONAL.
    let short = |v: u32| v;
    let entries: [(u16, u16, u32, u32); 13] = [
        (256, 4, 1, img.width()),
        (257, 4, 1, img.height()),
        (258, 3, 3, off_bits),
        (259, 3, 1, short(1)),
        (262, 3, 1, short(2)),
        (273, 4, 1, 8),
        (277, 3, 1, short(3)),
        (278, 4, 1, img.height()),
        (279, 4, 1, data.len() as u32),
        (282, 5, 1, off_xres),
        (283, 5, 1, off_yres),
        (284, 3, 1, short(1)),
        (296, 3, 1, short(2)),
    ];
    w.write_all(&(entries.len() as u16).to_le_bytes())?;
    for (tag, ty, count, val) in entries {
        w.write_all(&tag.to_le_bytes())?;
        w.write_all(&ty.to_le_bytes())?;
        w.write_all(&count.to_le_bytes())?;
        w.write_all(&val.to_le_bytes())?;
    }
    w.write_all(&0u32.to_le_bytes())?;
    Ok(())
}

pub(crate) fn export_sheets(layout: &Layout, opts: &LayoutOptions, dpi: f32, art: &dyn ArtSource, dir: &Path, stem: &str, format: SheetFormat, progress: &(dyn Fn(usize, usize) + Sync)) -> io::Result<Vec<PathBuf>> {
    std::fs::create_dir_all(dir)?;
    let n = layout.sheets.len();
    let ext = match format {
        SheetFormat::Jpeg => "jpg",
        SheetFormat::Png => "png",
        SheetFormat::Tiff => "tif",
    };
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let img = render_sheet(layout, i, opts, dpi, art);
        let path = dir.join(format!("{} sheet {:02}.{}", stem, i + 1, ext));
        match format {
            SheetFormat::Jpeg => std::fs::write(&path, jpeg_bytes(&img, 95, Some(dpi))?)?,
            SheetFormat::Png => std::fs::write(&path, png_bytes(&img, dpi)?)?,
            SheetFormat::Tiff => {
                let mut f = BufWriter::new(std::fs::File::create(&path)?);
                write_tiff(&mut f, &img, dpi)?;
                f.flush()?;
            }
        }
        out.push(path);
        progress(i + 1, n);
    }
    Ok(out)
}
