//! Right-click menus on the big photo: one for viewing (the loupe in View) and one for
//! editing (Edit). Thumbnails keep their own menu (photo_menu.rs). The menus only collect
//! actions; they run next frame like keyboard shortcuts, so menu and keys behave the same.

use super::{Action, ZoomRequest};
use eframe::egui;
use tseva_catalog::{ColorLabel, Flag};

/// One menu line with its shortcut; pushes `a` when clicked.
fn item(ui: &mut egui::Ui, out: &mut Vec<Action>, label: &str, key: &str, a: Action) {
    if ui.add(egui::Button::new(label).shortcut_text(key)).clicked() {
        out.push(a);
        ui.close();
    }
}

/// A line with a tick when `on`.
fn check(ui: &mut egui::Ui, out: &mut Vec<Action>, label: &str, key: &str, on: bool, a: Action) {
    if ui.add(egui::Button::selectable(on, label).shortcut_text(key)).clicked() {
        out.push(a);
        ui.close();
    }
}

fn zoom_items(ui: &mut egui::Ui, out: &mut Vec<Action>) {
    item(ui, out, "Fit in Window", "Ctrl+0", Action::Zoom(ZoomRequest::Fit));
    item(ui, out, "Zoom to 100%", "Z", Action::Zoom(ZoomRequest::To(1.0)));
    item(ui, out, "Zoom In", "Ctrl+=", Action::Zoom(ZoomRequest::By(1.25)));
    item(ui, out, "Zoom Out", "Ctrl+-", Action::Zoom(ZoomRequest::By(0.8)));
}

/// Stars, flags and colour labels as one compact block.
fn marks(ui: &mut egui::Ui, out: &mut Vec<Action>, rating: u8, flag: Flag) {
    ui.menu_button("Rating", |ui| {
        for n in 0..=5u8 {
            let label = if n == 0 { "None".to_string() } else { "★".repeat(n as usize) };
            check(ui, out, &label, &n.to_string(), rating == n, Action::Rate(n));
        }
    });
    ui.menu_button("Flag", |ui| {
        check(ui, out, "Pick", "P", flag == Flag::Pick, Action::SetFlag(Flag::Pick));
        check(ui, out, "Reject", "X", flag == Flag::Rejected, Action::SetFlag(Flag::Rejected));
        check(ui, out, "Unflagged", "U", flag == Flag::None, Action::SetFlag(Flag::None));
    });
    ui.menu_button("Color Label", |ui| {
        for (name, key, c) in [("Red", "6", ColorLabel::Red), ("Yellow", "7", ColorLabel::Yellow), ("Green", "8", ColorLabel::Green), ("Blue", "9", ColorLabel::Blue)] {
            item(ui, out, name, key, Action::Color(c));
        }
    });
}

/// What the View menu needs to know about the photo and the window.
pub(super) struct ViewState {
    pub rating: u8,
    pub flag: Flag,
    pub info: bool,
    pub focus: bool,
    /// A video: Edit is off.
    pub video: bool,
}

/// Right-click on the big photo in View.
pub(super) fn view_menu(ui: &mut egui::Ui, s: &ViewState) -> Vec<Action> {
    let mut out = Vec::new();
    ui.set_min_width(230.0);
    if s.video {
        ui.add_enabled(false, egui::Button::new("Edit Photo").shortcut_text("D")).on_disabled_hover_text(super::video::NO_EDIT);
    } else {
        item(ui, &mut out, "Edit Photo", "D", Action::Develop);
    }
    item(ui, &mut out, "Back to Grid", "G", Action::Grid);
    item(ui, &mut out, "Compare", "Shift+C", Action::Compare);
    item(ui, &mut out, "Survey", "N", Action::Survey);
    ui.separator();
    zoom_items(ui, &mut out);
    ui.separator();
    marks(ui, &mut out, s.rating, s.flag);
    ui.separator();
    check(ui, &mut out, "Show Info", "I", s.info, Action::ToggleInfo);
    check(ui, &mut out, "Show Focus Point", "Shift+F", s.focus, Action::ToggleFocus);
    ui.separator();
    item(ui, &mut out, "Add to Quick Collection", "B", Action::QuickCollection);
    item(ui, &mut out, "Add Keywords…", "Ctrl+K", Action::Keywords);
    ui.separator();
    item(ui, &mut out, "Rotate Left", "Ctrl+[", Action::RotateLeft);
    item(ui, &mut out, "Rotate Right", "Ctrl+]", Action::RotateRight);
    item(ui, &mut out, "Copy Settings…", "Ctrl+Shift+C", Action::Copy);
    item(ui, &mut out, "Paste Settings", "Ctrl+Shift+V", Action::Paste);
    item(ui, &mut out, "Create Virtual Copy", "Ctrl+'", Action::VirtualCopy);
    ui.separator();
    item(ui, &mut out, "Export…", "Ctrl+Shift+E", Action::Export);
    item(ui, &mut out, "Export with Previous", "Ctrl+Alt+Shift+E", Action::ExportPrevious);
    item(ui, &mut out, "Show in Explorer", "", Action::Reveal);
    out
}

/// What the Edit menu needs to know.
pub(super) struct EditState {
    pub before: bool,
    pub split: Option<bool>,
    pub clipping: bool,
    pub info: bool,
    pub bw: bool,
    pub tab: usize,
    pub has_previous: bool,
}

/// Right-click on the big photo in Edit.
pub(super) fn edit_menu(ui: &mut egui::Ui, s: &EditState) -> Vec<Action> {
    let mut out = Vec::new();
    ui.set_min_width(240.0);
    check(ui, &mut out, "Before / After", "\\", s.before, Action::BeforeAfter);
    check(ui, &mut out, "Split View, Left / Right", "Y", s.split == Some(false), Action::SplitView);
    check(ui, &mut out, "Split View, Top / Bottom", "Alt+Y", s.split == Some(true), Action::SplitViewVertical);
    check(ui, &mut out, "Clipping Warning", "J", s.clipping, Action::Clipping);
    check(ui, &mut out, "Show Info", "I", s.info, Action::ToggleInfo);
    ui.separator();
    zoom_items(ui, &mut out);
    ui.separator();
    item(ui, &mut out, "Auto Settings", "", Action::DevAuto);
    check(ui, &mut out, "Black & White", "V", s.bw, Action::BlackWhite);
    ui.add_enabled_ui(s.has_previous, |ui| item(ui, &mut out, "Previous Settings", "", Action::DevPrevious));
    item(ui, &mut out, "Reset All Settings", "", Action::DevReset);
    item(ui, &mut out, "White Balance Picker", "W", Action::WhiteBalancePicker);
    ui.separator();
    check(ui, &mut out, "Crop and Straighten", "R", s.tab == 1, Action::CropTool);
    check(ui, &mut out, "Remove", "Q", s.tab == 4, Action::RemoveTool);
    check(ui, &mut out, "Masks", "", s.tab == 2, Action::DevTab(2));
    check(ui, &mut out, "History", "", s.tab == 3, Action::DevTab(3));
    ui.separator();
    item(ui, &mut out, "Copy Settings…", "Ctrl+Shift+C", Action::Copy);
    item(ui, &mut out, "Paste Settings", "Ctrl+Shift+V", Action::Paste);
    item(ui, &mut out, "Sync Settings…", "Ctrl+Shift+S", Action::Sync);
    item(ui, &mut out, "New Snapshot", "Ctrl+N", Action::NewSnapshot);
    item(ui, &mut out, "Create Virtual Copy", "Ctrl+'", Action::VirtualCopy);
    ui.separator();
    item(ui, &mut out, "Rotate Left", "Ctrl+[", Action::RotateLeft);
    item(ui, &mut out, "Rotate Right", "Ctrl+]", Action::RotateRight);
    ui.separator();
    item(ui, &mut out, "Export…", "Ctrl+Shift+E", Action::Export);
    item(ui, &mut out, "Show in Explorer", "", Action::Reveal);
    out
}

/// Screenshot test only: draws a menu as if it had been opened by a right-click.
pub(super) fn test_show(ctx: &egui::Context, at: egui::Pos2, add: impl FnOnce(&mut egui::Ui)) {
    egui::Area::new(egui::Id::unique("test-menu")).order(egui::Order::Foreground).fixed_pos(at).show(ctx, |ui| {
        egui::Frame::menu(ui.style()).show(ui, |ui| {
            egui::containers::menu::menu_style(ui.style_mut());
            ui.with_layout(egui::Layout::top_down_justified(egui::Align::Min), add);
        });
    });
}
