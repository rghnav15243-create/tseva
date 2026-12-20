//! Keeping work safe: what to do with a damaged catalog, backups and restoring from them,
//! the notice after a crash, imports that were interrupted, and moving a library to another
//! drive. The checks and file work are in tseva-catalog (reliability, transfer).

use super::catalogs::{file_safe, name_of};
use super::library::plural;
use super::*;
use crate::widgets;
use std::path::Path;
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};
use tseva_catalog::reliability as rel;
use tseva_catalog::reliability::{BackupHealth, BackupInfo, Check, PhotoSnapshot, RelocatePreview, RepairReport};
use tseva_catalog::transfer::{Journal, TransferMode};

// ------------------------------------------------------------------ small pieces

fn size_text(n: u64) -> String {
    let mb = n as f64 / 1_048_576.0;
    if mb >= 1024.0 {
        format!("{:.1} GB", mb / 1024.0)
    } else if mb >= 1.0 {
        format!("{mb:.0} MB")
    } else {
        format!("{} KB", (n / 1024).max(1))
    }
}

fn check_text(c: &Check) -> (String, Color32) {
    match c {
        Check::Good(_) => ("Verified".into(), Color32::from_rgb(110, 200, 130)),
        Check::Bad(_) => ("Damaged".into(), Color32::from_rgb(255, 110, 100)),
        Check::Unchecked => ("Not checked yet".into(), theme::text_dim()),
    }
}

fn backup_row_text(b: &BackupInfo) -> String {
    format!("{}    {}", rel::date_time_text(b.made), size_text(b.size))
}

fn primary(ui: &mut egui::Ui, text: &str, enabled: bool) -> bool {
    ui.add_enabled(enabled, egui::Button::new(RichText::new(text).color(Color32::WHITE)).fill(theme::ACCENT).min_size(vec2(100.0, 28.0))).clicked()
}

fn secondary(ui: &mut egui::Ui, text: &str) -> bool {
    ui.add(egui::Button::new(text).min_size(vec2(80.0, 28.0))).clicked()
}

fn heading(ui: &mut egui::Ui, text: &str) {
    ui.label(RichText::new(text).size(18.0).strong());
    ui.add_space(10.0);
}

fn modal(ctx: &egui::Context, id: &str, width: f32, add: impl FnOnce(&mut egui::Ui)) {
    egui::Modal::new(egui::Id::unique(id)).show(ctx, |ui| {
        ui.set_width(width);
        add(ui);
    });
}

fn escape(ui: &egui::Ui) -> bool {
    ui.input(|i| i.key_pressed(egui::Key::Escape))
}

fn enter(ui: &egui::Ui) -> bool {
    ui.input(|i| i.key_pressed(egui::Key::Enter))
}

// ------------------------------------------------------------------ state

pub(super) struct CrashNotice {
    log: Option<PathBuf>,
}

pub(super) struct Recovery {
    path: PathBuf,
    error: String,
    backups: Vec<BackupInfo>,
    message: String,
    repairing: Option<Receiver<Result<(PathBuf, RepairReport), String>>>,
}

struct CheckDialog {
    rx: Option<Receiver<Result<(), String>>>,
    result: Option<Result<(), String>>,
}

struct RestoreDialog {
    backups: Vec<BackupInfo>,
    sel: Option<usize>,
    confirm: bool,
    message: String,
}

struct PhotoDialog {
    id: i64,
    path: PathBuf,
    backups: Vec<BackupInfo>,
    sel: usize,
    loaded: Option<usize>,
    now: PhotoSnapshot,
    then: Result<Option<PhotoSnapshot>, String>,
}

struct JournalDialog {
    path: PathBuf,
    mode: TransferMode,
    done: usize,
    total: usize,
    busy: Option<(&'static str, Receiver<Result<String, String>>)>,
    message: String,
}

struct RelocateDialog {
    from: String,
    to: String,
    preview: Option<Result<RelocatePreview, String>>,
    asked: Option<(String, String)>,
    rx: Option<Receiver<(String, String, Result<RelocatePreview, String>)>>,
    anyway: bool,
}

#[derive(Default)]
pub(super) struct State {
    lock: Option<std::fs::File>,
    crash: Option<CrashNotice>,
    pub(super) recovery: Option<Recovery>,
    pub(super) read_only: bool,
    check: Option<CheckDialog>,
    restore: Option<RestoreDialog>,
    photo: Option<PhotoDialog>,
    journal: Option<JournalDialog>,
    journal_scanned: bool,
    relocate: Option<RelocateDialog>,
    undo_photo: Option<(i64, PhotoSnapshot)>,
    pub(super) health: Option<BackupHealth>,
    health_at: Option<Instant>,
    pub(super) banner_hidden: bool,
}

impl State {
    /// Called once at startup: takes the session lock, and notes whether the last session
    /// ended without releasing it (a crash or a power cut).
    pub(super) fn start(data_dir: &Path) -> State {
        let mut s = State::default();
        let path = data_dir.join("session.lock");
        let _ = std::fs::create_dir_all(data_dir);
        let existed = path.exists();
        let last_start = std::fs::metadata(&path).and_then(|m| m.modified()).ok();
        if let Ok(f) = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(&path) {
            // Another TSEVA running now holds the lock: that's not a crash.
            if f.try_lock().is_ok() {
                if existed {
                    s.crash = Some(CrashNotice { log: newest_crash_log(data_dir, last_start) });
                }
                use std::io::Write;
                let mut w = &f;
                let _ = f.set_len(0);
                let _ = write!(w, "pid {}\nstarted {}\n", std::process::id(), rel::now_secs());
                s.lock = Some(f);
            }
        }
        s
    }

    /// TSEVA is closing normally: the next start won't show the crash notice.
    pub(super) fn clean_exit(&mut self, data_dir: &Path) {
        if self.lock.take().is_some() {
            let _ = std::fs::remove_file(data_dir.join("session.lock"));
        }
    }
}

fn newest_crash_log(data_dir: &Path, since: Option<std::time::SystemTime>) -> Option<PathBuf> {
    let mut logs: Vec<(std::time::SystemTime, PathBuf)> = std::fs::read_dir(data_dir.join("logs"))
        .ok()?
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with("crash-"))
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
        .collect();
    logs.sort();
    logs.pop().filter(|(t, _)| since.is_none_or(|s| *t >= s)).map(|(_, p)| p)
}

/// Where this catalog's backups go: the folder chosen in its settings, else a Backups folder
/// next to it. (The choice is also kept outside the catalog, for when it can't be read.)
fn backups_dir_for(data_dir: &Path, catalog: &Path, from_catalog: Option<&Catalog>) -> PathBuf {
    if let Some(d) = from_catalog.and_then(|c| c.backup_settings().dir) {
        return d;
    }
    let list = std::fs::read_to_string(data_dir.join("backup_locations.txt")).unwrap_or_default();
    for l in list.lines() {
        if let Some((c, d)) = l.split_once('\t') {
            if Path::new(c) == catalog && !d.is_empty() {
                return PathBuf::from(d);
            }
        }
    }
    catalog.parent().map(|p| p.join("Backups")).unwrap_or_else(|| data_dir.join("Backups"))
}

pub(super) fn remember_backup_dir(data_dir: &Path, catalog: &Path, dir: Option<&Path>) {
    let old = std::fs::read_to_string(data_dir.join("backup_locations.txt")).unwrap_or_default();
    let mut text: String = old.lines().filter(|l| l.split_once('\t').is_none_or(|(c, _)| Path::new(c) != catalog)).map(|l| format!("{l}\n")).collect();
    if let Some(d) = dir {
        text.push_str(&format!("{}\t{}\n", catalog.to_string_lossy(), d.to_string_lossy()));
    }
    let _ = std::fs::write(data_dir.join("backup_locations.txt"), text);
}

/// Opens the catalog at startup after checking it. A catalog that fails the check isn't
/// opened: an empty stand-in is returned with what's needed to offer a way out.
pub(super) fn open_checked(path: &Path, data_dir: &Path) -> (Catalog, Option<Recovery>) {
    let problem = if path.exists() {
        match rel::quick_check(path) {
            Err(e) => Some(e),
            Ok(()) => match Catalog::open(path) {
                Ok(c) => return (c, None),
                Err(e) => Some(e.to_string()),
            },
        }
    } else {
        match Catalog::open(path) {
            Ok(c) => return (c, None),
            Err(e) => Some(e.to_string()),
        }
    };
    let error = problem.unwrap_or_default();
    let base = file_safe(&name_of(path, data_dir));
    let backups = rel::list_backups(&backups_dir_for(data_dir, path, None), &base);
    let mem = Catalog::open_in_memory().expect("memory catalog");
    (mem, Some(Recovery { path: path.to_path_buf(), error, backups, message: String::new(), repairing: None }))
}

// ------------------------------------------------------------------ the app side

impl TsevaApp {
    pub(super) fn backup_dir(&self) -> PathBuf {
        backups_dir_for(&self.data_dir, &self.catalog_path, Some(&self.catalog))
    }

    fn backup_base(&self) -> String {
        file_safe(&name_of(&self.catalog_path, &self.data_dir))
    }

    /// Backs up now into the chosen folder (checked after writing, old ones trimmed).
    pub(super) fn backup_now(&mut self) -> Result<BackupInfo, String> {
        if self.rel.recovery.is_some() {
            return Err("There's no open catalog to back up".into());
        }
        self.commit_develop();
        let s = self.catalog.backup_settings();
        let r = self.catalog.back_up_into(&self.backup_dir(), &self.backup_base(), s.keep);
        self.rel.health = None;
        r
    }

    pub(super) fn backup_now_with_status(&mut self) {
        self.status = match self.backup_now() {
            Ok(b) => format!("Backed up and checked: {}", b.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()),
            Err(e) => format!("Backup failed: {e}"),
        };
    }

    /// Every frame: the dialogs, and what they're waiting for.
    pub(super) fn reliability_ui(&mut self, ctx: &egui::Context) {
        self.rel_scan_journals();
        self.recovery_ui(ctx);
        if self.rel.recovery.is_some() {
            return;
        }
        self.crash_ui(ctx);
        self.journal_ui(ctx);
        self.check_ui(ctx);
        self.restore_ui(ctx);
        self.photo_restore_ui(ctx);
        self.relocate_ui(ctx);
    }

    // ------------------------------------------------------------ banner

    /// A thin strip under the header when something needs attention.
    pub(super) fn reliability_banner(&mut self, ctx: &egui::Context, root: &mut egui::Ui) {
        if self.rel.recovery.is_some() {
            return;
        }
        if self.rel.health.is_none() || self.rel.health_at.is_none_or(|t| t.elapsed() > Duration::from_secs(60)) {
            self.rel.health = Some(self.catalog.backup_health(rel::now_secs()));
            self.rel.health_at = Some(Instant::now());
        }
        let health = self.rel.health.clone().unwrap_or(BackupHealth::Fine);
        let text = if self.rel.read_only {
            Some("This catalog is open read-only. Changes can't be saved.".to_string())
        } else if self.rel.banner_hidden {
            None
        } else {
            match &health {
                BackupHealth::Fine => None,
                BackupHealth::NoneYet => Some("This catalog hasn't been backed up yet.".to_string()),
                BackupHealth::Overdue { days } => Some(format!("The last backup was {days} days ago.")),
                BackupHealth::Failed(e) => Some(format!("The last backup didn't succeed: {e}")),
            }
        };
        let Some(text) = text else { return };
        let read_only = self.rel.read_only;
        let (mut backup, mut hide, mut restore) = (false, false, false);
        egui::Panel::top("reliability_banner")
            .frame(egui::Frame::new().fill(if theme::is_light() { Color32::from_rgb(252, 240, 212) } else { Color32::from_rgb(52, 44, 26) }).inner_margin(egui::Margin::symmetric(12, 5)))
            .show(root, |ui| {
                ui.horizontal(|ui| {
                    let ink = if theme::is_light() { Color32::from_rgb(120, 80, 0) } else { Color32::from_rgb(235, 200, 120) };
                    ui.label(RichText::new(text).size(13.0).color(ink));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if read_only {
                            restore = ui.button("Restore from Backup…").clicked();
                        } else {
                            hide = ui.button("Dismiss").clicked();
                            backup = ui.button("Back Up Now").clicked();
                        }
                    });
                });
            });
        let _ = ctx;
        if backup {
            self.backup_now_with_status();
        }
        if hide {
            self.rel.banner_hidden = true;
        }
        if restore {
            self.open_restore_dialog();
        }
    }

    // ------------------------------------------------------------ damaged catalog

    fn recovery_ui(&mut self, ctx: &egui::Context) {
        let Some(r) = &mut self.rel.recovery else { return };
        // A repair in the background.
        let mut adopt: Option<PathBuf> = None;
        if let Some(rx) = &r.repairing {
            ctx.request_repaint_after(Duration::from_millis(200));
            if let Ok(res) = rx.try_recv() {
                r.repairing = None;
                match res {
                    Ok((out, rep)) => {
                        r.message = if rep.complete {
                            "Repaired: everything could be copied.".to_string()
                        } else {
                            format!("Saved what could be read: {} entries.{}", rep.rows, if rep.tables_damaged.is_empty() { String::new() } else { format!(" Some data was lost ({}).", rep.tables_damaged.join(", ")) })
                        };
                        adopt = Some(out);
                    }
                    Err(e) => r.message = format!("The repair didn't work: {e}"),
                }
            }
        }
        #[derive(PartialEq)]
        enum Do {
            Restore,
            ReadOnly,
            Repair,
            Pick,
            Other,
        }
        let mut act: Option<Do> = None;
        let name = name_of(&r.path, &self.data_dir);
        let busy = r.repairing.is_some();
        modal(ctx, "recovery_dialog", 480.0, |ui| {
            heading(ui, &format!("{name} can't be opened safely"));
            ui.label("TSEVA checked the catalog file when starting and found a problem with it. Nothing has been changed.");
            ui.add_space(6.0);
            ui.label(RichText::new(&r.error).size(12.0).color(theme::text_dim()));
            ui.add_space(12.0);
            let newest = r.backups.first().map(|b| rel::date_time_text(b.made));
            match &newest {
                Some(d) => widgets::dim_text(ui, format!("{} backup{} found, the newest from {d}.", r.backups.len(), plural(r.backups.len()))),
                None => widgets::dim_text(ui, "No backups were found in the usual place."),
            }
            ui.add_space(10.0);
            ui.add_enabled_ui(!busy, |ui| {
                if ui.add_sized([440.0, 30.0], egui::Button::new("Restore from the Newest Good Backup").fill(theme::ACCENT)).clicked() {
                    act = Some(Do::Restore);
                }
                if ui.add_sized([440.0, 28.0], egui::Button::new("Choose a Backup File…")).clicked() {
                    act = Some(Do::Pick);
                }
                if ui.add_sized([440.0, 28.0], egui::Button::new("Try to Repair (makes a new catalog, keeps this one)")).clicked() {
                    act = Some(Do::Repair);
                }
                if ui.add_sized([440.0, 28.0], egui::Button::new("Open Read-Only")).clicked() {
                    act = Some(Do::ReadOnly);
                }
                if ui.add_sized([440.0, 28.0], egui::Button::new("Open a Different Catalog…")).clicked() {
                    act = Some(Do::Other);
                }
            });
            if busy {
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Repairing…");
                });
            }
            if !r.message.is_empty() {
                ui.add_space(8.0);
                ui.label(RichText::new(&r.message).color(theme::text_dim()));
            }
        });
        let path = r.path.clone();
        let backups = r.backups.clone();
        if let Some(out) = adopt {
            self.adopt_file(ctx, out, false);
            return;
        }
        match act {
            Some(Do::Restore) => {
                let good = backups.iter().find(|b| rel::quick_check(&b.path).is_ok()).map(|b| b.path.clone());
                match good {
                    Some(b) => self.restore_catalog_from(ctx, &b),
                    None => {
                        if let Some(r) = &mut self.rel.recovery {
                            r.message = "None of the backups passed their check. Try choosing a file, or a repair.".into();
                        }
                    }
                }
            }
            Some(Do::Pick) => {
                if let Some(p) = rfd::FileDialog::new().set_title("Choose a Backup").add_filter("TSEVA catalog", &[catalogs::EXT, "lumencat", "sqlite"]).pick_file() {
                    self.restore_catalog_from(ctx, &p);
                }
            }
            Some(Do::Repair) => {
                let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "Catalog".into());
                let dir = path.parent().map(Path::to_path_buf).unwrap_or_default();
                let out = (1..).map(|n| dir.join(if n == 1 { format!("{stem} (repaired).{}", catalogs::EXT) } else { format!("{stem} (repaired {n}).{}", catalogs::EXT) })).find(|p| !p.exists()).unwrap();
                let (tx, rx) = std::sync::mpsc::channel();
                let ctx2 = ctx.clone();
                std::thread::spawn(move || {
                    let res = rel::repair(&path, &out).map(|rep| (out, rep));
                    let _ = tx.send(res);
                    ctx2.request_repaint();
                });
                if let Some(r) = &mut self.rel.recovery {
                    r.repairing = Some(rx);
                    r.message.clear();
                }
            }
            Some(Do::ReadOnly) => match Catalog::open_read_only(&path) {
                Ok(c) => {
                    self.rel.recovery = None;
                    self.adopt_catalog(ctx, c, path);
                    self.rel.read_only = true;
                    self.status = "Opened read-only".into();
                }
                Err(e) => {
                    if let Some(r) = &mut self.rel.recovery {
                        r.message = format!("It can't even be read: {e}");
                    }
                }
            },
            Some(Do::Other) => {
                if let Some(p) = rfd::FileDialog::new().set_title("Open Catalog").add_filter("TSEVA catalog", &[catalogs::EXT, "lumencat", "sqlite"]).pick_file() {
                    self.adopt_file(ctx, p, false);
                }
            }
            None => {}
        }
    }

    /// Opens a catalog file (after checking it) as the current one.
    fn adopt_file(&mut self, ctx: &egui::Context, path: PathBuf, force: bool) {
        let _ = force;
        if let Err(e) = rel::quick_check(&path) {
            self.status = format!("That catalog didn't pass its check: {e}");
            return;
        }
        match Catalog::open(&path) {
            Ok(c) => {
                self.rel.recovery = None;
                self.adopt_catalog(ctx, c, path.clone());
                self.status = format!("Opened {}", name_of(&path, &self.data_dir));
            }
            Err(e) => self.status = format!("Can't open that catalog: {e}"),
        }
    }

    /// Replaces the current catalog with a backup. The old catalog is kept beside it as
    /// `*.before-restore`.
    pub(super) fn restore_catalog_from(&mut self, ctx: &egui::Context, backup: &Path) {
        self.commit_develop();
        let target = match &self.rel.recovery {
            Some(r) => r.path.clone(),
            None => self.catalog_path.clone(),
        };
        let _ = self.catalog.flush();
        // The file can't be replaced while it's open.
        let Ok(mem) = Catalog::open_in_memory() else { return };
        drop(std::mem::replace(&mut self.catalog, mem));
        match rel::restore_backup(backup, &target) {
            Ok(aside) => {
                self.rel.recovery = None;
                match Catalog::open(&target) {
                    Ok(c) => {
                        self.adopt_catalog(ctx, c, target.clone());
                        let _ = self.catalog.set_setting("catalog.last_backup_result", "ok");
                        self.status = match aside {
                            Some(a) => format!("Restored from the backup. The previous catalog was kept as {}", a.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()),
                            None => "Restored from the backup".into(),
                        };
                    }
                    Err(e) => self.status = format!("The backup was put in place but can't be opened: {e}"),
                }
            }
            Err(e) => {
                if let Some(r) = &mut self.rel.recovery {
                    r.message = e.clone();
                } else if let Ok(c) = Catalog::open(&target) {
                    self.catalog = c;
                }
                self.status = e;
            }
        }
    }

    // ------------------------------------------------------------ after a crash

    fn crash_ui(&mut self, ctx: &egui::Context) {
        let Some(n) = &self.rel.crash else { return };
        let (mut check, mut close, mut logs) = (false, false, false);
        let has_log = n.log.is_some();
        modal(ctx, "crash_dialog", 440.0, |ui| {
            heading(ui, "TSEVA didn't close properly last time");
            ui.label("Your edits are saved a moment after you make them, so very little should be lost. It's a good idea to check that the catalog is healthy.");
            if has_log {
                ui.add_space(6.0);
                widgets::dim_text(ui, "A report of what went wrong was saved on this computer. It isn't sent anywhere.");
            }
            ui.add_space(14.0);
            ui.horizontal(|ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if primary(ui, "Check Catalog", true) || enter(ui) {
                        check = true;
                    }
                    if secondary(ui, "Not Now") || escape(ui) {
                        close = true;
                    }
                    if has_log && secondary(ui, "Show Report") {
                        logs = true;
                    }
                });
            });
        });
        if logs {
            if let Some(p) = self.rel.crash.as_ref().and_then(|n| n.log.clone()) {
                let _ = std::process::Command::new("explorer").arg(format!("/select,{}", p.to_string_lossy())).spawn();
            }
        }
        if check {
            self.rel.crash = None;
            self.open_check_dialog();
        } else if close {
            self.rel.crash = None;
        }
    }

    // ------------------------------------------------------------ Check Catalog

    pub(super) fn open_check_dialog(&mut self) {
        self.commit_develop();
        let _ = self.catalog.flush();
        let path = self.catalog_path.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        let ctx = self.egui_ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(rel::integrity_check(&path));
            ctx.request_repaint();
        });
        self.rel.check = Some(CheckDialog { rx: Some(rx), result: None });
    }

    fn check_ui(&mut self, ctx: &egui::Context) {
        let Some(d) = &mut self.rel.check else { return };
        if let Some(rx) = &d.rx {
            ctx.request_repaint_after(Duration::from_millis(200));
            if let Ok(r) = rx.try_recv() {
                d.rx = None;
                d.result = Some(r);
            }
        }
        let (mut close, mut backup, mut restore) = (false, false, false);
        modal(ctx, "check_dialog", 440.0, |ui| {
            heading(ui, "Check Catalog");
            match (&d.rx, &d.result) {
                (Some(_), _) => {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label("Checking every part of the catalog…");
                    });
                }
                (None, Some(Ok(()))) => {
                    ui.label("No problems found. The catalog is healthy.");
                }
                (None, Some(Err(e))) => {
                    ui.label("The check found problems in this catalog:");
                    ui.add_space(4.0);
                    ui.label(RichText::new(e).size(12.0).color(Color32::from_rgb(255, 130, 110)));
                    ui.add_space(6.0);
                    widgets::dim_text(ui, "Restoring a recent backup is the safest way to put this right.");
                }
                _ => {}
            }
            ui.add_space(14.0);
            ui.horizontal(|ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if primary(ui, "Done", d.rx.is_none()) || (d.rx.is_none() && (enter(ui) || escape(ui))) {
                        close = true;
                    }
                    if matches!(d.result, Some(Err(_))) {
                        if secondary(ui, "Restore from Backup…") {
                            restore = true;
                        }
                        if secondary(ui, "Back Up Now") {
                            backup = true;
                        }
                    }
                });
            });
        });
        if backup {
            self.backup_now_with_status();
        }
        if restore {
            self.rel.check = None;
            self.open_restore_dialog();
        } else if close {
            self.rel.check = None;
        }
    }

    // ------------------------------------------------------------ Restore from Backup

    pub(super) fn open_restore_dialog(&mut self) {
        let backups = rel::list_backups(&self.backup_dir(), &self.backup_base());
        self.rel.restore = Some(RestoreDialog { sel: (!backups.is_empty()).then_some(0), backups, confirm: false, message: String::new() });
    }

    fn restore_ui(&mut self, ctx: &egui::Context) {
        let Some(d) = &mut self.rel.restore else { return };
        let (mut close, mut go, mut verify, mut browse) = (false, false, false, false);
        let name = name_of(&self.catalog_path, &self.data_dir);
        modal(ctx, "restore_dialog", 520.0, |ui| {
            heading(ui, "Restore from Backup");
            if d.confirm {
                let b = d.sel.and_then(|i| d.backups.get(i));
                ui.label(format!("Replace {name} with the backup from {}?", b.map_or(String::new(), |b| rel::date_time_text(b.made))));
                ui.add_space(6.0);
                widgets::dim_text(ui, "The catalog as it is now is kept next to it, with .before-restore added to its name, so nothing is lost. Photos on disk aren't touched.");
                ui.add_space(14.0);
                ui.horizontal(|ui| {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if primary(ui, "Restore", true) || enter(ui) {
                            go = true;
                        }
                        if secondary(ui, "Back") || escape(ui) {
                            d.confirm = false;
                        }
                    });
                });
                return;
            }
            if d.backups.is_empty() {
                widgets::dim_text(ui, "No backups of this catalog were found in its backup folder.");
            } else {
                widgets::dim_text(ui, "Choose the backup to go back to.");
                ui.add_space(6.0);
                egui::ScrollArea::vertical().max_height(260.0).show(ui, |ui| {
                    for (i, b) in d.backups.iter().enumerate() {
                        let (t, c) = check_text(&b.check);
                        ui.horizontal(|ui| {
                            if ui.add_sized([300.0, 24.0], egui::Button::selectable(d.sel == Some(i), backup_row_text(b))).clicked() {
                                d.sel = Some(i);
                            }
                            ui.label(RichText::new(t).color(c).size(12.5));
                        });
                    }
                });
            }
            if let Some(Check::Bad(e)) = d.sel.and_then(|i| d.backups.get(i)).map(|b| &b.check) {
                ui.add_space(4.0);
                ui.label(RichText::new(e).size(12.0).color(Color32::from_rgb(255, 130, 110)));
            }
            if !d.message.is_empty() {
                ui.add_space(6.0);
                ui.label(RichText::new(&d.message).color(theme::text_dim()));
            }
            ui.add_space(14.0);
            ui.horizontal(|ui| {
                if secondary(ui, "Choose File…") {
                    browse = true;
                }
                if ui.add_enabled(d.sel.is_some(), egui::Button::new("Check Selected").min_size(vec2(80.0, 28.0))).clicked() {
                    verify = true;
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let ok = d.sel.and_then(|i| d.backups.get(i)).is_some_and(|b| !matches!(b.check, Check::Bad(_)));
                    if primary(ui, "Restore…", ok) {
                        d.confirm = true;
                    }
                    if secondary(ui, "Cancel") || escape(ui) {
                        close = true;
                    }
                });
            });
        });
        if verify {
            if let Some(b) = d.sel.and_then(|i| d.backups.get_mut(i)) {
                b.check = rel::verify_backup(&b.path);
                d.message = match &b.check {
                    Check::Good(_) => "This backup opens and passes its check.".into(),
                    _ => "This backup is damaged and can't be restored.".into(),
                };
            }
        }
        if browse {
            if let Some(p) = rfd::FileDialog::new().set_title("Choose a Backup").set_directory(self.backup_dir()).add_filter("TSEVA catalog", &[catalogs::EXT, "lumencat", "sqlite"]).pick_file() {
                if let Some(d) = &mut self.rel.restore {
                    let md = p.metadata().ok();
                    let made = md.as_ref().and_then(|m| m.modified().ok()).and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs() as i64);
                    d.backups.insert(0, BackupInfo { check: rel::verify_backup(&p), size: md.map_or(0, |m| m.len()), made, path: p });
                    d.sel = Some(0);
                }
            }
        }
        if close {
            self.rel.restore = None;
        }
        if go {
            let chosen = self.rel.restore.as_ref().and_then(|d| d.sel.and_then(|i| d.backups.get(i))).map(|b| b.path.clone());
            self.rel.restore = None;
            if let Some(p) = chosen {
                self.restore_catalog_from(ctx, &p);
            }
        }
    }

    // ------------------------------------------------------------ one photo from a backup

    pub(super) fn open_photo_restore(&mut self, id: i64) {
        let Some(rec) = self.records.iter().find(|r| r.id == id && r.id > 0) else {
            self.status = "Virtual copies can't be restored from a backup".into();
            return;
        };
        let path = rec.path.clone();
        let Ok(now) = self.catalog.photo_snapshot(id) else { return };
        let backups = rel::list_backups(&self.backup_dir(), &self.backup_base());
        self.rel.photo = Some(PhotoDialog { id, path, backups, sel: 0, loaded: None, now, then: Ok(None) });
    }

    fn photo_restore_ui(&mut self, ctx: &egui::Context) {
        let Some(d) = &mut self.rel.photo else { return };
        if d.loaded != Some(d.sel) {
            d.loaded = Some(d.sel);
            d.then = match d.backups.get(d.sel) {
                Some(b) => rel::photo_in_backup(&b.path, &d.path),
                None => Ok(None),
            };
        }
        let (mut close, mut go) = (false, false);
        let file = d.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        modal(ctx, "photo_restore_dialog", 560.0, |ui| {
            heading(ui, &format!("Restore {file} from a Backup"));
            if d.backups.is_empty() {
                widgets::dim_text(ui, "No backups of this catalog were found in its backup folder.");
            } else {
                ui.horizontal(|ui| {
                    widgets::dim_text(ui, "Backup");
                    egui::ComboBox::from_id_salt("photo_restore_backup").width(300.0).selected_text(d.backups.get(d.sel).map(backup_row_text).unwrap_or_default()).show_ui(ui, |ui| {
                        for (i, b) in d.backups.iter().enumerate() {
                            ui.selectable_value(&mut d.sel, i, backup_row_text(b));
                        }
                    });
                });
                ui.add_space(10.0);
                match &d.then {
                    Err(e) => {
                        ui.label(RichText::new(format!("That backup can't be read: {e}")).color(Color32::from_rgb(255, 130, 110)));
                    }
                    Ok(None) => {
                        widgets::dim_text(ui, "This photo isn't in that backup.");
                    }
                    Ok(Some(then)) => {
                        let flag = |f: i64| ["None", "Pick", "Rejected"].get(f.max(0) as usize).copied().unwrap_or("None");
                        let label = |l: i64| ["None", "Red", "Yellow", "Green", "Blue", "Purple"].get(l.max(0) as usize).copied().unwrap_or("None");
                        let meta = |s: &PhotoSnapshot, c: &str| s.meta.iter().find(|(k, _)| k == c).map(|(_, v)| v.clone()).unwrap_or_default();
                        let rows: Vec<(&str, String, String)> = vec![
                            ("Rating", format!("{} star{}", d.now.rating, plural(d.now.rating as usize)), format!("{} star{}", then.rating, plural(then.rating as usize))),
                            ("Flag", flag(d.now.flag).into(), flag(then.flag).into()),
                            ("Color label", label(d.now.color_label).into(), label(then.color_label).into()),
                            ("Edits", if d.now.params.is_some() { "Edited" } else { "Not edited" }.into(), if then.params.is_some() { "Edited" } else { "Not edited" }.into()),
                            ("Title", meta(&d.now, "title"), meta(then, "title")),
                            ("Caption", meta(&d.now, "caption"), meta(then, "caption")),
                            ("Keywords", d.now.keywords.join(", "), then.keywords.join(", ")),
                        ];
                        egui::Grid::new("photo_restore_grid").num_columns(3).spacing([18.0, 6.0]).show(ui, |ui| {
                            widgets::dim_text(ui, "");
                            widgets::dim_text(ui, "Now");
                            widgets::dim_text(ui, "In the backup");
                            ui.end_row();
                            for (k, a, b) in &rows {
                                widgets::dim_text(ui, *k);
                                ui.label(a.as_str());
                                let differs = a != b || (*k == "Edits" && d.now.params != then.params);
                                let text = RichText::new(if b.is_empty() { "-" } else { b.as_str() });
                                ui.label(if differs { text.color(theme::ACCENT) } else { text });
                                ui.end_row();
                            }
                        });
                        if d.now.params != then.params && d.now.params.is_some() && then.params.is_some() {
                            ui.add_space(4.0);
                            widgets::dim_text(ui, "The develop settings differ.");
                        }
                        ui.add_space(8.0);
                        widgets::dim_text(ui, "Restoring replaces this photo's marks, edits, title, caption and keywords with the backup's. Undo Photo Restore in the Catalog menu puts them back.");
                    }
                }
            }
            ui.add_space(14.0);
            ui.horizontal(|ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if primary(ui, "Restore This Photo", matches!(d.then, Ok(Some(_)))) {
                        go = true;
                    }
                    if secondary(ui, "Cancel") || escape(ui) {
                        close = true;
                    }
                });
            });
        });
        if go {
            if let Some(d) = self.rel.photo.take() {
                if let Ok(Some(snap)) = d.then {
                    self.commit_develop();
                    match self.catalog.apply_photo_snapshot(d.id, &snap) {
                        Ok(()) => {
                            self.rel.undo_photo = Some((d.id, d.now));
                            self.after_photo_restore(ctx);
                            self.status = "Restored the photo from the backup".into();
                        }
                        Err(e) => self.status = format!("Couldn't restore the photo: {e}"),
                    }
                }
            }
        } else if close {
            self.rel.photo = None;
        }
    }

    pub(super) fn undo_photo_restore(&mut self, ctx: &egui::Context) {
        if let Some((id, snap)) = self.rel.undo_photo.take() {
            match self.catalog.apply_photo_snapshot(id, &snap) {
                Ok(()) => {
                    self.after_photo_restore(ctx);
                    self.status = "Put the photo back as it was before the restore".into();
                }
                Err(e) => self.status = format!("Couldn't undo: {e}"),
            }
        }
    }

    pub(super) fn can_undo_photo_restore(&self) -> bool {
        self.rel.undo_photo.is_some()
    }

    fn after_photo_restore(&mut self, _ctx: &egui::Context) {
        let pos = self.selected_pos().unwrap_or(0);
        self.reload_records_keep(pos);
        self.load_edited_thumbs();
    }

    // ------------------------------------------------------------ interrupted imports

    fn rel_scan_journals(&mut self) {
        if self.rel.journal_scanned || self.rel.recovery.is_some() {
            return;
        }
        self.rel.journal_scanned = true;
        if let Some(j) = Journal::unfinished(&self.data_dir.join("journals")).into_iter().next() {
            self.rel.journal = Some(JournalDialog { path: j.path.clone(), mode: j.mode, done: j.done_count(), total: j.items.len(), busy: None, message: String::new() });
        }
    }

    fn journal_ui(&mut self, ctx: &egui::Context) {
        if self.rel.crash.is_some() {
            return; // one notice at a time
        }
        let Some(d) = &mut self.rel.journal else { return };
        let mut finished: Option<Result<String, String>> = None;
        if let Some((_, rx)) = &d.busy {
            ctx.request_repaint_after(Duration::from_millis(200));
            if let Ok(r) = rx.try_recv() {
                finished = Some(r);
            }
        }
        let (mut resume, mut roll, mut later) = (false, false, false);
        let verb = if d.mode == TransferMode::Move { "moved" } else { "copied" };
        modal(ctx, "journal_dialog", 460.0, |ui| {
            heading(ui, "An import didn't finish");
            ui.label(format!("{} of {} photos were {verb} before TSEVA stopped. Nothing was removed from the source until its copy had been checked.", d.done, d.total));
            ui.add_space(6.0);
            widgets::dim_text(ui, "Resume carries on where it stopped. Roll Back undoes what was done.");
            if let Some((what, _)) = &d.busy {
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(*what);
                });
            }
            if !d.message.is_empty() {
                ui.add_space(8.0);
                ui.label(RichText::new(&d.message).color(Color32::from_rgb(255, 130, 110)));
            }
            ui.add_space(14.0);
            ui.add_enabled_ui(d.busy.is_none(), |ui| {
                ui.horizontal(|ui| {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if primary(ui, "Resume", true) || enter(ui) {
                            resume = true;
                        }
                        if secondary(ui, "Roll Back") {
                            roll = true;
                        }
                        if secondary(ui, "Not Now") || escape(ui) {
                            later = true;
                        }
                    });
                });
            });
        });
        let path = d.path.clone();
        if let Some(r) = finished {
            match r {
                Ok(msg) => {
                    self.rel.journal = None;
                    self.status = msg;
                    self.lib.reload_folders(&self.catalog);
                    if let Some(f) = self.folder.clone() {
                        self.open_folder(ctx, f);
                    }
                }
                Err(e) => {
                    if let Some(d) = &mut self.rel.journal {
                        d.busy = None;
                        d.message = e;
                    }
                }
            }
            return;
        }
        let ctx2 = ctx.clone();
        if resume {
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let res = (|| -> Result<String, String> {
                    let mut j = Journal::load(&path).ok_or("The import record can't be read")?;
                    let pairs = j.run(&|_| {})?;
                    let mut cat = Catalog::open(&j.catalog).map_err(|e| e.to_string())?;
                    super::import::register_import(&mut cat, &pairs, &[])?;
                    let n = pairs.len();
                    j.finish();
                    Ok(format!("Finished the import: {n} photo{} added", plural(n)))
                })();
                let _ = tx.send(res);
                ctx2.request_repaint();
            });
            if let Some(d) = &mut self.rel.journal {
                d.busy = Some(("Finishing the import…", rx));
                d.message.clear();
            }
        } else if roll {
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let res = match Journal::load(&path) {
                    Some(j) => {
                        let r = j.rollback();
                        if r.left.is_empty() {
                            Ok(format!("Rolled back the import: {} file{} removed, {} put back", r.removed, plural(r.removed), r.restored))
                        } else {
                            Err(format!("Some files were left as they are: {}", r.left.join("; ")))
                        }
                    }
                    None => Err("The import record can't be read".into()),
                };
                let _ = tx.send(res);
                ctx2.request_repaint();
            });
            if let Some(d) = &mut self.rel.journal {
                d.busy = Some(("Rolling back…", rx));
                d.message.clear();
            }
        } else if later {
            self.rel.journal = None;
        }
    }

    // ------------------------------------------------------------ Relocate Folders

    pub(super) fn open_relocate_dialog(&mut self) {
        // Start from what all the catalog's folders share (D:\Photos, say).
        let folders = self.catalog.folders().unwrap_or_default();
        let mut common: Option<PathBuf> = None;
        for (f, _) in &folders {
            common = Some(match common {
                None => f.clone(),
                Some(c) => c.ancestors().find(|a| f.starts_with(a)).map(Path::to_path_buf).unwrap_or_default(),
            });
        }
        let from = common.map(|c| c.to_string_lossy().into_owned()).unwrap_or_default();
        self.rel.relocate = Some(RelocateDialog { from, to: String::new(), preview: None, asked: None, rx: None, anyway: false });
    }

    fn relocate_ui(&mut self, ctx: &egui::Context) {
        let Some(d) = &mut self.rel.relocate else { return };
        if let Some(rx) = &d.rx {
            ctx.request_repaint_after(Duration::from_millis(200));
            if let Ok((f, t, r)) = rx.try_recv() {
                d.rx = None;
                if (f.as_str(), t.as_str()) == (d.from.trim(), d.to.trim()) {
                    d.preview = Some(r);
                }
            }
        }
        // Look again a moment after either path was changed.
        let now = (d.from.trim().to_string(), d.to.trim().to_string());
        let (mut close, mut go, mut ask) = (false, false, false);
        modal(ctx, "relocate_dialog", 540.0, |ui| {
            heading(ui, "Relocate Folders");
            ui.label("Use this when the whole library has moved, to another drive for example. Every folder and photo whose path starts with the old location is pointed at the same place under the new one. Ratings, edits and keywords stay.");
            ui.add_space(10.0);
            egui::Grid::new("relocate_grid").num_columns(2).spacing([14.0, 10.0]).show(ui, |ui| {
                widgets::dim_text(ui, "Old location");
                ui.horizontal(|ui| {
                    ui.add(egui::TextEdit::singleline(&mut d.from).desired_width(340.0).hint_text(r"D:\Photos"));
                    if secondary(ui, "Choose…") {
                        if let Some(p) = rfd::FileDialog::new().set_title("The old location").pick_folder() {
                            d.from = p.to_string_lossy().into_owned();
                        }
                    }
                });
                ui.end_row();
                widgets::dim_text(ui, "New location");
                ui.horizontal(|ui| {
                    ui.add(egui::TextEdit::singleline(&mut d.to).desired_width(340.0).hint_text(r"E:\Photos"));
                    if secondary(ui, "Choose…") {
                        if let Some(p) = rfd::FileDialog::new().set_title("The new location").pick_folder() {
                            d.to = p.to_string_lossy().into_owned();
                        }
                    }
                });
                ui.end_row();
            });
            ui.add_space(10.0);
            let ready = !now.0.is_empty() && !now.1.is_empty() && now.0 != now.1;
            if ready && d.asked.as_ref() != Some(&now) && d.rx.is_none() {
                ask = true;
            }
            if d.rx.is_some() || (ready && d.asked.as_ref() != Some(&now)) {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Looking at the new location…");
                });
            } else {
                match &d.preview {
                    Some(Ok(p)) if d.asked.as_ref() == Some(&now) => {
                        if p.photos == 0 {
                            ui.label("No photos in this catalog are under the old location.");
                        } else {
                            ui.label(format!("{} folder{} and {} photo{} in the catalog start with the old location.", p.folders, plural(p.folders), p.photos, plural(p.photos)));
                            ui.label(format!("At the new location, {} of {} folder{} and {} of {} photo{} were found.", p.found_folders, p.folders, plural(p.folders), p.found_photos, p.photos, plural(p.photos)));
                            if p.found_photos < p.photos {
                                ui.add_space(4.0);
                                widgets::dim_text(ui, "Photos not found there will show as missing until the files are copied across.");
                            }
                            if p.found_photos == 0 {
                                ui.add_space(4.0);
                                ui.checkbox(&mut d.anyway, "Relocate even though nothing is there yet");
                            }
                        }
                    }
                    Some(Err(e)) => {
                        ui.label(RichText::new(e).color(Color32::from_rgb(255, 130, 110)));
                    }
                    _ => {
                        widgets::dim_text(ui, "Choose both locations to see what would change.");
                    }
                }
            }
            ui.add_space(6.0);
            widgets::dim_text(ui, "A backup of the catalog is made first.");
            ui.add_space(12.0);
            let can = matches!(&d.preview, Some(Ok(p)) if p.photos > 0 && (p.found_photos > 0 || d.anyway)) && d.asked.as_ref() == Some(&now);
            ui.horizontal(|ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if primary(ui, "Relocate", can) {
                        go = true;
                    }
                    if secondary(ui, "Cancel") || escape(ui) {
                        close = true;
                    }
                });
            });
        });
        if ask {
            let (from, to) = now.clone();
            let path = self.catalog_path.clone();
            let _ = self.catalog.flush();
            let (tx, rx) = std::sync::mpsc::channel();
            let ctx2 = ctx.clone();
            std::thread::spawn(move || {
                let r = Catalog::open_read_only(&path).and_then(|c| c.relocate_preview(Path::new(&from), Path::new(&to))).map_err(|e| e.to_string());
                let _ = tx.send((from, to, r));
                ctx2.request_repaint();
            });
            if let Some(d) = &mut self.rel.relocate {
                d.rx = Some(rx);
                d.asked = Some(now);
                d.preview = None;
                d.anyway = false;
            }
        }
        if close {
            self.rel.relocate = None;
        }
        if go {
            if let Some(d) = self.rel.relocate.take() {
                self.run_relocate(ctx, Path::new(d.from.trim()), Path::new(d.to.trim()));
            }
        }
    }

    fn run_relocate(&mut self, ctx: &egui::Context, old: &Path, new: &Path) {
        self.commit_develop();
        if let Err(e) = self.backup_now() {
            self.status = format!("Nothing was changed: the backup first didn't work ({e})");
            return;
        }
        match self.catalog.relocate(old, new) {
            Ok(n) => {
                self.lib.reload_folders(&self.catalog);
                let open = self.folder.clone().filter(|f| f.starts_with(old));
                if let Some(f) = open {
                    let rest = f.strip_prefix(old).map(Path::to_path_buf).unwrap_or_default();
                    self.open_folder(ctx, new.join(rest));
                } else if self.shown.is_some() {
                    let pos = self.selected_pos().unwrap_or(0);
                    self.reload_records_keep(pos);
                }
                self.status = format!("Relocated {n} photo{} to {}", plural(n), new.display());
            }
            Err(e) => self.status = format!("Couldn't relocate (is a photo already at one of the new paths?): {e}"),
        }
    }

    // ------------------------------------------------------------ screenshots

    /// $TSEVA_SCREENSHOT_VIEW=rel-… opens one of these dialogs for the screenshot.
    pub(super) fn reliability_screenshot(&mut self, mode: &str) {
        if !mode.starts_with("rel-") || !self.shot.as_ref().is_some_and(|s| s.1 == 5) {
            return;
        }
        match mode {
            "rel-crash" => self.rel.crash = Some(CrashNotice { log: None }),
            // For trying the crash report and the notice after it.
            "rel-panic" => panic!("test panic from TSEVA_SCREENSHOT_VIEW=rel-panic"),
            "rel-settings" => self.open_catalog_dialog(true),
            // As if "Restore from the Newest Good Backup" was pressed on the recovery dialog.
            "rel-recover-auto" => {
                let good = self.rel.recovery.as_ref().and_then(|r| r.backups.iter().find(|b| rel::quick_check(&b.path).is_ok()).map(|b| b.path.clone()));
                if let Some(b) = good {
                    let ctx = self.egui_ctx.clone();
                    self.restore_catalog_from(&ctx, &b);
                }
            }
            "rel-check" => self.open_check_dialog(),
            "rel-restore" => {
                let _ = self.backup_now();
                self.open_restore_dialog();
            }
            "rel-banner" => {
                let _ = self.catalog.set_setting("catalog.last_backup_result", "failed: the backup folder isn't available");
                self.rel.health = None;
            }
            "rel-relocate" => {
                self.open_relocate_dialog();
                if let Some(d) = &mut self.rel.relocate {
                    d.to = std::env::var("TSEVA_SHOT_RELOCATE_TO").unwrap_or_default();
                }
            }
            "rel-photo" => {
                let _ = self.backup_now();
                if let Some(id) = self.selected {
                    let _ = self.catalog.set_rating(id, 5);
                    self.open_photo_restore(id);
                    if let Some(d) = &mut self.rel.photo {
                        if let Ok(now) = self.catalog.photo_snapshot(id) {
                            d.now = now;
                        }
                    }
                }
            }
            _ => {}
        }
    }
}

/// Used by the catalog settings sheet.
pub(super) fn remember_dir(data_dir: &Path, catalog: &Path, dir: Option<&Path>) {
    remember_backup_dir(data_dir, catalog, dir);
}
