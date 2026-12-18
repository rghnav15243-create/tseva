//! The Masks tab, working like Lightroom Classic's Masking panel:
//! - Create New Mask: Subject, Sky, People, Background, Brush, Linear, Radial, Color Range,
//!   Luminance Range, or a saved mask.
//! - Each mask is a list of parts; Add / Subtract / Intersect more parts; invert a part or the
//!   whole mask; rename, duplicate, duplicate and invert, hide, delete, save.
//! - Amount, effect presets (built in and your own), and the mask's sliders.
//! - On the photo: drag to draw a gradient where you want it; pins (H); the centre pin moves,
//!   the middle line rotates, the outer lines widen; the radial's handles resize, just outside
//!   its edge rotates; brush with Size/Feather/Flow/Density and Alt to erase; overlay (O).
//!
//! Mask positions are photo fractions (before crop and turns); the screen mapping goes
//! through the current geometry, so everything stays on the subject when you crop.

use super::develop::DevState;
use super::*;
use crate::widgets::{self as w, Track};
use egui::Stroke;
use lumen_develop::{Dab, Geometry, LocalAdj, Mask, MaskKind, Op, Part};
use std::path::PathBuf;

const T_BRUSH: usize = 4;
const T_LINEAR: usize = 5;
const T_RADIAL: usize = 6;
const T_COLOR: usize = 7;
const T_LUMA: usize = 8;
const T_LASSO: usize = 9;
const T_ANIMAL: usize = 10;
/// Objects (drag a box or click a thing), Depth Range, then the seven Landscape kinds.
const T_OBJECT: usize = 11;
const T_DEPTH: usize = 12;
const T_LAND: usize = 13;
const N_AI: usize = lumen_develop::AI_KINDS.len();

const OVERLAY_COLORS: [(&str, [f32; 3]); 3] = [("Red", [1.0, 0.18, 0.15]), ("Green", [0.2, 0.95, 0.35]), ("White", [1.0, 1.0, 1.0])];

/// Built-in effects (Lightroom Classic's local presets).
const EFFECTS: [(&str, &str); 5] = [
    ("Burn (Darken)", "exposure=-0.3"),
    ("Dodge (Lighten)", "exposure=0.25"),
    ("Iris Enhance", "exposure=0.35,clarity=40,saturation=40"),
    ("Soften Skin", "clarity=-60,texture=-50"),
    ("Teeth Whitening", "exposure=0.4,saturation=-60"),
];

#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) enum MaskDrag {
    /// Drawing a new gradient from this photo point.
    Create([f32; 2]),
    /// Moving the part; the last mouse point (photo fractions).
    Move([f32; 2]),
    /// Linear outer lines.
    A,
    B,
    /// Rotating: the mouse angle when it started (the part as it was is in `drag_from`).
    Rotate(f32),
    /// Radial handle: 0 +x, 1 −x, 2 +y, 3 −y.
    Handle(u8),
    Paint,
}

/// A tool waiting for a drag on the photo: a new mask (target None) or a part for a mask.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) struct Armed {
    pub tool: usize,
    pub target: Option<usize>,
    pub op: Op,
}

pub(super) struct MaskUi {
    /// The mask being edited and its selected part.
    pub sel: Option<usize>,
    pub part: usize,
    pub armed: Option<Armed>,
    pub drag: Option<MaskDrag>,
    /// The part as it was when a rotate drag started.
    pub drag_from: Option<MaskKind>,
    pub picking_color: bool,
    /// O: keep the overlay on; Shift+O: its colour.
    pub overlay: bool,
    pub overlay_color: usize,
    /// H: show the pins of the other masks.
    pub pins: bool,
    /// Overlay in the last render (to re-render when it changes).
    pub shown: Option<(usize, [f32; 3], u8)>,
    /// Mask under the mouse in the list, or its pin on the photo.
    pub hover_row: Option<usize>,
    pub pin_hover: Option<usize>,
    /// Person (People mask) under the mouse in the list or on the photo: outlined.
    pub person_hover: Option<usize>,
    /// Brush radius, % of the long side.
    pub brush_size: f32,
    pub brush_feather: f32,
    pub brush_flow: f32,
    pub brush_density: f32,
    pub erase: bool,
    pub last_dab: Option<[f32; 2]>,
    /// Brushes A and B (size, feather, flow, density; / switches) and which is in use.
    pub brushes: [[f32; 4]; 2],
    pub brush_slot: usize,
    /// Auto Mask: the brush paints only on colours like the one under its centre.
    pub auto_mask: bool,
    /// Where the current stroke began and the last one ended (Shift for straight lines).
    pub stroke_start: Option<[f32; 2]>,
    pub stroke_end: Option<[f32; 2]>,
    /// Overlay look: 0 colour, 1 colour on black and white, 2 image on black, 3 image on
    /// white, 4 white on black.
    pub overlay_mode: usize,
    /// Luminance Range: show the photo in black and white while setting the range.
    pub show_luma: bool,
    /// Inline name editors: renaming a mask, naming a preset, naming a saved mask.
    pub renaming: Option<(usize, String)>,
    pub naming_preset: Option<String>,
    pub naming_saved: Option<String>,
    /// AI masks started in the background (Subject, People, Sky) and seen ready.
    pub ai_started: [bool; N_AI],
    pub ai_seen: [bool; N_AI],
    /// Objects masks being made in the background (their boxes).
    pub obj_started: Vec<([f32; 2], [f32; 2])>,
    /// Objects tool: where the box drag began (photo fractions).
    pub obj_from: Option<[f32; 2]>,
    /// Lasso: the outline being drawn (photo fractions) and the edge softness for new ones.
    pub lasso: Vec<[f32; 2]>,
    pub lasso_feather: f32,
}

impl Default for MaskUi {
    fn default() -> Self {
        Self {
            sel: None,
            part: 0,
            armed: None,
            drag: None,
            drag_from: None,
            picking_color: false,
            overlay: false,
            overlay_color: 0,
            pins: true,
            shown: None,
            hover_row: None,
            pin_hover: None,
            person_hover: None,
            brush_size: 4.0,
            brush_feather: 50.0,
            brush_flow: 80.0,
            brush_density: 100.0,
            erase: false,
            last_dab: None,
            brushes: [[4.0, 50.0, 80.0, 100.0], [12.0, 80.0, 50.0, 100.0]],
            brush_slot: 0,
            auto_mask: false,
            stroke_start: None,
            stroke_end: None,
            overlay_mode: 0,
            show_luma: false,
            renaming: None,
            naming_preset: None,
            naming_saved: None,
            ai_started: [false; N_AI],
            ai_seen: [false; N_AI],
            obj_started: Vec::new(),
            obj_from: None,
            lasso: Vec::new(),
            lasso_feather: 20.0,
        }
    }
}

const OVERLAY_MODES: [&str; 5] = ["Color Overlay", "Color Overlay on Black and White", "Image on Black", "Image on White", "White on Black"];

impl MaskUi {
    /// The overlay look in use (Show Luminance Map forces black and white).
    pub(super) fn overlay_look(&self) -> u8 {
        if self.show_luma && self.overlay_mode == 0 { 1 } else { self.overlay_mode as u8 }
    }

    /// Switches between brushes A and B, keeping each one's settings.
    pub(super) fn switch_brush(&mut self) {
        self.brushes[self.brush_slot] = [self.brush_size, self.brush_feather, self.brush_flow, self.brush_density];
        self.brush_slot = 1 - self.brush_slot;
        [self.brush_size, self.brush_feather, self.brush_flow, self.brush_density] = self.brushes[self.brush_slot];
    }

    /// Which mask the render should tint, and in which colour.
    pub(super) fn overlay_for(&self, masks: &[Mask]) -> Option<(usize, [f32; 3])> {
        if self.picking_color {
            return None;
        }
        let col = OVERLAY_COLORS[self.overlay_color % 3].1;
        if let Some(h) = self.hover_row.or(self.pin_hover).filter(|h| *h < masks.len()) {
            return Some((h, col));
        }
        let i = self.sel?;
        let m = masks.get(i)?;
        // Shown while drawing, when O is on, or while the mask has no adjustments yet (so you
        // can see where it is).
        (self.overlay || self.show_luma || self.drag.is_some() || m.adj == LocalAdj::default()).then_some((i, col))
    }
}

/// Your effect presets and saved masks, kept in the data folder.
pub(super) struct MaskLibrary {
    dir: Option<PathBuf>,
    pub presets: Vec<(String, LocalAdj)>,
    pub saved: Vec<(String, Mask)>,
}

impl MaskLibrary {
    pub(super) fn load(dir: Option<PathBuf>) -> Self {
        let read = |name: &str| dir.as_ref().and_then(|d| std::fs::read_to_string(d.join(name)).ok()).unwrap_or_default();
        let (p, s) = (read("mask_presets.txt"), read("saved_masks.txt"));
        let presets = p.lines().filter_map(|l| l.split_once('\t')).map(|(n, t)| (n.to_string(), LocalAdj::from_text(t))).collect();
        let saved = s.lines().filter_map(|l| l.split_once('\t')).filter_map(|(n, t)| Mask::from_text(t).map(|m| (n.to_string(), m))).collect();
        Self { dir, presets, saved }
    }

    fn save(&self) {
        let Some(d) = &self.dir else { return };
        let p: String = self.presets.iter().map(|(n, a)| format!("{n}\t{}\n", a.to_text())).collect();
        let s: String = self.saved.iter().map(|(n, m)| format!("{n}\t{}\n", m.to_text())).collect();
        let _ = std::fs::write(d.join("mask_presets.txt"), p);
        let _ = std::fs::write(d.join("saved_masks.txt"), s);
    }
}

/// (kind, inverted) for a tool. Background is the Subject, inverted.
fn tool_kind(tool: usize) -> (MaskKind, bool) {
    match tool {
        0 => (MaskKind::Ai { what: 0, exclude: Vec::new() }, false),
        1 => (MaskKind::Ai { what: 2, exclude: Vec::new() }, false),
        2 => (MaskKind::Ai { what: 1, exclude: Vec::new() }, false),
        3 => (MaskKind::Ai { what: 0, exclude: Vec::new() }, true),
        T_ANIMAL => (MaskKind::Ai { what: 3, exclude: Vec::new() }, false),
        T_DEPTH => (MaskKind::Depth { lo: 60.0, hi: 100.0, smooth: 20.0 }, false),
        t if (T_LAND..T_LAND + 7).contains(&t) => (MaskKind::Ai { what: lumen_develop::LANDSCAPE_FIRST + (t - T_LAND) as u8, exclude: Vec::new() }, false),
        T_BRUSH => (MaskKind::Brush { dabs: Vec::new(), feather: 50.0 }, false),
        T_LINEAR => (MaskKind::Linear { a: [0.5, 0.1], b: [0.5, 0.45] }, false),
        T_RADIAL => (MaskKind::Radial { c: [0.5, 0.5], r: [0.2, 0.25], angle: 0.0, feather: 50.0 }, false),
        T_COLOR => (MaskKind::Color { samples: Vec::new(), tolerance: 35.0 }, false),
        T_LASSO => (MaskKind::Lasso { pts: Vec::new(), feather: 20.0 }, false),
        _ => (MaskKind::Luminance { lo: 60.0, hi: 100.0, smooth: 25.0 }, false),
    }
}

/// Starts a tool: Brush, Linear and Radial wait for the photo; the others are added at once.
pub(super) fn use_tool(d: &mut DevState, tool: usize, target: Option<usize>, op: Op) {
    d.tab = 2;
    d.mask.picking_color = false;
    d.mask.erase = false;
    if matches!(tool, T_BRUSH | T_LINEAR | T_RADIAL | T_LASSO | T_OBJECT) {
        d.mask.armed = Some(Armed { tool, target, op });
        if matches!(tool, T_BRUSH | T_LASSO) && target.is_none() {
            // A new brush mask is made on the first dab.
            d.mask.sel = None;
        }
        return;
    }
    let (kind, invert) = tool_kind(tool);
    add_part(d, kind, invert, target, op, (tool == 3).then_some("Background"));
    d.mask.armed = None;
    d.mask.picking_color = tool == T_COLOR;
}

fn add_part(d: &mut DevState, kind: MaskKind, invert: bool, target: Option<usize>, op: Op, name: Option<&str>) {
    match target.filter(|t| *t < d.params.masks.len()) {
        Some(t) => {
            d.params.masks[t].parts.push(Part { kind, invert, op });
            d.mask.sel = Some(t);
            d.mask.part = d.params.masks[t].parts.len() - 1;
        }
        None => {
            let mut m = Mask::new(kind);
            m.parts[0].invert = invert;
            // Named like Lightroom ("Mask 1"…), AI masks by what they found.
            m.name = match (name, &m.parts[0].kind) {
                (Some(n), _) => n.to_string(),
                (None, MaskKind::Ai { .. }) => m.name.clone(),
                _ => format!("Mask {}", d.params.masks.len() + 1),
            };
            d.params.masks.push(m);
            d.mask.sel = Some(d.params.masks.len() - 1);
            d.mask.part = 0;
        }
    }
}

/// For the screenshot test: adds a mask with a default shape (0 brush, 1 linear, 2 radial,
/// 3 colour, else luminance).
pub(super) fn add_mask(d: &mut DevState, tool: usize) {
    let t = [T_BRUSH, T_LINEAR, T_RADIAL, T_COLOR, T_LUMA][tool.min(4)];
    let (kind, invert) = tool_kind(t);
    add_part(d, kind, invert, None, Op::Add, None);
    d.tab = 2;
}

fn hsv(c: [u8; 3]) -> (f32, f32) {
    let [r, g, b] = c.map(|v| v as f32 / 255.0);
    let (mx, mn) = (r.max(g).max(b), r.min(g).min(b));
    let d = mx - mn;
    let s = if mx > 0.0 { d / mx } else { 0.0 };
    let h = if d <= 0.0 {
        0.0
    } else if mx == r {
        60.0 * ((g - b) / d).rem_euclid(6.0)
    } else if mx == g {
        60.0 * ((b - r) / d + 2.0)
    } else {
        60.0 * ((r - g) / d + 4.0)
    };
    (h, s)
}

fn op_mark(op: Op, first: bool) -> &'static str {
    match (first, op) {
        (true, _) => "",
        (_, Op::Add) => "+  ",
        (_, Op::Subtract) => "−  ",
        (_, Op::Intersect) => "∩  ",
    }
}

/// An inline "name + Save / Cancel" row. Some(true) saved, Some(false) cancelled.
fn name_row(ui: &mut egui::Ui, label: &str, name: &mut String) -> Option<bool> {
    let mut done = None;
    ui.horizontal(|ui| {
        w::dim_text(ui, label);
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui.button("Cancel").clicked() || ui.input(|i| i.key_pressed(Key::Escape)) {
                done = Some(false);
            }
            if ui.button("Save").clicked() || ui.input(|i| i.key_pressed(Key::Enter)) {
                done = Some(true);
            }
            ui.add(egui::TextEdit::singleline(name).desired_width(ui.available_width())).request_focus();
        });
    });
    done
}

/// Esc inside the Masks tab: cancel a tool, then close the open mask. False if nothing to do.
pub(super) fn escape(d: &mut DevState) -> bool {
    let mu = &mut d.mask;
    if mu.armed.take().is_some() || std::mem::take(&mut mu.picking_color) {
        return true;
    }
    if mu.renaming.take().is_some() || mu.naming_saved.take().is_some() || mu.naming_preset.take().is_some() {
        return true;
    }
    mu.sel.take().is_some()
}

/// What a part is, in a few words.
fn part_text(p: &Part) -> String {
    let base = match &p.kind {
        MaskKind::Ai { what: 0, .. } if p.invert => return "Background".into(),
        MaskKind::Ai { what: 1, exclude } if !exclude.is_empty() => format!("People, {} taken out", exclude.len()),
        MaskKind::Ai { what: 3, exclude } if !exclude.is_empty() => format!("Animals, {} taken out", exclude.len()),
        MaskKind::Luminance { .. } => "Brightness range".to_string(),
        MaskKind::Ai { what, .. } if *what >= lumen_develop::LANDSCAPE_FIRST => format!("Landscape: {}", p.kind.label()),
        k => k.label().to_string(),
    };
    if p.invert {
        format!("{base}, inverted")
    } else {
        base
    }
}

fn summary(m: &Mask) -> String {
    let mut s = m.parts.iter().enumerate().map(|(j, p)| format!("{}{}", op_mark(p.op, j == 0), part_text(p))).collect::<Vec<_>>().join("  ");
    if m.invert {
        s += "  (inverted)";
    }
    s
}

/// A rounded tile button for a tool.
fn tile(ui: &mut egui::Ui, label: &str, w: f32, on: bool) -> egui::Response {
    let (r, resp) = ui.allocate_exact_size(vec2(w, 32.0), Sense::click());
    let fill = if on {
        theme::ACCENT
    } else if resp.is_pointer_button_down_on() {
        theme::ui(Color32::from_rgb(70, 70, 74))
    } else if resp.hovered() {
        theme::ui(Color32::from_rgb(60, 60, 64))
    } else {
        theme::ui(Color32::from_rgb(50, 50, 53))
    };
    ui.painter().rect_filled(r, 7.0, fill);
    ui.painter().text(r.center(), egui::Align2::CENTER_CENTER, label, egui::FontId::proportional(13.0), theme::text());
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    resp
}

/// A row of equal tiles; returns the index clicked.
fn tile_row(ui: &mut egui::Ui, items: &[(usize, &str, &str)], armed: Option<usize>) -> Option<usize> {
    let gap = 6.0;
    let w = (ui.available_width() - gap * (items.len() as f32 - 1.0)) / items.len() as f32;
    let mut out = None;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = gap;
        for (tool, label, tip) in items {
            if tile(ui, label, w, armed == Some(*tool)).on_hover_text(*tip).clicked() {
                out = Some(*tool);
            }
        }
    });
    out
}

fn group_title(ui: &mut egui::Ui, t: &str) {
    ui.add_space(6.0);
    ui.label(egui::RichText::new(t).size(12.0).color(theme::text_dim()));
}

/// An eye drawn with strokes (open, or struck through when hidden).
fn eye(p: &egui::Painter, c: egui::Pos2, hidden: bool, col: Color32) {
    let st = Stroke::new(1.4, col);
    let pts: Vec<egui::Pos2> = (0..=24)
        .map(|i| {
            let a = i as f32 / 24.0 * std::f32::consts::TAU;
            c + vec2(7.0 * a.cos(), 4.2 * a.sin() * if a.sin() > 0.0 { 1.0 } else { 1.0 })
        })
        .collect();
    p.add(egui::Shape::line(pts, st));
    p.circle_filled(c, 2.0, col);
    if hidden {
        p.line_segment([c + vec2(-7.0, 5.0), c + vec2(7.0, -5.0)], Stroke::new(3.0, Color32::from_rgb(40, 40, 42)));
        p.line_segment([c + vec2(-7.0, 5.0), c + vec2(7.0, -5.0)], st);
    }
}

/// One mask in the list: name, what it's made of, and an eye. Returns (row clicked, eye clicked).
fn mask_row(ui: &mut egui::Ui, m: &Mask, id: usize) -> (egui::Response, bool) {
    let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 46.0), Sense::click());
    let eye_r = Rect::from_center_size(r.right_center() - vec2(20.0, 0.0), vec2(30.0, 30.0));
    let eye_resp = ui.interact(eye_r, ui.scope_id().with(("mask_eye", id)), Sense::click());
    let p = ui.painter();
    let fill = if resp.hovered() || eye_resp.hovered() { theme::ui(Color32::from_rgb(56, 56, 60)) } else { theme::ui(Color32::from_rgb(46, 46, 49)) };
    p.rect_filled(r, 9.0, fill);
    let name_col = if m.hidden { theme::text_dim() } else { theme::text() };
    let text_w = r.width() - 60.0;
    let name = p.layout(m.name.clone(), egui::FontId::proportional(14.0), name_col, text_w);
    p.galley(r.left_top() + vec2(12.0, 7.0), name, name_col);
    let sub = p.layout(summary(m), egui::FontId::proportional(11.5), theme::text_dim(), text_w);
    p.galley(r.left_top() + vec2(12.0, 26.0), sub, theme::text_dim());
    if eye_resp.hovered() {
        p.rect_filled(eye_r, 6.0, theme::ui(Color32::from_rgb(70, 70, 74)));
    }
    eye(p, eye_r.center(), m.hidden, if m.hidden { theme::text_dim() } else { theme::text() });
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    let eye_clicked = eye_resp.on_hover_text(if m.hidden { "Show this mask's effect" } else { "Hide this mask's effect" }).clicked();
    (resp, eye_clicked)
}

/// The armed tool, as a banner with Cancel.
fn armed_banner(ui: &mut egui::Ui, d: &mut DevState) {
    let Some(a) = d.mask.armed else { return };
    let text = match a.tool {
        T_LINEAR => "Drag on the photo. The effect is full where you start and fades out where you let go.",
        T_RADIAL => "Drag on the photo from the centre outwards. Hold Shift for a circle.",
        T_LASSO => "Draw around an area: when you let go, the inside is filled. Draw again to add more, hold Alt to cut out. Esc when done.",
        _ => "Paint on the photo. Hold Alt to erase.",
    };
    egui::Frame::new().fill(Color32::from_rgb(28, 52, 84)).corner_radius(9.0).inner_margin(egui::Margin::symmetric(12, 10)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button("Cancel").on_hover_text("Esc").clicked() {
                    d.mask.armed = None;
                }
                ui.add(egui::Label::new(egui::RichText::new(text).size(12.5).color(theme::text())).wrap());
            });
        });
    });
    ui.add_space(6.0);
}

/// The Masks tab: the list of masks, or the open mask.
pub(super) fn masks_panel(ui: &mut egui::Ui, d: &mut DevState, lib: &mut MaskLibrary) {
    ui.spacing_mut().item_spacing.y = 6.0;
    if !ui.ctx().egui_wants_keyboard_input() {
        let (o, r) = ui.input(|i| (i.modifiers.alt && i.key_pressed(Key::O), i.modifiers.alt && i.key_pressed(Key::R)));
        if o {
            use_tool(d, T_OBJECT, None, Op::Add);
        }
        if r {
            use_tool(d, T_DEPTH, None, Op::Add);
        }
    }
    if d.mask.sel.is_some_and(|s| s < d.params.masks.len()) {
        mask_detail(ui, d, lib);
    } else {
        d.mask.sel = None;
        mask_list(ui, d, lib);
    }
}

fn mask_list(ui: &mut egui::Ui, d: &mut DevState, lib: &mut MaskLibrary) {
    ui.add_space(4.0);
    armed_banner(ui, d);
    let mut hover = None;
    if d.params.masks.is_empty() {
        ui.label(egui::RichText::new("Adjust part of the photo").size(15.0).color(theme::text()));
        ui.label(egui::RichText::new("Pick what to select. You can refine it and change its look afterwards.").size(12.5).color(theme::text_dim()));
    } else {
        let mut open = None;
        for i in 0..d.params.masks.len() {
            let (r, eye_clicked) = mask_row(ui, &d.params.masks[i], i);
            if eye_clicked {
                d.params.masks[i].hidden = !d.params.masks[i].hidden;
            } else if r.clicked() {
                open = Some(i);
            }
            if r.hovered() {
                hover = Some(i);
            }
        }
        if let Some(i) = open {
            d.mask.sel = Some(i);
            d.mask.part = 0;
            d.mask.armed = None;
        }
        ui.add_space(4.0);
        ui.label(egui::RichText::new("New mask").size(13.5).color(theme::text()));
    }
    d.mask.hover_row = hover;
    let armed = d.mask.armed.filter(|a| a.target.is_none()).map(|a| a.tool);
    let mut pick = None;
    group_title(ui, "Find automatically");
    pick = pick.or(tile_row(ui, &[(0, "Subject", "The main subject"), (2, "People", "Every person in the photo"), (1, "Sky", "The sky")], armed));
    pick = pick.or(tile_row(ui, &[(3, "Background", "Everything but the main subject"), (T_ANIMAL, "Animals", "Birds and other animals, cut out one by one")], armed));
    pick = pick.or(tile_row(ui, &[(T_OBJECT, "Objects", "Drag a box around a thing, or click it (Alt+O)"), (T_DEPTH, "Depth", "Near or far parts of the photo, from the depth map (Alt+R)")], armed));
    group_title(ui, "Landscape");
    let land: Vec<(usize, &str, &str)> = lumen_ai_kinds().into_iter().enumerate().map(|(i, n)| (T_LAND + i, n, "Found by the landscape model")).collect();
    for row in land.chunks(3) {
        pick = pick.or(tile_row(ui, row, armed));
    }
    group_title(ui, "Draw");
    pick = pick.or(tile_row(ui, &[(T_BRUSH, "Brush", "Paint an area (K)"), (T_LINEAR, "Linear", "A straight fade, like a graduated filter (M)"), (T_RADIAL, "Radial", "An oval with a soft edge (Shift+M)")], armed));
    pick = pick.or(tile_row(ui, &[(T_LASSO, "Lasso", "Draw an outline: the inside is masked (Shift+L)")], armed));
    group_title(ui, "Select by range");
    pick = pick.or(tile_row(ui, &[(T_COLOR, "Color", "Areas of a colour you click (Shift+J)"), (T_LUMA, "Brightness", "Areas between two brightness levels (Shift+Q)")], armed));
    if let Some(i) = pick {
        if armed == Some(i) {
            d.mask.armed = None;
        } else {
            use_tool(d, i, None, Op::Add);
        }
    }
    if !lib.saved.is_empty() {
        group_title(ui, "Saved masks");
        let (mut add, mut delete) = (None, None);
        for (i, (n, _)) in lib.saved.iter().enumerate() {
            ui.horizontal(|ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.small_button("Remove").on_hover_text("Remove from saved masks").clicked() {
                        delete = Some(i);
                    }
                    if tile(ui, n, ui.available_width(), false).on_hover_text("Add this mask to the photo").clicked() {
                        add = Some(i);
                    }
                });
            });
        }
        if let Some(i) = add {
            d.params.masks.push(lib.saved[i].1.clone());
            d.mask.sel = Some(d.params.masks.len() - 1);
            d.mask.part = 0;
        }
        if let Some(i) = delete {
            lib.saved.remove(i);
            lib.save();
        }
    }
    if !d.params.masks.is_empty() {
        ui.add_space(10.0);
        ui.checkbox(&mut d.mask.overlay, "Show mask overlay").on_hover_text("O  ·  Shift+O changes its colour");
    }
}

/// The menu of tools for adding to / taking away from the open mask.
fn refine_menu(ui: &mut egui::Ui) -> Option<(usize, Op)> {
    let mut out = None;
    let mut names: Vec<(usize, &str)> = vec![(0, "Subject"), (2, "People"), (1, "Sky"), (3, "Background"), (T_ANIMAL, "Animals"), (T_OBJECT, "Objects"), (T_DEPTH, "Depth"), (T_BRUSH, "Brush"), (T_LINEAR, "Linear"), (T_RADIAL, "Radial"), (T_LASSO, "Lasso"), (T_COLOR, "Color"), (T_LUMA, "Brightness")];
    names.extend(lumen_ai_kinds().into_iter().enumerate().map(|(i, n)| (T_LAND + i, n)));
    ui.menu_button("Add or Subtract…", |ui| {
        for (title, op) in [("Add to the area", Op::Add), ("Subtract from the area", Op::Subtract), ("Keep only the overlap with", Op::Intersect)] {
            ui.menu_button(title, |ui| {
                for &(t, n) in &names {
                    if ui.button(n).clicked() {
                        out = Some((t, op));
                        ui.close();
                    }
                }
            });
        }
    })
    .response
    .on_hover_text("Refine the area with another tool");
    out
}

fn mask_detail(ui: &mut egui::Ui, d: &mut DevState, lib: &mut MaskLibrary) {
    let sel = d.mask.sel.unwrap();
    d.mask.hover_row = None;
    d.mask.part = d.mask.part.min(d.params.masks[sel].parts.len() - 1);
    // Header: back, name, menu.
    let mut action: Option<&str> = None;
    ui.add_space(2.0);
    ui.horizontal(|ui| {
        let back = ui.add(egui::Button::new(egui::RichText::new("‹  Masks").size(14.0).color(theme::ACCENT)).frame(false)).on_hover_text("Back to all masks (Esc)");
        if back.clicked() {
            action = Some("back");
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.menu_button(egui::RichText::new("···").size(15.0), |ui| {
                for a in ["Rename…", "Invert Mask", "Duplicate", "Duplicate and Invert", "Save Mask…"] {
                    if ui.button(a).clicked() {
                        action = Some(a);
                        ui.close();
                    }
                }
                ui.separator();
                ui.checkbox(&mut d.mask.pins, "Show Pins (H)");
                ui.menu_button("Overlay Color", |ui| {
                    for (i, (n, _)) in OVERLAY_COLORS.iter().enumerate() {
                        if ui.selectable_label(d.mask.overlay_color == i, *n).clicked() {
                            d.mask.overlay_color = i;
                            ui.close();
                        }
                    }
                });
                ui.menu_button("Overlay Mode", |ui| {
                    for (i, n) in OVERLAY_MODES.iter().enumerate() {
                        if ui.selectable_label(d.mask.overlay_mode == i, *n).clicked() {
                            d.mask.overlay_mode = i;
                            d.mask.overlay = true;
                            ui.close();
                        }
                    }
                });
                ui.separator();
                if ui.button("Delete Mask").clicked() {
                    action = Some("Delete");
                    ui.close();
                }
            });
        });
    });
    // Name (double-click to rename).
    if let Some((_, name)) = &mut d.mask.renaming {
        if let Some(ok) = name_row(ui, "Name", name) {
            let n = Mask::clean_name(name);
            if ok && !n.is_empty() {
                d.params.masks[sel].name = n;
            }
            d.mask.renaming = None;
        }
    } else {
        let r = ui.add(egui::Label::new(egui::RichText::new(&d.params.masks[sel].name).size(18.0).strong().color(theme::text())).sense(Sense::click()).truncate());
        if r.on_hover_text("Double-click to rename").double_clicked() {
            action = Some("Rename…");
        }
    }
    if let Some(name) = &mut d.mask.naming_saved {
        if let Some(ok) = name_row(ui, "Save as", name) {
            let n = Mask::clean_name(name);
            if ok && !n.is_empty() {
                lib.saved.retain(|(k, _)| *k != n);
                lib.saved.push((n, d.params.masks[sel].clone()));
                lib.save();
            }
            d.mask.naming_saved = None;
        }
    }
    armed_banner(ui, d);

    // The area: its parts (when more than one), invert, refine.
    ui.add_space(4.0);
    let nparts = d.params.masks[sel].parts.len();
    let mut part_action: Option<(usize, &str)> = None;
    if nparts > 1 {
        for j in 0..nparts {
            let p = &d.params.masks[sel].parts[j];
            let label = format!("{}{}", op_mark(p.op, j == 0), part_text(p));
            ui.horizontal(|ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.small_button("Remove").clicked() {
                        part_action = Some((j, "delete"));
                    }
                    let r = ui.add_sized([ui.available_width(), 26.0], egui::Button::selectable(d.mask.part == j, label).truncate());
                    if r.clicked() {
                        d.mask.part = j;
                        d.mask.picking_color = false;
                    }
                });
            });
        }
    }
    ui.horizontal(|ui| {
        let inv = d.params.masks[sel].parts[d.mask.part].invert;
        if ui.selectable_label(inv, "Invert").on_hover_text(if nparts > 1 { "Invert the selected part" } else { "Affect everything except this area" }).clicked() {
            part_action = Some((d.mask.part, "invert"));
        }
        if let Some((t, op)) = refine_menu(ui) {
            use_tool(d, t, Some(sel), op);
        }
    });
    if let Some((j, a)) = part_action {
        let m = &mut d.params.masks[sel];
        if a == "invert" {
            m.parts[j].invert = !m.parts[j].invert;
        } else {
            m.parts.remove(j);
            m.parts[0].op = Op::Add;
            d.mask.part = d.mask.part.min(m.parts.len() - 1);
        }
    }

    // People: where each found person is in the shown photo (for thumbnails).
    let part = d.mask.part;
    let each = match d.params.masks[sel].parts[part].kind {
        MaskKind::Ai { what: w @ (1 | 3), .. } => Some(w),
        _ => None,
    };
    let (one, many, them) = if each == Some(3) { ("animal", "animals", "this animal") } else { ("person", "people", "this person") };
    let people: Option<Vec<([f32; 2], Rect)>> = match (each, &d.img) {
        (Some(kind), Some(img)) => img.found(kind).map(|ps| {
            let geo = Geometry::of(&img, &d.params);
            ps.iter()
                .map(|q| {
                    let [l, t, r, b] = q.bbox;
                    let pts = [(l, t), (r, t), (l, b), (r, b)].map(|(x, y)| geo.source_to_out_frac(x, y));
                    let (x0, x1) = pts.iter().fold((1f32, 0f32), |a, p| (a.0.min(p.0), a.1.max(p.0)));
                    let (y0, y1) = pts.iter().fold((1f32, 0f32), |a, p| (a.0.min(p.1), a.1.max(p.1)));
                    (q.centre, Rect::from_min_max(egui::pos2(x0.clamp(0.0, 1.0), y0.clamp(0.0, 1.0)), egui::pos2(x1.clamp(0.0, 1.0), y1.clamp(0.0, 1.0))))
                })
                .collect()
        }),
        _ => None,
    };
    let tex = d.tex.clone();
    let person_of = |p: [f32; 2]| d.img.as_ref().and_then(|i| i.found_at(each.unwrap_or(1), p));
    let mut split: Option<Vec<[f32; 2]>> = None;
    let single_part = d.params.masks[sel].parts.len() == 1;
    let mut person_hover = None;
    if let (MaskKind::Ai { what: 1 | 3, exclude }, Some(people)) = (&mut d.params.masks[sel].parts[part].kind, &people) {
        ui.add_space(4.0);
        if people.is_empty() {
            w::dim_text(ui, format!("No {many} found in this photo."));
        } else {
            let gone: Vec<usize> = exclude.iter().filter_map(|p| person_of(*p)).collect();
            let n = people.len();
            w::dim_text(ui, format!("{} of {n} {} in the mask, each in its own colour. Click one to take it out or put it back.", n - gone.len(), if n == 1 { one } else { many }));
            let cols = 4;
            let gap = 6.0;
            let tw = (ui.available_width() - gap * (cols as f32 - 1.0)) / cols as f32;
            let th = tw * 1.3;
            let mut toggle = None;
            for row in (0..n).collect::<Vec<_>>().chunks(cols) {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = gap;
                    for &i in row {
                        let (r, resp) = ui.allocate_exact_size(vec2(tw, th), Sense::click());
                        let out = !gone.contains(&i);
                        let painter = ui.painter_at(r);
                        painter.rect_filled(r, 8.0, theme::ui(Color32::from_rgb(46, 46, 49)));
                        if let Some(t) = &tex {
                            // The person's box, widened to the tile's shape.
                            let [tw_px, th_px] = { let s = t.resolution(); [s[0] as f32, s[1] as f32] };
                            let b = people[i].1;
                            let (mut w_px, mut h_px) = (b.width() * tw_px, b.height() * th_px);
                            let want = r.width() / r.height();
                            if w_px / h_px.max(1.0) < want {
                                w_px = h_px * want;
                            } else {
                                h_px = w_px / want;
                            }
                            let c = b.center();
                            let uv = Rect::from_center_size(c, vec2(w_px / tw_px, h_px / th_px));
                            let shift = vec2((0.0 - uv.min.x).max(0.0) - (uv.max.x - 1.0).max(0.0), (0.0 - uv.min.y).max(0.0) - (uv.max.y - 1.0).max(0.0));
                            let uv = uv.translate(shift);
                            egui::Image::new((t.id(), r.size())).uv(uv).corner_radius(8.0).paint_at(ui, r);
                        }
                        if !out {
                            painter.rect_filled(r, 8.0, Color32::from_black_alpha(160));
                        }
                        // Its colour in the overlay.
                        let [cr, cg, cb] = lumen_develop::INDIVIDUAL_COLORS[i % lumen_develop::INDIVIDUAL_COLORS.len()].map(|v| (v * 255.0) as u8);
                        let col = Color32::from_rgb(cr, cg, cb);
                        if out {
                            painter.rect_stroke(r, 8.0, Stroke::new(2.0, col), egui::StrokeKind::Inside);
                        }
                        painter.circle_filled(r.left_bottom() + vec2(11.0, -11.0), 5.0, col);
                        if resp.hovered() {
                            painter.rect_stroke(r, 8.0, Stroke::new(2.0, theme::ACCENT), egui::StrokeKind::Inside);
                            person_hover = Some(i);
                            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                        }
                        // Check mark: in the mask or not.
                        let c = r.right_top() + vec2(-12.0, 12.0);
                        if out {
                            painter.circle_filled(c, 8.0, theme::ACCENT);
                            painter.add(egui::Shape::line(vec![c + vec2(-3.5, 0.0), c + vec2(-1.0, 2.8), c + vec2(3.8, -2.8)], Stroke::new(1.8, Color32::WHITE)));
                        } else {
                            painter.circle_filled(c, 8.0, Color32::from_black_alpha(120));
                            painter.circle_stroke(c, 8.0, Stroke::new(1.5, Color32::from_white_alpha(200)));
                        }
                        if resp.on_hover_text(if out { format!("Take {them} out of the mask") } else { format!("Put {them} back in the mask") }).clicked() {
                            toggle = Some(i);
                        }
                    }
                });
            }
            if let Some(i) = toggle {
                if gone.contains(&i) {
                    exclude.retain(|p| person_of(*p) != Some(i));
                } else {
                    exclude.push(people[i].0);
                }
            }
            ui.horizontal(|ui| {
                if !gone.is_empty() && ui.button("Include Everyone").clicked() {
                    exclude.clear();
                }
                if n - gone.len() > 1 && single_part {
                    if ui.button(if each == Some(3) { "Separate Mask per Animal" } else { "Separate Mask per Person" }).on_hover_text("Make one mask for each, so each can look different").clicked() {
                        split = Some(people.iter().enumerate().filter(|(i, _)| !gone.contains(i)).map(|(_, p)| p.0).collect());
                    }
                }
            });
        }
    }
    d.mask.person_hover = person_hover;
    if let Some(keep) = split {
        let all: Vec<[f32; 2]> = people.as_ref().map(|p| p.iter().map(|q| q.0).collect()).unwrap_or_default();
        let base = d.params.masks[sel].clone();
        let mut made = Vec::new();
        for (k, c) in keep.iter().enumerate() {
            let mut m = base.clone();
            m.name = format!("{} {}", if each == Some(3) { "Animal" } else { "Person" }, k + 1);
            m.parts[0].kind = MaskKind::Ai { what: each.unwrap_or(1), exclude: all.iter().filter(|p| *p != c).copied().collect() };
            made.push(m);
        }
        d.params.masks.splice(sel..=sel, made);
        d.mask.sel = Some(sel);
        d.mask.part = 0;
        return;
    }

    // The selected part's own controls.
    let img_ref = d.img.clone();
    let depth_ready = d.img.as_ref().is_some_and(|i| i.depth_ready());
    let mu = &mut d.mask;
    let m = &mut d.params.masks[sel];
    match &mut m.parts[part].kind {
        MaskKind::Brush { dabs, feather } => {
            ui.add_space(4.0);
            let mut mode = usize::from(mu.erase);
            ui.horizontal(|ui| {
                if w::segmented(ui, &mut mode, &["Paint", "Erase"]) {
                    mu.erase = mode == 1;
                }
                let mut slot = mu.brush_slot;
                if w::segmented(ui, &mut slot, &["A", "B"]) && slot != mu.brush_slot {
                    mu.switch_brush();
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.small_button("Clear").on_hover_text("Remove all strokes").clicked() {
                        dabs.clear();
                    }
                });
            });
            w::slider(ui, "Size", &mut mu.brush_size, 0.5..=25.0, 4.0, 1, Track::Plain).on_hover_text("[ and ]");
            w::slider(ui, "Feather", &mut mu.brush_feather, 0.0..=100.0, 50.0, 0, Track::Plain).on_hover_text("Shift+[ and Shift+]");
            w::slider(ui, "Flow", &mut mu.brush_flow, 5.0..=100.0, 80.0, 0, Track::Plain);
            w::slider(ui, "Density", &mut mu.brush_density, 5.0..=100.0, 100.0, 0, Track::Plain);
            ui.checkbox(&mut mu.auto_mask, "Auto Mask").on_hover_text("Paint only on colours like the one under the centre of the brush, so the edges of things stay clean");
            *feather = mu.brush_feather;
            if mu.armed.is_none() {
                w::dim_text(ui, "Paint on the photo to add. Alt erases, / switches brush A and B, Shift paints straight lines.");
            }
        }
        MaskKind::Lasso { feather, .. } => {
            w::slider(ui, "Feather", feather, 0.0..=100.0, 20.0, 0, Track::Plain).on_hover_text("How soft the edge is");
            mu.lasso_feather = *feather;
            ui.horizontal(|ui| {
                if ui.button("Draw More").on_hover_text("Draw more outlines into this mask; hold Alt to cut out").clicked() {
                    mu.armed = Some(Armed { tool: T_LASSO, target: Some(sel), op: Op::Add });
                }
                if ui.button("Cut Out").on_hover_text("Draw an outline to take out of this mask").clicked() {
                    mu.armed = Some(Armed { tool: T_LASSO, target: Some(sel), op: Op::Subtract });
                }
            });
        }
        MaskKind::Linear { .. } => w::dim_text(ui, "Drag the dot to move, the middle line to turn, an outer line to make the fade longer or shorter."),
        MaskKind::Radial { angle, feather, .. } => {
            w::slider(ui, "Feather", feather, 0.0..=100.0, 50.0, 0, Track::Plain);
            w::slider(ui, "Angle", angle, -90.0..=90.0, 0.0, 0, Track::Plain);
            w::dim_text(ui, "Drag inside to move, a dot on the edge to resize, just outside the edge to turn.");
        }
        MaskKind::Color { samples, tolerance } => {
            ui.horizontal(|ui| {
                if w::icon_button(ui, w::Icon::Eyedropper, "Pick a colour in the photo. Shift+click adds more.", mu.picking_color, None).clicked() {
                    mu.picking_color = !mu.picking_color;
                }
                let mut gone = None;
                for (k, [h, s]) in samples.iter().enumerate() {
                    let (r, resp) = ui.allocate_exact_size(vec2(22.0, 22.0), Sense::click());
                    ui.painter().rect_filled(r, 5.0, Color32::from(egui::ecolor::Hsva::new(*h / 360.0, *s, 0.85, 1.0)));
                    if resp.on_hover_text("Click to remove this colour").clicked() {
                        gone = Some(k);
                    }
                }
                if let Some(k) = gone {
                    samples.remove(k);
                }
                if samples.is_empty() || mu.picking_color {
                    w::dim_text(ui, if samples.is_empty() { "Click a colour in the photo" } else { "Shift+click to add more" });
                }
            });
            w::slider(ui, "Range", tolerance, 5.0..=100.0, 35.0, 0, Track::Plain).on_hover_text("How different a colour can be and still count");
        }
        MaskKind::Luminance { lo, hi, smooth } => {
            ui.checkbox(&mut mu.show_luma, "Show Luminance Map").on_hover_text("See the photo in black and white with the selected range coloured");
            w::slider(ui, "From", lo, 0.0..=100.0, 60.0, 0, Track::Gradient(&[Color32::BLACK, Color32::WHITE]));
            w::slider(ui, "To", hi, 0.0..=100.0, 100.0, 0, Track::Gradient(&[Color32::BLACK, Color32::WHITE]));
            if *lo > *hi {
                std::mem::swap(lo, hi);
            }
            w::slider(ui, "Softness", smooth, 0.0..=100.0, 25.0, 0, Track::Plain);
        }
        MaskKind::Object { a, b } => {
            let ready = img_ref.as_ref().is_some_and(|i| i.object_ready(*a, *b));
            w::dim_text(ui, if ready { "Outlined by AI. Add or subtract parts to refine it." } else { "Finding the object…" });
        }
        MaskKind::Depth { lo, hi, smooth } => {
            w::dim_text(ui, if depth_ready { "0 is the farthest part of the photo, 100 the nearest." } else { "Making the depth map…" });
            let track = [Color32::from_rgb(40, 90, 230), Color32::from_rgb(255, 140, 30)];
            w::slider(ui, "From", lo, 0.0..=100.0, 60.0, 0, Track::Gradient(&track));
            w::slider(ui, "To", hi, 0.0..=100.0, 100.0, 0, Track::Gradient(&track));
            if *lo > *hi {
                std::mem::swap(lo, hi);
            }
            w::slider(ui, "Softness", smooth, 0.0..=100.0, 20.0, 0, Track::Plain);
        }
        MaskKind::Ai { what, .. } => {
            let k = *what as usize % N_AI;
            if mu.ai_started[k] && !mu.ai_seen[k] {
                w::dim_text(ui, match k {
                    1 => "Finding the people in the photo…",
                    3 => "Finding the animals in the photo…",
                    _ => "Finding it in the photo…",
                });
            }
        }
    }

    // The look: amount, effects, sliders.
    ui.add_space(6.0);
    let mut apply: Option<LocalAdj> = None;
    let mut delete_preset = None;
    if w::section(ui, "Effect", |ui| {
        ui.menu_button("Presets", |ui| {
            for (n, t) in EFFECTS {
                if ui.button(n).clicked() {
                    apply = Some(LocalAdj::from_text(t));
                    ui.close();
                }
            }
            if !lib.presets.is_empty() {
                ui.separator();
                for (i, (n, a)) in lib.presets.iter().enumerate() {
                    ui.horizontal(|ui| {
                        if ui.button(n).clicked() {
                            apply = Some(*a);
                            ui.close();
                        }
                        if ui.small_button("Remove").clicked() {
                            delete_preset = Some(i);
                        }
                    });
                }
            }
            ui.separator();
            if ui.button("Save as Preset…").clicked() {
                mu.naming_preset = Some(String::from("My effect"));
                ui.close();
            }
            if ui.button("Reset All").clicked() {
                apply = Some(LocalAdj::default());
                ui.close();
            }
        });
    }) {
        if let Some(name) = &mut mu.naming_preset {
            if let Some(ok) = name_row(ui, "Preset", name) {
                let n = Mask::clean_name(name);
                if ok && !n.is_empty() {
                    lib.presets.retain(|(k, _)| *k != n);
                    lib.presets.push((n, m.adj));
                    lib.save();
                }
                mu.naming_preset = None;
            }
        }
        w::slider_fmt(ui, "Amount", &mut m.amount, 0.0..=200.0, 100.0, 1.0, Track::Plain, &|v| format!("{v:.0}%"), &|v| format!("{v:.0}%"))
            .on_hover_text("Strength of everything below");
    }
    if let Some(a) = apply {
        m.adj = a;
    }
    if let Some(i) = delete_preset {
        lib.presets.remove(i);
        lib.save();
    }
    let a = &mut m.adj;
    if w::section(ui, "Light", |_| {}) {
        w::slider(ui, "Exposure", &mut a.exposure, -4.0..=4.0, 0.0, 2, Track::Plain);
        w::slider(ui, "Contrast", &mut a.contrast, -100.0..=100.0, 0.0, 0, Track::Plain);
        w::slider(ui, "Highlights", &mut a.highlights, -100.0..=100.0, 0.0, 0, Track::Plain);
        w::slider(ui, "Shadows", &mut a.shadows, -100.0..=100.0, 0.0, 0, Track::Plain);
        w::slider(ui, "Whites", &mut a.whites, -100.0..=100.0, 0.0, 0, Track::Plain);
        w::slider(ui, "Blacks", &mut a.blacks, -100.0..=100.0, 0.0, 0, Track::Plain);
    }
    if w::section(ui, "Color", |_| {}) {
        w::slider(ui, "Temp", &mut a.temp, -100.0..=100.0, 0.0, 0, Track::Gradient(w::TEMP_TRACK));
        w::slider(ui, "Tint", &mut a.tint, -100.0..=100.0, 0.0, 0, Track::Gradient(w::TINT_TRACK));
        w::slider(ui, "Saturation", &mut a.saturation, -100.0..=100.0, 0.0, 0, Track::Gradient(w::SAT_TRACK));
        let hue_track: Vec<Color32> = (0..=12).map(|i| Color32::from(egui::ecolor::Hsva::new(((i as f32 / 12.0) + 0.5) % 1.0, 0.7, 0.9, 1.0))).collect();
        w::slider(ui, "Hue shift", &mut a.hue, -180.0..=180.0, 0.0, 0, Track::Gradient(&hue_track));
        let tint_track: Vec<Color32> = (0..=12).map(|i| Color32::from(egui::ecolor::Hsva::new(i as f32 / 12.0, 0.8, 0.9, 1.0))).collect();
        w::slider_fmt(ui, "Tint color", &mut a.color_hue, 0.0..=360.0, 0.0, 1.0, Track::Gradient(&tint_track), &|v| format!("{v:.0}°"), &|v| format!("{v:.0}°"));
        let tint_col = Color32::from(egui::ecolor::Hsva::new(a.color_hue / 360.0, 0.8, 0.9, 1.0));
        w::slider(ui, "Tint amount", &mut a.color_sat, 0.0..=100.0, 0.0, 0, Track::Gradient(&[Color32::from_gray(140), tint_col]));
    }
    if w::section(ui, "Detail", |_| {}) {
        w::slider(ui, "Texture", &mut a.texture, -100.0..=100.0, 0.0, 0, Track::Plain);
        w::slider(ui, "Clarity", &mut a.clarity, -100.0..=100.0, 0.0, 0, Track::Plain);
        w::slider(ui, "Dehaze", &mut a.dehaze, -100.0..=100.0, 0.0, 0, Track::Plain);
    }
    ui.add_space(10.0);
    ui.checkbox(&mut mu.overlay, "Show mask overlay").on_hover_text("O  ·  Shift+O changes its colour");
    ui.add_space(12.0);

    match action {
        Some("back") => {
            d.mask.sel = None;
            d.mask.armed = None;
            d.mask.picking_color = false;
        }
        Some("Rename…") => d.mask.renaming = Some((sel, d.params.masks[sel].name.clone())),
        Some("Invert Mask") => d.params.masks[sel].invert = !d.params.masks[sel].invert,
        Some(a @ ("Duplicate" | "Duplicate and Invert")) => {
            let mut c = d.params.masks[sel].clone();
            c.name = Mask::clean_name(&format!("{} copy", c.name));
            if a == "Duplicate and Invert" {
                c.invert = !c.invert;
            }
            d.params.masks.insert(sel + 1, c);
            d.mask.sel = Some(sel + 1);
            d.mask.part = 0;
        }
        Some("Save Mask…") => d.mask.naming_saved = Some(d.params.masks[sel].name.clone()),
        Some("Delete") => delete_mask(d, sel),
        _ => {}
    }
}

fn delete_mask(d: &mut DevState, i: usize) {
    d.params.masks.remove(i);
    d.mask.sel = match d.mask.sel {
        Some(s) if s == i => None,
        Some(s) if s > i => Some(s - 1),
        s => s,
    };
    d.mask.part = 0;
    d.mask.renaming = None;
}

/// True when the mouse on the photo belongs to the mask tools (no pan or click-zoom).
pub(super) fn mask_active(d: &DevState) -> bool {
    if d.tab != 2 || d.before || d.img.is_none() {
        return false;
    }
    if d.mask.armed.is_some() || d.mask.picking_color {
        return true;
    }
    let Some(m) = d.mask.sel.and_then(|s| d.params.masks.get(s)) else { return false };
    m.parts.get(d.mask.part).is_some_and(|p| matches!(p.kind, MaskKind::Brush { .. } | MaskKind::Linear { .. } | MaskKind::Radial { .. } | MaskKind::Ai { what: 1 | 3, .. }))
}

/// Starts AI masks in the background and notices when they're ready. True while one is
/// still being made.
pub(super) fn poll_ai(d: &mut DevState, ctx: &egui::Context) -> bool {
    let Some(img) = d.img.clone() else { return false };
    let mut wanted = [false; N_AI];
    let mut objects = Vec::new();
    for m in &d.params.masks {
        for p in &m.parts {
            if let MaskKind::Ai { what, .. } = p.kind {
                wanted[what as usize % N_AI] = true;
            }
            if let MaskKind::Object { a, b } = p.kind {
                objects.push((a, b));
            }
        }
    }
    let mut busy = false;
    for (a, b) in objects {
        if img.object_ready(a, b) {
            if let Some(i) = d.mask.obj_started.iter().position(|o| *o == (a, b)) {
                d.mask.obj_started.remove(i);
                d.dirty = true;
                d.zkey = None;
            }
        } else {
            busy = true;
            if !d.mask.obj_started.contains(&(a, b)) {
                d.mask.obj_started.push((a, b));
                let (im, c) = (img.clone(), ctx.clone());
                std::thread::spawn(move || {
                    im.prepare_object(a, b);
                    c.request_repaint();
                });
            }
        }
    }
    for k in 0..N_AI {
        if !wanted[k] {
            continue;
        }
        if img.ai_mask_ready(k as u8) {
            if !d.mask.ai_seen[k] {
                d.mask.ai_seen[k] = true;
                d.dirty = true;
                d.zkey = None;
            }
            // The full-size image (zoom) and the thumbnail reuse the same result.
            if let Some(f) = &d.full {
                f.copy_ai_masks(&img);
            }
            if let Some(s) = &d.small {
                s.copy_ai_masks(&img);
            }
        } else {
            busy = true;
            if !d.mask.ai_started[k] {
                d.mask.ai_started[k] = true;
                let (im, c) = (img.clone(), ctx.clone());
                std::thread::spawn(move || {
                    im.prepare_ai_mask(k as u8);
                    c.request_repaint();
                });
            }
        }
    }
    if busy {
        ctx.request_repaint_after(std::time::Duration::from_millis(100));
    }
    busy
}

/// Where a mask's pin goes (photo fractions): its first gradient or brush part.
fn pin_of(m: &Mask) -> Option<[f32; 2]> {
    m.parts.iter().find_map(|p| match &p.kind {
        MaskKind::Linear { a, b } => Some([(a[0] + b[0]) / 2.0, (a[1] + b[1]) / 2.0]),
        MaskKind::Radial { c, .. } => Some(*c),
        MaskKind::Brush { dabs, .. } => dabs.first().map(|d| [d.x, d.y]),
        _ => None,
    })
}

/// On-photo mask editing. `img_rect` is where the (cropped) result is drawn.
pub(super) fn mask_view(ui: &egui::Ui, d: &mut DevState, resp: &egui::Response, img_rect: Rect) {
    // Keys (not while typing): K brush, M linear, Shift+M radial, Shift+J colour, Shift+Q
    // luminance, Shift+W masks tab, O overlay, Shift+O overlay colour, H pins, [ ] size,
    // Shift+[ ] feather, Delete removes the selected part (or the mask).
    let typing = ui.ctx().egui_wants_keyboard_input();
    let keys = if typing {
        [false; 13]
    } else {
        ui.input(|i| {
            let (plain, shift) = (i.modifiers.is_none(), i.modifiers.shift_only());
            [
                plain && i.key_pressed(Key::K),
                plain && i.key_pressed(Key::M),
                shift && i.key_pressed(Key::M),
                shift && i.key_pressed(Key::J),
                shift && i.key_pressed(Key::Q),
                shift && i.key_pressed(Key::W),
                plain && i.key_pressed(Key::O),
                shift && i.key_pressed(Key::O),
                plain && i.key_pressed(Key::H),
                i.key_pressed(Key::OpenBracket) && !i.modifiers.command,
                i.key_pressed(Key::CloseBracket) && !i.modifiers.command,
                plain && i.key_pressed(Key::Delete),
                plain && i.key_pressed(Key::Slash),
            ]
        })
    };
    let (shift_held, alt, ctrl) = ui.input(|i| (i.modifiers.shift, i.modifiers.alt, i.modifiers.command));
    let released = !ui.input(|i| i.pointer.any_down());
    if d.img.is_some() && !d.before {
        for (k, tool) in [(0, T_BRUSH), (1, T_LINEAR), (2, T_RADIAL), (3, T_COLOR), (4, T_LUMA)] {
            if keys[k] {
                use_tool(d, tool, None, Op::Add);
            }
        }
        if !typing && ui.input(|i| i.modifiers.shift_only() && i.key_pressed(Key::L)) {
            use_tool(d, T_LASSO, None, Op::Add);
        }
    }
    if keys[5] {
        d.tab = if d.tab == 2 { 0 } else { 2 };
    }
    d.mask.pin_hover = None;
    if d.tab != 2 {
        return;
    }
    if keys[6] {
        d.mask.overlay = !d.mask.overlay;
    }
    if keys[7] {
        d.mask.overlay_color = (d.mask.overlay_color + 1) % 3;
    }
    if keys[8] {
        d.mask.pins = !d.mask.pins;
    }
    if keys[12] {
        d.mask.switch_brush();
    }
    for (k, grow) in [(9, false), (10, true)] {
        if keys[k] {
            if shift_held {
                d.mask.brush_feather = (d.mask.brush_feather + if grow { 10.0 } else { -10.0 }).clamp(0.0, 100.0);
            } else {
                d.mask.brush_size = if grow { (d.mask.brush_size * 1.2).min(25.0) } else { (d.mask.brush_size / 1.2).max(0.5) };
            }
        }
    }
    let before = d.params.clone();
    if keys[11] {
        if let Some(s) = d.mask.sel.filter(|s| *s < d.params.masks.len()) {
            if d.params.masks[s].parts.len() > 1 {
                let n = d.params.masks[s].parts.len();
                d.params.masks[s].parts.remove(d.mask.part.min(n - 1));
                d.params.masks[s].parts[0].op = Op::Add;
                d.mask.part = 0;
            } else {
                delete_mask(d, s);
            }
        }
    }
    let Some(img) = d.img.clone() else { return };
    if d.before {
        return;
    }
    let geo = Geometry::of(&img, &d.params);
    let long = img.width.max(img.height) as f32;
    let (aw, ah) = (img.width as f32 / long, img.height as f32 / long);
    let to_src = |p: egui::Pos2| {
        let f = (p - img_rect.min) / img_rect.size();
        let (x, y) = geo.out_frac_to_source(f.x, f.y);
        [x, y]
    };
    let to_screen = |s: [f32; 2]| {
        let (x, y) = geo.source_to_out_frac(s[0], s[1]);
        img_rect.min + vec2(x, y) * img_rect.size()
    };
    // Square units (fractions of the long side) ↔ photo fractions.
    let sq = |s: [f32; 2]| [s[0] * aw, s[1] * ah];
    let unsq = |q: [f32; 2]| [q[0] / aw, q[1] / ah];
    let painter = ui.painter_at(resp.rect);
    let handle = |at: egui::Pos2, filled: bool| {
        painter.circle_filled(at, 7.0, Color32::from_black_alpha(140));
        painter.circle_filled(at, 5.5, Color32::WHITE);
        if filled {
            painter.circle_filled(at, 2.5, Color32::from_rgb(30, 30, 32));
        }
    };
    let line = |a: egui::Pos2, b: egui::Pos2, dashed: bool| {
        painter.line_segment([a, b], Stroke::new(2.5, Color32::from_black_alpha(110)));
        if dashed {
            painter.add(egui::Shape::dashed_line(&[a, b], Stroke::new(1.2, Color32::WHITE), 6.0, 5.0));
        } else {
            painter.line_segment([a, b], Stroke::new(1.2, Color32::WHITE));
        }
    };
    // Curved double arrow next to the cursor: "drag to rotate".
    let rotate_hint = |at: egui::Pos2| {
        let c = at + vec2(16.0, -16.0);
        let pts: Vec<egui::Pos2> = (0..=12).map(|i| c + egui::Vec2::angled(-2.4 + i as f32 * 0.25) * 9.0).collect();
        for (wd, col) in [(3.5, Color32::from_black_alpha(150)), (1.5, Color32::WHITE)] {
            painter.add(egui::Shape::line(pts.clone(), Stroke::new(wd, col)));
            for (tip, back) in [(pts[0], pts[1]), (pts[12], pts[11])] {
                let dir = (tip - back).normalized();
                let n = vec2(-dir.y, dir.x);
                painter.line_segment([tip, tip + dir * -5.0 + n * 3.5], Stroke::new(wd, col));
                painter.line_segment([tip, tip + dir * -5.0 - n * 3.5], Stroke::new(wd, col));
            }
        }
    };
    let hover = resp.hover_pos();
    let near = |a: egui::Pos2, p: Option<egui::Pos2>, r: f32| p.is_some_and(|p| p.distance(a) < r);
    let mut start = resp.drag_started().then(|| resp.interact_pointer_pos()).flatten();
    let pos = resp.interact_pointer_pos().or(hover);
    let set_cursor = |c: egui::CursorIcon| ui.ctx().set_cursor_icon(c);

    // Pins of the other masks: click to select, hover to see the mask.
    if d.mask.pins && d.mask.armed.is_none() {
        let mut picked = None;
        for (i, m) in d.params.masks.iter().enumerate() {
            let Some(p) = pin_of(m) else { continue };
            if d.mask.sel == Some(i) {
                continue;
            }
            let at = to_screen(p);
            handle(at, false);
            if near(at, hover, 9.0) {
                d.mask.pin_hover = Some(i);
                set_cursor(egui::CursorIcon::PointingHand);
                if resp.clicked() || start.is_some() {
                    picked = Some(i);
                }
            }
        }
        if let Some(i) = picked {
            d.mask.sel = Some(i);
            d.mask.part = 0;
            return;
        }
    }

    // Colour sampling: click sets the colour; Shift+click adds (up to five).
    if d.mask.picking_color {
        if resp.hovered() {
            set_cursor(egui::CursorIcon::Crosshair);
        }
        if resp.clicked() {
            if let (Some(c), Some(s)) = (d.hover_rgb, d.mask.sel) {
                let part = d.mask.part;
                if let Some(MaskKind::Color { samples, .. }) = d.params.masks.get_mut(s).and_then(|m| m.parts.get_mut(part)).map(|p| &mut p.kind) {
                    if !shift_held {
                        samples.clear();
                    }
                    if samples.len() < 5 {
                        let (h, sat) = hsv(c);
                        samples.push([h, sat]);
                    }
                }
                if !shift_held {
                    d.mask.picking_color = false;
                }
            }
        }
        finish(d, before, released);
        return;
    }

    // Lasso: drag an outline; on release its inside becomes a part (Alt: cut out). It stays
    // ready for the next outline, into the same mask.
    if let Some(a) = d.mask.armed.filter(|a| a.tool == T_LASSO) {
        if resp.hovered() {
            set_cursor(egui::CursorIcon::Crosshair);
        }
        if let Some(s) = start.take() {
            d.mask.lasso = vec![to_src(s)];
        }
        if !d.mask.lasso.is_empty() {
            if let (true, Some(p)) = (resp.dragged(), resp.interact_pointer_pos()) {
                let last = to_screen(*d.mask.lasso.last().unwrap());
                if last.distance(p) > 3.0 {
                    d.mask.lasso.push(to_src(p));
                }
            }
            let pts: Vec<egui::Pos2> = d.mask.lasso.iter().map(|q| to_screen(*q)).collect();
            let col = if alt { Color32::from_rgb(255, 110, 100) } else { Color32::WHITE };
            painter.add(egui::Shape::line(pts.clone(), Stroke::new(3.0, Color32::from_black_alpha(120))));
            painter.add(egui::Shape::line(pts.clone(), Stroke::new(1.5, col)));
            if pts.len() > 2 {
                painter.add(egui::Shape::dashed_line(&[*pts.last().unwrap(), pts[0]], Stroke::new(1.0, col), 5.0, 4.0));
            }
            if resp.drag_stopped() || released {
                let pts = std::mem::take(&mut d.mask.lasso);
                if pts.len() >= 3 {
                    let (target, op) = if alt { (a.target.or(d.mask.sel), Op::Subtract) } else { (a.target, a.op) };
                    add_part(d, MaskKind::Lasso { pts, feather: d.mask.lasso_feather }, false, target, op, None);
                    d.mask.armed = Some(Armed { tool: T_LASSO, target: d.mask.sel, op: Op::Add });
                }
            }
        }
        finish(d, before, released);
        return;
    }

    // Objects: drag a box around the thing, or click it.
    if let Some(a) = d.mask.armed.filter(|a| a.tool == T_OBJECT) {
        if resp.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Crosshair);
        }
        if resp.drag_started() {
            d.mask.obj_from = resp.interact_pointer_pos().map(|p| to_src(p));
        }
        if let (Some(f), Some(p), true) = (d.mask.obj_from, resp.interact_pointer_pos(), resp.dragged()) {
            let r = Rect::from_two_pos(to_screen(f), p);
            painter.rect_stroke(r, 0.0, Stroke::new(3.0, Color32::from_black_alpha(110)), egui::StrokeKind::Middle);
            painter.rect_stroke(r, 0.0, Stroke::new(1.5, Color32::WHITE), egui::StrokeKind::Middle);
        }
        let done = if resp.drag_stopped() {
            d.mask.obj_from.take().zip(resp.interact_pointer_pos().map(|p| to_src(p)))
        } else if resp.clicked() {
            resp.interact_pointer_pos().map(|p| (to_src(p), to_src(p)))
        } else {
            None
        };
        if let Some((f, t)) = done {
            let (lo, hi) = ([f[0].min(t[0]), f[1].min(t[1])], [f[0].max(t[0]), f[1].max(t[1])]);
            // A tiny drag is a click.
            let (lo, hi) = if (hi[0] - lo[0]).max(hi[1] - lo[1]) < 0.01 { (t, t) } else { (lo, hi) };
            add_part(d, MaskKind::Object { a: lo, b: hi }, false, a.target, a.op, Some("Object"));
            d.mask.armed = None;
        }
        finish(d, before, true);
        return;
    }

    // An armed gradient: the drag draws it where you want it.
    if let Some(a) = d.mask.armed.filter(|a| a.tool != T_BRUSH) {
        if resp.hovered() {
            set_cursor(egui::CursorIcon::Crosshair);
        }
        match start.take() {
            Some(s) => {
                let p = to_src(s);
                let kind = if a.tool == T_LINEAR { MaskKind::Linear { a: p, b: p } } else { MaskKind::Radial { c: p, r: [0.01, 0.01], angle: 0.0, feather: 50.0 } };
                add_part(d, kind, false, a.target, a.op, None);
                d.mask.armed = None;
                d.mask.drag = Some(MaskDrag::Create(p));
            }
            None => return,
        }
    }

    // A brush: the first dab makes its part (a new mask, or a part of the target mask).
    if let Some(a) = d.mask.armed.filter(|a| a.tool == T_BRUSH) {
        brush_cursor(d, hover, &painter, &to_src, &to_screen, aw);
        if start.is_none() {
            return;
        }
        add_part(d, MaskKind::Brush { dabs: Vec::new(), feather: d.mask.brush_feather }, false, a.target, a.op, None);
        d.mask.armed = None;
        d.mask.drag = Some(MaskDrag::Paint);
        d.mask.last_dab = None;
    }

    let Some(sel) = d.mask.sel.filter(|s| *s < d.params.masks.len()) else {
        finish(d, before, released);
        return;
    };
    let part = d.mask.part.min(d.params.masks[sel].parts.len() - 1);
    let (size, flow, density, erase) = (d.mask.brush_size / 100.0, d.mask.brush_flow / 100.0, d.mask.brush_density / 100.0, d.mask.erase ^ alt);
    if matches!(d.params.masks[sel].parts[part].kind, MaskKind::Brush { .. }) {
        brush_cursor(d, hover.or(pos), &painter, &to_src, &to_screen, aw);
    }
    // People mask: hover outlines a person, click takes them out or puts them back.
    if let MaskKind::Ai { what: kind @ (1 | 3), exclude } = &mut d.params.masks[sel].parts[part].kind {
        let kind = *kind;
        let under = hover.and_then(|h| img.found_under(kind, to_src(h)));
        if let (Some(people), Some(i)) = (img.found(kind), under.or(d.mask.person_hover)) {
            if let Some(q) = people.get(i) {
                let [l, t, r, b] = q.bbox;
                let pts = [[l, t], [r, t], [l, b], [r, b]].map(to_screen);
                let rect = Rect::from_points(&pts);
                painter.rect_stroke(rect.expand(2.0), 10.0, Stroke::new(3.0, Color32::from_black_alpha(120)), egui::StrokeKind::Outside);
                painter.rect_stroke(rect.expand(2.0), 10.0, Stroke::new(1.5, Color32::WHITE), egui::StrokeKind::Outside);
            }
        }
        if under.is_some() {
            set_cursor(egui::CursorIcon::PointingHand);
        }
        if let (true, Some(i)) = (resp.clicked(), under) {
            let before_len = exclude.len();
            exclude.retain(|p| img.found_at(kind, *p) != Some(i));
            if exclude.len() == before_len {
                if let Some(q) = img.found(kind).and_then(|ps| ps.get(i)) {
                    exclude.push(q.centre);
                }
            }
        }
        finish(d, before, released);
        return;
    }
    let drag_from = d.mask.drag_from.clone();
    let crop = [d.params.crop_l, d.params.crop_t, d.params.crop_r, d.params.crop_b];
    let kind = &mut d.params.masks[sel].parts[part].kind;
    match kind {
        MaskKind::Lasso { pts, .. } => {
            let sp: Vec<egui::Pos2> = pts.iter().map(|q| to_screen(*q)).collect();
            painter.add(egui::Shape::closed_line(sp.clone(), Stroke::new(3.0, Color32::from_black_alpha(110))));
            painter.add(egui::Shape::closed_line(sp, Stroke::new(1.2, Color32::WHITE)));
        }
        MaskKind::Brush { dabs, .. } => {
            let auto = d.mask.auto_mask;
            if let Some(s) = start.or_else(|| resp.clicked().then_some(pos).flatten()) {
                d.mask.drag = Some(MaskDrag::Paint);
                // Shift-click: a straight line from where the last stroke ended.
                d.mask.last_dab = if shift_held { d.mask.stroke_end } else { None };
                d.mask.stroke_start = Some(sq(to_src(s)));
            }
            if let (Some(MaskDrag::Paint), Some(p), true) = (d.mask.drag, pos, resp.dragged() || resp.drag_started() || resp.clicked()) {
                let mut at = sq(to_src(p));
                // Shift-drag: straight across or straight down from where the stroke began.
                if let (true, true, Some(s0)) = (shift_held, resp.dragged(), d.mask.stroke_start) {
                    if (at[0] - s0[0]).abs() > (at[1] - s0[1]).abs() {
                        at[1] = s0[1];
                    } else {
                        at[0] = s0[0];
                    }
                }
                let spacing = (size * 0.25).max(0.002);
                let from = d.mask.last_dab.unwrap_or(at);
                let dist = ((at[0] - from[0]).powi(2) + (at[1] - from[1]).powi(2)).sqrt();
                let first = d.mask.last_dab.is_none();
                let steps = if first { 1 } else { (dist / spacing).floor() as usize };
                for s in 1..=steps {
                    let t = if first { 1.0 } else { s as f32 * spacing / dist };
                    let q = [from[0] + (at[0] - from[0]) * t, from[1] + (at[1] - from[1]) * t];
                    let u = unsq(q);
                    dabs.push(Dab { x: u[0], y: u[1], r: size, flow, density, erase, auto });
                    d.mask.last_dab = Some(q);
                }
                d.mask.stroke_end = d.mask.last_dab;
            }
        }
        MaskKind::Linear { a, b } => {
            let (pa, pb) = (to_screen(*a), to_screen(*b));
            let dir = (pb - pa).normalized();
            let across = vec2(-dir.y, dir.x) * (img_rect.width() + img_rect.height()) * 2.0;
            let mid = pa + (pb - pa) * 0.5;
            if (pb - pa).length() > 1.0 {
                line(pa - across, pa + across, false);
                line(mid - across, mid + across, true);
                line(pb - across, pb + across, false);
            }
            handle(mid, true);
            let on = |p: egui::Pos2, through: egui::Pos2| dist_to_line(p, through, dir) < 7.0;
            if let Some(s) = start {
                d.mask.drag = Some(if near(mid, Some(s), 10.0) {
                    MaskDrag::Move(to_src(s))
                } else if on(s, mid) {
                    d.mask.drag_from = Some(MaskKind::Linear { a: *a, b: *b });
                    MaskDrag::Rotate((s - mid).angle())
                } else if on(s, pa) {
                    MaskDrag::A
                } else if on(s, pb) {
                    MaskDrag::B
                } else {
                    MaskDrag::Move(to_src(s))
                });
            }
            if let (Some(dr), Some(p), true) = (d.mask.drag, pos, resp.dragged()) {
                let s = to_src(p);
                let q = sq(s);
                let (qa, qb) = (sq(*a), sq(*b));
                let qm = [(qa[0] + qb[0]) / 2.0, (qa[1] + qb[1]) / 2.0];
                let len = ((qb[0] - qa[0]).powi(2) + (qb[1] - qa[1]).powi(2)).sqrt().max(1e-6);
                let u = [(qb[0] - qa[0]) / len, (qb[1] - qa[1]) / len];
                let along = (q[0] - qm[0]) * u[0] + (q[1] - qm[1]) * u[1];
                match dr {
                    MaskDrag::Create(from) => {
                        *a = from;
                        *b = s;
                    }
                    MaskDrag::Move(last) => {
                        let off = [s[0] - last[0], s[1] - last[1]];
                        *a = [a[0] + off[0], a[1] + off[1]];
                        *b = [b[0] + off[0], b[1] + off[1]];
                        d.mask.drag = Some(MaskDrag::Move(s));
                    }
                    // Outer lines move along the gradient only; each stays on its own side.
                    MaskDrag::A if along < -0.002 => *a = unsq([qm[0] + u[0] * along, qm[1] + u[1] * along]),
                    MaskDrag::B if along > 0.002 => *b = unsq([qm[0] + u[0] * along, qm[1] + u[1] * along]),
                    MaskDrag::Rotate(a0) => {
                        if let Some(MaskKind::Linear { a: fa, b: fb }) = &drag_from {
                            let da = (p - mid).angle() - a0;
                            let (fa, fb) = (sq(*fa), sq(*fb));
                            let fm = [(fa[0] + fb[0]) / 2.0, (fa[1] + fb[1]) / 2.0];
                            let rot = |v: [f32; 2]| {
                                let (x, y) = (v[0] - fm[0], v[1] - fm[1]);
                                unsq([fm[0] + x * da.cos() - y * da.sin(), fm[1] + x * da.sin() + y * da.cos()])
                            };
                            *a = rot(fa);
                            *b = rot(fb);
                        }
                    }
                    _ => {}
                }
            }
            if let Some(h) = hover {
                if matches!(d.mask.drag, Some(MaskDrag::Rotate(_))) || (d.mask.drag.is_none() && on(h, mid) && !near(mid, Some(h), 10.0)) {
                    rotate_hint(h);
                } else if near(mid, Some(h), 10.0) || matches!(d.mask.drag, Some(MaskDrag::Move(_))) {
                    set_cursor(egui::CursorIcon::Move);
                } else if on(h, pa) || on(h, pb) {
                    set_cursor(egui::CursorIcon::ResizeColumn);
                }
            }
        }
        MaskKind::Radial { c, r, angle, feather } => {
            let t = angle.to_radians();
            let (cs, sn) = (t.cos(), t.sin());
            let cq = sq(*c);
            let at = |u: f32, v: f32| to_screen(unsq([cq[0] + u * cs - v * sn, cq[1] + u * sn + v * cs]));
            let ring = |k: f32| -> Vec<egui::Pos2> {
                (0..=72)
                    .map(|i| {
                        let a = i as f32 / 72.0 * std::f32::consts::TAU;
                        at(r[0] * k * a.cos(), r[1] * k * a.sin())
                    })
                    .collect()
            };
            let outer = ring(1.0);
            painter.add(egui::Shape::line(outer.clone(), Stroke::new(2.5, Color32::from_black_alpha(110))));
            painter.add(egui::Shape::line(outer, Stroke::new(1.2, Color32::WHITE)));
            let inner_k = (1.0 - *feather / 100.0).clamp(0.02, 1.0);
            if inner_k < 0.98 {
                painter.extend(egui::Shape::dashed_line(&ring(inner_k), Stroke::new(1.0, Color32::from_white_alpha(170)), 5.0, 5.0));
            }
            let pc = to_screen(*c);
            let hs = [at(r[0], 0.0), at(-r[0], 0.0), at(0.0, r[1]), at(0.0, -r[1])];
            handle(pc, true);
            for h in hs {
                handle(h, false);
            }
            // Where the mouse is relative to the ellipse (1 = on the edge).
            let r0 = *r;
            let rel = |p: egui::Pos2| {
                let q = sq(to_src(p));
                let (dx, dy) = (q[0] - cq[0], q[1] - cq[1]);
                let (u, v) = ((dx * cs + dy * sn) / r0[0], (-dx * sn + dy * cs) / r0[1]);
                (u * u + v * v).sqrt()
            };
            // "Just outside the edge": within ~28 px of it.
            let px_per_unit = pc.distance(hs[0]).min(pc.distance(hs[2])).max(1.0);
            let outside = |p: egui::Pos2| {
                let e = rel(p);
                e > 1.0 && (e - 1.0) * px_per_unit < 28.0
            };
            if let Some(s) = start {
                d.mask.drag = Some(if let Some(k) = hs.iter().position(|h| near(*h, Some(s), 10.0)) {
                    MaskDrag::Handle(k as u8)
                } else if near(pc, Some(s), 10.0) || rel(s) <= 1.0 {
                    MaskDrag::Move(to_src(s))
                } else if outside(s) {
                    d.mask.drag_from = Some(MaskKind::Radial { c: *c, r: *r, angle: *angle, feather: *feather });
                    MaskDrag::Rotate((s - pc).angle())
                } else {
                    MaskDrag::Move(to_src(s))
                });
            }
            // Ctrl+double-click: centred, filling the cropped photo.
            if ctrl && resp.double_clicked() {
                *c = [(crop[0] + 1.0 - crop[2]) / 2.0, (crop[1] + 1.0 - crop[3]) / 2.0];
                *r = [(1.0 - crop[0] - crop[2]) * aw / 2.0, (1.0 - crop[1] - crop[3]) * ah / 2.0];
                *angle = 0.0;
            }
            if let (Some(dr), Some(p), true) = (d.mask.drag, pos, resp.dragged()) {
                let s = to_src(p);
                let q = sq(s);
                let (dx, dy) = (q[0] - cq[0], q[1] - cq[1]);
                let (u, v) = (dx * cs + dy * sn, -dx * sn + dy * cs);
                match dr {
                    MaskDrag::Create(from) => {
                        *c = from;
                        let fq = sq(from);
                        let (ex, ey) = ((q[0] - fq[0]).abs().max(0.01), (q[1] - fq[1]).abs().max(0.01));
                        *r = if shift_held { [ex.max(ey); 2] } else { [ex, ey] };
                    }
                    MaskDrag::Handle(k) => {
                        let ratio = r[1] / r[0].max(1e-6);
                        if k < 2 {
                            r[0] = u.abs().max(0.01);
                            if shift_held {
                                r[1] = r[0] * ratio;
                            }
                        } else {
                            r[1] = v.abs().max(0.01);
                            if shift_held {
                                r[0] = r[1] / ratio.max(1e-6);
                            }
                        }
                    }
                    MaskDrag::Move(last) => {
                        *c = [c[0] + s[0] - last[0], c[1] + s[1] - last[1]];
                        d.mask.drag = Some(MaskDrag::Move(s));
                    }
                    MaskDrag::Rotate(a0) => {
                        if let Some(MaskKind::Radial { angle: start_angle, .. }) = &drag_from {
                            let mut a = start_angle + ((p - pc).angle() - a0).to_degrees();
                            // An ellipse turned 180° is the same: keep −90..90.
                            a = (a + 90.0).rem_euclid(180.0) - 90.0;
                            *angle = a;
                        }
                    }
                    _ => {}
                }
            }
            if let Some(h) = hover {
                if hs.iter().any(|x| near(*x, Some(h), 10.0)) || matches!(d.mask.drag, Some(MaskDrag::Handle(_))) {
                    set_cursor(egui::CursorIcon::ResizeNwSe);
                } else if matches!(d.mask.drag, Some(MaskDrag::Rotate(_))) || (d.mask.drag.is_none() && outside(h)) {
                    rotate_hint(h);
                } else if near(pc, Some(h), 10.0) || rel(h) <= 1.0 {
                    set_cursor(egui::CursorIcon::Move);
                }
            }
        }
        _ => {}
    }
    finish(d, before, released);
}

fn brush_cursor(d: &DevState, at: Option<egui::Pos2>, painter: &egui::Painter, to_src: &dyn Fn(egui::Pos2) -> [f32; 2], to_screen: &dyn Fn([f32; 2]) -> egui::Pos2, aw: f32) {
    let Some(h) = at else { return };
    let size = d.mask.brush_size / 100.0;
    let c = to_src(h);
    let r = to_screen(c).distance(to_screen([c[0] + size / aw, c[1]])).max(2.0);
    painter.circle_stroke(h, r + 1.0, Stroke::new(2.5, Color32::from_black_alpha(110)));
    painter.circle_stroke(h, r, Stroke::new(1.2, if d.mask.erase { Color32::from_rgb(255, 80, 70) } else { Color32::WHITE }));
    if d.mask.brush_feather > 5.0 {
        painter.circle_stroke(h, r * (1.0 - d.mask.brush_feather / 100.0 * 0.9), Stroke::new(1.0, Color32::from_white_alpha(120)));
    }
    painter.ctx().set_cursor_icon(egui::CursorIcon::None);
}

/// After on-photo edits: re-render, one undo step per drag, and end the drag on release.
/// The Landscape kinds' names, in tool order.
fn lumen_ai_kinds() -> Vec<&'static str> {
    lumen_develop::AI_KINDS[lumen_develop::LANDSCAPE_FIRST as usize..].to_vec()
}

fn finish(d: &mut DevState, before: lumen_develop::Params, released: bool) {
    if d.params != before {
        d.dirty = true;
        d.zkey = None;
        if d.drag_start.is_none() {
            d.drag_start = Some(before);
        }
    }
    if released {
        d.mask.drag = None;
        d.mask.drag_from = None;
        d.mask.last_dab = None;
    }
}

fn dist_to_line(p: egui::Pos2, through: egui::Pos2, dir: Vec2) -> f32 {
    let n = vec2(-dir.y, dir.x);
    ((p - through).dot(n)).abs()
}
