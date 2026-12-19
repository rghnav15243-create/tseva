//! The magnet project: its magnets, settings, frames and the files they are saved in.
//! Everything is plain JSON in `<data>/magnets/`, written to a temp file and renamed, so a
//! crash or power cut never leaves half a file.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub const PRESETS: [(&str, f32, f32); 6] = [("7.4 × 10.5 cm (8 per A4)", 74.0, 105.0), ("5 × 5 cm", 50.0, 50.0), ("5 × 7 cm", 50.0, 70.0), ("6.5 × 9 cm", 65.0, 90.0), ("7 × 7 cm", 70.0, 70.0), ("8 × 8 cm", 80.0, 80.0)];

/// Magnet size and print quality; the project's default, or one magnet's own.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct Settings {
    /// Width and height as typed (mm); `landscape` decides which is the long side.
    pub w: f32,
    pub h: f32,
    pub landscape: bool,
    pub aspect_lock: bool,
    pub dpi: f32,
    pub bleed: f32,
    pub safe: f32,
    pub radius: f32,
    pub bg: [u8; 3],
    /// Outline of the magnet besides the corner radius.
    pub shape: ShapeKind,
    /// The PNG whose alpha is the die-line (`ShapeKind::Mask`).
    pub mask_path: String,
}

/// The magnet's outline: rectangle (rounded when `radius` > 0), circle or ellipse, or a PNG die-line.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum ShapeKind {
    #[default]
    Rect,
    Ellipse,
    Mask,
}

impl Default for Settings {
    fn default() -> Self {
        Self { w: 74.0, h: 105.0, landscape: false, aspect_lock: false, dpi: 300.0, bleed: 0.0, safe: 3.0, radius: 0.0, bg: [255, 255, 255], shape: ShapeKind::Rect, mask_path: String::new() }
    }
}

impl Settings {
    /// Finished (trim) size in mm, turned to portrait or landscape.
    pub fn size(&self) -> (f32, f32) {
        let (a, b) = (self.w.max(1.0), self.h.max(1.0));
        let (long, short) = (a.max(b), a.min(b));
        if self.landscape { (long, short) } else { (short, long) }
    }

    /// Pixel size of the trim area at the DPI.
    pub fn px(&self) -> (u32, u32) {
        let (w, h) = self.size();
        (mm_px(w, self.dpi), mm_px(h, self.dpi))
    }

    pub fn describe(&self) -> String {
        let (w, h) = self.size();
        let (pw, ph) = self.px();
        format!("{:.1} × {:.1} cm, {pw} × {ph} px at {:.0} DPI", w / 10.0, h / 10.0, self.dpi)
    }
}

pub fn mm_px(mm: f32, dpi: f32) -> u32 {
    ((mm / 25.4 * dpi).round() as u32).max(1)
}

/// Where the picture sits in its photo area. The centre is a point of the (turned) photo,
/// 0..1; zoom 1 fills the area, more zooms in.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
#[serde(default)]
pub struct Crop {
    pub cx: f32,
    pub cy: f32,
    pub zoom: f32,
    /// Quarter turns clockwise, 0..3.
    pub rot: u8,
    pub flip: bool,
    /// Whole photo inside the area (bars show the background) instead of filling it.
    pub fit: bool,
    /// Whole photo stretched to the area (distorts it); wins over `fit`'s bars.
    pub stretch: bool,
    /// Still the automatic choice (face-centred): it is redone when the faces are known.
    pub auto: bool,
}

impl Default for Crop {
    fn default() -> Self {
        Self { cx: 0.5, cy: 0.5, zoom: 1.0, rot: 0, flip: false, fit: false, stretch: false, auto: true }
    }
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Status {
    #[default]
    NeedsEditing,
    Ready,
    Approved,
}

impl Status {
    pub fn label(self) -> &'static str {
        match self {
            Status::NeedsEditing => "Needs editing",
            Status::Ready => "Ready",
            Status::Approved => "Approved",
        }
    }
    pub fn done(self) -> bool {
        self != Status::NeedsEditing
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct Magnet {
    pub uid: u64,
    pub path: String,
    pub name: String,
    /// Catalog id when the photo came from the library (0 = a loose file).
    pub photo_id: i64,
    /// The photo's Edit settings when it was added (as text), so the magnet uses its edits.
    pub edit: String,
    pub crop: Crop,
    /// Library frame (by id); `None` = no frame, photo only.
    pub frame: Option<u64>,
    /// A private copy of a frame (after Detach).
    pub detached: Option<Frame>,
    pub settings: Option<Settings>,
    /// Text for the {name} token; empty = the file name.
    pub caption: String,
    pub qty: u32,
    pub status: Status,
    pub printed: bool,
    /// Warnings the user chose to ignore (their keys).
    pub ignored: Vec<String>,
    /// Guest number (event mode); 0 = none.
    pub num: u32,
    /// When the photo was taken or arrived (ms since 1970).
    pub shot_ms: u64,
    /// 0 = not looked at, 1 = in the print queue, 2 = skipped.
    pub decision: u8,
    /// How many times it has been printed.
    pub printed_n: u32,
    /// When it was last printed (s since 1970).
    pub printed_at: u64,
    /// The guest has picked the magnet up.
    pub collected: bool,
    /// Photos of one burst share this number (0 = not in a burst).
    pub burst: u32,
    /// A burst photo that was not picked as the best (still reachable).
    pub hidden: bool,
    /// How good the photo looks (smiles, open eyes, sharp); 0 = unknown.
    pub score: f32,
    /// The order it belongs to (a client order id); empty = the guest number.
    pub order: String,
    /// The event it belongs to when one project holds several; empty = the project's.
    pub ev_tag: String,
    /// Where it came from: empty = the photographer, "Guest upload", "Card".
    pub source: String,
    /// Normalise the exposure when drawing.
    pub auto_exp: bool,
    /// Enlarge a low resolution photo with a sharper filter when drawing.
    pub upscale: bool,
    /// The photo is landscape after turning (picks the frame's landscape variant).
    pub land: bool,
    /// Copies of it that came out spoiled, and why.
    pub spoiled: u32,
    pub spoil_reason: String,
    /// A spoiled print is waiting to be printed again.
    pub spoil_pending: bool,
    /// The copies were set by hand (the face count must not change them).
    pub qty_manual: bool,
    /// What the guest chose on the guest screen: 0 nothing, 1 approved, 2 wants a retake.
    pub guest_choice: u8,
    /// Photos (path, edits) for the photo areas after the first, in order; a missing one
    /// shows the main photo.
    pub extra: Vec<(String, String)>,
}

impl Default for Magnet {
    fn default() -> Self {
        Self {
            uid: 0,
            path: String::new(),
            name: String::new(),
            photo_id: 0,
            edit: String::new(),
            crop: Crop::default(),
            frame: None,
            detached: None,
            settings: None,
            caption: String::new(),
            qty: 1,
            status: Status::NeedsEditing,
            printed: false,
            ignored: Vec::new(),
            num: 0,
            shot_ms: 0,
            decision: 0,
            printed_n: 0,
            printed_at: 0,
            collected: false,
            burst: 0,
            hidden: false,
            score: 0.0,
            order: String::new(),
            ev_tag: String::new(),
            source: String::new(),
            auto_exp: false,
            upscale: false,
            land: false,
            spoiled: 0,
            spoil_reason: String::new(),
            spoil_pending: false,
            qty_manual: false,
            extra: Vec::new(),
            guest_choice: 0,
        }
    }
}

impl Magnet {
    pub fn new(uid: u64, path: &Path) -> Self {
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        Self { uid, path: path.to_string_lossy().into_owned(), name, ..Default::default() }
    }

    pub fn stem(&self) -> String {
        Path::new(&self.name).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default()
    }

    /// A key for everything that decides which pixels the photo has (not the crop).
    pub fn photo_key(&self) -> PhotoKey {
        PhotoKey { path: self.path.clone(), edit: self.edit.clone() }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct PhotoKey {
    pub path: String,
    pub edit: String,
}

// ------------------------------------------------------------------ frames

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(tag = "t")]
pub enum Kind {
    /// Where the photo goes.
    Photo { radius: f32 },
    /// A PNG (with transparency) such as a logo or a whole frame overlay.
    Image { path: String },
    Text { text: String, size: f32, color: [u8; 3], align: u8, bold: bool },
    /// Rectangle, rounded rectangle or border (no fill, a width).
    Rect { fill: Option<[u8; 3]>, stroke: [u8; 3], width: f32, radius: f32, inside: bool },
    Shadow { color: [u8; 3], blur: f32, dx: f32, dy: f32, radius: f32 },
    /// A drawn shape: see `shapes::SHAPE_NAMES`. `dash` 0 solid, 1 dashed, 2 dotted.
    Shape { shape: u8, points: u8, fill: Option<[u8; 3]>, stroke: [u8; 3], width: f32, dash: u8, rot: f32 },
    /// A border along the layer's edge: see `shapes::BORDER_NAMES`.
    Border { style: u8, color: [u8; 3], color2: [u8; 3], width: f32, inset: f32, radius: f32, seed: u32 },
    /// Shapes sprinkled over the layer's box, never over the photo area.
    /// A built-in picture from the element library (see `elements::BUILTIN`).
    Element { name: String, color: [u8; 3], color2: [u8; 3] },
    Scatter { shape: u8, count: u16, min: f32, max: f32, rot: f32, color: [u8; 3], seed: u32 },
}

impl Kind {
    pub fn label(&self) -> &'static str {
        match self {
            Kind::Photo { .. } => "Photo",
            Kind::Image { .. } => "Image",
            Kind::Text { .. } => "Text",
            Kind::Rect { .. } => "Rectangle",
            Kind::Shadow { .. } => "Shadow",
            Kind::Shape { .. } => "Shape",
            Kind::Border { .. } => "Border",
            Kind::Scatter { .. } => "Scatter",
            Kind::Element { .. } => "Element",
        }
    }
}

/// One layer of a frame; positions are mm from the magnet's top-left trim corner.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Layer {
    pub name: String,
    pub kind: Kind,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub locked: bool,
    pub visible: bool,
    pub opacity: f32,
    /// Text effects.
    #[serde(default)]
    pub fx: Fx,
    /// Font name from `fonts` (empty = the default font).
    #[serde(default)]
    pub font: String,
    /// Layers with the same non-zero number move and align together.
    #[serde(default)]
    pub group: u32,
}

/// Text effects of a layer (mm).
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
#[serde(default)]
pub struct Fx {
    pub outline: f32,
    pub outline_color: [u8; 3],
    /// Extra space between letters.
    pub spacing: f32,
    /// Line height as a multiple of the font's own (0 = normal).
    pub line: f32,
    /// Drop shadow: distance (0 = none), blur and colour.
    pub shadow: f32,
    pub shadow_blur: f32,
    pub shadow_color: [u8; 3],
    /// Glow around the shape or letters: radius (0 = none) and colour.
    pub glow: f32,
    pub glow_color: [u8; 3],
    /// Text on an arc: degrees the line spans (0 = straight, minus = curved down).
    pub arc: f32,
}

impl Default for Fx {
    fn default() -> Self {
        Self { outline: 0.0, outline_color: [255, 255, 255], spacing: 0.0, line: 0.0, shadow: 0.0, shadow_blur: 1.0, shadow_color: [0, 0, 0], glow: 0.0, glow_color: [255, 240, 150], arc: 0.0 }
    }
}

impl Layer {
    pub fn new(name: &str, kind: Kind, x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { name: name.into(), kind, x, y, w, h, locked: false, visible: true, opacity: 1.0, fx: Fx::default(), font: String::new(), group: 0 }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Frame {
    pub id: u64,
    pub name: String,
    pub category: String,
    pub layers: Vec<Layer>,
    /// Size (mm) the frame was drawn for; other sizes scale it.
    pub design: (f32, f32),
    /// The frame to use instead when the photo is landscape.
    #[serde(default)]
    pub landscape_variant: Option<u64>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct FrameLib {
    pub frames: Vec<Frame>,
    pub next_id: u64,
}

impl FrameLib {
    pub fn get(&self, id: u64) -> Option<&Frame> {
        self.frames.iter().find(|f| f.id == id)
    }
    pub fn get_mut(&mut self, id: u64) -> Option<&mut Frame> {
        self.frames.iter_mut().find(|f| f.id == id)
    }
    pub fn add(&mut self, mut f: Frame) -> u64 {
        self.next_id = self.next_id.max(self.frames.iter().map(|f| f.id).max().unwrap_or(0)) + 1;
        f.id = self.next_id;
        self.frames.push(f);
        self.next_id
    }
    pub fn categories(&self) -> Vec<String> {
        let mut c: Vec<String> = self.frames.iter().map(|f| f.category.clone()).collect();
        c.sort();
        c.dedup();
        c
    }

    pub fn load(dir: &Path) -> Self {
        let mut lib: FrameLib = read_json(&dir.join("frames.json")).unwrap_or_default();
        if lib.frames.is_empty() {
            lib = Self::builtin();
        }
        lib
    }

    pub fn save(&self, dir: &Path) {
        write_json(&dir.join("frames.json"), self);
    }

    /// The frames every installation starts with.
    pub fn builtin() -> Self {
        let mut lib = FrameLib::default();
        let design = (50.0, 70.0);
        let photo = |x: f32, y: f32, w: f32, h: f32, r: f32| Layer::new("Photo", Kind::Photo { radius: r }, x, y, w, h);
        let text = |s: &str, size: f32, color: [u8; 3], y: f32, h: f32| {
            Layer::new(&s.replace(['{', '}'], ""), Kind::Text { text: s.into(), size, color, align: 1, bold: false }, 3.0, y, 44.0, h)
        };
        lib.add(Frame {
            id: 0,
            name: "White border".into(),
            category: "Simple".into(),
            design,
            landscape_variant: None,
            layers: vec![
                Layer::new("Background", Kind::Rect { fill: Some([255, 255, 255]), stroke: [255, 255, 255], width: 0.0, radius: 0.0, inside: true }, -5.0, -5.0, 60.0, 80.0),
                photo(3.0, 3.0, 44.0, 64.0, 0.0),
            ],
        });
        lib.add(Frame {
            id: 0,
            name: "Polaroid".into(),
            category: "Simple".into(),
            design,
            landscape_variant: None,
            layers: vec![
                Layer::new("Background", Kind::Rect { fill: Some([250, 250, 247]), stroke: [250, 250, 247], width: 0.0, radius: 0.0, inside: true }, -5.0, -5.0, 60.0, 80.0),
                Layer::new("Shadow", Kind::Shadow { color: [0, 0, 0], blur: 1.5, dx: 0.0, dy: 0.5, radius: 0.0 }, 3.0, 3.0, 44.0, 50.0),
                photo(3.0, 3.0, 44.0, 50.0, 0.0),
                text("{name}", 4.0, [60, 60, 60], 56.0, 8.0),
                text("{event}", 2.6, [120, 120, 120], 62.0, 5.0),
            ],
        });
        lib.add(Frame {
            id: 0,
            name: "Rounded dark".into(),
            category: "Modern".into(),
            design,
            landscape_variant: None,
            layers: vec![
                Layer::new("Background", Kind::Rect { fill: Some([28, 28, 30]), stroke: [28, 28, 30], width: 0.0, radius: 0.0, inside: true }, -5.0, -5.0, 60.0, 80.0),
                photo(4.0, 4.0, 42.0, 54.0, 3.0),
                text("{name}", 4.2, [240, 240, 240], 60.0, 6.0),
                Layer::new("Border", Kind::Rect { fill: None, stroke: [200, 170, 90], width: 0.5, radius: 2.0, inside: true }, 1.5, 1.5, 47.0, 67.0),
            ],
        });
        lib.add(Frame {
            id: 0,
            name: "Thin line".into(),
            category: "Modern".into(),
            design,
            landscape_variant: None,
            layers: vec![photo(0.0, 0.0, 50.0, 70.0, 0.0), Layer::new("Border", Kind::Rect { fill: None, stroke: [255, 255, 255], width: 0.8, radius: 0.0, inside: true }, 2.5, 2.5, 45.0, 65.0)],
        });
        lib
    }
}

// ------------------------------------------------------------------ project

/// Sheet layout choices kept with the project.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct LayoutCfg {
    pub paper: String,
    pub landscape: bool,
    pub margins: [f32; 4],
    pub spacing: f32,
    pub allow_rotate: bool,
    /// (rows, cols); (0, 0) = automatic.
    pub grid: (u32, u32),
    pub center: bool,
    pub crop_marks: bool,
    pub cut_lines: bool,
    pub numbering: bool,
    /// How the cells are decided on the Print screen.
    pub mode: PageMode,
    /// The Margins box is ticked (even when all margins are 0).
    pub margins_on: bool,
    /// Print the file name / guest number under each cell (where there is room).
    pub filename: bool,
    /// Width and height (mm) of the Custom paper, or of the Roll: width and cut length.
    pub custom_w: f32,
    pub custom_h: f32,
    /// Registration crosses at the sheet corners and edges, where there is room.
    pub reg_ticks: bool,
    /// Print a back design on the reverse.
    pub back_on: bool,
    pub back_frame: Option<u64>,
    /// The printer prints on both sides itself (long edge); else the backs are printed in a second pass.
    pub duplex: bool,
    /// The magnet that is cut into puzzle pieces (0 = the first).
    pub puzzle_uid: u64,
}

/// What decides the size of a cell on the sheet.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum PageMode {
    /// Cells are the magnet size, packed automatically.
    #[default]
    CellSize,
    /// Rows x columns; the magnet size follows the cell.
    Tile,
    /// One magnet fills the page.
    One,
    /// One magnet cut into rows x columns pieces printed as consecutive cells.
    Puzzle,
}

/// Usable paper area (mm) after the margins, as (w, h).
pub fn usable_mm(paper_w: f32, paper_h: f32, margins: [f32; 4]) -> (f32, f32) {
    ((paper_w - margins[1] - margins[3]).max(1.0), (paper_h - margins[0] - margins[2]).max(1.0))
}

/// Size of one cell when the usable area is cut into rows x cols with `spacing` between them.
pub fn tile_cell(usable: (f32, f32), rows: u32, cols: u32, spacing: f32) -> (f32, f32) {
    let (r, c) = (rows.max(1) as f32, cols.max(1) as f32);
    (((usable.0 - spacing * (c - 1.0)) / c).max(1.0), ((usable.1 - spacing * (r - 1.0)) / r).max(1.0))
}

impl LayoutCfg {
    /// 7.4 x 10.5 cm magnets, 8 per A4, edge to edge (borderless printing, e.g. Epson L8050).
    pub fn eight_per_a4() -> Self {
        Self { paper: "A4".into(), landscape: false, margins: [0.0; 4], spacing: 0.0, allow_rotate: true, grid: (0, 0), center: true, crop_marks: false, cut_lines: true, numbering: false, mode: PageMode::CellSize, margins_on: false, filename: false, custom_w: 100.0, custom_h: 150.0, reg_ticks: false, back_on: false, back_frame: None, duplex: false, puzzle_uid: 0 }
    }
}

impl Default for LayoutCfg {
    fn default() -> Self {
        Self::eight_per_a4()
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct Project {
    pub name: String,
    pub settings: Settings,
    pub default_frame: Option<u64>,
    pub event: String,
    pub date: String,
    /// How {date} shows on frames: dd, mm, yy, yyyy.
    pub date_fmt: String,
    pub magnets: Vec<Magnet>,
    pub next_uid: u64,
    pub layout: LayoutCfg,
    pub hot_folder: String,
    pub auto_print: bool,
    pub ev: EventCfg,
    /// A .cube 3D LUT applied to every photo of the project.
    pub lut_path: String,
}

/// One printed batch, for the event report.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(default)]
pub struct PrintLog {
    pub t: u64,
    pub magnets: u32,
    pub sheets: u32,
    pub reprint: bool,
    /// Magnets that came out, spares and house cards included.
    pub slots: u32,
    pub printer: String,
}

/// Everything about a live event that has to survive a crash.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct EventCfg {
    /// The event is running (so it can be resumed after a restart).
    pub on: bool,
    pub folder: String,
    /// Name and settings text of the look applied to every new photo.
    pub look: String,
    pub look_text: String,
    pub paper_loaded: u32,
    pub paper_used: u32,
    pub next_num: u32,
    pub low_power: bool,
    pub big: bool,
    pub price: f32,
    pub show_price: bool,
    pub cutter: String,
    pub started: u64,
    pub log: Vec<PrintLog>,
    pub reprints: u32,
    pub second: bool,
    pub monitor: u32,
    pub made: u32,
    /// A guest's copies go on one sheet when they fit.
    pub keep_orders: bool,
    /// Empty slots of a partial sheet: 0 leave, 1 house card, 2 spares, 3 ask.
    pub fill_mode: u8,
    /// The house card: 0 a logo picture, 1 a QR code.
    pub house_kind: u8,
    pub house_logo: String,
    pub house_text: String,
    /// More folders to watch (a network share another laptop drops into).
    pub watch: Vec<String>,
    /// Copies = number of faces found, at most `face_max`.
    pub face_copies: bool,
    pub face_max: u32,
    /// Enlarge photos that have too few pixels.
    pub auto_upscale: bool,
    /// The guest screen asks the guest to approve the photo.
    pub kiosk_approve: bool,
    pub printers: Vec<PrinterRole>,
    /// 0 one printer, 1 by size, 2 take turns, 3 least busy.
    pub policy: u8,
    pub cost_paper: f32,
    pub cost_blank: f32,
    pub cost_ink: f32,
    /// Dark booth mode: dark theme, everything but the live picture dimmed.
    pub booth: bool,
    /// Text on the gallery pictures.
    pub wm_text: String,
}

/// A printer that takes part in the event, and what it is for.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(default)]
pub struct PrinterRole {
    pub name: String,
    /// Magnet size (mm) this printer is for; 0 = any size.
    pub w: f32,
    pub h: f32,
    /// The paper loaded in it; failover only goes to a printer with the same paper.
    pub paper: String,
}

impl Default for EventCfg {
    fn default() -> Self {
        Self { on: false, folder: String::new(), look: String::new(), look_text: String::new(), paper_loaded: 0, paper_used: 0, next_num: 1, low_power: false, big: false, price: 0.0, show_price: false, cutter: String::new(), started: 0, log: Vec::new(), reprints: 0, second: false, monitor: 1, made: 0, keep_orders: true, fill_mode: 3, house_kind: 1, house_logo: String::new(), house_text: String::new(), watch: Vec::new(), face_copies: false, face_max: 4, auto_upscale: true, kiosk_approve: false, printers: Vec::new(), policy: 0, cost_paper: 0.0, cost_blank: 0.0, cost_ink: 0.0, booth: false, wm_text: String::new() }
    }
}

/// A cutter: the size and shape of the cut-out magnet.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(default)]
pub struct Cutter {
    pub name: String,
    pub w: f32,
    pub h: f32,
    /// 0 = square, 1 = round, 2 = rounded corners.
    pub shape: u8,
    pub radius: f32,
}

impl Cutter {
    pub fn builtin() -> Vec<Cutter> {
        vec![
            Cutter { name: "50 x 50 square, 3 mm corners".into(), w: 50.0, h: 50.0, shape: 2, radius: 3.0 },
            Cutter { name: "58 mm round".into(), w: 58.0, h: 58.0, shape: 1, radius: 29.0 },
            Cutter { name: "50 x 70".into(), w: 50.0, h: 70.0, shape: 0, radius: 0.0 },
        ]
    }
}

/// What the setup card remembers for the next event.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(default)]
pub struct EventSetup {
    pub event: String,
    pub frame: Option<u64>,
    pub settings: Settings,
    pub cfg: EventCfg,
    pub printer: String,
    pub auto_print: bool,
}

impl Default for Project {
    fn default() -> Self {
        Self {
            name: "Untitled".into(),
            settings: Settings::default(),
            default_frame: None,
            event: String::new(),
            date: today(),
            date_fmt: "dd.mm.yy".into(),
            magnets: Vec::new(),
            next_uid: 1,
            layout: LayoutCfg::default(),
            hot_folder: String::new(),
            auto_print: false,
            ev: EventCfg::default(),
            lut_path: String::new(),
        }
    }
}

impl Project {
    pub fn index(&self, uid: u64) -> Option<usize> {
        self.magnets.iter().position(|m| m.uid == uid)
    }
    pub fn get(&self, uid: u64) -> Option<&Magnet> {
        self.magnets.iter().find(|m| m.uid == uid)
    }
    pub fn get_mut(&mut self, uid: u64) -> Option<&mut Magnet> {
        self.magnets.iter_mut().find(|m| m.uid == uid)
    }
    pub fn settings_of(&self, m: &Magnet) -> Settings {
        m.settings.clone().unwrap_or_else(|| self.settings.clone())
    }
    /// Adds a photo with the project's default frame; returns its uid.
    pub fn add(&mut self, path: &Path, photo_id: i64, edit: String) -> u64 {
        let uid = self.next_uid.max(self.magnets.iter().map(|m| m.uid).max().unwrap_or(0) + 1);
        self.next_uid = uid + 1;
        let mut m = Magnet::new(uid, path);
        m.photo_id = photo_id;
        m.edit = edit;
        m.frame = self.default_frame;
        self.magnets.push(m);
        uid
    }
    pub fn counts(&self) -> (usize, usize) {
        let done = self.magnets.iter().filter(|m| m.status.done()).count();
        (self.magnets.len(), done)
    }
}

pub fn unix_secs() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

pub fn unix_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

/// Seconds to add to UTC to get local time.
pub fn local_offset_secs() -> i64 {
    #[cfg(windows)]
    {
        #[repr(C)]
        struct Tzi {
            bias: i32,
            _a: [u16; 32],
            _b: [u16; 8],
            std_bias: i32,
            _c: [u16; 32],
            _d: [u16; 8],
            dl_bias: i32,
        }
        extern "system" {
            fn GetTimeZoneInformation(p: *mut Tzi) -> u32;
        }
        // SAFETY: plain Win32 call that fills a struct of the documented layout.
        unsafe {
            let mut t: Tzi = std::mem::zeroed();
            let r = GetTimeZoneInformation(&mut t);
            let extra = match r {
                1 => t.std_bias,
                2 => t.dl_bias,
                _ => 0,
            };
            -((t.bias + extra) as i64) * 60
        }
    }
    #[cfg(not(windows))]
    {
        0
    }
}

/// Local clock seconds for a time since 1970.
pub fn local_secs(t: u64) -> i64 {
    t as i64 + local_offset_secs()
}

/// Hour of the day (0..23) of a time since 1970, local.
pub fn local_hour(t: u64) -> u32 {
    (local_secs(t).rem_euclid(86400) / 3600) as u32
}

pub fn today() -> String {
    let secs = local_secs(unix_secs());
    let (y, m, d) = civil(secs.div_euclid(86400));
    format!("{y:04}-{m:02}-{d:02}")
}

/// `date` (2026-10-27 or 27.10.2026) written the way `fmt` says (dd.mm.yy -> 27.10.26).
pub fn format_date(date: &str, fmt: &str) -> String {
    let parts: Vec<&str> = date.split(['-', '.', '/']).collect();
    let nums: Vec<u32> = parts.iter().filter_map(|p| p.trim().parse().ok()).collect();
    if nums.len() != 3 || fmt.is_empty() {
        return date.to_string();
    }
    let (y, m, d) = if parts[0].len() == 4 { (nums[0], nums[1], nums[2]) } else { (if nums[2] < 100 { 2000 + nums[2] } else { nums[2] }, nums[1], nums[0]) };
    fmt.replace("yyyy", &format!("{y:04}")).replace("yy", &format!("{:02}", y % 100)).replace("dd", &format!("{d:02}")).replace("mm", &format!("{m:02}"))
}

/// Date of a day number since 1970-01-01 (Gregorian).
fn civil(z: i64) -> (i64, i64, i64) {
    let z = z + 719468;
    let era = z.div_euclid(146097);
    let doe = z.rem_euclid(146097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}

// ------------------------------------------------------------------ files

pub fn dir(data: &Path) -> PathBuf {
    data.join("magnets")
}

fn safe_name(name: &str) -> String {
    let s: String = name.chars().map(|c| if c.is_alphanumeric() || " -_().".contains(c) { c } else { '_' }).collect();
    let s = s.trim().to_string();
    if s.is_empty() { "Untitled".into() } else { s }
}

pub fn project_path(data: &Path, name: &str) -> PathBuf {
    dir(data).join("projects").join(format!("{}.json", safe_name(name)))
}

pub fn template_path(data: &Path, name: &str) -> PathBuf {
    dir(data).join("templates").join(format!("{}.json", safe_name(name)))
}

pub fn read_json<T: for<'a> Deserialize<'a>>(p: &Path) -> Option<T> {
    serde_json::from_slice(&std::fs::read(p).ok()?).ok()
}

/// Writes next to the file, then renames: the old file stays whole until the new one is.
pub fn write_json<T: Serialize>(p: &Path, v: &T) -> bool {
    let Ok(text) = serde_json::to_vec_pretty(v) else { return false };
    if let Some(d) = p.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    let tmp = p.with_extension("json.tmp");
    std::fs::write(&tmp, text).is_ok() && std::fs::rename(&tmp, p).is_ok()
}

pub fn save_project(data: &Path, p: &Project) -> bool {
    write_json(&project_path(data, &p.name), p)
}

pub fn load_project(path: &Path) -> Option<Project> {
    read_json(path)
}

/// Saved projects, newest first.
pub fn list(data: &Path, sub: &str) -> Vec<(String, PathBuf)> {
    let Ok(rd) = std::fs::read_dir(dir(data).join(sub)) else { return Vec::new() };
    let mut v: Vec<(std::time::SystemTime, String, PathBuf)> = rd
        .filter_map(|e| e.ok())
        .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
        .map(|e| (e.metadata().and_then(|m| m.modified()).unwrap_or(std::time::UNIX_EPOCH), e.path().file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default(), e.path()))
        .collect();
    v.sort_by(|a, b| b.0.cmp(&a.0));
    v.into_iter().map(|(_, n, p)| (n, p)).collect()
}

/// Print settings that outlive projects: calibration per printer, presets, histories.
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct Prefs {
    pub last_project: String,
    pub printer: String,
    pub calibration: HashMap<String, [f32; 4]>,
    /// Sheet rotation per printer, degrees.
    pub calib_rot: HashMap<String, f32>,
    /// The ICC profile chosen for each printer.
    pub icc: HashMap<String, String>,
    pub copies: u32,
    pub export_dir: String,
    pub print_presets: Vec<(String, LayoutCfg)>,
    pub history: Vec<HistoryEntry>,
    pub exports: Vec<ExportEntry>,
    pub thumb: f32,
    pub cutters: Vec<Cutter>,
    pub last_event: Option<EventSetup>,
    /// The operator PIN as "salt$hash" (never the PIN itself).
    pub pin: String,
    /// Remapped event keys: action id -> key name.
    pub keys: HashMap<String, String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct HistoryEntry {
    pub when: String,
    pub project: String,
    pub printer: String,
    pub sheets: Vec<usize>,
    pub copies: u32,
    pub ok: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct ExportEntry {
    pub when: String,
    pub project: String,
    pub what: String,
    pub folder: String,
}

impl Prefs {
    pub fn load(data: &Path) -> Self {
        let mut p: Prefs = read_json(&dir(data).join("prefs.json")).unwrap_or_default();
        if p.copies == 0 {
            p.copies = 1;
        }
        if p.thumb < 80.0 {
            p.thumb = 170.0;
        }
        p
    }
    pub fn save(&self, data: &Path) {
        write_json(&dir(data).join("prefs.json"), self);
    }
}

/// "2026-12-19 14:05" for a time since 1970.
pub fn stamp(t: u64) -> String {
    let secs = local_secs(t);
    let (y, m, d) = civil(secs.div_euclid(86400));
    format!("{y:04}-{m:02}-{d:02} {:02}:{:02}", secs.rem_euclid(86400) / 3600, secs.rem_euclid(3600) / 60)
}

pub fn now_stamp() -> String {
    let secs = local_secs(unix_secs());
    format!("{} {:02}:{:02}", today(), secs.rem_euclid(86400) / 3600, secs.rem_euclid(3600) / 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn magnets_eight_per_a4() {
        let c = LayoutCfg::eight_per_a4();
        let mut paper = tseva_print::Paper::presets().into_iter().find(|p| p.name == c.paper).unwrap();
        paper.margins = c.margins;
        let o = tseva_print::LayoutOptions { paper, spacing: c.spacing, bleed: Settings::default().bleed, allow_rotate: c.allow_rotate, grid: None, center: c.center, crop_marks: false, cut_lines: true, numbering: false, shape: tseva_print::Shape::Rect, reg_ticks: false };
        let (w, h) = Settings::default().size();
        assert_eq!(tseva_print::fit_count(tseva_print::SizeMm { w, h }, &o).0, 8);
        let l = tseva_print::auto_layout(&[tseva_print::Item { id: 1, size: tseva_print::SizeMm { w, h }, quantity: 16 }], &o);
        assert_eq!(l.sheets.len(), 2);
        assert!(tseva_print::validate(&l, &o).is_empty());
    }

    #[test]
    fn tile_cell_math() {
        let (w, h) = tile_cell(usable_mm(210.0, 297.0, [0.0; 4]), 4, 2, 0.0);
        assert!((w - 105.0).abs() < 1e-4 && (h - 74.25).abs() < 1e-4, "{w} x {h}");
        let (w, h) = tile_cell(usable_mm(210.0, 297.0, [5.0; 4]), 4, 2, 2.0);
        assert!((w - 99.0).abs() < 1e-4 && (h - 70.25).abs() < 1e-4, "{w} x {h}");
        assert_eq!(tile_cell((200.0, 100.0), 1, 1, 5.0), (200.0, 100.0));
    }

    #[test]
    fn old_project_json_loads() {
        let c: Crop = serde_json::from_str(r#"{"cx":0.4,"cy":0.5,"zoom":1.2,"rot":1,"flip":false,"fit":true,"auto":false}"#).unwrap();
        assert!(c.fit && !c.stretch);
        let l: LayoutCfg = serde_json::from_str(r#"{"paper":"A4","landscape":false,"margins":[1,1,1,1],"spacing":2.0}"#).unwrap();
        assert_eq!(l.mode, PageMode::CellSize);
        assert!(!l.filename && !l.margins_on && l.margins == [1.0; 4]);
    }

    #[test]
    fn size_and_pixels() {
        let s = Settings { w: 50.0, h: 70.0, ..Settings::default() };
        assert_eq!(s.size(), (50.0, 70.0));
        assert_eq!(s.px(), (591, 827));
        let l = Settings { landscape: true, ..s };
        assert_eq!(l.size(), (70.0, 50.0));
        assert_eq!(l.describe(), "7.0 × 5.0 cm, 827 × 591 px at 300 DPI");
    }

    #[test]
    fn date_formats() {
        assert_eq!(format_date("2026-10-27", "dd.mm.yy"), "27.10.26");
        assert_eq!(format_date("27.10.2026", "yyyy/mm/dd"), "2026/10/27");
        assert_eq!(format_date("soon", "dd.mm.yy"), "soon");
    }

    #[test]
    fn dates() {
        assert_eq!(civil(0), (1970, 1, 1));
        assert_eq!(civil(19723), (2024, 1, 1));
    }

    #[test]
    fn old_projects_without_event_fields_still_load() {
        let json = r#"{"name":"Old","magnets":[{"uid":3,"path":"a.jpg","name":"a.jpg","qty":2}]}"#;
        let p: Project = serde_json::from_str(json).unwrap();
        assert_eq!(p.magnets[0].qty, 2);
        assert_eq!(p.magnets[0].num, 0);
        assert!(!p.ev.on);
        assert_eq!(p.ev.next_num, 1);
    }

    #[test]
    fn local_hour_is_a_valid_hour() {
        assert!(local_hour(unix_secs()) < 24);
        assert_eq!(Cutter::builtin().len(), 3);
    }

    #[test]
    fn project_round_trips_and_writes_safely() {
        let dir = std::env::temp_dir().join(format!("tseva-mag-{}", std::process::id()));
        let mut p = Project { name: "Test: day/1".into(), ..Default::default() };
        p.add(Path::new("a.jpg"), 0, String::new());
        assert!(save_project(&dir, &p));
        let back = load_project(&project_path(&dir, &p.name)).unwrap();
        assert_eq!(back, p);
        assert!(!project_path(&dir, &p.name).with_extension("json.tmp").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
