//! The Frame editor: a frame is a stack of layers (photo area, images, text, rectangles,
//! borders, shadows) placed in millimetres. Drag to move and resize, arrow keys nudge,
//! edges snap to the magnet's edges, centre and safe area. Frames live in a library;
//! magnets that use one follow its changes until they are detached.

use eframe::egui::{self, pos2, vec2, Color32, Rect, RichText, Sense, Stroke};

use super::engine::Prio;
use super::project::{Frame, Kind, Layer};
use super::render::{self, Part, Spec};
use super::shapes;
use super::templates;
use super::{MagnetsUi, Tab, EDITOR_SLOT};
use crate::theme;
use crate::widgets;

#[derive(Clone, Copy)]
enum Drag {
    Move { origin: egui::Pos2, orig: (f32, f32, f32, f32) },
    Resize { handle: usize, origin: egui::Pos2, orig: (f32, f32, f32, f32) },
}

#[derive(Default)]
pub struct FrameState {
    pub id: Option<u64>,
    pub layer: Option<usize>,
    drag: Option<Drag>,
    /// The other layers moving with a Move drag, with where each started.
    drag_group: Vec<(usize, f32, f32)>,
    guides: Vec<(bool, f32)>,
    /// More layers selected along with `layer` (Ctrl+click in the list).
    multi: Vec<usize>,
    /// Layers copied with Ctrl+C, for pasting into any frame.
    clip: Vec<Layer>,
    /// Colours for new library elements, thumbnails, and imported elements.
    el_c1: [u8; 3],
    el_c2: [u8; 3],
    el_thumbs: std::collections::HashMap<String, egui::TextureHandle>,
    el_mine: Option<Vec<std::path::PathBuf>>,
    el_cat: usize,
    el_open: bool,
    pub(super) font_open: bool,
    el_remove_white: bool,
    /// An imported frame picture waiting for Accept.
    pending: Option<Pending>,
}

struct Pending {
    path: std::path::PathBuf,
    img: image::RgbaImage,
    area: Option<(u32, u32, u32, u32)>,
    note: &'static str,
    tex: Option<egui::TextureHandle>,
}

impl FrameState {
    /// Screenshot hook: the name line selected, the element library and the font list open.
    pub(super) fn demo_editor(&mut self, f: Option<&Frame>) {
        self.layer = f.and_then(|f| f.layers.iter().position(|l| l.name == "Name line"));
        self.el_open = true;
        self.font_open = true;
    }

    pub fn open(&mut self, id: u64) {
        self.id = Some(id);
        self.layer = None;
        self.multi.clear();
    }
}

/// A tiny picture of what the layer is, for the layer list.
fn layer_icon(ui: &mut egui::Ui, l: &Layer) {
    let (r, _) = ui.allocate_exact_size(vec2(20.0, 20.0), Sense::hover());
    let p = ui.painter_at(r);
    let c = |rgb: [u8; 3]| Color32::from_rgb(rgb[0], rgb[1], rgb[2]);
    p.rect_filled(r, 3.0, Color32::from_gray(90));
    let i = r.shrink(3.0);
    match &l.kind {
        Kind::Photo { .. } => {
            p.rect_filled(i, 1.0, Color32::from_rgb(110, 150, 200));
            p.add(egui::Shape::convex_polygon(vec![i.left_bottom(), pos2(i.center().x, i.top() + 3.0), i.right_bottom()], Color32::from_rgb(70, 110, 70), Stroke::NONE));
        }
        Kind::Text { color, .. } => {
            p.text(r.center(), egui::Align2::CENTER_CENTER, "T", egui::FontId::proportional(13.0), c(*color));
        }
        Kind::Rect { fill, stroke, .. } => {
            if let Some(f) = fill {
                p.rect_filled(i, 1.0, c(*f));
            } else {
                p.rect_stroke(i, 1.0, Stroke::new(1.5, c(*stroke)), egui::StrokeKind::Inside);
            }
        }
        Kind::Shape { fill, stroke, shape, .. } => {
            let col = c(fill.unwrap_or(*stroke));
            match *shape {
                1 => {
                    p.circle_filled(r.center(), 6.0, col);
                }
                0 => {
                    p.line_segment([i.left_center(), i.right_center()], Stroke::new(2.0, col));
                }
                _ => {
                    p.text(r.center(), egui::Align2::CENTER_CENTER, "★", egui::FontId::proportional(13.0), col);
                }
            }
        }
        Kind::Border { color, .. } => {
            p.rect_stroke(i, 2.0, Stroke::new(1.5, c(*color)), egui::StrokeKind::Inside);
        }
        Kind::Scatter { color, .. } => {
            for (dx, dy) in [(-4.0, -3.0), (3.0, -4.0), (0.0, 1.0), (-3.0, 4.0), (4.0, 3.0)] {
                p.circle_filled(r.center() + vec2(dx, dy), 1.5, c(*color));
            }
        }
        Kind::Shadow { .. } => {
            p.rect_filled(i.translate(vec2(1.5, 1.5)), 1.0, Color32::from_black_alpha(160));
        }
        Kind::Element { color, .. } => {
            p.text(r.center(), egui::Align2::CENTER_CENTER, "✦", egui::FontId::proportional(13.0), c(*color));
        }
        Kind::Image { .. } => {
            p.text(r.center(), egui::Align2::CENTER_CENTER, "▣", egui::FontId::proportional(13.0), Color32::from_gray(210));
        }
    }
}

/// Shadow, glow and (for text) arc controls; true when something changed.
fn fx_controls(ui: &mut egui::Ui, fx: &mut super::project::Fx, text: bool) -> bool {
    let mut ch = false;
    ui.horizontal(|ui| {
        ch |= ui.add(egui::DragValue::new(&mut fx.shadow).range(0.0..=6.0).speed(0.02).max_decimals(2).prefix("Shadow ").suffix(" mm")).changed();
        ch |= ui.color_edit_button_srgb(&mut fx.shadow_color).changed();
    });
    ui.horizontal(|ui| {
        ch |= ui.add(egui::DragValue::new(&mut fx.shadow_blur).range(0.0..=6.0).speed(0.02).max_decimals(2).prefix("Shadow blur ").suffix(" mm")).changed();
    });
    ui.horizontal(|ui| {
        ch |= ui.add(egui::DragValue::new(&mut fx.glow).range(0.0..=8.0).speed(0.02).max_decimals(2).prefix("Glow ").suffix(" mm")).changed();
        ch |= ui.color_edit_button_srgb(&mut fx.glow_color).changed();
    });
    if text {
        ui.horizontal(|ui| {
            ch |= ui.add(egui::DragValue::new(&mut fx.arc).range(-300.0..=300.0).speed(1.0).prefix("Arc ").suffix("°")).on_hover_text("Bends one line of text along a circle; minus curves it down").changed();
        });
    }
    ch
}

const HANDLES: [(f32, f32); 8] = [(0.0, 0.0), (0.5, 0.0), (1.0, 0.0), (1.0, 0.5), (1.0, 1.0), (0.5, 1.0), (0.0, 1.0), (0.0, 0.5)];

impl MagnetsUi {
    /// A spec that draws `frame` at its own size on magnet `uid`'s photo.
    fn spec_with_frame(&self, uid: u64, frame: &Frame, with_bleed: bool) -> Option<Spec> {
        let m = self.project.get(uid)?;
        let s = self.project.settings_of(m);
        let mut spec = Spec::new(&self.project, m, &self.lib, with_bleed, Part::All);
        spec.size = frame.design;
        spec.layers = frame.layers.clone();
        spec.bleed = s.bleed;
        Some(spec)
    }

    fn cur_frame(&self) -> Option<&Frame> {
        self.frame.id.and_then(|id| self.lib.get(id))
    }

    /// Edits the open frame; every magnet using it follows.
    fn edit_frame(&mut self, label: &str, f: impl FnOnce(&mut Frame)) {
        let Some(id) = self.frame.id else { return };
        if let Some(fr) = self.lib.get_mut(id) {
            f(fr);
        }
        self.lib_changed();
        self.touch_all();
        self.changed(label);
    }

    fn edit_layer(&mut self, label: &str, f: impl FnOnce(&mut Layer)) {
        let Some(i) = self.frame.layer else { return };
        self.edit_frame(label, |fr| {
            if let Some(l) = fr.layers.get_mut(i) {
                f(l);
            }
        });
    }

    pub fn frame_tab(&mut self, ctx: &egui::Context, root: &mut egui::Ui) {
        if self.frame.id.is_none_or(|id| self.lib.get(id).is_none()) {
            self.frame.id = self.cur.and_then(|u| self.project.get(u)).and_then(|m| m.frame).or_else(|| self.lib.frames.first().map(|f| f.id));
        }
        egui::Panel::left("magnets_frame_list")
            .resizable(false)
            .exact_size(250.0)
            .frame(egui::Frame::new().fill(theme::panel()).inner_margin(egui::Margin { left: 12, right: 10, top: 8, bottom: 4 }))
            .show(root, |ui| egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| self.frame_list(ui)));
        egui::Panel::right("magnets_frame_props")
            .resizable(false)
            .exact_size(300.0)
            .frame(egui::Frame::new().fill(theme::panel()).inner_margin(egui::Margin { left: 14, right: 12, top: 8, bottom: 4 }))
            .show(root, |ui| egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| self.layer_props(ui)));
        egui::Panel::bottom("magnets_frame_samples")
            .resizable(false)
            .exact_size(150.0)
            .frame(egui::Frame::new().fill(theme::bg()).inner_margin(egui::Margin::symmetric(8, 6)))
            .show(root, |ui| self.sample_strip(ctx, ui));
        egui::CentralPanel::default().frame(egui::Frame::new().fill(theme::bg()).inner_margin(8.0)).show(root, |ui| {
            if self.cur_frame().is_none() {
                ui.centered_and_justified(|ui| widgets::dim_text(ui, "Make a frame with New Frame, or import a PNG."));
                return;
            }
            self.frame_canvas(ctx, ui);
        });
        self.import_dialog(ctx);
        self.frame_keys(ctx);
    }

    fn import_dialog(&mut self, ctx: &egui::Context) {
        let Some(p) = &mut self.frame.pending else { return };
        if p.tex.is_none() {
            let (w, h) = p.img.dimensions();
            let k = (720.0 / w as f32).min(1.0);
            let small = image::imageops::resize(&p.img, (w as f32 * k) as u32, (h as f32 * k) as u32, image::imageops::FilterType::Triangle);
            let ci = egui::ColorImage::from_rgba_unmultiplied([small.width() as usize, small.height() as usize], small.as_raw());
            p.tex = Some(ctx.load_texture("frame_import", ci, Default::default()));
        }
        let mut accept = false;
        let mut cancel = false;
        egui::Modal::new(egui::Id::unique("frame_import")).show(ctx, |ui| {
            ui.set_width(740.0);
            ui.label(RichText::new("Import frame image").size(16.0).strong());
            widgets::dim_text(ui, p.note);
            if let Some(t) = &p.tex {
                let size = t.resolution_vec2();
                let (r, _) = ui.allocate_exact_size(size, Sense::hover());
                let pt = ui.painter_at(r);
                pt.rect_filled(r, 0.0, Color32::from_gray(120));
                pt.image(t.id(), r, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
                if let Some((x, y, w, h)) = p.area {
                    let (iw, ih) = p.img.dimensions();
                    let a = Rect::from_min_size(r.min + vec2(x as f32 / iw as f32 * size.x, y as f32 / ih as f32 * size.y), vec2(w as f32 / iw as f32 * size.x, h as f32 / ih as f32 * size.y));
                    pt.rect_stroke(a, 0.0, Stroke::new(2.0, Color32::from_rgb(255, 80, 80)), egui::StrokeKind::Inside);
                }
            }
            ui.horizontal(|ui| {
                accept = ui.button("Accept").clicked();
                cancel = ui.button("Cancel").clicked();
            });
        });
        if cancel {
            self.frame.pending = None;
        } else if accept {
            self.accept_import();
        }
    }

    fn frame_keys(&mut self, ctx: &egui::Context) {
        if ctx.egui_wants_keyboard_input() {
            return;
        }
        let (copy, paste) = ctx.input(|i| {
            (
                i.events.iter().any(|e| matches!(e, egui::Event::Copy)) || (i.modifiers.command && i.key_pressed(egui::Key::C)),
                i.events.iter().any(|e| matches!(e, egui::Event::Paste(_))) || (i.modifiers.command && i.key_pressed(egui::Key::V)),
            )
        });
        if copy {
            self.copy_layers();
        }
        if paste {
            self.paste_layers();
        }
        let (dx, dy, shift, del, dup) = ctx.input(|i| {
            (
                i.key_pressed(egui::Key::ArrowRight) as i32 - i.key_pressed(egui::Key::ArrowLeft) as i32,
                i.key_pressed(egui::Key::ArrowDown) as i32 - i.key_pressed(egui::Key::ArrowUp) as i32,
                i.modifiers.shift,
                i.key_pressed(egui::Key::Delete),
                i.modifiers.command && i.key_pressed(egui::Key::D),
            )
        });
        if dx != 0 || dy != 0 {
            let step = if shift { 1.0 } else { 0.1 };
            let sel = self.selection();
            self.edit_frame("Nudge layers", |f| {
                for i in sel {
                    let l = &mut f.layers[i];
                    if !l.locked {
                        l.x += dx as f32 * step;
                        l.y += dy as f32 * step;
                    }
                }
            });
        }
        if del {
            self.delete_layer();
        }
        if dup {
            self.duplicate_layer();
        }
        // Ctrl+A selects every visible, unlocked layer; Escape clears the selection.
        let (all, esc) = ctx.input(|i| (i.modifiers.command && i.key_pressed(egui::Key::A), i.key_pressed(egui::Key::Escape)));
        if all {
            if let Some(f) = self.cur_frame() {
                let v: Vec<usize> = f.layers.iter().enumerate().filter(|(_, l)| l.visible && !l.locked).map(|(i, _)| i).collect();
                let keep = self.frame.layer.filter(|i| v.contains(i)).or(v.first().copied());
                self.frame.multi = v.into_iter().filter(|i| Some(*i) != keep).collect();
                self.frame.layer = keep;
            }
        }
        if esc {
            self.frame.layer = None;
            self.frame.multi.clear();
        }
    }

    /// The selected layers: the main one plus the Ctrl+clicked, bottom to top.
    fn selection(&self) -> Vec<usize> {
        let n = self.cur_frame().map_or(0, |f| f.layers.len());
        let mut v: Vec<usize> = self.frame.layer.into_iter().chain(self.frame.multi.iter().copied()).filter(|i| *i < n).collect();
        v.sort_unstable();
        v.dedup();
        v
    }

    fn copy_layers(&mut self) {
        let sel = self.selection();
        if let Some(f) = self.cur_frame() {
            let c: Vec<Layer> = sel.iter().map(|i| f.layers[*i].clone()).collect();
            if !c.is_empty() {
                self.frame.clip = c;
                self.status = format!("Copied {} layer(s)", self.frame.clip.len());
            }
        }
    }

    fn paste_layers(&mut self) {
        if self.frame.clip.is_empty() {
            return;
        }
        let clip = self.frame.clip.clone();
        let mut first = 0;
        self.edit_frame("Paste layers", |f| {
            first = f.layers.len();
            for mut l in clip {
                (l.x, l.y) = (l.x + 2.0, l.y + 2.0);
                f.layers.push(l);
            }
        });
        let n = self.frame.clip.len();
        self.frame.layer = Some(first);
        self.frame.multi = (first + 1..first + n).collect();
    }

    /// Align (0 left, 1 centre, 2 right, 3 top, 4 middle, 5 bottom), spread (6 across, 7 down),
    /// group (8) or ungroup (9) the selected layers.
    fn arrange(&mut self, op: u8) {
        let sel = self.selection();
        if sel.len() < 2 {
            return;
        }
        self.edit_frame("Arrange layers", |f| {
            let b = |f: &Frame| sel.iter().fold((f32::MAX, f32::MAX, f32::MIN, f32::MIN), |a, i| {
                let l = &f.layers[*i];
                (a.0.min(l.x), a.1.min(l.y), a.2.max(l.x + l.w), a.3.max(l.y + l.h))
            });
            let (x0, y0, x1, y1) = b(f);
            match op {
                0..=5 => {
                    for i in &sel {
                        let l = &mut f.layers[*i];
                        match op {
                            0 => l.x = x0,
                            1 => l.x = (x0 + x1) / 2.0 - l.w / 2.0,
                            2 => l.x = x1 - l.w,
                            3 => l.y = y0,
                            4 => l.y = (y0 + y1) / 2.0 - l.h / 2.0,
                            _ => l.y = y1 - l.h,
                        }
                    }
                }
                6 | 7 if sel.len() > 2 => {
                    let mut order = sel.clone();
                    let key = |f: &Frame, i: usize| if op == 6 { f.layers[i].x } else { f.layers[i].y };
                    order.sort_by(|a, c| key(f, *a).total_cmp(&key(f, *c)));
                    let total: f32 = order.iter().map(|i| if op == 6 { f.layers[*i].w } else { f.layers[*i].h }).sum();
                    let span = if op == 6 { x1 - x0 } else { y1 - y0 };
                    let gap = (span - total) / (order.len() - 1) as f32;
                    let mut at = if op == 6 { x0 } else { y0 };
                    for i in order {
                        let l = &mut f.layers[i];
                        if op == 6 {
                            l.x = at;
                            at += l.w + gap;
                        } else {
                            l.y = at;
                            at += l.h + gap;
                        }
                    }
                }
                8 => {
                    let g = f.layers.iter().map(|l| l.group).max().unwrap_or(0) + 1;
                    for i in &sel {
                        f.layers[*i].group = g;
                    }
                }
                9 => {
                    for i in &sel {
                        f.layers[*i].group = 0;
                    }
                }
                _ => {}
            }
        });
    }

    fn delete_layer(&mut self) {
        let Some(i) = self.frame.layer else { return };
        self.edit_frame("Delete layer", |f| {
            if i < f.layers.len() {
                f.layers.remove(i);
            }
        });
        self.frame.layer = None;
    }

    fn duplicate_layer(&mut self) {
        let Some(i) = self.frame.layer else { return };
        self.edit_frame("Duplicate layer", |f| {
            if let Some(l) = f.layers.get(i).cloned() {
                let mut l = l;
                l.name = format!("{} copy", l.name);
                (l.x, l.y) = (l.x + 2.0, l.y + 2.0);
                f.layers.insert(i + 1, l);
            }
        });
        self.frame.layer = Some(i + 1);
    }

    fn add_layer(&mut self, kind: Kind) {
        let (w, h) = self.cur_frame().map(|f| f.design).unwrap_or((50.0, 70.0));
        let layer = match kind {
            Kind::Photo { .. } => Layer::new("Photo", kind, w * 0.1, h * 0.1, w * 0.8, h * 0.6),
            Kind::Image { .. } => Layer::new("Image", kind, w * 0.3, h * 0.78, w * 0.4, h * 0.18),
            Kind::Text { .. } => Layer::new("Text", kind, w * 0.06, h * 0.8, w * 0.88, h * 0.12),
            Kind::Rect { fill: Some(_), .. } => Layer::new("Rectangle", kind, w * 0.2, h * 0.2, w * 0.6, h * 0.3),
            Kind::Rect { .. } => Layer::new("Border", kind, w * 0.05, h * 0.05, w * 0.9, h * 0.9),
            Kind::Shadow { .. } => Layer::new("Shadow", kind, w * 0.1, h * 0.1, w * 0.8, h * 0.6),
            Kind::Shape { .. } => Layer::new("Shape", kind, w * 0.4, h * 0.4, w * 0.2, w * 0.2),
            Kind::Border { .. } => Layer::new("Border", kind, 0.0, 0.0, w, h),
            Kind::Scatter { .. } => Layer::new("Sparkles", kind, w * 0.04, h * 0.04, w * 0.92, h * 0.92),
            Kind::Element { ref name, .. } => {
                let (n, s) = (name.clone(), w.min(h) * 0.22);
                Layer::new(&n, kind, (w - s) / 2.0, (h - s) / 2.0, s, s)
            }
        };
        let mut at = 0;
        self.edit_frame("Add layer", |f| {
            f.layers.push(layer);
            at = f.layers.len() - 1;
        });
        self.frame.layer = Some(at);
    }

    // ------------------------------------------------------------ library and layers

    fn frame_list(&mut self, ui: &mut egui::Ui) {
        ui.add_space(4.0);
        ui.label(RichText::new("Frame library").size(15.0).strong().color(theme::text()));
        ui.add_space(4.0);
        ui.horizontal_wrapped(|ui| {
            if ui.button("New Frame").clicked() {
                let (w, h) = self.project.settings.size();
                let id = self.lib.add(Frame {
                    id: 0,
                    name: "New frame".into(),
                    category: "My frames".into(),
                    design: (w, h),
                    landscape_variant: None,
                    layers: vec![Layer::new("Photo", Kind::Photo { radius: 0.0 }, w * 0.08, h * 0.06, w * 0.84, h * 0.7)],
                });
                self.frame.open(id);
                self.lib_changed();
                self.changed("New frame");
            }
            if ui.add_enabled(self.cur_frame().is_some(), egui::Button::new("Duplicate")).clicked() {
                if let Some(mut f) = self.cur_frame().cloned() {
                    f.name = format!("{} copy", f.name);
                    let id = self.lib.add(f);
                    self.frame.open(id);
                    self.lib_changed();
                    self.changed("Duplicate frame");
                }
            }
            if ui.add_enabled(self.cur_frame().is_some(), egui::Button::new("Delete")).on_hover_text("Magnets using it keep a private copy").clicked() {
                self.delete_frame();
            }
        });
        ui.horizontal_wrapped(|ui| {
            if ui.add_enabled(self.cur_frame().is_some(), egui::Button::new("Rename…")).clicked() {
                if let Some(f) = self.cur_frame() {
                    self.prompt = Some(super::Prompt { kind: super::PromptKind::FrameName(f.id), text: f.name.clone() });
                }
            }
            ui.menu_button("Templates ▾", |ui| {
                widgets::dim_text(ui, "Adds a copy to your library");
                for t in templates::all().into_iter().chain(templates::multi()) {
                    if ui.button(&t.name).clicked() {
                        ui.close();
                        let id = self.lib.add(t);
                        self.frame.open(id);
                        self.lib_changed();
                        self.changed("Add template");
                    }
                }
            });
            if ui.button("Import frame image…").on_hover_text("A picture of a finished frame (PNG or JPG): the white middle becomes the photo area").clicked() {
                if let Some(p) = rfd::FileDialog::new().add_filter("Picture", &["png", "jpg", "jpeg"]).pick_file() {
                    self.import_frame_path(&p);
                }
            }
            if ui.button("Import PNG overlay…").on_hover_text("A PNG with a see-through hole: the hole becomes the photo area").clicked() {
                self.import_overlay();
            }
        });
        ui.add_space(6.0);
        self.element_library(ui);
        ui.add_space(6.0);
        let cats = self.lib.categories();
        let mut pick = None;
        for c in cats {
            widgets::dim_text(ui, if c.is_empty() { "Other".to_string() } else { c.clone() });
            for f in self.lib.frames.iter().filter(|f| f.category == c) {
                let uses = self.project.magnets.iter().filter(|m| m.frame == Some(f.id)).count();
                let b = egui::Button::selectable(self.frame.id == Some(f.id), &f.name).shortcut_text(if uses > 0 { format!("{uses}") } else { String::new() });
                if ui.add(b).clicked() {
                    pick = Some(f.id);
                }
            }
        }
        if let Some(id) = pick {
            self.frame.open(id);
        }
        if let Some(f) = self.cur_frame().cloned() {
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.label("Category");
                let mut c = f.category.clone();
                if ui.add(egui::TextEdit::singleline(&mut c).desired_width(130.0)).changed() {
                    self.edit_frame("Edit category", |f| f.category = c);
                }
            });
            ui.horizontal(|ui| {
                ui.label("Landscape variant").on_hover_text("Photos that are wider than tall use this frame instead");
                let cur = f.landscape_variant.and_then(|v| self.lib.get(v)).map_or("None".to_string(), |v| v.name.clone());
                let mut pick = None;
                egui::ComboBox::from_id_salt("frame_landscape").width(130.0).selected_text(cur).show_ui(ui, |ui| {
                    if ui.selectable_label(f.landscape_variant.is_none(), "None").clicked() {
                        pick = Some(None);
                    }
                    for o in self.lib.frames.iter().filter(|o| o.id != f.id) {
                        if ui.selectable_label(f.landscape_variant == Some(o.id), &o.name).clicked() {
                            pick = Some(Some(o.id));
                        }
                    }
                });
                if let Some(v) = pick {
                    self.edit_frame("Landscape variant", |f| f.landscape_variant = v);
                }
            });
            ui.horizontal_wrapped(|ui| {
                if ui.button("Use on Selected").on_hover_text("Frame the selected magnets with this").clicked() {
                    let t = self.targets();
                    self.apply_frame(&t, Some(f.id));
                    self.status = format!("Applied {} to {} magnets", f.name, t.len());
                }
                if ui.button("Use on All").clicked() {
                    let all: Vec<u64> = self.project.magnets.iter().map(|m| m.uid).collect();
                    self.apply_frame(&all, Some(f.id));
                }
                if ui.button("Use on Unframed").clicked() {
                    let list: Vec<u64> = self.project.magnets.iter().filter(|m| self.frame_of(m).is_none()).map(|m| m.uid).collect();
                    self.apply_frame(&list, Some(f.id));
                }
            });
            if ui.add(egui::Button::selectable(self.project.default_frame == Some(f.id), "Default for new magnets")).clicked() {
                self.project.default_frame = Some(f.id);
                self.changed("Default frame");
            }
            ui.add_space(8.0);
            ui.separator();
            ui.label(RichText::new("Layers").size(14.0).strong().color(theme::text()));
            self.layer_list(ui, &f);
        }
    }

    fn delete_frame(&mut self) {
        let Some(f) = self.cur_frame().cloned() else { return };
        for m in self.project.magnets.iter_mut().filter(|m| m.frame == Some(f.id) && m.detached.is_none()) {
            m.detached = Some(f.clone());
            m.frame = None;
        }
        if self.project.default_frame == Some(f.id) {
            self.project.default_frame = None;
        }
        self.lib.frames.retain(|x| x.id != f.id);
        self.frame.id = self.lib.frames.first().map(|f| f.id);
        self.lib_changed();
        self.touch_all();
        self.changed("Delete frame");
    }

    fn import_overlay(&mut self) {
        let Some(path) = rfd::FileDialog::new().add_filter("PNG with transparency", &["png"]).pick_file() else { return };
        let Some(png) = render::load_png(&path.to_string_lossy()) else {
            self.status = "Could not read that PNG".into();
            return;
        };
        let Some(stored) = self.store_asset(&path) else { return };
        let (w, h) = self.project.settings.size();
        let mut layers = Vec::new();
        let hole = render::hole_of(&png).unwrap_or((0.0, 0.0, 1.0, 1.0));
        layers.push(Layer::new("Photo", Kind::Photo { radius: 0.0 }, hole.0 * w, hole.1 * h, hole.2 * w, hole.3 * h));
        layers.push(Layer::new("Overlay", Kind::Image { path: stored }, 0.0, 0.0, w, h));
        let name = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "Overlay".into());
        let id = self.lib.add(Frame { id: 0, name, category: "Imported".into(), design: (w, h), landscape_variant: None, layers });
        self.frame.open(id);
        self.lib_changed();
        self.changed("Import frame");
    }

    fn elements_dir(&self) -> std::path::PathBuf {
        super::project::dir(&self.data).join("elements")
    }

    /// Built-in elements (drawn from code) and the pictures you imported, ready to drop in.
    fn element_library(&mut self, ui: &mut egui::Ui) {
        if self.frame.el_c1 == [0; 3] {
            self.frame.el_c1 = [226, 70, 110];
            self.frame.el_c2 = [240, 200, 80];
        }
        let open = self.frame.el_open;
        if ui.button(if open { "Element library ▾" } else { "Element library ▸" }).clicked() {
            self.frame.el_open = !open;
        }
        if !self.frame.el_open {
            return;
        }
        let (c1, c2) = (self.frame.el_c1, self.frame.el_c2);
        ui.horizontal(|ui| {
            ui.color_edit_button_srgb(&mut self.frame.el_c1);
            ui.color_edit_button_srgb(&mut self.frame.el_c2);
            widgets::dim_text(ui, "Colours");
        });
        ui.horizontal_wrapped(|ui| {
            for (i, c) in super::elements::CATEGORIES.iter().enumerate() {
                if ui.add(egui::Button::selectable(self.frame.el_cat == i, *c)).clicked() {
                    self.frame.el_cat = i;
                }
            }
            if ui.add(egui::Button::selectable(self.frame.el_cat == 99, "Mine")).clicked() {
                self.frame.el_cat = 99;
            }
        });
        let ctx = ui.ctx().clone();
        let mut add: Option<Kind> = None;
        let cat = self.frame.el_cat;
        if cat == 99 {
            if self.frame.el_mine.is_none() {
                let mut v: Vec<_> = std::fs::read_dir(self.elements_dir()).map(|r| r.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "png")).collect()).unwrap_or_default();
                v.sort();
                self.frame.el_mine = Some(v);
            }
            ui.horizontal_wrapped(|ui| {
                for p in self.frame.el_mine.clone().unwrap_or_default() {
                    let key = p.to_string_lossy().into_owned();
                    if !self.frame.el_thumbs.contains_key(&key) {
                        if let Ok(img) = image::open(&p) {
                            let t = image::imageops::thumbnail(&img.to_rgba8(), 48, 48);
                            let ci = egui::ColorImage::from_rgba_unmultiplied([t.width() as usize, t.height() as usize], t.as_raw());
                            self.frame.el_thumbs.insert(key.clone(), ctx.load_texture(&key, ci, Default::default()));
                        }
                    }
                    if let Some(t) = self.frame.el_thumbs.get(&key) {
                        if ui.add(egui::Button::image(egui::Image::new(t).fit_to_exact_size(vec2(44.0, 44.0)))).on_hover_text(p.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default()).clicked() {
                            add = Some(Kind::Image { path: key });
                        }
                    }
                }
            });
            ui.checkbox(&mut self.frame.el_remove_white, "Remove white background when importing");
            if ui.button("Import element…").on_hover_text("PNG, JPG or SVG; kept in your library").clicked() {
                self.import_element();
            }
        } else {
            let cat_name = super::elements::CATEGORIES[cat.min(4)];
            ui.horizontal_wrapped(|ui| {
                for (name, c) in super::elements::BUILTIN.iter().filter(|(_, c)| *c == cat_name) {
                    let _ = c;
                    let key = format!("{name}{c1:?}{c2:?}");
                    if !self.frame.el_thumbs.contains_key(&key) {
                        if let Some(img) = super::elements::render(name, 56, c1, c2) {
                            let ci = egui::ColorImage::from_rgba_unmultiplied([56, 56], img.as_raw());
                            self.frame.el_thumbs.insert(key.clone(), ctx.load_texture(&key, ci, Default::default()));
                        }
                    }
                    if let Some(t) = self.frame.el_thumbs.get(&key) {
                        if ui.add(egui::Button::image(egui::Image::new(t).fit_to_exact_size(vec2(44.0, 44.0)))).on_hover_text(*name).clicked() {
                            add = Some(Kind::Element { name: name.to_string(), color: c1, color2: c2 });
                        }
                    }
                }
            });
        }
        if let Some(k) = add {
            self.add_layer(k);
        }
    }

    fn import_element(&mut self) {
        let Some(path) = rfd::FileDialog::new().add_filter("Picture", &["png", "jpg", "jpeg", "svg"]).pick_file() else { return };
        let ext = path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
        let img = if ext == "svg" { std::fs::read(&path).ok().and_then(|d| super::elements::svg_to_image(&d, 800)) } else { image::open(&path).ok().map(|i| i.to_rgba8()) };
        let Some(mut img) = img else {
            self.status = "Could not read that picture".into();
            return;
        };
        if self.frame.el_remove_white {
            shapes::remove_white(&mut img, 18);
        }
        let dir = self.elements_dir();
        let _ = std::fs::create_dir_all(&dir);
        let name = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "element".into());
        if img.save(dir.join(format!("{name}.png"))).is_ok() {
            self.frame.el_mine = None;
            self.frame.el_cat = 99;
            self.status = format!("Saved {name} to your elements");
        }
    }

    /// Turns a picture of a finished frame into a frame: the big white area in the middle
    /// becomes see-through with a soft edge, and a photo area is put exactly there.
    pub(super) fn import_frame_path(&mut self, path: &std::path::Path) {
        let Ok(img) = image::open(path) else {
            self.status = "Could not read that picture".into();
            return;
        };
        let mut rgba = img.to_rgba8();
        // Already see-through: use that part. Otherwise look for a big white middle.
        let (area, note) = if let Some(a) = shapes::largest_transparent(&rgba) {
            (Some(a), "Photo area: the see-through part of the picture")
        } else if let Some(a) = shapes::find_photo_area(&mut rgba, 14, 2) {
            (Some(a), "Photo area: the white middle, made see-through")
        } else {
            (None, "No photo area found; the picture is used as it is")
        };
        self.frame.pending = Some(Pending { path: path.to_path_buf(), img: rgba, area, note, tex: None });
    }

    pub(super) fn accept_import(&mut self) {
        let Some(p) = self.frame.pending.take() else { return };
        let (iw, ih) = p.img.dimensions();
        let (a, b) = self.project.settings.size();
        let (w, h) = if iw >= ih { (a.max(b), a.min(b)) } else { (a.min(b), a.max(b)) };
        let tmp = std::env::temp_dir().join(format!("tseva-frame-{}.png", std::process::id()));
        if p.img.save(&tmp).is_err() {
            return;
        }
        let stored = self.store_asset(&tmp);
        let _ = std::fs::remove_file(&tmp);
        let Some(stored) = stored else { return };
        let mut layers = Vec::new();
        if let Some((x, y, bw, bh)) = p.area {
            let (sx, sy) = (w / iw as f32, h / ih as f32);
            layers.push(Layer::new("Photo", Kind::Photo { radius: 0.0 }, x as f32 * sx, y as f32 * sy, bw as f32 * sx, bh as f32 * sy));
        }
        self.status = p.note.into();
        layers.push(Layer::new("Frame picture", Kind::Image { path: stored }, 0.0, 0.0, w, h));
        let name = p.path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "Imported frame".into());
        let id = self.lib.add(Frame { id: 0, name, category: "Imported".into(), design: (w, h), landscape_variant: None, layers });
        self.frame.open(id);
        self.lib_changed();
        self.changed("Import frame image");
    }

    /// Copies a picture into the data folder so the frame still works if the original moves.
    fn store_asset(&mut self, path: &std::path::Path) -> Option<String> {
        let bytes = std::fs::read(path).ok()?;
        let h = blake3::hash(&bytes).to_hex();
        let dest = super::project::dir(&self.data).join("assets").join(format!("{}.png", &h[..16]));
        if !dest.exists() {
            std::fs::create_dir_all(dest.parent()?).ok()?;
            std::fs::write(&dest, bytes).ok()?;
        }
        Some(dest.to_string_lossy().into_owned())
    }

    fn layer_list(&mut self, ui: &mut egui::Ui, f: &Frame) {
        ui.horizontal_wrapped(|ui| {
            ui.menu_button("Add Layer ▾", |ui| {
                let items: [(&str, Kind); 17] = [
                    ("Line", Kind::Shape { shape: shapes::LINE, points: 5, fill: None, stroke: [60, 60, 60], width: 0.4, dash: 0, rot: 0.0 }),
                    ("Dashed line", Kind::Shape { shape: shapes::LINE, points: 5, fill: None, stroke: [60, 60, 60], width: 0.4, dash: 1, rot: 0.0 }),
                    ("Ellipse", Kind::Shape { shape: shapes::ELLIPSE, points: 5, fill: Some([255, 255, 255]), stroke: [60, 60, 60], width: 0.0, dash: 0, rot: 0.0 }),
                    ("Star", Kind::Shape { shape: shapes::STAR, points: 5, fill: Some([232, 192, 84]), stroke: [60, 60, 60], width: 0.0, dash: 0, rot: 0.0 }),
                    ("Sparkle", Kind::Shape { shape: shapes::SPARKLE, points: 4, fill: Some([255, 255, 255]), stroke: [60, 60, 60], width: 0.0, dash: 0, rot: 0.0 }),
                    ("Heart", Kind::Shape { shape: shapes::HEART, points: 5, fill: Some([220, 60, 90]), stroke: [60, 60, 60], width: 0.0, dash: 0, rot: 0.0 }),
                    ("Star of David", Kind::Shape { shape: shapes::DAVID, points: 6, fill: Some([232, 192, 84]), stroke: [60, 60, 60], width: 0.0, dash: 0, rot: 0.0 }),
                    ("Polygon", Kind::Shape { shape: shapes::POLYGON, points: 6, fill: Some([120, 160, 220]), stroke: [60, 60, 60], width: 0.0, dash: 0, rot: 0.0 }),
                    ("Glitter border", Kind::Border { style: 5, color: [232, 192, 84], color2: [255, 255, 255], width: 0.5, inset: 2.0, radius: 1.5, seed: 7 }),
                    ("Scattered sparkles", Kind::Scatter { shape: shapes::SPARKLE, count: 26, min: 1.4, max: 3.4, rot: 25.0, color: [232, 192, 84], seed: 11 }),
                    ("Photo area", Kind::Photo { radius: 0.0 }),
                    ("Text", Kind::Text { text: "{name}".into(), size: 4.0, color: [40, 40, 40], align: 1, bold: false }),
                    ("Rectangle", Kind::Rect { fill: Some([255, 255, 255]), stroke: [0, 0, 0], width: 0.0, radius: 0.0, inside: true }),
                    ("Rounded rectangle", Kind::Rect { fill: Some([255, 255, 255]), stroke: [0, 0, 0], width: 0.0, radius: 3.0, inside: true }),
                    ("Border", Kind::Rect { fill: None, stroke: [255, 255, 255], width: 0.6, radius: 0.0, inside: true }),
                    ("Shadow", Kind::Shadow { color: [0, 0, 0], blur: 1.5, dx: 0.0, dy: 0.6, radius: 0.0 }),
                    ("Image (PNG)…", Kind::Image { path: String::new() }),
                ];
                let items: Vec<(&str, Kind)> = items.into_iter().collect();
                for (label, kind) in items {
                    if ui.button(label).clicked() {
                        ui.close();
                        if let Kind::Image { .. } = kind {
                            if let Some(p) = rfd::FileDialog::new().add_filter("PNG", &["png"]).pick_file() {
                                if let Some(stored) = self.store_asset(&p) {
                                    self.add_layer(Kind::Image { path: stored });
                                }
                            }
                        } else {
                            self.add_layer(kind);
                        }
                    }
                }
            });
            let has = self.frame.layer.is_some();
            if ui.add_enabled(has, egui::Button::new("Duplicate")).on_hover_text("Ctrl+D").clicked() {
                self.duplicate_layer();
            }
            if ui.add_enabled(has, egui::Button::new("Delete")).on_hover_text("Delete key").clicked() {
                self.delete_layer();
            }
        });
        let n = f.layers.len();
        let mut swap: Option<(usize, usize)> = None;
        let mut sel = self.frame.layer;
        for i in (0..n).rev() {
            let l = &f.layers[i];
            ui.horizontal(|ui| {
                let mut vis = l.visible;
                if ui.checkbox(&mut vis, "").on_hover_text("Visible").changed() {
                    self.edit_frame("Show or hide layer", |f| f.layers[i].visible = vis);
                }
                layer_icon(ui, l);
                let label = if l.group > 0 { format!("{} [{}]", l.name, l.group) } else { l.name.clone() };
                let on = sel == Some(i) || self.frame.multi.contains(&i);
                if ui.add(egui::Button::selectable(on, label)).on_hover_text(format!("{} (Ctrl+click adds to the selection)", l.kind.label())).clicked() {
                    if ui.input(|inp| inp.modifiers.command) && sel.is_some() {
                        if let Some(p) = self.frame.multi.iter().position(|x| *x == i) {
                            self.frame.multi.remove(p);
                        } else if sel != Some(i) {
                            self.frame.multi.push(i);
                        }
                    } else {
                        sel = Some(i);
                        self.frame.multi = if l.group > 0 { (0..n).filter(|j| *j != i && f.layers[*j].group == l.group).collect() } else { Vec::new() };
                    }
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.add_enabled(i > 0, egui::Button::new("↓").small()).on_hover_text("Send back").clicked() {
                        swap = Some((i, i - 1));
                    }
                    if ui.add_enabled(i + 1 < n, egui::Button::new("↑").small()).on_hover_text("Bring forward").clicked() {
                        swap = Some((i, i + 1));
                    }
                    let mut lock = l.locked;
                    if ui.checkbox(&mut lock, "").on_hover_text("Locked").changed() {
                        self.edit_frame("Lock layer", |f| f.layers[i].locked = lock);
                    }
                });
            });
        }
        self.frame.layer = sel;
        if !self.selection().is_empty() {
            ui.add_space(4.0);
            let many = self.selection().len() > 1;
            ui.horizontal_wrapped(|ui| {
                for (op, label, tip) in [(0u8, "⇤", "Align left"), (1, "↔", "Centre across"), (2, "⇥", "Align right"), (3, "⤒", "Align top"), (4, "↕", "Centre down"), (5, "⤓", "Align bottom"), (6, "⋯", "Spread evenly across"), (7, "⋮", "Spread evenly down")] {
                    if ui.add_enabled(many, egui::Button::new(label).small()).on_hover_text(tip).clicked() {
                        self.arrange(op);
                    }
                }
                if ui.add_enabled(many, egui::Button::new("Group").small()).clicked() {
                    self.arrange(8);
                }
                if ui.add_enabled(many, egui::Button::new("Ungroup").small()).clicked() {
                    self.arrange(9);
                }
            });
        }
        if let Some((a, b)) = swap {
            self.edit_frame("Reorder layers", |f| f.layers.swap(a, b));
            self.frame.layer = Some(b);
        }
    }

    fn layer_props(&mut self, ui: &mut egui::Ui) {
        ui.add_space(4.0);
        // The panel is narrow: shorter sliders keep every row inside it.
        ui.spacing_mut().slider_width = 110.0;
        let Some(f) = self.cur_frame().cloned() else { return };
        ui.label(RichText::new(&f.name).size(15.0).strong().color(theme::text()));
        widgets::dim_text(ui, format!("Drawn for {:.0} × {:.0} mm; other sizes scale it", f.design.0, f.design.1));
        let Some(i) = self.frame.layer.filter(|i| *i < f.layers.len()) else {
            ui.add_space(8.0);
            widgets::dim_text(ui, "Click a layer on the picture or in the list.");
            widgets::dim_text(ui, "Arrow keys move it by 0.1 mm, Shift+arrows by 1 mm.");
            return;
        };
        let l = f.layers[i].clone();
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            ui.label("Name");
            let mut n = l.name.clone();
            if ui.add(egui::TextEdit::singleline(&mut n).desired_width(200.0)).changed() {
                self.edit_layer("Rename layer", |l| l.name = n);
            }
        });
        egui::Grid::new("layer_geom").num_columns(4).spacing([8.0, 4.0]).show(ui, |ui| {
            let (mut x, mut y, mut w, mut h) = (l.x, l.y, l.w, l.h);
            ui.label("X");
            let a = ui.add(egui::DragValue::new(&mut x).speed(0.1).max_decimals(1).suffix(" mm"));
            ui.label("Y");
            let b = ui.add(egui::DragValue::new(&mut y).speed(0.1).max_decimals(1).suffix(" mm"));
            ui.end_row();
            ui.label("W");
            let c = ui.add(egui::DragValue::new(&mut w).range(0.1..=500.0).speed(0.1).max_decimals(1).suffix(" mm"));
            ui.label("H");
            let d = ui.add(egui::DragValue::new(&mut h).range(0.1..=500.0).speed(0.1).max_decimals(1).suffix(" mm"));
            ui.end_row();
            if a.changed() || b.changed() || c.changed() || d.changed() {
                self.edit_layer("Move layer", |l| (l.x, l.y, l.w, l.h) = (x, y, w, h));
            }
        });
        let mut op = l.opacity;
        ui.horizontal(|ui| {
            ui.label("Opacity");
            if ui.add(egui::Slider::new(&mut op, 0.0..=1.0).show_value(true)).changed() {
                self.edit_layer("Layer opacity", |l| l.opacity = op);
            }
        });
        ui.add_space(6.0);
        match l.kind.clone() {
            Kind::Photo { radius } => {
                let mut r = radius;
                ui.horizontal(|ui| {
                    ui.label("Corner radius");
                    if ui.add(egui::DragValue::new(&mut r).range(0.0..=30.0).speed(0.1).suffix(" mm")).changed() {
                        self.edit_layer("Photo corners", |l| l.kind = Kind::Photo { radius: r });
                    }
                });
                widgets::dim_text(ui, "The photo goes here. More photo areas show the same photo.");
            }
            Kind::Shape { shape, points, fill, stroke, width, dash, rot } => {
                let (mut sh, mut pt, mut fl, mut st, mut wd, mut da, mut ro) = (shape, points, fill, stroke, width, dash, rot);
                let mut ch = false;
                egui::ComboBox::from_label("Shape").selected_text(shapes::SHAPE_NAMES[(sh as usize).min(6)]).show_ui(ui, |ui| {
                    for (i, n) in shapes::SHAPE_NAMES.iter().enumerate() {
                        ch |= ui.selectable_value(&mut sh, i as u8, *n).changed();
                    }
                });
                if sh == shapes::STAR || sh == shapes::POLYGON {
                    ch |= ui.add(egui::DragValue::new(&mut pt).range(3..=16).prefix("Points ")).changed();
                }
                ui.horizontal(|ui| {
                    let mut has = fl.is_some();
                    if ui.checkbox(&mut has, "Fill").changed() {
                        fl = if has { Some(fl.unwrap_or([255, 255, 255])) } else { None };
                        ch = true;
                    }
                    if let Some(c) = &mut fl {
                        ch |= ui.color_edit_button_srgb(c).changed();
                    }
                    ui.label("Line");
                    ch |= ui.color_edit_button_srgb(&mut st).changed();
                });
                ui.horizontal(|ui| {
                    ch |= ui.add(egui::DragValue::new(&mut wd).range(0.0..=10.0).speed(0.05).max_decimals(2).prefix("Line width ").suffix(" mm")).changed();
                    egui::ComboBox::from_id_salt("dash").selected_text(["Solid", "Dashed", "Dotted"][(da as usize).min(2)]).show_ui(ui, |ui| {
                        for (i, n) in ["Solid", "Dashed", "Dotted"].iter().enumerate() {
                            ch |= ui.selectable_value(&mut da, i as u8, *n).changed();
                        }
                    });
                });
                ch |= ui.add(egui::Slider::new(&mut ro, -180.0..=180.0).text("Turn")).changed();
                let mut fx = l.fx;
                if fx_controls(ui, &mut fx, false) {
                    self.edit_layer("Shape effects", |l| l.fx = fx);
                }
                if ch {
                    self.edit_layer("Shape", |l| l.kind = Kind::Shape { shape: sh, points: pt, fill: fl, stroke: st, width: wd, dash: da, rot: ro });
                }
            }
            Kind::Element { name, color, color2 } => {
                let (mut c1, mut c2) = (color, color2);
                widgets::dim_text(ui, format!("Library element: {name}"));
                ui.horizontal(|ui| {
                    let a = ui.color_edit_button_srgb(&mut c1).changed();
                    let b = ui.color_edit_button_srgb(&mut c2).changed();
                    if a || b {
                        self.edit_layer("Element colours", |l| l.kind = Kind::Element { name: name.clone(), color: c1, color2: c2 });
                    }
                });
                let mut fx = l.fx;
                if fx_controls(ui, &mut fx, false) {
                    self.edit_layer("Element effects", |l| l.fx = fx);
                }
            }
            Kind::Border { style, color, color2, width, inset, radius, seed } => {
                let (mut sy, mut c1, mut c2, mut wd, mut ins, mut ra, mut se) = (style, color, color2, width, inset, radius, seed);
                let mut ch = false;
                egui::ComboBox::from_label("Style").selected_text(shapes::BORDER_NAMES[(sy as usize).min(5)]).show_ui(ui, |ui| {
                    for (i, n) in shapes::BORDER_NAMES.iter().enumerate() {
                        ch |= ui.selectable_value(&mut sy, i as u8, *n).changed();
                    }
                });
                ui.horizontal(|ui| {
                    ch |= ui.color_edit_button_srgb(&mut c1).changed();
                    if sy == 5 {
                        ui.label("Glitter");
                        ch |= ui.color_edit_button_srgb(&mut c2).changed();
                    }
                });
                ch |= ui.add(egui::DragValue::new(&mut wd).range(0.05..=6.0).speed(0.05).max_decimals(2).prefix("Width ").suffix(" mm")).changed();
                ch |= ui.add(egui::DragValue::new(&mut ins).range(0.0..=30.0).speed(0.1).prefix("Inset ").suffix(" mm")).changed();
                ch |= ui.add(egui::DragValue::new(&mut ra).range(0.0..=30.0).speed(0.1).prefix("Corner ").suffix(" mm")).changed();
                if sy == 5 && ui.button("New sparkle pattern").clicked() {
                    se = se.wrapping_add(1);
                    ch = true;
                }
                if ch {
                    self.edit_layer("Border", |l| l.kind = Kind::Border { style: sy, color: c1, color2: c2, width: wd, inset: ins, radius: ra, seed: se });
                }
            }
            Kind::Scatter { shape, count, min, max, rot, color, seed } => {
                let (mut sh, mut co, mut mi, mut ma, mut ro, mut cl, mut se) = (shape, count, min, max, rot, color, seed);
                let mut ch = false;
                egui::ComboBox::from_label("Shape").selected_text(shapes::SHAPE_NAMES[(sh as usize).clamp(1, 6)]).show_ui(ui, |ui| {
                    for (i, n) in shapes::SHAPE_NAMES.iter().enumerate().skip(1) {
                        ch |= ui.selectable_value(&mut sh, i as u8, *n).changed();
                    }
                });
                ui.horizontal(|ui| {
                    ch |= ui.color_edit_button_srgb(&mut cl).changed();
                    ch |= ui.add(egui::DragValue::new(&mut co).range(1..=400).prefix("Count ")).changed();
                });
                ch |= ui.add(egui::DragValue::new(&mut mi).range(0.3..=40.0).speed(0.05).prefix("Smallest ").suffix(" mm")).changed();
                ch |= ui.add(egui::DragValue::new(&mut ma).range(0.3..=40.0).speed(0.05).prefix("Largest ").suffix(" mm")).changed();
                ch |= ui.add(egui::Slider::new(&mut ro, 0.0..=180.0).text("Turn up to")).changed();
                if ui.button("Shuffle").on_hover_text("Another random arrangement").clicked() {
                    se = se.wrapping_add(1);
                    ch = true;
                }
                widgets::dim_text(ui, "Never covers the photo area.");
                if ch {
                    self.edit_layer("Scatter", |l| l.kind = Kind::Scatter { shape: sh, count: co, min: mi, max: ma, rot: ro, color: cl, seed: se });
                }
            }
            Kind::Image { path } => {
                widgets::dim_text(ui, std::path::Path::new(&path).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default());
                if ui.button("Remove white background").on_hover_text("Makes the near-white of this picture see-through").clicked() {
                    if let Ok(img) = image::open(&path) {
                        let mut rgba = img.to_rgba8();
                        shapes::remove_white(&mut rgba, 18);
                        let tmp = std::env::temp_dir().join(format!("tseva-clip-{}.png", std::process::id()));
                        if rgba.save(&tmp).is_ok() {
                            if let Some(s) = self.store_asset(&tmp) {
                                self.edit_layer("Remove white", |l| l.kind = Kind::Image { path: s });
                            }
                            let _ = std::fs::remove_file(&tmp);
                        }
                    }
                }
                if ui.button("Replace…").clicked() {
                    if let Some(p) = rfd::FileDialog::new().add_filter("PNG", &["png"]).pick_file() {
                        if let Some(s) = self.store_asset(&p) {
                            self.edit_layer("Replace image", |l| l.kind = Kind::Image { path: s });
                        }
                    }
                }
            }
            Kind::Text { text, size, color, align, bold } => {
                let (mut t, mut sz, mut col, mut al, mut bo) = (text, size, color, align, bold);
                let mut ch = false;
                ui.label("Text");
                ch |= ui.add(egui::TextEdit::multiline(&mut t).desired_rows(2).desired_width(260.0)).changed();
                ui.horizontal(|ui| {
                    for tok in ["{name}", "{date}", "{event}"] {
                        if ui.small_button(tok).on_hover_text("Filled in per magnet or project").clicked() {
                            t.push_str(tok);
                            ch = true;
                        }
                    }
                });
                ui.horizontal(|ui| {
                    ui.label("Size");
                    ch |= ui.add(egui::DragValue::new(&mut sz).range(1.0..=60.0).speed(0.1).suffix(" mm")).changed();
                    ch |= ui.color_edit_button_srgb(&mut col).changed();
                    ch |= ui.checkbox(&mut bo, "Bold").changed();
                });
                ui.horizontal(|ui| {
                    for (v, label) in [(0u8, "Left"), (1, "Centre"), (2, "Right")] {
                        if ui.add(egui::Button::selectable(al == v, label)).clicked() {
                            al = v;
                            ch = true;
                        }
                    }
                });
                if ch {
                    self.edit_layer("Edit text", |l| l.kind = Kind::Text { text: t, size: sz, color: col, align: al, bold: bo });
                }
                // Font picker: Hebrew-capable fonts first.
                super::fonts::warm();
                let cur = if l.font.is_empty() { "Default".to_string() } else { l.font.clone() };
                if ui.button(format!("Font: {cur} {}", if self.frame.font_open { "▾" } else { "▸" })).clicked() {
                    self.frame.font_open = !self.frame.font_open;
                }
                if self.frame.font_open {
                    egui::Frame::new().fill(theme::bg()).corner_radius(6.0).inner_margin(6.0).show(ui, |ui| {
                        egui::ScrollArea::vertical().max_height(190.0).auto_shrink([false, true]).show(ui, |ui| {
                            if ui.selectable_label(l.font.is_empty(), "Default").clicked() {
                                self.edit_layer("Font", |l| l.font.clear());
                            }
                            match super::fonts::list() {
                                None => {
                                    ui.label("Looking for fonts…");
                                    ui.ctx().request_repaint();
                                }
                                Some(list) => {
                                    let mut shown_other = false;
                                    for i in list {
                                        if !i.hebrew && !shown_other {
                                            shown_other = true;
                                            ui.separator();
                                            widgets::dim_text(ui, "No Hebrew letters");
                                        }
                                        if ui.selectable_label(l.font == i.name, &i.name).clicked() {
                                            let n = i.name.clone();
                                            self.edit_layer("Font", |l| l.font = n);
                                        }
                                    }
                                }
                            }
                        });
                    });
                }
                let mut fx = l.fx;
                let mut fch = false;
                ui.horizontal(|ui| {
                    fch |= ui.add(egui::DragValue::new(&mut fx.outline).range(0.0..=3.0).speed(0.02).max_decimals(2).prefix("Outline ").suffix(" mm")).changed();
                    fch |= ui.color_edit_button_srgb(&mut fx.outline_color).changed();
                });
                ui.horizontal(|ui| {
                    fch |= ui.add(egui::DragValue::new(&mut fx.spacing).range(-2.0..=10.0).speed(0.02).max_decimals(2).prefix("Spacing ").suffix(" mm")).changed();
                });
                ui.horizontal(|ui| {
                    fch |= ui.add(egui::DragValue::new(&mut fx.line).range(0.0..=3.0).speed(0.01).max_decimals(2).prefix("Line height x ")).changed();
                });
                fch |= fx_controls(ui, &mut fx, true);
                if fch {
                    self.edit_layer("Text effects", |l| l.fx = fx);
                }
            }
            Kind::Rect { fill, stroke, width, radius, inside } => {
                let (mut fo, mut fc, mut sc, mut w, mut r, mut ins) = (fill.is_some(), fill.unwrap_or([255, 255, 255]), stroke, width, radius, inside);
                let mut ch = false;
                ui.horizontal(|ui| {
                    ch |= ui.checkbox(&mut fo, "Fill").changed();
                    ch |= ui.color_edit_button_srgb(&mut fc).changed();
                });
                ui.horizontal(|ui| {
                    ui.label("Border");
                    ch |= ui.add(egui::DragValue::new(&mut w).range(0.0..=20.0).speed(0.05).max_decimals(2).suffix(" mm")).changed();
                    ch |= ui.color_edit_button_srgb(&mut sc).changed();
                });
                ui.horizontal(|ui| {
                    ch |= ui.selectable_value(&mut ins, true, "Inner").changed();
                    ch |= ui.selectable_value(&mut ins, false, "Outer").changed();
                });
                ui.horizontal(|ui| {
                    ui.label("Corner radius");
                    ch |= ui.add(egui::DragValue::new(&mut r).range(0.0..=100.0).speed(0.1).suffix(" mm")).changed();
                });
                if ch {
                    self.edit_layer("Edit rectangle", |l| l.kind = Kind::Rect { fill: fo.then_some(fc), stroke: sc, width: w, radius: r, inside: ins });
                }
            }
            Kind::Shadow { color, blur, dx, dy, radius } => {
                let (mut c, mut b, mut x, mut y, mut r) = (color, blur, dx, dy, radius);
                let mut ch = false;
                ui.horizontal(|ui| {
                    ui.label("Colour");
                    ch |= ui.color_edit_button_srgb(&mut c).changed();
                });
                egui::Grid::new("shadow_props").num_columns(2).show(ui, |ui| {
                    ui.label("Blur");
                    ch |= ui.add(egui::DragValue::new(&mut b).range(0.0..=20.0).speed(0.05).suffix(" mm")).changed();
                    ui.end_row();
                    ui.label("Offset X");
                    ch |= ui.add(egui::DragValue::new(&mut x).speed(0.05).suffix(" mm")).changed();
                    ui.end_row();
                    ui.label("Offset Y");
                    ch |= ui.add(egui::DragValue::new(&mut y).speed(0.05).suffix(" mm")).changed();
                    ui.end_row();
                    ui.label("Corner radius");
                    ch |= ui.add(egui::DragValue::new(&mut r).range(0.0..=50.0).speed(0.1).suffix(" mm")).changed();
                    ui.end_row();
                });
                if ch {
                    self.edit_layer("Edit shadow", |l| l.kind = Kind::Shadow { color: c, blur: b, dx: x, dy: y, radius: r });
                }
            }
        }
        ui.add_space(10.0);
        if ui.button("Back to all magnets").clicked() {
            self.tab = Tab::Grid;
        }
    }

    // ------------------------------------------------------------ canvas

    fn sample_magnets(&self, n: usize) -> Vec<u64> {
        let mut v: Vec<u64> = self.sel.iter().copied().filter(|u| self.project.index(*u).is_some()).collect();
        v.sort_by_key(|u| self.project.index(*u));
        for m in &self.project.magnets {
            if v.len() >= n {
                break;
            }
            if !v.contains(&m.uid) {
                v.push(m.uid);
            }
        }
        v.truncate(n);
        v
    }

    fn frame_canvas(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        let Some(frame) = self.cur_frame().cloned() else { return };
        let (mw, mh) = frame.design;
        let bleed = self.project.settings.bleed;
        let safe = self.project.settings.safe;
        let area = ui.available_rect_before_wrap().shrink(12.0);
        let k = (area.width() / (mw + 2.0 * bleed)).min(area.height() / (mh + 2.0 * bleed)).max(0.5);
        let canvas = Rect::from_center_size(area.center(), vec2((mw + 2.0 * bleed) * k, (mh + 2.0 * bleed) * k));
        let resp = ui.allocate_rect(area, Sense::click_and_drag());
        let to_screen = |x: f32, y: f32| pos2(canvas.min.x + (x + bleed) * k, canvas.min.y + (y + bleed) * k);
        let to_mm = |p: egui::Pos2| ((p.x - canvas.min.x) / k - bleed, (p.y - canvas.min.y) / k - bleed);
        // The picture, from the same renderer as the print.
        let sample = self.sample_magnets(1).first().copied();
        let ppp = ctx.pixels_per_point();
        let px = (((canvas.width() * ppp) as u32).clamp(160, 1400), ((canvas.height() * ppp) as u32).clamp(160, 1800));
        if let Some(uid) = sample {
            if let (Some(mut spec), Some(m)) = (self.spec_with_frame(uid, &frame, true), self.project.get(uid)) {
                spec.crop.auto = false;
                let key = m.photo_key();
                let sig = {
                    use std::hash::{Hash, Hasher};
                    let mut h = std::collections::hash_map::DefaultHasher::new();
                    format!("{:?}{:?}{:?}", spec.layers, (&spec.name, &spec.date, &spec.event, spec.bg), spec.crop.zoom).hash(&mut h);
                    (px, uid).hash(&mut h);
                    h.finish()
                };
                let rev = self.editor_rev(EDITOR_SLOT + 1, sig);
                self.request(EDITOR_SLOT + 1, rev, spec, Some(key), px, vec![Part::All], Prio::Editor);
            }
        }
        let p = ui.painter_at(area);
        p.rect_filled(canvas, 0.0, theme::ui(Color32::from_rgb(70, 70, 74)));
        if let Some(t) = self.tex.get(&(EDITOR_SLOT + 1)) {
            p.image(t.hs[0].id(), canvas, super::super::UV, Color32::WHITE);
        }
        let trim = Rect::from_min_max(to_screen(0.0, 0.0), to_screen(mw, mh));
        p.rect_stroke(trim, 0.0, Stroke::new(1.0, Color32::WHITE), egui::StrokeKind::Middle);
        // mm rulers along the top and left edges.
        {
            let bar = Color32::from_black_alpha(150);
            p.rect_filled(Rect::from_min_max(canvas.min, pos2(canvas.max.x, canvas.min.y + 13.0)), 0.0, bar);
            p.rect_filled(Rect::from_min_max(canvas.min, pos2(canvas.min.x + 13.0, canvas.max.y)), 0.0, bar);
            let font = egui::FontId::proportional(9.0);
            for mm in 0..=(mw.max(mh).ceil() as i32) {
                let len = if mm % 10 == 0 { 9.0 } else if mm % 5 == 0 { 6.0 } else { 3.0 };
                if k < 3.0 && mm % 5 != 0 {
                    continue;
                }
                let t = Stroke::new(1.0, Color32::from_white_alpha(200));
                if (mm as f32) <= mw {
                    let x = to_screen(mm as f32, 0.0).x;
                    p.line_segment([pos2(x, canvas.min.y), pos2(x, canvas.min.y + len)], t);
                    if mm % 10 == 0 && mm > 0 {
                        p.text(pos2(x + 2.0, canvas.min.y + 1.0), egui::Align2::LEFT_TOP, mm.to_string(), font.clone(), Color32::WHITE);
                    }
                }
                if (mm as f32) <= mh {
                    let y = to_screen(0.0, mm as f32).y;
                    p.line_segment([pos2(canvas.min.x, y), pos2(canvas.min.x + len, y)], t);
                    if mm % 10 == 0 && mm > 0 {
                        p.text(pos2(canvas.min.x + 1.0, y + 1.0), egui::Align2::LEFT_TOP, mm.to_string(), font.clone(), Color32::WHITE);
                    }
                }
            }
        }
        let sf = Rect::from_min_max(to_screen(safe, safe), to_screen(mw - safe, mh - safe));
        p.add(egui::Shape::dashed_line(&[sf.left_top(), sf.right_top(), sf.right_bottom(), sf.left_bottom(), sf.left_top()], Stroke::new(1.0, Color32::from_rgb(90, 200, 250)), 6.0, 4.0));
        // Selection and handles.
        let sel = self.frame.layer.filter(|i| *i < frame.layers.len());
        let rect_of = |l: &Layer| Rect::from_min_max(to_screen(l.x, l.y), to_screen(l.x + l.w, l.y + l.h));
        for j in self.frame.multi.iter().filter(|j| **j < frame.layers.len()) {
            p.rect_stroke(rect_of(&frame.layers[*j]), 0.0, Stroke::new(1.0, Color32::from_rgb(250, 200, 80)), egui::StrokeKind::Middle);
        }
        if let Some(i) = sel {
            let r = rect_of(&frame.layers[i]);
            p.rect_stroke(r, 0.0, Stroke::new(1.5, theme::ACCENT), egui::StrokeKind::Middle);
            if !frame.layers[i].locked {
                for (hx, hy) in HANDLES {
                    let c = pos2(r.min.x + hx * r.width(), r.min.y + hy * r.height());
                    p.rect_filled(Rect::from_center_size(c, vec2(9.0, 9.0)), 2.0, Color32::WHITE);
                    p.rect_stroke(Rect::from_center_size(c, vec2(9.0, 9.0)), 2.0, Stroke::new(1.0, theme::ACCENT), egui::StrokeKind::Middle);
                }
            }
        }
        // The smallest visible layer under the point among `cands`, so full-frame borders and
        // sparkles don't swallow clicks meant for the text or photo on them; ties go to the first.
        let smallest = |cands: &mut dyn Iterator<Item = usize>, o: egui::Pos2| -> Option<usize> {
            cands.filter(|&i| frame.layers.get(i).is_some_and(|l| l.visible && rect_of(l).contains(o))).min_by(|&a, &b| {
                let (la, lb) = (&frame.layers[a], &frame.layers[b]);
                (la.w * la.h).total_cmp(&(lb.w * lb.h))
            })
        };
        let near_handle = |o: egui::Pos2| {
            sel.filter(|i| !frame.layers[*i].locked).is_some_and(|i| {
                let r = rect_of(&frame.layers[i]);
                HANDLES.iter().any(|(hx, hy)| pos2(r.min.x + hx * r.width(), r.min.y + hy * r.height()).distance(o) < 9.0)
            })
        };
        // Press: settle the selection at once, so a drag right after moves what is selected.
        // Ctrl or Shift adds or removes the layer under the pointer, as in the layer list.
        if resp.hovered() && ui.input(|i| i.pointer.primary_pressed()) {
            if let Some(o) = ui.input(|i| i.pointer.press_origin().or(i.pointer.interact_pos())).filter(|o| !near_handle(*o)) {
                // The smallest layer under the pointer, so full-frame borders and sparkles
                // don't swallow clicks meant for the text or photo on them; ties go to the top one.
                let hit = smallest(&mut (0..frame.layers.len()).rev(), o);
                if ui.input(|i| i.modifiers.command || i.modifiers.shift) {
                    if let Some(h) = hit {
                        if self.frame.layer == Some(h) {
                            self.frame.layer = if self.frame.multi.is_empty() { None } else { Some(self.frame.multi.remove(0)) };
                        } else if let Some(p) = self.frame.multi.iter().position(|x| *x == h) {
                            self.frame.multi.remove(p);
                        } else if self.frame.layer.is_none() {
                            self.frame.layer = Some(h);
                        } else {
                            self.frame.multi.push(h);
                        }
                    }
                } else {
                    // Pressing inside a selected layer keeps the selection, even where others overlap it.
                    let inside = smallest(&mut self.frame.layer.into_iter().chain(self.frame.multi.iter().copied()), o);
                    self.select_on_canvas(&frame, inside.or(hit));
                }
            }
        }
        // Drag: a handle resizes; inside a selected layer moves the whole selection.
        if resp.drag_started() {
            if let Some(o) = ui.input(|i| i.pointer.press_origin()) {
                let mut drag = None;
                if let Some(i) = sel.filter(|i| !frame.layers[*i].locked) {
                    let l = &frame.layers[i];
                    let r = rect_of(l);
                    for (hi, (hx, hy)) in HANDLES.iter().enumerate() {
                        let c = pos2(r.min.x + hx * r.width(), r.min.y + hy * r.height());
                        if c.distance(o) < 9.0 {
                            drag = Some(Drag::Resize { handle: hi, origin: o, orig: (l.x, l.y, l.w, l.h) });
                        }
                    }
                }
                if drag.is_none() {
                    let target = smallest(&mut self.frame.layer.into_iter().chain(self.frame.multi.iter().copied()), o);
                    if target.is_some() {
                        self.select_on_canvas(&frame, target);
                    }
                    self.frame.drag_group.clear();
                    if let Some(i) = target.filter(|i| !frame.layers[*i].locked) {
                        let l = &frame.layers[i];
                        drag = Some(Drag::Move { origin: o, orig: (l.x, l.y, l.w, l.h) });
                        self.frame.drag_group = self.frame.multi.iter().filter(|j| **j != i && frame.layers.get(**j).is_some_and(|l| !l.locked)).map(|j| (*j, frame.layers[*j].x, frame.layers[*j].y)).collect();
                    }
                }
                self.frame.drag = drag;
            }
        }
        self.frame.guides.clear();
        if resp.dragged() {
            if let (Some(d), Some(now)) = (self.frame.drag, ui.input(|i| i.pointer.interact_pos())) {
                let thr = 6.0 / k;
                let targets_x = [0.0, mw / 2.0, mw, safe, mw - safe];
                let targets_y = [0.0, mh / 2.0, mh, safe, mh - safe];
                let snap = |vals: [f32; 3], targets: &[f32]| -> Option<(f32, f32)> {
                    let mut best: Option<(f32, f32)> = None;
                    for v in vals {
                        for t in targets {
                            let off = t - v;
                            if off.abs() < thr && best.is_none_or(|b| off.abs() < b.0.abs()) {
                                best = Some((off, *t));
                            }
                        }
                    }
                    best
                };
                let (ox, oy) = d_origin(&d);
                let (ax, ay) = to_mm(now);
                let (bx, by) = to_mm(ox_pos(&d, ox, oy));
                let (dx, dy) = (ax - bx, ay - by);
                let mut guides = Vec::new();
                let result;
                match d {
                    Drag::Move { orig: (x, y, w, h), .. } => {
                        let (mut nx, mut ny) = (x + dx, y + dy);
                        if let Some((off, t)) = snap([nx, nx + w / 2.0, nx + w], &targets_x) {
                            nx += off;
                            guides.push((true, t));
                        }
                        if let Some((off, t)) = snap([ny, ny + h / 2.0, ny + h], &targets_y) {
                            ny += off;
                            guides.push((false, t));
                        }
                        result = Some((nx, ny, w, h));
                    }
                    Drag::Resize { handle, orig: (x, y, w, h), .. } => {
                        let (hx, hy) = HANDLES[handle];
                        let (mut x0, mut y0, mut x1, mut y1) = (x, y, x + w, y + h);
                        if hx == 0.0 {
                            x0 += dx;
                        } else if hx == 1.0 {
                            x1 += dx;
                        }
                        if hy == 0.0 {
                            y0 += dy;
                        } else if hy == 1.0 {
                            y1 += dy;
                        }
                        if hx != 0.5 {
                            let edge = if hx == 0.0 { x0 } else { x1 };
                            if let Some((off, t)) = snap([edge, edge, edge], &targets_x) {
                                if hx == 0.0 { x0 += off } else { x1 += off }
                                guides.push((true, t));
                            }
                        }
                        if hy != 0.5 {
                            let edge = if hy == 0.0 { y0 } else { y1 };
                            if let Some((off, t)) = snap([edge, edge, edge], &targets_y) {
                                if hy == 0.0 { y0 += off } else { y1 += off }
                                guides.push((false, t));
                            }
                        }
                        result = Some((x0.min(x1 - 0.2), y0.min(y1 - 0.2), (x1 - x0).max(0.2), (y1 - y0).max(0.2)));
                    }
                }
                self.frame.guides = guides;
                if let Some(r) = result {
                    let group = std::mem::take(&mut self.frame.drag_group);
                    if let (Drag::Move { orig: (x, y, ..), .. }, false) = (d, group.is_empty()) {
                        let (gx, gy) = (r.0 - x, r.1 - y);
                        let main = self.frame.layer;
                        self.edit_frame("Move layers", |fr| {
                            if let Some(l) = main.and_then(|i| fr.layers.get_mut(i)) {
                                (l.x, l.y, l.w, l.h) = r;
                            }
                            for (j, ox, oy) in &group {
                                if let Some(l) = fr.layers.get_mut(*j) {
                                    (l.x, l.y) = (ox + gx, oy + gy);
                                }
                            }
                        });
                    } else {
                        self.edit_layer("Move layer", |l| (l.x, l.y, l.w, l.h) = r);
                    }
                    self.frame.drag_group = group;
                }
                ctx.set_cursor_icon(egui::CursorIcon::Grabbing);
            }
        }
        if resp.drag_stopped() {
            self.frame.drag = None;
            self.frame.drag_group.clear();
        }
        // A plain click (no drag) inside a multi-selection narrows it to the layer clicked.
        if resp.clicked() && !self.frame.multi.is_empty() && !ui.input(|i| i.modifiers.command || i.modifiers.shift) {
            if let Some(o) = resp.interact_pointer_pos().filter(|o| !near_handle(*o)) {
                let hit = smallest(&mut (0..frame.layers.len()).rev(), o);
                self.frame.layer = None;
                self.frame.multi.clear();
                self.select_on_canvas(&frame, hit);
            }
        }
        for (vertical, v) in &self.frame.guides {
            let (a, b) = if *vertical { (to_screen(*v, -bleed), to_screen(*v, mh + bleed)) } else { (to_screen(-bleed, *v), to_screen(mw + bleed, *v)) };
            p.line_segment([a, b], Stroke::new(1.0, Color32::from_rgb(255, 80, 200)));
        }
        let _ = ui;
    }

    fn sample_strip(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        let Some(frame) = self.cur_frame().cloned() else { return };
        let samples = self.sample_magnets(4);
        ui.horizontal(|ui| {
            widgets::dim_text(ui, "On other photos");
            ui.add_space(6.0);
            let h = 112.0;
            let w = h * frame.design.0 / frame.design.1;
            let ppp = ctx.pixels_per_point();
            for (n, uid) in samples.into_iter().enumerate() {
                let slot = EDITOR_SLOT + 10 + n as u64;
                let px = ((w * ppp) as u32 + 8, ((h * ppp) as u32) + 8);
                if let (Some(spec), Some(m)) = (self.spec_with_frame(uid, &frame, false), self.project.get(uid)) {
                    let key = m.photo_key();
                    let sig = {
                        use std::hash::{Hash, Hasher};
                        let mut hh = std::collections::hash_map::DefaultHasher::new();
                        format!("{:?}{:?}", spec.layers, (&spec.name, &spec.date, &spec.event, spec.bg, spec.crop.cx.to_bits(), spec.crop.zoom.to_bits())).hash(&mut hh);
                        (px, uid).hash(&mut hh);
                        hh.finish()
                    };
                    let rev = self.editor_rev(slot, sig);
                    self.request(slot, rev, spec, Some(key), px, vec![Part::All], Prio::Editor);
                }
                let (r, _) = ui.allocate_exact_size(vec2(w, h), Sense::hover());
                match self.tex.get(&slot) {
                    Some(t) => {
                        ui.painter().image(t.hs[0].id(), r, super::super::UV, Color32::WHITE);
                    }
                    None => {
                        ui.painter().rect_filled(r, 3.0, theme::ui(Color32::from_rgb(52, 52, 55)));
                    }
                }
            }
        });
    }
}

impl MagnetsUi {
    /// Canvas selection: a layer already in the selection keeps the selection (so a group
    /// drag moves all of it); a grouped layer brings its whole group; others select alone.
    fn select_on_canvas(&mut self, frame: &Frame, target: Option<usize>) {
        let Some(t) = target else {
            self.frame.layer = None;
            self.frame.multi.clear();
            return;
        };
        if self.frame.layer == Some(t) {
            return;
        }
        if let Some(p) = self.frame.multi.iter().position(|x| *x == t) {
            self.frame.multi.remove(p);
            if let Some(old) = self.frame.layer {
                self.frame.multi.push(old);
            }
            self.frame.layer = Some(t);
            return;
        }
        self.frame.layer = Some(t);
        let g = frame.layers.get(t).map_or(0, |l| l.group);
        self.frame.multi = if g > 0 { (0..frame.layers.len()).filter(|j| *j != t && frame.layers[*j].group == g).collect() } else { Vec::new() };
    }
}

fn d_origin(d: &Drag) -> (f32, f32) {
    match d {
        Drag::Move { orig, .. } | Drag::Resize { orig, .. } => (orig.0, orig.1),
    }
}

fn ox_pos(d: &Drag, _x: f32, _y: f32) -> egui::Pos2 {
    match d {
        Drag::Move { origin, .. } | Drag::Resize { origin, .. } => *origin,
    }
}
