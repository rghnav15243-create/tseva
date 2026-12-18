//! Lens Blur (Edit tab), like Lightroom's: Amount, bokeh shape, highlight boost, the
//! in-focus range on a depth histogram (drag its ends, double-click for Auto, or Pick and
//! click the photo, Alt+F), Visualize Depth (Alt+D), and a Focus / Blur brush (Alt+B; X
//! swaps the two, [ ] size, Esc ends). The depth map is made in the background the first
//! time something needs it, and saved.

use super::develop::DevState;
use super::*;
use crate::widgets::{self as w, Track};
use tseva_develop::{Dab, Geometry, Linear, Params};

pub(super) struct LbUi {
    pub visualize: bool,
    /// The next click on the photo sets the focus.
    pub picking: bool,
    /// The brush: Some(true) keeps areas sharp, Some(false) blurs them.
    pub brush: Option<bool>,
    /// Brush radius, % of the long side.
    pub size: f32,
    depth_started: bool,
    depth_seen: bool,
    shown_view: bool,
    last_dab: Option<[f32; 2]>,
    /// Which end of the focus range is being dragged (0 near-end lo, 1 hi).
    range_drag: Option<usize>,
}

impl Default for LbUi {
    fn default() -> Self {
        Self { visualize: false, picking: false, brush: None, size: 5.0, depth_started: false, depth_seen: false, shown_view: false, last_dab: None, range_drag: None }
    }
}

fn needs_depth(d: &DevState) -> bool {
    d.params.look.get("lb.amount") > 0.0
        || d.lb.visualize
        || d.lb.picking
        || d.params.masks.iter().any(|m| m.parts.iter().any(|p| matches!(p.kind, tseva_develop::MaskKind::Depth { .. })))
}

/// Starts the depth map when needed, notices when it's ready, and turns Visualize Depth on
/// or off for this frame's render. True while the depth map is being made.
pub(super) fn poll(d: &mut DevState, ctx: &egui::Context) -> bool {
    let view = d.lb.visualize && !d.before && d.tab != 1;
    tseva_develop::set_depth_view(view);
    if view != d.lb.shown_view {
        d.lb.shown_view = view;
        d.dirty = true;
        d.zkey = None;
    }
    let Some(img) = d.img.clone() else { return false };
    if !needs_depth(d) || !tseva_develop::depth_model_available() {
        return false;
    }
    if img.depth_ready() {
        if !d.lb.depth_seen {
            d.lb.depth_seen = true;
            d.dirty = true;
            d.zkey = None;
        }
        for other in [&d.full, &d.small].into_iter().flatten() {
            if !other.depth_ready() {
                other.copy_ai_masks(&img);
            }
        }
        return false;
    }
    if !d.lb.depth_started {
        d.lb.depth_started = true;
        let c = ctx.clone();
        std::thread::spawn(move || {
            img.prepare_depth();
            c.request_repaint();
        });
    }
    ctx.request_repaint_after(std::time::Duration::from_millis(150));
    true
}

/// A Lens Blur tool is using the photo (clicks and drags go to it).
pub(super) fn active_tool(d: &DevState) -> bool {
    d.tab == 0 && !d.before && d.img.is_some() && (d.lb.picking || d.lb.brush.is_some())
}

/// The focus range (0..100) the settings ask for, Auto resolved.
fn range_now(p: &Params, img: Option<&Linear>) -> (f32, f32, bool) {
    let (lo, hi) = (p.look.get("lb.lo"), p.look.get("lb.hi"));
    if lo >= 0.0 && hi >= 0.0 {
        return (lo.min(hi), lo.max(hi), false);
    }
    let (a, b) = img.and_then(tseva_develop::auto_focus_range).unwrap_or((0.8, 1.0));
    (a * 100.0, b * 100.0, true)
}

fn set_look(p: &mut Params, key: &str, v: f32) {
    if let Some(x) = p.look.get_mut(key) {
        *x = v;
    }
}

/// The Lens Blur section of the Edit panel.
pub(super) fn section(ui: &mut egui::Ui, p: &mut Params, lb: &mut LbUi, img: Option<&Linear>) {
    let open = w::section_with(ui, "Lens Blur", false, |ui| {
        if ui.small_button("Reset").clicked() {
            p.look.reset("lb.");
            p.lens_blur_dabs.clear();
        }
    });
    if !open {
        return;
    }
    if !tseva_develop::depth_model_available() {
        w::dim_text(ui, "Needs the depth model: run scripts/fetch-models.ps1");
        return;
    }
    let ready = img.is_some_and(|i| i.depth_ready());
    let int = |v: f32| format!("{v:.0}");
    if let Some(v) = p.look.get_mut("lb.amount") {
        w::slider_fmt(ui, "Amount", v, 0.0..=100.0, 0.0, 1.0, Track::Plain, &int, &int).on_hover_text("How strong the background blur is (0 = off)");
    }
    if p.look.get("lb.amount") > 0.0 && !ready {
        w::dim_text(ui, "Making the depth map…");
    }
    ui.add_space(2.0);
    let mut shape = p.look.get("lb.shape").round().clamp(0.0, 3.0) as usize;
    if w::segmented(ui, &mut shape, &tseva_develop::BOKEH_SHAPES) {
        set_look(p, "lb.shape", shape as f32);
    }
    ui.add_space(2.0);
    if let Some(v) = p.look.get_mut("lb.boost") {
        w::slider_fmt(ui, "Boost", v, 0.0..=100.0, 0.0, 1.0, Track::Plain, &int, &int).on_hover_text("Brightens out-of-focus highlights into bokeh balls");
    }
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        w::dim_text(ui, "Focal Range");
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let auto = p.look.get("lb.lo") < 0.0;
            if ui.add(egui::Button::new("Auto").small().selected(auto)).on_hover_text("Focus on the subject (double-click the range too)").clicked() {
                set_look(p, "lb.lo", -1.0);
                set_look(p, "lb.hi", -1.0);
            }
            if ui.add(egui::Button::new("Pick").small().selected(lb.picking)).on_hover_text("Click the photo where it should be sharp (Alt+F)").clicked() {
                lb.picking = !lb.picking;
                lb.brush = None;
            }
        });
    });
    focus_range_widget(ui, p, lb, img);
    ui.add_space(4.0);
    ui.checkbox(&mut lb.visualize, "Visualize Depth").on_hover_text("Alt+D: near is orange, far is blue, the in-focus range is brightest");
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        w::dim_text(ui, "Refine");
        for (label, focus, tip) in [("Focus", true, "Paint where it should stay sharp (Alt+B, X swaps)"), ("Blur", false, "Paint where it should be blurred (Alt+B, X swaps)")] {
            if ui.add(egui::Button::new(label).small().selected(lb.brush == Some(focus))).on_hover_text(tip).clicked() {
                lb.brush = if lb.brush == Some(focus) { None } else { Some(focus) };
                lb.picking = false;
            }
        }
        if ui.add_enabled(!p.lens_blur_dabs.is_empty(), egui::Button::new("Clear").small()).on_hover_text("Remove the brush strokes").clicked() {
            p.lens_blur_dabs.clear();
        }
    });
    if lb.brush.is_some() {
        let f = |v: f32| format!("{v:.1}");
        w::slider_fmt(ui, "Brush Size", &mut lb.size, 0.5..=25.0, 5.0, 0.1, Track::Plain, &f, &f).on_hover_text("[ and ]");
    }
}

/// The in-focus range over a histogram of the depth map: far on the left, near on the right.
fn focus_range_widget(ui: &mut egui::Ui, p: &mut Params, lb: &mut LbUi, img: Option<&Linear>) {
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 44.0), Sense::click_and_drag());
    let painter = ui.painter_at(rect.expand(2.0));
    painter.rect_filled(rect, 4.0, theme::ui(Color32::from_gray(30)));
    let (lo, hi, auto) = range_now(p, img);
    let x_of = |v: f32| rect.left() + v / 100.0 * rect.width();
    let band = Rect::from_min_max(pos2(x_of(lo), rect.top()), pos2(x_of(hi), rect.bottom()));
    painter.rect_filled(band, 3.0, theme::ACCENT.gamma_multiply(if auto { 0.25 } else { 0.4 }));
    if let Some(hist) = img.and_then(|i| i.depth_histogram(64)) {
        let bw = rect.width() / hist.len() as f32;
        for (i, v) in hist.iter().enumerate() {
            let h = v.sqrt() * (rect.height() - 6.0);
            let x = rect.left() + i as f32 * bw;
            painter.rect_filled(Rect::from_min_max(pos2(x + 0.5, rect.bottom() - 3.0 - h), pos2(x + bw - 0.5, rect.bottom() - 3.0)), 0.0, theme::text_dim().gamma_multiply(0.7));
        }
    } else {
        painter.text(rect.center(), egui::Align2::CENTER_CENTER, "Depth map not made yet", FontId::proportional(11.5), theme::text_dim());
    }
    for v in [lo, hi] {
        let x = x_of(v);
        painter.line_segment([pos2(x, rect.top()), pos2(x, rect.bottom())], egui::Stroke::new(2.0, theme::ACCENT));
    }
    painter.text(rect.left_top() + vec2(4.0, 2.0), egui::Align2::LEFT_TOP, "Far", FontId::proportional(10.0), theme::text_dim());
    painter.text(rect.right_top() + vec2(-4.0, 2.0), egui::Align2::RIGHT_TOP, "Near", FontId::proportional(10.0), theme::text_dim());
    if resp.double_clicked() {
        set_look(p, "lb.lo", -1.0);
        set_look(p, "lb.hi", -1.0);
        return;
    }
    let at = resp.interact_pointer_pos().map(|m| ((m.x - rect.left()) / rect.width() * 100.0).clamp(0.0, 100.0));
    if resp.drag_started() {
        if let Some(v) = at {
            // The nearer end; inside the band away from both ends moves the whole band.
            lb.range_drag = Some(if (v - lo).abs() < 6.0 || (v - hi).abs() < 6.0 { usize::from((v - hi).abs() < (v - lo).abs()) } else { 2 });
        }
    }
    if let (Some(k), Some(v), true) = (lb.range_drag, at, resp.dragged()) {
        let (mut a, mut b) = (lo, hi);
        match k {
            0 => a = v.min(b - 1.0),
            1 => b = v.max(a + 1.0),
            _ => {
                let dx = resp.drag_delta().x / rect.width() * 100.0;
                let dx = dx.clamp(-a, 100.0 - b);
                a += dx;
                b += dx;
            }
        }
        set_look(p, "lb.lo", a.clamp(0.0, 100.0));
        set_look(p, "lb.hi", b.clamp(0.0, 100.0));
    }
    if resp.drag_stopped() {
        lb.range_drag = None;
    }
    resp.on_hover_text("Drag the ends to set what stays sharp; drag inside to move it; double-click for Auto");
}

/// Keys, the focus pick and the brush, on the photo.
pub(super) fn view(ui: &egui::Ui, d: &mut DevState, resp: &egui::Response, img_rect: Rect) {
    if d.tab != 0 || d.before {
        return;
    }
    let typing = ui.ctx().egui_wants_keyboard_input();
    if !typing {
        let (vis, pick, brush, swap, esc, bigger, smaller) = ui.input(|i| {
            let alt = i.modifiers.alt && !i.modifiers.shift && !i.modifiers.command;
            (
                alt && i.key_pressed(Key::D),
                alt && i.key_pressed(Key::F),
                alt && i.key_pressed(Key::B),
                i.modifiers.is_none() && i.key_pressed(Key::X),
                i.key_pressed(Key::Escape),
                i.key_pressed(Key::CloseBracket),
                i.key_pressed(Key::OpenBracket),
            )
        });
        if vis {
            d.lb.visualize = !d.lb.visualize;
        }
        if pick {
            d.lb.picking = !d.lb.picking;
            d.lb.brush = None;
        }
        if brush {
            d.lb.brush = if d.lb.brush.is_some() { None } else { Some(true) };
            d.lb.picking = false;
        }
        if let (true, Some(b)) = (swap, d.lb.brush) {
            d.lb.brush = Some(!b);
        }
        if esc {
            d.lb.brush = None;
            d.lb.picking = false;
        }
        if d.lb.brush.is_some() && (bigger || smaller) {
            d.lb.size = (d.lb.size * if bigger { 1.15 } else { 1.0 / 1.15 }).clamp(0.5, 25.0);
        }
    }
    if !active_tool(d) {
        return;
    }
    let Some(img) = d.img.clone() else { return };
    let geo = Geometry::of(&img, &d.params);
    let long = img.width.max(img.height) as f32;
    let to_src = |p: egui::Pos2| {
        let f = (p - img_rect.min) / img_rect.size();
        let (x, y) = geo.out_frac_to_source(f.x, f.y);
        [x.clamp(0.0, 1.0), y.clamp(0.0, 1.0)]
    };
    let before = d.params.clone();
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::Crosshair);
    }
    if d.lb.picking {
        if resp.clicked() {
            if let Some(dep) = resp.interact_pointer_pos().map(to_src).and_then(|s| img.depth_at(s[0], s[1])) {
                let v = dep * 100.0;
                set_look(&mut d.params, "lb.lo", (v - 8.0).max(0.0));
                set_look(&mut d.params, "lb.hi", (v + 8.0).min(100.0));
                if d.params.look.get("lb.amount") <= 0.0 {
                    set_look(&mut d.params, "lb.amount", 50.0);
                }
                d.lb.picking = false;
            }
        }
        if let Some(pos) = resp.hover_pos() {
            super::pill(&ui.painter_at(img_rect), pos + vec2(14.0, 14.0), false, "Click what should be sharp", Color32::from_black_alpha(170));
        }
    } else if let Some(focus) = d.lb.brush {
        let r = d.lb.size / 100.0;
        if resp.drag_started() {
            d.lb.last_dab = None;
        }
        if let (true, Some(pos)) = (resp.dragged() || resp.clicked(), resp.interact_pointer_pos()) {
            let s = to_src(pos);
            // Dabs every quarter radius along the stroke.
            let step = r * 0.25;
            let from = d.lb.last_dab.unwrap_or(s);
            let aw = img.width as f32 / long;
            let ah = img.height as f32 / long;
            let dist = (((s[0] - from[0]) * aw).powi(2) + ((s[1] - from[1]) * ah).powi(2)).sqrt();
            let n = (dist / step).ceil().max(1.0) as usize;
            for k in 1..=n {
                let t = k as f32 / n as f32;
                let q = [from[0] + (s[0] - from[0]) * t, from[1] + (s[1] - from[1]) * t];
                d.params.lens_blur_dabs.push(Dab { x: q[0], y: q[1], r, flow: 1.0, density: 1.0, erase: !focus, auto: false });
            }
            d.lb.last_dab = Some(s);
        }
        if let Some(pos) = resp.hover_pos() {
            let rp = r * long * img_rect.width() / geo.out_w as f32;
            let p = ui.painter_at(img_rect);
            p.circle_stroke(pos, rp, egui::Stroke::new(3.0, Color32::from_black_alpha(110)));
            p.circle_stroke(pos, rp, egui::Stroke::new(1.2, Color32::WHITE));
            super::pill(&p, pos + vec2(rp + 6.0, rp + 6.0), false, if focus { "Focus" } else { "Blur" }, Color32::from_black_alpha(170));
        }
    }
    if d.params != before {
        d.dirty = true;
        d.zkey = None;
        if d.drag_start.is_none() {
            d.drag_start = Some(before);
        }
    }
}

/// Screenshot test modes for the AI editing screens: develop-lensblur (-depth shows
/// Visualize Depth), develop-remove-gen, develop-masks-land, develop-masks-object,
/// develop-masks-depth. None when `mode` isn't one of them; else whether it's ready.
pub(super) fn shot_mode(d: &mut DevState, ctx: &egui::Context, mode: &str) -> Option<bool> {
    let img = d.img.clone()?;
    let first = d.params.look.get("lb.amount") == 0.0 && d.params.fills.is_empty() && d.params.masks.is_empty();
    match mode {
        "develop-lensblur" | "develop-lensblur-depth" => {
            if first {
                set_look(&mut d.params, "lb.amount", 70.0);
                set_look(&mut d.params, "lb.boost", 40.0);
                d.lb.visualize = mode.ends_with("depth");
                ctx.data_mut(|m| {
                    m.insert_persisted(egui::Id::unique(("section", "Lens Blur")), true);
                    for t in ["White Balance", "Tone", "Presence", "Tone Curve", "Color Mixer", "Color Grading"] {
                        m.insert_persisted(egui::Id::unique(("section", t)), false);
                    }
                });
                d.dirty = true;
                return Some(false);
            }
            Some(img.depth_ready() && !d.dirty)
        }
        "develop-remove-gen" => {
            if d.tab != 4 {
                d.tab = 4;
                d.spot.gen.on = true;
                let dabs = (0..12).map(|i| Dab { x: 0.15 + i as f32 * 0.01, y: 0.2, r: 0.02, flow: 1.0, density: 1.0, erase: false, auto: false }).collect();
                d.params.fills.push(tseva_develop::Fill { dabs });
                d.dirty = true;
                return Some(false);
            }
            Some(d.params.fills.iter().all(|f| img.fill_done(f)) && !d.dirty)
        }
        "develop-masks-land" | "develop-masks-object" | "develop-masks-depth" => {
            if first {
                let kind = match mode {
                    "develop-masks-land" => tseva_develop::MaskKind::Ai { what: tseva_develop::LANDSCAPE_FIRST + 2, exclude: Vec::new() },
                    "develop-masks-object" => tseva_develop::MaskKind::Object { a: [0.3, 0.2], b: [0.7, 0.8] },
                    _ => tseva_develop::MaskKind::Depth { lo: 60.0, hi: 100.0, smooth: 20.0 },
                };
                let mut m = tseva_develop::Mask::new(kind);
                m.adj.exposure = 1.0;
                m.adj.saturation = 30.0;
                d.params.masks.push(m);
                d.tab = 2;
                d.mask.sel = Some(0);
                d.mask.overlay = true;
                d.dirty = true;
                return Some(false);
            }
            let ready = match mode {
                "develop-masks-land" => img.ai_mask_ready(tseva_develop::LANDSCAPE_FIRST + 2),
                "develop-masks-object" => img.object_ready([0.3, 0.2], [0.7, 0.8]),
                _ => img.depth_ready(),
            };
            Some(ready && !d.dirty)
        }
        _ => None,
    }
}
