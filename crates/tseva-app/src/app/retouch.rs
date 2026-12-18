//! The Remove tab (Q): click a spot to cover it. Remove picks the cover itself, Heal and
//! Clone too (drag the second circle to choose another), Red Eye fixes red pupils.
//! [ ] change the size, Delete removes the selected spot, Esc deselects.

use super::develop::DevState;
use super::*;
use crate::widgets::{self as w, Track};
use tseva_develop::{Geometry, Spot, SpotKind};

pub(super) struct SpotUi {
    pub tool: SpotKind,
    /// Size for new spots (fraction of the long side), feather, opacity.
    pub size: f32,
    pub feather: f32,
    pub opacity: f32,
    pub sel: Option<usize>,
    /// Dragging spot i: its cover (true) or the spot itself, and the grab offset.
    drag: Option<(usize, bool, [f32; 2])>,
    /// Generative Remove and the distraction finders.
    pub gen: super::gen_remove::GenUi,
}

impl Default for SpotUi {
    fn default() -> Self {
        Self { tool: SpotKind::Remove, size: 0.012, feather: 0.5, opacity: 1.0, sel: None, drag: None, gen: Default::default() }
    }
}

/// The panel for the Remove tab.
pub(super) fn spots_panel(ui: &mut egui::Ui, d: &mut DevState) {
    ui.add_space(4.0);
    let mut tool = SpotKind::ALL.iter().position(|k| *k == d.spot.tool).unwrap_or(0);
    if w::segmented(ui, &mut tool, &SpotKind::ALL.map(SpotKind::name)) {
        d.spot.tool = SpotKind::ALL[tool];
        d.spot.sel = None;
    }
    ui.add_space(8.0);
    super::gen_remove::panel(ui, d);
    let hint = match d.spot.tool {
        _ if d.spot.gen.on => "",
        SpotKind::Remove => "Click a spot, dust or small object to remove it. TSEVA picks what to cover it with.",
        SpotKind::Heal => "Click a spot to heal it with texture from nearby, matched to its colour. Drag the second circle to pick another source.",
        SpotKind::Clone => "Click to copy a patch over the spot exactly. Drag the second circle to pick the source.",
        SpotKind::RedEye => "Click each red pupil.",
    };
    w::dim_text(ui, hint);
    ui.add_space(8.0);
    // The sliders edit the selected spot, else the size for the next one.
    let sel = d.spot.sel.filter(|i| *i < d.params.spots.len());
    let (mut size, mut feather, mut opacity) = match sel {
        Some(i) => {
            let s = &d.params.spots[i];
            (s.r, s.feather, s.opacity)
        }
        None => (d.spot.size, d.spot.feather, d.spot.opacity),
    };
    let mut size_pct = size * 100.0;
    let pct = |v: f32| format!("{v:.1}");
    w::slider_fmt(ui, "Size", &mut size_pct, 0.2..=10.0, 1.2, 0.1, Track::Plain, &pct, &pct).on_hover_text("[ and ] also change it");
    size = size_pct / 100.0;
    let mut f100 = feather * 100.0;
    let mut o100 = opacity * 100.0;
    let int = |v: f32| format!("{v:.0}");
    w::slider_fmt(ui, "Feather", &mut f100, 0.0..=100.0, 50.0, 1.0, Track::Plain, &int, &int);
    w::slider_fmt(ui, "Opacity", &mut o100, 0.0..=100.0, 100.0, 1.0, Track::Plain, &int, &int);
    (feather, opacity) = (f100 / 100.0, o100 / 100.0);
    match sel {
        Some(i) => {
            let s = &mut d.params.spots[i];
            (s.r, s.feather, s.opacity) = (size, feather, opacity);
        }
        None => (d.spot.size, d.spot.feather, d.spot.opacity) = (size, feather, opacity),
    }
    ui.add_space(10.0);
    let n = d.params.spots.len();
    ui.horizontal(|ui| {
        w::dim_text(ui, match n {
            0 => "No spots yet".to_string(),
            1 => "1 spot".to_string(),
            n => format!("{n} spots"),
        });
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui.add_enabled(n > 0, egui::Button::new("Clear All").small()).clicked() {
                d.params.spots.clear();
                d.spot.sel = None;
            }
            if ui.add_enabled(sel.is_some(), egui::Button::new("Delete").small()).on_hover_text("Delete or Backspace").clicked() {
                if let Some(i) = sel {
                    d.params.spots.remove(i);
                    d.spot.sel = None;
                }
            }
        });
    });
}

/// Spots on the photo: draw them, add one on click, drag to move.
pub(super) fn spots_view(ui: &egui::Ui, d: &mut DevState, resp: &egui::Response, img_rect: Rect) {
    if d.tab != 4 || d.before {
        return;
    }
    if super::gen_remove::view(ui, d, resp, img_rect) {
        return;
    }
    let Some(img) = d.img.clone() else { return };
    let geo = Geometry::of(&img, &d.params);
    let before = d.params.clone();
    let (ow, _) = (geo.out_w as f32, geo.out_h as f32);
    let long = img.width.max(img.height) as f32;
    // Screen pixels per source pixel (about: crops and turns keep the scale).
    let px_scale = img_rect.width() / ow;
    let to_src = |p: egui::Pos2| {
        let f = (p - img_rect.min) / img_rect.size();
        let (x, y) = geo.out_frac_to_source(f.x, f.y);
        [x, y]
    };
    let to_screen = |s: [f32; 2]| {
        let (x, y) = geo.source_to_out_frac(s[0], s[1]);
        img_rect.min + vec2(x, y) * img_rect.size()
    };
    let radius = |r: f32| r * long * px_scale;

    let typing = ui.ctx().egui_wants_keyboard_input();
    let (del, bigger, smaller, esc) = if typing {
        (false, false, false, false)
    } else {
        ui.input(|i| {
            (
                i.key_pressed(Key::Delete) || i.key_pressed(Key::Backspace),
                i.key_pressed(Key::CloseBracket),
                i.key_pressed(Key::OpenBracket),
                i.key_pressed(Key::Escape),
            )
        })
    };
    let sel = d.spot.sel.filter(|i| *i < d.params.spots.len());
    if bigger || smaller {
        let f = if bigger { 1.15 } else { 1.0 / 1.15 };
        match sel {
            Some(i) => d.params.spots[i].r = (d.params.spots[i].r * f).clamp(0.002, 0.1),
            None => d.spot.size = (d.spot.size * f).clamp(0.002, 0.1),
        }
    }
    if del {
        if let Some(i) = sel {
            d.params.spots.remove(i);
            d.spot.sel = None;
        }
    }
    if esc {
        d.spot.sel = None;
    }

    // What's under the mouse: a spot (or its cover circle).
    let hit = |pos: egui::Pos2, spots: &[Spot], sel: Option<usize>| -> Option<(usize, bool)> {
        spots.iter().enumerate().rev().find_map(|(i, s)| {
            let r = radius(s.r).max(6.0);
            if s.kind != SpotKind::RedEye && Some(i) == sel && to_screen(s.src).distance(pos) < r {
                return Some((i, true));
            }
            (to_screen(s.dst).distance(pos) < r).then_some((i, false))
        })
    };
    if resp.drag_started() {
        if let Some(pos) = resp.interact_pointer_pos() {
            if let Some((i, src)) = hit(pos, &d.params.spots, d.spot.sel) {
                let s = &d.params.spots[i];
                let at = to_src(pos);
                let c = if src { s.src } else { s.dst };
                d.spot.drag = Some((i, src, [c[0] - at[0], c[1] - at[1]]));
                d.spot.sel = Some(i);
            }
        }
    }
    if let (Some((i, src, off)), Some(pos)) = (d.spot.drag, resp.interact_pointer_pos()) {
        if resp.dragged() && i < d.params.spots.len() {
            let at = to_src(pos);
            let p = [(at[0] + off[0]).clamp(0.0, 1.0), (at[1] + off[1]).clamp(0.0, 1.0)];
            let s = &mut d.params.spots[i];
            if src {
                s.src = p;
            } else {
                // Moving the spot keeps where its cover is relative to it.
                let delta = [p[0] - s.dst[0], p[1] - s.dst[1]];
                s.dst = p;
                s.src = [(s.src[0] + delta[0]).clamp(0.0, 1.0), (s.src[1] + delta[1]).clamp(0.0, 1.0)];
            }
        }
    }
    if resp.drag_stopped() {
        d.spot.drag = None;
    }
    if resp.clicked() {
        if let Some(pos) = resp.interact_pointer_pos() {
            match hit(pos, &d.params.spots, d.spot.sel) {
                Some((i, _)) => d.spot.sel = Some(i),
                None if img_rect.contains(pos) => {
                    let dst = to_src(pos);
                    let r = d.spot.size;
                    let src = if d.spot.tool == SpotKind::RedEye { dst } else { tseva_develop::find_source(&img, dst, r) };
                    d.params.spots.push(Spot { kind: d.spot.tool, dst, src, r, feather: d.spot.feather, opacity: d.spot.opacity });
                    d.spot.sel = Some(d.params.spots.len() - 1);
                }
                None => d.spot.sel = None,
            }
        }
    }

    // Draw: every spot as a circle; the selected one also shows where its cover comes from.
    let p = ui.painter_at(img_rect.expand(40.0));
    let shadow = egui::Stroke::new(3.0, Color32::from_black_alpha(110));
    for (i, s) in d.params.spots.iter().enumerate() {
        let selected = d.spot.sel == Some(i);
        let (c, r) = (to_screen(s.dst), radius(s.r));
        let col = if selected { Color32::WHITE } else { Color32::from_white_alpha(150) };
        p.circle_stroke(c, r, shadow);
        p.circle_stroke(c, r, egui::Stroke::new(if selected { 2.0 } else { 1.2 }, col));
        if selected && s.kind != SpotKind::RedEye {
            let sc = to_screen(s.src);
            let dir = (sc - c).normalized();
            if (sc - c).length() > 2.0 * r {
                p.line_segment([c + dir * r, sc - dir * r], egui::Stroke::new(1.5, Color32::from_white_alpha(170)));
                p.arrow(sc - dir * (r + 1.0), -dir * 0.1, egui::Stroke::new(1.5, Color32::from_white_alpha(170)));
            }
            p.circle_stroke(sc, r, shadow);
            p.circle_stroke(sc, r, egui::Stroke::new(1.5, Color32::from_rgb(120, 190, 255)));
        }
    }
    // The brush outline under the mouse, when it would add a spot.
    if let Some(pos) = resp.hover_pos() {
        if d.spot.drag.is_none() && hit(pos, &d.params.spots, d.spot.sel).is_none() && img_rect.contains(pos) {
            p.circle_stroke(pos, radius(d.spot.size), egui::Stroke::new(1.0, Color32::from_white_alpha(200)));
            ui.ctx().set_cursor_icon(egui::CursorIcon::Crosshair);
        }
    }
    if d.params != before {
        d.dirty = true;
        d.zkey = None;
        if d.drag_start.is_none() {
            d.drag_start = Some(before);
        }
    }
}
