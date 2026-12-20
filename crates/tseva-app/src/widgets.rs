//! TSEVA's own controls: drawn icons, icon buttons, a segmented control, thin pro sliders
//! with coloured tracks, collapsible section headers and the histogram.
//! Everything is a few painter calls per frame: no textures, no extra cost.

use crate::theme;
use eframe::egui::{
    self, epaint::Mesh, pos2, vec2, Align2, Color32, FontId, Pos2, Rect, Response, Sense, Shape, Stroke, Ui,
};

#[derive(Clone, Copy, PartialEq)]
pub enum Icon {
    Undo,
    Redo,
    Flag,
    FlagReject,
    Folder,
    Grid,
    Single,
    Compare,
    /// Two photos side by side (the Compare view).
    Side,
    /// Several photos tiled (the Survey view).
    Survey,
    Fit,
    Plus,
    Minus,
    Eyedropper,
    Focus,
    Split,
    Clipping,
}

/// Draws an icon centred in `r` (designed on a 16 px grid).
pub fn paint_icon(p: &egui::Painter, r: Rect, icon: Icon, c: Color32) {
    let s = r.width().min(r.height()) / 16.0;
    let o = r.center() - vec2(8.0, 8.0) * s;
    let at = |x: f32, y: f32| o + vec2(x, y) * s;
    let st = Stroke::new(1.5 * s.max(1.0), c);
    match icon {
        Icon::Undo | Icon::Redo => {
            let flip = |x: f32| if icon == Icon::Redo { 16.0 - x } else { x };
            // A U-turn arrow: line along the top, curving down and back along the bottom.
            let mut pts = vec![at(flip(3.0), 5.0)];
            for i in 0..=12 {
                let a = -std::f32::consts::FRAC_PI_2 + std::f32::consts::PI * i as f32 / 12.0;
                pts.push(at(flip(9.5 + 3.5 * a.cos()), 8.5 + 3.5 * a.sin()));
            }
            pts.push(at(flip(5.0), 12.0));
            p.add(Shape::line(pts, st));
            p.add(Shape::line(vec![at(flip(5.5), 2.5), at(flip(3.0), 5.0), at(flip(5.5), 7.5)], st));
        }
        Icon::Flag | Icon::FlagReject => {
            p.line_segment([at(4.0, 2.0), at(4.0, 14.5)], st);
            let flag = vec![at(4.0, 2.5), at(12.5, 2.5), at(10.5, 5.5), at(12.5, 8.5), at(4.0, 8.5)];
            if icon == Icon::Flag {
                p.add(Shape::convex_polygon(vec![at(4.0, 2.5), at(12.5, 2.5), at(10.5, 5.5), at(4.0, 5.5)], c, Stroke::NONE));
                p.add(Shape::convex_polygon(vec![at(4.0, 5.5), at(10.5, 5.5), at(12.5, 8.5), at(4.0, 8.5)], c, Stroke::NONE));
            } else {
                p.add(Shape::closed_line(flag, st));
                p.line_segment([at(10.0, 10.5), at(14.0, 14.5)], st);
                p.line_segment([at(14.0, 10.5), at(10.0, 14.5)], st);
            }
        }
        Icon::Folder => {
            let body = Rect::from_min_max(at(1.5, 4.5), at(14.5, 13.5));
            p.rect_stroke(body, 2.0 * s, st, egui::StrokeKind::Middle);
            p.add(Shape::line(vec![at(1.5, 6.0), at(1.5, 3.0), at(6.0, 3.0), at(7.5, 4.5)], st));
        }
        Icon::Grid => {
            for (x, y) in [(2.0, 2.0), (9.0, 2.0), (2.0, 9.0), (9.0, 9.0)] {
                p.rect_filled(Rect::from_min_size(at(x, y), vec2(5.0, 5.0) * s), 1.0 * s, c);
            }
        }
        Icon::Single => {
            p.rect_filled(Rect::from_min_max(at(2.0, 3.0), at(14.0, 13.0)), 1.5 * s, c);
        }
        Icon::Compare => {
            let full = Rect::from_min_max(at(1.5, 3.0), at(14.5, 13.0));
            p.rect_stroke(full, 1.5 * s, st, egui::StrokeKind::Middle);
            p.rect_filled(Rect::from_min_max(at(1.5, 3.0), at(8.0, 13.0)), 1.5 * s, c);
        }
        Icon::Side => {
            for x in [1.5, 8.5] {
                p.rect_stroke(Rect::from_min_max(at(x, 3.0), at(x + 6.0, 13.0)), 1.0 * s, st, egui::StrokeKind::Middle);
            }
        }
        Icon::Survey => {
            for (x, y, w, h) in [(1.5, 2.5, 6.0, 5.0), (8.5, 2.5, 6.0, 5.0), (1.5, 9.0, 4.0, 4.5), (6.0, 9.0, 4.0, 4.5), (10.5, 9.0, 4.0, 4.5)] {
                p.rect_stroke(Rect::from_min_size(at(x, y), vec2(w, h) * s), 1.0 * s, st, egui::StrokeKind::Middle);
            }
        }
        Icon::Fit => {
            for (a, b, cc) in [
                ((2.0, 6.0), (2.0, 2.0), (6.0, 2.0)),
                ((10.0, 2.0), (14.0, 2.0), (14.0, 6.0)),
                ((14.0, 10.0), (14.0, 14.0), (10.0, 14.0)),
                ((6.0, 14.0), (2.0, 14.0), (2.0, 10.0)),
            ] {
                p.add(Shape::line(vec![at(a.0, a.1), at(b.0, b.1), at(cc.0, cc.1)], st));
            }
        }
        Icon::Plus => {
            p.line_segment([at(3.0, 8.0), at(13.0, 8.0)], st);
            p.line_segment([at(8.0, 3.0), at(8.0, 13.0)], st);
        }
        Icon::Minus => {
            p.line_segment([at(3.0, 8.0), at(13.0, 8.0)], st);
        }
        Icon::Split => {
            // A frame with a divider and its handle.
            p.rect_stroke(Rect::from_min_max(at(1.5, 3.0), at(14.5, 13.0)), 1.5 * s, st, egui::StrokeKind::Middle);
            p.line_segment([at(8.0, 1.0), at(8.0, 15.0)], st);
            p.circle_filled(at(8.0, 8.0), 2.2 * s, c);
        }
        Icon::Clipping => {
            // Two warning triangles: shadows (left) and highlights (right).
            p.add(egui::Shape::convex_polygon(vec![at(1.5, 12.0), at(6.5, 12.0), at(4.0, 5.0)], egui::Color32::TRANSPARENT, st));
            p.add(egui::Shape::convex_polygon(vec![at(9.5, 12.0), at(14.5, 12.0), at(12.0, 5.0)], c, egui::Stroke::NONE));
        }
        Icon::Focus => {
            p.rect_stroke(Rect::from_min_max(at(3.0, 4.0), at(13.0, 12.0)), 1.0, st, egui::StrokeKind::Middle);
            p.circle_filled(at(8.0, 8.0), 1.6 * s, c);
        }
        Icon::Eyedropper => {
            p.line_segment([at(3.0, 13.0), at(9.5, 6.5)], st);
            p.line_segment([at(8.0, 5.0), at(11.0, 8.0)], st);
            p.circle_stroke(at(11.5, 4.5), 2.2, st);
        }
    }
}

/// A 28×28 borderless icon button. `active` shows it as switched on.
pub fn icon_button(ui: &mut Ui, icon: Icon, tip: &str, active: bool, color: Option<Color32>) -> Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(28.0, 26.0), Sense::click());
    let enabled = ui.is_enabled();
    let p = ui.painter_at(rect);
    if active {
        p.rect_filled(rect, 6.0, theme::ui(Color32::from_rgb(72, 72, 76)));
    } else if resp.hovered() && enabled {
        p.rect_filled(rect, 6.0, theme::ui(Color32::from_rgb(52, 52, 55)));
    }
    let base = color.unwrap_or(if active { theme::text() } else { theme::text_dim() });
    let c = if enabled { base } else { base.gamma_multiply(0.35) };
    paint_icon(&p, Rect::from_center_size(rect.center(), vec2(16.0, 16.0)), icon, c);
    resp.on_hover_text(tip)
}

/// Apple-style segmented control. Returns true when the selection changed.
pub fn segmented(ui: &mut Ui, selected: &mut usize, labels: &[&str]) -> bool {
    let font = FontId::proportional(13.0);
    let widths: Vec<f32> = labels
        .iter()
        .map(|l| ui.painter().layout_no_wrap((*l).to_owned(), font.clone(), Color32::WHITE).size().x + 28.0)
        .collect();
    let total = widths.iter().sum::<f32>() + 4.0;
    let (rect, _) = ui.allocate_exact_size(vec2(total, 28.0), Sense::hover());
    let p = ui.painter_at(rect);
    let (track, chosen) = theme::segment_colors();
    p.rect_filled(rect, 7.0, track);
    let mut x = rect.min.x + 2.0;
    let mut changed = false;
    for (i, (l, w)) in labels.iter().zip(&widths).enumerate() {
        let seg = Rect::from_min_size(pos2(x, rect.min.y + 2.0), vec2(*w, rect.height() - 4.0));
        let resp = ui.interact(seg, ui.scope_id().with(("seg", i, *l)), Sense::click());
        if *selected == i {
            p.rect_filled(seg.translate(vec2(0.0, 1.0)), 6.0, Color32::from_black_alpha(if theme::is_light() { 22 } else { 60 }));
            p.rect_filled(seg, 6.0, chosen);
        } else if resp.hovered() {
            p.rect_filled(seg, 6.0, theme::ui(Color32::from_rgb(56, 56, 60)));
        }
        let (col, f) = if *selected == i { (theme::text(), theme::semibold(13.0)) } else { (theme::text_dim(), font.clone()) };
        p.text(seg.center(), Align2::CENTER_CENTER, *l, f, col);
        if resp.clicked() && *selected != i {
            *selected = i;
            changed = true;
        }
        x += w;
    }
    changed
}

/// Full-width tabs (equal segments). Returns true when the choice changed.
pub fn tabs(ui: &mut Ui, selected: &mut usize, labels: &[&str]) -> bool {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 34.0), Sense::hover());
    let p = ui.painter_at(rect);
    let (track, chosen) = theme::segment_colors();
    p.rect_filled(rect, 8.0, track);
    let w = (rect.width() - 4.0) / labels.len() as f32;
    let mut changed = false;
    for (i, l) in labels.iter().enumerate() {
        let seg = Rect::from_min_size(pos2(rect.min.x + 2.0 + w * i as f32, rect.min.y + 2.0), vec2(w, rect.height() - 4.0));
        let resp = ui.interact(seg, ui.scope_id().with(("tab", i, *l)), Sense::click());
        if *selected == i {
            p.rect_filled(seg.translate(vec2(0.0, 1.0)), 7.0, Color32::from_black_alpha(if theme::is_light() { 22 } else { 70 }));
            p.rect_filled(seg, 7.0, chosen);
        } else if resp.hovered() {
            p.rect_filled(seg, 7.0, theme::ui(Color32::from_rgb(54, 54, 58)));
        }
        let (col, f) = if *selected == i { (theme::text(), theme::semibold(13.5)) } else { (theme::text_dim(), FontId::proportional(13.5)) };
        p.text(seg.center(), Align2::CENTER_CENTER, *l, f, col);
        if resp.clicked() && *selected != i {
            *selected = i;
            changed = true;
        }
    }
    changed
}

/// How a slider's track is drawn.
#[derive(Clone, Copy)]
pub enum Track<'a> {
    /// Plain track, filled from the default value to the knob.
    Plain,
    /// A colour gradient from left to right (white balance, saturation...).
    Gradient(&'a [Color32]),
}

pub const TEMP_TRACK: &[Color32] = &[Color32::from_rgb(64, 120, 230), Color32::from_rgb(200, 200, 200), Color32::from_rgb(235, 190, 60)];
pub const TINT_TRACK: &[Color32] = &[Color32::from_rgb(70, 190, 90), Color32::from_rgb(200, 200, 200), Color32::from_rgb(215, 80, 200)];
pub const SAT_TRACK: &[Color32] = &[Color32::from_rgb(128, 128, 128), Color32::from_rgb(230, 70, 60)];

/// One slider row: label · thin track with a round knob · value. Drag or click to set,
/// double-click to reset to `default`. Returns a response whose `changed()` is set on edits.
pub fn slider(
    ui: &mut Ui,
    label: &str,
    v: &mut f32,
    range: std::ops::RangeInclusive<f32>,
    default: f32,
    decimals: usize,
    track: Track<'_>,
) -> Response {
    let fmt = move |v: f32| if decimals == 0 { format!("{:+.0}", v) } else { format!("{:+.*}", decimals, v) };
    slider_fmt(ui, label, v, range, default, 10f32.powi(-(decimals as i32)), track, &fmt, &|v| format!("{:.*}", decimals, v))
}

/// [`slider`] with its own value text: `fmt` when changed, `fmt_default` at the default.
#[allow(clippy::too_many_arguments)]
pub fn slider_fmt(
    ui: &mut Ui,
    label: &str,
    v: &mut f32,
    range: std::ops::RangeInclusive<f32>,
    default: f32,
    step: f32,
    track: Track<'_>,
    fmt: &dyn Fn(f32) -> String,
    fmt_default: &dyn Fn(f32) -> String,
) -> Response {
    let w = ui.available_width();
    let (row, _) = ui.allocate_exact_size(vec2(w, 30.0), Sense::hover());
    let label_w = 92.0;
    let value_w = 46.0;
    let track_rect = Rect::from_min_max(pos2(row.min.x + label_w + 7.0, row.min.y), pos2(row.max.x - value_w - 7.0, row.max.y));
    // Sliders can share a label in one panel ("Amount", "Detail"): number repeats in drawing
    // order so each keeps its own id (a shared id left all but one of them dead).
    let base = ui.scope_id().with(("slider", label));
    let pass = ui.ctx().cumulative_pass_nr();
    let n = ui.ctx().data_mut(|d| {
        let e = d.get_temp_mut_or_default::<(u64, u32)>(base);
        if e.0 != pass {
            *e = (pass, 0);
        } else {
            e.1 += 1;
        }
        e.1
    });
    let id = base.with(n);
    let mut resp = ui.interact(track_rect.expand2(vec2(6.0, 0.0)), id, Sense::click_and_drag());
    let (lo, hi) = (*range.start(), *range.end());
    let to_x = |v: f32| track_rect.min.x + (v - lo) / (hi - lo) * track_rect.width();

    let old = *v;
    if resp.double_clicked() {
        *v = default;
    } else if let (true, Some(pos)) = (resp.dragged() || resp.clicked(), resp.interact_pointer_pos()) {
        let t = ((pos.x - track_rect.min.x) / track_rect.width()).clamp(0.0, 1.0);
        *v = ((lo + t * (hi - lo)) / step).round() * step;
    }
    if *v != old {
        resp.mark_changed();
    }

    let p = ui.painter_at(row.expand(4.0));
    let cy = row.center().y;
    let edited = (*v - default).abs() > 1e-6;
    p.text(pos2(row.min.x, cy), Align2::LEFT_CENTER, label, FontId::proportional(13.0), if edited { theme::text() } else { theme::text_dim() });
    let txt = if edited { fmt(*v) } else { fmt_default(default) };
    p.text(pos2(row.max.x, cy), Align2::RIGHT_CENTER, txt, FontId::proportional(13.0), if edited { theme::text() } else { theme::text_dim() });

    let bar = Rect::from_min_max(pos2(track_rect.min.x, cy - 1.5), pos2(track_rect.max.x, cy + 1.5));
    match track {
        Track::Plain => {
            p.rect_filled(bar, 1.5, theme::ui(Color32::from_rgb(70, 70, 74)));
            let (a, b) = (to_x(default), to_x(*v));
            if (a - b).abs() > 0.5 {
                p.rect_filled(Rect::from_min_max(pos2(a.min(b), bar.min.y), pos2(a.max(b), bar.max.y)), 1.5, theme::ui(Color32::from_rgb(170, 170, 176)));
            }
        }
        Track::Gradient(cols) => gradient_bar(&p, bar, cols),
    }
    // Tick at the default value, then the knob.
    p.line_segment([pos2(to_x(default), cy - 4.0), pos2(to_x(default), cy + 4.0)], Stroke::new(1.0, theme::ui(Color32::from_rgb(90, 90, 95))));
    let k = pos2(to_x(*v), cy);
    let r = if resp.hovered() || resp.dragged() { 7.0 } else { 6.0 };
    let light = theme::is_light();
    p.circle_filled(k + vec2(0.0, 1.0), r + 1.0, Color32::from_black_alpha(if light { 45 } else { 80 }));
    p.circle_filled(k, r, if light { Color32::WHITE } else { Color32::from_rgb(236, 236, 240) });
    if light {
        p.circle_stroke(k, r, Stroke::new(0.75, Color32::from_rgb(200, 200, 206)));
    }
    resp
}

fn gradient_bar(p: &egui::Painter, bar: Rect, cols: &[Color32]) {
    let mut mesh = Mesh::default();
    let n = cols.len().max(2) - 1;
    for (i, c) in cols.iter().enumerate() {
        let x = bar.min.x + bar.width() * i as f32 / n as f32;
        mesh.colored_vertex(pos2(x, bar.min.y), *c);
        mesh.colored_vertex(pos2(x, bar.max.y), *c);
        if i > 0 {
            let b = (i as u32) * 2;
            mesh.add_triangle(b - 2, b - 1, b);
            mesh.add_triangle(b - 1, b + 1, b);
        }
    }
    p.add(Shape::mesh(mesh));
}

/// A collapsible section header (chevron + title, optional controls on the right).
/// Returns whether the section is open; the state is remembered per title.
pub fn section(ui: &mut Ui, title: &str, right: impl FnOnce(&mut Ui)) -> bool {
    section_with(ui, title, true, right)
}

/// [`section`] that starts closed when `open_at_first` is false (the panels most people
/// rarely use, so the panel stays short). Open or closed is remembered.
pub fn section_with(ui: &mut Ui, title: &str, open_at_first: bool, right: impl FnOnce(&mut Ui)) -> bool {
    let id = egui::Id::unique(("section", title));
    let mut open = ui.data_mut(|d| *d.get_persisted_mut_or(id, open_at_first));
    ui.add_space(6.0);
    let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), 32.0), Sense::hover());
    let head = Rect::from_min_max(row.min, pos2(row.max.x - 70.0, row.max.y));
    let resp = ui.interact(head, id.with("head"), Sense::click());
    if resp.clicked() {
        open = !open;
        ui.data_mut(|d| d.insert_persisted(id, open));
    }
    let p = ui.painter_at(row);
    p.line_segment([pos2(row.min.x, row.min.y), pos2(row.max.x, row.min.y)], Stroke::new(1.0, theme::separator()));
    let c = row.left_center() + vec2(5.0, 1.0);
    let pts = if open {
        vec![c + vec2(-3.5, -1.5), c + vec2(0.0, 2.0), c + vec2(3.5, -1.5)]
    } else {
        vec![c + vec2(-1.5, -3.5), c + vec2(2.0, 0.0), c + vec2(-1.5, 3.5)]
    };
    p.add(Shape::line(pts, Stroke::new(1.5, theme::text_dim())));
    let title_col = if resp.hovered() { theme::text() } else { theme::text().gamma_multiply(0.92) };
    p.text(row.left_center() + vec2(16.0, 1.0), Align2::LEFT_CENTER, title, theme::semibold(14.0), title_col);
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(Rect::from_min_max(pos2(row.max.x - 120.0, row.min.y + 3.0), row.max - vec2(0.0, 3.0))).layout(egui::Layout::right_to_left(egui::Align::Center)));
    right(&mut child);
    open
}

/// RGB histogram of an 8-bit RGBA buffer.
#[derive(Clone)]
pub struct Histogram {
    bins: Box<[[u32; 256]; 3]>,
    /// Vectorscope: how many pixels fall on each cell of a 64×64 grid of colour
    /// (blue–yellow across, red–cyan up).
    scope: Box<[u32; SCOPE * SCOPE]>,
}

const SCOPE: usize = 64;

/// Where a colour lands on the vectorscope, −1..1 each way (y up = towards red).
fn scope_xy(r: f32, g: f32, b: f32) -> (f32, f32) {
    let cb = -0.1687 * r - 0.3313 * g + 0.5 * b;
    let cr = 0.5 * r - 0.4187 * g - 0.0813 * b;
    (cb / 127.5, cr / 127.5)
}

impl Histogram {
    pub fn from_rgba(buf: &[u8]) -> Self {
        let mut bins = Box::new([[0u32; 256]; 3]);
        let mut scope = Box::new([0u32; SCOPE * SCOPE]);
        // Every 3rd pixel is plenty for a 270 px wide graph.
        for px in buf.chunks_exact(4).step_by(3) {
            bins[0][px[0] as usize] += 1;
            bins[1][px[1] as usize] += 1;
            bins[2][px[2] as usize] += 1;
            let (x, y) = scope_xy(px[0] as f32, px[1] as f32, px[2] as f32);
            let gx = ((x * 0.5 + 0.5) * SCOPE as f32) as usize;
            let gy = ((0.5 - y * 0.5) * SCOPE as f32) as usize;
            scope[gy.min(SCOPE - 1) * SCOPE + gx.min(SCOPE - 1)] += 1;
        }
        Self { bins, scope }
    }

    /// A faint brightness histogram behind the curve editor.
    pub fn paint_luma(&self, p: &egui::Painter, r: Rect) {
        let luma: Vec<f32> = (0..256).map(|i| self.bins[0][i] as f32 * 0.3 + self.bins[1][i] as f32 * 0.59 + self.bins[2][i] as f32 * 0.11).collect();
        let peak = luma[3..253].iter().copied().fold(1.0, f32::max);
        let mut mesh = Mesh::default();
        let bw = r.width() / 256.0;
        for (i, v) in luma.iter().enumerate() {
            let h = (v / peak).min(1.0).sqrt() * r.height() * 0.8;
            let x = r.min.x + i as f32 * bw;
            mesh.add_colored_rect(Rect::from_min_max(pos2(x, r.max.y - h), pos2(x + bw + 0.3, r.max.y)), theme::ui(Color32::from_rgb(38, 38, 42)));
        }
        p.add(Shape::mesh(mesh));
    }

    /// The vectorscope: colours of the photo around a circle (hue = angle, strength =
    /// distance from the centre), with the six colour targets and the skin-tone line.
    pub fn show_scope(&self, ui: &mut Ui, height: f32) -> Response {
        let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::click());
        let p = ui.painter_at(rect);
        p.rect_filled(rect, 6.0, theme::ui(Color32::from_rgb(24, 24, 26)));
        let c = rect.center();
        let r = height * 0.5 - 6.0;
        p.circle_stroke(c, r, Stroke::new(1.0, theme::ui(Color32::from_gray(55))));
        p.circle_stroke(c, r * 0.5, Stroke::new(1.0, theme::ui(Color32::from_gray(40))));
        // Skin tones fall along this line, whatever the skin colour.
        let skin = 123f32.to_radians();
        p.line_segment([c, c + vec2(skin.cos(), -skin.sin()) * r], Stroke::new(1.0, theme::ui(Color32::from_gray(70))));
        for (rgb, col) in [
            ([191.0, 0.0, 0.0], Color32::from_rgb(255, 80, 70)),
            ([191.0, 191.0, 0.0], Color32::from_rgb(230, 220, 60)),
            ([0.0, 191.0, 0.0], Color32::from_rgb(70, 210, 90)),
            ([0.0, 191.0, 191.0], Color32::from_rgb(60, 210, 220)),
            ([0.0, 0.0, 191.0], Color32::from_rgb(70, 120, 255)),
            ([191.0, 0.0, 191.0], Color32::from_rgb(220, 80, 220)),
        ] {
            let (x, y) = scope_xy(rgb[0], rgb[1], rgb[2]);
            p.rect_stroke(Rect::from_center_size(c + vec2(x, -y) * r, vec2(7.0, 7.0)), 0.0, Stroke::new(1.0, col), egui::StrokeKind::Middle);
        }
        let peak = self.scope.iter().copied().max().unwrap_or(1).max(1) as f32;
        let cell = 2.0 * r / SCOPE as f32;
        let mut mesh = Mesh::default();
        for gy in 0..SCOPE {
            for gx in 0..SCOPE {
                let n = self.scope[gy * SCOPE + gx];
                if n == 0 {
                    continue;
                }
                let a = (((1.0 + n as f32).ln() / (1.0 + peak).ln()).powf(0.7) * 255.0) as u8;
                let (x, y) = ((gx as f32 + 0.5) / SCOPE as f32 * 2.0 - 1.0, 1.0 - (gy as f32 + 0.5) / SCOPE as f32 * 2.0);
                // Each dot in its own colour, like Lightroom's.
                let (cb, cr) = (x * 127.5, y * 127.5);
                let rgb = [128.0 + 1.402 * cr, 128.0 - 0.344 * cb - 0.714 * cr, 128.0 + 1.772 * cb].map(|v: f32| v.clamp(60.0, 255.0) as u8);
                let col = Color32::from_rgba_unmultiplied(rgb[0], rgb[1], rgb[2], a);
                mesh.add_colored_rect(Rect::from_center_size(c + vec2(x, -y) * r, vec2(cell + 0.6, cell + 0.6)), col);
            }
        }
        p.add(Shape::mesh(mesh));
        resp
    }

    pub fn show(&self, ui: &mut Ui, height: f32) -> Response {
        let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::click());
        let p = ui.painter_at(rect);
        p.rect_filled(rect, 6.0, theme::ui(Color32::from_rgb(24, 24, 26)));
        // Scale to the tallest bin away from the very ends, so clipped pixels don't flatten the rest.
        let peak = self.bins.iter().flat_map(|c| c[3..253].iter()).copied().max().unwrap_or(1).max(1) as f32;
        let inner = rect.shrink2(vec2(6.0, 6.0));
        let colors = [
            Color32::from_rgba_unmultiplied(255, 69, 58, 110),
            Color32::from_rgba_unmultiplied(48, 209, 88, 110),
            Color32::from_rgba_unmultiplied(10, 132, 255, 120),
        ];
        let bw = inner.width() / 256.0;
        for (ch, col) in colors.iter().enumerate() {
            let mut mesh = Mesh::default();
            for (i, &n) in self.bins[ch].iter().enumerate() {
                let h = (n as f32 / peak).min(1.0).sqrt() * inner.height();
                if h < 0.5 {
                    continue;
                }
                let x = inner.min.x + i as f32 * bw;
                mesh.add_colored_rect(Rect::from_min_max(pos2(x, inner.max.y - h), pos2(x + bw + 0.3, inner.max.y)), *col);
            }
            p.add(Shape::mesh(mesh));
        }
        // Clipping warnings: a small triangle lights up when >0.5% of pixels are pure black/white.
        let total: u32 = self.bins[1].iter().sum::<u32>().max(1);
        let clip = |i: usize| self.bins.iter().map(|c| c[i]).max().unwrap_or(0) as f32 / total as f32 > 0.005;
        for (i, x, dir) in [(0usize, rect.min.x + 8.0, 1.0f32), (255, rect.max.x - 8.0, -1.0)] {
            let c = if clip(i) { theme::text() } else { theme::ui(Color32::from_rgb(70, 70, 74)) };
            let y = rect.min.y + 8.0;
            p.add(Shape::convex_polygon(vec![pos2(x, y), pos2(x + 6.0 * dir, y), pos2(x, y + 6.0)], c, Stroke::NONE));
        }
        resp
    }
}

pub fn dim_text(ui: &mut Ui, text: impl Into<String>) {
    ui.label(egui::RichText::new(text.into()).size(12.0).color(theme::text_dim()));
}

pub fn vline(ui: &mut Ui) {
    let (r, _) = ui.allocate_exact_size(vec2(9.0, 18.0), Sense::hover());
    ui.painter().line_segment([pos2(r.center().x, r.min.y), pos2(r.center().x, r.max.y)], Stroke::new(1.0, theme::separator()));
}

/// The point-curve editor: a square graph. Drag a point to move it, click to add one,
/// double-click a point to remove it. Returns a response with `changed()` set on edits.
pub fn curve_editor(ui: &mut Ui, curve: &mut tseva_develop::Curve, color: Color32, hist: Option<&Histogram>) -> Response {
    let w = ui.available_width();
    let (rect, mut resp) = ui.allocate_exact_size(vec2(w, w * 0.9), Sense::click_and_drag());
    let plot = rect.shrink(6.0);
    let to_screen = |x: f32, y: f32| pos2(plot.min.x + x * plot.width(), plot.max.y - y * plot.height());
    let from_screen = |p: Pos2| ((p.x - plot.min.x) / plot.width(), (plot.max.y - p.y) / plot.height());
    let drag_id = resp.id.with("drag");
    let mut pts = curve.points().to_vec();
    let before = pts.clone();
    let pointer = resp.interact_pointer_pos().or(resp.hover_pos());
    let nearest = pointer.and_then(|p| {
        pts.iter()
            .enumerate()
            .map(|(i, q)| (i, to_screen(q[0], q[1]).distance(p)))
            .filter(|(_, d)| *d < 10.0)
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(i, _)| i)
    });
    let mut dragging: Option<usize> = ui.data(|d| d.get_temp(drag_id)).flatten();

    if resp.double_clicked() {
        if let Some(i) = nearest.filter(|&i| i != 0 && i != pts.len() - 1) {
            pts.remove(i);
        }
    } else if resp.drag_started() || (resp.clicked() && nearest.is_none()) {
        dragging = nearest.or_else(|| {
            let (x, y) = from_screen(pointer?);
            if pts.len() >= tseva_develop::Curve::MAX || !(0.01..0.99).contains(&x) {
                return None;
            }
            let i = pts.iter().position(|q| q[0] > x).unwrap_or(pts.len());
            pts.insert(i, [x, y.clamp(0.0, 1.0)]);
            Some(i)
        });
    }
    if let (Some(i), Some(p), true) = (dragging, pointer, resp.dragged()) {
        if i < pts.len() {
            let (mut x, y) = from_screen(p);
            // Keep the order; the end points only move up and down.
            if i == 0 {
                x = 0.0;
            } else if i == pts.len() - 1 {
                x = 1.0;
            } else {
                x = x.clamp(pts[i - 1][0] + 0.01, pts[i + 1][0] - 0.01);
            }
            pts[i] = [x, y.clamp(0.0, 1.0)];
        }
    }
    if resp.drag_stopped() || resp.clicked() {
        dragging = None;
    }
    ui.data_mut(|d| d.insert_temp(drag_id, dragging));
    if pts != before {
        curve.set_points(&pts);
        resp.mark_changed();
    }

    let p = ui.painter_at(rect);
    p.rect_filled(rect, 6.0, theme::ui(Color32::from_rgb(24, 24, 26)));
    if let Some(h) = hist {
        h.paint_luma(&p, plot);
    }
    let grid = Stroke::new(1.0, theme::ui(Color32::from_rgb(48, 48, 52)));
    for k in 1..4 {
        let t = k as f32 / 4.0;
        p.line_segment([to_screen(t, 0.0), to_screen(t, 1.0)], grid);
        p.line_segment([to_screen(0.0, t), to_screen(1.0, t)], grid);
    }
    p.line_segment([to_screen(0.0, 0.0), to_screen(1.0, 1.0)], Stroke::new(1.0, theme::ui(Color32::from_rgb(64, 64, 68))));
    let line: Vec<Pos2> = (0..=160).map(|i| {
        let x = i as f32 / 160.0;
        to_screen(x, curve.eval(x))
    }).collect();
    p.add(Shape::line(line, Stroke::new(2.0, color)));
    for (i, q) in curve.points().iter().enumerate() {
        let c = to_screen(q[0], q[1]);
        let hot = Some(i) == nearest || Some(i) == dragging;
        p.circle_filled(c, if hot { 5.5 } else { 4.5 }, theme::ui(Color32::from_rgb(24, 24, 26)));
        p.circle_stroke(c, if hot { 5.5 } else { 4.5 }, Stroke::new(1.5, if hot { Color32::WHITE } else { color }));
    }
    resp
}
