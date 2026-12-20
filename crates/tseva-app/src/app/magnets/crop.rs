//! Crop and placement of the photo in one magnet: drag to move, wheel to zoom, turn, flip,
//! fit or fill. The photo itself is drawn live on the graphics card; the frame around it
//! comes from the background renderer, so dragging is instant.

use std::sync::Arc;

use eframe::egui::{self, pos2, vec2, Align2, Color32, ColorImage, FontId, Rect, Sense, Stroke, TextureOptions};

use super::engine::{Photo, Prio, Task};
use super::project::{Crop, PhotoKey};
use super::render::{self, Part};
use super::{MagnetsUi, Tab, EDITOR_SLOT};
use crate::theme;
use crate::widgets;

/// What is carried when a photo is dragged from the strip onto a photo area.
struct PhotoDrag(u64);

#[derive(Default)]
pub struct CropState {
    pub photo: Option<(PhotoKey, Arc<Photo>)>,
    pub asked: Option<PhotoKey>,
    tex: Option<(PhotoKey, u8, bool, egui::TextureHandle)>,
    pub show_faces: bool,
    /// Screenshot hook: start a photo drag from this magnet.
    pub demo_drag: Option<u64>,
}

impl MagnetsUi {
    /// The slot's render version: new whenever what it draws changed.
    pub fn editor_rev(&mut self, slot: u64, sig: u64) -> u64 {
        match self.sigs.get(&slot) {
            Some((s, r)) if *s == sig => *r,
            _ => {
                let r = self.next();
                self.sigs.insert(slot, (sig, r));
                r
            }
        }
    }

    pub fn crop_tab(&mut self, ctx: &egui::Context, root: &mut egui::Ui) {
        let order: Vec<u64> = self.visible().into_iter().map(|o| o.1).collect();
        if self.cur.is_none() {
            self.cur = order.first().copied();
        }
        if let Some(u) = self.crop.demo_drag.take() {
            egui::DragAndDrop::set_payload(ctx, PhotoDrag(u));
        }
        egui::Panel::right("magnets_crop_panel")
            .resizable(false)
            .exact_size(300.0)
            .frame(egui::Frame::new().fill(theme::panel()).inner_margin(egui::Margin { left: 14, right: 12, top: 8, bottom: 4 }))
            .show(root, |ui| egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| self.crop_panel(ui, &order)));
        if let Some(uid) = self.cur.filter(|u| self.photo_areas(*u).len() >= 2) {
            egui::Panel::bottom("magnets_crop_strip")
                .resizable(false)
                .exact_size(112.0)
                .frame(egui::Frame::new().fill(theme::panel()).inner_margin(egui::Margin { left: 12, right: 12, top: 6, bottom: 6 }))
                .show(root, |ui| self.photo_strip(ctx, ui, uid, &order));
        }
        egui::CentralPanel::default().frame(egui::Frame::new().fill(theme::bg()).inner_margin(8.0)).show(root, |ui| {
            let Some(uid) = self.cur.filter(|u| self.project.index(*u).is_some()) else {
                ui.centered_and_justified(|ui| widgets::dim_text(ui, "No magnet to crop. Add photos first."));
                return;
            };
            self.crop_canvas(ctx, ui, uid, &order);
        });
        self.crop_keys(ctx, &order);
    }

    fn crop_keys(&mut self, ctx: &egui::Context, order: &[u64]) {
        if ctx.egui_wants_keyboard_input() {
            return;
        }
        use egui::Key;
        let (left, right, r, h, f, reset) = ctx.input(|i| {
            let m = i.modifiers;
            (
                i.key_pressed(Key::ArrowLeft) || i.key_pressed(Key::ArrowUp),
                i.key_pressed(Key::ArrowRight) || i.key_pressed(Key::ArrowDown),
                !m.command && i.key_pressed(Key::R),
                !m.command && i.key_pressed(Key::H),
                !m.command && i.key_pressed(Key::F),
                m.command && i.key_pressed(Key::Num0),
            )
        });
        if left {
            self.move_cur(-1, order, false);
        }
        if right {
            self.move_cur(1, order, false);
        }
        let Some(uid) = self.cur else { return };
        if r {
            self.edit_crop(uid, "Rotate", |c| {
                c.rot = (c.rot + 1) % 4;
                (c.cx, c.cy) = (0.5, 0.5);
            });
        }
        if h {
            self.edit_crop(uid, "Flip", |c| c.flip = !c.flip);
        }
        if f {
            self.edit_crop(uid, "Fit or fill", |c| {
                c.fit = !c.fit;
                c.stretch = false;
            });
        }
        if reset {
            self.edit_crop(uid, "Reset crop", |c| *c = Crop { rot: c.rot, flip: c.flip, ..Crop::default() });
        }
    }

    /// The photo areas of the magnet's frame, in mm, in order. The first shows the magnet's
    /// own photo; area n after it shows `extra[n - 1]`.
    pub(super) fn photo_areas(&self, uid: u64) -> Vec<(f32, f32, f32, f32)> {
        let Some(m) = self.project.get(uid) else { return Vec::new() };
        let size = self.project.settings_of(m).size();
        self.frame_of(m)
            .map(|f| render::scale_frame(f, size))
            .map(|ls| ls.into_iter().filter(|l| l.visible && matches!(l.kind, super::project::Kind::Photo { .. })).map(|l| (l.x, l.y, l.w, l.h)).collect())
            .unwrap_or_default()
    }

    /// Put another magnet's photo into photo area `n` (1 = the second area) of `uid`.
    fn set_extra(&mut self, uid: u64, n: usize, src: u64) {
        if src == uid || n == 0 {
            return;
        }
        let Some(photo) = self.project.get(src).map(|s| (s.path.clone(), s.edit.clone())) else { return };
        if let Some(m) = self.project.get_mut(uid) {
            while m.extra.len() < n {
                m.extra.push((String::new(), String::new()));
            }
            m.extra[n - 1] = photo;
        }
        self.touch(uid);
        self.changed("Photo area");
    }

    /// For a frame with several photo areas: pick the photos for the areas after the first.
    fn extra_photos(&mut self, ui: &mut egui::Ui, uid: u64) {
        let areas = self.photo_areas(uid).len();
        if areas < 2 {
            return;
        }
        ui.add_space(8.0);
        ui.label(egui::RichText::new("Photo areas").strong().color(theme::text()));
        widgets::dim_text(ui, "Drag a photo from the strip below onto an area, here or on the magnet. Or select photos on the Magnets tab and press Use selected.");
        let others: Vec<u64> = self.sel.iter().copied().filter(|u| *u != uid).collect();
        let dragging = egui::DragAndDrop::has_payload_of_type::<PhotoDrag>(ui.ctx());
        for n in 1..areas {
            let cur = self.project.get(uid).and_then(|m| m.extra.get(n - 1).cloned()).filter(|e| !e.0.is_empty());
            let frame = egui::Frame::new()
                .inner_margin(egui::Margin::symmetric(4, 2))
                .corner_radius(5.0)
                .stroke(if dragging { Stroke::new(1.0, theme::ACCENT) } else { Stroke::NONE });
            let (_, dropped) = ui.dnd_drop_zone::<PhotoDrag, _>(frame, |ui| {
                ui.horizontal_wrapped(|ui| {
                    let label = cur.as_ref().map(|e| std::path::Path::new(&e.0).file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default()).unwrap_or_else(|| "same photo".into());
                    ui.label(format!("Area {}: {label}", n + 1));
                    if ui.add_enabled(others.len() >= n, egui::Button::new("Use selected").small()).on_hover_text("The next selected photo goes here").clicked() {
                        if let Some(src) = others.get(n - 1) {
                            self.set_extra(uid, n, *src);
                        }
                    }
                    if cur.is_some() && ui.small_button("Clear").clicked() {
                        if let Some(m) = self.project.get_mut(uid) {
                            m.extra[n - 1] = (String::new(), String::new());
                        }
                        self.touch(uid);
                        self.changed("Photo area");
                    }
                });
            });
            if let Some(d) = dropped {
                self.set_extra(uid, n, d.0);
            }
        }
    }

    /// The other magnets as thumbnails to drag onto the photo areas.
    fn photo_strip(&mut self, ctx: &egui::Context, ui: &mut egui::Ui, uid: u64, order: &[u64]) {
        widgets::dim_text(ui, "Drag a photo onto a photo area");
        let ppp = ctx.pixels_per_point();
        let h = ui.available_height().max(40.0);
        egui::ScrollArea::horizontal().auto_shrink([false, false]).show(ui, |ui| {
            ui.horizontal(|ui| {
                for &u in order.iter().filter(|u| **u != uid) {
                    let Some(m) = self.project.get(u) else { continue };
                    let (mw, mh) = self.project.settings_of(m).size();
                    let size = vec2(h * mw / mh, h);
                    let name = m.name.clone();
                    let tex = self.preview(u, (size.x * ppp).ceil() as u32, Prio::Grid).map(|t| t.hs[0].id());
                    let r = ui.dnd_drag_source(egui::Id::unique(("magnet-photo-drag", u)), PhotoDrag(u), |ui| {
                        let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
                        match tex {
                            Some(t) => ui.painter().image(t, rect, super::super::UV, Color32::WHITE),
                            None => ui.painter().rect_filled(rect, 4.0, Color32::from_gray(60)),
                        }
                    });
                    r.response.on_hover_text(name).on_hover_cursor(egui::CursorIcon::Grab);
                }
            });
        });
    }

    pub fn edit_crop(&mut self, uid: u64, label: &str, f: impl FnOnce(&mut Crop)) {
        if let Some(m) = self.project.get_mut(uid) {
            f(&mut m.crop);
            m.crop.auto = false;
        }
        self.touch(uid);
        self.changed(label);
    }

    fn crop_panel(&mut self, ui: &mut egui::Ui, order: &[u64]) {
        ui.add_space(4.0);
        let Some(uid) = self.cur else { return };
        let Some(m) = self.project.get(uid) else { return };
        let pos = order.iter().position(|u| *u == uid).map_or(0, |p| p + 1);
        ui.label(egui::RichText::new(m.name.clone()).size(15.0).strong().color(theme::text()));
        widgets::dim_text(ui, format!("Magnet {pos} of {}", order.len()));
        ui.horizontal(|ui| {
            if ui.button("◀ Previous").on_hover_text("Left arrow").clicked() {
                self.move_cur(-1, order, false);
            }
            if ui.button("Next ▶").on_hover_text("Right arrow").clicked() {
                self.move_cur(1, order, false);
            }
        });
        self.extra_photos(ui, uid);
        ui.add_space(8.0);
        let c = self.project.get(uid).map(|m| m.crop).unwrap_or_default();
        ui.horizontal_wrapped(|ui| {
            if ui.button("Rotate").on_hover_text("R: turn 90° clockwise").clicked() {
                self.edit_crop(uid, "Rotate", |c| {
                    c.rot = (c.rot + 1) % 4;
                    (c.cx, c.cy) = (0.5, 0.5);
                });
            }
            if ui.add(egui::Button::selectable(c.flip, "Flip")).on_hover_text("H: mirror").clicked() {
                self.edit_crop(uid, "Flip", |c| c.flip = !c.flip);
            }
            if ui.add(egui::Button::selectable(c.fit, if c.fit { "Fit" } else { "Fill" })).on_hover_text("F: whole photo inside the area, or fill the area").clicked() {
                self.edit_crop(uid, "Fit or fill", |c| {
                c.fit = !c.fit;
                c.stretch = false;
            });
            }
            if ui.button("Reset").on_hover_text("Ctrl+0").clicked() {
                self.edit_crop(uid, "Reset crop", |c| *c = Crop { rot: c.rot, flip: c.flip, ..Crop::default() });
            }
        });
        let mut z = c.zoom;
        ui.horizontal(|ui| {
            ui.label("Zoom");
            if ui.add_enabled(!c.fit && !c.stretch, egui::Slider::new(&mut z, 1.0..=6.0).logarithmic(true)).on_hover_text("Mouse wheel on the picture").changed() {
                self.edit_crop(uid, "Zoom", |c| c.zoom = z);
            }
        });
        ui.horizontal_wrapped(|ui| {
            if ui.add(egui::Button::selectable(c.auto, "Auto (faces)")).on_hover_text("Centre on the faces, keeping them inside the safe area").clicked() {
                if let Some(m) = self.project.get_mut(uid) {
                    m.crop.auto = true;
                    m.crop.zoom = 1.0;
                    m.crop.fit = false;
                    m.crop.stretch = false;
                }
                self.touch(uid);
                self.changed("Auto crop");
            }
            if ui.add_enabled(self.sel.len() > 1, egui::Button::new("Sync zoom to selection")).on_hover_text("Gives the other selected magnets this zoom").clicked() {
                let t = self.targets();
                for u in t {
                    if u != uid {
                        self.edit_crop(u, "Sync zoom", |cc| cc.zoom = c.zoom);
                    }
                }
            }
        });
        ui.checkbox(&mut self.crop.show_faces, "Show faces");
        ui.add_space(8.0);
        widgets::dim_text(ui, "Drag the picture to move it, wheel to zoom.");
        widgets::dim_text(ui, "Red band: bleed (cut away). Dashed line: safe area.");
        self.warnings_ui(ui, uid);
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            let st = self.project.get(uid).map(|m| m.status).unwrap_or_default();
            if ui.add(egui::Button::new(egui::RichText::new("Mark Ready and Next").color(Color32::WHITE)).fill(theme::ACCENT)).on_hover_text("Space").clicked() {
                self.set_status(&[uid], super::Status::Ready);
                self.move_cur(1, order, false);
            }
            let _ = st;
        });
        if ui.button("Back to all magnets").clicked() {
            self.tab = Tab::Grid;
        }
    }

    fn crop_canvas(&mut self, ctx: &egui::Context, ui: &mut egui::Ui, uid: u64, order: &[u64]) {
        let _ = order;
        let Some(m) = self.project.get(uid) else { return };
        let s = self.project.settings_of(m);
        let (mw, mh) = s.size();
        let b = s.bleed;
        let area = ui.available_rect_before_wrap().shrink(16.0);
        let k = (area.width() / (mw + 2.0 * b)).min(area.height() / (mh + 2.0 * b)).max(0.5);
        let canvas = Rect::from_center_size(area.center(), vec2((mw + 2.0 * b) * k, (mh + 2.0 * b) * k));
        let resp = ui.allocate_rect(area, Sense::click_and_drag());
        let to_screen = |x: f32, y: f32| pos2(canvas.min.x + (x + b) * k, canvas.min.y + (y + b) * k);
        // Load the big photo; the frame art comes in two pieces around it.
        let key = m.photo_key();
        if self.crop.photo.as_ref().map(|p| &p.0) != Some(&key) && self.crop.asked.as_ref() != Some(&key) {
            self.crop.asked = Some(key.clone());
            self.engine.push(Prio::Editor, Task::Load { photo: key.clone() });
        }
        let ppp = ctx.pixels_per_point();
        let px = (((canvas.width() * ppp) as u32).clamp(200, 1600), ((canvas.height() * ppp) as u32).clamp(200, 2000));
        if let Some(spec) = self.spec(uid, true, Part::All) {
            let sig = {
                use std::hash::{Hash, Hasher};
                let mut h = std::collections::hash_map::DefaultHasher::new();
                format!("{:?}{:?}{:?}{:?}{:?}", spec.layers, spec.size, spec.bleed, (&spec.name, &spec.date, &spec.event, spec.bg), spec.extras).hash(&mut h);
                px.hash(&mut h);
                self.rev_global.hash(&mut h);
                h.finish()
            };
            let rev = self.editor_rev(EDITOR_SLOT, sig);
            self.request(EDITOR_SLOT, rev, spec, None, px, vec![Part::Under, Part::Over], Prio::Editor);
        }
        let p = ui.painter_at(area);
        p.rect_filled(canvas, 0.0, Color32::from_rgb(s.bg[0], s.bg[1], s.bg[2]));
        let tex_ok = self.tex.get(&EDITOR_SLOT).filter(|t| t.hs.len() == 2);
        if let Some(t) = tex_ok {
            p.image(t.hs[0].id(), canvas, super::super::UV, Color32::WHITE);
        }
        // The live photo.
        let a = self.area_of(self.project.get(uid).unwrap());
        let crop = self.project.get(uid).map(|m| m.crop).unwrap_or_default();
        let mut win = None;
        if let Some((pk, ph)) = self.crop.photo.clone().filter(|(pk, _)| *pk == key) {
            let stale = self.crop.tex.as_ref().is_none_or(|t| t.0 != pk || t.1 != crop.rot || t.2 != crop.flip);
            if stale {
                let img = render::orient(&ph.img, &crop);
                let mut shown = img.as_raw().clone();
                tseva_develop::display::apply_rgb(&mut shown);
                let c = ColorImage::from_rgb([img.width() as usize, img.height() as usize], &shown);
                self.crop.tex = Some((pk, crop.rot, crop.flip, ctx.load_texture("magnet-crop-live", c, TextureOptions::LINEAR)));
            }
            if let Some((_, _, _, tex)) = &self.crop.tex {
                let sz = tex.resolution_vec2();
                let (iw, ih) = (sz.x, sz.y);
                let r = Rect::from_min_max(to_screen(a.0, a.1), to_screen(a.0 + a.2, a.1 + a.3));
                let (cx, cy, vw, vh) = render::window(iw, ih, a.2, a.3, &crop);
                if crop.fit && !crop.stretch {
                    let f = render::fit_rect(iw, ih, (r.min.x, r.min.y, r.width(), r.height()));
                    p.image(tex.id(), Rect::from_min_size(pos2(f.0, f.1), vec2(f.2, f.3)), super::super::UV, Color32::WHITE);
                } else {
                    let uv = Rect::from_min_max(pos2(cx - vw / 2.0, cy - vh / 2.0), pos2(cx + vw / 2.0, cy + vh / 2.0));
                    ui.painter_at(r.intersect(area)).image(tex.id(), r, uv, Color32::WHITE);
                }
                win = Some((r, vw, vh, cx, cy));
            }
        } else {
            p.text(canvas.center(), Align2::CENTER_CENTER, "Loading the photo…", FontId::proportional(14.0), Color32::from_gray(150));
        }
        if let Some(t) = tex_ok {
            p.image(t.hs[1].id(), canvas, super::super::UV, Color32::WHITE);
        }
        // Overlays: bleed tint, trim line, safe area, faces.
        let trim = Rect::from_min_max(to_screen(0.0, 0.0), to_screen(mw, mh));
        let tint = Color32::from_rgba_unmultiplied(220, 40, 40, 70);
        for r in [
            Rect::from_min_max(canvas.min, pos2(canvas.max.x, trim.min.y)),
            Rect::from_min_max(pos2(canvas.min.x, trim.max.y), canvas.max),
            Rect::from_min_max(pos2(canvas.min.x, trim.min.y), pos2(trim.min.x, trim.max.y)),
            Rect::from_min_max(pos2(trim.max.x, trim.min.y), pos2(canvas.max.x, trim.max.y)),
        ] {
            p.rect_filled(r, 0.0, tint);
        }
        p.rect_stroke(trim, 0.0, Stroke::new(1.0, Color32::WHITE), egui::StrokeKind::Middle);
        let safe = Rect::from_min_max(to_screen(s.safe, s.safe), to_screen(mw - s.safe, mh - s.safe));
        p.add(egui::Shape::dashed_line(&[safe.left_top(), safe.right_top(), safe.right_bottom(), safe.left_bottom(), safe.left_top()], Stroke::new(1.2, Color32::from_rgb(90, 200, 250)), 6.0, 4.0));
        if self.crop.show_faces {
            if let (Some((r, vw, vh, cx, cy)), Some(an)) = (win, self.project.get(uid).and_then(|m| self.analysis_of(m)).cloned()) {
                for f in &an.faces {
                    let bx = render::orient_box(*f, &crop);
                    let x0 = r.min.x + (bx[0] - (cx - vw / 2.0)) / vw * r.width();
                    let y0 = r.min.y + (bx[1] - (cy - vh / 2.0)) / vh * r.height();
                    let fr = Rect::from_min_size(pos2(x0, y0), vec2(bx[2] / vw * r.width(), bx[3] / vh * r.height()));
                    ui.painter_at(area).rect_stroke(fr, 2.0, Stroke::new(1.5, Color32::from_rgb(80, 220, 120)), egui::StrokeKind::Middle);
                }
            }
        }
        // Moving and zooming.
        if let Some((r, vw, vh, _, _)) = win {
            if resp.dragged() && !crop.fit && !crop.stretch {
                let d = resp.drag_delta();
                self.edit_crop(uid, "Move photo", |c| {
                    let (cx, cy, _, _) = (c.cx, c.cy, 0, 0);
                    c.cx = cx - d.x / r.width() * vw;
                    c.cy = cy - d.y / r.height() * vh;
                });
                // The window is clamped when drawn; keep the stored centre inside too.
                if let Some(m) = self.project.get_mut(uid) {
                    m.crop.cx = m.crop.cx.clamp(vw / 2.0, 1.0 - vw / 2.0);
                    m.crop.cy = m.crop.cy.clamp(vh / 2.0, 1.0 - vh / 2.0);
                }
                ctx.set_cursor_icon(egui::CursorIcon::Grabbing);
            } else if resp.hovered() {
                ctx.set_cursor_icon(egui::CursorIcon::Grab);
            }
        }
        if resp.hovered() {
            let (scroll, pinch) = ui.input(|i| (i.smooth_scroll_delta.y, i.zoom_delta()));
            let f = (1.0 + scroll * 0.0015) * pinch;
            if (f - 1.0).abs() > 1e-4 && !crop.fit && !crop.stretch {
                self.edit_crop(uid, "Zoom", |c| c.zoom = (c.zoom * f).clamp(1.0, 6.0));
            }
        }
        // Empty extra areas print the magnet's own photo; say so, and invite a drop.
        let areas = self.photo_areas(uid);
        let extra = self.project.get(uid).map(|m| m.extra.clone()).unwrap_or_default();
        for (n, a) in areas.iter().enumerate().skip(1) {
            if extra.get(n - 1).is_none_or(|e| e.0.is_empty()) {
                let r = Rect::from_min_max(to_screen(a.0, a.1), to_screen(a.0 + a.2, a.1 + a.3));
                p.rect_filled(r, 2.0, Color32::from_gray(225));
                p.add(egui::Shape::dashed_line(&[r.left_top(), r.right_top(), r.right_bottom(), r.left_bottom(), r.left_top()], Stroke::new(1.0, Color32::from_gray(150)), 5.0, 4.0));
                p.text(r.center() - vec2(0.0, 9.0), Align2::CENTER_CENTER, format!("Area {}", n + 1), FontId::proportional(14.0), Color32::from_gray(90));
                p.text(r.center() + vec2(0.0, 9.0), Align2::CENTER_CENTER, "Prints photo 1 until you drag one here", FontId::proportional(11.5), Color32::from_gray(110));
            }
        }
        // Dropping a photo from the strip onto one of the other photo areas.
        if egui::DragAndDrop::has_payload_of_type::<PhotoDrag>(ctx) {
            let pointer = ctx.pointer_latest_pos();
            let mut over = None;
            for (n, a) in areas.iter().enumerate().skip(1) {
                let r = Rect::from_min_max(to_screen(a.0, a.1), to_screen(a.0 + a.2, a.1 + a.3));
                let hot = pointer.is_some_and(|q| r.contains(q));
                if hot {
                    over = Some(n);
                }
                p.rect_filled(r, 2.0, theme::ACCENT.gamma_multiply(if hot { 0.75 } else { 0.45 }));
                p.rect_stroke(r, 2.0, Stroke::new(if hot { 2.0 } else { 1.0 }, theme::ACCENT), egui::StrokeKind::Inside);
                p.text(r.center(), Align2::CENTER_CENTER, format!("Drop for area {}", n + 1), FontId::proportional(15.0), Color32::WHITE);
            }
            if let (Some(n), Some(d)) = (over, resp.dnd_release_payload::<PhotoDrag>()) {
                self.set_extra(uid, n, d.0);
            }
        }
        // Where the picture's safe area and numbers are.
        p.text(canvas.min + vec2(0.0, -2.0), Align2::LEFT_BOTTOM, format!("{}  ·  {}", self.project.get(uid).map(|m| m.name.clone()).unwrap_or_default(), s.describe()), FontId::proportional(12.0), theme::text_dim());
    }
}
