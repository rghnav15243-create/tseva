//! The Import tab: pick a memory card or folder, see its photos, cull them before they go in
//! (TSEVA's Choose Best, or by hand), and import with settings: add in place, copy or move,
//! into date folders, renamed, without duplicates, with a preset applied.

use super::*;
use crate::widgets;
use tseva_cull::Analysis;
use tseva_catalog::transfer::{Journal, TransferMode};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::Mutex;
use eframe::egui::Stroke;

/// Ids for the photos shown in Import (they're not in the catalog yet).
const IMPORT_BASE: i64 = 1 << 40;

#[derive(Clone)]
pub(super) struct IFile {
    pub path: PathBuf,
    pub name: String,
    pub size: u64,
    pub mtime: i64,
    pub time: i64,
    pub flip: i32,
    pub checked: bool,
    /// Already in this catalog (this very file, or one with the same name and size).
    pub in_catalog: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Mode {
    Add,
    Copy,
    Move,
}

pub(super) struct ImportSettings {
    pub mode: Mode,
    pub dest: Option<PathBuf>,
    /// 0 none, 1 by date (2026/2026-12-15), 2 one folder named `sub_name`.
    pub sub: u8,
    pub sub_name: String,
    pub rename: bool,
    pub skip_dups: bool,
    /// "Folder/Name" of a preset to apply, or empty.
    pub preset: String,
    pub best_after: bool,
    /// Look in the source's subfolders too (a card's DCIM\100MSDCF…).
    pub subfolders: bool,
}

impl ImportSettings {
    pub(super) fn load(c: &Catalog) -> Self {
        let t = c.setting("import.settings").ok().flatten().unwrap_or_default();
        let get = |k: &str| t.split('\n').find_map(|l| l.strip_prefix(&format!("{k}=")).map(str::to_string));
        Self {
            mode: match get("mode").as_deref() {
                Some("copy") => Mode::Copy,
                Some("move") => Mode::Move,
                _ => Mode::Add,
            },
            dest: get("dest").filter(|s| !s.is_empty()).map(PathBuf::from),
            sub: get("sub").and_then(|s| s.parse().ok()).unwrap_or(1),
            sub_name: get("sub_name").unwrap_or_default(),
            rename: get("rename").as_deref() == Some("1"),
            skip_dups: get("skip_dups").as_deref() != Some("0"),
            preset: get("preset").unwrap_or_default(),
            best_after: get("best_after").as_deref() == Some("1"),
            subfolders: get("subfolders").as_deref() != Some("0"),
        }
    }
    pub(super) fn save(&self, c: &Catalog) {
        let mode = match self.mode {
            Mode::Add => "add",
            Mode::Copy => "copy",
            Mode::Move => "move",
        };
        let t = format!(
            "mode={mode}\ndest={}\nsub={}\nsub_name={}\nrename={}\nskip_dups={}\npreset={}\nbest_after={}\nsubfolders={}",
            self.dest.as_ref().map(|d| d.to_string_lossy().into_owned()).unwrap_or_default(),
            self.sub,
            self.sub_name.replace('\n', " "),
            u8::from(self.rename),
            u8::from(self.skip_dups),
            self.preset,
            u8::from(self.best_after),
            u8::from(self.subfolders)
        );
        let _ = c.set_setting("import.settings", &t);
    }
}

struct Cull {
    rx: Receiver<(usize, Result<Analysis, String>)>,
    cancel: Arc<AtomicBool>,
    done: usize,
    total: usize,
}

pub(super) struct ImportUi {
    pub source: Option<PathBuf>,
    pub files: Vec<IFile>,
    scanning: Option<Receiver<Vec<IFile>>>,
    pub settings: ImportSettings,
    cull: Option<Cull>,
    analyses: HashMap<usize, Analysis>,
    /// After culling: the best of a burst, or why a frame lost.
    verdicts: HashMap<usize, (bool, usize, String)>,
    running: Option<(Receiver<Result<ImportDone, String>>, Arc<AtomicUsize>, usize)>,
    pub thumb: f32,
}

pub(super) struct ImportDone {
    folders: Vec<PathBuf>,
    /// Source path → where it went.
    moved: Vec<(PathBuf, PathBuf)>,
}

impl ImportUi {
    pub(super) fn new(c: &Catalog) -> Self {
        Self { source: None, files: Vec::new(), scanning: None, settings: ImportSettings::load(c), cull: None, analyses: HashMap::new(), verdicts: HashMap::new(), running: None, thumb: 150.0 }
    }
    pub(super) fn culled(&self) -> bool {
        !self.verdicts.is_empty()
    }
    pub(super) fn busy(&self) -> bool {
        self.scanning.is_some() || self.cull.is_some() || self.running.is_some()
    }
}

/// Memory cards: drives with a DCIM folder.
fn cards() -> Vec<PathBuf> {
    (b'D'..=b'Z').map(|l| PathBuf::from(format!("{}:\\", l as char))).filter(|d| d.join("DCIM").is_dir()).collect()
}


/// (year, month, day) of a Unix time (UTC; capture times are stored as the camera wrote them).
pub(super) fn ymd(secs: i64) -> (i64, u32, u32) {
    let z = secs.div_euclid(86_400) + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

impl TsevaApp {
    pub(super) fn open_import(&mut self) {
        self.commit_develop();
        if self.importer.is_none() {
            self.importer = Some(ImportUi::new(&self.catalog));
        }
        self.view = View::Import;
        let has_source = self.importer.as_ref().is_some_and(|i| i.source.is_some());
        if !has_source {
            // A card if one is in, else nothing yet.
            if let Some(c) = cards().into_iter().next() {
                self.import_source(c);
            }
        }
    }

    pub(super) fn import_source(&mut self, dir: PathBuf) {
        let Some(imp) = &mut self.importer else { return };
        if let Some(c) = imp.cull.take() {
            c.cancel.store(true, Ordering::Relaxed);
        }
        imp.source = Some(dir.clone());
        imp.files.clear();
        imp.analyses.clear();
        imp.verdicts.clear();
        let mut recent: Vec<String> = self.catalog.setting("import.recent").ok().flatten().unwrap_or_default().lines().map(str::to_string).collect();
        let key = dir.to_string_lossy().into_owned();
        recent.retain(|r| *r != key);
        recent.insert(0, key);
        recent.truncate(6);
        let _ = self.catalog.set_setting("import.recent", &recent.join("\n"));
        let (tx, rx) = channel();
        let (cat_path, ctx) = (self.catalog_path.clone(), self.egui_ctx.clone());
        let depth = if imp.settings.subfolders { tseva_catalog::SUBFOLDER_DEPTH } else { 0 };
        std::thread::spawn(move || {
            let paths = tseva_catalog::list_photo_files_deep(&dir, depth).unwrap_or_default();
            let cat = Catalog::open(&cat_path).ok();
            // Headers in parallel: capture time and orientation.
            let next = AtomicUsize::new(0);
            let out: Mutex<Vec<IFile>> = Mutex::new(Vec::with_capacity(paths.len()));
            let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).min(8);
            std::thread::scope(|s| {
                for _ in 0..threads {
                    s.spawn(|| loop {
                        let i = next.fetch_add(1, Ordering::Relaxed);
                        let Some(p) = paths.get(i) else { break };
                        let Ok((size, mtime)) = tseva_catalog::file_stamp(p) else { continue };
                        let (time, flip) = tseva_raw::RawFile::open(p).map(|r| r.info()).map(|i| (i.timestamp, i.flip)).unwrap_or((mtime, 0));
                        let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                        out.lock().unwrap().push(IFile { path: p.clone(), name, size, mtime, time, flip, checked: true, in_catalog: false });
                    });
                }
            });
            let mut files = out.into_inner().unwrap();
            files.sort_by(|a, b| (a.time, &a.name).cmp(&(b.time, &b.name)));
            if let Some(c) = &cat {
                for f in &mut files {
                    f.in_catalog = c.has_file_like(&f.name, f.size).unwrap_or(false);
                }
            }
            let _ = tx.send(files);
            ctx.request_repaint();
        });
        imp.scanning = Some(rx);
    }

    /// Cull before importing: measure every photo, group the bursts, rank each one.
    pub(super) fn import_cull(&mut self) {
        let Some(imp) = &mut self.importer else { return };
        let todo: Vec<(usize, PathBuf)> = imp.files.iter().enumerate().filter(|(i, f)| !imp.analyses.contains_key(i) && !tseva_raw::is_video_path(&f.path)).map(|(i, f)| (i, f.path.clone())).collect();
        let total = todo.len();
        if total == 0 {
            Self::import_rank(imp);
            return;
        }
        let (tx, rx) = channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let queue = Arc::new(todo);
        let next = Arc::new(AtomicUsize::new(0));
        let threads = (std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4) / 2).max(1);
        for _ in 0..threads {
            let (tx, cancel, queue, next, ctx, models) = (tx.clone(), cancel.clone(), queue.clone(), next.clone(), self.egui_ctx.clone(), self.models.clone());
            std::thread::spawn(move || loop {
                if cancel.load(Ordering::Relaxed) {
                    return;
                }
                let i = next.fetch_add(1, Ordering::Relaxed);
                let Some((idx, path)) = queue.get(i).cloned() else { return };
                let m = models.wait().clone();
                let res = tseva_cull::analyze_file(&path, m.as_deref()).map_err(|e| e.to_string());
                if tx.send((idx, res)).is_err() {
                    return;
                }
                ctx.request_repaint();
            });
        }
        imp.cull = Some(Cull { rx, cancel, done: 0, total });
    }

    fn import_rank(imp: &mut ImportUi) {
        let idx: Vec<usize> = (0..imp.files.len()).filter(|i| imp.analyses.contains_key(i)).collect();
        let items: Vec<(i64, &[u8; tseva_cull::LOOK_LEN])> = idx.iter().map(|i| (imp.files[*i].time, &imp.analyses[i].look)).collect();
        let groups = tseva_cull::group(&items, tseva_cull::GroupParams::default());
        imp.verdicts.clear();
        for g in groups {
            let members: Vec<usize> = idx[g].to_vec();
            let a: Vec<Analysis> = members.iter().map(|i| imp.analyses[i]).collect();
            for (m, v) in members.iter().zip(tseva_cull::rank(&a)) {
                let why = v.reasons.first().cloned().unwrap_or_default();
                imp.verdicts.insert(*m, (v.best, members.len(), why));
            }
        }
        // Keep the best of each burst (and every single shot), leave out the rest.
        for (i, f) in imp.files.iter_mut().enumerate() {
            if let Some((best, n, _)) = imp.verdicts.get(&i) {
                f.checked = *best || *n == 1;
            }
        }
    }

    fn poll_importer(&mut self, ctx: &egui::Context) {
        let Some(imp) = &mut self.importer else { return };
        if let Some(rx) = &imp.scanning {
            if let Ok(files) = rx.try_recv() {
                imp.scanning = None;
                let skip = imp.settings.skip_dups;
                imp.files = files.into_iter().map(|mut f| {
                    f.checked = !(skip && f.in_catalog);
                    f
                }).collect();
            }
        }
        if let Some(c) = &mut imp.cull {
            for (i, r) in c.rx.try_iter().collect::<Vec<_>>() {
                c.done += 1;
                if let Ok(a) = r {
                    imp.analyses.insert(i, a);
                }
            }
            if c.done >= c.total {
                imp.cull = None;
                Self::import_rank(imp);
            }
        }
        let done = imp.running.as_ref().and_then(|(rx, _, _)| rx.try_recv().ok());
        if let Some(res) = done {
            let analyses: HashMap<PathBuf, Analysis> = imp.analyses.iter().filter_map(|(i, a)| imp.files.get(*i).map(|f| (f.path.clone(), *a))).collect();
            let preset = imp.settings.preset.clone();
            let best_after = imp.settings.best_after;
            imp.running = None;
            match res {
                Ok(done) => {
                    let n = done.moved.len();
                    // Show the folder that got the most photos.
                    let mut counts: HashMap<&PathBuf, usize> = HashMap::new();
                    for (_, to) in &done.moved {
                        if let Some(p) = to.parent() {
                            if let Some(f) = done.folders.iter().find(|f| f.as_path() == p) {
                                *counts.entry(f).or_default() += 1;
                            }
                        }
                    }
                    let show = counts.into_iter().max_by_key(|(_, c)| *c).map(|(f, _)| f.clone()).or_else(|| done.folders.first().cloned());
                    if let Some(f) = show {
                        self.open_folder(ctx, f);
                    }
                    // What we learnt while culling counts; the preset goes on the new photos.
                    let p = self.presets().into_iter().find(|p| format!("{}/{}", p.folder, p.name) == preset);
                    let by_path: HashMap<PathBuf, (i64, f32)> = self.records.iter().filter(|r| r.id > 0).map(|r| (r.path.clone(), (r.id, r.iso))).collect();
                    for (from, to) in &done.moved {
                        let Some((id, iso)) = by_path.get(to) else { continue };
                        if let Some(a) = analyses.get(from) {
                            let _ = self.catalog.save_analysis(*id, a);
                            self.analyses.insert(*id, *a);
                        }
                        if let Some(p) = &p {
                            let _ = self.catalog.set_edit_params(*id, &p.apply_iso(&tseva_develop::Params::default(), *iso).to_text());
                        }
                    }
                    self.groups_dirty = true;
                    if p.is_some() {
                        self.load_edited_thumbs();
                    }
                    self.status = format!("Imported {n} photo{}", if n == 1 { "" } else { "s" });
                    if best_after {
                        self.apply(ctx, Action::Cull);
                    }
                }
                Err(e) => self.status = format!("Import failed: {e}"),
            }
        }
    }

    fn run_import(&mut self) {
        let Some(imp) = &mut self.importer else { return };
        let s = &imp.settings;
        let chosen: Vec<IFile> = imp.files.iter().filter(|f| f.checked).cloned().collect();
        // Only new photos are left out: an unticked photo that's already in the catalog stays.
        let left_out: Vec<PathBuf> = imp.files.iter().filter(|f| !f.checked && !f.in_catalog).map(|f| f.path.clone()).collect();
        if chosen.is_empty() {
            return;
        }
        if s.mode != Mode::Add && s.dest.is_none() {
            self.status = "Choose where to copy the photos to".into();
            return;
        }
        s.save(&self.catalog);
        let (mode, dest, sub, sub_name, rename) = (s.mode, s.dest.clone(), s.sub, s.sub_name.clone(), s.rename);
        let progress = Arc::new(AtomicUsize::new(0));
        let total = chosen.len();
        let (tx, rx) = channel();
        let (cat_path, ctx, prog, data_dir) = (self.catalog_path.clone(), self.egui_ctx.clone(), progress.clone(), self.data_dir.clone());
        std::thread::spawn(move || {
            let res = (|| -> Result<ImportDone, String> {
                let mut cat = Catalog::open(&cat_path).map_err(|e| e.to_string())?;
                let mut plan: Vec<(PathBuf, PathBuf)> = Vec::new();
                let mut seq: HashMap<String, u32> = HashMap::new();
                for f in &chosen {
                    let to = match mode {
                        Mode::Add => f.path.clone(),
                        _ => {
                            let (y, m, d) = ymd(f.time);
                            let mut dir = dest.clone().unwrap();
                            match sub {
                                1 => dir = dir.join(format!("{y}")).join(format!("{y}-{m:02}-{d:02}")),
                                2 if !sub_name.trim().is_empty() => dir = dir.join(sub_name.trim()),
                                _ => {}
                            }
                            std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
                            let name = if rename {
                                let ext = f.path.extension().map(|e| e.to_string_lossy().into_owned()).unwrap_or_default();
                                let key = format!("{y}-{m:02}-{d:02}");
                                let n = seq.entry(key.clone()).or_insert(0);
                                // Next free number in that folder.
                                loop {
                                    *n += 1;
                                    let cand = dir.join(format!("{key}_{:04}.{ext}", n));
                                    if !cand.exists() {
                                        break cand.file_name().unwrap().to_string_lossy().into_owned();
                                    }
                                }
                            } else {
                                f.name.clone()
                            };
                            dir.join(name)
                        }
                    };
                    plan.push((f.path.clone(), to));
                }
                // Copy and Move are written down first and every file is checked after it is
                // copied (size and hash); a Move removes the original only after that. If
                // TSEVA stops half way, the next start offers to resume or roll back.
                let moved = if mode == Mode::Add {
                    plan.clone()
                } else {
                    let tmode = if mode == Mode::Move { TransferMode::Move } else { TransferMode::Copy };
                    let mut journal = Journal::create(&data_dir.join("journals"), tmode, &cat_path, &plan).map_err(|e| format!("couldn't start the import record: {e}"))?;
                    let done = journal.run(&|n| {
                        prog.store(n, Ordering::Relaxed);
                        ctx.request_repaint();
                    })?;
                    let folders = register_import(&mut cat, &done, &[])?;
                    journal.finish();
                    return Ok(ImportDone { folders, moved: done });
                };
                let folders = register_import(&mut cat, &moved, &left_out)?;
                Ok(ImportDone { folders, moved })
            })();
            let _ = tx.send(res);
            ctx.request_repaint();
        });
        imp.running = Some((rx, progress, total));
    }

    // ---------------------------------------------------------------- the view

    pub(super) fn import_panel(&mut self, ui: &mut egui::Ui) {
        let presets: Vec<String> = self.presets().iter().map(|p| format!("{}/{}", p.folder, p.name)).collect();
        let Some(imp) = &mut self.importer else { return };
        let s = &mut imp.settings;
        let mut go = false;
        let mut pick_dest = false;
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            ui.add_space(8.0);
            ui.label(RichText::new("Import Settings").size(17.0).strong());
            ui.add_space(10.0);
            let mut m = match s.mode {
                Mode::Add => 0,
                Mode::Copy => 1,
                Mode::Move => 2,
            };
            if widgets::segmented(ui, &mut m, &["Add", "Copy", "Move"]) {
                s.mode = [Mode::Add, Mode::Copy, Mode::Move][m];
            }
            ui.add_space(4.0);
            widgets::dim_text(ui, match s.mode {
                Mode::Add => "The photos stay where they are and join the catalog.",
                Mode::Copy => "Copies the photos to a folder of yours, then adds the copies. The card is left as it was.",
                Mode::Move => "Moves the photos to a folder of yours and adds them there.",
            });
            if s.mode != Mode::Add {
                ui.add_space(12.0);
                ui.label(RichText::new("Destination").strong());
                ui.horizontal(|ui| {
                    let name = s.dest.as_ref().map_or("Choose a folder…".to_string(), |d| d.to_string_lossy().into_owned());
                    if ui.add_sized([ui.available_width(), 26.0], egui::Button::new(name).truncate()).clicked() {
                        pick_dest = true;
                    }
                });
                ui.horizontal(|ui| {
                    widgets::dim_text(ui, "Into");
                    egui::ComboBox::from_id_salt("import_sub").width(ui.available_width() - 4.0).selected_text(["The folder itself", "Folders by date", "A new folder named…"][s.sub.min(2) as usize]).show_ui(ui, |ui| {
                        ui.selectable_value(&mut s.sub, 0, "The folder itself");
                        ui.selectable_value(&mut s.sub, 1, "Folders by date").on_hover_text("2026 / 2026-12-15");
                        ui.selectable_value(&mut s.sub, 2, "A new folder named…");
                    });
                });
                if s.sub == 2 {
                    ui.add(egui::TextEdit::singleline(&mut s.sub_name).hint_text("e.g. Wedding Dana").desired_width(f32::INFINITY));
                }
                ui.add_space(6.0);
                ui.checkbox(&mut s.rename, "Rename to date and number").on_hover_text("2026-12-15_0001.CR3");
            }
            ui.add_space(12.0);
            ui.label(RichText::new("While Importing").strong());
            if ui.checkbox(&mut s.skip_dups, "Leave out photos already in the catalog").changed() {
                let skip = s.skip_dups;
                for f in &mut imp.files {
                    if f.in_catalog {
                        f.checked = !skip;
                    }
                }
            }
            ui.horizontal(|ui| {
                widgets::dim_text(ui, "Preset");
                let shown = if s.preset.is_empty() { "None".to_string() } else { s.preset.rsplit('/').next().unwrap_or("").to_string() };
                egui::ComboBox::from_id_salt("import_preset").width(ui.available_width() - 4.0).selected_text(shown).height(400.0).show_ui(ui, |ui| {
                    ui.selectable_value(&mut s.preset, String::new(), "None");
                    for p in &presets {
                        ui.selectable_value(&mut s.preset, p.clone(), p.replace('/', "  ›  "));
                    }
                });
            });
            ui.checkbox(&mut s.best_after, "Choose best photos after importing");
            ui.add_space(18.0);
            let n = imp.files.iter().filter(|f| f.checked).count();
            let label = match &imp.running {
                Some((_, p, t)) => format!("Importing {} of {t}…", p.load(Ordering::Relaxed)),
                None => format!("Import {n} Photo{}", if n == 1 { "" } else { "s" }),
            };
            let enabled = n > 0 && imp.running.is_none() && imp.scanning.is_none() && (s.mode == Mode::Add || s.dest.is_some());
            if ui
                .add_enabled(enabled, egui::Button::new(RichText::new(label).size(14.0).color(Color32::WHITE)).fill(theme::ACCENT).min_size(vec2(ui.available_width(), 36.0)))
                .on_disabled_hover_text("Tick some photos, and choose a destination for Copy or Move")
                .clicked()
            {
                go = true;
            }
        });
        if pick_dest {
            if let Some(d) = rfd::FileDialog::new().set_title("Copy photos to").pick_folder() {
                s.dest = Some(d);
            }
        }
        if go {
            self.run_import();
        }
    }

    pub(super) fn import_view(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        self.poll_importer(&ctx);
        let recent: Vec<PathBuf> = self.catalog.setting("import.recent").ok().flatten().unwrap_or_default().lines().map(PathBuf::from).filter(|p| p.is_dir()).collect();
        let Some(imp) = &mut self.importer else { return };
        let mut source: Option<PathBuf> = None;
        let mut choose = false;
        let mut cull = false;
        // Top: where from, and the selection tools.
        ui.horizontal(|ui| {
            ui.set_min_height(34.0);
            widgets::dim_text(ui, "From");
            let short = |p: &Path| {
                let parts: Vec<String> = p.components().rev().take(2).map(|c| c.as_os_str().to_string_lossy().trim_end_matches('\\').to_string()).collect();
                parts.into_iter().rev().collect::<Vec<_>>().join(" › ")
            };
            let cur = imp.source.as_deref().map_or("Choose a source".to_string(), short);
            egui::ComboBox::from_id_salt("import_source").width(240.0).truncate().selected_text(cur).show_ui(ui, |ui| {
                for c in cards() {
                    if ui.selectable_label(false, format!("Memory card  {}", c.display())).clicked() {
                        source = Some(c.join("DCIM"));
                    }
                }
                for r in &recent {
                    if ui.selectable_label(imp.source.as_ref() == Some(r), short(r)).on_hover_text(r.to_string_lossy()).clicked() {
                        source = Some(r.clone());
                    }
                }
                ui.separator();
                if ui.selectable_label(false, "Choose a Folder…").clicked() {
                    choose = true;
                }
            });
            if ui.button("Choose…").clicked() {
                choose = true;
            }
            if ui.checkbox(&mut imp.settings.subfolders, "Include Subfolders").on_hover_text("Also import the photos in this folder's subfolders").changed() {
                imp.settings.save(&self.catalog);
                if source.is_none() {
                    source = imp.source.clone();
                }
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let n = imp.files.len();
                let k = imp.files.iter().filter(|f| f.checked).count();
                if let Some(c) = &imp.cull {
                    ui.spinner();
                    widgets::dim_text(ui, format!("Choosing… {}/{}", c.done, c.total));
                } else if ui
                    .add_enabled(n > 0 && imp.scanning.is_none(), egui::Button::new(RichText::new("Choose Best Photos").color(Color32::WHITE)).fill(theme::ACCENT))
                    .on_hover_text("Find bursts and tick only the best frame of each (sharpness, eyes open, smiles, exposure)")
                    .clicked()
                {
                    cull = true;
                }
                if ui.add_enabled(n > 0, egui::Button::new("Untick All")).clicked() {
                    imp.files.iter_mut().for_each(|f| f.checked = false);
                }
                if ui.add_enabled(n > 0, egui::Button::new("Tick All")).clicked() {
                    imp.files.iter_mut().for_each(|f| f.checked = true);
                }
                widgets::dim_text(ui, format!("{k} of {n} ticked"));
            });
        });
        ui.add_space(6.0);
        if imp.scanning.is_some() {
            ui.centered_and_justified(|ui| {
                ui.spinner();
            });
        } else if imp.files.is_empty() {
            ui.centered_and_justified(|ui| {
                let t = if imp.source.is_none() {
                    "Put in a memory card, or choose a folder of photos to import."
                } else {
                    if imp.settings.subfolders { "No photos in this folder or its subfolders." } else { "No photos in this folder. Tick Include Subfolders to look inside its subfolders." }
                };
                ui.label(RichText::new(t).size(15.0).color(theme::text_dim()));
            });
        } else {
            let pad = 6.0;
            let side = imp.thumb;
            let cell = vec2(side + 2.0 * pad, side * 0.75 + 2.0 * pad + 18.0);
            let cols = ((ui.available_width() / cell.x).floor() as usize).max(1);
            let rows = imp.files.len().div_ceil(cols);
            let mut want: Vec<(i64, Source)> = Vec::new();
            let mut toggle: Option<usize> = None;
            let mut drawn: Vec<i64> = Vec::new();
            egui::ScrollArea::vertical().auto_shrink([false, false]).show_rows(ui, cell.y, rows, |ui, range| {
                for row in range {
                    ui.horizontal(|ui| {
                        for col in 0..cols {
                            let i = row * cols + col;
                            let Some(f) = imp.files.get(i) else { break };
                            let (rect, resp) = ui.allocate_exact_size(cell, Sense::click());
                            let p = ui.painter_at(rect);
                            let id = IMPORT_BASE + i as i64;
                            drawn.push(id);
                            let img_area = Rect::from_min_size(rect.min + vec2(pad, pad), vec2(side, side * 0.75));
                            if resp.hovered() {
                                p.rect_filled(rect.shrink(1.0), 6.0, theme::ui(Color32::from_rgb(40, 40, 43)));
                            }
                            match self.thumbs.get(&id) {
                                Some(t) => {
                                    let r = fit(t.resolution_vec2(), img_area);
                                    p.image(t.id(), r, UV, if f.checked { Color32::WHITE } else { Color32::from_gray(90) });
                                }
                                None => {
                                    p.rect_filled(img_area.shrink(8.0), 4.0, theme::ui(Color32::from_rgb(44, 44, 47)));
                                    want.push((id, Source { path: f.path.clone(), file_size: f.size, mtime: f.mtime, flip: f.flip }));
                                }
                            }
                            // Tick, top left.
                            let tick = img_area.left_top() + vec2(14.0, 14.0);
                            p.circle_filled(tick, 9.0, if f.checked { theme::ACCENT } else { Color32::from_black_alpha(120) });
                            p.circle_stroke(tick, 9.0, Stroke::new(1.5, Color32::WHITE));
                            if f.checked {
                                p.line_segment([tick + vec2(-4.0, 0.0), tick + vec2(-1.0, 3.5)], Stroke::new(2.0, Color32::WHITE));
                                p.line_segment([tick + vec2(-1.0, 3.5), tick + vec2(4.5, -3.5)], Stroke::new(2.0, Color32::WHITE));
                            }
                            let mut badge = None;
                            if f.in_catalog {
                                badge = Some(("In catalog", theme::ui(Color32::from_rgb(90, 90, 96))));
                            }
                            if let Some((best, n, _)) = imp.verdicts.get(&i) {
                                if *best && *n > 1 {
                                    badge = Some(("BEST", Color32::from_rgb(48, 160, 80)));
                                }
                            }
                            if let Some((t, c)) = badge {
                                pill(&p, img_area.right_top() + vec2(-6.0, 6.0), true, t, c);
                            }
                            let caption = match imp.verdicts.get(&i) {
                                Some((false, n, why)) if *n > 1 && !why.is_empty() => why.clone(),
                                _ => f.name.clone(),
                            };
                            p.text(rect.center_bottom() + vec2(0.0, -12.0), Align2::CENTER_CENTER, caption, FontId::proportional(11.5), theme::text_dim());
                            if resp.clicked() {
                                toggle = Some(i);
                            }
                        }
                    });
                }
            });
            if let Some(i) = toggle {
                imp.files[i].checked = !imp.files[i].checked;
            }
            if !want.is_empty() {
                self.loader.want_thumbs(want);
            }
            // Keep GPU memory bounded on big cards: drop import thumbnails far from view.
            if self.thumbs.keys().filter(|k| **k >= IMPORT_BASE).count() > 400 {
                self.thumbs.retain(|id, _| *id < IMPORT_BASE || drawn.contains(id));
            }
        }
        if choose {
            if let Some(d) = rfd::FileDialog::new().set_title("Import photos from").pick_folder() {
                source = Some(d);
            }
        }
        if let Some(s) = source {
            self.import_source(s);
        }
        if cull {
            self.import_cull();
        }
        if self.importer.as_ref().is_some_and(ImportUi::busy) {
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
        }
    }
}

/// Lets freshly transferred files into a catalog and reads their folders; returns the
/// folders. `left_out` are photos that stay out when their folder is read again.
pub(super) fn register_import(cat: &mut Catalog, moved: &[(PathBuf, PathBuf)], left_out: &[PathBuf]) -> Result<Vec<PathBuf>, String> {
    let dests: Vec<PathBuf> = moved.iter().map(|m| m.1.clone()).collect();
    cat.include_files(&dests).map_err(|e| e.to_string())?;
    if !left_out.is_empty() {
        cat.exclude_files(left_out).map_err(|e| e.to_string())?;
    }
    let mut folders: Vec<PathBuf> = dests.iter().filter_map(|p| p.parent().map(Path::to_path_buf)).collect();
    folders.sort();
    folders.dedup();
    for f in &folders {
        // Just the photos chosen: each folder on its own, never its subfolders.
        cat.import_folder_with(f, false, &|_, _| {}).map_err(|e| e.to_string())?;
    }
    Ok(folders)
}
