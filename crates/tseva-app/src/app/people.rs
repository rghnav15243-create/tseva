//! Face recognition and the People view (O), as in Lightroom: faces are found in the
//! background when asked (Library > Find Faces), similar unnamed faces are grouped, the
//! user names a group, and later faces that look like a named person are suggested
//! ("Is this Anna?") until confirmed or rejected. A named person is a keyword on their
//! photos, so the filter bar and keyword search find them. Faces never leave this PC.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, OnceLock};

use eframe::egui::{self, vec2, Color32, Rect, RichText, Sense, TextureHandle};
use tseva_catalog::{FaceRow, NewFace, Person};

use super::find::{ai_threads, small, spawn_job, FindAction, Job};
use super::library::plural;
use super::TsevaApp;
use crate::theme;
use crate::widgets;

/// Bump to search every photo again after the finding method changes.
const FACE_VERSION: i64 = 1;
/// Unnamed faces this alike (cosine, SFace) are grouped as one person.
const GROUP_MIN: f32 = 0.45;
/// A face this alike to a named person's average face is suggested as them.
const SUGGEST_MIN: f32 = 0.52;
/// Grouping looks at this many unnamed faces at most (memory grows with the square).
const MAX_GROUPED: usize = 4000;
const CARD: f32 = 116.0;

pub(super) struct PeopleState {
    pub open: bool,
    pub on_import: bool,
    setting_read: bool,
    pub models_ready: bool,
    job: Option<Job<Vec<NewFace>>>,
    model: Arc<OnceLock<Option<Arc<tseva_ai::FaceRecognizer>>>>,
    /// The person whose photos are shown in the grid (id, name, photo ids).
    pub source: Option<(i64, String, Vec<i64>)>,
    faces: Vec<FaceRow>,
    people: Vec<Person>,
    /// Groups of unnamed faces (indices into `faces`), biggest first.
    groups: Vec<Vec<usize>>,
    /// Open suggestions per person: indices into `faces`.
    suggestions: Vec<(usize, Vec<usize>)>,
    crops: HashMap<i64, TextureHandle>,
    /// Names typed on group cards.
    typed: HashMap<usize, String>,
    /// The group shown face by face, with the faces unticked there.
    expanded: Option<usize>,
    unticked: HashSet<i64>,
    rename: Option<(i64, String)>,
    confirm_delete: Option<(i64, String)>,
    /// Photos searched for faces in the last run.
    last_scanned: usize,
}

impl PeopleState {
    pub fn new(data_dir: &std::path::Path) -> Self {
        let has = |f: &str| tseva_ai::recognize::find_model_file(Some(data_dir), f).is_some();
        Self {
            open: false,
            on_import: false,
            setting_read: false,
            models_ready: has(tseva_ai::YUNET_FILE) && has(tseva_ai::recognize::SFACE_FILE),
            job: None,
            model: Default::default(),
            source: None,
            faces: Vec::new(),
            people: Vec::new(),
            groups: Vec::new(),
            suggestions: Vec::new(),
            crops: HashMap::new(),
            typed: HashMap::new(),
            expanded: None,
            unticked: HashSet::new(),
            rename: None,
            confirm_delete: None,
            last_scanned: 0,
        }
    }

    pub fn busy(&self) -> bool {
        self.job.is_some()
    }

    /// Whether every visible card's face picture is loaded (screenshot test).
    pub fn crops_ready(&self) -> bool {
        !self.faces.is_empty()
    }

    /// Reads faces and people again, suggests names and regroups the unnamed faces.
    pub fn reload(&mut self, c: &tseva_catalog::Catalog) {
        self.faces = c.faces().unwrap_or_default();
        self.people = c.people().unwrap_or_default();
        let rejects = c.face_rejects().unwrap_or_default();
        // Each named person's average face.
        let mut sums: HashMap<i64, (Vec<f32>, usize)> = HashMap::new();
        for f in self.faces.iter().filter(|f| f.confirmed) {
            let Some(p) = f.person else { continue };
            let e = sums.entry(p).or_insert_with(|| (vec![0.0; f.embedding.len()], 0));
            if e.0.len() == f.embedding.len() {
                e.0.iter_mut().zip(&f.embedding).for_each(|(a, b)| *a += b);
                e.1 += 1;
            }
        }
        let centroids: Vec<(i64, Vec<f32>)> = sums
            .into_iter()
            .map(|(p, (mut v, _))| {
                tseva_ai::recognize::normalize(&mut v);
                (p, v)
            })
            .collect();
        let mut pairs = Vec::new();
        for f in self.faces.iter().filter(|f| !f.confirmed) {
            let best = centroids
                .iter()
                .filter(|(p, _)| !rejects.contains(&(f.id, *p)))
                .map(|(p, c)| (tseva_ai::recognize::cosine(c, &f.embedding), *p))
                .max_by(|a, b| a.0.total_cmp(&b.0));
            if let Some((_, p)) = best.filter(|b| b.0 >= SUGGEST_MIN) {
                pairs.push((f.id, p));
            }
        }
        let _ = c.set_face_suggestions(&pairs);
        let sugg: HashMap<i64, i64> = pairs.into_iter().collect();
        for f in self.faces.iter_mut().filter(|f| !f.confirmed) {
            f.person = sugg.get(&f.id).copied();
        }
        let mut by_person: HashMap<i64, Vec<usize>> = HashMap::new();
        for (i, f) in self.faces.iter().enumerate() {
            if let (Some(p), false) = (f.person, f.confirmed) {
                by_person.entry(p).or_default().push(i);
            }
        }
        self.suggestions = self.people.iter().filter_map(|p| by_person.remove(&p.id).map(|v| (p.id as usize, v))).collect();
        // Group the faces that are neither named nor suggested.
        let mut free: Vec<usize> = (0..self.faces.len()).filter(|&i| self.faces[i].person.is_none()).collect();
        if free.len() > MAX_GROUPED {
            free.sort_by(|&a, &b| self.faces[b].score.total_cmp(&self.faces[a].score));
            free.truncate(MAX_GROUPED);
        }
        let embs: Vec<&[f32]> = free.iter().map(|&i| self.faces[i].embedding.as_slice()).collect();
        let g = tseva_ai::recognize::cluster(&embs, GROUP_MIN);
        let k = g.iter().max().map_or(0, |m| m + 1);
        let mut groups = vec![Vec::new(); k];
        for (n, gi) in g.into_iter().enumerate() {
            groups[gi].push(free[n]);
        }
        self.groups = groups;
        self.typed.clear();
        self.expanded = None;
        self.unticked.clear();
    }

    fn crop(&mut self, ctx: &egui::Context, c: &tseva_catalog::Catalog, face: i64) -> Option<&TextureHandle> {
        if !self.crops.contains_key(&face) {
            let img = c.face_crop(face).ok().flatten().and_then(|b| image::load_from_memory(&b).ok());
            let img = img.map(|i| i.to_rgba8()).unwrap_or_else(|| image::RgbaImage::from_pixel(8, 8, image::Rgba([60, 60, 62, 255])));
            self.crops.insert(face, super::to_texture(ctx, format!("face-{face}"), &img));
        }
        self.crops.get(&face)
    }

    fn person_photo_count(&self, p: i64) -> usize {
        self.faces.iter().filter(|f| f.confirmed && f.person == Some(p)).map(|f| f.image_id).collect::<HashSet<_>>().len()
    }

    fn person_name(&self, p: i64) -> String {
        self.people.iter().find(|x| x.id == p).map(|x| x.name.clone()).unwrap_or_default()
    }
}

/// What a click in the People view asks for (done after drawing).
enum Do {
    ShowPerson(i64),
    NameFaces(Vec<i64>, String),
    Reject(Vec<i64>, i64),
    Rename(i64, String),
    Delete(i64),
    Find(bool),
    Cancel,
}

impl TsevaApp {
    /// Starts finding faces in the photos shown (or all photos); photos done before and
    /// unchanged are skipped.
    pub(super) fn start_find_faces(&mut self, ctx: &egui::Context, all: bool) {
        let p = &mut self.find.people;
        if !p.models_ready {
            self.status = "Finding faces needs its models: run scripts/fetch-models.ps1 (YuNet and SFace, stay on this PC)".into();
            return;
        }
        if p.job.is_some() {
            self.status = "Already finding faces…".into();
            return;
        }
        let records = if all { self.catalog.all_images().unwrap_or_default() } else { self.records.clone() };
        let scans = self.catalog.face_scans().unwrap_or_default();
        let mut seen = HashSet::new();
        let todo: Vec<(i64, tseva_preview::Source)> = records
            .iter()
            .filter(|r| r.id > 0 && seen.insert(r.id))
            .filter(|r| scans.get(&r.id).is_none_or(|(m, v)| *m != r.mtime || *v != FACE_VERSION))
            .map(|r| (r.id, super::source(r)))
            .collect();
        if todo.is_empty() {
            self.status = "Faces are already found in these photos".into();
            p.reload(&self.catalog);
            return;
        }
        let n = todo.len();
        let data = self.data_dir.clone();
        p.last_scanned = n;
        p.job = Some(spawn_job(
            ctx,
            todo,
            ai_threads(),
            p.model.clone(),
            move || tseva_ai::FaceRecognizer::load(Some(&data)).map(Arc::new).map_err(|e| eprintln!("Faces: {e}")).ok(),
            |m, src| {
                // The upright medium preview (as culling uses): fast, faces at 1200 px.
                let img = tseva_cull::load_analysis_image(&src.path).ok()?.to_rgb8();
                let (w, h) = (img.width() as f32, img.height() as f32);
                let found = m.find(&img).ok()?;
                Some(found.into_iter().map(|f| NewFace { rect: [f.bbox.x / w, f.bbox.y / h, f.bbox.w / w, f.bbox.h / h], score: f.score, embedding: f.embedding, crop: f.crop }).collect())
            },
        ));
        self.status = format!("Finding faces in {n} photo{}…", plural(n));
    }

    /// After an import: finds faces in the new photos if the user turned that on.
    pub(super) fn faces_after_import(&mut self, added: usize) {
        if added > 0 && self.find.people.on_import && self.find.people.models_ready && self.find.people.job.is_none() {
            let ctx = self.ctx.clone();
            self.start_find_faces(&ctx, false);
        }
    }

    pub(super) fn poll_people(&mut self, _ctx: &egui::Context) {
        let p = &mut self.find.people;
        if !p.setting_read {
            p.setting_read = true;
            p.on_import = self.catalog.setting("faces_on_import").ok().flatten().as_deref() == Some("1");
        }
        let Some(job) = &mut p.job else { return };
        let done = job.poll();
        if job.made.len() >= 16 || done {
            let made: Vec<(i64, i64, i64, Vec<NewFace>)> = std::mem::take(&mut job.made).into_iter().map(|(id, m, f)| (id, m, FACE_VERSION, f)).collect();
            let _ = self.catalog.save_face_scans(&made);
        }
        if !done {
            let (d, t) = (job.done, job.total);
            self.status = format!("Finding faces {d} / {t}");
            return;
        }
        let failed = job.total - job.done.min(job.total);
        p.job = None;
        p.reload(&self.catalog);
        let unnamed: usize = p.groups.iter().map(|g| g.len()).sum();
        self.status = format!(
            "Found faces in {} photo{}: {} face{} not named yet{}",
            p.last_scanned,
            plural(p.last_scanned),
            unnamed,
            plural(unnamed),
            if failed > 0 { format!(", {failed} unreadable") } else { String::new() }
        );
    }

    /// Screenshot test: names the biggest group.
    pub(super) fn name_cluster_for_test(&mut self, name: &str) {
        let p = &self.find.people;
        if let Some(g) = p.groups.first() {
            let ids: Vec<i64> = g.iter().map(|&i| p.faces[i].id).collect();
            self.name_faces(&ids, name);
        }
    }

    fn name_faces(&mut self, ids: &[i64], name: &str) {
        let name = name.trim();
        if name.is_empty() || ids.is_empty() {
            return;
        }
        match self.catalog.person_named(name).and_then(|pid| self.catalog.assign_faces(ids, Some(pid))) {
            Ok(()) => self.status = format!("Named {} face{} {name} (also a keyword)", ids.len(), plural(ids.len())),
            Err(e) => self.status = format!("Couldn't name the faces: {e}"),
        }
        self.after_people_change();
    }

    fn after_people_change(&mut self) {
        self.find.people.reload(&self.catalog);
        self.lib.reload_keywords(&self.catalog);
        self.lib.search_dirty = true;
        if self.find.people.source.is_some() {
            self.refresh_person_source();
        }
    }

    /// Shows a person's photos (from every folder) in the grid.
    fn show_person(&mut self, pid: i64) {
        self.find.people.source = Some((pid, self.find.people.person_name(pid), Vec::new()));
        self.refresh_person_source();
        self.find.people.open = false;
        self.find.ranked = None;
        self.view = super::View::Grid;
        self.grid_scroll = 0.0;
    }

    fn refresh_person_source(&mut self) {
        let Some((pid, _, _)) = self.find.people.source.clone() else { return };
        let ids: Vec<i64> = {
            let p = &self.find.people;
            let mut seen = HashSet::new();
            p.faces.iter().filter(|f| f.confirmed && f.person == Some(pid) && seen.insert(f.image_id)).map(|f| f.image_id).collect()
        };
        let name = self.find.people.person_name(pid);
        let n = ids.len();
        self.find.people.source = Some((pid, name.clone(), ids));
        self.reload_records();
        self.status = format!("{name}: {n} photo{} (Esc goes back)", plural(n));
    }

    /// The records of the person shown, if one is (collection_records asks first).
    pub(super) fn person_records(&self) -> Option<Result<Vec<tseva_catalog::ImageRecord>, tseva_catalog::DbError>> {
        let (_, _, ids) = self.find.people.source.as_ref()?;
        Some(self.catalog.images_by_ids(ids).map(|mut v| {
            v.sort_by_key(|r| (r.capture_time, r.id));
            v
        }))
    }

    /// The bar over a person's photos: who, and the way back.
    pub(super) fn person_bar(&mut self, ui: &mut egui::Ui) {
        let Some((_, name, ids)) = &self.find.people.source else { return };
        let (name, n) = (name.clone(), ids.len());
        let mut back = false;
        let mut people = false;
        ui.horizontal(|ui| {
            ui.set_min_height(26.0);
            ui.label(RichText::new(&name).strong().color(theme::text()));
            widgets::dim_text(ui, format!("{n} photo{} in all folders", plural(n)));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.add(egui::Button::new("Back").shortcut_text("Esc")).clicked() {
                    back = true;
                }
                if ui.add(egui::Button::new("People").shortcut_text("O")).clicked() {
                    people = true;
                }
            });
        });
        if back || people {
            self.end_search();
        }
        if people {
            self.find.people.open = true;
            self.find.people.reload(&self.catalog);
        }
    }

    /// The People view: named people, suggestions and groups of unnamed faces.
    pub(super) fn people_view(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        let mut todo: Vec<Do> = Vec::new();
        if ui.input(|i| i.key_pressed(egui::Key::Escape)) && !ctx.egui_wants_keyboard_input() && self.find.people.rename.is_none() && self.find.people.confirm_delete.is_none() {
            if self.find.people.expanded.is_some() {
                self.find.people.expanded = None;
            } else {
                self.find.people.open = false;
                return;
            }
        }
        let busy = self.find.people.job.as_ref().map(|j| (j.done, j.total));
        let ready = self.find.people.models_ready;
        let has_records = !self.records.is_empty();
        let named = self.find.people.people.len();
        let unnamed: usize = self.find.people.groups.iter().map(|g| g.len()).sum();
        // Header row.
        ui.horizontal(|ui| {
            ui.label(RichText::new("People").size(20.0).strong().color(theme::text()));
            ui.add_space(8.0);
            widgets::dim_text(ui, format!("{named} named · {unnamed} face{} not named yet", plural(unnamed)));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.add(egui::Button::new("Close").shortcut_text("Esc")).clicked() {
                    self.find.people.open = false;
                }
                if let Some((d, t)) = busy {
                    if ui.button("Stop").clicked() {
                        todo.push(Do::Cancel);
                    }
                    widgets::dim_text(ui, format!("Finding faces {d} / {t}"));
                    ui.spinner();
                } else {
                    if ui.add_enabled(ready, egui::Button::new("Find Faces in All Photos")).on_hover_text("Every photo in the catalog; done once per photo").clicked() {
                        todo.push(Do::Find(true));
                    }
                    if ui.add_enabled(ready && has_records, egui::Button::new("Find Faces in Photos Shown")).clicked() {
                        todo.push(Do::Find(false));
                    }
                }
                let mut on = self.find.people.on_import;
                if ui.checkbox(&mut on, "New imports too").on_hover_text("Find faces in newly imported photos in the background").changed() {
                    self.menu_actions.push(super::Action::Find(FindAction::FacesOnImport(on)));
                }
            });
        });
        if !ready {
            widgets::dim_text(ui, "The face models aren't installed. Run scripts/fetch-models.ps1 (YuNet and SFace, about 40 MB; faces never leave this PC).");
        }
        ui.add_space(6.0);
        let cat = &self.catalog;
        let p = &mut self.find.people;
        if p.faces.is_empty() && busy.is_none() {
            ui.add_space(40.0);
            ui.vertical_centered(|ui| {
                ui.label(RichText::new("No faces found yet").size(17.0).color(theme::text()));
                widgets::dim_text(ui, "Press Find Faces to look for faces in your photos. Similar faces are grouped; name a group and TSEVA suggests that person in other photos.");
            });
        }
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            // ---- named people
            if !p.people.is_empty() {
                section_title(ui, "Named People");
                let people = p.people.clone();
                cards(ui, people.len(), |ui, i| {
                    let person = &people[i];
                    let cover = person.cover.or_else(|| p.faces.iter().find(|f| f.confirmed && f.person == Some(person.id)).map(|f| f.id));
                    let n = p.person_photo_count(person.id);
                    let sugg = p.suggestions.iter().find(|(id, _)| *id as i64 == person.id).map_or(0, |s| s.1.len());
                    let tex = cover.and_then(|f| p.crop(ui.ctx(), cat, f).cloned());
                    let resp = face_card(ui, tex.as_ref(), &person.name, &format!("{n} photo{}", plural(n)), sugg);
                    if resp.clicked() {
                        todo.push(Do::ShowPerson(person.id));
                    }
                    resp.on_hover_text("Click to show their photos").context_menu(|ui| {
                        if ui.button("Show Photos").clicked() {
                            todo.push(Do::ShowPerson(person.id));
                            ui.close();
                        }
                        if ui.button("Rename…").clicked() {
                            p.rename = Some((person.id, person.name.clone()));
                            ui.close();
                        }
                        if ui.button("Forget This Person…").clicked() {
                            p.confirm_delete = Some((person.id, person.name.clone()));
                            ui.close();
                        }
                    });
                });
                ui.add_space(10.0);
            }
            // ---- suggestions
            if !p.suggestions.is_empty() {
                section_title(ui, "Suggestions");
                let sugg = p.suggestions.clone();
                for (pid, idx) in sugg {
                    let pid = pid as i64;
                    let name = p.person_name(pid);
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(format!("Is this {name}?")).color(theme::text()));
                        widgets::dim_text(ui, format!("{} face{}", idx.len(), plural(idx.len())));
                        let ids: Vec<i64> = idx.iter().map(|&i| p.faces[i].id).collect();
                        if small(ui, "Yes to All").clicked() {
                            todo.push(Do::NameFaces(ids.clone(), name.clone()));
                        }
                        if small(ui, "None of These").clicked() {
                            todo.push(Do::Reject(ids, pid));
                        }
                    });
                    cards(ui, idx.len().min(60), |ui, k| {
                        let f = p.faces[idx[k]].clone();
                        let tex = p.crop(ui.ctx(), cat, f.id).cloned();
                        ui.vertical(|ui| {
                            let (r, _) = ui.allocate_exact_size(vec2(CARD - 12.0, CARD - 12.0), Sense::hover());
                            paint_face(ui.painter(), r, tex.as_ref());
                            ui.horizontal(|ui| {
                                if small(ui, "Yes").on_hover_text(format!("This is {name}")).clicked() {
                                    todo.push(Do::NameFaces(vec![f.id], name.clone()));
                                }
                                if small(ui, "No").on_hover_text(format!("Not {name}")).clicked() {
                                    todo.push(Do::Reject(vec![f.id], pid));
                                }
                            });
                        });
                    });
                    ui.add_space(8.0);
                }
            }
            // ---- one group, face by face
            if let Some(gi) = p.expanded.filter(|g| *g < p.groups.len()) {
                section_title(ui, "Similar Faces");
                let idx = p.groups[gi].clone();
                ui.horizontal(|ui| {
                    widgets::dim_text(ui, "Untick faces of someone else, then type the name.");
                    let text = p.typed.entry(gi).or_default();
                    let resp = ui.add(egui::TextEdit::singleline(text).hint_text("Who is this?").desired_width(180.0));
                    let enter = resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                    let name = text.clone();
                    if (ui.add_enabled(!name.trim().is_empty(), egui::Button::new("Name Ticked Faces")).clicked() || enter) && !name.trim().is_empty() {
                        let ids: Vec<i64> = idx.iter().map(|&i| p.faces[i].id).filter(|id| !p.unticked.contains(id)).collect();
                        todo.push(Do::NameFaces(ids, name));
                    }
                    if ui.button("Done").clicked() {
                        p.expanded = None;
                    }
                });
                cards(ui, idx.len(), |ui, k| {
                    let f = p.faces[idx[k]].clone();
                    let tex = p.crop(ui.ctx(), cat, f.id).cloned();
                    let (r, resp) = ui.allocate_exact_size(vec2(CARD - 12.0, CARD - 12.0), Sense::click());
                    paint_face(ui.painter(), r, tex.as_ref());
                    let on = !p.unticked.contains(&f.id);
                    let c = r.right_top() + vec2(-12.0, 12.0);
                    ui.painter().circle_filled(c, 8.0, if on { theme::ACCENT } else { Color32::from_black_alpha(140) });
                    if on {
                        ui.painter().line_segment([c + vec2(-4.0, 0.0), c + vec2(-1.0, 3.0)], egui::Stroke::new(1.8, Color32::WHITE));
                        ui.painter().line_segment([c + vec2(-1.0, 3.0), c + vec2(4.0, -3.0)], egui::Stroke::new(1.8, Color32::WHITE));
                    }
                    if resp.on_hover_text("Click to tick or untick").clicked() {
                        if on {
                            p.unticked.insert(f.id);
                        } else {
                            p.unticked.remove(&f.id);
                        }
                    }
                });
                ui.add_space(10.0);
            }
            // ---- groups of unnamed faces
            if !p.groups.is_empty() {
                section_title(ui, "Not Named Yet");
                widgets::dim_text(ui, "Similar faces are grouped. Type a name and press Enter, or click a group to check its faces first.");
                ui.add_space(4.0);
                let n = p.groups.len().min(300);
                cards(ui, n, |ui, gi| {
                    let idx = p.groups[gi].clone();
                    let best = idx.iter().copied().max_by(|&a, &b| p.faces[a].score.total_cmp(&p.faces[b].score)).unwrap_or(idx[0]);
                    let tex = p.crop(ui.ctx(), cat, p.faces[best].id).cloned();
                    ui.vertical(|ui| {
                        let (r, resp) = ui.allocate_exact_size(vec2(CARD - 12.0, CARD - 12.0), Sense::click());
                        paint_face(ui.painter(), r, tex.as_ref());
                        if idx.len() > 1 {
                            super::pill(ui.painter(), r.right_bottom() + vec2(-4.0, -22.0), true, &idx.len().to_string(), Color32::from_black_alpha(170));
                        }
                        if resp.on_hover_text(format!("{} face{}: click to check them one by one", idx.len(), plural(idx.len()))).clicked() {
                            p.expanded = Some(gi);
                            p.unticked.clear();
                        }
                        let text = p.typed.entry(gi).or_default();
                        let resp = ui.add(egui::TextEdit::singleline(text).hint_text("Name").desired_width(CARD - 12.0));
                        if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) && !text.trim().is_empty() {
                            todo.push(Do::NameFaces(idx.iter().map(|&i| p.faces[i].id).collect(), text.clone()));
                        }
                    });
                });
                if p.groups.len() > n {
                    widgets::dim_text(ui, format!("…and {} more single faces", p.groups.len() - n));
                }
            }
        });
        self.people_dialogs(ctx, &mut todo);
        for d in todo {
            match d {
                Do::ShowPerson(pid) => self.show_person(pid),
                Do::NameFaces(ids, name) => self.name_faces(&ids, &name),
                Do::Reject(ids, pid) => {
                    let _ = self.catalog.reject_suggestion(&ids, pid);
                    self.after_people_change();
                }
                Do::Rename(pid, name) => {
                    match self.catalog.rename_person(pid, &name) {
                        Ok(_) => self.status = format!("Renamed to {} (the keyword too)", name.trim()),
                        Err(e) => self.status = format!("Couldn't rename: {e}"),
                    }
                    self.after_people_change();
                }
                Do::Delete(pid) => {
                    let name = self.find.people.person_name(pid);
                    let _ = self.catalog.delete_person(pid);
                    self.status = format!("Forgot {name}; their faces are unnamed again");
                    self.after_people_change();
                }
                Do::Find(all) => self.start_find_faces(ctx, all),
                Do::Cancel => {
                    self.find.people.job = None;
                    self.find.people.reload(&self.catalog);
                    self.status = "Stopped finding faces (what was found is kept)".into();
                }
            }
        }
    }

    fn people_dialogs(&mut self, ctx: &egui::Context, todo: &mut Vec<Do>) {
        let p = &mut self.find.people;
        if let Some((pid, text)) = &mut p.rename {
            let mut done = None;
            egui::Modal::new(egui::Id::unique("rename_person")).show(ctx, |ui| {
                ui.set_width(320.0);
                ui.label(RichText::new("Rename Person").size(16.0).strong());
                widgets::dim_text(ui, "The keyword on their photos changes too. A name already used joins the two.");
                ui.add_space(6.0);
                let r = ui.add(egui::TextEdit::singleline(text).desired_width(f32::INFINITY));
                r.request_focus();
                if r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    done = Some(true);
                }
                ui.add_space(10.0);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.add_enabled(!text.trim().is_empty(), egui::Button::new(RichText::new("Rename").color(Color32::WHITE)).fill(theme::ACCENT).min_size(vec2(84.0, 28.0))).clicked() {
                        done = Some(true);
                    }
                    if ui.add(egui::Button::new("Cancel").min_size(vec2(80.0, 28.0))).clicked() || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                        done = Some(false);
                    }
                });
            });
            match done {
                Some(true) if !text.trim().is_empty() => {
                    todo.push(Do::Rename(*pid, text.clone()));
                    p.rename = None;
                }
                Some(_) => p.rename = None,
                None => {}
            }
        }
        if let Some((pid, name)) = &p.confirm_delete {
            let mut done = None;
            egui::Modal::new(egui::Id::unique("forget_person")).show(ctx, |ui| {
                ui.set_width(340.0);
                ui.label(RichText::new(format!("Forget {name}?")).size(16.0).strong());
                ui.add_space(6.0);
                ui.label("Their faces become unnamed again and the keyword comes off their photos. The photos are not touched.");
                ui.add_space(12.0);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.add(egui::Button::new(RichText::new("Forget").color(Color32::WHITE)).fill(Color32::from_rgb(200, 60, 55)).min_size(vec2(84.0, 28.0))).clicked() {
                        done = Some(true);
                    }
                    if ui.add(egui::Button::new("Cancel").min_size(vec2(80.0, 28.0))).clicked() || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                        done = Some(false);
                    }
                });
            });
            match done {
                Some(true) => {
                    todo.push(Do::Delete(*pid));
                    p.confirm_delete = None;
                }
                Some(false) => p.confirm_delete = None,
                None => {}
            }
        }
    }
}

fn section_title(ui: &mut egui::Ui, t: &str) {
    ui.add_space(4.0);
    ui.label(RichText::new(t).size(14.0).strong().color(theme::text()));
    ui.add_space(2.0);
}

/// Lays out `n` cards in rows that fill the width.
fn cards(ui: &mut egui::Ui, n: usize, mut card: impl FnMut(&mut egui::Ui, usize)) {
    let per_row = ((ui.available_width() + 8.0) / (CARD + 8.0)).floor().max(1.0) as usize;
    for row in 0..n.div_ceil(per_row) {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            for i in row * per_row..(row * per_row + per_row).min(n) {
                ui.allocate_ui(vec2(CARD, CARD + 40.0), |ui| card(ui, i));
            }
        });
        ui.add_space(6.0);
    }
}

fn paint_face(p: &egui::Painter, r: Rect, tex: Option<&TextureHandle>) {
    p.rect_filled(r, 8.0, theme::ui(Color32::from_rgb(44, 44, 46)));
    if let Some(t) = tex {
        p.add(egui::Shape::Rect(egui::epaint::RectShape::filled(r, 8.0, Color32::WHITE).with_texture(t.id(), super::UV)));
    }
}

/// A person's card: face, name, photo count, open suggestions.
fn face_card(ui: &mut egui::Ui, tex: Option<&TextureHandle>, name: &str, sub: &str, suggestions: usize) -> egui::Response {
    let (r, resp) = ui.allocate_exact_size(vec2(CARD - 12.0, CARD + 24.0), Sense::click());
    let face = Rect::from_min_size(r.min, vec2(CARD - 12.0, CARD - 12.0));
    if resp.hovered() {
        ui.painter().rect_filled(r.expand(3.0), 9.0, theme::ui(Color32::from_rgb(52, 52, 55)));
    }
    paint_face(ui.painter(), face, tex);
    let font = egui::FontId::proportional(13.0);
    let name = ui.painter().layout(name.to_string(), font, theme::text(), CARD - 12.0);
    ui.painter().galley(face.left_bottom() + vec2(0.0, 4.0), name, theme::text());
    ui.painter().text(face.left_bottom() + vec2(0.0, 22.0), egui::Align2::LEFT_TOP, sub, egui::FontId::proportional(11.5), theme::text_dim());
    if suggestions > 0 {
        super::pill(ui.painter(), face.right_top() + vec2(-4.0, 4.0), true, &format!("{suggestions} to check"), theme::ACCENT);
    }
    resp
}
