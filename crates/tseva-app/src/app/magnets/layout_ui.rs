//! The Print tab: sheet layout and preview, export (PDF, sheet images, single magnets) and
//! printing with a calibration per printer. All long work runs on a worker thread with
//! progress and Cancel; the layout itself comes from the tseva-print crate.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Condvar, Mutex};

use eframe::egui::{self, pos2, vec2, Color32, FontId, Rect, RichText, Sense, Stroke};
use tseva_print as tp;

use super::engine::{self, Prio};
use super::project::{ExportEntry, HistoryEntry, PhotoKey};
use super::render::{Part, Spec};
use super::MagnetsUi;
use crate::theme;
use crate::widgets;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ExportKind {
    Pdf,
    SheetJpeg,
    SheetPng,
    SheetTiff,
    MagnetJpeg,
    MagnetPng,
}

impl ExportKind {
    const ALL: [(ExportKind, &'static str); 6] = [
        (ExportKind::Pdf, "PDF (one page per sheet)"),
        (ExportKind::SheetJpeg, "JPEG sheets"),
        (ExportKind::SheetPng, "PNG sheets"),
        (ExportKind::SheetTiff, "TIFF sheets"),
        (ExportKind::MagnetJpeg, "Single magnets, JPEG"),
        (ExportKind::MagnetPng, "Single magnets, PNG"),
    ];
}

pub enum Msg {
    Done { ok: bool, text: String, printed: Vec<u64>, folder: Option<PathBuf>, history: Option<HistoryEntry>, export: Option<ExportEntry> },
}

pub struct Job {
    rx: Receiver<Msg>,
    done: Arc<AtomicUsize>,
    total: Arc<AtomicUsize>,
    cancel: Arc<AtomicBool>,
    pub what: String,
}

struct TestState {
    mx: f32,
    my: f32,
    ox: f32,
    oy: f32,
}

pub struct LayoutState {
    pub layout: tp::Layout,
    pub sig: u64,
    pub issues: Vec<tp::Issue>,
    pub too_big: Vec<u64>,
    pub sheet: usize,
    /// 0 = fit the window; else screen points per mm.
    pub zoom: f32,
    pub sel: Option<(usize, usize)>,
    pub printers: Option<Vec<tp::PrinterInfo>>,
    printers_rx: Option<Receiver<Vec<tp::PrinterInfo>>>,
    pub job: Option<Job>,
    export_kind: ExportKind,
    export_bleed: bool,
    sheet_text: String,
    test: Option<TestState>,
    confirm: Option<Confirm>,
    preset_name: String,
    pub utilisation: Vec<f32>,
    pub capacity: (u32, bool),
    /// Print with a layout made from just the chosen magnets (event mode).
    pub force_auto: bool,
    /// Copies to print per magnet, instead of its own quantity (smart fill).
    pub qty_override: HashMap<u64, u32>,
    /// How the last print job ended; the event screen takes it.
    pub done: Option<PrintDone>,
    last_sheets: usize,
}

/// The end of a print job.
pub struct PrintDone {
    pub ok: bool,
    pub text: String,
    pub printed: Vec<u64>,
    pub sheets: usize,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Confirm {
    Export,
    Print,
}

impl Default for LayoutState {
    fn default() -> Self {
        Self {
            layout: Default::default(),
            sig: 0,
            issues: Vec::new(),
            too_big: Vec::new(),
            sheet: 0,
            zoom: 0.0,
            sel: None,
            printers: None,
            printers_rx: None,
            job: None,
            export_kind: ExportKind::Pdf,
            export_bleed: true,
            sheet_text: String::new(),
            test: None,
            confirm: None,
            preset_name: String::new(),
            utilisation: Vec::new(),
            capacity: (0, false),
            force_auto: false,
            qty_override: HashMap::new(),
            done: None,
            last_sheets: 0,
        }
    }
}

/// Lets only a few full-size renders run at once: each needs a lot of memory.
struct Gate {
    n: Mutex<usize>,
    cv: Condvar,
}

impl Gate {
    fn enter(&self) {
        let mut n = self.n.lock().unwrap_or_else(|e| e.into_inner());
        while *n == 0 {
            n = self.cv.wait(n).unwrap_or_else(|e| e.into_inner());
        }
        *n -= 1;
    }
    fn leave(&self) {
        *self.n.lock().unwrap_or_else(|e| e.into_inner()) += 1;
        self.cv.notify_one();
    }
}

/// The artwork of the project's magnets at full quality, for export and printing.
pub struct MagnetArt {
    items: HashMap<u64, (Spec, Option<PhotoKey>)>,
    cache: Mutex<HashMap<(u64, u32, u32), Arc<image::RgbImage>>>,
    gate: Gate,
    cancel: Arc<AtomicBool>,
    /// Guest numbers to print in the bleed strip.
    nums: HashMap<u64, u32>,
    bleed_px_per_mm: f32,
}

impl tp::ArtSource for MagnetArt {
    fn art(&self, item: u64, w_px: u32, h_px: u32) -> Option<image::RgbImage> {
        if self.cancel.load(Ordering::Relaxed) {
            return None;
        }
        let key = (item, w_px, h_px);
        if let Some(a) = self.cache.lock().unwrap_or_else(|e| e.into_inner()).get(&key) {
            return Some((**a).clone());
        }
        let (spec, photo) = self.items.get(&item)?;
        self.gate.enter();
        let r = engine::render_full(spec, photo.as_ref(), w_px, h_px);
        self.gate.leave();
        let mut img = r.ok().unwrap_or_else(|| image::RgbImage::from_pixel(w_px, h_px, image::Rgb([235, 235, 235])));
        if let (Some(n), true) = (self.nums.get(&item), spec.with_bleed) {
            let k = w_px as f32 / (spec.size.0 + 2.0 * spec.bleed).max(1.0);
            super::render::stamp_number(&mut img, *n, spec.bleed * k * self.bleed_px_per_mm);
        }
        let mut c = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        if c.len() > 48 {
            c.clear();
        }
        c.insert(key, Arc::new(img.clone()));
        Some(img)
    }
}

impl Job {
    pub fn done_count(&self) -> usize {
        self.done.load(Ordering::Relaxed)
    }
    pub fn total_count(&self) -> usize {
        self.total.load(Ordering::Relaxed)
    }
}

impl MagnetsUi {
    pub fn opts(&self) -> tp::LayoutOptions {
        let c = &self.project.layout;
        let presets = tp::Paper::presets();
        let mut paper = presets.iter().find(|p| p.name == c.paper).or_else(|| presets.get(1)).cloned().expect("paper presets");
        paper.landscape = c.landscape;
        paper.margins = c.margins;
        tp::LayoutOptions {
            paper,
            spacing: c.spacing,
            bleed: self.project.settings.bleed,
            allow_rotate: c.allow_rotate,
            grid: (c.grid != (0, 0)).then_some(c.grid),
            center: c.center,
            crop_marks: c.crop_marks,
            cut_lines: c.cut_lines,
            numbering: c.numbering,
        }
    }

    pub fn items_of(&self, uids: &[u64]) -> Vec<tp::Item> {
        uids.iter()
            .filter_map(|u| self.project.get(*u))
            .filter(|m| m.qty > 0)
            .map(|m| {
                let (w, h) = self.project.settings_of(m).size();
                tp::Item { id: m.uid, size: tp::SizeMm { w, h }, quantity: self.layout.qty_override.get(&m.uid).copied().unwrap_or(m.qty) }
            })
            .collect()
    }

    fn signature(&self, items: &[tp::Item], o: &tp::LayoutOptions) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        format!("{items:?}{o:?}").hash(&mut h);
        h.finish() | 1
    }

    /// Lays the sheets out again when the magnets or the options changed, keeping hand-placed ones.
    pub fn ensure_layout(&mut self) {
        let uids: Vec<u64> = self.project.magnets.iter().map(|m| m.uid).collect();
        let items = self.items_of(&uids);
        let o = self.opts();
        let sig = self.signature(&items, &o);
        if sig == self.layout.sig {
            return;
        }
        let kept: Vec<(usize, tp::Placement)> = self
            .layout
            .layout
            .sheets
            .iter()
            .enumerate()
            .flat_map(|(si, s)| s.placements.iter().filter(|p| p.locked && items.iter().any(|i| i.id == p.item)).map(move |p| (si, p.clone())))
            .collect();
        let mut rest = items.clone();
        for (_, p) in &kept {
            if let Some(i) = rest.iter_mut().find(|i| i.id == p.item) {
                i.quantity = i.quantity.saturating_sub(1);
            }
        }
        self.layout.too_big = tp::too_big_items(&items, &o);
        let mut l = tp::auto_layout(&rest, &o);
        for (si, p) in kept {
            while l.sheets.len() <= si {
                l.sheets.push(tp::Sheet::default());
            }
            l.sheets[si].placements.push(p);
        }
        self.layout.layout = l;
        self.layout.sig = sig;
        self.layout.sheet = self.layout.sheet.min(self.layout.layout.sheets.len().saturating_sub(1));
        self.layout.sel = None;
        self.revalidate();
        self.layout.capacity = items.first().map(|i| tp::fit_count(i.size, &o)).unwrap_or((0, false));
    }

    fn revalidate(&mut self) {
        let o = self.opts();
        self.layout.issues = tp::validate(&self.layout.layout, &o);
        self.layout.utilisation = self.layout.layout.sheets.iter().map(|s| tp::utilisation(s, &o)).collect();
    }

    pub fn poll_job(&mut self) {
        self.poll_printers();
        let Some(job) = &self.layout.job else { return };
        if let Ok(Msg::Done { ok, text, printed, folder, history, export }) = job.rx.try_recv() {
            self.layout.job = None;
            self.status = text.clone();
            for u in &printed {
                if let Some(m) = self.project.get_mut(*u) {
                    m.printed = true;
                }
            }
            if let Some(h) = history {
                self.prefs.history.insert(0, h);
                self.prefs.history.truncate(30);
                self.layout.done = Some(PrintDone { ok, text, printed, sheets: self.layout.last_sheets });
            }
            if let Some(e) = export {
                self.prefs.exports.insert(0, e);
                self.prefs.exports.truncate(20);
            }
            let _ = folder;
            self.prefs.save(&self.data);
            self.dirty_at = Some(std::time::Instant::now());
        }
    }

    fn poll_printers(&mut self) {
        if let Some(rx) = &self.layout.printers_rx {
            if let Ok(p) = rx.try_recv() {
                if self.prefs.printer.is_empty() || !p.iter().any(|x| x.name == self.prefs.printer) {
                    // A photo printer (Epson L-series / EcoTank, Canon SELPHY, DNP...) before the Windows default.
                    let photo = |n: &str| {
                        let n = n.to_ascii_lowercase();
                        ["l8050", "l8180", "l18050", "ecotank", "epson", "selphy", "dnp", "mitsubishi"].iter().any(|k| n.contains(k))
                    };
                    self.prefs.printer = p.iter().find(|x| photo(&x.name)).or(p.iter().find(|x| x.is_default)).or(p.first()).map(|x| x.name.clone()).unwrap_or_default();
                }
                self.layout.printers = Some(p);
                self.layout.printers_rx = None;
            }
        }
    }

    pub fn load_printers(&mut self) {
        if self.layout.printers.is_none() && self.layout.printers_rx.is_none() {
            let (tx, rx) = channel();
            self.layout.printers_rx = Some(rx);
            let ctx = self.ctx.clone();
            std::thread::spawn(move || {
                let list = std::panic::catch_unwind(tp::printers).unwrap_or_default();
                let _ = tx.send(list);
                ctx.request_repaint();
            });
        }
    }

    pub(super) fn art_for(&self, uids: &[u64], with_bleed: bool, cancel: Arc<AtomicBool>) -> MagnetArt {
        let mut items = HashMap::new();
        for u in uids {
            if let (Some(spec), Some(m)) = (self.spec(*u, with_bleed, Part::All), self.project.get(*u)) {
                items.insert(*u, (spec, Some(m.photo_key())));
            }
        }
        let nums = if self.project.ev.on && with_bleed { uids.iter().filter_map(|u| self.project.get(*u)).filter(|m| m.num > 0).map(|m| (m.uid, m.num)).collect() } else { HashMap::new() };
        MagnetArt { items, cache: Default::default(), gate: Gate { n: Mutex::new(2), cv: Condvar::new() }, cancel, nums, bleed_px_per_mm: 1.0 }
    }

    fn calibration(&self) -> tp::Calibration {
        match self.prefs.calibration.get(&self.prefs.printer) {
            Some(c) => tp::Calibration { offset_x: c[0], offset_y: c[1], scale_x: c[2], scale_y: c[3] },
            None => tp::Calibration::default(),
        }
    }

    fn sheets_wanted(&self) -> Vec<usize> {
        let n = self.layout.layout.sheets.len();
        let t = self.layout.sheet_text.trim();
        if t.is_empty() {
            return Vec::new();
        }
        let mut v = Vec::new();
        for part in t.split(',') {
            let part = part.trim();
            if let Some((a, b)) = part.split_once('-') {
                if let (Ok(a), Ok(b)) = (a.trim().parse::<usize>(), b.trim().parse::<usize>()) {
                    v.extend((a.max(1)..=b.min(n)).map(|x| x - 1));
                }
            } else if let Ok(a) = part.parse::<usize>() {
                if a >= 1 && a <= n {
                    v.push(a - 1);
                }
            }
        }
        v.sort();
        v.dedup();
        v
    }

    /// Prints these magnets (all copies) on sheets laid out just for them.
    pub fn start_print(&mut self, uids: Vec<u64>, sheets: Vec<usize>, copies: u32, mark_printed: bool) {
        let mark = if mark_printed { uids.clone() } else { Vec::new() };
        self.start_print_with(uids, sheets, copies, mark);
    }

    /// Prints `uids`; only those in `mark` count as printed afterwards.
    pub fn start_print_with(&mut self, uids: Vec<u64>, sheets: Vec<usize>, copies: u32, mark: Vec<u64>) {
        if self.layout.job.is_some() {
            return;
        }
        let o = self.opts();
        let items = self.items_of(&uids);
        let layout = if sheets.is_empty() && (self.layout.force_auto || uids.len() != self.project.magnets.len()) {
            tp::auto_layout(&items, &o)
        } else {
            self.layout.layout.clone()
        };
        if layout.sheets.is_empty() {
            self.status = "Nothing to print".into();
            return;
        }
        let all: Vec<u64> = layout.sheets.iter().flat_map(|s| s.placements.iter().map(|p| p.item)).collect();
        let cancel = Arc::new(AtomicBool::new(false));
        let art = self.art_for(&all, true, cancel.clone());
        let cal = self.calibration();
        let printer = self.prefs.printer.clone();
        let doc = format!("{} magnets", self.project.name);
        let project = self.project.name.clone();
        let job = tp::PrintJob { printer: printer.clone(), copies: copies.max(1), sheets: sheets.clone(), calibration: cal, dpi: self.project.settings.dpi, document_name: doc };
        let (tx, rx) = channel();
        let (done, total) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(1)));
        let (d2, t2, ctx) = (done.clone(), total.clone(), self.ctx.clone());
        let marked = mark;
        self.layout.last_sheets = if sheets.is_empty() { layout.sheets.len() } else { sheets.len() };
        self.layout.qty_override.clear();
        self.layout.force_auto = false;
        std::thread::spawn(move || {
            let progress = |d: usize, t: usize| {
                d2.store(d, Ordering::Relaxed);
                t2.store(t.max(1), Ordering::Relaxed);
                ctx.request_repaint();
            };
            let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| tp::print(&layout, &o, &art, &job, &progress))).unwrap_or_else(|_| Err("The printing engine stopped unexpectedly".into()));
            let ok = res.is_ok();
            let n = if sheets.is_empty() { layout.sheets.len() } else { sheets.len() };
            let hist = HistoryEntry { when: super::project::now_stamp(), project, printer: job.printer.clone(), sheets, copies: job.copies, ok };
            let text = match res {
                Ok(()) => format!("Printed {n} sheet{} on {}", if n == 1 { "" } else { "s" }, job.printer),
                Err(e) => format!("Printing failed: {e}"),
            };
            let _ = tx.send(Msg::Done { ok, text, printed: if ok { marked } else { Vec::new() }, folder: None, history: Some(hist), export: None });
            ctx.request_repaint();
        });
        self.layout.job = Some(Job { rx, done, total, cancel, what: "Printing".into() });
    }

    fn start_export(&mut self) {
        if self.layout.job.is_some() {
            return;
        }
        let kind = self.layout.export_kind;
        let base = if self.prefs.export_dir.is_empty() { default_export_dir() } else { PathBuf::from(&self.prefs.export_dir) };
        let dir = base.join(sanitize(&self.project.name)).join(&self.project.date);
        let o = self.opts();
        let layout = self.layout.layout.clone();
        let dpi = self.project.settings.dpi;
        let name = sanitize(&self.project.name);
        let uids: Vec<u64> = self.project.magnets.iter().map(|m| m.uid).collect();
        let cancel = Arc::new(AtomicBool::new(false));
        let single = matches!(kind, ExportKind::MagnetJpeg | ExportKind::MagnetPng);
        let with_bleed = if single { self.layout.export_bleed } else { true };
        let art = self.art_for(&uids, with_bleed, cancel.clone());
        let names: Vec<(u64, String)> = self.project.magnets.iter().enumerate().map(|(i, m)| (m.uid, format!("{:03} {}", i + 1, m.stem()))).collect();
        let (tx, rx) = channel();
        let (done, total) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(1)));
        let (d2, t2, ctx) = (done.clone(), total.clone(), self.ctx.clone());
        let project = self.project.name.clone();
        let sizes: HashMap<u64, (f32, f32)> = self.project.magnets.iter().map(|m| (m.uid, self.project.settings_of(m).size())).collect();
        let bleed = self.project.settings.bleed;
        std::thread::spawn(move || {
            let progress = |d: usize, t: usize| {
                d2.store(d, Ordering::Relaxed);
                t2.store(t.max(1), Ordering::Relaxed);
                ctx.request_repaint();
            };
            let _ = std::fs::create_dir_all(&dir);
            let res: Result<String, String> = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| -> Result<String, String> {
                use tp::ArtSource;
                match kind {
                    ExportKind::Pdf => {
                        tp::export_pdf(&layout, &o, dpi, &art, &dir.join(format!("{name}.pdf")), &progress).map_err(|e| e.to_string())?;
                        Ok(format!("Exported {} sheets as PDF", layout.sheets.len()))
                    }
                    ExportKind::SheetJpeg | ExportKind::SheetPng | ExportKind::SheetTiff => {
                        let f = match kind {
                            ExportKind::SheetJpeg => tp::SheetFormat::Jpeg,
                            ExportKind::SheetPng => tp::SheetFormat::Png,
                            _ => tp::SheetFormat::Tiff,
                        };
                        let v = tp::export_sheets(&layout, &o, dpi, &art, &dir, &name, f, &progress).map_err(|e| e.to_string())?;
                        Ok(format!("Exported {} sheet images", v.len()))
                    }
                    _ => {
                        let n = names.len();
                        for (i, (uid, file)) in names.iter().enumerate() {
                            if art.cancel.load(Ordering::Relaxed) {
                                return Err("Cancelled".into());
                            }
                            let (w, h) = sizes[uid];
                            let b = if with_bleed { 2.0 * bleed } else { 0.0 };
                            let (pw, ph) = (super::project::mm_px(w + b, dpi), super::project::mm_px(h + b, dpi));
                            let Some(img) = art.art(*uid, pw, ph) else { continue };
                            if kind == ExportKind::MagnetJpeg {
                                let f = std::fs::File::create(dir.join(format!("{file}.jpg"))).map_err(|e| e.to_string())?;
                                let mut enc = image::codecs::jpeg::JpegEncoder::new_with_quality(std::io::BufWriter::new(f), 95);
                                enc.set_pixel_density(image::codecs::jpeg::PixelDensity::dpi(dpi.round() as u16));
                                enc.encode_image(&img).map_err(|e| e.to_string())?;
                            } else {
                                img.save(dir.join(format!("{file}.png"))).map_err(|e| e.to_string())?;
                            }
                            progress(i + 1, n);
                        }
                        Ok(format!("Exported {n} magnets"))
                    }
                }
            }))
            .unwrap_or_else(|_| Err("The export stopped unexpectedly".into()));
            let (ok, text) = match res {
                Ok(t) => (true, format!("{t} to {}", dir.display())),
                Err(e) => (false, format!("Export failed: {e}")),
            };
            let entry = ok.then(|| ExportEntry { when: super::project::now_stamp(), project, what: format!("{kind:?}"), folder: dir.to_string_lossy().into_owned() });
            let _ = tx.send(Msg::Done { ok, text, printed: Vec::new(), folder: Some(dir), history: None, export: entry });
            ctx.request_repaint();
        });
        self.layout.job = Some(Job { rx, done, total, cancel, what: "Exporting".into() });
    }

    /// Open warnings over the whole project, as (magnet number, text).
    fn open_warnings(&mut self) -> Vec<(usize, String)> {
        let uids: Vec<u64> = self.project.magnets.iter().map(|m| m.uid).collect();
        let mut v = Vec::new();
        for (i, u) in uids.into_iter().enumerate() {
            for w in self.warnings(u) {
                v.push((i + 1, w.text));
            }
        }
        v
    }

    pub fn print_tab(&mut self, ctx: &egui::Context, root: &mut egui::Ui) {
        self.poll_job();
        self.load_printers();
        self.ensure_layout();
        egui::Panel::right("magnets_print_panel")
            .resizable(false)
            .exact_size(380.0)
            .frame(egui::Frame::new().fill(theme::panel()).inner_margin(egui::Margin { left: 14, right: 12, top: 8, bottom: 4 }))
            .show(root, |ui| egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                ui.set_max_width(ui.available_width());
                self.print_panel(ui)
            }));
        egui::CentralPanel::default().frame(egui::Frame::new().fill(theme::bg()).inner_margin(8.0)).show(root, |ui| self.sheet_view(ctx, ui));
        self.print_dialogs(ctx);
        if !ctx.egui_wants_keyboard_input() && ctx.input(|i| i.key_pressed(egui::Key::P) && !i.modifiers.command) {
            self.try_print_current();
        }
        if self.layout.job.is_some() {
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
        }
    }

    pub fn try_print_current(&mut self) {
        if self.layout.confirm.is_none() {
            self.layout.confirm = Some(Confirm::Print);
        }
    }

    fn run_confirmed(&mut self, c: Confirm) {
        match c {
            Confirm::Export => self.start_export(),
            Confirm::Print => {
                let sheets = if self.layout.sheet_text.trim().is_empty() { Vec::new() } else { self.sheets_wanted() };
                let uids: Vec<u64> = self.project.magnets.iter().map(|m| m.uid).collect();
                let copies = self.prefs.copies;
                self.start_print(uids, sheets, copies, false);
            }
        }
    }

    fn ask(&mut self, c: Confirm) {
        if self.open_warnings().is_empty() && self.layout.issues.is_empty() {
            self.run_confirmed(c);
        } else {
            self.layout.confirm = Some(c);
        }
    }

    fn print_dialogs(&mut self, ctx: &egui::Context) {
        if let Some(c) = self.layout.confirm {
            let warns = self.open_warnings();
            let issues = self.layout.issues.len();
            let mut go = None;
            egui::Modal::new(egui::Id::unique("magnets_confirm")).show(ctx, |ui| {
                ui.set_width(420.0);
                ui.label(RichText::new("Check before you go on").size(16.0).strong());
                ui.add_space(4.0);
                if warns.is_empty() && issues == 0 {
                    widgets::dim_text(ui, "No problems found.");
                }
                egui::ScrollArea::vertical().max_height(220.0).show(ui, |ui| {
                    if issues > 0 {
                        ui.label(format!("{issues} problems with the sheet layout (overlaps or outside the paper)"));
                    }
                    for (n, t) in warns.iter().take(40) {
                        ui.label(format!("Magnet {n}: {t}"));
                    }
                    if warns.len() > 40 {
                        widgets::dim_text(ui, format!("and {} more", warns.len() - 40));
                    }
                });
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui.add(egui::Button::new(RichText::new(if c == Confirm::Print { "Print anyway" } else { "Export anyway" }).color(Color32::WHITE)).fill(theme::ACCENT)).clicked() {
                        go = Some(true);
                    }
                    if ui.button("Go back and fix").clicked() {
                        go = Some(false);
                    }
                });
            });
            match go {
                Some(true) => {
                    self.layout.confirm = None;
                    self.run_confirmed(c);
                }
                Some(false) => self.layout.confirm = None,
                None => {}
            }
        }
        if self.layout.test.is_some() {
            let paper = self.opts().paper;
            let printer = self.prefs.printer.clone();
            let mut close = false;
            let mut save = false;
            let mut print = false;
            let t = self.layout.test.as_mut().unwrap();
            egui::Modal::new(egui::Id::unique("magnets_test")).show(ctx, |ui| {
                ui.set_width(400.0);
                ui.label(RichText::new("Printer test sheet").size(16.0).strong());
                ui.add_space(4.0);
                widgets::dim_text(ui, "1. Print the test sheet. 2. Measure the two 100 mm lines with a ruler.");
                widgets::dim_text(ui, "3. Enter what you measured. The offsets move the print (mm).");
                ui.add_space(6.0);
                if ui.button(format!("Print Test Sheet on {printer}")).clicked() {
                    print = true;
                }
                egui::Grid::new("test_grid").num_columns(2).spacing([10.0, 6.0]).show(ui, |ui| {
                    ui.label("Measured horizontal line (mm)");
                    ui.add(egui::DragValue::new(&mut t.mx).range(50.0..=150.0).speed(0.05).max_decimals(2));
                    ui.end_row();
                    ui.label("Measured vertical line (mm)");
                    ui.add(egui::DragValue::new(&mut t.my).range(50.0..=150.0).speed(0.05).max_decimals(2));
                    ui.end_row();
                    ui.label("Offset right (mm)");
                    ui.add(egui::DragValue::new(&mut t.ox).range(-10.0..=10.0).speed(0.05).max_decimals(2));
                    ui.end_row();
                    ui.label("Offset down (mm)");
                    ui.add(egui::DragValue::new(&mut t.oy).range(-10.0..=10.0).speed(0.05).max_decimals(2));
                    ui.end_row();
                });
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui.add(egui::Button::new(RichText::new("Save for this printer").color(Color32::WHITE)).fill(theme::ACCENT)).clicked() {
                        save = true;
                    }
                    if ui.button("Close").clicked() {
                        close = true;
                    }
                });
            });
            if print {
                let r = std::panic::catch_unwind(|| tp::print_test_sheet(&printer, &paper)).unwrap_or_else(|_| Err("printing engine error".into()));
                self.status = match r {
                    Ok(()) => "Test sheet sent to the printer".into(),
                    Err(e) => format!("Test sheet failed: {e}"),
                };
            }
            if save {
                if let Some(t) = &self.layout.test {
                    self.prefs.calibration.insert(printer, [t.ox, t.oy, t.mx / 100.0, t.my / 100.0]);
                    self.prefs.save(&self.data);
                    self.status = "Saved the printer calibration".into();
                }
                close = true;
            }
            if close {
                self.layout.test = None;
            }
        }
    }

    // ------------------------------------------------------------ panel

    fn print_panel(&mut self, ui: &mut egui::Ui) {
        ui.set_max_width(300.0);
        ui.add_space(4.0);
        if let Some(job) = &self.layout.job {
            let (d, t) = (job.done.load(Ordering::Relaxed), job.total.load(Ordering::Relaxed));
            ui.label(RichText::new(&job.what).strong());
            ui.add(egui::ProgressBar::new(d as f32 / t as f32).text(format!("{d} of {t}")));
            if ui.button("Cancel").clicked() {
                job.cancel.store(true, Ordering::Relaxed);
            }
            ui.add_space(6.0);
        }
        if widgets::section_with(ui, "Sheets", true, |_| {}) {
            self.sheet_options(ui);
        }
        if widgets::section_with(ui, "Export", true, |_| {}) {
            self.export_options(ui);
        }
        if widgets::section_with(ui, "Print", true, |_| {}) {
            self.print_options(ui);
        }
    }

    fn sheet_options(&mut self, ui: &mut egui::Ui) {
        let mut c = self.project.layout.clone();
        let presets = tp::Paper::presets();
        ui.horizontal(|ui| {
            egui::ComboBox::from_id_salt("mag_paper").width(110.0).selected_text(c.paper.clone()).show_ui(ui, |ui| {
                for p in &presets {
                    ui.selectable_value(&mut c.paper, p.name.clone(), &p.name);
                }
            });
            ui.selectable_value(&mut c.landscape, false, "Portrait");
            ui.selectable_value(&mut c.landscape, true, "Landscape");
        });
        egui::Grid::new("mag_margins").num_columns(4).spacing([8.0, 4.0]).show(ui, |ui| {
            for (i, l) in ["Top", "Right", "Bottom", "Left"].into_iter().enumerate() {
                ui.label(l);
                ui.add(egui::DragValue::new(&mut c.margins[i]).range(0.0..=50.0).speed(0.1).max_decimals(1).suffix(" mm"));
                if i % 2 == 1 {
                    ui.end_row();
                }
            }
            ui.label("Spacing");
            ui.add(egui::DragValue::new(&mut c.spacing).range(0.0..=30.0).speed(0.1).max_decimals(1).suffix(" mm"));
            ui.label("Bleed");
            let mut b = self.project.settings.bleed;
            if ui.add(egui::DragValue::new(&mut b).range(0.0..=10.0).speed(0.1).max_decimals(1).suffix(" mm")).changed() {
                self.project.settings.bleed = b;
                self.touch_all();
                self.changed("Change bleed");
            }
            ui.end_row();
        });
        ui.horizontal_wrapped(|ui| {
            ui.label("Grid");
            for (label, g) in [("Auto", (0, 0)), ("2×4", (4, 2)), ("3×3", (3, 3)), ("4×4", (4, 4))] {
                if ui.add(egui::Button::selectable(c.grid == g, label)).clicked() {
                    c.grid = g;
                }
            }
        });
        ui.horizontal(|ui| {
            ui.label("Custom");
            let (mut r, mut k) = c.grid;
            let a = ui.add(egui::DragValue::new(&mut r).range(0..=30).suffix(" rows"));
            let b = ui.add(egui::DragValue::new(&mut k).range(0..=30).suffix(" cols"));
            if a.changed() || b.changed() {
                c.grid = (r, k);
            }
        });
        ui.checkbox(&mut c.allow_rotate, "Allow turning magnets 90°");
        ui.checkbox(&mut c.center, "Centre on the paper");
        ui.checkbox(&mut c.crop_marks, "Crop marks");
        ui.checkbox(&mut c.cut_lines, "Cut lines");
        ui.checkbox(&mut c.numbering, "Numbers in the margin");
        if c != self.project.layout {
            self.project.layout = c;
            self.changed("Change sheet layout");
        }
        ui.add_space(4.0);
        let sheets = self.layout.layout.sheets.len();
        let copies: usize = self.layout.layout.sheets.iter().map(|s| s.placements.len()).sum();
        let util = if self.layout.utilisation.is_empty() { 0.0 } else { self.layout.utilisation.iter().sum::<f32>() / self.layout.utilisation.len() as f32 };
        ui.add(egui::Label::new(format!("{copies} magnets on {sheets} sheet{}, {:.0}% of the paper used", if sheets == 1 { "" } else { "s" }, util * 100.0)).wrap());
        if self.layout.capacity.0 > 0 {
            ui.add(egui::Label::new(RichText::new(format!("{} of the first size fit on one sheet{}", self.layout.capacity.0, if self.layout.capacity.1 { " (turned)" } else { "" })).color(theme::text_dim()).size(11.0)).wrap());
        }
        for u in self.layout.too_big.clone() {
            if let Some(i) = self.project.index(u) {
                ui.colored_label(theme::RED, format!("Magnet {} does not fit on the paper", i + 1));
            }
        }
        for issue in self.layout.issues.iter().take(6) {
            let t = match issue {
                tp::Issue::Overlap { sheet, .. } => format!("Sheet {}: magnets overlap", sheet + 1),
                tp::Issue::OutsidePrintable { sheet, .. } => format!("Sheet {}: a magnet is outside the printable area", sheet + 1),
                tp::Issue::TooClose { sheet, .. } => format!("Sheet {}: magnets closer than the spacing", sheet + 1),
                tp::Issue::TooBig { .. } => "A magnet does not fit on the paper".into(),
            };
            ui.colored_label(Color32::from_rgb(220, 150, 20), t);
        }
        ui.horizontal_wrapped(|ui| {
            if ui.button("Auto Layout").on_hover_text("Lay everything out again, forgetting hand placements").clicked() {
                self.layout.layout = Default::default();
                self.layout.sig = 0;
            }
            let has = self.layout.sel.is_some();
            if ui.add_enabled(has, egui::Button::new("To Previous Sheet")).clicked() {
                self.move_sel_sheet(-1);
            }
            if ui.add_enabled(has, egui::Button::new("To Next Sheet")).clicked() {
                self.move_sel_sheet(1);
            }
        });
        ui.add(egui::Label::new(RichText::new("Drag a magnet on the preview to place it by hand.").color(theme::text_dim()).size(11.0)).wrap());
        // Saved layout presets.
        ui.horizontal(|ui| {
            ui.menu_button("Presets ▾", |ui| {
                if ui.button("8 per A4 (7.4 × 10.5 cm, borderless)").on_hover_text("Edge-to-edge 2 × 4 on A4. Turn on borderless printing in the printer's settings.").clicked() {
                    self.project.layout = super::project::LayoutCfg::eight_per_a4();
                    let s = &mut self.project.settings;
                    (s.w, s.h, s.bleed) = (74.0, 105.0, 0.0);
                    self.touch_all();
                    self.changed("Apply 8 per A4");
                    ui.close();
                }
                ui.separator();
                for (n, cfg) in self.prefs.print_presets.clone() {
                    if ui.button(&n).clicked() {
                        self.project.layout = cfg;
                        self.changed("Apply layout preset");
                        ui.close();
                    }
                }
                ui.separator();
                ui.add(egui::TextEdit::singleline(&mut self.layout.preset_name).hint_text("Name").desired_width(110.0));
                if ui.button("Save current").clicked() && !self.layout.preset_name.trim().is_empty() {
                    let n = self.layout.preset_name.trim().to_string();
                    self.prefs.print_presets.retain(|p| p.0 != n);
                    self.prefs.print_presets.push((n, self.project.layout.clone()));
                    self.prefs.save(&self.data);
                    ui.close();
                }
            });
        });
    }

    fn move_sel_sheet(&mut self, d: isize) {
        let Some((s, i)) = self.layout.sel else { return };
        let to = s as isize + d;
        if to < 0 {
            return;
        }
        let to = to as usize;
        if i >= self.layout.layout.sheets[s].placements.len() {
            return;
        }
        let mut p = self.layout.layout.sheets[s].placements.remove(i);
        p.locked = true;
        while self.layout.layout.sheets.len() <= to {
            self.layout.layout.sheets.push(tp::Sheet::default());
        }
        self.layout.layout.sheets[to].placements.push(p);
        let n = self.layout.layout.sheets[to].placements.len() - 1;
        self.layout.sel = Some((to, n));
        self.layout.sheet = to;
        self.revalidate();
    }

    fn export_options(&mut self, ui: &mut egui::Ui) {
        let cur = ExportKind::ALL.iter().find(|k| k.0 == self.layout.export_kind).map(|k| k.1).unwrap_or("");
        egui::ComboBox::from_id_salt("mag_export_kind").width(230.0).selected_text(cur).show_ui(ui, |ui| {
            for (k, l) in ExportKind::ALL {
                ui.selectable_value(&mut self.layout.export_kind, k, l);
            }
        });
        if matches!(self.layout.export_kind, ExportKind::MagnetJpeg | ExportKind::MagnetPng) {
            ui.checkbox(&mut self.layout.export_bleed, "Include the bleed");
        }
        ui.horizontal(|ui| {
            ui.label("DPI");
            let mut d = self.project.settings.dpi;
            if ui.add(egui::DragValue::new(&mut d).range(72.0..=1200.0).max_decimals(0)).changed() {
                self.project.settings.dpi = d;
                self.touch_all();
                self.changed("Change DPI");
            }
        });
        let base = if self.prefs.export_dir.is_empty() { default_export_dir() } else { PathBuf::from(&self.prefs.export_dir) };
        ui.horizontal(|ui| {
            if ui.button("Folder…").clicked() {
                if let Some(f) = rfd::FileDialog::new().set_directory(&base).pick_folder() {
                    self.prefs.export_dir = f.to_string_lossy().into_owned();
                    self.prefs.save(&self.data);
                }
            }
            ui.add(egui::Label::new(RichText::new(format!("{}/{}/{}", base.display(), sanitize(&self.project.name), self.project.date)).color(theme::text_dim()).size(11.0)).truncate());
        });
        let busy = self.layout.job.is_some();
        if ui.add_enabled(!busy && !self.project.magnets.is_empty(), egui::Button::new(RichText::new("Export").color(Color32::WHITE)).fill(theme::ACCENT)).clicked() {
            self.ask(Confirm::Export);
        }
        if !self.prefs.exports.is_empty() {
            widgets::dim_text(ui, "Recent exports");
            for e in self.prefs.exports.clone().iter().take(4) {
                ui.horizontal(|ui| {
                    ui.add(egui::Label::new(RichText::new(format!("{} {}", e.when, e.what)).color(theme::text_dim()).size(11.0)).truncate());
                    if ui.small_button("Open").clicked() {
                        let _ = std::process::Command::new("explorer").arg(&e.folder).spawn();
                    }
                });
            }
        }
    }

    fn print_options(&mut self, ui: &mut egui::Ui) {
        let names: Vec<String> = self.layout.printers.as_ref().map(|p| p.iter().map(|x| x.name.clone()).collect()).unwrap_or_default();
        if self.layout.printers.is_none() {
            widgets::dim_text(ui, "Looking for printers…");
        } else if names.is_empty() {
            widgets::dim_text(ui, "No printers found");
        }
        egui::ComboBox::from_id_salt("mag_printer").width(250.0).selected_text(self.prefs.printer.clone()).show_ui(ui, |ui| {
            for n in &names {
                ui.selectable_value(&mut self.prefs.printer, n.clone(), n);
            }
        });
        ui.horizontal(|ui| {
            ui.label("Copies");
            ui.add(egui::DragValue::new(&mut self.prefs.copies).range(1..=99));
            ui.label("Sheets");
            ui.add(egui::TextEdit::singleline(&mut self.layout.sheet_text).hint_text("all, or 1,3-4").desired_width(80.0));
        });
        let mut cal = self.prefs.calibration.get(&self.prefs.printer).copied().unwrap_or([0.0, 0.0, 1.0, 1.0]);
        let before = cal;
        ui.horizontal(|ui| {
            ui.label("Offset");
            ui.add(egui::DragValue::new(&mut cal[0]).range(-10.0..=10.0).speed(0.05).max_decimals(2).suffix(" mm"));
            ui.add(egui::DragValue::new(&mut cal[1]).range(-10.0..=10.0).speed(0.05).max_decimals(2).suffix(" mm"));
        });
        ui.horizontal(|ui| {
            ui.label("Scale");
            ui.add(egui::DragValue::new(&mut cal[2]).range(0.9..=1.1).speed(0.0005).max_decimals(4));
            ui.add(egui::DragValue::new(&mut cal[3]).range(0.9..=1.1).speed(0.0005).max_decimals(4));
        });
        if cal != before {
            self.prefs.calibration.insert(self.prefs.printer.clone(), cal);
            self.prefs.save(&self.data);
        }
        ui.horizontal(|ui| {
            if ui.button("Print Test Sheet…").on_hover_text("Prints rulers; you measure them to correct size and position").clicked() {
                self.layout.test = Some(TestState { mx: 100.0 * cal[2], my: 100.0 * cal[3], ox: cal[0], oy: cal[1] });
            }
        });
        if self.project.layout.margins.iter().all(|m| *m < 0.5) {
            ui.add(egui::Label::new(RichText::new("Edge to edge: turn on Borderless in the printer's own settings (Windows Settings > Printers > Printing preferences). On Epson, set the borderless Expansion to Min, then print the test sheet to check the size.").color(theme::text_dim()).size(11.0)).wrap());
        }
        let busy = self.layout.job.is_some();
        if ui.add_enabled(!busy && !self.layout.layout.sheets.is_empty(), egui::Button::new(RichText::new("Print").color(Color32::WHITE)).fill(theme::ACCENT)).on_hover_text("P").clicked() {
            self.ask(Confirm::Print);
        }
        if !self.prefs.history.is_empty() {
            ui.add_space(4.0);
            widgets::dim_text(ui, "Print history");
            let hist = self.prefs.history.clone();
            for h in hist.iter().take(5) {
                ui.horizontal(|ui| {
                    let sheets = if h.sheets.is_empty() { "all sheets".to_string() } else { format!("{} sheets", h.sheets.len()) };
                    ui.add(egui::Label::new(RichText::new(format!("{} {} ×{}{}", h.when, sheets, h.copies, if h.ok { "" } else { " (failed)" })).color(theme::text_dim()).size(11.0)).truncate());
                    if ui.add_enabled(!busy, egui::Button::new("Reprint").small()).clicked() {
                        self.prefs.printer = h.printer.clone();
                        let uids: Vec<u64> = self.project.magnets.iter().map(|m| m.uid).collect();
                        self.start_print(uids, h.sheets.clone(), h.copies, false);
                    }
                });
            }
        }
    }

    // ------------------------------------------------------------ preview

    fn sheet_view(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        let n = self.layout.layout.sheets.len();
        ui.horizontal(|ui| {
            if ui.add_enabled(self.layout.sheet > 0, egui::Button::new("◀")).clicked() {
                self.layout.sheet -= 1;
                self.layout.sel = None;
            }
            ui.label(format!("Sheet {} of {}", self.layout.sheet + 1, n.max(1)));
            if ui.add_enabled(self.layout.sheet + 1 < n, egui::Button::new("▶")).clicked() {
                self.layout.sheet += 1;
                self.layout.sel = None;
            }
            widgets::vline(ui);
            if ui.add(egui::Button::selectable(self.layout.zoom == 0.0, "Fit")).clicked() {
                self.layout.zoom = 0.0;
            }
            if ui.add(egui::Button::selectable(self.layout.zoom > 0.0, "Actual size")).on_hover_text("1 mm on screen is 1 mm on the paper (as far as the screen is accurate)").clicked() {
                self.layout.zoom = 96.0 / 25.4;
            }
            if let Some(u) = self.layout.utilisation.get(self.layout.sheet) {
                widgets::dim_text(ui, format!("{:.0}% used", u * 100.0));
            }
        });
        let area = ui.available_rect_before_wrap();
        let o = self.opts();
        let paper = o.paper.oriented();
        let k = if self.layout.zoom > 0.0 { self.layout.zoom } else { ((area.width() - 24.0) / paper.w).min((area.height() - 24.0) / paper.h).max(0.2) };
        let size = vec2(paper.w * k, paper.h * k);
        let scroll = if self.layout.zoom > 0.0 { egui::scroll_area::ScrollBarVisibility::AlwaysVisible } else { egui::scroll_area::ScrollBarVisibility::AlwaysHidden };
        egui::ScrollArea::both().id_salt("sheet_scroll").scroll_bar_visibility(scroll).auto_shrink([false, false]).show(ui, |ui| {
            let (outer, _) = ui.allocate_exact_size(size.max(area.size() - vec2(24.0, 40.0)), Sense::hover());
            let page = Rect::from_center_size(outer.center(), size);
            let p = ui.painter();
            p.rect_filled(page.translate(vec2(2.0, 3.0)), 2.0, Color32::from_black_alpha(70));
            p.rect_filled(page, 1.0, Color32::WHITE);
            let m = o.paper.margins;
            let usable = Rect::from_min_max(page.min + vec2(m[3], m[0]) * k, page.max - vec2(m[1], m[2]) * k);
            p.add(egui::Shape::dashed_line(&[usable.left_top(), usable.right_top(), usable.right_bottom(), usable.left_bottom(), usable.left_top()], Stroke::new(1.0, Color32::from_gray(200)), 4.0, 4.0));
            let Some(sheet) = self.layout.layout.sheets.get(self.layout.sheet).cloned() else {
                p.text(page.center(), egui::Align2::CENTER_CENTER, "Nothing to print yet", FontId::proportional(16.0), Color32::GRAY);
                return;
            };
            let bad: std::collections::HashSet<usize> = self
                .layout
                .issues
                .iter()
                .flat_map(|i| match i {
                    tp::Issue::Overlap { sheet: s, a, b } | tp::Issue::TooClose { sheet: s, a, b } if *s == self.layout.sheet => vec![*a, *b],
                    tp::Issue::OutsidePrintable { sheet: s, index } if *s == self.layout.sheet => vec![*index],
                    _ => vec![],
                })
                .collect();
            let ppp = ctx.pixels_per_point();
            let mut moved: Option<(usize, egui::Vec2)> = None;
            let mut clicked = None;
            for (i, pl) in sheet.placements.iter().enumerate() {
                let r = Rect::from_min_size(page.min + vec2(pl.x, pl.y) * k, vec2(pl.w, pl.h) * k);
                let bl = o.bleed * k;
                p.rect_stroke(r.expand(bl), 0.0, Stroke::new(1.0, Color32::from_rgb(235, 180, 180)), egui::StrokeKind::Middle);
                let wpx = ((if pl.rotated { r.height() } else { r.width() }) * ppp) as u32;
                let tex = self.preview(pl.item, wpx.max(48), Prio::Grid).map(|t| t.hs[0].id());
                let p = ui.painter();
                match tex {
                    Some(t) => draw_tex(p, t, r, pl.rotated),
                    None => {
                        p.rect_filled(r, 0.0, Color32::from_gray(225));
                    }
                }
                if o.cut_lines {
                    p.rect_stroke(r, 0.0, Stroke::new(0.7, Color32::from_rgb(220, 40, 40)), egui::StrokeKind::Middle);
                }
                if o.crop_marks {
                    let l = (3.0 * k).min(14.0);
                    for (c, dx, dy) in [(r.left_top(), -1.0, -1.0), (r.right_top(), 1.0, -1.0), (r.left_bottom(), -1.0, 1.0), (r.right_bottom(), 1.0, 1.0)] {
                        p.line_segment([c + vec2(dx * 2.0, 0.0), c + vec2(dx * (2.0 + l), 0.0)], Stroke::new(0.8, Color32::BLACK));
                        p.line_segment([c + vec2(0.0, dy * 2.0), c + vec2(0.0, dy * (2.0 + l))], Stroke::new(0.8, Color32::BLACK));
                    }
                }
                let selected = self.layout.sel == Some((self.layout.sheet, i));
                if selected || bad.contains(&i) {
                    p.rect_stroke(r, 0.0, Stroke::new(2.0, if bad.contains(&i) { theme::RED } else { theme::ACCENT }), egui::StrokeKind::Middle);
                }
                if pl.locked {
                    p.circle_filled(r.right_top() + vec2(-6.0, 6.0), 3.5, theme::ACCENT);
                }
                let resp = ui.interact(r, ui.scope_id().with(("magnet_placement", self.layout.sheet, i)), Sense::click_and_drag());
                if resp.dragged() {
                    moved = Some((i, resp.drag_delta()));
                }
                if resp.clicked() || resp.drag_started() {
                    clicked = Some(i);
                }
                resp.on_hover_text(format!("{} (copy {})", self.project.get(pl.item).map(|m| m.name.clone()).unwrap_or_default(), pl.copy + 1));
            }
            if let Some(i) = clicked {
                self.layout.sel = Some((self.layout.sheet, i));
            }
            if let Some((i, d)) = moved {
                let s = self.layout.sheet;
                if let Some(pl) = self.layout.layout.sheets[s].placements.get_mut(i) {
                    pl.x = (pl.x + d.x / k).clamp(0.0, paper.w - pl.w);
                    pl.y = (pl.y + d.y / k).clamp(0.0, paper.h - pl.h);
                    pl.locked = true;
                }
                self.revalidate();
            }
        });
    }
}

fn draw_tex(p: &egui::Painter, tex: egui::TextureId, r: Rect, rotated: bool) {
    if !rotated {
        p.image(tex, r, super::super::UV, Color32::WHITE);
        return;
    }
    // Turned 90° clockwise: the picture's top-left corner lands at the top-right.
    let mut mesh = egui::Mesh::with_texture(tex);
    let c = Color32::WHITE;
    for (pos, uv) in [(r.left_top(), pos2(0.0, 1.0)), (r.right_top(), pos2(0.0, 0.0)), (r.right_bottom(), pos2(1.0, 0.0)), (r.left_bottom(), pos2(1.0, 1.0))] {
        mesh.vertices.push(egui::epaint::Vertex { pos, uv, color: c });
    }
    mesh.indices.extend_from_slice(&[0, 1, 2, 0, 2, 3]);
    p.add(egui::Shape::mesh(mesh));
}

pub fn sanitize(s: &str) -> String {
    let t: String = s.chars().map(|c| if c.is_alphanumeric() || " -_().".contains(c) { c } else { '_' }).collect();
    let t = t.trim().to_string();
    if t.is_empty() { "Magnets".into() } else { t }
}

pub fn default_export_dir() -> PathBuf {
    dirs::document_dir().or_else(dirs::home_dir).unwrap_or_else(|| PathBuf::from(".")).join("TSEVA Magnets")
}
