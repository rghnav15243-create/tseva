//! The element library: little pictures drawn from code (so they stay sharp at any size),
//! plus pictures you import (PNG, JPG or SVG) and keep for later frames.

use image::RgbaImage;
use tiny_skia::{FillRule, LineCap, Paint, Path, PathBuilder, Pixmap, Stroke, Transform};

/// (name, category) of every built-in element.
pub const BUILTIN: [(&str, &str); 12] = [
    ("Balloon", "Celebration"),
    ("Balloons", "Celebration"),
    ("Confetti", "Celebration"),
    ("Ribbon bow", "Celebration"),
    ("Gift", "Birthday"),
    ("Candle", "Birthday"),
    ("Music note", "Celebration"),
    ("Flourish", "Wedding"),
    ("Crown", "Baby"),
    ("Tefillin box", "Bar and Bat Mitzvah"),
    ("Scroll", "Bar and Bat Mitzvah"),
    ("Hearts", "Wedding"),
];

pub const CATEGORIES: [&str; 5] = ["Celebration", "Bar and Bat Mitzvah", "Wedding", "Birthday", "Baby"];

fn paint(c: [u8; 3]) -> Paint<'static> {
    let mut p = Paint::default();
    p.set_color_rgba8(c[0], c[1], c[2], 255);
    p.anti_alias = true;
    p
}

fn oval(pb: &mut PathBuilder, cx: f32, cy: f32, rx: f32, ry: f32) {
    if let Some(r) = tiny_skia::Rect::from_xywh(cx - rx, cy - ry, rx * 2.0, ry * 2.0) {
        pb.push_oval(r);
    }
}

fn fill(pm: &mut Pixmap, path: Option<Path>, c: [u8; 3], ts: Transform) {
    if let Some(p) = path {
        pm.fill_path(&p, &paint(c), FillRule::Winding, ts, None);
    }
}

fn stroke(pm: &mut Pixmap, path: Option<Path>, c: [u8; 3], width: f32, ts: Transform) {
    if let Some(p) = path {
        let st = Stroke { width, line_cap: LineCap::Round, ..Stroke::default() };
        pm.stroke_path(&p, &paint(c), &st, ts, None);
    }
}

fn balloon(pm: &mut Pixmap, ts: Transform, x: f32, y: f32, s: f32, c: [u8; 3]) {
    let mut pb = PathBuilder::new();
    oval(&mut pb, x + s * 0.5, y + s * 0.4, s * 0.36, s * 0.4);
    fill(pm, pb.finish(), c, ts);
    // The shine, the knot and the string.
    let mut pb = PathBuilder::new();
    oval(&mut pb, x + s * 0.36, y + s * 0.24, s * 0.07, s * 0.11);
    fill(pm, pb.finish(), [255, 255, 255], ts);
    let mut pb = PathBuilder::new();
    pb.move_to(x + s * 0.5, y + s * 0.8);
    pb.line_to(x + s * 0.44, y + s * 0.87);
    pb.line_to(x + s * 0.56, y + s * 0.87);
    pb.close();
    fill(pm, pb.finish(), c, ts);
    let mut pb = PathBuilder::new();
    pb.move_to(x + s * 0.5, y + s * 0.87);
    pb.cubic_to(x + s * 0.4, y + s * 0.93, x + s * 0.62, y + s * 0.96, x + s * 0.5, y + s);
    stroke(pm, pb.finish(), [150, 150, 150], s * 0.012, ts);
}

fn rect(pm: &mut Pixmap, ts: Transform, x: f32, y: f32, w: f32, h: f32, c: [u8; 3]) {
    let mut pb = PathBuilder::new();
    if let Some(r) = tiny_skia::Rect::from_xywh(x, y, w, h) {
        pb.push_rect(r);
    }
    fill(pm, pb.finish(), c, ts);
}

/// Draws element `name` into the `w` x `h` pixmap. `c1` is the main colour, `c2` the second.
pub fn draw(pm: &mut Pixmap, name: &str, w: f32, h: f32, c1: [u8; 3], c2: [u8; 3]) {
    let s = w.min(h);
    let ts = Transform::from_translate((w - s) / 2.0, (h - s) / 2.0);
    match name {
        "Balloon" => balloon(pm, ts, 0.1 * s, 0.0, 0.8 * s, c1),
        "Balloons" => {
            balloon(pm, ts, 0.0, 0.15 * s, 0.6 * s, c1);
            balloon(pm, ts, 0.4 * s, 0.0, 0.6 * s, c2);
            balloon(pm, ts, 0.2 * s, 0.35 * s, 0.6 * s, [c1[0] / 2 + 100, c1[1] / 2 + 100, c1[2] / 2 + 100]);
        }
        "Confetti" => {
            let mut r = super::shapes::Rng::new(5);
            for i in 0..26 {
                let (x, y, a) = (r.range(0.05, 0.95) * s, r.range(0.05, 0.95) * s, r.range(0.0, 3.14));
                let col = if i % 2 == 0 { c1 } else { c2 };
                let t = ts.pre_rotate_at(a.to_degrees(), x, y);
                rect(pm, t, x - s * 0.03, y - s * 0.015, s * 0.06, s * 0.03, col);
            }
        }
        "Ribbon bow" => {
            for flip in [1.0f32, -1.0] {
                let mut pb = PathBuilder::new();
                let cx = 0.5 * s;
                pb.move_to(cx, 0.45 * s);
                pb.cubic_to(cx + flip * 0.25 * s, 0.1 * s, cx + flip * 0.48 * s, 0.2 * s, cx + flip * 0.4 * s, 0.5 * s);
                pb.cubic_to(cx + flip * 0.45 * s, 0.7 * s, cx + flip * 0.2 * s, 0.6 * s, cx, 0.5 * s);
                pb.close();
                fill(pm, pb.finish(), c1, ts);
                let mut pb = PathBuilder::new();
                pb.move_to(cx, 0.5 * s);
                pb.line_to(cx + flip * 0.2 * s, 0.95 * s);
                pb.line_to(cx + flip * 0.05 * s, 0.85 * s);
                pb.line_to(cx, 0.55 * s);
                pb.close();
                fill(pm, pb.finish(), c2, ts);
            }
            let mut pb = PathBuilder::new();
            oval(&mut pb, 0.5 * s, 0.48 * s, 0.07 * s, 0.07 * s);
            fill(pm, pb.finish(), c2, ts);
        }
        "Gift" => {
            rect(pm, ts, 0.12 * s, 0.4 * s, 0.76 * s, 0.5 * s, c1);
            rect(pm, ts, 0.08 * s, 0.3 * s, 0.84 * s, 0.14 * s, c1);
            rect(pm, ts, 0.45 * s, 0.3 * s, 0.1 * s, 0.6 * s, c2);
            for flip in [1.0f32, -1.0] {
                let mut pb = PathBuilder::new();
                pb.move_to(0.5 * s, 0.3 * s);
                pb.cubic_to(0.5 * s + flip * 0.3 * s, 0.0, 0.5 * s + flip * 0.3 * s, 0.3 * s, 0.5 * s, 0.3 * s);
                stroke(pm, pb.finish(), c2, s * 0.04, ts);
            }
        }
        "Candle" => {
            rect(pm, ts, 0.4 * s, 0.35 * s, 0.2 * s, 0.6 * s, c1);
            for i in 0..4 {
                rect(pm, ts, 0.4 * s, (0.45 + i as f32 * 0.14) * s, 0.2 * s, 0.04 * s, c2);
            }
            let mut pb = PathBuilder::new();
            pb.move_to(0.5 * s, 0.05 * s);
            pb.cubic_to(0.62 * s, 0.2 * s, 0.6 * s, 0.33 * s, 0.5 * s, 0.33 * s);
            pb.cubic_to(0.4 * s, 0.33 * s, 0.38 * s, 0.2 * s, 0.5 * s, 0.05 * s);
            pb.close();
            fill(pm, pb.finish(), [255, 190, 50], ts);
        }
        "Music note" => {
            let mut pb = PathBuilder::new();
            oval(&mut pb, 0.3 * s, 0.78 * s, 0.17 * s, 0.12 * s);
            oval(&mut pb, 0.72 * s, 0.7 * s, 0.17 * s, 0.12 * s);
            fill(pm, pb.finish(), c1, ts);
            rect(pm, ts, 0.42 * s, 0.2 * s, 0.05 * s, 0.6 * s, c1);
            rect(pm, ts, 0.84 * s, 0.12 * s, 0.05 * s, 0.6 * s, c1);
            let mut pb = PathBuilder::new();
            pb.move_to(0.42 * s, 0.2 * s);
            pb.line_to(0.89 * s, 0.12 * s);
            pb.line_to(0.89 * s, 0.26 * s);
            pb.line_to(0.42 * s, 0.34 * s);
            pb.close();
            fill(pm, pb.finish(), c1, ts);
        }
        "Flourish" => {
            let mut pb = PathBuilder::new();
            pb.move_to(0.05 * s, 0.95 * s);
            pb.cubic_to(0.05 * s, 0.4 * s, 0.4 * s, 0.05 * s, 0.95 * s, 0.05 * s);
            stroke(pm, pb.finish(), c1, s * 0.035, ts);
            let mut pb = PathBuilder::new();
            pb.move_to(0.2 * s, 0.95 * s);
            pb.cubic_to(0.2 * s, 0.55 * s, 0.45 * s, 0.25 * s, 0.95 * s, 0.22 * s);
            stroke(pm, pb.finish(), c2, s * 0.02, ts);
            let mut pb = PathBuilder::new();
            oval(&mut pb, 0.22 * s, 0.3 * s, 0.05 * s, 0.05 * s);
            oval(&mut pb, 0.3 * s, 0.2 * s, 0.035 * s, 0.035 * s);
            fill(pm, pb.finish(), c1, ts);
        }
        "Crown" => {
            let mut pb = PathBuilder::new();
            pb.move_to(0.1 * s, 0.8 * s);
            pb.line_to(0.05 * s, 0.25 * s);
            pb.line_to(0.3 * s, 0.5 * s);
            pb.line_to(0.5 * s, 0.15 * s);
            pb.line_to(0.7 * s, 0.5 * s);
            pb.line_to(0.95 * s, 0.25 * s);
            pb.line_to(0.9 * s, 0.8 * s);
            pb.close();
            fill(pm, pb.finish(), c1, ts);
            rect(pm, ts, 0.1 * s, 0.8 * s, 0.8 * s, 0.1 * s, c2);
        }
        "Tefillin box" => {
            rect(pm, ts, 0.2 * s, 0.25 * s, 0.6 * s, 0.6 * s, c1);
            rect(pm, ts, 0.28 * s, 0.33 * s, 0.44 * s, 0.44 * s, c2);
            let mut pb = PathBuilder::new();
            pb.move_to(0.2 * s, 0.25 * s);
            pb.line_to(0.35 * s, 0.1 * s);
            pb.line_to(0.95 * s, 0.1 * s);
            pb.line_to(0.8 * s, 0.25 * s);
            pb.close();
            fill(pm, pb.finish(), c2, ts);
        }
        "Scroll" => {
            rect(pm, ts, 0.18 * s, 0.2 * s, 0.64 * s, 0.6 * s, c2);
            for y in [0.1, 0.78] {
                rect(pm, ts, 0.1 * s, y * s, 0.8 * s, 0.12 * s, c1);
            }
            for i in 0..4 {
                rect(pm, ts, 0.28 * s, (0.32 + i as f32 * 0.1) * s, 0.44 * s, 0.025 * s, c1);
            }
        }
        _ => {
            // Hearts.
            for (x, y, k) in [(0.1, 0.35, 0.5), (0.45, 0.1, 0.45), (0.5, 0.5, 0.4)] {
                if let Some(p) = super::shapes::shape_path(super::shapes::HEART, 0, k * s, k * s) {
                    pm.fill_path(&p, &paint(c1), FillRule::Winding, ts.pre_translate(x * s, y * s), None);
                }
            }
        }
    }
}

/// An element as a picture of `px` x `px` (transparent background).
pub fn render(name: &str, px: u32, c1: [u8; 3], c2: [u8; 3]) -> Option<RgbaImage> {
    let mut pm = Pixmap::new(px, px)?;
    draw(&mut pm, name, px as f32, px as f32, c1, c2);
    let mut img = RgbaImage::new(px, px);
    for (i, p) in pm.pixels().iter().enumerate() {
        let d = p.demultiply();
        img.put_pixel(i as u32 % px, i as u32 / px, image::Rgba([d.red(), d.green(), d.blue(), d.alpha()]));
    }
    Some(img)
}

/// An SVG file drawn to a picture at most `px` on the long side.
pub fn svg_to_image(data: &[u8], px: u32) -> Option<RgbaImage> {
    let tree = resvg::usvg::Tree::from_data(data, &resvg::usvg::Options::default(), &resvg::usvg::Resolvers::default()).ok()?;
    let size = tree.size();
    let k = px as f32 / size.width().max(size.height()).max(1.0);
    let (w, h) = (((size.width() * k).round() as u32).max(1), ((size.height() * k).round() as u32).max(1));
    let mut pm = resvg::tiny_skia::Pixmap::new(w, h)?;
    resvg::render(&tree, resvg::tiny_skia::Transform::from_scale(k, k), &mut pm.as_mut());
    let mut img = RgbaImage::new(w, h);
    for (i, p) in pm.pixels().iter().enumerate() {
        let d = p.demultiply();
        img.put_pixel(i as u32 % w, i as u32 / w, image::Rgba([d.red(), d.green(), d.blue(), d.alpha()]));
    }
    Some(img)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_builtin_element_draws_something() {
        for (name, cat) in BUILTIN {
            let img = render(name, 64, [220, 60, 90], [240, 200, 80]).unwrap();
            assert!(img.pixels().any(|p| p[3] > 0), "{name}");
            assert!(CATEGORIES.contains(&cat), "{cat}");
        }
    }

    #[test]
    fn a_small_svg_becomes_a_picture() {
        let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="20"><rect width="40" height="20" fill="red"/></svg>"#;
        let img = svg_to_image(svg, 80).unwrap();
        assert_eq!(img.dimensions(), (80, 40));
        assert_eq!(img.get_pixel(10, 10).0, [255, 0, 0, 255]);
        assert!(svg_to_image(b"nope", 80).is_none());
    }
}
