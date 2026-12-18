//! Export: a dialog like Lightroom's (location, naming, format, colour space, size, output
//! sharpening, metadata, watermark, presets, what to do afterwards) and "Export with
//! Previous", which repeats the last export's settings without asking (Ctrl+Alt+Shift+E).
//!
//! File names are worked out on the UI thread before anything is written, so name clashes
//! inside one export and "if the file exists" are settled up front; the export threads
//! never ask anything.

use super::*;
use crate::widgets;
use lumen_develop::{ColorSpace, ExportOptions, Format, HdrOut, Params, Resize, SharpenFor, TiffCompression, Watermark, WatermarkPos};
use std::path::Path;

/// Long-edge shortcuts in the size menu.
const EDGES: [u32; 5] = [6000, 4096, 2048, 1600, 1080];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum SizeMode {
    Full,
    LongEdge,
    ShortEdge,
    WidthHeight,
    Megapixels,
    Percent,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum IfExists {
    Ask,
    Unique,
    Overwrite,
    Skip,
}

#[derive(Clone, PartialEq)]
pub(super) struct ExportSettings {
    /// true: a subfolder next to each photo; false: `folder`.
    pub next_to_originals: bool,
    pub subfolder: String,
    pub folder: Option<PathBuf>,
    /// File name template: {name} {text} {seq} {seq3} {date}.
    pub template: String,
    pub custom_text: String,
    pub seq_start: u32,
    pub if_exists: IfExists,
    pub format: Format,
    pub quality: u8,
    pub limit_size: bool,
    pub max_kb: u32,
    pub bits16: bool,
    pub tiff_compression: TiffCompression,
    pub color: ColorSpace,
    pub size_mode: SizeMode,
    /// Pixels for long edge / short edge / width.
    pub size_px: u32,
    /// Height for width × height.
    pub size_h: u32,
    pub megapixels: f32,
    pub percent: f32,
    pub dont_enlarge: bool,
    pub ppi: u32,
    pub sharpen: SharpenFor,
    pub sharpen_amount: u8,
    pub all_metadata: bool,
    pub remove_location: bool,
    pub copyright: String,
    pub watermark: bool,
    pub wm_text: String,
    pub wm_size: f32,
    pub wm_opacity: f32,
    pub wm_pos: WatermarkPos,
    pub wm_padding: f32,
    pub show_after: bool,
    /// AVIF / JPEG XL / JPEG: HDR output (see `HdrOut`).
    pub hdr: HdrOut,
    /// JPEG XL: lossless.
    pub lossless: bool,
    /// DNG: with the edits applied (else the unedited photo).
    pub dng_edits: bool,
}

impl Default for ExportSettings {
    fn default() -> Self {
        Self {
            next_to_originals: true,
            subfolder: "Exported".into(),
            folder: None,
            template: "{name}".into(),
            custom_text: String::new(),
            seq_start: 1,
            if_exists: IfExists::Unique,
            format: Format::Jpeg,
            quality: 92,
            limit_size: false,
            max_kb: 500,
            bits16: false,
            tiff_compression: TiffCompression::Deflate,
            color: ColorSpace::Srgb,
            size_mode: SizeMode::Full,
            size_px: 2048,
            size_h: 2048,
            megapixels: 12.0,
            percent: 50.0,
            dont_enlarge: true,
            ppi: 300,
            sharpen: SharpenFor::Off,
            sharpen_amount: 1,
            all_metadata: true,
            remove_location: false,
            copyright: String::new(),
            watermark: false,
            wm_text: String::new(),
            wm_size: 4.0,
            wm_opacity: 0.6,
            wm_pos: WatermarkPos::BottomRight,
            wm_padding: 3.0,
            show_after: false,
            hdr: HdrOut::Off,
            lossless: false,
            dng_edits: true,
        }
    }
}

// Names used in the settings files.
const FORMATS: [(Format, &str, &str); 7] = [
    (Format::Jpeg, "jpeg", "JPEG"),
    (Format::Tiff, "tiff", "TIFF"),
    (Format::Png, "png", "PNG"),
    (Format::Avif, "avif", "AVIF"),
    (Format::Jxl, "jxl", "JPEG XL"),
    (Format::Dng, "dng", "DNG (linear)"),
    (Format::Original, "original", "Original (copy the RAW)"),
];
const HDRS: [(HdrOut, &str, &str); 3] = [(HdrOut::Off, "off", "Off (SDR)"), (HdrOut::Pq, "pq", "HDR, PQ"), (HdrOut::Hlg, "hlg", "HDR, HLG")];
const COLORS: [(ColorSpace, &str); 4] = [(ColorSpace::Srgb, "srgb"), (ColorSpace::DisplayP3, "p3"), (ColorSpace::AdobeRgb, "adobergb"), (ColorSpace::ProPhoto, "prophoto")];
const COMPRESSIONS: [(TiffCompression, &str, &str); 3] = [(TiffCompression::None, "none", "None"), (TiffCompression::Deflate, "deflate", "ZIP (Deflate)"), (TiffCompression::Lzw, "lzw", "LZW")];
const SIZE_MODES: [(SizeMode, &str, &str); 6] = [
    (SizeMode::Full, "full", "Full size"),
    (SizeMode::LongEdge, "long", "Long edge"),
    (SizeMode::ShortEdge, "short", "Short edge"),
    (SizeMode::WidthHeight, "wh", "Width & height"),
    (SizeMode::Megapixels, "mp", "Megapixels"),
    (SizeMode::Percent, "percent", "Percentage"),
];
const SHARPENS: [(SharpenFor, &str, &str); 4] = [(SharpenFor::Off, "off", "Off"), (SharpenFor::Screen, "screen", "Screen"), (SharpenFor::Matte, "matte", "Matte paper"), (SharpenFor::Glossy, "glossy", "Glossy paper")];
const EXISTS: [(IfExists, &str, &str); 4] = [(IfExists::Ask, "ask", "Ask what to do"), (IfExists::Unique, "unique", "Choose a new name"), (IfExists::Overwrite, "overwrite", "Overwrite without asking"), (IfExists::Skip, "skip", "Skip")];
const POSITIONS: [&str; 9] = ["topleft", "top", "topright", "left", "center", "right", "bottomleft", "bottom", "bottomright"];
const NAMINGS: [(&str, &str); 6] = [
    ("Original name", "{name}"),
    ("Original name + text", "{name}{text}"),
    ("Text + sequence", "{text}-{seq3}"),
    ("Date + original name", "{date}_{name}"),
    ("Date + sequence", "{date}-{seq3}"),
    ("Original name + sequence", "{name}-{seq3}"),
];

fn key_of<T: PartialEq + Copy>(list: &[(T, &'static str, &'static str)], v: T) -> &'static str {
    list.iter().find(|x| x.0 == v).map_or("", |x| x.1)
}

fn label_of<T: PartialEq + Copy>(list: &[(T, &'static str, &'static str)], v: T) -> &'static str {
    list.iter().find(|x| x.0 == v).map_or("", |x| x.2)
}

fn from_key<T: Copy>(list: &[(T, &'static str, &'static str)], k: &str) -> Option<T> {
    list.iter().find(|x| x.1 == k).map(|x| x.0)
}

/// Keeps a line-based settings value on one line.
fn one_line(s: &str) -> String {
    s.replace(['\n', '\r'], " ")
}

impl ExportSettings {
    fn file(dir: &Path) -> PathBuf {
        dir.join("export.txt")
    }

    fn presets_dir(dir: &Path) -> PathBuf {
        dir.join("export_presets")
    }

    pub fn load(dir: &Path) -> Option<Self> {
        Some(Self::from_text(&std::fs::read_to_string(Self::file(dir)).ok()?))
    }

    fn save(&self, dir: &Path) {
        let _ = std::fs::write(Self::file(dir), self.to_text());
    }

    fn from_text(text: &str) -> Self {
        let mut s = Self::default();
        let mut suffix = None;
        for line in text.lines() {
            let Some((k, v)) = line.split_once('=') else { continue };
            let f = |d: f32| v.parse().unwrap_or(d);
            match k {
                "next_to_originals" => s.next_to_originals = v == "1",
                "subfolder" => s.subfolder = v.to_string(),
                "folder" => s.folder = (!v.is_empty()).then(|| PathBuf::from(v)),
                "template" => s.template = v.to_string(),
                "custom_text" => s.custom_text = v.to_string(),
                "seq_start" => s.seq_start = v.parse().unwrap_or(1),
                "if_exists" => s.if_exists = from_key(&EXISTS, v).unwrap_or(s.if_exists),
                "format" => s.format = from_key(&FORMATS, v).unwrap_or(s.format),
                "quality" => s.quality = v.parse().unwrap_or(92),
                "limit_size" => s.limit_size = v == "1",
                "max_kb" => s.max_kb = v.parse().unwrap_or(500),
                "bits16" => s.bits16 = v == "1",
                "tiff_compression" => s.tiff_compression = from_key(&COMPRESSIONS, v).unwrap_or(s.tiff_compression),
                "color" => s.color = COLORS.iter().find(|c| c.1 == v).map_or(s.color, |c| c.0),
                "size_mode" => s.size_mode = from_key(&SIZE_MODES, v).unwrap_or(s.size_mode),
                "size_px" => s.size_px = v.parse().unwrap_or(2048),
                "size_h" => s.size_h = v.parse().unwrap_or(2048),
                "megapixels" => s.megapixels = f(12.0),
                "percent" => s.percent = f(50.0),
                "dont_enlarge" => s.dont_enlarge = v == "1",
                "ppi" => s.ppi = v.parse().unwrap_or(300),
                "sharpen" => s.sharpen = from_key(&SHARPENS, v).unwrap_or(s.sharpen),
                "sharpen_amount" => s.sharpen_amount = v.parse::<u8>().unwrap_or(1).min(2),
                "all_metadata" => s.all_metadata = v == "1",
                "remove_location" => s.remove_location = v == "1",
                "copyright" => s.copyright = v.to_string(),
                "watermark" => s.watermark = v == "1",
                "wm_text" => s.wm_text = v.to_string(),
                "wm_size" => s.wm_size = f(4.0),
                "wm_opacity" => s.wm_opacity = f(0.6),
                "wm_pos" => s.wm_pos = POSITIONS.iter().position(|p| *p == v).map_or(s.wm_pos, |i| WatermarkPos::ALL[i]),
                "wm_padding" => s.wm_padding = f(3.0),
                "show_after" => s.show_after = v == "1",
                "hdr" => s.hdr = from_key(&HDRS, v).unwrap_or(s.hdr),
                "lossless" => s.lossless = v == "1",
                "dng_edits" => s.dng_edits = v == "1",
                // Settings from before presets: a fixed long edge, a name suffix, overwrite.
                "long_edge" => {
                    if let Ok(n @ 1..) = v.parse::<u32>() {
                        s.size_mode = SizeMode::LongEdge;
                        s.size_px = n;
                    }
                }
                "suffix" => suffix = Some(v.to_string()),
                "overwrite" if v == "1" => s.if_exists = IfExists::Overwrite,
                _ => {}
            }
        }
        if let Some(sfx) = suffix.filter(|x| !x.is_empty() && !text.contains("template=")) {
            s.template = format!("{{name}}{sfx}");
        }
        s
    }

    fn to_text(&self) -> String {
        let b = |v: bool| u8::from(v);
        let pos = WatermarkPos::ALL.iter().position(|p| *p == self.wm_pos).unwrap_or(8);
        [
            format!("next_to_originals={}", b(self.next_to_originals)),
            format!("subfolder={}", one_line(&self.subfolder)),
            format!("folder={}", self.folder.as_ref().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default()),
            format!("template={}", one_line(&self.template)),
            format!("custom_text={}", one_line(&self.custom_text)),
            format!("seq_start={}", self.seq_start),
            format!("if_exists={}", key_of(&EXISTS, self.if_exists)),
            format!("format={}", key_of(&FORMATS, self.format)),
            format!("quality={}", self.quality),
            format!("limit_size={}", b(self.limit_size)),
            format!("max_kb={}", self.max_kb),
            format!("bits16={}", b(self.bits16)),
            format!("tiff_compression={}", key_of(&COMPRESSIONS, self.tiff_compression)),
            format!("color={}", COLORS.iter().find(|c| c.0 == self.color).map_or("srgb", |c| c.1)),
            format!("size_mode={}", key_of(&SIZE_MODES, self.size_mode)),
            format!("size_px={}", self.size_px),
            format!("size_h={}", self.size_h),
            format!("megapixels={}", self.megapixels),
            format!("percent={}", self.percent),
            format!("dont_enlarge={}", b(self.dont_enlarge)),
            format!("ppi={}", self.ppi),
            format!("sharpen={}", key_of(&SHARPENS, self.sharpen)),
            format!("sharpen_amount={}", self.sharpen_amount),
            format!("all_metadata={}", b(self.all_metadata)),
            format!("remove_location={}", b(self.remove_location)),
            format!("copyright={}", one_line(&self.copyright)),
            format!("watermark={}", b(self.watermark)),
            format!("wm_text={}", one_line(&self.wm_text)),
            format!("wm_size={}", self.wm_size),
            format!("wm_opacity={}", self.wm_opacity),
            format!("wm_pos={}", POSITIONS[pos]),
            format!("wm_padding={}", self.wm_padding),
            format!("show_after={}", b(self.show_after)),
            format!("hdr={}", key_of(&HDRS, self.hdr)),
            format!("lossless={}", b(self.lossless)),
            format!("dng_edits={}", b(self.dng_edits)),
        ]
        .join("\n")
            + "\n"
    }

    /// Names of the saved export presets, sorted.
    fn preset_names(dir: &Path) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(Self::presets_dir(dir))
            .map(|rd| rd.flatten().filter_map(|e| e.path().file_stem().map(|s| s.to_string_lossy().into_owned())).collect())
            .unwrap_or_default();
        v.sort_by_key(|s| s.to_lowercase());
        v
    }

    fn preset_path(dir: &Path, name: &str) -> PathBuf {
        Self::presets_dir(dir).join(format!("{}.txt", safe_name(name)))
    }

    fn save_preset(&self, dir: &Path, name: &str) -> bool {
        let _ = std::fs::create_dir_all(Self::presets_dir(dir));
        std::fs::write(Self::preset_path(dir, name), self.to_text()).is_ok()
    }

    fn load_preset(dir: &Path, name: &str) -> Option<Self> {
        Some(Self::from_text(&std::fs::read_to_string(Self::preset_path(dir, name)).ok()?))
    }

    /// The renderer's options (rating is set per photo).
    fn options(&self, font: Option<Arc<Vec<u8>>>) -> ExportOptions {
        let resize = match self.size_mode {
            SizeMode::Full => Resize::Full,
            SizeMode::LongEdge => Resize::LongEdge(self.size_px),
            SizeMode::ShortEdge => Resize::ShortEdge(self.size_px),
            SizeMode::WidthHeight => Resize::Fit(self.size_px, self.size_h),
            SizeMode::Megapixels => Resize::Megapixels(self.megapixels),
            SizeMode::Percent => Resize::Percent(self.percent),
        };
        ExportOptions {
            format: self.format,
            quality: self.quality,
            max_kb: if self.limit_size { self.max_kb } else { 0 },
            bits16: self.bits16 && matches!(self.format, Format::Tiff | Format::Png | Format::Avif | Format::Jxl),
            tiff_compression: self.tiff_compression,
            color: self.color,
            resize,
            dont_enlarge: self.dont_enlarge,
            ppi: self.ppi.clamp(1, 10000),
            sharpen: self.sharpen,
            sharpen_amount: self.sharpen_amount,
            all_metadata: self.all_metadata,
            remove_location: self.remove_location,
            copyright: self.copyright.clone(),
            rating: 0,
            keywords: Vec::new(),
            watermark: (self.watermark && !self.wm_text.trim().is_empty()).then(|| Watermark {
                text: self.wm_text.clone(),
                size: self.wm_size,
                opacity: self.wm_opacity,
                pos: self.wm_pos,
                padding: self.wm_padding,
            }),
            font,
            hdr: if matches!(self.format, Format::Avif | Format::Jxl | Format::Jpeg) { self.hdr } else { HdrOut::Off },
            lossless: self.lossless,
            dng_edits: self.dng_edits,
        }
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

    /// File name (no extension) from the template for the `n`th photo.
    fn file_name(&self, photo: &Path, capture_time: i64, n: u32) -> String {
        let stem = photo.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        let (y, m, d) = super::import::ymd(capture_time);
        let date = if capture_time > 0 { format!("{y:04}-{m:02}-{d:02}") } else { String::new() };
        let out = self
            .template
            .replace("{name}", &stem)
            .replace("{text}", self.custom_text.trim())
            .replace("{seq4}", &format!("{n:04}"))
            .replace("{seq3}", &format!("{n:03}"))
            .replace("{seq2}", &format!("{n:02}"))
            .replace("{seq}", &n.to_string())
            .replace("{date}", &date);
        let out = safe_name(&out);
        if out.is_empty() { stem } else { out }
    }

    fn summary(&self) -> String {
        let fmt = match self.format {
            Format::Jpeg if self.hdr != HdrOut::Off => format!("JPEG with HDR gain map, quality {}", self.quality),
            Format::Jpeg => format!("JPEG quality {}", self.quality),
            Format::Original => "Original".into(),
            Format::Dng => format!("Linear DNG, {}", if self.dng_edits { "edits applied" } else { "unedited" }),
            Format::Avif | Format::Jxl if self.hdr != HdrOut::Off => format!("{} {}", label_of(&FORMATS, self.format), label_of(&HDRS, self.hdr)),
            Format::Jxl if self.lossless => format!("JPEG XL lossless {}-bit", if self.bits16 { 16 } else { 8 }),
            Format::Avif => format!("AVIF quality {} {}-bit", self.quality, if self.bits16 { 10 } else { 8 }),
            Format::Jxl => format!("JPEG XL quality {} {}-bit", self.quality, if self.bits16 { 16 } else { 8 }),
            f => format!("{} {}-bit", label_of(&FORMATS, f), if self.bits16 { 16 } else { 8 }),
        };
        let size = match self.size_mode {
            SizeMode::Full => "full size".into(),
            SizeMode::LongEdge => format!("{} px long edge", self.size_px),
            SizeMode::ShortEdge => format!("{} px short edge", self.size_px),
            SizeMode::WidthHeight => format!("fit {} x {} px", self.size_px, self.size_h),
            SizeMode::Megapixels => format!("{} MP", self.megapixels),
            SizeMode::Percent => format!("{}%", self.percent),
        };
        let place = match (&self.folder, self.next_to_originals) {
            (Some(f), false) => f.to_string_lossy().into_owned(),
            _ if self.subfolder.trim().is_empty() => "next to the originals".into(),
            _ => format!("\"{}\" folder next to the originals", self.subfolder.trim()),
        };
        if self.format == Format::Original {
            return format!("Original files, to {place}");
        }
        format!("{fmt}, {size}, {}, to {place}", self.color.name())
    }
}

impl ExportSettings {
    fn hdr_on(&self) -> bool {
        self.hdr != HdrOut::Off && matches!(self.format, Format::Avif | Format::Jxl | Format::Jpeg)
    }
}

/// Removes characters Windows doesn't allow in file names.
fn safe_name(s: &str) -> String {
    s.chars().filter(|c| !matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') && !c.is_control()).collect::<String>().trim().trim_end_matches('.').to_string()
}

pub(super) struct ExportDialog {
    settings: ExportSettings,
    /// Export every photo currently shown instead of just the selected one.
    all: bool,
    presets: Vec<String>,
    /// Name typed for a new preset.
    new_preset: String,
    /// Some files exist and the setting is "Ask": how many, while the question is shown.
    asking: Option<usize>,
}

pub(super) enum ExportMsg {
    Progress(usize),
    Done { ok: usize, failed: Vec<String>, last: Option<PathBuf> },
}

pub(super) struct ExportJob {
    pub rx: Receiver<ExportMsg>,
    pub total: usize,
    skipped: usize,
    show_after: bool,
}

/// One photo to export: source, edits, destination, stars.
struct Task {
    src: PathBuf,
    params: Params,
    out: PathBuf,
    rating: u8,
}

impl LumenApp {
    pub(super) fn open_export_dialog(&mut self) {
        if self.selected.is_none() {
            return;
        }
        self.commit_develop();
        let settings = self.export_settings.clone().unwrap_or_default();
        self.export_dialog = Some(ExportDialog { settings, all: false, presets: ExportSettings::preset_names(&self.data_dir), new_preset: String::new(), asking: None });
    }

    /// Ctrl+Alt+Shift+E: the selected photo with the last export's settings. "Ask" becomes
    /// "choose a new name" here, as there's no dialog to ask in.
    pub(super) fn export_with_previous(&mut self) {
        match self.export_settings.clone() {
            Some(s) => {
                let policy = if s.if_exists == IfExists::Ask { IfExists::Unique } else { s.if_exists };
                self.start_export(s, false, policy);
            }
            None => self.open_export_dialog(),
        }
    }

    fn export_ids(&self, all: bool) -> Vec<i64> {
        if all { (0..self.visible.len()).filter_map(|p| self.record_at(p).map(|r| r.id)).collect() } else { self.selection() }
    }

    /// Where each photo goes, before anything is written. Names taken by an earlier photo of
    /// the same export always get " (2)", " (3)"…; existing files follow `policy` (Skip drops
    /// the photo). Returns the tasks and how many were skipped.
    fn plan_export(&self, s: &ExportSettings, ids: &[i64], policy: IfExists) -> (Vec<Task>, usize) {
        let mut taken: HashSet<String> = HashSet::new();
        let mut tasks = Vec::new();
        let mut skipped = 0;
        for (i, id) in ids.iter().enumerate() {
            let Some(r) = self.records.iter().find(|r| r.id == *id) else { continue };
            let opts_ext = s.options(None).extension(&r.path);
            let dir = s.dest_dir(&r.path);
            let base = s.file_name(&r.path, r.capture_time, s.seq_start.saturating_add(i as u32));
            let name = |n: u32| if n < 2 { format!("{base}.{opts_ext}") } else { format!("{base} ({n}).{opts_ext}") };
            let mut n = 1;
            let mut out = dir.join(name(n));
            let key = |p: &Path| p.to_string_lossy().to_lowercase();
            let mut skip = false;
            loop {
                let clash = taken.contains(&key(&out));
                let exists = out.exists();
                if !clash && !exists {
                    break;
                }
                if !clash && exists {
                    match policy {
                        IfExists::Overwrite | IfExists::Ask => break,
                        IfExists::Skip => {
                            skip = true;
                            break;
                        }
                        IfExists::Unique => {}
                    }
                }
                n += 1;
                out = dir.join(name(n));
            }
            // Never overwrite the original itself.
            if skip || out == r.path {
                skipped += 1;
                continue;
            }
            taken.insert(key(&out));
            tasks.push(Task { src: r.path.clone(), params: self.params_of(*id), out, rating: r.rating });
        }
        (tasks, skipped)
    }

    fn start_export(&mut self, settings: ExportSettings, all: bool, policy: IfExists) {
        if self.export.is_some() {
            return;
        }
        self.commit_develop();
        let mut ids = self.export_ids(all);
        // Videos go out only as Original (copied as they are).
        let videos = ids.iter().filter(|id| self.is_video_id(**id)).count();
        if settings.format != Format::Original && videos > 0 {
            ids.retain(|id| !self.is_video_id(*id));
            self.status = format!("{videos} video{} left out: export videos as Original", if videos == 1 { "" } else { "s" });
        }
        let (tasks, skipped) = self.plan_export(&settings, &ids, policy);
        settings.save(&self.data_dir);
        self.export_settings = Some(settings.clone());
        if tasks.is_empty() {
            if skipped > 0 {
                self.status = format!("Nothing exported: {skipped} already existed and were skipped");
            }
            return;
        }
        let total = tasks.len();
        let font = (settings.watermark && settings.format != Format::Original).then(lumen_develop::find_watermark_font).flatten().map(Arc::new);
        let base = settings.options(font);
        let (tx, rx) = channel();
        let ctx = self.egui_ctx.clone();
        std::thread::spawn(move || {
            // Up to three photos at once: while one is being written (one core), the next is
            // being read and edited (all cores). Each full-size photo needs ~1.5 GB.
            let workers = total.min(3);
            let queue = std::sync::Mutex::new(tasks.into_iter());
            let done = std::sync::atomic::AtomicUsize::new(0);
            let results = std::sync::Mutex::new((0usize, Vec::new(), None));
            std::thread::scope(|s| {
                for _ in 0..workers {
                    s.spawn(|| loop {
                        let Some(t) = queue.lock().unwrap_or_else(|e| e.into_inner()).next() else { break };
                        let opts = ExportOptions { rating: t.rating, ..base.clone() };
                        let r = lumen_develop::export(&t.src, &t.params, &t.out, &opts);
                        {
                            let mut res = results.lock().unwrap_or_else(|e| e.into_inner());
                            match r {
                                Ok(_) => {
                                    res.0 += 1;
                                    res.2 = Some(t.out);
                                }
                                Err(e) => res.1.push(format!("{}: {e}", t.src.file_name().unwrap_or_default().to_string_lossy())),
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
        self.export = Some(ExportJob { rx, total, skipped, show_after: settings.show_after });
    }

    pub(super) fn poll_export(&mut self) {
        let Some(job) = &self.export else { return };
        while let Ok(msg) = job.rx.try_recv() {
            match msg {
                ExportMsg::Progress(n) if job.total > 1 => self.status = format!("Exporting {n} of {}…", job.total),
                ExportMsg::Progress(_) => {}
                ExportMsg::Done { ok, failed, last } => {
                    let where_ = last.as_ref().and_then(|p| p.parent()).map(|d| d.to_string_lossy().into_owned()).unwrap_or_default();
                    let mut status = match (ok, failed.len()) {
                        (_, 0) if ok == 1 => format!("Exported {}", last.as_ref().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default()),
                        (_, 0) => format!("Exported {ok} photos to {where_}"),
                        (0, _) => format!("Export failed: {}", failed[0]),
                        _ => format!("Exported {ok}, {} failed (first: {})", failed.len(), failed[0]),
                    };
                    if job.skipped > 0 {
                        status += &format!(" ({} skipped: already there)", job.skipped);
                    }
                    if job.show_after {
                        if let Some(p) = &last {
                            let _ = std::process::Command::new("explorer").arg(format!("/select,{}", p.to_string_lossy())).spawn();
                        }
                    }
                    self.status = status;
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
        let data_dir = self.data_dir.clone();
        let Some(dlg) = &mut self.export_dialog else { return };
        let mut go = false;
        let mut close = false;
        let mut decided: Option<IfExists> = None;
        let max_h = (ctx.content_rect().height() - 160.0).max(300.0);
        let modal = egui::Modal::new(egui::Id::unique("export_dialog")).show(ctx, |ui| {
            ui.set_width(500.0);
            if let Some(n) = dlg.asking {
                // "If the file exists: ask" — settled here, before the export starts.
                ui.label(RichText::new(if n == 1 { "A file with this name already exists".to_string() } else { format!("{n} files already exist") }).size(16.0).strong());
                ui.add_space(6.0);
                widgets::dim_text(ui, "What should happen to them?");
                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    if ui.add(egui::Button::new(RichText::new("Overwrite").color(Color32::WHITE)).fill(theme::ACCENT).min_size(vec2(90.0, 28.0))).clicked() {
                        decided = Some(IfExists::Overwrite);
                    }
                    if ui.add(egui::Button::new("Use new names").min_size(vec2(110.0, 28.0))).clicked() {
                        decided = Some(IfExists::Unique);
                    }
                    if ui.add(egui::Button::new("Skip them").min_size(vec2(90.0, 28.0))).clicked() {
                        decided = Some(IfExists::Skip);
                    }
                    if ui.add(egui::Button::new("Back").min_size(vec2(70.0, 28.0))).clicked() {
                        dlg.asking = None;
                    }
                });
                return;
            }
            ui.horizontal(|ui| {
                ui.label(RichText::new("Export").size(18.0).strong());
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    preset_menu(ui, dlg, &data_dir);
                });
            });
            ui.add_space(6.0);
            egui::ScrollArea::vertical().max_height(max_h).auto_shrink([false, true]).show(ui, |ui| {
                settings_ui(ui, dlg, shown, picked);
            });
            ui.add_space(10.0);
            let s = &dlg.settings;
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
            let typing = ui.ctx().memory(|m| m.focused().is_some());
            if !typing && ui.input(|i| i.key_pressed(Key::Enter)) && (s.next_to_originals || s.folder.is_some()) {
                go = true;
            }
        });
        if modal.should_close() {
            if dlg.asking.is_some() {
                dlg.asking = None;
            } else {
                close = true;
            }
        }
        if let Some(policy) = decided {
            let d = self.export_dialog.take().unwrap();
            self.start_export(d.settings, d.all, policy);
        } else if go {
            let (settings, all) = (dlg.settings.clone(), dlg.all);
            if settings.if_exists == IfExists::Ask {
                let ids = self.export_ids(all);
                let (tasks, _) = self.plan_export(&settings, &ids, IfExists::Ask);
                let existing = tasks.iter().filter(|t| t.out.exists()).count();
                if existing > 0 {
                    if let Some(d) = &mut self.export_dialog {
                        d.asking = Some(existing);
                    }
                    return;
                }
            }
            self.export_dialog = None;
            let policy = if settings.if_exists == IfExists::Ask { IfExists::Unique } else { settings.if_exists };
            self.start_export(settings, all, policy);
        } else if close {
            self.export_dialog = None;
        }
    }

    /// One line describing what Export with Previous will do (for tooltips).
    pub(super) fn previous_export_summary(&self) -> String {
        self.export_settings.as_ref().map_or("Choose settings first (Ctrl+Shift+E)".into(), |s| s.summary())
    }
}

/// Presets: load one, save the current settings under a name, delete one.
fn preset_menu(ui: &mut egui::Ui, dlg: &mut ExportDialog, dir: &Path) {
    ui.menu_button("Presets", |ui| {
        ui.set_min_width(220.0);
        if dlg.presets.is_empty() {
            widgets::dim_text(ui, "No presets saved yet");
        }
        let mut delete = None;
        for name in &dlg.presets {
            ui.horizontal(|ui| {
                if ui.button(name).clicked() {
                    if let Some(s) = ExportSettings::load_preset(dir, name) {
                        dlg.settings = s;
                    }
                    ui.close();
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.small_button("Delete").on_hover_text("Delete this preset").clicked() {
                        delete = Some(name.clone());
                    }
                });
            });
        }
        if let Some(name) = delete {
            let _ = std::fs::remove_file(ExportSettings::preset_path(dir, &name));
            dlg.presets = ExportSettings::preset_names(dir);
        }
        ui.separator();
        widgets::dim_text(ui, "Save current settings as");
        ui.horizontal(|ui| {
            ui.add(egui::TextEdit::singleline(&mut dlg.new_preset).desired_width(140.0).hint_text("Preset name"));
            let name = safe_name(&dlg.new_preset);
            if ui.add_enabled(!name.is_empty(), egui::Button::new("Save")).clicked() && dlg.settings.save_preset(dir, &name) {
                dlg.presets = ExportSettings::preset_names(dir);
                dlg.new_preset.clear();
            }
        });
    });
}

fn combo<T: PartialEq + Copy>(ui: &mut egui::Ui, id: &str, width: f32, v: &mut T, list: &[(T, &'static str, &'static str)]) {
    egui::ComboBox::from_id_salt(id).width(width).selected_text(label_of(list, *v)).show_ui(ui, |ui| {
        for (x, _, name) in list {
            ui.selectable_value(v, *x, *name);
        }
    });
}

/// Everything in the dialog between the title and the buttons.
fn settings_ui(ui: &mut egui::Ui, dlg: &mut ExportDialog, shown: usize, picked: usize) {
    let s = &mut dlg.settings;
    widgets::dim_text(ui, "PHOTOS");
    ui.radio_value(&mut dlg.all, false, if picked > 1 { format!("{picked} selected photos") } else { "Selected photo".into() });
    ui.radio_value(&mut dlg.all, true, format!("All {shown} photos shown"));
    ui.add_space(6.0);

    if widgets::section(ui, "Export Location", |_| {}) {
        ui.horizontal(|ui| {
            ui.radio_value(&mut s.next_to_originals, true, "Next to the originals, in folder");
            ui.add_enabled(s.next_to_originals, egui::TextEdit::singleline(&mut s.subfolder).desired_width(120.0).hint_text("(same folder)"));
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
        ui.horizontal(|ui| {
            ui.label("If the file exists");
            combo(ui, "exp_exists", 190.0, &mut s.if_exists, &EXISTS);
        });
        ui.add_space(4.0);
    }

    if widgets::section(ui, "File Naming", |_| {}) {
        egui::Grid::new("exp_naming").num_columns(2).spacing([12.0, 8.0]).show(ui, |ui| {
            ui.label("Name");
            let current = NAMINGS.iter().find(|n| n.1 == s.template).map_or("Custom", |n| n.0);
            egui::ComboBox::from_id_salt("exp_naming_combo").width(220.0).selected_text(current).show_ui(ui, |ui| {
                for (label, t) in NAMINGS {
                    if ui.selectable_label(s.template == t, label).clicked() {
                        s.template = t.into();
                    }
                }
            });
            ui.end_row();
            ui.label("Template");
            ui.add(egui::TextEdit::singleline(&mut s.template).desired_width(220.0));
            ui.end_row();
            let uses_text = s.template.contains("{text}");
            let uses_seq = s.template.contains("{seq");
            if uses_text {
                ui.label("Custom text");
                ui.add(egui::TextEdit::singleline(&mut s.custom_text).desired_width(220.0).hint_text("e.g. -edit or Wedding"));
                ui.end_row();
            }
            if uses_seq {
                ui.label("Start number");
                ui.add(egui::DragValue::new(&mut s.seq_start).range(0..=999_999));
                ui.end_row();
            }
        });
        widgets::dim_text(ui, "Tokens: {name} original name, {text} custom text, {seq} or {seq3} number, {date} capture date");
        let example = s.file_name(Path::new("DSC01234.ARW"), 1_765_000_000, s.seq_start);
        widgets::dim_text(ui, format!("Example: {example}.{}", s.options(None).extension(Path::new("DSC01234.ARW"))));
        ui.add_space(4.0);
    }

    if widgets::section(ui, "File Settings", |_| {}) {
        egui::Grid::new("exp_file").num_columns(2).spacing([12.0, 8.0]).show(ui, |ui| {
            ui.label("Format");
            combo(ui, "exp_format", 200.0, &mut s.format, &FORMATS);
            ui.end_row();
            match s.format {
                Format::Jpeg => {
                    ui.label("Quality");
                    ui.add(egui::Slider::new(&mut s.quality, 10..=100));
                    ui.end_row();
                    ui.label("");
                    ui.horizontal(|ui| {
                        ui.checkbox(&mut s.limit_size, "Limit file size to");
                        ui.add_enabled(s.limit_size, egui::DragValue::new(&mut s.max_kb).range(20..=100_000).suffix(" KB"));
                    });
                    ui.end_row();
                }
                Format::Tiff | Format::Png => {
                    ui.label("Bit depth");
                    let mut i = usize::from(s.bits16);
                    if widgets::segmented(ui, &mut i, &["8 bits", "16 bits"]) {
                        s.bits16 = i == 1;
                    }
                    ui.end_row();
                    if s.format == Format::Tiff {
                        ui.label("Compression");
                        combo(ui, "exp_comp", 200.0, &mut s.tiff_compression, &COMPRESSIONS);
                        ui.end_row();
                    }
                }
                Format::Avif | Format::Jxl => {
                    if !(s.format == Format::Jxl && s.lossless) {
                        ui.label("Quality");
                        ui.add(egui::Slider::new(&mut s.quality, 10..=100));
                        ui.end_row();
                    }
                    if s.format == Format::Jxl {
                        ui.label("");
                        ui.checkbox(&mut s.lossless, "Lossless");
                        ui.end_row();
                    }
                    ui.label("Bit depth");
                    let mut i = usize::from(s.bits16);
                    let deep = if s.format == Format::Avif { "10 bits" } else { "16 bits" };
                    if widgets::segmented(ui, &mut i, &["8 bits", deep]) {
                        s.bits16 = i == 1;
                    }
                    ui.end_row();
                }
                Format::Dng => {
                    ui.label("Contents");
                    let mut i = usize::from(!s.dng_edits);
                    if widgets::segmented(ui, &mut i, &["With edits", "Unedited"]) {
                        s.dng_edits = i == 0;
                    }
                    ui.end_row();
                }
                Format::Original => {}
            }
            if matches!(s.format, Format::Avif | Format::Jxl | Format::Jpeg) {
                ui.label("HDR");
                combo(ui, "exp_hdr", 200.0, &mut s.hdr, &HDRS);
                ui.end_row();
            }
            if !matches!(s.format, Format::Original | Format::Dng) && !(s.hdr != HdrOut::Off && matches!(s.format, Format::Avif | Format::Jxl | Format::Jpeg)) {
                ui.label("Color space");
                egui::ComboBox::from_id_salt("exp_color").width(200.0).selected_text(s.color.name()).show_ui(ui, |ui| {
                    for (c, _) in COLORS {
                        ui.selectable_value(&mut s.color, c, c.name());
                    }
                });
                ui.end_row();
            }
        });
        if !matches!(s.format, Format::Original | Format::Dng) && !s.hdr_on() && s.color == ColorSpace::ProPhoto && !(s.bits16 && s.format != Format::Jpeg) {
            widgets::dim_text(ui, "ProPhoto RGB is best with 16 bits: in 8 bits smooth skies can show steps.");
        }
        if !matches!(s.format, Format::Original | Format::Dng) && !s.hdr_on() && s.color != ColorSpace::Srgb {
            widgets::dim_text(ui, "For the web and phones, sRGB shows the same everywhere.");
        }
        if s.format == Format::Original {
            widgets::dim_text(ui, "Copies the RAW file unchanged; edits, size and watermark don't apply.");
        }
        if s.format == Format::Dng {
            widgets::dim_text(ui, "A 16-bit linear raw file (wide gamut) that Lightroom, Camera Raw and darktable open.");
            if !s.dng_edits {
                widgets::dim_text(ui, "Unedited: the whole photo before any edit; size and watermark don't apply.");
            }
        }
        if s.format == Format::Avif && !s.hdr_on() && matches!(s.color, ColorSpace::AdobeRgb | ColorSpace::ProPhoto) {
            widgets::dim_text(ui, "AVIF is written in sRGB or Display P3 (Adobe RGB and ProPhoto become Display P3).");
        }
        if s.hdr_on() {
            widgets::dim_text(
                ui,
                match s.format {
                    Format::Jpeg => "An SDR JPEG with a gain map (Ultra HDR): HDR screens show the HDR rendition, others the SDR one.",
                    _ => "BT.2020 colour; photos edited in HDR keep their highlights, others are written as SDR inside the HDR file.",
                },
            );
        }
        ui.add_space(4.0);
    }

    let rendered = s.format != Format::Original;
    if rendered && widgets::section(ui, "Image Sizing", |_| {}) {
        egui::Grid::new("exp_size").num_columns(2).spacing([12.0, 8.0]).show(ui, |ui| {
            ui.label("Resize");
            ui.horizontal(|ui| {
                combo(ui, "exp_size_mode", 140.0, &mut s.size_mode, &SIZE_MODES);
                match s.size_mode {
                    SizeMode::Full => {}
                    SizeMode::LongEdge | SizeMode::ShortEdge => {
                        ui.add(egui::DragValue::new(&mut s.size_px).range(16..=60_000).suffix(" px"));
                        if s.size_mode == SizeMode::LongEdge {
                            ui.menu_button("Common", |ui| {
                                for e in EDGES {
                                    if ui.button(format!("{e} px")).clicked() {
                                        s.size_px = e;
                                        ui.close();
                                    }
                                }
                            });
                        }
                    }
                    SizeMode::WidthHeight => {
                        ui.add(egui::DragValue::new(&mut s.size_px).range(16..=60_000).prefix("W ").suffix(" px"));
                        ui.add(egui::DragValue::new(&mut s.size_h).range(16..=60_000).prefix("H ").suffix(" px"));
                    }
                    SizeMode::Megapixels => {
                        ui.add(egui::DragValue::new(&mut s.megapixels).range(0.1..=400.0).speed(0.1).suffix(" MP"));
                    }
                    SizeMode::Percent => {
                        ui.add(egui::DragValue::new(&mut s.percent).range(1.0..=400.0).suffix(" %"));
                    }
                }
            });
            ui.end_row();
            if s.size_mode != SizeMode::Full {
                ui.label("");
                ui.checkbox(&mut s.dont_enlarge, "Don't enlarge");
                ui.end_row();
            }
            ui.label("Resolution");
            ui.add(egui::DragValue::new(&mut s.ppi).range(1..=10_000).suffix(" ppi"));
            ui.end_row();
        });
        ui.add_space(4.0);
    }

    if rendered && widgets::section(ui, "Output Sharpening", |_| {}) {
        egui::Grid::new("exp_sharp").num_columns(2).spacing([12.0, 8.0]).show(ui, |ui| {
            ui.label("Sharpen for");
            combo(ui, "exp_sharpen", 160.0, &mut s.sharpen, &SHARPENS);
            ui.end_row();
            if s.sharpen != SharpenFor::Off {
                ui.label("Amount");
                let mut i = s.sharpen_amount as usize;
                if widgets::segmented(ui, &mut i, &["Low", "Standard", "High"]) {
                    s.sharpen_amount = i as u8;
                }
                ui.end_row();
            }
        });
        ui.add_space(4.0);
    }

    if rendered && widgets::section(ui, "Metadata", |_| {}) {
        egui::Grid::new("exp_meta").num_columns(2).spacing([12.0, 8.0]).show(ui, |ui| {
            ui.label("Include");
            let mut i = usize::from(s.all_metadata);
            if widgets::segmented(ui, &mut i, &["Copyright only", "All"]) {
                s.all_metadata = i == 1;
            }
            ui.end_row();
            ui.label("Copyright");
            ui.add(egui::TextEdit::singleline(&mut s.copyright).desired_width(240.0).hint_text("e.g. © 2026 Your Name"));
            ui.end_row();
            if s.all_metadata {
                ui.label("");
                ui.checkbox(&mut s.remove_location, "Remove location (GPS)");
                ui.end_row();
            }
        });
        widgets::dim_text(ui, if s.all_metadata { "Camera, lens, exposure, capture date, location and star rating." } else { "Only the copyright line; no camera, date or location." });
        ui.add_space(4.0);
    }

    if rendered && widgets::section_with(ui, "Watermark", false, |_| {}) {
        ui.checkbox(&mut s.watermark, "Add a text watermark");
        ui.add_enabled_ui(s.watermark, |ui| {
            egui::Grid::new("exp_wm").num_columns(2).spacing([12.0, 8.0]).show(ui, |ui| {
                ui.label("Text");
                ui.add(egui::TextEdit::singleline(&mut s.wm_text).desired_width(240.0).hint_text("e.g. © Your Name"));
                ui.end_row();
                ui.label("Size");
                ui.add(egui::Slider::new(&mut s.wm_size, 1.0..=20.0).suffix(" %").fixed_decimals(1));
                ui.end_row();
                ui.label("Opacity");
                let mut pct = (s.wm_opacity * 100.0).round();
                if ui.add(egui::Slider::new(&mut pct, 5.0..=100.0).suffix(" %").fixed_decimals(0)).changed() {
                    s.wm_opacity = pct / 100.0;
                }
                ui.end_row();
                ui.label("Inset");
                ui.add(egui::Slider::new(&mut s.wm_padding, 0.0..=20.0).suffix(" %").fixed_decimals(1));
                ui.end_row();
                ui.label("Position");
                position_picker(ui, &mut s.wm_pos);
                ui.end_row();
            });
            widgets::dim_text(ui, "Size and inset are a share of the photo's short edge.");
        });
        ui.add_space(4.0);
    }

    if widgets::section(ui, "After Export", |_| {}) {
        ui.horizontal(|ui| {
            ui.radio_value(&mut s.show_after, false, "Do nothing");
            ui.radio_value(&mut s.show_after, true, "Show in Explorer");
        });
        ui.add_space(4.0);
    }
}

/// A 3 × 3 grid of small squares; the filled one is the watermark's place.
fn position_picker(ui: &mut egui::Ui, pos: &mut WatermarkPos) {
    let cell = 18.0;
    let (rect, _) = ui.allocate_exact_size(vec2(cell * 3.0 + 4.0, cell * 3.0 + 4.0), Sense::hover());
    let p = ui.painter_at(rect);
    p.rect_filled(rect, 5.0, theme::ui(Color32::from_rgb(40, 40, 43)));
    for (i, wp) in WatermarkPos::ALL.iter().enumerate() {
        let r = Rect::from_min_size(rect.min + vec2(2.0 + (i % 3) as f32 * cell, 2.0 + (i / 3) as f32 * cell), vec2(cell, cell)).shrink(3.0);
        let resp = ui.interact(r, ui.scope_id().with(("wm_pos", i)), Sense::click());
        let col = if *wp == *pos {
            theme::ACCENT
        } else if resp.hovered() {
            theme::ui(Color32::from_rgb(96, 96, 100))
        } else {
            theme::ui(Color32::from_rgb(66, 66, 70))
        };
        p.rect_filled(r, 3.0, col);
        if resp.clicked() {
            *pos = *wp;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn export_settings_round_trip_and_old_files() {
        let s = ExportSettings { format: Format::Tiff, bits16: true, color: ColorSpace::ProPhoto, size_mode: SizeMode::Megapixels, megapixels: 8.5, watermark: true, wm_text: "Me".into(), wm_pos: WatermarkPos::Top, template: "{date}-{seq3}".into(), if_exists: IfExists::Skip, ..Default::default() };
        assert!(ExportSettings::from_text(&s.to_text()) == s);
        let old = ExportSettings::from_text("next_to_originals=1\nsubfolder=Out\nlong_edge=2048\nquality=80\nsuffix=-web\noverwrite=1\n");
        assert_eq!((old.size_mode, old.size_px, old.quality, old.template.as_str(), old.if_exists), (SizeMode::LongEdge, 2048, 80, "{name}-web", IfExists::Overwrite));
        let n = ExportSettings { template: "{text}_{seq3}".into(), custom_text: "Trip".into(), ..Default::default() };
        assert_eq!(n.file_name(Path::new("C:/a/DSC1.ARW"), 0, 7), "Trip_007");
        let n = ExportSettings { template: "{date}_{name}".into(), ..Default::default() };
        assert_eq!(n.file_name(Path::new("C:/a/DSC1.ARW"), 86_400 * 365, 1), "1971-01-01_DSC1");
        assert_eq!(safe_name("a:b?c."), "abc");
    }
}
