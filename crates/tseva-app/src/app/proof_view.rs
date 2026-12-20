//! Soft proofing (S) and HDR editing in the Edit view.
//!
//! Soft proofing (like Lightroom's): the photo as it will look in another colour space or on
//! a printer (any ICC profile installed in Windows), Perceptual or Relative intent, Simulate
//! Paper & Ink, warnings for colours the destination (red) or the monitor (blue) can't show,
//! the paper as the background, and Create Proof Copy (a virtual copy to adjust for that
//! output). The settings stay while moving between photos.
//!
//! HDR (a per-photo setting, `hdr.on`): highlights above SDR white are kept. egui draws into
//! an 8-bit sRGB surface (eframe picks the swapchain format and egui's textures are 8-bit),
//! so the app can't show real HDR on an HDR screen; it shows the HDR rendition tone-mapped
//! into SDR, or the SDR rendition, or Visualize HDR (the range above SDR white in colour
//! bands per stop). The histogram then covers the HDR range.

use super::develop::DevState;
use super::*;
use crate::widgets;
use tseva_develop::hdr::{self, Preview};
use tseva_develop::proof::{self, Proof, ProofProfile, ProofSettings, RenderIntent};
use tseva_develop::{ColorSpace, Linear, Params};
use std::sync::{LazyLock, Mutex};

struct ViewState {
    proof_on: bool,
    settings: ProofSettings,
    dest_warning: bool,
    monitor_warning: bool,
    preview: Preview,
    /// The table for `settings` (or why it couldn't be made).
    proof: Option<(ProofSettings, u64, Result<Arc<Proof>, String>)>,
    /// The last render came out in the monitor's own colour (soft proof with a monitor profile).
    native: bool,
    /// HDR histogram of the last full render, with its headroom.
    hist: Option<([Vec<u32>; 4], f32)>,
}

static STATE: LazyLock<Mutex<ViewState>> = LazyLock::new(|| {
    Mutex::new(ViewState {
        proof_on: false,
        settings: ProofSettings { profile: ProofProfile::Builtin(ColorSpace::Srgb), intent: RenderIntent::Perceptual, paper_ink: false },
        dest_warning: false,
        monitor_warning: false,
        preview: Preview::ToneMapped,
        proof: None,
        native: false,
        hist: None,
    })
});

fn state() -> std::sync::MutexGuard<'static, ViewState> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

impl ViewState {
    fn table(&mut self) -> Option<Arc<Proof>> {
        let generation = tseva_develop::display::generation();
        if self.proof.as_ref().is_none_or(|(s, g, _)| *s != self.settings || *g != generation) {
            self.proof = Some((self.settings.clone(), generation, Proof::new(&self.settings).map(Arc::new)));
        }
        self.proof.as_ref().and_then(|(_, _, r)| r.as_ref().ok().cloned())
    }
}

/// True when the last render is already in the monitor's colour (soft proofing with the
/// monitor profile): showing it must skip the display transform.
pub(super) fn native() -> bool {
    state().native
}

/// S in the Edit view.
pub(super) fn toggle_soft_proof(d: Option<&mut DevState>) {
    {
        let mut s = state();
        s.proof_on = !s.proof_on;
    }
    if let Some(d) = d {
        d.dirty = true;
        d.zkey = None;
    }
}

/// The paper colour behind the photo while soft proofing (None otherwise).
pub(super) fn background() -> Option<Color32> {
    let mut s = state();
    if !s.proof_on {
        return None;
    }
    let p = s.table().map_or([1.0; 3], |t| t.paper);
    Some(Color32::from_rgb((p[0] * 255.0) as u8, (p[1] * 255.0) as u8, (p[2] * 255.0) as u8))
}

/// Renders `img` with `p` into `out` (8-bit RGBA) as the Edit view shows it: plain, soft
/// proofed, or the HDR display. `region`: (x0, y0, w, h) of the output (zoomed in), else all.
fn render_any(img: &Linear, p: &Params, region: Option<(u32, u32, u32, u32)>, out: &mut [u8]) {
    state().native = false;
    let hdr_on = hdr::is_on(p);
    let (proof_on, preview) = {
        let s = state();
        (s.proof_on, s.preview)
    };
    let plain = |p: &Params, out: &mut [u8]| match region {
        Some((x0, y0, w, h)) => tseva_develop::render_region(img, p, x0, y0, w, h, out),
        None => tseva_develop::render(img, p, out),
    };
    let float = |p: &Params| -> Vec<f32> {
        let n = out.len() / 4 * 3;
        let mut v = vec![0f32; n];
        match region {
            Some((x0, y0, w, h)) => tseva_develop::render_region_f32(img, p, x0, y0, w, h, &mut v),
            None => tseva_develop::render_f32(img, p, &mut v),
        }
        v
    };
    if hdr_on {
        let main = float(p);
        let lin = match region {
            Some((x0, y0, w, h)) => hdr::extend_region(img, p, x0, y0, w, h, &main),
            None => hdr::extend(img, p, &main),
        };
        if region.is_none() {
            state().hist = Some((hdr::histogram(&lin, hdr::headroom(p)), hdr::headroom(p)));
        }
        if proof_on || preview == Preview::Sdr {
            let sp = hdr::sdr_params(p);
            if proof_on {
                proofed(&float(&sp), out);
            } else {
                plain(&sp, out);
            }
        } else {
            hdr::to_display(&lin, 2f32.powf(hdr::headroom(p)), preview, out);
        }
        return;
    }
    if region.is_none() {
        state().hist = None;
    }
    if proof_on {
        proofed(&float(p), out);
    } else {
        plain(p, out);
    }
}

fn proofed(px: &[f32], out: &mut [u8]) {
    let (table, dest, monitor) = {
        let mut s = state();
        (s.table(), s.dest_warning, s.monitor_warning)
    };
    match table {
        Some(t) => {
            state().native = t.native;
            t.apply(px, out, dest, monitor)
        }
        None => proof::monitor_warning(px, out, monitor),
    }
}

/// [`tseva_develop::render`] for the Edit view (see `render_any`).
pub(super) fn render(img: &Linear, p: &Params, out: &mut [u8]) {
    render_any(img, p, None, out);
}

/// [`tseva_develop::render_region`] for the Edit view (zoomed in).
pub(super) fn render_region(img: &Linear, p: &Params, x0: u32, y0: u32, w: u32, h: u32, out: &mut [u8]) {
    render_any(img, p, Some((x0, y0, w, h)), out);
}

/// The HDR histogram in place of the normal one (true when it was drawn).
pub(super) fn hdr_histogram(ui: &mut egui::Ui, p: &Params) -> bool {
    if !hdr::is_on(p) {
        return false;
    }
    let Some((h, stops)) = state().hist.clone() else { return false };
    let height = 96.0;
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::hover());
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 6.0, theme::ui(Color32::from_rgb(24, 24, 26)));
    let n = h[0].len();
    let sdr_w = hdr::BINS as f32;
    let total = n as f32;
    let x_of = |i: f32| rect.min.x + 4.0 + i / total * (rect.width() - 8.0);
    // The HDR part: a slightly lighter backdrop, a line at SDR white and one per stop.
    let white_x = x_of(sdr_w);
    painter.rect_filled(Rect::from_min_max(pos2(white_x, rect.min.y), rect.max), 0.0, theme::ui(Color32::from_rgb(32, 32, 36)));
    for s in 0..=stops.ceil() as usize {
        let x = x_of(sdr_w + s as f32 * (hdr::BINS / 2) as f32);
        painter.line_segment([pos2(x, rect.min.y + 14.0), pos2(x, rect.max.y)], egui::Stroke::new(1.0, theme::ui(Color32::from_gray(if s == 0 { 90 } else { 52 }))));
        let label = if s == 0 { "SDR".to_string() } else { format!("+{s}") };
        painter.text(pos2(x + 3.0, rect.min.y + 3.0), Align2::LEFT_TOP, label, egui::FontId::proportional(10.0), theme::text_dim());
    }
    let peak = h[3][1..n - 1].iter().chain(h[0][1..n - 1].iter()).copied().max().unwrap_or(1).max(1) as f32;
    let cols = [Color32::from_rgba_unmultiplied(230, 70, 60, 110), Color32::from_rgba_unmultiplied(70, 200, 90, 110), Color32::from_rgba_unmultiplied(70, 120, 255, 110), Color32::from_rgba_unmultiplied(200, 200, 200, 70)];
    let bw = (rect.width() - 8.0) / total;
    for (k, col) in cols.iter().enumerate() {
        let mut mesh = egui::Mesh::default();
        for (i, v) in h[k].iter().enumerate() {
            if *v == 0 {
                continue;
            }
            let hh = (*v as f32 / peak).min(1.0).sqrt() * (height - 18.0);
            let x = x_of(i as f32);
            mesh.add_colored_rect(Rect::from_min_max(pos2(x, rect.max.y - hh), pos2(x + bw + 0.3, rect.max.y)), *col);
        }
        painter.add(egui::Shape::mesh(mesh));
    }
    true
}

/// The HDR and Soft Proofing controls under the histogram. Returns true for Create Proof Copy.
pub(super) fn panel(ui: &mut egui::Ui, d: &mut DevState) -> bool {
    let mut s = state();
    let mut changed = false;
    let mut copy = false;
    let hdr_on = hdr::is_on(&d.params);
    ui.horizontal(|ui| {
        if ui.add(egui::Button::new("HDR").selected(hdr_on)).on_hover_text("Edit in HDR: keep highlights brighter than SDR white").clicked() {
            if let Some(v) = d.params.look.get_mut("hdr.on") {
                *v = if hdr_on { 0.0 } else { 1.0 };
            }
        }
        if ui.add(egui::Button::new("Soft Proofing").selected(s.proof_on)).on_hover_text("Preview another colour space or a printer (S)").clicked() {
            s.proof_on = !s.proof_on;
            changed = true;
        }
    });
    if hdr_on {
        ui.add_space(4.0);
        let mut i = match s.preview {
            Preview::ToneMapped => 0,
            Preview::Sdr => 1,
            Preview::Visualize => 2,
        };
        if widgets::segmented(ui, &mut i, &["HDR", "SDR", "Visualize"]) {
            s.preview = [Preview::ToneMapped, Preview::Sdr, Preview::Visualize][i];
            changed = true;
        }
        match s.preview {
            Preview::ToneMapped => widgets::dim_text(ui, "HDR range tone-mapped for this screen (the app draws in SDR)."),
            Preview::Sdr => widgets::dim_text(ui, "The SDR rendition, as SDR screens will show it."),
            Preview::Visualize => {
                ui.horizontal(|ui| {
                    for (k, c) in hdr::BANDS.iter().enumerate() {
                        let (r, _) = ui.allocate_exact_size(vec2(10.0, 10.0), Sense::hover());
                        ui.painter().rect_filled(r, 2.0, Color32::from_rgb(c[0], c[1], c[2]));
                        ui.label(egui::RichText::new(format!("+{}", k + 1)).size(11.0).color(theme::text_dim()));
                    }
                });
            }
        }
        let l = &mut d.params.look;
        let def = |k: &str| tseva_develop::Look::default_of(k);
        if let Some(v) = l.get_mut("hdr.headroom") {
            let f = |v: f32| format!("+{v:.1}");
            widgets::slider_fmt(ui, "Headroom", v, 1.0..=4.0, def("hdr.headroom"), 0.1, widgets::Track::Plain, &f, &f).on_hover_text("Most brightness above SDR white, in stops");
        }
        ui.label(egui::RichText::new("SDR rendition").size(11.0).color(theme::text_dim()));
        if let Some(v) = l.get_mut("hdr.sdr_bright") {
            widgets::slider(ui, "Brightness", v, -100.0..=100.0, 0.0, 0, widgets::Track::Plain);
        }
        if let Some(v) = l.get_mut("hdr.sdr_contrast") {
            widgets::slider(ui, "Contrast", v, -100.0..=100.0, 0.0, 0, widgets::Track::Plain);
        }
    }
    if s.proof_on {
        ui.add_space(4.0);
        let profiles = proof::profiles();
        let name = s.settings.profile.name();
        egui::Grid::new("proof_grid").num_columns(2).spacing([10.0, 6.0]).show(ui, |ui| {
            ui.label("Profile");
            egui::ComboBox::from_id_salt("proof_profile").width(ui.available_width().min(190.0)).selected_text(name).show_ui(ui, |ui| {
                for (i, p) in profiles.iter().enumerate() {
                    if i == 3 {
                        ui.separator();
                    }
                    if ui.selectable_label(s.settings.profile == *p, p.name()).clicked() {
                        s.settings.profile = p.clone();
                        changed = true;
                    }
                }
            });
            ui.end_row();
            ui.label("Intent");
            let mut i = usize::from(s.settings.intent == RenderIntent::Relative);
            if widgets::segmented(ui, &mut i, &["Perceptual", "Relative"]) {
                s.settings.intent = if i == 0 { RenderIntent::Perceptual } else { RenderIntent::Relative };
                changed = true;
            }
            ui.end_row();
        });
        changed |= ui.checkbox(&mut s.settings.paper_ink, "Simulate Paper & Ink").changed();
        ui.horizontal(|ui| {
            changed |= ui.checkbox(&mut s.dest_warning, "Destination gamut").on_hover_text("Colours the destination can't show, in red").changed();
            changed |= ui.checkbox(&mut s.monitor_warning, "Monitor gamut").on_hover_text("Colours this screen (sRGB) can't show, in blue").changed();
        });
        if let Some((_, _, Err(e))) = &s.proof {
            widgets::dim_text(ui, format!("Couldn't use this profile: {e}"));
        }
        if ui.button("Create Proof Copy").on_hover_text("A virtual copy to adjust for this output").clicked() {
            copy = true;
        }
    }
    if changed {
        d.dirty = true;
        d.zkey = None;
    }
    copy
}

/// Test hook: TSEVA_SCREENSHOT_VIEW=develop-proof (RSWOP printer profile, both warnings),
/// develop-hdr (HDR on, tone-mapped) or develop-hdr-vis (Visualize HDR).
pub(super) fn screenshot_setup(mode: &str, d: &mut DevState) {
    let mut s = state();
    match mode {
        "develop-proof" if !s.proof_on => {
            s.proof_on = true;
            s.dest_warning = true;
            s.monitor_warning = true;
            s.settings.intent = RenderIntent::Relative;
            if let Some(p) = proof::profiles().iter().find(|p| p.name().to_lowercase().contains("swop")).or(proof::profiles().get(2)) {
                s.settings.profile = p.clone();
            }
            d.dirty = true;
        }
        "develop-hdr" | "develop-hdr-vis" if !hdr::is_on(&d.params) => {
            if let Some(v) = d.params.look.get_mut("hdr.on") {
                *v = 1.0;
            }
            s.preview = if mode == "develop-hdr-vis" { Preview::Visualize } else { Preview::ToneMapped };
            d.dirty = true;
        }
        _ => {}
    }
}
