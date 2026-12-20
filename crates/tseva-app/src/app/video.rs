//! Videos in the View tab. They sit in the grid beside the photos (a frame from about 10% in,
//! with their length and a play mark), and play in the single-photo view: play/pause (Space
//! or a click on the picture), a scrubber, the time, frame steps (, and .), mute (M) and
//! volume. Rating, flags, labels, keywords, collections and export as the original file work
//! as for photos. Videos are never edited: the Edit tab and the Develop-only commands are off
//! for them, and culling leaves them out. Decoding runs on the player's own thread
//! (tseva_raw::video), on the graphics card when it can.

use eframe::egui::{self, pos2, vec2, Align2, Color32, ColorImage, FontId, Rect, Sense, Shape, Stroke, TextureHandle, TextureOptions};
use tseva_catalog::{Flag, ImageRecord};
use tseva_raw::video::{Cmd, Player};

use super::{fit, source, stars, view_menus, Kind, TsevaApp, View, UV};
use crate::theme;

/// Shown where editing is offered but a video is selected.
pub(super) const NO_EDIT: &str = "Videos can be played, rated and organised, but not edited";

/// What the keys and buttons ask of the video being shown.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum VideoCmd {
    PlayPause,
    /// One frame forward (+1) or back (-1).
    Step(i32),
    Mute,
}

/// The video open in the single-photo view.
pub(super) struct VideoView {
    id: i64,
    player: Player,
    tex: Option<TextureHandle>,
    seq: u64,
    /// The scrubber's position while it is being dragged, and whether to play on release.
    scrub: Option<f64>,
    resume: bool,
    sent: f64,
}

/// Volume and mute, kept for the session (egui memory).
fn sound(ctx: &egui::Context) -> (f32, bool) {
    ctx.data(|d| d.get_temp(egui::Id::unique("tseva_video_sound"))).unwrap_or((1.0, false))
}

fn set_sound(ctx: &egui::Context, v: (f32, bool)) {
    ctx.data_mut(|d| d.insert_temp(egui::Id::unique("tseva_video_sound"), v));
}

/// 75.4 → "1:15"; past an hour "1:02:03".
pub(super) fn fmt_time(s: f64) -> String {
    let t = s.max(0.0) as u64;
    if t >= 3600 {
        format!("{}:{:02}:{:02}", t / 3600, t / 60 % 60, t % 60)
    } else {
        format!("{}:{:02}", t / 60, t % 60)
    }
}

fn play_glyph(p: &egui::Painter, c: egui::Pos2, r: f32, col: Color32) {
    p.add(Shape::convex_polygon(vec![c + vec2(-0.6 * r, -r), c + vec2(r, 0.0), c + vec2(-0.6 * r, r)], col, Stroke::NONE));
}

fn pause_glyph(p: &egui::Painter, c: egui::Pos2, r: f32, col: Color32) {
    for dx in [-0.45 * r, 0.45 * r] {
        p.rect_filled(Rect::from_center_size(c + vec2(dx, 0.0), vec2(0.42 * r, 2.0 * r)), 1.0, col);
    }
}

/// A frame step: a bar and a triangle pointing `dir`.
fn step_glyph(p: &egui::Painter, c: egui::Pos2, r: f32, dir: f32, col: Color32) {
    let tip = c + vec2(0.5 * r * dir, 0.0);
    p.add(Shape::convex_polygon(vec![c + vec2(-0.6 * r * dir, -0.8 * r), tip, c + vec2(-0.6 * r * dir, 0.8 * r)], col, Stroke::NONE));
    p.rect_filled(Rect::from_center_size(c + vec2(0.75 * r * dir, 0.0), vec2(0.3 * r, 1.6 * r)), 0.5, col);
}

fn speaker_glyph(p: &egui::Painter, c: egui::Pos2, r: f32, muted: bool, col: Color32) {
    let o = c - vec2(0.35 * r, 0.0);
    p.add(Shape::convex_polygon(
        vec![o + vec2(-0.7 * r, -0.35 * r), o + vec2(-0.2 * r, -0.35 * r), o + vec2(0.35 * r, -0.85 * r), o + vec2(0.35 * r, 0.85 * r), o + vec2(-0.2 * r, 0.35 * r), o + vec2(-0.7 * r, 0.35 * r)],
        col,
        Stroke::NONE,
    ));
    let st = Stroke::new(1.5, col);
    if muted {
        let x = c + vec2(0.75 * r, 0.0);
        p.line_segment([x + vec2(-0.3 * r, -0.3 * r), x + vec2(0.3 * r, 0.3 * r)], st);
        p.line_segment([x + vec2(-0.3 * r, 0.3 * r), x + vec2(0.3 * r, -0.3 * r)], st);
    } else {
        for k in [0.55f32, 0.95] {
            let pts: Vec<egui::Pos2> = (0..=8).map(|i| {
                let a = -0.8 + 1.6 * i as f32 / 8.0;
                o + vec2(0.35 * r + k * r * a.cos(), k * r * a.sin())
            }).collect();
            p.add(Shape::line(pts, st));
        }
    }
}

/// A round control button drawing `glyph`; returns whether it was clicked.
fn glyph_button(ui: &mut egui::Ui, tip: &str, glyph: impl FnOnce(&egui::Painter, egui::Pos2, Color32)) -> bool {
    let (rect, resp) = ui.allocate_exact_size(vec2(30.0, 30.0), Sense::click());
    let p = ui.painter_at(rect);
    if resp.hovered() {
        p.circle_filled(rect.center(), 14.0, Color32::from_white_alpha(28));
    }
    glyph(&p, rect.center(), Color32::WHITE);
    resp.on_hover_text(tip).clicked()
}

/// The length and a play mark on a video's grid thumbnail (bottom right of the picture).
pub(super) fn grid_badge(p: &egui::Painter, photo: Rect, r: &ImageRecord) {
    let text = if r.duration > 0.0 { fmt_time(r.duration as f64) } else { "Video".into() };
    let g = p.layout_no_wrap(text, FontId::proportional(11.0), Color32::WHITE);
    let size = g.size() + vec2(26.0, 6.0);
    let rect = Rect::from_min_size(photo.right_bottom() - size - vec2(6.0, 6.0), size);
    p.rect_filled(rect, size.y / 2.0, Color32::from_black_alpha(170));
    play_glyph(p, pos2(rect.min.x + 10.0, rect.center().y), 4.5, Color32::WHITE);
    p.galley(pos2(rect.min.x + 18.0, rect.center().y - g.size().y / 2.0), g, Color32::WHITE);
}

impl TsevaApp {
    /// Whether photo `id` (in the folder or collection shown) is a video.
    pub(super) fn is_video_id(&self, id: i64) -> bool {
        self.records.iter().find(|r| r.id == id).is_some_and(|r| r.is_video())
    }

    pub(super) fn selected_is_video(&self) -> bool {
        self.selected_pos().and_then(|p| self.record_at(p)).is_some_and(|r| r.is_video())
    }

    /// Every frame: playback stops when its video is no longer shown, and the Edit view
    /// never opens a video (stepping onto one there goes to View).
    pub(super) fn video_upkeep(&mut self) {
        if self.view == View::Develop && self.selected_is_video() {
            self.commit_develop();
            self.view = View::Loupe;
            self.status = NO_EDIT.into();
        }
        if self.video.as_ref().is_some_and(|v| self.view != View::Loupe || self.selected != Some(v.id)) {
            self.video = None;
        }
    }

    pub(super) fn video_command(&mut self, c: VideoCmd) {
        let Some(v) = &self.video else { return };
        match c {
            VideoCmd::PlayPause => {
                let playing = v.player.state.lock().unwrap().playing;
                v.player.send(if playing { Cmd::Pause } else { Cmd::Play });
            }
            VideoCmd::Step(n) => v.player.send(Cmd::Step(n)),
            VideoCmd::Mute => {
                let (vol, muted) = sound(&self.egui_ctx);
                set_sound(&self.egui_ctx, (vol, !muted));
                v.player.send(Cmd::Mute(!muted));
            }
        }
    }

    /// Dims the Edit segment of the Import | View | Edit switch while a video is selected.
    pub(super) fn video_edit_tab_hint(&self, ui: &egui::Ui, control: Rect) {
        if self.view == View::Import || !self.selected_is_video() {
            return;
        }
        let w = ui.painter().layout_no_wrap("Edit".into(), FontId::proportional(13.0), Color32::WHITE).size().x + 28.0;
        let seg = Rect::from_min_max(pos2(control.max.x - 2.0 - w, control.min.y + 2.0), pos2(control.max.x - 2.0, control.max.y - 2.0));
        ui.painter().rect_filled(seg, 6.0, theme::panel().gamma_multiply(0.65));
        ui.interact(seg, egui::Id::unique("video_edit_hint"), Sense::hover()).on_hover_text(NO_EDIT);
    }

    /// Screenshot test hook (TSEVA_SCREENSHOT_VIEW=video): selects the first video.
    pub(super) fn video_screenshot_setup(&mut self, mode: &str, frame: u32) {
        if mode == "video" && frame == 4 {
            if let Some(p) = (0..self.visible.len()).find(|&p| self.record_at(p).is_some_and(|r| r.is_video())) {
                self.select_pos(p);
            }
        }
    }

    /// The single-photo view for a video: the picture, the controls under it, and the
    /// name card.
    pub(super) fn video_loupe(&mut self, ui: &mut egui::Ui, r: &ImageRecord) {
        let ctx = ui.ctx().clone();
        self.zoom_request = None;
        self.zoomed = false;
        let area = ui.available_rect_before_wrap();
        if self.video.as_ref().map(|v| v.id) != Some(r.id) {
            let edge = ((area.width().max(area.height()) * ctx.pixels_per_point()) as u32).clamp(640, 2560);
            let c2 = ctx.clone();
            let player = Player::open(&r.path, edge, Box::new(move || c2.request_repaint()));
            let (vol, muted) = sound(&ctx);
            player.send(Cmd::Volume(vol));
            player.send(Cmd::Mute(muted));
            self.video = Some(VideoView { id: r.id, player, tex: None, seq: 0, scrub: None, resume: false, sent: -1.0 });
        }
        // The poster frame (from the loader) shows until the player's first frame arrives.
        if !self.displays.contains_key(&r.id) && !self.failed.contains_key(&r.id) {
            self.loader.want(r.id, Kind::Display, source(r), true);
        }
        let v = self.video.as_mut().unwrap();
        let (frame, playing, time, duration, fps, error) = {
            let mut s = v.player.state.lock().unwrap();
            let f = if s.seq != v.seq {
                v.seq = s.seq;
                s.frame.take()
            } else {
                None
            };
            (f, s.playing, s.time, s.duration.max(r.duration as f64), s.fps.max(1.0), s.error.clone())
        };
        if let Some(f) = frame {
            let img = ColorImage::from_rgba_unmultiplied([f.width as usize, f.height as usize], &f.rgba);
            match &mut v.tex {
                Some(t) if t.resolution() == [f.width as usize, f.height as usize] => t.set(img, TextureOptions::LINEAR),
                _ => v.tex = Some(ctx.load_texture(format!("video-{}", r.id), img, TextureOptions::LINEAR)),
            }
        }

        let bar_h = 46.0;
        let pic = Rect::from_min_max(area.min, pos2(area.max.x, area.max.y - bar_h - 4.0));
        let resp = ui.allocate_rect(pic, Sense::click());
        let p = ui.painter_at(pic);
        let mut cmds: Vec<VideoCmd> = Vec::new();
        let tex = v.tex.as_ref().or(self.displays.get(&r.id)).or(self.thumbs.get(&r.id));
        if let Some(t) = tex {
            p.image(t.id(), fit(t.resolution_vec2(), pic.shrink(4.0)), UV, Color32::WHITE);
        }
        if let Some(e) = error.as_ref().or(self.failed.get(&r.id)) {
            let g = p.layout(format!("Cannot play this video: {e}"), FontId::proportional(14.0), Color32::WHITE, pic.width() * 0.7);
            let at = pic.center() - g.size() / 2.0;
            p.rect_filled(Rect::from_min_size(at - vec2(14.0, 10.0), g.size() + vec2(28.0, 20.0)), 8.0, Color32::from_black_alpha(170));
            p.galley(at, g, Color32::WHITE);
        } else if tex.is_none() {
            p.text(pic.center(), Align2::CENTER_CENTER, "Loading…", FontId::proportional(15.0), Color32::GRAY);
        } else if !playing && v.scrub.is_none() {
            // A soft play button in the middle while paused.
            p.circle_filled(pic.center(), 30.0, Color32::from_black_alpha(110));
            play_glyph(&p, pic.center() + vec2(3.0, 0.0), 13.0, Color32::WHITE);
        }
        if resp.clicked() {
            cmds.push(VideoCmd::PlayPause);
        }

        // Controls: play, frame steps, time, scrubber, mute and volume, on a dark bar.
        let bar = Rect::from_min_max(pos2(area.min.x, area.max.y - bar_h), area.max);
        ui.painter().rect_filled(bar, 10.0, Color32::from_rgb(30, 30, 32));
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(bar.shrink2(vec2(10.0, 8.0))).layout(egui::Layout::left_to_right(egui::Align::Center)));
        let cui = &mut child;
        cui.spacing_mut().item_spacing.x = 6.0;
        let (vol, muted) = sound(&ctx);
        if glyph_button(cui, if playing { "Pause (Space)" } else { "Play (Space)" }, |p, c, col| if playing { pause_glyph(p, c, 7.0, col) } else { play_glyph(p, c + vec2(1.5, 0.0), 8.0, col) }) {
            cmds.push(VideoCmd::PlayPause);
        }
        if glyph_button(cui, "Previous frame (,)", |p, c, col| step_glyph(p, c, 7.0, -1.0, col)) {
            cmds.push(VideoCmd::Step(-1));
        }
        if glyph_button(cui, "Next frame (.)", |p, c, col| step_glyph(p, c, 7.0, 1.0, col)) {
            cmds.push(VideoCmd::Step(1));
        }
        let shown = v.scrub.unwrap_or(time);
        let label = format!("{} / {}", fmt_time(shown), fmt_time(duration));
        cui.add_sized(vec2(92.0, 20.0), egui::Label::new(egui::RichText::new(label).color(Color32::from_gray(225)).monospace()));
        // Scrubber.
        let width = (cui.available_width() - 140.0).max(60.0);
        let (rect, sresp) = cui.allocate_exact_size(vec2(width, 24.0), Sense::click_and_drag());
        let sp = cui.painter_at(rect.expand(8.0));
        let track = Rect::from_center_size(rect.center(), vec2(rect.width(), 4.0));
        let frac = if duration > 0.0 { (shown / duration).clamp(0.0, 1.0) as f32 } else { 0.0 };
        sp.rect_filled(track, 2.0, Color32::from_gray(80));
        sp.rect_filled(Rect::from_min_max(track.min, pos2(track.min.x + track.width() * frac, track.max.y)), 2.0, theme::ACCENT);
        let knob = pos2(track.min.x + track.width() * frac, track.center().y);
        sp.circle_filled(knob, if sresp.hovered() || sresp.dragged() { 7.0 } else { 5.5 }, Color32::WHITE);
        let at_pointer = |pos: egui::Pos2| ((pos.x - track.min.x) / track.width()).clamp(0.0, 1.0) as f64 * duration;
        if let Some(pos) = sresp.hover_pos() {
            sresp.clone().on_hover_text_at_pointer(fmt_time(at_pointer(pos)));
        }
        if sresp.drag_started() {
            v.resume = playing;
            if playing {
                v.player.send(Cmd::Pause);
            }
        }
        if sresp.dragged() || sresp.clicked() {
            if let Some(pos) = sresp.interact_pointer_pos() {
                let t = at_pointer(pos);
                v.scrub = Some(t);
                // While dragging: the nearest key frame, at most once per frame's time.
                if sresp.dragged() && (t - v.sent).abs() >= 1.0 / fps {
                    v.player.send(Cmd::Seek { time: t, exact: false });
                    v.sent = t;
                }
            }
        }
        if sresp.drag_stopped() || sresp.clicked() {
            if let Some(t) = v.scrub.take() {
                v.player.send(Cmd::Seek { time: t, exact: true });
                v.sent = -1.0;
                if std::mem::take(&mut v.resume) {
                    v.player.send(Cmd::Play);
                }
            }
        }
        // Mute and volume.
        if glyph_button(cui, if muted { "Sound on (M)" } else { "Mute (M)" }, |p, c, col| speaker_glyph(p, c, 7.0, muted || vol == 0.0, col)) {
            cmds.push(VideoCmd::Mute);
        }
        let mut vv = vol;
        cui.spacing_mut().slider_width = 80.0;
        let vs = cui.add(egui::Slider::new(&mut vv, 0.0..=1.0).show_value(false)).on_hover_text("Volume");
        if vs.changed() {
            set_sound(&ctx, (vv, false));
            v.player.send(Cmd::Volume(vv));
            if muted {
                v.player.send(Cmd::Mute(false));
            }
        }

        // Name card, as for photos, with the length.
        let mut text = format!("{}   {}   {}", r.file_name, fmt_time(duration), stars(r.rating));
        match r.flag {
            Flag::Pick => text += "   Pick",
            Flag::Rejected => text += "   Rejected",
            Flag::None => {}
        }
        let p = ui.painter_at(area);
        let g = p.layout_no_wrap(text, FontId::proportional(14.0), Color32::WHITE);
        let at = area.left_top() + vec2(12.0, 10.0);
        p.rect_filled(Rect::from_min_size(at, g.size() + vec2(20.0, 10.0)), 6.0, Color32::from_black_alpha(130));
        p.galley(at + vec2(10.0, 5.0), g, Color32::WHITE);

        // Right-click: the View menu, with Edit turned off.
        let state = view_menus::ViewState { rating: r.rating, flag: r.flag, info: self.show_info, focus: self.focus.on, video: true };
        resp.context_menu(|ui| self.menu_actions.extend(view_menus::view_menu(ui, &state)));
        for c in cmds {
            self.video_command(c);
        }
        if playing {
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times() {
        assert_eq!(fmt_time(0.0), "0:00");
        assert_eq!(fmt_time(75.4), "1:15");
        assert_eq!(fmt_time(3723.0), "1:02:03");
    }
}

/// Number of camera models LibRaw can decode (read once).
pub fn camera_count() -> usize {
    static N: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *N.get_or_init(|| tseva_raw::supported_cameras().len())
}

impl TsevaApp {
    /// "About TSEVA" submenu in the catalog menu: version and camera support.
    pub(crate) fn about_menu(&mut self, ui: &mut egui::Ui) {
        ui.menu_button("About TSEVA", |ui| {
            ui.label(egui::RichText::new(format!("TSEVA {}", env!("CARGO_PKG_VERSION"))).color(theme::text()));
            ui.label(egui::RichText::new("Tone · Saturation · Exposure · Vision · Adjustment").color(theme::text_dim()));
            ui.label(egui::RichText::new(format!("Supports {} cameras", camera_count())).color(theme::text_dim()));
            ui.label(egui::RichText::new("RAW from Sony, Canon, Nikon, Fujifilm, OM System, Panasonic, Pentax and more").color(theme::text_dim()));
            ui.label(egui::RichText::new("DNG, JPEG, PNG, TIFF, HEIC and video (MP4, MOV, AVI, MTS, MKV)").color(theme::text_dim()));
            ui.separator();
            if ui.button("Check for Updates…").on_hover_text("Looks for a newer TSEVA on GitHub, only when you ask").clicked() {
                self.updates_open = true;
                ui.close();
            }
            if ui.button("Extensions…").on_hover_text("Add or remove Magnets").clicked() {
                self.ext_open = true;
                ui.close();
            }
            if ui.button("Buy Me a Coffee…").on_hover_text("TSEVA is free. Support it (opens your browser)").clicked() {
                super::open_coffee_page();
                ui.close();
            }
        });
    }
}
