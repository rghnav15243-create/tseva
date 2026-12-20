use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;

use eframe::egui::{
    self, pos2, vec2, Align2, Color32, ColorImage, FontId, Key, Rect, RichText, Sense, TextureHandle,
    TextureOptions, Vec2,
};
use tseva_catalog::{Catalog, ColorLabel, Flag, ImageRecord, ImportReport};
use tseva_preview::{Source, ThumbCache};

use crate::loader::{Kind, Loader};

mod colour;
mod cull;
mod toolbar;
use crate::theme;
mod history;
mod develop;
mod export;
mod sync;
mod crop;
mod masks;
mod catalogs;
mod help;
mod extensions;
mod updates;
mod lr_import;
mod reliability;
mod import;
mod photo_menu;
mod workflow;
mod retouch;
mod view_menus;
mod lens_defaults;
mod library;
mod organize;
mod folders;
mod proof_view;
mod video;
mod find;
mod people;
mod duplicates;
mod lens_blur;
mod gen_remove;
mod merge;
mod magnets;
mod compare_math;
mod compare;

/// GPU memory guard: ~384x256 RGBA thumbnails, about 400 KB each.
const MAX_THUMB_TEXTURES: usize = 1200;
/// Long edge of loupe previews (fit-to-window view).
const DISPLAY_EDGE: u32 = 3000;
const UV: Rect = Rect { min: egui::Pos2 { x: 0.0, y: 0.0 }, max: egui::Pos2 { x: 1.0, y: 1.0 } };

/// Zooming the loupe beyond this (800%) is pointless.
const MAX_ZOOM: f32 = 8.0;

#[derive(Clone, Copy)]
enum ZoomRequest {
    Toggle,
    Fit,
    By(f32),
    To(f32),
}

#[derive(PartialEq, Clone, Copy)]
enum View {
    Grid,
    Loupe,
    Cull,
    Develop,
    Import,
    Magnets,
    /// Shift+C: Select and Candidate side by side (compare.rs).
    Compare,
    /// N: all selected photos tiled (compare.rs).
    Survey,
}

#[derive(PartialEq, Clone, Copy, Debug)]
enum FlagFilter {
    All,
    HideRejected,
    Picks,
    Unflagged,
    Rejected,
}

impl FlagFilter {
    fn label(self) -> &'static str {
        match self {
            FlagFilter::All => "All photos",
            FlagFilter::HideRejected => "Hide rejected",
            FlagFilter::Picks => "Picks only",
            FlagFilter::Unflagged => "Unflagged only",
            FlagFilter::Rejected => "Rejected only",
        }
    }
}

enum Action {
    Move(isize),
    Row(isize),
    First,
    Last,
    Rate(u8),
    SetFlag(Flag),
    Color(ColorLabel),
    Grid,
    Loupe,
    ToggleView,
    Zoom(ZoomRequest),
    OpenFolder,
    Cull,
    AcceptSuggestion,
    Undo,
    Redo,
    ToggleBestOnly,
    Develop,
    Import,
    ToggleFocus,
    BeforeAfter,
    /// Before/after split view with a draggable divider (Y).
    SplitView,
    /// Before / after split, top and bottom (Alt+Y).
    SplitViewVertical,
    /// Clipping warning (J).
    Clipping,
    Library,
    Export,
    ExportPrevious,
    ToggleInfo,
    BlackWhite,
    WhiteBalancePicker,
    Sync,
    Save,
    Copy,
    Paste,
    VirtualCopy,
    RemoveTool,
    NewSnapshot,
    Reference,
    SelectAll,
    CropTool,
    RotateLeft,
    RotateRight,
    /// Library Filter bar (\ in the grid).
    FilterBar,
    /// Metadata panel in the Library (I).
    MetaPanel,
    /// B: selected photos in or out of the Quick Collection.
    QuickCollection,
    /// Ctrl+K.
    Keywords,
    /// Ctrl+G, Ctrl+Shift+G, S.
    Stack,
    Unstack,
    ToggleStack,
    /// Expand (false) or collapse (true) every stack.
    AllStacks(bool),
    /// Stack photos taken within this many seconds.
    AutoStack(i64),
    ReadXmp,
    /// Ctrl+D.
    DeselectAll,
    /// [ and ]: one star less or more.
    RateBy(i8),
    /// Shift + P/X/U/0-9: do it, then go to the next photo.
    Next(Box<Action>),
    /// Edit: Auto, Previous and Reset (from the right-click menu).
    DevAuto,
    DevPrevious,
    DevReset,
    /// Edit: open a tool tab (2 Masks, 3 History).
    DevTab(usize),
    /// Show the selected photo in Explorer.
    Reveal,
    /// Folders panel, keyword sets, capture time, auto-stack by similarity (organize.rs).
    Lib(organize::LibAction),
    /// Play/pause, frame step, mute for the video shown (video.rs).
    Video(video::VideoCmd),
    /// Visual Search, People, Find Duplicates (find.rs).
    Find(find::FindAction),
    /// Photo Merge: HDR (Ctrl+H), Panorama (Ctrl+M), HDR Panorama, Flat-Field (merge.rs).
    Merge(merge::MergeKind),
    /// The Magnets tab.
    Magnets,
    /// Shift+C and N.
    Compare,
    Survey,
    /// Commands inside Compare and Survey.
    Cmp(compare::CmpCmd),
}

struct ImportJob {
    done: Arc<AtomicUsize>,
    total: Arc<AtomicUsize>,
    rx: Receiver<Result<ImportReport, String>>,
}

pub struct TsevaApp {
    catalog: Catalog,
    catalog_path: PathBuf,
    /// Last automatic save of the edit in progress.
    autosave_at: std::time::Instant,
    loader: Loader,
    folder: Option<PathBuf>,
    records: Vec<ImageRecord>,
    /// Indices into `records` that pass the filters, in display order.
    visible: Vec<usize>,
    /// Image id -> position in `visible`.
    pos_of: HashMap<i64, usize>,
    selected: Option<i64>,
    view: View,
    /// The Library Filter bar's filter (also the Filter menu's flags and rating).
    filter: library::LibraryFilter,
    /// The filter of the smart collection shown, if one is.
    smart_filter: Option<library::LibraryFilter>,
    /// Keywords, titles, stacks and collections, kept in memory.
    lib: library::LibData,
    /// The collection shown instead of the folder.
    shown: Option<i64>,
    show_filter_bar: bool,
    show_meta: bool,
    prompt: Option<library::Prompt>,
    keyword_dialog: Option<library::KeywordDialog>,
    meta_edit: Option<library::MetaEdit>,
    thumb_size: f32,
    auto_advance: bool,
    grid_cols: usize,
    grid_scroll: f32,
    grid_view_h: f32,
    scroll_to_selected: bool,
    thumbs: HashMap<i64, TextureHandle>,
    failed: HashMap<i64, String>,
    displays: HashMap<i64, TextureHandle>,
    full: Option<(i64, TextureHandle)>,
    zoomed: bool,
    /// Point (0..1 of the image) to centre when zooming to 1:1.
    zoom_request: Option<ZoomRequest>,
    /// Zoom level: 1.0 = 100% (one image pixel per screen pixel).
    zoom_scale: f32,
    /// Zoomed image's top-left, relative to the view's top-left (points).
    pan: Vec2,
    import: Option<ImportJob>,
    status: String,
    /// Test hook: $TSEVA_SCREENSHOT=<file.png> saves the window once loaded, then exits.
    /// $TSEVA_SCREENSHOT_VIEW=loupe|zoom|grid-library|export|… picks the view.
    shot: Option<(PathBuf, u32, bool)>,
    ctx: egui::Context,
    analyses: HashMap<i64, tseva_cull::Analysis>,
    analyzer: Option<cull::AnalyzeJob>,
    groups: Vec<cull::Group>,
    groups_dirty: bool,
    show_singles: bool,
    /// Show only the frame culling chose as best in each burst (and single shots).
    best_only: bool,
    best_ids: std::collections::HashSet<i64>,
    /// Each analysed photo's verdict and the size of its burst.
    verdicts: HashMap<i64, (tseva_cull::Verdict, usize)>,
    /// Turn on Best only when the running analysis finishes (the user pressed the button).
    show_best_when_done: bool,
    /// Where Esc/G goes back to from the loupe.
    return_view: View,
    history: history::History,
    /// Whether the face/subject models are installed, and the loaded models (set once loaded).
    ai_available: bool,
    models: Arc<std::sync::OnceLock<Option<Arc<tseva_ai::Models>>>>,
    egui_ctx: egui::Context,
    /// The Edit view's state for the photo being edited.
    dev: Option<develop::DevState>,
    /// Photos edited recently, kept loaded so going back to one is instant.
    recent: Vec<develop::Recent>,
    export: Option<export::ExportJob>,
    export_dialog: Option<export::ExportDialog>,
    /// The last export's settings (also saved to disk), for Export with Previous.
    export_settings: Option<export::ExportSettings>,
    data_dir: PathBuf,
    /// Manual lens corrections saved per lens name (lens_defaults.rs).
    lens_defaults: std::collections::HashMap<String, lens_defaults::LensValues>,
    /// Appearance: "dark", "light" or "system".
    theme_choice: String,
    /// Monitor colour management (see colour.rs).
    colour: colour::Colour,
    /// Actions picked in a right-click menu, run next frame like shortcuts.
    menu_actions: Vec<Action>,
    /// Screenshot test of the right-click menus: > 0 = draw the menu open, counting frames.
    test_click: u32,
    /// Mask effect presets and saved masks.
    mask_lib: masks::MaskLibrary,
    /// The last edited photo and its settings, for Previous.
    last_edit: Option<(i64, tseva_develop::Params)>,
    /// Photo info overlay in the Edit view (I toggles).
    show_info: bool,
    /// Other selected photos besides the active one (Ctrl/Shift+click).
    also: HashSet<i64>,
    sync_dialog: Option<sync::SyncDialog>,
    /// Groups ticked in the last Sync (all by default).
    sync_groups: [bool; sync::GROUPS.len()],
    /// Sync adapts exposure and white balance to each photo (Match Look).
    match_look: bool,
    /// A Match Look sync being worked out in the background.
    matching: Option<sync::MatchJob>,
    /// Copy Settings: what was copied and which groups (Ctrl+Shift+C / V).
    copied: Option<(tseva_develop::Params, [bool; sync::GROUPS.len()])>,
    /// Reference view (Shift+R) and the photo it shows.
    reference: Option<workflow::Reference>,
    reference_id: Option<i64>,
    /// The Import tab, made when first opened.
    importer: Option<import::ImportUi>,
    catalog_dialog: Option<catalogs::CatalogDialog>,
    /// Import Lightroom Catalog… dialog.
    lr_import: Option<lr_import::LrImportUi>,
    /// Integrity, backups and recovery, crash notice, interrupted imports (reliability.rs).
    rel: reliability::State,
    focus: photo_menu::FocusCache,
    confirm_remove: Option<Vec<i64>>,
    /// Before-settings of the last sync, for undo.
    last_sync: Option<Vec<(i64, String)>>,
    /// Grid thumbnails of edited photos (preferred over the camera preview).
    edited_thumbs: HashMap<i64, TextureHandle>,
    edited_thumb_rx: Option<Receiver<(i64, u32, u32, Vec<u8>)>>,
    /// When the status line last changed (shown for a few seconds in the toolbar).
    status_seen: String,
    status_at: Option<std::time::Instant>,
    /// The photo the filmstrip last scrolled to.
    film_centered: Option<i64>,
    film_offset: f32,
    /// The video playing in the single-photo view.
    video: Option<video::VideoView>,
    /// Visual Search, faces and people, duplicates.
    find: find::FindState,
    /// Photo Merge dialog and background merges.
    merge: merge::MergeUi,
    /// The Magnets tab, made when first opened.
    mag: Option<magnets::MagnetsUi>,
    /// Compare and Survey.
    cmp: compare::CmpUi,
    /// Manual and first-time tour.
    help: help::HelpUi,
    /// Which extensions are added (Magnets).
    ext: extensions::Extensions,
    /// The Extensions window is open.
    ext_open: bool,
    /// Check for Updates: its window and where it's up to.
    updates_open: bool,
    update: updates::Update,
}

fn source(r: &ImageRecord) -> Source {
    Source { path: r.path.clone(), file_size: r.file_size, mtime: r.mtime, flip: r.flip }
}

/// Largest rect with the texture's aspect ratio that fits in `area`, centred.
fn fit(tex: Vec2, area: Rect) -> Rect {
    let s = (area.width() / tex.x).min(area.height() / tex.y);
    Rect::from_center_size(area.center(), tex * s)
}

fn to_texture(ctx: &egui::Context, name: String, img: &image::RgbaImage) -> TextureHandle {
    let color = ColorImage::from_rgba_unmultiplied([img.width() as usize, img.height() as usize], &tseva_develop::display::convert_rgba(img.as_raw()));
    ctx.load_texture(name, color, TextureOptions::LINEAR)
}

/// The author's Buy Me a Coffee page.
const COFFEE_URL: &str = "https://buymeacoffee.com/rghnav123r";

fn open_coffee_page() {
    let _ = std::process::Command::new("explorer").arg(COFFEE_URL).spawn();
}

fn stars(n: u8) -> String {
    (0..5).map(|i| if i < n { '★' } else { '☆' }).collect()
}

/// Pick = white flag, reject = red cross. Drawn as shapes: the bundled fonts lack a flag glyph.
fn draw_flag(p: &egui::Painter, c: egui::Pos2, flag: Flag) {
    match flag {
        Flag::Pick => {
            let pole = egui::Stroke::new(1.5, Color32::WHITE);
            p.line_segment([c + vec2(-5.0, 7.0), c + vec2(-5.0, -7.0)], pole);
            p.add(egui::Shape::convex_polygon(
                vec![c + vec2(-5.0, -7.0), c + vec2(6.0, -3.5), c + vec2(-5.0, 0.0)],
                Color32::WHITE,
                egui::Stroke::NONE,
            ));
        }
        Flag::Rejected => {
            let s = egui::Stroke::new(2.0, Color32::from_rgb(235, 70, 70));
            p.line_segment([c + vec2(-5.0, -5.0), c + vec2(5.0, 5.0)], s);
            p.line_segment([c + vec2(-5.0, 5.0), c + vec2(5.0, -5.0)], s);
        }
        Flag::None => {}
    }
}

fn label_color(c: ColorLabel) -> Option<Color32> {
    match c {
        ColorLabel::None => None,
        ColorLabel::Red => Some(Color32::from_rgb(220, 60, 60)),
        ColorLabel::Yellow => Some(Color32::from_rgb(230, 200, 40)),
        ColorLabel::Green => Some(Color32::from_rgb(70, 180, 80)),
        ColorLabel::Blue => Some(Color32::from_rgb(60, 120, 230)),
        ColorLabel::Purple => Some(Color32::from_rgb(160, 80, 200)),
    }
}

fn fmt_shutter(s: f32) -> String {
    if s > 0.0 && s < 1.0 {
        format!("1/{:.0}s", 1.0 / s)
    } else {
        format!("{s}s")
    }
}

impl TsevaApp {
    pub fn new(cc: &eframe::CreationContext<'_>, data_dir: PathBuf, start_folder: Option<PathBuf>) -> Self {
        crate::theme::apply(&cc.egui_ctx);
        let light = crate::theme::wants_light(&crate::theme::saved(&data_dir), &cc.egui_ctx);
        crate::theme::set_light(&cc.egui_ctx, light);
        title_bar(cc, !light);
        // Which graphics card draws the window (the fast one is asked for), for diagnosis.
        if let Some(rs) = &cc.wgpu_render_state {
            let info = rs.adapter.get_info();
            eprintln!("GPU: {} ({:?}, {:?})", info.name, info.device_type, info.backend);
        }
        // The window's GPU connection also does the heavy editing work (one connection, not two).
        if let Some(rs) = &cc.wgpu_render_state {
            tseva_develop::use_gpu(rs.device.clone(), rs.queue.clone(), rs.adapter.get_info().name);
        }
        eprintln!("Editing on: {}", tseva_develop::compute_gpu_name().unwrap_or_else(|| "CPU".into()));
        // Ctrl +/-/0 zoom the photo, not the whole interface.
        cc.egui_ctx.options_mut(|o| o.zoom_with_keyboard = false);
        // The catalog last used (File > Open / New Catalog), else the default one.
        let catalog_path = catalogs::recent(&data_dir).into_iter().find(|p| p.is_file()).unwrap_or_else(|| data_dir.join("catalog.sqlite"));
        catalogs::remember(&data_dir, &catalog_path);
        let rel = reliability::State::start(&data_dir);
        let (catalog, recovery) = reliability::open_checked(&catalog_path, &data_dir);
        let cache = Arc::new(ThumbCache::new(data_dir.join("thumbs")));
        let loader = Loader::new(cc.egui_ctx.clone(), cache, DISPLAY_EDGE);
        let last = catalog.setting("last_folder").ok().flatten().map(PathBuf::from);
        // AI models load in the background so startup stays instant.
        let model_dir = tseva_ai::find_models(Some(&data_dir));
        // AI masks (Subject, People): the models load on first use, in the background.
        if let Some(dir) = &model_dir {
            let seg = tseva_ai::Segmenter::new(dir);
            tseva_develop::set_segmenter(Box::new(move |rgb, w, h, k| seg.run_rgb(rgb, w, h, k)));
        }
        // Depth (Lens Blur, Depth Range), Landscape and Objects masks, Generative Remove.
        if let Some(dir) = &model_dir {
            register_edit_ai(dir);
        }
        // AI Denoise: the model is read on first use; results are kept in the data folder.
        if let Some(m) = tseva_ai::model_dirs(Some(&data_dir)).into_iter().map(|d| d.join(tseva_ai::DENOISE_FILE)).find(|p| p.is_file()) {
            tseva_develop::set_denoise_model(move || tseva_ai::load_denoise_weights(&m).map_err(|e| eprintln!("AI Denoise: {e}")).ok());
        }
        tseva_develop::set_ai_denoise_dir(data_dir.join("denoise"));
        tseva_develop::set_lut_dir(data_dir.join("LUTs"));
        tseva_develop::set_ai_mask_dir(data_dir.join("aimasks"));
        let models: Arc<std::sync::OnceLock<Option<Arc<tseva_ai::Models>>>> = Default::default();
        {
            let (models, dir) = (models.clone(), model_dir.clone());
            std::thread::spawn(move || {
                let m = dir.and_then(|d| tseva_ai::Models::load(&d).map_err(|e| eprintln!("AI models: {e}")).ok());
                let _ = models.set(m.map(Arc::new));
            });
        }
        let lib = library::LibData::load(&catalog);
        let mut app = Self {
            ai_available: model_dir.is_some(),
            models,
            catalog,
            catalog_path,
            autosave_at: std::time::Instant::now(),
            loader,
            folder: None,
            records: Vec::new(),
            visible: Vec::new(),
            pos_of: HashMap::new(),
            selected: None,
            view: View::Grid,
            filter: Default::default(),
            smart_filter: None,
            lib,
            shown: None,
            show_filter_bar: false,
            show_meta: false,
            prompt: None,
            keyword_dialog: None,
            meta_edit: None,
            thumb_size: 200.0,
            auto_advance: false,
            grid_cols: 1,
            grid_scroll: 0.0,
            grid_view_h: 0.0,
            scroll_to_selected: false,
            thumbs: HashMap::new(),
            failed: HashMap::new(),
            displays: HashMap::new(),
            full: None,
            zoomed: false,
            zoom_request: None,
            zoom_scale: 1.0,
            pan: Vec2::ZERO,
            import: None,
            status: String::new(),
            shot: std::env::var("TSEVA_SCREENSHOT").ok().map(|p| (PathBuf::from(p), 0, false)),
            ctx: cc.egui_ctx.clone(),
            analyses: HashMap::new(),
            analyzer: None,
            groups: Vec::new(),
            groups_dirty: true,
            show_singles: false,
            best_only: false,
            best_ids: Default::default(),
            verdicts: Default::default(),
            show_best_when_done: false,
            return_view: View::Grid,
            history: history::History::default(),
            egui_ctx: cc.egui_ctx.clone(),
            dev: None,
            recent: Vec::new(),
            export: None,
            export_dialog: None,
            export_settings: export::ExportSettings::load(&data_dir),
            theme_choice: crate::theme::saved(&data_dir),
            colour: colour::Colour::load(&data_dir),
            menu_actions: Vec::new(),
            test_click: 0,
            lens_defaults: lens_defaults::load(&data_dir),
            data_dir: data_dir.clone(),
            mask_lib: masks::MaskLibrary::load(Some(data_dir.clone())),
            last_edit: None,
            show_info: true,
            also: HashSet::new(),
            sync_dialog: None,
            // Crop and masks are photo-specific: off unless ticked.
            sync_groups: sync::default_groups(),
            match_look: false,
            help: Default::default(),
            ext: extensions::Extensions::load(&data_dir),
            ext_open: std::env::var("TSEVA_SCREENSHOT_VIEW").is_ok_and(|m| m == "extensions"),
            updates_open: std::env::var("TSEVA_SCREENSHOT_VIEW").is_ok_and(|m| m == "updates"),
            update: Default::default(),
            matching: None,
            copied: None,
            reference: None,
            reference_id: None,
            importer: None,
            catalog_dialog: None,
            lr_import: None,
            rel,
            focus: Default::default(),
            confirm_remove: None,
            last_sync: None,
            edited_thumbs: HashMap::new(),
            edited_thumb_rx: None,
            status_seen: String::new(),
            status_at: None,
            film_centered: None,
            film_offset: 0.0,
            video: None,
            find: find::FindState::new(&data_dir),
            merge: Default::default(),
            mag: None,
            cmp: Default::default(),
        };
        app.rel.recovery = recovery;
        if let Some(f) = start_folder.or(last).filter(|f| f.is_dir()) {
            app.open_folder(&cc.egui_ctx, f);
        }
        app
    }

    fn screenshot_hook(&mut self, ctx: &egui::Context) {
        let mode = std::env::var("TSEVA_SCREENSHOT_VIEW").unwrap_or_default();
        self.reliability_screenshot(&mode);
        self.video_screenshot_setup(&mode, self.shot.as_ref().map_or(0, |s| s.1));
        if mode == "cull" && self.shot.as_ref().is_some_and(|s| s.1 == 5) && self.selected.is_some() {
            self.choose_best(); // as if the button was pressed
        }
        if mode.starts_with("import") && self.shot.as_ref().is_some_and(|s| s.1 == 5) && self.view != View::Import {
            if let Some(f) = self.folder.clone() {
                self.open_import();
                self.import_source(f);
            }
        }
        if mode == "grid-library" && self.shot.as_ref().is_some_and(|s| s.1 == 5) {
            (self.show_filter_bar, self.show_meta) = (true, true);
        }
        // The Folders panel and the metadata panel with the IPTC fields; -capture adds the
        // Edit Capture Time dialog, -kwset the keyword set editor.
        if mode.starts_with("library-folders") && self.shot.as_ref().is_some_and(|s| s.1 == 5) {
            (self.lib.show_folders, self.show_meta) = (true, true);
            ctx.data_mut(|m| m.insert_persisted(egui::Id::unique(("section", "IPTC")), true));
            match mode.as_str() {
                "library-folders-capture" => self.run_lib_action(ctx, organize::LibAction::CaptureTime),
                "library-folders-kwset" => self.run_lib_action(ctx, organize::LibAction::EditKeywordSet),
                _ => {}
            }
        }
        if mode == "export" && self.shot.as_ref().is_some_and(|s| s.1 == 5) && self.selected.is_some() {
            self.open_export_dialog();
        }
        self.lr_shot_setup(ctx, &mode, self.shot.as_ref().map_or(0, |s| s.1));
        if mode == "catalog-new" && self.shot.as_ref().is_some_and(|s| s.1 == 5) {
            self.open_catalog_dialog(false);
            if let Some(d) = &mut self.catalog_dialog {
                d.set_name("Weddings 2026");
            }
        }
        if mode == "import-cull" && self.importer.as_ref().is_some_and(|i| !i.busy() && !i.files.is_empty() && !i.culled()) {
            self.import_cull();
        }
        if let (true, Some(d)) = (mode.starts_with("develop-proof") || mode.starts_with("develop-hdr"), self.dev.as_mut()) {
            if d.img.is_some() {
                proof_view::screenshot_setup(&mode, d);
            }
        }
        let develop_ready = if mode.starts_with("develop") && self.shot.as_ref().is_some_and(|s| s.1 >= 5) && self.selected.is_some() {
            if self.view != View::Develop {
                self.enter_develop();
            }
            let ready = self.dev_auto_when_ready();
            let ai_shot = if ready { self.dev.as_mut().and_then(|d| lens_blur::shot_mode(d, ctx, &mode)) } else { None };
            if let Some(r) = ai_shot {
                r
            } else if mode.starts_with("develop-masks") && ready {
                let d = self.dev.as_mut().unwrap();
                if d.params.masks.is_empty() {
                    masks::add_mask(d, 1);
                    d.params.masks[0].adj.exposure = -1.2;
                    d.params.masks[0].adj.dehaze = 20.0;
                    masks::add_mask(d, 2);
                    let m = &mut d.params.masks[1];
                    m.adj.exposure = 0.7;
                    m.adj.clarity = 20.0;
                    if let tseva_develop::MaskKind::Radial { c, r, .. } = &mut m.parts[0].kind {
                        (*c, *r) = ([0.45, 0.55], [0.14, 0.3]);
                    }
                    d.dirty = true;
                    if mode == "develop-masks-list" {
                        d.mask.sel = None;
                    }
                    false
                } else {
                    !d.dirty
                }
            } else if mode == "develop-people" && ready {
                let d = self.dev.as_mut().unwrap();
                if d.params.masks.is_empty() {
                    masks::use_tool(d, 2, None, tseva_develop::Op::Add);
                    d.params.masks[0].adj.exposure = 0.8;
                    d.dirty = true;
                    false
                } else {
                    d.mask.ai_seen[1] && !d.dirty && d.img.as_ref().is_some_and(|i| i.people().is_some())
                }
            } else if mode == "develop-crop" && ready {
                let d = self.dev.as_mut().unwrap();
                if d.tab != 1 {
                    d.tab = 1;
                    d.params.angle = 4.0;
                    d.params.crop_l = 0.08;
                    d.dirty = true;
                    false
                } else {
                    !d.dirty
                }
            } else if mode == "develop-look" && ready {
                // Color Grading and Detail open, the sections above closed.
                let d = self.dev.as_mut().unwrap();
                if d.params.look.get("cg.sh.sat") == 0.0 {
                    for (k, v) in [("cg.sh.hue", 215.0), ("cg.sh.sat", 45.0), ("cg.hi.hue", 40.0), ("cg.hi.sat", 30.0), ("vig.amount", -35.0)] {
                        *d.params.look.get_mut(k).unwrap() = v;
                    }
                    d.dirty = true;
                    ctx.data_mut(|m| {
                        for t in ["White Balance", "Tone", "Presence", "Tone Curve", "Color Mixer"] {
                            m.insert_persisted(egui::Id::unique(("section", t)), false);
                        }
                    });
                    false
                } else {
                    !d.dirty
                }
            } else if mode == "develop-history" && ready {
                // A few steps, a snapshot, the vectorscope and the Reference view.
                let second = self.record_at(1).map(|r| r.id);
                let d = self.dev.as_mut().unwrap();
                if d.tab != 3 {
                    d.tab = 3;
                    let mut p = d.params.clone();
                    for (k, v) in [("exposure", 0.4), ("contrast", 20.0), ("vibrance", 15.0)] {
                        d.undo.push(p.clone());
                        p = tseva_develop::Params::from_text(&format!("{};{k}={v}", p.to_text()));
                    }
                    d.undo.push(p.clone());
                    *p.look.get_mut("vig.amount").unwrap() = -25.0;
                    d.params = p;
                    d.dirty = true;
                    ctx.data_mut(|m| m.insert_persisted(egui::Id::unique("show_vectorscope"), true));
                    self.new_snapshot();
                    if let Some(id) = second {
                        self.set_reference(id);
                    }
                    false
                } else {
                    !d.dirty && self.reference.as_ref().is_some_and(|r| r.ready())
                }
            } else if mode == "develop-lens" && ready {
                let d = self.dev.as_mut().unwrap();
                if d.params.look.get("fringe.purple") == 0.0 {
                    if let Some(v) = d.params.look.get_mut("fringe.purple") {
                        *v = 8.0;
                    }
                    for t in ["White Balance", "Tone", "Presence", "Tone Curve", "Color Mixer", "Color Grading", "Detail", "Effects", "Calibration"] {
                        ctx.data_mut(|m| m.insert_persisted(egui::Id::unique(("section", t)), false));
                    }
                    ctx.data_mut(|m| m.insert_persisted(egui::Id::unique(("section", "Lens Corrections")), true));
                    d.fringe_pick = true;
                    d.dirty = true;
                    false
                } else {
                    !d.dirty
                }
            } else if mode == "develop-animal" && ready {
                let d = self.dev.as_mut().unwrap();
                if d.params.masks.is_empty() {
                    let mut m = tseva_develop::Mask::new(tseva_develop::MaskKind::Ai { what: 3, exclude: Vec::new() });
                    m.adj.exposure = 0.8;
                    m.adj.saturation = 30.0;
                    d.params.masks.push(m);
                    d.tab = 2;
                    d.mask.sel = Some(0);
                    d.mask.overlay = true;
                    d.dirty = true;
                    false
                } else {
                    !d.dirty && d.img.as_ref().is_some_and(|i| i.ai_mask_ready(3))
                }
            } else if mode == "develop-lasso" && ready {
                let d = self.dev.as_mut().unwrap();
                if d.params.masks.is_empty() {
                    let pts: Vec<[f32; 2]> = (0..40).map(|i| {
                        let t = i as f32 / 40.0 * std::f32::consts::TAU;
                        [0.62 + 0.12 * t.cos() + 0.03 * (3.0 * t).sin(), 0.45 + 0.3 * t.sin()]
                    }).collect();
                    let mut m = tseva_develop::Mask::new(tseva_develop::MaskKind::Lasso { pts, feather: 20.0 });
                    m.adj.exposure = 1.0;
                    m.name = "Mask 1".into();
                    d.params.masks.push(m);
                    d.tab = 2;
                    d.mask.sel = Some(0);
                    d.dirty = true;
                    false
                } else {
                    !d.dirty
                }
            } else if mode == "develop-remove" && ready {
                let d = self.dev.as_mut().unwrap();
                if d.tab != 4 {
                    d.tab = 4;
                    let img = d.img.clone().unwrap();
                    for (x, y, r) in [(0.33, 0.25, 0.03), (0.75, 0.6, 0.02)] {
                        let src = tseva_develop::find_source(&img, [x, y], r);
                        d.params.spots.push(tseva_develop::Spot { kind: tseva_develop::SpotKind::Remove, dst: [x, y], src, r, feather: 0.5, opacity: 1.0 });
                    }
                    d.spot.sel = Some(0);
                    d.dirty = true;
                    false
                } else {
                    !d.dirty
                }
            } else if mode == "develop-zoom" && ready {
                // Zoom to 100% once, then wait for the full-resolution render.
                if !self.zoomed {
                    // TSEVA_ZOOM=8 for 800% (default 100%).
                    self.zoom_request = Some(ZoomRequest::To(std::env::var("TSEVA_ZOOM").ok().and_then(|v| v.parse().ok()).unwrap_or(1.0)));
                    false
                } else {
                    self.dev.as_ref().is_some_and(|d| d.zoom_ready())
                }
            } else {
                ready
            }
        } else {
            false
        };
        let frame_now = self.shot.as_ref().map_or(0, |s| s.1);
        let find_ready = self.find_screenshot(ctx, &mode, frame_now);
        let develop_ready = develop_ready || self.merge_screenshot(&mode);
        let cmp_ready = self.cmp_screenshot(&mode, self.shot.as_ref().map_or(0, |s| s.1));
        let magnets_ready = self.magnets_screenshot(ctx, &mode, self.shot.as_ref().map_or(0, |s| s.1));
        let lr_ready = self.lr_shot_ready(&mode);
        if mode.starts_with("sync-match") && self.shot.as_ref().is_some_and(|s| s.1 == 5) && self.selected.is_some() {
            // Edit the first photo, select all, and sync with Match Look (dialog, or run it).
            if let Some(id) = self.selected {
                let _ = self.catalog.set_edit_params(id, "exposure=0.4;contrast=20;shadows=25;temp=8");
            }
            self.view = View::Grid;
            self.also = (0..self.visible.len()).filter_map(|p| self.record_at(p).map(|r| r.id)).filter(|id| Some(*id) != self.selected).collect();
            self.match_look = true;
            if mode == "sync-match" {
                self.open_settings_dialog(workflow::Purpose::Sync);
            } else {
                self.sync_now(sync::default_groups());
            }
        }
        // "loupe-edited" / "zoom-edited": a strong edit (black and white), then View, to show
        // that View draws the edit (zoomed: from the RAW at full size).
        if mode.ends_with("-edited") && self.shot.as_ref().is_some_and(|s| s.1 == 5) {
            if let Some(id) = self.selected {
                let t = "bw=1;contrast=30;exposure=0.3";
                let _ = self.catalog.set_edit_params(id, t);
                self.edit_changed(id, Some(t.to_string()));
                self.view = View::Loupe;
                if mode == "zoom-edited" {
                    self.zoom_request = Some(ZoomRequest::Toggle);
                }
            }
        }
        let Some((path, frames, requested)) = &mut self.shot else { return };
        if *frames == 5 && self.selected.is_some() && mode != "" {
            if mode.starts_with("sync-match") || mode.ends_with("-edited") || mode.starts_with("manual") || mode.starts_with("tour-") {
            } else if mode == "cull" || find_ready.is_some() || cmp_ready.is_some() || mode.starts_with("magnets") {
            } else {
                self.view = View::Loupe;
            }
            if mode == "focus" {
                self.focus.on = true;
            }
            if mode == "zoom" {
                self.zoom_request = Some(ZoomRequest::Toggle);
            }
        }
        *frames += 1;
        let loaded = self.import.is_none()
            && match self.view {
                View::Grid => self.visible.iter().take(8).all(|&i| self.thumbs.contains_key(&self.records[i].id)),
                View::Loupe if self.zoomed => self.full.is_some(),
                View::Loupe => self.selected.is_some_and(|id| self.displays.contains_key(&id)),
                View::Cull => self.analyzer.is_none() && !self.groups.is_empty() && *frames > 60,
                View::Develop => false, // decided below
                View::Import => self.importer.as_ref().is_some_and(|i| !i.busy() && !i.files.is_empty()) && *frames > 120,
                View::Magnets => magnets_ready,
                View::Compare | View::Survey => false,
            };
        let culling = mode == "cull" && (self.analyzer.is_some() || !self.best_only);
        let limit = if mode == "cull" || find_ready.is_some() || mode.contains("cull") { 60_000 } else if mode.starts_with("develop-lensblur") || mode.starts_with("develop-remove-gen") || mode.starts_with("develop-masks-") { 6_000 } else { 600 };
        let loaded = (loaded && find_ready.is_none() && cmp_ready.is_none() && !mode.starts_with("merge")) || develop_ready || find_ready == Some(true) || cmp_ready == Some(true);
        let loaded = loaded && (!mode.starts_with("lrcat") || lr_ready);
        let loaded = loaded && (mode != "sync-match-run" || (self.matching.is_none() && *frames > 240));
        let loaded = loaded && (mode != "updates" || !matches!(self.update, updates::Update::Checking(_)));
        // "view-menu" / "develop-menu": right-click the middle of the window once loaded.
        let wants_menu = mode.ends_with("-menu");
        if wants_menu && loaded && self.test_click == 0 {
            self.test_click = 1;
        }
        if self.test_click >= 1 {
            self.test_click += 1;
        }
        let loaded = loaded && (!wants_menu || self.test_click >= 10);
        if !*requested && *frames > 10 && ((loaded && !culling) || *frames > limit) {
            *requested = true;
            let (path, ctx2) = (path.clone(), ctx.clone());
            ctx.request_screenshot(move |img| {
                let [w, h] = img.resolution();
                let bytes: Vec<u8> = img.pixels().iter().flat_map(|c| c.to_array()).collect();
                if let Some(buf) = image::RgbaImage::from_raw(w as u32, h as u32, bytes) {
                    let _ = buf.save(&path);
                }
                // TSEVA_SCREENSHOT_STAY=1 keeps the window open for hands-on testing.
                if std::env::var_os("TSEVA_SCREENSHOT_STAY").is_none() {
                    ctx2.send_viewport_cmd(egui::ViewportCommand::Close);
                }
                ctx2.request_repaint();
            });
        }
        ctx.request_repaint();
    }

    // ---------------------------------------------------------------- data

    fn open_folder(&mut self, ctx: &egui::Context, folder: PathBuf) {
        let folder = std::path::absolute(&folder).unwrap_or(folder);
        let _ = self.catalog.set_setting("last_folder", &folder.to_string_lossy());
        ctx.send_viewport_cmd(egui::ViewportCommand::Title(format!(
            "TSEVA — {}",
            folder.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
        )));
        self.folder = Some(folder.clone());
        self.shown = None;
        self.find.people.source = None;
        self.find.ranked = None;
        self.smart_filter = None;
        self.thumbs.clear();
        self.failed.clear();
        self.displays.clear();
        self.full = None;
        self.selected = None;
        self.zoomed = false;
        self.grid_scroll = 0.0;
        self.view = View::Grid;
        self.analyzer = None;
        self.history.clear();
        self.commit_develop();
        self.dev = None;
        self.edited_thumbs.clear();
        self.edited_thumb_rx = None;
        self.analyses = self.catalog.analyses_in_folder(&folder, self.ai_available).unwrap_or_default();
        self.groups_dirty = true;
        // Show what the catalog already knows instantly; the import syncs in the background.
        self.reload_records();
        self.load_edited_thumbs();

        let done = Arc::new(AtomicUsize::new(0));
        let total = Arc::new(AtomicUsize::new(0));
        let (tx, rx) = channel();
        let (d, t, cat_path, ctx2) = (done.clone(), total.clone(), self.catalog_path.clone(), ctx.clone());
        std::thread::spawn(move || {
            let result = Catalog::open(&cat_path).map_err(|e| e.to_string()).and_then(|mut c| {
                c.import_folder(&folder, &|n, of| {
                    d.store(n, Ordering::Relaxed);
                    t.store(of, Ordering::Relaxed);
                    if n % 16 == 0 {
                        ctx2.request_repaint();
                    }
                })
                .map_err(|e| e.to_string())
            });
            let _ = tx.send(result);
            ctx2.request_repaint();
        });
        self.import = Some(ImportJob { done, total, rx });
        self.status = "Reading folder…".into();
    }

    fn poll_import(&mut self) {
        let Some(job) = &self.import else { return };
        let Ok(result) = job.rx.try_recv() else { return };
        self.import = None;
        match result {
            Ok(r) => {
                self.status = format!("{} new, {} changed, {} removed", r.added, r.updated, r.removed);
                if !r.failed.is_empty() {
                    self.status += &format!(", {} unreadable", r.failed.len());
                }
                // Changed files need fresh thumbnails.
                if r.updated > 0 {
                    self.thumbs.clear();
                }
                if r.added > 0 {
                    // New photos may have brought keywords and titles from XMP sidecars.
                    self.lib.reload(&self.catalog);
                }
                self.lib.reload_folders(&self.catalog);
                self.reload_records();
                self.faces_after_import(r.added);
                if let Some(folder) = &self.folder {
                    self.analyses = self.catalog.analyses_in_folder(folder, self.ai_available).unwrap_or_default();
                }
                self.groups_dirty = true;
                // Culling runs only when the user presses "Choose best photos".
            }
            Err(e) => self.status = format!("Import failed: {e}"),
        }
    }

    pub(super) fn reload_records(&mut self) {
        self.reload_records_keep(0);
    }

    /// Reads the photos shown (the collection's, else the folder's) again; the selection
    /// stays if it's still there, else whatever sits at `pos` is selected.
    pub(super) fn reload_records_keep(&mut self, pos: usize) {
        let res = match self.collection_records() {
            Some(r) => r,
            None => {
                let Some(folder) = &self.folder else { return };
                self.catalog.images_in_folder(folder)
            }
        };
        match res {
            Ok(r) => self.records = r,
            Err(e) => self.status = format!("Catalog error: {e}"),
        }
        self.lib.search_dirty = true;
        self.refresh_metadata_lists();
        self.rebuild_visible(pos);
    }

    /// Recomputes the filtered list. If the selection got filtered out, selects
    /// whatever now sits at `fallback_pos`.
    fn rebuild_visible(&mut self, fallback_pos: usize) {
        self.visible = self.filtered_indices();
        self.pos_of = self.visible.iter().enumerate().map(|(p, &i)| (self.records[i].id, p)).collect();
        let still_there = self.selected.is_some_and(|id| self.pos_of.contains_key(&id));
        if !still_there {
            self.selected = if self.visible.is_empty() {
                None
            } else {
                Some(self.records[self.visible[fallback_pos.min(self.visible.len() - 1)]].id)
            };
            self.scroll_to_selected = true;
        }
    }

    fn selected_pos(&self) -> Option<usize> {
        self.selected.and_then(|id| self.pos_of.get(&id).copied())
    }

    fn record_at(&self, pos: usize) -> Option<&ImageRecord> {
        self.visible.get(pos).map(|&i| &self.records[i])
    }

    pub(super) fn select_pos(&mut self, pos: usize) {
        if let Some(id) = self.record_at(pos).map(|r| r.id) {
            self.also.clear();
            self.selected = Some(id);
            self.scroll_to_selected = true;
        }
    }

    fn move_by(&mut self, delta: isize) {
        if self.visible.is_empty() {
            return;
        }
        let cur = self.selected_pos().unwrap_or(0) as isize;
        let next = (cur + delta).clamp(0, self.visible.len() as isize - 1);
        self.select_pos(next as usize);
    }

    /// Applies an edit to the selected photo, saves it, then refilters.
    fn edit(&mut self, f: impl FnOnce(&Catalog, &mut ImageRecord) -> Result<(), tseva_catalog::DbError>) {
        let cmp = self.cmp_target();
        let (pos, idx) = match cmp {
            Some(id) => match self.records.iter().position(|r| r.id == id) {
                Some(i) => (0, i),
                None => return,
            },
            None => {
                let Some(pos) = self.selected_pos() else { return };
                (pos, self.visible[pos])
            }
        };
        let before = self.marks_at(idx);
        if let Err(e) = f(&self.catalog, &mut self.records[idx]) {
            self.status = format!("Could not save: {e}");
            return;
        }
        let after = self.marks_at(idx);
        let r = &self.records[idx];
        self.history.push(history::describe(before, after, &r.file_name), vec![history::Change { id: r.id, before, after }]);
        // Compare and Survey keep every photo shown; the grid is refiltered when they close.
        if cmp.is_some() {
            return;
        }
        let was_visible_after = self.passes_idx(idx);
        if self.auto_advance && was_visible_after {
            self.move_by(1);
        }
        // If the photo no longer matches the filter it disappears; the next one
        // slides into its position and gets selected.
        self.rebuild_visible(pos);
    }

    // ---------------------------------------------------------------- input

    fn collect_actions(ctx: &egui::Context) -> Vec<Action> {
        if ctx.egui_wants_keyboard_input() {
            return Vec::new();
        }
        ctx.input(|i| {
            let mut out = Vec::new();
            for e in &i.events {
                let egui::Event::Key { key, physical_key, pressed: true, modifiers, repeat } = e else { continue };
                if modifiers.command {
                    match key {
                        Key::K => out.push(Action::Keywords),
                        Key::F => out.push(Action::Find(find::FindAction::VisualSearch)),
                        Key::H if !modifiers.shift => out.push(Action::Merge(merge::MergeKind::Hdr)),
                        Key::M if !modifiers.shift => out.push(Action::Merge(merge::MergeKind::Pano)),
                        Key::G if modifiers.shift => out.push(Action::Unstack),
                        Key::G => out.push(Action::Stack),
                        Key::D => out.push(Action::DeselectAll),
                        Key::O => out.push(Action::OpenFolder),
                        Key::S if modifiers.shift => out.push(Action::Sync),
                        Key::S => out.push(Action::Save),
                        Key::C if modifiers.shift => out.push(Action::Copy),
                        Key::V if modifiers.shift => out.push(Action::Paste),
                        Key::N => out.push(Action::NewSnapshot),
                        Key::Quote => out.push(Action::VirtualCopy),
                        Key::A => out.push(Action::SelectAll),
                        Key::OpenBracket => out.push(Action::RotateLeft),
                        Key::CloseBracket => out.push(Action::RotateRight),
                        Key::I if modifiers.shift => out.push(Action::Import),
                        Key::E if modifiers.shift && modifiers.alt => out.push(Action::ExportPrevious),
                        Key::E if modifiers.shift => out.push(Action::Export),
                        Key::Z if modifiers.shift => out.push(Action::Redo),
                        Key::Z => out.push(Action::Undo),
                        Key::Y => out.push(Action::Redo),
                        Key::Plus | Key::Equals => out.push(Action::Zoom(ZoomRequest::By(1.25))),
                        Key::Minus => out.push(Action::Zoom(ZoomRequest::By(0.8))),
                        Key::Num0 => out.push(Action::Zoom(ZoomRequest::Fit)),
                        _ => {}
                    }
                    continue;
                }
                let a = match key {
                    Key::ArrowRight => Action::Move(1),
                    Key::ArrowLeft => Action::Move(-1),
                    Key::ArrowDown => Action::Row(1),
                    Key::ArrowUp => Action::Row(-1),
                    Key::Home => Action::First,
                    Key::End => Action::Last,
                    _ if *repeat => continue,
                    Key::C if modifiers.shift && !modifiers.alt => Action::Compare,
                    Key::R if modifiers.shift && !modifiers.alt => Action::Reference,
                    Key::F if modifiers.shift && !modifiers.alt => Action::ToggleFocus,
                    Key::Y if modifiers.alt && !modifiers.shift => Action::SplitViewVertical,
                    Key::B if modifiers.shift && !modifiers.alt => Action::ToggleBestOnly,
                    // Alt+1..9: a keyword of the active keyword set; Alt+0: the next set.
                    _ if modifiers.alt && !modifiers.shift && Self::digit(physical_key.unwrap_or(*key)).is_some() => {
                        match Self::digit(physical_key.unwrap_or(*key)).unwrap() {
                            0 => Action::Lib(organize::LibAction::NextKeywordSet),
                            d => Action::Lib(organize::LibAction::KeywordSlot(d)),
                        }
                    }
                    // Shift + a marking key: mark, then go to the next photo. Digits by their
                    // physical key (Shift+1 types "!").
                    _ if modifiers.shift && !modifiers.alt => match Self::mark_action(physical_key.unwrap_or(*key)) {
                        Some(a) => Action::Next(Box::new(a)),
                        None => continue,
                    },
                    // Shift/Alt + letter belong to the tools (Shift+M radial mask, …).
                    _ if modifiers.shift || modifiers.alt => continue,
                    Key::B => Action::QuickCollection,
                    Key::F7 => Action::Lib(organize::LibAction::FoldersPanel),
                    Key::S => Action::ToggleStack,
                    Key::OpenBracket => Action::RateBy(-1),
                    Key::CloseBracket => Action::RateBy(1),
                    k if Self::mark_action(*k).is_some() => Self::mark_action(*k).unwrap(),
                    Key::G | Key::Escape => Action::Grid,
                    Key::E | Key::Enter => Action::Loupe,
                    Key::C => Action::Cull,
                    Key::N => Action::Survey,
                    Key::L => Action::Cmp(compare::CmpCmd::Lock),
                    Key::F => Action::Cmp(compare::CmpCmd::Faces),
                    Key::Delete | Key::Backspace => Action::Cmp(compare::CmpCmd::Remove),
                    Key::D => Action::Develop,
                    Key::Backslash => Action::BeforeAfter,
                    Key::Y => Action::SplitView,
                    Key::J => Action::Clipping,
                    Key::I => Action::ToggleInfo,
                    Key::R => Action::CropTool,
                    Key::Q => Action::RemoveTool,
                    Key::V => Action::BlackWhite,
                    Key::W => Action::WhiteBalancePicker,
                    Key::A => Action::AcceptSuggestion,
                    Key::Space => Action::ToggleView,
                    Key::Z => Action::Zoom(ZoomRequest::Toggle),
                    Key::Comma => Action::Video(video::VideoCmd::Step(-1)),
                    Key::Period => Action::Video(video::VideoCmd::Step(1)),
                    Key::M => Action::Video(video::VideoCmd::Mute),
                    Key::O => Action::Find(find::FindAction::People),
                    _ => continue,
                };
                out.push(a);
            }
            out
        })
    }

    fn digit(k: Key) -> Option<u8> {
        let keys = [Key::Num0, Key::Num1, Key::Num2, Key::Num3, Key::Num4, Key::Num5, Key::Num6, Key::Num7, Key::Num8, Key::Num9];
        keys.iter().position(|x| *x == k).map(|d| d as u8)
    }

    /// The action of a marking key (stars, labels, flags), if it is one.
    fn mark_action(k: Key) -> Option<Action> {
        Some(match k {
            Key::Num0 => Action::Rate(0),
            Key::Num1 => Action::Rate(1),
            Key::Num2 => Action::Rate(2),
            Key::Num3 => Action::Rate(3),
            Key::Num4 => Action::Rate(4),
            Key::Num5 => Action::Rate(5),
            Key::Num6 => Action::Color(ColorLabel::Red),
            Key::Num7 => Action::Color(ColorLabel::Yellow),
            Key::Num8 => Action::Color(ColorLabel::Green),
            Key::Num9 => Action::Color(ColorLabel::Blue),
            Key::P => Action::SetFlag(Flag::Pick),
            Key::X => Action::SetFlag(Flag::Rejected),
            Key::U => Action::SetFlag(Flag::None),
            _ => return None,
        })
    }

    fn apply(&mut self, ctx: &egui::Context, a: Action) {
        match a {
            Action::Find(f) => self.run_find_action(ctx, f),
            Action::Compare => self.open_compare(),
            Action::Survey => self.open_survey(),
            Action::Cmp(c) => self.cmp_cmd(c),
            // Inside Compare and Survey the arrows, S and Shift+mark work on the photos shown.
            Action::Next(inner) if self.in_compare_views() => {
                self.apply(ctx, *inner);
                self.cmp_advance();
            }
            Action::Move(d) if self.view == View::Compare => self.cmp_cmd(compare::CmpCmd::Step(d)),
            Action::Move(d) if self.view == View::Survey => self.cmp_move_focus(d, 0),
            Action::Row(d) if self.view == View::Survey => self.cmp_move_focus(0, d),
            Action::Row(d) if self.view == View::Compare => self.cmp_cmd(if d < 0 { compare::CmpCmd::MakeSelect } else { compare::CmpCmd::Swap }),
            Action::ToggleStack if self.view == View::Compare => self.cmp_cmd(compare::CmpCmd::Swap),
            Action::First | Action::Last if self.in_compare_views() => {}
            Action::Zoom(z) if self.in_compare_views() => self.cmp_zoom(z),
            // Esc in the grid ends a search or a person's photos.
            Action::Grid if self.view == View::Grid && !self.find.people.open && (self.find.ranked.is_some() || self.find.bar || self.find.people.source.is_some()) => self.end_search(),
            Action::Next(inner) => {
                let was = self.auto_advance;
                self.auto_advance = true;
                self.apply(ctx, *inner);
                self.auto_advance = was;
            }
            // In the mask and retouch tools [ and ] change the brush size.
            Action::RateBy(_) if self.view == View::Develop && self.dev.as_ref().is_some_and(|d| matches!(d.tab, 2 | 4)) => {}
            Action::RateBy(d) => self.edit(|c, r| {
                let n = (r.rating as i8 + d).clamp(0, 5) as u8;
                c.set_rating(r.id, n)?;
                r.rating = n;
                Ok(())
            }),
            Action::FilterBar => {
                self.show_filter_bar = !self.show_filter_bar;
                if self.show_filter_bar && self.view != View::Grid {
                    self.apply(ctx, Action::Grid);
                }
            }
            Action::MetaPanel => self.show_meta = !self.show_meta,
            Action::QuickCollection => self.toggle_quick(),
            Action::Keywords => self.open_keyword_dialog(),
            Action::Stack => self.stack_selection(),
            Action::Unstack => self.unstack_selection(),
            Action::ToggleStack if self.view != View::Develop => self.toggle_stack(),
            Action::ToggleStack => proof_view::toggle_soft_proof(self.dev.as_mut()),
            Action::AllStacks(c) => self.set_all_stacks(c),
            Action::AutoStack(s) => self.auto_stack(s),
            Action::Lib(a) => self.run_lib_action(ctx, a),
            Action::Video(c) => self.video_command(c),
            Action::Merge(k) => self.open_merge(k),
            Action::ReadXmp => self.read_xmp(),
            Action::DeselectAll => {
                self.also.clear();
                if self.view == View::Grid {
                    self.selected = None;
                }
                self.status = "Nothing selected".into();
            }
            Action::Move(d) => self.move_by(d),
            Action::Row(d) => {
                let step = if self.view == View::Grid { self.grid_cols as isize } else { 1 };
                self.move_by(d * step);
            }
            Action::First => self.select_pos(0),
            Action::Last => self.select_pos(self.visible.len().saturating_sub(1)),
            Action::Rate(n) => self.edit(|c, r| {
                c.set_rating(r.id, n)?;
                r.rating = n;
                Ok(())
            }),
            // In the crop tool X swaps the crop between portrait and landscape.
            Action::SetFlag(Flag::Rejected) if self.view == View::Develop && self.dev.as_ref().is_some_and(|d| d.tab == 1) => {
                let a = self.dev.as_ref().map_or(-1.0, |d| d.crop_aspect);
                if a > 0.0 {
                    self.set_crop_aspect(1.0 / a);
                }
            }
            Action::SetFlag(f) => self.edit(|c, r| {
                c.set_flag(r.id, f)?;
                r.flag = f;
                Ok(())
            }),
            Action::Color(l) => self.edit(|c, r| {
                let l = if r.color_label == l { ColorLabel::None } else { l };
                c.set_color_label(r.id, l)?;
                r.color_label = l;
                Ok(())
            }),
            Action::Cull => self.choose_best(),
            Action::AcceptSuggestion => self.apply_suggestion(),
            Action::ToggleBestOnly => {
                self.best_only = !self.best_only;
                let pos = self.selected_pos().unwrap_or(0);
                self.rebuild_visible(pos);
            }
            Action::Undo => {
                if !self.undo_sync() && !(self.view == View::Develop && self.develop_undo(false)) {
                    self.undo();
                }
            }
            Action::Redo => {
                if !(self.view == View::Develop && self.develop_undo(true)) {
                    self.redo();
                }
            }
            Action::Develop => self.enter_develop(),
            Action::Import => self.open_import(),
            Action::Magnets if self.ext.magnets => self.open_magnets(),
            Action::Magnets => self.ext_open = true,
            Action::DevAuto | Action::DevPrevious | Action::DevReset => {
                let previous = self.last_edit.clone().filter(|(id, _)| Some(*id) != self.dev.as_ref().map(|d| d.id)).map(|(_, p)| p);
                let (iso, crop) = self.selected_pos().and_then(|p| self.record_at(p)).map_or((100.0, 1.0), |r| (r.iso, r.crop_factor()));
                let lens_def = self.lens_default();
                if let (View::Develop, Some(d)) = (self.view, &mut self.dev) {
                    let before = d.params.clone();
                    match a {
                        Action::DevAuto => {
                            if let Some(img) = &d.img {
                                d.params = tseva_develop::auto_tone(img, &d.params);
                                tseva_develop::auto_noise(&mut d.params.look, iso, crop);
                            }
                        }
                        Action::DevPrevious => {
                            if let Some(p) = previous {
                                d.params = p;
                            }
                        }
                        _ => {
                            d.params = tseva_develop::Params::default();
                            if let Some(v) = lens_def {
                                lens_defaults::apply(&mut d.params, v);
                            }
                        }
                    }
                    if d.params != before {
                        d.undo.push(before);
                        d.redo.clear();
                        d.dirty = true;
                        d.before = false;
                    }
                }
            }
            Action::DevTab(t) => {
                if self.view != View::Develop {
                    self.enter_develop();
                }
                if let Some(d) = &mut self.dev {
                    d.tab = t;
                }
            }
            Action::Reveal => {
                if let Some(r) = self.selected_pos().and_then(|p| self.record_at(p)) {
                    let _ = std::process::Command::new("explorer").arg(format!("/select,{}", r.path.to_string_lossy())).spawn();
                }
            }
            Action::ToggleFocus => {
                self.focus.on = !self.focus.on;
                self.status = if self.focus.on { "Showing focus points (Shift+F)".into() } else { "Focus points hidden".into() };
            }
            Action::Export => self.open_export_dialog(),
            Action::ExportPrevious => self.export_with_previous(),
            // In the Library, I shows the metadata panel; in Edit, the photo info.
            Action::ToggleInfo if matches!(self.view, View::Grid | View::Loupe) => self.show_meta = !self.show_meta,
            Action::ToggleInfo => self.show_info = !self.show_info,
            Action::Sync => self.open_sync_dialog(),
            Action::Save => self.save_all(),
            Action::Copy => self.open_settings_dialog(workflow::Purpose::Copy),
            Action::Paste => self.paste_settings(),
            Action::VirtualCopy => self.create_virtual_copy(),
            Action::RemoveTool => {
                if self.view != View::Develop {
                    self.enter_develop();
                }
                if let Some(d) = &mut self.dev {
                    d.tab = if d.tab == 4 { 0 } else { 4 };
                }
            }
            Action::NewSnapshot if self.view == View::Develop => self.new_snapshot(),
            Action::NewSnapshot => {}
            Action::Reference => {
                if self.view != View::Develop {
                    self.enter_develop();
                }
                self.toggle_reference();
            }
            Action::CropTool => {
                if self.view != View::Develop {
                    self.enter_develop();
                }
                if let Some(d) = &mut self.dev {
                    d.tab = if d.tab == 1 { 0 } else { 1 };
                }
            }
            Action::RotateLeft | Action::RotateRight if self.view == View::Develop => self.rotate_quarter(if matches!(a, Action::RotateRight) { 1 } else { -1 }),
            Action::RotateLeft | Action::RotateRight => self.rotate_selected(if matches!(a, Action::RotateRight) { 1 } else { -1 }),
            Action::SelectAll => {
                self.also = (0..self.visible.len()).filter_map(|p| self.record_at(p).map(|r| r.id)).filter(|id| Some(*id) != self.selected).collect();
                self.status = format!("{} photos selected", self.also.len() + 1);
            }
            Action::BlackWhite | Action::WhiteBalancePicker if self.view == View::Develop => {
                if let Some(d) = &mut self.dev {
                    d.toggle(matches!(a, Action::BlackWhite));
                }
            }
            Action::BlackWhite | Action::WhiteBalancePicker => {}
            Action::Library => {
                self.commit_develop();
                self.view = if self.return_view == View::Loupe { View::Loupe } else { View::Grid };
                self.scroll_to_selected = true;
            }
            Action::Clipping => {
                if let (View::Develop, Some(d)) = (self.view, &mut self.dev) {
                    d.clipping = !d.clipping;
                    self.dev_force_render();
                }
            }
            Action::SplitView | Action::SplitViewVertical => {
                let vertical = matches!(a, Action::SplitViewVertical);
                if let (View::Develop, Some(d)) = (self.view, &mut self.dev) {
                    // The same key turns it off; the other key switches direction.
                    d.split.pos = if d.split.pos.is_some() && d.split.vertical == vertical { None } else { Some(0.5) };
                    d.split.vertical = vertical;
                    d.before = false;
                    self.dev_force_render();
                }
            }
            // In the grid, \ shows the Library Filter bar.
            Action::BeforeAfter if self.view == View::Grid => self.show_filter_bar = !self.show_filter_bar,
            Action::BeforeAfter => {
                if let (View::Develop, Some(d)) = (self.view, &mut self.dev) {
                    d.before = !d.before;
                    d.split.pos = None;
                    self.dev_force_render();
                }
            }
            Action::Grid => {
                // Esc steps back inside the Edit view first: a mask tool, an open mask, Crop.
                if self.view == View::Develop {
                    if let Some(d) = &mut self.dev {
                        if d.tab == 2 && masks::escape(d) {
                            return;
                        }
                        if d.tab == 1 {
                            d.tab = 0;
                            return;
                        }
                    }
                }
                self.commit_develop();
                let prev_view = self.view;
                self.view = match self.view {
                    View::Loupe | View::Develop if !matches!(self.return_view, View::Loupe | View::Develop) => self.return_view,
                    _ => View::Grid,
                };
                if matches!(prev_view, View::Compare | View::Survey) {
                    self.cmp_leave();
                }
                self.zoomed = false;
                self.scroll_to_selected = true;
            }
            Action::Loupe => {
                if self.selected.is_some() && self.view != View::Loupe {
                    self.return_view = self.view;
                    self.view = View::Loupe;
                }
            }
            Action::ToggleView if self.view == View::Loupe && self.selected_is_video() => self.video_command(video::VideoCmd::PlayPause),
            Action::ToggleView => {
                let next = if self.view == View::Grid { Action::Loupe } else { Action::Grid };
                self.apply(ctx, next);
            }
            Action::Zoom(z) => {
                if matches!(self.view, View::Loupe | View::Develop) {
                    self.zoom_request = Some(z);
                }
            }
            Action::OpenFolder => self.pick_folder(ctx),
        }
    }

    fn pick_folder(&mut self, ctx: &egui::Context) {
        let mut dialog = rfd::FileDialog::new().set_title("Open a folder of RAW photos");
        if let Some(f) = &self.folder {
            dialog = dialog.set_directory(f);
        }
        if let Some(folder) = dialog.pick_folder() {
            self.open_folder(ctx, folder);
        }
    }

    // ---------------------------------------------------------------- loading

    fn receive_images(&mut self, ctx: &egui::Context) {
        for done in self.loader.poll() {
            match done.result {
                Ok(img) => {
                    let name = format!("{:?}-{}", done.kind, done.id);
                    match done.kind {
                        Kind::Thumb => {
                            self.thumbs.insert(done.id, to_texture(ctx, name, &img));
                        }
                        Kind::Display => {
                            self.displays.insert(done.id, to_texture(ctx, name, &img));
                        }
                        Kind::Tile => {
                            if self.in_compare_views() && self.cmp.wants(done.id) {
                                self.cmp.keep_tile(done.id, to_texture(ctx, name, &img));
                            }
                        }
                        Kind::Full if self.in_compare_views() => {
                            if self.cmp.wants(done.id) {
                                self.cmp.keep_full(done.id, to_texture(ctx, name, &img));
                            }
                        }
                        Kind::Full => {
                            if self.selected == Some(done.id) {
                                self.full = Some((done.id, to_texture(ctx, name, &img)));
                            }
                        }
                    }
                }
                Err(e) => {
                    self.failed.insert(done.id, e);
                }
            }
        }
    }

    // ---------------------------------------------------------------- UI

    fn empty_state(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        let r = ui.max_rect();
        let c = r.center();
        let p = ui.painter();
        let (title, sub) = if self.folder.is_none() {
            ("TSEVA", "Import photos, or add a folder of RAW photos, to begin.")
        } else if self.import.is_some() {
            ("Reading photos…", "")
        } else if self.records.is_empty() {
            ("No photos here", "TSEVA reads RAW files from over 1,100 cameras, JPEG, PNG, TIFF, HEIC and videos.")
        } else {
            ("No photos match", "Change the filters (Filter menu or the filter bar, \\), or turn off Best Only.")
        };
        p.text(c - vec2(0.0, 40.0), Align2::CENTER_CENTER, title, FontId::proportional(28.0), theme::text());
        p.text(c - vec2(0.0, 8.0), Align2::CENTER_CENTER, sub, FontId::proportional(14.0), theme::text_dim());
        if self.folder.is_none() || self.records.is_empty() {
            let b = Rect::from_center_size(c + vec2(-84.0, 34.0), vec2(160.0, 32.0));
            if ui.put(b, egui::Button::new(RichText::new("Import Photos…").color(Color32::WHITE)).fill(theme::ACCENT)).on_hover_text("From a memory card or a folder, culled first if you like (Ctrl+Shift+I)").clicked() {
                self.open_import();
            }
            let b = Rect::from_center_size(c + vec2(84.0, 34.0), vec2(160.0, 32.0));
            if ui.put(b, egui::Button::new("Add a Folder…")).on_hover_text("Add a folder as it is (Ctrl+O)").clicked() {
                self.pick_folder(ctx);
            }
        }
    }

    fn grid(&mut self, ui: &mut egui::Ui) {
        // Ctrl+wheel resizes thumbnails in the grid.
        let d = ui.input(|i| i.zoom_delta());
        if d != 1.0 && ui.rect_contains_pointer(ui.max_rect()) {
            self.thumb_size = (self.thumb_size * d).clamp(100.0, 400.0);
        }
        let pad = 6.0;
        let side = self.thumb_size;
        // 4:3 boxes: landscape photos (most of them) fill them without big gaps.
        let cell = vec2(side + 2.0 * pad, side * 0.75 + 2.0 * pad + 18.0);
        let spacing = ui.spacing().item_spacing;
        let cols = (((ui.available_width() + spacing.x) / (cell.x + spacing.x)).floor() as usize).max(1);
        self.grid_cols = cols;
        let n = self.visible.len();
        let rows = n.div_ceil(cols);
        let pitch = cell.y + spacing.y;

        let mut area = egui::ScrollArea::vertical().id_salt("grid").auto_shrink([false, false]);
        // The viewport height is only known after the first frame; wait for it.
        if self.scroll_to_selected && self.grid_view_h > 0.0 {
            self.scroll_to_selected = false;
            if let Some(p) = self.selected_pos() {
                let top = (p / cols) as f32 * pitch;
                if top < self.grid_scroll {
                    area = area.vertical_scroll_offset(top);
                } else if top + cell.y > self.grid_scroll + self.grid_view_h {
                    area = area.vertical_scroll_offset((top + cell.y - self.grid_view_h).max(0.0));
                }
            }
        }

        let mut shown = 0..0;
        let mut clicked = None;
        let mut double_clicked = None;
        let mut menu_cmd: Option<(i64, photo_menu::PhotoCmd)> = None;
        let out = area.show_rows(ui, cell.y, rows, |ui, row_range| {
            shown = (row_range.start * cols)..(row_range.end * cols).min(n);
            for row in row_range {
                ui.horizontal(|ui| {
                    for col in 0..cols {
                        let pos = row * cols + col;
                        if pos >= n {
                            break;
                        }
                        let resp = self.cell(ui, self.visible[pos], cell, pad);
                        let rid = self.records[self.visible[pos]].id;
                        resp.context_menu(|ui| {
                            if let Some(c) = self.photo_menu(ui, rid) {
                                menu_cmd = Some((rid, c));
                            }
                        });
                        if resp.clicked() {
                            clicked = Some((pos, ui.input(|i| i.modifiers)));
                        }
                        if resp.double_clicked() {
                            double_clicked = Some(pos);
                        }
                    }
                });
            }
        });
        self.grid_scroll = out.state.clamped_offset().y;
        self.grid_view_h = out.inner_rect.height();

        if let Some((p, mods)) = clicked {
            self.click_pos(p, mods);
        }
        if let Some(p) = double_clicked {
            self.select_pos(p);
            self.view = View::Loupe;
        }
        if let Some((id, c)) = menu_cmd {
            let ctx = ui.ctx().clone();
            self.run_photo_cmd(&ctx, id, c);
        }
        self.request_thumbs(shown);
    }

    /// Asks the loader for what's on screen first, then a few screens of look-ahead.
    fn request_thumbs(&mut self, shown: std::ops::Range<usize>) {
        let n = self.visible.len();
        let page = shown.len().max(self.grid_cols);
        let ahead = shown.end..(shown.end + 2 * page).min(n);
        let behind = shown.start.saturating_sub(page)..shown.start;
        let order = shown.clone().chain(ahead.clone()).chain(behind.clone().rev());
        let wanted: Vec<(i64, Source)> = order
            .filter_map(|p| self.record_at(p))
            .filter(|r| !self.thumbs.contains_key(&r.id) && !self.failed.contains_key(&r.id))
            .map(|r| (r.id, source(r)))
            .collect();
        self.loader.want_thumbs(wanted);

        if self.thumbs.len() > MAX_THUMB_TEXTURES {
            let keep: HashSet<i64> = (behind.start..ahead.end)
                .filter_map(|p| self.record_at(p).map(|r| r.id))
                .collect();
            self.thumbs.retain(|id, _| keep.contains(id));
        }
    }

    /// One thumbnail tile for record index idx.
    fn cell(&self, ui: &mut egui::Ui, idx: usize, cell: Vec2, pad: f32) -> egui::Response {
        let (rect, resp) = ui.allocate_exact_size(cell, Sense::click());
        let r = &self.records[idx];
        let is_sel = self.selected == Some(r.id);
        let p = ui.painter_at(rect);
        // Photos sit on the background like in Photos.app: no card, a soft hover, a blue ring when selected.
        if is_sel || self.also.contains(&r.id) {
            p.rect_filled(rect, 10.0, theme::ACCENT.gamma_multiply(if theme::is_light() { 0.10 } else { 0.16 }));
        } else if resp.hovered() {
            p.rect_filled(rect, 10.0, theme::text().gamma_multiply(0.05));
        }

        let img_area = Rect::from_min_size(rect.min + vec2(pad, pad), vec2(cell.x - 2.0 * pad, cell.y - 2.0 * pad - 18.0));
        // Where the photo itself lands inside the square, so badges sit on the photo.
        let mut photo = fit(vec2(3.0, 2.0), img_area);
        if let Some(tex) = self.edited_thumbs.get(&r.id).or_else(|| self.thumbs.get(&r.id)) {
            let tint = if r.flag == Flag::Rejected { Color32::from_gray(70) } else { Color32::WHITE };
            photo = fit(tex.resolution_vec2(), img_area);
            egui::Image::new((tex.id(), photo.size())).corner_radius(4).tint(tint).paint_at(ui, photo);
        } else if let Some(e) = self.failed.get(&r.id) {
            let msg = if e.contains("HEIF") { "Needs HEIF extension" } else { "Unreadable" };
            p.text(img_area.center(), Align2::CENTER_CENTER, msg, FontId::proportional(13.0), Color32::LIGHT_RED);
        } else {
            p.rect_filled(fit(vec2(3.0, 2.0), img_area), 4.0, theme::text().gamma_multiply(0.08));
        }

        let text_y = rect.max.y - pad - 8.0;
        if r.rating > 0 {
            p.text(pos2(rect.min.x + pad, text_y), Align2::LEFT_CENTER, stars(r.rating), FontId::proportional(13.0), Color32::from_rgb(240, 200, 60));
        }
        draw_flag(&p, pos2(rect.max.x - pad - 7.0, text_y), r.flag);
        if let Some(c) = label_color(r.color_label) {
            let bar = Rect::from_min_max(pos2(rect.min.x + 2.0, rect.max.y - 4.0), pos2(rect.max.x - 2.0, rect.max.y - 1.0));
            p.rect_filled(bar, 1.0, c);
        }
        if r.is_video() {
            video::grid_badge(&p, photo, r);
        }
        // Culling results: BEST on the chosen frame of a burst, EYES CLOSED where it applies.
        let verdict = self.verdicts.get(&r.id);
        if let Some((v, n)) = verdict {
            if v.best && *n > 1 {
                pill(&p, photo.left_top() + vec2(6.0, 6.0), false, &format!("Best of {n}"), theme::GREEN);
            }
        }
        if self.analyses.get(&r.id).is_some_and(|a| a.eyes_closed > 0) {
            pill(&p, photo.right_top() + vec2(-6.0, 6.0), true, "Eyes closed", theme::RED);
        }
        // Quick Collection: a small dot by the flag.
        if self.lib.quick.contains(&r.id) {
            p.circle_filled(pos2(rect.max.x - pad - 24.0, text_y), 3.5, theme::text_dim());
        }
        // Stacks: a collapsed stack shows its count, an open one each photo's place.
        if let Some(st) = self.lib.stack_of.get(&r.id).and_then(|s| self.lib.stacks.get(s)) {
            let n = st.members.len();
            if st.collapsed {
                let edge = egui::Stroke::new(1.5, Color32::from_gray(120));
                p.line_segment([photo.right_top() + vec2(3.0, 3.0), photo.right_bottom() + vec2(3.0, 3.0)], edge);
                p.line_segment([photo.left_bottom() + vec2(3.0, 3.0), photo.right_bottom() + vec2(3.0, 3.0)], edge);
                pill(&p, photo.left_bottom() + vec2(6.0, -24.0), false, &format!("Stack of {n}"), Color32::from_black_alpha(190));
            } else {
                let k = st.members.iter().position(|m| *m == r.id).unwrap_or(0) + 1;
                pill(&p, photo.left_bottom() + vec2(6.0, -24.0), false, &format!("{k} of {n}"), Color32::from_black_alpha(140));
            }
        }
        if is_sel {
            p.rect_stroke(photo.expand(2.0), 6.0, egui::Stroke::new(2.5, theme::ACCENT), egui::StrokeKind::Outside);
        } else if self.also.contains(&r.id) {
            p.rect_stroke(photo.expand(2.0), 6.0, egui::Stroke::new(1.5, theme::ACCENT.gamma_multiply(0.6)), egui::StrokeKind::Outside);
        }
        match verdict {
            Some((v, _)) if !v.reasons.is_empty() => resp.on_hover_text(format!("{}\n{}", r.file_name, v.reasons.join("\n"))),
            _ => resp.on_hover_text(&r.file_name),
        }
    }

    fn loupe(&mut self, ui: &mut egui::Ui) {
        let Some(pos) = self.selected_pos() else {
            self.view = View::Grid;
            return;
        };
        let r = self.records[self.visible[pos]].clone();
        if r.is_video() {
            return self.video_loupe(ui, &r);
        }

        // Current image first, then neighbours so stepping through is instant.
        if !self.displays.contains_key(&r.id) {
            self.loader.want(r.id, Kind::Display, source(&r), true);
        }
        let neighbours: Vec<ImageRecord> = [pos + 1, pos.wrapping_sub(1), pos + 2]
            .iter()
            .filter_map(|&p| self.record_at(p).cloned())
            .collect();
        for nb in &neighbours {
            if !self.displays.contains_key(&nb.id) {
                self.loader.want(nb.id, Kind::Display, source(nb), false);
            }
        }
        let keep: HashSet<i64> = (pos.saturating_sub(2)..pos + 3).filter_map(|p| self.record_at(p).map(|x| x.id)).collect();
        self.displays.retain(|id, _| keep.contains(id));
        if self.full.as_ref().is_some_and(|(id, _)| *id != r.id) {
            self.full = None;
        }

        // Native (oriented) pixel size, for 1:1 zoom.
        let native = if matches!(r.flip, 5 | 6) { vec2(r.height as f32, r.width as f32) } else { vec2(r.width as f32, r.height as f32) };

        let area = ui.available_rect_before_wrap();
        let ppp = ui.ctx().pixels_per_point();
        // Image size in physical pixels at 100%: the full preview once loaded, else the sensor size.
        let base = self.full.as_ref().map(|(_, t)| t.resolution_vec2()).unwrap_or(native);
        let fit_rect = fit(base, area.shrink(8.0));
        let fit_scale = fit_rect.width() * ppp / base.x;
        let resp = ui.allocate_rect(area, Sense::click_and_drag());

        // Current image rect on screen.
        let cur_rect = |s: &Self| {
            if s.zoomed {
                Rect::from_min_size(area.min + s.pan, base * s.zoom_scale / ppp)
            } else {
                fit_rect
            }
        };

        // Zoom requests: Ctrl+wheel (around the cursor), Ctrl+/-/0, Z, click.
        let mut zoom_to: Option<(f32, egui::Pos2)> = None;
        if resp.hovered() {
            let delta = ui.input(|i| i.zoom_delta());
            if delta != 1.0 {
                let anchor = resp.hover_pos().unwrap_or(area.center());
                let cur = if self.zoomed { self.zoom_scale } else { fit_scale };
                zoom_to = Some((cur * delta, anchor));
            }
        }
        if let Some(req) = self.zoom_request.take() {
            let cur = if self.zoomed { self.zoom_scale } else { fit_scale };
            let target = match req {
                ZoomRequest::Toggle => if self.zoomed { 0.0 } else { 1.0 },
                ZoomRequest::Fit => 0.0,
                ZoomRequest::By(f) => cur * f,
                ZoomRequest::To(s) => s,
            };
            zoom_to = Some((target, area.center()));
        }
        if !self.zoomed && resp.clicked() {
            if let Some(p) = resp.interact_pointer_pos() {
                zoom_to = Some((1.0, p));
            }
        } else if self.zoomed && resp.clicked() {
            zoom_to = Some((0.0, area.center()));
        }
        if let Some((target, anchor)) = zoom_to {
            let target = target.min(MAX_ZOOM);
            if target <= fit_scale * 1.01 {
                self.zoomed = false;
            } else {
                // Keep the image point under `anchor` where it is.
                let old = cur_rect(self);
                let f = ((anchor - old.min) / old.size()).clamp(Vec2::ZERO, Vec2::splat(1.0));
                let new_size = base * target / ppp;
                self.pan = (anchor - area.min) - vec2(f.x * new_size.x, f.y * new_size.y);
                self.zoom_scale = target;
                self.zoomed = true;
            }
        }

        if self.zoomed {
            if self.full.is_none() {
                self.loader.want(r.id, Kind::Full, source(&r), true);
            }
            if resp.dragged() {
                self.pan += resp.drag_delta();
            }
            if resp.hovered() {
                // Plain wheel / touchpad scroll pans.
                self.pan += ui.input(|i| i.smooth_scroll_delta);
                ui.ctx().set_cursor_icon(if resp.dragged() { egui::CursorIcon::Grabbing } else { egui::CursorIcon::Grab });
            }
            let size = base * self.zoom_scale / ppp;
            // Keep the image covering the view (or centred if it's smaller).
            for (pan, view, img) in [(&mut self.pan.x, area.width(), size.x), (&mut self.pan.y, area.height(), size.y)] {
                *pan = if img > view { pan.clamp(view - img, 0.0) } else { (view - img) / 2.0 };
            }
            let tex = self.full.as_ref().map(|(_, t)| t).or(self.displays.get(&r.id)).or(self.edited_thumbs.get(&r.id)).or(self.thumbs.get(&r.id));
            if let Some(tex) = tex {
                let rect = Rect::from_min_size(area.min + self.pan, size);
                ui.painter_at(area).image(tex.id(), rect, UV, Color32::WHITE);
            }
            let p = ui.painter_at(area);
            let label = format!("{:.0}%", self.zoom_scale * 100.0);
            p.text(area.right_top() + vec2(-14.0, 12.0) + vec2(1.0, 1.0), Align2::RIGHT_TOP, &label, FontId::proportional(15.0), Color32::BLACK);
            p.text(area.right_top() + vec2(-14.0, 12.0), Align2::RIGHT_TOP, &label, FontId::proportional(15.0), Color32::WHITE);
            if self.full.is_none() {
                p.text(area.left_bottom() + vec2(10.0, -10.0), Align2::LEFT_BOTTOM, "Loading full resolution…", FontId::proportional(13.0), Color32::GRAY);
            }
        } else {
            let p = ui.painter_at(area);
            // Show the thumbnail scaled up until the sharp preview arrives.
            let tex = self.displays.get(&r.id).or(self.edited_thumbs.get(&r.id)).or(self.thumbs.get(&r.id));
            if let Some(tex) = tex {
                p.image(tex.id(), fit_rect, UV, Color32::WHITE);
            } else if let Some(e) = self.failed.get(&r.id) {
                p.text(area.center(), Align2::CENTER_CENTER, format!("Cannot show this photo: {e}"), FontId::proportional(15.0), Color32::LIGHT_RED);
            } else {
                p.text(area.center(), Align2::CENTER_CENTER, "Loading…", FontId::proportional(15.0), Color32::GRAY);
            }
        }

        let shown = cur_rect(self);
        self.focus_overlay(ui, &r, shown, area);
        // Right-click: the View menu (thumbnails have their own).
        let state = view_menus::ViewState { rating: r.rating, flag: r.flag, info: self.show_info, focus: self.focus.on, video: false };
        resp.context_menu(|ui| self.menu_actions.extend(view_menus::view_menu(ui, &state)));
        if self.test_click > 0 {
            view_menus::test_show(ui.ctx(), area.min + vec2(450.0, 200.0), |ui| drop(view_menus::view_menu(ui, &state)));
        }

        // Overlay: name, stars, flag.
        let mut text = format!("{}   {}", r.file_name, stars(r.rating));
        match r.flag {
            Flag::Pick => text += "   Pick",
            Flag::Rejected => text += "   Rejected",
            Flag::None => {}
        }
        let p = ui.painter_at(area);
        // A dark card, as in Edit, so the text reads on any photo and in either theme.
        let g = p.layout_no_wrap(text, FontId::proportional(14.0), Color32::WHITE);
        let at = area.left_top() + vec2(12.0, 10.0);
        p.rect_filled(Rect::from_min_size(at, g.size() + vec2(20.0, 10.0)), 6.0, Color32::from_black_alpha(130));
        p.galley(at + vec2(10.0, 5.0), g, Color32::WHITE);
    }
}

impl eframe::App for TsevaApp {
    fn ui(&mut self, root: &mut egui::Ui, frame: &mut eframe::Frame) {
        let ctx = root.ctx().clone();
        let ctx = &ctx;
        // Appearance: follows Windows when set to "system"; cheap check every frame.
        let light = crate::theme::wants_light(&self.theme_choice, ctx);
        if light != crate::theme::is_light() {
            crate::theme::set_light(ctx, light);
            title_bar(frame, !light);
        }
        if self.colour.tick(frame) {
            self.refresh_photo_colours();
        }
        self.poll_import();
        self.receive_images(ctx);
        self.poll_analysis();
        self.poll_export();
        self.poll_edited_thumbs();
        self.poll_match_look(ctx);
        self.poll_fingerprints();
        self.poll_find(ctx);
        self.recompute_groups();
        self.autosave(ctx);
        self.reliability_ui(ctx);
        if self.view != View::Magnets && !self.tour_active() {
            for a in Self::collect_actions(ctx) {
                self.apply(ctx, a);
            }
        }
        for a in std::mem::take(&mut self.menu_actions) {
            self.apply(ctx, a);
        }
        self.video_upkeep();
        if self.in_compare_views() {
            self.cmp_sync_selected();
        } else if self.cmp.has_textures() {
            self.cmp.release();
        }

        if self.status != self.status_seen {
            self.status_seen = self.status.clone();
            self.status_at = Some(std::time::Instant::now());
        }
        let bar = |m: i8| egui::Frame::new().fill(theme::panel()).inner_margin(egui::Margin::symmetric(10, m));
        egui::Panel::top("header").frame(bar(5)).show(root, |ui| self.header(ctx, ui));
        self.reliability_banner(ctx, root);
        self.help_ui(ctx);
        self.extensions_window(ctx);
        self.updates_window(ctx);
        if self.view == View::Grid && self.show_filter_bar {
            egui::Panel::top("filterbar")
                .frame(egui::Frame::new().fill(theme::ui(Color32::from_rgb(34, 34, 36))).inner_margin(egui::Margin::symmetric(10, 5)))
                .show(root, |ui| self.filter_bar(ui));
        }
        if matches!(self.view, View::Grid | View::Loupe) && !self.find.people.open && (self.find.bar || self.find.people.source.is_some()) {
            egui::Panel::top("findbar")
                .frame(egui::Frame::new().fill(theme::ui(Color32::from_rgb(34, 34, 36))).inner_margin(egui::Margin::symmetric(10, 5)))
                .show(root, |ui| if self.find.bar { self.search_bar(ctx, ui) } else { self.person_bar(ui) });
        }
        if self.view == View::Magnets {
            self.magnets_frame(ctx, root);
            self.screenshot_hook(ctx);
            return;
        }
        if self.view == View::Import {
            egui::Panel::right("import")
                .resizable(false)
                .exact_size(300.0)
                .frame(egui::Frame::new().fill(theme::panel()).inner_margin(egui::Margin { left: 18, right: 16, top: 6, bottom: 8 }))
                .show(root, |ui| self.import_panel(ui));
            egui::CentralPanel::default().frame(egui::Frame::new().fill(theme::bg()).inner_margin(8.0)).show(root, |ui| self.import_view(ui));
            self.export_dialog_ui(ctx);
            self.screenshot_hook(ctx);
            return;
        }
        if !self.visible.is_empty() {
            egui::Panel::bottom("toolbar").frame(bar(3)).show(root, |ui| self.toolbar(ctx, ui));
            if matches!(self.view, View::Loupe | View::Develop) {
                egui::Panel::bottom("filmstrip")
                    .resizable(false)
                    .exact_size(84.0)
                    .frame(egui::Frame::new().fill(theme::ui(Color32::from_rgb(26, 26, 27))).inner_margin(egui::Margin::symmetric(8, 0)))
                    .show(root, |ui| self.filmstrip(ui));
            }
        }
        if self.lib.show_folders && matches!(self.view, View::Grid | View::Loupe) {
            egui::Panel::left("folders")
                .resizable(true)
                .default_size(240.0)
                .size_range(180.0..=420.0)
                .frame(egui::Frame::new().fill(theme::panel()).inner_margin(egui::Margin { left: 10, right: 8, top: 8, bottom: 4 }))
                .show(root, |ui| self.folders_panel(ctx, ui));
        }
        if self.show_meta && matches!(self.view, View::Grid | View::Loupe) && !self.visible.is_empty() {
            egui::Panel::right("metadata")
                .resizable(false)
                .exact_size(290.0)
                .frame(egui::Frame::new().fill(theme::panel()).inner_margin(egui::Margin { left: 14, right: 12, top: 8, bottom: 4 }))
                .show(root, |ui| self.meta_panel(ui));
        }
        if self.view == View::Develop && !self.visible.is_empty() {
            egui::Panel::right("develop")
                .resizable(false)
                .exact_size(340.0)
                .frame(egui::Frame::new().fill(theme::panel()).inner_margin(egui::Margin { left: 18, right: 16, top: 6, bottom: 0 }))
                .show(root, |ui| self.develop_panel(ui));
        }
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(theme::bg()).inner_margin(8.0))
            .show(root, |ui| {
                if self.find.people.open && self.view == View::Grid {
                    self.people_view(ctx, ui);
                } else if self.visible.is_empty() {
                    self.empty_state(ctx, ui);
                } else if self.view == View::Grid {
                    self.grid(ui);
                } else if self.view == View::Cull {
                    self.cull_view(ui);
                } else if self.view == View::Develop {
                    self.develop_view(ui);
                } else if self.in_compare_views() {
                    self.cmp_view(ui);
                } else {
                    self.loupe(ui);
                }
            });

        self.export_dialog_ui(ctx);
        self.sync_dialog_ui(ctx);
        self.remove_dialog_ui(ctx);
        self.prompt_ui(ctx);
        self.keyword_dialog_ui(ctx);
        self.organize_dialogs_ui(ctx);
        self.duplicates_dialog_ui(ctx);
        self.merge_ui(ctx);
        self.screenshot_hook(ctx);
        // Keep polling while background work is running.
        if self.import.is_some() || self.analyzer.is_some() || self.export.is_some() || self.fingerprinting() || self.find.busy() || self.dev.as_ref().is_some_and(|d| d.is_loading()) {
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
        }
    }
}

/// A small rounded label on a photo (e.g. "Best of 3"). `right`: `at` is its top-right corner.
/// The editing AI models (each loads on first use, so startup stays instant).
fn register_edit_ai(dir: &std::path::Path) {
    if let Some(m) = tseva_ai::DepthModel::new(dir) {
        tseva_develop::set_depth_model(Box::new(move |rgb, w, h| m.run_rgb(rgb, w, h)));
    }
    if let Some(m) = tseva_ai::Landscape::new(dir) {
        tseva_develop::set_landscape_model(Box::new(move |rgb, w, h| m.run_rgb(rgb, w, h)));
    }
    let seg = tseva_ai::Segmenter::new(dir);
    tseva_develop::set_object_segmenter(Box::new(move |rgb, w, h, b| seg.object(rgb, w, h, b)));
    if let Some(m) = tseva_ai::Inpainter::new(dir) {
        tseva_develop::set_inpainter(Box::new(move |rgb, hole| m.run(rgb, hole)));
    }
}

fn pill(p: &egui::Painter, at: egui::Pos2, right: bool, text: &str, fill: Color32) {
    let galley = p.layout_no_wrap(text.to_owned(), FontId::proportional(11.0), Color32::WHITE);
    let size = galley.size() + vec2(14.0, 5.0);
    let min = if right { at - vec2(size.x, 0.0) } else { at };
    let r = Rect::from_min_size(min, size);
    p.rect_filled(r, size.y / 2.0, fill);
    p.galley(r.center() - galley.size() / 2.0, galley, Color32::WHITE);
}

/// A dark window title bar on Windows (it otherwise follows the system's light theme).
#[cfg(windows)]
/// Dark or light window title bar (Windows draws it; egui can't).
fn title_bar(win: &impl raw_window_handle::HasWindowHandle, dark: bool) {
    use raw_window_handle::RawWindowHandle;
    #[link(name = "dwmapi")]
    unsafe extern "system" {
        fn DwmSetWindowAttribute(hwnd: isize, attr: u32, value: *const core::ffi::c_void, size: u32) -> i32;
    }
    if let Ok(h) = win.window_handle() {
        if let RawWindowHandle::Win32(w) = h.as_raw() {
            let on: i32 = i32::from(dark);
            // DWMWA_USE_IMMERSIVE_DARK_MODE (20), and 19 on older Windows 10 builds.
            for attr in [20u32, 19] {
                // SAFETY: a valid window handle and a 4-byte BOOL.
                if unsafe { DwmSetWindowAttribute(w.hwnd.get(), attr, (&on as *const i32).cast(), 4) } == 0 {
                    break;
                }
            }
        }
    }
}

#[cfg(not(windows))]
fn title_bar(_: &impl raw_window_handle::HasWindowHandle, _: bool) {}

impl TsevaApp {
    /// Appearance submenu (in the catalog menu): Dark, Light or Match Windows.
    pub(super) fn appearance_menu(&mut self, ui: &mut egui::Ui) {
        ui.menu_button("Appearance", |ui| {
            for (key, label) in [("dark", "Dark"), ("light", "Light"), ("system", "Match Windows")] {
                if ui.add(egui::Button::selectable(self.theme_choice == key, label)).clicked() {
                    self.theme_choice = key.to_string();
                    crate::theme::save(&self.data_dir, key);
                    ui.close();
                }
            }
            self.colour_menu(ui);
        });
    }
}
