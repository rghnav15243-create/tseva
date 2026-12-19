//! Frame maker drawing: anti-aliased shapes, border styles (with seeded glitter), scattered
//! sparkles, and finding the photo area in an imported frame picture.

use image::RgbaImage;
use tiny_skia::{FillRule, LineCap, LineJoin, Paint, Path, PathBuilder, Pixmap, Stroke, StrokeDash, Transform};

pub const LINE: u8 = 0;
pub const ELLIPSE: u8 = 1;
pub const STAR: u8 = 2;
pub const SPARKLE: u8 = 3;
pub const HEART: u8 = 4;
pub const DAVID: u8 = 5;
pub const POLYGON: u8 = 6;
pub const SHAPE_NAMES: [&str; 7] = ["Line", "Ellipse", "Star", "Sparkle", "Heart", "Star of David", "Polygon"];

pub const BORDER_NAMES: [&str; 6] = ["Single", "Double", "Triple", "Dashed", "Dotted", "Glitter"];

/// A tiny seeded generator, so the same seed always gives the same sparkles.
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u32) -> Self {
        Rng(0x9E37_79B9_7F4A_7C15 ^ ((seed as u64) << 17 | seed as u64))
    }
    pub fn next(&mut self) -> f32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        ((self.0 >> 40) as f32) / (1u64 << 24) as f32
    }
    pub fn range(&mut self, a: f32, b: f32) -> f32 {
        a + (b - a) * self.next()
    }
}

fn star_path(w: f32, h: f32, n: u32, inner: f32) -> Option<Path> {
    let (cx, cy, rx, ry) = (w / 2.0, h / 2.0, w / 2.0, h / 2.0);
    let mut pb = PathBuilder::new();
    for i in 0..n * 2 {
        let a = -std::f32::consts::FRAC_PI_2 + i as f32 * std::f32::consts::PI / n as f32;
        let k = if i % 2 == 0 { 1.0 } else { inner };
        let (x, y) = (cx + a.cos() * rx * k, cy + a.sin() * ry * k);
        if i == 0 {
            pb.move_to(x, y);
        } else {
            pb.line_to(x, y);
        }
    }
    pb.close();
    pb.finish()
}

fn ngon_path(w: f32, h: f32, n: u32, turn: f32) -> Option<Path> {
    let mut pb = PathBuilder::new();
    for i in 0..n {
        let a = -std::f32::consts::FRAC_PI_2 + turn + i as f32 * std::f32::consts::TAU / n as f32;
        let (x, y) = (w / 2.0 + a.cos() * w / 2.0, h / 2.0 + a.sin() * h / 2.0);
        if i == 0 {
            pb.move_to(x, y);
        } else {
            pb.line_to(x, y);
        }
    }
    pb.close();
    pb.finish()
}

/// The outline of a shape inside a `w` x `h` box.
pub fn shape_path(shape: u8, points: u32, w: f32, h: f32) -> Option<Path> {
    match shape {
        LINE => {
            let mut pb = PathBuilder::new();
            pb.move_to(0.0, h / 2.0);
            pb.line_to(w, h / 2.0);
            pb.finish()
        }
        ELLIPSE => PathBuilder::from_oval(tiny_skia::Rect::from_xywh(0.0, 0.0, w.max(0.1), h.max(0.1))?),
        STAR => star_path(w, h, points.clamp(3, 16), 0.45),
        SPARKLE => star_path(w, h, 4, 0.16),
        HEART => {
            let mut pb = PathBuilder::new();
            pb.move_to(0.5 * w, 0.93 * h);
            pb.cubic_to(0.1 * w, 0.62 * h, 0.0, 0.25 * h, 0.25 * w, 0.1 * h);
            pb.cubic_to(0.38 * w, 0.03 * h, 0.5 * w, 0.14 * h, 0.5 * w, 0.28 * h);
            pb.cubic_to(0.5 * w, 0.14 * h, 0.62 * w, 0.03 * h, 0.75 * w, 0.1 * h);
            pb.cubic_to(w, 0.25 * h, 0.9 * w, 0.62 * h, 0.5 * w, 0.93 * h);
            pb.close();
            pb.finish()
        }
        DAVID => {
            let mut pb = PathBuilder::new();
            for turn in [0.0, std::f32::consts::PI] {
                for i in 0..3 {
                    let a = -std::f32::consts::FRAC_PI_2 + turn + i as f32 * std::f32::consts::TAU / 3.0;
                    let (x, y) = (w / 2.0 + a.cos() * w / 2.0, h / 2.0 + a.sin() * h / 2.0);
                    if i == 0 {
                        pb.move_to(x, y);
                    } else {
                        pb.line_to(x, y);
                    }
                }
                pb.close();
            }
            pb.finish()
        }
        _ => ngon_path(w, h, points.clamp(3, 12), 0.0),
    }
}

fn paint(rgb: [u8; 3], a: f32) -> Paint<'static> {
    let mut p = Paint::default();
    p.set_color_rgba8(rgb[0], rgb[1], rgb[2], (a.clamp(0.0, 1.0) * 255.0) as u8);
    p.anti_alias = true;
    p
}

/// Runs `f` on a transparent pixmap covering the box (plus `pad`) and lays the result over `img`.
fn with_pixmap(img: &mut RgbaImage, x: f32, y: f32, w: f32, h: f32, pad: f32, opacity: f32, f: impl FnOnce(&mut Pixmap, f32)) {
    let (pw, ph) = ((w + pad * 2.0).ceil().max(1.0) as u32, (h + pad * 2.0).ceil().max(1.0) as u32);
    if pw as u64 * ph as u64 > 60_000_000 {
        return;
    }
    let Some(mut pm) = Pixmap::new(pw, ph) else { return };
    f(&mut pm, pad);
    let (ox, oy) = ((x - pad).floor() as i32, (y - pad).floor() as i32);
    for py in 0..ph as i32 {
        for px in 0..pw as i32 {
            let c = pm.pixel(px as u32, py as u32).map(|p| p.demultiply());
            if let Some(c) = c {
                if c.alpha() > 0 {
                    super::render::blend(img, ox + px, oy + py, [c.red(), c.green(), c.blue()], c.alpha() as f32 / 255.0 * opacity);
                }
            }
        }
    }
}

fn dashed(style: u8, width: f32) -> Option<StrokeDash> {
    match style {
        1 => StrokeDash::new(vec![width * 3.0, width * 2.0], 0.0),
        2 => StrokeDash::new(vec![0.01, width * 2.2], 0.0),
        _ => None,
    }
}

/// A shape drawn into the box (px). `dash`: 0 solid, 1 dashed, 2 dotted.
#[allow(clippy::too_many_arguments)]
pub fn draw_shape(img: &mut RgbaImage, b: (f32, f32, f32, f32), shape: u8, points: u32, fill: Option<[u8; 3]>, stroke: [u8; 3], width: f32, dash: u8, rot: f32, opacity: f32) {
    let (x, y, w, h) = b;
    let Some(path) = shape_path(shape, points, w, h) else { return };
    let pad = width * 2.0 + 2.0 + w.max(h) * 0.42 * (rot.abs() > 0.1) as u8 as f32;
    with_pixmap(img, x, y, w, h, pad, opacity, |pm, pad| {
        let ts = Transform::from_translate(pad, pad).pre_rotate_at(rot, w / 2.0, h / 2.0);
        if let (Some(c), true) = (fill, shape != LINE) {
            pm.fill_path(&path, &paint(c, 1.0), FillRule::Winding, ts, None);
        }
        if width > 0.0 {
            let st = Stroke { width, line_cap: if dash == 2 || shape == LINE { LineCap::Round } else { LineCap::Butt }, line_join: LineJoin::Round, dash: dashed(dash, width), ..Stroke::default() };
            pm.stroke_path(&path, &paint(stroke, 1.0), &st, ts, None);
        }
    });
}

/// A library element (see `elements`) drawn into the box.
pub fn draw_element(img: &mut RgbaImage, b: (f32, f32, f32, f32), name: &str, c1: [u8; 3], c2: [u8; 3], opacity: f32) {
    let (x, y, w, h) = b;
    with_pixmap(img, x, y, w, h, 0.0, opacity, |pm, _| super::elements::draw(pm, name, pm.width() as f32, pm.height() as f32, c1, c2));
}

/// Points for glitter along a rectangle's edge: (x, y, radius, brightness), all from the seed.
pub fn glitter_points(seed: u32, w: f32, h: f32, width: f32) -> Vec<(f32, f32, f32, f32)> {
    let mut r = Rng::new(seed);
    let per = 2.0 * (w + h);
    let n = ((per / (width.max(0.2) * 0.9)) as usize).min(6000);
    (0..n)
        .map(|_| {
            let t = r.next() * per;
            let (x, y) = if t < w {
                (t, 0.0)
            } else if t < w + h {
                (w, t - w)
            } else if t < 2.0 * w + h {
                (2.0 * w + h - t, h)
            } else {
                (0.0, per - t)
            };
            let spread = width * 1.6;
            (x + r.range(-spread, spread), y + r.range(-spread, spread), r.range(0.12, 0.55) * width, r.next())
        })
        .collect()
}

/// A border along the box edge. `style` follows `BORDER_NAMES`.
#[allow(clippy::too_many_arguments)]
pub fn draw_border(img: &mut RgbaImage, b: (f32, f32, f32, f32), style: u8, color: [u8; 3], color2: [u8; 3], width: f32, inset: f32, radius: f32, seed: u32, opacity: f32) {
    let (x, y, w, h) = (b.0 + inset, b.1 + inset, b.2 - 2.0 * inset, b.3 - 2.0 * inset);
    if w < 2.0 || h < 2.0 || width <= 0.0 {
        return;
    }
    let pad = width * 6.0 + 4.0;
    with_pixmap(img, x, y, w, h, pad, opacity, |pm, pad| {
        let ts = Transform::from_translate(pad, pad);
        let rect_at = |g: f32| -> Option<Path> {
            let (rw, rh) = (w - 2.0 * g, h - 2.0 * g);
            if rw < 1.0 || rh < 1.0 {
                return None;
            }
            let r = (radius - g).max(0.0).min(rw.min(rh) / 2.0);
            let mut pb = PathBuilder::new();
            if r <= 0.1 {
                pb.push_rect(tiny_skia::Rect::from_xywh(g, g, rw, rh)?);
            } else {
                let k = 0.5523 * r;
                let (l, t, rr, bb) = (g, g, g + rw, g + rh);
                pb.move_to(l + r, t);
                pb.line_to(rr - r, t);
                pb.cubic_to(rr - r + k, t, rr, t + r - k, rr, t + r);
                pb.line_to(rr, bb - r);
                pb.cubic_to(rr, bb - r + k, rr - r + k, bb, rr - r, bb);
                pb.line_to(l + r, bb);
                pb.cubic_to(l + r - k, bb, l, bb - r + k, l, bb - r);
                pb.line_to(l, t + r);
                pb.cubic_to(l, t + r - k, l + r - k, t, l + r, t);
                pb.close();
            }
            pb.finish()
        };
        let line = |pm: &mut Pixmap, g: f32, wd: f32, dash: u8, col: [u8; 3]| {
            if let Some(p) = rect_at(g) {
                let st = Stroke { width: wd, line_cap: if dash == 2 { LineCap::Round } else { LineCap::Butt }, line_join: LineJoin::Round, dash: dashed(dash, wd), ..Stroke::default() };
                pm.stroke_path(&p, &paint(col, 1.0), &st, ts, None);
            }
        };
        match style {
            1 => {
                line(pm, 0.0, width, 0, color);
                line(pm, width * 2.4, width * 0.5, 0, color);
            }
            2 => {
                line(pm, 0.0, width, 0, color);
                line(pm, width * 2.2, width * 0.55, 0, color);
                line(pm, width * 4.0, width * 0.3, 0, color);
            }
            3 => line(pm, 0.0, width, 1, color),
            4 => line(pm, 0.0, width, 2, color),
            5 => {
                line(pm, 0.0, width * 0.7, 0, color);
                for (gx, gy, gr, k) in glitter_points(seed, w, h, width) {
                    let c = if k < 0.4 { color2 } else if k < 0.75 { color } else { [255, 255, 255] };
                    let mut pb = PathBuilder::new();
                    pb.push_circle(gx, gy, gr.max(0.4));
                    if let Some(p) = pb.finish() {
                        pm.fill_path(&p, &paint(c, 0.5 + 0.5 * k), FillRule::Winding, ts, None);
                    }
                }
            }
            _ => line(pm, 0.0, width, 0, color),
        }
    });
}

/// Where scattered shapes go: (x, y, size, rotation), the same for the same seed, kept out of
/// the `keep` boxes (the photo area).
pub fn scatter_points(seed: u32, count: u32, area: (f32, f32), size: (f32, f32), rot: f32, keep: &[(f32, f32, f32, f32)]) -> Vec<(f32, f32, f32, f32)> {
    let mut r = Rng::new(seed);
    let mut out = Vec::new();
    for _ in 0..count.min(2000) {
        for _try in 0..24 {
            let s = r.range(size.0.min(size.1), size.0.max(size.1));
            let (x, y) = (r.range(0.0, area.0 - s), r.range(0.0, area.1 - s));
            let a = r.range(-rot, rot);
            let hit = keep.iter().any(|k| x + s > k.0 && x < k.0 + k.2 && y + s > k.1 && y < k.1 + k.3);
            if !hit {
                out.push((x, y, s, a));
                break;
            }
        }
    }
    out
}

/// Fills the box with scattered shapes. `keep` is in the same pixel space as `b`.
#[allow(clippy::too_many_arguments)]
pub fn draw_scatter(img: &mut RgbaImage, b: (f32, f32, f32, f32), shape: u8, count: u32, size: (f32, f32), rot: f32, color: [u8; 3], seed: u32, keep: &[(f32, f32, f32, f32)], opacity: f32) {
    let rel: Vec<_> = keep.iter().map(|k| (k.0 - b.0, k.1 - b.1, k.2, k.3)).collect();
    for (x, y, s, a) in scatter_points(seed, count, (b.2, b.3), size, rot, &rel) {
        draw_shape(img, (b.0 + x, b.1 + y, s, s), shape, 5, Some(color), color, 0.0, 0, a, opacity);
    }
}

/// Finds the big near-white area joined to the centre of an imported frame picture, makes it
/// transparent (with a soft edge of `feather` px) and returns its bounding box (x, y, w, h).
pub fn find_photo_area(img: &mut RgbaImage, tol: u8, feather: u32) -> Option<(u32, u32, u32, u32)> {
    let (w, h) = img.dimensions();
    if w < 8 || h < 8 {
        return None;
    }
    let white = |p: &image::Rgba<u8>| p[3] > 200 && p[0] >= 255 - tol && p[1] >= 255 - tol && p[2] >= 255 - tol;
    // The centre, or the nearest white pixel to it.
    let (cx, cy) = (w as i32 / 2, h as i32 / 2);
    let mut start = None;
    'find: for r in 0..(w.min(h) as i32 / 3) {
        for dy in -r..=r {
            for dx in -r..=r {
                if dx.abs().max(dy.abs()) != r {
                    continue;
                }
                let (x, y) = ((cx + dx) as u32, (cy + dy) as u32);
                if white(img.get_pixel(x, y)) {
                    start = Some((x, y));
                    break 'find;
                }
            }
        }
    }
    let (sx, sy) = start?;
    let mut inside = vec![false; (w * h) as usize];
    let mut stack = vec![(sx, sy)];
    inside[(sy * w + sx) as usize] = true;
    let (mut x0, mut y0, mut x1, mut y1, mut n) = (sx, sy, sx, sy, 0u64);
    while let Some((x, y)) = stack.pop() {
        n += 1;
        (x0, y0, x1, y1) = (x0.min(x), y0.min(y), x1.max(x), y1.max(y));
        for (dx, dy) in [(1i32, 0i32), (-1, 0), (0, 1), (0, -1)] {
            let (nx, ny) = (x as i32 + dx, y as i32 + dy);
            if nx < 0 || ny < 0 || nx >= w as i32 || ny >= h as i32 {
                continue;
            }
            let i = (ny as u32 * w + nx as u32) as usize;
            if !inside[i] && white(img.get_pixel(nx as u32, ny as u32)) {
                inside[i] = true;
                stack.push((nx as u32, ny as u32));
            }
        }
    }
    // A real photo area is big; a little white patch (a letter, a highlight) is not.
    if n * 20 < (w as u64 * h as u64) {
        return None;
    }
    for (i, p) in img.pixels_mut().enumerate() {
        if inside[i] {
            p[3] = 0;
        }
    }
    // Soft edge: pixels touching the hole fade in over `feather` px.
    let mut ring: Vec<(u32, u32)> = Vec::new();
    for y in y0.saturating_sub(1)..=(y1 + 1).min(h - 1) {
        for x in x0.saturating_sub(1)..=(x1 + 1).min(w - 1) {
            if inside[(y * w + x) as usize] {
                ring.push((x, y));
            }
        }
    }
    let mut seen = inside.clone();
    for k in 1..=feather {
        let mut next = Vec::new();
        for (x, y) in &ring {
            for (dx, dy) in [(1i32, 0i32), (-1, 0), (0, 1), (0, -1)] {
                let (nx, ny) = (*x as i32 + dx, *y as i32 + dy);
                if nx < 0 || ny < 0 || nx >= w as i32 || ny >= h as i32 {
                    continue;
                }
                let i = (ny as u32 * w + nx as u32) as usize;
                if !seen[i] {
                    seen[i] = true;
                    let p = img.get_pixel_mut(nx as u32, ny as u32);
                    p[3] = p[3].min((255 * k / (feather + 1)) as u8);
                    next.push((nx as u32, ny as u32));
                }
            }
        }
        ring = next;
    }
    Some((x0, y0, x1 - x0 + 1, y1 - y0 + 1))
}

/// The bounding box (x, y, w, h) of the biggest see-through region of a picture, if it is big
/// enough (5% of the picture) to be a photo area.
pub fn largest_transparent(img: &RgbaImage) -> Option<(u32, u32, u32, u32)> {
    let (w, h) = img.dimensions();
    let mut seen = vec![false; (w * h) as usize];
    let mut best: Option<(u64, (u32, u32, u32, u32))> = None;
    for sy in 0..h {
        for sx in 0..w {
            let i = (sy * w + sx) as usize;
            if seen[i] || img.get_pixel(sx, sy)[3] >= 24 {
                continue;
            }
            seen[i] = true;
            let mut stack = vec![(sx, sy)];
            let (mut x0, mut y0, mut x1, mut y1, mut n) = (sx, sy, sx, sy, 0u64);
            while let Some((x, y)) = stack.pop() {
                n += 1;
                (x0, y0, x1, y1) = (x0.min(x), y0.min(y), x1.max(x), y1.max(y));
                for (dx, dy) in [(1i32, 0i32), (-1, 0), (0, 1), (0, -1)] {
                    let (nx, ny) = (x as i32 + dx, y as i32 + dy);
                    if nx < 0 || ny < 0 || nx >= w as i32 || ny >= h as i32 {
                        continue;
                    }
                    let j = (ny as u32 * w + nx as u32) as usize;
                    if !seen[j] && img.get_pixel(nx as u32, ny as u32)[3] < 24 {
                        seen[j] = true;
                        stack.push((nx as u32, ny as u32));
                    }
                }
            }
            if best.is_none_or(|b| n > b.0) {
                best = Some((n, (x0, y0, x1 - x0 + 1, y1 - y0 + 1)));
            }
        }
    }
    best.filter(|b| b.0 * 20 >= w as u64 * h as u64).map(|b| b.1)
}

/// Makes near-white pixels transparent (for imported clip-art on a white page).
pub fn remove_white(img: &mut RgbaImage, tol: u8) {
    for p in img.pixels_mut() {
        let m = p[0].min(p[1]).min(p[2]);
        if m >= 255 - tol {
            p[3] = 0;
        } else if m >= 255 - tol * 2 {
            // Fade the edge instead of leaving a white halo.
            let k = (255 - tol * 2).max(1) as f32;
            let f = (255 - m) as f32 / (255.0 - k).max(1.0);
            p[3] = (p[3] as f32 * f.clamp(0.0, 1.0)) as u8;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgba;

    #[test]
    fn white_area_joined_to_the_centre_is_found_and_other_white_is_kept() {
        let mut img = RgbaImage::from_pixel(100, 100, Rgba([30, 40, 90, 255]));
        for y in 10..90 {
            for x in 10..90 {
                img.put_pixel(x, y, Rgba([255, 255, 255, 255]));
            }
        }
        // White patch in the corner, cut off from the middle by the dark border.
        for y in 0..5 {
            for x in 0..5 {
                img.put_pixel(x, y, Rgba([255, 255, 255, 255]));
            }
        }
        let b = find_photo_area(&mut img, 12, 0).unwrap();
        assert_eq!(b, (10, 10, 80, 80));
        assert_eq!(img.get_pixel(50, 50)[3], 0);
        assert_eq!(img.get_pixel(2, 2)[3], 255);
        assert_eq!(img.get_pixel(5, 50)[3], 255);
    }

    #[test]
    fn feathering_fades_the_edge() {
        let mut img = RgbaImage::from_pixel(60, 60, Rgba([0, 0, 0, 255]));
        for y in 10..50 {
            for x in 10..50 {
                img.put_pixel(x, y, Rgba([255, 255, 255, 255]));
            }
        }
        find_photo_area(&mut img, 10, 3).unwrap();
        let (a1, a2, a3) = (img.get_pixel(9, 30)[3], img.get_pixel(8, 30)[3], img.get_pixel(7, 30)[3]);
        assert!(a1 < a2 && a2 < a3 && a3 < 255, "{a1} {a2} {a3}");
    }

    #[test]
    fn the_biggest_see_through_part_is_the_photo_area() {
        let mut img = RgbaImage::from_pixel(100, 100, Rgba([30, 40, 90, 255]));
        for y in 20..80 {
            for x in 20..80 {
                img.put_pixel(x, y, Rgba([0, 0, 0, 0]));
            }
        }
        for y in 0..4 {
            for x in 0..4 {
                img.put_pixel(x, y, Rgba([0, 0, 0, 0]));
            }
        }
        assert_eq!(largest_transparent(&img), Some((20, 20, 60, 60)));
        assert_eq!(largest_transparent(&RgbaImage::from_pixel(10, 10, Rgba([1, 1, 1, 255]))), None);
    }

    #[test]
    fn no_big_white_area_means_none() {
        let mut img = RgbaImage::from_pixel(100, 100, Rgba([30, 40, 90, 255]));
        assert!(find_photo_area(&mut img, 10, 0).is_none());
    }

    #[test]
    fn glitter_is_the_same_for_the_same_seed_and_differs_between_seeds() {
        let a = glitter_points(7, 80.0, 50.0, 1.0);
        let b = glitter_points(7, 80.0, 50.0, 1.0);
        let c = glitter_points(8, 80.0, 50.0, 1.0);
        assert_eq!(a, b);
        assert_ne!(a, c);
        assert!(!a.is_empty());
    }

    #[test]
    fn scatter_stays_out_of_the_photo_area_and_repeats() {
        let keep = [(20.0, 20.0, 60.0, 40.0)];
        let a = scatter_points(3, 60, (100.0, 80.0), (3.0, 6.0), 30.0, &keep);
        assert_eq!(a, scatter_points(3, 60, (100.0, 80.0), (3.0, 6.0), 30.0, &keep));
        assert!(a.len() > 30);
        for (x, y, s, _) in a {
            assert!(!(x + s > 20.0 && x < 80.0 && y + s > 20.0 && y < 60.0));
        }
    }

    #[test]
    fn shapes_draw_something() {
        let mut img = RgbaImage::new(80, 80);
        for s in 0..7 {
            draw_shape(&mut img, (10.0, 10.0, 60.0, 60.0), s, 5, Some([255, 0, 0]), [0, 0, 255], 2.0, 0, 20.0, 1.0);
        }
        assert!(img.pixels().any(|p| p[3] > 0));
        let mut img = RgbaImage::new(100, 100);
        draw_border(&mut img, (0.0, 0.0, 100.0, 100.0), 5, [200, 200, 200], [255, 220, 120], 2.0, 4.0, 3.0, 1, 1.0);
        assert!(img.pixels().any(|p| p[3] > 0));
    }
}
