//! Generative Remove, in the Remove tab: with "Use Generative AI" on (Alt+G), paint over a
//! person, an object, a reflection or dust and the inpainting model fills it. Fills are made
//! in the background (from the full-size photo when it's loaded) and saved, so reopening is
//! instant. "Detect distracting people" (Alt+P) proposes the smaller people around the main
//! one; "Detect dust spots" (Alt+S) proposes dust; accept each or all.

use super::develop::DevState;
use super::*;
use crate::widgets::{self as w};
use tseva_develop::{Dab, Fill, Geometry, Spot, SpotKind};
use std::sync::atomic::{AtomicBool, Ordering};

pub(super) enum Proposal {
    /// A person to fill away: their box (photo fractions) and the fill.
    Person([f32; 4], Fill),
    /// A dust spot: centre and radius.
    Dust([f32; 2], f32),
}

#[derive(Default)]
pub(super) struct GenUi {
    pub on: bool,
    stroke: Vec<Dab>,
    last: Option<[f32; 2]>,
    pub sel: Option<usize>,
    pub proposals: Vec<Proposal>,
    hover: Option<usize>,
    /// Waiting for the People mask to find people.
    people_wait: bool,
    people_started: bool,
    /// The fill being made, and whether it's finished.
    filling: Option<(Fill, Arc<AtomicBool>)>,
    pub note: Option<String>,
}

/// Starts making fills that aren't made yet (one at a time) and the people search; notices
/// when they're done. True while one is being made.
pub(super) fn poll(d: &mut DevState, ctx: &egui::Context) -> bool {
    let Some(img) = d.img.clone() else { return false };
    if let Some((_, done)) = &d.spot.gen.filling {
        if done.load(Ordering::Relaxed) {
            d.spot.gen.filling = None;
            d.dirty = true;
            d.zkey = None;
        }
    }
    if d.spot.gen.people_wait {
        if !d.spot.gen.people_started {
            d.spot.gen.people_started = true;
            let (im, c) = (img.clone(), ctx.clone());
            std::thread::spawn(move || {
                im.prepare_ai_mask(1);
                c.request_repaint();
            });
        }
        if img.ai_mask_ready(1) {
            d.spot.gen.people_wait = false;
            propose_people(d, &img);
        } else {
            ctx.request_repaint_after(std::time::Duration::from_millis(150));
        }
    }
    let pending: Vec<Fill> = d.params.fills.iter().filter(|f| !img.fill_done(f)).cloned().collect();
    if pending.is_empty() {
        return false;
    }
    if d.spot.gen.filling.is_none() {
        // Small strokes are filled at full resolution: wait for the full size while it loads.
        let src = match (&d.full, &d.full_loading) {
            (Some(f), _) => Some(f.clone()),
            (None, Some(_)) => None,
            (None, None) => Some(img.clone()),
        };
        if let Some(src) = src {
            let f = pending[0].clone();
            let done = Arc::new(AtomicBool::new(false));
            d.spot.gen.filling = Some((f.clone(), done.clone()));
            let c = ctx.clone();
            std::thread::spawn(move || {
                src.prepare_fill(&f);
                done.store(true, Ordering::Relaxed);
                c.request_repaint();
            });
        }
    }
    ctx.request_repaint_after(std::time::Duration::from_millis(200));
    true
}

fn propose_people(d: &mut DevState, img: &tseva_develop::Linear) {
    let Some(people) = img.people() else { return };
    let area = |b: &[f32; 4]| (b[2] - b[0]) * (b[3] - b[1]);
    let biggest = people.iter().map(|p| area(&p.bbox)).fold(0.0f32, f32::max);
    let long = img.width.max(img.height) as f32;
    let (aw, ah) = (img.width as f32 / long, img.height as f32 / long);
    let before = d.spot.gen.proposals.len();
    // The main people are the big ones; the rest (under 40% of the biggest) distract.
    for p in people.iter().filter(|p| area(&p.bbox) < biggest * 0.4) {
        d.spot.gen.proposals.push(Proposal::Person(p.bbox, Fill { dabs: p.dabs(aw, ah) }));
    }
    let n = d.spot.gen.proposals.len() - before;
    d.spot.gen.note = Some(match n {
        0 => "No distracting people found".into(),
        1 => "1 person found".into(),
        n => format!("{n} people found"),
    });
}

fn detect_dust(d: &mut DevState) {
    let Some(img) = d.img.clone() else { return };
    let spots = tseva_develop::find_dust(&img);
    let n = spots.len();
    d.spot.gen.proposals.retain(|p| !matches!(p, Proposal::Dust(..)));
    d.spot.gen.proposals.extend(spots.into_iter().map(|(c, r)| Proposal::Dust(c, r)));
    d.spot.gen.note = Some(match n {
        0 => "No dust spots found".into(),
        1 => "1 dust spot found".into(),
        n => format!("{n} dust spots found"),
    });
}

fn accept(d: &mut DevState, i: usize) {
    if i >= d.spot.gen.proposals.len() {
        return;
    }
    match d.spot.gen.proposals.remove(i) {
        Proposal::Person(_, f) => d.params.fills.push(f),
        Proposal::Dust(c, r) => {
            let src = d.img.as_ref().map_or(c, |img| tseva_develop::find_source(img, c, r));
            d.params.spots.push(Spot { kind: SpotKind::Remove, dst: c, src, r, feather: 0.5, opacity: 1.0 });
        }
    }
}

/// The Generative AI part of the Remove panel (shown under the tool choice).
pub(super) fn panel(ui: &mut egui::Ui, d: &mut DevState) {
    let typing = ui.ctx().egui_wants_keyboard_input();
    let (g, people, dust) = if typing {
        (false, false, false)
    } else {
        ui.input(|i| {
            let alt = i.modifiers.alt && !i.modifiers.shift && !i.modifiers.command;
            (alt && i.key_pressed(Key::G), alt && i.key_pressed(Key::P), alt && i.key_pressed(Key::S))
        })
    };
    let available = tseva_develop::inpainter_available();
    if g && available {
        d.spot.gen.on = !d.spot.gen.on;
        d.spot.tool = SpotKind::Remove;
    }
    if d.spot.tool == SpotKind::Remove {
        ui.add_enabled_ui(available, |ui| {
            ui.checkbox(&mut d.spot.gen.on, "Use Generative AI")
                .on_hover_text("Alt+G: paint over people, objects, reflections or dust and let the AI fill it")
                .on_disabled_hover_text("Needs the inpainting model: run scripts/fetch-models.ps1");
        });
    } else {
        d.spot.gen.on = false;
    }
    if d.spot.gen.on {
        w::dim_text(ui, "Paint over what to remove; the AI fills it in a few seconds. Delete removes the selected fill.");
        let n = d.params.fills.len();
        ui.horizontal(|ui| {
            let busy = d.spot.gen.filling.is_some();
            w::dim_text(ui, match (n, busy) {
                (0, _) => "No fills yet".to_string(),
                (n, true) => format!("{n} fill{}, filling…", if n == 1 { "" } else { "s" }),
                (n, false) => format!("{n} fill{}", if n == 1 { "" } else { "s" }),
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.add_enabled(n > 0, egui::Button::new("Clear Fills").small()).clicked() {
                    d.params.fills.clear();
                    d.spot.gen.sel = None;
                }
                let sel = d.spot.gen.sel.filter(|i| *i < n);
                if ui.add_enabled(sel.is_some(), egui::Button::new("Delete").small()).clicked() {
                    if let Some(i) = sel {
                        d.params.fills.remove(i);
                        d.spot.gen.sel = None;
                    }
                }
            });
        });
    }
    ui.add_space(10.0);
    w::dim_text(ui, "Find distractions");
    ui.horizontal(|ui| {
        let can_people = available && !d.spot.gen.people_wait;
        if ui.add_enabled(can_people, egui::Button::new("Detect distracting people")).on_hover_text("Alt+P: people besides the main ones, to fill away").clicked() || (people && can_people) {
            d.spot.gen.proposals.retain(|p| !matches!(p, Proposal::Person(..)));
            d.spot.gen.people_wait = true;
            d.spot.gen.note = Some("Finding people…".into());
        }
        if ui.button("Detect dust spots").on_hover_text("Alt+S: small dark spots on smooth areas such as sky").clicked() || dust {
            detect_dust(d);
        }
    });
    if let Some(n) = &d.spot.gen.note {
        w::dim_text(ui, n.clone());
    }
    d.spot.gen.hover = None;
    if !d.spot.gen.proposals.is_empty() {
        let mut take = None;
        for (i, p) in d.spot.gen.proposals.iter().enumerate() {
            let label = match p {
                Proposal::Person(..) => format!("Person {}", i + 1),
                Proposal::Dust(..) => format!("Dust spot {}", i + 1),
            };
            let r = ui.horizontal(|ui| {
                ui.label(label);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.small_button("Remove").clicked() {
                        take = Some(i);
                    }
                });
            });
            if r.response.hovered() || ui.rect_contains_pointer(r.response.rect) {
                d.spot.gen.hover = Some(i);
            }
        }
        ui.horizontal(|ui| {
            if ui.button("Remove All").clicked() {
                while !d.spot.gen.proposals.is_empty() {
                    accept(d, 0);
                }
            }
            if ui.button("Dismiss").clicked() {
                d.spot.gen.proposals.clear();
                d.spot.gen.note = None;
            }
        });
        if let Some(i) = take {
            accept(d, i);
        }
    }
    ui.add_space(8.0);
}

/// On the photo: proposals outlined; with Generative AI on, painting makes a fill. True when
/// the photo's clicks and drags are taken here.
pub(super) fn view(ui: &egui::Ui, d: &mut DevState, resp: &egui::Response, img_rect: Rect) -> bool {
    let Some(img) = d.img.clone() else { return false };
    let geo = Geometry::of(&img, &d.params);
    let long = img.width.max(img.height) as f32;
    let (aw, ah) = (img.width as f32 / long, img.height as f32 / long);
    let to_src = |p: egui::Pos2| {
        let f = (p - img_rect.min) / img_rect.size();
        let (x, y) = geo.out_frac_to_source(f.x, f.y);
        [x.clamp(0.0, 1.0), y.clamp(0.0, 1.0)]
    };
    let to_screen = |s: [f32; 2]| {
        let (x, y) = geo.source_to_out_frac(s[0], s[1]);
        img_rect.min + vec2(x, y) * img_rect.size()
    };
    let px = |r: f32| r * long * img_rect.width() / geo.out_w as f32;
    let p = ui.painter_at(img_rect);
    for (i, pr) in d.spot.gen.proposals.iter().enumerate() {
        let col = if d.spot.gen.hover == Some(i) { Color32::from_rgb(255, 200, 60) } else { Color32::from_white_alpha(200) };
        match pr {
            Proposal::Person(b, _) => {
                let r = Rect::from_two_pos(to_screen([b[0], b[1]]), to_screen([b[2], b[3]]));
                p.rect_stroke(r, 2.0, egui::Stroke::new(3.0, Color32::from_black_alpha(110)), egui::StrokeKind::Middle);
                p.rect_stroke(r, 2.0, egui::Stroke::new(1.5, col), egui::StrokeKind::Middle);
            }
            Proposal::Dust(c, r) => {
                p.circle_stroke(to_screen(*c), px(*r).max(5.0), egui::Stroke::new(1.5, col));
            }
        }
    }
    if !d.spot.gen.on || d.tab != 4 || d.before {
        return false;
    }
    let before = d.params.clone();
    let r = d.spot.size * 1.5;
    let typing = ui.ctx().egui_wants_keyboard_input();
    let (del, bigger, smaller) = if typing {
        (false, false, false)
    } else {
        ui.input(|i| (i.key_pressed(Key::Delete) || i.key_pressed(Key::Backspace), i.key_pressed(Key::CloseBracket), i.key_pressed(Key::OpenBracket)))
    };
    if bigger || smaller {
        d.spot.size = (d.spot.size * if bigger { 1.15 } else { 1.0 / 1.15 }).clamp(0.002, 0.1);
    }
    if del {
        if let Some(i) = d.spot.gen.sel.filter(|i| *i < d.params.fills.len()) {
            d.params.fills.remove(i);
            d.spot.gen.sel = None;
        }
    }
    // Pins: the middle of each fill; click one to select it.
    let pin_hit = |pos: egui::Pos2, fills: &[Fill]| fills.iter().position(|f| to_screen(f.centre()).distance(pos) < 8.0);
    if resp.clicked() {
        if let Some(pos) = resp.interact_pointer_pos() {
            if let Some(i) = pin_hit(pos, &d.params.fills) {
                d.spot.gen.sel = Some(i);
                return true;
            }
        }
    }
    if resp.drag_started() {
        d.spot.gen.stroke.clear();
        d.spot.gen.last = None;
    }
    if let (true, Some(pos)) = (resp.dragged() || resp.clicked(), resp.interact_pointer_pos()) {
        let s = to_src(pos);
        let from = d.spot.gen.last.unwrap_or(s);
        let dist = (((s[0] - from[0]) * aw).powi(2) + ((s[1] - from[1]) * ah).powi(2)).sqrt();
        let n = (dist / (r * 0.3)).ceil().max(1.0) as usize;
        for k in 1..=n {
            let t = k as f32 / n as f32;
            d.spot.gen.stroke.push(Dab { x: from[0] + (s[0] - from[0]) * t, y: from[1] + (s[1] - from[1]) * t, r, flow: 1.0, density: 1.0, erase: false, auto: false });
        }
        d.spot.gen.last = Some(s);
    }
    if (resp.drag_stopped() || resp.clicked()) && !d.spot.gen.stroke.is_empty() {
        d.params.fills.push(Fill { dabs: std::mem::take(&mut d.spot.gen.stroke) });
        d.spot.gen.sel = Some(d.params.fills.len() - 1);
    }
    // The stroke being painted, the selected fill, the pins, the brush.
    let paint = egui::Color32::from_rgba_unmultiplied(255, 60, 60, 90);
    for dab in &d.spot.gen.stroke {
        p.circle_filled(to_screen([dab.x, dab.y]), px(dab.r), paint);
    }
    if let Some(f) = d.spot.gen.sel.and_then(|i| d.params.fills.get(i)) {
        if !img.fill_done(f) {
            for dab in &f.dabs {
                p.circle_filled(to_screen([dab.x, dab.y]), px(dab.r), paint);
            }
        }
    }
    for (i, f) in d.params.fills.iter().enumerate() {
        let c = to_screen(f.centre());
        p.circle_filled(c, 5.0, if d.spot.gen.sel == Some(i) { theme::ACCENT } else { Color32::from_gray(235) });
        p.circle_stroke(c, 5.0, egui::Stroke::new(1.0, Color32::from_black_alpha(160)));
    }
    if let Some(pos) = resp.hover_pos() {
        p.circle_stroke(pos, px(r), egui::Stroke::new(1.0, Color32::from_white_alpha(220)));
        ui.ctx().set_cursor_icon(egui::CursorIcon::Crosshair);
    }
    if d.spot.gen.filling.is_some() {
        super::pill(&p, img_rect.center_bottom() + vec2(-60.0, -40.0), false, "Generative fill…", Color32::from_black_alpha(170));
    }
    if d.params != before {
        d.dirty = true;
        d.zkey = None;
        if d.drag_start.is_none() {
            d.drag_start = Some(before);
        }
    }
    true
}
