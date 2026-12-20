//! The Edit view: the photo developed from RAW, with the basic panel on the right.
//!
//! The RAW is decoded once in the background (~0.6 s) to a screen-sized linear image;
//! every slider change re-renders it on the CPU (a few ms) and updates one texture.

use super::*;
use tseva_develop::{Linear, Params};


/// Long side of the editing preview, in pixels.
const EDIT_EDGE: u32 = 2400;
/// Long side of edited grid thumbnails.
const THUMB_EDGE: u32 = 480;

/// AI Denoise for the photo being edited.
#[derive(Default)]
pub(super) struct AiDenoise {
    /// The amount the loaded image was made with (a change reloads it).
    pub(super) loaded: f32,
    /// Running: tiles done and total, and the result.
    pub(super) job: Option<(Arc<std::sync::atomic::AtomicUsize>, Arc<std::sync::atomic::AtomicUsize>, Receiver<Result<(), String>>)>,
    /// Whether this photo has a result (checked once).
    pub(super) has: Option<bool>,
    pub(super) error: Option<String>,
    /// Asked for by the panel: run it, or delete the result.
    pub(super) start: bool,
    pub(super) remove: bool,
}

/// A photo edited recently, still loaded (with its AI masks), for going back to it.
pub(super) struct Recent {
    id: i64,
    /// AI Denoise amount it was loaded with.
    ai: f32,
    img: Arc<Linear>,
    small: Option<Arc<Linear>>,
    full: Option<Arc<Linear>>,
}

/// How many recent photos stay loaded, and how many of those keep their full size (~400 MB
/// each for 33 MP).
const RECENT: usize = 6;
const RECENT_FULL: usize = 2;

/// Loads the photo for editing (preview size and its small copy) in the background.
fn spawn_load(path: std::path::PathBuf, params: Params, ctx: egui::Context) -> Receiver<Result<(Linear, Linear), String>> {
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        let res = tseva_develop::load_edit(&path, EDIT_EDGE, &params)
            .map(|img| {
                let small = tseva_develop::shrink(img.copy(), THUMB_EDGE);
                (img, small)
            })
            .map_err(|e| e.to_string());
        let _ = tx.send(res);
        ctx.request_repaint();
    });
    rx
}

/// Before/after split view (Y): the original left of a divider the user drags.
#[derive(Default)]
pub(super) struct Split {
    /// Divider position, 0..1 across the photo area; `None` = split view off.
    pub pos: Option<f32>,
    /// Top / bottom instead of left / right (Alt+Y).
    pub vertical: bool,
    /// The photo without AI Denoise (only needed when it's on): preview size and full size.
    orig: Option<Arc<Linear>>,
    orig_loading: Option<Receiver<Result<Linear, String>>>,
    orig_full: Option<Arc<Linear>>,
    orig_full_loading: Option<Receiver<Result<Linear, String>>>,
    tex: Option<TextureHandle>,
    buf: Vec<u8>,
    pub(super) key: Option<(usize, Params)>,
    ztex: Option<TextureHandle>,
    zbuf: Vec<u8>,
    zkey: Option<(usize, u32, u32, u32, u32, Params)>,
    zup: Option<(u32, u32)>,
}

/// Loads the RAW without AI Denoise in the background.
fn spawn_plain(path: std::path::PathBuf, edge: u32, ctx: egui::Context) -> Receiver<Result<Linear, String>> {
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        let _ = tx.send(tseva_develop::load(&path, edge).map_err(|e| e.to_string()));
        ctx.request_repaint();
    });
    rx
}

/// Clipping warning (J): blown highlights red, crushed shadows blue (a copy, so the
/// histogram and the buffer stay true).
/// Enlarges an RGBA8 image from w×h to tw×th with Catmull-Rom (bicubic) interpolation: smooth
/// like Lightroom's zoomed view, yet sharper than bilinear. Two passes, rows in parallel.
fn smooth_upscale(src: &[u8], w: u32, h: u32, tw: u32, th: u32) -> Vec<u8> {
    use rayon::prelude::*;
    let (w, h, tw, th) = (w as usize, h as usize, tw as usize, th as usize);
    // For each output position along an axis: the first source tap and the 4 weights.
    let taps = |n: usize, tn: usize| -> Vec<(isize, [f32; 4])> {
        let k = n as f32 / tn as f32;
        (0..tn)
            .map(|i| {
                let x = (i as f32 + 0.5) * k - 0.5;
                let x0 = x.floor();
                let t = x - x0;
                let (t2, t3) = (t * t, t * t * t);
                let wts = [
                    -0.5 * t3 + t2 - 0.5 * t,
                    1.5 * t3 - 2.5 * t2 + 1.0,
                    -1.5 * t3 + 2.0 * t2 + 0.5 * t,
                    0.5 * t3 - 0.5 * t2,
                ];
                (x0 as isize - 1, wts)
            })
            .collect()
    };
    let (tx, ty) = (taps(w, tw), taps(h, th));
    let clampi = |v: isize, n: usize| v.clamp(0, n as isize - 1) as usize;
    // Horizontal pass: h rows of tw pixels, kept in floats.
    let mut mid = vec![0f32; tw * h * 3];
    mid.par_chunks_mut(tw * 3).enumerate().for_each(|(y, row)| {
        let s = &src[y * w * 4..(y + 1) * w * 4];
        for (x, (x0, wt)) in tx.iter().enumerate() {
            let mut acc = [0f32; 3];
            for (j, wj) in wt.iter().enumerate() {
                let p = clampi(x0 + j as isize, w) * 4;
                for c in 0..3 {
                    acc[c] += wj * s[p + c] as f32;
                }
            }
            row[x * 3..x * 3 + 3].copy_from_slice(&acc);
        }
    });
    // Vertical pass to the final size.
    let mut out = vec![255u8; tw * th * 4];
    out.par_chunks_mut(tw * 4).enumerate().for_each(|(y, row)| {
        let (y0, wt) = ty[y];
        let rows = [0, 1, 2, 3].map(|j| &mid[clampi(y0 + j as isize, h) * tw * 3..][..tw * 3]);
        for x in 0..tw {
            for c in 0..3 {
                let v = wt[0] * rows[0][x * 3 + c] + wt[1] * rows[1][x * 3 + c] + wt[2] * rows[2][x * 3 + c] + wt[3] * rows[3][x * 3 + c];
                row[x * 4 + c] = (v + 0.5).clamp(0.0, 255.0) as u8;
            }
        }
    });
    out
}

/// Photo pixels as the monitor should get them: through the display transform, unless the
/// render is already in the monitor's colour (soft proofing with the monitor profile).
fn shown(buf: &[u8]) -> std::borrow::Cow<'_, [u8]> {
    if super::proof_view::native() {
        std::borrow::Cow::Borrowed(buf)
    } else {
        tseva_develop::display::convert_rgba(buf)
    }
}

fn clip_marked(px: &[u8], on: bool) -> std::borrow::Cow<'_, [u8]> {
    if !on {
        return std::borrow::Cow::Borrowed(px);
    }
    let mut v = px.to_vec();
    v.chunks_exact_mut(4).for_each(|c| {
        if c[0] >= 254 || c[1] >= 254 || c[2] >= 254 {
            c[..3].copy_from_slice(&[255, 40, 40]);
        } else if c[0] <= 1 && c[1] <= 1 && c[2] <= 1 {
            c[..3].copy_from_slice(&[40, 110, 255]);
        }
    });
    std::borrow::Cow::Owned(v)
}

/// Draws the part of `tex` (shown in `r`) before the divider: left of screen x `at`, or above
/// screen y `at` when `vertical` (Alt+Y, top / bottom).
fn paint_before(p: &egui::Painter, tex: egui::TextureId, r: Rect, at: f32, vertical: bool) {
    if !vertical {
        return paint_left(p, tex, r, at);
    }
    if at <= r.min.y {
        return;
    }
    let y = at.min(r.max.y);
    let f = (y - r.min.y) / r.height();
    p.image(tex, Rect::from_min_max(r.min, pos2(r.max.x, y)), Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, f)), Color32::WHITE);
}

/// Draws the part of `tex` (shown in `r`) left of screen x `x`.
fn paint_left(p: &egui::Painter, tex: egui::TextureId, r: Rect, x: f32) {
    if x <= r.min.x {
        return;
    }
    let x = x.min(r.max.x);
    let f = (x - r.min.x) / r.width();
    p.image(tex, Rect::from_min_max(r.min, pos2(x, r.max.y)), Rect::from_min_max(pos2(0.0, 0.0), pos2(f, 1.0)), Color32::WHITE);
}

pub(super) struct DevState {
    pub id: i64,
    pub(super) split: Split,
    /// When the photo was opened (the full size loads after a short pause, ready for zoom).
    pub(super) opened: std::time::Instant,
    pub(super) ai: AiDenoise,
    pub(super) img: Option<Arc<Linear>>,
    pub(super) small: Option<Arc<Linear>>,
    pub(super) loading: Option<Receiver<Result<(Linear, Linear), String>>>,
    pub(super) error: Option<String>,
    pub params: Params,
    /// What the catalog has, to know when to save.
    pub(super) saved: Params,
    pub(super) tex: Option<TextureHandle>,
    pub(super) dirty: bool,
    pub before: bool,
    /// Clipping warning (J): blown highlights red, crushed shadows blue.
    pub clipping: bool,
    pub(super) undo: Vec<Params>,
    pub(super) redo: Vec<Params>,
    /// Params when the current slider drag began (one undo step per drag).
    pub(super) drag_start: Option<Params>,
    pub(super) buf: Vec<u8>,
    pub(super) hist: Option<crate::widgets::Histogram>,
    /// Tone curve channel (0 all, 1 red, 2 green, 3 blue) and colour mixer mode (hue/sat/lum).
    pub(super) curve_channel: usize,
    pub(super) mixer_mode: usize,
    /// Full-resolution RAW, loaded on first zoom (dropped with the photo).
    pub(super) full: Option<Arc<Linear>>,
    pub(super) full_loading: Option<Receiver<Result<Linear, String>>>,
    /// Zoomed view: the rendered on-screen region and what it was rendered from.
    pub(super) ztex: Option<TextureHandle>,
    pub(super) zbuf: Vec<u8>,
    pub(super) zkey: Option<(bool, u32, u32, u32, u32, Params)>,
    /// The size the zoomed region was enlarged to (None = drawn at its own size).
    pub(super) zup: Option<(u32, u32)>,
    /// White-balance eyedropper is active: the next click on the photo sets the balance.
    pub(super) picking: bool,
    /// Defringe eyedropper: the next click picks a fringe colour.
    pub(super) fringe_pick: bool,
    /// Point Color eyedropper.
    pub(super) point_pick: bool,
    /// Rendered colour under the mouse (for the readout under the histogram).
    pub(super) hover_rgb: Option<[u8; 3]>,
    /// Crop tool (R): showing the whole photo with the crop box.
    pub crop: bool,
    /// Straighten tool: the next drag draws a line to level.
    pub straighten: bool,
    /// Crop aspect: −1 free, 0 the photo's own, else width / height.
    pub crop_aspect: f32,
    pub crop_drag: Option<super::crop::CropDrag>,
    /// In crop mode: the canvas and the effective (cropped) geometry of the last render.
    pub(super) canvas: Option<(tseva_develop::Geometry, tseva_develop::Geometry)>,
    /// Size of `buf` (the rendered preview).
    pub(super) buf_dims: (u32, u32),
    /// Masks: the one being edited, the brush, the overlay.
    pub(super) mask: super::masks::MaskUi,
    /// Panel tab: 0 Edit, 1 Crop (the crop tool shows on the photo), 2 Masks, 3 History.
    pub(super) tab: usize,
    /// Shown instead of `params` while hovering a preset, snapshot or history step.
    pub(super) preview: Option<Params>,
    /// Remove tab (4): tool, size, selected spot.
    pub(super) spot: super::retouch::SpotUi,
    /// Lens Blur: Visualize Depth, focus pick, brush.
    pub(super) lb: super::lens_blur::LbUi,
}

impl DevState {
    pub fn is_loading(&self) -> bool {
        self.loading.is_some()
    }
    /// V toggles black & white (one undo step); W toggles the white-balance eyedropper.
    pub fn toggle(&mut self, black_white: bool) {
        if !black_white {
            self.picking = !self.picking;
            return;
        }
        self.undo.push(self.params.clone());
        self.redo.clear();
        self.params.bw = if self.params.bw >= 0.5 { 0.0 } else { 1.0 };
        self.dirty = true;
    }

    /// Zoomed in and rendered from the full-resolution RAW (screenshot test).
    pub fn zoom_ready(&self) -> bool {
        self.zkey.as_ref().is_some_and(|k| k.0) && self.ztex.is_some()
    }
    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }
    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }
}

impl TsevaApp {
    /// Enters the Edit view for the selected photo.
    pub(super) fn enter_develop(&mut self) {
        if self.selected_is_video() {
            self.status = super::video::NO_EDIT.into();
            return;
        }
        if self.selected.is_some() {
            if self.view != View::Develop {
                self.return_view = if self.view == View::Loupe { self.return_view } else { self.view };
            }
            self.view = View::Develop;
        }
    }

    /// Saves the current photo's settings and refreshes its grid thumbnail.
    pub(super) fn commit_develop(&mut self) {
        let Some(d) = &mut self.dev else { return };
        if !d.params.is_default() {
            self.last_edit = Some((d.id, d.params.clone()));
        }
        if d.params != d.saved {
            self.last_sync = None; // a newer edit: Ctrl+Z now undoes that, not the sync
            let _ = self.catalog.set_edit_params(d.id, &d.params.to_text());
            super::workflow::save_history(&self.catalog, d.id, &d.undo);
            d.saved = d.params.clone();
            if let Some(small) = &d.small {
                let tex = render_texture(&self.egui_ctx, small, &d.params, format!("edited-{}", d.id));
                self.edited_thumbs.insert(d.id, tex);
            }
            let (id, text) = (d.id, (!d.params.is_default()).then(|| d.params.to_text()));
            self.edit_changed(id, text);
        }
    }

    /// A photo's edit changed (None: no edit): View redraws it from the new settings.
    pub(super) fn edit_changed(&mut self, id: i64, text: Option<String>) {
        if let Ok(mut m) = self.loader.edits.write() {
            let same = m.get(&id) == text.as_ref();
            match text {
                Some(t) => m.insert(id, t),
                None => m.remove(&id),
            };
            if same {
                return;
            }
        }
        self.displays.remove(&id);
        if self.full.as_ref().is_some_and(|f| f.0 == id) {
            self.full = None;
        }
    }

    /// The saved manual lens corrections for the selected photo's lens.
    pub(super) fn lens_default(&self) -> Option<super::lens_defaults::LensValues> {
        let r = self.selected_pos().and_then(|p| self.record_at(p))?;
        self.lens_defaults.get(r.lens.trim()).copied()
    }

    fn ensure_dev_state(&mut self) {
        let Some(id) = self.selected else { return };
        if self.dev.as_ref().is_some_and(|d| d.id == id) {
            return;
        }
        self.commit_develop();
        let Some(r) = self.records.iter().find(|r| r.id == id) else { return };
        let params = self.catalog.edit_params(id).ok().flatten().map(|t| Params::from_text(&t)).unwrap_or_else(|| {
            // A photo never edited starts with its lens's saved corrections, if any.
            let mut p = Params::default();
            if let Some(v) = self.lens_defaults.get(r.lens.trim()) {
                super::lens_defaults::apply(&mut p, *v);
            }
            p
        });
        // The tab stays when moving to another photo (the crop tool and masks follow along).
        let tab = self.dev.as_ref().map_or(0, |d| d.tab);
        // Keep the photo we're leaving loaded; reuse this one if it still is.
        if let Some(old) = self.dev.take() {
            if let Some(img) = old.img {
                self.recent.retain(|c| c.id != old.id);
                self.recent.insert(0, Recent { id: old.id, ai: old.ai.loaded, img, small: old.small, full: old.full });
                self.recent.truncate(RECENT);
                for c in self.recent.iter_mut().skip(RECENT_FULL) {
                    c.full = None;
                }
            }
        }
        let ai = params.look.get("nr.ai");
        let cached = self.recent.iter().position(|c| c.id == id && c.ai == ai).map(|i| self.recent.remove(i));
        let rx = if cached.is_some() { None } else { Some(spawn_load(r.path.clone(), params.clone(), self.egui_ctx.clone())) };
        self.dev = Some(DevState {
            opened: std::time::Instant::now(),
            id,
            ai: AiDenoise { loaded: params.look.get("nr.ai"), ..Default::default() },
            split: Split { pos: self.dev.as_ref().and_then(|d| d.split.pos), vertical: self.dev.as_ref().is_some_and(|d| d.split.vertical), ..Default::default() },
            clipping: self.dev.as_ref().is_some_and(|d| d.clipping),
            img: None,
            small: None,
            loading: rx,
            error: None,
            params: params.clone(),
            saved: params,
            tex: None,
            dirty: true,
            before: false,
            undo: super::workflow::load_history(&self.catalog, id),
            redo: Vec::new(),
            drag_start: None,
            buf: Vec::new(),
            hist: None,
            curve_channel: 0,
            mixer_mode: 0,
            full: None,
            full_loading: None,
            ztex: None,
            zbuf: Vec::new(),
            zkey: None,
            zup: None,
            picking: false,
            fringe_pick: false,
            point_pick: false,
            hover_rgb: None,
            straighten: false,
            crop_aspect: -1.0,
            crop_drag: None,
            canvas: None,
            buf_dims: (1, 1),
            mask: Default::default(),
            preview: None,
            spot: Default::default(),
            lb: Default::default(),
            tab,
            crop: tab == 1,
        });
        if let (Some(c), Some(d)) = (cached, &mut self.dev) {
            d.img = Some(c.img);
            d.small = c.small;
            d.full = c.full;
            d.dirty = true;
        }
        self.zoomed = false;
    }

    /// For the screenshot test: applies Auto once the RAW has loaded. Returns true when done.
    pub(super) fn dev_auto_when_ready(&mut self) -> bool {
        let Some(d) = &mut self.dev else { return false };
        let Some(img) = &d.img else { return false };
        if d.params.is_default() {
            d.params = tseva_develop::auto_tone(img, &d.params);
            if std::env::var_os("TSEVA_DEMO_CURVE").is_some() {
                d.params.curve.set_points(&[[0.0, 0.0], [0.25, 0.2], [0.75, 0.8], [1.0, 1.0]]);
                d.params.hsl[1][1] = 25.0;
            }
            d.dirty = true;
            return false;
        }
        !d.dirty
    }

    pub(super) fn dev_force_render(&mut self) {
        if let Some(d) = &mut self.dev {
            d.dirty = true;
            d.zkey = None;
        }
    }

    /// Ctrl+Z inside the Edit view. Returns false when there's nothing to undo here.
    pub(super) fn develop_undo(&mut self, redo: bool) -> bool {
        let Some(d) = &mut self.dev else { return false };
        let (from, to) = if redo { (&mut d.redo, &mut d.undo) } else { (&mut d.undo, &mut d.redo) };
        let Some(p) = from.pop() else { return false };
        to.push(d.params.clone());
        d.params = p;
        d.dirty = true;
        self.commit_develop();
        true
    }

    pub(super) fn develop_view(&mut self, ui: &mut egui::Ui) {
        self.ensure_dev_state();
        let ctx = ui.ctx().clone();
        let path = self.dev.as_ref().and_then(|d| self.records.iter().find(|r| r.id == d.id)).map(|r| r.path.clone());
        let Some(d) = &mut self.dev else { return };
        if let Some(path) = &path {
            ai_denoise_step(d, path, &ctx);
            // Load the full size in the background once the photo has been open a moment,
            // so zooming in is instant.
            if d.img.is_some() && d.full.is_none() && d.full_loading.is_none() && d.ai.job.is_none() {
                let wait = std::time::Duration::from_millis(700);
                if d.opened.elapsed() >= wait {
                    let (tx, rx) = channel();
                    let (p, c, params) = (path.clone(), ctx.clone(), d.params.clone());
                    std::thread::spawn(move || {
                        let _ = tx.send(tseva_develop::load_edit(&p, 0, &params).map_err(|e| e.to_string()));
                        c.request_repaint();
                    });
                    d.full_loading = Some(rx);
                } else {
                    ctx.request_repaint_after(wait - d.opened.elapsed());
                }
            }
        }
        if let Some(rx) = &d.loading {
            if let Ok(res) = rx.try_recv() {
                d.loading = None;
                match res {
                    Ok((img, small)) => {
                        d.img = Some(Arc::new(img));
                        d.small = Some(Arc::new(small));
                        d.dirty = true;
                    }
                    Err(e) => d.error = Some(e),
                }
            }
        }
        // The Crop tab is the crop tool.
        if d.crop != (d.tab == 1) {
            d.crop = d.tab == 1;
            d.straighten = false;
            d.dirty = true;
        }
        // Red overlay of the mask being edited: re-render when it comes or goes.
        let overlay = if d.before || d.tab != 2 { None } else { d.mask.overlay_for(&d.params.masks) };
        let look = d.mask.overlay_look();
        tseva_develop::set_mask_overlay_mode(look);
        // People and animals: each one in its own colour (colour overlays only).
        let each = overlay.and_then(|(i, _)| d.params.masks.get(i)).and_then(|m| m.parts.get(d.mask.part)).and_then(|p| match p.kind {
            tseva_develop::MaskKind::Ai { what: w @ (1 | 3), .. } if look <= 1 => Some(w),
            _ => None,
        });
        tseva_develop::set_mask_overlay_each(each);
        let look = look + each.map_or(0, |w| 10 * w);
        if overlay.map(|(i, c)| (i, c, look)) != d.mask.shown {
            d.mask.shown = overlay.map(|(i, c)| (i, c, look));
            d.dirty = true;
            d.zkey = None;
        }
        tseva_develop::set_mask_overlay(overlay);
        // AI masks are made in the background; until then the photo renders without them.
        let ai_busy = super::masks::poll_ai(d, &ctx);
        let depth_busy = super::lens_blur::poll(d, &ctx);
        let fill_busy = super::gen_remove::poll(d, &ctx);
        tseva_develop::set_ai_no_wait(true);
        // Before/after: the original photo, without AI Denoise when that's on.
        let ai_on = d.params.look.get("nr.ai") > 0.0;
        if (d.split.pos.is_some() || d.before) && ai_on && d.split.orig.is_none() && d.split.orig_loading.is_none() {
            if let Some(path) = &path {
                d.split.orig_loading = Some(spawn_plain(path.clone(), EDIT_EDGE, ctx.clone()));
            }
        }
        if let Some(rx) = &d.split.orig_loading {
            if let Ok(res) = rx.try_recv() {
                d.split.orig_loading = None;
                if let Ok(mut o) = res {
                    if let Some(img) = &d.img {
                        o.look = img.look.clone();
                        o.wb_delta = img.wb_delta;
                    }
                    d.split.orig = Some(Arc::new(o));
                    d.dirty = true;
                }
            }
        }
        let before_src = if ai_on { d.split.orig.clone() } else { d.img.clone() };
        if let (Some(pos), false, Some(src)) = (d.split.pos, d.crop, &before_src) {
            let _ = pos;
            let bp = d.preview.as_ref().unwrap_or(&d.params).original_framing();
            let key = (Arc::as_ptr(src) as usize, bp.clone());
            if d.split.key.as_ref() != Some(&key) {
                let (w, h) = tseva_develop::output_size(src, &bp);
                d.split.buf.resize((w * h * 4) as usize, 0);
                tseva_develop::render(src, &bp, &mut d.split.buf);
                let color = ColorImage::from_rgba_unmultiplied([w as usize, h as usize], &tseva_develop::display::convert_rgba(&d.split.buf));
                match &mut d.split.tex {
                    Some(t) => t.set(color, TextureOptions::LINEAR),
                    None => d.split.tex = Some(ctx.load_texture("develop-before", color, TextureOptions::LINEAR)),
                }
                d.split.key = Some(key);
            }
        }
        if let (true, Some(img)) = (d.dirty, &d.img) {
            let img = if d.before { before_src.as_ref().unwrap_or(img) } else { img };
            let p = if d.before { Params::default() } else { d.preview.clone().unwrap_or_else(|| d.params.clone()) };
            if d.crop {
                let (canvas, eff) = tseva_develop::render_canvas(img, &p, &mut d.buf);
                d.buf_dims = (canvas.out_w, canvas.out_h);
                d.canvas = Some((canvas, eff));
            } else {
                let (w, h) = tseva_develop::output_size(img, &p);
                d.buf.resize((w * h * 4) as usize, 0);
                super::proof_view::render(img, &p, &mut d.buf);
                d.buf_dims = (w, h);
                d.canvas = None;
            }
            d.hist = Some(crate::widgets::Histogram::from_rgba(&d.buf));
            let color = ColorImage::from_rgba_unmultiplied([d.buf_dims.0 as usize, d.buf_dims.1 as usize], &shown(&clip_marked(&d.buf, d.clipping && !d.before)));
            match &mut d.tex {
                Some(t) => t.set(color, TextureOptions::LINEAR),
                None => d.tex = Some(ctx.load_texture(format!("develop-{}", d.id), color, TextureOptions::LINEAR)),
            }
            d.dirty = false;
        }

        if let Some(rx) = &d.full_loading {
            if let Ok(res) = rx.try_recv() {
                d.full_loading = None;
                if let Ok(mut full) = res {
                    // Same look as the preview, so zooming in never shifts the colours.
                    if let Some(img) = &d.img {
                        full.look = img.look.clone();
                        full.wb_delta = img.wb_delta;
                    }
                    // The AI masks found on the preview apply to the full size too.
                    if let Some(img) = &d.img {
                        full.copy_ai_masks(img);
                    }
                    d.full = Some(Arc::new(full));
                    d.zkey = None;
                } else {
                    // Couldn't load it: don't keep retrying in the background.
                    d.opened = std::time::Instant::now() + std::time::Duration::from_secs(24 * 3600);
                }
            }
        }

        let mut area = ui.available_rect_before_wrap();
        // Reference view (Shift+R): the reference photo on the left half.
        if self.reference.is_some() && !d.crop {
            let left = Rect::from_min_max(area.min, pos2(area.center().x, area.max.y));
            area.min.x = left.max.x;
            self.reference_view(ui, left);
        }
        let Some(d) = &mut self.dev else { return };
        let resp = ui.allocate_rect(area, Sense::click_and_drag());
        let ppp = ctx.pixels_per_point();
        let rec = self.records.iter().find(|r| r.id == d.id);
        // Oriented sensor size: the zoom reference (100% = one sensor pixel per screen pixel).
        let native = match rec {
            Some(r) if matches!(r.flip, 5 | 6) => vec2(r.height as f32, r.width as f32),
            Some(r) => vec2(r.width as f32, r.height as f32),
            None => d.img.as_ref().map_or(vec2(3.0, 2.0), |i| vec2(i.width as f32 * 2.0, i.height as f32 * 2.0)),
        };
        // Full-resolution pixels per preview pixel, then the displayed result's size at 100%
        // (after crop and turns).
        let scale = d.img.as_ref().map_or(1.0, |i| native.x.max(native.y) / i.width.max(i.height) as f32);
        let native = if d.img.is_some() { vec2(d.buf_dims.0 as f32, d.buf_dims.1 as f32) * scale } else { native };
        let fit_rect = fit(native, area.shrink(if d.crop { 36.0 } else { 8.0 }));

        // Crop tool: its own interaction, no zoom.
        if d.crop && d.img.is_some() {
            tseva_develop::set_mask_overlay(None);
            self.zoomed = false;
            let before = d.params.clone();
            let p = ui.painter_at(area);
            if let Some(t) = &d.tex {
                p.image(t.id(), fit_rect, UV, Color32::WHITE);
            }
            if let Some((canvas, eff)) = d.canvas.clone() {
                self.crop_overlay(ui, &resp, fit_rect, &canvas, &eff, scale);
            }
            let Some(d) = &mut self.dev else { return };
            if ui.input(|i| i.key_pressed(Key::Enter) || i.key_pressed(Key::Escape)) {
                d.tab = 0;
            }
            if d.params != before {
                d.dirty = true;
                d.before = false;
                d.zkey = None;
                if d.drag_start.is_none() {
                    d.drag_start = Some(before);
                }
            }
            let hint = if d.straighten { "Draw a line along something that should be level" } else { "Drag corners or edges · drag inside to move · drag outside to rotate · Enter when done" };
            super::pill(&p, area.center_bottom() + vec2(-150.0, -30.0), false, hint, Color32::from_black_alpha(170));
            return;
        }
        let fit_scale = fit_rect.width() * ppp / native.x;

        // Zoom: Ctrl+wheel around the cursor, Ctrl +/-/0, Z, the toolbar buttons, or a click.
        let mut zoom_to: Option<(f32, egui::Pos2)> = None;
        if resp.hovered() {
            let delta = ui.input(|i| i.zoom_delta());
            if delta != 1.0 {
                let cur = if self.zoomed { self.zoom_scale } else { fit_scale };
                zoom_to = Some((cur * delta, resp.hover_pos().unwrap_or(area.center())));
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
        // Where the mouse is, as 0..1 of the image.
        let img_rect = if self.zoomed { Rect::from_min_size(area.min + self.pan, native * self.zoom_scale / ppp) } else { fit_rect };
        let frac = |p: egui::Pos2| {
            let f = (p - img_rect.min) / img_rect.size();
            ((0.0..=1.0).contains(&f.x) && (0.0..=1.0).contains(&f.y)).then_some(f)
        };
        let mask_on = super::masks::mask_active(d) || (d.tab == 4 && !d.before && d.img.is_some()) || super::lens_blur::active_tool(d);
        if resp.clicked() && d.img.is_some() && !mask_on {
            let at = resp.interact_pointer_pos().unwrap_or(area.center());
            if d.fringe_pick {
                if let (Some(f), Some(img)) = (frac(at), &d.img) {
                    let c = tseva_develop::sample_output(img, &d.params, f.x, f.y, 1);
                    let before = d.params.clone();
                    pick_fringe(&mut d.params.look, c);
                    if d.params != before {
                        d.undo.push(before);
                        d.redo.clear();
                        d.dirty = true;
                        d.before = false;
                    }
                }
                d.fringe_pick = false;
            } else if d.point_pick {
                if let Some(c) = d.hover_rgb {
                    let before = d.params.clone();
                    pick_point(&mut d.params.look, c);
                    if d.params != before {
                        d.undo.push(before);
                        d.redo.clear();
                        d.dirty = true;
                        d.before = false;
                    }
                }
                d.point_pick = false;
            } else if d.picking {
                if let (Some(f), Some(img)) = (frac(at), &d.img) {
                    let c = tseva_develop::sample_output(img, &d.params, f.x, f.y, 2);
                    let before = d.params.clone();
                    (d.params.temp, d.params.tint) = tseva_develop::wb_for_neutral(c);
                    if d.params != before {
                        d.undo.push(before);
                        d.redo.clear();
                        d.dirty = true;
                        d.before = false;
                    }
                }
                d.picking = false;
            } else {
                zoom_to = Some((if self.zoomed { 0.0 } else { 1.0 }, at));
            }
        }
        if (d.picking || d.fringe_pick || d.point_pick) && resp.hovered() {
            ctx.set_cursor_icon(egui::CursorIcon::Crosshair);
        }
        if ui.input(|i| i.key_pressed(Key::Escape)) {
            d.picking = false;
            d.fringe_pick = false;
            d.point_pick = false;
        }
        // Colour readout: the rendered pixel under the mouse.
        d.hover_rgb = resp.hover_pos().and_then(frac).and_then(|f| {
            let pick = |buf: &[u8], w: u32, h: u32, x: f32, y: f32| {
                let (x, y) = ((x as u32).min(w.saturating_sub(1)), (y as u32).min(h.saturating_sub(1)));
                let i = ((y * w + x) * 4) as usize;
                buf.get(i..i + 3).map(|c| [c[0], c[1], c[2]])
            };
            match (&d.zkey, self.zoomed, &d.img) {
                (Some((full, x0, y0, w, h, p)), true, Some(pre)) => {
                    let src = match (full, &d.full) {
                        (true, Some(fi)) => fi,
                        _ => pre,
                    };
                    let (sw, sh) = tseva_develop::output_size(src, p);
                    pick(&d.zbuf, *w, *h, f.x * sw as f32 - *x0 as f32, f.y * sh as f32 - *y0 as f32)
                }
                (_, _, Some(_)) => {
                    let (w, h) = d.buf_dims;
                    pick(&d.buf, w, h, f.x * w as f32, f.y * h as f32)
                }
                _ => None,
            }
        });
        let cur_rect = |zoomed: bool, scale: f32, pan: Vec2| if zoomed { Rect::from_min_size(area.min + pan, native * scale / ppp) } else { fit_rect };
        if let Some((target, anchor)) = zoom_to {
            let target = target.min(MAX_ZOOM);
            if target <= fit_scale * 1.01 {
                self.zoomed = false;
            } else {
                let old = cur_rect(self.zoomed, self.zoom_scale, self.pan);
                let f = ((anchor - old.min) / old.size()).clamp(Vec2::ZERO, Vec2::splat(1.0));
                let new_size = native * target / ppp;
                self.pan = (anchor - area.min) - vec2(f.x * new_size.x, f.y * new_size.y);
                self.zoom_scale = target;
                self.zoomed = true;
            }
        }

        let p = ui.painter_at(area);
        // Soft proofing: the paper behind the photo.
        if let Some(paper) = super::proof_view::background() {
            p.rect_filled(area, 0.0, paper);
        }
        if self.zoomed && d.img.is_some() {
            if resp.dragged() && !mask_on {
                self.pan += resp.drag_delta();
            }
            if resp.hovered() {
                self.pan += ui.input(|i| i.smooth_scroll_delta);
                if !mask_on {
                    ctx.set_cursor_icon(if resp.dragged() { egui::CursorIcon::Grabbing } else { egui::CursorIcon::Grab });
                }
            }
            let size = native * self.zoom_scale / ppp;
            for (pan, view, img) in [(&mut self.pan.x, area.width(), size.x), (&mut self.pan.y, area.height(), size.y)] {
                *pan = if img > view { pan.clamp(view - img, 0.0) } else { (view - img) / 2.0 };
            }
            let rect = Rect::from_min_size(area.min + self.pan, size);
            let vis = rect.intersect(area);
            // Render from the editing preview while it has enough pixels, else from full size.
            let preview = d.img.clone().unwrap();
            let need = native.x * self.zoom_scale;
            let want_full = need > d.buf_dims.0 as f32 * 1.05;
            if want_full && d.full.is_none() && d.full_loading.is_none() {
                if let Some(r) = rec {
                    let (tx, rx) = channel();
                    let (path, c, params) = (r.path.clone(), ctx.clone(), d.params.clone());
                    std::thread::spawn(move || {
                        let _ = tx.send(tseva_develop::load_edit(&path, 0, &params).map_err(|e| e.to_string()));
                        c.request_repaint();
                    });
                    d.full_loading = Some(rx);
                }
            }
            let (src, is_full) = match (&d.full, want_full) {
                (Some(f), true) => (f.clone(), true),
                _ => (preview, false),
            };
            let params = if d.before { Params::default() } else { d.params.clone() };
            let (sw, sh) = tseva_develop::output_size(&src, &params);
            let (sw, sh) = (sw as f32, sh as f32);
            let fx0 = ((vis.min.x - rect.min.x) / size.x * sw).floor().clamp(0.0, sw - 1.0) as u32;
            let fy0 = ((vis.min.y - rect.min.y) / size.y * sh).floor().clamp(0.0, sh - 1.0) as u32;
            let fx1 = ((vis.max.x - rect.min.x) / size.x * sw).ceil().clamp(fx0 as f32 + 1.0, sw) as u32;
            let fy1 = ((vis.max.y - rect.min.y) / size.y * sh).ceil().clamp(fy0 as f32 + 1.0, sh) as u32;
            // Past 150% the region is enlarged smoothly to screen pixels (bicubic, as Lightroom
            // does) rather than shown as hard squares; only what's on screen, so it stays cheap.
            let ppp = ctx.pixels_per_point();
            let up = (self.zoom_scale >= 1.5).then(|| {
                let tw = ((fx1 - fx0) as f32 / sw * size.x * ppp).round().clamp(1.0, 4096.0) as u32;
                let th = ((fy1 - fy0) as f32 / sh * size.y * ppp).round().clamp(1.0, 4096.0) as u32;
                (tw, th)
            });
            let key = (is_full, fx0, fy0, fx1 - fx0, fy1 - fy0, params.clone());
            if d.zkey.as_ref() != Some(&key) || d.zup != up {
                let (w, h) = (fx1 - fx0, fy1 - fy0);
                d.zbuf.resize((w * h * 4) as usize, 0);
                super::proof_view::render_region(&src, &params, fx0, fy0, w, h, &mut d.zbuf);
                let clipped = clip_marked(&d.zbuf, d.clipping && !d.before);
                let marked = shown(&clipped);
                let color = match up {
                    Some((tw, th)) => ColorImage::from_rgba_unmultiplied([tw as usize, th as usize], &smooth_upscale(&marked, w, h, tw, th)),
                    None => ColorImage::from_rgba_unmultiplied([w as usize, h as usize], &marked),
                };
                d.zup = up;
                let opts = TextureOptions::LINEAR;
                match &mut d.ztex {
                    Some(t) => t.set(color, opts),
                    None => d.ztex = Some(ctx.load_texture("develop-zoom", color, opts)),
                }
                d.zkey = Some(key);
            }
            let zr = Rect::from_min_max(
                rect.min + vec2(fx0 as f32 / sw * size.x, fy0 as f32 / sh * size.y),
                rect.min + vec2(fx1 as f32 / sw * size.x, fy1 as f32 / sh * size.y),
            );
            if let Some(t) = &d.ztex {
                p.image(t.id(), zr, UV, Color32::WHITE);
            }
            // Split view: the same region of the original, left of the divider.
            if let (Some(pos), false) = (d.split.pos, d.before) {
                let ai_on = d.params.look.get("nr.ai") > 0.0;
                if ai_on && is_full && d.split.orig_full.is_none() && d.split.orig_full_loading.is_none() {
                    if let Some(r) = rec {
                        d.split.orig_full_loading = Some(spawn_plain(r.path.clone(), 0, ctx.clone()));
                    }
                }
                if let Some(rx) = &d.split.orig_full_loading {
                    if let Ok(res) = rx.try_recv() {
                        d.split.orig_full_loading = None;
                        if let Ok(mut o) = res {
                            o.look = src.look.clone();
                            o.wb_delta = src.wb_delta;
                            d.split.orig_full = Some(Arc::new(o));
                        }
                    }
                }
                let bsrc = match (ai_on, is_full) {
                    (false, _) => Some(src.clone()),
                    (true, true) => d.split.orig_full.clone(),
                    (true, false) => d.split.orig.clone(),
                };
                if let Some(bsrc) = bsrc {
                    let bp = params.original_framing();
                    let (bw, bh) = tseva_develop::output_size(&bsrc, &bp);
                    let (bw, bh) = (bw as f32, bh as f32);
                    let bx0 = (fx0 as f32 / sw * bw).floor().clamp(0.0, bw - 1.0) as u32;
                    let by0 = (fy0 as f32 / sh * bh).floor().clamp(0.0, bh - 1.0) as u32;
                    let bx1 = (fx1 as f32 / sw * bw).ceil().clamp(bx0 as f32 + 1.0, bw) as u32;
                    let by1 = (fy1 as f32 / sh * bh).ceil().clamp(by0 as f32 + 1.0, bh) as u32;
                    let bkey = (Arc::as_ptr(&bsrc) as usize, bx0, by0, bx1 - bx0, by1 - by0, bp.clone());
                    if d.split.zkey.as_ref() != Some(&bkey) || d.split.zup != up {
                        d.split.zup = up;
                        let (w, h) = (bx1 - bx0, by1 - by0);
                        d.split.zbuf.resize((w * h * 4) as usize, 0);
                        tseva_develop::render_region(&bsrc, &bp, bx0, by0, w, h, &mut d.split.zbuf);
                        let color = match up {
                            Some((tw, th)) => ColorImage::from_rgba_unmultiplied([tw as usize, th as usize], &smooth_upscale(&tseva_develop::display::convert_rgba(&d.split.zbuf), w, h, tw, th)),
                            None => ColorImage::from_rgba_unmultiplied([w as usize, h as usize], &tseva_develop::display::convert_rgba(&d.split.zbuf)),
                        };
                        let opts = TextureOptions::LINEAR;
                        match &mut d.split.ztex {
                            Some(t) => t.set(color, opts),
                            None => d.split.ztex = Some(ctx.load_texture("develop-zoom-before", color, opts)),
                        }
                        d.split.zkey = Some(bkey);
                    }
                    if let Some(t) = &d.split.ztex {
                        let at = if d.split.vertical { area.top() + pos * area.height() } else { area.left() + pos * area.width() };
                        paint_before(&p, t.id(), zr, at, d.split.vertical);
                    }
                }
            }
            let label = format!("{:.0}%", self.zoom_scale * 100.0);
            super::pill(&p, area.right_top() + vec2(-60.0, 14.0), false, &label, Color32::from_black_alpha(170));
            if want_full && !is_full {
                super::pill(&p, area.left_bottom() + vec2(14.0, -36.0), false, "Loading full resolution…", Color32::from_black_alpha(170));
            }
        } else {
            let shown = if d.img.is_some() { d.tex.as_ref() } else { self.displays.get(&d.id) };
            if let Some(t) = shown {
                p.image(t.id(), fit_rect, UV, Color32::WHITE);
                if let (Some(pos), Some(bt), true, false) = (d.split.pos, &d.split.tex, d.img.is_some(), d.before) {
                    let at = if d.split.vertical { area.top() + pos * area.height() } else { area.left() + pos * area.width() };
                    paint_before(&p, bt.id(), fit_rect, at, d.split.vertical);
                }
                if d.img.is_some() && resp.hovered() && !mask_on {
                    ctx.set_cursor_icon(egui::CursorIcon::ZoomIn);
                }
            } else if let Some(r) = rec {
                self.loader.want(d.id, Kind::Display, source(r), true);
            }
        }
        tseva_develop::set_mask_overlay(None);
        // The split view's divider: drag it (anywhere along the line) to slide over the photo.
        if let (Some(pos), true, false, false) = (d.split.pos, d.img.is_some(), d.crop, d.before) {
            let shown = if self.zoomed { cur_rect(self.zoomed, self.zoom_scale, self.pan).intersect(area) } else { fit_rect };
            if d.split.vertical {
                // Top / bottom: a level divider, dragged up and down.
                let y = (area.top() + pos * area.height()).clamp(shown.top(), shown.bottom());
                let hit = Rect::from_min_max(pos2(shown.left(), y - 12.0), pos2(shown.right(), y + 12.0));
                let r = ui.interact(hit, ui.make_persistent_id("before-after-divider-v"), Sense::drag());
                if r.hovered() || r.dragged() {
                    ctx.set_cursor_icon(egui::CursorIcon::ResizeVertical);
                }
                if let Some(m) = r.interact_pointer_pos().filter(|_| r.dragged()) {
                    let y = m.y.clamp(shown.top(), shown.bottom());
                    d.split.pos = Some(((y - area.top()) / area.height()).clamp(0.0, 1.0));
                }
                let line = egui::Stroke::new(1.5, Color32::from_white_alpha(230));
                p.line_segment([pos2(shown.left(), y), pos2(shown.right(), y)], egui::Stroke::new(3.5, Color32::from_black_alpha(70)));
                p.line_segment([pos2(shown.left(), y), pos2(shown.right(), y)], line);
                let knob = pos2(shown.center().x, y);
                p.circle_filled(knob, 13.0, Color32::from_black_alpha(150));
                p.circle_stroke(knob, 13.0, line);
                for dir in [-1.0f32, 1.0] {
                    let tip = knob + vec2(0.0, 8.0 * dir);
                    p.add(egui::Shape::convex_polygon(vec![tip, tip + vec2(4.0, -4.0 * dir), tip + vec2(-4.0, -4.0 * dir)], Color32::WHITE, egui::Stroke::NONE));
                }
                if y - shown.top() > 40.0 {
                    super::pill(&p, pos2(shown.left() + 14.0, y - 30.0), false, "Before", Color32::from_black_alpha(170));
                }
                if shown.bottom() - y > 40.0 {
                    super::pill(&p, pos2(shown.left() + 14.0, y + 10.0), false, "After", Color32::from_black_alpha(170));
                }
            } else {
            let x = (area.left() + pos * area.width()).clamp(shown.left(), shown.right());
            let hit = Rect::from_min_max(pos2(x - 12.0, shown.top()), pos2(x + 12.0, shown.bottom()));
            let r = ui.interact(hit, ui.make_persistent_id("before-after-divider"), Sense::drag());
            if r.hovered() || r.dragged() {
                ctx.set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
            }
            if let Some(m) = r.interact_pointer_pos().filter(|_| r.dragged()) {
                let x = m.x.clamp(shown.left(), shown.right());
                d.split.pos = Some(((x - area.left()) / area.width()).clamp(0.0, 1.0));
            }
            let line = egui::Stroke::new(1.5, Color32::from_white_alpha(230));
            p.line_segment([pos2(x, shown.top()), pos2(x, shown.bottom())], egui::Stroke::new(3.5, Color32::from_black_alpha(70)));
            p.line_segment([pos2(x, shown.top()), pos2(x, shown.bottom())], line);
            let knob = pos2(x, shown.center().y);
            p.circle_filled(knob, 13.0, Color32::from_black_alpha(150));
            p.circle_stroke(knob, 13.0, line);
            for dir in [-1.0f32, 1.0] {
                let tip = knob + vec2(8.0 * dir, 0.0);
                p.add(egui::Shape::convex_polygon(vec![tip, tip + vec2(-4.0 * dir, -4.0), tip + vec2(-4.0 * dir, 4.0)], Color32::WHITE, egui::Stroke::NONE));
            }
            let y = shown.bottom() - 30.0;
            if x - shown.left() > 70.0 {
                super::pill(&p, pos2(x - 10.0, y), true, "Before", Color32::from_black_alpha(170));
            }
            if shown.right() - x > 70.0 {
                super::pill(&p, pos2(x + 10.0, y), false, "After", Color32::from_black_alpha(170));
            }
            }
        }
        // Mask handles, brush and drawing, over the photo.
        let shown_rect = cur_rect(self.zoomed, self.zoom_scale, self.pan);
        super::masks::mask_view(ui, d, &resp, shown_rect);
        super::retouch::spots_view(ui, d, &resp, shown_rect);
        super::lens_blur::view(ui, d, &resp, shown_rect);
        // Right-click: the Edit menu.
        let state = super::view_menus::EditState {
            before: d.before,
            split: d.split.pos.map(|_| d.split.vertical),
            clipping: d.clipping,
            info: self.show_info,
            bw: d.params.bw >= 0.5,
            tab: d.tab,
            has_previous: self.last_edit.as_ref().is_some_and(|(id, _)| *id != d.id),
        };
        resp.context_menu(|ui| self.menu_actions.extend(super::view_menus::edit_menu(ui, &state)));
        if self.test_click > 0 {
            super::view_menus::test_show(ui.ctx(), area.min + vec2(450.0, 120.0), |ui| drop(super::view_menus::edit_menu(ui, &state)));
        }
        if d.dirty {
            ctx.request_repaint();
        }
        // Photo info, top left (I hides it).
        if self.show_info {
            if let Some(r) = rec {
                // On a soft dark card, so it reads over any photo and over the light theme.
                let lens = if r.lens.trim().is_empty() { String::new() } else { format!(" ({})", r.lens.trim()) };
                let lines = [
                    (r.file_name.clone(), 17.0),
                    (format!("{} at f/{:.1}, ISO {}", fmt_shutter(r.shutter), r.aperture, r.iso), 12.5),
                    (format!("{:.0} mm{lens}", r.focal_len), 12.5),
                ];
                let galleys: Vec<_> = lines.into_iter().map(|(t, size)| p.layout_no_wrap(t, FontId::proportional(size), Color32::from_white_alpha(240))).collect();
                let w = galleys.iter().map(|g| g.size().x).fold(0.0, f32::max);
                let h: f32 = galleys.iter().map(|g| g.size().y + 2.0).sum();
                let at = egui::pos2(area.left() + 12.0, area.top() + 12.0);
                p.rect_filled(Rect::from_min_size(at, vec2(w + 20.0, h + 14.0)), 8.0, Color32::from_black_alpha(130));
                let mut y = at.y + 7.0;
                for g in galleys {
                    let gh = g.size().y;
                    p.galley(egui::pos2(at.x + 10.0, y), g, Color32::WHITE);
                    y += gh + 2.0;
                }
            }
        }
        let label = if let Some(e) = &d.error {
            Some(format!("Can't develop this file: {e}"))
        } else if d.loading.is_some() {
            Some("Loading RAW…".to_string())
        } else if d.before {
            Some("Before".to_string())
        } else if ai_busy {
            Some("Finding it in the photo…".to_string())
        } else if depth_busy {
            Some("Making the depth map…".to_string())
        } else if fill_busy {
            Some("Generative fill…".to_string())
        } else {
            None
        };
        if let Some(l) = label {
            super::pill(&p, area.left_bottom() + vec2(14.0, -36.0), false, &l, Color32::from_black_alpha(170));
        }
    }

    /// The right-hand panel: histogram, then the editing sections.
    pub(super) fn develop_panel(&mut self, ui: &mut egui::Ui) {
        use crate::widgets::{self as w, Track};
        let exif = self.selected_pos().and_then(|p| self.record_at(p)).map(|r| {
            format!("ISO {}     {:.0} mm     f/{:.1}     {}", r.iso, r.focal_len, r.aperture, fmt_shutter(r.shutter))
        });
        let previous = self.last_edit.clone().filter(|(id, _)| Some(*id) != self.dev.as_ref().map(|d| d.id)).map(|(_, p)| p);
        // ISO and sensor size, for Auto noise reduction.
        let (iso, crop_factor) = self.selected_pos().and_then(|p| self.record_at(p)).map_or((100.0, 1.0), |r| (r.iso, r.crop_factor()));
        let lens_name = self.selected_pos().and_then(|p| self.record_at(p)).map(|r| r.lens.trim().to_string()).unwrap_or_default();
        let lens_def = self.lens_defaults.get(&lens_name).copied();
        // Set in the Lens Corrections section: Some(Some(v)) saves, Some(None) removes.
        let mut lens_save: Option<Option<super::lens_defaults::LensValues>> = None;
        let Some(d) = &mut self.dev else { return };
        let ready = d.img.is_some();
        let before = d.params.clone();

        ui.add_space(8.0);
        // Click the histogram for the vectorscope and back.
        let scope_id = egui::Id::unique("show_vectorscope");
        let scope = ui.data_mut(|m| *m.get_persisted_mut_or(scope_id, false));
        match &d.hist {
            _ if !scope && super::proof_view::hdr_histogram(ui, &d.params) => {}
            Some(h) => {
                let r = if scope { h.show_scope(ui, 120.0) } else { h.show(ui, 96.0) };
                if r.on_hover_text(if scope { "Vectorscope. Click for the histogram" } else { "Click for the vectorscope" }).clicked() {
                    ui.data_mut(|m| m.insert_persisted(scope_id, !scope));
                }
            }
            None => {
                ui.allocate_exact_size(vec2(ui.available_width(), 96.0), Sense::hover());
            }
        }
        // Under the histogram: the colour under the mouse, else the shooting info.
        match (d.hover_rgb, exif) {
            (Some(c), _) => {
                let pc = |v: u8| v as f32 / 2.55;
                ui.vertical_centered(|ui| w::dim_text(ui, format!("R {:.1}    G {:.1}    B {:.1}  %", pc(c[0]), pc(c[1]), pc(c[2]))));
            }
            (None, Some(e)) => {
                ui.vertical_centered(|ui| w::dim_text(ui, e));
            }
            _ => {}
        }
        ui.add_space(4.0);
        let proof_copy = super::proof_view::panel(ui, d);
        ui.add_space(8.0);
        // Tabs in Lightroom's tool order; the numbers stay (0 Edit, 1 Crop, 2 Masks, 3 History, 4 Remove).
        const ORDER: [usize; 5] = [0, 1, 4, 2, 3];
        let mut shown = ORDER.iter().position(|t| *t == d.tab).unwrap_or(0);
        if w::tabs(ui, &mut shown, &["Edit", "Crop", "Remove", "Masks", "History"]) {
            d.tab = ORDER[shown];
            d.picking = false;
            d.mask.picking_color = false;
        }
        ui.add_space(10.0);
        let tab = d.tab;
        if tab == 0 {
        ui.add_enabled_ui(ready, |ui| {
            ui.spacing_mut().button_padding = vec2(2.0, 4.0);
            ui.spacing_mut().item_spacing.x = 5.0;
            ui.columns(4, |c| {
                let full = |ui: &mut egui::Ui, b: egui::Button<'_>| ui.add_sized([ui.available_width(), 26.0], b.wrap_mode(egui::TextWrapMode::Extend));
                if full(&mut c[0], egui::Button::new("Auto")).on_hover_text("Balance exposure and tone (keeps the camera's white balance)").clicked() {
                    if let Some(img) = &d.img {
                        d.params = tseva_develop::auto_tone(img, &d.params);
                        tseva_develop::auto_noise(&mut d.params.look, iso, crop_factor);
                    }
                }
                let bw = d.params.bw >= 0.5;
                if full(&mut c[1], egui::Button::new("B&W").selected(bw)).on_hover_text("Black & white (V)").clicked() {
                    d.params.bw = if bw { 0.0 } else { 1.0 };
                }
                if full(&mut c[2], egui::Button::new("Previous"))
                    .on_hover_text("Apply the settings of the photo you edited before this one")
                    .on_disabled_hover_text("Edit another photo first")
                    .clicked()
                {
                    if let Some(p) = previous {
                        d.params = p;
                    }
                }
                if full(&mut c[3], egui::Button::new("Reset")).on_hover_text("Back to the camera's look").clicked() {
                    d.params = Params::default();
                    if let Some(v) = lens_def {
                        super::lens_defaults::apply(&mut d.params, v);
                    }
                }
            });
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                w::dim_text(ui, "Profile");
                let mut prof = d.params.profile.round().clamp(0.0, 3.0) as usize;
                let from_camera = d.img.as_ref().is_some_and(|i| i.look.from_camera);
                egui::ComboBox::from_id_salt("profile").width(ui.available_width() - 4.0).selected_text(tseva_develop::PROFILES[prof]).show_ui(ui, |ui| {
                    for (i, name) in tseva_develop::PROFILES.iter().enumerate() {
                        let tip = match i {
                            0 if from_camera => "The camera's own look, as in the Library",
                            0 => "No camera preview in this file: same as Standard",
                            1 => "TSEVA's neutral look",
                            2 => "Camera look with more contrast and colour",
                            _ => "Camera look, low contrast: a starting point for heavy edits",
                        };
                        ui.selectable_value(&mut prof, i, *name).on_hover_text(tip);
                    }
                });
                d.params.profile = prof as f32;
            });
        });
        }
        if tab == 0 {
            ui.add_space(4.0);
            // A chosen preset is its own undo step: nothing more to do this frame.
            if ui.add_enabled_ui(ready, |ui| self.presets_menu(ui)).inner {
                return;
            }
            if let Some(d) = &mut self.dev {
                if !d.params.lut.is_empty() {
                    ui.add_enabled_ui(ready, |ui| lut_row(ui, &mut d.params));
                }
            }
            ui.add_space(6.0);
        }

        let (mut aspect_choice, mut turn, mode_changed, mut no_lines) = (None, 0, false, false);
        if tab == 3 {
            egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| self.history_panel(ui));
            return;
        }
        let Some(d) = &mut self.dev else { return };
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            ui.add_enabled_ui(ready, |ui| {
                if tab == 2 {
                    super::masks::masks_panel(ui, d, &mut self.mask_lib);
                    return;
                }
                if tab == 4 {
                    super::retouch::spots_panel(ui, d);
                    return;
                }

                let p = &mut d.params;
                let img = d.img.clone();
                // Crop tab: crop, straighten, turns, Transform.
                let (straighten, aspect_now) = (&mut d.straighten, d.crop_aspect);
                if tab == 1 {
                if w::section(ui, "Crop & Straighten", |_| {}) {
                    // The crop's orientation now: ratios follow it.
                    let landscape = img.as_ref().map_or(true, |im| {
                        let (w, h) = tseva_develop::output_size(im, p);
                        w >= h
                    });
                    let custom_id = egui::Id::unique("crop_custom");
                    let (mut cw, mut chh): (f32, f32) = ui.data(|m| m.get_temp(custom_id)).unwrap_or((3.0, 2.0));
                    ui.horizontal(|ui| {
                        w::dim_text(ui, "Aspect");
                        let swap_w = 34.0;
                        egui::ComboBox::from_id_salt("crop_aspect")
                            .width(ui.available_width() - swap_w - 8.0)
                            .height(520.0)
                            .selected_text(super::crop::aspect_name(aspect_now))
                            .show_ui(ui, |ui| {
                                if ui.selectable_label(aspect_now < 0.0, "Free").clicked() {
                                    aspect_choice = Some(-1.0);
                                }
                                if ui.selectable_label(aspect_now == 0.0, "Original").clicked() {
                                    aspect_choice = Some(0.0);
                                }
                                ui.separator();
                                for (name, s, l) in super::crop::RATIOS {
                                    let v = if landscape { l / s } else { s / l };
                                    let on = aspect_now > 0.0 && ((aspect_now - v).abs() < 1e-3 || (aspect_now - 1.0 / v).abs() < 1e-3);
                                    if ui.selectable_label(on, name).clicked() {
                                        aspect_choice = Some(v);
                                    }
                                }
                            });
                        let can_swap = aspect_now > 0.0 && (aspect_now - 1.0).abs() > 1e-3;
                        if ui
                            .add_enabled(can_swap, egui::Button::new("⇄").min_size(vec2(swap_w, 22.0)))
                            .on_hover_text("Swap portrait / landscape (X)")
                            .clicked()
                        {
                            aspect_choice = Some(1.0 / aspect_now);
                        }
                    });
                    // Any ratio you type, e.g. 7 × 3.
                    ui.horizontal(|ui| {
                        w::dim_text(ui, "Custom");
                        ui.add(egui::DragValue::new(&mut cw).range(0.1..=100.0).speed(0.05).max_decimals(2));
                        ui.label("×");
                        ui.add(egui::DragValue::new(&mut chh).range(0.1..=100.0).speed(0.05).max_decimals(2));
                        if ui.button("Set").on_hover_text("Width × height").clicked() {
                            aspect_choice = Some(cw / chh);
                        }
                    });
                    ui.data_mut(|m| m.insert_temp(custom_id, (cw, chh)));
                    ui.add_space(2.0);
                    w::slider(ui, "Angle", &mut p.angle, -45.0..=45.0, 0.0, 1, Track::Plain);
                    ui.horizontal(|ui| {
                        if ui.add(egui::Button::new("Straighten").selected(*straighten)).on_hover_text("Draw a line along the horizon or a wall").clicked() {
                            *straighten = !*straighten;
                        }
                        if ui.button("Auto").on_hover_text("Level the horizon or walls automatically").clicked() {
                            match img.as_ref().and_then(|im| tseva_develop::auto_straighten(im, p)) {
                                Some(a) => p.angle = a,
                                None => no_lines = true,
                            }
                        }
                    });
                    ui.horizontal(|ui| {
                        if ui.button("Rotate Left").on_hover_text("Ctrl+[").clicked() {
                            turn = -1;
                        }
                        if ui.button("Rotate Right").on_hover_text("Ctrl+]").clicked() {
                            turn = 1;
                        }
                    });
                    ui.horizontal(|ui| {
                        let mut flip = p.flip_h >= 0.5;
                        if ui.checkbox(&mut flip, "Flip").changed() {
                            p.flip_h = f32::from(u8::from(flip));
                        }
                        let mut constrain = p.no_constrain < 0.5;
                        if ui.checkbox(&mut constrain, "Constrain to image").on_hover_text("Shrink the crop so no empty corners show").changed() {
                            p.no_constrain = if constrain { 0.0 } else { 1.0 };
                        }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.small_button("Reset").clicked() {
                                (p.crop_l, p.crop_t, p.crop_r, p.crop_b, p.angle) = (0.0, 0.0, 0.0, 0.0, 0.0);
                            }
                        });
                    });
                }
                if w::section_with(ui, "Transform", false, |ui| {
                    if ui.small_button("Reset").clicked() {
                        (p.tr_vertical, p.tr_horizontal, p.tr_aspect, p.tr_scale, p.tr_x, p.tr_y) = (0.0, 0.0, 0.0, 0.0, 0.0, 0.0);
                    }
                }) {
                    // Upright: straighten lines automatically.
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;
                        let modes = [
                            ("Auto", tseva_develop::Upright::Auto, "Level the photo and fix converging lines, kept natural"),
                            ("Level", tseva_develop::Upright::Level, "Level the horizon only"),
                            ("Vertical", tseva_develop::Upright::Vertical, "Level and make vertical lines plumb (buildings)"),
                            ("Full", tseva_develop::Upright::Full, "Level, plumb verticals and square horizontals"),
                        ];
                        for (name, mode, tip) in modes {
                            if ui.button(name).on_hover_text(tip).clicked() {
                                match img.as_ref().and_then(|im| tseva_develop::upright(im, p, mode)) {
                                    Some((a, v, h)) => (p.angle, p.tr_vertical, p.tr_horizontal) = (a, v, h),
                                    None => no_lines = true,
                                }
                            }
                        }
                        if ui.button("Off").on_hover_text("Undo Upright").clicked() {
                            (p.angle, p.tr_vertical, p.tr_horizontal) = (0.0, 0.0, 0.0);
                        }
                    });
                    w::slider(ui, "Vertical", &mut p.tr_vertical, -100.0..=100.0, 0.0, 0, Track::Plain).on_hover_text("Fix buildings that lean back: drag left");
                    w::slider(ui, "Horizontal", &mut p.tr_horizontal, -100.0..=100.0, 0.0, 0, Track::Plain);
                    w::slider(ui, "Aspect", &mut p.tr_aspect, -100.0..=100.0, 0.0, 0, Track::Plain);
                    w::slider(ui, "Scale", &mut p.tr_scale, -50.0..=100.0, 0.0, 0, Track::Plain);
                    w::slider(ui, "Offset X", &mut p.tr_x, -100.0..=100.0, 0.0, 0, Track::Plain);
                    w::slider(ui, "Offset Y", &mut p.tr_y, -100.0..=100.0, 0.0, 0, Track::Plain);
                }
                ui.add_space(12.0);
                return;
                }
                let picking = &mut d.picking;
                let fringe_pick = &mut d.fringe_pick;
                let point_pick = &mut d.point_pick;
                if w::section(ui, "White Balance", |ui| {
                    if w::icon_button(ui, w::Icon::Eyedropper, "Click something white or grey in the photo (W)", *picking, None).clicked() {
                        *picking = !*picking;
                    }
                }) {
                    let presets: [(&str, Option<f32>, f32); 7] = [
                        ("Daylight", Some(5500.0), 0.0),
                        ("Cloudy", Some(6500.0), 0.0),
                        ("Shade", Some(7500.0), 0.0),
                        ("Tungsten", Some(2850.0), 0.0),
                        ("Fluorescent", Some(3800.0), 10.0),
                        ("Flash", Some(5500.0), 0.0),
                        ("Auto", None, 0.0),
                    ];
                    let current = if p.temp == 0.0 && p.tint == 0.0 { "As Shot" } else { "Custom" };
                    ui.horizontal(|ui| {
                        w::dim_text(ui, "WB");
                        egui::ComboBox::from_id_salt("wb_preset").width(ui.available_width() - 4.0).selected_text(current).show_ui(ui, |ui| {
                            if ui.selectable_label(current == "As Shot", "As Shot").clicked() {
                                (p.temp, p.tint) = (0.0, 0.0);
                            }
                            for (name, k, tint) in presets {
                                if ui.selectable_label(false, name).clicked() {
                                    if let Some(img) = &img {
                                        match k {
                                            Some(k) => {
                                                if let Some(t) = tseva_develop::temp_for_kelvin(img, k) {
                                                    (p.temp, p.tint) = (t, tint);
                                                }
                                            }
                                            None => (p.temp, p.tint) = tseva_develop::auto_wb(img),
                                        }
                                    }
                                }
                            }
                        });
                    });
                    ui.add_space(2.0);
                    // Temperature in Kelvin when the file says how it was shot (slider even in mireds,
                    // like Lightroom), else relative.
                    match img.as_ref().and_then(|i| tseva_develop::kelvin(i, 0.0).map(|k0| (i, k0))) {
                        Some((im, k0)) => {
                            const M_LO: f32 = 1e6 / 2000.0;
                            const M_HI: f32 = 1e6 / 25000.0;
                            let to_u = |k: f32| (M_LO - 1e6 / k) / (M_LO - M_HI);
                            let to_k = |u: f32| 1e6 / (M_LO - u * (M_LO - M_HI));
                            let k_now = tseva_develop::kelvin(im, p.temp).unwrap_or(k0);
                            let (mut u, u0) = (to_u(k_now), to_u(k0));
                            let old = u;
                            let kfmt = |u: f32| format!("{:.0}", (to_k(u) / 50.0).round() * 50.0);
                            w::slider_fmt(ui, "Temperature", &mut u, 0.0..=1.0, u0, 0.0005, Track::Gradient(w::TEMP_TRACK), &kfmt, &kfmt);
                            if u != old {
                                p.temp = if (u - u0).abs() < 1e-6 { 0.0 } else { tseva_develop::temp_for_kelvin(im, to_k(u)).unwrap_or(p.temp) };
                            }
                        }
                        None => {
                            w::slider(ui, "Temperature", &mut p.temp, -200.0..=200.0, 0.0, 0, Track::Gradient(w::TEMP_TRACK));
                        }
                    }
                    w::slider(ui, "Tint", &mut p.tint, -100.0..=100.0, 0.0, 0, Track::Gradient(w::TINT_TRACK));
                }
                if w::section(ui, "Tone", |ui| {
                    if ui.small_button("Auto").clicked() {
                        if let Some(img) = &img {
                            *p = tseva_develop::auto_tone(img, p);
                        }
                    }
                }) {
                    w::slider(ui, "Exposure", &mut p.exposure, -5.0..=5.0, 0.0, 2, Track::Plain);
                    w::slider(ui, "Contrast", &mut p.contrast, -100.0..=100.0, 0.0, 0, Track::Plain);
                    ui.add_space(4.0);
                    w::slider(ui, "Highlights", &mut p.highlights, -100.0..=100.0, 0.0, 0, Track::Plain);
                    w::slider(ui, "Shadows", &mut p.shadows, -100.0..=100.0, 0.0, 0, Track::Plain);
                    w::slider(ui, "Whites", &mut p.whites, -100.0..=100.0, 0.0, 0, Track::Plain);
                    w::slider(ui, "Blacks", &mut p.blacks, -100.0..=100.0, 0.0, 0, Track::Plain);
                }
                if w::section(ui, "Presence", |_| {}) {
                    w::slider(ui, "Texture", &mut p.texture, -100.0..=100.0, 0.0, 0, Track::Plain);
                    w::slider(ui, "Clarity", &mut p.clarity, -100.0..=100.0, 0.0, 0, Track::Plain);
                    w::slider(ui, "Dehaze", &mut p.dehaze, -100.0..=100.0, 0.0, 0, Track::Plain);
                    ui.add_space(4.0);
                    w::slider(ui, "Vibrance", &mut p.vibrance, -100.0..=100.0, 0.0, 0, Track::Gradient(w::SAT_TRACK));
                    w::slider(ui, "Saturation", &mut p.saturation, -100.0..=100.0, 0.0, 0, Track::Gradient(w::SAT_TRACK));
                }
                if w::section(ui, "Tone Curve", |ui| {
                    if ui.small_button("Reset").clicked() {
                        p.look.reset("pc.");
                        p.curve = Default::default();
                        p.curve_r = Default::default();
                        p.curve_g = Default::default();
                        p.curve_b = Default::default();
                    }
                }) {
                    w::segmented(ui, &mut d.curve_channel, &["Region", "Point", "Red", "Green", "Blue"]);
                    ui.add_space(6.0);
                    if d.curve_channel == 0 {
                        // Parametric: four regions of the tone range, and where they meet.
                        let l = &mut p.look;
                        look_slider(ui, "Highlights", l, "pc.highlights", -100.0..=100.0, true, Track::Plain);
                        look_slider(ui, "Lights", l, "pc.lights", -100.0..=100.0, true, Track::Plain);
                        look_slider(ui, "Darks", l, "pc.darks", -100.0..=100.0, true, Track::Plain);
                        look_slider(ui, "Shadows", l, "pc.shadows", -100.0..=100.0, true, Track::Plain);
                        ui.add_space(4.0);
                        w::dim_text(ui, "Where the regions meet");
                        look_slider(ui, "Shadows | Darks", l, "pc.split1", 5.0..=45.0, false, Track::Plain);
                        look_slider(ui, "Darks | Lights", l, "pc.split2", 30.0..=70.0, false, Track::Plain);
                        look_slider(ui, "Lights | Highlights", l, "pc.split3", 55.0..=95.0, false, Track::Plain);
                    } else {
                        let (curve, col) = match d.curve_channel {
                            2 => (&mut p.curve_r, Color32::from_rgb(255, 90, 80)),
                            3 => (&mut p.curve_g, Color32::from_rgb(70, 210, 100)),
                            4 => (&mut p.curve_b, Color32::from_rgb(60, 150, 255)),
                            _ => (&mut p.curve, theme::text()),
                        };
                        w::curve_editor(ui, curve, col, d.hist.as_ref());
                        w::dim_text(ui, "Click to add a point, drag to move, double-click to remove.");
                    }
                }
                let bw = p.bw >= 0.5;
                if bw && w::section(ui, "B&W Mix", |ui| {
                    if ui.small_button("Reset").clicked() {
                        p.look.reset("bw.");
                    }
                }) {
                    // How bright each colour turns out in black & white.
                    for (b, name) in tseva_develop::HSL_BANDS.iter().enumerate() {
                        let cols = band_track(b, 2);
                        look_slider(ui, name, &mut p.look, &format!("bw.{}", name.to_ascii_lowercase()), -100.0..=100.0, true, Track::Gradient(&cols));
                    }
                }
                if !bw && w::section(ui, "Color Mixer", |ui| {
                    if ui.small_button("Reset").clicked() {
                        p.hsl = [[0.0; 3]; 8];
                        p.look.reset("pt.");
                    }
                }) {
                    w::segmented(ui, &mut d.mixer_mode, &["Hue", "Saturation", "Luminance"]);
                    ui.add_space(6.0);
                    let k = d.mixer_mode;
                    for (b, name) in tseva_develop::HSL_BANDS.iter().enumerate() {
                        let cols = band_track(b, k);
                        w::slider(ui, name, &mut p.hsl[b][k], -100.0..=100.0, 0.0, 0, Track::Gradient(&cols));
                    }
                    ui.add_space(8.0);
                    point_color_ui(ui, &mut p.look, point_pick);
                }
                if w::section(ui, "Color Grading", |ui| {
                    if ui.small_button("Reset").clicked() {
                        p.look.reset("cg.");
                    }
                }) {
                    let zid = egui::Id::unique("grade_zone");
                    let mut zone: usize = ui.data(|m| m.get_temp(zid)).unwrap_or(0);
                    if w::segmented(ui, &mut zone, &["Shadows", "Midtones", "Highlights", "Global"]) {
                        ui.data_mut(|m| m.insert_temp(zid, zone));
                    }
                    ui.add_space(8.0);
                    let key = ["sh", "mid", "hi", "all"][zone];
                    let (hk, sk, lk) = (format!("cg.{key}.hue"), format!("cg.{key}.sat"), format!("cg.{key}.lum"));
                    let l = &mut p.look;
                    let (mut h, mut s) = (l.get(&hk), l.get(&sk));
                    ui.vertical_centered(|ui| color_wheel(ui, &mut h, &mut s, 150.0));
                    look_slider(ui, "Hue", l, &hk, 0.0..=359.0, false, Track::Gradient(HUE_TRACK));
                    look_slider(ui, "Saturation", l, &sk, 0.0..=100.0, false, crate::widgets::Track::Plain);
                    if h != l.get(&hk) || s != l.get(&sk) {
                        (*l.get_mut(&hk).unwrap(), *l.get_mut(&sk).unwrap()) = (h.round(), s.round());
                    }
                    look_slider(ui, "Luminance", l, &lk, -100.0..=100.0, true, Track::Plain);
                    ui.add_space(4.0);
                    look_slider(ui, "Blending", l, "cg.blend", 0.0..=100.0, false, Track::Plain).on_hover_text("How much the shadow, midtone and highlight colours overlap");
                    look_slider(ui, "Balance", l, "cg.balance", -100.0..=100.0, true, Track::Plain).on_hover_text("Right: more of the photo counts as shadows");
                }
                if w::section_with(ui, "Detail", false, |ui| {
                    if ui.small_button("Reset").clicked() {
                        p.look.reset("sharp.");
                        p.look.reset("nr.");
                    }
                }) {
                    let l = &mut p.look;
                    w::dim_text(ui, "Sharpening");
                    look_slider(ui, "Amount", l, "sharp.amount", 0.0..=150.0, false, Track::Plain);
                    look_slider_dec(ui, "Radius", l, "sharp.radius", 0.5..=3.0, 1);
                    look_slider(ui, "Detail", l, "sharp.detail", 0.0..=100.0, false, Track::Plain).on_hover_text("Low: fewer halos. High: crisper fine detail");
                    look_slider(ui, "Masking", l, "sharp.masking", 0.0..=100.0, false, Track::Plain).on_hover_text("Sharpen edges only, leave smooth areas like skin and sky alone");
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        w::dim_text(ui, "Noise Reduction");
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.small_button("Auto").on_hover_text(format!("Set for ISO {iso:.0} on this camera")).clicked() {
                                tseva_develop::auto_noise(l, iso, crop_factor);
                            }
                        });
                    });
                    look_slider(ui, "Luminance", l, "nr.lum", 0.0..=100.0, false, crate::widgets::Track::Plain);
                    look_slider(ui, "Detail", l, "nr.lum_detail", 0.0..=100.0, false, crate::widgets::Track::Plain);
                    look_slider(ui, "Color", l, "nr.color", 0.0..=100.0, false, Track::Plain).on_hover_text("Removes coloured speckles at high ISO");
                    look_slider(ui, "Color Detail", l, "nr.color_detail", 0.0..=100.0, false, crate::widgets::Track::Plain);
                    ui.add_space(4.0);
                    ai_denoise_panel(ui, &mut d.ai, l);
                }
                super::lens_blur::section(ui, p, &mut d.lb, img.as_deref());
                if w::section_with(ui, "Effects", false, |ui| {
                    if ui.small_button("Reset").clicked() {
                        p.look.reset("vig.");
                        p.look.reset("grain.");
                    }
                }) {
                    let l = &mut p.look;
                    w::dim_text(ui, "Vignette (after crop)");
                    look_slider(ui, "Amount", l, "vig.amount", -100.0..=100.0, true, Track::Plain);
                    look_slider(ui, "Midpoint", l, "vig.mid", 0.0..=100.0, false, crate::widgets::Track::Plain);
                    look_slider(ui, "Roundness", l, "vig.round", -100.0..=100.0, true, Track::Plain);
                    look_slider(ui, "Feather", l, "vig.feather", 0.0..=100.0, false, crate::widgets::Track::Plain);
                    look_slider(ui, "Highlights", l, "vig.highlights", 0.0..=100.0, false, Track::Plain).on_hover_text("Keeps bright lights in the corners bright");
                    ui.add_space(4.0);
                    w::dim_text(ui, "Grain");
                    look_slider(ui, "Amount", l, "grain.amount", 0.0..=100.0, false, crate::widgets::Track::Plain);
                    look_slider(ui, "Size", l, "grain.size", 0.0..=100.0, false, crate::widgets::Track::Plain);
                    look_slider(ui, "Roughness", l, "grain.rough", 0.0..=100.0, false, crate::widgets::Track::Plain);
                }
                if w::section_with(ui, "Calibration", false, |ui| {
                    if ui.small_button("Reset").clicked() {
                        p.look.reset("cal.");
                    }
                }) {
                    let l = &mut p.look;
                    look_slider(ui, "Shadows Tint", l, "cal.shadow_tint", -100.0..=100.0, true, Track::Gradient(w::TINT_TRACK));
                    for (name, key, cols) in [
                        ("Red Primary", "red", [Color32::from_rgb(220, 60, 150), Color32::from_rgb(230, 60, 50), Color32::from_rgb(230, 160, 40)]),
                        ("Green Primary", "green", [Color32::from_rgb(200, 200, 50), Color32::from_rgb(60, 190, 80), Color32::from_rgb(50, 190, 190)]),
                        ("Blue Primary", "blue", [Color32::from_rgb(50, 190, 210), Color32::from_rgb(60, 90, 230), Color32::from_rgb(170, 70, 220)]),
                    ] {
                        ui.add_space(4.0);
                        w::dim_text(ui, name);
                        look_slider(ui, "Hue", l, &format!("cal.{key}.hue"), -100.0..=100.0, true, Track::Gradient(&cols));
                        look_slider(ui, "Saturation", l, &format!("cal.{key}.sat"), -100.0..=100.0, true, Track::Gradient(w::SAT_TRACK));
                    }
                }
                if w::section_with(ui, "Lens Corrections", false, |ui| {
                    if ui.small_button("Reset").clicked() {
                        (p.lens_distortion, p.lens_vignette, p.lens_vig_mid, p.ca_red, p.ca_blue, p.lens_profile) = (0.0, 0.0, 0.0, 0.0, 0.0, 0.0);
                        p.look.reset("fringe.");
                    }
                }) {
                    let has_profile = img.as_ref().is_some_and(|im| im.lens.is_some());
                    let mut on = p.lens_profile >= 0.5;
                    let tip = if has_profile { "Use the lens's own distortion, vignetting and colour fringe corrections, stored in the RAW file by the camera" } else { "This photo's RAW file has no lens profile (Sony ARW files carry one)" };
                    if ui.add_enabled(has_profile || on, egui::Checkbox::new(&mut on, "Enable Profile Corrections")).on_hover_text(tip).on_disabled_hover_text(tip).changed() {
                        p.lens_profile = f32::from(u8::from(on));
                    }
                    ui.add_space(4.0);
                    w::slider(ui, "Distortion", &mut p.lens_distortion, -100.0..=100.0, 0.0, 0, Track::Plain).on_hover_text("Right fixes barrel (bulging) distortion, left fixes pincushion");
                    w::slider(ui, "Vignetting", &mut p.lens_vignette, -100.0..=100.0, 0.0, 0, Track::Plain).on_hover_text("Right brightens dark lens corners");
                    w::slider(ui, "Midpoint", &mut p.lens_vig_mid, -100.0..=100.0, 0.0, 0, Track::Plain);
                    ui.add_space(4.0);
                    w::dim_text(ui, "Colour fringes");
                    w::slider(ui, "Red / Cyan", &mut p.ca_red, -100.0..=100.0, 0.0, 0, Track::Gradient(&[Color32::from_rgb(60, 200, 210), Color32::from_rgb(220, 70, 60)]));
                    w::slider(ui, "Blue / Yellow", &mut p.ca_blue, -100.0..=100.0, 0.0, 0, Track::Gradient(&[Color32::from_rgb(220, 200, 60), Color32::from_rgb(60, 100, 230)]));
                    // Saved per lens: new photos from this lens start with these values.
                    if !lens_name.is_empty() {
                        ui.add_space(4.0);
                        let now = super::lens_defaults::of(p);
                        let same = lens_def == Some(now);
                        ui.horizontal(|ui| {
                            let tip = format!("New photos taken with {lens_name} start with these Distortion, Vignetting and fringe values (Reset uses them too)");
                            if ui.add_enabled(!same, egui::Button::new("Save as Lens Default").small()).on_hover_text(&tip).clicked() {
                                lens_save = Some(Some(now));
                            }
                            if lens_def.is_some() && ui.small_button("Remove Default").on_hover_text(format!("New photos from {lens_name} start uncorrected again")).clicked() {
                                lens_save = Some(None);
                            }
                        });
                        if same {
                            w::dim_text(ui, "These are this lens's defaults");
                        }
                    }
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        w::dim_text(ui, "Defringe");
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if w::icon_button(ui, w::Icon::Eyedropper, "Click a purple or green fringe in the photo (zoom in first)", *fringe_pick, None).clicked() {
                                *fringe_pick = !*fringe_pick;
                            }
                        });
                    });
                    if *fringe_pick {
                        w::dim_text(ui, "Click a coloured fringe along an edge. Esc cancels.");
                    }
                    let l = &mut p.look;
                    let hue_track = |from: f32, to: f32| -> Vec<Color32> { (0..=6).map(|i| { let c = hue_rgb(from + (to - from) * i as f32 / 6.0); Color32::from_rgb((c[0] * 255.0) as u8, (c[1] * 255.0) as u8, (c[2] * 255.0) as u8) }).collect() };
                    let purple = hue_track(tseva_develop::purple_hue(0.0), tseva_develop::purple_hue(100.0));
                    let green = hue_track(tseva_develop::green_hue(0.0), tseva_develop::green_hue(100.0));
                    look_slider(ui, "Purple Amount", l, "fringe.purple", 0.0..=20.0, false, Track::Plain);
                    look_slider(ui, "Purple Hue From", l, "fringe.purple_lo", 0.0..=100.0, false, Track::Gradient(&purple));
                    look_slider(ui, "Purple Hue To", l, "fringe.purple_hi", 0.0..=100.0, false, Track::Gradient(&purple));
                    look_slider(ui, "Green Amount", l, "fringe.green", 0.0..=20.0, false, Track::Plain);
                    look_slider(ui, "Green Hue From", l, "fringe.green_lo", 0.0..=100.0, false, Track::Gradient(&green));
                    look_slider(ui, "Green Hue To", l, "fringe.green_hi", 0.0..=100.0, false, Track::Gradient(&green));
                    // Keep each range at least 10 wide and in order.
                    for k in ["purple", "green"] {
                        let lo = l.get(&format!("fringe.{k}_lo"));
                        let hi = l.get(&format!("fringe.{k}_hi"));
                        if hi < lo + 10.0 {
                            if let Some(v) = l.get_mut(&format!("fringe.{k}_hi")) {
                                *v = (lo + 10.0).min(100.0);
                            }
                            if let Some(v) = l.get_mut(&format!("fringe.{k}_lo")) {
                                *v = v.min(90.0);
                            }
                        }
                    }
                }
                ui.add_space(8.0);
                w::dim_text(ui, "Double-click a slider to reset it.");
                ui.add_space(12.0);
            });
        });

        // One undo step per drag (or per click/button), saved when the mouse is released.
        if d.params != before {
            d.dirty = true;
            d.before = false;
            if d.drag_start.is_none() {
                d.drag_start = Some(before);
            }
        }
        if mode_changed {
            d.dirty = true;
        }
        let released = !ui.input(|i| i.pointer.any_down());
        if let (true, Some(start)) = (released, d.drag_start.clone()) {
            d.drag_start = None;
            if start != d.params {
                d.undo.push(start);
                d.redo.clear();
            }
            self.commit_develop();
        }
        if no_lines {
            self.status = "No clear lines to level in this photo".into();
        }
        if let Some(save) = lens_save {
            match save {
                Some(v) => {
                    self.lens_defaults.insert(lens_name.clone(), v);
                    self.status = format!("Saved the lens corrections as the default for {lens_name}");
                }
                None => {
                    self.lens_defaults.remove(&lens_name);
                    self.status = format!("Removed the lens default for {lens_name}");
                }
            }
            super::lens_defaults::save(&self.data_dir, &self.lens_defaults);
        }
        if let Some(a) = aspect_choice {
            self.set_crop_aspect(a);
        }
        if turn != 0 {
            self.rotate_quarter(turn);
        }
        if proof_copy {
            self.create_virtual_copy();
            self.status = "Made a proof copy: adjust it for this output".into();
        }
    }

    /// Grid thumbnails for photos edited earlier: rendered in the background on folder open.
    /// Re-renders the grid thumbnails of these photos from their saved settings.
    pub(super) fn refresh_edited_thumbs(&mut self, ids: &[i64]) {
        self.load_edited_thumbs_for(Some(ids));
    }

    pub(super) fn load_edited_thumbs(&mut self) {
        self.load_edited_thumbs_for(None);
    }

    fn load_edited_thumbs_for(&mut self, only: Option<&[i64]>) {
        let mut edits = if self.shown.is_some() {
            // A collection: its photos may come from many folders.
            let ids = self.catalog.edited_ids().unwrap_or_default();
            self.records.iter().filter(|r| ids.contains(&r.id)).filter_map(|r| Some((r.id, self.catalog.edit_params(r.id).ok().flatten()?))).collect()
        } else {
            let Some(folder) = &self.folder else { return };
            self.catalog.edits_in_folder(folder).unwrap_or_default()
        };
        if let Some(only) = only {
            edits.retain(|(id, _)| only.contains(id));
            // Photos whose edit was cleared.
            for id in only {
                if !edits.iter().any(|(e, _)| e == id) {
                    self.edit_changed(*id, None);
                }
            }
        }
        for (id, t) in &edits {
            let p = Params::from_text(t);
            self.edit_changed(*id, (!p.is_default()).then(|| t.clone()));
        }
        let paths: HashMap<i64, PathBuf> = self.records.iter().filter(|r| !r.is_video()).map(|r| (r.id, r.path.clone())).collect();
        let jobs: Vec<(i64, PathBuf, Params)> =
            edits.into_iter().filter_map(|(id, t)| Some((id, paths.get(&id)?.clone(), Params::from_text(&t)))).collect();
        if jobs.is_empty() {
            return;
        }
        let (tx, rx) = channel();
        let ctx = self.egui_ctx.clone();
        std::thread::spawn(move || {
            for (id, path, p) in jobs {
                if let Ok(img) = tseva_develop::load(&path, THUMB_EDGE) {
                    let (w, h) = tseva_develop::output_size(&img, &p);
                    let mut buf = vec![0u8; (w * h * 4) as usize];
                    tseva_develop::render(&img, &p, &mut buf);
                    if tx.send((id, w, h, buf)).is_err() {
                        return;
                    }
                    ctx.request_repaint();
                }
            }
        });
        self.edited_thumb_rx = Some(rx);
    }

    pub(super) fn poll_edited_thumbs(&mut self) {
        let Some(rx) = &self.edited_thumb_rx else { return };
        while let Ok((id, w, h, buf)) = rx.try_recv() {
            let color = ColorImage::from_rgba_unmultiplied([w as usize, h as usize], &tseva_develop::display::convert_rgba(&buf));
            let tex = self.egui_ctx.load_texture(format!("edited-{id}"), color, TextureOptions::LINEAR);
            self.edited_thumbs.insert(id, tex);
        }
    }
}

fn render_texture(ctx: &egui::Context, img: &Linear, p: &Params, name: String) -> TextureHandle {
    let (w, h) = tseva_develop::output_size(img, p);
    let mut buf = vec![0u8; (w * h * 4) as usize];
    tseva_develop::render(img, p, &mut buf);
    let color = ColorImage::from_rgba_unmultiplied([w as usize, h as usize], &tseva_develop::display::convert_rgba(&buf));
    ctx.load_texture(name, color, TextureOptions::LINEAR)
}

/// Track colours for a colour-mixer slider: band `b`, mode 0 hue / 1 saturation / 2 luminance.
fn band_track(b: usize, mode: usize) -> Vec<Color32> {
    const CENTRES: [f32; 8] = [0.0, 30.0, 60.0, 120.0, 180.0, 240.0, 270.0, 300.0];
    let hsv = |h: f32, s: f32, v: f32| {
        let c = egui::ecolor::Hsva::new(h.rem_euclid(360.0) / 360.0, s, v, 1.0);
        Color32::from(c)
    };
    let h = CENTRES[b];
    match mode {
        0 => vec![hsv(h - 30.0, 0.75, 0.85), hsv(h, 0.75, 0.85), hsv(h + 30.0, 0.75, 0.85)],
        1 => vec![hsv(h, 0.0, 0.6), hsv(h, 0.85, 0.85)],
        _ => vec![hsv(h, 0.7, 0.25), hsv(h, 0.6, 0.7), hsv(h, 0.35, 1.0)],
    }
}

const HUE_TRACK: &[Color32] = &[
    Color32::from_rgb(230, 60, 60),
    Color32::from_rgb(230, 230, 60),
    Color32::from_rgb(60, 230, 60),
    Color32::from_rgb(60, 230, 230),
    Color32::from_rgb(60, 60, 230),
    Color32::from_rgb(230, 60, 230),
    Color32::from_rgb(230, 60, 60),
];

/// The LUT in use: its name, a way to take it off, and its strength.
fn lut_row(ui: &mut egui::Ui, p: &mut Params) {
    ui.add_space(4.0);
    let found = tseva_develop::named_lut(&p.lut).is_some();
    ui.horizontal(|ui| {
        crate::widgets::dim_text(ui, "LUT");
        let name = tseva_develop::lut_display_name(&p.lut).to_string();
        let (text, tip) = if found {
            (name, "Applied after the other colour settings, before grain and vignette")
        } else {
            (format!("{name} (missing)"), "This LUT isn't in your LUTs folder: import it again from Presets, LUTs")
        };
        ui.label(text).on_hover_text(tip);
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui.small_button("Remove").on_hover_text("Take the LUT off this photo").clicked() {
                p.lut.clear();
            }
        });
    });
    look_slider(ui, "Amount", &mut p.look, "lut.amount", 0.0..=100.0, false, crate::widgets::Track::Plain);
}

/// A slider for one of the look settings (see `tseva_develop::LOOK_NAMES`).
/// The AI Denoise rows under Noise Reduction.
fn ai_denoise_panel(ui: &mut egui::Ui, ai: &mut AiDenoise, l: &mut tseva_develop::Look) {
    use std::sync::atomic::Ordering;
    crate::widgets::dim_text(ui, "AI Denoise");
    if let Some((done, total, _)) = &ai.job {
        let (d, t) = (done.load(Ordering::Relaxed), total.load(Ordering::Relaxed).max(1));
        ui.add(egui::ProgressBar::new(d as f32 / t as f32).text(format!("Denoising… {} %", d * 100 / t)));
        return;
    }
    if ai.has == Some(true) {
        look_slider(ui, "Amount", l, "nr.ai", 0.0..=100.0, false, crate::widgets::Track::Plain).on_hover_text("0 turns it off. 50 keeps a little natural grain.");
        ui.horizontal(|ui| {
            if ui.small_button("Run Again").on_hover_text("Make the AI Denoise result again").clicked() {
                ai.start = true;
            }
            if ui.small_button("Remove").on_hover_text("Turn AI Denoise off and delete its result").clicked() {
                ai.remove = true;
                *l.get_mut("nr.ai").unwrap() = 0.0;
            }
        });
    } else if ui
        .button("AI Denoise…")
        .on_hover_text("Removes noise with an AI model on the graphics card while keeping detail, like Lightroom's Denoise. About 20 s for a 33 MP photo.")
        .clicked()
    {
        ai.start = true;
    }
    if let Some(e) = &ai.error {
        ui.colored_label(egui::Color32::from_rgb(230, 120, 100), e);
    }
}

/// Runs, finishes and removes AI Denoise, and reloads the photo when its amount changes.
fn ai_denoise_step(d: &mut DevState, path: &std::path::Path, ctx: &egui::Context) {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let ai = &mut d.ai;
    if ai.has.is_none() {
        ai.has = Some(tseva_develop::has_ai_denoise(path));
    }
    if std::mem::take(&mut ai.remove) {
        tseva_develop::remove_ai_denoise(path);
        ai.has = Some(false);
    }
    if std::mem::take(&mut ai.start) && ai.job.is_none() {
        let (done, total) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(1)));
        let (tx, rx) = channel();
        let (p, c, dn, tt) = (path.to_path_buf(), ctx.clone(), done.clone(), total.clone());
        std::thread::spawn(move || {
            let res = tseva_develop::ai_denoise_file(&p, &|d, t| {
                dn.store(d, Ordering::Relaxed);
                tt.store(t, Ordering::Relaxed);
                c.request_repaint();
            });
            let _ = tx.send(res.map_err(|e| e.to_string()));
            c.request_repaint();
        });
        ai.error = None;
        ai.job = Some((done, total, rx));
    }
    if let Some((_, _, rx)) = &ai.job {
        match rx.try_recv() {
            Ok(Ok(())) => {
                ai.job = None;
                ai.has = Some(true);
                ai.loaded = -1.0; // reload with the new result
                if let Some(v) = d.params.look.get_mut("nr.ai") {
                    if *v == 0.0 {
                        *v = 50.0;
                    }
                }
            }
            Ok(Err(e)) => {
                ai.job = None;
                ai.error = Some(e);
            }
            Err(_) => {}
        }
    }
    // Amount changed (and the slider let go): reload the photo with it.
    let want = d.params.look.get("nr.ai");
    let dragging = ctx.input(|i| i.pointer.any_down());
    if want != d.ai.loaded && !dragging && d.loading.is_none() && d.img.is_some() && d.ai.job.is_none() {
        d.ai.loaded = want;
        d.loading = Some(spawn_load(path.to_path_buf(), d.params.clone(), ctx.clone()));
        d.full = None;
        d.full_loading = None;
        d.zkey = None;
    }
}

fn look_slider(
    ui: &mut egui::Ui,
    label: &str,
    l: &mut tseva_develop::Look,
    key: &str,
    range: std::ops::RangeInclusive<f32>,
    signed: bool,
    track: crate::widgets::Track<'_>,
) -> egui::Response {
    let def = tseva_develop::Look::default_of(key);
    let Some(v) = l.get_mut(key) else { return ui.label("") };
    if signed {
        crate::widgets::slider(ui, label, v, range, def, 0, track)
    } else {
        let f = |v: f32| format!("{v:.0}");
        crate::widgets::slider_fmt(ui, label, v, range, def, 1.0, track, &f, &f)
    }
}

fn look_slider_dec(ui: &mut egui::Ui, label: &str, l: &mut tseva_develop::Look, key: &str, range: std::ops::RangeInclusive<f32>, dec: usize) -> egui::Response {
    let def = tseva_develop::Look::default_of(key);
    let Some(v) = l.get_mut(key) else { return ui.label("") };
    let f = move |v: f32| format!("{v:.dec$}");
    crate::widgets::slider_fmt(ui, label, v, range, def, 10f32.powi(-(dec as i32)), crate::widgets::Track::Plain, &f, &f)
}

/// Colour wheel: the angle is the hue (0..360), the distance from the centre the strength
/// (0..100). Drag the dot; double-click to clear; Shift drags the strength only.
fn color_wheel(ui: &mut egui::Ui, hue: &mut f32, sat: &mut f32, size: f32) {
    let (rect, resp) = ui.allocate_exact_size(vec2(size, size), Sense::click_and_drag());
    let c = rect.center();
    let r = size * 0.5 - 6.0;
    let painter = ui.painter_at(rect.expand(2.0));
    // Disc: hue around, white at the centre, drawn as a fan of triangles.
    let mut mesh = egui::Mesh::default();
    let n = 72;
    mesh.colored_vertex(c, Color32::from_gray(150));
    for i in 0..=n {
        let a = i as f32 / n as f32 * std::f32::consts::TAU;
        let [cr, cg, cb] = hue_rgb(a.to_degrees());
        let col = Color32::from_rgb((70.0 + cr * 150.0) as u8, (70.0 + cg * 150.0) as u8, (70.0 + cb * 150.0) as u8);
        mesh.colored_vertex(c + vec2(a.cos(), -a.sin()) * r, col);
    }
    for i in 0..n as u32 {
        mesh.add_triangle(0, i + 1, i + 2);
    }
    painter.add(egui::Shape::mesh(mesh));
    painter.circle_stroke(c, r, egui::Stroke::new(1.0, Color32::from_gray(90)));
    painter.line_segment([c - vec2(5.0, 0.0), c + vec2(5.0, 0.0)], egui::Stroke::new(1.0, Color32::from_gray(60)));
    painter.line_segment([c - vec2(0.0, 5.0), c + vec2(0.0, 5.0)], egui::Stroke::new(1.0, Color32::from_gray(60)));
    if resp.double_clicked() {
        (*hue, *sat) = (0.0, 0.0);
    } else if let (true, Some(pos)) = (resp.dragged() || resp.clicked(), resp.interact_pointer_pos()) {
        let d = pos - c;
        let shift = ui.input(|i| i.modifiers.shift);
        if !shift {
            *hue = (-d.y).atan2(d.x).to_degrees().rem_euclid(360.0);
        }
        *sat = (d.length() / r * 100.0).clamp(0.0, 100.0);
    }
    let a = hue.to_radians();
    let dot = c + vec2(a.cos(), -a.sin()) * (*sat / 100.0 * r);
    painter.circle(dot, 6.0, Color32::from_rgba_unmultiplied(0, 0, 0, 60), egui::Stroke::new(2.0, Color32::WHITE));
    resp.on_hover_text("Drag to pick the colour and its strength. Shift: strength only. Double-click: clear.");
}

fn hue_rgb(deg: f32) -> [f32; 3] {
    let h = deg.rem_euclid(360.0) / 60.0;
    let x = 1.0 - (h % 2.0 - 1.0).abs();
    match h as u32 {
        0 => [1.0, x, 0.0],
        1 => [x, 1.0, 0.0],
        2 => [0.0, 1.0, x],
        3 => [0.0, x, 1.0],
        4 => [x, 0.0, 1.0],
        _ => [1.0, 0.0, x],
    }
}

/// The Defringe eyedropper: a picked colour sets the purple or green range around its hue
/// (and an amount, if none yet).
/// Point Color: sets the picked colour from a rendered pixel and clears the old shifts.
fn pick_point(l: &mut tseva_develop::Look, c: [u8; 3]) {
    let c = c.map(|v| v as f32 / 255.0);
    let mx = c[0].max(c[1]).max(c[2]);
    let d = mx - c[0].min(c[1]).min(c[2]);
    if d <= 1e-5 || mx <= 0.0 {
        return; // grey: no colour to pick
    }
    let h = if mx == c[0] {
        ((c[1] - c[2]) / d).rem_euclid(6.0)
    } else if mx == c[1] {
        (c[2] - c[0]) / d + 2.0
    } else {
        (c[0] - c[1]) / d + 4.0
    } * 60.0;
    for (n, v) in [("pt.hue", h), ("pt.sat", d / mx * 100.0), ("pt.val", mx * 100.0), ("pt.dhue", 0.0), ("pt.dsat", 0.0), ("pt.dlum", 0.0)] {
        if let Some(x) = l.get_mut(n) {
            *x = v.round();
        }
    }
}

/// The Point Color part of the Color Mixer: eyedropper, swatch and the shift sliders.
fn point_color_ui(ui: &mut egui::Ui, l: &mut tseva_develop::Look, pick: &mut bool) {
    use crate::widgets::{self as w, Track};
    let has = l.get("pt.sat") > 0.0;
    ui.horizontal(|ui| {
        w::dim_text(ui, "Point Color");
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if w::icon_button(ui, w::Icon::Eyedropper, "Click a colour in the photo to change just that colour", *pick, None).clicked() {
                *pick = !*pick;
            }
            if has {
                let c = hue_rgb(l.get("pt.hue"));
                let (s, v) = (l.get("pt.sat") / 100.0, l.get("pt.val") / 100.0);
                let col = c.map(|x| ((v * (1.0 - s + s * x)).clamp(0.0, 1.0) * 255.0) as u8);
                let (r, _) = ui.allocate_exact_size(egui::vec2(22.0, 16.0), egui::Sense::hover());
                ui.painter().rect_filled(r, 3.0, Color32::from_rgb(col[0], col[1], col[2]));
            }
        });
    });
    if *pick {
        w::dim_text(ui, "Click the colour to change. Esc cancels.");
    }
    if !has {
        if !*pick {
            w::dim_text(ui, "Pick a colour with the eyedropper to shift only that colour.");
        }
        return;
    }
    let base = l.get("pt.hue");
    let hue_cols: Vec<Color32> = (0..=6)
        .map(|i| {
            let c = hue_rgb(base - 60.0 + 20.0 * i as f32);
            Color32::from_rgb((c[0] * 255.0) as u8, (c[1] * 255.0) as u8, (c[2] * 255.0) as u8)
        })
        .collect();
    look_slider(ui, "Hue Shift", l, "pt.dhue", -100.0..=100.0, true, Track::Gradient(&hue_cols));
    look_slider(ui, "Sat Shift", l, "pt.dsat", -100.0..=100.0, true, Track::Gradient(w::SAT_TRACK));
    look_slider(ui, "Lum Shift", l, "pt.dlum", -100.0..=100.0, true, Track::Plain);
    look_slider(ui, "Range", l, "pt.range", 0.0..=100.0, false, Track::Plain).on_hover_text("How far from the picked colour the change reaches");
}

fn pick_fringe(l: &mut tseva_develop::Look, c: [f32; 3]) {
    let mx = c[0].max(c[1]).max(c[2]);
    let d = mx - c[0].min(c[1]).min(c[2]);
    if d <= 1e-5 || d / mx.max(1e-5) < 0.08 {
        return; // grey: nothing to pick
    }
    let h = if mx == c[0] {
        ((c[1] - c[2]) / d).rem_euclid(6.0)
    } else if mx == c[1] {
        (c[2] - c[0]) / d + 2.0
    } else {
        (c[0] - c[1]) / d + 4.0
    } * 60.0;
    let (key, pos) = if (tseva_develop::purple_hue(0.0)..=tseva_develop::purple_hue(100.0)).contains(&h) || h < 10.0 {
        let h = if h < 10.0 { h + 360.0 } else { h };
        ("purple", (h - tseva_develop::purple_hue(0.0)) / 1.2)
    } else if (tseva_develop::green_hue(0.0)..=tseva_develop::green_hue(100.0)).contains(&h) {
        ("green", (h - tseva_develop::green_hue(0.0)) / 1.2)
    } else {
        return; // red / orange / yellow: not a fringe colour Defringe handles
    };
    let set = |l: &mut tseva_develop::Look, n: &str, v: f32| {
        if let Some(x) = l.get_mut(&format!("fringe.{key}{n}")) {
            *x = v.round().clamp(0.0, 100.0);
        }
    };
    set(l, "_lo", (pos - 15.0).max(0.0));
    set(l, "_hi", (pos + 15.0).min(100.0));
    if l.get(&format!("fringe.{key}")) == 0.0 {
        set(l, "", 8.0);
    }
}
