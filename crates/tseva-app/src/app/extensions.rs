//! Extensions: parts of TSEVA you can add or remove. Today that's Magnets.
//!
//! The choice is a small text file (`magnets=on` / `magnets=off`). The installer writes one
//! next to tseva.exe; About > Extensions writes one in the data folder. The newer of the two
//! wins, so reinstalling with the box ticked brings Magnets back, and so does Add in the app.
//! Removing Magnets hides it and keeps your magnet projects, so adding it again restores them.

use eframe::egui::{self, vec2, Color32, Id, RichText};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use super::{TsevaApp, View};
use crate::theme;

const FILE: &str = "extensions.txt";

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Extensions {
    pub magnets: bool,
}

impl Default for Extensions {
    fn default() -> Self {
        Self { magnets: true }
    }
}

fn parse(text: &str) -> Extensions {
    let mut e = Extensions::default();
    for line in text.lines() {
        if let Some((k, v)) = line.split_once('=') {
            if k.trim() == "magnets" {
                e.magnets = !matches!(v.trim(), "off" | "0" | "false" | "no");
            }
        }
    }
    e
}

fn read(path: &Path) -> Option<(SystemTime, Extensions)> {
    let text = std::fs::read_to_string(path).ok()?;
    let when = std::fs::metadata(path).and_then(|m| m.modified()).unwrap_or(SystemTime::UNIX_EPOCH);
    Some((when, parse(&text)))
}

fn install_file() -> Option<PathBuf> {
    Some(std::env::current_exe().ok()?.parent()?.join(FILE))
}

impl Extensions {
    /// The newest choice: the installer's or the app's own; Magnets on if neither says.
    pub fn load(data_dir: &Path) -> Self {
        Self::newest(read(&data_dir.join(FILE)), install_file().and_then(|f| read(&f)))
    }

    fn newest(app: Option<(SystemTime, Extensions)>, installer: Option<(SystemTime, Extensions)>) -> Self {
        match (app, installer) {
            (Some(a), Some(i)) => if i.0 > a.0 { i.1 } else { a.1 },
            (Some(a), None) => a.1,
            (None, Some(i)) => i.1,
            (None, None) => Self::default(),
        }
    }

    pub fn save(&self, data_dir: &Path) {
        let _ = std::fs::create_dir_all(data_dir);
        let _ = std::fs::write(data_dir.join(FILE), format!("magnets={}\n", if self.magnets { "on" } else { "off" }));
    }
}

impl TsevaApp {
    pub(super) fn set_magnets(&mut self, on: bool) {
        self.ext.magnets = on;
        self.ext.save(&self.data_dir);
        if !on {
            if self.view == View::Magnets {
                self.view = View::Grid;
            }
            // Its memory goes; the projects stay on disk.
            self.mag = None;
        }
        self.status = if on { "Magnets added: find it in the top bar".into() } else { "Magnets removed. Your magnet projects are kept".into() };
    }

    /// About > Extensions…: what's there, with Add / Remove.
    pub(super) fn extensions_window(&mut self, ctx: &egui::Context) {
        if !self.ext_open {
            return;
        }
        let mut open = true;
        let mut change = None;
        egui::Window::new(RichText::new("Extensions").font(theme::semibold(15.0)))
            .id(Id::unique("extensions"))
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .default_width(440.0)
            .anchor(egui::Align2::CENTER_CENTER, vec2(0.0, 0.0))
            .show(ctx, |ui| {
                ui.set_width(440.0);
                crate::widgets::dim_text(ui, "Add the parts of TSEVA you use, remove the ones you don't. Nothing is lost when you remove one.");
                ui.add_space(10.0);
                egui::Frame::new().fill(theme::text().gamma_multiply(0.05)).corner_radius(10).inner_margin(14).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.vertical(|ui| {
                            ui.label(RichText::new("Magnets").font(theme::semibold(15.0)).color(theme::text()));
                            ui.add(
                                egui::Label::new(
                                    RichText::new("Design photo magnets with frames, lay them out on sheets and print them, also live at events.")
                                        .size(13.0)
                                        .color(theme::text_dim()),
                                )
                                .wrap(),
                            );
                            ui.add_space(4.0);
                            let state = if self.ext.magnets { ("Added", theme::GREEN) } else { ("Not added", theme::text_dim()) };
                            ui.label(RichText::new(state.0).size(12.0).color(state.1));
                        });
                    });
                    ui.add_space(8.0);
                    ui.allocate_ui_with_layout(vec2(ui.available_width(), 30.0), egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if self.ext.magnets {
                            if ui.add(egui::Button::new("Remove").min_size(vec2(90.0, 28.0))).on_hover_text("Hides the Magnets tab. Your magnet projects are kept").clicked() {
                                change = Some(false);
                            }
                        } else if ui.add(egui::Button::new(RichText::new("Add").color(Color32::WHITE)).fill(theme::ACCENT).min_size(vec2(90.0, 28.0))).clicked() {
                            change = Some(true);
                        }
                    });
                });
            });
        if let Some(on) = change {
            self.set_magnets(on);
        }
        if !open {
            self.ext_open = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn newest_choice_wins_and_magnets_is_on_by_default() {
        assert!(parse("").magnets);
        assert!(!parse("magnets=off\n").magnets);
        assert!(parse("magnets = on").magnets);
        let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(100);
        let t1 = t0 + Duration::from_secs(10);
        let (on, off) = (Extensions { magnets: true }, Extensions { magnets: false });
        assert_eq!(Extensions::newest(None, None), on);
        assert_eq!(Extensions::newest(Some((t1, off)), Some((t0, on))), off, "removed in the app after installing");
        assert_eq!(Extensions::newest(Some((t0, off)), Some((t1, on))), on, "reinstalled with Magnets ticked");
        assert_eq!(Extensions::newest(None, Some((t0, off))), off, "installed without Magnets");
    }
}
