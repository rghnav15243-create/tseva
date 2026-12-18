//! More Library organisation: keyword sets (Alt+1..9 apply a keyword, Alt+0 the next
//! set), Edit Capture Time, the target collection, and Auto-Stack by visual similarity
//! (fingerprints made in the background from the cached thumbnails).

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;

use eframe::egui::{self, vec2, Color32, RichText};
use tseva_catalog::Catalog;
use tseva_cull::{Fingerprint, Similarity};

use super::history::LibChange;
use super::library::{fmt_time, plural};
use super::TsevaApp;
use crate::theme;
use crate::widgets;

const SET_PREFIX: &str = "keyword_set:";
const SET_ACTIVE: &str = "keyword_set_active";
const SETS_MADE: &str = "keyword_sets_made";

/// Library commands from menus, panels and keys (Action::Lib).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum LibAction {
    /// F7: the Folders panel.
    FoldersPanel,
    /// Alt+1..9: the keyword in that slot of the active set, on or off.
    KeywordSlot(u8),
    /// Alt+0.
    NextKeywordSet,
    ChooseKeywordSet(usize),
    EditKeywordSet,
    NewKeywordSet,
    CaptureTime,
    AutoStackSimilar(Similarity),
    /// Auto-Stack by Capture Time: also require this similarity (None: time only).
    StackSimilarity(Option<Similarity>),
}

// ---------------------------------------------------------------- keyword sets

/// A named set of up to nine keywords.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct KeywordSet {
    pub name: String,
    pub words: [String; 9],
}

impl KeywordSet {
    fn new(name: &str, words: &[&str]) -> Self {
        let mut w: [String; 9] = Default::default();
        for (slot, word) in w.iter_mut().zip(words) {
            *slot = word.to_string();
        }
        Self { name: name.into(), words: w }
    }

    fn to_text(&self) -> String {
        self.words.join("\n")
    }

    fn from_text(name: &str, text: &str) -> Self {
        let words: Vec<&str> = text.split('\n').map(str::trim).collect();
        Self::new(name, &words)
    }
}

/// The keyword sets in the catalog (three starter sets the first time) and the active one.
pub(super) fn load_keyword_sets(c: &Catalog) -> (Vec<KeywordSet>, usize) {
    if c.setting(SETS_MADE).ok().flatten().is_none() {
        let starters = [
            KeywordSet::new("Outdoor Photography", &["Landscape", "Wildlife", "Nature", "Spring", "Summer", "Autumn", "Winter", "Sunset", "Water"]),
            KeywordSet::new("Portrait Photography", &["Portrait", "Family", "Children", "Couple", "Group", "Candid", "Studio", "Black & White", "Headshot"]),
            KeywordSet::new("Wedding Photography", &["Wedding", "Ceremony", "Reception", "Bride", "Groom", "Family", "Details", "Getting Ready", "Dancing"]),
        ];
        for s in &starters {
            let _ = c.set_setting(&format!("{SET_PREFIX}{}", s.name), &s.to_text());
        }
        let _ = c.set_setting(SETS_MADE, "1");
    }
    let sets: Vec<KeywordSet> = c.settings_with_prefix(SET_PREFIX).unwrap_or_default().iter().map(|(n, t)| KeywordSet::from_text(n, t)).collect();
    let active = c.setting(SET_ACTIVE).ok().flatten().and_then(|n| sets.iter().position(|s| s.name == n)).unwrap_or(0);
    (sets, active)
}

/// The keyword set editor (Edit / New Keyword Set).
pub(super) struct KeywordSetDialog {
    /// The set's name before editing (None: a new set).
    pub old_name: Option<String>,
    pub set: KeywordSet,
}

// ---------------------------------------------------------------- capture time

/// Edit Capture Time: shift by an offset, or set a time.
pub(super) struct CaptureDialog {
    /// 0: shift by an offset; 1: set the active photo's time, the others shift with it
    /// (as Lightroom does); 2: give every photo exactly this time.
    pub mode: u8,
    pub days: i64,
    pub hours: i64,
    pub minutes: i64,
    pub seconds: i64,
    pub text: String,
    pub photos: Vec<i64>,
    pub active: i64,
}

impl CaptureDialog {
    fn offset(&self) -> i64 {
        ((self.days * 24 + self.hours) * 60 + self.minutes) * 60 + self.seconds
    }

    /// New time of a photo taken at `t`, if the dialog's values are valid.
    fn new_time(&self, t: i64, active_t: i64) -> Option<i64> {
        match self.mode {
            0 => Some(t + self.offset()),
            1 => Some(t + tseva_catalog::parse_capture_time(&self.text)? - active_t),
            _ => tseva_catalog::parse_capture_time(&self.text),
        }
    }
}

// ---------------------------------------------------------------- auto-stack by similarity

/// What to stack once the fingerprints are ready.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum StackRequest {
    /// Within this many seconds and alike.
    Time(i64, Similarity),
    /// Alike, any time apart.
    Similar(Similarity),
}

/// Fingerprints being made in the background (progress in the status line).
pub(super) struct FingerprintJob {
    rx: Receiver<(i64, i64, Option<Fingerprint>)>,
    cancel: Arc<AtomicBool>,
    done: usize,
    total: usize,
    then: StackRequest,
    made: Vec<(i64, i64, Fingerprint)>,
}

impl Drop for FingerprintJob {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

pub(super) fn similarity_tip(l: Similarity) -> &'static str {
    match l {
        Similarity::Loose => "Same scene; small changes in framing or light are fine",
        Similarity::Normal => "Same shot, as in a burst",
        Similarity::Strict => "Practically the same frame",
    }
}

impl TsevaApp {
    pub(super) fn run_lib_action(&mut self, ctx: &egui::Context, a: LibAction) {
        match a {
            LibAction::FoldersPanel => {
                self.lib.show_folders = !self.lib.show_folders;
                let _ = self.catalog.set_setting("show_folders", if self.lib.show_folders { "1" } else { "0" });
                if self.lib.show_folders {
                    // Folders may have appeared or vanished on disk since.
                    self.lib.reload_folders(&self.catalog);
                    if !matches!(self.view, super::View::Grid | super::View::Loupe) {
                        self.apply(ctx, super::Action::Library);
                    }
                }
            }
            LibAction::KeywordSlot(n) => self.apply_keyword_slot(n),
            LibAction::NextKeywordSet => {
                if !self.lib.kw_sets.is_empty() {
                    self.choose_keyword_set((self.lib.kw_set_active + 1) % self.lib.kw_sets.len());
                }
            }
            LibAction::ChooseKeywordSet(i) => self.choose_keyword_set(i),
            LibAction::EditKeywordSet => {
                if let Some(set) = self.lib.kw_sets.get(self.lib.kw_set_active) {
                    self.lib.kw_set_dialog = Some(KeywordSetDialog { old_name: Some(set.name.clone()), set: set.clone() });
                }
            }
            LibAction::NewKeywordSet => self.lib.kw_set_dialog = Some(KeywordSetDialog { old_name: None, set: KeywordSet::new("", &[]) }),
            LibAction::CaptureTime => self.open_capture_dialog(),
            LibAction::AutoStackSimilar(l) => self.start_auto_stack(StackRequest::Similar(l)),
            LibAction::StackSimilarity(l) => {
                self.lib.stack_similarity = l;
                let _ = match l {
                    Some(l) => self.catalog.set_setting("autostack_similarity", l.label()),
                    None => self.catalog.delete_setting("autostack_similarity"),
                };
                self.status = match l {
                    Some(l) => format!("Auto-Stack by Capture Time now also needs a {} similar look", l.label().to_lowercase()),
                    None => "Auto-Stack by Capture Time looks at the time only".into(),
                };
            }
        }
    }

    /// Dialogs of this module (drawn every frame; each returns at once when closed).
    pub(super) fn organize_dialogs_ui(&mut self, ctx: &egui::Context) {
        self.capture_dialog_ui(ctx);
        self.keyword_set_dialog_ui(ctx);
    }

    // ------------------------------------------------------------ keyword sets

    fn choose_keyword_set(&mut self, i: usize) {
        let Some(set) = self.lib.kw_sets.get(i) else { return };
        self.lib.kw_set_active = i;
        let _ = self.catalog.set_setting(SET_ACTIVE, &set.name);
        let words: Vec<String> = set.words.iter().enumerate().filter(|(_, w)| !w.is_empty()).map(|(i, w)| format!("{} {w}", i + 1)).collect();
        self.status = format!("Keyword set {}: {} (Alt+1–9)", set.name, words.join(", "));
    }

    /// Alt+n: adds the keyword in slot n of the active set to the selected photos, or
    /// removes it if they all have it.
    fn apply_keyword_slot(&mut self, n: u8) {
        let Some(set) = self.lib.kw_sets.get(self.lib.kw_set_active) else { return };
        let word = set.words.get(n as usize - 1).cloned().unwrap_or_default();
        if word.is_empty() {
            self.status = format!("Slot {n} of {} is empty (Library > Keyword Sets > Edit Keyword Set)", set.name);
            return;
        }
        self.toggle_keyword(&word);
    }

    fn toggle_keyword(&mut self, word: &str) {
        let sel = self.selection();
        if sel.is_empty() {
            return;
        }
        let all_have = sel.iter().all(|id| self.lib.keywords.get(id).is_some_and(|k| k.iter().any(|k| k.eq_ignore_ascii_case(word))));
        if all_have {
            self.remove_keywords(&sel, &[word.to_string()]);
        } else {
            self.add_keywords(&sel, &[word.to_string()]);
        }
    }

    /// The Keyword Set section of the metadata panel: pick a set, click a keyword to put
    /// it on (or take it off) the selected photos. `have`: the active photo's keywords.
    pub(super) fn keyword_set_ui(&mut self, ui: &mut egui::Ui, have: &[String]) -> Option<LibAction> {
        let mut out = None;
        let mut toggle = None;
        if self.lib.kw_sets.is_empty() {
            widgets::dim_text(ui, "No keyword sets");
        } else {
            let names: Vec<String> = self.lib.kw_sets.iter().map(|s| s.name.clone()).collect();
            let mut pick = self.lib.kw_set_active.min(names.len() - 1);
            egui::ComboBox::from_id_salt("kw_set").width(ui.available_width() - 8.0).selected_text(&names[pick]).show_ui(ui, |ui| {
                for (i, n) in names.iter().enumerate() {
                    ui.selectable_value(&mut pick, i, n);
                }
            });
            if pick != self.lib.kw_set_active {
                out = Some(LibAction::ChooseKeywordSet(pick));
            }
            let set = &self.lib.kw_sets[self.lib.kw_set_active.min(names.len() - 1)];
            let w = (ui.available_width() - 8.0) / 3.0;
            egui::Grid::new("kw_set_grid").num_columns(3).spacing(vec2(4.0, 4.0)).show(ui, |ui| {
                for (i, word) in set.words.iter().enumerate() {
                    let on = !word.is_empty() && have.iter().any(|k| k.eq_ignore_ascii_case(word));
                    let text = if word.is_empty() { RichText::new("–").color(theme::text_dim()) } else { RichText::new(word.as_str()).size(12.0) };
                    let b = egui::Button::selectable(on, text).min_size(vec2(w, 22.0));
                    let resp = ui.add_enabled(!word.is_empty(), b).on_hover_text(format!("Alt+{}: put on or take off the selected photos", i + 1));
                    if resp.clicked() {
                        toggle = Some(word.clone());
                    }
                    if i % 3 == 2 {
                        ui.end_row();
                    }
                }
            });
        }
        ui.horizontal(|ui| {
            if ui.small_button("Edit Set…").clicked() {
                out = Some(LibAction::EditKeywordSet);
            }
            if ui.small_button("New Set…").clicked() {
                out = Some(LibAction::NewKeywordSet);
            }
            widgets::dim_text(ui, "Alt+0 next set");
        });
        if let Some(w) = toggle {
            self.toggle_keyword(&w);
        }
        out
    }

    fn keyword_set_dialog_ui(&mut self, ctx: &egui::Context) {
        let Some(d) = &mut self.lib.kw_set_dialog else { return };
        let mut done: Option<u8> = None; // 0 cancel, 1 save, 2 delete
        let taken = |n: &str| self.lib.kw_sets.iter().any(|s| s.name.eq_ignore_ascii_case(n.trim())) && d.old_name.as_deref().is_none_or(|o| !o.eq_ignore_ascii_case(n.trim()));
        let name_taken = taken(&d.set.name);
        egui::Modal::new(egui::Id::unique("kw_set_dialog")).show(ctx, |ui| {
            ui.set_width(380.0);
            ui.label(RichText::new(if d.old_name.is_some() { "Edit Keyword Set" } else { "New Keyword Set" }).size(16.0).strong());
            widgets::dim_text(ui, "Alt+1 to Alt+9 put these keywords on the selected photos.");
            ui.add_space(8.0);
            ui.add(egui::TextEdit::singleline(&mut d.set.name).hint_text("Set name").desired_width(f32::INFINITY));
            if name_taken {
                ui.label(RichText::new("There is already a set with this name").size(12.0).color(Color32::from_rgb(230, 120, 90)));
            }
            ui.add_space(6.0);
            egui::Grid::new("kw_set_edit").num_columns(2).spacing(vec2(8.0, 4.0)).show(ui, |ui| {
                for (i, w) in d.set.words.iter_mut().enumerate() {
                    ui.label(RichText::new(format!("Alt+{}", i + 1)).size(12.0).color(theme::text_dim()));
                    ui.add(egui::TextEdit::singleline(w).desired_width(280.0));
                    ui.end_row();
                }
            });
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                if d.old_name.is_some() && ui.add(egui::Button::new("Delete Set").min_size(vec2(90.0, 28.0))).clicked() {
                    done = Some(2);
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let ok = !d.set.name.trim().is_empty() && !name_taken;
                    if ui.add_enabled(ok, egui::Button::new(RichText::new("Save").color(Color32::WHITE)).fill(theme::ACCENT).min_size(vec2(84.0, 28.0))).clicked() {
                        done = Some(1);
                    }
                    if ui.add(egui::Button::new("Cancel").min_size(vec2(80.0, 28.0))).clicked() || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                        done = Some(0);
                    }
                });
            });
        });
        let Some(done) = done else { return };
        let d = self.lib.kw_set_dialog.take().unwrap();
        if done == 0 {
            return;
        }
        if let Some(old) = &d.old_name {
            let _ = self.catalog.delete_setting(&format!("{SET_PREFIX}{old}"));
        }
        let mut name = d.set.name.trim().to_string();
        if done == 1 {
            let mut set = d.set.clone();
            set.name = name.clone();
            for w in set.words.iter_mut() {
                *w = w.replace(['\n', ','], " ").trim().to_string();
            }
            let _ = self.catalog.set_setting(&format!("{SET_PREFIX}{name}"), &set.to_text());
            self.status = format!("Saved the keyword set {name}");
        } else {
            self.status = format!("Deleted the keyword set {}", d.old_name.clone().unwrap_or_default());
            name.clear();
        }
        (self.lib.kw_sets, _) = load_keyword_sets(&self.catalog);
        let i = self.lib.kw_sets.iter().position(|s| s.name == name).unwrap_or(0);
        self.lib.kw_set_active = i.min(self.lib.kw_sets.len().saturating_sub(1));
        if let Some(s) = self.lib.kw_sets.get(self.lib.kw_set_active) {
            let _ = self.catalog.set_setting(SET_ACTIVE, &s.name);
        }
    }

    // ------------------------------------------------------------ capture time

    fn open_capture_dialog(&mut self) {
        let photos = self.selection();
        let Some(active) = self.selected.filter(|_| !photos.is_empty()) else {
            self.status = "Select the photos whose capture time to change".into();
            return;
        };
        let t = self.records.iter().find(|r| r.id == active).map_or(0, |r| r.capture_time);
        let text = if t > 0 { fmt_time(t) } else { String::new() };
        self.lib.capture_dialog = Some(CaptureDialog { mode: 0, days: 0, hours: 0, minutes: 0, seconds: 0, text, photos, active });
    }

    fn capture_dialog_ui(&mut self, ctx: &egui::Context) {
        let Some(d) = &mut self.lib.capture_dialog else { return };
        let time_of = |id: i64| self.records.iter().find(|r| r.id == id).map(|r| (r.file_name.clone(), r.capture_time));
        let active_t = time_of(d.active).map_or(0, |x| x.1);
        let n = d.photos.len();
        let mut done = None;
        egui::Modal::new(egui::Id::unique("capture_dialog")).show(ctx, |ui| {
            ui.set_width(420.0);
            ui.label(RichText::new(format!("Edit Capture Time of {n} Photo{}", plural(n))).size(16.0).strong());
            widgets::dim_text(ui, "Changes the time in the catalog (and in the XMP sidecars with Ctrl+S); the RAW files are not touched.");
            ui.add_space(8.0);
            ui.radio_value(&mut d.mode, 0, "Shift by a fixed amount (e.g. the camera clock was off)");
            if d.mode == 0 {
                ui.horizontal(|ui| {
                    ui.add_space(22.0);
                    for (v, unit, range) in [(&mut d.days, "days", -3650..=3650), (&mut d.hours, "h", -23..=23), (&mut d.minutes, "min", -59..=59), (&mut d.seconds, "s", -59..=59)] {
                        ui.add(egui::DragValue::new(v).range(range).speed(0.2));
                        ui.label(RichText::new(unit).size(12.0).color(theme::text_dim()));
                    }
                });
            }
            ui.radio_value(&mut d.mode, 1, if n > 1 { "Set the active photo's time; the others shift with it" } else { "Set the time" });
            if n > 1 {
                ui.radio_value(&mut d.mode, 2, "Give every photo exactly this time");
            }
            if d.mode > 0 {
                ui.horizontal(|ui| {
                    ui.add_space(22.0);
                    ui.add(egui::TextEdit::singleline(&mut d.text).hint_text("2026-12-15 14:03:22").desired_width(180.0));
                    widgets::dim_text(ui, "year-month-day hours:minutes:seconds");
                });
            }
            ui.add_space(8.0);
            // What happens to the first few photos.
            let mut ok = true;
            for id in d.photos.iter().take(3) {
                let Some((name, t)) = time_of(*id) else { continue };
                match d.new_time(t, active_t) {
                    Some(nt) if nt > 0 => widgets::dim_text(ui, format!("{name}: {} → {}", fmt_time(t), fmt_time(nt))),
                    _ => {
                        ok = false;
                        ui.label(RichText::new(format!("{name}: type a valid date and time")).size(12.0).color(Color32::from_rgb(230, 120, 90)));
                    }
                }
            }
            if n > 3 {
                widgets::dim_text(ui, format!("…and {} more", n - 3));
            }
            if d.mode == 1 && active_t <= 0 && n > 1 {
                ok = false;
                ui.label(RichText::new("The active photo has no capture time to shift from").size(12.0).color(Color32::from_rgb(230, 120, 90)));
            }
            ui.add_space(12.0);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let changes = d.mode != 0 || d.offset() != 0;
                if ui.add_enabled(ok && changes, egui::Button::new(RichText::new("Change").color(Color32::WHITE)).fill(theme::ACCENT).min_size(vec2(84.0, 28.0))).clicked() {
                    done = Some(true);
                }
                if ui.add(egui::Button::new("Cancel").min_size(vec2(80.0, 28.0))).clicked() || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                    done = Some(false);
                }
            });
        });
        match done {
            Some(true) => {
                let d = self.lib.capture_dialog.take().unwrap();
                let mut pairs = Vec::new();
                let mut changes = Vec::new();
                for id in &d.photos {
                    let Some((_, t)) = time_of(*id) else { continue };
                    if let Some(nt) = d.new_time(t, active_t).filter(|t| *t > 0) {
                        pairs.push((*id, nt));
                        changes.push(LibChange::CaptureTime { id: *id, before: t, after: nt });
                    }
                }
                if let Err(e) = self.catalog.set_capture_times(&pairs) {
                    self.status = format!("Couldn't change the capture time: {e}");
                    return;
                }
                let n = pairs.len();
                self.history.push_lib(format!("Capture time of {n} photo{}", plural(n)), changes);
                let pos = self.selected_pos().unwrap_or(0);
                self.reload_records_keep(pos);
                self.scroll_to_selected = true;
                self.status = format!("Changed the capture time of {n} photo{} (Ctrl+Z undoes)", plural(n));
            }
            Some(false) => self.lib.capture_dialog = None,
            None => {}
        }
    }

    // ------------------------------------------------------------ auto-stack by similarity

    /// Photos auto-stack may group: real photos (no virtual copies) not in a stack yet.
    fn stack_candidates(&self) -> Vec<usize> {
        (0..self.records.len()).filter(|&i| self.records[i].id > 0 && !self.lib.stack_of.contains_key(&self.records[i].id)).collect()
    }

    /// Makes the missing fingerprints in the background, then stacks (see run_auto_stack).
    pub(super) fn start_auto_stack(&mut self, req: StackRequest) {
        if self.lib.fp_job.is_some() {
            self.status = "Auto-Stack is already comparing photos…".into();
            return;
        }
        if self.lib.fingerprints.is_none() {
            self.lib.fingerprints = Some(self.catalog.fingerprints().unwrap_or_default());
        }
        let have = self.lib.fingerprints.as_ref().unwrap();
        let todo: Vec<(i64, tseva_preview::Source)> = self
            .stack_candidates()
            .into_iter()
            .map(|i| &self.records[i])
            .filter(|r| have.get(&r.id).is_none_or(|(mtime, _)| *mtime != r.mtime))
            .map(|r| (r.id, super::source(r)))
            .collect();
        if todo.is_empty() {
            self.run_auto_stack(req);
            return;
        }
        let total = todo.len();
        let (tx, rx) = channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let todo = Arc::new(todo);
        let next = Arc::new(AtomicUsize::new(0));
        // The same thumbnail cache as the grid: cached thumbnails make this ~1 ms a photo,
        // and the ones made here are ready for the grid afterwards.
        let cache = Arc::new(tseva_preview::ThumbCache::new(self.data_dir.join("thumbs")));
        let threads = std::thread::available_parallelism().map_or(4, |n| n.get()).saturating_sub(1).clamp(1, 8).min(total);
        for _ in 0..threads {
            let (tx, cancel, todo, next, cache, ctx) = (tx.clone(), cancel.clone(), todo.clone(), next.clone(), cache.clone(), self.ctx.clone());
            std::thread::spawn(move || loop {
                if cancel.load(Ordering::Relaxed) {
                    return;
                }
                let i = next.fetch_add(1, Ordering::Relaxed);
                let Some((id, src)) = todo.get(i) else { return };
                let fp = cache.get(src).ok().map(|(img, _)| tseva_cull::fingerprint(&image::DynamicImage::ImageRgba8(img)));
                if tx.send((*id, src.mtime, fp)).is_err() {
                    return;
                }
                if i % 8 == 0 {
                    ctx.request_repaint();
                }
            });
        }
        self.lib.fp_job = Some(FingerprintJob { rx, cancel, done: 0, total, then: req, made: Vec::new() });
        self.status = format!("Auto-Stack: comparing photos 0 / {total}");
    }

    /// Collects finished fingerprints; when all are in, stores them and stacks.
    pub(super) fn poll_fingerprints(&mut self) {
        let Some(job) = &mut self.lib.fp_job else { return };
        let mut got = false;
        for (id, mtime, fp) in job.rx.try_iter() {
            job.done += 1;
            got = true;
            if let Some(fp) = fp {
                job.made.push((id, mtime, fp));
            }
        }
        if job.done < job.total {
            if got {
                self.status = format!("Auto-Stack: comparing photos {} / {}", job.done, job.total);
            }
            return;
        }
        let job = self.lib.fp_job.take().unwrap();
        let _ = self.catalog.save_fingerprints(&job.made);
        let map = self.lib.fingerprints.get_or_insert_with(HashMap::new);
        for (id, mtime, fp) in &job.made {
            map.insert(*id, (*mtime, *fp));
        }
        self.run_auto_stack(job.then);
    }

    /// Whether fingerprints are being made (keeps the window repainting).
    pub(super) fn fingerprinting(&self) -> bool {
        self.lib.fp_job.is_some()
    }

    fn run_auto_stack(&mut self, req: StackRequest) {
        let mut cands = self.stack_candidates();
        cands.sort_by_key(|&i| (self.records[i].capture_time, i));
        let empty = HashMap::new();
        let fps = self.lib.fingerprints.as_ref().unwrap_or(&empty);
        let (gap, level) = match req {
            StackRequest::Time(secs, l) => (Some(secs), l),
            StackRequest::Similar(l) => (None, l),
        };
        let items: Vec<(i64, Option<&Fingerprint>)> = cands
            .iter()
            .map(|&i| {
                let r = &self.records[i];
                (r.capture_time, fps.get(&r.id).filter(|(m, _)| *m == r.mtime).map(|(_, f)| f))
            })
            .collect();
        let groups: Vec<Vec<usize>> = tseva_cull::similar_runs(&items, gap, level).into_iter().map(|range| cands[range].to_vec()).collect();
        let mut made = 0;
        let mut photos = 0;
        for g in &groups {
            let ids: Vec<i64> = g.iter().map(|&i| self.records[i].id).collect();
            if self.catalog.create_stack(&ids).is_ok() {
                made += 1;
                photos += ids.len();
            }
        }
        self.lib.reload_stacks(&self.catalog);
        self.filter_changed();
        let how = match req {
            StackRequest::Time(secs, l) => format!("taken within {secs} s that look alike ({})", l.label().to_lowercase()),
            StackRequest::Similar(l) => format!("that look alike ({})", l.label().to_lowercase()),
        };
        self.status = if made == 0 {
            format!("No photos {how} to stack")
        } else {
            format!("Made {made} stack{} of {photos} photos {how} (S expands)", plural(made))
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keyword_set_text() {
        let s = KeywordSet::new("A", &["x", "", "y"]);
        let back = KeywordSet::from_text("A", &s.to_text());
        assert_eq!(back, s);
        assert_eq!(back.words[2], "y");
        assert!(back.words[8].is_empty());
    }

    #[test]
    fn capture_offsets() {
        let mut d = CaptureDialog { mode: 0, days: 1, hours: -2, minutes: 30, seconds: 5, text: String::new(), photos: vec![], active: 0 };
        assert_eq!(d.new_time(1000, 0), Some(1000 + 86_400 - 7200 + 1800 + 5));
        d.mode = 1;
        d.text = "1970-01-01 00:10:00".into();
        // The active photo (at 500) goes to 600; one taken at 1000 moves by the same 100 s.
        assert_eq!(d.new_time(1000, 500), Some(1100));
        d.mode = 2;
        assert_eq!(d.new_time(1000, 500), Some(600));
        d.text = "nonsense".into();
        assert_eq!(d.new_time(1000, 500), None);
    }
}
