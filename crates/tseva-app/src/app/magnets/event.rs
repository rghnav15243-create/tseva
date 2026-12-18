//! Event mode: live at an event. A hot folder is watched; every new photo that finishes
//! writing becomes a magnet with the default frame and a face-centred crop, and sheets are
//! printed one after another.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use eframe::egui::{self, vec2, Color32, RichText, Sense};

use super::engine::Prio;
use super::project::{Project, Status};
use super::{is_photo, MagnetsUi};
use crate::theme;
use crate::widgets;

pub struct EventState {
    pub active: bool,
    pub folder: String,
    known: HashSet<PathBuf>,
    /// File -> (size at the last look, stable looks in a row).
    watching: HashMap<PathBuf, (u64, u32)>,
    last_poll: Option<Instant>,
    pub made: u32,
    pub sheets_printed: u32,
    pub demo: bool,
    pub last_added: Vec<u64>,
}

impl Default for EventState {
    fn default() -> Self {
        Self { active: false, folder: String::new(), known: HashSet::new(), watching: HashMap::new(), last_poll: None, made: 0, sheets_printed: 0, demo: false, last_added: Vec::new() }
    }
}

impl EventState {
    pub fn sync_from(&mut self, p: &Project) {
        self.folder = p.hot_folder.clone();
        self.active = false;
        self.made = 0;
        self.last_added.clear();
    }
}

fn list_photos(dir: &str) -> Vec<(PathBuf, u64)> {
    let Ok(rd) = std::fs::read_dir(dir) else { return Vec::new() };
    rd.filter_map(|e| e.ok())
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        .filter(|e| is_photo(&e.path()))
        .map(|e| (e.path(), e.metadata().map(|m| m.len()).unwrap_or(0)))
        .collect()
}

impl MagnetsUi {
    pub fn start_event(&mut self) {
        if self.event.folder.is_empty() {
            return;
        }
        self.project.hot_folder = self.event.folder.clone();
        // Photos already there are not new.
        self.event.known = list_photos(&self.event.folder).into_iter().map(|p| p.0).collect();
        self.event.watching.clear();
        self.event.active = true;
        self.event.last_poll = None;
        self.changed("Hot folder");
        self.status = "Watching the hot folder".into();
    }

    pub fn poll_event(&mut self, _ctx: &egui::Context) {
        if !self.event.active || self.event.last_poll.is_some_and(|t| t.elapsed() < Duration::from_millis(500)) {
            return;
        }
        self.event.last_poll = Some(Instant::now());
        let mut ready = Vec::new();
        let mut now = HashMap::new();
        for (p, size) in list_photos(&self.event.folder) {
            if self.event.known.contains(&p) {
                continue;
            }
            // Still being written until the size stays the same for two looks.
            let stable = match self.event.watching.get(&p) {
                Some((s, n)) if *s == size && size > 0 => n + 1,
                _ => 0,
            };
            if stable >= 1 {
                ready.push(p);
            } else {
                now.insert(p, (size, stable));
            }
        }
        for p in &ready {
            self.event.known.insert(p.clone());
        }
        self.event.watching = now;
        ready.sort();
        let mut kept = Vec::new();
        for p in ready {
            let uids = self.add_photos(vec![(p, 0, String::new())]);
            for u in uids {
                if let Some(m) = self.project.get_mut(u) {
                    m.status = Status::Ready;
                }
                self.event.made += 1;
                kept.push(u);
                self.event.last_added.push(u);
            }
        }
        if self.event.last_added.len() > 12 {
            let n = self.event.last_added.len() - 12;
            self.event.last_added.drain(..n);
        }
        if !kept.is_empty() {
            self.status = format!("Added {} new magnet{}", kept.len(), if kept.len() == 1 { "" } else { "s" });
            self.auto_print_if_full();
        }
    }

    /// The magnets not printed yet, in order.
    fn pending(&self) -> Vec<u64> {
        self.project.magnets.iter().filter(|m| !m.printed && m.qty > 0).map(|m| m.uid).collect()
    }

    fn pending_copies(&self) -> u32 {
        self.pending().iter().filter_map(|u| self.project.get(*u)).map(|m| m.qty).sum()
    }

    fn sheet_capacity(&self) -> u32 {
        let o = self.opts();
        let (w, h) = self.project.settings.size();
        tseva_print::fit_count(tseva_print::SizeMm { w, h }, &o).0
    }

    /// Prints the whole sheets that are full (all of them with `all`).
    fn print_pending(&mut self, all: bool) {
        if self.layout.job.is_some() {
            return;
        }
        let cap = self.sheet_capacity().max(1);
        let pending = self.pending();
        let pick: Vec<u64> = if all {
            pending
        } else {
            let sheets = self.pending_copies() / cap;
            let mut total = 0;
            let mut v = Vec::new();
            for u in pending {
                let q = self.project.get(u).map_or(1, |m| m.qty);
                if total + q > sheets * cap && !v.is_empty() {
                    break;
                }
                total += q;
                v.push(u);
            }
            v
        };
        if pick.is_empty() {
            self.status = "Nothing waiting to print".into();
            return;
        }
        let copies = self.prefs.copies;
        self.load_printers();
        self.start_print(pick, Vec::new(), copies, true);
    }

    pub fn print_now(&mut self) {
        self.print_pending(true);
    }

    fn auto_print_if_full(&mut self) {
        if self.project.auto_print && self.pending_copies() >= self.sheet_capacity().max(1) {
            self.print_pending(false);
        }
    }

    pub fn event_tab(&mut self, ctx: &egui::Context, root: &mut egui::Ui) {
        self.load_printers();
        egui::CentralPanel::default().frame(egui::Frame::new().fill(theme::bg()).inner_margin(16.0)).show(root, |ui| {
            ui.vertical_centered(|ui| {
                ui.set_max_width(900.0);
                self.event_body(ctx, ui);
            });
        });
        if !ctx.egui_wants_keyboard_input() && ctx.input(|i| i.key_pressed(egui::Key::P) && !i.modifiers.command) {
            self.print_now();
        }
    }

    fn event_body(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.label("Hot folder");
            let mut f = self.event.folder.clone();
            if ui.add(egui::TextEdit::singleline(&mut f).desired_width(420.0).hint_text("Folder where the camera or phone puts new photos")).changed() {
                self.event.folder = f;
                self.event.active = false;
            }
            if ui.button("Choose…").clicked() {
                if let Some(d) = rfd::FileDialog::new().pick_folder() {
                    self.event.folder = d.to_string_lossy().into_owned();
                    self.event.active = false;
                }
            }
            let on = self.event.active;
            let label = if on { "Stop watching" } else { "Start watching" };
            if ui.add_enabled(on || !self.event.folder.is_empty(), egui::Button::new(RichText::new(label).color(Color32::WHITE)).fill(if on { theme::RED } else { theme::GREEN })).clicked() {
                if on {
                    self.event.active = false;
                } else {
                    self.start_event();
                }
            }
        });
        ui.horizontal(|ui| {
            ui.label("Frame");
            let cur = self.project.default_frame.and_then(|id| self.lib.get(id)).map(|f| f.name.clone()).unwrap_or_else(|| "No frame".into());
            let mut pick = None;
            egui::ComboBox::from_id_salt("event_frame").width(160.0).selected_text(cur).show_ui(ui, |ui| {
                if ui.selectable_label(self.project.default_frame.is_none(), "No frame").clicked() {
                    pick = Some(None);
                }
                for f in &self.lib.frames {
                    if ui.selectable_label(self.project.default_frame == Some(f.id), &f.name).clicked() {
                        pick = Some(Some(f.id));
                    }
                }
            });
            if let Some(p) = pick {
                self.project.default_frame = p;
                self.changed("Default frame");
            }
            ui.add_space(12.0);
            ui.label("Printer");
            let names: Vec<String> = self.layout.printers.as_ref().map(|p| p.iter().map(|x| x.name.clone()).collect()).unwrap_or_default();
            egui::ComboBox::from_id_salt("event_printer").width(220.0).selected_text(self.prefs.printer.clone()).show_ui(ui, |ui| {
                for n in names {
                    ui.selectable_value(&mut self.prefs.printer, n.clone(), n);
                }
            });
            ui.add_space(12.0);
            let mut a = self.project.auto_print;
            if ui.checkbox(&mut a, "Print automatically when a sheet is full").changed() {
                self.project.auto_print = a;
                self.changed("Auto print");
            }
        });
        ui.add_space(14.0);
        let cap = self.sheet_capacity();
        let waiting = self.pending_copies();
        ui.horizontal(|ui| {
            ui.add_space((ui.available_width() - 3.0 * 250.0 - 24.0).max(0.0) / 2.0);
            stat(ui, "Magnets made", self.event.made.max(self.project.magnets.len() as u32).to_string());
            stat(ui, "Sheets printed", self.event.sheets_printed.to_string());
            let full = waiting / cap.max(1);
            if full > 0 {
                stat(ui, "Waiting to print", format!("{waiting} ({full} full sheet{})", if full == 1 { "" } else { "s" }));
            } else {
                stat(ui, "On the next sheet", format!("{waiting} of {cap}"));
            }
        });
        ui.add_space(14.0);
        let busy = self.layout.job.is_some();
        let (rect, resp) = ui.allocate_exact_size(vec2(420.0, 64.0), Sense::click());
        let enabled = !busy && waiting > 0;
        let fill = if enabled { if resp.hovered() { theme::ACCENT.gamma_multiply(0.85) } else { theme::ACCENT } } else { theme::ui(Color32::from_rgb(64, 64, 68)) };
        ui.painter().rect_filled(rect, 12.0, fill);
        ui.painter().text(rect.center(), egui::Align2::CENTER_CENTER, if busy { "Printing…" } else { "Print sheet now" }, egui::FontId::proportional(24.0), Color32::WHITE);
        if resp.on_hover_text("P").clicked() && enabled {
            self.print_now();
        }
        if let Some(j) = &self.layout.job {
            ui.add_space(6.0);
            let (d, t) = (j.done_count(), j.total_count());
            ui.add(egui::ProgressBar::new(d as f32 / t as f32).desired_width(420.0).text(format!("{} {d} of {t}", j.what)));
        }
        ui.add_space(14.0);
        widgets::dim_text(ui, "Latest magnets");
        let ids: Vec<u64> = if self.event.last_added.is_empty() { self.project.magnets.iter().rev().take(6).map(|m| m.uid).collect() } else { self.event.last_added.iter().rev().take(6).copied().collect() };
        let ppp = ctx.pixels_per_point();
        ui.horizontal(|ui| {
            for u in ids {
                let (w, h) = self.project.get(u).map(|m| self.project.settings_of(m).size()).unwrap_or((50.0, 70.0));
                let side = 150.0;
                let s = (side / w.max(h)).min(side / h);
                let size = vec2(w * s, h * s);
                let (r, _) = ui.allocate_exact_size(size, Sense::hover());
                match self.preview(u, (size.x * ppp) as u32, Prio::Grid) {
                    Some(t) => { ui.painter().image(t.hs[0].id(), r, super::super::UV, Color32::WHITE); }
                    None => { ui.painter().rect_filled(r, 4.0, theme::ui(Color32::from_rgb(52, 52, 55))); }
                }
            }
        });
        if self.event.active {
            ui.add_space(8.0);
            widgets::dim_text(ui, format!("Watching {} (new photos are added once they have finished copying)", self.event.folder));
        }
    }
}

fn stat(ui: &mut egui::Ui, label: &str, value: String) {
    let (r, _) = ui.allocate_exact_size(vec2(250.0, 92.0), Sense::hover());
    ui.painter().rect_filled(r, 12.0, theme::panel());
    ui.painter().text(r.center() - vec2(0.0, 12.0), egui::Align2::CENTER_CENTER, value, egui::FontId::proportional(32.0), theme::text());
    ui.painter().text(r.center() + vec2(0.0, 26.0), egui::Align2::CENTER_CENTER, label, egui::FontId::proportional(13.0), theme::text_dim());
    ui.add_space(4.0);
}
