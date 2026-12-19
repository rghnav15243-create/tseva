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
use super::project::{tile_cell, usable_mm, ExportEntry, HistoryEntry, PageMode, PhotoKey, ShapeKind};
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
    /// The magnet picked in the filmstrip: its copies are highlighted on the sheet.
    pub sel_item: Option<u64>,
    /// Unprintable margins per printer + paper, read from the driver on a worker thread.
    printable: HashMap<String, Option<[f32; 4]>>,
    printable_rx: Option<(String, Receiver<Option<[f32; 4]>>)>,
    /// The magnet size from before Tile or 1×1 took over.
    saved_size: Option<(f32, f32, bool)>,
    last_tile: (u32, u32),
    pub pending_backs: Option<PendingBacks>,
    back_prompt: bool,
    pub proof_on: bool,
    proof_tex: Option<(u64, egui::TextureHandle)>,
    proof_rx: Option<(u64, Receiver<image::RgbImage>)>,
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
            sel_item: None,
            printable: HashMap::new(),
            printable_rx: None,
            saved_size: None,
            last_tile: (4, 2),
            pending_backs: None,
            back_prompt: false,
            proof_on: false,
            proof_tex: None,
            proof_rx: None,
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

/// Ids above the magnets' own: a back-side sheet entry, and one piece of a puzzle.
const BACK: u64 = 1 << 63;
const PUZZLE: u64 = 1 << 62;

fn puzzle_id(uid: u64, piece: usize) -> u64 {
    PUZZLE | ((piece as u64) << 32) | uid
}

/// The magnet an item id belongs to, and the puzzle piece when it is one.
fn split_id(id: u64) -> (u64, Option<usize>) {
    let id = id & !BACK;
    if id & PUZZLE != 0 {
        (id & 0xFFFF_FFFF, Some(((id >> 32) & 0x3FFF_FFFF) as usize))
    } else {
        (id, None)
    }
}

static MASKS: std::sync::LazyLock<Mutex<HashMap<String, Option<tp::MaskShape>>>> = std::sync::LazyLock::new(Default::default);

fn mask_of(path: &str) -> Option<tp::MaskShape> {
    if path.is_empty() {
        return None;
    }
    MASKS.lock().unwrap_or_else(|e| e.into_inner()).entry(path.to_string()).or_insert_with(|| tp::load_mask(std::path::Path::new(path)).ok()).clone()
}

/// Back sheets waiting for the stack to be turned over (printers that cannot print both sides).
pub struct PendingBacks {
    layout: tp::Layout,
    copies: u32,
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
    /// Captions printed under the cells (file name or guest number).
    labels: HashMap<u64, String>,
    /// Puzzle pieces: (row, column, rows, columns).
    pieces: HashMap<u64, (u32, u32, u32, u32)>,
    /// Convert to this printer profile (print and export), or only show through it (soft proof).
    icc: Option<PathBuf>,
    proof: bool,
    piece_lock: Mutex<()>,
}

impl tp::ArtSource for MagnetArt {
    fn label(&self, item: u64) -> Option<String> {
        self.labels.get(&item).cloned()
    }

    fn art(&self, item: u64, w_px: u32, h_px: u32) -> Option<image::RgbImage> {
        if self.cancel.load(Ordering::Relaxed) {
            return None;
        }
        let mut img = match self.pieces.get(&item) {
            Some(&(r, c, rows, cols)) => {
                let _g = self.piece_lock.lock().unwrap_or_else(|e| e.into_inner());
                let full = self.base_art(item, w_px * cols, h_px * rows)?;
                image::imageops::crop_imm(&*full, c * w_px, r * h_px, w_px, h_px).to_image()
            }
            None => (*self.base_art(item, w_px, h_px)?).clone(),
        };
        if let (Some(n), Some((spec, _))) = (self.nums.get(&item), self.items.get(&item)) {
            if spec.with_bleed {
                let k = w_px as f32 / (spec.size.0 + 2.0 * spec.bleed).max(1.0);
                super::render::stamp_number(&mut img, *n, spec.bleed * k * self.bleed_px_per_mm);
            }
        }
        if let Some(p) = &self.icc {
            let _ = if self.proof { super::color::soft_proof(&mut img, p) } else { super::color::to_profile(&mut img, p) };
        }
        Some(img)
    }
}

impl MagnetArt {
    /// The rendered magnet (cached) at this size, before numbers and colour conversion.
    fn base_art(&self, item: u64, w_px: u32, h_px: u32) -> Option<Arc<image::RgbImage>> {
        let kid = if self.pieces.contains_key(&item) { item & !(0x3FFF_FFFFu64 << 32) } else { item };
        let key = (kid, w_px, h_px);
        if let Some(a) = self.cache.lock().unwrap_or_else(|e| e.into_inner()).get(&key) {
            return Some(a.clone());
        }
        let (spec, photo) = self.items.get(&item)?;
        self.gate.enter();
        let r = engine::render_full(spec, photo.as_ref(), w_px, h_px);
        self.gate.leave();
        let img = Arc::new(r.ok().unwrap_or_else(|| image::RgbImage::from_pixel(w_px, h_px, image::Rgb([235, 235, 235]))));
        let mut c = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        if c.len() > 24 {
            c.clear();
        }
        c.insert(key, img.clone());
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
        if c.paper == "Custom" || c.paper == "Roll" {
            // Width x height as typed; a roll that is cut shorter than it is wide lies down.
            let (w, h) = (c.custom_w.clamp(20.0, 2000.0), c.custom_h.clamp(20.0, 5000.0));
            paper = tp::Paper { name: c.paper.clone(), size: tp::SizeMm { w: w.min(h), h: w.max(h) }, landscape: w > h, margins: c.margins };
        } else {
            paper.landscape = c.landscape;
        }
        paper.margins = c.margins;
        let puzzle = c.mode == PageMode::Puzzle;
        let s = &self.project.settings;
        let shape = match s.shape {
            ShapeKind::Ellipse => tp::Shape::Ellipse,
            ShapeKind::Mask => mask_of(&s.mask_path).map(tp::Shape::Mask).unwrap_or_default(),
            ShapeKind::Rect if s.radius > 0.0 => tp::Shape::Rounded(s.radius),
            ShapeKind::Rect => tp::Shape::Rect,
        };
        tp::LayoutOptions {
            paper,
            spacing: if puzzle { 0.0 } else { c.spacing },
            bleed: if puzzle { 0.0 } else { s.bleed },
            allow_rotate: c.allow_rotate && !matches!(shape, tp::Shape::Mask(_)),
            shape,
            reg_ticks: c.reg_ticks,
            grid: (c.grid != (0, 0)).then_some(c.grid),
            center: c.center,
            crop_marks: c.crop_marks,
            cut_lines: c.cut_lines,
            numbering: c.numbering,
        }
    }

    pub fn items_of(&self, uids: &[u64]) -> Vec<tp::Item> {
        if self.project.layout.mode == PageMode::Puzzle {
            let Some(base) = self.puzzle_base() else { return Vec::new() };
            let c = &self.project.layout;
            let p = self.opts().paper.oriented();
            let (cw, ch) = tile_cell(usable_mm(p.w, p.h, c.margins), c.grid.0, c.grid.1, 0.0);
            return (0..(c.grid.0 * c.grid.1) as usize).map(|k| tp::Item { id: puzzle_id(base, k), size: tp::SizeMm { w: cw, h: ch }, quantity: 1 }).collect();
        }
        uids.iter()
            .filter_map(|u| self.project.get(*u))
            .filter(|m| m.qty > 0)
            .map(|m| {
                let (w, h) = self.project.settings_of(m).size();
                tp::Item { id: m.uid, size: tp::SizeMm { w, h }, quantity: self.layout.qty_override.get(&m.uid).copied().unwrap_or(m.qty) }
            })
            .collect()
    }

    /// The magnet that is cut into pieces in Puzzle mode.
    fn puzzle_base(&self) -> Option<u64> {
        let u = self.project.layout.puzzle_uid;
        if self.project.get(u).is_some() { Some(u) } else { self.project.magnets.first().map(|m| m.uid) }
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
        if self.project.layout.mode == PageMode::Puzzle {
            // Piece k goes to the k-th cell, left to right, top to bottom.
            for sh in &mut l.sheets {
                let mut slots: Vec<(f32, f32)> = sh.placements.iter().map(|p| (p.x, p.y)).collect();
                slots.sort_by(|a, b| (a.1 + 0.01).partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal).then(a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal)));
                let mut order: Vec<usize> = (0..sh.placements.len()).collect();
                order.sort_by_key(|i| split_id(sh.placements[*i].item).1.unwrap_or(0));
                for (slot, i) in order.into_iter().enumerate() {
                    (sh.placements[i].x, sh.placements[i].y) = slots[slot];
                }
            }
        }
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
            if self.layout.pending_backs.is_some() {
                if ok {
                    self.layout.back_prompt = true;
                } else {
                    self.layout.pending_backs = None;
                }
            }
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
        let mut pieces = HashMap::new();
        let (rows, cols) = self.project.layout.grid;
        let back_frame = self.project.layout.back_frame.and_then(|f| self.lib.get(f));
        for u in uids {
            let (base, piece) = split_id(*u);
            let (Some(mut spec), Some(m)) = (self.spec(base, with_bleed, Part::All), self.project.get(base)) else { continue };
            if piece.is_some() {
                spec.bleed = 0.0;
            }
            if u & BACK != 0 {
                spec.layers = back_frame.map(|f| super::render::scale_frame(f, spec.size)).unwrap_or_default();
                spec.crop = Default::default();
                items.insert(*u, (spec, None));
                continue;
            }
            items.insert(*u, (spec, Some(m.photo_key())));
            if let Some(k) = piece {
                pieces.insert(*u, ((k as u32) / cols.max(1), (k as u32) % cols.max(1), rows.max(1), cols.max(1)));
            }
        }
        let nums = if self.project.ev.on && with_bleed { uids.iter().filter(|u| *u & (BACK | PUZZLE) == 0).filter_map(|u| self.project.get(*u)).filter(|m| m.num > 0).map(|m| (m.uid, m.num)).collect() } else { HashMap::new() };
        let labels = if with_bleed && self.project.layout.filename { uids.iter().filter(|u| *u & BACK == 0).map(|u| (*u, self.label_of(split_id(*u).0))).collect() } else { HashMap::new() };
        MagnetArt { items, cache: Default::default(), gate: Gate { n: Mutex::new(2), cv: Condvar::new() }, cancel, nums, bleed_px_per_mm: 1.0, labels, pieces, icc: None, proof: false, piece_lock: Mutex::new(()) }
    }

    /// The printer profile chosen for the current printer, if any.
    fn icc_path(&self) -> Option<PathBuf> {
        self.prefs.icc.get(&self.prefs.printer).filter(|p| !p.is_empty()).map(PathBuf::from)
    }

    fn calibration(&self) -> tp::Calibration {
        match self.prefs.calibration.get(&self.prefs.printer) {
            Some(c) => tp::Calibration { offset_x: c[0], offset_y: c[1], scale_x: c[2], scale_y: c[3], rotation_deg: self.prefs.calib_rot.get(&self.prefs.printer).copied().unwrap_or(0.0) },
            None => tp::Calibration { rotation_deg: self.prefs.calib_rot.get(&self.prefs.printer).copied().unwrap_or(0.0), ..Default::default() },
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
        let n = layout.sheets.len();
        let pages: Vec<usize> = if sheets.is_empty() { (0..n).collect() } else { sheets.iter().copied().filter(|s| *s < n).collect() };
        let (mut layout, mut job_sheets, mut job_copies, mut duplex) = (layout, sheets.clone(), copies.max(1), false);
        self.layout.pending_backs = None;
        if self.project.layout.back_on {
            let backs = tp::mirror_layout(&layout, &o);
            let backs = tp::Layout { sheets: backs.sheets.into_iter().map(|s| tp::Sheet { placements: s.placements.into_iter().map(|p| tp::Placement { item: p.item | BACK, ..p }).collect() }).collect() };
            if self.project.layout.duplex {
                let mut both = Vec::new();
                for _ in 0..job_copies {
                    for s in &pages {
                        both.push(layout.sheets[*s].clone());
                        both.push(backs.sheets[*s].clone());
                    }
                }
                layout = tp::Layout { sheets: both };
                (job_sheets, job_copies, duplex) = (Vec::new(), 1, true);
            } else {
                // Fronts now; after the stack is turned over the backs go last page first.
                self.layout.pending_backs = Some(PendingBacks { layout: tp::Layout { sheets: pages.iter().rev().map(|s| backs.sheets[*s].clone()).collect() }, copies: job_copies });
            }
        }
        self.layout.last_sheets = if job_sheets.is_empty() { layout.sheets.len() } else { job_sheets.len() };
        self.layout.qty_override.clear();
        self.layout.force_auto = false;
        self.spawn_print(layout, job_sheets, job_copies, duplex, mark, true);
    }

    /// Runs the print job on a worker thread.
    fn spawn_print(&mut self, layout: tp::Layout, sheets: Vec<usize>, copies: u32, duplex: bool, mark: Vec<u64>, record: bool) {
        let o = self.opts();
        let all: Vec<u64> = layout.sheets.iter().flat_map(|s| s.placements.iter().map(|p| p.item)).collect();
        let cancel = Arc::new(AtomicBool::new(false));
        let mut art = self.art_for(&all, true, cancel.clone());
        art.icc = self.icc_path();
        let cal = self.calibration();
        let printer = self.prefs.printer.clone();
        let doc = format!("{} magnets", self.project.name);
        let project = self.project.name.clone();
        let job = tp::PrintJob { printer: printer.clone(), copies: copies.max(1), sheets: sheets.clone(), calibration: cal, dpi: self.project.settings.dpi, document_name: doc, duplex };
        let (tx, rx) = channel();
        let (done, total) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(1)));
        let (d2, t2, ctx) = (done.clone(), total.clone(), self.ctx.clone());
        let marked = mark;
        std::thread::spawn(move || {
            let progress = |d: usize, t: usize| {
                d2.store(d, Ordering::Relaxed);
                t2.store(t.max(1), Ordering::Relaxed);
                ctx.request_repaint();
            };
            let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| tp::print(&layout, &o, &art, &job, &progress))).unwrap_or_else(|_| Err("The printing engine stopped unexpectedly".into()));
            let ok = res.is_ok();
            let n = if sheets.is_empty() { layout.sheets.len() } else { sheets.len() };
            let hist = record.then(|| HistoryEntry { when: super::project::now_stamp(), project, printer: job.printer.clone(), sheets, copies: job.copies, ok });
            let text = match res {
                Ok(()) => format!("Printed {n} sheet{} on {}", if n == 1 { "" } else { "s" }, job.printer),
                Err(e) => format!("Printing failed: {e}"),
            };
            let _ = tx.send(Msg::Done { ok, text, printed: if ok { marked } else { Vec::new() }, folder: None, history: hist, export: None });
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
        let mut art = self.art_for(&uids, with_bleed, cancel.clone());
        if !single {
            art.icc = self.icc_path();
        }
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
        self.poll_printable();
        self.sync_cell();
        self.update_proof(ctx);
        self.ensure_layout();
        egui::Panel::right("magnets_print_panel")
            .resizable(false)
            .exact_size(308.0)
            .frame(egui::Frame::new().fill(theme::panel()).inner_margin(egui::Margin { left: 12, right: 10, top: 8, bottom: 8 }))
            .show(root, |ui| self.print_panel(ui));
        egui::Panel::top("magnets_print_strip")
            .resizable(false)
            .exact_size(104.0)
            .frame(egui::Frame::new().fill(theme::panel()).inner_margin(egui::Margin { left: 10, right: 10, top: 6, bottom: 4 }))
            .show(root, |ui| self.print_strip(ui));
        egui::Panel::bottom("magnets_print_nav")
            .resizable(false)
            .exact_size(34.0)
            .frame(egui::Frame::new().fill(theme::bg()).inner_margin(egui::Margin { left: 8, right: 8, top: 4, bottom: 4 }))
            .show(root, |ui| self.page_nav(ui));
        egui::CentralPanel::default().frame(egui::Frame::new().fill(theme::bg()).inner_margin(8.0)).show(root, |ui| self.sheet_view(ctx, ui));
        self.print_dialogs(ctx);
        if !ctx.egui_wants_keyboard_input() {
            if ctx.input(|i| i.key_pressed(egui::Key::P) && !i.modifiers.command) {
                self.try_print_current();
            }
            let d = ctx.input(|i| i.key_pressed(egui::Key::PageDown) as isize - i.key_pressed(egui::Key::PageUp) as isize);
            if d != 0 {
                self.go_page(d);
            }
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
        if self.layout.back_prompt {
            let mut go = None;
            egui::Modal::new(egui::Id::unique("magnets_backs")).show(ctx, |ui| {
                ui.set_width(380.0);
                ui.label(RichText::new("Print the backs").size(16.0).strong());
                ui.add_space(4.0);
                ui.label("The fronts are printed. Turn the stack over (flip it on the long edge, keep the order) and put it back in the tray, then press Continue. The backs print last page first.");
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui.add(egui::Button::new(RichText::new("Continue").color(Color32::WHITE)).fill(theme::ACCENT)).clicked() {
                        go = Some(true);
                    }
                    if ui.button("Skip the backs").clicked() {
                        go = Some(false);
                    }
                });
            });
            match go {
                Some(true) => {
                    self.layout.back_prompt = false;
                    if let Some(p) = self.layout.pending_backs.take() {
                        self.spawn_print(p.layout, Vec::new(), p.copies, false, Vec::new(), false);
                    }
                }
                Some(false) => {
                    self.layout.back_prompt = false;
                    self.layout.pending_backs = None;
                }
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

    fn go_page(&mut self, d: isize) {
        let n = self.layout.layout.sheets.len().max(1) as isize;
        let to = (self.layout.sheet as isize + d).clamp(0, n - 1) as usize;
        if to != self.layout.sheet {
            self.layout.sheet = to;
            self.layout.sel = None;
        }
    }

    /// Key that stands for the printer, paper and orientation the printable area depends on.
    fn printable_key(&self) -> String {
        let o = self.opts();
        format!("{}|{}|{}|{}x{}", self.prefs.printer, o.paper.name, o.paper.landscape, o.paper.size.w, o.paper.size.h)
    }

    /// Unprintable margins of the chosen printer (top, right, bottom, left), once known.
    fn printable_margins(&self) -> Option<[f32; 4]> {
        self.layout.printable.get(&self.printable_key()).copied().flatten()
    }

    fn poll_printable(&mut self) {
        if let Some((k, rx)) = &self.layout.printable_rx {
            if let Ok(v) = rx.try_recv() {
                let k = k.clone();
                self.layout.printable.insert(k, v);
                self.layout.printable_rx = None;
            }
        }
        if self.layout.printable_rx.is_some() || self.layout.printers.is_none() || self.prefs.printer.is_empty() {
            return;
        }
        let key = self.printable_key();
        if self.layout.printable.contains_key(&key) {
            return;
        }
        let (printer, paper) = (self.prefs.printer.clone(), self.opts().paper);
        let (tx, rx) = channel();
        let ctx = self.ctx.clone();
        std::thread::spawn(move || {
            let v = std::panic::catch_unwind(|| tp::printable_area(&printer, &paper)).ok().flatten();
            let _ = tx.send(v);
            ctx.request_repaint();
        });
        self.layout.printable_rx = Some((key, rx));
    }

    /// In Tile and 1×1 the magnet size follows the cell, which comes from the paper.
    fn sync_cell(&mut self) {
        let c = &self.project.layout;
        if c.mode == PageMode::CellSize {
            return;
        }
        let p = self.opts().paper.oriented();
        let (rows, cols) = if c.mode == PageMode::One { (1, 1) } else { (c.grid.0.max(1), c.grid.1.max(1)) };
        let whole = matches!(c.mode, PageMode::One | PageMode::Puzzle);
        let (cw, ch) = if whole { usable_mm(p.w, p.h, c.margins) } else { tile_cell(usable_mm(p.w, p.h, c.margins), rows, cols, c.spacing) };
        let b = if c.mode == PageMode::Puzzle { 0.0 } else { 2.0 * self.project.settings.bleed };
        let (w, h) = ((cw - b).max(1.0), (ch - b).max(1.0));
        let s = &mut self.project.settings;
        if (s.w - w).abs() > 0.004 || (s.h - h).abs() > 0.004 || s.landscape != (w > h) {
            (s.w, s.h, s.landscape) = (w, h, w > h);
            self.touch_all();
            self.changed("Change cell size");
        }
    }

    fn set_mode(&mut self, m: PageMode) {
        let old = self.project.layout.mode;
        if old == m {
            return;
        }
        let s = &mut self.project.settings;
        if old == PageMode::CellSize {
            self.layout.saved_size = Some((s.w, s.h, s.landscape));
        }
        let c = &mut self.project.layout;
        c.mode = m;
        match m {
            PageMode::CellSize => {
                c.grid = (0, 0);
                if let Some((w, h, l)) = self.layout.saved_size.take() {
                    (s.w, s.h, s.landscape) = (w, h, l);
                }
                self.touch_all();
            }
            PageMode::Tile => c.grid = self.layout.last_tile,
            PageMode::One => c.grid = (1, 1),
            PageMode::Puzzle => {
                c.grid = (2, 2);
                c.puzzle_uid = self.layout.sel_item.or(self.cur).unwrap_or(c.puzzle_uid);
            }
        }
        self.changed("Change sheet mode");
    }

    /// 0 = Fill, 1 = Fit, 2 = Stretch, when all magnets agree.
    fn photo_mode(&self) -> Option<u8> {
        let f = |m: &super::project::Magnet| if m.crop.stretch { 2 } else if m.crop.fit { 1 } else { 0 };
        let first = self.project.magnets.first().map(f)?;
        self.project.magnets.iter().all(|m| f(m) == first).then_some(first)
    }

    fn set_photo_mode(&mut self, k: u8) {
        let uids: Vec<u64> = self.project.magnets.iter().map(|m| m.uid).collect();
        for u in uids {
            if let Some(m) = self.project.get_mut(u) {
                m.crop.fit = k == 1;
                m.crop.stretch = k == 2;
            }
            self.touch(u);
        }
        self.changed("Change how photos fill the cells");
    }

    // ------------------------------------------------------------ filmstrip

    fn print_strip(&mut self, ui: &mut egui::Ui) {
        const H: f32 = 74.0;
        if self.project.magnets.is_empty() {
            widgets::dim_text(ui, "No magnets in this project yet.");
            return;
        }
        let items: Vec<(u64, f32, u32, String)> = self.project.magnets.iter().map(|m| {
            let (w, h) = self.project.settings_of(m).size();
            (m.uid, (H * w / h.max(1.0)).clamp(44.0, 140.0), m.qty, m.name.clone())
        }).collect();
        let total: u32 = items.iter().map(|i| i.2).sum();
        let ppp = ui.ctx().pixels_per_point();
        let mut act: Option<(u64, i32)> = None; // quantity change
        let mut select: Option<u64> = None;
        let mut set_copies: Option<(u64, u32)> = None;
        let wheel = ui.input(|i| i.smooth_scroll_delta.y);
        let mut used_wheel = false;
        egui::ScrollArea::horizontal().id_salt("print_strip").auto_shrink([false, false]).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                for (uid, w, qty, name) in &items {
                    let (rect, resp) = ui.allocate_exact_size(vec2(*w, H), Sense::click());
                    if ui.is_rect_visible(rect) {
                        let p = ui.painter();
                        p.rect_filled(rect, 4.0, theme::bg());
                        if let Some(t) = self.preview_min(*uid, ((*w * ppp) as u32).max(64), Prio::Grid).map(|t| t.hs[0].id()) {
                            ui.painter().image(t, rect, super::super::UV, if *qty == 0 { Color32::from_white_alpha(70) } else { Color32::WHITE });
                        }
                        let p = ui.painter();
                        if self.layout.sel_item == Some(*uid) {
                            p.rect_stroke(rect, 4.0, Stroke::new(2.0, theme::ACCENT), egui::StrokeKind::Inside);
                        }
                        let label = if *qty == 0 { "off".to_string() } else { format!("×{qty}") };
                        crate::app::pill(p, pos2(rect.max.x - 4.0, rect.max.y - 14.0), true, &label, if *qty == 0 { Color32::from_black_alpha(190) } else { theme::ACCENT });
                    }
                    if resp.hovered() && wheel.abs() > 0.5 {
                        act = Some((*uid, if wheel > 0.0 { 1 } else { -1 }));
                        used_wheel = true;
                    }
                    if resp.hovered() {
                        // Small - and + buttons over the top corners.
                        let minus = Rect::from_min_size(rect.min + vec2(3.0, 3.0), vec2(18.0, 16.0));
                        let plus = Rect::from_min_size(rect.min + vec2(23.0, 3.0), vec2(18.0, 16.0));
                        for (r, t, d) in [(minus, "−", -1), (plus, "+", 1)] {
                            let b = ui.interact(r, resp.id.with(t), Sense::click());
                            let p = ui.painter();
                            p.rect_filled(r, 3.0, Color32::from_black_alpha(if b.hovered() { 210 } else { 150 }));
                            p.text(r.center(), egui::Align2::CENTER_CENTER, t, FontId::proportional(13.0), Color32::WHITE);
                            if b.clicked() {
                                act = Some((*uid, d));
                            }
                        }
                    }
                    if resp.clicked() && act.is_none() {
                        select = Some(*uid);
                    }
                    let name = name.clone();
                    let (uid, qty) = (*uid, *qty);
                    resp.on_hover_text(format!("{name}\nScroll or +/- to change the copies")).context_menu(|ui| {
                        if qty > 0 && ui.button("Remove from print").clicked() {
                            set_copies = Some((uid, 0));
                            ui.close();
                        }
                        if qty == 0 && ui.button("Print again (1 copy)").clicked() {
                            set_copies = Some((uid, 1));
                            ui.close();
                        }
                        ui.horizontal(|ui| {
                            ui.label("Copies");
                            let mut q = qty;
                            if ui.add(egui::DragValue::new(&mut q).range(0..=99)).changed() {
                                set_copies = Some((uid, q));
                            }
                        });
                    });
                }
                ui.add_space(4.0);
                ui.add(egui::Label::new(RichText::new(format!("{total} copies")).size(11.0).color(theme::text_dim())).selectable(false));
            });
        });
        if used_wheel {
            ui.ctx().input_mut(|i| i.smooth_scroll_delta.y = 0.0);
        }
        if let Some((u, d)) = act {
            if let Some(m) = self.project.get(u) {
                set_copies = Some((u, (m.qty as i32 + d).clamp(0, 99) as u32));
            }
        }
        if let Some((u, q)) = set_copies {
            if let Some(m) = self.project.get_mut(u) {
                if m.qty != q {
                    m.qty = q;
                    self.changed("Change copies");
                }
            }
        }
        if let Some(u) = select {
            self.layout.sel_item = if self.layout.sel_item == Some(u) { None } else { Some(u) };
            if self.project.layout.mode == PageMode::Puzzle && self.project.layout.puzzle_uid != u {
                self.project.layout.puzzle_uid = u;
                self.changed("Pick the puzzle photo");
            }
            if self.layout.sel_item.is_some() {
                self.cur = Some(u);
                if let Some(s) = self.layout.layout.sheets.iter().position(|s| s.placements.iter().any(|p| p.item == u)) {
                    if !self.layout.layout.sheets.get(self.layout.sheet).is_some_and(|s| s.placements.iter().any(|p| p.item == u)) {
                        self.layout.sheet = s;
                    }
                }
            }
        }
    }

    // ------------------------------------------------------------ panel

    fn print_panel(&mut self, ui: &mut egui::Ui) {
        // The Print button and its fields stay at the bottom, whatever the scroll.
        egui::Panel::bottom("magnets_print_go").resizable(false).show_separator_line(false).frame(egui::Frame::new()).show(ui, |ui| self.print_bar(ui));
        egui::ScrollArea::vertical().id_salt("print_col").auto_shrink([false, false]).show(ui, |ui| {
            ui.set_max_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 4.0;
            ui.spacing_mut().interact_size.y = 20.0;
            ui.style_mut().override_font_id = Some(FontId::proportional(12.0));
            self.settings_col(ui);
        });
    }

    fn settings_col(&mut self, ui: &mut egui::Ui) {
        let mut c = self.project.layout.clone();
        let presets = tp::Paper::presets();
        // 1. Printer
        let names: Vec<String> = self.layout.printers.as_ref().map(|p| p.iter().map(|x| x.name.clone()).collect()).unwrap_or_default();
        row(ui, "Printer", |ui| {
            let shown = if self.layout.printers.is_none() { "Looking…".to_string() } else if names.is_empty() { "No printers found".to_string() } else { self.prefs.printer.clone() };
            egui::ComboBox::from_id_salt("mag_printer").width(170.0).truncate().selected_text(shown).show_ui(ui, |ui| {
                for n in &names {
                    ui.selectable_value(&mut self.prefs.printer, n.clone(), n);
                }
            });
        });
        // 2. Paper and orientation
        row(ui, "Paper", |ui| {
            egui::ComboBox::from_id_salt("mag_paper").width(170.0).selected_text(c.paper.clone()).show_ui(ui, |ui| {
                for p in &presets {
                    ui.selectable_value(&mut c.paper, p.name.clone(), &p.name);
                }
                ui.selectable_value(&mut c.paper, "Custom".to_string(), "Custom size…");
                ui.selectable_value(&mut c.paper, "Roll".to_string(), "Roll (cut length)…");
            });
        });
        let free_paper = c.paper == "Custom" || c.paper == "Roll";
        if free_paper {
            let (a, b) = if c.paper == "Roll" { ("Roll width (mm)", "Cut length (mm)") } else { ("Width (mm)", "Height (mm)") };
            row(ui, a, |ui| spin(ui, &mut c.custom_w, 20.0..=2000.0, 1.0));
            row(ui, b, |ui| spin(ui, &mut c.custom_h, 20.0..=5000.0, 1.0));
        }
        row(ui, "Orientation", |ui| {
            ui.add_enabled_ui(!free_paper, |ui| egui::ComboBox::from_id_salt("mag_orient").width(170.0).selected_text(if c.landscape { "Landscape" } else { "Portrait" }).show_ui(ui, |ui| {
                ui.selectable_value(&mut c.landscape, false, "Portrait");
                ui.selectable_value(&mut c.landscape, true, "Landscape");
            }));
        });
        // 3. Info boxes
        let o = self.opts();
        let psz = o.paper.oriented();
        let pm = self.printable_margins();
        let printable = match pm {
            Some(m) if m.iter().all(|v| *v < 0.5) => "borderless".to_string(),
            Some(m) => format!("{:.1} × {:.1}", psz.w - m[1] - m[3], psz.h - m[0] - m[2]),
            None => "—".to_string(),
        };
        ui.horizontal(|ui| {
            let w = (ui.available_width() - ui.spacing().item_spacing.x) / 2.0;
            info_box(ui, w, "Paper (mm)", &format!("{} × {}", fmt_mm(psz.w), fmt_mm(psz.h)));
            info_box(ui, w, "Printable area (mm)", &printable);
        });
        let (cw, ch) = self.cell_size_mm();
        row(ui, "Cell size (mm)", |ui| info_box(ui, 120.0, "", &format!("{cw:.1} × {ch:.1}")));
        if let Some(m) = pm {
            if (0..4).any(|i| c.margins[i] + 0.3 < m[i]) {
                ui.add(egui::Label::new(RichText::new("This printer can't print to the edge with these settings. Turn on Borderless in its settings or tick Margins.").size(11.0).color(Color32::from_rgb(220, 150, 20))).wrap());
            }
        }
        // 4. Margins
        let mut on = c.margins_on || c.margins.iter().any(|m| *m > 0.0);
        if ui.checkbox(&mut on, "Margins (mm)").on_hover_text("Unticked = 0, edge to edge (borderless)").changed() {
            c.margins_on = on;
            if on && c.margins.iter().all(|m| *m == 0.0) {
                c.margins = [5.0; 4];
            }
            if !on {
                c.margins = [0.0; 4];
            }
        }
        if on {
            ui.horizontal(|ui| {
                for (i, l) in ["T", "R", "B", "L"].into_iter().enumerate() {
                    ui.label(RichText::new(l).color(theme::text_dim()));
                    ui.add(egui::DragValue::new(&mut c.margins[i]).range(0.0..=50.0).speed(0.1).max_decimals(1));
                }
            });
        }
        // 5. Mode
        ui.add_space(2.0);
        let mut new_mode = None;
        ui.horizontal(|ui| {
            let w = (ui.available_width() - 3.0 * ui.spacing().item_spacing.x) / 4.0;
            for (m, l, tip) in [
                (PageMode::CellSize, "Cell Size", "Cells are the magnet size; as many as fit"),
                (PageMode::Tile, "Tile", "Rows × columns; the magnet size follows the cell"),
                (PageMode::One, "1×1", "One magnet per page, filling the page"),
                (PageMode::Puzzle, "Puzzle", "One photo cut into rows × columns pieces, printed side by side"),
            ] {
                if ui.add_sized([w, 22.0], egui::Button::selectable(c.mode == m, l)).on_hover_text(tip).clicked() {
                    new_mode = Some(m);
                }
            }
        });
        // 6. Rows, columns, spacing
        let tile = matches!(c.mode, PageMode::Tile | PageMode::Puzzle);
        let (mut rows, mut cols) = if c.mode == PageMode::CellSize { (0, 0) } else { c.grid };
        row(ui, "Rows", |ui| {
            ui.add_enabled_ui(tile, |ui| {
                egui::ComboBox::from_id_salt("mag_rows").width(60.0).selected_text(if c.mode == PageMode::CellSize { "—".into() } else { rows.to_string() }).show_ui(ui, |ui| {
                    for r in 1..=10u32 {
                        ui.selectable_value(&mut rows, r, r.to_string());
                    }
                });
            });
        });
        row(ui, "Columns", |ui| {
            ui.add_enabled_ui(tile, |ui| {
                egui::ComboBox::from_id_salt("mag_cols").width(60.0).selected_text(if c.mode == PageMode::CellSize { "—".into() } else { cols.to_string() }).show_ui(ui, |ui| {
                    for k in 1..=10u32 {
                        ui.selectable_value(&mut cols, k, k.to_string());
                    }
                });
            });
        });
        if tile && (rows, cols) != c.grid {
            c.grid = (rows, cols);
            if c.mode == PageMode::Tile {
                self.layout.last_tile = (rows, cols);
            }
        }
        if c.mode == PageMode::Puzzle {
            widgets::dim_text(ui, "Pick the photo in the strip above.");
        }
        ui.add_enabled_ui(c.mode != PageMode::Puzzle, |ui| row(ui, "Cell spacing (mm)", |ui| spin(ui, &mut c.spacing, 0.0..=30.0, 0.5)));
        row(ui, "Bleed (mm)", |ui| {
            let mut b = self.project.settings.bleed;
            let before = b;
            spin(ui, &mut b, 0.0..=10.0, 0.5);
            if b != before {
                self.project.settings.bleed = b;
                self.touch_all();
                self.changed("Change bleed");
            }
        });
        // 7. Fill / Fit / Stretch
        let cur = self.photo_mode();
        let mut pick = None;
        ui.horizontal(|ui| {
            for (k, l, tip) in [(0u8, "Fill", "Crop the photo to fill the cell"), (1, "Fit", "Whole photo, background bars where it does not reach"), (2, "Stretch", "Whole photo, stretched to the cell (distorts it)")] {
                if ui.radio(cur == Some(k), l).on_hover_text(tip).clicked() {
                    pick = Some(k);
                }
            }
        });
        if let Some(k) = pick {
            self.set_photo_mode(k);
        }
        // 8. Checkboxes
        let room = c.spacing >= 3.0 || c.margins[2] >= 3.0;
        egui::Grid::new("mag_checks").num_columns(2).spacing([8.0, 3.0]).show(ui, |ui| {
            ui.checkbox(&mut c.allow_rotate, "Auto Rotate").on_hover_text("Allow turning magnets 90° to fit more");
            ui.checkbox(&mut c.cut_lines, "Cell Border").on_hover_text("Cut lines around each magnet");
            ui.end_row();
            ui.checkbox(&mut c.crop_marks, "Crop marks");
            ui.add_enabled(room, egui::Checkbox::new(&mut c.filename, "Filename")).on_disabled_hover_text("Needs room under each cell: set Cell spacing or the bottom margin to 3 mm or more").on_hover_text("Print the file name (or guest number) small under each cell");
            ui.end_row();
            ui.checkbox(&mut c.center, "Centre");
            ui.checkbox(&mut c.numbering, "Numbers").on_hover_text("Page and copy numbers in the margin");
            ui.end_row();
            ui.checkbox(&mut c.reg_ticks, "Reg. ticks").on_hover_text("Small crosses at the sheet corners and edges to line up a die cutter. Only where no magnet is in the way: needs a margin.");
            ui.end_row();
        });
        if c != self.project.layout {
            let mode = self.project.layout.mode;
            self.project.layout = c;
            self.project.layout.mode = mode;
            self.changed("Change sheet layout");
        }
        if let Some(m) = new_mode {
            self.set_mode(m);
        }
        self.sheet_summary(ui);
        // 9. Sections
        if widgets::section_with(ui, "Export", false, |_| {}) {
            self.export_options(ui);
        }
        if widgets::section_with(ui, "Shape", false, |_| {}) {
            self.shape_options(ui);
        }
        if widgets::section_with(ui, "Back side", false, |_| {}) {
            self.back_options(ui);
        }
        if widgets::section_with(ui, "Colour", false, |_| {}) {
            self.colour_options(ui);
        }
        if widgets::section_with(ui, "Calibration", false, |_| {}) {
            self.calibration_options(ui);
        }
        if widgets::section_with(ui, "Presets", false, |_| {}) {
            self.preset_options(ui);
        }
        if widgets::section_with(ui, "History", false, |_| {}) {
            self.history_options(ui);
        }
    }

    /// The cell as shown in the info box: what one magnet's cell measures on the sheet.
    fn cell_size_mm(&self) -> (f32, f32) {
        let c = &self.project.layout;
        let p = self.opts().paper.oriented();
        match c.mode {
            PageMode::CellSize => {
                let (w, h) = self.project.settings.size();
                let b = 2.0 * self.project.settings.bleed;
                (w + b, h + b)
            }
            PageMode::Tile => tile_cell(usable_mm(p.w, p.h, c.margins), c.grid.0, c.grid.1, c.spacing),
            PageMode::One => usable_mm(p.w, p.h, c.margins),
            PageMode::Puzzle => tile_cell(usable_mm(p.w, p.h, c.margins), c.grid.0, c.grid.1, 0.0),
        }
    }

    fn sheet_summary(&mut self, ui: &mut egui::Ui) {
        let sheets = self.layout.layout.sheets.len();
        let copies: usize = self.layout.layout.sheets.iter().map(|s| s.placements.len()).sum();
        let util = if self.layout.utilisation.is_empty() { 0.0 } else { self.layout.utilisation.iter().sum::<f32>() / self.layout.utilisation.len() as f32 };
        ui.add_space(2.0);
        ui.add(egui::Label::new(format!("{copies} magnets on {sheets} sheet{}, {:.0}% of the paper used", if sheets == 1 { "" } else { "s" }, util * 100.0)).wrap());
        if self.project.layout.mode == PageMode::CellSize && self.layout.capacity.0 > 0 {
            ui.add(egui::Label::new(RichText::new(format!("{} fit per sheet{}", self.layout.capacity.0, if self.layout.capacity.1 { " (turned)" } else { "" })).color(theme::text_dim()).size(11.0)).wrap());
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
    }

    fn print_bar(&mut self, ui: &mut egui::Ui) {
        ui.add_space(4.0);
        ui.style_mut().override_font_id = Some(FontId::proportional(12.0));
        if let Some(job) = &self.layout.job {
            let (d, t) = (job.done.load(Ordering::Relaxed), job.total.load(Ordering::Relaxed));
            ui.horizontal(|ui| {
                ui.add(egui::ProgressBar::new(d as f32 / t as f32).desired_width(ui.available_width() - 64.0).text(format!("{} {d} of {t}", job.what)));
                if ui.button("Cancel").clicked() {
                    job.cancel.store(true, Ordering::Relaxed);
                }
            });
        } else if !self.status.is_empty() {
            ui.add(egui::Label::new(RichText::new(&self.status).size(11.0).color(theme::text_dim())).truncate());
        }
        let busy = self.layout.job.is_some();
        let w = ui.available_width();
        if ui.add_enabled(!busy && !self.layout.layout.sheets.is_empty(), egui::Button::new(RichText::new("Print").size(16.0).strong().color(Color32::WHITE)).fill(theme::ACCENT).min_size(vec2(w, 38.0))).on_hover_text("P").clicked() {
            self.ask(Confirm::Print);
        }
        ui.horizontal(|ui| {
            ui.label("Copies");
            ui.add(egui::DragValue::new(&mut self.prefs.copies).range(1..=99));
            ui.label("Pages");
            ui.add(egui::TextEdit::singleline(&mut self.layout.sheet_text).hint_text("all, or 1,3-4").desired_width(ui.available_width().max(40.0)));
        });
    }

    fn calibration_options(&mut self, ui: &mut egui::Ui) {
        let mut cal = self.prefs.calibration.get(&self.prefs.printer).copied().unwrap_or([0.0, 0.0, 1.0, 1.0]);
        let before = cal;
        row(ui, "Offset (mm)", |ui| {
            ui.add(egui::DragValue::new(&mut cal[1]).range(-10.0..=10.0).speed(0.05).max_decimals(2));
            ui.add(egui::DragValue::new(&mut cal[0]).range(-10.0..=10.0).speed(0.05).max_decimals(2));
        });
        row(ui, "Scale", |ui| {
            ui.add(egui::DragValue::new(&mut cal[3]).range(0.9..=1.1).speed(0.0005).max_decimals(4));
            ui.add(egui::DragValue::new(&mut cal[2]).range(0.9..=1.1).speed(0.0005).max_decimals(4));
        });
        let mut rot = self.prefs.calib_rot.get(&self.prefs.printer).copied().unwrap_or(0.0);
        let rot0 = rot;
        row(ui, "Rotation (°)", |ui| {
            ui.add(egui::DragValue::new(&mut rot).range(-2.0..=2.0).speed(0.005).max_decimals(2));
        });
        if rot != rot0 {
            self.prefs.calib_rot.insert(self.prefs.printer.clone(), rot);
            self.prefs.save(&self.data);
        }
        if cal != before {
            self.prefs.calibration.insert(self.prefs.printer.clone(), cal);
            self.prefs.save(&self.data);
        }
        if ui.button("Print Test Sheet…").on_hover_text("Prints rulers; you measure them to correct size and position").clicked() {
            self.layout.test = Some(TestState { mx: 100.0 * cal[2], my: 100.0 * cal[3], ox: cal[0], oy: cal[1] });
        }
        if self.project.layout.margins.iter().all(|m| *m < 0.5) {
            ui.add(egui::Label::new(RichText::new("Edge to edge: turn on Borderless in the printer's own settings (Windows Settings > Printers > Printing preferences). On Epson, set the borderless Expansion to Min, then print the test sheet to check the size.").color(theme::text_dim()).size(11.0)).wrap());
        }
    }

    fn preset_options(&mut self, ui: &mut egui::Ui) {
        if ui.button("8 per A4 (7.4 × 10.5 cm, borderless)").on_hover_text("Edge-to-edge 2 × 4 on A4. Turn on borderless printing in the printer's settings.").clicked() {
            self.project.layout = super::project::LayoutCfg::eight_per_a4();
            let s = &mut self.project.settings;
            (s.w, s.h, s.landscape, s.bleed) = (74.0, 105.0, false, 0.0);
            self.layout.saved_size = None;
            self.touch_all();
            self.changed("Apply 8 per A4");
        }
        for (n, cfg) in self.prefs.print_presets.clone() {
            if ui.button(&n).clicked() {
                self.project.layout = cfg;
                self.changed("Apply layout preset");
            }
        }
        ui.horizontal(|ui| {
            ui.add(egui::TextEdit::singleline(&mut self.layout.preset_name).hint_text("Name").desired_width(120.0));
            if ui.button("Save current").clicked() && !self.layout.preset_name.trim().is_empty() {
                let n = self.layout.preset_name.trim().to_string();
                self.prefs.print_presets.retain(|p| p.0 != n);
                self.prefs.print_presets.push((n, self.project.layout.clone()));
                self.prefs.save(&self.data);
            }
        });
    }

    fn history_options(&mut self, ui: &mut egui::Ui) {
        if self.prefs.history.is_empty() {
            widgets::dim_text(ui, "Nothing printed yet");
            return;
        }
        let busy = self.layout.job.is_some();
        let hist = self.prefs.history.clone();
        for h in hist.iter().take(6) {
            ui.horizontal(|ui| {
                let sheets = if h.sheets.is_empty() { "all pages".to_string() } else { format!("{} pages", h.sheets.len()) };
                if ui.add_enabled(!busy, egui::Button::new("Reprint").small()).clicked() {
                    self.prefs.printer = h.printer.clone();
                    let uids: Vec<u64> = self.project.magnets.iter().map(|m| m.uid).collect();
                    self.start_print(uids, h.sheets.clone(), h.copies, false);
                }
                ui.add(egui::Label::new(RichText::new(format!("{} {} ×{}{}", h.when, sheets, h.copies, if h.ok { "" } else { " (failed)" })).color(theme::text_dim()).size(11.0)).truncate());
            });
        }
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
        egui::ComboBox::from_id_salt("mag_export_kind").width(200.0).selected_text(cur).show_ui(ui, |ui| {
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

    // ------------------------------------------------------------ shape, back, colour

    fn shape_options(&mut self, ui: &mut egui::Ui) {
        let mut s = self.project.settings.clone();
        let cur = match (s.shape, s.radius > 0.0) {
            (ShapeKind::Rect, false) => "Rectangle",
            (ShapeKind::Rect, true) => "Rounded rectangle",
            (ShapeKind::Ellipse, _) => "Circle / ellipse",
            (ShapeKind::Mask, _) => "Custom die-line (PNG)",
        };
        row(ui, "Shape", |ui| {
            egui::ComboBox::from_id_salt("mag_shape").width(170.0).selected_text(cur).show_ui(ui, |ui| {
                if ui.selectable_label(cur == "Rectangle", "Rectangle").clicked() {
                    (s.shape, s.radius) = (ShapeKind::Rect, 0.0);
                }
                if ui.selectable_label(cur == "Rounded rectangle", "Rounded rectangle").clicked() {
                    s.shape = ShapeKind::Rect;
                    if s.radius <= 0.0 {
                        s.radius = 5.0;
                    }
                }
                if ui.selectable_label(cur == "Circle / ellipse", "Circle / ellipse").clicked() {
                    s.shape = ShapeKind::Ellipse;
                }
                if ui.selectable_label(cur == "Custom die-line (PNG)", "Custom die-line (PNG)").clicked() {
                    s.shape = ShapeKind::Mask;
                }
            });
        });
        if s.shape == ShapeKind::Rect && s.radius > 0.0 {
            row(ui, "Corner radius (mm)", |ui| spin(ui, &mut s.radius, 0.5..=60.0, 0.5));
        }
        if s.shape == ShapeKind::Mask {
            let name = std::path::Path::new(&s.mask_path).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "none chosen".into());
            row(ui, "PNG", |ui| {
                if ui.button("Choose…").clicked() {
                    if let Some(f) = rfd::FileDialog::new().add_filter("PNG with see-through shape", &["png"]).pick_file() {
                        s.mask_path = f.to_string_lossy().into_owned();
                    }
                }
                ui.add(egui::Label::new(RichText::new(&name).size(11.0).color(theme::text_dim())).truncate());
            });
            ui.add(egui::Label::new(RichText::new("The see-through part of the PNG is the cut shape. Cut lines follow its outline. Magnets of this shape are not turned.").size(11.0).color(theme::text_dim())).wrap());
        }
        if s != self.project.settings {
            self.project.settings = s;
            self.touch_all();
            self.changed("Change shape");
        }
    }

    fn back_options(&mut self, ui: &mut egui::Ui) {
        let mut c = self.project.layout.clone();
        ui.checkbox(&mut c.back_on, "Print a back design");
        if c.back_on {
            let cur = c.back_frame.and_then(|f| self.lib.get(f)).map(|f| f.name.clone()).unwrap_or_else(|| "Blank".into());
            row(ui, "Back frame", |ui| {
                egui::ComboBox::from_id_salt("mag_back_frame").width(170.0).selected_text(cur).show_ui(ui, |ui| {
                    ui.selectable_value(&mut c.back_frame, None, "Blank");
                    for f in &self.lib.frames {
                        ui.selectable_value(&mut c.back_frame, Some(f.id), &f.name);
                    }
                });
            });
            ui.checkbox(&mut c.duplex, "My printer prints both sides").on_hover_text("Fronts and backs go in one job, flipped on the long edge");
            let t = if c.duplex { "Each sheet is followed by its back, mirrored to line up when flipped on the long edge." } else { "The fronts print first. Then you turn the stack over and press Continue, and the backs print in reverse order." };
            ui.add(egui::Label::new(RichText::new(t).size(11.0).color(theme::text_dim())).wrap());
        }
        if c != self.project.layout {
            self.project.layout = c;
            self.changed("Change back side");
        }
    }

    fn colour_options(&mut self, ui: &mut egui::Ui) {
        // LUT for the whole project.
        let lut = self.project.lut_path.clone();
        let mut new_lut = None;
        row(ui, "LUT (.cube)", |ui| {
            if !lut.is_empty() && ui.small_button("Remove").clicked() {
                new_lut = Some(String::new());
            }
            if ui.button("Choose…").clicked() {
                if let Some(f) = rfd::FileDialog::new().add_filter("3D LUT", &["cube"]).pick_file() {
                    new_lut = Some(f.to_string_lossy().into_owned());
                }
            }
        });
        if !lut.is_empty() {
            let ok = super::lut::cached(&lut).is_some();
            let name = std::path::Path::new(&lut).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            if ok {
                widgets::dim_text(ui, format!("{name}, applied to all photos"));
            } else {
                ui.colored_label(theme::RED, format!("{name} cannot be read as a 3D .cube LUT"));
            }
        }
        if let Some(n) = new_lut {
            super::lut::forget(&lut);
            super::lut::forget(&n);
            self.project.lut_path = n;
            self.touch_all();
            self.changed("Change LUT");
        }
        // Printer profile.
        let cur = self.prefs.icc.get(&self.prefs.printer).cloned().unwrap_or_default();
        let shown = if cur.is_empty() { "None".to_string() } else { std::path::Path::new(&cur).file_stem().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default() };
        let mut pick: Option<String> = None;
        row(ui, "Printer profile", |ui| {
            egui::ComboBox::from_id_salt("mag_icc").width(150.0).truncate().selected_text(shown).show_ui(ui, |ui| {
                if ui.selectable_label(cur.is_empty(), "None (driver decides)").clicked() {
                    pick = Some(String::new());
                }
                for p in tseva_develop::proof::profiles() {
                    if let tseva_develop::proof::ProofProfile::File { name, path } = p {
                        if ui.selectable_label(path.to_string_lossy() == cur, name).clicked() {
                            pick = Some(path.to_string_lossy().into_owned());
                        }
                    }
                }
                if ui.button("Browse…").clicked() {
                    if let Some(f) = rfd::FileDialog::new().add_filter("ICC profile", &["icc", "icm"]).pick_file() {
                        pick = Some(f.to_string_lossy().into_owned());
                    }
                    ui.close();
                }
            });
        });
        if let Some(p) = pick {
            self.prefs.icc.insert(self.prefs.printer.clone(), p);
            self.prefs.save(&self.data);
            self.layout.proof_tex = None;
        }
        let has = self.icc_path().is_some();
        ui.add_enabled(has, egui::Checkbox::new(&mut self.layout.proof_on, "Soft proof the page")).on_hover_text("Shows the page as this printer's profile will print it");
        ui.add(egui::Label::new(RichText::new("With a profile, the sheet is converted to it before printing and exporting. Turn the driver's own colour management off, or colours are corrected twice.").size(11.0).color(theme::text_dim())).wrap());
    }

    /// Keeps the soft-proof picture of the page up to date, rendered off the UI thread.
    fn update_proof(&mut self, ctx: &egui::Context) {
        if let Some((k, rx)) = &self.layout.proof_rx {
            if let Ok(img) = rx.try_recv() {
                let ci = egui::ColorImage::from_rgb([img.width() as usize, img.height() as usize], img.as_raw());
                let t = ctx.load_texture("magnet-proof", ci, egui::TextureOptions::LINEAR);
                self.layout.proof_tex = Some((*k, t));
                self.layout.proof_rx = None;
            }
        }
        let Some(icc) = self.icc_path().filter(|_| self.layout.proof_on) else { return };
        let Some(sheet) = self.layout.layout.sheets.get(self.layout.sheet).cloned() else { return };
        let key = self.proof_key(&sheet, &icc);
        if self.layout.proof_tex.as_ref().is_some_and(|t| t.0 == key) || self.layout.proof_rx.as_ref().is_some_and(|t| t.0 == key) {
            return;
        }
        let o = self.opts();
        let ids: Vec<u64> = sheet.placements.iter().map(|p| p.item).collect();
        let mut art = self.art_for(&ids, true, Arc::new(AtomicBool::new(false)));
        art.icc = Some(icc);
        art.proof = true;
        let layout = tp::Layout { sheets: vec![sheet] };
        let (tx, rx) = channel();
        let c = self.ctx.clone();
        std::thread::spawn(move || {
            let img = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| tp::render_sheet(&layout, 0, &o, 60.0, &art)));
            if let Ok(img) = img {
                let _ = tx.send(img);
            }
            c.request_repaint();
        });
        self.layout.proof_rx = Some((key, rx));
    }

    fn proof_key(&self, sheet: &tp::Sheet, icc: &std::path::Path) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        (self.layout.sig, self.layout.sheet, icc, &self.project.lut_path, self.rev_global).hash(&mut h);
        for p in &sheet.placements {
            (p.item, p.x.to_bits(), p.y.to_bits(), self.rev(split_id(p.item).0)).hash(&mut h);
        }
        h.finish()
    }

    // ------------------------------------------------------------ preview

    fn page_nav(&mut self, ui: &mut egui::Ui) {
        let n = self.layout.layout.sheets.len();
        let before = (ui.available_width() - 360.0).max(0.0) / 2.0;
        ui.horizontal_centered(|ui| {
            ui.add_space(before);
            if ui.add_enabled(self.layout.sheet > 0, egui::Button::new("◀")).on_hover_text("Page Up").clicked() {
                self.go_page(-1);
            }
            ui.label(format!("Page {} of {}", self.layout.sheet + 1, n.max(1)));
            if ui.add_enabled(self.layout.sheet + 1 < n, egui::Button::new("▶")).on_hover_text("Page Down").clicked() {
                self.go_page(1);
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
    }

    fn label_of(&self, uid: u64) -> String {
        match self.project.get(uid) {
            Some(m) if self.project.ev.on && m.num > 0 => format!("#{}", m.num),
            Some(m) => m.stem(),
            None => String::new(),
        }
    }

    fn sheet_view(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        let area = ui.available_rect_before_wrap();
        let o = self.opts();
        let paper = o.paper.oriented();
        let pm = self.printable_margins();
        let k = if self.layout.zoom > 0.0 { self.layout.zoom } else { ((area.width() - 24.0) / paper.w).min((area.height() - 24.0) / paper.h).max(0.2) };
        let size = vec2(paper.w * k, paper.h * k);
        let scroll = if self.layout.zoom > 0.0 { egui::scroll_area::ScrollBarVisibility::AlwaysVisible } else { egui::scroll_area::ScrollBarVisibility::AlwaysHidden };
        egui::ScrollArea::both().id_salt("sheet_scroll").scroll_bar_visibility(scroll).auto_shrink([false, false]).show(ui, |ui| {
            let (outer, _) = ui.allocate_exact_size(size.max(area.size() - vec2(24.0, 8.0)), Sense::hover());
            let page = Rect::from_center_size(outer.center(), size);
            let p = ui.painter();
            p.rect_filled(page.translate(vec2(2.0, 3.0)), 2.0, Color32::from_black_alpha(70));
            p.rect_filled(page, 1.0, Color32::WHITE);
            let dash = |r: Rect, c: Color32| p.add(egui::Shape::dashed_line(&[r.left_top(), r.right_top(), r.right_bottom(), r.left_bottom(), r.left_top()], Stroke::new(1.0, c), 4.0, 4.0));
            if let Some(m) = pm.filter(|m| m.iter().any(|v| *v >= 0.5)) {
                // What the printer can reach: a faint outline.
                dash(Rect::from_min_max(page.min + vec2(m[3], m[0]) * k, page.max - vec2(m[1], m[2]) * k), Color32::from_rgb(190, 205, 235));
            }
            let m = o.paper.margins;
            if m.iter().any(|v| *v > 0.0) {
                dash(Rect::from_min_max(page.min + vec2(m[3], m[0]) * k, page.max - vec2(m[1], m[2]) * k), Color32::from_gray(200));
            }
            let proof_tex = self.layout.proof_tex.as_ref().filter(|_| self.layout.proof_on).map(|t| t.1.id());
            if let Some(t) = proof_tex {
                p.image(t, page, super::super::UV, Color32::WHITE);
            }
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
                let p = ui.painter();
                if o.bleed > 0.0 {
                    p.rect_stroke(r.expand(bl), 0.0, Stroke::new(1.0, Color32::from_rgb(235, 180, 180)), egui::StrokeKind::Middle);
                }
                let wpx = ((if pl.rotated { r.height() } else { r.width() }) * ppp) as u32;
                let (base, piece) = split_id(pl.item);
                let (rows, cols) = self.project.layout.grid;
                let (cols, rows) = (cols.max(1), rows.max(1));
                let tex = if proof_tex.is_some() { None } else { self.preview(base, (wpx * if piece.is_some() { cols } else { 1 }).max(48), Prio::Grid).map(|t| t.hs[0].id()) };
                let p = ui.painter();
                match (tex, piece) {
                    (Some(t), None) => draw_tex(p, t, r, pl.rotated),
                    (Some(t), Some(k)) => {
                        let (rr, cc) = ((k as u32 / cols) as f32, (k as u32 % cols) as f32);
                        let uv = Rect::from_min_max(pos2(cc / cols as f32, rr / rows as f32), pos2((cc + 1.0) / cols as f32, (rr + 1.0) / rows as f32));
                        p.image(t, r, uv, Color32::WHITE);
                    }
                    (None, _) if proof_tex.is_some() => {}
                    (None, _) => {
                        p.rect_filled(r, 0.0, Color32::from_gray(225));
                    }
                }
                if o.cut_lines {
                    let red = Stroke::new(0.7, Color32::from_rgb(220, 40, 40));
                    match &o.shape {
                        tp::Shape::Rect | tp::Shape::Mask(_) => {
                            p.rect_stroke(r, 0.0, red, egui::StrokeKind::Middle);
                        }
                        shape => {
                            // Follow the outline: walk the box edge and keep the border points.
                            let (w, h) = (pl.w as f64, pl.h as f64);
                            let n = 96;
                            let pts: Vec<egui::Pos2> = (0..=n)
                                .map(|i| {
                                    let a = i as f64 / n as f64 * std::f64::consts::TAU;
                                    let (dx, dy) = (a.cos(), a.sin());
                                    // Largest t in 0..1 along the ray from the centre that is still inside.
                                    let (mut lo, mut hi) = (0.0f64, 1.0f64);
                                    let m = dx.abs().max(dy.abs()).max(1e-9);
                                    let (ex, ey) = (dx / m * w / 2.0, dy / m * h / 2.0);
                                    for _ in 0..18 {
                                        let t = (lo + hi) / 2.0;
                                        if shape.inside(w / 2.0 + ex * t, h / 2.0 + ey * t, w, h) { lo = t } else { hi = t }
                                    }
                                    pos2(r.center().x + (ex * lo) as f32 * k, r.center().y + (ey * lo) as f32 * k)
                                })
                                .collect();
                            p.add(egui::Shape::line(pts, red));
                        }
                    }
                }
                if o.crop_marks {
                    let l = (3.0 * k).min(14.0);
                    for (c, dx, dy) in [(r.left_top(), -1.0, -1.0), (r.right_top(), 1.0, -1.0), (r.left_bottom(), -1.0, 1.0), (r.right_bottom(), 1.0, 1.0)] {
                        p.line_segment([c + vec2(dx * 2.0, 0.0), c + vec2(dx * (2.0 + l), 0.0)], Stroke::new(0.8, Color32::BLACK));
                        p.line_segment([c + vec2(0.0, dy * 2.0), c + vec2(0.0, dy * (2.0 + l))], Stroke::new(0.8, Color32::BLACK));
                    }
                }
                if self.project.layout.filename {
                    let free = free_below(&sheet.placements, i, o.bleed, paper.h);
                    if free >= 3.0 - 1e-6 {
                        let th = (free - 1.2).clamp(1.2, 2.2) * k;
                        p.text(pos2(r.center().x, r.max.y + (bl + 0.6 * k)), egui::Align2::CENTER_TOP, self.label_of(base), FontId::proportional(th.clamp(6.0, 20.0)), Color32::from_gray(70));
                    }
                }
                let selected = self.layout.sel == Some((self.layout.sheet, i));
                let p = ui.painter();
                if self.layout.sel_item == Some(base) {
                    p.rect_filled(r, 0.0, theme::ACCENT.gamma_multiply(0.18));
                    p.rect_stroke(r, 0.0, Stroke::new(2.0, theme::ACCENT), egui::StrokeKind::Inside);
                }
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
                resp.on_hover_text(match piece {
                    Some(k) => format!("{} (piece {} of {})", self.project.get(base).map(|m| m.name.clone()).unwrap_or_default(), k + 1, rows * cols),
                    None => format!("{} (copy {})", self.project.get(base).map(|m| m.name.clone()).unwrap_or_default(), pl.copy + 1),
                });
            }
            if let Some(i) = clicked {
                self.layout.sel = Some((self.layout.sheet, i));
                self.layout.sel_item = sheet.placements.get(i).map(|p| split_id(p.item).0);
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

/// Free height (mm) under placement `i` before the next magnet's box or the paper edge.
fn free_below(pls: &[tp::Placement], i: usize, bleed: f32, paper_h: f32) -> f32 {
    let b = |p: &tp::Placement| [p.x - bleed, p.y - bleed, p.x + p.w + bleed, p.y + p.h + bleed];
    let me = b(&pls[i]);
    let mut free = paper_h - me[3];
    for (k, p) in pls.iter().enumerate() {
        let o = b(p);
        if k != i && o[0] < me[2] && o[2] > me[0] && o[1] >= me[3] - 1e-4 {
            free = free.min(o[1] - me[3]);
        }
    }
    free
}

/// Label left, control right.
fn row(ui: &mut egui::Ui, label: &str, add: impl FnOnce(&mut egui::Ui)) {
    ui.horizontal(|ui| {
        ui.set_min_height(22.0);
        ui.label(RichText::new(label).color(theme::text_dim()));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), add);
    });
}

/// A small read-only box: optional caption above, value below.
fn info_box(ui: &mut egui::Ui, w: f32, caption: &str, value: &str) {
    egui::Frame::new().fill(theme::bg()).corner_radius(5.0).inner_margin(egui::Margin::symmetric(8, 4)).show(ui, |ui| {
        ui.set_width(w - 16.0);
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 1.0;
            if !caption.is_empty() {
                ui.add(egui::Label::new(RichText::new(caption).size(10.5).color(theme::text_dim())).selectable(false).truncate());
            }
            ui.add(egui::Label::new(RichText::new(value).size(12.0).color(theme::text())).selectable(false).truncate());
        });
    });
}

/// A number with - and + buttons beside it.
fn spin(ui: &mut egui::Ui, v: &mut f32, range: std::ops::RangeInclusive<f32>, step: f32) {
    // Right to left: + first.
    if ui.add(egui::Button::new("+").small()).clicked() {
        *v = (*v + step).min(*range.end());
    }
    ui.add(egui::DragValue::new(v).range(range.clone()).speed(0.1).max_decimals(1));
    if ui.add(egui::Button::new("−").small()).clicked() {
        *v = (*v - step).max(*range.start());
    }
}

fn fmt_mm(v: f32) -> String {
    if (v - v.round()).abs() < 0.05 {
        format!("{}", v.round() as i32)
    } else {
        format!("{v:.1}")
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn puzzle_and_back_ids() {
        let id = puzzle_id(42, 7);
        assert_eq!(split_id(id), (42, Some(7)));
        assert_eq!(split_id(id | BACK), (42, Some(7)));
        assert_eq!(split_id(42), (42, None));
        assert_eq!(split_id(42 | BACK), (42, None));
    }
}
