//! Multi-select (Ctrl/Shift+click) and Sync Settings: copy chosen settings from the active
//! photo to the other selected photos (Ctrl+Shift+S).

use super::*;
use crate::widgets;
use tseva_develop::Params;

/// Setting groups offered in the Sync dialog, in Edit-panel order.
pub(super) const GROUPS: [&str; 25] = [
    "Profile", "Black & White", "White Balance", "Exposure", "Contrast", "Highlights", "Shadows", "Whites", "Blacks", "Texture", "Clarity",
    "Dehaze", "Vibrance", "Saturation", "Tone Curve", "Color Mixer", "Crop & Geometry", "Masks", "Color Grading", "Detail", "Effects",
    "Calibration", "B&W Mix", "Lens Blur", "LUT",
];

/// Groups ticked at first: everything but crop, masks and Lens Blur (those belong to one photo).
pub(super) fn default_groups() -> [bool; GROUPS.len()] {
    std::array::from_fn(|g| g != 16 && g != 17 && g != 23)
}

/// The look settings in each of the last five groups.
const LOOK_PREFIXES: [&[&str]; 5] = [&["cg."], &["sharp.", "nr.", "fringe."], &["vig.", "grain."], &["cal."], &["bw."]];

fn copy_look(prefixes: &[&str], from: &Params, to: &mut Params) {
    for (i, (n, _)) in tseva_develop::LOOK_NAMES.iter().enumerate() {
        if prefixes.iter().any(|p| n.starts_with(p)) {
            to.look.0[i] = from.look.0[i];
        }
    }
}

/// Copies group `g` of `from` into `to`.
pub(super) fn copy_group(g: usize, from: &Params, to: &mut Params) {
    match g {
        0 => to.profile = from.profile,
        1 => to.bw = from.bw,
        2 => (to.temp, to.tint) = (from.temp, from.tint),
        3 => to.exposure = from.exposure,
        4 => to.contrast = from.contrast,
        5 => to.highlights = from.highlights,
        6 => to.shadows = from.shadows,
        7 => to.whites = from.whites,
        8 => to.blacks = from.blacks,
        9 => to.texture = from.texture,
        10 => to.clarity = from.clarity,
        11 => to.dehaze = from.dehaze,
        12 => to.vibrance = from.vibrance,
        13 => to.saturation = from.saturation,
        14 => {
            (to.curve, to.curve_r, to.curve_g, to.curve_b) = (from.curve, from.curve_r, from.curve_g, from.curve_b);
            copy_look(&["pc."], from, to);
        }
        15 => {
            to.hsl = from.hsl;
            copy_look(&["pt."], from, to);
        }
        16 => {
            (to.crop_l, to.crop_t, to.crop_r, to.crop_b, to.angle, to.rot90, to.flip_h, to.no_constrain) =
                (from.crop_l, from.crop_t, from.crop_r, from.crop_b, from.angle, from.rot90, from.flip_h, from.no_constrain);
            (to.tr_vertical, to.tr_horizontal, to.tr_aspect, to.tr_scale, to.tr_x, to.tr_y) = (from.tr_vertical, from.tr_horizontal, from.tr_aspect, from.tr_scale, from.tr_x, from.tr_y);
            (to.lens_distortion, to.lens_vignette, to.lens_vig_mid, to.ca_red, to.ca_blue, to.lens_profile) = (from.lens_distortion, from.lens_vignette, from.lens_vig_mid, from.ca_red, from.ca_blue, from.lens_profile);
        }
        17 => to.masks = from.masks.clone(),
        24 => {
            to.lut = from.lut.clone();
            copy_look(&["lut."], from, to);
        }
        23 => {
            copy_look(&["lb."], from, to);
            to.lens_blur_dabs = from.lens_blur_dabs.clone();
        }
        g => copy_look(LOOK_PREFIXES[g - 18], from, to),
    }
}

pub(super) struct SyncDialog {
    pub groups: [bool; GROUPS.len()],
    pub purpose: super::workflow::Purpose,
    /// Preset name (Save Preset).
    pub name: String,
}

impl TsevaApp {
    /// Grid / filmstrip click with modifiers. The first photo clicked stays the active one
    /// (Sync copies from it): Ctrl+click adds or removes other photos, Shift+click selects
    /// everything from the active photo to the one clicked.
    pub(super) fn click_pos(&mut self, pos: usize, mods: egui::Modifiers) {
        let Some(id) = self.record_at(pos).map(|r| r.id) else { return };
        if mods.shift {
            let Some(a) = self.selected_pos() else { return self.select_pos(pos) };
            let (lo, hi) = (a.min(pos), a.max(pos));
            let keep = if mods.command { std::mem::take(&mut self.also) } else { HashSet::new() };
            let sel = self.selected;
            let range: Vec<i64> = (lo..=hi).filter_map(|p| self.record_at(p).map(|r| r.id)).filter(|x| Some(*x) != sel).collect();
            self.also = keep;
            self.also.extend(range);
        } else if mods.command {
            if self.selected.is_none() {
                self.select_pos(pos);
            } else if self.selected == Some(id) {
                // Deselecting the active photo: the next selected one becomes active.
                if let Some(next) = self.selection().into_iter().find(|x| *x != id) {
                    self.also.remove(&next);
                    self.selected = Some(next);
                }
            } else if !self.also.remove(&id) {
                self.also.insert(id);
            }
        } else {
            self.select_pos(pos);
        }
        let n = self.selection().len();
        if n > 1 {
            let name = self.selected.and_then(|s| self.records.iter().find(|r| r.id == s)).map(|r| r.file_name.clone()).unwrap_or_default();
            self.status = format!("{n} photos selected · Sync copies from {name}");
        }
    }

    /// Selected photos in display order, active photo included.
    pub(super) fn selection(&self) -> Vec<i64> {
        (0..self.visible.len())
            .filter_map(|p| self.record_at(p).map(|r| r.id))
            .filter(|id| Some(*id) == self.selected || self.also.contains(id))
            .collect()
    }

    /// Current settings of a photo (the live ones if it's open in Edit).
    pub(super) fn params_of(&self, id: i64) -> Params {
        match &self.dev {
            Some(d) if d.id == id => d.params.clone(),
            _ => self.catalog.edit_params(id).ok().flatten().map(|t| Params::from_text(&t)).unwrap_or_default(),
        }
    }

    pub(super) fn open_sync_dialog(&mut self) {
        self.open_settings_dialog(super::workflow::Purpose::Sync);
    }

    pub(super) fn sync_now(&mut self, groups: [bool; GROUPS.len()]) {
        let Some(src) = self.selected else { return };
        let from = self.params_of(src);
        let targets: Vec<i64> = self.selection().into_iter().filter(|id| *id != src).collect();
        if self.match_look {
            self.sync_groups = groups;
            self.start_match_look(src, from, targets, groups);
            return;
        }
        let n = self.apply_settings(&from, &groups, &targets);
        self.sync_groups = groups;
        self.status = format!("Synced settings to {n} photo{}", if n == 1 { "" } else { "s" });
    }

    /// Undoes the last sync (Ctrl+Z right after syncing).
    pub(super) fn undo_sync(&mut self) -> bool {
        let Some(changed) = self.last_sync.take() else { return false };
        for (id, text) in &changed {
            let _ = self.catalog.set_edit_params(*id, text);
            if text.is_empty() {
                self.edited_thumbs.remove(id);
            }
        }
        let ids: Vec<i64> = changed.iter().map(|c| c.0).collect();
        self.refresh_edited_thumbs(&ids);
        self.status = format!("Undid sync of {} photos", ids.len());
        true
    }

    pub(super) fn sync_dialog_ui(&mut self, ctx: &egui::Context) {
        let n = self.selection().len().saturating_sub(1);
        let src = self.selected.and_then(|id| self.records.iter().find(|r| r.id == id)).map(|r| r.file_name.clone()).unwrap_or_default();
        let match_look = &mut self.match_look;
        let Some(dlg) = &mut self.sync_dialog else { return };
        use super::workflow::Purpose;
        let purpose = dlg.purpose;
        let (mut go, mut close) = (false, false);
        let modal = egui::Modal::new(egui::Id::unique("sync_dialog")).show(ctx, |ui| {
            ui.set_width(420.0);
            let (title, sub) = match purpose {
                Purpose::Sync => ("Sync Settings", format!("From {src} to {n} other selected photo{}", if n == 1 { "" } else { "s" })),
                Purpose::Copy => ("Copy Settings", format!("From {src}. Paste them on other photos with Ctrl+Shift+V")),
                Purpose::SavePreset => ("New Preset", "From this photo's settings. Only the ticked settings are saved".to_string()),
            };
            ui.label(RichText::new(title).size(18.0).strong());
            widgets::dim_text(ui, sub);
            ui.add_space(10.0);
            if purpose == Purpose::SavePreset {
                ui.horizontal(|ui| {
                    ui.label("Name");
                    let r = ui.add(egui::TextEdit::singleline(&mut dlg.name).hint_text("My Preset").desired_width(f32::INFINITY));
                    if !r.has_focus() && dlg.name.is_empty() {
                        r.request_focus();
                    }
                });
                ui.add_space(8.0);
            }
            ui.columns(2, |c| {
                for (g, name) in GROUPS.iter().enumerate() {
                    c[usize::from(g >= GROUPS.len().div_ceil(2))].checkbox(&mut dlg.groups[g], *name);
                }
            });
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if ui.small_button("Check All").clicked() {
                    dlg.groups = [true; GROUPS.len()];
                }
                if ui.small_button("Check None").clicked() {
                    dlg.groups = [false; GROUPS.len()];
                }
            });
            if purpose == Purpose::Sync {
                ui.add_space(10.0);
                ui.checkbox(match_look, "Match look")
                    .on_hover_text("Copies the edit, then adapts Exposure and White Balance to each photo so the whole set looks the same, even where the light or exposure changed");
                if *match_look {
                    widgets::dim_text(ui, "Exposure and White Balance are tuned per photo");
                }
            }
            ui.add_space(12.0);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let any = dlg.groups.iter().any(|g| *g);
                let label = match purpose {
                    Purpose::Sync => "Synchronize",
                    Purpose::Copy => "Copy",
                    Purpose::SavePreset => "Create",
                };
                if ui.add_enabled(any, egui::Button::new(RichText::new(label).color(Color32::WHITE)).fill(theme::ACCENT).min_size(vec2(110.0, 28.0))).clicked() {
                    go = true;
                }
                if ui.add(egui::Button::new("Cancel").min_size(vec2(80.0, 28.0))).clicked() {
                    close = true;
                }
            });
            if ui.input(|i| i.key_pressed(Key::Enter)) {
                go = true;
            }
        });
        if modal.should_close() {
            close = true;
        }
        if go {
            let dlg = self.sync_dialog.take().unwrap();
            match dlg.purpose {
                Purpose::Sync => self.sync_now(dlg.groups),
                Purpose::Copy => self.copy_settings(dlg.groups),
                Purpose::SavePreset => self.save_preset(&dlg.name, dlg.groups),
            }
        } else if close {
            self.sync_dialog = None;
        }
    }

    /// Works out each photo's matched settings in the background (small renders), then
    /// applies them as one sync (Ctrl+Z undoes it).
    fn start_match_look(&mut self, src: i64, from: Params, targets: Vec<i64>, groups: [bool; GROUPS.len()]) {
        use tseva_develop::matchlook::Exposure;
        let rec = |id: i64| self.records.iter().find(|r| r.id == id && !r.is_video());
        let path_of = |id: i64| rec(id).map(|r| r.path.clone());
        let exp_of = |id: i64| rec(id).map(|r| Exposure { shutter: r.shutter, aperture: r.aperture, iso: r.iso });
        let Some(src_path) = path_of(src) else { return };
        let src_exp = exp_of(src);
        let jobs: Vec<(i64, std::path::PathBuf, Params, Option<Exposure>)> = targets
            .iter()
            .filter_map(|id| {
                let mut p = self.params_of(*id);
                for (g, on) in groups.iter().enumerate() {
                    if *on {
                        copy_group(g, &from, &mut p);
                    }
                }
                Some((*id, path_of(*id)?, p, exp_of(*id)))
            })
            .collect();
        if jobs.is_empty() {
            return;
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let done = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (total, d2, c) = (jobs.len(), done.clone(), self.ctx.clone());
        std::thread::spawn(move || {
            use rayon::prelude::*;
            use std::sync::atomic::Ordering;
            let edge = 384;
            let Ok(reference) = tseva_develop::load(&src_path, edge) else {
                let _ = tx.send(Vec::new());
                return;
            };
            let out: Vec<(i64, Params)> = jobs
                .into_par_iter()
                .map(|(id, path, p, exp)| {
                    let m = match tseva_develop::load(&path, edge) {
                        Ok(img) => tseva_develop::matchlook::adapt(&reference, &from, &img, p, exp.zip(src_exp)),
                        Err(_) => p,
                    };
                    d2.fetch_add(1, Ordering::Relaxed);
                    c.request_repaint();
                    (id, m)
                })
                .collect();
            let _ = tx.send(out);
            c.request_repaint();
        });
        self.matching = Some(MatchJob { rx, done, total, groups });
        self.status = format!("Matching the look on {total} photo{}…", if total == 1 { "" } else { "s" });
    }

    pub(super) fn poll_match_look(&mut self, ctx: &egui::Context) {
        let Some(job) = &self.matching else { return };
        match job.rx.try_recv() {
            Ok(res) => {
                let mut groups = job.groups;
                for name in ["Exposure", "White Balance"] {
                    if let Some(g) = GROUPS.iter().position(|n| *n == name) {
                        groups[g] = true;
                    }
                }
                self.matching = None;
                let map: std::collections::HashMap<i64, Params> = res.into_iter().collect();
                let ids: Vec<i64> = map.keys().copied().collect();
                let n = self.apply_settings_with(&|id| map.get(&id).cloned().unwrap_or_default(), &groups, &ids);
                self.status = format!("Matched the look on {n} photo{}", if n == 1 { "" } else { "s" });
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {
                let d = job.done.load(std::sync::atomic::Ordering::Relaxed);
                self.status = format!("Matching the look… {d} of {}", job.total);
                ctx.request_repaint_after(std::time::Duration::from_millis(200));
            }
            Err(_) => self.matching = None,
        }
    }
}

/// A Match Look sync in progress.
pub(super) struct MatchJob {
    rx: std::sync::mpsc::Receiver<Vec<(i64, Params)>>,
    done: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    total: usize,
    groups: [bool; GROUPS.len()],
}
