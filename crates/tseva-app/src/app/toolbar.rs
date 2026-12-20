//! The header (folder, Library/Edit switch, culling and filters) and the bottom toolbar
//! (view, undo, flags, stars, labels, zoom, photo info). Every keyboard action has a control.

use eframe::egui::{self, vec2, Align2, Color32, FontId, Rect, RichText, Sense, Stroke};
use tseva_catalog::{ColorLabel, Flag};

use super::{fmt_shutter, label_color, stars, Action, FlagFilter, TsevaApp, View, ZoomRequest};
use crate::theme;
use crate::widgets::{self, icon_button, Icon};

const STAR_ON: Color32 = Color32::from_rgb(255, 204, 0);

impl TsevaApp {
    pub(super) fn header(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        let full = ui.available_rect_before_wrap();
        let mut actions = Vec::new();

        // Centre: Import | View | Edit.
        let centre = Rect::from_center_size(full.center(), vec2(310.0, 30.0));
        let mut mode = match self.view {
            View::Import => 0,
            View::Develop => 2,
            View::Magnets => 3,
            _ => 1,
        };
        let was = mode;
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(centre).layout(egui::Layout::left_to_right(egui::Align::Center)));
        let tabs: &[&str] = if self.ext.magnets { &["Import", "View", "Edit", "Magnets"] } else { &["Import", "View", "Edit"] };
        widgets::segmented(&mut child, &mut mode, tabs);
        super::help::anchor(ctx, "modes", child.min_rect());
        self.video_edit_tab_hint(&child, child.min_rect());
        if mode != was {
            match mode {
                0 => actions.push(Action::Import),
                1 => actions.push(Action::Library),
                3 => actions.push(Action::Magnets),
                _ if !self.visible.is_empty() => actions.push(Action::Develop),
                _ => {}
            }
        }

        ui.horizontal(|ui| {
            ui.set_min_height(34.0);
            // Left: where you are (quiet). Right: what you can do (buttons).
            let actions_style = ui.style().clone();
            theme::quiet_buttons(ui);
            self.catalog_menu(ctx, ui);
            self.help_button(ui);
            if matches!(self.view, View::Import | View::Magnets) {
                return;
            }
            widgets::vline(ui);
            if self.view != View::Develop && icon_button(ui, Icon::Folder, "Folders panel (F7)", self.lib.show_folders, None).clicked() {
                actions.push(Action::Lib(super::organize::LibAction::FoldersPanel));
            }
            // People (O) and Visual Search (Ctrl+F) live in the Library menu: the header stays uncluttered.
            if let Some(name) = self.shown_name() {
                let count = if self.visible.len() == self.records.len() {
                    format!("{} photos", self.records.len())
                } else {
                    format!("{} of {}", self.visible.len(), self.records.len())
                };
                // The cached folder list: no catalog query per frame.
                let folders: Vec<(std::path::PathBuf, usize)> = self.lib.folders.iter().map(|f| (f.path.clone(), f.count)).collect();
                let mut open = None;
                let mut reopen = false;
                let mut show = None;
                let tip = match (self.shown, &self.folder) {
                    (Some(_), _) => "A collection: pick a folder or another collection here".to_string(),
                    (None, Some(f)) => f.to_string_lossy().into_owned(),
                    _ => String::new(),
                };
                ui.menu_button(RichText::new(format!("{name}  ▾")).font(theme::semibold(14.0)).color(theme::text()), |ui| {
                    ui.set_min_width(250.0);
                    widgets::dim_text(ui, "Folders");
                    for (p, n) in &folders {
                        let label = p.file_name().map(|x| x.to_string_lossy().into_owned()).unwrap_or_default();
                        let here = self.shown.is_none() && Some(p) == self.folder.as_ref();
                        if ui.add(egui::Button::selectable(here, label).shortcut_text(n.to_string())).on_hover_text(p.to_string_lossy()).clicked() {
                            open = Some(p.clone());
                            ui.close();
                        }
                    }
                    let mut sub = self.catalog.include_subfolders();
                    if ui.checkbox(&mut sub, "Include Subfolders").on_hover_text("A folder also shows the photos in its subfolders").changed() {
                        let _ = self.catalog.set_include_subfolders(sub);
                        reopen = true;
                    }
                    ui.separator();
                    if let Some(s) = self.collections_menu(ui) {
                        show = Some(s);
                    }
                    ui.separator();
                    if ui.button("Add a Folder…").clicked() {
                        actions.push(Action::OpenFolder);
                        ui.close();
                    }
                    if ui.button("Import Photos…").clicked() {
                        actions.push(Action::Import);
                        ui.close();
                    }
                })
                .response
                .on_hover_text(tip);
                widgets::dim_text(ui, count);
                if reopen && open.is_none() && self.shown.is_none() {
                    if let Some(f) = self.folder.clone() {
                        self.open_folder(ctx, f);
                    }
                }
                if let Some(p) = open {
                    if Some(&p) != self.folder.as_ref() || self.shown.is_some() {
                        self.open_folder(ctx, p);
                    }
                }
                if let Some(s) = show {
                    self.show_collection(ctx, s);
                }
                if self.view != View::Develop {
                    widgets::vline(ui);
                    actions.extend(self.library_menu(ui));
                    actions.extend(self.merge_menu(ui));
                }
            } else if ui.button("Add a Folder…").on_hover_text("Ctrl+O").clicked() {
                actions.push(Action::OpenFolder);
            }

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.set_style(actions_style.clone());
                let busy = self.export.is_some() || self.selected.is_none();
                // Export, with the quick re-export in its menu.
                let export = ui.add_enabled_ui(!busy, |ui| {
                    ui.menu_button("Export  ▾", |ui| {
                        if ui.button("Export…").on_hover_text("Ctrl+Shift+E").clicked() {
                            actions.push(Action::Export);
                            ui.close();
                        }
                        let tip = format!("Ctrl+Alt+Shift+E: {}", self.previous_export_summary());
                        if ui.button("Export with Previous").on_hover_text(tip).clicked() {
                            actions.push(Action::ExportPrevious);
                            ui.close();
                        }
                    });
                });
                super::help::anchor(ctx, "export", export.response.rect);
                let n = self.selection().len();
                if n > 1
                    && ui
                        .button(format!("Sync {n}…"))
                        .on_hover_text("Copy settings from the active photo to the other selected ones (Ctrl+Shift+S)")
                        .clicked()
                {
                    actions.push(Action::Sync);
                }
                if self.view == View::Develop {
                    return;
                }
                ui.add_space(6.0);
                // The quick filter menu: flags, rating, saved presets; the rest is in the filter bar.
                let before = self.filter.clone();
                let on = self.filter.is_active();
                let label = if on { "Filter  ●" } else { "Filter  ▾" };
                let presets = self.lib.presets.clone();
                ui.menu_button(RichText::new(label).color(if on { theme::ACCENT } else { theme::text() }), |ui| {
                    ui.set_min_width(190.0);
                    widgets::dim_text(ui, "Flags");
                    for f in [FlagFilter::All, FlagFilter::HideRejected, FlagFilter::Picks, FlagFilter::Unflagged, FlagFilter::Rejected] {
                        ui.selectable_value(&mut self.filter.flag, f, f.label());
                    }
                    ui.separator();
                    widgets::dim_text(ui, "Rating");
                    ui.selectable_value(&mut self.filter.min_rating, 0, "Any Rating");
                    for n in 1..=5 {
                        ui.selectable_value(&mut self.filter.min_rating, n, format!("{} and up", stars(n)));
                    }
                    if !presets.is_empty() {
                        ui.separator();
                        widgets::dim_text(ui, "Presets");
                        for (name, text) in &presets {
                            let f = super::library::LibraryFilter::from_text(text);
                            if ui.add(egui::Button::selectable(self.filter == f, name.as_str())).on_hover_text(f.summary()).clicked() {
                                self.filter = f;
                                ui.close();
                            }
                        }
                    }
                    ui.separator();
                    let bar = if self.show_filter_bar { "Hide Filter Bar" } else { "Text, Labels, Camera, Lens…" };
                    if ui.add(egui::Button::new(bar).shortcut_text("\\")).clicked() {
                        actions.push(Action::FilterBar);
                        ui.close();
                    }
                    if on && ui.button("Show All Photos").clicked() {
                        self.filter = Default::default();
                        ui.close();
                    }
                });
                if before != self.filter {
                    self.filter_changed();
                }
                if ui
                    .add_enabled(!self.groups.is_empty(), egui::Button::new("Best Only").selected(self.best_only))
                    .on_hover_text("Show only the photos marked Best: the best frame of each burst (Shift+B)")
                    .on_disabled_hover_text("Press Choose Best Photos first")
                    .clicked()
                {
                    actions.push(Action::ToggleBestOnly);
                }
                if let Some(job) = &self.analyzer {
                    widgets::dim_text(ui, format!("Choosing… {}/{}", job.done, job.total));
                    ui.spinner();
                } else if self.folder.is_some() {
                    let b = ui
                        .add(egui::Button::new(RichText::new("Choose Best Photos").color(Color32::WHITE)).fill(theme::ACCENT))
                        .on_hover_text("Find bursts and pick the best frame of each: sharpness, eyes open, smiles, exposure (C)");
                    super::help::anchor(ctx, "cull", b.rect);
                    if b.clicked() {
                        actions.push(Action::Cull);
                    }
                }
            });
        });

        for a in actions {
            self.apply(ctx, a);
        }
    }

    pub(super) fn toolbar(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        let sel = match self.cmp_target() {
            Some(id) => self.cmp_record(id).cloned(),
            None => self.selected_pos().and_then(|p| self.record_at(p)).cloned(),
        };
        let has_sel = sel.is_some();
        let (rating, flag, label) = sel.as_ref().map(|r| (r.rating, r.flag, r.color_label)).unwrap_or((0, Flag::None, ColorLabel::None));
        let mut actions = Vec::new();

        let row = ui.horizontal(|ui| {
            ui.set_min_height(32.0);
            ui.spacing_mut().item_spacing.x = 2.0;

            if self.view == View::Develop {
                let before = self.dev.as_ref().is_some_and(|d| d.before);
                if icon_button(ui, Icon::Compare, "Before / after (\\)", before, None).clicked() {
                    actions.push(Action::BeforeAfter);
                }
                let split = self.dev.as_ref().is_some_and(|d| d.split.pos.is_some());
                if icon_button(ui, Icon::Split, "Before / after split: drag the line across the photo (Y; Alt+Y top / bottom)", split, None).clicked() {
                    actions.push(Action::SplitView);
                }
                let clip = self.dev.as_ref().is_some_and(|d| d.clipping);
                if icon_button(ui, Icon::Clipping, "Clipping: blown highlights red, black shadows blue (J)", clip, None).clicked() {
                    actions.push(Action::Clipping);
                }
            } else {
                if icon_button(ui, Icon::Grid, "Grid (G)", self.view == View::Grid, None).clicked() {
                    actions.push(Action::Grid);
                }
                if icon_button(ui, Icon::Single, "Single photo (E)", self.view == View::Loupe, None).clicked() {
                    actions.push(Action::Loupe);
                }
                if icon_button(ui, Icon::Side, "Compare two photos side by side (Shift+C)", self.view == View::Compare, None).clicked() {
                    actions.push(if self.view == View::Compare { Action::Grid } else { Action::Compare });
                }
                if icon_button(ui, Icon::Survey, "Survey: all selected photos together (N)", self.view == View::Survey, None).clicked() {
                    actions.push(if self.view == View::Survey { Action::Grid } else { Action::Survey });
                }
            }
            widgets::vline(ui);

            let dev = if self.view == View::Develop { self.dev.as_ref() } else { None };
            let can_undo = dev.is_some_and(|d| d.can_undo()) || self.history.can_undo();
            let can_redo = dev.is_some_and(|d| d.can_redo()) || self.history.can_redo();
            let undo_tip = self.history.next_undo_label().map(|l| format!("Undo {l} (Ctrl+Z)")).unwrap_or_else(|| "Undo (Ctrl+Z)".into());
            let redo_tip = self.history.next_redo_label().map(|l| format!("Redo {l} (Ctrl+Y)")).unwrap_or_else(|| "Redo (Ctrl+Y)".into());
            if ui.add_enabled_ui(can_undo, |ui| icon_button(ui, Icon::Undo, &undo_tip, false, None)).inner.clicked() {
                actions.push(Action::Undo);
            }
            if ui.add_enabled_ui(can_redo, |ui| icon_button(ui, Icon::Redo, &redo_tip, false, None)).inner.clicked() {
                actions.push(Action::Redo);
            }
            widgets::vline(ui);

            ui.add_enabled_ui(has_sel, |ui| {
                let pick = flag == Flag::Pick;
                if icon_button(ui, Icon::Flag, "Pick (P)", pick, Some(if pick { theme::text() } else { theme::text_dim() })).clicked() {
                    actions.push(Action::SetFlag(if pick { Flag::None } else { Flag::Pick }));
                }
                let rej = flag == Flag::Rejected;
                if icon_button(ui, Icon::FlagReject, "Reject (X)", rej, Some(if rej { theme::RED } else { theme::text_dim() })).clicked() {
                    actions.push(Action::SetFlag(if rej { Flag::None } else { Flag::Rejected }));
                }
                widgets::vline(ui);

                // Stars: click to rate, click the current rating to clear.
                for n in 1..=5u8 {
                    let (r, resp) = ui.allocate_exact_size(vec2(20.0, 26.0), Sense::click());
                    let on = n <= rating;
                    let col = if on { STAR_ON } else if resp.hovered() { theme::text() } else { theme::ui(Color32::from_rgb(90, 90, 95)) };
                    ui.painter().text(r.center(), Align2::CENTER_CENTER, if on { "★" } else { "☆" }, FontId::proportional(16.0), col);
                    if resp.on_hover_text(format!("{n} star{} ({n})", if n > 1 { "s" } else { "" })).clicked() {
                        actions.push(Action::Rate(if rating == n { 0 } else { n }));
                    }
                }
                widgets::vline(ui);

                for (l, key) in [(ColorLabel::Red, 6), (ColorLabel::Yellow, 7), (ColorLabel::Green, 8), (ColorLabel::Blue, 9)] {
                    let (r, resp) = ui.allocate_exact_size(vec2(22.0, 26.0), Sense::click());
                    let c = label_color(l).unwrap_or(Color32::GRAY);
                    let p = ui.painter();
                    p.circle_filled(r.center(), if resp.hovered() { 7.0 } else { 6.0 }, c);
                    if label == l {
                        p.circle_stroke(r.center(), 9.0, Stroke::new(1.5, theme::text()));
                    }
                    if resp.on_hover_text(format!("{l:?} label ({key})")).clicked() {
                        actions.push(Action::Color(l));
                    }
                }
            });

            let in_burst = self.selected.and_then(|id| self.verdicts.get(&id)).is_some_and(|(_, n)| *n > 1);
            if in_burst && self.view != View::Develop {
                widgets::vline(ui);
                if ui.button("Accept Suggestion").on_hover_text("For this burst: best becomes Pick, the rest Rejected (A)").clicked() {
                    actions.push(Action::AcceptSuggestion);
                }
            }

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                if ui.add(egui::Button::new(RichText::new("Buy me a coffee").size(11.5).color(theme::text_dim())).frame(false)).on_hover_text("TSEVA is free. If it helps you, you can support it here (opens your browser)").clicked() {
                    super::open_coffee_page();
                }
                widgets::vline(ui);
                match self.view {
                    View::Grid => {
                        ui.spacing_mut().slider_width = 110.0;
                        ui.add(egui::Slider::new(&mut self.thumb_size, 100.0..=400.0).show_value(false)).on_hover_text("Thumbnail size (Ctrl + wheel)");
                    }
                    View::Loupe | View::Develop | View::Compare | View::Survey => {
                        if self.view != View::Develop && icon_button(ui, Icon::Focus, "Show focus point (Shift+F)", self.focus.on, None).clicked() {
                            actions.push(Action::ToggleFocus);
                        }
                        if icon_button(ui, Icon::Plus, "Zoom in (Ctrl +)", false, None).clicked() {
                            actions.push(Action::Zoom(ZoomRequest::By(1.25)));
                        }
                        if icon_button(ui, Icon::Minus, "Zoom out (Ctrl −)", false, None).clicked() {
                            actions.push(Action::Zoom(ZoomRequest::By(0.8)));
                        }
                        if ui.add(egui::Button::new(RichText::new("1:1").size(12.0)).frame(false)).on_hover_text("Actual pixels (Z)").clicked() {
                            actions.push(Action::Zoom(ZoomRequest::To(1.0)));
                        }
                        if icon_button(ui, Icon::Fit, "Fit (Ctrl+0)", !self.zoomed && !self.in_compare_views(), None).clicked() {
                            actions.push(Action::Zoom(ZoomRequest::Fit));
                        }
                    }
                    _ => {}
                }
                ui.add_space(8.0);
                let recent = self.status_at.is_some_and(|t| t.elapsed().as_secs_f32() < 6.0) && !self.status.is_empty();
                if recent {
                    widgets::dim_text(ui, self.status.clone());
                } else if let Some(job) = &self.import {
                    let (d, t) = (job.done.load(std::sync::atomic::Ordering::Relaxed), job.total.load(std::sync::atomic::Ordering::Relaxed));
                    widgets::dim_text(ui, format!("Reading {d}/{t}"));
                    ui.spinner();
                } else if let Some(r) = &sel {
                    let info = format!("{}   ISO {}   {}   f/{:.1}   {:.0} mm", r.camera, r.iso, fmt_shutter(r.shutter), r.aperture, r.focal_len);
                    widgets::dim_text(ui, info);
                    ui.label(RichText::new(&r.file_name).size(12.0).color(theme::text()));
                }
                if self.view != View::Develop {
                    ui.add_space(6.0);
                    ui.checkbox(&mut self.auto_advance, RichText::new("Auto-advance").size(12.0).color(theme::text_dim()))
                        .on_hover_text("Move to the next photo after rating or flagging");
                }
            });
        });
        super::help::anchor(ctx, "toolbar", row.response.rect);

        for a in actions {
            self.apply(ctx, a);
        }
    }

    /// Thumbnails along the bottom in the single-photo and Edit views.
    pub(super) fn filmstrip(&mut self, ui: &mut egui::Ui) {
        let h = (ui.available_height() - 10.0).max(40.0);
        let w = h * 1.5;
        let pitch = w + 4.0;
        let n = self.visible.len();
        let mut area = egui::ScrollArea::horizontal()
            .id_salt("filmstrip")
            .auto_shrink([false, false])
            .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden);
        // We own the scroll position: centre on a newly selected photo, wheel scrolls sideways.
        let max_off = (n as f32 * pitch - ui.available_width()).max(0.0);
        if self.film_centered != self.selected {
            if let Some(p) = self.selected_pos() {
                self.film_offset = p as f32 * pitch - ui.available_width() / 2.0 + w / 2.0;
            }
            self.film_centered = self.selected;
        }
        if ui.rect_contains_pointer(ui.max_rect()) {
            let d = ui.input(|i| i.smooth_scroll_delta);
            self.film_offset -= d.y + d.x;
        }
        self.film_offset = self.film_offset.clamp(0.0, max_off);
        area = area.horizontal_scroll_offset(self.film_offset);
        let mut clicked = None;
        let mut film_action: Option<(i64, super::photo_menu::PhotoCmd)> = None;
        let mut shown = 0..0;
        let out = area.show_viewport(ui, |ui, vp| {
            ui.set_width(n as f32 * pitch);
            ui.set_height(h);
            let origin = ui.max_rect().min;
            let first = (vp.min.x / pitch).floor().max(0.0) as usize;
            let last = ((vp.max.x / pitch).ceil() as usize + 1).min(n);
            shown = first..last;
            for pos in first..last {
                let rect = Rect::from_min_size(origin + vec2(pos as f32 * pitch, 5.0), vec2(w, h));
                let resp = ui.interact(rect, ui.scope_id().with(("film", pos)), Sense::click());
                let r = &self.records[self.visible[pos]];
                let p = ui.painter();
                let sel = self.selected == Some(r.id);
                if let Some(t) = self.edited_thumbs.get(&r.id).or_else(|| self.thumbs.get(&r.id)) {
                    let img = super::fit(t.resolution_vec2(), rect.shrink(2.0));
                    let tint = if r.flag == Flag::Rejected {
                        Color32::from_gray(80)
                    } else if sel || resp.hovered() {
                        Color32::WHITE
                    } else {
                        Color32::from_gray(190)
                    };
                    p.image(t.id(), img, super::UV, tint);
                    if sel {
                        p.rect_stroke(img.expand(1.5), 3.0, Stroke::new(2.0, theme::ACCENT), egui::StrokeKind::Outside);
                    }
                } else {
                    p.rect_filled(rect.shrink(6.0), 3.0, theme::ui(Color32::from_rgb(44, 44, 47)));
                }
                if resp.clicked() {
                    clicked = Some((pos, ui.input(|i| i.modifiers)));
                }
                let id = r.id;
                resp.context_menu(|ui| {
                    if let Some(c) = self.photo_menu(ui, id) {
                        film_action = Some((id, c));
                    }
                });
                if !sel && self.also.contains(&r.id) {
                    p.rect_stroke(rect.shrink(2.0).expand(1.0), 3.0, Stroke::new(1.5, theme::ACCENT.gamma_multiply(0.6)), egui::StrokeKind::Outside);
                }
            }
        });
        self.film_offset = out.state.clamped_offset().x;
        if let Some((id, c)) = film_action {
            let ctx = ui.ctx().clone();
            self.run_photo_cmd(&ctx, id, c);
        }
        if let Some((p, mods)) = clicked {
            self.click_pos(p, mods);
            self.film_centered = self.selected;
        }
        self.request_thumbs(shown);
    }
}
