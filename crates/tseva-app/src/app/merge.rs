//! Photo Merge, as in Lightroom (Photo Merge menu in the header and the photo right-click
//! menu): HDR (Ctrl+H), Panorama (Ctrl+M), HDR Panorama and Flat-Field Correction. Each opens
//! a preview dialog; the merge itself runs in the background with progress, and the new DNG
//! is added to the catalog next to its sources (optionally stacked with them).

use super::*;
use crate::widgets;
use tseva_merge::flatfield::FlatProfile;
use tseva_merge::hdr::{Deghost, HdrPlan};
use tseva_merge::image::Img;
use tseva_merge::pano::{PanoOptions, PanoPlan, Projection};
use tseva_merge::Merged;
use std::sync::atomic::AtomicBool;
use std::sync::Mutex;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum MergeKind {
    Hdr,
    Pano,
    HdrPano,
    FlatField,
}

impl MergeKind {
    fn title(self) -> &'static str {
        match self {
            MergeKind::Hdr => "HDR Merge",
            MergeKind::Pano => "Panorama Merge",
            MergeKind::HdrPano => "HDR Panorama Merge",
            MergeKind::FlatField => "Flat-Field Correction",
        }
    }
    fn least(self) -> usize {
        match self {
            MergeKind::Hdr | MergeKind::Pano => 2,
            MergeKind::HdrPano => 4,
            MergeKind::FlatField => 1,
        }
    }
}

type Shared = Arc<Mutex<(f32, String)>>;

enum Plan {
    Hdr(Arc<HdrPlan>),
    Pano(Arc<PanoPlan>),
}

/// The flat-field dialog's choice of profile.
#[derive(Clone, PartialEq)]
enum FlatChoice {
    Saved(usize),
    /// Make a new profile from this selected photo (it is then left out of the targets).
    From(usize),
}

struct Dialog {
    kind: MergeKind,
    ids: Vec<i64>,
    paths: Vec<PathBuf>,
    analysing: Option<(Receiver<Result<Plan, String>>, Shared, Arc<AtomicBool>)>,
    plan: Option<Plan>,
    error: Option<String>,
    auto_align: bool,
    auto_settings: bool,
    stack: bool,
    deghost: Deghost,
    overlay: bool,
    pano: PanoOptions,
    auto_projection: bool,
    // Flat-field.
    profiles: Vec<(PathBuf, FlatProfile)>,
    choice: Option<FlatChoice>,
    making: Option<Receiver<Result<FlatProfile, String>>>,
    sample: Option<Arc<(Img, i32, tseva_develop::CameraLook)>>,
    sample_rx: Option<Receiver<Option<(Img, i32, tseva_develop::CameraLook)>>>,
    vignetting: bool,
    color: bool,
    show_original: bool,
    // Preview.
    preview: Option<TextureHandle>,
    preview_rx: Option<Receiver<(u64, ColorImage, String)>>,
    preview_gen: u64,
    preview_dirty: bool,
    preview_note: String,
}

struct Job {
    title: String,
    progress: Shared,
    cancel: Arc<AtomicBool>,
    rx: Receiver<Result<Vec<Merged>, String>>,
    /// Source ids per result (for stacking).
    sources: Vec<Vec<i64>>,
    stack: bool,
}

#[derive(Default)]
pub(super) struct MergeUi {
    dialog: Option<Dialog>,
    jobs: Vec<Job>,
    /// Photos made by the last finished merge (screenshot test).
    finished: usize,
}

fn to_color_image(w: usize, h: usize, rgba: &[u8]) -> ColorImage {
    ColorImage::from_rgba_unmultiplied([w, h], &tseva_develop::display::convert_rgba(rgba))
}

impl TsevaApp {
    fn flat_dir(&self) -> PathBuf {
        self.data_dir.join("flatfield")
    }

    /// Ctrl+H, Ctrl+M and the menus: opens the merge dialog for the selected photos.
    pub(super) fn open_merge(&mut self, kind: MergeKind) {
        let mut ids = Vec::new();
        let mut paths: Vec<PathBuf> = Vec::new();
        for id in self.selection() {
            if let Some(r) = self.records.iter().find(|r| r.id == id) {
                if !paths.contains(&r.path) {
                    ids.push(id);
                    paths.push(r.path.clone());
                }
            }
        }
        if paths.len() < kind.least() {
            self.status = match kind {
                MergeKind::Hdr => "Select 2 to 9 bracketed photos for HDR Merge (Ctrl+H)".into(),
                MergeKind::Pano => "Select 2 or more overlapping photos for Panorama Merge (Ctrl+M)".into(),
                MergeKind::HdrPano => "Select every bracket of every position for HDR Panorama".into(),
                MergeKind::FlatField => "Select the photos to correct".into(),
            };
            return;
        }
        if kind == MergeKind::Hdr && paths.len() > 9 {
            self.status = "HDR Merge takes up to 9 photos".into();
            return;
        }
        let profiles = FlatProfile::load_all(&self.flat_dir());
        let mut d = Dialog {
            kind,
            ids,
            paths,
            analysing: None,
            plan: None,
            error: None,
            auto_align: true,
            auto_settings: true,
            stack: false,
            deghost: Deghost::None,
            overlay: false,
            pano: PanoOptions::default(),
            auto_projection: true,
            profiles,
            choice: None,
            making: None,
            sample: None,
            sample_rx: None,
            vignetting: true,
            color: true,
            show_original: false,
            preview: None,
            preview_rx: None,
            preview_gen: 0,
            preview_dirty: false,
            preview_note: String::new(),
        };
        if kind == MergeKind::FlatField {
            d.auto_settings = false;
            Self::flat_start(&mut d);
        } else {
            Self::analyse(&mut d);
        }
        self.merge.dialog = Some(d);
    }

    fn analyse(d: &mut Dialog) {
        let (tx, rx) = channel();
        let shared: Shared = Arc::new(Mutex::new((0.0, "Reading photos".into())));
        let cancel = Arc::new(AtomicBool::new(false));
        let (paths, kind, align, s2, c2) = (d.paths.clone(), d.kind, d.auto_align, shared.clone(), cancel.clone());
        std::thread::spawn(move || {
            let progress = |f: f32, what: &str| *s2.lock().unwrap() = (f, what.to_string());
            let r = match kind {
                MergeKind::Hdr => HdrPlan::analyse(&paths, align, &progress, &c2).map(|p| Plan::Hdr(Arc::new(p))),
                _ => PanoPlan::analyse(&paths, kind == MergeKind::HdrPano, &progress, &c2).map(|p| Plan::Pano(Arc::new(p))),
            };
            let _ = tx.send(r);
        });
        d.plan = None;
        d.error = None;
        d.analysing = Some((rx, shared, cancel));
    }

    /// Flat-field: pick the best saved profile (or offer to make one), and read a small copy
    /// of the first photo to correct, for the preview.
    fn flat_start(d: &mut Dialog) {
        let srcs: Vec<Option<tseva_merge::Source>> = d.paths.iter().map(|p| tseva_merge::Source::read(p).ok()).collect();
        let best = srcs.iter().flatten().next().and_then(|s| {
            d.profiles.iter().enumerate().filter_map(|(i, (_, p))| Some((i, p.distance(s)?))).min_by(|a, b| a.1.total_cmp(&b.1)).map(|x| x.0)
        });
        d.choice = match best {
            Some(i) => Some(FlatChoice::Saved(i)),
            None if d.paths.len() > 1 => Some(FlatChoice::From(0)),
            None => None,
        };
        Self::flat_choice_changed(d);
    }

    fn flat_targets(d: &Dialog) -> Vec<usize> {
        // The white-card frame itself (new or that made the saved profile) is not corrected.
        let src = match d.choice {
            Some(FlatChoice::Saved(s)) => d.profiles.get(s).map(|p| p.1.source.as_str()),
            _ => None,
        };
        (0..d.paths.len())
            .filter(|&i| d.choice != Some(FlatChoice::From(i)) && src != Some(tseva_merge::name(&d.paths[i]).as_str()))
            .collect()
    }

    fn flat_choice_changed(d: &mut Dialog) {
        d.error = None;
        if let Some(FlatChoice::From(i)) = d.choice {
            let (tx, rx) = channel();
            let p = d.paths[i].clone();
            std::thread::spawn(move || {
                let _ = tx.send(FlatProfile::from_flat(&p));
            });
            d.making = Some(rx);
        }
        // The preview photo: the first one being corrected.
        if let Some(&t) = Self::flat_targets(d).first() {
            let p = d.paths[t].clone();
            let (tx, rx) = channel();
            std::thread::spawn(move || {
                let r = tseva_merge::Source::read(&p).ok().and_then(|s| {
                    let (img, look) = tseva_merge::load_half(&s).ok()?;
                    Some((img.shrink(1200), s.info.flip, look))
                });
                let _ = tx.send(r);
            });
            d.sample = None;
            d.sample_rx = Some(rx);
        }
        d.preview_dirty = true;
    }

    fn flat_profile(d: &Dialog) -> Option<&FlatProfile> {
        match d.choice {
            Some(FlatChoice::Saved(i)) => d.profiles.get(i).map(|p| &p.1),
            _ => None,
        }
    }

    /// Starts rendering the preview with the current options (the newest request wins).
    fn request_preview(&mut self) {
        let Some(d) = &mut self.merge.dialog else { return };
        d.preview_dirty = false;
        d.preview_gen += 1;
        let gen = d.preview_gen;
        let (tx, rx) = channel();
        d.preview_rx = Some(rx);
        let auto = d.auto_settings;
        let params_for = move |img: &Img, look: &tseva_develop::CameraLook| {
            if auto {
                tseva_develop::Params::from_text(&tseva_merge::auto_settings(img, look))
            } else {
                tseva_develop::Params::default()
            }
        };
        match (&d.plan, d.kind) {
            (Some(Plan::Hdr(p)), _) => {
                let (p, deghost, overlay) = (p.clone(), d.deghost, d.overlay);
                std::thread::spawn(move || {
                    let (img, ghost) = p.preview(deghost);
                    let (w, h, mut rgba) = tseva_merge::render_rgba(&img, &p.look, &params_for(&img, &p.look));
                    if let (true, Some(g)) = (overlay, ghost) {
                        if (g.w, g.h) == (w, h) {
                            for (px, &a) in rgba.chunks_exact_mut(4).zip(&g.data) {
                                let a = (a * 0.6).clamp(0.0, 0.6);
                                px[0] = (px[0] as f32 * (1.0 - a) + 255.0 * a) as u8;
                                px[1] = (px[1] as f32 * (1.0 - a)) as u8;
                                px[2] = (px[2] as f32 * (1.0 - a)) as u8;
                            }
                        }
                    }
                    let stops: Vec<String> = p.stops().iter().map(|s| format!("{s:+.1}")).collect();
                    let _ = tx.send((gen, to_color_image(w, h, &rgba), format!("{} photos, exposures {} stops", stops.len(), stops.join(" / "))));
                });
            }
            (Some(Plan::Pano(p)), _) => {
                let mut o = d.pano;
                if d.auto_projection {
                    o.projection = p.auto_projection();
                }
                let p = p.clone();
                std::thread::spawn(move || {
                    let (img, _) = p.preview(&o, 1100);
                    let (w, h, rgba) = tseva_merge::render_rgba(&img, &p.look, &params_for(&img, &p.look));
                    let note = format!("{} photos · {:.0}° × {:.0}° · {}", p.len(), p.span.0, p.span.1, o.projection.label());
                    let _ = tx.send((gen, to_color_image(w, h, &rgba), note));
                });
            }
            (None, MergeKind::FlatField) => {
                let (Some(sample), Some(prof)) = (d.sample.clone(), Self::flat_profile(d).cloned()) else { return };
                let (vig, col, orig) = (d.vignetting, d.color, d.show_original);
                std::thread::spawn(move || {
                    let (img, flip, look) = &*sample;
                    let mut img = img.clone();
                    if !orig {
                        prof.apply(&mut img, *flip, vig, col);
                    }
                    let (w, h, rgba) = tseva_merge::render_rgba(&img, look, &params_for(&img, look));
                    let _ = tx.send((gen, to_color_image(w, h, &rgba), if orig { "Original".into() } else { "Corrected".into() }));
                });
            }
            _ => {}
        }
    }

    /// Merge / Correct: hands the work to a background thread and closes the dialog.
    fn start_merge(&mut self) {
        let Some(d) = self.merge.dialog.take() else { return };
        let shared: Shared = Arc::new(Mutex::new((0.0, "Starting".into())));
        let cancel = Arc::new(AtomicBool::new(false));
        let (tx, rx) = channel();
        let (s2, c2, auto) = (shared.clone(), cancel.clone(), d.auto_settings);
        let progress = move |f: f32, what: &str| *s2.lock().unwrap() = (f, what.to_string());
        let sources: Vec<Vec<i64>>;
        match (&d.plan, d.kind) {
            (Some(Plan::Hdr(p)), _) => {
                let (p, deghost) = (p.clone(), d.deghost);
                sources = vec![d.ids.clone()];
                std::thread::spawn(move || {
                    let r = p.merge_full(deghost, &|f, w| progress(f * 0.9, w), &c2).and_then(|img| {
                        progress(0.92, "Writing DNG");
                        let out = tseva_merge::output_path(&p.reference_source().path, "HDR");
                        tseva_merge::write_result(&img, &p.look, p.reference_source(), "HDR Merge", &p.paths(), &out, auto)
                    });
                    let _ = tx.send(r.map(|m| vec![m]));
                });
            }
            (Some(Plan::Pano(p)), kind) => {
                let mut o = d.pano;
                if d.auto_projection {
                    o.projection = p.auto_projection();
                }
                o.deghost = d.deghost;
                let p = p.clone();
                sources = vec![d.ids.clone()];
                let suffix = if kind == MergeKind::HdrPano { "HDR-Pano" } else { "Pano" };
                std::thread::spawn(move || {
                    let r = p.merge_full(&o, &|f, w| progress(f * 0.9, w), &c2).and_then(|img| {
                        progress(0.92, "Writing DNG");
                        let first = p.paths().into_iter().next().unwrap_or_default();
                        let out = tseva_merge::output_path(&first, suffix);
                        tseva_merge::write_result(&img, &p.look, p.first_source(), if suffix == "Pano" { "Panorama Merge" } else { "HDR Panorama Merge" }, &p.paths(), &out, auto)
                    });
                    let _ = tx.send(r.map(|m| vec![m]));
                });
            }
            (None, MergeKind::FlatField) => {
                let Some(prof) = Self::flat_profile(&d).cloned() else { return };
                let targets = Self::flat_targets(&d);
                let paths: Vec<PathBuf> = targets.iter().map(|&i| d.paths[i].clone()).collect();
                sources = targets.iter().map(|&i| vec![d.ids[i]]).collect();
                let (vig, col) = (d.vignetting, d.color);
                std::thread::spawn(move || {
                    let mut out = Vec::new();
                    for (i, p) in paths.iter().enumerate() {
                        progress(i as f32 / paths.len() as f32, &format!("Correcting {}", tseva_merge::name(p)));
                        match prof.correct_file(p, vig, col, auto, &c2) {
                            Ok(m) => out.push(m),
                            Err(e) => {
                                let _ = tx.send(Err(e));
                                return;
                            }
                        }
                    }
                    let _ = tx.send(Ok(out));
                });
            }
            _ => return,
        }
        let title = d.kind.title().to_string();
        self.status = format!("{title} started");
        self.merge.jobs.push(Job { title, progress: shared, cancel, rx, sources, stack: d.stack });
    }

    /// A finished merge: the new photos go into the catalog (stacked if asked), with Auto
    /// Settings if asked, and the first is selected.
    fn merge_done(&mut self, job: &Job, made: Vec<Merged>) {
        let mut new_ids = Vec::new();
        for (m, src) in made.iter().zip(&job.sources) {
            let Some(folder) = m.path.parent() else { continue };
            if let Err(e) = self.catalog.import_folder_with(folder, false, &|_, _| {}) {
                self.status = format!("{}: couldn't add {} to the catalog: {e}", job.title, tseva_merge::name(&m.path));
                continue;
            }
            let Some(id) = self.catalog.images_in_folder(folder).ok().and_then(|v| v.into_iter().find(|r| r.path == m.path).map(|r| r.id)) else { continue };
            if let Some(s) = &m.settings {
                let _ = self.catalog.set_edit_params(id, s);
            }
            if job.stack {
                let mut members = vec![id];
                members.extend(src.iter().copied().filter(|&s| s >= 0));
                let _ = self.catalog.create_stack(&members);
            }
            new_ids.push(id);
        }
        self.lib.reload_stacks(&self.catalog);
        self.reload_records();
        self.refresh_edited_thumbs(&new_ids);
        if let Some(&id) = new_ids.first() {
            if let Some(&p) = self.pos_of.get(&id) {
                self.select_pos(p);
            }
            let m = &made[0];
            self.status = if made.len() == 1 {
                format!("{}: made {} ({} × {})", job.title, tseva_merge::name(&m.path), m.width, m.height)
            } else {
                format!("{}: made {} photos", job.title, made.len())
            };
        }
        self.merge.finished = made.len();
    }

    /// Every frame: background work, the dialog and the progress card.
    pub(super) fn merge_ui(&mut self, ctx: &egui::Context) {
        // Finished jobs.
        let mut i = 0;
        while i < self.merge.jobs.len() {
            match self.merge.jobs[i].rx.try_recv() {
                Ok(r) => {
                    let job = self.merge.jobs.remove(i);
                    match r {
                        Ok(made) => self.merge_done(&job, made),
                        Err(e) => self.status = format!("{}: {e}", job.title),
                    }
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    let job = self.merge.jobs.remove(i);
                    self.status = format!("{} stopped unexpectedly", job.title);
                }
                Err(_) => i += 1,
            }
        }
        if !self.merge.jobs.is_empty() {
            self.merge_progress_card(ctx);
            ctx.request_repaint_after(std::time::Duration::from_millis(150));
        }
        self.merge_dialog_ui(ctx);
    }

    fn merge_progress_card(&mut self, ctx: &egui::Context) {
        egui::Area::new(egui::Id::unique("merge_progress"))
            .anchor(Align2::RIGHT_BOTTOM, vec2(-16.0, -48.0))
            .show(ctx, |ui| {
                egui::Frame::new().fill(theme::panel()).stroke(egui::Stroke::new(1.0, theme::separator())).corner_radius(10.0).inner_margin(12.0).show(ui, |ui| {
                    ui.set_width(300.0);
                    for job in &self.merge.jobs {
                        let (f, what) = job.progress.lock().unwrap().clone();
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(&job.title).strong().color(theme::text()));
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if ui.small_button("Cancel").clicked() {
                                    job.cancel.store(true, Ordering::Relaxed);
                                }
                            });
                        });
                        ui.add(egui::ProgressBar::new(f).desired_height(6.0).fill(theme::ACCENT));
                        widgets::dim_text(ui, what);
                        ui.add_space(4.0);
                    }
                });
            });
    }

    fn merge_dialog_ui(&mut self, ctx: &egui::Context) {
        let Some(d) = &mut self.merge.dialog else { return };
        // Background results.
        if let Some((rx, _, _)) = &d.analysing {
            if let Ok(r) = rx.try_recv() {
                d.analysing = None;
                match r {
                    Ok(p) => {
                        if let Plan::Pano(pp) = &p {
                            d.pano.projection = pp.auto_projection();
                        }
                        d.plan = Some(p);
                        d.preview_dirty = true;
                    }
                    Err(e) => d.error = Some(e),
                }
            }
        }
        if let Some(rx) = &d.making {
            if let Ok(r) = rx.try_recv() {
                d.making = None;
                match r {
                    Ok(p) => {
                        let saved = p.save(&self.data_dir.join("flatfield"));
                        d.profiles = FlatProfile::load_all(&self.data_dir.join("flatfield"));
                        let at = saved.ok().and_then(|s| d.profiles.iter().position(|x| x.0 == s));
                        // The flat frame stays out of the photos to correct.
                        if let Some(FlatChoice::From(i)) = d.choice {
                            d.ids.remove(i);
                            d.paths.remove(i);
                        }
                        d.choice = at.map(FlatChoice::Saved);
                        d.preview_dirty = true;
                    }
                    Err(e) => {
                        d.error = Some(e);
                        d.choice = None;
                    }
                }
            }
        }
        if let Some(rx) = &d.sample_rx {
            if let Ok(s) = rx.try_recv() {
                d.sample_rx = None;
                d.sample = s.map(Arc::new);
                d.preview_dirty = true;
            }
        }
        if let Some(rx) = &d.preview_rx {
            let mut latest = None;
            while let Ok(r) = rx.try_recv() {
                latest = Some(r);
            }
            if let Some((gen, img, note)) = latest {
                if gen == d.preview_gen {
                    d.preview_rx = None;
                }
                match &mut d.preview {
                    Some(t) => t.set(img, TextureOptions::LINEAR),
                    None => d.preview = Some(ctx.load_texture("merge_preview", img, TextureOptions::LINEAR)),
                }
                d.preview_note = note;
            }
        }
        let busy = d.analysing.is_some() || d.making.is_some() || d.sample_rx.is_some() || d.preview_rx.is_some();
        if busy {
            ctx.request_repaint_after(std::time::Duration::from_millis(80));
        }
        let wants_preview = d.preview_dirty && d.making.is_none() && d.sample_rx.is_none();

        let mut action: Option<bool> = None; // Some(true) = merge, Some(false) = cancel
        let mut changed = false;
        let mut reanalyse = false;
        let mut choice_changed = false;
        let mut delete_profile = None;
        let screen = ctx.content_rect();
        let pw = (screen.width() - 420.0).clamp(420.0, 900.0);
        let ph = (screen.height() - 220.0).clamp(300.0, 620.0);
        egui::Modal::new(egui::Id::unique("merge_dialog")).show(ctx, |ui| {
            ui.set_width(pw + 300.0);
            ui.label(RichText::new(format!("{} Preview", d.kind.title()).replace("Correction Preview", "Correction")).size(18.0).strong().color(theme::text()));
            ui.add_space(8.0);
            ui.horizontal_top(|ui| {
                // Preview.
                let (rect, _) = ui.allocate_exact_size(vec2(pw, ph), Sense::hover());
                let p = ui.painter_at(rect);
                p.rect_filled(rect, 8.0, theme::ui(Color32::from_rgb(24, 24, 26)));
                if let Some(t) = &d.preview {
                    let r = fit(t.resolution_vec2(), rect.shrink(10.0));
                    p.image(t.id(), r, UV, Color32::WHITE);
                }
                let centre = |p: &egui::Painter, text: &str, c: Color32| {
                    let g = p.layout(text.to_string(), FontId::proportional(14.0), c, rect.width() - 60.0);
                    let at = rect.center() - g.size() / 2.0;
                    p.rect_filled(Rect::from_min_size(at, g.size()).expand(10.0), 8.0, Color32::from_black_alpha(170));
                    p.galley(at, g, c);
                };
                if let Some(e) = &d.error {
                    centre(&p, e, Color32::from_rgb(255, 160, 150));
                } else if let Some((_, s, _)) = &d.analysing {
                    let (f, what) = s.lock().unwrap().clone();
                    centre(&p, &format!("{what}…  {:.0}%", f * 100.0), Color32::WHITE);
                } else if d.making.is_some() {
                    centre(&p, "Making the flat-field profile…", Color32::WHITE);
                } else if d.kind == MergeKind::FlatField && Self::flat_profile(d).is_none() {
                    centre(&p, "Choose a profile, or make one from a photo of an evenly lit white card or diffuser", Color32::WHITE);
                } else if d.kind == MergeKind::FlatField && Self::flat_targets(d).is_empty() {
                    centre(&p, "Select the photos to correct as well (this one made the profile)", Color32::WHITE);
                } else if d.preview.is_none() {
                    centre(&p, "Making the preview…", Color32::WHITE);
                }
                if d.preview_rx.is_some() && d.preview.is_some() {
                    p.text(rect.right_top() + vec2(-12.0, 12.0), Align2::RIGHT_TOP, "Updating…", FontId::proportional(12.0), Color32::from_white_alpha(200));
                }
                ui.add_space(14.0);
                // Options.
                ui.vertical(|ui| {
                    ui.set_width(270.0);
                    let n = d.paths.len();
                    widgets::dim_text(ui, if d.preview_note.is_empty() { format!("{n} photos") } else { d.preview_note.clone() });
                    ui.add_space(6.0);
                    match d.kind {
                        MergeKind::Hdr | MergeKind::HdrPano => {
                            ui.label(RichText::new("Options").strong().color(theme::text()));
                            if d.kind == MergeKind::Hdr && ui.checkbox(&mut d.auto_align, "Auto Align").on_hover_text("Line the photos up (shift, small rotation)").changed() {
                                reanalyse = true;
                            }
                            changed |= ui.checkbox(&mut d.auto_settings, "Auto Settings").on_hover_text("Apply Auto tone to the merged photo").changed();
                            ui.checkbox(&mut d.stack, "Create Stack").on_hover_text("Stack the merged photo with its sources");
                            ui.add_space(8.0);
                            ui.label(RichText::new("Deghost Amount").strong().color(theme::text()));
                            let mut sel = Deghost::ALL.iter().position(|x| *x == d.deghost).unwrap_or(0);
                            if widgets::segmented(ui, &mut sel, &Deghost::ALL.map(|x| x.label())) {
                                d.deghost = Deghost::ALL[sel];
                                changed = d.kind == MergeKind::Hdr;
                            }
                            if d.kind == MergeKind::Hdr {
                                ui.add_enabled_ui(d.deghost != Deghost::None, |ui| {
                                    changed |= ui.checkbox(&mut d.overlay, "Show Deghost Overlay").changed();
                                });
                            } else {
                                widgets::dim_text(ui, "Deghosting is applied in the full merge");
                            }
                        }
                        _ => {}
                    }
                    if matches!(d.kind, MergeKind::Pano | MergeKind::HdrPano) {
                        if d.kind == MergeKind::Pano {
                            ui.label(RichText::new("Options").strong().color(theme::text()));
                            changed |= ui.checkbox(&mut d.auto_settings, "Auto Settings").on_hover_text("Apply Auto tone to the merged photo").changed();
                            ui.checkbox(&mut d.stack, "Create Stack").on_hover_text("Stack the panorama with its sources");
                        }
                        ui.add_space(8.0);
                        ui.label(RichText::new("Projection").strong().color(theme::text()));
                        if ui.checkbox(&mut d.auto_projection, "Auto Select Projection").changed() {
                            changed = true;
                        }
                        let mut sel = Projection::ALL.iter().position(|x| *x == d.pano.projection).unwrap_or(0);
                        ui.add_enabled_ui(!d.auto_projection, |ui| {
                            if widgets::segmented(ui, &mut sel, &Projection::ALL.map(|x| x.label())) {
                                d.pano.projection = Projection::ALL[sel];
                                changed = true;
                            }
                        });
                        ui.add_space(8.0);
                        let r = widgets::slider_fmt(ui, "Boundary Warp", &mut d.pano.boundary_warp, 0.0..=100.0, 0.0, 1.0, widgets::Track::Plain, &|v| format!("{v:.0}"), &|v| format!("{v:.0}"));
                        changed |= r.drag_stopped() || (r.changed() && !r.dragged());
                        changed |= ui.checkbox(&mut d.pano.fill_edges, "Fill Edges").on_hover_text("Fill the empty edges from the photo around them").changed();
                        changed |= ui.checkbox(&mut d.pano.auto_crop, "Auto Crop").on_hover_text("Crop to the largest rectangle without empty edges").changed();
                    }
                    if d.kind == MergeKind::FlatField {
                        ui.label(RichText::new("Flat-field profile").strong().color(theme::text()));
                        widgets::dim_text(ui, "A photo of an evenly lit white card or diffuser, same lens, focal length and aperture");
                        ui.add_space(4.0);
                        let label = match &d.choice {
                            Some(FlatChoice::Saved(i)) => d.profiles.get(*i).map(|p| p.1.name()).unwrap_or_default(),
                            Some(FlatChoice::From(i)) => format!("New from {}", tseva_merge::name(&d.paths[*i])),
                            None => "Choose…".into(),
                        };
                        egui::ComboBox::from_id_salt("flat_profile").width(260.0).selected_text(label).show_ui(ui, |ui| {
                            for (i, (_, p)) in d.profiles.iter().enumerate() {
                                if ui.selectable_label(d.choice == Some(FlatChoice::Saved(i)), p.name()).on_hover_text(format!("Made from {}", p.source)).clicked() {
                                    d.choice = Some(FlatChoice::Saved(i));
                                    choice_changed = true;
                                }
                            }
                            if !d.profiles.is_empty() {
                                ui.separator();
                            }
                            if d.paths.len() > 1 {
                                for (i, p) in d.paths.iter().enumerate().take(24) {
                                    if ui.selectable_label(false, format!("New from {}", tseva_merge::name(p))).clicked() {
                                        d.choice = Some(FlatChoice::From(i));
                                        choice_changed = true;
                                    }
                                }
                            } else {
                                widgets::dim_text(ui, "Select the flat-field photo too, to make a profile from it");
                            }
                        });
                        if let Some(FlatChoice::Saved(i)) = d.choice {
                            if ui.small_button("Delete Profile").clicked() {
                                delete_profile = Some(i);
                            }
                        }
                        ui.add_space(8.0);
                        ui.label(RichText::new("Correct").strong().color(theme::text()));
                        changed |= ui.checkbox(&mut d.vignetting, "Vignetting").changed();
                        changed |= ui.checkbox(&mut d.color, "Colour shading").changed();
                        ui.add_space(8.0);
                        ui.label(RichText::new("Options").strong().color(theme::text()));
                        changed |= ui.checkbox(&mut d.auto_settings, "Auto Settings").changed();
                        ui.checkbox(&mut d.stack, "Create Stack").on_hover_text("Stack each corrected photo with its original");
                        changed |= ui.checkbox(&mut d.show_original, "Show Original (preview)").changed();
                    }
                });
            });
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                if let Some(n) = d.plan.as_ref().and_then(|p| match p {
                    Plan::Hdr(p) => (!p.notes.is_empty()).then(|| p.notes.join(" · ")),
                    Plan::Pano(p) => (!p.notes.is_empty()).then(|| p.notes.join(" · ")),
                }) {
                    ui.label(RichText::new(n).size(12.0).color(theme::text_dim()));
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let ready = match d.kind {
                        MergeKind::FlatField => Self::flat_profile(d).is_some() && d.making.is_none() && !Self::flat_targets(d).is_empty(),
                        _ => d.plan.is_some(),
                    };
                    let label = match d.kind {
                        MergeKind::FlatField => {
                            let n = Self::flat_targets(d).len();
                            format!("Correct {n} Photo{}", if n == 1 { "" } else { "s" })
                        }
                        _ => "Merge".into(),
                    };
                    if ui.add_enabled(ready, egui::Button::new(RichText::new(label).color(Color32::WHITE)).fill(theme::ACCENT).min_size(vec2(100.0, 28.0))).on_hover_text("Enter").clicked() {
                        action = Some(true);
                    }
                    if ui.add(egui::Button::new("Cancel").min_size(vec2(80.0, 28.0))).on_hover_text("Esc").clicked() {
                        action = Some(false);
                    }
                    if ready && ui.input(|i| i.key_pressed(Key::Enter)) {
                        action = Some(true);
                    }
                });
            });
            if ui.input(|i| i.key_pressed(Key::Escape)) {
                action = Some(false);
            }
        });
        if let Some(i) = delete_profile {
            if let Some((p, _)) = d.profiles.get(i) {
                let _ = std::fs::remove_file(p);
            }
            d.profiles = FlatProfile::load_all(&self.data_dir.join("flatfield"));
            d.choice = None;
            choice_changed = true;
        }
        if reanalyse {
            if let Some((_, _, c)) = &d.analysing {
                c.store(true, Ordering::Relaxed);
            }
            Self::analyse(d);
        }
        if choice_changed {
            Self::flat_choice_changed(d);
        }
        if changed {
            d.preview_dirty = true;
        }
        match action {
            Some(true) => self.start_merge(),
            Some(false) => {
                if let Some((_, _, c)) = &d.analysing {
                    c.store(true, Ordering::Relaxed);
                }
                self.merge.dialog = None;
            }
            None if wants_preview || (changed && d.making.is_none()) => self.request_preview(),
            None => {}
        }
    }

    /// The header's Photo Merge menu.
    pub(super) fn merge_menu(&mut self, ui: &mut egui::Ui) -> Vec<Action> {
        let mut out = Vec::new();
        let n = self.selection().len();
        ui.menu_button(RichText::new("Merge  ▾").color(theme::text()), |ui| {
            ui.set_min_width(240.0);
            let mut item = |ui: &mut egui::Ui, on: bool, label: &str, key: &str, k: MergeKind| {
                if ui.add_enabled(on, egui::Button::new(label).shortcut_text(key)).clicked() {
                    out.push(Action::Merge(k));
                    ui.close();
                }
            };
            item(ui, (2..=9).contains(&n), "HDR…", "Ctrl+H", MergeKind::Hdr);
            item(ui, n >= 2, "Panorama…", "Ctrl+M", MergeKind::Pano);
            item(ui, n >= 4, "HDR Panorama…", "", MergeKind::HdrPano);
            ui.separator();
            item(ui, n >= 1, "Flat-Field Correction…", "", MergeKind::FlatField);
            if n < 2 {
                ui.separator();
                widgets::dim_text(ui, "Select the photos to merge first");
            }
        })
        .response
        .on_hover_text("HDR, panorama and flat-field correction");
        out
    }

    /// Screenshot test: TSEVA_SCREENSHOT_VIEW=merge-hdr|merge-pano|merge-hdrpano|merge-flat
    /// opens the dialog for the photos at TSEVA_MERGE_PICK (positions, default 0,1,2) and is
    /// ready once the preview shows; with "-run" it also merges and waits for the result.
    pub(super) fn merge_screenshot(&mut self, mode: &str) -> bool {
        let Some(kind) = (match mode.trim_end_matches("-run") {
            "merge-hdr" => Some(MergeKind::Hdr),
            "merge-pano" => Some(MergeKind::Pano),
            "merge-hdrpano" => Some(MergeKind::HdrPano),
            "merge-flat" => Some(MergeKind::FlatField),
            _ => None,
        }) else {
            return false;
        };
        let frames = self.shot.as_ref().map_or(0, |s| s.1);
        if frames == 6 && self.merge.dialog.is_none() && self.merge.jobs.is_empty() {
            let pick: Vec<usize> = std::env::var("TSEVA_MERGE_PICK").ok().map(|s| s.split(',').filter_map(|x| x.trim().parse().ok()).collect()).unwrap_or_else(|| vec![0, 1, 2]);
            let ids: Vec<i64> = pick.iter().filter_map(|&p| self.record_at(p).map(|r| r.id)).collect();
            if let Some(&first) = ids.first() {
                self.selected = Some(first);
                self.also = ids[1..].iter().copied().collect();
                self.open_merge(kind);
                if let Some(d) = &mut self.merge.dialog {
                    if let Ok(w) = std::env::var("TSEVA_MERGE_WARP") {
                        d.pano.boundary_warp = w.parse().unwrap_or(0.0);
                    }
                    d.stack = true;
                }
            }
        }
        let run = mode.ends_with("-run");
        let Some(d) = &self.merge.dialog else {
            return run && frames > 7 && self.merge.jobs.is_empty() && self.merge.finished > 0 && self.selected.is_some_and(|id| self.displays.contains_key(&id));
        };
        let ready = d.preview.is_some() && d.preview_rx.is_none() && !d.preview_dirty && d.error.is_none() || d.error.is_some();
        if ready && run && d.error.is_none() {
            self.start_merge();
            return false;
        }
        ready && !run
    }
}
