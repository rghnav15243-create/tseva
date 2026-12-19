//! The extra screens of the event mode: sources (cards, watch folders, guest uploads),
//! the guest kiosk, costs and inventory, the print history, the operator settings and the
//! checks shown next to the live picture.

use std::sync::atomic::Ordering;

use eframe::egui::{self, vec2, Align2, Color32, FontId, RichText, Sense};
use tseva_print as tp;

use super::event::{PinAsk, Screen};
use super::operator;
use super::printq;
use super::project::{self, PrinterRole};
use super::qc;
use super::reports;
use super::upload;
use super::MagnetsUi;
use crate::theme;
use crate::widgets;

fn card(ui: &mut egui::Ui, width: f32, add: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::new().fill(theme::panel()).corner_radius(12.0).inner_margin(16.0).show(ui, |ui| {
        ui.set_width(width);
        add(ui);
    });
    ui.add_space(12.0);
}

fn tile(ui: &mut egui::Ui, label: &str, value: String, col: Color32) {
    let (r, _) = ui.allocate_exact_size(vec2(138.0, 78.0), Sense::hover());
    ui.painter().rect_filled(r, 12.0, theme::panel());
    ui.painter().text(r.center() - vec2(0.0, 10.0), Align2::CENTER_CENTER, value, FontId::proportional(22.0), col);
    ui.painter().text(r.center() + vec2(0.0, 22.0), Align2::CENTER_CENTER, label, FontId::proportional(13.0), theme::text_dim());
}

fn page(ui: &mut egui::Ui, title: &str, sub: &str, width: f32, body: impl FnOnce(&mut egui::Ui)) {
    egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
        ui.vertical_centered(|ui| {
            ui.set_max_width(width);
            ui.label(RichText::new(title).size(24.0).strong());
            if !sub.is_empty() {
                widgets::dim_text(ui, sub);
            }
            ui.add_space(10.0);
            body(ui);
        });
    });
}

impl MagnetsUi {
    fn back_button(&mut self, ui: &mut egui::Ui) {
        if ui.button("Back to the event").clicked() {
            self.event.screen = Screen::Live;
        }
    }

    // ------------------------------------------------------------ setup card extras

    pub(super) fn setup_extra(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        let mut changed = false;
        ui.label(RichText::new("Orders and sheets").size(16.0).strong());
        ui.add_space(4.0);
        changed |= ui.checkbox(&mut self.project.ev.keep_orders, "Keep orders together (a guest's copies on one sheet when they fit)").changed();
        ui.horizontal(|ui| {
            ui.label("Empty slots on a partly full sheet");
            let names = ["Leave empty", "House card", "Spare copies", "Ask me"];
            let cur = names[self.project.ev.fill_mode.min(3) as usize];
            egui::ComboBox::from_id_salt("fill_mode").width(150.0).selected_text(cur).show_ui(ui, |ui| {
                for (i, n) in names.iter().enumerate() {
                    changed |= ui.selectable_value(&mut self.project.ev.fill_mode, i as u8, *n).changed();
                }
            });
        });
        ui.horizontal(|ui| {
            ui.label("House card");
            changed |= ui.selectable_value(&mut self.project.ev.house_kind, 1, "QR code").changed();
            changed |= ui.selectable_value(&mut self.project.ev.house_kind, 0, "Logo picture").changed();
        });
        if self.project.ev.house_kind == 1 {
            ui.horizontal(|ui| {
                ui.label("Text or web address");
                changed |= ui.add(egui::TextEdit::singleline(&mut self.project.ev.house_text).desired_width(320.0).hint_text("https://example.com/my-studio")).changed();
            });
        } else {
            ui.horizontal(|ui| {
                ui.label("Logo file");
                changed |= ui.add(egui::TextEdit::singleline(&mut self.project.ev.house_logo).desired_width(280.0)).changed();
                if ui.button("Choose…").clicked() {
                    if let Some(f) = rfd::FileDialog::new().add_filter("Pictures", &["png", "jpg", "jpeg"]).pick_file() {
                        self.project.ev.house_logo = f.to_string_lossy().into_owned();
                        changed = true;
                    }
                }
            });
        }
        ui.add_space(10.0);
        ui.separator();
        ui.add_space(6.0);
        ui.label(RichText::new("Photos").size(16.0).strong());
        ui.horizontal(|ui| {
            changed |= ui.checkbox(&mut self.project.ev.face_copies, "Copies = number of faces, at most").changed();
            changed |= ui.add(egui::DragValue::new(&mut self.project.ev.face_max).range(1..=9)).changed();
        });
        changed |= ui.checkbox(&mut self.project.ev.auto_upscale, "Enlarge photos that have too few pixels (sharper filter)").changed();
        ui.add_space(10.0);
        ui.separator();
        ui.add_space(6.0);
        self.printers_card(ui, &mut changed);
        ui.add_space(10.0);
        ui.separator();
        ui.add_space(6.0);
        self.operator_card(ctx, ui, &mut changed);
        if changed {
            self.changed("Event setup");
        }
    }

    fn printers_card(&mut self, ui: &mut egui::Ui, changed: &mut bool) {
        ui.label(RichText::new("Printers").size(16.0).strong());
        widgets::dim_text(ui, "More than one printer: by magnet size, taking turns or the least busy. A failed sheet goes to the next printer with the same paper.");
        ui.horizontal(|ui| {
            ui.label("Choose a printer for each sheet");
            let cur = printq::POLICIES.iter().find(|p| p.0 == self.project.ev.policy).map_or("One printer", |p| p.1);
            egui::ComboBox::from_id_salt("print_policy").width(150.0).selected_text(cur).show_ui(ui, |ui| {
                for (v, n) in printq::POLICIES {
                    *changed |= ui.selectable_value(&mut self.project.ev.policy, v, n).changed();
                }
            });
        });
        let names: Vec<String> = self.layout.printers.as_ref().map(|p| p.iter().map(|x| x.name.clone()).collect()).unwrap_or_default();
        let papers: Vec<String> = tp::Paper::presets().into_iter().map(|p| p.name).collect();
        let mut remove = None;
        for (i, r) in self.project.ev.printers.iter_mut().enumerate() {
            ui.horizontal(|ui| {
                egui::ComboBox::from_id_salt(("role_printer", i)).width(210.0).selected_text(if r.name.is_empty() { "Printer".to_string() } else { r.name.clone() }).show_ui(ui, |ui| {
                    for n in &names {
                        *changed |= ui.selectable_value(&mut r.name, n.clone(), n).changed();
                    }
                });
                *changed |= ui.add(egui::DragValue::new(&mut r.w).range(0.0..=400.0).suffix(" mm")).on_hover_text("Magnet width this printer is for (0 = any size)").changed();
                ui.label("×");
                *changed |= ui.add(egui::DragValue::new(&mut r.h).range(0.0..=400.0).suffix(" mm")).changed();
                egui::ComboBox::from_id_salt(("role_paper", i)).width(70.0).selected_text(r.paper.clone()).show_ui(ui, |ui| {
                    for n in &papers {
                        *changed |= ui.selectable_value(&mut r.paper, n.clone(), n).changed();
                    }
                });
                if ui.small_button("Remove").clicked() {
                    remove = Some(i);
                }
            });
        }
        if let Some(i) = remove {
            self.project.ev.printers.remove(i);
            *changed = true;
        }
        if ui.button("Add a printer").clicked() {
            let name = self.layout.printers.as_ref().and_then(|p| p.first()).map(|x| x.name.clone()).unwrap_or_default();
            self.project.ev.printers.push(PrinterRole { name, w: 0.0, h: 0.0, paper: self.project.layout.paper.clone() });
            *changed = true;
        }
    }

    fn operator_card(&mut self, ctx: &egui::Context, ui: &mut egui::Ui, changed: &mut bool) {
        ui.label(RichText::new("Operator and booth").size(16.0).strong());
        ui.horizontal(|ui| {
            *changed |= ui.checkbox(&mut self.project.ev.booth, "Dark booth mode").on_hover_text("Dark theme, everything but the live picture dimmed").changed();
        });
        ui.horizontal(|ui| {
            ui.label("Text on the gallery pictures");
            *changed |= ui.add(egui::TextEdit::singleline(&mut self.project.ev.wm_text).desired_width(220.0).hint_text("© Studio name")).changed();
        });
        ui.horizontal(|ui| {
            ui.label(if self.prefs.pin.is_empty() { "PIN lock (4 to 6 digits)" } else { "PIN lock is on. New PIN" });
            ui.add(egui::TextEdit::singleline(&mut self.event.pin_new).password(true).desired_width(90.0).char_limit(6));
            if ui.add_enabled(operator::valid_pin(&self.event.pin_new), egui::Button::new("Set PIN")).clicked() {
                self.prefs.pin = operator::make_pin(&self.event.pin_new).unwrap_or_default();
                self.event.pin_new.clear();
                self.prefs.save(&self.data);
                self.event.pin_msg = "PIN saved. Use Lock on the live screen".into();
            }
            if !self.prefs.pin.is_empty() && ui.button("Remove PIN").clicked() {
                self.prefs.pin.clear();
                self.prefs.save(&self.data);
                self.event.pin_msg = "PIN removed".into();
            }
        });
        if !self.event.pin_msg.is_empty() {
            widgets::dim_text(ui, self.event.pin_msg.clone());
        }
        ui.add_space(6.0);
        ui.label("Keys of the live screen (click one, then press the new key)");
        if let Some(act) = self.event.key_wait {
            let hit = ctx.input(|i| {
                i.events.iter().find_map(|e| match e {
                    egui::Event::Key { key, pressed: true, .. } => Some(*key),
                    _ => None,
                })
            });
            if let Some(k) = hit {
                self.event.key_wait = None;
                if k == egui::Key::Escape {
                    self.event.key_msg.clear();
                } else {
                    match operator::set_key(&mut self.prefs.keys, act, k) {
                        Ok(()) => {
                            self.prefs.save(&self.data);
                            self.event.key_msg.clear();
                        }
                        Err(e) => self.event.key_msg = e,
                    }
                }
            }
        }
        egui::Grid::new("key_grid").num_columns(4).spacing([12.0, 6.0]).show(ui, |ui| {
            for (i, (act, _, label, _)) in operator::ACTS.iter().enumerate() {
                ui.label(*label);
                let waiting = self.event.key_wait == Some(*act);
                let text = if waiting { "press a key…".to_string() } else { self.key_name(*act) };
                if ui.add(egui::Button::new(text).min_size(vec2(110.0, 24.0)).selected(waiting)).clicked() {
                    self.event.key_wait = Some(*act);
                }
                if i % 2 == 1 {
                    ui.end_row();
                }
            }
        });
        ui.horizontal(|ui| {
            if ui.button("Reset keys").clicked() {
                operator::reset_keys(&mut self.prefs.keys);
                self.prefs.save(&self.data);
                self.event.key_msg.clear();
            }
            if !self.event.key_msg.is_empty() {
                ui.colored_label(theme::RED, self.event.key_msg.clone());
            }
        });
    }

    /// The PIN question (Unlock).
    pub(super) fn pin_dialog(&mut self, ctx: &egui::Context) {
        let Some(PinAsk::Unlock) = self.event.pin_ask else { return };
        let mut buf = std::mem::take(&mut self.event.pin_buf);
        let (mut go, mut cancel) = (false, false);
        egui::Modal::new(egui::Id::unique("magnets_pin")).show(ctx, |ui| {
            ui.set_width(260.0);
            ui.label(RichText::new("Enter the PIN").size(16.0).strong());
            ui.add_space(6.0);
            let r = ui.add(egui::TextEdit::singleline(&mut buf).password(true).desired_width(120.0).char_limit(6));
            r.request_focus();
            if r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                go = true;
            }
            if !self.event.pin_msg.is_empty() {
                ui.colored_label(theme::RED, self.event.pin_msg.clone());
            }
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                go |= ui.add(egui::Button::new(RichText::new("Unlock").color(Color32::WHITE)).fill(theme::ACCENT)).clicked();
                cancel = ui.button("Cancel").clicked();
            });
        });
        if go {
            if operator::check_pin(&self.prefs.pin, &buf) {
                self.event.locked = false;
                self.event.pin_ask = None;
                self.event.pin_msg.clear();
            } else {
                self.event.pin_msg = "That is not the PIN".into();
            }
            buf.clear();
        }
        if cancel {
            self.event.pin_ask = None;
            self.event.pin_msg.clear();
            buf.clear();
        }
        self.event.pin_buf = buf;
    }

    // ------------------------------------------------------------ the live screen's checks

    /// Order of the current magnet and the checks before printing.
    pub(super) fn side_extras(&mut self, ui: &mut egui::Ui) {
        if let Some(u) = self.cur.filter(|u| self.project.get(*u).is_some()) {
            let mut order = self.project.get(u).map(|m| m.order.clone()).unwrap_or_default();
            ui.horizontal(|ui| {
                ui.label("Order");
                if ui.add(egui::TextEdit::singleline(&mut order).desired_width(150.0).hint_text("guest number")).on_hover_text("Magnets with the same order are printed on the same sheet").changed() {
                    if let Some(m) = self.project.get_mut(u) {
                        m.order = order;
                    }
                    self.changed("Order");
                }
            });
            ui.add_space(6.0);
        }
        let lines = self.checks();
        let head = if lines.is_empty() { "Checks: all good".to_string() } else { format!("Checks ({})", lines.len()) };
        ui.label(RichText::new(head).strong());
        for (col, text) in lines {
            ui.horizontal_wrapped(|ui| {
                ui.colored_label(col, "●");
                ui.label(RichText::new(text).size(12.5));
            });
        }
        ui.add_space(10.0);
    }

    /// Warnings of the current magnet and of the queue: low resolution, blown highlights,
    /// bursts queued twice, paper that does not fit.
    pub fn checks(&mut self) -> Vec<(Color32, String)> {
        let amber = Color32::from_rgb(220, 150, 30);
        let mut v = Vec::new();
        if let Some(u) = self.cur.filter(|u| self.project.get(*u).is_some()) {
            for w in self.warnings(u) {
                v.push((if w.level == qc::Level::Error { theme::RED } else { amber }, w.text));
            }
        }
        let pend = self.pending();
        let queued: Vec<&project::Magnet> = pend.iter().filter_map(|u| self.project.get(*u)).collect();
        for (_, uids) in qc::queued_bursts(&queued) {
            let nums: Vec<String> = uids.iter().filter_map(|u| self.project.get(*u)).map(|m| format!("#{}", m.num)).collect();
            v.push((amber, format!("Photos of one burst are all in the queue ({})", nums.join(", "))));
        }
        let o = self.opts();
        let p = o.paper.oriented();
        let usable = (p.w - o.paper.margins[1] - o.paper.margins[3], p.h - o.paper.margins[0] - o.paper.margins[2]);
        let roles = self.roles();
        let size = self.project.settings.size();
        let mut rr = 0;
        let role = printq::route(&roles, self.project.ev.policy, size, &vec![0; roles.len()], &mut rr, &[]).and_then(|i| roles.get(i).cloned());
        if let Some(m) = qc::paper_problem(size, &o.paper.name, usable, role.as_ref().map(|r| (r.w, r.h))) {
            v.push((theme::RED, m));
        }
        for r in roles.iter().filter(|r| !r.paper.is_empty() && r.paper != self.project.layout.paper) {
            v.push((amber, format!("{} has {} paper, the sheets are laid out for {}", r.name, r.paper, self.project.layout.paper)));
        }
        v
    }

    // ------------------------------------------------------------ sources

    fn start_upload(&mut self) {
        let Some(ing) = &self.event.ingest else {
            self.event.upload_msg = "Start the event first".into();
            return;
        };
        match upload::start(ing.dir.join("guest uploads"), ing.sender(), self.ctx.clone()) {
            Ok(s) => {
                self.event.qr = super::qr::modules(&s.url).unwrap_or_default();
                self.event.upload = Some(s);
                self.event.upload_msg.clear();
            }
            Err(e) => self.event.upload_msg = e,
        }
    }

    fn stop_upload(&mut self) {
        self.event.upload = None;
        self.event.qr.clear();
    }

    pub(super) fn sources_screen(&mut self, _ctx: &egui::Context, root: &mut egui::Ui) {
        let demo = self.event.demo_sources;
        let cards: Vec<String> = if demo { vec!["E:".into()] } else { self.event.ingest.as_ref().map(|i| i.cards.clone()).unwrap_or_default() };
        let importing = self.event.ingest.as_ref().and_then(|i| i.import.as_ref()).map(|i| (i.drive.clone(), i.done.load(Ordering::Relaxed), i.total.load(Ordering::Relaxed)));
        let (dups, known) = if demo { (3, 41) } else { self.event.ingest.as_ref().map_or((0, 0), |i| (i.dups, i.known())) };
        let url = if demo { Some("http://192.168.1.20:8787/3f9a8c71d2e0b45a6c13/".to_string()) } else { self.event.upload.as_ref().map(|u| u.url.clone()) };
        let (acc, rej) = if demo { (7, 1) } else { self.event.upload.as_ref().map_or((0, 0), |u| (u.accepted.load(Ordering::Relaxed), u.rejected.load(Ordering::Relaxed))) };
        let active = self.event.active || demo;
        egui::CentralPanel::default().frame(egui::Frame::new().fill(theme::bg()).inner_margin(16.0)).show(root, |ui| {
            page(ui, "Photo sources", "Every photo is checked against what was already imported in this event; the same file twice is skipped.", 700.0, |ui| {
                card(ui, 668.0, |ui| {
                    ui.label(RichText::new("Folders").size(16.0).strong());
                    ui.label(format!("Hot folder: {}", if self.event.folder.is_empty() { "not set".into() } else { self.event.folder.clone() }));
                    let mut remove = None;
                    for (i, d) in self.project.ev.watch.iter().enumerate() {
                        ui.horizontal(|ui| {
                            ui.label(format!("Also watching: {d}"));
                            if ui.small_button("Remove").clicked() {
                                remove = Some(i);
                            }
                        });
                    }
                    if let Some(i) = remove {
                        self.project.ev.watch.remove(i);
                        self.changed("Watch folders");
                    }
                    ui.horizontal(|ui| {
                        ui.add(egui::TextEdit::singleline(&mut self.event.new_watch).desired_width(340.0).hint_text("Another folder, e.g. a network share"));
                        if ui.button("Choose…").clicked() {
                            if let Some(d) = rfd::FileDialog::new().pick_folder() {
                                self.event.new_watch = d.to_string_lossy().into_owned();
                            }
                        }
                        if ui.add_enabled(!self.event.new_watch.trim().is_empty(), egui::Button::new("Add folder")).clicked() {
                            let d = std::mem::take(&mut self.event.new_watch);
                            self.project.ev.watch.push(d.trim().to_string());
                            self.changed("Watch folders");
                        }
                    });
                });
                card(ui, 668.0, |ui| {
                    ui.label(RichText::new("Memory cards").size(16.0).strong());
                    if !active {
                        widgets::dim_text(ui, "Start the event to import from a card");
                    } else if cards.is_empty() && importing.is_none() {
                        widgets::dim_text(ui, "Insert a card with a DCIM folder; it appears here within 2 seconds");
                    }
                    for c in &cards {
                        ui.horizontal(|ui| {
                            ui.label(format!("Card {c} is inserted"));
                            if ui.add_enabled(importing.is_none(), egui::Button::new(RichText::new(format!("Import from card {c}")).color(Color32::WHITE)).fill(theme::ACCENT)).on_hover_text("Copies only the photos that are new to this event").clicked() {
                                let ctx = self.ctx.clone();
                                if let Some(i) = &mut self.event.ingest {
                                    i.import_card(c, ctx);
                                }
                            }
                        });
                    }
                    if let Some((d, done, total)) = importing {
                        ui.add(egui::ProgressBar::new(done as f32 / total.max(1) as f32).desired_width(420.0).text(format!("Copying from {d}: {done} of {total}")));
                    }
                    widgets::dim_text(ui, format!("{known} photos known in this event, {dups} duplicates skipped"));
                });
                card(ui, 668.0, |ui| {
                    ui.label(RichText::new("Guest uploads over Wi-Fi").size(16.0).strong());
                    widgets::dim_text(ui, "Off until you switch it on. Guests must be on the same Wi-Fi as this PC. Only JPEG, PNG and HEIC up to 25 MB are accepted, and the link only works with the code in the QR.");
                    ui.add_space(6.0);
                    match &url {
                        None => {
                            if ui.add_enabled(active, egui::Button::new(RichText::new("Start guest uploads").color(Color32::WHITE)).fill(theme::GREEN)).clicked() {
                                self.start_upload();
                            }
                            if !self.event.upload_msg.is_empty() {
                                ui.colored_label(theme::RED, self.event.upload_msg.clone());
                            }
                        }
                        Some(u) => {
                            ui.horizontal(|ui| {
                                let (r, _) = ui.allocate_exact_size(vec2(190.0, 190.0), Sense::hover());
                                if !self.event.qr.is_empty() {
                                    super::qr::paint(ui.painter(), r, &self.event.qr);
                                }
                                ui.vertical(|ui| {
                                    ui.label(RichText::new("Scan to send a photo").strong());
                                    ui.label(RichText::new(u.clone()).monospace().size(12.0));
                                    ui.label(format!("{acc} received, {rej} refused"));
                                    ui.add_space(8.0);
                                    if ui.add(egui::Button::new(RichText::new("Stop").color(Color32::WHITE)).fill(theme::RED)).clicked() {
                                        self.stop_upload();
                                    }
                                    widgets::dim_text(ui, "It also stops when the event ends.");
                                });
                            });
                        }
                    }
                });
                self.back_button(ui);
            });
        });
    }

    // ------------------------------------------------------------ kiosk

    pub(super) fn kiosk_screen(&mut self, _ctx: &egui::Context, root: &mut egui::Ui) {
        egui::CentralPanel::default().frame(egui::Frame::new().fill(theme::bg()).inner_margin(16.0)).show(root, |ui| {
            page(ui, "Guest kiosk", "What guests see on the second screen", 900.0, |ui| {
                ui.horizontal(|ui| {
                    let mut c = false;
                    c |= ui.checkbox(&mut self.project.ev.second, "Guest screen on the other monitor").changed();
                    c |= ui.checkbox(&mut self.project.ev.kiosk_approve, "Guests approve their photo (touch)").on_hover_text("The screen shows the newest photo with Approve, Retake and a copies stepper").changed();
                    let names = ["Left monitor", "Right monitor", "Below"];
                    egui::ComboBox::from_id_salt("kiosk_monitor").width(130.0).selected_text(names[self.project.ev.monitor.min(2) as usize]).show_ui(ui, |ui| {
                        for (i, n) in names.iter().enumerate() {
                            c |= ui.selectable_value(&mut self.project.ev.monitor, i as u32, *n).changed();
                        }
                    });
                    if c {
                        self.event_saved("Kiosk");
                    }
                });
                ui.add_space(8.0);
                let w = ui.available_width().min(860.0);
                let (r, _) = ui.allocate_exact_size(vec2(w, w * 9.0 / 16.0), Sense::hover());
                ui.painter().rect_filled(r, 10.0, Color32::BLACK);
                let data = self.kiosk_data();
                let acts = super::kiosk::draw(ui, r, &data);
                self.apply_guest(acts);
                ui.add_space(8.0);
                widgets::dim_text(ui, "A guest's choice shows on the live screen (Guest approved, Guest wants a retake). You can override it with Add to queue or Skip.");
                ui.add_space(8.0);
                self.back_button(ui);
            });
        });
    }

    // ------------------------------------------------------------ costs

    pub(super) fn costs_screen(&mut self, _ctx: &egui::Context, root: &mut egui::Ui) {
        egui::CentralPanel::default().frame(egui::Frame::new().fill(theme::bg()).inner_margin(16.0)).show(root, |ui| {
            page(ui, "Inventory and costs", &format!("{} · {}", self.project.event, self.project.date), 900.0, |ui| {
                let c = reports::costs(&self.project);
                ui.horizontal_wrapped(|ui| {
                    tile(ui, "Sheets printed", c.sheets.to_string(), theme::text());
                    tile(ui, "Magnets printed", c.slots.to_string(), theme::text());
                    tile(ui, "Waste", format!("{:.1} %", c.waste_pct), if c.waste_pct > 8.0 { theme::RED } else { theme::text() });
                    tile(ui, "Cost of goods", format!("{:.2}", c.cogs), theme::text());
                    tile(ui, "Revenue", format!("{:.2}", c.revenue), theme::text());
                    tile(ui, "Profit", format!("{:.2}", c.profit), if c.profit < 0.0 { theme::RED } else { theme::GREEN });
                });
                ui.add_space(12.0);
                card(ui, 868.0, |ui| {
                    ui.label(RichText::new("Prices and costs").size(16.0).strong());
                    let mut ch = false;
                    egui::Grid::new("cost_grid").num_columns(2).spacing([14.0, 8.0]).show(ui, |ui| {
                        let e = &mut self.project.ev;
                        ui.label("Price per magnet");
                        ch |= ui.add(egui::DragValue::new(&mut e.price).range(0.0..=1000.0).speed(0.1).max_decimals(2)).changed();
                        ui.end_row();
                        ui.label("Paper, per sheet");
                        ch |= ui.add(egui::DragValue::new(&mut e.cost_paper).range(0.0..=1000.0).speed(0.01).max_decimals(3)).changed();
                        ui.end_row();
                        ui.label("Magnet blank, per magnet");
                        ch |= ui.add(egui::DragValue::new(&mut e.cost_blank).range(0.0..=1000.0).speed(0.01).max_decimals(3)).changed();
                        ui.end_row();
                        ui.label("Ink, per sheet (estimate)");
                        ch |= ui.add(egui::DragValue::new(&mut e.cost_ink).range(0.0..=1000.0).speed(0.01).max_decimals(3)).changed();
                        ui.end_row();
                    });
                    if ch {
                        self.changed("Costs");
                    }
                    ui.add_space(6.0);
                    widgets::dim_text(ui, format!("Cost of goods = {} sheets x (paper + ink) + {} magnets x blank. Revenue = {} copies x price. Waste counts spoiled copies against all magnets printed.", c.sheets, c.slots, c.sold));
                    if let Some(l) = self.paper_left() {
                        widgets::dim_text(ui, format!("{l} sheets of paper left"));
                    }
                });
                self.back_button(ui);
            });
        });
    }

    // ------------------------------------------------------------ history

    pub(super) fn history_screen(&mut self, _ctx: &egui::Context, root: &mut egui::Ui) {
        let q = self.event.hist_q.clone();
        let mut rows: Vec<(u64, u64)> = self.project.magnets.iter().filter(|m| (m.printed_n > 0 || m.spoiled > 0) && reports::history_matches(m, &q)).map(|m| (m.printed_at, m.uid)).collect();
        rows.sort_by(|a, b| b.cmp(a));
        let pending_spoiled = self.project.magnets.iter().filter(|m| m.spoil_pending && m.spoiled > 0).count();
        let mut reprint = None;
        let mut spoil: Option<(Vec<u64>, &'static str)> = None;
        let mut unspoil = None;
        let mut again_spoiled = false;
        egui::CentralPanel::default().frame(egui::Frame::new().fill(theme::bg()).inner_margin(16.0)).show(root, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new("Print history").size(24.0).strong());
                ui.add(egui::TextEdit::singleline(&mut self.event.hist_q).desired_width(300.0).hint_text("Search: guest number, file, name, date"));
                widgets::dim_text(ui, format!("{} found", rows.len()));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("Back to the event").clicked() {
                        self.event.screen = Screen::Live;
                    }
                    if ui.add_enabled(pending_spoiled > 0, egui::Button::new(format!("Reprint spoiled ({pending_spoiled})"))).on_hover_text("Prints the spoiled magnets again").clicked() {
                        again_spoiled = true;
                    }
                });
            });
            ui.add_space(8.0);
            let h = 34.0;
            egui::ScrollArea::vertical().auto_shrink([false, false]).show_rows(ui, h, rows.len(), |ui, range| {
                for (_, uid) in &rows[range] {
                    let Some(m) = self.project.get(*uid) else { continue };
                    let (uid, num, name, file, at, qty, spoiled, reason) = (*uid, m.num, if m.caption.is_empty() { m.stem() } else { m.caption.clone() }, m.name.clone(), m.printed_at, m.qty, m.spoiled, m.spoil_reason.clone());
                    let reprints = m.printed_n.saturating_sub(1);
                    let source = m.source.clone();
                    egui::Frame::new().fill(theme::panel()).corner_radius(8.0).inner_margin(egui::Margin::symmetric(10, 4)).show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            ui.set_height(h - 12.0);
                            ui.add_sized([44.0, 20.0], egui::Label::new(RichText::new(if num > 0 { format!("#{num}") } else { "-".into() }).strong().size(16.0)));
                            ui.add_sized([150.0, 20.0], egui::Label::new(super::bidi::visual(&name)).truncate());
                            ui.add_sized([170.0, 20.0], egui::Label::new(RichText::new(file).color(theme::text_dim())).truncate());
                            ui.add_sized([120.0, 20.0], egui::Label::new(RichText::new(if at > 0 { project::stamp(at) } else { "not printed".into() }).color(theme::text_dim())));
                            ui.add_sized([40.0, 20.0], egui::Label::new(format!("×{qty}")));
                            if reprints > 0 {
                                widgets::dim_text(ui, format!("{reprints} reprint{}", if reprints == 1 { "" } else { "s" }));
                            }
                            if !source.is_empty() {
                                widgets::dim_text(ui, source);
                            }
                            if spoiled > 0 {
                                ui.colored_label(theme::RED, format!("Spoiled: {reason}"));
                            }
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if ui.small_button("Reprint").clicked() {
                                    reprint = Some(uid);
                                }
                                if spoiled > 0 {
                                    if ui.small_button("Not spoiled").clicked() {
                                        unspoil = Some(uid);
                                    }
                                } else {
                                    ui.menu_button("Spoiled", |ui| {
                                        for r in reports::SPOIL_REASONS {
                                            if ui.button(r).clicked() {
                                                spoil = Some((vec![uid], r));
                                                ui.close();
                                            }
                                        }
                                        ui.separator();
                                        ui.label("The whole sheet");
                                        for r in reports::SPOIL_REASONS {
                                            if ui.button(format!("Sheet: {r}")).clicked() {
                                                let all: Vec<u64> = self.project.magnets.iter().filter(|x| x.printed_at == at && at > 0).map(|x| x.uid).collect();
                                                spoil = Some((all, r));
                                                ui.close();
                                            }
                                        }
                                    });
                                }
                            });
                        });
                    });
                }
                if rows.is_empty() {
                    widgets::dim_text(ui, "Nothing matches");
                }
            });
        });
        if let Some(u) = reprint {
            self.reprint(vec![u]);
        }
        if let Some((u, r)) = spoil {
            self.mark_spoiled(&u, r);
        }
        if let Some(u) = unspoil {
            if let Some(m) = self.project.get_mut(u) {
                m.spoiled = 0;
                m.spoil_reason.clear();
                m.spoil_pending = false;
            }
            self.event_saved("Not spoiled");
        }
        if again_spoiled {
            self.reprint_spoiled();
        }
    }
}
