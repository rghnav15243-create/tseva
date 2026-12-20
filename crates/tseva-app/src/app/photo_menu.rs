//! The right-click menu on photos (grid, single photo, filmstrip) and Show Focus Point.

use super::*;
use tseva_raw::FocusArea;
use std::sync::mpsc::Sender;
use eframe::egui::Stroke;

#[derive(Clone, Debug, PartialEq)]
pub(super) enum PhotoCmd {
    Edit,
    Compare,
    Survey,
    Rate(u8),
    Flag(Flag),
    Label(ColorLabel),
    VirtualCopy,
    RemoveCopy,
    CopySettings,
    PasteSettings,
    Preset(String),
    Reset,
    Reference,
    Explorer,
    Export,
    RemoveFromCatalog,
    RestoreFromBackup,
    Focus,
    AddToCollection(i64),
    NewCollection,
    RemoveFromShown,
    Quick,
    Keywords,
    Stack,
    Unstack,
    ToggleStack,
    SaveXmp,
    ReadXmp,
    KeywordSlot(u8),
    CaptureTime,
    FindSimilar,
    Merge(super::merge::MergeKind),
}

/// Focus points: read in the background, kept per photo.
#[derive(Default)]
pub(super) struct FocusCache {
    pub on: bool,
    areas: HashMap<i64, Vec<FocusArea>>,
    asked: HashSet<i64>,
    rx: Option<(Receiver<(i64, Vec<FocusArea>)>, Sender<(i64, Vec<FocusArea>)>)>,
}

impl TsevaApp {
    /// The menu itself; returns what was chosen. `id` is the photo right-clicked.
    pub(super) fn photo_menu(&self, ui: &mut egui::Ui, id: i64) -> Option<PhotoCmd> {
        let mut out = None;
        let n = if self.also.contains(&id) || self.selected == Some(id) { self.selection().len().max(1) } else { 1 };
        let many = if n > 1 { format!(" ({n} photos)") } else { String::new() };
        ui.set_min_width(220.0);
        let mut item = |ui: &mut egui::Ui, label: &str, key: &str, cmd: PhotoCmd| {
            let mut b = egui::Button::new(label);
            if !key.is_empty() {
                b = b.shortcut_text(key);
            }
            if ui.add(b).clicked() {
                out = Some(cmd);
                ui.close();
            }
        };
        let video = self.is_video_id(id);
        if self.view != View::Develop {
            ui.add_enabled_ui(!video, |ui| item(ui, "Edit", "D", PhotoCmd::Edit)).response.on_disabled_hover_text(super::video::NO_EDIT);
            ui.add_enabled_ui(self.visible.len() > 1, |ui| {
                item(ui, "Compare", "Shift+C", PhotoCmd::Compare);
                item(ui, if n > 1 { "Survey Selected" } else { "Survey" }, "N", PhotoCmd::Survey);
            });
            ui.separator();
        }
        ui.menu_button(format!("Rating{many}"), |ui| {
            for r in 0..=5u8 {
                let label = if r == 0 { "No Stars".to_string() } else { stars(r) };
                item(ui, &label, &r.to_string(), PhotoCmd::Rate(r));
            }
        });
        ui.menu_button(format!("Flag{many}"), |ui| {
            item(ui, "Pick", "P", PhotoCmd::Flag(Flag::Pick));
            item(ui, "Reject", "X", PhotoCmd::Flag(Flag::Rejected));
            item(ui, "Unflag", "U", PhotoCmd::Flag(Flag::None));
        });
        ui.menu_button(format!("Color Label{many}"), |ui| {
            for (l, name, key) in [(ColorLabel::Red, "Red", "6"), (ColorLabel::Yellow, "Yellow", "7"), (ColorLabel::Green, "Green", "8"), (ColorLabel::Blue, "Blue", "9"), (ColorLabel::None, "None", "")] {
                item(ui, name, key, PhotoCmd::Label(l));
            }
        });
        ui.separator();
        ui.add_enabled_ui(!video, |ui| {
        item(ui, "Copy Settings…", "Ctrl+Shift+C", PhotoCmd::CopySettings);
        if self.copied.is_some() {
            item(ui, &format!("Paste Settings{many}"), "Ctrl+Shift+V", PhotoCmd::PasteSettings);
        }
        let presets = self.presets();
        ui.menu_button(format!("Apply Preset{many}"), |ui| {
            let mut folders: Vec<&str> = presets.iter().map(|p| &*p.folder).collect();
            folders.dedup();
            for f in folders {
                ui.menu_button(f, |ui| {
                    for p in presets.iter().filter(|p| p.folder == f) {
                        item(ui, &p.name, "", PhotoCmd::Preset(format!("{}/{}", p.folder, p.name)));
                    }
                });
            }
        });
        item(ui, &format!("Reset All Edits{many}"), "", PhotoCmd::Reset);
        }).response.on_disabled_hover_text(super::video::NO_EDIT);
        ui.separator();
        // Library: collections, keywords, stacks.
        let in_b = self.lib.b_members().contains(&id);
        let b_label = match (self.lib.target_name(), in_b) {
            (Some(t), true) => format!("Remove from Target Collection ({t})"),
            (Some(t), false) => format!("Add to Target Collection ({t})"),
            (None, true) => "Remove from Quick Collection".to_string(),
            (None, false) => "Add to Quick Collection".to_string(),
        };
        item(ui, &b_label, "B", PhotoCmd::Quick);
        let plain: Vec<(i64, String)> = self.lib.collections.iter().filter(|c| c.kind == tseva_catalog::CollectionKind::Normal).map(|c| (c.id, c.name.clone())).collect();
        ui.menu_button(format!("Add to Collection{many}"), |ui| {
            for (cid, name) in &plain {
                let label = if self.lib.target == Some(*cid) { format!("{name}  +") } else { name.clone() };
                item(ui, &label, "", PhotoCmd::AddToCollection(*cid));
            }
            if !plain.is_empty() {
                ui.separator();
            }
            item(ui, "New Collection…", "", PhotoCmd::NewCollection);
        });
        if let Some(c) = self.shown.and_then(|c| self.lib.collection(c)).filter(|c| c.kind != tseva_catalog::CollectionKind::Smart) {
            item(ui, &format!("Remove from {}{many}", c.name), "", PhotoCmd::RemoveFromShown);
        }
        item(ui, &format!("Add Keywords{many}…"), "Ctrl+K", PhotoCmd::Keywords);
        if let Some(set) = self.lib.kw_sets.get(self.lib.kw_set_active).filter(|s| s.words.iter().any(|w| !w.is_empty())) {
            ui.menu_button(format!("Keyword Set: {}", set.name), |ui| {
                for (i, w) in set.words.iter().enumerate().filter(|(_, w)| !w.is_empty()) {
                    item(ui, w, &format!("Alt+{}", i + 1), PhotoCmd::KeywordSlot(i as u8 + 1));
                }
            });
        }
        item(ui, &format!("Edit Capture Time{many}…"), "", PhotoCmd::CaptureTime);
        ui.menu_button("Stacking", |ui| {
            if n > 1 {
                item(ui, "Group into Stack", "Ctrl+G", PhotoCmd::Stack);
            }
            if self.lib.stack_of.contains_key(&id) {
                item(ui, "Unstack", "Ctrl+Shift+G", PhotoCmd::Unstack);
                item(ui, "Expand / Collapse Stack", "S", PhotoCmd::ToggleStack);
            } else if n < 2 {
                ui.label(RichText::new("Select two or more photos to stack them").size(12.0).color(theme::text_dim()));
            }
        });
        ui.menu_button("Photo Merge", |ui| {
            use super::merge::MergeKind;
            item(ui, "HDR…", "Ctrl+H", PhotoCmd::Merge(MergeKind::Hdr));
            item(ui, "Panorama…", "Ctrl+M", PhotoCmd::Merge(MergeKind::Pano));
            item(ui, "HDR Panorama…", "", PhotoCmd::Merge(MergeKind::HdrPano));
            item(ui, "Flat-Field Correction…", "", PhotoCmd::Merge(MergeKind::FlatField));
        });
        ui.menu_button("Metadata Files (XMP)", |ui| {
            item(ui, &format!("Save Metadata to File{many}"), "Ctrl+S", PhotoCmd::SaveXmp);
            item(ui, &format!("Read Metadata from File{many}"), "", PhotoCmd::ReadXmp);
        });
        ui.separator();
        item(ui, "Create Virtual Copy", "Ctrl+'", PhotoCmd::VirtualCopy);
        if id < 0 {
            item(ui, "Remove Virtual Copy", "", PhotoCmd::RemoveCopy);
        }
        item(ui, "Set as Reference Photo", "Shift+R", PhotoCmd::Reference);
        ui.separator();
        let focus = if self.focus.on { "Hide Focus Point" } else { "Show Focus Point" };
        item(ui, focus, "Shift+F", PhotoCmd::Focus);
        item(ui, "Find Similar Photos", "", PhotoCmd::FindSimilar);
        item(ui, "Show in Explorer", "", PhotoCmd::Explorer);
        if id > 0 && self.view != View::Develop {
            item(ui, "Restore from Backup…", "", PhotoCmd::RestoreFromBackup);
        }
        item(ui, &format!("Export{many}…"), "Ctrl+Shift+E", PhotoCmd::Export);
        ui.separator();
        item(ui, &format!("Remove from Catalog{many}…"), "", PhotoCmd::RemoveFromCatalog);
        out
    }

    /// Runs a menu choice. A photo outside the selection is selected first, as in Lightroom.
    pub(super) fn run_photo_cmd(&mut self, ctx: &egui::Context, id: i64, cmd: PhotoCmd) {
        if self.selected != Some(id) && !self.also.contains(&id) {
            if let Some(&p) = self.pos_of.get(&id) {
                self.select_pos(p);
            }
        }
        match cmd {
            PhotoCmd::Edit => self.apply(ctx, Action::Develop),
            PhotoCmd::Compare => self.apply(ctx, Action::Compare),
            PhotoCmd::Survey => self.apply(ctx, Action::Survey),
            PhotoCmd::Rate(r) => self.apply(ctx, Action::Rate(r)),
            PhotoCmd::Flag(f) => self.apply(ctx, Action::SetFlag(f)),
            PhotoCmd::Label(l) => self.apply(ctx, Action::Color(l)),
            PhotoCmd::VirtualCopy => self.create_virtual_copy(),
            PhotoCmd::RemoveCopy => self.remove_virtual_copy(id),
            PhotoCmd::CopySettings => self.apply(ctx, Action::Copy),
            PhotoCmd::PasteSettings => self.apply(ctx, Action::Paste),
            PhotoCmd::Preset(name) => {
                if let Some(p) = self.presets().into_iter().find(|p| format!("{}/{}", p.folder, p.name) == name) {
                    let targets = self.selection();
                    let n = self.apply_preset(&p, &targets);
                    self.status = format!("Applied {} to {n} photo{}", p.name, if n == 1 { "" } else { "s" });
                }
            }
            PhotoCmd::Reset => {
                let targets = self.selection();
                let n = self.apply_settings(&tseva_develop::Params::default(), &[true; sync::GROUPS.len()], &targets);
                self.status = format!("Reset {n} photo{}", if n == 1 { "" } else { "s" });
            }
            PhotoCmd::Reference => {
                if self.view != View::Develop {
                    self.enter_develop();
                }
                self.set_reference(id);
            }
            PhotoCmd::Explorer => {
                if let Some(r) = self.pos_of.get(&id).and_then(|p| self.record_at(*p)) {
                    let _ = std::process::Command::new("explorer").arg(format!("/select,{}", r.path.to_string_lossy())).spawn();
                }
            }
            PhotoCmd::Export => self.apply(ctx, Action::Export),
            PhotoCmd::Focus => self.focus.on = !self.focus.on,
            PhotoCmd::RestoreFromBackup => self.open_photo_restore(id),
            PhotoCmd::RemoveFromCatalog => self.confirm_remove = Some(self.selection()),
            PhotoCmd::AddToCollection(c) => {
                let sel = self.selection();
                self.add_to_collection(c, &sel);
            }
            PhotoCmd::NewCollection => self.prompt = Some(super::library::Prompt { kind: super::library::PromptKind::NewCollection(true), text: String::new() }),
            PhotoCmd::RemoveFromShown => {
                if let Some(c) = self.shown {
                    let sel = self.selection();
                    let pos = self.selected_pos().unwrap_or(0);
                    self.remove_from_collection(c, &sel);
                    if !self.visible.is_empty() {
                        self.select_pos(pos.min(self.visible.len() - 1));
                    }
                }
            }
            PhotoCmd::Quick => self.apply(ctx, Action::QuickCollection),
            PhotoCmd::Keywords => self.apply(ctx, Action::Keywords),
            PhotoCmd::Stack => self.apply(ctx, Action::Stack),
            PhotoCmd::Unstack => self.apply(ctx, Action::Unstack),
            PhotoCmd::ToggleStack => self.toggle_stack(),
            PhotoCmd::SaveXmp => {
                let sel = self.selection();
                let n = self.save_xmp(&sel);
                if !self.status.starts_with("Couldn't") {
                    self.status = format!("Metadata written to {n} XMP sidecar{}", super::library::plural(n));
                }
            }
            PhotoCmd::ReadXmp => self.read_xmp(),
            PhotoCmd::KeywordSlot(n) => self.run_lib_action(ctx, super::organize::LibAction::KeywordSlot(n)),
            PhotoCmd::CaptureTime => self.run_lib_action(ctx, super::organize::LibAction::CaptureTime),
            PhotoCmd::FindSimilar => self.run_find_action(ctx, super::find::FindAction::Similar(id)),
            PhotoCmd::Merge(k) => self.apply(ctx, Action::Merge(k)),
        }
    }

    /// "Remove from Catalog": asks first, then forgets the photos (the files stay).
    pub(super) fn remove_dialog_ui(&mut self, ctx: &egui::Context) {
        let Some(ids) = &self.confirm_remove else { return };
        let n = ids.len();
        let mut answer = None;
        egui::Modal::new(egui::Id::unique("remove_dialog")).show(ctx, |ui| {
            ui.set_width(380.0);
            ui.label(RichText::new(format!("Remove {n} photo{} from the catalog?", if n == 1 { "" } else { "s" })).size(16.0).strong());
            ui.add_space(8.0);
            ui.label("The files stay on your disk. Their ratings, flags and edits in TSEVA are removed, and they won't come back when the folder is read again (import them to bring them back).");
            ui.add_space(14.0);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.add(egui::Button::new(RichText::new("Remove").color(Color32::WHITE)).fill(Color32::from_rgb(200, 60, 55)).min_size(vec2(90.0, 28.0))).clicked() {
                    answer = Some(true);
                }
                if ui.add(egui::Button::new("Cancel").min_size(vec2(80.0, 28.0))).clicked() || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                    answer = Some(false);
                }
            });
        });
        match answer {
            Some(true) => {
                let ids = self.confirm_remove.take().unwrap_or_default();
                self.commit_develop();
                let mut paths = Vec::new();
                for id in &ids {
                    if *id < 0 {
                        self.remove_virtual_copy(*id);
                    } else if let Some(r) = self.pos_of.get(id).and_then(|p| self.record_at(*p)) {
                        paths.push(r.path.clone());
                    }
                }
                match self.catalog.exclude_files(&paths) {
                    Ok(()) => {
                        if self.dev.as_ref().is_some_and(|d| ids.contains(&d.id)) {
                            self.dev = None;
                            self.view = View::Grid;
                        }
                        let pos = self.selected_pos().unwrap_or(0);
                        self.reload_records();
                        self.groups_dirty = true;
                        let p = pos.min(self.visible.len().saturating_sub(1));
                        if !self.visible.is_empty() {
                            self.select_pos(p);
                        }
                        self.lib.reload_folders(&self.catalog);
                        self.status = format!("Removed {n} photo{} from the catalog", if n == 1 { "" } else { "s" });
                    }
                    Err(e) => self.status = format!("Couldn't remove: {e}"),
                }
            }
            Some(false) => self.confirm_remove = None,
            None => {}
        }
    }

    /// Draws where the camera focused, over the photo shown in `img` (fit to the oriented
    /// image). Reads the file in the background the first time.
    pub(super) fn focus_overlay(&mut self, ui: &egui::Ui, r: &ImageRecord, img: Rect, clip: Rect) {
        if !self.focus.on {
            return;
        }
        if self.focus.rx.is_none() {
            let (tx, rx) = channel();
            self.focus.rx = Some((rx, tx));
        }
        let (rx, tx) = self.focus.rx.as_ref().unwrap();
        for (id, a) in rx.try_iter() {
            self.focus.areas.insert(id, a);
        }
        let key = r.id.abs();
        let Some(areas) = self.focus.areas.get(&key) else {
            if self.focus.asked.insert(key) {
                let (tx, path, ctx) = (tx.clone(), r.path.clone(), ui.ctx().clone());
                std::thread::spawn(move || {
                    let a = tseva_raw::RawFile::open(&path).map(|f| f.focus_areas()).unwrap_or_default();
                    let _ = tx.send((key, a));
                    ctx.request_repaint();
                });
            }
            return;
        };
        let p = ui.painter_at(clip);
        if areas.is_empty() {
            let at = img.center_bottom() + vec2(0.0, -16.0);
            p.text(at, Align2::CENTER_CENTER, "No focus point in this file", FontId::proportional(13.0), Color32::from_white_alpha(200));
            return;
        }
        for a in areas {
            // Stored frame → shown (oriented) frame.
            let (x, y, w, h) = match r.flip {
                3 => (1.0 - a.x, 1.0 - a.y, a.w, a.h),
                5 => (a.y, 1.0 - a.x, a.h, a.w),
                6 => (1.0 - a.y, a.x, a.h, a.w),
                _ => (a.x, a.y, a.w, a.h),
            };
            let c = img.min + vec2(x * img.width(), y * img.height());
            let s = vec2((w * img.width()).max(14.0), (h * img.height()).max(14.0));
            let rect = Rect::from_center_size(c, s);
            p.rect_stroke(rect, 2.0, Stroke::new(3.0, Color32::from_black_alpha(140)), egui::StrokeKind::Middle);
            p.rect_stroke(rect, 2.0, Stroke::new(1.5, Color32::from_rgb(255, 70, 60)), egui::StrokeKind::Middle);
        }
    }
}
