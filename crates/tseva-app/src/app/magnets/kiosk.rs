//! The guest screen: a full screen window on another monitor (or a preview of it in the
//! app). It shows the latest printed magnets, the numbers that are ready for pickup, a QR
//! code for guest uploads and, in approval mode, the new photo with Approve and Retake
//! buttons and a copies stepper that the guest can touch.

use eframe::egui::{self, pos2, vec2, Align2, Color32, FontId, Rect, Sense, TextureId};

use super::engine::Prio;
use super::project;
use super::MagnetsUi;

pub enum GuestAct {
    Approve(u64, u32),
    Retake(u64),
    Copies(u64, u32),
}

/// Everything the guest screen shows, owned so it can be drawn in another window.
pub struct Data {
    pub event: String,
    pub photo: Option<(TextureId, (f32, f32))>,
    pub num: u32,
    /// Approval mode: the magnet and its copies.
    pub approve: Option<(u64, u32)>,
    pub pickup: Vec<u32>,
    pub qr: Vec<Vec<bool>>,
}

fn button(ui: &mut egui::Ui, r: Rect, text: &str, fill: Color32, id: &str) -> bool {
    let resp = ui.interact(r, ui.scope_id().with(("kiosk", id)), Sense::click());
    let f = if resp.hovered() { fill.gamma_multiply(0.85) } else { fill };
    ui.painter().rect_filled(r, r.height() * 0.22, f);
    ui.painter().text(r.center(), Align2::CENTER_CENTER, text, FontId::proportional(r.height() * 0.42), Color32::WHITE);
    resp.clicked()
}

/// Draws the guest screen in `area`; returns what the guest touched.
pub fn draw(ui: &mut egui::Ui, area: Rect, d: &Data) -> Vec<GuestAct> {
    let mut acts = Vec::new();
    let u = area.height() / 100.0;
    let cx = area.center().x;
    let p = ui.painter().clone();
    p.text(pos2(cx, area.min.y + 6.0 * u), Align2::CENTER_CENTER, super::bidi::visual(&d.event), FontId::proportional(5.5 * u), Color32::from_gray(210));
    match d.photo {
        Some((tex, (mw, mh))) => {
            let k = ((area.width() - 20.0 * u) / mw).min(58.0 * u / mh).max(0.1);
            let r = Rect::from_center_size(pos2(cx, area.min.y + 12.0 * u + 29.0 * u), vec2(mw * k, mh * k));
            p.image(tex, r, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
        }
        None => {
            p.text(pos2(cx, area.min.y + 40.0 * u), Align2::CENTER_CENTER, "Your magnets will appear here", FontId::proportional(5.0 * u), Color32::from_gray(160));
        }
    }
    let y = area.min.y + 74.0 * u;
    match d.approve {
        Some((uid, n)) if d.photo.is_some() => {
            let h = 11.0 * u;
            let (bw, sw) = (30.0 * u, 11.0 * u);
            let total = 2.0 * bw + 3.0 * sw + 6.0 * u + 4.0 * u;
            let mut x = cx - total / 2.0;
            if button(ui, Rect::from_min_size(pos2(x, y), vec2(bw, h)), "Retake", Color32::from_rgb(215, 58, 50), "retake") {
                acts.push(GuestAct::Retake(uid));
            }
            x += bw + 3.0 * u;
            if button(ui, Rect::from_min_size(pos2(x, y), vec2(sw, h)), "−", Color32::from_gray(70), "minus") {
                acts.push(GuestAct::Copies(uid, n.saturating_sub(1).max(1)));
            }
            x += sw;
            p.text(pos2(x + sw / 2.0, y + h / 2.0), Align2::CENTER_CENTER, format!("{n}"), FontId::proportional(7.0 * u), Color32::WHITE);
            x += sw;
            if button(ui, Rect::from_min_size(pos2(x, y), vec2(sw, h)), "+", Color32::from_gray(70), "plus") {
                acts.push(GuestAct::Copies(uid, (n + 1).min(9)));
            }
            x += sw + 3.0 * u;
            if button(ui, Rect::from_min_size(pos2(x, y), vec2(bw, h)), "Approve", Color32::from_rgb(36, 138, 61), "approve") {
                acts.push(GuestAct::Approve(uid, n));
            }
        }
        _ if d.photo.is_some() && d.num > 0 => {
            p.text(pos2(cx, y + 5.0 * u), Align2::CENTER_CENTER, format!("Your number: {}", d.num), FontId::proportional(8.5 * u), Color32::WHITE);
        }
        _ => {}
    }
    let line = if d.pickup.is_empty() { String::new() } else { format!("Ready for pickup: {}", d.pickup.iter().map(|n| n.to_string()).collect::<Vec<_>>().join(", ")) };
    if !line.is_empty() {
        p.text(pos2(cx, area.min.y + 92.0 * u), Align2::CENTER_CENTER, line, FontId::proportional(4.6 * u), Color32::from_rgb(120, 220, 150));
    }
    if !d.qr.is_empty() {
        let side = 17.0 * u;
        let r = Rect::from_min_size(pos2(area.max.x - side - 3.0 * u, area.max.y - side - 3.0 * u), vec2(side, side));
        super::qr::paint(&p, r, &d.qr);
        p.text(pos2(r.center().x, r.min.y - 1.5 * u), Align2::CENTER_CENTER, "Send your photo", FontId::proportional(2.6 * u), Color32::from_gray(200));
    }
    acts
}

impl MagnetsUi {
    /// The newest photo the guest has not decided on (approval mode).
    pub fn kiosk_current(&self) -> Option<u64> {
        if !self.project.ev.kiosk_approve {
            return None;
        }
        self.project.magnets.iter().rev().find(|m| m.decision == 0 && !m.hidden && m.printed_n == 0 && m.guest_choice == 0).map(|m| m.uid)
    }

    /// What the guest screen shows now.
    pub fn kiosk_data(&mut self) -> Data {
        let mut list: Vec<(u64, u64)> = self.project.magnets.iter().filter(|m| m.printed_n > 0 && !m.hidden).map(|m| (m.printed_at, m.uid)).collect();
        list.sort_by(|a, b| b.cmp(a));
        list.truncate(12);
        let approve = self.kiosk_current().and_then(|u| self.project.get(u).map(|m| (u, m.qty.clamp(1, 9))));
        let idx = if list.is_empty() { 0 } else { (project::unix_secs() / 4) as usize % list.len() };
        let uid = approve.map(|a| a.0).or_else(|| list.get(idx).map(|x| x.1));
        let num = uid.and_then(|u| self.project.get(u)).map_or(0, |m| m.num);
        let size = uid.and_then(|u| self.project.get(u)).map_or(self.project.settings.size(), |m| self.project.settings_of(m).size());
        let photo = uid.and_then(|u| self.preview_min(u, 900, Prio::Grid).map(|t| (t.hs[0].id(), size)));
        let mut pick: Vec<(u64, u32)> = self.project.magnets.iter().filter(|m| m.printed_n > 0 && !m.collected && m.num > 0).map(|m| (m.printed_at, m.num)).collect();
        pick.sort_by(|a, b| b.cmp(a));
        let mut pickup: Vec<u32> = pick.into_iter().take(14).map(|x| x.1).collect();
        pickup.sort();
        pickup.dedup();
        Data { event: self.project.event.clone(), photo, num, approve, pickup, qr: self.event.qr.clone() }
    }

    /// What the guest touched becomes the magnet's state; the operator sees it and can override.
    pub fn apply_guest(&mut self, acts: Vec<GuestAct>) {
        for a in acts {
            match a {
                GuestAct::Copies(u, n) => {
                    if let Some(m) = self.project.get_mut(u) {
                        m.qty = n.clamp(1, 9);
                        m.qty_manual = true;
                    }
                }
                GuestAct::Approve(u, n) => {
                    let cur = self.cur;
                    if let Some(m) = self.project.get_mut(u) {
                        m.qty = n.clamp(1, 9);
                        m.qty_manual = true;
                        if m.decision == 1 {
                            m.decision = 0;
                        }
                    }
                    self.approve(u);
                    if let Some(m) = self.project.get_mut(u) {
                        m.guest_choice = 1;
                    }
                    self.cur = cur;
                }
                GuestAct::Retake(u) => {
                    if let Some(m) = self.project.get_mut(u) {
                        m.decision = 2;
                        m.guest_choice = 2;
                    }
                }
            }
            self.event_saved("Guest choice");
        }
    }

    /// The guest screen: a borderless full screen window on another monitor.
    pub fn guest_screen(&mut self, ctx: &egui::Context) {
        if !(self.project.ev.on && self.project.ev.second) {
            return;
        }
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
        let data = self.kiosk_data();
        let mut close = false;
        let mut acts = Vec::new();
        ctx.show_viewport_immediate(egui::ViewportId::from_hash_of("tseva_guests"), b, |ui, _class| {
            egui::CentralPanel::default().frame(egui::Frame::new().fill(Color32::BLACK)).show(ui, |ui| {
                let area = ui.max_rect();
                acts = draw(ui, area, &data);
            });
            if ui.ctx().input(|i| i.viewport().close_requested() || i.key_pressed(egui::Key::Escape)) {
                close = true;
            }
            ui.ctx().request_repaint_after(std::time::Duration::from_secs(1));
        });
        self.apply_guest(acts);
        if close {
            self.project.ev.second = false;
            self.event_saved("Guest screen");
        }
    }
}
