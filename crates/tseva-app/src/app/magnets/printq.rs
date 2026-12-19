//! Printing in the background with several printers: one worker thread per printer, a
//! router that picks a printer (by size, round robin or least queued) and a failover that
//! sends a failed sheet to the next printer with the same paper. The UI thread only
//! submits work and reads results.

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;

use image::RgbImage;
use tseva_print as tp;

use super::project::PrinterRole;

pub const POLICY_SINGLE: u8 = 0;
pub const POLICY_SIZE: u8 = 1;
pub const POLICY_ROUND: u8 = 2;
pub const POLICY_LEAST: u8 = 3;
pub const POLICIES: [(u8, &str); 4] = [(POLICY_SINGLE, "One printer"), (POLICY_SIZE, "By magnet size"), (POLICY_ROUND, "Take turns"), (POLICY_LEAST, "Least busy")];

impl PrinterRole {
    /// The role is for this magnet size (either way round, 1.5 mm off is fine).
    pub fn fits(&self, size: (f32, f32)) -> bool {
        let near = |a: f32, b: f32| (a - b).abs() < 1.5;
        self.w > 0.0 && ((near(self.w, size.0) && near(self.h, size.1)) || (near(self.w, size.1) && near(self.h, size.0)))
    }
}

/// Which printer (index into `roles`) prints a sheet of magnets of `size`.
/// `queued` is the number of waiting jobs per printer; `rr` remembers whose turn it is.
pub fn route(roles: &[PrinterRole], policy: u8, size: (f32, f32), queued: &[usize], rr: &mut usize, exclude: &[usize]) -> Option<usize> {
    let ok: Vec<usize> = (0..roles.len()).filter(|i| !exclude.contains(i)).collect();
    if ok.is_empty() {
        return None;
    }
    match policy {
        POLICY_SIZE => ok.iter().copied().find(|&i| roles[i].fits(size)).or_else(|| ok.iter().copied().find(|&i| roles[i].w <= 0.0)).or_else(|| ok.first().copied()),
        POLICY_ROUND => {
            for k in 0..roles.len() {
                let i = (*rr + k) % roles.len();
                if ok.contains(&i) {
                    *rr = i + 1;
                    return Some(i);
                }
            }
            None
        }
        POLICY_LEAST => ok.into_iter().min_by_key(|&i| queued.get(i).copied().unwrap_or(0)),
        _ => ok.first().copied(),
    }
}

/// Where a failed sheet goes next: another printer with the same paper that has not tried it.
pub fn failover(roles: &[PrinterRole], failed: usize, tried: &[usize], queued: &[usize]) -> Option<usize> {
    let paper = &roles.get(failed)?.paper;
    (0..roles.len()).filter(|i| !tried.contains(i) && *i != failed && roles[*i].paper == *paper).min_by_key(|&i| queued.get(i).copied().unwrap_or(0))
}

/// The artwork of a job: the magnets, plus house cards (logo, QR) that are not magnets.
pub struct HouseArt {
    pub inner: super::layout_ui::MagnetArt,
    pub cards: HashMap<u64, RgbImage>,
}

impl tp::ArtSource for HouseArt {
    fn art(&self, item: u64, w_px: u32, h_px: u32) -> Option<RgbImage> {
        match self.cards.get(&item) {
            Some(c) if c.dimensions() == (w_px, h_px) => Some(c.clone()),
            Some(c) => Some(image::imageops::resize(c, w_px, h_px, image::imageops::FilterType::Lanczos3)),
            None => self.inner.art(item, w_px, h_px),
        }
    }
}

/// Item ids from here up are house cards, not magnets.
pub const HOUSE_ID: u64 = 1 << 60;

/// A card for empty slots: a logo (cover fit) or a QR code on white, at `px` pixels.
pub fn house_card(kind: u8, logo: &str, text: &str, px: (u32, u32)) -> Option<RgbImage> {
    let (w, h) = px;
    if kind == 0 {
        let src = image::open(logo).ok()?.to_rgb8();
        let k = (w as f32 / src.width() as f32).max(h as f32 / src.height() as f32);
        let (sw, sh) = (((src.width() as f32 * k).round() as u32).max(w), ((src.height() as f32 * k).round() as u32).max(h));
        let big = image::imageops::resize(&src, sw, sh, image::imageops::FilterType::Lanczos3);
        Some(image::imageops::crop_imm(&big, (sw - w) / 2, (sh - h) / 2, w, h).to_image())
    } else {
        let qr = super::qr::image(text, (w.min(h) as f32 * 0.8) as u32)?;
        let mut card = RgbImage::from_pixel(w, h, image::Rgb([255, 255, 255]));
        image::imageops::replace(&mut card, &qr, ((w - qr.width().min(w)) / 2) as i64, ((h - qr.height().min(h)) / 2) as i64);
        Some(card)
    }
}

pub struct Work {
    pub id: u64,
    pub printer: String,
    pub layout: tp::Layout,
    pub opts: tp::LayoutOptions,
    pub art: Arc<dyn tp::ArtSource + Send + Sync>,
    pub copies: u32,
    pub cal: tp::Calibration,
    pub dpi: f32,
    pub doc: String,
}

pub struct Done {
    pub id: u64,
    pub printer: String,
    pub res: Result<(), String>,
}

struct Worker {
    tx: Sender<Work>,
    pending: Arc<AtomicUsize>,
    done: Arc<AtomicUsize>,
    total: Arc<AtomicUsize>,
}

/// The printer workers and their results.
pub struct Hub {
    workers: HashMap<String, Worker>,
    tx: Sender<Done>,
    rx: Receiver<Done>,
    ctx: eframe::egui::Context,
    pub rr: usize,
}

impl Hub {
    pub fn new(ctx: eframe::egui::Context) -> Self {
        let (tx, rx) = channel();
        Self { workers: HashMap::new(), tx, rx, ctx, rr: 0 }
    }

    pub fn queued(&self, printer: &str) -> usize {
        self.workers.get(printer).map_or(0, |w| w.pending.load(Ordering::Relaxed))
    }

    /// (printer, jobs waiting or running, sheets done, sheets in the current job).
    pub fn status(&self) -> Vec<(String, usize, usize, usize)> {
        let mut v: Vec<_> = self.workers.iter().filter(|(_, w)| w.pending.load(Ordering::Relaxed) > 0).map(|(n, w)| (n.clone(), w.pending.load(Ordering::Relaxed), w.done.load(Ordering::Relaxed), w.total.load(Ordering::Relaxed))).collect();
        v.sort();
        v
    }

    pub fn busy(&self) -> bool {
        self.workers.values().any(|w| w.pending.load(Ordering::Relaxed) > 0)
    }

    pub fn submit(&mut self, w: Work) {
        let name = w.printer.clone();
        if !self.workers.contains_key(&name) {
            let (tx, rx) = channel::<Work>();
            let (pending, done, total) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(1)));
            let (p2, d2, t2, res, ctx) = (pending.clone(), done.clone(), total.clone(), self.tx.clone(), self.ctx.clone());
            let ok = std::thread::Builder::new().name(format!("tseva-print-{name}")).spawn(move || {
                while let Ok(w) = rx.recv() {
                    d2.store(0, Ordering::Relaxed);
                    let job = tp::PrintJob { printer: w.printer.clone(), copies: w.copies.max(1), sheets: Vec::new(), calibration: w.cal, dpi: w.dpi, document_name: w.doc.clone(), duplex: false };
                    let (d3, t3, c3) = (d2.clone(), t2.clone(), ctx.clone());
                    let progress = move |d: usize, t: usize| {
                        d3.store(d, Ordering::Relaxed);
                        t3.store(t.max(1), Ordering::Relaxed);
                        c3.request_repaint();
                    };
                    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| tp::print(&w.layout, &w.opts, &*w.art, &job, &progress))).unwrap_or_else(|_| Err("The printing engine stopped unexpectedly".into()));
                    p2.fetch_sub(1, Ordering::Relaxed);
                    let _ = res.send(Done { id: w.id, printer: w.printer, res: r });
                    ctx.request_repaint();
                }
            });
            if ok.is_err() {
                let _ = self.tx.send(Done { id: w.id, printer: name, res: Err("Could not start the printer thread".into()) });
                return;
            }
            self.workers.insert(name.clone(), Worker { tx, pending, done, total });
        }
        if let Some(wk) = self.workers.get(&name) {
            wk.pending.fetch_add(1, Ordering::Relaxed);
            let id = w.id;
            if wk.tx.send(w).is_err() {
                wk.pending.fetch_sub(1, Ordering::Relaxed);
                let _ = self.tx.send(Done { id, printer: name, res: Err("The printer thread stopped".into()) });
            }
        }
    }

    pub fn poll(&self) -> Vec<Done> {
        self.rx.try_iter().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn role(name: &str, w: f32, h: f32, paper: &str) -> PrinterRole {
        PrinterRole { name: name.into(), w, h, paper: paper.into() }
    }

    #[test]
    fn size_routing_picks_the_printer_for_the_size() {
        let roles = [role("A", 74.0, 105.0, "A4"), role("B", 50.0, 50.0, "A4"), role("C", 0.0, 0.0, "A4")];
        let mut rr = 0;
        assert_eq!(route(&roles, POLICY_SIZE, (74.0, 105.0), &[0; 3], &mut rr, &[]), Some(0));
        assert_eq!(route(&roles, POLICY_SIZE, (105.0, 74.0), &[0; 3], &mut rr, &[]), Some(0));
        assert_eq!(route(&roles, POLICY_SIZE, (50.0, 50.0), &[0; 3], &mut rr, &[]), Some(1));
        // No role for this size: the catch-all printer.
        assert_eq!(route(&roles, POLICY_SIZE, (80.0, 80.0), &[0; 3], &mut rr, &[]), Some(2));
        assert_eq!(route(&roles, POLICY_SIZE, (74.0, 105.0), &[0; 3], &mut rr, &[0]), Some(2));
    }

    #[test]
    fn turns_and_least_busy() {
        let roles = [role("A", 0.0, 0.0, "A4"), role("B", 0.0, 0.0, "A4")];
        let mut rr = 0;
        let picks: Vec<_> = (0..4).map(|_| route(&roles, POLICY_ROUND, (74.0, 105.0), &[0, 0], &mut rr, &[]).unwrap()).collect();
        assert_eq!(picks, vec![0, 1, 0, 1]);
        assert_eq!(route(&roles, POLICY_LEAST, (74.0, 105.0), &[3, 1], &mut rr, &[]), Some(1));
        assert_eq!(route(&roles, POLICY_LEAST, (74.0, 105.0), &[3, 1], &mut rr, &[1]), Some(0));
        assert_eq!(route(&roles, POLICY_SINGLE, (1.0, 1.0), &[0, 0], &mut rr, &[0, 1]), None);
    }

    #[test]
    fn failover_needs_the_same_paper() {
        let roles = [role("A", 0.0, 0.0, "A4"), role("B", 0.0, 0.0, "10x15"), role("C", 0.0, 0.0, "A4")];
        assert_eq!(failover(&roles, 0, &[0], &[0, 0, 0]), Some(2));
        assert_eq!(failover(&roles, 0, &[0, 2], &[0, 0, 0]), None);
    }
}
