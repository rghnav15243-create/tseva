//! The app's look: calm, macOS-like (system font, soft greys, one blue accent, rounded
//! controls without outlines), in a dark and a light version. Both egui styles are set up
//! once at startup; switching only flips which one is used, so it costs nothing per frame.
//!
//! Colours of the app's own chrome go through [`ui`] (or the named functions below), which
//! maps a dark-theme grey to its light-theme counterpart. Colours drawn over the photo
//! (handles, guides, labels) stay as they are in both themes.

use eframe::egui::{self, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Stroke, TextStyle};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

pub const ACCENT: Color32 = Color32::from_rgb(10, 132, 255); // macOS systemBlue
pub const GREEN: Color32 = Color32::from_rgb(36, 138, 61);
pub const RED: Color32 = Color32::from_rgb(215, 58, 50);

const BG: Color32 = Color32::from_rgb(30, 30, 31); // content area
const PANEL: Color32 = Color32::from_rgb(40, 40, 42); // bars and side panels
const CONTROL: Color32 = Color32::from_rgb(58, 58, 60);
const TEXT: Color32 = Color32::from_rgb(235, 235, 240);
const TEXT_DIM: Color32 = Color32::from_rgb(152, 152, 157);
const SEPARATOR: Color32 = Color32::from_rgb(56, 56, 58);

static LIGHT: AtomicBool = AtomicBool::new(false);

/// The light theme is on.
pub fn is_light() -> bool {
    LIGHT.load(Ordering::Relaxed)
}

/// A dark-theme chrome colour as it should look in the current theme.
#[inline]
pub fn ui(c: Color32) -> Color32 {
    if is_light() { to_light(c) } else { c }
}

/// Dark greys become light greys and light text becomes dark text; the small tint of
/// each channel is kept, so a bluish grey stays bluish.
fn to_light(c: Color32) -> Color32 {
    let m = |v: u8| -> u8 {
        let v = v as i32;
        (if v < 128 { 272 - v } else { 263 - v }).clamp(0, 255) as u8
    };
    Color32::from_rgba_unmultiplied(m(c.r()), m(c.g()), m(c.b()), c.a())
}

pub fn bg() -> Color32 {
    ui(BG)
}
pub fn panel() -> Color32 {
    ui(PANEL)
}
pub fn text() -> Color32 {
    ui(TEXT)
}
pub fn text_dim() -> Color32 {
    ui(TEXT_DIM)
}
pub fn separator() -> Color32 {
    ui(SEPARATOR)
}

/// The saved choice: "dark", "light" or "system" (default).
pub fn saved(data_dir: &Path) -> String {
    std::fs::read_to_string(data_dir.join("theme.txt")).map(|s| s.trim().to_string()).unwrap_or_else(|_| "system".into())
}

pub fn save(data_dir: &Path, choice: &str) {
    let _ = std::fs::create_dir_all(data_dir);
    let _ = std::fs::write(data_dir.join("theme.txt"), choice);
}

/// Whether a choice means light right now ("system" asks Windows).
pub fn wants_light(choice: &str, ctx: &egui::Context) -> bool {
    match choice {
        "light" => true,
        "dark" => false,
        _ => ctx.system_theme() == Some(egui::Theme::Light),
    }
}

/// Switches the whole app (and the window title bar via `title_bar`) to light or dark.
pub fn set_light(ctx: &egui::Context, light: bool) {
    LIGHT.store(light, Ordering::Relaxed);
    let t = if light { egui::Theme::Light } else { egui::Theme::Dark };
    ctx.set_theme(t);
    ctx.send_viewport_cmd(egui::ViewportCommand::SetTheme(if light { egui::SystemTheme::Light } else { egui::SystemTheme::Dark }));
}

pub fn apply(ctx: &egui::Context) {
    load_system_font(ctx);
    for light in [false, true] {
        let t = if light { egui::Theme::Light } else { egui::Theme::Dark };
        ctx.style_mut_of(t, |style| set_style(style, light));
    }
    set_light(ctx, false);
}

fn set_style(style: &mut egui::Style, light: bool) {
    let c = |c: Color32| if light { to_light(c) } else { c };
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
    s.menu_margin = egui::Margin::same(6);

    let v = &mut style.visuals;
    v.dark_mode = !light;
    v.panel_fill = c(PANEL);
    v.window_fill = c(PANEL);
    v.extreme_bg_color = c(Color32::from_rgb(22, 22, 23));
    v.faint_bg_color = c(Color32::from_rgb(36, 36, 38));
    v.override_text_color = None;
    v.hyperlink_color = ACCENT;
    v.selection.bg_fill = if light { Color32::from_rgb(180, 213, 255) } else { ACCENT };
    v.selection.stroke = Stroke::new(1.0, if light { Color32::from_rgb(20, 20, 24) } else { Color32::WHITE });
    v.window_corner_radius = CornerRadius::same(10);
    v.menu_corner_radius = CornerRadius::same(8);
    v.window_stroke = Stroke::new(1.0, c(SEPARATOR));
    v.window_shadow = egui::Shadow { offset: [0, 8], blur: 28, spread: 0, color: Color32::from_black_alpha(if light { 40 } else { 110 }) };
    v.popup_shadow = egui::Shadow { offset: [0, 4], blur: 16, spread: 0, color: Color32::from_black_alpha(if light { 35 } else { 90 }) };
    v.slider_trailing_fill = true;

    let r = CornerRadius::same(6);
    let w = &mut v.widgets;
    w.noninteractive.bg_fill = c(PANEL);
    w.noninteractive.weak_bg_fill = c(PANEL);
    w.noninteractive.bg_stroke = Stroke::new(1.0, c(SEPARATOR)); // separators
    w.noninteractive.fg_stroke = Stroke::new(1.0, c(TEXT_DIM));
    w.noninteractive.corner_radius = r;
    for (st, fill) in [
        (&mut w.inactive, CONTROL),
        (&mut w.hovered, Color32::from_rgb(72, 72, 74)),
        (&mut w.active, Color32::from_rgb(84, 84, 86)),
        (&mut w.open, Color32::from_rgb(72, 72, 74)),
    ] {
        st.bg_fill = c(fill);
        st.weak_bg_fill = c(fill);
        st.bg_stroke = Stroke::NONE;
        st.fg_stroke = Stroke::new(1.0, c(TEXT));
        st.corner_radius = r;
        st.expansion = 0.0;
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn light_mapping_turns_dark_chrome_light_and_text_dark() {
        assert!(to_light(BG).r() > 230);
        assert!(to_light(TEXT).r() < 40);
        assert!(to_light(PANEL).r() < to_light(BG).r(), "panels a little darker than the content area");
        assert_eq!(to_light(Color32::from_black_alpha(80)).a(), 80);
    }
}
