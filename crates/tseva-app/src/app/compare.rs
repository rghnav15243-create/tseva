//! Compare (Shift+C) and Survey (N): photos side by side for choosing the keeper.
//!
//! Compare shows the Select (the one you keep) next to a Candidate you step through the
//! selection or the folder. Survey tiles every selected photo. Both zoom together (a lock
//! that can be turned off), show what culling found (Best of N, eyes closed, a sharpness
//! bar comparable between the photos) and can show each photo's faces as close-ups in a row,
//! so expressions and closed eyes are compared at a glance.
//!
//! Marks (stars, flags, labels) go to the photo in focus (click to focus). Photos stay in
//! the view when a mark would hide them from the grid's filter; the grid is refiltered when
//! you leave. Decoding is in the background and nothing repaints while nothing changes.

use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Mutex;

use eframe::egui::TextureId;

use super::compare_math::{self as math, XForm};
use super::*;
use crate::widgets;

/// Full-resolution previews kept at once for zoomed tiles (96 MB or so each).
const FULL_CAP: usize = 8;
/// Survey up to this many photos uses Display-size previews, more uses smaller tiles.
const BIG_TILES: usize = 4;
/// Faces shown per photo.
const MAX_FACES: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum CmpCmd {
    /// Compare: swap Select and Candidate (S, Down).
    Swap,
    /// Compare: the Candidate becomes the Select (Up).
    MakeSelect,
    /// Compare: step the Candidate (Left, Right).
    Step(isize),
    /// Survey: take the photo in focus out of the survey (Delete).
    Remove,
    /// Synchronised zoom on or off (L).
    Lock,
    /// The faces row on or off (F).
    Faces,
}

/// A face as the Faces row shows it.
pub(super) struct FaceCrop {
    tex: TextureHandle,
    closed: bool,
    smiling: bool,
}

enum FaceState {
    Pending,
    /// The face models aren't installed.
    Unavailable,
    Ready(Vec<FaceCrop>),
}

/// What a face worker sends back: close-ups as pixels, made into textures on the UI thread.
enum FaceResult {
    Unavailable,
    Faces(Vec<(image::RgbaImage, bool, bool)>),
}

struct FaceJobs {
    tx: Sender<(i64, Source)>,
    rx: Receiver<(i64, FaceResult)>,
}

pub(super) struct CmpUi {
    select: Option<i64>,
    candidate: Option<i64>,
    /// The photos the Candidate steps through.
    pool: Vec<i64>,
    survey: Vec<i64>,
    pub(super) focus: Option<i64>,
    lock: bool,
    faces: bool,
    /// Zoom shared by all photos (lock on); None = every photo fitted.
    shared: Option<XForm>,
    /// Zoom of each photo when the lock is off.
    own: HashMap<i64, XForm>,
    zoom_req: Option<ZoomRequest>,
    /// Survey previews (Tile kind) and full-resolution ones for zoomed tiles, oldest first.
    tiles: HashMap<i64, TextureHandle>,
    full: Vec<(i64, TextureHandle)>,
    face_state: HashMap<i64, FaceState>,
    jobs: Option<FaceJobs>,
    /// Columns of the survey grid as last laid out (arrow keys move by it).
    cols: usize,
    shot_started: bool,
}

impl Default for CmpUi {
    fn default() -> Self {
        Self {
            select: None,
            candidate: None,
            pool: Vec::new(),
            survey: Vec::new(),
            focus: None,
            lock: true,
            faces: false,
            shared: None,
            own: HashMap::new(),
            zoom_req: None,
            tiles: HashMap::new(),
            full: Vec::new(),
            face_state: HashMap::new(),
            jobs: None,
            cols: 1,
            shot_started: false,
        }
    }
}

impl CmpUi {
    pub(super) fn has_textures(&self) -> bool {
        !self.tiles.is_empty() || !self.full.is_empty()
    }
    pub(super) fn release(&mut self) {
        self.tiles.clear();
        self.full.clear();
    }
    pub(super) fn wants(&self, id: i64) -> bool {
        self.select == Some(id) || self.candidate == Some(id) || self.survey.contains(&id)
    }
    pub(super) fn keep_full(&mut self, id: i64, tex: TextureHandle) {
        self.full.retain(|(i, _)| *i != id);
        self.full.push((id, tex));
    }
    pub(super) fn keep_tile(&mut self, id: i64, tex: TextureHandle) {
        self.tiles.insert(id, tex);
    }
    fn xf(&self, id: i64) -> Option<XForm> {
        if self.lock { self.shared } else { self.own.get(&id).copied() }
    }
    fn set_xf(&mut self, id: i64, xf: Option<XForm>) {
        if self.lock {
            self.shared = xf;
        } else if let Some(x) = xf {
            self.own.insert(id, x);
        } else {
            self.own.remove(&id);
        }
    }
}

fn native_size(r: &ImageRecord) -> Vec2 {
    let (w, h) = (r.width.max(1) as f32, r.height.max(1) as f32);
    if matches!(r.flip, 5 | 6) { vec2(h, w) } else { vec2(w, h) }
}

/// One tile as drawn this frame.
struct Tile {
    rec: ImageRecord,
    native: Vec2,
    /// Best picture so far and its size in pixels.
    tex: Option<(TextureId, Vec2)>,
    sharp: Option<f32>,
    eyes_closed: bool,
    verdict: Option<(tseva_cull::Verdict, usize)>,
    cell: Rect,
    photo: Rect,
    caption: Rect,
    strip: Rect,
}

impl TsevaApp {
    pub(super) fn in_compare_views(&self) -> bool {
        matches!(self.view, View::Compare | View::Survey)
    }

    /// The photo marks go to while Compare or Survey is open.
    pub(super) fn cmp_target(&self) -> Option<i64> {
        if self.in_compare_views() { self.cmp.focus } else { None }
    }

    fn cmp_ids(&self) -> Vec<i64> {
        match self.view {
            View::Compare => self.cmp.select.into_iter().chain(self.cmp.candidate).collect(),
            _ => self.cmp.survey.clone(),
        }
    }

    pub(super) fn cmp_record(&self, id: i64) -> Option<&ImageRecord> {
        self.records.iter().find(|r| r.id == id)
    }

    fn cmp_enter(&mut self, view: View) {
        if !self.in_compare_views() && self.view != View::Loupe {
            self.return_view = self.view;
        }
        self.commit_develop();
        self.cmp.shared = None;
        self.cmp.own.clear();
        self.cmp.zoom_req = None;
        self.zoomed = false;
        self.view = view;
    }

    /// Shift+C: the active photo and the next one (or the next selected one).
    pub(super) fn open_compare(&mut self) {
        if !matches!(self.view, View::Grid | View::Loupe | View::Develop | View::Compare | View::Survey) {
            return;
        }
        if self.visible.len() < 2 {
            self.status = "Compare needs at least two photos".into();
            return;
        }
        let Some(sel) = self.selected else { return };
        let picked = self.selection();
        let pool: Vec<i64> = if picked.len() > 1 { picked } else { self.visible.iter().map(|&i| self.records[i].id).collect() };
        // The photo after the select in the pool, else the one before it.
        let at = pool.iter().position(|id| *id == sel);
        let cand = match at {
            Some(i) if i + 1 < pool.len() => Some(pool[i + 1]),
            Some(i) if i > 0 => Some(pool[i - 1]),
            _ => pool.iter().copied().find(|id| *id != sel),
        };
        let Some(cand) = cand else { return };
        self.cmp.select = Some(sel);
        self.cmp.candidate = Some(cand);
        self.cmp.pool = pool;
        self.cmp.focus = Some(cand);
        self.cmp_enter(View::Compare);
    }

    /// N: every selected photo (with none or one selected: it and the next three).
    pub(super) fn open_survey(&mut self) {
        if !matches!(self.view, View::Grid | View::Loupe | View::Develop | View::Compare | View::Survey) {
            return;
        }
        let mut ids = self.selection();
        if ids.len() < 2 {
            let Some(p) = self.selected_pos() else { return };
            ids = (p..(p + 4).min(self.visible.len())).filter_map(|q| self.record_at(q).map(|r| r.id)).collect();
            if ids.len() < 2 {
                ids = (p.saturating_sub(3)..=p).filter_map(|q| self.record_at(q).map(|r| r.id)).collect();
            }
            self.status = "Surveying this photo and the next ones; select photos in the grid to choose your own".into();
        }
        if ids.len() < 2 {
            self.status = "Survey needs at least two photos".into();
            return;
        }
        self.cmp.focus = self.selected.filter(|s| ids.contains(s)).or(ids.first().copied());
        self.cmp.survey = ids;
        self.cmp_enter(View::Survey);
    }

    /// Leaving Compare or Survey for another view.
    pub(super) fn cmp_leave(&mut self) {
        self.cmp.release();
        let pos = self.selected_pos().unwrap_or(0);
        self.rebuild_visible(pos);
    }

    pub(super) fn cmp_cmd(&mut self, c: CmpCmd) {
        if !self.in_compare_views() {
            return;
        }
        let survey = self.view == View::Survey;
        match c {
            CmpCmd::Lock => {
                let at = self.cmp.focus;
                if self.cmp.lock {
                    // Each photo keeps the zoom it has now.
                    if let Some(x) = self.cmp.shared {
                        for id in self.cmp_ids() {
                            self.cmp.own.insert(id, x);
                        }
                    }
                } else {
                    self.cmp.shared = at.and_then(|id| self.cmp.own.get(&id).copied());
                }
                self.cmp.lock = !self.cmp.lock;
                self.status = if self.cmp.lock { "Zoom locked: all photos zoom together".into() } else { "Zoom unlocked: each photo zooms on its own".into() };
            }
            CmpCmd::Faces => {
                self.cmp.faces = !self.cmp.faces;
                self.status = if self.cmp.faces { "Showing faces".into() } else { "Faces hidden".into() };
            }
            CmpCmd::Swap if !survey => std::mem::swap(&mut self.cmp.select, &mut self.cmp.candidate),
            CmpCmd::MakeSelect if !survey => {
                let (Some(old_sel), Some(cand)) = (self.cmp.select, self.cmp.candidate) else { return };
                self.cmp.select = Some(cand);
                let next = math::step_candidate(&self.cmp.pool, Some(old_sel), cand, 1).filter(|n| *n != old_sel).or_else(|| math::step_candidate(&self.cmp.pool, Some(old_sel), cand, -1));
                self.cmp.candidate = next.or(Some(old_sel));
                self.cmp.focus = Some(cand);
            }
            CmpCmd::Step(d) if !survey => {
                let Some(sel) = self.cmp.select else { return };
                if let Some(n) = math::step_candidate(&self.cmp.pool, self.cmp.candidate, sel, d as isize) {
                    let focus_was_candidate = self.cmp.focus == self.cmp.candidate;
                    self.cmp.candidate = Some(n);
                    if focus_was_candidate {
                        self.cmp.focus = Some(n);
                    }
                }
            }
            CmpCmd::Step(d) => self.cmp_move_focus(d, 0),
            CmpCmd::Remove if survey => {
                let Some(f) = self.cmp.focus else { return };
                let Some(i) = self.cmp.survey.iter().position(|id| *id == f) else { return };
                self.cmp.survey.remove(i);
                self.cmp.own.remove(&f);
                self.cmp.tiles.remove(&f);
                self.cmp.full.retain(|(id, _)| *id != f);
                if self.cmp.survey.is_empty() {
                    self.apply_grid_from_compare();
                } else {
                    self.cmp.focus = Some(self.cmp.survey[i.min(self.cmp.survey.len() - 1)]);
                    self.status = format!("Removed from the survey ({} left); its flag is unchanged", self.cmp.survey.len());
                }
            }
            _ => {}
        }
    }

    fn apply_grid_from_compare(&mut self) {
        self.cmp_leave();
        self.view = View::Grid;
        self.scroll_to_selected = true;
    }

    /// Arrow keys in Survey: focus moves across the tiles.
    pub(super) fn cmp_move_focus(&mut self, dx: isize, dy: isize) {
        let Some(i) = self.cmp.focus.and_then(|f| self.cmp.survey.iter().position(|id| *id == f)) else { return };
        let j = math::grid_step(i, dx, dy, self.cmp.cols, self.cmp.survey.len());
        self.cmp.focus = Some(self.cmp.survey[j]);
    }

    /// Shift + a mark: marked, now on to the next photo.
    pub(super) fn cmp_advance(&mut self) {
        if self.view == View::Survey {
            self.cmp_move_focus(1, 0);
        } else if self.cmp.focus == self.cmp.candidate {
            self.cmp_cmd(CmpCmd::Step(1));
        }
    }

    pub(super) fn cmp_zoom(&mut self, z: ZoomRequest) {
        self.cmp.zoom_req = Some(z);
    }

    /// The focus is the selected photo, so Loupe, Edit and the toolbar follow it.
    pub(super) fn cmp_sync_selected(&mut self) {
        if let Some(f) = self.cmp.focus.filter(|f| self.pos_of.contains_key(f)) {
            if self.selected != Some(f) {
                self.selected = Some(f);
            }
        }
    }

    // ---------------------------------------------------------------- faces

    fn start_face_jobs(&mut self) {
        if self.cmp.jobs.is_some() {
            return;
        }
        let (tx, rx_job) = channel::<(i64, Source)>();
        let (tx_res, rx) = channel::<(i64, FaceResult)>();
        let rx_job = Arc::new(Mutex::new(rx_job));
        for i in 0..2 {
            let (rx_job, tx_res, models, ctx) = (rx_job.clone(), tx_res.clone(), self.models.clone(), self.ctx.clone());
            std::thread::Builder::new()
                .name(format!("tseva-faces-{i}"))
                .spawn(move || loop {
                    let Ok((id, src)) = rx_job.lock().unwrap().recv() else { return };
                    // The models load in the background at startup; wait for them.
                    let m = loop {
                        if let Some(m) = models.get() {
                            break m.clone();
                        }
                        std::thread::sleep(std::time::Duration::from_millis(150));
                    };
                    let result = match m {
                        None => FaceResult::Unavailable,
                        Some(m) => FaceResult::Faces(find_faces(&m, &src)),
                    };
                    if tx_res.send((id, result)).is_err() {
                        return;
                    }
                    ctx.request_repaint();
                })
                .expect("spawn face thread");
        }
        self.cmp.jobs = Some(FaceJobs { tx, rx });
    }

    fn poll_faces(&mut self, ctx: &egui::Context) {
        let Some(j) = &self.cmp.jobs else { return };
        let done: Vec<_> = j.rx.try_iter().collect();
        for (id, r) in done {
            let st = match r {
                FaceResult::Unavailable => FaceState::Unavailable,
                FaceResult::Faces(v) => FaceState::Ready(
                    v.into_iter()
                        .enumerate()
                        .map(|(k, (img, closed, smiling))| FaceCrop { tex: to_texture(ctx, format!("face-{id}-{k}"), &img), closed, smiling })
                        .collect(),
                ),
            };
            self.cmp.face_state.insert(id, st);
        }
    }

    fn request_faces(&mut self, recs: &[ImageRecord]) {
        if !self.cmp.faces {
            return;
        }
        self.start_face_jobs();
        for r in recs {
            if !self.cmp.face_state.contains_key(&r.id) && !r.is_video() {
                self.cmp.face_state.insert(r.id, FaceState::Pending);
                if let Some(j) = &self.cmp.jobs {
                    let _ = j.tx.send((r.id, source(r)));
                }
            }
        }
    }

    // ---------------------------------------------------------------- the view

    pub(super) fn cmp_view(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let ppp = ctx.pixels_per_point();
        let compare = self.view == View::Compare;
        let ids = self.cmp_ids();
        let recs: Vec<ImageRecord> = ids.iter().filter_map(|id| self.cmp_record(*id).cloned()).collect();
        if recs.is_empty() {
            self.apply_grid_from_compare();
            return;
        }
        if self.cmp.focus.is_none_or(|f| !ids.contains(&f)) {
            self.cmp.focus = ids.last().copied();
        }
        self.poll_faces(&ctx);
        self.request_faces(&recs);

        // ---- the control bar
        let mut cmds: Vec<CmpCmd> = Vec::new();
        let mut actions: Vec<Action> = Vec::new();
        ui.horizontal(|ui| {
            ui.set_min_height(30.0);
            let title = if compare { "Compare".to_string() } else { format!("Survey  ·  {} photos", recs.len()) };
            ui.label(RichText::new(title).size(15.0).strong().color(theme::text()));
            widgets::vline(ui);
            if compare {
                if ui.button("Swap").on_hover_text("Swap Select and Candidate (S)").clicked() {
                    cmds.push(CmpCmd::Swap);
                }
                if ui.button("Make Select").on_hover_text("The Candidate becomes the Select, and a new Candidate comes in (Up arrow)").clicked() {
                    cmds.push(CmpCmd::MakeSelect);
                }
                widgets::dim_text(ui, "Left / Right: next Candidate");
            } else {
                if ui.button("Remove").on_hover_text("Take the photo in focus out of the survey; its flag stays (Delete)").clicked() {
                    cmds.push(CmpCmd::Remove);
                }
                widgets::dim_text(ui, "Click a photo to focus it, then rate or flag it");
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button("Done").on_hover_text("Back to the grid (Esc)").clicked() {
                    actions.push(Action::Grid);
                }
                if ui.button("Loupe").on_hover_text("The photo in focus, big (E)").clicked() {
                    actions.push(Action::Loupe);
                }
                widgets::vline(ui);
                if ui.add(egui::Button::new("Faces").selected(self.cmp.faces)).on_hover_text("Close-ups of each photo's faces, to compare expressions and eyes (F)").clicked() {
                    cmds.push(CmpCmd::Faces);
                }
                if ui.add(egui::Button::new("Lock zoom").selected(self.cmp.lock)).on_hover_text("Zoom and pan all photos together (L)").clicked() {
                    cmds.push(CmpCmd::Lock);
                }
                if ui.button("100%").on_hover_text("Zoom every photo to actual pixels, to check focus (Z)").clicked() {
                    actions.push(Action::Zoom(ZoomRequest::To(1.0)));
                }
                if ui.button("Fit").on_hover_text("Fit all photos (Ctrl+0)").clicked() {
                    actions.push(Action::Zoom(ZoomRequest::Fit));
                }
            });
        });
        ui.add_space(4.0);
        let area = ui.available_rect_before_wrap();
        ui.allocate_rect(area, Sense::hover());

        // ---- layout
        let aspect = {
            let a: f32 = recs.iter().map(|r| { let n = native_size(r); n.x / n.y }).sum::<f32>() / recs.len() as f32;
            a.clamp(0.8, 1.9)
        };
        let faces_on = self.cmp.faces;
        let caption_h = if compare { 62.0 } else { 30.0 };
        let strip_h = match (faces_on, compare) {
            (false, _) => 0.0,
            (true, true) => (area.height() * 0.2).clamp(96.0, 170.0),
            (true, false) => (area.height() / recs.len().min(4).max(1) as f32 * 0.34).clamp(56.0, 110.0),
        };
        let gap = 8.0;
        let (cells, cols) = math::tile_layout(recs.len(), area, gap, aspect, caption_h + strip_h + 8.0);
        self.cmp.cols = cols;

        let scores = math::sharp_scores(&recs.iter().map(|r| self.analyses.get(&r.id).map(|a| math::SharpIn { detail: a.detail, subject: a.subject_sharp, ai: a.ai })).collect::<Vec<_>>());
        let sharpest = math::sharpest(&scores);
        let big = compare || recs.len() <= BIG_TILES;
        let mut tiles: Vec<Tile> = Vec::new();
        for (i, (r, cell)) in recs.iter().zip(&cells).enumerate() {
            let full_tex = self.cmp.full.iter().find(|(id, _)| *id == r.id).map(|(_, t)| t);
            let base = if big { self.displays.get(&r.id) } else { self.cmp.tiles.get(&r.id) };
            let tex = full_tex.or(base).or(self.thumbs.get(&r.id)).map(|t| (t.id(), t.resolution_vec2()));
            let native = {
                let n = native_size(r);
                if r.width == 0 { tex.map_or(n, |t| t.1) } else { n }
            };
            // The photo is exactly its fitted size; the caption sits right under it and the
            // whole card is centred in the cell.
            let avail = Rect::from_min_size(cell.min, vec2(cell.width(), (cell.height() - caption_h - strip_h - 4.0).max(20.0))).shrink(4.0);
            let fitted = math::image_rect(None, native, avail, ppp);
            let top = cell.min.y + ((cell.height() - (fitted.height() + 4.0 + caption_h + strip_h)) / 2.0).max(0.0);
            let photo = Rect::from_min_size(pos2(fitted.min.x, top), fitted.size());
            let caption = Rect::from_min_size(pos2(photo.min.x, photo.max.y + 4.0), vec2(photo.width(), caption_h));
            let strip = Rect::from_min_size(pos2(photo.min.x, caption.max.y), vec2(photo.width(), strip_h));
            let card = Rect::from_min_max(photo.min - vec2(4.0, 4.0), pos2(photo.max.x + 4.0, caption.max.y.max(strip.max.y) + 2.0));
            tiles.push(Tile {
                native,
                rec: r.clone(),
                tex,
                sharp: scores[i],
                eyes_closed: self.analyses.get(&r.id).is_some_and(|a| a.eyes_closed > 0),
                verdict: self.verdicts.get(&r.id).cloned(),
                cell: card,
                photo,
                caption,
                strip,
            });
        }

        // ---- zoom requests (keys, buttons): relative to the photo under the pointer, else the one in focus
        let pointer = ui.input(|i| i.pointer.hover_pos());
        let ref_tile = pointer.and_then(|p| tiles.iter().position(|t| t.photo.contains(p))).or_else(|| tiles.iter().position(|t| Some(t.rec.id) == self.cmp.focus)).unwrap_or(0);
        if let Some(req) = self.cmp.zoom_req.take() {
            let t = &tiles[ref_tile];
            let anchor = pointer.filter(|p| t.photo.contains(*p)).unwrap_or(t.photo.center());
            let cur = self.cmp.xf(t.rec.id);
            let fit = math::fit_scale(t.native, t.photo.size(), ppp);
            let target = match req {
                ZoomRequest::Fit => 0.0,
                ZoomRequest::Toggle => if cur.is_some() { 0.0 } else { 1.0 },
                ZoomRequest::To(s) => s,
                ZoomRequest::By(f) => cur.map_or(fit, |x| x.scale) * f,
            };
            if matches!(req, ZoomRequest::Fit) {
                self.cmp.shared = None;
                self.cmp.own.clear();
            } else {
                let nx = math::zoom_at(cur, target, anchor, t.native, t.photo, ppp);
                if self.cmp.lock {
                    self.cmp.shared = nx;
                } else {
                    let id = t.rec.id;
                    self.cmp.set_xf(id, nx);
                }
            }
        }

        // ---- draw and interact
        let mut menu_cmd: Option<(i64, super::photo_menu::PhotoCmd)> = None;
        let mut remove: Option<i64> = None;
        let mut loupe_for: Option<i64> = None;
        for t in &tiles {
            let id = t.rec.id;
            let focused = self.cmp.focus == Some(id);
            let hovered_cell = pointer.is_some_and(|p| t.cell.contains(p));
            {
                let p = ui.painter_at(t.cell.expand(2.0));
                p.rect_filled(t.cell, 8.0, theme::ui(Color32::from_rgb(36, 36, 38)));
                if focused {
                    p.rect_stroke(t.cell, 8.0, egui::Stroke::new(2.0, theme::ACCENT), egui::StrokeKind::Inside);
                }
            }
            let resp = ui.interact(t.photo, egui::Id::unique(("cmp-tile", id)), Sense::click_and_drag());
            let xf = self.cmp.xf(id);
            // Drag, wheel pan, Ctrl+wheel zoom.
            let mut next = xf;
            if resp.dragged() {
                if let Some(x) = xf {
                    next = Some(math::pan_by(x, resp.drag_delta(), t.native, t.photo, ppp));
                }
                ctx.set_cursor_icon(egui::CursorIcon::Grabbing);
            } else if resp.hovered() {
                if xf.is_some() {
                    ctx.set_cursor_icon(egui::CursorIcon::Grab);
                    let d = ui.input(|i| i.smooth_scroll_delta);
                    if d != Vec2::ZERO {
                        next = Some(math::pan_by(xf.unwrap(), d, t.native, t.photo, ppp));
                    }
                }
                let zd = ui.input(|i| i.zoom_delta());
                if zd != 1.0 {
                    let cur = xf.map_or(math::fit_scale(t.native, t.photo.size(), ppp), |x| x.scale);
                    next = math::zoom_at(xf, cur * zd, pointer.unwrap_or(t.photo.center()), t.native, t.photo, ppp);
                }
            }
            if resp.double_clicked() {
                let at = resp.interact_pointer_pos().unwrap_or(t.photo.center());
                next = if xf.is_some() { None } else { math::zoom_at(None, 1.0, at, t.native, t.photo, ppp) };
            }
            if next != xf {
                self.cmp.set_xf(id, next);
            }
            if resp.clicked() || resp.drag_started() || resp.secondary_clicked() {
                self.cmp.focus = Some(id);
            }
            resp.context_menu(|ui| {
                if let Some(c) = self.photo_menu(ui, id) {
                    menu_cmd = Some((id, c));
                }
            });

            // The photo.
            let xf = self.cmp.xf(id);
            let shown = math::image_rect(xf, t.native, t.photo, ppp);
            let p = ui.painter_at(t.photo);
            if let Some((tid, _)) = t.tex {
                let tint = if t.rec.flag == Flag::Rejected { Color32::from_gray(90) } else { Color32::WHITE };
                p.image(tid, shown, UV, tint);
            } else if let Some(e) = self.failed.get(&id) {
                p.text(t.photo.center(), Align2::CENTER_CENTER, format!("Cannot show this photo: {e}"), FontId::proportional(13.0), Color32::LIGHT_RED);
            } else {
                p.text(t.photo.center(), Align2::CENTER_CENTER, "Loading…", FontId::proportional(14.0), Color32::GRAY);
            }
            if let (Some(x), Some((_, px))) = (xf, t.tex) {
                // A zoomed tile still on the smaller preview says so.
                if t.native.x * x.scale > px.x * 1.02 && !self.cmp.full.iter().any(|(i, _)| *i == id) {
                    p.text(t.photo.left_bottom() + vec2(8.0, -8.0), Align2::LEFT_BOTTOM, "Loading full resolution…", FontId::proportional(12.0), Color32::from_gray(190));
                }
                let label = format!("{:.0}%", x.scale * 100.0);
                p.text(t.photo.right_bottom() + vec2(-8.0, -8.0) + vec2(1.0, 1.0), Align2::RIGHT_BOTTOM, &label, FontId::proportional(13.0), Color32::BLACK);
                p.text(t.photo.right_bottom() + vec2(-8.0, -8.0), Align2::RIGHT_BOTTOM, &label, FontId::proportional(13.0), Color32::WHITE);
            }
            // Culling badges.
            let mut y = 8.0;
            if let Some((v, n)) = &t.verdict {
                if v.best && *n > 1 {
                    pill(&p, t.photo.left_top() + vec2(8.0, y), false, &format!("Best of {n}"), theme::GREEN);
                    y += 22.0;
                }
            }
            if sharpest.is_some_and(|s| tiles[s].rec.id == id) {
                pill(&p, t.photo.left_top() + vec2(8.0, y), false, "Sharpest", theme::GREEN);
                y += 22.0;
            }
            if t.eyes_closed {
                pill(&p, t.photo.left_top() + vec2(8.0, y), false, "Eyes closed", theme::RED);
            }
            if self.focus.on {
                self.focus_overlay(ui, &t.rec, shown, t.photo);
            }
            // Survey: a small cross to take it out.
            if !compare && hovered_cell {
                let xr = Rect::from_center_size(t.photo.right_top() + vec2(-18.0, 18.0), vec2(24.0, 24.0));
                let xresp = ui.interact(xr, egui::Id::unique(("cmp-x", id)), Sense::click());
                let p = ui.painter_at(t.photo);
                p.circle_filled(xr.center(), 11.0, Color32::from_black_alpha(if xresp.hovered() { 220 } else { 150 }));
                let s = egui::Stroke::new(1.6, Color32::WHITE);
                for (a, b) in [(vec2(-3.5, -3.5), vec2(3.5, 3.5)), (vec2(-3.5, 3.5), vec2(3.5, -3.5))] {
                    p.line_segment([xr.center() + a, xr.center() + b], s);
                }
                if xresp.on_hover_text("Remove from the survey (the flag is unchanged)").clicked() {
                    remove = Some(id);
                }
            }
            if resp.double_clicked() && false {
                loupe_for = Some(id);
            }

            // The caption: name, marks, the culling reason and the sharpness bar.
            self.cmp_caption(ui, t, compare, sharpest.is_some_and(|s| tiles[s].rec.id == id));
            if faces_on {
                self.cmp_faces_row(ui, t, compare);
            }
        }
        if let Some(id) = remove {
            self.cmp.focus = Some(id);
            actions.push(Action::Cmp(CmpCmd::Remove));
        }
        if let Some(id) = loupe_for {
            self.cmp.focus = Some(id);
        }

        // ---- what to load
        self.cmp_request_images(&tiles, big);

        if let Some((id, c)) = menu_cmd {
            self.run_photo_cmd(&ctx, id, c);
        }
        for c in cmds {
            self.cmp_cmd(c);
        }
        for a in actions {
            self.apply(&ctx, a);
        }
    }

    fn cmp_caption(&self, ui: &egui::Ui, t: &Tile, compare: bool, best_sharp: bool) {
        let r = &t.rec;
        let p = ui.painter_at(t.caption);
        let c = t.caption;
        let name_font = FontId::proportional(13.0);
        let g = p.layout_no_wrap(r.file_name.clone(), name_font, theme::text());
        let max_name = (c.width() - 130.0).max(40.0);
        let name_rect = Rect::from_min_size(c.min + vec2(6.0, 5.0), vec2(g.size().x.min(max_name), g.size().y));
        ui.painter_at(name_rect.expand2(vec2(0.0, 2.0))).galley(name_rect.min, g, theme::text());
        // Stars, flag, label at the right.
        let y = c.min.y + 13.0;
        let mut x = c.max.x - 8.0;
        if let Some(col) = label_color(r.color_label) {
            p.circle_filled(pos2(x - 4.0, y), 4.5, col);
            x -= 16.0;
        }
        if r.flag != Flag::None {
            draw_flag(&p, pos2(x - 7.0, y), r.flag);
            x -= 20.0;
        }
        if r.rating > 0 {
            p.text(pos2(x, y), Align2::RIGHT_CENTER, stars(r.rating), FontId::proportional(13.0), Color32::from_rgb(240, 200, 60));
        }
        // Sharpness bar.
        let bar_y = if compare { c.min.y + 44.0 } else { c.min.y + 22.0 };
        let bar = Rect::from_min_max(pos2(c.min.x + 6.0, bar_y), pos2(c.max.x - if compare { 118.0 } else { 6.0 }, bar_y + if compare { 7.0 } else { 4.0 }));
        match t.sharp {
            Some(s) => {
                p.rect_filled(bar, 3.0, theme::ui(Color32::from_rgb(62, 62, 66)));
                let col = if best_sharp || s >= 0.99 { theme::GREEN } else if s >= 0.6 { theme::ACCENT } else { Color32::from_rgb(214, 130, 40) };
                p.rect_filled(Rect::from_min_size(bar.min, vec2(bar.width() * s.max(0.02), bar.height())), 3.0, col);
                if compare {
                    p.text(pos2(c.max.x - 8.0, bar_y + 3.5), Align2::RIGHT_CENTER, format!("Sharpness {:.0}%", s * 100.0), FontId::proportional(12.0), theme::text_dim());
                }
            }
            None if compare => {
                p.text(pos2(c.min.x + 6.0, bar_y + 3.5), Align2::LEFT_CENTER, "Sharpness unknown: run Choose Best Photos", FontId::proportional(12.0), theme::text_dim());
            }
            None => {}
        }
        if compare {
            // Why culling rated it as it did, and where the camera focused.
            let reason = match &t.verdict {
                Some((v, n)) if !v.reasons.is_empty() => v.reasons.join(", "),
                Some((v, n)) if v.best && *n > 1 => format!("Best frame of {n}"),
                Some(_) => "No problems found".into(),
                None => "Not analysed yet".into(),
            };
            p.text(c.min + vec2(6.0, 28.0), Align2::LEFT_CENTER, reason, FontId::proportional(12.0), theme::text_dim());
        }
    }

    /// The row of face close-ups under a photo.
    fn cmp_faces_row(&self, ui: &egui::Ui, t: &Tile, compare: bool) {
        let s = t.strip;
        let p = ui.painter_at(s);
        let note = |m: &str| {
            p.text(s.min + vec2(8.0, s.height() / 2.0), Align2::LEFT_CENTER, m, FontId::proportional(12.0), theme::text_dim());
        };
        match self.cmp.face_state.get(&t.rec.id) {
            None | Some(FaceState::Pending) => note("Finding faces…"),
            Some(FaceState::Unavailable) => note("Face models are not installed"),
            Some(FaceState::Ready(v)) if v.is_empty() => note("No faces found"),
            Some(FaceState::Ready(v)) => {
                let side = (s.height() - 6.0).max(24.0).min(s.width());
                let fit = ((s.width() + 4.0) / (side + 4.0)).floor().max(1.0) as usize;
                let shown = if v.len() > fit { fit.saturating_sub(1).max(1) } else { v.len() };
                let total = shown as f32 * (side + 4.0) - 4.0;
                let mut x = s.min.x + if v.len() <= fit { ((s.width() - total) / 2.0).max(4.0) } else { 4.0 };
                for f in v.iter().take(shown) {
                    let r = Rect::from_min_size(pos2(x, s.min.y + 3.0), vec2(side, side));
                    p.image(f.tex.id(), r, UV, Color32::WHITE);
                    if f.closed {
                        p.rect_stroke(r, 3.0, egui::Stroke::new(2.5, theme::RED), egui::StrokeKind::Inside);
                    }
                    let tag = match (f.closed, f.smiling) {
                        (true, _) => Some(("Eyes closed", theme::RED)),
                        (false, true) => Some(("Smiling", theme::GREEN)),
                        _ => None,
                    };
                    if let Some((txt, col)) = tag {
                        if side >= 70.0 || compare {
                            pill(&p, r.left_bottom() + vec2(5.0, -20.0), false, txt, col);
                        } else {
                            p.circle_filled(r.right_top() + vec2(-7.0, 7.0), 4.0, col);
                        }
                    }
                    x += side + 4.0;
                }
                if v.len() > shown {
                    p.text(pos2(x + 4.0, s.center().y), Align2::LEFT_CENTER, format!("+{}", v.len() - shown), FontId::proportional(13.0), theme::text_dim());
                }
            }
        }
    }

    /// Asks for what the tiles need: the preview for each (the focused photo first), and the
    /// full-resolution picture for tiles zoomed in beyond it. Drops what is no longer shown.
    fn cmp_request_images(&mut self, tiles: &[Tile], big: bool) {
        let ids: Vec<i64> = tiles.iter().map(|t| t.rec.id).collect();
        let focus = self.cmp.focus;
        let mut order: Vec<&Tile> = tiles.iter().collect();
        order.sort_by_key(|t| Some(t.rec.id) != focus);
        for t in &order {
            let id = t.rec.id;
            if t.rec.is_video() {
                continue;
            }
            let urgent = Some(id) == focus;
            if big {
                if !self.displays.contains_key(&id) {
                    self.loader.want(id, Kind::Display, source(&t.rec), urgent);
                }
            } else if !self.cmp.tiles.contains_key(&id) {
                self.loader.want(id, Kind::Tile, source(&t.rec), urgent);
            }
        }
        if big {
            self.displays.retain(|id, _| ids.contains(id));
            self.cmp.tiles.clear();
        } else {
            self.cmp.tiles.retain(|id, _| ids.contains(id));
            self.displays.retain(|id, _| ids.contains(id));
        }
        // Full resolution where the zoom asks for more pixels than the preview has.
        let want: Vec<i64> = order
            .iter()
            .filter(|t| {
                let Some(x) = self.cmp.xf(t.rec.id) else { return false };
                let have = if big { self.displays.get(&t.rec.id) } else { self.cmp.tiles.get(&t.rec.id) };
                have.is_some_and(|h| t.native.x * x.scale > h.resolution_vec2().x * 1.02)
            })
            .map(|t| t.rec.id)
            .take(FULL_CAP)
            .collect();
        for t in order.iter().filter(|t| want.contains(&t.rec.id)) {
            if !self.cmp.full.iter().any(|(i, _)| *i == t.rec.id) {
                self.loader.want(t.rec.id, Kind::Full, source(&t.rec), Some(t.rec.id) == focus);
            }
        }
        self.cmp.full.retain(|(id, _)| ids.contains(id));
        while self.cmp.full.len() > FULL_CAP {
            match self.cmp.full.iter().position(|(id, _)| !want.contains(id)) {
                Some(i) => drop(self.cmp.full.remove(i)),
                None => break,
            }
        }
        // Zoomed out again: the big pictures go.
        if self.cmp.shared.is_none() && self.cmp.own.is_empty() {
            self.cmp.full.clear();
        }
    }

    // ---------------------------------------------------------------- screenshot test

    /// TSEVA_SCREENSHOT_VIEW=compare|compare-zoom|compare-faces|survey|survey-zoom|survey-faces,
    /// each with an optional -cull (measures sharpness and eyes first).
    pub(super) fn cmp_screenshot(&mut self, mode: &str, frame: u32) -> Option<bool> {
        if !(mode.starts_with("compare") || mode.starts_with("survey")) {
            return None;
        }
        let (cull, faces, zoom) = (mode.contains("cull"), mode.contains("faces"), mode.contains("zoom"));
        if !self.cmp.shot_started {
            if frame < 5 || self.import.is_some() || self.selected.is_none() {
                return Some(false);
            }
            self.cmp.shot_started = true;
            if cull {
                self.start_analysis();
            }
            if mode.starts_with("survey") {
                let n: usize = std::env::var("TSEVA_SURVEY_N").ok().and_then(|v| v.parse().ok()).unwrap_or(12);
                let ids: Vec<i64> = self.visible.iter().take(n).map(|&i| self.records[i].id).collect();
                self.selected = ids.first().copied();
                self.also = ids.iter().skip(1).copied().collect();
                self.open_survey();
            } else {
                self.open_compare();
            }
            self.cmp.faces = faces;
            if zoom {
                self.cmp.zoom_req = Some(ZoomRequest::To(1.0));
            }
            return Some(false);
        }
        if !self.in_compare_views() {
            return Some(false);
        }
        let ids = self.cmp_ids();
        let big = self.view == View::Compare || ids.len() <= BIG_TILES;
        let loaded = ids.iter().all(|id| if big { self.displays.contains_key(id) } else { self.cmp.tiles.contains_key(id) });
        let analysed = !cull || (self.analyzer.is_none() && !self.groups.is_empty() && !self.groups_dirty);
        let faces_ready = !faces || ids.iter().all(|id| matches!(self.cmp.face_state.get(id), Some(FaceState::Ready(_) | FaceState::Unavailable)));
        let zoomed = !zoom || ids.iter().take(FULL_CAP).all(|id| self.cmp.full.iter().any(|(i, _)| i == id));
        Some(loaded && analysed && faces_ready && zoomed && frame > 30)
    }
}

/// Finds the faces of a photo and makes a close-up of each (left to right): the pixels,
/// whether the eyes are closed, whether it smiles.
fn find_faces(m: &tseva_ai::Models, src: &Source) -> Vec<(image::RgbaImage, bool, bool)> {
    let Ok(rgba) = tseva_preview::load_display(src, 2400) else { return Vec::new() };
    let rgb = image::DynamicImage::ImageRgba8(rgba).to_rgb8();
    let Ok(mut faces) = m.faces(&rgb) else { return Vec::new() };
    let long = rgb.width().max(rgb.height()) as f32;
    // Tiny faces are no use for judging an expression.
    faces.retain(|f| f.eye_distance() >= long / 160.0);
    faces.sort_by(|a, b| a.bbox.x.total_cmp(&b.bbox.x));
    faces.truncate(MAX_FACES);
    faces
        .iter()
        .map(|f| {
            let crop = tseva_ai::FaceRecognizer::closeup(&rgb, &f.points, 192);
            (image::DynamicImage::ImageRgb8(crop).to_rgba8(), f.eyes_closed(), f.smiling())
        })
        .collect()
}
