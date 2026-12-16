//! The app's look: calm, dark, macOS-like (system font, soft greys, one blue accent,
//! rounded controls without outlines). Set once at startup, so it costs nothing per frame.

use eframe::egui::{self, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Stroke, TextStyle};
use std::sync::Arc;

pub const ACCENT: Color32 = Color32::from_rgb(10, 132, 255); // macOS systemBlue (dark)
pub const GREEN: Color32 = Color32::from_rgb(36, 138, 61);
pub const RED: Color32 = Color32::from_rgb(215, 58, 50);
pub const BG: Color32 = Color32::from_rgb(30, 30, 31); // content area
pub const PANEL: Color32 = Color32::from_rgb(40, 40, 42); // bars and side panels
pub const CONTROL: Color32 = Color32::from_rgb(58, 58, 60);
pub const TEXT: Color32 = Color32::from_rgb(235, 235, 240);
pub const TEXT_DIM: Color32 = Color32::from_rgb(152, 152, 157);
pub const SEPARATOR: Color32 = Color32::from_rgb(56, 56, 58);

pub fn apply(ctx: &egui::Context) {
    load_system_font(ctx);
    ctx.set_theme(egui::Theme::Dark);
    // Dark window title bar from the first frame (Windows otherwise follows the system light theme).
    ctx.send_viewport_cmd(egui::ViewportCommand::SetTheme(egui::SystemTheme::Dark));
    ctx.style_mut_of(egui::Theme::Dark, |style| {
        use TextStyle::*;
        style.text_styles = [
            (Small, FontId::proportional(11.0)),
            (Body, FontId::proportional(13.5)),
            (Button, FontId::proportional(13.5)),
            (Heading, FontId::proportional(19.0)),
            (Monospace, FontId::monospace(12.5)),
        ]
        .into();

        let s = &mut style.spacing;
        s.item_spacing = egui::vec2(8.0, 6.0);
        s.button_padding = egui::vec2(10.0, 4.0);
        s.interact_size.y = 24.0;
        s.slider_width = 180.0;

        let v = &mut style.visuals;
        v.panel_fill = PANEL;
        v.window_fill = PANEL;
        v.extreme_bg_color = Color32::from_rgb(22, 22, 23);
        v.faint_bg_color = Color32::from_rgb(36, 36, 38);
        v.override_text_color = None;
        v.hyperlink_color = ACCENT;
        v.selection.bg_fill = ACCENT;
        v.selection.stroke = Stroke::new(1.0, Color32::WHITE);
        v.window_corner_radius = CornerRadius::same(10);
        v.menu_corner_radius = CornerRadius::same(8);
        v.window_stroke = Stroke::new(1.0, SEPARATOR);
        v.window_shadow = egui::Shadow::NONE;
        v.popup_shadow = egui::Shadow { offset: [0, 4], blur: 16, spread: 0, color: Color32::from_black_alpha(90) };
        v.slider_trailing_fill = true;

        let r = CornerRadius::same(6);
        let w = &mut v.widgets;
        w.noninteractive.bg_stroke = Stroke::new(1.0, SEPARATOR); // separators
        w.noninteractive.fg_stroke = Stroke::new(1.0, TEXT_DIM);
        w.noninteractive.corner_radius = r;
        for (st, fill) in [
            (&mut w.inactive, CONTROL),
            (&mut w.hovered, Color32::from_rgb(72, 72, 74)),
            (&mut w.active, Color32::from_rgb(84, 84, 86)),
            (&mut w.open, Color32::from_rgb(72, 72, 74)),
        ] {
            st.bg_fill = fill;
            st.weak_bg_fill = fill;
            st.bg_stroke = Stroke::NONE;
            st.fg_stroke = Stroke::new(1.0, TEXT);
            st.corner_radius = r;
            st.expansion = 0.0;
        }
    });
}

/// Windows' own UI font (Segoe UI Variable, else Segoe UI) as the main font; egui's
/// built-in fonts stay as fallback for symbols like the rating stars.
fn load_system_font(ctx: &egui::Context) {
    let dir = std::env::var("WINDIR").unwrap_or_else(|_| "C:\\Windows".into());
    let candidates = ["SegUIVar.ttf", "segoeui.ttf"];
    let Some(bytes) = candidates.iter().find_map(|f| std::fs::read(format!("{dir}\\Fonts\\{f}")).ok()) else {
        return;
    };
    let mut fonts = FontDefinitions::default();
    fonts.font_data.insert("system".into(), Arc::new(FontData::from_owned(bytes)));
    fonts.families.entry(FontFamily::Proportional).or_default().insert(0, "system".into());
    ctx.set_fonts(fonts);
}
