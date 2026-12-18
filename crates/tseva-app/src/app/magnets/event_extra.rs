//! Event mode, the parts around the live screen: the guest screen on a second monitor, the
//! report after the event, and the gallery export for the client.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;

use eframe::egui::{self, pos2, vec2, Align2, Color32, FontId, Rect, RichText, Sense};
use tseva_print as tp;

use super::engine::Prio;
use super::event::Screen;
use super::layout_ui::{default_export_dir, sanitize};
use super::project;
use super::MagnetsUi;
use crate::theme;
use crate::widgets;

/// A gallery export running in the background.
pub struct Gallery {
    pub done: Arc<AtomicUsize>,
    pub total: Arc<AtomicUsize>,
    pub finished: Arc<AtomicBool>,
    pub cancel: Arc<AtomicBool>,
    pub dir: String,
}

/// The numbers of the report.
pub struct Report {
    pub made: usize,
    pub printed_magnets: usize,
    pub copies: u32,
    pub sheets: u32,
    pub reprints: u32,
    pub never: Vec<String>,
    pub hours: Vec<(u32, u32)>,
    pub total: f32,
}

impl Report {
    pub fn text(&self, event: &str, date: &str, price: f32) -> String {
        let mut s = format!("Event report: {event} ({date})\n\n");
        s += &format!("Magnets photographed: {}\n", self.made);
        s += &format!("Magnets printed: {} ({} copies)\n", self.printed_magnets, self.copies);
        s += &format!("Sheets used: {}\n", self.sheets);
        s += &format!("Reprints: {}\n", self.reprints);
        s += &format!("Never printed: {}\n", self.never.len());
        if price > 0.0 {
            s += &format!("Price per magnet: {price:.2}, total: {:.2}\n", self.total);
        }
        s += "\nMagnets printed per hour\n";
        let max = self.hours.iter().map(|h| h.1).max().unwrap_or(1).max(1);
        for (h, n) in &self.hours {
            s += &format!("{h:02}:00  {:<30} {n}\n", "#".repeat((*n * 30 / max) as usize));
        }
        if !self.never.is_empty() {
            s += "\nNever printed\n";
            for n in &self.never {
                s += &format!("  {n}\n");
            }
        }
        s
    }
}

impl MagnetsUi {
    pub fn report(&self) -> Report {
        let e = &self.project.ev;
        let printed: Vec<&super::project::Magnet> = self.project.magnets.iter().filter(|m| m.printed_n > 0).collect();
        let mut by_hour = std::collections::BTreeMap::new();
        for l in &e.log {
            *by_hour.entry(project::local_hour(l.t)).or_insert(0u32) += l.magnets;
        }
        let copies: u32 = printed.iter().map(|m| m.qty).sum();
        Report {
            made: self.project.magnets.iter().filter(|m| !m.hidden).count(),
            printed_magnets: printed.len(),
            copies,
            sheets: self.sheets_used(),
            reprints: e.reprints,
            never: self.project.magnets.iter().filter(|m| m.printed_n == 0 && !m.hidden).map(|m| if m.num > 0 { format!("{} {}", m.num, m.name) } else { m.name.clone() }).collect(),
            hours: by_hour.into_iter().collect(),
            total: e.price * copies as f32,
        }
    }

    fn export_dir(&self) -> std::path::PathBuf {
        let base = if self.prefs.export_dir.is_empty() { default_export_dir() } else { std::path::PathBuf::from(&self.prefs.export_dir) };
        base.join(sanitize(&self.project.name)).join(&self.project.date)
    }

    pub fn report_screen(&mut self, _ctx: &egui::Context, root: &mut egui::Ui) {
        let r = self.report();
        egui::CentralPanel::default().frame(egui::Frame::new().fill(theme::bg()).inner_margin(16.0)).show(root, |ui| {
            egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                ui.vertical_centered(|ui| {
                    ui.set_max_width(720.0);
                    ui.label(RichText::new("Event report").size(24.0).strong());
                    widgets::dim_text(ui, format!("{} · {}", self.project.event, self.project.date));
                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        ui.add_space((ui.available_width() - 4.0 * 170.0 - 30.0).max(0.0) / 2.0);
                        stat(ui, "Magnets", r.made.to_string());
                        stat(ui, "Printed", format!("{} ({} copies)", r.printed_magnets, r.copies));
                        stat(ui, "Sheets used", r.sheets.to_string());
                        stat(ui, "Reprints", r.reprints.to_string());
                    });
                    if self.project.ev.price > 0.0 {
                        ui.add_space(4.0);
                        ui.label(RichText::new(format!("Total: {:.2}  ({:.2} per magnet)", r.total, self.project.ev.price)).size(16.0));
                    }
                    ui.add_space(12.0);
                    ui.label(RichText::new("Magnets printed per hour").strong());
                    chart(ui, &r.hours);
                    ui.add_space(12.0);
                    ui.label(RichText::new(format!("Never printed ({})", r.never.len())).strong());
                    for n in r.never.iter().take(12) {
                        widgets::dim_text(ui, n.clone());
                    }
                    if r.never.len() > 12 {
                        widgets::dim_text(ui, format!("and {} more", r.never.len() - 12));
                    }
                    ui.add_space(14.0);
                    ui.horizontal(|ui| {
                        if ui.button("Save report as text").clicked() {
                            let dir = self.export_dir();
                            let _ = std::fs::create_dir_all(&dir);
                            let path = dir.join("event report.txt");
                            let text = r.text(&self.project.event, &self.project.date, self.project.ev.price);
                            self.event.report_msg = match std::fs::write(&path, text) {
                                Ok(()) => format!("Saved {}", path.display()),
                                Err(e) => format!("Could not save: {e}"),
                            };
                        }
                        let busy = self.event.gallery.as_ref().is_some_and(|g| !g.finished.load(Ordering::Relaxed));
                        if ui.add_enabled(!busy, egui::Button::new("Export gallery for the client")).on_hover_text("Every framed magnet as a JPEG, and a folder per guest number").clicked() {
                            self.start_gallery();
                        }
                        if ui.button("Back to the event").clicked() {
                            self.event.screen = if self.project.ev.on { Screen::Live } else { Screen::Setup };
                        }
                        if !self.project.ev.on && ui.button("New event").clicked() {
                            self.event.screen = Screen::Setup;
                        }
                    });
                    if let Some(g) = &self.event.gallery {
                        let (d, t) = (g.done.load(Ordering::Relaxed), g.total.load(Ordering::Relaxed).max(1));
                        ui.add_space(6.0);
                        if g.finished.load(Ordering::Relaxed) {
                            widgets::dim_text(ui, format!("Gallery saved in {}", g.dir));
                        } else {
                            ui.add(egui::ProgressBar::new(d as f32 / t as f32).desired_width(420.0).text(format!("Exporting {d} of {t}")));
                            if ui.button("Cancel").clicked() {
                                g.cancel.store(true, Ordering::Relaxed);
                            }
                        }
                    }
                    if !self.event.report_msg.is_empty() {
                        ui.add_space(6.0);
                        widgets::dim_text(ui, self.event.report_msg.clone());
                    }
                });
            });
        });
    }

    /// All framed magnets as JPEGs (trim size, no bleed), in `gallery/` and in one folder per
    /// guest number. Runs on a worker thread.
    fn start_gallery(&mut self) {
        let dir = self.export_dir();
        let uids: Vec<u64> = self.project.magnets.iter().filter(|m| !m.hidden).map(|m| m.uid).collect();
        let cancel = Arc::new(AtomicBool::new(false));
        let art = self.art_for(&uids, false, cancel.clone());
        let jobs: Vec<(u64, u32, String, (u32, u32))> = self.project.magnets.iter().filter(|m| !m.hidden).map(|m| (m.uid, m.num, m.stem(), self.project.settings_of(m).px())).collect();
        let g = Gallery { done: Arc::new(AtomicUsize::new(0)), total: Arc::new(AtomicUsize::new(jobs.len())), finished: Arc::new(AtomicBool::new(false)), cancel: cancel.clone(), dir: dir.to_string_lossy().into_owned() };
        let (done, fin, ctx) = (g.done.clone(), g.finished.clone(), self.ctx.clone());
        self.event.gallery = Some(g);
        std::thread::spawn(move || {
            use tp::ArtSource;
            let all = dir.join("gallery");
            let by = dir.join("by guest");
            let _ = std::fs::create_dir_all(&all);
            for (uid, num, stem, (w, h)) in jobs {
                if cancel.load(Ordering::Relaxed) {
                    break;
                }
                if let Some(img) = art.art(uid, w, h) {
                    let name = if num > 0 { format!("{num:04} {}.jpg", sanitize(&stem)) } else { format!("{}.jpg", sanitize(&stem)) };
                    let save = |p: &std::path::Path| {
                        if let Ok(f) = std::fs::File::create(p) {
                            let mut f = std::io::BufWriter::new(f);
                            let _ = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut f, 92).encode_image(&img);
                        }
                    };
                    save(&all.join(&name));
                    if num > 0 {
                        let d = by.join(format!("{num:04}"));
                        let _ = std::fs::create_dir_all(&d);
                        save(&d.join(&name));
                    }
                }
                done.fetch_add(1, Ordering::Relaxed);
                ctx.request_repaint();
            }
            fin.store(true, Ordering::Relaxed);
            ctx.request_repaint();
        });
    }

    /// The guest screen: a borderless full screen window on another monitor that cycles
    /// through the latest printed magnets with their numbers.
    pub fn guest_screen(&mut self, ctx: &egui::Context) {
        if !(self.project.ev.on && self.project.ev.second) {
            return;
        }
        let mut list: Vec<(u64, u64)> = self.project.magnets.iter().filter(|m| m.printed_n > 0 && !m.hidden).map(|m| (m.printed_at, m.uid)).collect();
        list.sort_by(|a, b| b.cmp(a));
        list.truncate(12);
        let idx = if list.is_empty() { 0 } else { (project::unix_secs() / 4) as usize % list.len() };
        let uid = list.get(idx).map(|x| x.1);
        let (mon, outer) = ctx.input(|i| (i.viewport().monitor_size, i.viewport().outer_rect));
        let mut b = egui::ViewportBuilder::default().with_title("TSEVA guests").with_decorations(false).with_inner_size(vec2(1280.0, 720.0));
        if let (Some(m), Some(o)) = (mon, outer) {
            // The other monitor is assumed to be the same size, next to this one.
            let x0 = (o.center().x / m.x).floor() * m.x;
            let pos = match self.project.ev.monitor {
                0 => pos2(x0 - m.x + 20.0, o.min.y.max(0.0) + 20.0),
                1 => pos2(x0 + m.x + 20.0, o.min.y.max(0.0) + 20.0),
                _ => pos2(o.min.x + 20.0, o.min.y.max(0.0) + m.y + 20.0),
            };
            b = b.with_position(pos);
        }
        b = b.with_fullscreen(true);
        let mut close = false;
        let num = uid.and_then(|u| self.project.get(u)).map_or(0, |m| m.num);
        let name = self.project.event.clone();
        let (mw, mh) = self.project.settings.size();
        let id = uid.and_then(|u| self.preview_min(u, 900, Prio::Grid).map(|t| t.hs[0].id()));
        ctx.show_viewport_immediate(egui::ViewportId::from_hash_of("tseva_guests"), b, |ui, _class| {
            egui::CentralPanel::default().frame(egui::Frame::new().fill(Color32::BLACK)).show(ui, |ui| {
                let area = ui.max_rect();
                let p = ui.painter();
                p.text(pos2(area.center().x, area.min.y + 40.0), Align2::CENTER_CENTER, name.clone(), FontId::proportional(34.0), Color32::from_gray(200));
                match id {
                    Some(t) => {
                        let k = ((area.width() - 200.0) / mw).min((area.height() - 220.0) / mh).max(0.1);
                        let r = Rect::from_center_size(area.center() + vec2(0.0, 10.0), vec2(mw * k, mh * k));
                        p.image(t, r, super::super::UV, Color32::WHITE);
                        p.text(pos2(area.center().x, r.max.y + 60.0), Align2::CENTER_CENTER, format!("Your number: {num}"), FontId::proportional(64.0), Color32::WHITE);
                    }
                    None => {
                        p.text(area.center(), Align2::CENTER_CENTER, "Your magnets will appear here", FontId::proportional(48.0), Color32::from_gray(160));
                    }
                }
            });
            if ui.ctx().input(|i| i.viewport().close_requested() || i.key_pressed(egui::Key::Escape)) {
                close = true;
            }
            ui.ctx().request_repaint_after(std::time::Duration::from_secs(1));
        });
        if close {
            self.project.ev.second = false;
            self.event_saved("Guest screen");
        }
    }
}

fn stat(ui: &mut egui::Ui, label: &str, value: String) {
    let (r, _) = ui.allocate_exact_size(vec2(170.0, 80.0), Sense::hover());
    ui.painter().rect_filled(r, 12.0, theme::panel());
    ui.painter().text(r.center() - vec2(0.0, 10.0), Align2::CENTER_CENTER, value, FontId::proportional(20.0), theme::text());
    ui.painter().text(r.center() + vec2(0.0, 22.0), Align2::CENTER_CENTER, label, FontId::proportional(13.0), theme::text_dim());
}

/// Bars per hour of the day.
fn chart(ui: &mut egui::Ui, hours: &[(u32, u32)]) {
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width().min(680.0), 140.0), Sense::hover());
    ui.painter().rect_filled(r, 10.0, theme::panel());
    if hours.is_empty() {
        ui.painter().text(r.center(), Align2::CENTER_CENTER, "Nothing printed yet", FontId::proportional(13.0), theme::text_dim());
        return;
    }
    let (first, last) = (hours.first().map_or(0, |h| h.0), hours.last().map_or(0, |h| h.0));
    let n = (last - first + 1) as f32;
    let max = hours.iter().map(|h| h.1).max().unwrap_or(1).max(1) as f32;
    let inner = r.shrink2(vec2(14.0, 22.0));
    let bw = inner.width() / n;
    for (h, c) in hours {
        let x = inner.min.x + (*h - first) as f32 * bw;
        let bh = inner.height() * *c as f32 / max;
        let bar = Rect::from_min_max(pos2(x + 3.0, inner.max.y - bh), pos2(x + bw - 3.0, inner.max.y));
        ui.painter().rect_filled(bar, 3.0, theme::ACCENT);
        ui.painter().text(pos2(bar.center().x, bar.min.y - 2.0), Align2::CENTER_BOTTOM, format!("{c}"), FontId::proportional(11.0), theme::text());
        ui.painter().text(pos2(bar.center().x, inner.max.y + 4.0), Align2::CENTER_TOP, format!("{h:02}"), FontId::proportional(11.0), theme::text_dim());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn report_text_lists_the_numbers() {
        let r = Report { made: 10, printed_magnets: 8, copies: 12, sheets: 3, reprints: 1, never: vec!["4 a.jpg".into()], hours: vec![(13, 4), (14, 8)], total: 48.0 };
        let t = r.text("Party", "2026-01-02", 4.0);
        assert!(t.contains("Sheets used: 3"));
        assert!(t.contains("total: 48.00"));
        assert!(t.contains("14:00"));
        assert!(t.contains("4 a.jpg"));
    }
}
