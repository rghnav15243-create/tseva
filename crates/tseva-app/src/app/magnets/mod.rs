//! The Magnets tab: turn photos into fridge magnets (frame, crop, quality check) and print
//! them on sheets. State and shared logic live here; the screens are in the other files:
//! grid.rs (all magnets), crop.rs, frame.rs (frame editor), layout_ui.rs (sheets, export,
//! printing) and event.rs (live at an event, with a hot folder).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, ColorImage, RichText, TextureHandle, TextureOptions};

use super::{TsevaApp, View};
use crate::theme;
use crate::widgets;

mod bidi;
mod crop;
pub mod color;
pub mod engine;
mod elements;
mod event;
mod event_extra;
mod event_ui;
mod fonts;
mod frame;
mod grid;
mod ingest;
mod kiosk;
mod layout_ui;
mod operator;
mod orders;
mod printq;
pub mod lut;
pub mod project;
pub mod qc;
mod qr;
mod shapes;
mod templates;
pub mod render;
mod reports;
mod upload;

use engine::{Analysis, Engine, Out, Prio, Task};
use project::{Frame, FrameLib, Magnet, PhotoKey, Prefs, Project, Settings, Status};
use qc::Warning;
use render::{Part, Spec};

/// Slots (texture ids) above this are the editors' own pictures, not magnets.
const EDITOR_SLOT: u64 = u64::MAX - 100;

#[derive(PartialEq, Clone, Copy, Debug)]
pub enum Tab {
    Grid,
    Crop,
    Frames,
    Print,
    Event,
}

const TABS: [(Tab, &str); 5] = [(Tab::Grid, "Magnets"), (Tab::Crop, "Crop"), (Tab::Frames, "Frames"), (Tab::Print, "Print"), (Tab::Event, "Event")];

#[derive(PartialEq, Clone, Copy, Debug)]
pub enum Filter {
    All,
    Needs,
    Ready,
    Warnings,
    Unframed,
}

impl Filter {
    pub const ALL: [(Filter, &'static str); 5] = [(Filter::All, "All"), (Filter::Needs, "Needs editing"), (Filter::Ready, "Ready"), (Filter::Warnings, "Warnings"), (Filter::Unframed, "Unframed")];
}

pub enum HostReq {
    AddSelected,
}

/// A finished picture on the GPU.
pub struct Tex {
    pub rev: u64,
    pub w: u32,
    pub hs: Vec<TextureHandle>,
    pub used: u64,
}

struct Snap {
    project: Project,
    lib: FrameLib,
}

enum PromptKind {
    NewProject,
    Rename,
    SaveTemplate,
    FrameName(u64),
    ConfirmDelete,
}

struct Prompt {
    kind: PromptKind,
    text: String,
}

pub struct MagnetsUi {
    pub data: PathBuf,
    pub project: Project,
    pub lib: FrameLib,
    pub prefs: Prefs,
    pub tab: Tab,
    pub sel: HashSet<u64>,
    pub cur: Option<u64>,
    anchor: Option<u64>,
    pub engine: Engine,
    pub tex: HashMap<u64, Tex>,
    pub requested: HashMap<u64, (u64, u32)>,
    rev_global: u64,
    rev_m: HashMap<u64, u64>,
    counter: u64,
    pub analyses: HashMap<u64, (PhotoKey, Analysis)>,
    asked: HashSet<PhotoKey>,
    pub failed: HashSet<u64>,
    warn_cache: HashMap<u64, (u64, Vec<Warning>)>,
    dupes: HashSet<u64>,
    dupes_dirty: bool,
    undo: Vec<(String, Snap, Instant)>,
    redo: Vec<Snap>,
    committed: Snap,
    pending: Option<String>,
    dirty_at: Option<Instant>,
    lib_dirty: bool,
    pub filter: Filter,
    pub search: String,
    pub status: String,
    prompt: Option<Prompt>,
    pub clip: Option<(Option<u64>, Option<Frame>, Option<Settings>, bool)>,
    pub crop: crop::CropState,
    pub frame: frame::FrameState,
    pub layout: layout_ui::LayoutState,
    pub event: event::EventState,
    pub frames_seen: u64,
    models: Arc<OnceLock<Option<Arc<tseva_ai::Models>>>>,
    pub unit_cm: bool,
    reqs: Vec<HostReq>,
    pub ctx: egui::Context,
    tick: u64,
    sigs: HashMap<u64, (u64, u64)>,
}

impl MagnetsUi {
    pub fn new(ctx: &egui::Context, data: PathBuf, models: Arc<OnceLock<Option<Arc<tseva_ai::Models>>>>) -> Self {
        let prefs = Prefs::load(&data);
        let lib = FrameLib::load(&project::dir(&data));
        let project = project::load_project(&project::project_path(&data, &prefs.last_project)).unwrap_or_default();
        let snap = Snap { project: project.clone(), lib: lib.clone() };
        let mut m = Self {
            engine: Engine::new(ctx.clone(), models.clone()),
            data,
            project,
            lib,
            prefs,
            tab: Tab::Grid,
            sel: HashSet::new(),
            cur: None,
            anchor: None,
            tex: HashMap::new(),
            requested: HashMap::new(),
            rev_global: 1,
            rev_m: HashMap::new(),
            counter: 1,
            analyses: HashMap::new(),
            asked: HashSet::new(),
            failed: HashSet::new(),
            warn_cache: HashMap::new(),
            dupes: HashSet::new(),
            dupes_dirty: true,
            undo: Vec::new(),
            redo: Vec::new(),
            committed: snap,
            pending: None,
            dirty_at: None,
            lib_dirty: false,
            filter: Filter::All,
            search: String::new(),
            status: String::new(),
            prompt: None,
            clip: None,
            crop: Default::default(),
            frame: Default::default(),
            layout: Default::default(),
            event: Default::default(),
            frames_seen: 0,
            models,
            unit_cm: true,
            reqs: Vec::new(),
            ctx: ctx.clone(),
            tick: 0,
            sigs: HashMap::new(),
        };
        m.event.sync_from(&m.project);
        if m.project.ev.on {
            m.tab = Tab::Event;
        }
        m
    }

    // ------------------------------------------------------------ revisions and undo

    pub fn next(&mut self) -> u64 {
        self.counter += 1;
        self.counter
    }

    /// The version of a magnet's look: any change gives a bigger number.
    pub fn rev(&self, uid: u64) -> u64 {
        self.rev_global.max(self.rev_m.get(&uid).copied().unwrap_or(0))
    }

    /// One magnet changed.
    pub fn touch(&mut self, uid: u64) {
        let r = self.next();
        self.rev_m.insert(uid, r);
        self.retarget(uid);
    }

    /// Everything may look different (frame edited, settings changed, undo).
    pub fn touch_all(&mut self) {
        self.rev_global = self.next();
        let uids: Vec<u64> = self.project.magnets.iter().filter(|m| m.crop.auto).map(|m| m.uid).collect();
        for u in uids {
            self.retarget(u);
        }
    }

    /// An automatic crop follows the photo area and the faces.
    fn retarget(&mut self, uid: u64) {
        let Some(m) = self.project.get(uid) else { return };
        if !m.crop.auto {
            return;
        }
        let area = self.area_of(m);
        let a = self.analysis_of(m).cloned();
        let c = qc::auto_crop(a.as_ref(), &m.crop, area);
        if let Some(m) = self.project.get_mut(uid) {
            m.crop = c;
        }
    }

    /// Call after any edit: it becomes one undo step and is saved shortly after.
    pub fn changed(&mut self, label: &str) {
        self.pending = Some(label.to_string());
        self.dupes_dirty = true;
    }

    fn finish_frame(&mut self) {
        if let Some(label) = self.pending.take() {
            let now = Instant::now();
            let merge = self.undo.last().is_some_and(|(l, _, t)| *l == label && now.duration_since(*t) < Duration::from_millis(900));
            if !merge {
                let old = std::mem::replace(&mut self.committed, Snap { project: self.project.clone(), lib: self.lib.clone() });
                self.undo.push((label, old, now));
                if self.undo.len() > 60 {
                    self.undo.remove(0);
                }
            } else {
                self.committed = Snap { project: self.project.clone(), lib: self.lib.clone() };
                if let Some(l) = self.undo.last_mut() {
                    l.2 = now;
                }
            }
            self.redo.clear();
            self.dirty_at = Some(now);
        }
        if self.dirty_at.is_some_and(|t| t.elapsed() > Duration::from_millis(700)) {
            self.save_now();
        }
    }

    pub fn save_now(&mut self) {
        self.dirty_at = None;
        project::save_project(&self.data, &self.project);
        if std::mem::take(&mut self.lib_dirty) {
            self.lib.save(&project::dir(&self.data));
        }
        self.prefs.last_project = self.project.name.clone();
        self.prefs.save(&self.data);
    }

    pub fn lib_changed(&mut self) {
        self.lib_dirty = true;
    }

    pub fn undo(&mut self) {
        let Some((label, snap, _)) = self.undo.pop() else { return };
        let now = Snap { project: self.project.clone(), lib: self.lib.clone() };
        self.redo.push(now);
        self.restore(snap);
        self.status = format!("Undid {}", label.to_lowercase());
    }

    pub fn redo(&mut self) {
        let Some(snap) = self.redo.pop() else { return };
        let now = Snap { project: self.project.clone(), lib: self.lib.clone() };
        self.undo.push(("Redo".into(), now, Instant::now() - Duration::from_secs(5)));
        self.restore(snap);
        self.status = "Redid".into();
    }

    fn restore(&mut self, s: Snap) {
        self.lib_dirty = self.lib_dirty || s.lib != self.lib;
        self.project = s.project;
        self.lib = s.lib;
        self.committed = Snap { project: self.project.clone(), lib: self.lib.clone() };
        self.sel.retain(|u| self.project.index(*u).is_some());
        if self.cur.is_some_and(|u| self.project.index(u).is_none()) {
            self.cur = None;
        }
        self.dirty_at = Some(Instant::now());
        self.dupes_dirty = true;
        self.touch_all();
    }

    // ------------------------------------------------------------ lookups

    pub fn frame_of<'a>(&'a self, m: &'a Magnet) -> Option<&'a Frame> {
        render::frame_of(m, &self.lib)
    }

    /// The photo area on the magnet (mm).
    pub fn area_of(&self, m: &Magnet) -> (f32, f32, f32, f32) {
        let s = self.project.settings_of(m);
        let size = s.size();
        match self.frame_of(m).map(|f| render::scale_frame(f, size)).and_then(|l| l.into_iter().find(|l| l.visible && matches!(l.kind, project::Kind::Photo { .. }))) {
            Some(l) => (l.x, l.y, l.w, l.h),
            None => (-s.bleed, -s.bleed, size.0 + 2.0 * s.bleed, size.1 + 2.0 * s.bleed),
        }
    }

    pub fn analysis_of(&self, m: &Magnet) -> Option<&Analysis> {
        self.analyses.get(&m.uid).filter(|(k, _)| *k == m.photo_key()).map(|(_, a)| a)
    }

    pub fn spec(&self, uid: u64, with_bleed: bool, part: Part) -> Option<Spec> {
        let m = self.project.get(uid)?;
        Some(Spec::new(&self.project, m, &self.lib, with_bleed, part))
    }

    pub fn warnings(&mut self, uid: u64) -> Vec<Warning> {
        self.refresh_dupes();
        let rev = self.rev(uid);
        if let Some((r, w)) = self.warn_cache.get(&uid) {
            if *r == rev {
                return w.clone();
            }
        }
        let Some(m) = self.project.get(uid) else { return Vec::new() };
        let s = self.project.settings_of(m);
        let w = qc::check(&qc::Inputs {
            magnet: m,
            settings: &s,
            analysis: self.analysis_of(m),
            area: self.area_of(m),
            has_frame: self.frame_of(m).is_some(),
            unreadable: self.failed.contains(&uid),
            duplicate: self.dupes.contains(&uid),
        });
        self.warn_cache.insert(uid, (rev, w.clone()));
        w
    }

    fn refresh_dupes(&mut self) {
        if !std::mem::take(&mut self.dupes_dirty) {
            return;
        }
        let mut seen: HashMap<(&str, &str), u64> = HashMap::new();
        let mut d = HashSet::new();
        for m in &self.project.magnets {
            if seen.insert((&m.path, &m.edit), m.uid).is_some() {
                d.insert(m.uid);
            }
        }
        if d != self.dupes {
            self.dupes = d;
            self.warn_cache.clear();
        }
    }

    /// The magnets the commands act on: the selection, else the current one.
    pub fn targets(&self) -> Vec<u64> {
        let v: Vec<u64> = self.project.magnets.iter().map(|m| m.uid).filter(|u| self.sel.contains(u)).collect();
        if v.is_empty() { self.cur.into_iter().collect() } else { v }
    }

    pub fn sheet_count(&mut self) -> usize {
        self.ensure_layout();
        self.layout.layout.sheets.len()
    }

    pub fn counters(&mut self) -> String {
        let (n, done) = self.project.counts();
        let sheets = self.sheet_count();
        format!("{n} magnets · {done} ready · {} to do · {sheets} sheets", n - done)
    }

    // ------------------------------------------------------------ photos

    pub fn add_photos(&mut self, files: Vec<(PathBuf, i64, String)>) -> Vec<u64> {
        let mut out = Vec::new();
        for (p, id, edit) in files {
            let uid = self.project.add(&p, id, edit);
            out.push(uid);
        }
        if let Some(&last) = out.last() {
            if self.cur.is_none() {
                self.cur = Some(last);
            }
            self.changed("Add photos");
        }
        out
    }

    fn handle_out(&mut self, ctx: &egui::Context) {
        for o in self.engine.poll() {
            match o {
                Out::Rendered { slot, rev, imgs } => {
                    let w = imgs.first().map_or(0, |i| i.width());
                    let hs = imgs
                        .iter()
                        .enumerate()
                        .map(|(i, img)| {
                            let c = ColorImage::from_rgba_unmultiplied([img.width() as usize, img.height() as usize], &tseva_develop::display::convert_rgba(img.as_raw()));
                            ctx.load_texture(format!("magnet-{slot}-{i}"), c, TextureOptions::LINEAR)
                        })
                        .collect();
                    // Only keep it if it is not older than what is shown.
                    if self.tex.get(&slot).is_none_or(|t| t.rev <= rev) {
                        self.tex.insert(slot, Tex { rev, w, hs, used: self.tick });
                    }
                    if self.requested.get(&slot).is_some_and(|r| r.0 == rev) {
                        self.requested.remove(&slot);
                    }
                }
                Out::Analysed { uid, photo, a } => {
                    if self.project.get(uid).is_some_and(|m| m.photo_key() == photo) {
                        self.analyses.insert(uid, (photo, a));
                        self.touch(uid);
                        self.refresh_land(uid);
                    }
                }
                Out::Loaded { photo, img } => {
                    self.crop.photo = Some((photo, img));
                    self.crop.asked = None;
                }
                Out::Failed { slot, uid, msg } => {
                    let u = if uid != 0 { uid } else { slot };
                    if self.project.index(u).is_some() {
                        self.failed.insert(u);
                        self.warn_cache.remove(&u);
                        self.status = format!("Cannot read {}: {msg}", self.project.get(u).map(|m| m.name.clone()).unwrap_or_default());
                    }
                    self.requested.remove(&slot);
                }
            }
        }
    }

    /// Queues the measuring of photos that have not been looked at.
    fn queue_analysis(&mut self) {
        let models_ready = self.models.get().is_some();
        let mut todo = Vec::new();
        for m in &self.project.magnets {
            let key = m.photo_key();
            let fresh = self.analyses.get(&m.uid).is_some_and(|(k, a)| *k == key && (a.faces_known || !models_ready));
            if !fresh && !self.failed.contains(&m.uid) && (!self.asked.contains(&key) || (models_ready && self.analyses.get(&m.uid).is_some_and(|(_, a)| !a.faces_known))) {
                todo.push((m.uid, key));
            }
        }
        for (uid, key) in todo.into_iter().take(40) {
            self.asked.insert(key.clone());
            // An analysis of the same photo for a copy of the magnet is reused.
            if let Some((_, a)) = self.analyses.values().find(|(k, a)| *k == key && (a.faces_known || !models_ready)).cloned() {
                self.analyses.insert(uid, (key, a));
                self.touch(uid);
                continue;
            }
            self.engine.push(Prio::Background, Task::Analyse { uid, photo: key });
        }
    }

    pub fn request(&mut self, slot: u64, rev: u64, spec: Spec, photo: Option<PhotoKey>, px: (u32, u32), parts: Vec<Part>, prio: Prio) {
        if self.requested.get(&slot).is_some_and(|r| *r == (rev, px.0)) {
            return;
        }
        self.requested.insert(slot, (rev, px.0));
        self.engine.push(prio, Task::Render { slot, rev, spec: Box::new(spec), photo, px, parts });
    }

    /// The picture of a magnet if it is up to date at roughly this width, else asks for it.
    pub fn preview(&mut self, uid: u64, w_px: u32, prio: Prio) -> Option<&Tex> {
        self.preview_with(uid, w_px, prio, false)
    }

    /// Like `preview`, but a bigger picture is fine too (several small views of one magnet
    /// next to a big one must not make the picture flip between sizes).
    pub fn preview_min(&mut self, uid: u64, w_px: u32, prio: Prio) -> Option<&Tex> {
        self.preview_with(uid, w_px, prio, true)
    }

    fn preview_with(&mut self, uid: u64, w_px: u32, prio: Prio, bigger_ok: bool) -> Option<&Tex> {
        let rev = self.rev(uid);
        let w = w_px.div_ceil(32) * 32;
        let fresh = self.tex.get(&uid).is_some_and(|t| t.rev >= rev && t.w >= w_px && (bigger_ok || t.w <= w * 2));
        if !fresh && !self.failed.contains(&uid) {
            if let (Some(spec), Some(m)) = (self.spec(uid, false, Part::All), self.project.get(uid)) {
                let aspect = spec.size.1 / spec.size.0;
                let photo = Some(m.photo_key());
                let px = (w, ((w as f32 * aspect).round() as u32).max(1));
                self.request(uid, rev, spec, photo, px, vec![Part::All], prio);
            }
        }
        let tick = self.tick;
        self.tex.get_mut(&uid).map(|t| {
            t.used = tick;
            &*t
        })
    }

    fn trim_textures(&mut self) {
        let grid: usize = self.tex.keys().filter(|k| **k < EDITOR_SLOT).count();
        if grid > 500 {
            let mut v: Vec<(u64, u64)> = self.tex.iter().filter(|(k, _)| **k < EDITOR_SLOT).map(|(k, t)| (*k, t.used)).collect();
            v.sort_by_key(|x| x.1);
            for (k, _) in v.into_iter().take(grid - 400) {
                self.tex.remove(&k);
            }
        }
    }

    // ------------------------------------------------------------ projects

    pub fn switch_project(&mut self, p: Project) {
        self.save_now();
        self.project = p;
        self.tex.clear();
        self.requested.clear();
        self.analyses.clear();
        self.asked.clear();
        self.failed.clear();
        self.warn_cache.clear();
        self.sel.clear();
        self.cur = self.project.magnets.first().map(|m| m.uid);
        self.undo.clear();
        self.redo.clear();
        self.committed = Snap { project: self.project.clone(), lib: self.lib.clone() };
        self.layout.layout = Default::default();
        self.layout.sig = 0;
        self.event.sync_from(&self.project);
        self.touch_all();
        self.dupes_dirty = true;
        self.prefs.last_project = self.project.name.clone();
        self.prefs.save(&self.data);
    }

    fn unique_name(&self, base: &str) -> String {
        let mut n = base.trim().to_string();
        let mut i = 2;
        while project::project_path(&self.data, &n).exists() {
            n = format!("{} {i}", base.trim());
            i += 1;
        }
        n
    }

    fn run_prompt(&mut self, kind: PromptKind, text: String) {
        match kind {
            PromptKind::NewProject => {
                let name = self.unique_name(&text);
                let p = Project { name, settings: self.project.settings.clone(), default_frame: self.project.default_frame, ..Default::default() };
                self.switch_project(p);
                self.changed("New project");
            }
            PromptKind::Rename => {
                let old = project::project_path(&self.data, &self.project.name);
                let name = self.unique_name(&text);
                self.project.name = name;
                let _ = std::fs::remove_file(old);
                self.changed("Rename project");
            }
            PromptKind::SaveTemplate => {
                let t = Project { name: text.clone(), magnets: Vec::new(), next_uid: 1, hot_folder: String::new(), ..self.project.clone() };
                project::write_json(&project::template_path(&self.data, &text), &t);
                self.status = format!("Saved template {text}");
            }
            PromptKind::FrameName(id) => {
                if let Some(f) = self.lib.get_mut(id) {
                    f.name = text;
                }
                self.lib_changed();
                self.changed("Rename frame");
            }
            PromptKind::ConfirmDelete => {
                let path = project::project_path(&self.data, &self.project.name);
                let _ = std::fs::remove_file(path);
                let other = project::list(&self.data, "projects").into_iter().find_map(|(_, p)| project::load_project(&p));
                self.dirty_at = None;
                let fresh = other.unwrap_or_default();
                // Not saved again under the deleted name.
                self.project = Project { name: "\u{0}".into(), ..Default::default() };
                self.switch_project(fresh);
            }
        }
    }

    fn project_menu(&mut self, ui: &mut egui::Ui) {
        let mut open: Option<PathBuf> = None;
        let mut prompt: Option<(PromptKind, String)> = None;
        let name = self.project.name.clone();
        ui.menu_button(RichText::new(format!("{name}  ▾")).size(13.5).color(theme::text()), |ui| {
            ui.set_min_width(230.0);
            if ui.button("New Project…").clicked() {
                prompt = Some((PromptKind::NewProject, "New project".into()));
                ui.close();
            }
            ui.menu_button("Open Recent", |ui| {
                for (n, p) in project::list(&self.data, "projects").into_iter().take(15) {
                    if ui.add(egui::Button::selectable(n == self.project.name, &n)).clicked() {
                        open = Some(p);
                        ui.close();
                    }
                }
            });
            ui.menu_button("New from Template", |ui| {
                let t = project::list(&self.data, "templates");
                if t.is_empty() {
                    widgets::dim_text(ui, "No templates yet");
                }
                for (n, p) in t {
                    if ui.button(&n).clicked() {
                        open = Some(p);
                        ui.close();
                    }
                }
            });
            ui.separator();
            if ui.button("Duplicate Project").clicked() {
                let mut p = self.project.clone();
                p.name = self.unique_name(&format!("{} copy", self.project.name));
                self.save_now();
                self.switch_project(p);
                self.changed("Duplicate project");
                ui.close();
            }
            if ui.button("Rename…").clicked() {
                prompt = Some((PromptKind::Rename, self.project.name.clone()));
                ui.close();
            }
            if ui.button("Save as Template…").on_hover_text("Keeps the size, frame and layout settings, not the photos").clicked() {
                prompt = Some((PromptKind::SaveTemplate, self.project.name.clone()));
                ui.close();
            }
            ui.separator();
            if ui.button("Delete Project…").clicked() {
                prompt = Some((PromptKind::ConfirmDelete, String::new()));
                ui.close();
            }
        });
        if let Some(p) = open {
            if let Some(mut proj) = project::load_project(&p) {
                // A template is opened as a new project of its own.
                if p.parent().is_some_and(|d| d.ends_with("templates")) {
                    proj.name = self.unique_name(&proj.name);
                    proj.date = project::today();
                }
                self.switch_project(proj);
                self.changed("Open project");
            }
        }
        if let Some((kind, text)) = prompt {
            self.prompt = Some(Prompt { kind, text });
        }
    }

    fn prompt_ui(&mut self, ctx: &egui::Context) {
        let Some(p) = &mut self.prompt else { return };
        let mut done: Option<bool> = None;
        let confirm = matches!(p.kind, PromptKind::ConfirmDelete);
        egui::Modal::new(egui::Id::unique("magnets_prompt")).show(ctx, |ui| {
            ui.set_width(340.0);
            if confirm {
                ui.label(RichText::new("Delete this project?").size(16.0).strong());
                ui.add_space(4.0);
                widgets::dim_text(ui, "The project file is deleted. Your photos are not touched.");
            } else {
                ui.label(RichText::new("Name").size(16.0).strong());
                let r = ui.add(egui::TextEdit::singleline(&mut p.text).desired_width(320.0));
                r.request_focus();
                if r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    done = Some(true);
                }
            }
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                let ok = ui.add_enabled(confirm || !p.text.trim().is_empty(), egui::Button::new(RichText::new(if confirm { "Delete" } else { "OK" }).color(Color32::WHITE)).fill(if confirm { theme::RED } else { theme::ACCENT }));
                if ok.clicked() {
                    done = Some(true);
                }
                if ui.button("Cancel").clicked() || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                    done = Some(false);
                }
            });
        });
        match done {
            Some(true) => {
                if let Some(p) = self.prompt.take() {
                    self.run_prompt(p.kind, p.text.trim().to_string());
                }
            }
            Some(false) => self.prompt = None,
            None => {}
        }
    }

    // ------------------------------------------------------------ the screen

    pub fn ui(&mut self, ctx: &egui::Context, root: &mut egui::Ui, selected_photos: usize) -> Vec<HostReq> {
        self.tick += 1;
        self.frames_seen += 1;
        self.handle_out(ctx);
        self.queue_analysis();
        self.trim_textures();
        self.poll_event(ctx);
        self.poll_job();
        self.keys(ctx);
        self.drop_files(ctx);

        let bar = egui::Frame::new().fill(theme::panel()).inner_margin(egui::Margin::symmetric(10, 5));
        egui::Panel::top("magnets_bar").frame(bar).show(root, |ui| self.top_bar(ctx, ui, selected_photos));
        let status = egui::Frame::new().fill(theme::panel()).inner_margin(egui::Margin::symmetric(10, 3));
        egui::Panel::bottom("magnets_status").frame(status).show(root, |ui| self.status_bar(ui));
        match self.tab {
            Tab::Grid => self.grid_tab(ctx, root),
            Tab::Crop => self.crop_tab(ctx, root),
            Tab::Frames => self.frame_tab(ctx, root),
            Tab::Print => self.print_tab(ctx, root),
            Tab::Event => self.event_tab(ctx, root),
        }
        self.prompt_ui(ctx);
        self.finish_frame();
        if self.engine.pending() > 0 || self.dirty_at.is_some() || self.event.active {
            ctx.request_repaint_after(Duration::from_millis(120));
        }
        std::mem::take(&mut self.reqs)
    }

    fn keys(&mut self, ctx: &egui::Context) {
        if ctx.egui_wants_keyboard_input() {
            return;
        }
        let (undo, redo, tab) = ctx.input(|i| {
            let c = i.modifiers.command;
            let undo = c && !i.modifiers.shift && i.key_pressed(egui::Key::Z);
            let redo = c && (i.key_pressed(egui::Key::Y) || (i.modifiers.shift && i.key_pressed(egui::Key::Z)));
            let tab = if c && !i.modifiers.shift {
                [egui::Key::Num1, egui::Key::Num2, egui::Key::Num3, egui::Key::Num4, egui::Key::Num5].iter().position(|k| i.key_pressed(*k))
            } else {
                None
            };
            (undo, redo, tab)
        });
        if undo {
            self.undo();
        }
        if redo {
            self.redo();
        }
        if let Some(t) = tab {
            self.tab = TABS[t].0;
        }
    }

    fn drop_files(&mut self, ctx: &egui::Context) {
        let files: Vec<PathBuf> = ctx.input(|i| i.raw.dropped_files.iter().filter_map(|f| Some(f.path().to_path_buf())).collect());
        if files.is_empty() {
            return;
        }
        let mut list = Vec::new();
        for f in files {
            if f.is_dir() {
                if let Ok(rd) = std::fs::read_dir(&f) {
                    let mut v: Vec<PathBuf> = rd.filter_map(|e| e.ok()).map(|e| e.path()).filter(|p| is_photo(p)).collect();
                    v.sort();
                    list.extend(v);
                }
            } else if is_photo(&f) {
                list.push(f);
            }
        }
        let n = list.len();
        self.add_photos(list.into_iter().map(|p| (p, 0, String::new())).collect());
        if n > 0 {
            self.status = format!("Added {n} photos");
        }
    }

    fn top_bar(&mut self, ctx: &egui::Context, ui: &mut egui::Ui, selected_photos: usize) {
        let _ = ctx;
        // Locked: only the event loop is left, nothing that changes or deletes.
        if self.event.locked && self.project.ev.on {
            self.tab = Tab::Event;
            ui.horizontal(|ui| {
                ui.set_min_height(30.0);
                widgets::dim_text(ui, "Locked. Press Unlock and enter the PIN to change anything.");
            });
            return;
        }
        ui.horizontal(|ui| {
            ui.set_min_height(30.0);
            self.project_menu(ui);
            widgets::vline(ui);
            let mut t = TABS.iter().position(|x| x.0 == self.tab).unwrap_or(0);
            if widgets::segmented(ui, &mut t, &TABS.map(|x| x.1)) {
                self.tab = TABS[t].0;
            }
            ui.add_space(8.0);
            let c = self.counters();
            widgets::dim_text(ui, c);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let label = if selected_photos > 0 { format!("Add Selected Photos ({selected_photos})") } else { "Add Selected Photos".to_string() };
                if ui
                    .add_enabled(selected_photos > 0, egui::Button::new(RichText::new(label).color(Color32::WHITE)).fill(theme::ACCENT))
                    .on_hover_text("Adds the photos selected in View, with their Edit adjustments")
                    .on_disabled_hover_text("Select photos in View first, or drop files here")
                    .clicked()
                {
                    self.reqs.push(HostReq::AddSelected);
                }
                if ui.button("Add Files…").on_hover_text("Pick photo files from disk (or drag them into the window)").clicked() {
                    if let Some(files) = rfd::FileDialog::new().add_filter("Photos", &PHOTO_EXT).pick_files() {
                        let n = files.len();
                        self.add_photos(files.into_iter().map(|p| (p, 0, String::new())).collect());
                        self.status = format!("Added {n} photos");
                    }
                }
            });
        });
    }

    fn status_bar(&mut self, ui: &mut egui::Ui) {
        let (n, done) = self.project.counts();
        ui.horizontal(|ui| {
            widgets::dim_text(ui, format!("{done} of {n} ready, {} left", n - done));
            if !self.status.is_empty() {
                widgets::vline(ui);
                widgets::dim_text(ui, self.status.clone());
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.add_enabled(!self.redo.is_empty(), egui::Button::new("Redo").small()).on_hover_text("Ctrl+Y").clicked() {
                    self.redo();
                }
                if ui.add_enabled(!self.undo.is_empty(), egui::Button::new("Undo").small()).on_hover_text("Ctrl+Z (magnet edits only)").clicked() {
                    self.undo();
                }
                if self.engine.pending() > 0 {
                    widgets::dim_text(ui, format!("Working… {}", self.engine.pending()));
                }
            });
        });
    }

    // ------------------------------------------------------------ settings editor

    /// Size, DPI, bleed, safe area, corners and background. Returns true when something changed.
    pub fn settings_ui(&mut self, ui: &mut egui::Ui, s: &mut Settings) -> bool {
        let mut changed = false;
        let before = s.clone();
        // The preset names are long ("7.4 × 10.5 cm (8 per A4)"): a row of their own, so the
        // panel never grows wider than the window gives it.
        let cur = project::PRESETS.iter().find(|p| (p.1 == s.w && p.2 == s.h) || (p.1 == s.h && p.2 == s.w)).map(|p| p.0).unwrap_or("Custom");
        egui::ComboBox::from_id_salt("mag_preset").width((ui.available_width() - 8.0).max(120.0)).selected_text(cur).show_ui(ui, |ui| {
            for p in project::PRESETS {
                if ui.selectable_label(cur == p.0, p.0).clicked() {
                    (s.w, s.h) = (p.1, p.2);
                }
            }
            let _ = ui.selectable_label(cur == "Custom", "Custom");
        });
        ui.horizontal(|ui| {
            ui.selectable_value(&mut s.landscape, false, "Portrait");
            ui.selectable_value(&mut s.landscape, true, "Landscape");
        });
        ui.horizontal(|ui| {
            let k = if self.unit_cm { 10.0 } else { 1.0 };
            let (mut w, mut h) = (s.w / k, s.h / k);
            let (dw, dh) = (w, h);
            let (lo, hi) = (20.0 / k, 300.0 / k);
            ui.add(egui::DragValue::new(&mut w).range(lo..=hi).speed(0.1 / k.sqrt()).max_decimals(1));
            ui.label("×");
            ui.add(egui::DragValue::new(&mut h).range(lo..=hi).speed(0.1 / k.sqrt()).max_decimals(1));
            if s.aspect_lock && (w - dw).abs() > 1e-4 && dw > 0.0 {
                h = dh * w / dw;
            } else if s.aspect_lock && (h - dh).abs() > 1e-4 && dh > 0.0 {
                w = dw * h / dh;
            }
            (s.w, s.h) = (w * k, h * k);
            if ui.selectable_label(self.unit_cm, "cm").clicked() {
                self.unit_cm = true;
            }
            if ui.selectable_label(!self.unit_cm, "mm").clicked() {
                self.unit_cm = false;
            }
            ui.checkbox(&mut s.aspect_lock, "Lock").on_hover_text("Keep the proportions when you change one side");
        });
        egui::Grid::new("mag_settings").num_columns(2).spacing([10.0, 4.0]).show(ui, |ui| {
            ui.label("DPI");
            ui.add(egui::DragValue::new(&mut s.dpi).range(72.0..=1200.0).speed(1.0).max_decimals(0));
            ui.end_row();
            ui.label("Bleed (mm)");
            ui.add(egui::DragValue::new(&mut s.bleed).range(0.0..=10.0).speed(0.1).max_decimals(1));
            ui.end_row();
            ui.label("Safe area (mm)");
            ui.add(egui::DragValue::new(&mut s.safe).range(0.0..=15.0).speed(0.1).max_decimals(1));
            ui.end_row();
            ui.label("Corner radius (mm)");
            ui.add(egui::DragValue::new(&mut s.radius).range(0.0..=30.0).speed(0.1).max_decimals(1));
            ui.end_row();
            ui.label("Background");
            ui.color_edit_button_srgb(&mut s.bg);
            ui.end_row();
        });
        widgets::dim_text(ui, s.describe());
        if *s != before {
            changed = true;
        }
        changed
    }
}

pub const PHOTO_EXT: [&str; 34] = [
    "jpg", "jpeg", "png", "tif", "tiff", "heic", "heif", "arw", "srf", "sr2", "cr3", "cr2", "crw", "dng", "nef", "nrw", "raf", "orf", "ori", "rw2", "raw", "rwl", "pef", "srw", "3fr", "fff", "iiq", "erf", "kdc", "dcr", "mrw", "mos", "mef", "gpr",
];

pub fn is_photo(p: &Path) -> bool {
    p.extension().is_some_and(|e| tseva_raw::is_photo_extension(&e.to_string_lossy()))
}

// ---------------------------------------------------------------- glue with the app

impl TsevaApp {
    pub(super) fn open_magnets(&mut self) {
        self.commit_develop();
        if self.mag.is_none() {
            self.mag = Some(MagnetsUi::new(&self.egui_ctx, self.data_dir.clone(), self.models.clone()));
        }
        if self.view != View::Magnets {
            self.view = View::Magnets;
        }
    }

    pub(super) fn magnets_frame(&mut self, ctx: &egui::Context, root: &mut egui::Ui) {
        let Some(mut m) = self.mag.take() else { return };
        let n = self.selection().len();
        if m.event.presets.is_empty() {
            m.event.presets = self.presets().iter().map(|p| (p.name.clone(), p.apply_iso(&tseva_develop::Params::default(), 0.0).to_text())).collect();
        }
        let reqs = m.ui(ctx, root, n);
        self.mag = Some(m);
        for r in reqs {
            match r {
                HostReq::AddSelected => self.magnets_add_selected(),
            }
        }
    }

    fn magnets_add_selected(&mut self) {
        let ids = self.selection();
        let mut files = Vec::new();
        for id in ids {
            let Some(r) = self.records.iter().find(|r| r.id == id) else { continue };
            if r.is_video() {
                continue;
            }
            let p = self.params_of(id);
            let edit = if p == tseva_develop::Params::default() { String::new() } else { p.to_text() };
            files.push((r.path.clone(), id, edit));
        }
        let n = files.len();
        if let Some(m) = &mut self.mag {
            m.add_photos(files);
            m.status = format!("Added {n} photo{}", if n == 1 { "" } else { "s" });
        }
    }

    /// Screenshot test hook: modes magnets, magnets-frame, magnets-crop, magnets-layout, magnets-event.
    /// Returns true when the picture is complete.
    pub(super) fn magnets_screenshot(&mut self, ctx: &egui::Context, mode: &str, frames: u32) -> bool {
        if !mode.starts_with("magnets") {
            return false;
        }
        if frames == 4 {
            let files: Vec<(PathBuf, i64, String)> = self.records.iter().filter(|r| !r.is_video()).take(12).map(|r| (r.path.clone(), r.id, String::new())).collect();
            self.open_magnets();
            if let Some(m) = &mut self.mag {
                m.demo(files, mode);
            }
        }
        if frames > 4 {
            return self.mag.as_ref().is_some_and(|m| m.demo_ready(frames));
        }
        let _ = ctx;
        false
    }
}

impl MagnetsUi {
    /// A demo project for screenshots: the photos with a frame each, some done, some not.
    fn demo(&mut self, files: Vec<(PathBuf, i64, String)>, mode: &str) {
        let mut p = Project { name: "Demo".into(), event: "Anna and Tom".into(), ..Default::default() };
        p.default_frame = self.lib.frames.get(1).map(|f| f.id);
        // The same few photos again and again, as a real event would have many.
        if files.is_empty() {
            return;
        }
        let n = files.len();
        let event = mode.starts_with("magnets-event");
        let total = if event { 12 } else { 14 };
        for i in 0..total {
            let (path, id, edit) = files[i % n].clone();
            let uid = p.add(&path, id, edit);
            let m = p.get_mut(uid).unwrap();
            m.frame = self.lib.frames.get(i % 3).map(|f| f.id);
            m.qty = 1 + (i % 3) as u32;
            m.status = if i % 3 == 0 { Status::Ready } else { Status::NeedsEditing };
            m.crop.zoom = 1.0 + (i % 4) as f32 * 0.15;
            m.crop.auto = false;
        }
        if let Some(m) = p.magnets.get_mut(5) {
            m.frame = None;
        }
        self.switch_project(p);
        self.tab = match mode {
            "magnets-frame" | "magnets-frame-template" | "magnets-frame-import" | "magnets-frame-editor" => Tab::Frames,
            "magnets-crop" | "magnets-crop-collage" | "magnets-crop-drop" => Tab::Crop,
            "magnets-layout" | "magnets-layout-tile" | "magnets-layout-puzzle" | "magnets-layout-shape" => Tab::Print,
            m if m.starts_with("magnets-event") => Tab::Event,
            _ => Tab::Grid,
        };
        if mode == "magnets-layout-tile" {
            self.project.layout.margins_on = false;
            self.project.layout.margins = [0.0; 4];
            self.project.layout.mode = project::PageMode::Tile;
            self.project.layout.grid = (4, 2);
            self.layout.sel_item = self.project.magnets.get(1).map(|m| m.uid);
        }
        if mode == "magnets-layout-puzzle" {
            self.project.layout.mode = project::PageMode::Puzzle;
            self.project.layout.grid = (2, 2);
            self.project.layout.puzzle_uid = self.project.magnets.get(1).map(|m| m.uid).unwrap_or(0);
        }
        if mode == "magnets-layout-shape" {
            self.project.settings.shape = project::ShapeKind::Ellipse;
            self.project.settings.w = 70.0;
            self.project.settings.h = 70.0;
            self.project.layout.paper = "Roll".into();
            self.project.layout.custom_w = 152.0;
            self.project.layout.custom_h = 105.0;
            self.project.layout.margins = [3.0; 4];
            self.project.layout.margins_on = true;
            self.project.layout.spacing = 3.0;
            self.project.layout.filename = true;
            self.project.layout.reg_ticks = true;
            self.project.layout.cut_lines = true;
        }
        if mode == "magnets-frame-template" || mode == "magnets-frame-import" || mode == "magnets-frame-editor" {
            self.project.settings.w = 105.0;
            self.project.settings.h = 74.0;
            self.project.date = "27.10.26".into();
            let t = templates::all().into_iter().find(|f| f.name == "Bar Mitzvah (landscape)");
            let mut id = t.map(|f| self.lib.add(f));
            if mode == "magnets-frame-import" {
                let up = std::path::Path::new(r"C:\Users\User\.claude\uploads\fa31fbff-1821-4c93-ac6b-94a248215068\c1cbb72a-image.png");
                if up.exists() {
                    self.import_frame_path(up);
                    self.accept_import();
                    id = self.frame.id;
                }
            }
            if let Some(id) = id {
                self.frame.open(id);
                if mode == "magnets-frame-editor" {
                    self.frame.demo_editor(self.lib.get(id));
                }
                for m in self.project.magnets.iter_mut() {
                    m.frame = Some(id);
                    m.caption = "נועם".into();
                }
            }
        }
        self.sel = self.project.magnets.iter().take(2).map(|m| m.uid).collect();
        self.cur = self.project.magnets.get(1).map(|m| m.uid);
        if mode == "magnets-crop-collage" || mode == "magnets-crop-drop" {
            if let Some(t) = templates::multi().into_iter().find(|f| f.name.starts_with("Collage")) {
                let id = self.lib.add(t);
                let other = self.project.magnets.get(2).map(|m| (m.path.clone(), m.edit.clone()));
                if let (Some(m), Some(o)) = (self.project.magnets.get_mut(1), other) {
                    m.frame = Some(id);
                    m.extra = vec![o];
                }
            }
            if mode == "magnets-crop-drop" {
                self.crop.demo_drag = self.project.magnets.get(3).map(|m| m.uid);
            }
        }
        if event {
            self.demo_event(mode);
        }
    }

    /// An event in full swing, for screenshots.
    fn demo_event(&mut self, mode: &str) {
        self.event.demo = true;
        let now = project::unix_secs();
        let e = &mut self.project.ev;
        e.on = mode != "magnets-event-setup";
        e.paper_loaded = 50;
        e.paper_used = 46;
        e.price = 4.0;
        e.show_price = true;
        e.started = now - 3 * 3600;
        e.made = 12;
        e.next_num = 13;
        e.big = mode == "magnets-event-big";
        e.folder = "D:/Event/incoming".into();
        for h in 0..4u64 {
            let magnets = 8 + (h as u32 * 5) % 9;
            e.log.push(project::PrintLog { t: now - (3 - h) * 3600 + 120, magnets, sheets: 2 + (h as u32 % 3), reprint: false, slots: magnets + 2, printer: "EPSON L8050 Series".into() });
        }
        e.reprints = 2;
        for (i, m) in self.project.magnets.iter_mut().enumerate() {
            m.num = i as u32 + 1;
            m.status = Status::Ready;
            m.crop.auto = true;
            match i {
                0..=5 => {
                    m.decision = 1;
                    m.printed_n = 1;
                    m.printed_at = now - (i as u64) * 240;
                    m.collected = i < 2;
                }
                6 | 7 => m.decision = 1,
                8 => m.decision = 2,
                _ => {}
            }
        }
        e.cost_paper = 1.0;
        e.cost_blank = 0.4;
        e.cost_ink = 0.5;
        e.watch = vec!["\\\\LAPTOP2\\drop".into()];
        e.printers = vec![
            project::PrinterRole { name: "EPSON L8050 Series".into(), w: 74.0, h: 105.0, paper: "A4".into() },
            project::PrinterRole { name: "EPSON L805".into(), w: 50.0, h: 50.0, paper: "A4".into() },
        ];
        e.policy = 1;
        e.house_text = "https://example.com/magnets".into();
        e.kiosk_approve = mode == "magnets-event-kiosk";
        for (i, m) in self.project.magnets.iter_mut().enumerate().take(6) {
            m.caption = ["Dana", "Noam", "דנה כהן", "Tom", "Anna", "Ben"][i].into();
            m.printed_n = if i == 1 { 2 } else { 1 };
            if i == 2 {
                m.spoiled = 1;
                m.spoil_reason = "Cut error".into();
                m.spoil_pending = true;
            }
            if i == 4 {
                m.source = "Guest upload".into();
            }
        }
        if mode == "magnets-event-report" {
            self.event.screen = event::Screen::Report;
        } else if mode == "magnets-event-sources" {
            self.event.screen = event::Screen::Sources;
            self.event.demo_sources = true;
            self.event.qr = qr::modules("http://192.168.1.20:8787/3f9a8c71d2e0b45a6c13/").unwrap_or_default();
        } else if mode == "magnets-event-kiosk" {
            self.event.screen = event::Screen::Kiosk;
            self.event.qr = qr::modules("http://192.168.1.20:8787/3f9a8c71d2e0b45a6c13/").unwrap_or_default();
        } else if mode == "magnets-event-costs" {
            self.event.screen = event::Screen::Costs;
        } else if mode == "magnets-event-history" {
            self.event.screen = event::Screen::History;
        } else if mode == "magnets-event-setup" {
            self.event.screen = event::Screen::Setup;
            self.event.prefilled = true;
        } else {
            self.event.screen = event::Screen::Live;
        }
        self.cur = self.project.magnets.get(10).map(|m| m.uid);
    }

    fn demo_ready(&self, frames: u32) -> bool {
        let wanted: Vec<u64> = match self.tab {
            Tab::Crop => vec![],
            Tab::Event if self.event.screen == event::Screen::Kiosk => self.kiosk_current().into_iter().collect(),
            Tab::Event if self.event.screen != event::Screen::Live => vec![],
            Tab::Event => self.cur.into_iter().collect(),
            _ => self.project.magnets.iter().take(8).map(|m| m.uid).collect(),
        };
        frames > 40 && self.engine.pending() == 0 && wanted.iter().all(|u| self.tex.contains_key(u)) && (self.tab != Tab::Crop || self.crop.photo.is_some())
    }
}
