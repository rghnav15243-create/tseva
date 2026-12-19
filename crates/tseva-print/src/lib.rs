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
    /// Built-in papers: A3, A4, A5, Letter, 10x15 cm, 13x18 cm.
    pub fn presets() -> Vec<Paper> {
        let p = |name: &str, w: f32, h: f32| Paper { name: name.to_string(), size: SizeMm { w, h }, landscape: false, margins: [5.0; 4] };
        vec![p("A3", 297.0, 420.0), p("A4", 210.0, 297.0), p("A5", 148.0, 210.0), p("Letter", 215.9, 279.4), p("10x15", 100.0, 150.0), p("13x18", 130.0, 180.0)]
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
}

impl Default for Calibration {
    fn default() -> Self {
        Self { offset_x: 0.0, offset_y: 0.0, scale_x: 1.0, scale_y: 1.0 }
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
