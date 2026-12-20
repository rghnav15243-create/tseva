//! Help: the manual (F1), keyboard shortcuts, and the first-time tour.
//!
//! The manual is docs/MANUAL.md, built into the app: `#` starts a chapter, `##` a section,
//! `- ` a bullet, `| a | b |` a two-column row, `**bold**` and `` `keys` `` inline.
//! The tour points at parts of the window that record where they are (see [`anchor`]).

use eframe::egui::{self, pos2, vec2, Align2, Color32, FontId, Id, LayerId, Order, Rect, RichText, Stroke};
use egui::text::{LayoutJob, TextFormat};

use super::TsevaApp;
use crate::theme;

const MANUAL: &str = include_str!("../../../../docs/MANUAL.md");

/// A chapter of the manual: its title and its lines.
struct Chapter {
    title: &'static str,
    lines: Vec<&'static str>,
}

fn chapters() -> Vec<Chapter> {
    let mut out: Vec<Chapter> = Vec::new();
    for line in MANUAL.lines() {
        if let Some(t) = line.strip_prefix("# ") {
            out.push(Chapter { title: t.trim(), lines: Vec::new() });
        } else if let Some(c) = out.last_mut() {
            c.lines.push(line);
        }
    }
    out
}

#[derive(Default)]
pub(super) struct HelpUi {
    pub open: bool,
    chapter: usize,
    search: String,
    /// The tour's step, while it's showing.
    pub tour: Option<usize>,
    /// The first-run check has been made.
    checked: bool,
}

/// Records where a part of the window is, for the tour to point at.
pub(super) fn anchor(ctx: &egui::Context, name: &'static str, rect: Rect) {
    ctx.data_mut(|d| d.insert_temp(Id::unique(("tour-anchor", name)), rect));
}

fn anchor_of(ctx: &egui::Context, name: &'static str) -> Option<Rect> {
    ctx.data(|d| d.get_temp::<Rect>(Id::unique(("tour-anchor", name))))
}

struct Step {
    anchor: Option<&'static str>,
    title: &'static str,
    body: &'static str,
}

const STEPS: &[Step] = &[
    Step {
        anchor: None,
        title: "Welcome to TSEVA",
        body: "A one-minute tour of where things are. You can see it again any time from Help.",
    },
    Step {
        anchor: Some("modes"),
        title: "Four places",
        body: "Import brings photos in. View is where you look through them, rate them and choose the keepers. Edit adjusts a photo. Magnets designs and prints photo magnets.",
    },
    Step {
        anchor: Some("cull"),
        title: "Choose Best Photos",
        body: "TSEVA groups bursts and picks the best frame of each: sharp, eyes open, smiling. It only suggests; nothing is deleted. Best Only then shows just those.",
    },
    Step {
        anchor: Some("toolbar"),
        title: "Rate and flag",
        body: "1 to 5 for stars, P to pick, X to reject, 6 to 9 for colour labels. Hold Shift to mark a photo and move on. Every key has a button here too.",
    },
    Step {
        anchor: Some("modes"),
        title: "Edit",
        body: "Press D to edit a photo: light, colour, crop, masks, retouching and presets. Edits save themselves and never change your original file.",
    },
    Step {
        anchor: Some("export"),
        title: "Export",
        body: "Save finished photos as JPEG and more, sized and sharpened for where they're going (Ctrl+Shift+E).",
    },
    Step {
        anchor: Some("help"),
        title: "Help is here",
        body: "The manual (F1) explains every feature, with all the keyboard shortcuts.\n\nTSEVA is free. Consider buying me a coffee, please enjoy using the app, and report any bugs to @roi_newman.",
    },
];

fn tour_done_file(app: &TsevaApp) -> std::path::PathBuf {
    app.data_dir.join("tour-done.txt")
}

impl TsevaApp {
    /// Starts the tour on the first run (not during automated screenshots, unless asked).
    pub(super) fn maybe_start_tour(&mut self) {
        let shot = std::env::var("TSEVA_SCREENSHOT_VIEW").ok();
        if let Some(m) = shot.as_deref().filter(|m| m.starts_with("manual")) {
            self.help.open = true;
            if m == "manual-shortcuts" {
                self.help.chapter = chapters().iter().position(|c| c.title == "Keyboard Shortcuts").unwrap_or(0);
            }
            return;
        }
        if let Some(step) = shot.as_deref().and_then(|m| m.strip_prefix("tour-")).and_then(|n| n.parse::<usize>().ok()) {
            self.help.tour = Some(step.min(STEPS.len() - 1));
            return;
        }
        if shot.is_none() && std::env::var_os("TSEVA_SCREENSHOT").is_none() && !tour_done_file(self).exists() {
            self.help.tour = Some(0);
        }
    }

    pub(super) fn start_tour(&mut self) {
        self.help.open = false;
        self.help.tour = Some(0);
    }

    fn end_tour(&mut self) {
        self.help.tour = None;
        let _ = std::fs::create_dir_all(&self.data_dir);
        let _ = std::fs::write(tour_done_file(self), "done");
    }

    /// The tour is showing: the app's own keys wait.
    pub(super) fn tour_active(&self) -> bool {
        self.help.tour.is_some()
    }

    /// "?" in the header: manual, shortcuts, tour, about.
    pub(super) fn help_button(&mut self, ui: &mut egui::Ui) {
        let r = ui.menu_button(RichText::new("Help").color(theme::text()), |ui| {
            ui.set_min_width(200.0);
            if ui.add(egui::Button::new("Manual").shortcut_text("F1")).clicked() {
                self.help.open = true;
                self.help.search.clear();
                self.help.chapter = 0;
                ui.close();
            }
            if ui.button("Keyboard Shortcuts").clicked() {
                self.help.open = true;
                self.help.search.clear();
                self.help.chapter = chapters().iter().position(|c| c.title == "Keyboard Shortcuts").unwrap_or(0);
                ui.close();
            }
            if ui.button("Take the Tour").clicked() {
                self.start_tour();
                ui.close();
            }
            ui.separator();
            self.about_menu(ui);
        });
        anchor(ui.ctx(), "help", r.response.rect);
    }

    pub(super) fn help_ui(&mut self, ctx: &egui::Context) {
        if !self.help.checked {
            self.help.checked = true;
            self.maybe_start_tour();
        }
        if ctx.input(|i| i.key_pressed(egui::Key::F1)) && !self.tour_active() {
            self.help.open = !self.help.open;
        }
        if self.help.open {
            self.manual_window(ctx);
        }
        if self.help.tour.is_some() {
            self.tour_ui(ctx);
        }
    }

    fn manual_window(&mut self, ctx: &egui::Context) {
        let chapters = chapters();
        let screen = ctx.content_rect();
        let size = vec2((screen.width() - 120.0).clamp(560.0, 980.0), (screen.height() - 120.0).clamp(420.0, 720.0));
        let mut open = true;
        egui::Window::new(RichText::new("TSEVA Manual").font(theme::semibold(15.0)))
            .id(Id::unique("manual"))
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .default_size(size)
            .default_pos(screen.center() - size / 2.0)
            .show(ctx, |ui| {
                let q = self.help.search.trim().to_lowercase();
                ui.horizontal_top(|ui| {
                    // Chapters (and search) on the left.
                    ui.vertical(|ui| {
                        ui.set_width(190.0);
                        ui.add(egui::TextEdit::singleline(&mut self.help.search).hint_text("Search the manual").desired_width(190.0));
                        ui.add_space(8.0);
                        for (i, c) in chapters.iter().enumerate() {
                            let hits = if q.is_empty() { 0 } else { c.lines.iter().filter(|l| l.to_lowercase().contains(&q)).count() };
                            if !q.is_empty() && hits == 0 && !c.title.to_lowercase().contains(&q) {
                                continue;
                            }
                            let chosen = self.help.chapter == i;
                            let label = RichText::new(c.title).font(if chosen { theme::semibold(13.5) } else { FontId::proportional(13.5) });
                            let r = ui.add_sized([190.0, 28.0], egui::Button::selectable(chosen, label).right_text(if hits > 0 { hits.to_string() } else { String::new() }));
                            if r.clicked() {
                                self.help.chapter = i;
                            }
                        }
                    });
                    ui.separator();
                    // The chapter.
                    let Some(c) = chapters.get(self.help.chapter) else { return };
                    egui::ScrollArea::vertical().id_salt(("manual-page", self.help.chapter)).auto_shrink([false, false]).show(ui, |ui| ui.vertical(|ui| {
                        ui.set_max_width(640.0);
                        ui.add_space(2.0);
                        ui.label(RichText::new(c.title).font(theme::semibold(24.0)).color(theme::text()));
                        ui.add_space(6.0);
                        let mut table = false;
                        for line in &c.lines {
                            let hit = !q.is_empty() && line.to_lowercase().contains(&q);
                            if let Some(h) = line.strip_prefix("## ") {
                                ui.add_space(14.0);
                                ui.label(RichText::new(h).font(theme::semibold(16.0)).color(theme::text()));
                                ui.add_space(2.0);
                                table = false;
                            } else if let Some(row) = line.strip_prefix('|') {
                                let cells: Vec<&str> = row.trim_end_matches('|').split('|').map(str::trim).collect();
                                if !table {
                                    ui.add_space(4.0);
                                    table = true;
                                }
                                ui.horizontal(|ui| {
                                    let (keys, what) = (cells.first().copied().unwrap_or(""), cells.get(1).copied().unwrap_or(""));
                                    ui.allocate_ui(vec2(250.0, 24.0), |ui| {
                                        ui.label(rich(keys, hit));
                                    });
                                    ui.label(rich(what, hit));
                                });
                            } else if let Some(b) = line.strip_prefix("- ") {
                                ui.horizontal_top(|ui| {
                                    ui.label(RichText::new("•").color(theme::text_dim()));
                                    ui.add(egui::Label::new(rich(b, hit)).wrap());
                                });
                            } else if line.trim().is_empty() {
                                ui.add_space(4.0);
                            } else {
                                ui.add(egui::Label::new(rich(line, hit)).wrap());
                            }
                        }
                        ui.add_space(20.0);
                    }));
                });
            });
        if !open {
            self.help.open = false;
        }
    }

    fn tour_ui(&mut self, ctx: &egui::Context) {
        let Some(step) = self.help.tour else { return };
        let s = &STEPS[step.min(STEPS.len() - 1)];
        let body = if self.ext.magnets {
            s.body.to_string()
        } else {
            s.body.replace(" Magnets designs and prints photo magnets.", "")
        };
        let title = if self.ext.magnets { s.title.to_string() } else { s.title.replace("Four", "Three") };
        let screen = ctx.content_rect();
        let target = s.anchor.and_then(|a| anchor_of(ctx, a)).map(|r| r.expand(6.0)).filter(|r| screen.intersects(*r));

        // Dim everything but the part being explained, in a layer of its own below the card.
        let dim_id = Id::unique("tour-dim");
        let dim_area = egui::Area::new(dim_id).order(Order::Foreground).interactable(false).fixed_pos(screen.min);
        let p = ctx.layer_painter(LayerId::new(Order::Foreground, dim_id));
        dim_area.show(ctx, |ui| ui.allocate_space(vec2(1.0, 1.0)));
        let dim = Color32::from_black_alpha(if theme::is_light() { 110 } else { 150 });
        match target {
            Some(t) => {
                p.rect_filled(Rect::from_min_max(screen.min, pos2(screen.max.x, t.min.y)), 0.0, dim);
                p.rect_filled(Rect::from_min_max(pos2(screen.min.x, t.max.y), screen.max), 0.0, dim);
                p.rect_filled(Rect::from_min_max(pos2(screen.min.x, t.min.y), pos2(t.min.x, t.max.y)), 0.0, dim);
                p.rect_filled(Rect::from_min_max(pos2(t.max.x, t.min.y), pos2(screen.max.x, t.max.y)), 0.0, dim);
                p.rect_stroke(t, 8.0, Stroke::new(2.0, theme::ACCENT), egui::StrokeKind::Outside);
            }
            None => {
                p.rect_filled(screen, 0.0, dim);
            }
        }

        // The card: under the highlighted part, or above it near the bottom, or centred.
        let card_w = 360.0;
        let area = egui::Modal::default_area(Id::unique("tour-card"));
        let area = match target {
            Some(t) if t.center().y < screen.center().y => {
                let x = (t.center().x - card_w / 2.0).clamp(screen.min.x + 16.0, screen.max.x - card_w - 16.0);
                area.anchor(Align2::LEFT_TOP, vec2(x, t.max.y + 14.0))
            }
            Some(t) => {
                let x = (t.center().x - card_w / 2.0).clamp(screen.min.x + 16.0, screen.max.x - card_w - 16.0);
                area.anchor(Align2::LEFT_BOTTOM, vec2(x, -(screen.max.y - t.min.y) - 14.0))
            }
            None => area,
        };
        let frame = egui::Frame::popup(&ctx.global_style()).inner_margin(egui::Margin::same(18)).corner_radius(12);
        let (mut next, mut back, mut skip) = (false, false, false);
        // The card stays above the dimming.
        ctx.move_to_top(LayerId::new(Order::Foreground, Id::unique("tour-card")));
        egui::Modal::new(Id::unique("tour-card")).area(area).frame(frame).backdrop_color(Color32::TRANSPARENT).show(ctx, |ui| {
            ui.set_width(card_w - 36.0);
            ui.label(RichText::new(&title).font(theme::semibold(17.0)).color(theme::text()));
            ui.add_space(4.0);
            ui.add(egui::Label::new(RichText::new(&body).size(13.5).color(theme::text())).wrap());
            ui.add_space(14.0);
            // Progress dots, then the buttons on a row of their own.
            let (r, _) = ui.allocate_exact_size(vec2(STEPS.len() as f32 * 12.0, 10.0), egui::Sense::hover());
            for i in 0..STEPS.len() {
                let c = if i == step { theme::ACCENT } else { theme::text_dim().gamma_multiply(0.5) };
                ui.painter().circle_filled(pos2(r.min.x + 5.0 + i as f32 * 12.0, r.center().y), 3.5, c);
            }
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let last = step + 1 == STEPS.len();
                    let label = if step == 0 { "Show Me Around" } else if last { "Done" } else { "Next" };
                    if ui.add(egui::Button::new(RichText::new(label).color(Color32::WHITE)).fill(theme::ACCENT).min_size(vec2(96.0, 28.0))).clicked() {
                        next = true;
                    }
                    if last && ui.add(egui::Button::new("Buy Me a Coffee").min_size(vec2(64.0, 28.0))).on_hover_text("Opens your browser").clicked() {
                        super::open_coffee_page();
                    }
                    if step > 0 && ui.add(egui::Button::new("Back").min_size(vec2(64.0, 28.0))).clicked() {
                        back = true;
                    }
                    if !last && ui.add(egui::Button::new(RichText::new(if step == 0 { "Not Now" } else { "Skip" }).color(theme::text_dim())).frame(false)).clicked() {
                        skip = true;
                    }
                });
            });
        });
        ctx.input(|i| {
            if i.key_pressed(egui::Key::Enter) || i.key_pressed(egui::Key::ArrowRight) {
                next = true;
            }
            if i.key_pressed(egui::Key::ArrowLeft) {
                back = true;
            }
            if i.key_pressed(egui::Key::Escape) {
                skip = true;
            }
        });
        if skip {
            self.end_tour();
        } else if next {
            if step + 1 >= STEPS.len() {
                self.end_tour();
            } else {
                self.help.tour = Some(step + 1);
            }
        } else if back {
            self.help.tour = Some(step.saturating_sub(1));
        }
    }
}

/// A line of manual text: **bold** in semibold, `keys` as small key caps, search hits marked.
fn rich(text: &str, hit: bool) -> LayoutJob {
    let mut job = LayoutJob::default();
    let body = TextFormat { font_id: FontId::proportional(14.0), color: theme::text(), ..Default::default() };
    let body = if hit { TextFormat { background: theme::ACCENT.gamma_multiply(0.18), ..body } } else { body };
    let bold = TextFormat { font_id: theme::semibold(14.0), ..body.clone() };
    let key = TextFormat {
        font_id: FontId::proportional(12.5),
        color: theme::text(),
        background: theme::text().gamma_multiply(0.09),
        ..Default::default()
    };
    let mut rest = text;
    while !rest.is_empty() {
        let next_b = rest.find("**");
        let next_k = rest.find('`');
        match (next_b, next_k) {
            (Some(b), k) if k.is_none_or(|k| b < k) => {
                job.append(&rest[..b], 0.0, body.clone());
                let after = &rest[b + 2..];
                let end = after.find("**").unwrap_or(after.len());
                job.append(&after[..end], 0.0, bold.clone());
                rest = after.get(end + 2..).unwrap_or("");
            }
            (_, Some(k)) => {
                job.append(&rest[..k], 0.0, body.clone());
                let after = &rest[k + 1..];
                let end = after.find('`').unwrap_or(after.len());
                job.append(&format!(" {} ", &after[..end]), 0.0, key.clone());
                rest = after.get(end + 1..).unwrap_or("");
            }
            _ => {
                job.append(rest, 0.0, body.clone());
                rest = "";
            }
        }
    }
    job
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manual_has_chapters_and_every_tour_step_is_well_formed() {
        let c = chapters();
        assert!(c.len() >= 6, "{} chapters", c.len());
        assert!(c.iter().any(|c| c.title == "Keyboard Shortcuts"));
        assert!(c.iter().all(|c| !c.lines.is_empty()));
        let job = rich("Press **Import** then `Ctrl+O` now", false);
        assert_eq!(job.text, "Press Import then  Ctrl+O  now");
        assert!(STEPS.iter().all(|s| !s.title.is_empty() && !s.body.is_empty()));
    }
}
