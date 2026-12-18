//! The grid of finished magnets, and the panel for the selected magnets and the project.

use std::collections::HashSet;

use eframe::egui::{self, pos2, vec2, Align2, Color32, FontId, Rect, RichText, Sense, Stroke};

use super::engine::Prio;
use super::project::{Settings, Status};
use super::qc::{Fix, Level};
use super::{Filter, MagnetsUi, Tab};
use crate::theme;
use crate::widgets;

const PAD: f32 = 6.0;
const LABEL_H: f32 = 46.0;

impl MagnetsUi {
    /// The magnets that pass the filter and the search, in project order, with their numbers.
    pub fn visible(&mut self) -> Vec<(usize, u64)> {
        let q = self.search.trim().to_lowercase();
        let uids: Vec<(usize, u64)> = self.project.magnets.iter().enumerate().map(|(i, m)| (i + 1, m.uid)).collect();
        let mut out = Vec::with_capacity(uids.len());
        for (n, uid) in uids {
            let Some(m) = self.project.get(uid) else { continue };
            let pass = match self.filter {
                Filter::All => true,
                Filter::Needs => m.status == Status::NeedsEditing,
                Filter::Ready => m.status.done(),
                Filter::Unframed => self.frame_of(m).is_none(),
                Filter::Warnings => !self.warnings(uid).is_empty(),
            };
            let m = self.project.get(uid).unwrap();
            if pass && (!m.hidden || !q.is_empty()) && (q.is_empty() || m.name.to_lowercase().contains(&q) || m.caption.to_lowercase().contains(&q)) {
                out.push((n, uid));
            }
        }
        out
    }

    pub fn click_select(&mut self, uid: u64, mods: egui::Modifiers, order: &[u64]) {
        if mods.shift {
            if let (Some(a), Some(b)) = (self.anchor_pos(order), order.iter().position(|u| *u == uid)) {
                let (lo, hi) = (a.min(b), a.max(b));
                self.sel = order[lo..=hi].iter().copied().collect();
                self.cur = Some(uid);
                return;
            }
        }
        if mods.command {
            if !self.sel.remove(&uid) {
                self.sel.insert(uid);
            }
        } else {
            self.sel = std::iter::once(uid).collect();
        }
        self.cur = Some(uid);
        self.anchor = Some(uid);
    }

    fn anchor_pos(&self, order: &[u64]) -> Option<usize> {
        let a = self.anchor.or(self.cur)?;
        order.iter().position(|u| *u == a)
    }

    pub fn move_cur(&mut self, delta: isize, order: &[u64], extend: bool) {
        if order.is_empty() {
            return;
        }
        let at = self.cur.and_then(|c| order.iter().position(|u| *u == c)).unwrap_or(0) as isize;
        let to = (at + delta).clamp(0, order.len() as isize - 1) as usize;
        let uid = order[to];
        self.click_select(uid, egui::Modifiers { shift: extend, ..Default::default() }, order);
    }

    // ------------------------------------------------------------ commands on magnets

    pub fn set_status(&mut self, uids: &[u64], s: Status) {
        for u in uids {
            if let Some(m) = self.project.get_mut(*u) {
                m.status = s;
            }
        }
        self.changed("Change status");
    }

    pub fn remove_magnets(&mut self, uids: &[u64]) {
        let set: HashSet<u64> = uids.iter().copied().collect();
        self.project.magnets.retain(|m| !set.contains(&m.uid));
        self.sel.retain(|u| !set.contains(u));
        if self.cur.is_some_and(|c| set.contains(&c)) {
            self.cur = self.project.magnets.first().map(|m| m.uid);
        }
        self.changed("Remove magnets");
    }

    pub fn duplicate_magnets(&mut self, uids: &[u64]) {
        for u in uids {
            if let Some(i) = self.project.index(*u) {
                let mut m = self.project.magnets[i].clone();
                m.uid = self.project.next_uid.max(self.project.magnets.iter().map(|m| m.uid).max().unwrap_or(0) + 1);
                self.project.next_uid = m.uid + 1;
                self.project.magnets.insert(i + 1, m);
            }
        }
        self.changed("Duplicate magnets");
    }

    /// Frame `frame` (library id) on these magnets; `None` removes it.
    pub fn apply_frame(&mut self, uids: &[u64], frame: Option<u64>) {
        for u in uids {
            if let Some(m) = self.project.get_mut(*u) {
                m.frame = frame;
                m.detached = None;
            }
            self.touch(*u);
        }
        self.changed(if frame.is_some() { "Apply frame" } else { "Remove frame" });
    }

    pub fn replace_frame(&mut self, from: u64, to: Option<u64>) {
        let mut n = 0;
        for m in self.project.magnets.iter_mut().filter(|m| m.frame == Some(from) && m.detached.is_none()) {
            m.frame = to;
            n += 1;
        }
        if self.project.default_frame == Some(from) {
            self.project.default_frame = to;
        }
        self.touch_all();
        self.changed("Replace frame");
        self.status = format!("Replaced the frame on {n} magnets");
    }

    pub fn detach_frame(&mut self, uid: u64) {
        let Some(f) = self.project.get(uid).and_then(|m| self.frame_of(m)).cloned() else { return };
        if let Some(m) = self.project.get_mut(uid) {
            m.detached = Some(f);
        }
        self.changed("Detach frame");
    }

    pub fn fix(&mut self, uid: u64, fix: Fix) {
        match fix {
            Fix::FitFace => {
                let Some(m) = self.project.get(uid) else { return };
                let c = super::qc::auto_crop(self.analysis_of(m), &m.crop, self.area_of(m));
                if let Some(m) = self.project.get_mut(uid) {
                    m.crop = c;
                }
                self.touch(uid);
                self.changed("Fit face");
            }
            Fix::ApplyFrame => {
                let f = self.project.default_frame.or_else(|| self.lib.frames.first().map(|f| f.id));
                self.apply_frame(&[uid], f);
            }
        }
    }

    pub fn ignore_warning(&mut self, uid: u64, key: &'static str) {
        if let Some(m) = self.project.get_mut(uid) {
            m.ignored.push(key.into());
        }
        self.warn_cache.remove(&uid);
        self.touch(uid);
        self.changed("Ignore warning");
    }

    pub fn copy_look(&mut self) {
        if let Some(m) = self.cur.and_then(|c| self.project.get(c)) {
            self.clip = Some((m.frame, m.detached.clone(), m.settings.clone(), true));
            self.status = "Copied frame and settings (Ctrl+Shift+V pastes)".into();
        }
    }

    pub fn paste_look(&mut self) {
        let Some((f, d, s, _)) = self.clip.clone() else { return };
        for u in self.targets() {
            if let Some(m) = self.project.get_mut(u) {
                (m.frame, m.detached, m.settings) = (f, d.clone(), s.clone());
            }
            self.touch(u);
        }
        self.changed("Paste frame and settings");
    }

    // ------------------------------------------------------------ the tab

    pub fn grid_tab(&mut self, ctx: &egui::Context, root: &mut egui::Ui) {
        egui::Panel::right("magnets_inspector")
            .resizable(false)
            .exact_size(320.0)
            .frame(egui::Frame::new().fill(theme::panel()).inner_margin(egui::Margin { left: 14, right: 12, top: 8, bottom: 4 }))
            .show(root, |ui| egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| self.inspector(ui)));
        egui::CentralPanel::default().frame(egui::Frame::new().fill(theme::bg()).inner_margin(8.0)).show(root, |ui| {
            let order = self.visible();
            self.grid_controls(ui);
            ui.add_space(4.0);
            if self.project.magnets.is_empty() {
                self.empty_hint(ui);
                return;
            }
            self.grid_body(ctx, ui, &order);
        });
    }

    fn grid_controls(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            for (f, label) in Filter::ALL {
                if ui.add(egui::Button::selectable(self.filter == f, label)).clicked() {
                    self.filter = f;
                }
            }
            widgets::vline(ui);
            ui.add(egui::TextEdit::singleline(&mut self.search).hint_text("Search file name").desired_width(160.0));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let mut t = self.prefs.thumb;
                ui.add(egui::Slider::new(&mut t, 90.0..=320.0).show_value(false)).on_hover_text("Thumbnail size (Ctrl+wheel)");
                self.prefs.thumb = t;
                widgets::dim_text(ui, "Size");
            });
        });
    }

    fn empty_hint(&mut self, ui: &mut egui::Ui) {
        let r = ui.max_rect();
        let p = ui.painter();
        p.text(r.center() - vec2(0.0, 30.0), Align2::CENTER_CENTER, "No magnets yet", FontId::proportional(24.0), theme::text());
        p.text(r.center(), Align2::CENTER_CENTER, "Select photos in View and press Add Selected Photos, or drag photo files here.", FontId::proportional(14.0), theme::text_dim());
    }

    fn grid_body(&mut self, ctx: &egui::Context, ui: &mut egui::Ui, order: &[(usize, u64)]) {
        let d = ui.input(|i| i.zoom_delta());
        if d != 1.0 && ui.rect_contains_pointer(ui.max_rect()) {
            self.prefs.thumb = (self.prefs.thumb * d).clamp(90.0, 320.0);
        }
        let side = self.prefs.thumb;
        let (w, h) = self.project.settings.size();
        let aspect = (h / w).clamp(0.6, 1.8);
        let cell = vec2(side + 2.0 * PAD, side * aspect + 2.0 * PAD + LABEL_H);
        let spacing = ui.spacing().item_spacing;
        let cols = (((ui.available_width() + spacing.x) / (cell.x + spacing.x)).floor() as usize).max(1);
        let rows = order.len().div_ceil(cols);
        let uids: Vec<u64> = order.iter().map(|o| o.1).collect();
        let ppp = ctx.pixels_per_point();
        let mut shown: HashSet<u64> = HashSet::new();
        let mut rects: Vec<(u64, Rect)> = Vec::new();
        let mut clicked: Option<(u64, egui::Modifiers)> = None;
        let mut opened: Option<u64> = None;
        let mut dragging: Option<u64> = None;
        let mut released = false;
        let mut cmd: Option<(u64, Cmd)> = None;
        egui::ScrollArea::vertical().id_salt("magnets_grid").auto_shrink([false, false]).show_rows(ui, cell.y, rows, |ui, range| {
            for row in range {
                ui.horizontal(|ui| {
                    for col in 0..cols {
                        let Some(&(num, uid)) = order.get(row * cols + col) else { break };
                        shown.insert(uid);
                        let (rect, resp) = ui.allocate_exact_size(cell, Sense::click_and_drag());
                        self.tile(ui, rect, num, uid, ppp);
                        rects.push((uid, rect));
                        if resp.clicked() {
                            clicked = Some((uid, ui.input(|i| i.modifiers)));
                        }
                        if resp.double_clicked() {
                            opened = Some(uid);
                        }
                        if resp.dragged() {
                            dragging = Some(uid);
                        }
                        if resp.drag_stopped() {
                            released = true;
                        }
                        resp.context_menu(|ui| {
                            if !self.sel.contains(&uid) {
                                self.sel = std::iter::once(uid).collect();
                                self.cur = Some(uid);
                            }
                            if let Some(c) = self.tile_menu(ui) {
                                cmd = Some((uid, c));
                            }
                        });
                    }
                });
            }
        });
        // Drop a dragged magnet before the one under the pointer.
        if let (Some(from), Some(pos)) = (dragging, ui.input(|i| i.pointer.hover_pos())) {
            if let Some((to, r)) = rects.iter().find(|(_, r)| r.contains(pos)) {
                if *to != from {
                    let x = if pos.x < r.center().x { r.min.x } else { r.max.x };
                    ui.painter().line_segment([pos2(x, r.min.y + 4.0), pos2(x, r.max.y - 4.0)], Stroke::new(3.0, theme::ACCENT));
                }
            }
            ctx.set_cursor_icon(egui::CursorIcon::Grabbing);
        }
        if released {
            if let Some(pos) = ui.input(|i| i.pointer.interact_pos()) {
                if let Some((to, r)) = rects.iter().find(|(_, r)| r.contains(pos)).copied() {
                    let from = self.cur.filter(|c| self.sel.contains(c)).or(self.cur);
                    if let Some(from) = from {
                        self.reorder(from, to, pos.x >= r.center().x);
                    }
                }
            }
        }
        if let Some((uid, mods)) = clicked {
            self.click_select(uid, mods, &uids);
        }
        if let Some(u) = dragging {
            if !self.sel.contains(&u) {
                self.sel = std::iter::once(u).collect();
            }
            self.cur = Some(u);
        }
        if let Some(u) = opened {
            self.cur = Some(u);
            self.tab = Tab::Crop;
        }
        if let Some((_, c)) = cmd {
            self.run_cmd(c);
        }
        let dropped = self.engine.retain_grid(&shown);
        for s in dropped {
            self.requested.remove(&s);
        }
        self.grid_keys(ctx, &uids, cols);
    }

    fn reorder(&mut self, from: u64, to: u64, after: bool) {
        if from == to {
            return;
        }
        let moving: Vec<u64> = if self.sel.contains(&from) { self.project.magnets.iter().map(|m| m.uid).filter(|u| self.sel.contains(u)).collect() } else { vec![from] };
        if moving.contains(&to) {
            return;
        }
        let mut taken = Vec::new();
        for u in &moving {
            if let Some(i) = self.project.index(*u) {
                taken.push(self.project.magnets.remove(i));
            }
        }
        let at = self.project.index(to).map_or(self.project.magnets.len(), |i| i + usize::from(after));
        for (k, m) in taken.into_iter().enumerate() {
            self.project.magnets.insert((at + k).min(self.project.magnets.len()), m);
        }
        self.layout.sig = 0;
        self.changed("Reorder magnets");
    }

    fn tile(&mut self, ui: &mut egui::Ui, cell: Rect, num: usize, uid: u64, ppp: f32) {
        let selected = self.sel.contains(&uid);
        let p = ui.painter_at(cell);
        if selected {
            p.rect_filled(cell, 8.0, theme::ACCENT.gamma_multiply(if self.cur == Some(uid) { 0.35 } else { 0.22 }));
        }
        let Some(m) = self.project.get(uid) else { return };
        let (mw, mh) = self.project.settings_of(m).size();
        let name = m.name.clone();
        let (qty, status) = (m.qty, m.status);
        let area = Rect::from_min_max(cell.min + vec2(PAD, PAD), pos2(cell.max.x - PAD, cell.max.y - PAD - LABEL_H));
        let s = (area.width() / mw).min(area.height() / mh);
        let img = Rect::from_center_size(area.center(), vec2(mw * s, mh * s));
        let wpx = (img.width() * ppp).ceil() as u32;
        let warns = self.warnings(uid);
        match self.preview(uid, wpx.max(48), Prio::Grid) {
            Some(t) => {
                p.image(t.hs[0].id(), img, super::super::UV, Color32::WHITE);
            }
            None => {
                p.rect_filled(img, 4.0, theme::ui(Color32::from_rgb(52, 52, 55)));
                p.text(img.center(), Align2::CENTER_CENTER, if self.failed.contains(&uid) { "Missing" } else { "…" }, FontId::proportional(12.0), theme::text_dim());
            }
        }
        p.rect_stroke(img, 2.0, Stroke::new(1.0, Color32::from_black_alpha(60)), egui::StrokeKind::Outside);
        crate::app::pill(&p, img.min + vec2(5.0, 5.0), false, &format!("{num}"), Color32::from_black_alpha(160));
        if !warns.is_empty() {
            let worst = if warns.iter().any(|w| w.level == Level::Error) { theme::RED } else { Color32::from_rgb(220, 150, 20) };
            crate::app::pill(&p, pos2(img.max.x - 5.0, img.min.y + 5.0), true, &format!("! {}", warns.len()), worst);
        }
        if qty > 1 {
            crate::app::pill(&p, pos2(img.max.x - 5.0, img.max.y - 22.0), true, &format!("×{qty}"), Color32::from_black_alpha(170));
        }
        // File name and status under the picture.
        let y = cell.max.y - LABEL_H + 2.0;
        let g = p.layout_no_wrap(name, FontId::proportional(11.5), theme::text());
        let max_w = cell.width() - 2.0 * PAD;
        let shown = if g.size().x > max_w {
            let g2 = p.layout(g.text().to_string(), FontId::proportional(11.5), theme::text(), max_w);
            p.galley(pos2(cell.min.x + PAD, y), g2, theme::text());
            None
        } else {
            Some(g)
        };
        if let Some(g) = shown {
            p.galley(pos2(cell.min.x + PAD, y), g, theme::text());
        }
        let (label, col) = match status {
            Status::NeedsEditing => ("Needs editing", Color32::from_rgb(150, 120, 40)),
            Status::Ready => ("Ready", theme::GREEN),
            Status::Approved => ("Approved", theme::ACCENT),
        };
        crate::app::pill(&p, pos2(cell.min.x + PAD, y + 19.0), false, label, col);
    }

    fn grid_keys(&mut self, ctx: &egui::Context, uids: &[u64], cols: usize) {
        if ctx.egui_wants_keyboard_input() {
            return;
        }
        use egui::Key;
        let (dx, dy, shift, enter, del, all, copy, paste, ready) = ctx.input(|i| {
            let m = i.modifiers;
            let dx = i.key_pressed(Key::ArrowRight) as isize - i.key_pressed(Key::ArrowLeft) as isize;
            let dy = i.key_pressed(Key::ArrowDown) as isize - i.key_pressed(Key::ArrowUp) as isize;
            (
                dx,
                dy,
                m.shift,
                i.key_pressed(Key::Enter),
                i.key_pressed(Key::Delete) || i.key_pressed(Key::Backspace),
                m.command && i.key_pressed(Key::A),
                m.command && m.shift && i.key_pressed(Key::C),
                m.command && m.shift && i.key_pressed(Key::V),
                !m.command && i.key_pressed(Key::Space),
            )
        });
        if dx != 0 || dy != 0 {
            self.move_cur(dx + dy * cols as isize, uids, shift);
        }
        if all {
            self.sel = uids.iter().copied().collect();
        }
        if enter && self.cur.is_some() {
            self.tab = Tab::Crop;
        }
        if del {
            let t = self.targets();
            self.remove_magnets(&t);
        }
        if copy {
            self.copy_look();
        }
        if paste {
            self.paste_look();
        }
        if ready {
            let t = self.targets();
            let done = t.iter().all(|u| self.project.get(*u).is_some_and(|m| m.status.done()));
            self.set_status(&t, if done { Status::NeedsEditing } else { Status::Ready });
        }
    }

    fn tile_menu(&mut self, ui: &mut egui::Ui) -> Option<Cmd> {
        let mut c = None;
        if ui.button("Crop…").clicked() {
            c = Some(Cmd::Crop);
        }
        ui.menu_button("Status", |ui| {
            for s in [Status::Ready, Status::Approved, Status::NeedsEditing] {
                if ui.button(s.label()).clicked() {
                    c = Some(Cmd::Status(s));
                    ui.close();
                }
            }
        });
        ui.menu_button("Apply Frame", |ui| {
            if ui.button("No frame").clicked() {
                c = Some(Cmd::Frame(None));
                ui.close();
            }
            for f in &self.lib.frames {
                if ui.button(&f.name).clicked() {
                    c = Some(Cmd::Frame(Some(f.id)));
                    ui.close();
                }
            }
        });
        if ui.add(egui::Button::new("Copy Frame and Settings").shortcut_text("Ctrl+Shift+C")).clicked() {
            c = Some(Cmd::Copy);
        }
        if ui.add_enabled(self.clip.is_some(), egui::Button::new("Paste").shortcut_text("Ctrl+Shift+V")).clicked() {
            c = Some(Cmd::Paste);
        }
        if ui.button("Duplicate").clicked() {
            c = Some(Cmd::Duplicate);
        }
        if ui.button("Show Photo in Explorer").clicked() {
            c = Some(Cmd::Reveal);
        }
        ui.separator();
        if ui.add(egui::Button::new("Remove from Project").shortcut_text("Delete")).clicked() {
            c = Some(Cmd::Remove);
        }
        if c.is_some() {
            ui.close();
        }
        c
    }

    fn run_cmd(&mut self, c: Cmd) {
        let t = self.targets();
        match c {
            Cmd::Crop => self.tab = Tab::Crop,
            Cmd::Status(s) => self.set_status(&t, s),
            Cmd::Frame(f) => self.apply_frame(&t, f),
            Cmd::Copy => self.copy_look(),
            Cmd::Paste => self.paste_look(),
            Cmd::Duplicate => self.duplicate_magnets(&t),
            Cmd::Remove => self.remove_magnets(&t),
            Cmd::Reveal => {
                if let Some(m) = self.cur.and_then(|u| self.project.get(u)) {
                    let _ = std::process::Command::new("explorer").arg(format!("/select,{}", m.path)).spawn();
                }
            }
        }
    }

    // ------------------------------------------------------------ the panel

    fn inspector(&mut self, ui: &mut egui::Ui) {
        let t = self.targets();
        ui.add_space(4.0);
        match t.len() {
            0 => widgets::dim_text(ui, "Select a magnet"),
            1 => {
                let name = self.project.get(t[0]).map(|m| m.name.clone()).unwrap_or_default();
                ui.label(RichText::new(name).size(15.0).strong().color(theme::text()));
            }
            n => {
                ui.label(RichText::new(format!("{n} magnets selected")).size(15.0).strong().color(theme::text()));
            }
        }
        if !t.is_empty() {
            self.magnet_section(ui, &t);
        }
        ui.add_space(10.0);
        if widgets::section_with(ui, "Project", true, |_| {}) {
            self.project_section(ui);
        }
    }

    fn magnet_section(&mut self, ui: &mut egui::Ui, t: &[u64]) {
        let first = t[0];
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            let cur = self.project.get(first).map(|m| m.status).unwrap_or_default();
            for s in [Status::NeedsEditing, Status::Ready, Status::Approved] {
                let label = match s {
                    Status::NeedsEditing => "To do",
                    Status::Ready => "Ready",
                    Status::Approved => "Approved",
                };
                if ui.add(egui::Button::selectable(cur == s, label)).on_hover_text("Space toggles Ready").clicked() {
                    self.set_status(t, s);
                }
            }
        });
        ui.horizontal(|ui| {
            ui.label("Copies");
            let mut q = self.project.get(first).map(|m| m.qty).unwrap_or(1);
            if ui.add(egui::DragValue::new(&mut q).range(1..=999)).changed() {
                for u in t {
                    if let Some(m) = self.project.get_mut(*u) {
                        m.qty = q;
                    }
                }
                self.layout.sig = 0;
                self.changed("Change copies");
            }
        });
        if t.len() == 1 {
            ui.horizontal(|ui| {
                ui.label("Text").on_hover_text("Fills {name} in the frame; empty uses the file name");
                let mut cap = self.project.get(first).map(|m| m.caption.clone()).unwrap_or_default();
                if ui.add(egui::TextEdit::singleline(&mut cap).hint_text("{name}").desired_width(210.0)).changed() {
                    if let Some(m) = self.project.get_mut(first) {
                        m.caption = cap;
                    }
                    self.touch(first);
                    self.changed("Edit text");
                }
            });
        }
        // Frame.
        ui.add_space(6.0);
        widgets::dim_text(ui, "Frame");
        let cur_frame = self.project.get(first).and_then(|m| m.frame);
        let detached = self.project.get(first).is_some_and(|m| m.detached.is_some());
        let cur_name = match self.project.get(first).and_then(|m| self.frame_of(m)) {
            Some(f) if detached => format!("{} (detached)", f.name),
            Some(f) => f.name.clone(),
            None => "No frame".into(),
        };
        let mut pick: Option<Option<u64>> = None;
        egui::ComboBox::from_id_salt("mag_frame_pick").width(250.0).selected_text(cur_name).show_ui(ui, |ui| {
            if ui.selectable_label(cur_frame.is_none() && !detached, "No frame").clicked() {
                pick = Some(None);
            }
            for f in &self.lib.frames {
                if ui.selectable_label(cur_frame == Some(f.id) && !detached, &f.name).clicked() {
                    pick = Some(Some(f.id));
                }
            }
        });
        if let Some(p) = pick {
            self.apply_frame(t, p);
        }
        ui.horizontal_wrapped(|ui| {
            if ui.add_enabled(cur_frame.is_some() && !detached && t.len() == 1, egui::Button::new("Detach")).on_hover_text("Make a private copy: later changes to the library frame no longer reach this magnet").clicked() {
                self.detach_frame(first);
            }
            if ui.add_enabled(cur_frame.is_some() || detached, egui::Button::new("Edit Frame")).on_hover_text("Open the frame in the Frames tab").clicked() {
                if let Some(id) = cur_frame {
                    self.frame.open(id);
                    self.tab = Tab::Frames;
                }
            }
        });
        ui.menu_button("Apply this frame to…", |ui| {
            let f = self.project.get(first).and_then(|m| m.frame);
            let all: Vec<u64> = self.project.magnets.iter().map(|m| m.uid).collect();
            let unframed: Vec<u64> = self.project.magnets.iter().filter(|m| self.frame_of(m).is_none()).map(|m| m.uid).collect();
            let others: Vec<u64> = all.iter().copied().filter(|u| !t.contains(u)).collect();
            for (label, list) in [("All magnets", all), ("Only unframed magnets", unframed), ("All except the selection", others)] {
                if ui.button(label).clicked() {
                    self.apply_frame(&list, f);
                    ui.close();
                }
            }
        });
        if let Some(from) = cur_frame {
            ui.menu_button("Replace this frame everywhere with…", |ui| {
                let list: Vec<(u64, String)> = self.lib.frames.iter().filter(|f| f.id != from).map(|f| (f.id, f.name.clone())).collect();
                for (id, name) in list {
                    if ui.button(name).clicked() {
                        self.replace_frame(from, Some(id));
                        ui.close();
                    }
                }
            });
        }
        // Own size.
        ui.add_space(6.0);
        let own = self.project.get(first).is_some_and(|m| m.settings.is_some());
        let mut own_now = own;
        if ui.checkbox(&mut own_now, "Own size and settings").on_hover_text("Instead of the project's size").changed() {
            for u in t {
                let proj = self.project.settings.clone();
                if let Some(m) = self.project.get_mut(*u) {
                    m.settings = own_now.then(|| proj.clone());
                }
                self.touch(*u);
            }
            self.layout.sig = 0;
            self.changed("Own size");
        }
        if own_now {
            let mut s = self.project.get(first).and_then(|m| m.settings.clone()).unwrap_or_default();
            if self.settings_ui(ui, &mut s) {
                for u in t {
                    if let Some(m) = self.project.get_mut(*u) {
                        m.settings = Some(s.clone());
                    }
                    self.touch(*u);
                }
                self.layout.sig = 0;
                self.changed("Change size");
            }
        }
        // Warnings.
        if t.len() == 1 {
            self.warnings_ui(ui, first);
        }
    }

    pub fn warnings_ui(&mut self, ui: &mut egui::Ui, uid: u64) {
        let warns = self.warnings(uid);
        ui.add_space(8.0);
        if warns.is_empty() {
            if self.analysis_of_uid(uid) {
                widgets::dim_text(ui, "No problems found");
            } else {
                widgets::dim_text(ui, "Checking the photo…");
            }
            return;
        }
        widgets::dim_text(ui, "Quality check");
        for w in warns {
            ui.horizontal_wrapped(|ui| {
                let col = if w.level == Level::Error { theme::RED } else { Color32::from_rgb(220, 150, 20) };
                ui.label(RichText::new("●").color(col));
                ui.label(&w.text);
            });
            ui.horizontal(|ui| {
                if let Some(f) = w.fix {
                    let label = match f {
                        Fix::FitFace => "Fit face",
                        Fix::ApplyFrame => "Apply frame",
                    };
                    if ui.small_button(label).clicked() {
                        self.fix(uid, f);
                    }
                }
                if ui.small_button("Ignore").clicked() {
                    self.ignore_warning(uid, w.key);
                }
            });
        }
    }

    fn analysis_of_uid(&self, uid: u64) -> bool {
        self.project.get(uid).is_some_and(|m| self.analysis_of(m).is_some())
    }

    fn project_section(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.label("Event");
            let mut e = self.project.event.clone();
            if ui.add(egui::TextEdit::singleline(&mut e).hint_text("{event}").desired_width(210.0)).changed() {
                self.project.event = e;
                self.touch_all();
                self.changed("Edit event");
            }
        });
        ui.horizontal(|ui| {
            ui.label("Date");
            let mut d = self.project.date.clone();
            if ui.add(egui::TextEdit::singleline(&mut d).hint_text("{date}").desired_width(110.0)).changed() {
                self.project.date = d;
                self.touch_all();
                self.changed("Edit date");
            }
        });
        ui.horizontal(|ui| {
            ui.label("New magnets get");
            let cur = self.project.default_frame.and_then(|id| self.lib.get(id)).map(|f| f.name.clone()).unwrap_or_else(|| "No frame".into());
            let mut pick: Option<Option<u64>> = None;
            egui::ComboBox::from_id_salt("mag_default_frame").width(130.0).selected_text(cur).show_ui(ui, |ui| {
                if ui.selectable_label(self.project.default_frame.is_none(), "No frame").clicked() {
                    pick = Some(None);
                }
                for f in &self.lib.frames {
                    if ui.selectable_label(self.project.default_frame == Some(f.id), &f.name).clicked() {
                        pick = Some(Some(f.id));
                    }
                }
            });
            if let Some(p) = pick {
                self.project.default_frame = p;
                self.changed("Default frame");
            }
        });
        ui.add_space(4.0);
        widgets::dim_text(ui, "Size of all magnets");
        let mut s: Settings = self.project.settings.clone();
        if self.settings_ui(ui, &mut s) {
            self.project.settings = s;
            self.touch_all();
            self.layout.sig = 0;
            self.changed("Change project size");
        }
    }
}

#[derive(Clone, Copy)]
enum Cmd {
    Crop,
    Status(Status),
    Frame(Option<u64>),
    Copy,
    Paste,
    Duplicate,
    Remove,
    Reveal,
}
