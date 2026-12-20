//! Draws a finished magnet: background, frame layers and the cropped photo, at any pixel
//! size. Used for the grid previews (small, fast) and for export and printing (full size).
//! Shapes are anti-aliased with distance fields; only the part of the picture that is
//! visible is ever resampled.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex};

use ab_glyph::{Font, FontRef, PxScale, ScaleFont};
use image::{imageops, imageops::FilterType, RgbImage, RgbaImage};

use super::project::{Crop, Frame, FrameLib, Kind, Layer, Magnet, Project};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Part {
    /// Everything.
    All,
    /// Only the layers below the photo (transparent elsewhere).
    Under,
    /// Only the layers above the photo.
    Over,
}

/// Everything needed to draw one magnet, owned, so it can go to a worker thread.
#[derive(Clone, Debug)]
pub struct Spec {
    pub size: (f32, f32),
    pub bleed: f32,
    pub bg: [u8; 3],
    pub radius: f32,
    pub layers: Vec<Layer>,
    pub crop: Crop,
    pub name: String,
    pub date: String,
    pub event: String,
    /// The canvas includes the bleed (export, print); else just the trim area.
    pub with_bleed: bool,
    pub part: Part,
    /// Photos for the photo areas after the first.
    pub extras: Vec<super::project::PhotoKey>,
    /// Normalise the exposure of the photo.
    pub auto_exp: bool,
    /// Enlarge with a sharper filter.
    pub upscale: bool,
    /// The project's colour LUT, applied to the photo.
    pub lut: Option<Arc<super::lut::Lut>>,
}

impl Spec {
    pub fn new(p: &Project, m: &Magnet, lib: &FrameLib, with_bleed: bool, part: Part) -> Self {
        let s = p.settings_of(m);
        let size = s.size();
        let frame = frame_of(m, lib);
        Self {
            size,
            bleed: s.bleed,
            bg: s.bg,
            radius: s.radius,
            layers: frame.map(|f| scale_frame(f, size)).unwrap_or_default(),
            crop: m.crop,
            name: if m.caption.is_empty() { m.stem() } else { m.caption.clone() },
            date: super::project::format_date(&p.date, &p.date_fmt),
            event: p.event.clone(),
            with_bleed,
            part,
            extras: m.extra.iter().map(|(p, e)| super::project::PhotoKey { path: p.clone(), edit: e.clone() }).collect(),
            auto_exp: m.auto_exp,
            upscale: m.upscale,
            lut: super::lut::cached(&p.lut_path),
        }
    }

    /// The area (mm) of the first photo placeholder, or the whole magnet (with bleed).
    pub fn photo_rect(&self) -> (f32, f32, f32, f32) {
        match self.layers.iter().find(|l| l.visible && matches!(l.kind, Kind::Photo { .. })) {
            Some(l) => (l.x, l.y, l.w, l.h),
            None => (-self.bleed, -self.bleed, self.size.0 + 2.0 * self.bleed, self.size.1 + 2.0 * self.bleed),
        }
    }

}

pub fn frame_of<'a>(m: &'a Magnet, lib: &'a FrameLib) -> Option<&'a Frame> {
    // A landscape photo uses the frame's landscape variant when it has one.
    m.detached.as_ref().or_else(|| m.frame.and_then(|id| lib.get(id)).map(|f| if m.land { f.landscape_variant.and_then(|v| lib.get(v)).unwrap_or(f) } else { f }))
}

/// The frame's layers moved and scaled from the size it was drawn for to `size`.
pub fn scale_frame(f: &Frame, size: (f32, f32)) -> Vec<Layer> {
    let (sx, sy) = (size.0 / f.design.0.max(1.0), size.1 / f.design.1.max(1.0));
    if (sx - 1.0).abs() < 1e-4 && (sy - 1.0).abs() < 1e-4 {
        return f.layers.clone();
    }
    let k = sx.min(sy);
    f.layers
        .iter()
        .map(|l| {
            let mut l = l.clone();
            l.x *= sx;
            l.y *= sy;
            l.w *= sx;
            l.h *= sy;
            match &mut l.kind {
                Kind::Text { size, .. } => *size *= k,
                Kind::Rect { width, radius, .. } => (*width, *radius) = (*width * k, *radius * k),
                Kind::Shadow { blur, dx, dy, radius, .. } => (*blur, *dx, *dy, *radius) = (*blur * k, *dx * k, *dy * k, *radius * k),
                Kind::Photo { radius } => *radius *= k,
                Kind::Image { .. } | Kind::Element { .. } => {}
                Kind::Shape { width, .. } => *width *= k,
                Kind::Border { width, inset, radius, .. } => (*width, *inset, *radius) = (*width * k, *inset * k, *radius * k),
                Kind::Scatter { min, max, .. } => (*min, *max) = (*min * k, *max * k),
            }
            l.fx.outline *= k;
            l.fx.spacing *= k;
            l
        })
        .collect()
}

pub fn expand_tokens(s: &str, spec: &Spec) -> String {
    s.replace("{name}", &spec.name).replace("{date}", &spec.date).replace("{event}", &spec.event)
}

// ------------------------------------------------------------------ crop maths

/// The photo (after turning) as the crop sees it: width and height of the turned picture.
pub fn turned_dims(w: u32, h: u32, crop: &Crop) -> (u32, u32) {
    if crop.rot % 2 == 1 { (h, w) } else { (w, h) }
}

/// The visible window of a photo in a placeholder: centre and size, 0..1 of the photo.
pub fn window(iw: f32, ih: f32, pw: f32, ph: f32, crop: &Crop) -> (f32, f32, f32, f32) {
    if crop.fit || crop.stretch {
        return (0.5, 0.5, 1.0, 1.0);
    }
    let (ia, pa) = (iw / ih.max(1.0), pw / ph.max(1.0));
    let (vw, vh) = if pa > ia { (1.0, ia / pa) } else { (pa / ia, 1.0) };
    let z = crop.zoom.clamp(1.0, 20.0);
    let (vw, vh) = (vw / z, vh / z);
    let cx = crop.cx.clamp(vw / 2.0, 1.0 - vw / 2.0);
    let cy = crop.cy.clamp(vh / 2.0, 1.0 - vh / 2.0);
    (cx, cy, vw, vh)
}

/// Where the whole photo sits in the placeholder in fit mode (mm, same units as the area).
pub fn fit_rect(iw: f32, ih: f32, area: (f32, f32, f32, f32)) -> (f32, f32, f32, f32) {
    let s = (area.2 / iw.max(1.0)).min(area.3 / ih.max(1.0));
    let (w, h) = (iw * s, ih * s);
    (area.0 + (area.2 - w) / 2.0, area.1 + (area.3 - h) / 2.0, w, h)
}

/// Turns and flips a photo as the crop says.
pub fn orient<'a>(img: &'a RgbImage, crop: &Crop) -> std::borrow::Cow<'a, RgbImage> {
    if crop.rot % 4 == 0 && !crop.flip {
        return std::borrow::Cow::Borrowed(img);
    }
    let mut i = match crop.rot % 4 {
        1 => imageops::rotate90(img),
        2 => imageops::rotate180(img),
        3 => imageops::rotate270(img),
        _ => img.clone(),
    };
    if crop.flip {
        imageops::flip_horizontal_in_place(&mut i);
    }
    std::borrow::Cow::Owned(i)
}

/// A box (0..1 of the unturned photo) as it lies after the crop's turn and flip.
pub fn orient_box(b: [f32; 4], crop: &Crop) -> [f32; 4] {
    let [x, y, w, h] = b;
    let (mut x, y, w, h) = match crop.rot % 4 {
        1 => (1.0 - y - h, x, h, w),
        2 => (1.0 - x - w, 1.0 - y - h, w, h),
        3 => (y, 1.0 - x - w, h, w),
        _ => (x, y, w, h),
    };
    if crop.flip {
        x = 1.0 - x - w;
    }
    [x, y, w, h]
}

// ------------------------------------------------------------------ pixels

#[inline]
pub(super) fn blend(img: &mut RgbaImage, x: i32, y: i32, rgb: [u8; 3], a: f32) {
    if a <= 0.0 || x < 0 || y < 0 || x >= img.width() as i32 || y >= img.height() as i32 {
        return;
    }
    let a = a.min(1.0);
    let p = img.get_pixel_mut(x as u32, y as u32);
    let da = p[3] as f32 / 255.0;
    let oa = a + da * (1.0 - a);
    if oa <= 0.0 {
        return;
    }
    for c in 0..3 {
        p[c] = ((rgb[c] as f32 * a + p[c] as f32 * da * (1.0 - a)) / oa + 0.5) as u8;
    }
    p[3] = (oa * 255.0 + 0.5) as u8;
}

#[inline]
fn rr_sdf(px: f32, py: f32, cx: f32, cy: f32, hw: f32, hh: f32, r: f32) -> f32 {
    let r = r.min(hw).min(hh).max(0.0);
    let (qx, qy) = ((px - cx).abs() - (hw - r), (py - cy).abs() - (hh - r));
    (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt() + qx.max(qy).min(0.0) - r
}

#[inline]
fn cover(d: f32) -> f32 {
    (0.5 - d).clamp(0.0, 1.0)
}

/// Mapping between millimetres and canvas pixels.
#[derive(Clone, Copy)]
struct Map {
    ox: f32,
    oy: f32,
    sx: f32,
    sy: f32,
}

impl Map {
    fn rect(&self, x: f32, y: f32, w: f32, h: f32) -> (f32, f32, f32, f32) {
        ((x - self.ox) * self.sx, (y - self.oy) * self.sy, w * self.sx, h * self.sy)
    }
    fn k(&self) -> f32 {
        (self.sx + self.sy) / 2.0
    }
}

/// Draws a layer through `draw`, with its glow and drop shadow behind it. The layer is
/// painted on a small see-through picture first, so the effects follow its exact outline.
fn with_fx(img: &mut RgbaImage, m: Map, l: &Layer, draw: impl Fn(&mut RgbaImage, Map)) {
    let fx = l.fx;
    if fx.shadow <= 0.0 && fx.glow <= 0.0 {
        return draw(img, m);
    }
    let k = m.k();
    let (x, y, w, h) = m.rect(l.x, l.y, l.w, l.h);
    let pad = ((fx.shadow.abs() + fx.shadow_blur * 2.0 + fx.glow * 2.0 + fx.outline) * k + w.max(h) * 0.25 * (fx.arc != 0.0) as u8 as f32 + 6.0).ceil();
    let (rx0, ry0) = (((x - pad).floor() as i32).max(0), ((y - pad).floor() as i32).max(0));
    let (rx1, ry1) = (((x + w + pad).ceil() as i32).min(img.width() as i32), ((y + h + pad).ceil() as i32).min(img.height() as i32));
    if rx1 <= rx0 || ry1 <= ry0 {
        return;
    }
    let (rw, rh) = ((rx1 - rx0) as u32, (ry1 - ry0) as u32);
    let mut tmp = RgbaImage::new(rw, rh);
    draw(&mut tmp, Map { ox: m.ox + rx0 as f32 / m.sx, oy: m.oy + ry0 as f32 / m.sy, sx: m.sx, sy: m.sy });
    let halo = |blur_px: f32, gain: f32, col: [u8; 3], dx: i32, dy: i32, img: &mut RgbaImage| {
        let mut mask = RgbaImage::new(rw, rh);
        for (a, b) in tmp.pixels().zip(mask.pixels_mut()) {
            *b = image::Rgba([col[0], col[1], col[2], a[3]]);
        }
        if blur_px > 0.3 {
            mask = image::imageops::blur(&mask, blur_px);
        }
        for (px, py, p) in mask.enumerate_pixels() {
            let a = (p[3] as f32 / 255.0 * gain).min(1.0) * l.opacity;
            blend(img, rx0 + px as i32 + dx, ry0 + py as i32 + dy, col, a);
        }
    };
    if fx.glow > 0.0 {
        halo(fx.glow * k * 0.6, 2.2, fx.glow_color, 0, 0, img);
    }
    if fx.shadow > 0.0 {
        let d = (fx.shadow * k * 0.7).round() as i32;
        halo(fx.shadow_blur * k * 0.6, 1.0, fx.shadow_color, d, d, img);
    }
    for (px, py, p) in tmp.enumerate_pixels() {
        if p[3] > 0 {
            blend(img, rx0 + px as i32, ry0 + py as i32, [p[0], p[1], p[2]], p[3] as f32 / 255.0);
        }
    }
}

fn draw_rect(img: &mut RgbaImage, m: Map, l: &Layer, fill: Option<[u8; 3]>, stroke: [u8; 3], width: f32, radius: f32, inside: bool) {
    let (x, y, w, h) = m.rect(l.x, l.y, l.w, l.h);
    let (cx, cy, hw, hh) = (x + w / 2.0, y + h / 2.0, w / 2.0, h / 2.0);
    let (r, b) = (radius * m.k(), width * m.k());
    let grow = if inside { 1.0 } else { b + 1.0 };
    let (x0, x1) = (((x - grow).floor() as i32).max(0), ((x + w + grow).ceil() as i32).min(img.width() as i32));
    let (y0, y1) = (((y - grow).floor() as i32).max(0), ((y + h + grow).ceil() as i32).min(img.height() as i32));
    for py in y0..y1 {
        for px in x0..x1 {
            let d = rr_sdf(px as f32 + 0.5, py as f32 + 0.5, cx, cy, hw, hh, r);
            if let Some(f) = fill {
                blend(img, px, py, f, cover(d) * l.opacity);
            }
            if b > 0.0 {
                let ring = if inside { cover(d) - cover(d + b) } else { cover(d - b) - cover(d) };
                blend(img, px, py, stroke, ring.max(0.0) * l.opacity);
            }
        }
    }
}

fn draw_shadow(img: &mut RgbaImage, m: Map, l: &Layer, color: [u8; 3], blur: f32, dx: f32, dy: f32, radius: f32) {
    let (x, y, w, h) = m.rect(l.x + dx, l.y + dy, l.w, l.h);
    let (cx, cy, hw, hh) = (x + w / 2.0, y + h / 2.0, w / 2.0, h / 2.0);
    let (r, bl) = (radius * m.k(), (blur * m.k()).max(0.5));
    let s = bl / 3.0;
    let grow = bl * 2.0 + 2.0;
    let (x0, x1) = (((x - grow).floor() as i32).max(0), ((x + w + grow).ceil() as i32).min(img.width() as i32));
    let (y0, y1) = (((y - grow).floor() as i32).max(0), ((y + h + grow).ceil() as i32).min(img.height() as i32));
    for py in y0..y1 {
        for px in x0..x1 {
            let d = rr_sdf(px as f32 + 0.5, py as f32 + 0.5, cx, cy, hw, hh, r);
            let a = 1.0 / (1.0 + (d / s).exp());
            blend(img, px, py, color, a * 0.45 * l.opacity);
        }
    }
}

static FONT_BYTES: LazyLock<Option<Vec<u8>>> = LazyLock::new(tseva_develop::find_watermark_font);

fn font() -> Option<FontRef<'static>> {
    FONT_BYTES.as_ref().and_then(|b| FontRef::try_from_slice(b).ok())
}

/// Width of a text line in pixels at `size` px.
fn line_width(f: &FontRef, size: f32, s: &str, bold: bool) -> f32 {
    let sf = f.as_scaled(PxScale::from(size));
    let mut x = 0.0;
    let mut prev = None;
    for c in s.chars() {
        let id = sf.glyph_id(c);
        if let Some(p) = prev {
            x += sf.kern(p, id);
        }
        x += sf.h_advance(id);
        prev = Some(id);
    }
    x + if bold { size / 24.0 } else { 0.0 }
}

/// Greedy word wrap to `max` pixels.
fn wrap(f: &FontRef, size: f32, text: &str, max: f32, bold: bool) -> Vec<String> {
    let mut lines = Vec::new();
    for para in text.split('\n') {
        let mut cur = String::new();
        for word in para.split(' ') {
            let trial = if cur.is_empty() { word.to_string() } else { format!("{cur} {word}") };
            if cur.is_empty() || line_width(f, size, &trial, bold) <= max {
                cur = trial;
            } else {
                lines.push(std::mem::take(&mut cur));
                cur = word.to_string();
            }
        }
        lines.push(cur);
    }
    lines
}

fn draw_text(img: &mut RgbaImage, m: Map, l: &Layer, spec: &Spec, text: &str, size_mm: f32, color: [u8; 3], align: u8, bold: bool) {
    let Some(f) = super::fonts::named(&l.font).or_else(font) else { return };
    let text = expand_tokens(text, spec);
    if text.trim().is_empty() {
        return;
    }
    let (x, y, w, h) = m.rect(l.x, l.y, l.w, l.h);
    let size = (size_mm * m.k()).max(3.0);
    let sf = f.as_scaled(PxScale::from(size));
    let lh = (sf.height() + sf.line_gap()) * if l.fx.line > 0.0 { l.fx.line } else { 1.0 };
    let spacing = l.fx.spacing * m.k();
    let ring = (l.fx.outline * m.k()).max(0.0);
    if l.fx.arc != 0.0 {
        return draw_arc_text(img, m, l, &f, &text, size, color, bold);
    }
    let lines = wrap(&f, size, &text, w, bold);
    // Hebrew and Arabic text is turned into the order it is seen in, and sits on the right.
    let align = if align == 0 && super::bidi::is_rtl(&text) { 2 } else { align };
    // Vertically centred in the layer's box.
    let top = y + (h - lh * lines.len() as f32) / 2.0;
    for (li, line) in lines.iter().enumerate() {
        let shown = super::bidi::visual(line);
        let line = &shown;
        let lw = line_width(&f, size, line, bold);
        let mut gx = match align {
            0 => x,
            2 => x + w - lw,
            _ => x + (w - lw) / 2.0,
        };
        let base = top + sf.ascent() + li as f32 * lh;
        let mut prev = None;
        for c in line.chars() {
            let id = sf.glyph_id(c);
            if let Some(p) = prev {
                gx += sf.kern(p, id);
            }
            // The outline: the letter stamped around its place, under the letter itself.
            if ring > 0.0 {
                for step in 0..12 {
                    let a = step as f32 * std::f32::consts::TAU / 12.0;
                    for pass in 0..if bold { 2 } else { 1 } {
                        let g = id.with_scale_and_position(size, ab_glyph::point(gx + pass as f32 * size / 24.0 + a.cos() * ring, base + a.sin() * ring));
                        if let Some(o) = f.outline_glyph(g) {
                            let b = o.px_bounds();
                            o.draw(|gx, gy, cov| blend(img, b.min.x as i32 + gx as i32, b.min.y as i32 + gy as i32, l.fx.outline_color, cov * l.opacity));
                        }
                    }
                }
            }
            for pass in 0..if bold { 2 } else { 1 } {
                let g = id.with_scale_and_position(size, ab_glyph::point(gx + pass as f32 * size / 24.0, base));
                if let Some(o) = f.outline_glyph(g) {
                    let b = o.px_bounds();
                    o.draw(|gx, gy, cov| blend(img, b.min.x as i32 + gx as i32, b.min.y as i32 + gy as i32, color, cov * l.opacity));
                }
            }
            gx += sf.h_advance(id) + spacing;
            prev = Some(id);
        }
    }
}

/// One line of text bent along a circle: each letter is drawn on its own and turned.
#[allow(clippy::too_many_arguments)]
fn draw_arc_text(img: &mut RgbaImage, m: Map, l: &Layer, f: &FontRef, text: &str, size: f32, color: [u8; 3], bold: bool) {
    let (x, y, w, h) = m.rect(l.x, l.y, l.w, l.h);
    let shown = super::bidi::visual(&text.replace('\n', " "));
    let sf = f.as_scaled(PxScale::from(size));
    let spacing = l.fx.spacing * m.k();
    let ring = (l.fx.outline * m.k()).max(0.0);
    let total = line_width(f, size, &shown, bold) + spacing * shown.chars().count() as f32;
    let span = l.fx.arc.abs().to_radians().clamp(0.05, 5.5);
    let r = total / span;
    let up = l.fx.arc > 0.0;
    let (cx, mid) = (x + w / 2.0, y + h / 2.0);
    let base = mid + (sf.ascent() + sf.descent()) / 2.0;
    // Centre of the circle: below the line when it arches up, above when it curves down.
    let cy = if up { base + r } else { base - r };
    let mut pen = -total / 2.0;
    for c in shown.chars() {
        let id = sf.glyph_id(c);
        let adv = sf.h_advance(id);
        let theta = (pen + adv / 2.0) / r;
        pen += adv + spacing;
        let (px, py, rot) = if up { (cx + r * theta.sin(), cy - r * theta.cos(), theta) } else { (cx + r * theta.sin(), cy + r * theta.cos(), -theta) };
        // The letter on its own picture.
        let g = (adv + ring * 2.0 + size * 0.3).ceil() as u32 + 2;
        let gh = (size * 1.6 + ring * 2.0).ceil() as u32 + 2;
        let mut tile = RgbaImage::new(g, gh);
        let (ox, oy) = ((g as f32 - adv) / 2.0, size * 0.3 + ring);
        let mut stamp = |dx: f32, dy: f32, col: [u8; 3]| {
            for pass in 0..if bold { 2 } else { 1 } {
                let gl = id.with_scale_and_position(size, ab_glyph::point(ox + dx + pass as f32 * size / 24.0, oy + sf.ascent() + dy));
                if let Some(o) = f.outline_glyph(gl) {
                    let b = o.px_bounds();
                    o.draw(|gx, gy, cov| blend(&mut tile, b.min.x as i32 + gx as i32, b.min.y as i32 + gy as i32, col, cov));
                }
            }
        };
        if ring > 0.0 {
            for step in 0..12 {
                let a = step as f32 * std::f32::consts::TAU / 12.0;
                stamp(a.cos() * ring, a.sin() * ring, l.fx.outline_color);
            }
        }
        stamp(0.0, 0.0, color);
        // The tile's anchor is the middle of the letter on the baseline; it lands on the arc.
        let (ax, ay) = (g as f32 / 2.0, oy + sf.ascent());
        let reach = ((g * g + gh * gh) as f32).sqrt().ceil() as i32;
        let (s, co) = rot.sin_cos();
        for dy in -reach..=reach {
            for dx in -reach..=reach {
                let (fx_, fy_) = (dx as f32, dy as f32);
                // Back into the tile: turn the other way.
                let (u, v) = (fx_ * co + fy_ * s + ax, -fx_ * s + fy_ * co + ay);
                if u < 0.0 || v < 0.0 || u >= g as f32 - 1.0 || v >= gh as f32 - 1.0 {
                    continue;
                }
                let (u0, v0) = (u.floor() as u32, v.floor() as u32);
                let (fu, fv) = (u - u0 as f32, v - v0 as f32);
                let q = |a: u32, b: u32| tile.get_pixel(a, b).0.map(|c| c as f32);
                let (p00, p10, p01, p11) = (q(u0, v0), q(u0 + 1, v0), q(u0, v0 + 1), q(u0 + 1, v0 + 1));
                let mix = |i: usize| (p00[i] * (1.0 - fu) + p10[i] * fu) * (1.0 - fv) + (p01[i] * (1.0 - fu) + p11[i] * fu) * fv;
                let a = mix(3) / 255.0;
                if a > 0.0 {
                    blend(img, (px + fx_).round() as i32, (py + fy_).round() as i32, [mix(0) as u8, mix(1) as u8, mix(2) as u8], a * l.opacity);
                }
            }
        }
    }
}

/// Writes a small guest number into the bottom bleed strip of a print image: it is cut
/// away with the bleed, so it never shows on the finished magnet.
pub fn stamp_number(img: &mut image::RgbImage, n: u32, bleed_px: f32) {
    let band = bleed_px.floor();
    if band < 8.0 {
        return;
    }
    let Some(f) = font() else { return };
    let size = band * 0.8;
    let text = n.to_string();
    let w = line_width(&f, size, &text, false);
    let sf = f.as_scaled(PxScale::from(size));
    let (iw, ih) = img.dimensions();
    let pad = size * 0.35;
    let cx = iw as f32 / 2.0;
    let (x0, x1) = (((cx - w / 2.0 - pad).max(0.0)) as u32, ((cx + w / 2.0 + pad) as u32).min(iw));
    let y0 = ih.saturating_sub(band as u32);
    for y in y0..ih {
        for x in x0..x1 {
            img.put_pixel(x, y, image::Rgb([255, 255, 255]));
        }
    }
    let base = y0 as f32 + (band - sf.height()) / 2.0 + sf.ascent();
    let mut gx = cx - w / 2.0;
    for c in text.chars() {
        let id = sf.glyph_id(c);
        let g = id.with_scale_and_position(size, ab_glyph::point(gx, base));
        if let Some(o) = f.outline_glyph(g) {
            let b = o.px_bounds();
            o.draw(|px, py, cov| {
                let (x, y) = (b.min.x as i32 + px as i32, b.min.y as i32 + py as i32);
                if x >= 0 && y >= 0 && (x as u32) < iw && (y as u32) < ih {
                    let p = img.get_pixel_mut(x as u32, y as u32);
                    for ch in p.0.iter_mut() {
                        *ch = (*ch as f32 * (1.0 - cov) + 20.0 * cov) as u8;
                    }
                }
            });
        }
        gx += sf.h_advance(id);
    }
}

type ImgCache = Mutex<HashMap<String, Option<Arc<RgbaImage>>>>;
static IMAGES: LazyLock<ImgCache> = LazyLock::new(Default::default);
static SIZED: LazyLock<Mutex<HashMap<(String, u32, u32), Arc<RgbaImage>>>> = LazyLock::new(Default::default);

/// A PNG used by a frame, decoded once.
pub fn load_png(path: &str) -> Option<Arc<RgbaImage>> {
    let mut c = IMAGES.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(v) = c.get(path) {
        return v.clone();
    }
    let img = image::open(path).ok().map(|i| Arc::new(i.to_rgba8()));
    c.insert(path.to_string(), img.clone());
    img
}

fn draw_image(img: &mut RgbaImage, m: Map, l: &Layer, path: &str) {
    let Some(src) = load_png(path) else { return };
    let (x, y, w, h) = m.rect(l.x, l.y, l.w, l.h);
    let (dw, dh) = ((w.round() as u32).max(1), (h.round() as u32).max(1));
    let sized = {
        let key = (path.to_string(), dw, dh);
        let mut c = SIZED.lock().unwrap_or_else(|e| e.into_inner());
        if c.len() > 96 {
            c.clear();
        }
        match c.get(&key) {
            Some(s) => s.clone(),
            None => {
                let s = Arc::new(if (dw, dh) == src.dimensions() { (*src).clone() } else { imageops::resize(&*src, dw, dh, FilterType::Triangle) });
                c.insert(key, s.clone());
                s
            }
        }
    };
    let (x0, y0) = (x.round() as i32, y.round() as i32);
    for (sx, sy, p) in sized.enumerate_pixels() {
        if p[3] > 0 {
            blend(img, x0 + sx as i32, y0 + sy as i32, [p[0], p[1], p[2]], p[3] as f32 / 255.0 * l.opacity);
        }
    }
}

/// Draws the photo (turned already) into the placeholder `area` (px).
fn draw_photo(img: &mut RgbaImage, photo: &RgbImage, area: (f32, f32, f32, f32), radius: f32, crop: &Crop, opacity: f32, filter: FilterType, upscale: bool, lut: Option<&super::lut::Lut>) {
    let (iw, ih) = (photo.width() as f32, photo.height() as f32);
    let (ax, ay, aw, ah) = area;
    let (dest, src) = if crop.fit && !crop.stretch {
        (fit_rect(iw, ih, area), (0u32, 0u32, photo.width(), photo.height()))
    } else {
        let (cx, cy, vw, vh) = window(iw, ih, aw, ah, crop);
        let sx = (((cx - vw / 2.0) * iw).round().max(0.0) as u32).min(photo.width().saturating_sub(1));
        let sy = (((cy - vh / 2.0) * ih).round().max(0.0) as u32).min(photo.height().saturating_sub(1));
        let sw = ((vw * iw).round() as u32).clamp(1, photo.width() - sx);
        let sh = ((vh * ih).round() as u32).clamp(1, photo.height() - sy);
        ((ax, ay, aw, ah), (sx, sy, sw, sh))
    };
    let (dx, dy) = (dest.0.round() as i32, dest.1.round() as i32);
    let (dw, dh) = ((dest.2.round() as u32).max(1), (dest.3.round() as u32).max(1));
    let part = imageops::crop_imm(photo, src.0, src.1, src.2, src.3).to_image();
    let mut part = if part.dimensions() == (dw, dh) {
        part
    } else if upscale && dw > src.2 {
        // Too few pixels: the best filter, then a light sharpen to bring the edges back.
        imageops::unsharpen(&imageops::resize(&part, dw, dh, FilterType::Lanczos3), 0.7, 1)
    } else {
        imageops::resize(&part, dw, dh, filter)
    };
    if let Some(l) = lut {
        for p in part.pixels_mut() {
            p.0 = l.apply(p.0);
        }
    }
    let (cx, cy, hw, hh) = (ax + aw / 2.0, ay + ah / 2.0, aw / 2.0, ah / 2.0);
    for (x, y, p) in part.enumerate_pixels() {
        let (px, py) = (dx + x as i32, dy + y as i32);
        let a = if radius > 0.0 { cover(rr_sdf(px as f32 + 0.5, py as f32 + 0.5, cx, cy, hw, hh, radius)) } else { 1.0 };
        blend(img, px, py, [p[0], p[1], p[2]], a * opacity);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Quality {
    /// Grid and editor previews.
    Fast,
    /// Export and print.
    Best,
}

/// Draws the magnet at `w_px` × `h_px` (the canvas: trim only, or trim plus bleed).
/// A photo for a collage area, kept in a small cache so a sheet does not decode it again.
fn extra_photo(key: &super::project::PhotoKey, edge: u32) -> Option<std::sync::Arc<RgbImage>> {
    static CACHE: std::sync::Mutex<Vec<(super::project::PhotoKey, u32, std::sync::Arc<RgbImage>)>> = std::sync::Mutex::new(Vec::new());
    let edge = edge.clamp(300, 2400);
    if let Some(hit) = CACHE.lock().ok()?.iter().find(|(k, e, _)| k == key && *e >= edge) {
        return Some(hit.2.clone());
    }
    let p = std::sync::Arc::new(super::engine::load_photo(key, edge).ok()?.img);
    let mut c = CACHE.lock().ok()?;
    c.retain(|(k, _, _)| k != key);
    c.push((key.clone(), edge, p.clone()));
    if c.len() > 24 {
        c.remove(0);
    }
    Some(p)
}

pub fn render(spec: &Spec, photo: Option<&RgbImage>, w_px: u32, h_px: u32, q: Quality) -> RgbaImage {
    let b = if spec.with_bleed { spec.bleed } else { 0.0 };
    let (spanx, spany) = (spec.size.0 + 2.0 * b, spec.size.1 + 2.0 * b);
    let m = Map { ox: -b, oy: -b, sx: w_px as f32 / spanx, sy: h_px as f32 / spany };
    let mut img = RgbaImage::new(w_px, h_px);
    if spec.part == Part::All {
        let c = spec.bg;
        for p in img.pixels_mut() {
            *p = image::Rgba([c[0], c[1], c[2], 255]);
        }
    }
    let first_photo = spec.layers.iter().position(|l| l.visible && matches!(l.kind, Kind::Photo { .. }));
    let filter = if q == Quality::Fast { FilterType::Triangle } else { FilterType::Lanczos3 };
    let oriented = photo.map(|p| {
        let o = orient(p, &spec.crop);
        if spec.auto_exp { std::borrow::Cow::Owned(auto_levels(&o)) } else { o }
    });
    let draw_main = |img: &mut RgbaImage, area: (f32, f32, f32, f32), radius_mm: f32, opacity: f32| {
        if let Some(p) = &oriented {
            let a = m.rect(area.0, area.1, area.2, area.3);
            draw_photo(img, p, a, radius_mm * m.k(), &spec.crop, opacity, filter, spec.upscale, spec.lut.as_deref());
        }
    };
    // The photo's place in the layer order; without a photo layer it comes first, full size.
    let split = first_photo.unwrap_or(0);
    let want = |i: usize| match spec.part {
        Part::All => true,
        Part::Under => i < split,
        Part::Over => i > split || (first_photo.is_none() && i >= split),
    };
    if spec.part == Part::All && first_photo.is_none() {
        let a = spec.photo_rect();
        draw_main(&mut img, a, 0.0, 1.0);
    }
    for (i, l) in spec.layers.iter().enumerate() {
        if !l.visible {
            continue;
        }
        if Some(i) == first_photo {
            if spec.part != Part::Over && spec.part != Part::Under {
                let Kind::Photo { radius } = l.kind else { continue };
                draw_main(&mut img, (l.x, l.y, l.w, l.h), radius, l.opacity);
            } else if spec.part == Part::Under {
                // nothing: the editor draws the live photo here
            }
            continue;
        }
        if !want(i) {
            continue;
        }
        match &l.kind {
            // More placeholders show the same photo.
            Kind::Photo { radius } => {
                // The n-th photo area after the first shows the n-th extra photo, if given.
                // The editor's frame pieces draw given extras too, so a collage shows them live.
                let nth = spec.layers[..i].iter().filter(|p| p.visible && matches!(p.kind, Kind::Photo { .. })).count().saturating_sub(1);
                if spec.part == Part::All || spec.extras.get(nth).is_some_and(|k| !k.path.is_empty()) {
                    match spec.extras.get(nth).and_then(|k| extra_photo(k, w_px.max(h_px))) {
                        Some(p) => {
                            let o = orient(&p, &Crop::default());
                            draw_photo(&mut img, &o, m.rect(l.x, l.y, l.w, l.h), *radius * m.k(), &Crop::default(), l.opacity, filter, false, spec.lut.as_deref());
                        }
                        None => draw_main(&mut img, (l.x, l.y, l.w, l.h), *radius, l.opacity),
                    }
                }
            }
            Kind::Image { path } => draw_image(&mut img, m, l, path),
            Kind::Text { text, size, color, align, bold } => with_fx(&mut img, m, l, |t, m2| draw_text(t, m2, l, spec, text, *size, *color, *align, *bold)),
            Kind::Rect { fill, stroke, width, radius, inside } => draw_rect(&mut img, m, l, *fill, *stroke, *width, *radius, *inside),
            Kind::Shadow { color, blur, dx, dy, radius } => draw_shadow(&mut img, m, l, *color, *blur, *dx, *dy, *radius),
            Kind::Shape { shape, points, fill, stroke, width, dash, rot } => with_fx(&mut img, m, l, |t, m2| {
                super::shapes::draw_shape(t, m2.rect(l.x, l.y, l.w, l.h), *shape, *points as u32, *fill, *stroke, *width * m2.k(), *dash, *rot, l.opacity)
            }),
            Kind::Border { style, color, color2, width, inset, radius, seed } => {
                super::shapes::draw_border(&mut img, m.rect(l.x, l.y, l.w, l.h), *style, *color, *color2, *width * m.k(), *inset * m.k(), *radius * m.k(), *seed, l.opacity)
            }
            Kind::Element { name, color, color2 } => with_fx(&mut img, m, l, |t, m2| super::shapes::draw_element(t, m2.rect(l.x, l.y, l.w, l.h), name, *color, *color2, l.opacity)),
            Kind::Scatter { shape, count, min, max, rot, color, seed } => {
                let keep: Vec<_> = spec.layers.iter().filter(|p| p.visible && matches!(p.kind, Kind::Photo { .. })).map(|p| m.rect(p.x, p.y, p.w, p.h)).collect();
                super::shapes::draw_scatter(&mut img, m.rect(l.x, l.y, l.w, l.h), *shape, *count as u32, (*min * m.k(), *max * m.k()), *rot, *color, *seed, &keep, l.opacity)
            }
        }
    }
    if spec.part == Part::All && !spec.with_bleed && spec.radius > 0.0 {
        let r = spec.radius * m.k();
        let (cx, cy) = (w_px as f32 / 2.0, h_px as f32 / 2.0);
        for y in 0..h_px.min(r.ceil() as u32 + 1).max(1) {
            for x in 0..w_px {
                // Only the corner bands can be outside the rounded shape.
                let in_band = (x as f32) < r + 1.0 || (x as f32) > w_px as f32 - r - 1.0;
                if !in_band {
                    continue;
                }
                for yy in [y, h_px - 1 - y] {
                    let a = cover(rr_sdf(x as f32 + 0.5, yy as f32 + 0.5, cx, cy, cx, cy, r));
                    let p = img.get_pixel_mut(x, yy);
                    p[3] = (p[3] as f32 * a) as u8;
                }
            }
        }
    }
    img
}

/// A quick exposure fix: stretches the tones between the 1st and 99.5th percentile, then
/// lifts or lowers the middle so the average sits near a pleasant 45 %.
pub fn auto_levels(img: &RgbImage) -> RgbImage {
    let mut hist = [0u32; 256];
    let step = ((img.width() as usize * img.height() as usize) / 40000).max(1);
    let mut n = 0u32;
    for p in img.pixels().step_by(step) {
        let l = (p[0] as u32 * 54 + p[1] as u32 * 183 + p[2] as u32 * 19) >> 8;
        hist[l.min(255) as usize] += 1;
        n += 1;
    }
    if n == 0 {
        return img.clone();
    }
    let pct = |q: f32| {
        let want = (n as f32 * q) as u32;
        let mut acc = 0;
        for (i, h) in hist.iter().enumerate() {
            acc += h;
            if acc > want {
                return i as f32;
            }
        }
        255.0
    };
    let (lo, hi) = (pct(0.01), pct(0.995));
    if hi - lo < 24.0 {
        return img.clone();
    }
    let mean: f32 = hist.iter().enumerate().map(|(i, h)| ((i as f32 - lo) / (hi - lo)).clamp(0.0, 1.0) * *h as f32).sum::<f32>() / n as f32;
    let g = if mean > 0.02 && mean < 0.98 { (0.45f32.ln() / mean.ln()).clamp(0.6, 1.6) } else { 1.0 };
    let lut: Vec<u8> = (0..256).map(|v| (((v as f32 - lo) / (hi - lo)).clamp(0.0, 1.0).powf(g) * 255.0 + 0.5) as u8).collect();
    let mut out = img.clone();
    for p in out.pixels_mut() {
        for c in p.0.iter_mut() {
            *c = lut[*c as usize];
        }
    }
    out
}

/// Flattens on the magnet's background colour.
pub fn flatten(img: &RgbaImage, bg: [u8; 3]) -> RgbImage {
    let mut out = RgbImage::new(img.width(), img.height());
    for (o, p) in out.pixels_mut().zip(img.pixels()) {
        let a = p[3] as f32 / 255.0;
        for c in 0..3 {
            o[c] = (p[c] as f32 * a + bg[c] as f32 * (1.0 - a) + 0.5) as u8;
        }
    }
    out
}

/// The photo area of a PNG overlay: the box around its see-through pixels, as 0..1 of the image.
pub fn hole_of(png: &RgbaImage) -> Option<(f32, f32, f32, f32)> {
    let (w, h) = png.dimensions();
    let (mut x0, mut y0, mut x1, mut y1) = (w, h, 0, 0);
    for (x, y, p) in png.enumerate_pixels() {
        if p[3] < 24 {
            x0 = x0.min(x);
            y0 = y0.min(y);
            x1 = x1.max(x);
            y1 = y1.max(y);
        }
    }
    (x1 > x0 && y1 > y0).then(|| (x0 as f32 / w as f32, y0 as f32 / h as f32, (x1 - x0 + 1) as f32 / w as f32, (y1 - y0 + 1) as f32 / h as f32))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::magnets::project::Settings;

    fn spec(layers: Vec<Layer>) -> Spec {
        Spec {
            size: (50.0, 70.0),
            bleed: 2.0,
            bg: [255, 255, 255],
            radius: 0.0,
            layers,
            crop: Crop::default(),
            name: "Anna".into(),
            date: "2026-01-01".into(),
            event: "Party".into(),
            with_bleed: true,
            part: Part::All,
            extras: Vec::new(),
            auto_exp: false,
            upscale: false,
            lut: None,
        }
    }

    #[test]
    fn photo_fills_the_area_and_frame_shows_around_it() {
        let photo = RgbImage::from_pixel(300, 200, image::Rgb([200, 0, 0]));
        let frame = vec![
            Layer::new("Back", Kind::Rect { fill: Some([0, 0, 255]), stroke: [0; 3], width: 0.0, radius: 0.0, inside: true }, -2.0, -2.0, 54.0, 74.0),
            Layer::new("Photo", Kind::Photo { radius: 0.0 }, 5.0, 5.0, 40.0, 40.0),
        ];
        let s = spec(frame);
        let (w, h) = (crate::app::magnets::project::mm_px(54.0, 100.0), crate::app::magnets::project::mm_px(74.0, 100.0));
        let img = render(&s, Some(&photo), w, h, Quality::Fast);
        let mid = img.get_pixel(w / 2, h * 3 / 10);
        assert_eq!([mid[0], mid[1], mid[2]], [200, 0, 0]);
        let edge = img.get_pixel(w / 2, h - 3);
        assert_eq!([edge[0], edge[1], edge[2]], [0, 0, 255]);
    }

    #[test]
    fn auto_levels_brightens_a_dark_photo_and_leaves_a_flat_one() {
        let mut dark = RgbImage::from_pixel(64, 64, image::Rgb([20, 20, 20]));
        for x in 0..64 {
            for y in 0..8 {
                dark.put_pixel(x, y, image::Rgb([90, 90, 90]));
            }
        }
        let fixed = auto_levels(&dark);
        let mean = |i: &RgbImage| i.pixels().map(|p| p[0] as u32).sum::<u32>() / (64 * 64);
        assert!(mean(&fixed) > mean(&dark));
        let flat = RgbImage::from_pixel(8, 8, image::Rgb([100, 100, 100]));
        assert_eq!(auto_levels(&flat), flat);
    }

    #[test]
    fn hebrew_text_draws_from_the_right() {
        let layer = Layer::new("t", Kind::Text { text: "שלום".into(), size: 6.0, color: [0, 0, 0], align: 0, bold: false }, 0.0, 30.0, 50.0, 10.0);
        let img = render(&spec(vec![layer]), None, 200, 280, Quality::Fast);
        if font().is_some_and(|f| f.glyph_id('ש').0 != 0) {
            let dark_x: Vec<u32> = img.enumerate_pixels().filter(|(_, _, p)| p[0] < 100).map(|(x, _, _)| x).collect();
            assert!(!dark_x.is_empty() && *dark_x.iter().min().unwrap() > 100);
        }
    }

    #[test]
    fn window_keeps_the_aspect_and_stays_inside() {
        let c = Crop { cx: 0.0, cy: 1.0, zoom: 2.0, ..Default::default() };
        let (cx, cy, vw, vh) = window(300.0, 200.0, 50.0, 70.0, &c);
        assert!((vw * 300.0 / (vh * 200.0) - 50.0 / 70.0).abs() < 1e-3);
        assert!(cx - vw / 2.0 >= -1e-5 && cy + vh / 2.0 <= 1.0 + 1e-5);
    }

    #[test]
    fn boxes_follow_the_turn() {
        let c = Crop { rot: 1, ..Default::default() };
        let b = orient_box([0.0, 0.0, 0.2, 0.1], &c);
        assert!((b[0] - 0.9).abs() < 1e-5 && (b[2] - 0.1).abs() < 1e-5 && (b[3] - 0.2).abs() < 1e-5);
    }

    #[test]
    fn text_draws_and_hole_is_found() {
        let layer = Layer::new("t", Kind::Text { text: "{name}".into(), size: 6.0, color: [0, 0, 0], align: 1, bold: true }, 0.0, 30.0, 50.0, 10.0);
        let s = spec(vec![layer]);
        let img = render(&s, None, 200, 280, Quality::Fast);
        if font().is_some() {
            assert!(img.pixels().any(|p| p[0] < 100));
        }
        let mut png = RgbaImage::from_pixel(10, 10, image::Rgba([0, 0, 0, 255]));
        for y in 2..8 {
            for x in 3..9 {
                png.put_pixel(x, y, image::Rgba([0, 0, 0, 0]));
            }
        }
        assert_eq!(hole_of(&png), Some((0.3, 0.2, 0.6, 0.6)));
        let _ = Settings::default();
    }
}
