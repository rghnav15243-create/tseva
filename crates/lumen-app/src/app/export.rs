//! Export: a dialog (where to, size, quality, naming) and "Export with Previous", which
//! repeats the last export's settings without asking (Ctrl+Alt+Shift+E).

use super::*;
use crate::widgets;
use lumen_develop::Params;
use std::path::Path;

/// Long-edge choices in the dialog (0 = full size).
const SIZES: [(u32, &str); 6] = [(0, "Full size"), (6000, "6000 px"), (4096, "4096 px"), (2048, "2048 px (web)"), (1600, "1600 px"), (1080, "1080 px (social)")];

#[derive(Clone, PartialEq)]
pub(super) struct ExportSettings {
    /// true: a subfolder next to each photo; false: `folder`.
    pub next_to_originals: bool,
    pub subfolder: String,
    pub folder: Option<PathBuf>,
    pub long_edge: u32,
    pub quality: u8,
    /// Added to the file name ("" = same name as the original).
    pub suffix: String,
    pub overwrite: bool,
}

impl Default for ExportSettings {
    fn default() -> Self {
        Self { next_to_originals: true, subfolder: "Exported".into(), folder: None, long_edge: 0, quality: 92, suffix: String::new(), overwrite: false }
    }
}

impl ExportSettings {
    fn file(dir: &Path) -> PathBuf {
        dir.join("export.txt")
    }

    pub fn load(dir: &Path) -> Option<Self> {
        let text = std::fs::read_to_string(Self::file(dir)).ok()?;
        let mut s = Self::default();
        for line in text.lines() {
            let Some((k, v)) = line.split_once('=') else { continue };
            match k {
                "next_to_originals" => s.next_to_originals = v == "1",
                "subfolder" => s.subfolder = v.to_string(),
                "folder" => s.folder = (!v.is_empty()).then(|| PathBuf::from(v)),
                "long_edge" => s.long_edge = v.parse().unwrap_or(0),
                "quality" => s.quality = v.parse().unwrap_or(92),
                "suffix" => s.suffix = v.to_string(),
                "overwrite" => s.overwrite = v == "1",
                _ => {}
            }
        }
        Some(s)
    }

    fn save(&self, dir: &Path) {
        let text = format!(
            "next_to_originals={}\nsubfolder={}\nfolder={}\nlong_edge={}\nquality={}\nsuffix={}\noverwrite={}\n",
            u8::from(self.next_to_originals),
            self.subfolder,
            self.folder.as_ref().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default(),
            self.long_edge,
            self.quality,
            self.suffix,
            u8::from(self.overwrite)
        );
        let _ = std::fs::write(Self::file(dir), text);
    }

    fn dest_dir(&self, photo: &Path) -> PathBuf {
        match (&self.folder, self.next_to_originals) {
            (Some(f), false) => f.clone(),
            _ => {
                let base = photo.parent().unwrap_or(Path::new(".")).to_path_buf();
                if self.subfolder.trim().is_empty() { base } else { base.join(self.subfolder.trim()) }
            }
        }
    }

    /// Where `photo` goes; with overwrite off, " (2)", " (3)"… is added if the name is taken.
    fn out_path(&self, photo: &Path) -> PathBuf {
        let dir = self.dest_dir(photo);
        let stem = photo.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        let base = format!("{stem}{}", self.suffix);
        let mut p = dir.join(format!("{base}.jpg"));
        let mut n = 2;
        while !self.overwrite && p.exists() {
            p = dir.join(format!("{base} ({n}).jpg"));
            n += 1;
        }
        p
    }

    fn summary(&self) -> String {
        let size = SIZES.iter().find(|s| s.0 == self.long_edge).map_or(format!("{} px", self.long_edge), |s| s.1.to_string());
        let place = match (&self.folder, self.next_to_originals) {
            (Some(f), false) => f.to_string_lossy().into_owned(),
            _ if self.subfolder.trim().is_empty() => "next to the originals".into(),
            _ => format!("\"{}\" folder next to the originals", self.subfolder.trim()),
        };
        format!("JPEG, {size}, quality {}, to {place}", self.quality)
    }
}

pub(super) struct ExportDialog {
    settings: ExportSettings,
    /// Export every photo currently shown instead of just the selected one.
    all: bool,
}

pub(super) enum ExportMsg {
    Progress(usize),
    Done { ok: usize, failed: Vec<String>, last: Option<PathBuf> },
}

pub(super) struct ExportJob {
    pub rx: Receiver<ExportMsg>,
    pub total: usize,
}

impl LumenApp {
    pub(super) fn open_export_dialog(&mut self) {
        if self.selected.is_none() {
            return;
        }
        self.commit_develop();
        let settings = self.export_settings.clone().unwrap_or_default();
        self.export_dialog = Some(ExportDialog { settings, all: false });
    }

    /// Ctrl+Alt+Shift+E: the selected photo with the last export's settings.
    pub(super) fn export_with_previous(&mut self) {
        match self.export_settings.clone() {
            Some(s) => self.start_export(s, false),
            None => self.open_export_dialog(),
        }
    }

    fn start_export(&mut self, settings: ExportSettings, all: bool) {
        if self.export.is_some() {
            return;
        }
        self.commit_develop();
        let ids: Vec<i64> = if all { (0..self.visible.len()).filter_map(|p| self.record_at(p).map(|r| r.id)).collect() } else { self.selection() };
        let jobs: Vec<(PathBuf, Params)> =
            ids.into_iter().filter_map(|id| self.records.iter().find(|r| r.id == id).map(|r| (r.path.clone(), self.params_of(id)))).collect();
        if jobs.is_empty() {
            return;
        }
        settings.save(&self.data_dir);
        self.export_settings = Some(settings.clone());
        let total = jobs.len();
        let (tx, rx) = channel();
        let ctx = self.egui_ctx.clone();
        std::thread::spawn(move || {
            // Up to three photos at once: while one is being written as a JPEG (one core), the
            // next is being read and edited (all cores). Each full-size photo needs ~1.5 GB.
            let workers = total.min(3);
            let queue = std::sync::Mutex::new(jobs.into_iter());
            let done = std::sync::atomic::AtomicUsize::new(0);
            let results = std::sync::Mutex::new((0usize, Vec::new(), None));
            std::thread::scope(|s| {
                for _ in 0..workers {
                    s.spawn(|| loop {
                        let Some((src, params)) = queue.lock().unwrap_or_else(|e| e.into_inner()).next() else { break };
                        let out = settings.out_path(&src);
                        let r = lumen_develop::export_jpeg(&src, &params, &out, settings.quality, settings.long_edge);
                        {
                            let mut res = results.lock().unwrap_or_else(|e| e.into_inner());
                            match r {
                                Ok(_) => {
                                    res.0 += 1;
                                    res.2 = Some(out);
                                }
                                Err(e) => res.1.push(format!("{}: {e}", src.file_name().unwrap_or_default().to_string_lossy())),
                            }
                        }
                        let n = done.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
                        let _ = tx.send(ExportMsg::Progress(n));
                        ctx.request_repaint();
                    });
                }
            });
            let (ok, failed, last) = results.into_inner().unwrap_or_else(|e| e.into_inner());
            let _ = tx.send(ExportMsg::Done { ok, failed, last });
            ctx.request_repaint();
        });
        self.status = if total == 1 { "Exporting…".into() } else { format!("Exporting 0 of {total}…") };
        self.export = Some(ExportJob { rx, total });
    }

    pub(super) fn poll_export(&mut self) {
        let Some(job) = &self.export else { return };
        while let Ok(msg) = job.rx.try_recv() {
            match msg {
                ExportMsg::Progress(n) if job.total > 1 => self.status = format!("Exporting {n} of {}…", job.total),
                ExportMsg::Progress(_) => {}
                ExportMsg::Done { ok, failed, last } => {
                    let where_ = last.as_ref().and_then(|p| p.parent()).map(|d| d.to_string_lossy().into_owned()).unwrap_or_default();
                    self.status = match (ok, failed.len()) {
                        (_, 0) if ok == 1 => format!("Exported {}", last.map(|p| p.to_string_lossy().into_owned()).unwrap_or_default()),
                        (_, 0) => format!("Exported {ok} photos to {where_}"),
                        (0, _) => format!("Export failed: {}", failed[0]),
                        _ => format!("Exported {ok}, {} failed (first: {})", failed.len(), failed[0]),
                    };
                    self.export = None;
                    return;
                }
            }
        }
    }

    /// The Export dialog, when open.
    pub(super) fn export_dialog_ui(&mut self, ctx: &egui::Context) {
        let shown = self.visible.len();
        let picked = self.selection().len();
        let Some(dlg) = &mut self.export_dialog else { return };
        let mut go = false;
        let mut close = false;
        let modal = egui::Modal::new(egui::Id::unique("export_dialog")).show(ctx, |ui| {
            ui.set_width(440.0);
            ui.label(RichText::new("Export").size(18.0).strong());
            ui.add_space(10.0);
            let s = &mut dlg.settings;

            widgets::dim_text(ui, "PHOTOS");
            ui.radio_value(&mut dlg.all, false, if picked > 1 { format!("{picked} selected photos") } else { "Selected photo".into() });
            ui.radio_value(&mut dlg.all, true, format!("All {shown} photos shown"));
            ui.add_space(10.0);

            widgets::dim_text(ui, "LOCATION");
            ui.horizontal(|ui| {
                ui.radio_value(&mut s.next_to_originals, true, "Next to the originals, in folder");
                ui.add_enabled(s.next_to_originals, egui::TextEdit::singleline(&mut s.subfolder).desired_width(110.0).hint_text("(same folder)"));
            });
            ui.horizontal(|ui| {
                ui.radio_value(&mut s.next_to_originals, false, "Chosen folder");
                if ui.button("Choose…").clicked() {
                    let mut d = rfd::FileDialog::new().set_title("Export to");
                    if let Some(f) = &s.folder {
                        d = d.set_directory(f);
                    }
                    if let Some(f) = d.pick_folder() {
                        s.folder = Some(f);
                        s.next_to_originals = false;
                    }
                }
            });
            if let Some(f) = &s.folder {
                ui.indent("folder", |ui| widgets::dim_text(ui, f.to_string_lossy()));
            } else if !s.next_to_originals {
                ui.indent("folder", |ui| widgets::dim_text(ui, "No folder chosen yet"));
            }
            ui.add_space(10.0);

            widgets::dim_text(ui, "FILE");
            egui::Grid::new("export_grid").num_columns(2).spacing([12.0, 8.0]).show(ui, |ui| {
                ui.label("Size (long edge)");
                egui::ComboBox::from_id_salt("export_size")
                    .width(160.0)
                    .selected_text(SIZES.iter().find(|x| x.0 == s.long_edge).map_or("Custom", |x| x.1))
                    .show_ui(ui, |ui| {
                        for (v, name) in SIZES {
                            ui.selectable_value(&mut s.long_edge, v, name);
                        }
                    });
                ui.end_row();
                ui.label("Quality");
                ui.add(egui::Slider::new(&mut s.quality, 50..=100));
                ui.end_row();
                ui.label("Add to name");
                ui.add(egui::TextEdit::singleline(&mut s.suffix).desired_width(160.0).hint_text("e.g. -edit"));
                ui.end_row();
                ui.label("If the file exists");
                ui.horizontal(|ui| {
                    ui.radio_value(&mut s.overwrite, false, "Keep both");
                    ui.radio_value(&mut s.overwrite, true, "Replace");
                });
                ui.end_row();
            });
            ui.add_space(14.0);
            ui.horizontal(|ui| {
                widgets::dim_text(ui, "Export with Previous: Ctrl+Alt+Shift+E");
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let ready = s.next_to_originals || s.folder.is_some();
                    if ui.add_enabled(ready, egui::Button::new(RichText::new("Export").color(Color32::WHITE)).fill(theme::ACCENT).min_size(vec2(90.0, 28.0))).clicked() {
                        go = true;
                    }
                    if ui.add(egui::Button::new("Cancel").min_size(vec2(80.0, 28.0))).clicked() {
                        close = true;
                    }
                });
            });
            if ui.input(|i| i.key_pressed(Key::Enter)) && (s.next_to_originals || s.folder.is_some()) {
                go = true;
            }
        });
        if modal.should_close() {
            close = true;
        }
        if go {
            let d = self.export_dialog.take().unwrap();
            self.start_export(d.settings, d.all);
        } else if close {
            self.export_dialog = None;
        }
    }

    /// One line describing what Export with Previous will do (for tooltips).
    pub(super) fn previous_export_summary(&self) -> String {
        self.export_settings.as_ref().map_or("Choose settings first (Ctrl+Shift+E)".into(), |s| s.summary())
    }
}
