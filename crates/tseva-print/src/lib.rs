//! Magnet print sheets: layout (imposition), rendering, PDF/image export and printing.
//!
//! All sizes are millimetres; (0, 0) is the top-left corner of the paper.
//! This file is the shared interface: the magnets tab (tseva-app) calls only what is here.
//! Keep these signatures stable; add new items rather than changing these.

use std::path::{Path, PathBuf};

mod export;
mod font;
mod layout;
mod render;
#[cfg(windows)]
mod win;
#[cfg(test)]
mod tests;

pub use layout::too_big_items;

/// A magnet's finished (trim) size in millimetres.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SizeMm {
    pub w: f32,
    pub h: f32,
}

/// Paper and the space on it that can be used.
#[derive(Clone, Debug, PartialEq)]
pub struct Paper {
    /// "A4", "A3", "A5", "Letter", "10x15", or a custom name.
    pub name: String,
    /// Portrait size (w <= h); `landscape` turns it.
    pub size: SizeMm,
    pub landscape: bool,
    /// Margins: top, right, bottom, left.
    pub margins: [f32; 4],
}

impl Paper {
    /// Built-in papers: A3, A4, A5, Letter, 10x15, 13x18 cm, then Legal, A6, 15x20 cm (keep A4 at index 1).
    pub fn presets() -> Vec<Paper> {
        let p = |name: &str, w: f32, h: f32| Paper { name: name.to_string(), size: SizeMm { w, h }, landscape: false, margins: [5.0; 4] };
        vec![
            p("A3", 297.0, 420.0),
            p("A4", 210.0, 297.0),
            p("A5", 148.0, 210.0),
            p("Letter", 215.9, 279.4),
            p("10x15", 100.0, 150.0),
            p("13x18", 130.0, 180.0),
            p("Legal", 215.9, 355.6),
            p("A6", 105.0, 148.0),
            p("15x20", 150.0, 200.0),
        ]
    }
    /// Size as laid out (turned if landscape).
    pub fn oriented(&self) -> SizeMm {
        let (a, b) = (self.size.w.min(self.size.h), self.size.w.max(self.size.h));
        if self.landscape {
            SizeMm { w: b, h: a }
        } else {
            SizeMm { w: a, h: b }
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct LayoutOptions {
    pub paper: Paper,
    /// Gap between magnets (between their bleed edges).
    pub spacing: f32,
    /// Extra image beyond the trim line on each side.
    pub bleed: f32,
    /// May turn magnets 90° to fit more.
    pub allow_rotate: bool,
    /// Fixed grid (rows, cols) instead of automatic packing.
    pub grid: Option<(u32, u32)>,
    /// Centre the block of magnets on the usable area.
    pub center: bool,
    pub crop_marks: bool,
    pub cut_lines: bool,
    /// Print "sheet n of m" and magnet numbers in the margin.
    pub numbering: bool,
    /// The magnets' outline: the art outside it is paper white and the cut lines follow it.
    pub shape: Shape,
    /// Small registration crosses at the sheet corners and edges (for a die cutter), where free.
    pub reg_ticks: bool,
}

/// An alpha mask for a custom die-line, shrunk to at most 256 px on the long side.
#[derive(Clone)]
pub struct MaskShape {
    pub id: u64,
    pub w: u32,
    pub h: u32,
    pub alpha: std::sync::Arc<Vec<u8>>,
}

impl std::fmt::Debug for MaskShape {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Mask#{}({}x{})", self.id, self.w, self.h)
    }
}

impl PartialEq for MaskShape {
    fn eq(&self, o: &Self) -> bool {
        self.id == o.id && self.w == o.w && self.h == o.h
    }
}

/// The outline of one magnet (trim box).
#[derive(Clone, Debug, PartialEq, Default)]
pub enum Shape {
    #[default]
    Rect,
    /// Rounded corners, radius in mm.
    Rounded(f32),
    /// Circle or ellipse filling the trim box.
    Ellipse,
    /// A die-line from a PNG's alpha channel; the layout does not turn such magnets.
    Mask(MaskShape),
}

impl Shape {
    /// Whether the point (u, v) mm from the top-left of a w x h box is inside the shape.
    pub fn inside(&self, u: f64, v: f64, w: f64, h: f64) -> bool {
        match self {
            Shape::Rect => true,
            Shape::Rounded(r) => {
                let r = (*r as f64).min(w / 2.0).min(h / 2.0).max(0.0);
                let (dx, dy) = ((u - w / 2.0).abs() - (w / 2.0 - r), (v - h / 2.0).abs() - (h / 2.0 - r));
                if dx <= 0.0 || dy <= 0.0 { true } else { dx * dx + dy * dy <= r * r }
            }
            Shape::Ellipse => {
                let (a, b) = ((u - w / 2.0) / (w / 2.0).max(1e-6), (v - h / 2.0) / (h / 2.0).max(1e-6));
                a * a + b * b <= 1.0
            }
            Shape::Mask(m) => {
                if u < 0.0 || v < 0.0 || u >= w || v >= h {
                    return false;
                }
                let (x, y) = (((u / w) * m.w as f64) as u32, ((v / h) * m.h as f64) as u32);
                m.alpha.get((y.min(m.h - 1) * m.w + x.min(m.w - 1)) as usize).is_some_and(|a| *a > 127)
            }
        }
    }
}

/// Loads a PNG (or any image) whose alpha channel is the shape; solid images with no alpha
/// use brightness instead (dark = inside).
pub fn load_mask(path: &Path) -> Result<MaskShape, String> {
    use std::hash::{Hash, Hasher};
    let img = image::open(path).map_err(|e| e.to_string())?;
    let img = if img.width().max(img.height()) > 256 { img.resize(256, 256, image::imageops::FilterType::Triangle) } else { img };
    let has_alpha = img.color().has_alpha();
    let rgba = img.to_rgba8();
    let alpha: Vec<u8> = rgba.pixels().map(|p| if has_alpha { p[3] } else if (p[0] as u32 + p[1] as u32 + p[2] as u32) < 384 { 255 } else { 0 }).collect();
    let mut h = std::collections::hash_map::DefaultHasher::new();
    alpha.hash(&mut h);
    Ok(MaskShape { id: h.finish(), w: rgba.width(), h: rgba.height(), alpha: std::sync::Arc::new(alpha) })
}

/// The layout as it prints on the back of the sheet when turned over the long edge:
/// every magnet mirrored left to right.
pub fn mirror_layout(layout: &Layout, opts: &LayoutOptions) -> Layout {
    let w = opts.paper.oriented().w;
    Layout { sheets: layout.sheets.iter().map(|s| Sheet { placements: s.placements.iter().map(|p| Placement { x: w - p.x - p.w, ..p.clone() }).collect() }).collect() }
}

/// One magnet design to print `quantity` times.
#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    pub id: u64,
    pub size: SizeMm,
    pub quantity: u32,
}

/// One printed copy on a sheet. x, y, w, h are the trim box (without bleed).
#[derive(Clone, Debug, PartialEq)]
pub struct Placement {
    pub item: u64,
    pub copy: u32,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    /// Turned 90° clockwise to fit.
    pub rotated: bool,
    /// Placed by hand: auto layout keeps it where it is.
    pub locked: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Sheet {
    pub placements: Vec<Placement>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Layout {
    pub sheets: Vec<Sheet>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Issue {
    /// Two magnets (with bleed) overlap.
    Overlap { sheet: usize, a: usize, b: usize },
    /// A magnet (with bleed) is outside the printable area.
    OutsidePrintable { sheet: usize, index: usize },
    /// Gap smaller than the spacing option.
    TooClose { sheet: usize, a: usize, b: usize },
    /// An item does not fit on the paper at all, even turned.
    TooBig { item: u64 },
}

/// Packs every copy of every item onto as few sheets as possible (shelf/guillotine packing,
/// mixed sizes, optional rotation). Different sizes may share a sheet.
pub fn auto_layout(items: &[Item], opts: &LayoutOptions) -> Layout {
    layout::auto_layout(items, opts)
}

/// How many magnets of one size fit on one sheet, and whether turned.
pub fn fit_count(size: SizeMm, opts: &LayoutOptions) -> (u32, bool) {
    layout::fit_count(size, opts)
}

/// Share of the usable area covered by magnets (trim boxes), 0..1, for one sheet.
pub fn utilisation(sheet: &Sheet, opts: &LayoutOptions) -> f32 {
    layout::utilisation(sheet, opts)
}

/// Checks a (possibly hand-edited) layout.
pub fn validate(layout: &Layout, opts: &LayoutOptions) -> Vec<Issue> {
    layout::validate(layout, opts)
}

/// Supplies the finished magnet artwork (frame, photo, text), already cropped to the magnet
/// INCLUDING bleed, at the requested pixel size. Called from several threads.
pub trait ArtSource: Sync {
    fn art(&self, item: u64, w_px: u32, h_px: u32) -> Option<image::RgbImage>;
    /// A small caption printed under the magnet (file name, guest number), only where there
    /// is free room for it. `None` = no caption.
    fn label(&self, item: u64) -> Option<String> {
        let _ = item;
        None
    }
}

/// Renders one sheet as an image at `dpi` (white paper, magnets, marks, cut lines, numbers).
pub fn render_sheet(layout: &Layout, sheet: usize, opts: &LayoutOptions, dpi: f32, art: &dyn ArtSource) -> image::RgbImage {
    render::render_sheet(layout, sheet, opts, dpi, art)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SheetFormat {
    Jpeg,
    Png,
    Tiff,
}

/// One PDF, one page per sheet, pages exactly the paper size (no scaling).
/// `progress(done, total)` is called after each page.
pub fn export_pdf(layout: &Layout, opts: &LayoutOptions, dpi: f32, art: &dyn ArtSource, path: &Path, progress: &(dyn Fn(usize, usize) + Sync)) -> std::io::Result<()> {
    export::export_pdf(layout, opts, dpi, art, path, progress)
}

/// One image file per sheet in `dir` named "<stem> sheet NN.<ext>", with the DPI stored.
pub fn export_sheets(layout: &Layout, opts: &LayoutOptions, dpi: f32, art: &dyn ArtSource, dir: &Path, stem: &str, format: SheetFormat, progress: &(dyn Fn(usize, usize) + Sync)) -> std::io::Result<Vec<PathBuf>> {
    export::export_sheets(layout, opts, dpi, art, dir, stem, format, progress)
}

#[derive(Clone, Debug, PartialEq)]
pub struct PrinterInfo {
    pub name: String,
    pub is_default: bool,
}

/// Printers installed on this PC.
pub fn printers() -> Vec<PrinterInfo> {
    #[cfg(windows)]
    {
        win::printers()
    }
    #[cfg(not(windows))]
    {
        Vec::new()
    }
}

/// Printer correction from a test print: the printer's offset and its real scale.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Calibration {
    pub offset_x: f32,
    pub offset_y: f32,
    /// Measured length / expected length of the 100 mm test lines (1.0 = exact).
    pub scale_x: f32,
    pub scale_y: f32,
    /// Turn the whole sheet by this many degrees (clockwise), for a printer that feeds crooked.
    pub rotation_deg: f32,
}

impl Default for Calibration {
    fn default() -> Self {
        Self { offset_x: 0.0, offset_y: 0.0, scale_x: 1.0, scale_y: 1.0, rotation_deg: 0.0 }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct PrintJob {
    pub printer: String,
    pub copies: u32,
    /// Only these sheets; empty = all.
    pub sheets: Vec<usize>,
    pub calibration: Calibration,
    pub dpi: f32,
    pub document_name: String,
    /// Ask the printer for two-sided printing, flipped on the long edge.
    pub duplex: bool,
}

/// Prints at exactly 100%: one millimetre on the layout is one millimetre on paper,
/// corrected by the calibration. Blocks; run it on a worker thread.
pub fn print(layout: &Layout, opts: &LayoutOptions, art: &dyn ArtSource, job: &PrintJob, progress: &(dyn Fn(usize, usize) + Sync)) -> Result<(), String> {
    #[cfg(windows)]
    {
        win::print(layout, opts, art, job, progress)
    }
    #[cfg(not(windows))]
    {
        let _ = (layout, opts, art, job, progress);
        Err("Printing is only supported on Windows".to_string())
    }
}

/// A calibration sheet: 100 mm rulers in both directions, a 10 mm grid and corner marks.
pub fn test_sheet(paper: &Paper, dpi: f32) -> image::RgbImage {
    render::test_sheet(paper, dpi)
}

/// Prints the calibration sheet without any correction.
pub fn print_test_sheet(printer: &str, paper: &Paper) -> Result<(), String> {
    #[cfg(windows)]
    {
        win::print_test_sheet(printer, paper)
    }
    #[cfg(not(windows))]
    {
        let _ = (printer, paper);
        Err("Printing is only supported on Windows".to_string())
    }
}

/// The part of the paper the printer cannot print on, in mm: top, right, bottom, left, for this
/// printer with this paper and orientation. Only reads the printer's capabilities (nothing is
/// printed). Blocks a little; call it on a worker thread. `None` when unknown.
pub fn printable_area(printer: &str, paper: &Paper) -> Option<[f32; 4]> {
    #[cfg(windows)]
    {
        win::printable_area(printer, paper)
    }
    #[cfg(not(windows))]
    {
        let _ = (printer, paper);
        None
    }
}
