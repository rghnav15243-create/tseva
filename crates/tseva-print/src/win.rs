//! Windows printing through GDI: exact 100 % placement relative to the physical paper corner.

use crate::*;
use image::RgbImage;
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Graphics::Printing::*;
use windows::Win32::Storage::Xps::{AbortDoc, EndDoc, EndPage, StartDocW, StartPage, DOCINFOW};

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

pub fn printers() -> Vec<PrinterInfo> {
    let mut default = String::new();
    unsafe {
        let mut len = 0u32;
        let _ = GetDefaultPrinterW(None, &mut len);
        if len > 1 {
            let mut buf = vec![0u16; len as usize];
            if GetDefaultPrinterW(Some(PWSTR(buf.as_mut_ptr())), &mut len).as_bool() {
                default = String::from_utf16_lossy(&buf[..buf.iter().position(|&c| c == 0).unwrap_or(buf.len())]);
            }
        }
        let flags = PRINTER_ENUM_LOCAL | PRINTER_ENUM_CONNECTIONS;
        let (mut needed, mut returned) = (0u32, 0u32);
        let _ = EnumPrintersW(flags, PCWSTR::null(), 4, None, &mut needed, &mut returned);
        if needed == 0 {
            return Vec::new();
        }
        // u64 storage keeps the PRINTER_INFO_4W array aligned.
        let mut buf = vec![0u64; (needed as usize).div_ceil(8) + 1];
        let bytes = std::slice::from_raw_parts_mut(buf.as_mut_ptr() as *mut u8, buf.len() * 8);
        if EnumPrintersW(flags, PCWSTR::null(), 4, Some(bytes), &mut needed, &mut returned).is_err() {
            return Vec::new();
        }
        let infos = std::slice::from_raw_parts(buf.as_ptr() as *const PRINTER_INFO_4W, returned as usize);
        let mut out: Vec<PrinterInfo> = infos
            .iter()
            .filter_map(|p| p.pPrinterName.to_string().ok())
            .map(|name| PrinterInfo { is_default: name == default, name })
            .collect();
        out.sort_by(|a, b| b.is_default.cmp(&a.is_default).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
        out
    }
}

struct Dc(HDC);
impl Drop for Dc {
    fn drop(&mut self) {
        unsafe {
            let _ = DeleteDC(self.0);
        }
    }
}

struct Ph(PRINTER_HANDLE);
impl Drop for Ph {
    fn drop(&mut self) {
        unsafe {
            let _ = ClosePrinter(self.0);
        }
    }
}

fn paper_code(size: SizeMm) -> Option<i16> {
    let near = |a: f32, b: f32| (a - b).abs() < 1.5;
    let (w, h) = (size.w, size.h);
    if near(w, 297.0) && near(h, 420.0) {
        Some(8) // DMPAPER_A3
    } else if near(w, 210.0) && near(h, 297.0) {
        Some(9) // DMPAPER_A4
    } else if near(w, 148.0) && near(h, 210.0) {
        Some(11) // DMPAPER_A5
    } else if near(w, 215.9) && near(h, 279.4) {
        Some(1) // DMPAPER_LETTER
    } else if near(w, 215.9) && near(h, 355.6) {
        Some(5) // DMPAPER_LEGAL
    } else if near(w, 105.0) && near(h, 148.0) {
        Some(70) // DMPAPER_A6
    } else {
        None
    }
}

/// Builds a DEVMODE for the printer with the paper size and orientation set.
/// Returned as u64 storage so the structure is properly aligned.
fn make_devmode(printer: &[u16], paper: &Paper, duplex: bool) -> Result<Vec<u64>, String> {
    unsafe {
        let mut h = PRINTER_HANDLE::default();
        OpenPrinterW(PCWSTR(printer.as_ptr()), &mut h, None).map_err(|e| format!("Cannot open printer: {e}"))?;
        let _ph = Ph(h);
        let need = DocumentPropertiesW(None, h, PCWSTR(printer.as_ptr()), None, None, 0);
        if need <= 0 {
            return Err("The printer driver did not return its settings".into());
        }
        let mut buf = vec![0u64; (need as usize).div_ceil(8) + 1];
        let dm = buf.as_mut_ptr() as *mut DEVMODEW;
        let r = DocumentPropertiesW(None, h, PCWSTR(printer.as_ptr()), Some(dm), None, DM_OUT_BUFFER.0);
        if r < 0 {
            return Err("The printer driver did not return its settings".into());
        }
        {
            let d = &mut *dm;
            let un = &mut d.Anonymous1.Anonymous1;
            un.dmOrientation = if paper.landscape { DMORIENT_LANDSCAPE as i16 } else { DMORIENT_PORTRAIT as i16 };
            d.dmFields |= DM_ORIENTATION;
            match paper_code(paper.size) {
                Some(code) => {
                    un.dmPaperSize = code;
                    d.dmFields |= DM_PAPERSIZE;
                }
                None => {
                    un.dmPaperSize = DMPAPER_USER as i16;
                    un.dmPaperWidth = (paper.size.w * 10.0).round() as i16;
                    un.dmPaperLength = (paper.size.h * 10.0).round() as i16;
                    d.dmFields |= DM_PAPERSIZE | DM_PAPERWIDTH | DM_PAPERLENGTH;
                }
            }
            // One copy per page; copies are looped by us.
            un.dmCopies = 1;
            d.dmFields |= DM_COPIES;
            if duplex {
                d.dmDuplex = DMDUP_VERTICAL;
                d.dmFields |= DM_DUPLEX;
            }
        }
        // Let the driver validate and merge.
        let r = DocumentPropertiesW(None, h, PCWSTR(printer.as_ptr()), Some(dm), Some(dm), (DM_IN_BUFFER | DM_OUT_BUFFER).0);
        if r < 0 {
            return Err("The printer driver rejected the paper settings".into());
        }
        Ok(buf)
    }
}

fn dib_bytes(img: &RgbImage) -> Vec<u8> {
    let (w, h) = (img.width() as usize, img.height() as usize);
    let stride = (w * 3).div_ceil(4) * 4;
    let mut out = vec![0u8; stride * h];
    let src = img.as_raw();
    for y in 0..h {
        let row = &mut out[y * stride..y * stride + w * 3];
        for (d, s) in row.chunks_exact_mut(3).zip(src[y * w * 3..(y + 1) * w * 3].chunks_exact(3)) {
            d[0] = s[2];
            d[1] = s[1];
            d[2] = s[0];
        }
    }
    out
}

/// Prints `pages` sheets (each rendered by `render`) at exact scale, `copies` of each.
fn print_pages(printer: &str, paper: &Paper, pages: &[usize], copies: u32, cal: Calibration, name: &str, duplex: bool, render: &(dyn Fn(usize) -> RgbImage + Sync), progress: &(dyn Fn(usize, usize) + Sync)) -> Result<(), String> {
    if printer.is_empty() {
        return Err("No printer selected".into());
    }
    if pages.is_empty() {
        return Err("Nothing to print".into());
    }
    let pname = wide(printer);
    let devmode = make_devmode(&pname, paper, duplex)?;
    let copies = copies.max(1);
    let total = pages.len() * copies as usize;
    unsafe {
        let driver = wide("WINSPOOL");
        let hdc = CreateDCW(PCWSTR(driver.as_ptr()), PCWSTR(pname.as_ptr()), PCWSTR::null(), Some(devmode.as_ptr() as *const DEVMODEW));
        if hdc.is_invalid() {
            return Err(format!("Cannot open printer \"{printer}\""));
        }
        let dc = Dc(hdc);
        let dpi_x = GetDeviceCaps(Some(dc.0), LOGPIXELSX) as f64;
        let dpi_y = GetDeviceCaps(Some(dc.0), LOGPIXELSY) as f64;
        let off_x = GetDeviceCaps(Some(dc.0), PHYSICALOFFSETX) as f64;
        let off_y = GetDeviceCaps(Some(dc.0), PHYSICALOFFSETY) as f64;
        if dpi_x <= 0.0 || dpi_y <= 0.0 {
            return Err("The printer did not report its resolution".into());
        }
        let size = paper.oriented();
        // Calibration: scale = measured / expected, so the drawing is divided by it.
        let sx = if cal.scale_x.is_finite() && cal.scale_x > 0.5 && cal.scale_x < 2.0 { cal.scale_x as f64 } else { 1.0 };
        let sy = if cal.scale_y.is_finite() && cal.scale_y > 0.5 && cal.scale_y < 2.0 { cal.scale_y as f64 } else { 1.0 };
        let dest_w = (size.w as f64 / 25.4 * dpi_x / sx).round() as i32;
        let dest_h = (size.h as f64 / 25.4 * dpi_y / sy).round() as i32;
        let dest_x = (-off_x + cal.offset_x as f64 / 25.4 * dpi_x).round() as i32;
        let dest_y = (-off_y + cal.offset_y as f64 / 25.4 * dpi_y).round() as i32;

        let docname = wide(if name.is_empty() { "TSEVA magnets" } else { name });
        let di = DOCINFOW { cbSize: std::mem::size_of::<DOCINFOW>() as i32, lpszDocName: PCWSTR(docname.as_ptr()), lpszOutput: PCWSTR::null(), lpszDatatype: PCWSTR::null(), fwType: 0 };
        if StartDocW(dc.0, &di) <= 0 {
            return Err("The printer refused the print job".into());
        }
        let mut done = 0usize;
        for &p in pages {
            let mut img = render(p);
            if cal.rotation_deg.abs() > 0.001 && cal.rotation_deg.abs() < 5.0 {
                img = crate::render::rotate_small(&img, cal.rotation_deg);
            }
            let bits = dib_bytes(&img);
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: img.width() as i32,
                    biHeight: -(img.height() as i32),
                    biPlanes: 1,
                    biBitCount: 24,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            for _ in 0..copies {
                if StartPage(dc.0) <= 0 {
                    let _ = AbortDoc(dc.0);
                    return Err("The printer could not start a page".into());
                }
                SetStretchBltMode(dc.0, HALFTONE);
                let _ = SetBrushOrgEx(dc.0, 0, 0, None);
                let n = StretchDIBits(dc.0, dest_x, dest_y, dest_w, dest_h, 0, 0, img.width() as i32, img.height() as i32, Some(bits.as_ptr() as *const _), &bmi, DIB_RGB_COLORS, SRCCOPY);
                if n == 0 || n == GDI_ERROR {
                    let _ = EndPage(dc.0);
                    let _ = AbortDoc(dc.0);
                    return Err("The printer could not draw the page".into());
                }
                if EndPage(dc.0) <= 0 {
                    let _ = AbortDoc(dc.0);
                    return Err("The printer could not finish a page".into());
                }
                done += 1;
                progress(done, total);
            }
        }
        if EndDoc(dc.0) <= 0 {
            return Err("The printer could not finish the job".into());
        }
    }
    Ok(())
}

pub fn print(layout: &Layout, opts: &LayoutOptions, art: &dyn ArtSource, job: &PrintJob, progress: &(dyn Fn(usize, usize) + Sync)) -> Result<(), String> {
    let n = layout.sheets.len();
    let pages: Vec<usize> = if job.sheets.is_empty() { (0..n).collect() } else { job.sheets.iter().copied().filter(|&s| s < n).collect() };
    let dpi = if job.dpi >= 72.0 { job.dpi } else { 300.0 };
    print_pages(&job.printer, &opts.paper, &pages, job.copies, job.calibration, &job.document_name, job.duplex, &|i| render_sheet(layout, i, opts, dpi, art), progress)
}

pub fn print_test_sheet(printer: &str, paper: &Paper) -> Result<(), String> {
    print_pages(printer, paper, &[0], 1, Calibration::default(), "TSEVA test sheet", false, &|_| test_sheet(paper, 300.0), &|_, _| {})
}

pub fn printable_area(printer: &str, paper: &Paper) -> Option<[f32; 4]> {
    if printer.is_empty() {
        return None;
    }
    let pname = wide(printer);
    let devmode = make_devmode(&pname, paper, false).ok()?;
    unsafe {
        let driver = wide("WINSPOOL");
        let hdc = CreateDCW(PCWSTR(driver.as_ptr()), PCWSTR(pname.as_ptr()), PCWSTR::null(), Some(devmode.as_ptr() as *const DEVMODEW));
        if hdc.is_invalid() {
            return None;
        }
        let dc = Dc(hdc);
        let cap = |i| GetDeviceCaps(Some(dc.0), i) as f32;
        let (dx, dy) = (cap(LOGPIXELSX), cap(LOGPIXELSY));
        if dx <= 0.0 || dy <= 0.0 {
            return None;
        }
        let (pw, ph) = (cap(PHYSICALWIDTH), cap(PHYSICALHEIGHT));
        let (ox, oy) = (cap(PHYSICALOFFSETX), cap(PHYSICALOFFSETY));
        let (hr, vr) = (cap(HORZRES), cap(VERTRES));
        if pw <= 0.0 || ph <= 0.0 || hr <= 0.0 || vr <= 0.0 {
            return None;
        }
        let mmx = |px: f32| (px / dx * 25.4).max(0.0);
        let mmy = |px: f32| (px / dy * 25.4).max(0.0);
        Some([mmy(oy), mmx(pw - ox - hr), mmy(ph - oy - vr), mmx(ox)])
    }
}
