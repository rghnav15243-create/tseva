//! Finding photos: Visual Search (describe a photo in words, or Find Similar Photos), the
//! state shared with the People view (people.rs) and Find Duplicates (duplicates.rs), and
//! the background jobs that describe photos. Everything is computed on this computer and
//! kept in the catalog, so it is done once per photo (again only if the file changes).

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex, OnceLock};

use eframe::egui::{self, vec2, Color32, RichText, TextureHandle};
use lumen_preview::Source;

use super::library::plural;
use super::{LumenApp, View};
use crate::theme;
use crate::widgets;

/// Commands of this module and people.rs / duplicates.rs (Action::Find).
#[derive(Clone, Debug, PartialEq)]
pub(super) enum FindAction {
    /// Library > Find Duplicates…
    Duplicates,
    /// Find Faces: in every photo of the catalog (true) or the photos shown (false).
    FindFaces(bool),
    /// O: the People view on or off.
    People,
    /// Ctrl+F: the Visual Search bar.
    VisualSearch,
    /// Right-click > Find Similar Photos.
    Similar(i64),
    /// Back to the normal view (ends a search or a person's photos).
    EndSearch,
    /// Find faces in newly imported photos automatically.
    FacesOnImport(bool),
}

/// Results within this much of the best match are shown (CLIP scores are ~0.15-0.35).
const TEXT_SPREAD: f32 = 0.035;
/// Photos at least this alike (cosine of CLIP descriptions) count as similar.
const SIMILAR_MIN: f32 = 0.82;

/// Photos being described in the background; results arrive one by one.
pub(super) struct Job<T> {
    pub rx: Receiver<(i64, i64, Option<T>)>,
    pub cancel: Arc<AtomicBool>,
    pub done: usize,
    pub total: usize,
    pub made: Vec<(i64, i64, T)>,
}

impl<T> Drop for Job<T> {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

/// Runs `work` on each item in a few background threads; `make` builds each thread's
/// shared tool once (a model), or fails with a message sent as `None` results.
pub(super) fn spawn_job<T: Send + 'static, M: Send + Sync + 'static>(
    ctx: &egui::Context,
    items: Vec<(i64, Source)>,
    threads: usize,
    model: Arc<OnceLock<Option<M>>>,
    make: impl Fn() -> Option<M> + Send + Sync + 'static,
    work: impl Fn(&M, &Source) -> Option<T> + Send + Sync + 'static,
) -> Job<T> {
    let total = items.len();
    let (tx, rx) = channel();
    let cancel = Arc::new(AtomicBool::new(false));
    let items = Arc::new(items);
    let next = Arc::new(AtomicUsize::new(0));
    let make = Arc::new(make);
    let work = Arc::new(work);
    for _ in 0..threads.clamp(1, total.max(1)) {
        let (tx, cancel, items, next, ctx, model, make, work) = (tx.clone(), cancel.clone(), items.clone(), next.clone(), ctx.clone(), model.clone(), make.clone(), work.clone());
        std::thread::spawn(move || {
            let m = model.get_or_init(|| make());
            loop {
                if cancel.load(Ordering::Relaxed) {
                    return;
                }
                let i = next.fetch_add(1, Ordering::Relaxed);
                let Some((id, src)) = items.get(i) else { return };
                let out = m.as_ref().and_then(|m| work(m, src));
                if tx.send((*id, src.mtime, out)).is_err() {
                    return;
                }
                ctx.request_repaint();
            }
        });
    }
    Job { rx, cancel, done: 0, total, made: Vec::new() }
}

impl<T> Job<T> {
    /// Takes in finished results; true when all are in.
    pub fn poll(&mut self) -> bool {
        for (id, mtime, r) in self.rx.try_iter() {
            self.done += 1;
            if let Some(r) = r {
                self.made.push((id, mtime, r));
            }
        }
        self.done >= self.total
    }
}

/// Threads for the AI jobs: half the cores (the grid and the editor stay responsive).
pub(super) fn ai_threads() -> usize {
    (std::thread::available_parallelism().map_or(4, |n| n.get()) / 2).clamp(1, 6)
}

/// What the grid shows instead of the folder's order.
#[derive(Clone, Debug)]
pub(super) struct Ranked {
    /// Shown above the grid, e.g. "dog on the beach".
    pub label: String,
    /// Photo ids, best match first.
    pub ids: Vec<i64>,
}

/// A search waiting for descriptions or the text model.
enum Pending {
    Text(String),
    Similar(i64),
}

/// Small thumbnails for dialogs and cards, read from the thumbnail cache in the background.
#[derive(Default)]
pub(super) struct Thumbs {
    pub tex: HashMap<i64, TextureHandle>,
    asked: std::collections::HashSet<i64>,
    queue: Option<(Arc<Mutex<Vec<(i64, Source)>>>, Receiver<(i64, image::RgbaImage)>)>,
}

impl Thumbs {
    /// The thumbnail, asked for if not there yet.
    pub fn get(&mut self, ctx: &egui::Context, data_dir: &std::path::Path, id: i64, src: impl FnOnce() -> Option<Source>) -> Option<&TextureHandle> {
        if !self.tex.contains_key(&id) && self.asked.insert(id) {
            if let Some(src) = src() {
                let (q, _) = self.queue.get_or_insert_with(|| {
                    let q: Arc<Mutex<Vec<(i64, Source)>>> = Default::default();
                    let (tx, rx) = channel();
                    let cache = Arc::new(lumen_preview::ThumbCache::new(data_dir.join("thumbs")));
                    for _ in 0..2 {
                        let (q, tx, cache, ctx) = (q.clone(), tx.clone(), cache.clone(), ctx.clone());
                        std::thread::spawn(move || loop {
                            let job = q.lock().unwrap().pop();
                            let Some((id, src)) = job else {
                                std::thread::sleep(std::time::Duration::from_millis(30));
                                continue;
                            };
                            if let Ok((img, _)) = cache.get(&src) {
                                if tx.send((id, img)).is_err() {
                                    return;
                                }
                                ctx.request_repaint();
                            }
                        });
                    }
                    (q, rx)
                });
                q.lock().unwrap().push((id, src));
            }
        }
        self.tex.get(&id)
    }

    pub fn poll(&mut self, ctx: &egui::Context) {
        let Some((_, rx)) = &self.queue else { return };
        for (id, img) in rx.try_iter() {
            self.tex.insert(id, super::to_texture(ctx, format!("find-{id}"), &img));
        }
    }
}

pub(super) struct FindState {
    // ---- Visual Search
    pub bar: bool,
    pub query: String,
    pub focus_bar: bool,
    pub ranked: Option<Ranked>,
    pending: Option<Pending>,
    clip_job: Option<Job<Vec<f32>>>,
    clip_model: Arc<OnceLock<Option<Arc<lumen_ai::ClipImage>>>>,
    /// Stored descriptions, read from the catalog on first use.
    clip: Option<HashMap<i64, (i64, Vec<f32>)>>,
    text_model: Arc<OnceLock<Option<lumen_ai::ClipText>>>,
    text_rx: Option<Receiver<Result<Vec<f32>, String>>>,
    text_emb: Option<(String, Vec<f32>)>,
    pub clip_ready: bool,
    // ---- People
    pub people: super::people::PeopleState,
    // ---- Duplicates
    pub dup: Option<super::duplicates::DupDialog>,
    pub thumbs: Thumbs,
    /// Screenshot test: the search or finding was started.
    shot_started: bool,
}

impl FindState {
    pub fn new(data_dir: &std::path::Path) -> Self {
        Self {
            bar: false,
            query: String::new(),
            focus_bar: false,
            ranked: None,
            pending: None,
            clip_job: None,
            clip_model: Default::default(),
            clip: None,
            text_model: Default::default(),
            text_rx: None,
            text_emb: None,
            clip_ready: lumen_ai::clip::clip_available(Some(data_dir)),
            people: super::people::PeopleState::new(data_dir),
            dup: None,
            thumbs: Thumbs::default(),
            shot_started: false,
        }
    }

    /// Background work is running (keeps the window repainting).
    pub fn busy(&self) -> bool {
        self.clip_job.is_some() || self.text_rx.is_some() || self.people.busy() || self.dup.as_ref().is_some_and(|d| d.busy())
    }

    /// The ranked order to show, if a search is on: photo id -> place.
    pub fn rank_of(&self) -> Option<HashMap<i64, usize>> {
        self.ranked.as_ref().map(|r| r.ids.iter().enumerate().map(|(i, id)| (*id, i)).collect())
    }
}

impl LumenApp {
    pub(super) fn run_find_action(&mut self, ctx: &egui::Context, a: FindAction) {
        match a {
            FindAction::Duplicates => self.open_duplicates(),
            FindAction::FindFaces(all) => self.start_find_faces(ctx, all),
            FindAction::People => {
                if self.view == View::Develop {
                    return;
                }
                self.find.people.open = !self.find.people.open;
                if self.find.people.open {
                    self.view = View::Grid;
                    self.find.people.reload(&self.catalog);
                }
            }
            FindAction::VisualSearch => {
                if self.view == View::Develop || self.view == View::Import {
                    self.view = View::Grid;
                }
                self.find.people.open = false;
                self.find.bar = true;
                self.find.focus_bar = true;
            }
            FindAction::Similar(id) => {
                self.find.people.open = false;
                self.find.bar = true;
                self.search(ctx, Pending::Similar(id.abs()));
            }
            FindAction::EndSearch => self.end_search(),
            FindAction::FacesOnImport(on) => {
                self.find.people.on_import = on;
                let _ = self.catalog.set_setting("faces_on_import", if on { "1" } else { "0" });
                self.status = if on { "New imports will be searched for faces".into() } else { "New imports won't be searched for faces".into() };
            }
        }
    }

    /// Back to all photos of the folder or collection.
    pub(super) fn end_search(&mut self) {
        self.find.bar = false;
        self.find.pending = None;
        let had_person = self.find.people.source.take().is_some();
        if self.find.ranked.take().is_some() || had_person {
            if had_person {
                self.reload_records();
            } else {
                self.filter_changed();
            }
            self.scroll_to_selected = true;
            self.status.clear();
        }
    }

    /// Photos to search: the ones shown (folder, collection or a person), real files only.
    fn search_scope(&self) -> Vec<(i64, Source)> {
        let mut seen = std::collections::HashSet::new();
        self.records.iter().filter(|r| r.id > 0 && seen.insert(r.id)).map(|r| (r.id, super::source(r))).collect()
    }

    fn search(&mut self, ctx: &egui::Context, what: Pending) {
        if !self.find.clip_ready {
            self.status = "Visual Search needs its model: run scripts/fetch-models.ps1 (CLIP, about 600 MB, stays on this PC)".into();
            return;
        }
        if let Pending::Text(q) = &what {
            if q.trim().is_empty() {
                return;
            }
            if self.find.text_emb.as_ref().is_none_or(|(t, _)| t != q) {
                self.find.text_emb = None;
                let (model, q2, data, ctx2) = (self.find.text_model.clone(), q.clone(), self.data_dir.clone(), ctx.clone());
                let (tx, rx) = channel();
                std::thread::spawn(move || {
                    let m = model.get_or_init(|| lumen_ai::ClipText::load(Some(&data)).map_err(|e| eprintln!("Visual Search: {e}")).ok());
                    let r = m.as_ref().ok_or_else(|| "the text model didn't load".to_string()).and_then(|m| m.embed(&q2).map_err(|e| e.to_string()));
                    let _ = tx.send(r);
                    ctx2.request_repaint();
                });
                self.find.text_rx = Some(rx);
            }
        }
        self.find.pending = Some(what);
        self.ensure_clip(ctx);
        self.finish_search();
    }

    /// Starts describing the photos of the search scope that have no description yet.
    fn ensure_clip(&mut self, ctx: &egui::Context) {
        if self.find.clip_job.is_some() {
            return;
        }
        let scope = self.search_scope();
        let have = self.find.clip.get_or_insert_with(|| self.catalog.clip_embeddings().unwrap_or_default());
        let todo: Vec<(i64, Source)> = scope.into_iter().filter(|(id, s)| have.get(id).is_none_or(|(m, _)| *m != s.mtime)).collect();
        if todo.is_empty() {
            return;
        }
        let cache = Arc::new(lumen_preview::ThumbCache::new(self.data_dir.join("thumbs")));
        let data = self.data_dir.clone();
        let n = todo.len();
        self.find.clip_job = Some(spawn_job(
            ctx,
            todo,
            ai_threads(),
            self.find.clip_model.clone(),
            move || lumen_ai::ClipImage::load(Some(&data)).map(Arc::new).map_err(|e| eprintln!("Visual Search: {e}")).ok(),
            move |m, src| {
                let (img, _) = cache.get(src).ok()?;
                m.embed(&image::DynamicImage::ImageRgba8(img).to_rgb8()).ok()
            },
        ));
        self.status = format!("Visual Search: reading {n} photo{} (once; kept in the catalog)", plural(n));
    }

    /// Collects descriptions and the text's, and shows the results once all are in.
    pub(super) fn poll_find(&mut self, ctx: &egui::Context) {
        self.find.thumbs.poll(ctx);
        self.poll_people(ctx);
        self.poll_duplicates(ctx);
        if let Some(rx) = &self.find.text_rx {
            if let Ok(r) = rx.try_recv() {
                self.find.text_rx = None;
                match r {
                    Ok(e) => {
                        if let Some(Pending::Text(q)) = &self.find.pending {
                            self.find.text_emb = Some((q.clone(), e));
                        }
                    }
                    Err(e) => {
                        self.status = format!("Visual Search: {e}");
                        self.find.pending = None;
                    }
                }
            }
        }
        if let Some(job) = &mut self.find.clip_job {
            let done = job.poll();
            if job.made.len() >= 32 || done {
                let made = std::mem::take(&mut job.made);
                let _ = self.catalog.save_clip_embeddings(&made);
                let map = self.find.clip.get_or_insert_with(HashMap::new);
                for (id, m, e) in made {
                    map.insert(id, (m, e));
                }
            }
            if done {
                self.find.clip_job = None;
            } else if self.find.pending.is_some() {
                let j = self.find.clip_job.as_ref().unwrap();
                self.status = format!("Visual Search: reading photos {} / {}", j.done, j.total);
            }
        }
        self.finish_search();
    }

    fn finish_search(&mut self) {
        if self.find.pending.is_none() || self.find.clip_job.is_some() {
            return;
        }
        let empty = HashMap::new();
        let clip = self.find.clip.as_ref().unwrap_or(&empty);
        let scope = self.search_scope();
        let score = |q: &[f32]| -> Vec<(f32, i64)> {
            let mut v: Vec<(f32, i64)> = scope.iter().filter_map(|(id, _)| clip.get(id).map(|(_, e)| (lumen_ai::recognize::cosine(e, q), *id))).collect();
            v.sort_by(|a, b| b.0.total_cmp(&a.0));
            v
        };
        let (label, ids) = match self.find.pending.as_ref().unwrap() {
            Pending::Text(q) => {
                let Some((_, e)) = self.find.text_emb.as_ref().filter(|(t, _)| t == q) else { return };
                let v = score(e);
                let best = v.first().map_or(0.0, |x| x.0);
                let ids: Vec<i64> = v.iter().take_while(|(s, _)| *s >= best - TEXT_SPREAD).take(500).map(|x| x.1).collect();
                (q.clone(), ids)
            }
            Pending::Similar(id) => {
                let Some((_, e)) = clip.get(id) else {
                    self.status = "This photo couldn't be read for Find Similar Photos".into();
                    self.find.pending = None;
                    return;
                };
                let mut ids = vec![*id];
                ids.extend(score(e).into_iter().filter(|(s, x)| *s >= SIMILAR_MIN && x != id).map(|x| x.1));
                let name = self.records.iter().find(|r| r.id == *id).map(|r| r.file_name.clone()).unwrap_or_default();
                (format!("Similar to {name}"), ids)
            }
        };
        self.find.pending = None;
        let n = ids.len();
        let first = ids.first().copied();
        self.find.ranked = Some(Ranked { label: label.clone(), ids });
        self.filter_changed();
        if let Some(&p) = first.and_then(|id| self.pos_of.get(&id)) {
            self.select_pos(p);
        }
        self.grid_scroll = 0.0;
        self.status = format!("{label}: {n} photo{}, best match first (Esc goes back)", plural(n));
    }

    /// The Visual Search bar under the header.
    pub(super) fn search_bar(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        let mut go = false;
        let mut end = false;
        ui.horizontal(|ui| {
            ui.set_min_height(28.0);
            ui.label(RichText::new("Visual Search").strong().color(theme::text()));
            let resp = ui.add(
                egui::TextEdit::singleline(&mut self.find.query)
                    .hint_text("Describe the photo: dog on the beach, red car, sunset…")
                    .desired_width(380.0),
            );
            if std::mem::take(&mut self.find.focus_bar) {
                resp.request_focus();
            }
            if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                go = true;
            }
            if resp.has_focus() && ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                end = true;
            }
            if ui.add_enabled(!self.find.query.trim().is_empty(), egui::Button::new("Search")).on_hover_text("Enter").clicked() {
                go = true;
            }
            if self.find.pending.is_some() {
                ui.spinner();
                if let Some(j) = &self.find.clip_job {
                    widgets::dim_text(ui, format!("Reading photos {} / {}", j.done, j.total));
                }
            } else if let Some(r) = &self.find.ranked {
                widgets::dim_text(ui, format!("{}: {} photo{}, best match first", r.label, r.ids.len(), plural(r.ids.len())));
            } else {
                widgets::dim_text(ui, "Searches the photos shown, on this PC");
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let label = if self.find.ranked.is_some() { "Back to All Photos" } else { "Close" };
                if ui.add(egui::Button::new(label).shortcut_text("Esc")).clicked() {
                    end = true;
                }
            });
        });
        if go {
            let q = self.find.query.trim().to_string();
            self.search(ctx, Pending::Text(q));
        }
        if end {
            self.end_search();
        }
    }

    /// Header buttons: People and Visual Search.
    pub(super) fn find_header_buttons(&mut self, ui: &mut egui::Ui) -> Vec<super::Action> {
        let mut out = Vec::new();
        if ui.add(egui::Button::new("People").selected(self.find.people.open)).on_hover_text("Faces and the people in your photos (O)").clicked() {
            out.push(super::Action::Find(FindAction::People));
        }
        if ui.add(egui::Button::new("Search").selected(self.find.bar)).on_hover_text("Visual Search: find photos by describing them (Ctrl+F)").clicked() {
            out.push(if self.find.bar { super::Action::Find(FindAction::EndSearch) } else { super::Action::Find(FindAction::VisualSearch) });
        }
        out
    }

    /// The Library menu's Find section.
    pub(super) fn find_menu(&mut self, ui: &mut egui::Ui) -> Vec<super::Action> {
        use super::Action;
        let mut out = Vec::new();
        widgets::dim_text(ui, "Find");
        let mut item = |ui: &mut egui::Ui, on: bool, label: &str, key: &str, a: FindAction| {
            if ui.add_enabled(on, egui::Button::new(label).shortcut_text(key)).clicked() {
                out.push(Action::Find(a));
                ui.close();
            }
        };
        item(ui, true, "Visual Search…", "Ctrl+F", FindAction::VisualSearch);
        item(ui, true, "Find Duplicates…", "", FindAction::Duplicates);
        item(ui, true, "People", "O", FindAction::People);
        let ready = self.find.people.models_ready;
        item(ui, ready && !self.records.is_empty(), "Find Faces in Photos Shown", "", FindAction::FindFaces(false));
        item(ui, ready, "Find Faces in All Photos", "", FindAction::FindFaces(true));
        let mut on = self.find.people.on_import;
        if ui.checkbox(&mut on, "Find Faces in New Imports").on_hover_text("Search newly imported photos for faces in the background").changed() {
            out.push(Action::Find(FindAction::FacesOnImport(on)));
        }
        out
    }

    /// Screenshot test modes: "people" (find faces in the folder, then the People view),
    /// "people-named" (also names the biggest group), "duplicates", "vsearch".
    /// None: not one of these modes; else whether the screen is ready.
    pub(super) fn find_screenshot(&mut self, ctx: &egui::Context, mode: &str, frame: u32) -> Option<bool> {
        if !matches!(mode, "people" | "people-named" | "duplicates" | "vsearch" | "similar") {
            return None;
        }
        if !self.find.shot_started {
            if frame < 5 || self.import.is_some() || self.selected.is_none() {
                return Some(false);
            }
            self.find.shot_started = true;
            match mode {
                "people" | "people-named" => self.run_find_action(ctx, FindAction::FindFaces(false)),
                "duplicates" => {
                    self.open_duplicates();
                    if let Some(d) = &mut self.find.dup {
                        d.level = Some(lumen_cull::Similarity::Normal);
                    }
                    self.start_duplicates(ctx);
                }
                "vsearch" => {
                    self.run_find_action(ctx, FindAction::VisualSearch);
                    self.find.query = std::env::var("LUMEN_SCREENSHOT_QUERY").unwrap_or_else(|_| "children".into());
                    let q = self.find.query.clone();
                    self.search(ctx, Pending::Text(q));
                }
                "similar" => {
                    let id = self.selected.unwrap();
                    self.run_find_action(ctx, FindAction::Similar(id));
                }
                _ => {}
            }
            return Some(false);
        }
        Some(match mode {
            "people" | "people-named" => {
                if self.find.people.busy() {
                    return Some(false);
                }
                if !self.find.people.open {
                    self.find.people.open = true;
                    self.find.people.reload(&self.catalog);
                    if mode == "people-named" {
                        self.name_cluster_for_test("Anna");
                    }
                    return Some(false);
                }
                frame > 90 && self.find.people.crops_ready()
            }
            "duplicates" => self.find.dup.as_ref().is_some_and(|d| !d.busy() && d.groups.is_some()) && frame > 60,
            _ => self.find.ranked.is_some() && self.visible.iter().take(8).all(|&i| self.thumbs.contains_key(&self.records[i].id)),
        })
    }
}

/// Draws a thumbnail texture fitted into `r` (letterboxed), or a placeholder.
pub(super) fn paint_thumb(p: &egui::Painter, r: egui::Rect, tex: Option<&TextureHandle>) {
    p.rect_filled(r, 4.0, theme::ui(Color32::from_rgb(40, 40, 42)));
    if let Some(t) = tex {
        let fit = super::fit(t.resolution_vec2(), r.shrink(2.0));
        p.image(t.id(), fit, super::UV, Color32::WHITE);
    }
}

/// A small secondary button (used on cards).
pub(super) fn small(ui: &mut egui::Ui, label: &str) -> egui::Response {
    ui.add(egui::Button::new(RichText::new(label).size(12.0)).min_size(vec2(0.0, 20.0)))
}
