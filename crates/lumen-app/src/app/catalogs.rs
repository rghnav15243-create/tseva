//! Catalogs, as in Lightroom Classic: a catalog is one file that holds your folders,
//! ratings, flags and edits. You can keep several (one per year, per client…), switch
//! between them, back one up, and Lumen opens the last one you used.
//!
//! Edits save on their own (a moment after you stop changing them, when you switch photos
//! or catalogs, and when Lumen closes); Ctrl+S saves right away.

use super::*;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use crate::widgets;

/// File extension for catalogs made with New Catalog.
pub(super) const EXT: &str = "lumencat";
const MAX_RECENT: usize = 8;

fn list_file(data_dir: &Path) -> PathBuf {
    data_dir.join("catalogs.txt")
}

/// Recently used catalogs with the names you gave them, most recent first. One per line:
/// "path<TAB>name" (older lists have the path alone).
fn entries(data_dir: &Path) -> Vec<(PathBuf, String)> {
    std::fs::read_to_string(list_file(data_dir))
        .unwrap_or_default()
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| match l.split_once('\t') {
            Some((p, n)) => (PathBuf::from(p), n.to_string()),
            None => (PathBuf::from(l), String::new()),
        })
        .collect()
}

fn write_entries(data_dir: &Path, list: &[(PathBuf, String)]) {
    let text: String = list.iter().map(|(p, n)| format!("{}\t{n}\n", p.to_string_lossy())).collect();
    let _ = std::fs::create_dir_all(data_dir);
    let _ = std::fs::write(list_file(data_dir), text);
}

pub(super) fn recent(data_dir: &Path) -> Vec<PathBuf> {
    entries(data_dir).into_iter().map(|e| e.0).collect()
}

/// Puts `path` first in the recent list (keeping its name).
pub(super) fn remember(data_dir: &Path, path: &Path) {
    let mut list = entries(data_dir);
    let name = list.iter().find(|e| e.0 == path).map(|e| e.1.clone()).unwrap_or_default();
    list.retain(|e| e.0 != path);
    list.insert(0, (path.to_path_buf(), name));
    list.truncate(MAX_RECENT);
    write_entries(data_dir, &list);
}

fn set_name(data_dir: &Path, path: &Path, name: &str) {
    let mut list = entries(data_dir);
    match list.iter_mut().find(|e| e.0 == path) {
        Some(e) => e.1 = name.to_string(),
        None => list.insert(0, (path.to_path_buf(), name.to_string())),
    }
    write_entries(data_dir, &list);
}

/// What a catalog is called: the name you gave it, else its file name ("Lumen Catalog" for
/// the default one).
pub(super) fn name_of(path: &Path, data_dir: &Path) -> String {
    if let Some((_, n)) = entries(data_dir).into_iter().find(|e| e.0 == path && !e.1.is_empty()) {
        return n;
    }
    if path == data_dir.join("catalog.sqlite") {
        return "Lumen Catalog".into();
    }
    path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "Catalog".into())
}

/// A name that's safe as a file name.
fn file_safe(name: &str) -> String {
    let s: String = name.chars().map(|c| if r#"<>:"/\|?*"#.contains(c) || c.is_control() { '-' } else { c }).collect();
    s.trim().trim_end_matches('.').to_string()
}

/// The New Catalog / Catalog Settings sheet.
pub(super) struct CatalogDialog {
    /// None: a new catalog.
    editing: Option<PathBuf>,
    name: String,
    dir: PathBuf,
    /// 0 never, 1 once a week, 2 every time Lumen closes.
    backup: u8,
    mode: import::Mode,
    dest: Option<PathBuf>,
    best_after: bool,
    error: String,
}

impl CatalogDialog {
    pub(super) fn set_name(&mut self, n: &str) {
        self.name = n.into();
    }
}

/// Catalog settings kept inside the catalog.
fn backup_setting(c: &Catalog) -> u8 {
    c.setting("catalog.backup").ok().flatten().and_then(|s| s.parse().ok()).unwrap_or(1)
}

impl LumenApp {
    /// Ctrl+S: saves the edit in progress and writes the catalog file out completely.
    pub(super) fn save_catalog(&mut self) {
        self.commit_develop();
        match self.catalog.flush() {
            Ok(()) => self.status = format!("Saved to {}", name_of(&self.catalog_path, &self.data_dir)),
            Err(e) => self.status = format!("Couldn't save: {e}"),
        }
        self.autosave_at = Instant::now();
    }

    /// Saves edits a moment after the last change (never mid-drag), and when Lumen closes.
    pub(super) fn autosave(&mut self, ctx: &egui::Context) {
        if ctx.input(|i| i.viewport().close_requested()) {
            self.commit_develop();
            let _ = self.catalog.flush();
            self.backup_if_due();
            return;
        }
        let Some(d) = &self.dev else { return };
        if d.params == d.saved || d.drag_start.is_some() || ctx.input(|i| i.pointer.any_down()) {
            return;
        }
        if self.autosave_at.elapsed() > Duration::from_secs(2) {
            self.commit_develop();
            self.autosave_at = Instant::now();
        } else {
            ctx.request_repaint_after(Duration::from_millis(500));
        }
    }

    /// Opens another catalog (made if it doesn't exist) and shows its last folder.
    pub(super) fn switch_catalog(&mut self, ctx: &egui::Context, path: PathBuf) {
        if path == self.catalog_path {
            return;
        }
        self.commit_develop();
        let _ = self.catalog.flush();
        let catalog = match Catalog::open(&path) {
            Ok(c) => c,
            Err(e) => {
                self.status = format!("Can't open that catalog: {e}");
                return;
            }
        };
        self.catalog = catalog;
        self.catalog_path = path.clone();
        remember(&self.data_dir, &path);
        // Nothing of the old catalog stays on screen.
        self.dev = None;
        self.folder = None;
        self.records.clear();
        self.visible.clear();
        self.selected = None;
        self.also.clear();
        self.last_sync = None;
        self.last_edit = None;
        self.history.clear();
        self.edited_thumbs.clear();
        self.analyses.clear();
        self.importer = None;
        self.shown = None;
        self.smart_filter = None;
        self.lib = super::library::LibData::load(&self.catalog);
        self.view = View::Grid;
        let last = self.catalog.setting("last_folder").ok().flatten().map(PathBuf::from).filter(|f| f.is_dir());
        match last {
            Some(f) => self.open_folder(ctx, f),
            None => ctx.send_viewport_cmd(egui::ViewportCommand::Title(format!("Lumen — {}", name_of(&path, &self.data_dir)))),
        }
        self.status = format!("Opened {}", name_of(&path, &self.data_dir));
    }

    fn catalog_dialog_dir(&self) -> PathBuf {
        self.catalog_path.parent().map(Path::to_path_buf).unwrap_or_else(|| self.data_dir.clone())
    }

    /// New Catalog (`editing` false) or Catalog Settings for the open one.
    pub(super) fn open_catalog_dialog(&mut self, editing: bool) {
        let imp = import::ImportSettings::load(&self.catalog);
        self.catalog_dialog = Some(if editing {
            CatalogDialog {
                editing: Some(self.catalog_path.clone()),
                name: name_of(&self.catalog_path, &self.data_dir),
                dir: self.catalog_dialog_dir(),
                backup: backup_setting(&self.catalog),
                mode: imp.mode,
                dest: imp.dest,
                best_after: imp.best_after,
                error: String::new(),
            }
        } else {
            // New catalogs go next to the current one, or in Pictures\Lumen at first.
            let dir = if self.catalog_path.starts_with(&self.data_dir) {
                std::env::var_os("USERPROFILE").map(|h| PathBuf::from(h).join("Pictures").join("Lumen")).unwrap_or_else(|| self.data_dir.clone())
            } else {
                self.catalog_dialog_dir()
            };
            CatalogDialog { editing: None, name: String::new(), dir, backup: 1, mode: import::Mode::Add, dest: None, best_after: false, error: String::new() }
        });
    }

    pub(super) fn catalog_dialog_ui(&mut self, ctx: &egui::Context) {
        let Some(d) = &mut self.catalog_dialog else { return };
        let mut done: Option<bool> = None;
        let title = if d.editing.is_some() { "Catalog Settings" } else { "New Catalog" };
        egui::Modal::new(egui::Id::unique("catalog_dialog")).show(ctx, |ui| {
            ui.set_width(420.0);
            ui.label(RichText::new(title).size(18.0).strong());
            ui.add_space(12.0);
            egui::Grid::new("catalog_grid").num_columns(2).spacing([14.0, 10.0]).show(ui, |ui| {
                widgets::dim_text(ui, "Name");
                let r = ui.add(egui::TextEdit::singleline(&mut d.name).hint_text("e.g. Weddings 2026").desired_width(300.0));
                if d.editing.is_none() && !r.has_focus() && d.name.is_empty() && !ui.ctx().memory(|m| m.has_focus(r.id)) && d.error.is_empty() {
                    r.request_focus();
                }
                if r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    done = Some(true);
                }
                ui.end_row();
                widgets::dim_text(ui, "Location");
                ui.horizontal(|ui| {
                    let shown = d.dir.to_string_lossy().into_owned();
                    if d.editing.is_some() {
                        ui.add(egui::Label::new(RichText::new(shown).color(theme::text_dim())).truncate());
                    } else if ui.add_sized([300.0, 24.0], egui::Button::new(shown).truncate()).on_hover_text("Where the catalog file goes").clicked() {
                        if let Some(p) = rfd::FileDialog::new().set_title("Keep the catalog in").set_directory(&d.dir).pick_folder() {
                            d.dir = p;
                        }
                    }
                });
                ui.end_row();
                widgets::dim_text(ui, "Back up");
                egui::ComboBox::from_id_salt("cat_backup").width(300.0).selected_text(["Never", "Once a week, when Lumen closes", "Every time Lumen closes"][d.backup.min(2) as usize]).show_ui(ui, |ui| {
                    ui.selectable_value(&mut d.backup, 0, "Never");
                    ui.selectable_value(&mut d.backup, 1, "Once a week, when Lumen closes");
                    ui.selectable_value(&mut d.backup, 2, "Every time Lumen closes");
                });
                ui.end_row();
            });
            widgets::dim_text(ui, "Backups go in a Backups folder next to the catalog; the last 5 are kept.");
            ui.add_space(14.0);
            ui.label(RichText::new("Importing").strong());
            ui.add_space(4.0);
            egui::Grid::new("catalog_grid2").num_columns(2).spacing([14.0, 10.0]).show(ui, |ui| {
                widgets::dim_text(ui, "Photos");
                let mut m = match d.mode {
                    import::Mode::Add => 0,
                    import::Mode::Copy => 1,
                    import::Mode::Move => 2,
                };
                if widgets::segmented(ui, &mut m, &["Add in place", "Copy", "Move"]) {
                    d.mode = [import::Mode::Add, import::Mode::Copy, import::Mode::Move][m];
                }
                ui.end_row();
                if d.mode != import::Mode::Add {
                    widgets::dim_text(ui, "Copy to");
                    let shown = d.dest.as_ref().map_or("Choose a folder…".to_string(), |p| p.to_string_lossy().into_owned());
                    if ui.add_sized([300.0, 24.0], egui::Button::new(shown).truncate()).clicked() {
                        if let Some(p) = rfd::FileDialog::new().set_title("Copy imported photos to").pick_folder() {
                            d.dest = Some(p);
                        }
                    }
                    ui.end_row();
                }
            });
            ui.checkbox(&mut d.best_after, "Choose best photos after each import");
            if !d.error.is_empty() {
                ui.add_space(6.0);
                ui.label(RichText::new(&d.error).color(Color32::from_rgb(255, 110, 100)));
            }
            ui.add_space(16.0);
            ui.horizontal(|ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let ok = if d.editing.is_some() { "Done" } else { "Create" };
                    if ui.add_enabled(!d.name.trim().is_empty(), egui::Button::new(RichText::new(ok).color(Color32::WHITE)).fill(theme::ACCENT).min_size(vec2(90.0, 28.0))).clicked() {
                        done = Some(true);
                    }
                    if ui.add(egui::Button::new("Cancel").min_size(vec2(80.0, 28.0))).clicked() || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                        done = Some(false);
                    }
                });
            });
        });
        match done {
            Some(true) => self.finish_catalog_dialog(ctx),
            Some(false) => self.catalog_dialog = None,
            None => {}
        }
    }

    fn finish_catalog_dialog(&mut self, ctx: &egui::Context) {
        let Some(d) = &mut self.catalog_dialog else { return };
        let name = d.name.trim().to_string();
        let safe = file_safe(&name);
        if safe.is_empty() {
            d.error = "Give the catalog a name.".into();
            return;
        }
        let (backup, mode, dest, best_after) = (d.backup, d.mode, d.dest.clone(), d.best_after);
        match d.editing.clone() {
            None => {
                let path = d.dir.join(format!("{safe}.{EXT}"));
                if path.exists() {
                    d.error = "There's already a catalog with that name here.".into();
                    return;
                }
                if let Err(e) = std::fs::create_dir_all(&d.dir) {
                    d.error = format!("Can't use that folder: {e}");
                    return;
                }
                self.catalog_dialog = None;
                set_name(&self.data_dir, &path, &name);
                self.switch_catalog(ctx, path);
                self.status = format!("Made {name}");
            }
            Some(old) => {
                self.catalog_dialog = None;
                if name != name_of(&old, &self.data_dir) {
                    self.rename_catalog(ctx, &old, &name, &safe);
                }
            }
        }
        let _ = self.catalog.set_setting("catalog.backup", &backup.to_string());
        let mut imp = import::ImportSettings::load(&self.catalog);
        imp.mode = mode;
        imp.dest = dest;
        imp.best_after = best_after;
        imp.save(&self.catalog);
        if let Some(i) = &mut self.importer {
            i.settings = imp;
        }
    }

    /// Renames a catalog: its name everywhere, and its file too when it's one you made.
    fn rename_catalog(&mut self, ctx: &egui::Context, old: &Path, name: &str, safe: &str) {
        let is_default = old == self.data_dir.join("catalog.sqlite");
        let new_path = old.with_file_name(format!("{safe}.{EXT}"));
        if is_default || new_path == old || new_path.exists() {
            set_name(&self.data_dir, old, name);
        } else {
            // Close the file, rename it (and SQLite's side files), open it again.
            self.commit_develop();
            let _ = self.catalog.flush();
            let Ok(mem) = Catalog::open_in_memory() else { return };
            let open = std::mem::replace(&mut self.catalog, mem);
            drop(open);
            let moved = std::fs::rename(old, &new_path).is_ok();
            if moved {
                for ext in ["-wal", "-shm"] {
                    let side = PathBuf::from(format!("{}{ext}", old.to_string_lossy()));
                    if side.exists() {
                        let _ = std::fs::rename(&side, format!("{}{ext}", new_path.to_string_lossy()));
                    }
                }
            }
            let path = if moved { new_path } else { old.to_path_buf() };
            match Catalog::open(&path) {
                Ok(c) => self.catalog = c,
                Err(e) => {
                    self.status = format!("Couldn't reopen the catalog: {e}");
                    return;
                }
            }
            let mut list = entries(&self.data_dir);
            list.retain(|e| e.0 != old);
            write_entries(&self.data_dir, &list);
            self.catalog_path = path.clone();
            remember(&self.data_dir, &path);
            set_name(&self.data_dir, &path, name);
        }
        ctx.send_viewport_cmd(egui::ViewportCommand::Title(format!("Lumen — {name}")));
        self.status = format!("Renamed to {name}");
    }

    /// The automatic backup, when Lumen closes (see Catalog Settings).
    fn backup_if_due(&mut self) {
        let every = backup_setting(&self.catalog);
        if every == 0 {
            return;
        }
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
        let last: i64 = self.catalog.setting("catalog.last_backup").ok().flatten().and_then(|s| s.parse().ok()).unwrap_or(0);
        if every == 1 && now - last < 7 * 86_400 {
            return;
        }
        let name = file_safe(&name_of(&self.catalog_path, &self.data_dir));
        let dir = self.catalog_dialog_dir().join("Backups");
        if std::fs::create_dir_all(&dir).is_err() {
            return;
        }
        let file = dir.join(format!("{name} {}.{EXT}", chrono_like_stamp()));
        let _ = std::fs::remove_file(&file); // VACUUM INTO won't overwrite
        if self.catalog.back_up(&file).is_ok() {
            let _ = self.catalog.set_setting("catalog.last_backup", &now.to_string());
            // Keep the last five of this catalog.
            let prefix = format!("{name} ");
            let mut ours: Vec<PathBuf> = std::fs::read_dir(&dir)
                .map(|rd| rd.flatten().map(|e| e.path()).filter(|p| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with(&prefix)) && p.extension().is_some_and(|e| e == EXT)).collect())
                .unwrap_or_default();
            ours.sort();
            while ours.len() > 5 {
                let _ = std::fs::remove_file(ours.remove(0));
            }
        }
    }

    pub(super) fn open_catalog(&mut self, ctx: &egui::Context) {
        let picked = rfd::FileDialog::new()
            .set_title("Open Catalog")
            .set_directory(self.catalog_dialog_dir())
            .add_filter("Lumen catalog", &[EXT, "sqlite"])
            .pick_file();
        if let Some(p) = picked {
            self.switch_catalog(ctx, p);
        }
    }

    fn back_up_catalog(&mut self) {
        self.commit_develop();
        let name = name_of(&self.catalog_path, &self.data_dir);
        let stamp = chrono_like_stamp();
        let picked = rfd::FileDialog::new()
            .set_title("Back Up Catalog")
            .set_directory(self.catalog_dialog_dir())
            .set_file_name(format!("{name} backup {stamp}.{EXT}"))
            .add_filter("Lumen catalog", &[EXT])
            .save_file();
        if let Some(p) = picked {
            match self.catalog.back_up(&p) {
                Ok(()) => self.status = format!("Backed up to {}", p.file_name().map(|n| n.to_string_lossy()).unwrap_or_default()),
                Err(e) => self.status = format!("Backup failed: {e}"),
            }
        }
    }

    /// The Catalog menu in the header.
    pub(super) fn catalog_menu(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        let name = name_of(&self.catalog_path, &self.data_dir);
        let mut act: Option<&str> = None;
        let mut open: Option<PathBuf> = None;
        let mut folder: Option<PathBuf> = None;
        ui.menu_button(egui::RichText::new(format!("{name}  ▾")).size(13.5).color(theme::text()), |ui| {
            ui.set_min_width(240.0);
            if ui.add(egui::Button::new("Save").shortcut_text("Ctrl+S")).clicked() {
                act = Some("save");
                ui.close();
            }
            ui.separator();
            if ui.button("New Catalog…").clicked() {
                act = Some("new");
                ui.close();
            }
            if ui.button("Rename and Settings…").on_hover_text("The catalog's name, backups and import defaults").clicked() {
                act = Some("settings");
                ui.close();
            }
            if ui.button("Open Catalog…").clicked() {
                act = Some("open");
                ui.close();
            }
            // Every catalog you've opened, the open one ticked.
            let mut all: Vec<PathBuf> = recent(&self.data_dir).into_iter().filter(|p| p.is_file() || *p == self.catalog_path).collect();
            if !all.contains(&self.catalog_path) {
                all.insert(0, self.catalog_path.clone());
            }
            self.appearance_menu(ui);
            self.about_menu(ui);
            ui.separator();
            widgets::dim_text(ui, "Your Catalogs");
            for p in all {
                let here = p == self.catalog_path;
                let place = p.parent().and_then(|d| d.file_name()).map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                let b = egui::Button::selectable(here, name_of(&p, &self.data_dir)).shortcut_text(if here { "open".to_string() } else { place });
                if ui.add(b).on_hover_text(p.to_string_lossy()).clicked() {
                    if !here {
                        open = Some(p);
                    }
                    ui.close();
                }
            }
            let folders = self.catalog.folders().unwrap_or_default();
            if !folders.is_empty() {
                ui.menu_button("Folders in This Catalog", |ui| {
                    for (f, n) in folders {
                        let label = format!("{}   {n}", f.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| f.to_string_lossy().into_owned()));
                        let here = self.folder.as_ref() == Some(&f);
                        if ui.add_enabled(f.is_dir(), egui::Button::selectable(here, label)).on_hover_text(f.to_string_lossy()).clicked() {
                            folder = Some(f);
                            ui.close();
                        }
                    }
                });
            }
            if ui.add(egui::Button::new("Add a Folder…").shortcut_text("Ctrl+O")).clicked() {
                act = Some("folder");
                ui.close();
            }
            ui.separator();
            if ui.button("Back Up Catalog…").clicked() {
                act = Some("backup");
                ui.close();
            }
            if ui.button("Show Catalog in Explorer").clicked() {
                act = Some("show");
                ui.close();
            }
        })
        .response
        .on_hover_text(format!("Catalog: {}", self.catalog_path.to_string_lossy()));
        match act {
            Some("save") => self.save_all(),
            Some("new") => self.open_catalog_dialog(false),
            Some("settings") => self.open_catalog_dialog(true),
            Some("open") => self.open_catalog(ctx),
            Some("folder") => self.pick_folder(ctx),
            Some("backup") => self.back_up_catalog(),
            Some("show") => {
                let _ = std::process::Command::new("explorer").arg(format!("/select,{}", self.catalog_path.to_string_lossy())).spawn();
            }
            _ => {}
        }
        if let Some(p) = open {
            self.switch_catalog(ctx, p);
        }
        if let Some(f) = folder {
            if self.folder.as_ref() != Some(&f) {
                self.open_folder(ctx, f);
            }
        }
        self.catalog_dialog_ui(ctx);
    }
}

/// "2026-12-15" from the system clock (no date crate needed).
fn chrono_like_stamp() -> String {
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
    let days = secs.div_euclid(86_400);
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}")
}
