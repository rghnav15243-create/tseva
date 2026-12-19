//! Ready-made event frames, in landscape and portrait, with Hebrew text to start from.

use super::project::{Frame, Fx, Kind, Layer};
use super::shapes::{DAVID, HEART, SPARKLE, STAR};

struct T {
    name: &'static str,
    category: &'static str,
    bg: [u8; 3],
    accent: [u8; 3],
    text: [u8; 3],
    outline: [u8; 3],
    right: &'static str,
    bottom: &'static str,
    corner: u8,
    scatter: u8,
    glitter: bool,
}

const TEMPLATES: [T; 6] = [
    T { name: "Bar Mitzvah", category: "Events", bg: [22, 40, 105], accent: [232, 192, 84], text: [255, 255, 255], outline: [22, 40, 105], right: "מזל טוב", bottom: "בר מצווה ל{name}", corner: DAVID, scatter: SPARKLE, glitter: true },
    T { name: "Bat Mitzvah", category: "Events", bg: [122, 38, 112], accent: [250, 196, 210], text: [255, 255, 255], outline: [122, 38, 112], right: "מזל טוב", bottom: "בת מצווה ל{name}", corner: HEART, scatter: SPARKLE, glitter: true },
    T { name: "Wedding", category: "Events", bg: [250, 245, 238], accent: [196, 158, 78], text: [90, 70, 40], outline: [250, 245, 238], right: "מזל טוב", bottom: "{name}", corner: HEART, scatter: SPARKLE, glitter: false },
    T { name: "Birthday", category: "Events", bg: [255, 118, 60], accent: [255, 236, 120], text: [255, 255, 255], outline: [190, 70, 20], right: "יום הולדת שמח", bottom: "{name}", corner: STAR, scatter: STAR, glitter: false },
    T { name: "Brit and baby", category: "Events", bg: [150, 202, 236], accent: [255, 255, 255], text: [40, 80, 130], outline: [255, 255, 255], right: "ברוך הבא", bottom: "{name}", corner: STAR, scatter: HEART, glitter: false },
    T { name: "Elegant plain", category: "Events", bg: [255, 255, 255], accent: [190, 160, 90], text: [60, 60, 60], outline: [255, 255, 255], right: "{event}", bottom: "{name}", corner: STAR, scatter: SPARKLE, glitter: false },
];

fn text(name: &str, s: &str, size: f32, col: [u8; 3], outline: [u8; 3], align: u8, x: f32, y: f32, w: f32, h: f32) -> Layer {
    let mut l = Layer::new(name, Kind::Text { text: s.into(), size, color: col, align, bold: true }, x, y, w, h);
    l.fx = Fx { outline: size * 0.07, outline_color: outline, shadow: 0.5, shadow_blur: 0.8, ..Fx::default() };
    l
}

fn build(t: &T, land: bool) -> Frame {
    let (w, h) = if land { (105.0, 74.0) } else { (74.0, 105.0) };
    // The photo area, and the strips for the date line (top) and the name (bottom).
    let (px, py, pw, ph) = if land { (9.0, 14.0, w - 18.0, h - 34.0) } else { (7.0, 20.0, w - 14.0, h - 44.0) };
    let mut layers = vec![
        Layer::new("Background", Kind::Rect { fill: Some(t.bg), stroke: t.bg, width: 0.0, radius: 0.0, inside: true }, -5.0, -5.0, w + 10.0, h + 10.0),
        Layer::new("Border", Kind::Border { style: if t.glitter { 5 } else { 1 }, color: t.accent, color2: [255, 255, 255], width: 0.5, inset: 2.0, radius: 1.5, seed: 7 }, 0.0, 0.0, w, h),
        Layer::new("Inner border", Kind::Border { style: 0, color: t.accent, color2: t.accent, width: 0.25, inset: 3.6, radius: 0.5, seed: 1 }, 0.0, 0.0, w, h),
        Layer::new("Sparkles", Kind::Scatter { shape: t.scatter, count: 26, min: 1.4, max: 3.4, rot: 25.0, color: t.accent, seed: 11 }, 3.0, 3.0, w - 6.0, h - 6.0),
        Layer::new("Photo", Kind::Photo { radius: 0.0 }, px, py, pw, ph),
        Layer::new("Photo frame", Kind::Rect { fill: None, stroke: t.accent, width: 0.5, radius: 0.0, inside: false }, px, py, pw, ph),
    ];
    let corner = |name: &str, x: f32, y: f32| {
        Layer::new(name, Kind::Shape { shape: t.corner, points: 5, fill: Some(t.accent), stroke: t.accent, width: 0.0, dash: 0, rot: 0.0 }, x, y, 7.0, 7.0)
    };
    layers.push(corner("Corner left", 4.5, h - 10.5));
    layers.push(corner("Corner right", w - 11.5, h - 10.5));
    let head = if land { 5.0 } else { 7.0 };
    layers.push(text("Date", "{date}", 5.2, t.text, t.outline, 0, 6.0, 4.0, w * 0.4, head + 1.5));
    layers.push(text("Greeting", t.right, 5.0, t.accent, t.outline, 2, w * 0.45, 4.0, w * 0.55 - 6.0, head + 1.5));
    layers.push(text("Name line", t.bottom, if land { 7.5 } else { 7.0 }, t.text, t.outline, 1, 12.0, py + ph + 1.5, w - 24.0, if land { 14.0 } else { 16.0 }));
    Frame { id: 0, name: format!("{} ({})", t.name, if land { "landscape" } else { "portrait" }), category: t.category.into(), layers, design: (w, h), landscape_variant: None }
}

/// Frames with several photo areas: a strip of three and a 2 x 2 collage (portrait).
pub fn multi() -> Vec<Frame> {
    let white = Layer::new("Background", Kind::Rect { fill: Some([255, 255, 255]), stroke: [255, 255, 255], width: 0.0, radius: 0.0, inside: true }, -5.0, -5.0, 84.0, 115.0);
    let photo = |n: usize, x: f32, y: f32, w: f32, h: f32| Layer::new(&format!("Photo {n}"), Kind::Photo { radius: 0.0 }, x, y, w, h);
    let mut strip = vec![white.clone()];
    for i in 0..3 {
        strip.push(photo(i + 1, 5.0, 5.0 + i as f32 * 31.0, 64.0, 29.0));
    }
    let mut collage = vec![white];
    for i in 0..4 {
        collage.push(photo(i + 1, 4.0 + (i % 2) as f32 * 33.0, 4.0 + (i / 2) as f32 * 47.0, 33.0 - 1.0, 46.0));
    }
    let mk = |name: &str, layers| Frame { id: 0, name: name.into(), category: "Collage".into(), layers, design: (74.0, 105.0), landscape_variant: None };
    vec![mk("Strip (3 photos)", strip), mk("Collage (4 photos)", collage)]
}

/// All ready-made frames: each style in portrait and landscape.
pub fn all() -> Vec<Frame> {
    TEMPLATES.iter().flat_map(|t| [build(t, false), build(t, true)]).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_template_has_one_photo_area_inside_the_frame() {
        for f in all() {
            let photos: Vec<_> = f.layers.iter().filter(|l| matches!(l.kind, Kind::Photo { .. })).collect();
            assert_eq!(photos.len(), 1, "{}", f.name);
            let p = photos[0];
            assert!(p.x >= 0.0 && p.y >= 0.0 && p.x + p.w <= f.design.0 && p.y + p.h <= f.design.1, "{}", f.name);
        }
        assert_eq!(all().len(), 12);
        let m = multi();
        assert_eq!(m[0].layers.iter().filter(|l| matches!(l.kind, Kind::Photo { .. })).count(), 3);
        assert_eq!(m[1].layers.iter().filter(|l| matches!(l.kind, Kind::Photo { .. })).count(), 4);
    }
}
