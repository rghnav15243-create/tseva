//! Catalog menu → Import Lightroom Catalog…: reads a Lightroom Classic `.lrcat` (never
//! changing it), shows what's in it, lets you choose what to bring over, imports in the
//! background and ends with a migration report that is also saved as a text file.

use super::*;
use crate::widgets;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use tseva_catalog::lrcat::{self, LrOptions, LrReport, LrRoot, LrSummary};

/// Progress shared with the worker: stage (0 checking files, 1 writing), done, total.
#[derive(Default)]
struct Progress {
    stage: AtomicUsize,
    done: AtomicUsize,
    total: AtomicUsize,
}

struct Choices {
    summary: LrSummary,
    opts: LrOptions,
    /// Add to a new catalog instead of the open one.
    new_catalog: bool,
    /// Where each root folder is now (None: where Lightroom had it).
    relinks: Vec<Option<PathBuf>>,
}

struct Running {
    rx: Receiver<Result<LrReport, String>>,
    progress: Arc<Progress>,
    cancel: Arc<AtomicBool>,
    /// The new catalog being made, if that was chosen.
    new_catalog: Option<PathBuf>,
}

struct Finished {
    text: String,
    saved: Option<PathBuf>,
}

enum Stage {
    Scanning(Receiver<Result<LrSummary, String>>),
    Choose(Box<Choices>),
    Running(Running),
    Done(Finished),
    Failed(String),
}

pub(super) struct LrImportUi {
    path: PathBuf,
    stage: Stage,
}

/// 12340 → "12,340".
fn num(n: usize) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{} {}", num(n), if n == 1 { one } else { many })
}

/// The one-line summary shown before importing.
fn summary_line(s: &LrSummary) -> String {
    format!(
        "Found {} in {}, {}, {}",
        plural(s.photos, "photo", "photos"),
        plural(s.folders, "folder", "folders"),
        plural(s.collections + s.smart_collections, "collection", "collections"),
        plural(s.edited, "edited photo", "edited photos"),
    )
}

impl TsevaApp {
    /// Catalog menu entry: pick the `.lrcat`, then read it.
    pub(super) fn open_lr_import(&mut self) {
        let Some(path) = rfd::FileDialog::new().set_title("Import Lightroom Catalog").add_filter("Lightroom catalog", &["lrcat"]).pick_file() else { return };
        self.start_lr_scan(path);
    }

    pub(super) fn start_lr_scan(&mut self, path: PathBuf) {
        let (tx, rx) = channel();
        let p = path.clone();
        std::thread::spawn(move || {
            let _ = tx.send(lrcat::summary(&p));
        });
        self.lr_import = Some(LrImportUi { path, stage: Stage::Scanning(rx) });
    }

    /// Screenshot tests: TSEVA_LRCAT=<file.lrcat> with TSEVA_SCREENSHOT_VIEW=lrcat-import (the
    /// summary dialog), lrcat-relink (with the first root folder moved to $TSEVA_LRCAT_ROOT)
    /// or lrcat-done (imports into this catalog and shows the report).
    pub(super) fn lr_shot_setup(&mut self, ctx: &egui::Context, mode: &str, frame: u32) {
        if !mode.starts_with("lrcat") {
            return;
        }
        if frame == 5 {
            if let Some(p) = std::env::var_os("TSEVA_LRCAT") {
                self.start_lr_scan(PathBuf::from(p));
            }
        }
        let root = std::env::var_os("TSEVA_LRCAT_ROOT").map(PathBuf::from);
        let go = mode == "lrcat-done";
        let mut start = false;
        if let Some(LrImportUi { stage: Stage::Choose(c), .. }) = &mut self.lr_import {
            if mode != "lrcat-import" {
                if let (Some(r), Some(first)) = (root, c.relinks.first_mut()) {
                    *first = Some(r);
                }
            }
            c.opts.overwrite_existing = go; // the photos are in the catalog already
            start = go;
        }
        if start {
            self.run_lr_import(ctx);
        }
    }

    /// True when the dialog has reached the state the screenshot mode wants.
    pub(super) fn lr_shot_ready(&self, mode: &str) -> bool {
        match (&self.lr_import, mode) {
            (Some(LrImportUi { stage: Stage::Choose(_), .. }), "lrcat-import" | "lrcat-relink") => true,
            (Some(LrImportUi { stage: Stage::Done(_), .. }), "lrcat-done") => true,
            (Some(LrImportUi { stage: Stage::Failed(_), .. }), _) => true,
            _ => false,
        }
    }

    fn run_lr_import(&mut self, ctx: &egui::Context) {
        let Some(LrImportUi { path, stage }) = &mut self.lr_import else { return };
        let Stage::Choose(c) = stage else { return };
        let mut opts = c.opts.clone();
        opts.relink = c.summary.roots.iter().zip(&c.relinks).filter_map(|(r, n)| n.clone().map(|n| (r.path.clone(), n))).collect();
        let (target, new_catalog) = if c.new_catalog {
            let dir = if self.catalog_path.starts_with(&self.data_dir) {
                std::env::var_os("USERPROFILE").map(|h| PathBuf::from(h).join("Pictures").join("TSEVA")).unwrap_or_else(|| self.data_dir.clone())
            } else {
                self.catalog_path.parent().map(Path::to_path_buf).unwrap_or_else(|| self.data_dir.clone())
            };
            let _ = std::fs::create_dir_all(&dir);
            let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "Lightroom".into());
            let mut p = dir.join(format!("{stem}.{}", super::catalogs::EXT));
            let mut n = 2;
            while p.exists() {
                p = dir.join(format!("{stem} {n}.{}", super::catalogs::EXT));
                n += 1;
            }
            (p.clone(), Some(p))
        } else {
            (self.catalog_path.clone(), None)
        };
        let progress = Arc::new(Progress::default());
        let cancel = Arc::new(AtomicBool::new(false));
        let (tx, rx) = channel();
        let (lr, pr, cn, ctx) = (path.clone(), progress.clone(), cancel.clone(), ctx.clone());
        std::thread::spawn(move || {
            let result = Catalog::open(&target).map_err(|e| e.to_string()).and_then(|cat| {
                let r = lrcat::import(
                    &cat,
                    &lr,
                    &opts,
                    &|stage, done, total| {
                        pr.stage.store(usize::from(stage != "Checking files"), Ordering::Relaxed);
                        pr.done.store(done, Ordering::Relaxed);
                        pr.total.store(total, Ordering::Relaxed);
                        if done % 64 == 0 {
                            ctx.request_repaint();
                        }
                    },
                    &cn,
                );
                let _ = cat.flush();
                r
            });
            let _ = tx.send(result);
            ctx.request_repaint();
        });
        *stage = Stage::Running(Running { rx, progress, cancel, new_catalog });
        self.status = "Importing the Lightroom catalog…".into();
    }

    fn finish_lr_import(&mut self, ctx: &egui::Context, result: Result<LrReport, String>, new_catalog: Option<PathBuf>) {
        let Some(ui) = &mut self.lr_import else { return };
        match result {
            Err(e) => {
                if let Some(p) = &new_catalog {
                    let _ = std::fs::remove_file(p);
                }
                ui.stage = Stage::Failed(e);
            }
            Ok(r) if r.cancelled => {
                if let Some(p) = &new_catalog {
                    let _ = std::fs::remove_file(p);
                }
                self.lr_import = None;
                self.status = "Lightroom import cancelled; nothing was added".into();
            }
            Ok(r) => {
                let text = r.to_text(&ui.path);
                // The report goes next to the catalog the photos went into.
                let dest_catalog = new_catalog.clone().unwrap_or_else(|| self.catalog_path.clone());
                let stem = ui.path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
                let saved = dest_catalog.parent().map(|d| d.join(format!("Lightroom import report - {stem}.txt"))).filter(|p| std::fs::write(p, &text).is_ok());
                let line = format!("Imported {} from Lightroom", plural(r.added, "photo", "photos"));
                ui.stage = Stage::Done(Finished { text, saved });
                match new_catalog {
                    Some(p) => {
                        super::catalogs::set_name(&self.data_dir, &p, &format!("{stem} (Lightroom)"));
                        self.switch_catalog(ctx, p);
                    }
                    None => {
                        self.lib.reload(&self.catalog);
                        self.lib.reload_folders(&self.catalog);
                        self.catalog.touch_edits();
                        self.edited_thumbs.clear();
                        self.load_edited_thumbs();
                        self.reload_records();
                    }
                }
                self.status = line;
            }
        }
    }

    /// The dialog; called every frame.
    pub(super) fn lr_import_ui(&mut self, ctx: &egui::Context) {
        // Move work along.
        let mut finished: Option<(Result<LrReport, String>, Option<PathBuf>)> = None;
        if let Some(ui) = &mut self.lr_import {
            match &mut ui.stage {
                Stage::Scanning(rx) => {
                    if let Ok(r) = rx.try_recv() {
                        ui.stage = match r {
                            Ok(summary) => {
                                let relinks = vec![None; summary.roots.len()];
                                Stage::Choose(Box::new(Choices { summary, opts: LrOptions::default(), new_catalog: false, relinks }))
                            }
                            Err(e) => Stage::Failed(e),
                        };
                    }
                }
                Stage::Running(r) => {
                    if let Ok(res) = r.rx.try_recv() {
                        finished = Some((res, r.new_catalog.clone()));
                    }
                }
                _ => {}
            }
        }
        if let Some((res, new_catalog)) = finished {
            self.finish_lr_import(ctx, res, new_catalog);
        }

        let catalog_name = super::catalogs::name_of(&self.catalog_path, &self.data_dir);
        let Some(ui) = &mut self.lr_import else { return };
        let file_name = ui.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let mut close = false;
        let mut start = false;
        let mut open_explorer: Option<PathBuf> = None;
        egui::Modal::new(egui::Id::unique("lr_import_dialog")).show(ctx, |u| {
            u.set_width(600.0);
            u.label(RichText::new("Import Lightroom Catalog").size(18.0).strong());
            widgets::dim_text(u, file_name);
            u.add_space(10.0);
            match &mut ui.stage {
                Stage::Scanning(_) => {
                    u.horizontal(|u| {
                        u.spinner();
                        u.label("Reading the catalog…");
                    });
                    u.add_space(10.0);
                    if u.button("Cancel").clicked() {
                        close = true;
                    }
                }
                Stage::Choose(c) => {
                    u.label(RichText::new(summary_line(&c.summary)).size(14.0));
                    let mut more: Vec<String> = Vec::new();
                    if c.summary.virtual_copies > 0 {
                        more.push(plural(c.summary.virtual_copies, "virtual copy", "virtual copies"));
                    }
                    if c.summary.keywords > 0 {
                        more.push(plural(c.summary.keywords, "keyword", "keywords"));
                    }
                    if c.summary.stacks > 0 {
                        more.push(plural(c.summary.stacks, "stack", "stacks"));
                    }
                    if !more.is_empty() {
                        widgets::dim_text(u, more.join(", "));
                    }
                    u.add_space(12.0);
                    u.label(RichText::new("Add to").strong());
                    let mut which = usize::from(c.new_catalog);
                    if widgets::segmented(u, &mut which, &[&format!("This catalog ({catalog_name})"), "A new catalog"]) {
                        c.new_catalog = which == 1;
                    }
                    u.add_space(12.0);
                    u.label(RichText::new("Bring over").strong());
                    u.checkbox(&mut c.opts.ratings_labels, "Ratings, flags and colour labels");
                    u.checkbox(&mut c.opts.keywords_text, "Keywords, titles and captions");
                    u.checkbox(&mut c.opts.collections, "Collections and stacks");
                    u.checkbox(&mut c.opts.edits, "Edits (develop settings)");
                    u.checkbox(&mut c.opts.virtual_copies, "Virtual copies");
                    widgets::dim_text(u, "Photos stay where they are; nothing is copied. Keywords are brought over by name only (no hierarchy). Smart collections aren't imported.");
                    if !c.new_catalog {
                        u.add_space(6.0);
                        u.checkbox(&mut c.opts.overwrite_existing, "Overwrite ratings and keywords for photos already here");
                    }
                    u.add_space(12.0);
                    u.label(RichText::new("Where the photos are").strong());
                    egui::Grid::new("lr_roots").num_columns(3).spacing([12.0, 6.0]).show(u, |u| {
                        for (i, r) in c.summary.roots.iter().enumerate() {
                            root_row(u, r, &mut c.relinks[i]);
                            u.end_row();
                        }
                    });
                    u.add_space(16.0);
                    u.horizontal(|u| {
                        u.with_layout(egui::Layout::right_to_left(egui::Align::Center), |u| {
                            let b = egui::Button::new(RichText::new("Import").color(Color32::WHITE)).fill(theme::ACCENT).min_size(vec2(90.0, 28.0));
                            if u.add_enabled(c.summary.photos > 0, b).clicked() {
                                start = true;
                            }
                            if u.add(egui::Button::new("Cancel").min_size(vec2(80.0, 28.0))).clicked() || u.input(|i| i.key_pressed(egui::Key::Escape)) {
                                close = true;
                            }
                        });
                    });
                }
                Stage::Running(r) => {
                    let (stage, done, total) = (r.progress.stage.load(Ordering::Relaxed), r.progress.done.load(Ordering::Relaxed), r.progress.total.load(Ordering::Relaxed));
                    let label = if stage == 0 { "Checking the photo files" } else { "Writing the catalog" };
                    u.label(label);
                    let f = if total == 0 { 0.0 } else { done as f32 / total as f32 };
                    u.add(egui::ProgressBar::new(f).text(format!("{} of {}", num(done), num(total))));
                    u.add_space(10.0);
                    if u.button("Cancel").clicked() {
                        r.cancel.store(true, Ordering::Relaxed);
                    }
                    u.ctx().request_repaint();
                }
                Stage::Done(f) => {
                    u.label(RichText::new("Migration report").strong());
                    egui::ScrollArea::vertical().max_height(380.0).auto_shrink([false, true]).show(u, |u| {
                        u.add(egui::Label::new(RichText::new(&f.text).monospace().size(12.0)).wrap());
                    });
                    u.add_space(8.0);
                    match &f.saved {
                        Some(p) => widgets::dim_text(u, format!("Saved as {}", p.to_string_lossy())),
                        None => widgets::dim_text(u, "The report couldn't be saved."),
                    }
                    u.add_space(10.0);
                    u.horizontal(|u| {
                        u.with_layout(egui::Layout::right_to_left(egui::Align::Center), |u| {
                            if u.add(egui::Button::new(RichText::new("Done").color(Color32::WHITE)).fill(theme::ACCENT).min_size(vec2(90.0, 28.0))).clicked() || u.input(|i| i.key_pressed(egui::Key::Escape)) {
                                close = true;
                            }
                            if let Some(p) = &f.saved {
                                if u.add(egui::Button::new("Show Report").min_size(vec2(100.0, 28.0))).clicked() {
                                    open_explorer = Some(p.clone());
                                }
                            }
                        });
                    });
                }
                Stage::Failed(e) => {
                    u.label(RichText::new(e.as_str()).color(Color32::from_rgb(255, 110, 100)));
                    u.add_space(12.0);
                    if u.button("Close").clicked() {
                        close = true;
                    }
                }
            }
        });
        if let Some(p) = open_explorer {
            let _ = std::process::Command::new("explorer").arg(format!("/select,{}", p.to_string_lossy())).spawn();
        }
        if close {
            self.lr_import = None;
        }
        if start {
            self.run_lr_import(ctx);
        }
    }
}

/// One row of "Where the photos are": the folder as Lightroom had it, and a way to point
/// it somewhere else when it isn't there (a new drive, a new letter).
fn root_row(u: &mut egui::Ui, r: &LrRoot, relink: &mut Option<PathBuf>) {
    let shown = r.path.trim_end_matches('/').to_string();
    u.add_sized([250.0, 18.0], egui::Label::new(shown).truncate());
    u.label(RichText::new(plural(r.photos, "photo", "photos")).color(theme::text_dim()));
    u.horizontal(|u| match relink {
        Some(new) => {
            u.label(RichText::new(format!("now {}", new.to_string_lossy())).color(theme::text_dim()));
            if u.small_button("Reset").clicked() {
                *relink = None;
            }
        }
        None => {
            if r.exists {
                u.label(RichText::new("found").color(theme::text_dim()));
            } else {
                u.label(RichText::new("not found").color(Color32::from_rgb(255, 159, 10)));
            }
            if u.small_button(if r.exists { "Change…" } else { "Find…" }).on_hover_text("Where this folder is now").clicked() {
                if let Some(p) = rfd::FileDialog::new().set_title("Where is this folder now?").pick_folder() {
                    *relink = Some(p);
                }
            }
        }
    });
}
