//! The crop tool (R): the whole straightened photo with the crop box on top. Drag corners or
//! edges to resize, inside to move, outside to rotate; or draw a line along the horizon with
//! the Straighten tool. Aspect ratios lock the box.

use super::*;
use egui::Stroke;
use tseva_develop::Geometry;

/// Aspect choices: (label, width / height; 0 = the photo's own, −1 = free).
/// Crop ratios (short side × long side, named as photographers know them). Each one follows
/// the crop's orientation; Swap (X) turns it.
pub(super) const RATIOS: [(&str, f32, f32); 16] = [
    ("1 × 1  Square", 1.0, 1.0),
    ("4 × 5  /  8 × 10", 4.0, 5.0),
    ("5 × 7", 5.0, 7.0),
    ("2 × 3  /  4 × 6", 2.0, 3.0),
    ("3 × 4", 3.0, 4.0),
    ("8.5 × 11  Letter", 8.5, 11.0),
    ("A4  /  A3  (1 × 1.41)", 210.0, 297.0),
    ("10 × 16", 10.0, 16.0),
    ("9 × 16  Widescreen", 9.0, 16.0),
    ("1 × 1.91  Social landscape", 1.0, 1.91),
    ("1 × 1.85  Cinema", 1.0, 1.85),
    ("9 × 21  Ultrawide", 9.0, 21.0),
    ("1 × 2.39  Anamorphic", 1.0, 2.39),
    ("24 × 65  XPan", 24.0, 65.0),
    ("1 × 2  Panorama", 1.0, 2.0),
    ("1 × 3  Panorama", 1.0, 3.0),
];

/// How an aspect value (width / height, −1 free, 0 original) reads in the menu.
pub(super) fn aspect_name(a: f32) -> String {
    if a < 0.0 {
        return "Free".into();
    }
    if a == 0.0 {
        return "Original".into();
    }
    for (name, s, l) in RATIOS {
        let r = s / l;
        if (a - r).abs() < 1e-3 || (a - 1.0 / r).abs() < 1e-3 {
            let short = name.split("  ").next().unwrap_or(name);
            // Write it the way it's oriented now: 4 × 5 portrait, 5 × 4 landscape.
            return if a > 1.0 && s != l {
                let mut p = short.split(" × ");
                match (p.next(), p.next()) {
                    (Some(x), Some(y)) => format!("{y} × {x}"),
                    _ => short.to_string(),
                }
            } else {
                short.to_string()
            };
        }
    }
    if a >= 1.0 { format!("{:.2} × 1", a) } else { format!("1 × {:.2}", 1.0 / a) }
}

#[derive(Clone, Copy)]
pub(super) enum CropDrag {
    /// Which edges move: left, top, right, bottom.
    Resize([bool; 4], [f32; 4]),
    Move([f32; 4], egui::Pos2),
    Rotate(f32, f32),
    Line(egui::Pos2),
}

/// Crop box as (x0, y0, x1, y1) canvas fractions.
fn rect_of(c: [f32; 4]) -> [f32; 4] {
    [c[0], c[1], 1.0 - c[2], 1.0 - c[3]]
}

fn insets_of(r: [f32; 4]) -> [f32; 4] {
    [r[0], r[1], 1.0 - r[2], 1.0 - r[3]]
}

/// Forces box `r` to `aspect` (w/h in pixels) after edges `moved` were dragged: the edges
/// opposite the drag stay put.
fn apply_aspect(mut r: [f32; 4], aspect: f32, cw: f32, ch: f32, moved: [bool; 4]) -> [f32; 4] {
    let (w, h) = ((r[2] - r[0]) * cw, (r[3] - r[1]) * ch);
    let horiz = moved[0] || moved[2];
    let vert = moved[1] || moved[3];
    if horiz {
        // Width leads; height follows (from the fixed edge, or around the centre).
        let fh = w / aspect / ch;
        if vert {
            if moved[1] { r[1] = r[3] - fh } else { r[3] = r[1] + fh }
        } else {
            let cy = (r[1] + r[3]) / 2.0;
            (r[1], r[3]) = (cy - fh / 2.0, cy + fh / 2.0);
        }
    } else if vert {
        let fw = h * aspect / cw;
        let cx = (r[0] + r[2]) / 2.0;
        (r[0], r[2]) = (cx - fw / 2.0, cx + fw / 2.0);
    }
    r
}

/// Largest box of `aspect` centred in `r`.
pub(super) fn fit_aspect(r: [f32; 4], aspect: f32, cw: f32, ch: f32) -> [f32; 4] {
    let (cx, cy) = ((r[0] + r[2]) / 2.0, (r[1] + r[3]) / 2.0);
    let (w, h) = ((r[2] - r[0]) * cw, (r[3] - r[1]) * ch);
    let (nw, nh) = if w / h > aspect { (h * aspect, h) } else { (w, w / aspect) };
    [cx - nw / cw / 2.0, cy - nh / ch / 2.0, cx + nw / cw / 2.0, cy + nh / ch / 2.0]
}

/// Keeps a box inside the canvas and at least 2% in size.
fn clamp_box(mut r: [f32; 4]) -> [f32; 4] {
    for v in &mut r {
        *v = v.clamp(0.0, 1.0);
    }
    if r[2] - r[0] < 0.02 {
        r[2] = (r[0] + 0.02).min(1.0);
        r[0] = r[2] - 0.02;
    }
    if r[3] - r[1] < 0.02 {
        r[3] = (r[1] + 0.02).min(1.0);
        r[1] = r[3] - 0.02;
    }
    r
}

impl TsevaApp {
    /// Crop mode: draws the overlay and handles dragging. `canvas` / `eff` come from the render.
    pub(super) fn crop_overlay(&mut self, ui: &egui::Ui, resp: &egui::Response, shown: Rect, canvas: &Geometry, eff: &Geometry, scale: f32) {
        let Some(d) = &mut self.dev else { return };
        let p = ui.painter_at(resp.rect);
        let (cw, ch) = (canvas.out_w as f32, canvas.out_h as f32);
        let to_screen = |fx: f32, fy: f32| shown.min + vec2(fx * shown.width(), fy * shown.height());
        let to_frac = |s: egui::Pos2| ((s.x - shown.min.x) / shown.width(), (s.y - shown.min.y) / shown.height());
        let r = rect_of(eff.crop);
        let box_rect = Rect::from_min_max(to_screen(r[0], r[1]), to_screen(r[2], r[3]));

        // Dim outside the box, then the box, thirds grid and handles.
        let dim = Color32::from_black_alpha(150);
        let a = resp.rect;
        for rr in [
            Rect::from_min_max(a.min, egui::pos2(a.max.x, box_rect.min.y)),
            Rect::from_min_max(egui::pos2(a.min.x, box_rect.max.y), a.max),
            Rect::from_min_max(egui::pos2(a.min.x, box_rect.min.y), egui::pos2(box_rect.min.x, box_rect.max.y)),
            Rect::from_min_max(egui::pos2(box_rect.max.x, box_rect.min.y), egui::pos2(a.max.x, box_rect.max.y)),
        ] {
            p.rect_filled(rr, 0.0, dim);
        }
        let thin = Stroke::new(1.0, Color32::from_white_alpha(90));
        for k in 1..3 {
            let t = k as f32 / 3.0;
            p.line_segment([box_rect.lerp_inside(vec2(t, 0.0)), box_rect.lerp_inside(vec2(t, 1.0))], thin);
            p.line_segment([box_rect.lerp_inside(vec2(0.0, t)), box_rect.lerp_inside(vec2(1.0, t))], thin);
        }
        p.rect_stroke(box_rect, 0.0, Stroke::new(1.5, Color32::WHITE), egui::StrokeKind::Middle);
        let hl = 18.0f32.min(box_rect.width() / 3.0).min(box_rect.height() / 3.0);
        let st = Stroke::new(3.5, Color32::WHITE);
        for (c, dx, dy) in [(box_rect.left_top(), 1.0, 1.0), (box_rect.right_top(), -1.0, 1.0), (box_rect.left_bottom(), 1.0, -1.0), (box_rect.right_bottom(), -1.0, -1.0)] {
            p.line_segment([c, c + vec2(hl * dx, 0.0)], st);
            p.line_segment([c, c + vec2(0.0, hl * dy)], st);
        }

        // Which part is under the mouse.
        let hit = |pos: egui::Pos2| -> CropDrag {
            let near = |a: f32, b: f32| (a - b).abs() < 10.0;
            let inside_x = pos.x > box_rect.min.x - 10.0 && pos.x < box_rect.max.x + 10.0;
            let inside_y = pos.y > box_rect.min.y - 10.0 && pos.y < box_rect.max.y + 10.0;
            let e = [near(pos.x, box_rect.min.x) && inside_y, near(pos.y, box_rect.min.y) && inside_x, near(pos.x, box_rect.max.x) && inside_y, near(pos.y, box_rect.max.y) && inside_x];
            if e.iter().any(|x| *x) {
                CropDrag::Resize(e, r)
            } else if box_rect.contains(pos) {
                CropDrag::Move(r, pos)
            } else {
                let c = box_rect.center();
                CropDrag::Rotate(d.params.angle, (pos.y - c.y).atan2(pos.x - c.x).to_degrees())
            }
        };
        if let Some(pos) = resp.hover_pos() {
            let icon = if d.straighten {
                egui::CursorIcon::Crosshair
            } else {
                match d.crop_drag.unwrap_or_else(|| hit(pos)) {
                    CropDrag::Resize(e, _) => match e {
                        [true, true, ..] | [_, _, true, true] => egui::CursorIcon::ResizeNwSe,
                        [true, _, _, true] | [_, true, true, _] => egui::CursorIcon::ResizeNeSw,
                        [true, ..] | [_, _, true, _] => egui::CursorIcon::ResizeHorizontal,
                        _ => egui::CursorIcon::ResizeVertical,
                    },
                    CropDrag::Move(..) => egui::CursorIcon::Grab,
                    _ => egui::CursorIcon::Alias,
                }
            };
            ui.ctx().set_cursor_icon(icon);
        }

        if resp.drag_started() {
            if let Some(pos) = resp.interact_pointer_pos() {
                // Edit the box as it is shown (straightening may have shrunk it).
                [d.params.crop_l, d.params.crop_t, d.params.crop_r, d.params.crop_b] = eff.crop;
                d.crop_drag = Some(if d.straighten { CropDrag::Line(pos) } else { hit(pos) });
            }
        }
        let aspect = match d.crop_aspect {
            a if a < 0.0 => None,
            0.0 => Some(cw / ch),
            a => Some(a),
        };
        if let (Some(drag), Some(pos)) = (d.crop_drag, resp.interact_pointer_pos()) {
            let (fx, fy) = to_frac(pos);
            match drag {
                CropDrag::Resize(e, r0) => {
                    let mut nr = r0;
                    if e[0] { nr[0] = fx.min(r0[2] - 0.02) }
                    if e[1] { nr[1] = fy.min(r0[3] - 0.02) }
                    if e[2] { nr[2] = fx.max(r0[0] + 0.02) }
                    if e[3] { nr[3] = fy.max(r0[1] + 0.02) }
                    if let Some(a) = aspect {
                        nr = apply_aspect(nr, a, cw, ch, e);
                    }
                    let nr = clamp_box(nr);
                    [d.params.crop_l, d.params.crop_t, d.params.crop_r, d.params.crop_b] = insets_of(nr);
                }
                CropDrag::Move(r0, start) => {
                    let (sx, sy) = to_frac(start);
                    let (mut dx, mut dy) = (fx - sx, fy - sy);
                    dx = dx.clamp(-r0[0], 1.0 - r0[2]);
                    dy = dy.clamp(-r0[1], 1.0 - r0[3]);
                    let nr = [r0[0] + dx, r0[1] + dy, r0[2] + dx, r0[3] + dy];
                    [d.params.crop_l, d.params.crop_t, d.params.crop_r, d.params.crop_b] = insets_of(nr);
                }
                CropDrag::Rotate(a0, start_deg) => {
                    let c = box_rect.center();
                    let now = (pos.y - c.y).atan2(pos.x - c.x).to_degrees();
                    let mut da = now - start_deg;
                    if da > 180.0 { da -= 360.0 }
                    if da < -180.0 { da += 360.0 }
                    d.params.angle = ((a0 - da) * 100.0).round().clamp(-4500.0, 4500.0) / 100.0;
                }
                CropDrag::Line(start) => {
                    p.line_segment([start, pos], Stroke::new(2.0, theme::ACCENT));
                }
            }
        }
        if resp.drag_stopped() {
            if let (Some(CropDrag::Line(start)), Some(end)) = (d.crop_drag, resp.interact_pointer_pos()) {
                let v = end - start;
                if v.length() > 20.0 {
                    // Make the drawn line level (or plumb, if it's closer to vertical).
                    let mut deg = v.y.atan2(v.x).to_degrees();
                    while deg > 45.0 { deg -= 90.0 }
                    while deg < -45.0 { deg += 90.0 }
                    d.params.angle = ((d.params.angle - deg) * 100.0).round().clamp(-4500.0, 4500.0) / 100.0;
                    d.straighten = false;
                }
            }
            d.crop_drag = None;
        }
        // Size of the result, bottom right of the box.
        let label = format!("{:.0} × {:.0}", eff.out_w as f32 * scale, eff.out_h as f32 * scale);
        p.text(box_rect.right_bottom() + vec2(-8.0, -8.0), Align2::RIGHT_BOTTOM, label, FontId::proportional(12.0), Color32::from_white_alpha(200));
    }

    /// Applies an aspect choice to the current crop.
    pub(super) fn set_crop_aspect(&mut self, a: f32) {
        let Some(d) = &mut self.dev else { return };
        d.crop_aspect = a;
        let Some(img) = &d.img else { return };
        if a < 0.0 {
            return;
        }
        let canvas = Geometry::canvas_of(&img, &d.params);
        let eff = Geometry::of(&img, &d.params);
        let (cw, ch) = (canvas.out_w as f32, canvas.out_h as f32);
        let aspect = if a == 0.0 { cw / ch } else { a };
        let r = fit_aspect(rect_of(eff.crop), aspect, cw, ch);
        let before = d.params.clone();
        [d.params.crop_l, d.params.crop_t, d.params.crop_r, d.params.crop_b] = insets_of(clamp_box(r));
        if d.params != before {
            d.undo.push(before);
            d.redo.clear();
            d.dirty = true;
        }
    }

    /// Quarter turn (+1 clockwise, −1 counter-clockwise); the crop turns with the photo.
    pub(super) fn rotate_quarter(&mut self, dir: i32) {
        let Some(d) = &mut self.dev else { return };
        let before = d.params.clone();
        turn_params(&mut d.params, dir);
        d.undo.push(before);
        d.redo.clear();
        d.dirty = true;
        d.zkey = None;
        self.zoomed = false;
        self.commit_develop();
    }

    /// Rotate Left / Right outside Edit: turns every selected photo (videos are skipped).
    pub(super) fn rotate_selected(&mut self, dir: i32) {
        let videos: std::collections::HashSet<i64> = self.records.iter().filter(|r| r.is_video()).map(|r| r.id).collect();
        let ids: Vec<i64> = self.selection().into_iter().filter(|id| !videos.contains(id)).collect();
        let mut done = Vec::new();
        let mut before = Vec::new();
        for id in ids {
            before.push((id, self.catalog.edit_params(id).ok().flatten().unwrap_or_default()));
            let mut p = self.params_of(id);
            turn_params(&mut p, dir);
            if self.catalog.set_edit_params(id, &p.to_text()).is_ok() {
                done.push(id);
            }
        }
        if !done.is_empty() {
            // Ctrl+Z puts the settings back, as after a sync.
            self.last_sync = Some(before);
            self.refresh_edited_thumbs(&done);
            self.status = format!("Rotated {} photo{}", done.len(), if done.len() == 1 { "" } else { "s" });
        }
    }
}

/// A quarter turn of the settings: the photo and its crop turn together.
fn turn_params(p: &mut tseva_develop::Params, dir: i32) {
    let c = [p.crop_l, p.crop_t, p.crop_r, p.crop_b];
    [p.crop_l, p.crop_t, p.crop_r, p.crop_b] = if dir > 0 { [c[3], c[0], c[1], c[2]] } else { [c[1], c[2], c[3], c[0]] };
    p.rot90 = ((p.rot90 as i32 + dir).rem_euclid(4)) as f32;
}
