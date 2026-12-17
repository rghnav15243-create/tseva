//! Develop workflow, as in Lightroom Classic: presets (with a live preview while hovering),
//! Copy / Paste Settings (Ctrl+Shift+C / V), the History list, Snapshots and the Reference
//! view (Shift+R: another photo beside this one, to match the look).

use super::sync::{copy_group, default_groups, GROUPS};
use super::*;
use crate::widgets;
use lumen_develop::Params;
use std::path::{Path, PathBuf};

// ------------------------------------------------------------------- presets

pub(super) struct Preset {
    pub name: String,
    pub folder: &'static str,
    pub groups: [bool; GROUPS.len()],
    pub params: Params,
    /// Where a preset of yours is saved (None for Lumen's own).
    pub file: Option<PathBuf>,
}

impl Preset {
    /// `base` with this preset's settings on top.
    pub fn apply(&self, base: &Params) -> Params {
        let mut p = base.clone();
        for (g, on) in self.groups.iter().enumerate() {
            if *on {
                copy_group(g, &self.params, &mut p);
            }
        }
        p
    }
}

/// Lumen's own presets. Each only touches the settings it sets.
fn builtin() -> Vec<Preset> {
    const LIST: [(&str, &str, &str); 15] = [
        ("Color", "Punchy", "contrast=25;vibrance=25;clarity=10;pc.darks=-10;pc.lights=10"),
        ("Color", "Soft & Bright", "exposure=0.3;contrast=-15;highlights=-20;shadows=20;clarity=-10;vibrance=10"),
        ("Color", "Matte", "contrast=-10;saturation=-10;curve=0:0.08,0.25:0.24,0.75:0.78,1:0.97;cg.sh.hue=210;cg.sh.sat=12"),
        ("Color", "Warm Film", "temp=12;contrast=10;cg.sh.hue=200;cg.sh.sat=15;cg.hi.hue=40;cg.hi.sat=20;grain.amount=20;vig.amount=-15"),
        ("Color", "Cool Fade", "temp=-10;contrast=-10;saturation=-15;cg.hi.hue=200;cg.hi.sat=10;curve=0:0.06,1:1"),
        ("Color", "Landscape", "vibrance=30;clarity=15;dehaze=10;highlights=-30;shadows=20;sat.blue=10;lum.blue=-10;sat.green=10"),
        ("Color", "Portrait", "clarity=-10;texture=-15;highlights=-15;shadows=15;sat.orange=-5;lum.orange=8;vibrance=5"),
        ("B&W", "High Contrast", "bw=1;contrast=35;clarity=15;bw.blue=-30;bw.red=10"),
        ("B&W", "Soft", "bw=1;contrast=-10;highlights=-20;shadows=25;bw.orange=20"),
        ("B&W", "Infrared Look", "bw=1;contrast=20;bw.green=80;bw.yellow=60;bw.blue=-60;bw.aqua=-40"),
        ("Effects", "Vignette", "vig.amount=-25"),
        ("Effects", "Film Grain", "grain.amount=25;grain.size=30;grain.rough=60"),
        ("Detail", "Sharpen: Landscape", "sharp.amount=60;sharp.radius=1;sharp.detail=35;sharp.masking=0"),
        ("Detail", "Sharpen: Portrait", "sharp.amount=35;sharp.radius=1.4;sharp.detail=15;sharp.masking=60"),
        ("Detail", "High ISO", "nr.lum=35;nr.color=40;sharp.masking=40"),
    ];
    LIST.iter()
        .map(|(folder, name, text)| {
            let params = Params::from_text(text);
            Preset { name: (*name).into(), folder, groups: touched_groups(&params), params, file: None }
        })
        .collect()
}

/// The groups where `p` differs from the default.
fn touched_groups(p: &Params) -> [bool; GROUPS.len()] {
    let def = Params::default();
    std::array::from_fn(|g| {
        let mut q = def.clone();
        copy_group(g, p, &mut q);
        q != def
    })
}

fn preset_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("presets")
}

const PRESET_EXT: &str = "lumenpreset";

/// Your presets: one small text file each (name, groups, settings).
fn load_user(data_dir: &Path) -> Vec<Preset> {
    let mut out: Vec<Preset> = std::fs::read_dir(preset_dir(data_dir))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == PRESET_EXT))
        .filter_map(|e| {
            let text = std::fs::read_to_string(e.path()).ok()?;
            let mut lines = text.lines();
            let name = lines.next()?.trim().to_string();
            let groups_line = lines.next()?.strip_prefix("groups=")?.to_string();
            let params = Params::from_text(lines.next().unwrap_or(""));
            let names: Vec<&str> = groups_line.split('|').collect();
            let groups = std::array::from_fn(|g| names.contains(&GROUPS[g]));
            Some(Preset { name, folder: "My Presets", groups, params, file: Some(e.path()) })
        })
        .collect();
    out.sort_by_key(|p| p.name.to_lowercase());
    out
}

fn save_user(data_dir: &Path, name: &str, groups: &[bool; GROUPS.len()], params: &Params) -> std::io::Result<PathBuf> {
    let dir = preset_dir(data_dir);
    std::fs::create_dir_all(&dir)?;
    let safe: String = name.chars().map(|c| if c.is_alphanumeric() || " -_&".contains(c) { c } else { '_' }).collect();
    let path = dir.join(format!("{}.{PRESET_EXT}", safe.trim()));
    let gs: Vec<&str> = GROUPS.iter().zip(groups).filter(|(_, on)| **on).map(|(n, _)| *n).collect();
    std::fs::write(&path, format!("{name}\ngroups={}\n{}\n", gs.join("|"), params.to_text()))?;
    Ok(path)
}

// ------------------------------------------------------------------- the dialog

/// What the settings dialog is for.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Purpose {
    Sync,
    Copy,
    SavePreset,
}

// ------------------------------------------------------------------- snapshots / history

fn snap_key(id: i64) -> String {
    format!("snapshots:{id}")
}
fn history_key(id: i64) -> String {
    format!("history:{id}")
}

/// How many history steps are kept per photo.
const HISTORY_KEEP: usize = 60;

/// Saved history of a photo (oldest first).
pub(super) fn load_history(catalog: &Catalog, id: i64) -> Vec<Params> {
    catalog.setting(&history_key(id)).ok().flatten().map(|t| t.lines().map(Params::from_text).collect()).unwrap_or_default()
}

pub(super) fn save_history(catalog: &Catalog, id: i64, undo: &[Params]) {
    let from = undo.len().saturating_sub(HISTORY_KEEP);
    let text: Vec<String> = undo[from..].iter().map(Params::to_text).collect();
    let _ = catalog.set_setting(&history_key(id), &text.join("\n"));
}

fn load_snapshots(catalog: &Catalog, id: i64) -> Vec<(String, Params)> {
    catalog
        .setting(&snap_key(id))
        .ok()
        .flatten()
        .map(|t| t.lines().filter_map(|l| l.split_once('\t')).map(|(n, p)| (n.to_string(), Params::from_text(p))).collect())
        .unwrap_or_default()
}

fn save_snapshots(catalog: &Catalog, id: i64, snaps: &[(String, Params)]) {
    let text: Vec<String> = snaps.iter().map(|(n, p)| format!("{}\t{}", n.replace(['\t', '\n'], " "), p.to_text())).collect();
    let _ = catalog.set_setting(&snap_key(id), &text.join("\n"));
}

/// A short name for what changed between two states ("Exposure +0.50", "Masks", "Crop").
pub(super) fn change_label(a: &Params, b: &Params) -> String {
    let kv = |p: &Params| -> std::collections::BTreeMap<String, String> {
        let mut m = std::collections::BTreeMap::new();
        for part in p.to_text().split(';').filter(|s| !s.is_empty()) {
            if let Some((k, v)) = part.split_once('=') {
                m.entry(k.to_string()).and_modify(|e: &mut String| e.push_str(v)).or_insert_with(|| v.to_string());
            }
        }
        m
    };
    let (ma, mb) = (kv(a), kv(b));
    let keys: Vec<&String> = ma.keys().chain(mb.keys()).filter(|k| ma.get(*k) != mb.get(*k)).collect::<std::collections::BTreeSet<_>>().into_iter().collect();
    if keys.is_empty() {
        return "No change".into();
    }
    if keys.iter().any(|k| *k == "mask") {
        return "Masks".into();
    }
    if keys.iter().any(|k| *k == "spot") {
        let (na, nb) = (a.spots.len(), b.spots.len());
        return if nb > na { "Spot Added".into() } else if nb < na { "Spot Removed".into() } else { "Spot Edited".into() };
    }
    if keys.iter().all(|k| k.starts_with("crop.") || ["angle", "rot90", "flip", "no_constrain"].contains(&k.as_str())) {
        return if keys.len() == 1 && keys[0] == "angle" { "Straighten".into() } else { "Crop".into() };
    }
    if keys.iter().all(|k| *k == "temp" || *k == "tint") && keys.len() == 2 {
        return "White Balance".into();
    }
    if keys.len() == 1 {
        let k = keys[0].as_str();
        let v: f32 = mb.get(k).and_then(|v| v.parse().ok()).unwrap_or(lumen_develop::Look::default_of(k));
        let name = pretty(k);
        if k.starts_with("curve") {
            return name;
        }
        return if k == "exposure" { format!("{name} {v:+.2}") } else if k == "bw" { if v >= 0.5 { "Black & White".into() } else { "Color".into() } } else { format!("{name} {v:+.0}") };
    }
    let names: Vec<String> = keys.iter().take(2).map(|k| pretty(k)).collect();
    if keys.len() > 4 {
        format!("{} settings", keys.len())
    } else {
        format!("{}{}", names.join(", "), if keys.len() > 2 { format!(" +{}", keys.len() - 2) } else { String::new() })
    }
}

fn pretty(k: &str) -> String {
    let fixed = [
        ("temp", "Temperature"),
        ("tint", "Tint"),
        ("curve", "Tone Curve"),
        ("curve.r", "Red Curve"),
        ("curve.g", "Green Curve"),
        ("curve.b", "Blue Curve"),
        ("profile", "Profile"),
        ("pc.split1", "Curve Split"),
        ("pc.split2", "Curve Split"),
        ("pc.split3", "Curve Split"),
        ("cg.blend", "Grading Blending"),
        ("cg.balance", "Grading Balance"),
        ("cal.shadow_tint", "Shadows Tint"),
        ("lens.vig_mid", "Lens Vignetting Midpoint"),
        ("no_constrain", "Constrain"),
    ];
    if let Some((_, n)) = fixed.iter().find(|(key, _)| *key == k) {
        return (*n).into();
    }
    let cap = |s: &str| {
        let mut c = s.chars();
        c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default().replace('_', " ")
    };
    let parts: Vec<&str> = k.split('.').collect();
    match parts.as_slice() {
        [one] => cap(one),
        ["hue" | "sat" | "lum", band] => format!("{} {}", cap(band), match parts[0] { "hue" => "Hue", "sat" => "Saturation", _ => "Luminance" }),
        ["pc", r] => format!("Curve {}", cap(r)),
        ["cg", zone, what] => format!("{} {}", match *zone { "sh" => "Shadows", "mid" => "Midtones", "hi" => "Highlights", _ => "Global" }, cap(match *what { "sat" => "saturation", "lum" => "luminance", w => w })),
        ["sharp", w] => format!("Sharpening {}", cap(w)),
        ["nr", w] => format!("Noise Reduction {}", cap(w)),
        ["vig", w] => format!("Vignette {}", cap(w)),
        ["grain", w] => format!("Grain {}", cap(w)),
        ["bw", c] => format!("B&W {}", cap(c)),
        ["cal", c, w] => format!("{} Primary {}", cap(c), cap(w)),
        ["tr", w] => format!("Transform {}", cap(w)),
        ["lens", w] | ["ca", w] => format!("Lens {}", cap(w)),
        _ => cap(k),
    }
}

// ------------------------------------------------------------------- reference view

pub(super) struct Reference {
    pub id: i64,
    tex: Option<TextureHandle>,
    rx: Option<Receiver<Option<ColorImage>>>,
}

impl Reference {
    pub fn ready(&self) -> bool {
        self.rx.is_none()
    }
}

impl LumenApp {
    // ---------------------------------------------------------- presets

    pub(super) fn presets(&self) -> Vec<Preset> {
        let mut v = builtin();
        v.extend(load_user(&self.data_dir));
        v
    }

    /// The Presets menu (Edit tab). Hovering a preset previews it on the photo.
    pub(super) fn presets_menu(&mut self, ui: &mut egui::Ui) -> bool {
        let Some(d) = &self.dev else { return false };
        let base = d.params.clone();
        let all = self.presets();
        let mut hovered: Option<Params> = None;
        let mut chosen: Option<Params> = None;
        let mut save = false;
        let mut delete: Option<PathBuf> = None;
        let text = RichText::new("Presets").size(13.0);
        let resp = ui.add_sized([ui.available_width(), 26.0], egui::Button::new(text)).on_hover_text("Lumen's looks and your own. Hover one to preview it on the photo");
        egui::Popup::menu(&resp).width(resp.rect.width()).show(|ui| {
            for folder in ["Color", "B&W", "Effects", "Detail", "My Presets"] {
                let items: Vec<&Preset> = all.iter().filter(|p| p.folder == folder).collect();
                if items.is_empty() {
                    continue;
                }
                ui.menu_button(folder, |ui| {
                    for p in items {
                        let r = ui.button(&p.name);
                        if r.hovered() {
                            hovered = Some(p.apply(&base));
                        }
                        if r.clicked() {
                            chosen = Some(p.apply(&base));
                            ui.close();
                        }
                    }
                });
            }
            ui.separator();
            if ui.button("Save Current Settings as Preset…").clicked() {
                save = true;
                ui.close();
            }
            let mine: Vec<&Preset> = all.iter().filter(|p| p.file.is_some()).collect();
            if !mine.is_empty() {
                ui.menu_button("Delete a Preset", |ui| {
                    for p in mine {
                        if ui.button(&p.name).clicked() {
                            delete = p.file.clone();
                            ui.close();
                        }
                    }
                });
            }
        });
        let Some(d) = &mut self.dev else { return false };
        if hovered != d.preview {
            d.preview = hovered;
            d.dirty = true;
        }
        let applied = chosen.is_some();
        if let Some(p) = chosen {
            d.preview = None;
            if p != d.params {
                d.undo.push(std::mem::replace(&mut d.params, p));
                d.redo.clear();
            }
            d.dirty = true;
            d.before = false;
            self.commit_develop();
        }
        if save {
            self.open_settings_dialog(Purpose::SavePreset);
        }
        if let Some(f) = delete {
            let _ = std::fs::remove_file(&f);
            self.status = "Preset deleted".into();
        }
        applied
    }

    // ---------------------------------------------------------- copy / paste / dialog

    /// Sync (Ctrl+Shift+S), Copy (Ctrl+Shift+C) and Save Preset all ask which settings.
    pub(super) fn open_settings_dialog(&mut self, purpose: Purpose) {
        if purpose == Purpose::Sync && self.selection().len() < 2 {
            self.status = "Select more photos to sync: Ctrl+click or Shift+click in the grid or filmstrip".into();
            return;
        }
        if self.selected.is_none() {
            return;
        }
        self.commit_develop();
        let groups = match purpose {
            Purpose::Sync => self.sync_groups,
            Purpose::Copy => self.copied.as_ref().map_or(self.sync_groups, |c| c.1),
            Purpose::SavePreset => default_groups(),
        };
        self.sync_dialog = Some(super::sync::SyncDialog { groups, purpose, name: String::new() });
    }

    pub(super) fn copy_settings(&mut self, groups: [bool; GROUPS.len()]) {
        let Some(id) = self.selected else { return };
        self.copied = Some((self.params_of(id), groups));
        self.status = "Settings copied. Select photos and press Ctrl+Shift+V to paste".into();
    }

    pub(super) fn paste_settings(&mut self) {
        let Some((from, groups)) = self.copied.clone() else {
            self.status = "Copy settings first: Ctrl+Shift+C".into();
            return;
        };
        let targets = self.selection();
        let n = self.apply_settings(&from, &groups, &targets);
        self.status = format!("Pasted settings to {n} photo{}", if n == 1 { "" } else { "s" });
    }

    pub(super) fn save_preset(&mut self, name: &str, groups: [bool; GROUPS.len()]) {
        let Some(id) = self.selected else { return };
        let p = self.params_of(id);
        let name = if name.trim().is_empty() { "My Preset" } else { name.trim() };
        match save_user(&self.data_dir, name, &groups, &p) {
            Ok(_) => self.status = format!("Saved preset \"{name}\""),
            Err(e) => self.status = format!("Couldn't save the preset: {e}"),
        }
    }

    /// Copies `groups` of `from` onto each photo of `targets`; undo with Ctrl+Z. The photo
    /// open in Edit changes live. Returns how many photos changed.
    pub(super) fn apply_settings(&mut self, from: &Params, groups: &[bool; GROUPS.len()], targets: &[i64]) -> usize {
        let mut changed = Vec::new();
        for id in targets {
            let before = self.params_of(*id);
            let mut p = before.clone();
            for (g, on) in groups.iter().enumerate() {
                if *on {
                    copy_group(g, from, &mut p);
                }
            }
            if p == before {
                continue;
            }
            match &mut self.dev {
                Some(d) if d.id == *id => {
                    d.undo.push(std::mem::replace(&mut d.params, p));
                    d.redo.clear();
                    d.dirty = true;
                    d.before = false;
                }
                _ => {
                    let _ = self.catalog.set_edit_params(*id, &p.to_text());
                    changed.push((*id, before.to_text()));
                }
            }
        }
        let n = changed.len() + usize::from(self.dev.as_ref().is_some_and(|d| targets.contains(&d.id) && d.params != d.saved));
        self.commit_develop();
        if !changed.is_empty() {
            let ids: Vec<i64> = changed.iter().map(|c| c.0).collect();
            self.last_sync = Some(changed);
            self.refresh_edited_thumbs(&ids);
        }
        n
    }

    // ---------------------------------------------------------- History tab

    /// The History tab: Snapshots, then every step (newest on top). Click one to go back to it.
    pub(super) fn history_panel(&mut self, ui: &mut egui::Ui) {
        let Some(id) = self.dev.as_ref().map(|d| d.id) else { return };
        let mut snaps = load_snapshots(&self.catalog, id);
        let mut snaps_changed = false;
        let mut go_to: Option<Params> = None;
        let mut step_back: Option<usize> = None;
        let mut hovering: Option<Params> = None;
        let Some(d) = &mut self.dev else { return };

        if widgets::section(ui, "Snapshots", |ui| {
            if ui.small_button("New").on_hover_text("Keep the current settings under a name (Ctrl+N)").clicked() {
                snaps.push((format!("Snapshot {}", snaps.len() + 1), d.params.clone()));
                snaps_changed = true;
            }
        }) {
            if snaps.is_empty() {
                widgets::dim_text(ui, "A snapshot keeps this photo's settings so you can come back to them, or compare versions. Press New.");
            }
            let mut remove = None;
            let mut update = None;
            let editing_id = egui::Id::unique("snapshot_rename");
            let mut editing: Option<usize> = ui.data(|m| m.get_temp(editing_id));
            for (i, (name, p)) in snaps.iter_mut().enumerate() {
                if editing == Some(i) {
                    let r = ui.add(egui::TextEdit::singleline(name).desired_width(f32::INFINITY));
                    r.request_focus();
                    if r.lost_focus() {
                        editing = None;
                        snaps_changed = true;
                    }
                    continue;
                }
                let current = *p == d.params;
                let r = ui.add_sized([ui.available_width(), 24.0], egui::Button::selectable(current, name.as_str()));
                if r.hovered() && !current {
                    hovering = Some(p.clone());
                }
                if r.clicked() {
                    go_to = Some(p.clone());
                }
                if r.double_clicked() {
                    editing = Some(i);
                }
                r.context_menu(|ui| {
                    if ui.button("Update with Current Settings").clicked() {
                        update = Some(i);
                        ui.close();
                    }
                    if ui.button("Rename").clicked() {
                        editing = Some(i);
                        ui.close();
                    }
                    if ui.button("Delete").clicked() {
                        remove = Some(i);
                        ui.close();
                    }
                });
            }
            ui.data_mut(|m| match editing {
                Some(i) => {
                    m.insert_temp(editing_id, i);
                }
                None => m.remove::<usize>(editing_id),
            });
            if let Some(i) = update {
                snaps[i].1 = d.params.clone();
                snaps_changed = true;
            }
            if let Some(i) = remove {
                snaps.remove(i);
                snaps_changed = true;
            }
        }
        if widgets::section(ui, "History", |ui| {
            if ui.small_button("Clear").on_hover_text("Forget the steps (the settings stay)").clicked() {
                d.undo.clear();
                d.redo.clear();
            }
        }) {
            // Redo steps (undone, still there until the next change) show dimmed above.
            let mut states: Vec<&Params> = d.undo.iter().collect();
            states.push(&d.params);
            let redo: Vec<&Params> = d.redo.iter().rev().collect();
            for (k, p) in redo.iter().enumerate().rev() {
                let prev = if k == 0 { &d.params } else { redo[k - 1] };
                let r = ui.add_sized([ui.available_width(), 22.0], egui::Button::selectable(false, RichText::new(change_label(prev, p)).color(theme::text_dim())));
                if r.clicked() {
                    go_to = Some((*p).clone());
                }
            }
            for i in (0..states.len()).rev() {
                let label = if i == 0 { "Opened".to_string() } else { change_label(states[i - 1], states[i]) };
                let current = i == states.len() - 1;
                let r = ui.add_sized([ui.available_width(), 22.0], egui::Button::selectable(current, label));
                if r.hovered() && !current {
                    hovering = Some(states[i].clone());
                }
                if r.clicked() && !current {
                    step_back = Some(states.len() - 1 - i);
                }
            }
            ui.add_space(6.0);
            widgets::dim_text(ui, "Hover a step to preview it, click to go back to it.");
        }
        hover_preview(d, hovering);
        if let Some(n) = step_back {
            d.preview = None;
            for _ in 0..n {
                if let Some(p) = d.undo.pop() {
                    d.redo.push(std::mem::replace(&mut d.params, p));
                }
            }
            d.dirty = true;
            self.commit_develop();
        } else if let Some(p) = go_to {
            d.preview = None;
            if p != d.params {
                d.undo.push(std::mem::replace(&mut d.params, p));
                d.redo.clear();
                d.dirty = true;
            }
            self.commit_develop();
        }
        if snaps_changed {
            save_snapshots(&self.catalog, id, &snaps);
        }
    }

    /// Ctrl+N in Edit.
    pub(super) fn new_snapshot(&mut self) {
        let Some(d) = &self.dev else { return };
        let mut snaps = load_snapshots(&self.catalog, d.id);
        snaps.push((format!("Snapshot {}", snaps.len() + 1), d.params.clone()));
        save_snapshots(&self.catalog, d.id, &snaps);
        self.status = format!("Saved Snapshot {}", snaps.len());
    }

    // ---------------------------------------------------------- virtual copies

    /// Ctrl+': another version of the selected photo, starting from its current settings.
    pub(super) fn create_virtual_copy(&mut self) {
        let Some(id) = self.selected else { return };
        self.commit_develop();
        let params = self.params_of(id).to_text();
        match self.catalog.create_virtual_copy(id, &params) {
            Ok(new) => {
                self.reload_records();
                if let Some(&pos) = self.pos_of.get(&new) {
                    self.select_pos(pos);
                }
                self.refresh_edited_thumbs(&[new]);
                self.status = "Made a virtual copy: edit it without changing the original".into();
            }
            Err(e) => self.status = format!("Couldn't make a copy: {e}"),
        }
    }

    pub(super) fn remove_virtual_copy(&mut self, id: i64) {
        if id >= 0 {
            return;
        }
        if self.dev.as_ref().is_some_and(|d| d.id == id) {
            self.dev = None;
        }
        let pos = self.pos_of.get(&id).copied().unwrap_or(0);
        let _ = self.catalog.remove_virtual_copy(id);
        self.edited_thumbs.remove(&id);
        if self.selected == Some(id) {
            self.selected = None;
        }
        self.reload_records();
        self.select_pos(pos.saturating_sub(1));
        self.status = "Removed the virtual copy".into();
    }

    // ---------------------------------------------------------- reference view

    /// Shift+R: shows the reference photo beside the one being edited (set it with a
    /// right-click in the filmstrip; at first it's the photo edited before this one).
    pub(super) fn toggle_reference(&mut self) {
        if self.reference.take().is_some() {
            return;
        }
        let cur = self.dev.as_ref().map(|d| d.id);
        let id = self.reference_id.or(self.last_edit.as_ref().map(|e| e.0)).filter(|id| Some(*id) != cur);
        match id {
            Some(id) => self.set_reference(id),
            None => self.status = "Right-click a photo in the filmstrip and choose Set as Reference".into(),
        }
    }

    pub(super) fn set_reference(&mut self, id: i64) {
        let Some(r) = self.records.iter().find(|r| r.id == id) else { return };
        self.reference_id = Some(id);
        let (path, params, ctx) = (r.path.clone(), self.params_of(id), self.egui_ctx.clone());
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            let img = lumen_develop::load(&path, 1600).ok().map(|img| {
                let (w, h) = lumen_develop::output_size(&img, &params);
                let mut buf = vec![0u8; (w * h * 4) as usize];
                lumen_develop::render(&img, &params, &mut buf);
                ColorImage::from_rgba_unmultiplied([w as usize, h as usize], &buf)
            });
            let _ = tx.send(img);
            ctx.request_repaint();
        });
        self.reference = Some(Reference { id, tex: None, rx: Some(rx) });
    }

    /// Draws the reference photo in `area` (the left half of the Edit view).
    pub(super) fn reference_view(&mut self, ui: &mut egui::Ui, area: Rect) {
        let name = self.reference.as_ref().and_then(|r| self.records.iter().find(|x| x.id == r.id)).map(|r| r.file_name.clone()).unwrap_or_default();
        let Some(rf) = &mut self.reference else { return };
        if let Some(rx) = &rf.rx {
            if let Ok(img) = rx.try_recv() {
                rf.rx = None;
                rf.tex = img.map(|c| ui.ctx().load_texture(format!("reference-{}", rf.id), c, TextureOptions::LINEAR));
            }
        }
        let p = ui.painter_at(area);
        match &rf.tex {
            Some(t) => {
                let r = fit(t.resolution_vec2(), area.shrink(8.0));
                p.image(t.id(), r, UV, Color32::WHITE);
            }
            None if rf.rx.is_some() => {
                p.text(area.center(), egui::Align2::CENTER_CENTER, "Loading…", FontId::proportional(13.0), theme::text_dim());
            }
            None => {
                p.text(area.center(), egui::Align2::CENTER_CENTER, "Can't open the reference photo", FontId::proportional(13.0), theme::text_dim());
            }
        }
        pill(&p, area.left_top() + vec2(14.0, 14.0), false, &format!("Reference  ·  {name}"), Color32::from_black_alpha(170));
        p.line_segment([area.right_top(), area.right_bottom()], egui::Stroke::new(1.0, theme::separator()));
    }
}

/// Shows `p` on the photo while hovering (None = back to the real settings).
fn hover_preview(d: &mut super::develop::DevState, p: Option<Params>) {
    if d.preview != p {
        d.preview = p;
        d.dirty = true;
    }
}
