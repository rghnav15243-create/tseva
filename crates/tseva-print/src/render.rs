//! Pixel canvas in millimetres, sheet rendering and the calibration test sheet.

use crate::font;
use crate::*;
use image::{imageops, RgbImage};
use rayon::prelude::*;

pub(crate) struct Canvas {
    pub img: RgbImage,
    pub dpi: f64,
}

impl Canvas {
    pub fn new(w_mm: f64, h_mm: f64, dpi: f64) -> Self {
        let dpi = if dpi.is_finite() && dpi > 1.0 { dpi } else { 300.0 };
        let w = ((w_mm / 25.4 * dpi).round() as u32).max(1);
        let h = ((h_mm / 25.4 * dpi).round() as u32).max(1);
        Self { img: RgbImage::from_pixel(w, h, image::Rgb([255, 255, 255])), dpi }
    }

    pub fn px(&self, mm: f64) -> i32 {
        (mm / 25.4 * self.dpi).round() as i32
    }

    pub fn fill_px(&mut self, x0: i32, y0: i32, x1: i32, y1: i32, c: [u8; 3]) {
        let (w, h) = (self.img.width() as i32, self.img.height() as i32);
        let (x0, x1, y0, y1) = (x0.max(0), x1.min(w), y0.max(0), y1.min(h));
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let stride = w as usize * 3;
        let buf: &mut [u8] = &mut self.img;
        for y in y0..y1 {
            let row = &mut buf[y as usize * stride + x0 as usize * 3..y as usize * stride + x1 as usize * 3];
            for px in row.chunks_exact_mut(3) {
                px.copy_from_slice(&c);
            }
        }
    }

    /// Filled rectangle in mm, at least one pixel thick in each direction.
    pub fn rect_mm(&mut self, x0: f64, y0: f64, x1: f64, y1: f64, c: [u8; 3]) {
        let (a, b, mut cx, mut d) = (self.px(x0), self.px(y0), self.px(x1), self.px(y1));
        if cx <= a {
            cx = a + 1;
        }
        if d <= b {
            d = b + 1;
        }
        self.fill_px(a, b, cx, d, c);
    }

    pub fn hline(&mut self, x0: f64, x1: f64, y: f64, thick: f64, c: [u8; 3]) {
        self.rect_mm(x0, y - thick / 2.0, x1, y + thick / 2.0, c);
    }

    pub fn vline(&mut self, x: f64, y0: f64, y1: f64, thick: f64, c: [u8; 3]) {
        self.rect_mm(x - thick / 2.0, y0, x + thick / 2.0, y1, c);
    }

    pub fn text_width_mm(text: &str, height_mm: f64) -> f64 {
        font::columns(text) as f64 * height_mm / 7.0
    }

    /// Draws text with its top-left corner at (x, y); `height_mm` is the cap height.
    pub fn text(&mut self, x: f64, y: f64, height_mm: f64, text: &str, c: [u8; 3]) {
        let cs = height_mm / 7.0 / 25.4 * self.dpi; // pixels per font pixel
        let (ox, oy) = (x / 25.4 * self.dpi, y / 25.4 * self.dpi);
        for (i, ch) in text.chars().enumerate() {
            let g = font::glyph(ch);
            let gx = ox + (i * 6) as f64 * cs;
            for (r, bits) in g.iter().enumerate() {
                for col in 0..5 {
                    if bits & (0b10000 >> col) != 0 {
                        let x0 = (gx + col as f64 * cs).round() as i32;
                        let mut x1 = (gx + (col + 1) as f64 * cs).round() as i32;
                        let y0 = (oy + r as f64 * cs).round() as i32;
                        let mut y1 = (oy + (r + 1) as f64 * cs).round() as i32;
                        if x1 <= x0 {
                            x1 = x0 + 1;
                        }
                        if y1 <= y0 {
                            y1 = y0 + 1;
                        }
                        self.fill_px(x0, y0, x1, y1, c);
                    }
                }
            }
        }
    }
}

/// Turns the picture about its centre by a small angle (degrees, clockwise); new corners are white.
pub(crate) fn rotate_small(src: &RgbImage, deg: f32) -> RgbImage {
    let (w, h) = (src.width() as i32, src.height() as i32);
    let (s, c) = (deg.to_radians().sin(), deg.to_radians().cos());
    let (cx, cy) = (w as f32 / 2.0, h as f32 / 2.0);
    let mut out = RgbImage::from_pixel(w as u32, h as u32, image::Rgb([255, 255, 255]));
    let rows: Vec<(u32, Vec<u8>)> = (0..h as u32)
        .into_par_iter()
        .map(|y| {
            let mut row = vec![255u8; w as usize * 3];
            for x in 0..w {
                // Inverse rotation of the output pixel centre.
                let (dx, dy) = (x as f32 + 0.5 - cx, y as f32 + 0.5 - cy);
                let (sx, sy) = (dx * c + dy * s + cx - 0.5, -dx * s + dy * c + cy - 0.5);
                if sx < 0.0 || sy < 0.0 || sx > (w - 1) as f32 || sy > (h - 1) as f32 {
                    continue;
                }
                let (x0, y0) = (sx.floor() as i32, sy.floor() as i32);
                let (x1, y1) = ((x0 + 1).min(w - 1), (y0 + 1).min(h - 1));
                let (fx, fy) = (sx - x0 as f32, sy - y0 as f32);
                let (p00, p10, p01, p11) = (src.get_pixel(x0 as u32, y0 as u32), src.get_pixel(x1 as u32, y0 as u32), src.get_pixel(x0 as u32, y1 as u32), src.get_pixel(x1 as u32, y1 as u32));
                for k in 0..3 {
                    let v = (p00[k] as f32 * (1.0 - fx) + p10[k] as f32 * fx) * (1.0 - fy) + (p01[k] as f32 * (1.0 - fx) + p11[k] as f32 * fx) * fy;
                    row[x as usize * 3 + k] = v.round() as u8;
                }
            }
            (y, row)
        })
        .collect();
    let buf: &mut [u8] = &mut out;
    for (y, row) in rows {
        buf[y as usize * w as usize * 3..(y as usize + 1) * w as usize * 3].copy_from_slice(&row);
    }
    out
}

fn blit(dst: &mut RgbImage, src: &RgbImage, x: i32, y: i32) {
    let (dw, dh) = (dst.width() as i32, dst.height() as i32);
    let (sw, sh) = (src.width() as i32, src.height() as i32);
    let (cx0, cx1) = (x.max(0), (x + sw).min(dw));
    let (cy0, cy1) = (y.max(0), (y + sh).min(dh));
    if cx0 >= cx1 || cy0 >= cy1 {
        return;
    }
    let n = (cx1 - cx0) as usize * 3;
    let dstride = dw as usize * 3;
    let sstride = sw as usize * 3;
    let d: &mut [u8] = dst;
    let s: &[u8] = src;
    for yy in cy0..cy1 {
        let di = yy as usize * dstride + cx0 as usize * 3;
        let si = (yy - y) as usize * sstride + (cx0 - x) as usize * 3;
        d[di..di + n].copy_from_slice(&s[si..si + n]);
    }
}

struct Job {
    item: u64,
    x0: i32,
    y0: i32,
    w: u32,
    h: u32,
    rotated: bool,
}

pub(crate) fn render_sheet(layout: &Layout, sheet: usize, opts: &LayoutOptions, dpi: f32, art: &dyn ArtSource) -> RgbImage {
    let size = opts.paper.oriented();
    let mut cv = Canvas::new(size.w as f64, size.h as f64, dpi as f64);
    let Some(sh) = layout.sheets.get(sheet) else { return cv.img };
    let b = opts.bleed.max(0.0) as f64;

    // Magnet boxes (trim + bleed) in pixels; shared edges round identically.
    let jobs: Vec<Job> = sh
        .placements
        .iter()
        .map(|p| {
            let x0 = cv.px(p.x as f64 - b);
            let y0 = cv.px(p.y as f64 - b);
            let x1 = cv.px(p.x as f64 + p.w as f64 + b);
            let y1 = cv.px(p.y as f64 + p.h as f64 + b);
            Job { item: p.item, x0, y0, w: (x1 - x0).max(1) as u32, h: (y1 - y0).max(1) as u32, rotated: p.rotated }
        })
        .collect();

    let arts: Vec<Option<RgbImage>> = jobs
        .par_iter()
        .map(|j| {
            let (rw, rh) = if j.rotated { (j.h, j.w) } else { (j.w, j.h) };
            let im = art.art(j.item, rw, rh)?;
            let im = if im.dimensions() != (rw, rh) { imageops::resize(&im, rw, rh, imageops::FilterType::Triangle) } else { im };
            Some(if j.rotated { imageops::rotate90(&im) } else { im })
        })
        .collect();
    for (j, a) in jobs.iter().zip(arts) {
        match a {
            Some(im) => blit(&mut cv.img, &im, j.x0, j.y0),
            None => cv.fill_px(j.x0, j.y0, j.x0 + j.w as i32, j.y0 + j.h as i32, [220, 220, 220]),
        }
    }

    // Non-rectangular magnets: the art outside the shape is paper white.
    if opts.shape != Shape::Rect {
        for p in &sh.placements {
            let (bx0, by0) = (p.x as f64 - b, p.y as f64 - b);
            let (bw, bh) = (p.w as f64 + 2.0 * b, p.h as f64 + 2.0 * b);
            let shape = match &opts.shape {
                Shape::Rounded(r) => Shape::Rounded(*r + b as f32),
                o => o.clone(),
            };
            let (px0, py0, px1, py1) = (cv.px(bx0), cv.px(by0), cv.px(bx0 + bw), cv.px(by0 + bh));
            let mm = 25.4 / cv.dpi;
            for y in py0.max(0)..py1.min(cv.img.height() as i32) {
                for x in px0.max(0)..px1.min(cv.img.width() as i32) {
                    let (u, v) = ((x - px0) as f64 * mm + mm / 2.0, (y - py0) as f64 * mm + mm / 2.0);
                    if !shape.inside(u, v, bw, bh) {
                        cv.img.put_pixel(x as u32, y as u32, image::Rgb([255, 255, 255]));
                    }
                }
            }
        }
    }

    // Overlays.
    let boxes: Vec<[f64; 4]> = sh
        .placements
        .iter()
        .map(|p| [p.x as f64 - b, p.y as f64 - b, p.x as f64 + p.w as f64 + b, p.y as f64 + p.h as f64 + b])
        .collect();
    if opts.cut_lines {
        let t = 0.15;
        for p in &sh.placements {
            let (x0, y0, x1, y1) = (p.x as f64, p.y as f64, p.x as f64 + p.w as f64, p.y as f64 + p.h as f64);
            let g = [190, 190, 190];
            match &opts.shape {
                Shape::Rect => {
                    cv.hline(x0 - t / 2.0, x1 + t / 2.0, y0, t, g);
                    cv.hline(x0 - t / 2.0, x1 + t / 2.0, y1, t, g);
                    cv.vline(x0, y0, y1, t, g);
                    cv.vline(x1, y0, y1, t, g);
                }
                shape => {
                    // Walk the box edge by edge in small steps and mark where the shape's border is.
                    let (w, h) = (x1 - x0, y1 - y0);
                    let step = 0.12;
                    let (nx, ny) = ((w / step) as i32 + 1, (h / step) as i32 + 1);
                    for iy in 0..=ny {
                        for ix in 0..=nx {
                            let (u, v) = (ix as f64 * step, iy as f64 * step);
                            if u > w || v > h {
                                continue;
                            }
                            let inside = shape.inside(u, v, w, h);
                            let edge = [(step, 0.0), (0.0, step), (-step, 0.0), (0.0, -step)].iter().any(|(du, dv)| shape.inside(u + du, v + dv, w, h) != inside);
                            if inside && edge {
                                cv.rect_mm(x0 + u - t / 2.0, y0 + v - t / 2.0, x0 + u + t / 2.0, y0 + v + t / 2.0, g);
                            }
                        }
                    }
                }
            }
        }
    }
    if opts.crop_marks {
        let (gap, len, t) = (1.5, 3.0, 0.25);
        let blocked = |r: [f64; 4], me: usize| -> bool {
            boxes.iter().enumerate().any(|(k, o)| k != me && r[0] < o[2] && r[2] > o[0] && r[1] < o[3] && r[3] > o[1])
        };
        for (i, p) in sh.placements.iter().enumerate() {
            let (x0, y0, x1, y1) = (p.x as f64, p.y as f64, p.x as f64 + p.w as f64, p.y as f64 + p.h as f64);
            for &(cx, cy, dx, dy) in &[(x0, y0, -1.0, -1.0), (x1, y0, 1.0, -1.0), (x0, y1, -1.0, 1.0), (x1, y1, 1.0, 1.0)] {
                let (ha, hb) = (cx + dx * gap, cx + dx * (gap + len));
                let hr = [ha.min(hb), cy - t / 2.0, ha.max(hb), cy + t / 2.0];
                if !blocked(hr, i) {
                    cv.hline(hr[0], hr[2], cy, t, [0, 0, 0]);
                }
                let (va, vb) = (cy + dy * gap, cy + dy * (gap + len));
                let vr = [cx - t / 2.0, va.min(vb), cx + t / 2.0, va.max(vb)];
                if !blocked(vr, i) {
                    cv.vline(cx, vr[1], vr[3], t, [0, 0, 0]);
                }
            }
        }
    }
    // Captions under the magnets, only where at least 3 mm are free below the box.
    for (i, p) in sh.placements.iter().enumerate() {
        let bx = boxes[i];
        let mut free = size.h as f64 - bx[3];
        for (k, o) in boxes.iter().enumerate() {
            if k != i && o[0] < bx[2] && o[2] > bx[0] && o[1] >= bx[3] - 1e-6 {
                free = free.min(o[1] - bx[3]);
            }
        }
        if free < 3.0 - 1e-6 {
            continue;
        }
        let Some(label) = art.label(p.item) else { continue };
        let th = (free - 1.2).clamp(1.2, 2.2);
        let label: String = label.chars().take(60).collect();
        let wmm = Canvas::text_width_mm(&label, th).min(bx[2] - bx[0]);
        cv.text(bx[0] + ((bx[2] - bx[0]) - wmm).max(0.0) / 2.0, bx[3] + 0.6, th, &label, [60, 60, 60]);
    }
    if opts.reg_ticks {
        let (pw, ph) = (size.w as f64, size.h as f64);
        let (inset, arm) = (4.0, 3.0);
        let spots = [(inset, inset), (pw / 2.0, inset), (pw - inset, inset), (inset, ph / 2.0), (pw - inset, ph / 2.0), (inset, ph - inset), (pw / 2.0, ph - inset), (pw - inset, ph - inset)];
        for (cx, cy) in spots {
            let r = [cx - arm - 0.5, cy - arm - 0.5, cx + arm + 0.5, cy + arm + 0.5];
            if boxes.iter().any(|o| r[0] < o[2] && r[2] > o[0] && r[1] < o[3] && r[3] > o[1]) {
                continue;
            }
            cv.hline(cx - arm, cx + arm, cy, 0.2, [0, 0, 0]);
            cv.vline(cx, cy - arm, cy + arm, 0.2, [0, 0, 0]);
        }
    }
    if opts.numbering {
        let m = opts.paper.margins;
        let mb = m[2] as f64;
        let th = (mb * 0.6).clamp(1.2, 2.5);
        let label = format!("Sheet {} of {}", sheet + 1, layout.sheets.len());
        let wmm = Canvas::text_width_mm(&label, th);
        let y = (size.h as f64 - mb / 2.0 - th / 2.0).min(size.h as f64 - th - 0.3);
        cv.text((size.w as f64 - wmm) / 2.0, y, th, &label, [60, 60, 60]);
        for p in &sh.placements {
            let label = format!("{}", p.copy + 1);
            let th = 1.6;
            let wmm = Canvas::text_width_mm(&label, th);
            let (tx, ty) = if b >= 2.0 { (p.x as f64 + 0.5, p.y as f64 - b + (b - th) / 2.0) } else { (p.x as f64 + 0.6, p.y as f64 + 0.6) };
            cv.rect_mm(tx - 0.3, ty - 0.3, tx + wmm + 0.3, ty + th + 0.3, [255, 255, 255]);
            cv.text(tx, ty, th, &label, [40, 40, 40]);
        }
    }
    cv.img
}

pub(crate) fn test_sheet(paper: &Paper, dpi: f32) -> RgbImage {
    let size = paper.oriented();
    let (w, h) = (size.w as f64, size.h as f64);
    let mut cv = Canvas::new(w, h, dpi as f64);
    let black = [0, 0, 0];
    // 10 mm grid.
    let mut k = 0.0;
    while k <= w + 1e-9 {
        cv.vline(k, 0.0, h, 0.1, [225, 225, 225]);
        k += 10.0;
    }
    k = 0.0;
    while k <= h + 1e-9 {
        cv.hline(0.0, w, k, 0.1, [225, 225, 225]);
        k += 10.0;
    }
    // Corner L-marks 10 mm from each paper edge.
    let (m, l) = (10.0, 8.0);
    for &(cx, cy, dx, dy) in &[(m, m, 1.0, 1.0), (w - m, m, -1.0, 1.0), (m, h - m, 1.0, -1.0), (w - m, h - m, -1.0, -1.0)] {
        cv.hline(cx.min(cx + dx * l), cx.max(cx + dx * l), cy, 0.3, black);
        cv.vline(cx, cy.min(cy + dy * l), cy.max(cy + dy * l), 0.3, black);
    }
    // Horizontal ruler: exactly 100 mm, ticks below, labels above.
    let rx = 10.0f64.min(w - 100.0).max(0.0);
    let ry = 40.0;
    cv.hline(rx, rx + 100.0, ry, 0.25, black);
    for i in 0..=100 {
        let len = if i % 10 == 0 { 5.0 } else if i % 5 == 0 { 3.5 } else { 2.0 };
        cv.vline(rx + i as f64, ry, ry + len, 0.2, black);
        if i % 10 == 0 {
            let s = format!("{}", i);
            let tw = Canvas::text_width_mm(&s, 2.2);
            cv.text(rx + i as f64 - tw / 2.0, ry - 3.6, 2.2, &s, black);
        }
    }
    // Vertical ruler: exactly 100 mm, ticks to the right, labels to the left.
    let vx = 25.0;
    let vy = 55.0f64.min(h - 105.0).max(0.0);
    cv.vline(vx, vy, vy + 100.0, 0.25, black);
    for i in 0..=100 {
        let len = if i % 10 == 0 { 5.0 } else if i % 5 == 0 { 3.5 } else { 2.0 };
        cv.hline(vx, vx + len, vy + i as f64, 0.2, black);
        if i % 10 == 0 {
            let s = format!("{}", i);
            let tw = Canvas::text_width_mm(&s, 2.2);
            cv.text(vx - tw - 1.2, vy + i as f64 - 1.1, 2.2, &s, black);
        }
    }
    cv.text(m + 2.0, m + 2.0, 3.0, "Measure the 100 mm lines", black);
    let name = format!("{} {} X {} MM{}", paper.name, fmt_mm(paper.size.w), fmt_mm(paper.size.h), if paper.landscape { " LANDSCAPE" } else { "" });
    cv.text(m + 2.0, m + 7.0, 3.0, &name, black);
    cv.img
}

fn fmt_mm(v: f32) -> String {
    if (v - v.round()).abs() < 0.05 {
        format!("{}", v.round() as i32)
    } else {
        format!("{:.1}", v)
    }
}
