//! Event mode: live at an event. A hot folder is watched; every new photo that finishes
//! writing becomes a magnet with the event's frame, look and a face-centred crop, gets a guest
//! number, and waits for one key press (Space) to join the print queue. Full sheets print by
//! themselves in the background; everything is saved on every change so a crash loses nothing.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

use eframe::egui::{self, pos2, vec2, Align2, Color32, FontId, Rect, RichText, Sense};
use tseva_print as tp;

use super::engine::Prio;
use super::ingest::{self, Arrival, Ingest};
use super::operator::{self, Act};
use super::orders::{self, Group, SheetPlan};
use super::printq::{self, Hub, HouseArt, HOUSE_ID};
use super::project::{self, Cutter, EventSetup, PrintLog, PrinterRole, Status};
use super::upload::UploadServer;
use super::{is_photo, MagnetsUi};
use crate::theme;
use crate::widgets;

#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub enum Screen {
    #[default]
    Setup,
    Live,
    Report,
    Sources,
    Kiosk,
    Costs,
    History,
}

/// A print job on its way: kept until it has printed, so it can be retried or sent to
/// another printer.
pub struct EJob {
    /// Magnets that count as printed when it is done.
    mark: Vec<u64>,
    /// Spoiled magnets this job prints again.
    spoil: Vec<u64>,
    reprint: bool,
    layout: tp::Layout,
    opts: tp::LayoutOptions,
    art: Arc<HouseArt>,
    size: (f32, f32),
    sheets: u32,
    slots: u32,
    magnets: u32,
    copies: u32,
    dpi: f32,
    printer: usize,
    tried: Vec<usize>,
    attempts: u32,
}

/// The "fill the empty slots" question before a partial sheet is printed.
pub struct FillDlg {
    pub empty: u32,
    pub choice: u8,
}

/// What the operator is asked a PIN for.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum PinAsk {
    Unlock,
}

pub struct EventState {
    pub active: bool,
    pub folder: String,
    known: HashSet<PathBuf>,
    /// File -> (size at the last look, stable looks in a row).
    watching: HashMap<PathBuf, (u64, u32)>,
    last_poll: Option<Instant>,
    pub demo: bool,
    pub screen: Screen,
    /// An event was running when the app closed: offer to resume it.
    pub resume: bool,
    pub last_added: Vec<u64>,
    /// The printer reported a problem; the queue waits for Retry.
    pub paused: Option<String>,
    /// Print jobs that have not finished, by id.
    jobs: HashMap<u64, EJob>,
    next_job: u64,
    /// The job that failed everywhere and waits for Retry.
    failed: Option<u64>,
    /// Magnets that are in a job that has not finished (not in the queue any more).
    pub busy: HashSet<u64>,
    hub: Option<Hub>,
    /// Told to the operator: a sheet went to another printer.
    pub notice: Option<String>,
    pub ingest: Option<Ingest>,
    pub upload: Option<UploadServer>,
    pub upload_msg: String,
    pub qr: Vec<Vec<bool>>,
    /// Sources screen shows made-up data (screenshots).
    pub demo_sources: bool,
    /// Operator lock.
    pub locked: bool,
    pub pin_ask: Option<PinAsk>,
    pub pin_buf: String,
    pub pin_new: String,
    pub pin_msg: String,
    pub prev_light: Option<bool>,
    pub preview_rect: Option<Rect>,
    pub key_wait: Option<Act>,
    pub key_msg: String,
    pub hist_q: String,
    pub new_watch: String,
    cull_tx: Option<Sender<(u64, PathBuf)>>,
    cull_rx: Option<Receiver<(u64, Option<tseva_cull::Analysis>)>>,
    cull: HashMap<u64, tseva_cull::Analysis>,
    pub fill: Option<FillDlg>,
    warm_rx: Option<Receiver<Result<(), String>>>,
    /// The user's Edit presets: (name, settings text).
    pub presets: Vec<(String, String)>,
    pub jump: String,
    pub reload: u32,
    pub cutter_name: String,
    pub prefilled: bool,
    pub report_msg: String,
    pub gallery: Option<super::event_extra::Gallery>,
}

impl Default for EventState {
    fn default() -> Self {
        Self {
            active: false,
            folder: String::new(),
            known: HashSet::new(),
            watching: HashMap::new(),
            last_poll: None,
            demo: false,
            screen: Screen::Setup,
            resume: false,
            last_added: Vec::new(),
            paused: None,
            jobs: HashMap::new(),
            next_job: 1,
            failed: None,
            busy: HashSet::new(),
            hub: None,
            notice: None,
            ingest: None,
            upload: None,
            upload_msg: String::new(),
            qr: Vec::new(),
            demo_sources: false,
            locked: false,
            pin_ask: None,
            pin_buf: String::new(),
            pin_new: String::new(),
            pin_msg: String::new(),
            prev_light: None,
            preview_rect: None,
            key_wait: None,
            key_msg: String::new(),
            hist_q: String::new(),
            new_watch: String::new(),
            cull_tx: None,
            cull_rx: None,
            cull: HashMap::new(),
            fill: None,
            warm_rx: None,
            presets: Vec::new(),
            jump: String::new(),
            reload: 50,
            cutter_name: String::new(),
            prefilled: false,
            report_msg: String::new(),
            gallery: None,
        }
    }
}

impl EventState {
    pub fn sync_from(&mut self, p: &project::Project) {
        self.folder = p.ev.folder.clone();
        if self.folder.is_empty() {
            self.folder = p.hot_folder.clone();
        }
        self.active = false;
        self.last_added.clear();
        self.resume = p.ev.on;
        self.screen = if p.ev.on { Screen::Live } else { Screen::Setup };
        self.paused = None;
        self.cull.clear();
    }
}

fn list_photos(dir: &str) -> Vec<(PathBuf, u64, u64)> {
    let Ok(rd) = std::fs::read_dir(dir) else { return Vec::new() };
    rd.filter_map(|e| e.ok())
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        .filter(|e| is_photo(&e.path()))
        .map(|e| {
            let md = e.metadata().ok();
            let size = md.as_ref().map_or(0, |m| m.len());
            let ms = md.and_then(|m| m.modified().ok()).and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_millis() as u64);
            (e.path(), size, ms)
        })
        .collect()
}

/// How good a photo looks for a guest: sharp, eyes open, smiling.
fn quality(a: &tseva_cull::Analysis) -> f32 {
    let faces = a.faces.max(1) as f32;
    let sharp = a.detail / (a.detail + 30.0);
    let smile = a.smiling as f32 / faces;
    let closed = a.eyes_closed as f32 / faces;
    (sharp + 0.5 * smile - 0.8 * closed + 0.1 * a.faces.min(3) as f32).max(0.01)
}

impl MagnetsUi {
    // ------------------------------------------------------------ the queue

    /// Magnets that are approved and not printed yet, in order. One size per sheet: magnets
    /// with their own size are left out.
    pub fn pending(&self) -> Vec<u64> {
        let size = self.project.settings.size();
        self.project.magnets.iter().filter(|m| m.decision == 1 && m.printed_n == 0 && m.qty > 0 && !m.hidden && !self.event.busy.contains(&m.uid) && self.project.settings_of(m).size() == size).map(|m| m.uid).collect()
    }

    pub fn pending_copies(&self) -> u32 {
        self.pending().iter().filter_map(|u| self.project.get(*u)).map(|m| m.qty).sum()
    }

    pub fn sheet_capacity(&self) -> u32 {
        let o = self.opts();
        let (w, h) = self.project.settings.size();
        tseva_print::fit_count(tseva_print::SizeMm { w, h }, &o).0
    }

    /// Sheets of paper still loaded (None = not counting).
    pub fn paper_left(&self) -> Option<i64> {
        let e = &self.project.ev;
        (e.paper_loaded > 0).then(|| e.paper_loaded as i64 - e.paper_used as i64)
    }

    pub fn sheets_used(&self) -> u32 {
        self.project.ev.log.iter().filter(|l| !l.reprint).map(|l| l.sheets).sum()
    }

    fn nav(&self) -> Vec<u64> {
        self.project.magnets.iter().filter(|m| !m.hidden).map(|m| m.uid).collect()
    }

    pub fn event_saved(&mut self, label: &str) {
        self.changed(label);
        self.save_now();
    }

    // ------------------------------------------------------------ start, stop, resume

    pub fn start_event(&mut self, resume: bool) {
        if self.event.folder.is_empty() {
            return;
        }
        self.project.hot_folder = self.event.folder.clone();
        self.project.ev.folder = self.event.folder.clone();
        // Photos already in the folder are not new, unless this is a resumed event and they
        // have no magnet yet (they arrived while the app was closed).
        let have: HashSet<PathBuf> = self.project.magnets.iter().map(|m| PathBuf::from(&m.path)).collect();
        self.event.known = if resume { have } else { self.watch_dirs().iter().flat_map(|d| list_photos(d)).map(|p| p.0).collect() };
        let dir = self.incoming_dir();
        if !resume {
            let _ = std::fs::remove_file(dir.join("seen.txt"));
        }
        self.event.ingest = Some(Ingest::start(dir, self.ctx.clone()));
        self.event.busy.clear();
        self.event.watching.clear();
        self.event.active = true;
        self.event.resume = false;
        self.event.last_poll = None;
        self.event.screen = Screen::Live;
        if !resume {
            self.project.ev.on = true;
            self.project.ev.started = project::unix_secs();
            self.project.ev.log.clear();
            self.project.ev.paper_used = 0;
            self.project.ev.reprints = 0;
            let setup = EventSetup {
                event: self.project.event.clone(),
                frame: self.project.default_frame,
                settings: self.project.settings.clone(),
                cfg: project::EventCfg { on: false, log: Vec::new(), started: 0, paper_used: 0, reprints: 0, made: 0, next_num: 1, ..self.project.ev.clone() },
                printer: self.prefs.printer.clone(),
                auto_print: self.project.auto_print,
            };
            self.prefs.last_event = Some(setup);
        }
        self.ensure_cull();
        self.status = "Watching the hot folder".into();
        self.event_saved("Start event");
    }

    pub fn end_event(&mut self) {
        self.event.active = false;
        // The guest upload server and the card watcher stop with the event.
        self.event.upload = None;
        self.event.ingest = None;
        self.event.qr.clear();
        self.project.ev.on = false;
        self.event.screen = Screen::Report;
        self.event_saved("End event");
    }

    /// The setup card starts with what the last event used.
    fn prefill_from_last(&mut self) {
        if self.event.prefilled {
            return;
        }
        self.event.prefilled = true;
        if self.project.ev.on || !self.project.ev.folder.is_empty() || !self.project.magnets.is_empty() {
            return;
        }
        let Some(s) = self.prefs.last_event.clone() else { return };
        self.project.event = s.event;
        self.project.default_frame = s.frame;
        self.project.settings = s.settings;
        self.project.ev = project::EventCfg { next_num: 1, ..s.cfg };
        self.project.auto_print = s.auto_print;
        if !s.printer.is_empty() {
            self.prefs.printer = s.printer;
        }
        self.event.folder = self.project.ev.folder.clone();
    }

    fn ensure_cull(&mut self) {
        if self.event.cull_tx.is_some() {
            return;
        }
        let (tx, rx) = channel::<(u64, PathBuf)>();
        let (otx, orx) = channel();
        let models = self.models.clone();
        let ctx = self.ctx.clone();
        std::thread::spawn(move || {
            while let Ok((uid, path)) = rx.recv() {
                let m = models.get().and_then(|o| o.clone());
                let a = tseva_cull::analyze_file(&path, m.as_deref()).ok();
                let _ = otx.send((uid, a));
                ctx.request_repaint();
            }
        });
        self.event.cull_tx = Some(tx);
        self.event.cull_rx = Some(orx);
    }

    // ------------------------------------------------------------ arrivals and bursts

    /// The folders that are watched: the hot folder and the extra ones.
    pub fn watch_dirs(&self) -> Vec<String> {
        let mut v = vec![self.event.folder.clone()];
        v.extend(self.project.ev.watch.iter().cloned());
        v.retain(|d| !d.trim().is_empty());
        v
    }

    /// Where copies from cards and guest uploads of this event are kept.
    pub fn incoming_dir(&self) -> PathBuf {
        let name = if self.project.event.trim().is_empty() { self.project.name.clone() } else { self.project.event.clone() };
        project::dir(&self.data).join("incoming").join(super::layout_ui::sanitize(&name))
    }

    pub fn poll_event(&mut self, ctx: &egui::Context) {
        self.poll_cull();
        self.poll_warm();
        self.poll_print();
        self.booth_theme(ctx);
        self.guest_screen(ctx);
        self.poll_arrivals();
        if self.project.ev.on && self.event.paused.is_none() {
            self.auto_print_if_full();
        }
        if !self.event.active || self.event.last_poll.is_some_and(|t| t.elapsed() < Duration::from_millis(500)) {
            return;
        }
        self.event.last_poll = Some(Instant::now());
        let mut ready = Vec::new();
        let mut now = HashMap::new();
        for dir in self.watch_dirs() {
            for (p, size, ms) in list_photos(&dir) {
                if self.event.known.contains(&p) {
                    continue;
                }
                // Still being written until the size stays the same for two looks.
                let stable = match self.event.watching.get(&p) {
                    Some((s, n)) if *s == size && size > 0 => n + 1,
                    _ => 0,
                };
                if stable >= 1 {
                    ready.push((ms, p));
                } else {
                    now.insert(p, (size, stable));
                }
            }
        }
        for (_, p) in &ready {
            self.event.known.insert(p.clone());
        }
        self.event.watching = now;
        ready.sort();
        // The hashing (duplicate check) happens on a worker; the photos come back in poll_arrivals.
        if let Some(ing) = &self.event.ingest {
            for (ms, p) in ready {
                ing.submit(Arrival { path: p, ms, source: ingest::SRC_HOT, guest: String::new() });
            }
        }
    }

    /// New photos from every source that passed the duplicate check become magnets.
    fn poll_arrivals(&mut self) {
        let Some(ing) = &mut self.event.ingest else { return };
        let arrived = ing.poll();
        if arrived.is_empty() {
            return;
        }
        let mut kept = Vec::new();
        let look = self.project.ev.look_text.clone();
        for a in arrived {
            let uids = self.add_photos(vec![(a.path.clone(), 0, look.clone())]);
            for u in uids {
                let n = self.project.ev.next_num.max(1);
                self.project.ev.next_num = n + 1;
                self.project.ev.made += 1;
                if let Some(m) = self.project.get_mut(u) {
                    m.status = Status::Ready;
                    m.num = n;
                    m.shot_ms = if a.ms > 0 { a.ms } else { project::unix_ms() };
                    m.source = match a.source {
                        ingest::SRC_GUEST => "Guest upload".into(),
                        ingest::SRC_CARD => "Card".into(),
                        _ => String::new(),
                    };
                    if !a.guest.is_empty() {
                        m.caption = a.guest.clone();
                    }
                }
                if !self.project.ev.low_power {
                    if let Some(tx) = &self.event.cull_tx {
                        let _ = tx.send((u, a.path.clone()));
                    }
                }
                kept.push(u);
                self.event.last_added.push(u);
            }
        }
        if self.event.last_added.len() > 12 {
            let n = self.event.last_added.len() - 12;
            self.event.last_added.drain(..n);
        }
        if let Some(&newest) = kept.last() {
            let keep = self.cur.and_then(|c| self.project.get(c)).is_some_and(|m| m.decision == 0 && !m.hidden);
            if !keep {
                self.cur = Some(newest);
            }
            self.status = format!("Added {} new magnet{}", kept.len(), if kept.len() == 1 { "" } else { "s" });
            self.event_saved("New photos");
        }
    }

    /// Dark booth mode: the dark theme while the live screen is up, the old theme after.
    fn booth_theme(&mut self, ctx: &egui::Context) {
        let want = self.project.ev.on && self.project.ev.booth && self.tab == super::Tab::Event && self.event.screen == Screen::Live;
        if want && self.event.prev_light.is_none() {
            self.event.prev_light = Some(crate::theme::is_light());
            crate::theme::set_light(ctx, false);
        } else if !want {
            if let Some(l) = self.event.prev_light.take() {
                crate::theme::set_light(ctx, l);
            }
        }
    }

    /// The photo is landscape after the crop's turn (picks the frame's landscape variant).
    pub fn refresh_land(&mut self, uid: u64) {
        let Some(m) = self.project.get(uid) else { return };
        let Some(a) = self.analysis_of(m) else { return };
        let (w, h) = super::render::turned_dims(a.full.0, a.full.1, &m.crop);
        let land = w > h;
        if land != m.land {
            if let Some(m) = self.project.get_mut(uid) {
                m.land = land;
            }
            self.touch(uid);
        }
    }

    /// Switches on the sharper enlargement when the photo has too few pixels for the size.
    pub fn ensure_upscale(&mut self, uid: u64) {
        if !self.project.ev.auto_upscale {
            return;
        }
        let Some(m) = self.project.get(uid) else { return };
        if m.upscale {
            return;
        }
        let Some(a) = self.analysis_of(m) else { return };
        if super::qc::effective_dpi(a, &m.crop, self.area_of(m)) < super::qc::DPI_WARN {
            if let Some(m) = self.project.get_mut(uid) {
                m.upscale = true;
            }
            self.touch(uid);
        }
    }

    fn poll_cull(&mut self) {
        let mut got = Vec::new();
        if let Some(rx) = &self.event.cull_rx {
            while let Ok(x) = rx.try_recv() {
                got.push(x);
            }
        }
        for (uid, a) in got {
            let Some(a) = a else { continue };
            self.event.cull.insert(uid, a);
            let (face_copies, face_max) = (self.project.ev.face_copies, self.project.ev.face_max.max(1));
            if let Some(m) = self.project.get_mut(uid) {
                m.score = quality(&a);
                if face_copies && !m.qty_manual && m.decision == 0 && m.printed_n == 0 {
                    m.qty = (a.faces as u32).clamp(1, face_max);
                }
            }
            self.burst_update(uid);
        }
    }

    /// Photos shot within 2 s of each other that look alike form a burst: the best one (open
    /// eyes, smiles, sharp) stays in front, the rest are hidden but still reachable.
    fn burst_update(&mut self, uid: u64) {
        let Some(a) = self.event.cull.get(&uid).copied() else { return };
        let Some(shot) = self.project.get(uid).map(|m| m.shot_ms) else { return };
        let mut peer = None;
        for m in &self.project.magnets {
            if m.uid == uid || m.shot_ms.abs_diff(shot) > 2000 {
                continue;
            }
            if let Some(b) = self.event.cull.get(&m.uid) {
                if tseva_cull::hash_distance(a.dhash, b.dhash) <= 14 && a.faces == b.faces {
                    peer = Some(m.uid);
                    break;
                }
            }
        }
        let Some(pu) = peer else { return };
        let id = self.project.get(pu).map(|m| m.burst).filter(|b| *b != 0).unwrap_or(pu as u32);
        for u in [uid, pu] {
            if let Some(m) = self.project.get_mut(u) {
                m.burst = id;
            }
        }
        let members: Vec<u64> = self.project.magnets.iter().filter(|m| m.burst == id && m.decision == 0 && m.printed_n == 0).map(|m| m.uid).collect();
        let with: Vec<(u64, tseva_cull::Analysis)> = members.iter().filter_map(|u| self.event.cull.get(u).map(|a| (*u, *a))).collect();
        if with.len() < 2 {
            return;
        }
        let verdicts = tseva_cull::rank(&with.iter().map(|x| x.1).collect::<Vec<_>>());
        let best = verdicts.iter().position(|v| v.best).unwrap_or(0);
        let best_uid = with[best].0;
        for (i, (u, _)) in with.iter().enumerate() {
            if let Some(m) = self.project.get_mut(*u) {
                m.hidden = i != best;
            }
        }
        if self.cur.is_some_and(|c| self.project.get(c).is_some_and(|m| m.hidden)) {
            self.cur = Some(best_uid);
        }
        self.event_saved("Burst");
    }

    /// Makes `uid` the picture shown for its burst.
    fn pick_from_burst(&mut self, uid: u64) {
        let Some(id) = self.project.get(uid).map(|m| m.burst) else { return };
        for m in self.project.magnets.iter_mut().filter(|m| m.burst == id && m.decision == 0 && m.printed_n == 0) {
            m.hidden = m.uid != uid;
        }
        if let Some(m) = self.project.get_mut(uid) {
            m.hidden = false;
        }
        self.cur = Some(uid);
        self.event_saved("Pick from burst");
    }

    // ------------------------------------------------------------ one-hand decisions

    fn next_undecided(&self, from: u64) -> Option<u64> {
        self.project.magnets.iter().rev().find(|m| m.decision == 0 && !m.hidden && m.uid != from && m.printed_n == 0).map(|m| m.uid)
    }

    pub(super) fn approve(&mut self, uid: u64) {
        let Some(m) = self.project.get_mut(uid) else { return };
        m.guest_choice = 0;
        if m.printed_n > 0 {
            self.status = "Already printed. Use Reprint to print it again".into();
            return;
        }
        if m.decision == 1 {
            m.decision = 0;
            self.event_saved("Remove from queue");
            return;
        }
        m.decision = 1;
        if m.qty == 0 {
            m.qty = 1;
        }
        self.event_saved("Add to queue");
        if let Some(n) = self.next_undecided(uid) {
            self.cur = Some(n);
        }
        self.auto_print_if_full();
    }

    pub(super) fn skip(&mut self, uid: u64) {
        let Some(m) = self.project.get_mut(uid) else { return };
        m.guest_choice = 0;
        if m.printed_n > 0 {
            return;
        }
        m.decision = if m.decision == 2 { 0 } else { 2 };
        let skipped = m.decision == 2;
        self.event_saved("Skip");
        if skipped {
            if let Some(n) = self.next_undecided(uid) {
                self.cur = Some(n);
            }
        }
    }

    fn set_copies(&mut self, uid: u64, n: u32) {
        let Some(m) = self.project.get_mut(uid) else { return };
        if m.printed_n > 0 {
            return;
        }
        m.qty = n.clamp(1, 99);
        m.qty_manual = true;
        m.decision = 1;
        self.event_saved("Copies");
        self.auto_print_if_full();
    }

    fn step(&mut self, dir: i32) {
        let nav = self.nav();
        if nav.is_empty() {
            return;
        }
        let i = self.cur.and_then(|c| nav.iter().position(|u| *u == c)).unwrap_or(nav.len() - 1) as i32;
        let j = (i + dir).clamp(0, nav.len() as i32 - 1) as usize;
        self.cur = Some(nav[j]);
    }

    fn jump_to_number(&mut self) {
        let Ok(n) = self.event.jump.trim().trim_start_matches('#').parse::<u32>() else { return };
        if let Some(uid) = self.project.magnets.iter().find(|m| m.num == n).map(|m| m.uid) {
            if let Some(m) = self.project.get_mut(uid) {
                m.hidden = false;
            }
            self.cur = Some(uid);
            self.event.jump.clear();
            self.status = format!("Guest {n}");
        } else {
            self.status = format!("No magnet with number {n}");
        }
    }

    // ------------------------------------------------------------ printing

    /// The order a magnet belongs to: a client order id, else its guest number.
    pub fn order_key(m: &project::Magnet) -> String {
        if !m.order.trim().is_empty() {
            m.order.trim().to_string()
        } else if m.num > 0 {
            format!("#{}", m.num)
        } else {
            format!("m{}", m.uid)
        }
    }

    /// Printers of this event with their roles. Without a list: the chosen printer.
    pub fn roles(&self) -> Vec<PrinterRole> {
        let r: Vec<PrinterRole> = self.project.ev.printers.iter().filter(|r| !r.name.is_empty()).cloned().collect();
        if r.is_empty() {
            vec![PrinterRole { name: self.prefs.printer.clone(), w: 0.0, h: 0.0, paper: self.project.layout.paper.clone() }]
        } else {
            r
        }
    }

    /// The copies of these magnets spread over sheets (orders together when that is on).
    pub fn plan_for(&self, uids: &[u64], over: &HashMap<u64, u32>) -> Vec<SheetPlan> {
        let cap = self.sheet_capacity().max(1);
        let groups: Vec<Group> = orders::group_items(uids.iter().filter_map(|u| self.project.get(*u)).map(|m| (Self::order_key(m), m.ev_tag.clone(), m.uid, over.get(&m.uid).copied().unwrap_or(m.qty))));
        orders::plan_sheets(&groups, cap, self.project.ev.keep_orders)
    }

    /// Hands the sheets to the printers. Magnets in `mark` count as printed when it is done.
    fn launch(&mut self, mut plans: Vec<SheetPlan>, mark: Vec<u64>, spoil: Vec<u64>, reprint: bool) {
        plans.retain(|p| !p.is_empty());
        if plans.is_empty() {
            return;
        }
        if self.paper_left().is_some_and(|l| l <= 0) {
            self.event.paused = Some("Out of paper. Load paper and press + Reload".into());
            return;
        }
        let mut uids: Vec<u64> = Vec::new();
        for (id, _) in plans.iter().flatten() {
            if *id != HOUSE_ID && !uids.contains(id) {
                uids.push(*id);
            }
        }
        for u in uids.clone() {
            self.ensure_upscale(u);
        }
        let o = self.opts();
        let mut sizes: HashMap<u64, tp::SizeMm> = uids.iter().filter_map(|u| self.project.get(*u).map(|m| (*u, self.project.settings_of(m).size()))).map(|(u, (w, h))| (u, tp::SizeMm { w, h })).collect();
        let (w, h) = self.project.settings.size();
        let mut cards = HashMap::new();
        if plans.iter().flatten().any(|i| i.0 == HOUSE_ID) {
            let e = &self.project.ev;
            match printq::house_card(e.house_kind, &e.house_logo, &e.house_text, self.project.settings.px()) {
                Some(c) => {
                    cards.insert(HOUSE_ID, c);
                    sizes.insert(HOUSE_ID, tp::SizeMm { w, h });
                }
                None => {
                    self.status = "The house card could not be made, its slots stay empty".into();
                    plans.iter_mut().for_each(|p| p.retain(|i| i.0 != HOUSE_ID));
                    plans.retain(|p| !p.is_empty());
                }
            }
        }
        let layout = orders::layout_from_plans(&plans, &sizes, &o);
        if layout.sheets.is_empty() {
            self.status = "Nothing to print".into();
            return;
        }
        let copies = self.prefs.copies.max(1);
        let art = Arc::new(HouseArt { inner: self.art_for(&uids, true, Arc::new(AtomicBool::new(false))), cards });
        let slots: u32 = plans.iter().flatten().map(|i| i.1).sum::<u32>() * copies;
        let magnets = if reprint { uids.len() as u32 } else { mark.iter().filter_map(|u| self.project.get(*u)).map(|m| m.qty).sum() };
        let id = self.event.next_job;
        self.event.next_job += 1;
        if !reprint {
            self.event.busy.extend(mark.iter().copied());
        }
        let job = EJob { mark, spoil, reprint, sheets: layout.sheets.len() as u32, layout, opts: o, art, size: (w, h), slots, magnets, copies, dpi: self.project.settings.dpi, printer: 0, tried: Vec::new(), attempts: 0 };
        self.event.jobs.insert(id, job);
        self.dispatch(id, None);
    }

    /// Sends a job to a printer: the one asked for, else the router's choice.
    fn dispatch(&mut self, id: u64, force: Option<usize>) {
        let roles = self.roles();
        let policy = self.project.ev.policy;
        let ctx = self.ctx.clone();
        let hub = self.event.hub.get_or_insert_with(|| Hub::new(ctx));
        let queued: Vec<usize> = roles.iter().map(|r| hub.queued(&r.name)).collect();
        let Some(job) = self.event.jobs.get_mut(&id) else { return };
        let mut rr = hub.rr;
        let idx = force.or_else(|| printq::route(&roles, policy, job.size, &queued, &mut rr, &job.tried));
        hub.rr = rr;
        let Some(idx) = idx.filter(|i| !roles[*i].name.is_empty()) else {
            self.event.paused = Some("No printer is available. Choose a printer on the setup card".into());
            self.event.failed = Some(id);
            return;
        };
        job.printer = idx;
        let name = roles[idx].name.clone();
        let cal = match self.prefs.calibration.get(&name) {
            Some(c) => tp::Calibration { offset_x: c[0], offset_y: c[1], scale_x: c[2], scale_y: c[3] },
            None => tp::Calibration::default(),
        };
        hub.submit(printq::Work { id, printer: name, layout: job.layout.clone(), opts: job.opts.clone(), art: job.art.clone(), copies: job.copies, cal, dpi: job.dpi, doc: format!("{} magnets", self.project.name) });
    }

    /// Prints the whole sheets that are full (an order is never cut in two for this).
    pub fn printing(&self) -> bool {
        self.event.hub.as_ref().is_some_and(|h| h.busy())
    }

    fn print_full_sheets(&mut self) {
        if self.event.paused.is_some() {
            return;
        }
        let cap = self.sheet_capacity().max(1);
        let pending = self.pending();
        let plans = self.plan_for(&pending, &HashMap::new());
        let (full, _) = orders::split_full(plans, cap);
        let qty: HashMap<u64, u32> = pending.iter().filter_map(|u| self.project.get(*u)).map(|m| (m.uid, m.qty)).collect();
        let full = orders::complete_sheets(full, &qty);
        let mark: Vec<u64> = full.iter().flatten().map(|i| i.0).collect::<HashSet<u64>>().into_iter().collect();
        self.launch(full, mark, Vec::new(), false);
    }

    fn auto_print_if_full(&mut self) {
        if self.project.auto_print && self.pending_copies() >= self.sheet_capacity().max(1) {
            self.print_full_sheets();
        }
    }

    pub fn house_ready(&self) -> bool {
        let e = &self.project.ev;
        if e.house_kind == 0 { std::path::Path::new(&e.house_logo).is_file() } else { !e.house_text.trim().is_empty() }
    }

    /// "Print now": everything queued; partial sheets are filled as the event setup says.
    pub fn print_now(&mut self) {
        let pending = self.pending();
        if pending.is_empty() {
            self.status = "Nothing in the queue".into();
            return;
        }
        let cap = self.sheet_capacity().max(1);
        let plans = self.plan_for(&pending, &HashMap::new());
        let empty: u32 = orders::free_slots(&plans, cap).iter().sum();
        if empty == 0 {
            return self.launch(plans, pending, Vec::new(), false);
        }
        match self.project.ev.fill_mode {
            0 => self.launch(plans, pending, Vec::new(), false),
            1 if self.house_ready() => self.print_with_fill(empty, 3),
            2 => self.print_with_fill(empty, 1),
            _ => self.event.fill = Some(FillDlg { empty, choice: 0 }),
        }
    }

    /// choice: 0 leave empty, 1 spares, 2 best photos of the night, 3 house card.
    fn print_with_fill(&mut self, empty: u32, choice: u8) {
        let _ = empty;
        let pending = self.pending();
        let cap = self.sheet_capacity().max(1);
        let mut plans = self.plan_for(&pending, &HashMap::new());
        let free = orders::free_slots(&plans, cap);
        let mut best: Vec<(u64, f32)> = Vec::new();
        if choice == 2 {
            best = self.project.magnets.iter().filter(|m| !m.hidden && m.decision != 2 && m.score > 0.0 && !pending.contains(&m.uid) && !self.event.busy.contains(&m.uid)).map(|m| (m.uid, m.score)).collect();
            best.sort_by(|a, b| b.1.total_cmp(&a.1));
        }
        let mut best = best.into_iter().map(|b| b.0);
        for (plan, f) in plans.iter_mut().zip(free) {
            match choice {
                1 => orders::fill_spares(plan, f),
                3 => orders::fill_with(plan, HOUSE_ID, f),
                2 => {
                    for _ in 0..f {
                        if let Some(u) = best.next() {
                            plan.push((u, 1));
                        }
                    }
                }
                _ => {}
            }
        }
        self.launch(plans, pending, Vec::new(), false);
    }

    /// Prints magnets again (one copy set each, or the given number of copies).
    pub fn reprint(&mut self, uids: Vec<u64>) {
        self.project.ev.reprints += uids.len() as u32;
        let plans = self.plan_for(&uids, &HashMap::new());
        self.launch(plans, Vec::new(), Vec::new(), true);
    }

    /// Prints the spoiled magnets again, as many copies as were spoiled.
    pub fn reprint_spoiled(&mut self) {
        let uids: Vec<u64> = self.project.magnets.iter().filter(|m| m.spoil_pending && m.spoiled > 0).map(|m| m.uid).collect();
        if uids.is_empty() {
            self.status = "No spoiled magnets waiting".into();
            return;
        }
        let over: HashMap<u64, u32> = uids.iter().filter_map(|u| self.project.get(*u)).map(|m| (m.uid, m.spoiled)).collect();
        self.project.ev.reprints += uids.len() as u32;
        let plans = self.plan_for(&uids, &over);
        self.launch(plans, Vec::new(), uids, true);
    }

    /// Marks printed copies as spoiled (the whole magnet's copies) with a reason.
    pub fn mark_spoiled(&mut self, uids: &[u64], reason: &str) {
        for u in uids {
            if let Some(m) = self.project.get_mut(*u) {
                m.spoiled = m.qty.max(1);
                m.spoil_reason = reason.to_string();
                m.spoil_pending = true;
            }
        }
        self.event_saved("Spoiled");
    }

    /// Takes the end of print jobs: counts paper, logs it, retries, fails over or pauses.
    fn poll_print(&mut self) {
        self.take_tab_print();
        let Some(hub) = &self.event.hub else { return };
        let done = hub.poll();
        for d in done {
            if !self.event.jobs.contains_key(&d.id) || !self.project.ev.on {
                self.event.jobs.remove(&d.id);
                continue;
            }
            match d.res {
                Ok(()) => self.job_done(d.id, &d.printer),
                Err(e) => self.job_failed(d.id, &d.printer, e),
            }
        }
    }

    /// A print started from the Print tab while the event runs still counts for the event.
    fn take_tab_print(&mut self) {
        let Some(d) = self.layout.done.take() else { return };
        if !self.project.ev.on {
            return;
        }
        if !d.ok {
            self.status = d.text;
            return;
        }
        let (t, copies) = (project::unix_secs(), self.prefs.copies.max(1));
        let mut n = 0;
        for u in &d.printed {
            if let Some(m) = self.project.get_mut(*u) {
                m.printed_n += 1;
                m.printed_at = t;
                m.collected = false;
                n += m.qty;
            }
        }
        self.project.ev.paper_used += d.sheets as u32 * copies;
        self.project.ev.log.push(PrintLog { t, magnets: n, sheets: d.sheets as u32 * copies, reprint: false, slots: n * copies, printer: self.prefs.printer.clone() });
        self.event_saved("Printed");
    }

    fn job_done(&mut self, id: u64, printer: &str) {
        let Some(job) = self.event.jobs.remove(&id) else { return };
        let t = project::unix_secs();
        for u in &job.mark {
            self.event.busy.remove(u);
            if let Some(m) = self.project.get_mut(*u) {
                m.printed_n += 1;
                m.printed_at = t;
                m.collected = false;
            }
        }
        for u in &job.spoil {
            if let Some(m) = self.project.get_mut(*u) {
                m.spoil_pending = false;
            }
        }
        self.project.ev.paper_used += job.sheets * job.copies;
        self.project.ev.log.push(PrintLog { t, magnets: job.magnets, sheets: job.sheets * job.copies, reprint: job.reprint, slots: job.slots, printer: printer.to_string() });
        self.event.paused = None;
        self.status = format!("Printed {} sheet{} on {printer}", job.sheets, if job.sheets == 1 { "" } else { "s" });
        self.event_saved("Printed");
        if let Some(l) = self.paper_left() {
            if l <= 5 {
                self.status = if l <= 0 { "Out of paper".into() } else { format!("Only {l} sheets of paper left") };
            }
        }
    }

    /// One more try on the same printer, then the next printer with the same paper, then pause.
    fn job_failed(&mut self, id: u64, printer: &str, err: String) {
        let roles = self.roles();
        let idx = roles.iter().position(|r| r.name == printer).unwrap_or(0);
        let Some(job) = self.event.jobs.get_mut(&id) else { return };
        job.attempts += 1;
        if job.attempts == 1 {
            self.status = format!("{printer}: {err}. Trying again");
            return self.dispatch(id, Some(idx));
        }
        job.tried.push(idx);
        job.attempts = 0;
        let tried = job.tried.clone();
        let queued: Vec<usize> = roles.iter().map(|r| self.event.hub.as_ref().map_or(0, |h| h.queued(&r.name))).collect();
        match printq::failover(&roles, idx, &tried, &queued) {
            Some(next) => {
                self.event.notice = Some(format!("{printer} failed ({err}). The sheet went to {}", roles[next].name));
                self.dispatch(id, Some(next));
            }
            None => {
                self.event.paused = Some(format!("{printer}: {err}"));
                self.event.failed = Some(id);
                self.event_saved("Print failed");
            }
        }
    }

    fn retry(&mut self) {
        self.event.paused = None;
        if let Some(id) = self.event.failed.take() {
            if let Some(j) = self.event.jobs.get_mut(&id) {
                j.tried.clear();
                j.attempts = 0;
            }
            self.dispatch(id, None);
        }
    }

    /// Gives up on the failed job: its magnets go back to the queue.
    fn drop_failed(&mut self) {
        self.event.paused = None;
        if let Some(id) = self.event.failed.take() {
            if let Some(j) = self.event.jobs.remove(&id) {
                for u in j.mark {
                    self.event.busy.remove(&u);
                }
            }
        }
    }

    fn warm_up(&mut self) {
        if self.event.warm_rx.is_some() || self.prefs.printer.is_empty() {
            return;
        }
        let (tx, rx) = channel();
        let printer = self.prefs.printer.clone();
        let presets = tseva_print::Paper::presets();
        let name = self.project.layout.paper.clone();
        let mut paper = presets.iter().find(|p| p.name == name).or_else(|| presets.get(1)).cloned().expect("paper presets");
        paper.landscape = self.project.layout.landscape;
        let ctx = self.ctx.clone();
        std::thread::spawn(move || {
            let r = std::panic::catch_unwind(|| tseva_print::print_test_sheet(&printer, &paper)).unwrap_or_else(|_| Err("The printing engine stopped unexpectedly".into()));
            let _ = tx.send(r);
            ctx.request_repaint();
        });
        self.event.warm_rx = Some(rx);
        self.status = "Printing the warm-up sheet…".into();
    }

    fn poll_warm(&mut self) {
        let Some(rx) = &self.event.warm_rx else { return };
        if let Ok(r) = rx.try_recv() {
            self.event.warm_rx = None;
            match r {
                Ok(()) => {
                    self.project.ev.paper_used += 1;
                    self.status = match self.paper_left() {
                        Some(l) => format!("Warm-up sheet printed. {l} sheets of paper left"),
                        None => "Warm-up sheet printed".into(),
                    };
                    self.event_saved("Warm-up");
                }
                Err(e) => self.status = format!("Warm-up failed: {e}"),
            }
        }
    }

    // ------------------------------------------------------------ cutters

    fn apply_cutter(&mut self, c: &Cutter) {
        let (lo, hi) = (c.w.min(c.h), c.w.max(c.h));
        let s = &mut self.project.settings;
        s.w = lo;
        s.h = hi;
        s.landscape = c.w > c.h;
        s.radius = match c.shape {
            1 => lo / 2.0,
            2 => c.radius,
            _ => 0.0,
        };
        let l = &mut self.project.layout;
        l.cut_lines = true;
        l.center = true;
        l.spacing = l.spacing.max(1.0);
        self.project.ev.cutter = c.name.clone();
        self.touch_all();
        self.event_saved("Cutter");
    }

    fn all_cutters(&self) -> Vec<Cutter> {
        let mut v = Cutter::builtin();
        v.extend(self.prefs.cutters.iter().cloned());
        v
    }

    fn save_cutter(&mut self) {
        let name = self.event.cutter_name.trim().to_string();
        if name.is_empty() {
            return;
        }
        let (w, h) = self.project.settings.size();
        let r = self.project.settings.radius;
        let shape = if r >= w.min(h) / 2.0 - 0.1 { 1 } else if r > 0.0 { 2 } else { 0 };
        self.prefs.cutters.retain(|c| c.name != name);
        self.prefs.cutters.push(Cutter { name: name.clone(), w, h, shape, radius: r });
        self.project.ev.cutter = name;
        self.event.cutter_name.clear();
        self.prefs.save(&self.data);
        self.status = "Cutter saved".into();
    }

    // ------------------------------------------------------------ screens

    pub fn event_tab(&mut self, ctx: &egui::Context, root: &mut egui::Ui) {
        self.load_printers();
        self.prefill_from_last();
        match self.event.screen {
            Screen::Setup => self.setup_screen(ctx, root),
            Screen::Live => self.live_screen(ctx, root),
            Screen::Report => self.report_screen(ctx, root),
            Screen::Sources => self.sources_screen(ctx, root),
            Screen::Kiosk => self.kiosk_screen(ctx, root),
            Screen::Costs => self.costs_screen(ctx, root),
            Screen::History => self.history_screen(ctx, root),
        }
        self.fill_dialog(ctx);
        self.pin_dialog(ctx);
        if self.event.screen == Screen::Live {
            self.event_keys(ctx);
            self.booth_dim(ctx);
        }
    }

    /// Dark booth mode: everything but the live picture is dimmed.
    fn booth_dim(&mut self, ctx: &egui::Context) {
        let (true, Some(r)) = (self.project.ev.booth && self.project.ev.on, self.event.preview_rect) else { return };
        let all = ctx.content_rect();
        let p = ctx.layer_painter(egui::LayerId::new(egui::Order::Foreground, egui::Id::unique("booth_dim")));
        let dim = Color32::from_black_alpha(185);
        let r = r.expand(6.0);
        p.rect_filled(Rect::from_min_max(all.min, pos2(all.max.x, r.min.y)), 0.0, dim);
        p.rect_filled(Rect::from_min_max(pos2(all.min.x, r.max.y), all.max), 0.0, dim);
        p.rect_filled(Rect::from_min_max(pos2(all.min.x, r.min.y), pos2(r.min.x, r.max.y)), 0.0, dim);
        p.rect_filled(Rect::from_min_max(pos2(r.max.x, r.min.y), pos2(all.max.x, r.max.y)), 0.0, dim);
    }

    fn event_keys(&mut self, ctx: &egui::Context) {
        if ctx.egui_wants_keyboard_input() || self.event.key_wait.is_some() || self.event.pin_ask.is_some() {
            return;
        }
        let nums = [egui::Key::Num1, egui::Key::Num2, egui::Key::Num3, egui::Key::Num4, egui::Key::Num5, egui::Key::Num6, egui::Key::Num7, egui::Key::Num8, egui::Key::Num9];
        let map = self.prefs.keys.clone();
        let (hit, digit) = ctx.input(|i| {
            let plain = !i.modifiers.command && !i.modifiers.alt;
            let hit = |a: Act| plain && i.key_pressed(operator::key_for(&map, a));
            (
                [Act::Approve, Act::Skip, Act::Print, Act::Newest, Act::Prev, Act::Next, Act::AutoExp, Act::Orient].map(hit),
                if plain { nums.iter().position(|k| i.key_pressed(*k)) } else { None },
            )
        });
        let [space, x, p, newest, left, right, auto_exp, orient] = hit;
        let cur = self.cur;
        if space {
            if let Some(u) = cur {
                self.approve(u);
            }
        }
        if x {
            if let Some(u) = cur {
                self.skip(u);
            }
        }
        if let (Some(d), Some(u)) = (digit, cur) {
            self.set_copies(u, d as u32 + 1);
        }
        if left {
            self.step(-1);
        }
        if right {
            self.step(1);
        }
        if newest {
            self.cur = self.nav().last().copied();
        }
        if p {
            self.print_now();
        }
        if let (true, Some(u)) = (auto_exp, cur) {
            self.toggle_auto_exp(u);
        }
        if let (true, Some(u)) = (orient, cur) {
            self.turn_photo(u);
        }
    }

    pub fn toggle_auto_exp(&mut self, uid: u64) {
        if let Some(m) = self.project.get_mut(uid) {
            m.auto_exp = !m.auto_exp;
            self.touch(uid);
            self.changed("Auto exposure");
        }
    }

    /// Turns the photo a quarter turn (portrait to landscape and back).
    pub fn turn_photo(&mut self, uid: u64) {
        if let Some(m) = self.project.get_mut(uid) {
            m.crop.rot = (m.crop.rot + 1) % 4;
            m.crop.cx = 0.5;
            m.crop.cy = 0.5;
            self.touch(uid);
            self.refresh_land(uid);
            self.changed("Turn photo");
        }
    }

    fn fill_dialog(&mut self, ctx: &egui::Context) {
        let Some(mut d) = self.event.fill.take() else { return };
        let mut go = false;
        let mut cancel = false;
        egui::Modal::new(egui::Id::unique("magnets_fill")).show(ctx, |ui| {
            ui.set_width(430.0);
            ui.label(RichText::new(format!("The sheet has {} empty slot{}", d.empty, if d.empty == 1 { "" } else { "s" })).size(16.0).strong());
            ui.add_space(6.0);
            ui.radio_value(&mut d.choice, 0, "Leave them empty");
            ui.radio_value(&mut d.choice, 1, "Fill with extra copies of the people in the queue");
            ui.radio_value(&mut d.choice, 2, "Fill with the best photos of the night");
            if self.project.ev.house_kind == 0 || !self.project.ev.house_text.trim().is_empty() {
                let ok = self.house_ready();
                ui.add_enabled(ok, egui::RadioButton::new(d.choice == 3, if self.project.ev.house_kind == 0 { "Fill with the logo card" } else { "Fill with the QR card" })).clicked().then(|| d.choice = 3);
            }
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                if ui.add(egui::Button::new(RichText::new("Print").color(Color32::WHITE)).fill(theme::ACCENT)).clicked() {
                    go = true;
                }
                if ui.button("Cancel").clicked() {
                    cancel = true;
                }
            });
        });
        if go {
            self.print_with_fill(d.empty, d.choice);
        } else if !cancel {
            self.event.fill = Some(d);
        }
    }

    fn setup_screen(&mut self, ctx: &egui::Context, root: &mut egui::Ui) {
        egui::CentralPanel::default().frame(egui::Frame::new().fill(theme::bg()).inner_margin(16.0)).show(root, |ui| {
            egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                ui.vertical_centered(|ui| {
                    ui.set_max_width(680.0);
                    self.resume_banner(ui);
                    ui.add_space(4.0);
                    ui.label(RichText::new("Event setup").size(24.0).strong());
                    widgets::dim_text(ui, "Everything for the day on one card. It remembers your last event.");
                    ui.add_space(10.0);
                    egui::Frame::new().fill(theme::panel()).corner_radius(12.0).inner_margin(16.0).show(ui, |ui| {
                        ui.set_width(648.0);
                        self.setup_card(ctx, ui);
                    });
                    ui.add_space(12.0);
                    egui::Frame::new().fill(theme::panel()).corner_radius(12.0).inner_margin(16.0).show(ui, |ui| {
                        ui.set_width(648.0);
                        self.setup_extra(ctx, ui);
                    });
                });
            });
        });
    }

    fn resume_banner(&mut self, ui: &mut egui::Ui) {
        if !self.event.resume {
            return;
        }
        let mut resume = false;
        let mut end = false;
        egui::Frame::new().fill(theme::ACCENT.gamma_multiply(0.25)).corner_radius(10.0).inner_margin(12.0).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new(format!("The event \"{}\" was still running", self.project.event)).strong());
            widgets::dim_text(ui, format!("{} magnets, {} printed. Photos that arrived while the app was closed will be added.", self.project.magnets.len(), self.project.magnets.iter().filter(|m| m.printed_n > 0).count()));
            ui.horizontal(|ui| {
                if ui.add(egui::Button::new(RichText::new("Resume event").color(Color32::WHITE)).fill(theme::ACCENT)).clicked() {
                    resume = true;
                }
                if ui.button("End it").clicked() {
                    end = true;
                }
            });
        });
        if resume {
            self.event.folder = self.project.ev.folder.clone();
            self.start_event(true);
        }
        if end {
            self.event.resume = false;
            self.end_event();
        }
    }

    fn setup_card(&mut self, _ctx: &egui::Context, ui: &mut egui::Ui) {
        let mut changed = false;
        egui::Grid::new("event_setup").num_columns(2).spacing([14.0, 10.0]).show(ui, |ui| {
            ui.label("Event name");
            changed |= ui.add(egui::TextEdit::singleline(&mut self.project.event).desired_width(380.0).hint_text("Anna and Tom")).changed();
            ui.end_row();

            ui.label("Date");
            changed |= ui.add(egui::TextEdit::singleline(&mut self.project.date).desired_width(140.0)).changed();
            ui.end_row();

            ui.label("Frame");
            let cur = self.project.default_frame.and_then(|id| self.lib.get(id)).map(|f| f.name.clone()).unwrap_or_else(|| "No frame".into());
            let mut pick = None;
            egui::ComboBox::from_id_salt("event_frame").width(240.0).selected_text(cur).show_ui(ui, |ui| {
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
                changed = true;
            }
            ui.end_row();

            ui.label("Magnet size");
            ui.horizontal(|ui| {
                let (w, h) = self.project.settings.size();
                let mut pick: Option<(f32, f32)> = None;
                egui::ComboBox::from_id_salt("event_size").width(150.0).selected_text(format!("{:.0} × {:.0} mm", w, h)).show_ui(ui, |ui| {
                    for (n, pw, ph) in project::PRESETS {
                        if ui.selectable_label(false, n).clicked() {
                            pick = Some((pw, ph));
                        }
                    }
                });
                if let Some((pw, ph)) = pick {
                    self.project.settings.w = pw;
                    self.project.settings.h = ph;
                    self.project.settings.landscape = false;
                    self.project.settings.radius = 0.0;
                    self.project.ev.cutter.clear();
                    changed = true;
                    self.touch_all();
                }
                ui.label(self.project.settings.describe());
            });
            ui.end_row();

            ui.label("Cutter");
            ui.horizontal(|ui| {
                let cur = if self.project.ev.cutter.is_empty() { "None".to_string() } else { self.project.ev.cutter.clone() };
                let mut pick: Option<Cutter> = None;
                egui::ComboBox::from_id_salt("event_cutter").width(240.0).selected_text(cur).show_ui(ui, |ui| {
                    for c in self.all_cutters() {
                        if ui.selectable_label(self.project.ev.cutter == c.name, &c.name).clicked() {
                            pick = Some(c);
                        }
                    }
                });
                if let Some(c) = pick {
                    self.apply_cutter(&c);
                }
                ui.add(egui::TextEdit::singleline(&mut self.event.cutter_name).desired_width(110.0).hint_text("Name"));
                if ui.add_enabled(!self.event.cutter_name.trim().is_empty(), egui::Button::new("Save this cutter")).on_hover_text("Saves the current size, corner radius and shape").clicked() {
                    self.save_cutter();
                }
            });
            ui.end_row();

            ui.label("Printer");
            let names: Vec<String> = self.layout.printers.as_ref().map(|p| p.iter().map(|x| x.name.clone()).collect()).unwrap_or_default();
            egui::ComboBox::from_id_salt("event_printer").width(380.0).selected_text(self.prefs.printer.clone()).show_ui(ui, |ui| {
                for n in names {
                    ui.selectable_value(&mut self.prefs.printer, n.clone(), n);
                }
            });
            ui.end_row();

            ui.label("Hot folder");
            ui.horizontal(|ui| {
                let mut f = self.event.folder.clone();
                if ui.add(egui::TextEdit::singleline(&mut f).desired_width(300.0).hint_text("Where the camera or phone puts new photos")).changed() {
                    self.event.folder = f;
                }
                if ui.button("Choose…").clicked() {
                    if let Some(d) = rfd::FileDialog::new().pick_folder() {
                        self.event.folder = d.to_string_lossy().into_owned();
                    }
                }
            });
            ui.end_row();

            ui.label("Look for every photo");
            let cur = if self.project.ev.look.is_empty() { "None".to_string() } else { self.project.ev.look.clone() };
            let mut pick: Option<(String, String)> = None;
            egui::ComboBox::from_id_salt("event_look").width(240.0).selected_text(cur).show_ui(ui, |ui| {
                if ui.selectable_label(self.project.ev.look.is_empty(), "None").clicked() {
                    pick = Some((String::new(), String::new()));
                }
                for (n, t) in &self.event.presets {
                    if ui.selectable_label(self.project.ev.look == *n, n).clicked() {
                        pick = Some((n.clone(), t.clone()));
                    }
                }
            });
            if let Some((n, t)) = pick {
                self.project.ev.look = n;
                self.project.ev.look_text = t;
                changed = true;
            }
            ui.end_row();

            ui.label("Paper loaded");
            ui.horizontal(|ui| {
                changed |= ui.add(egui::DragValue::new(&mut self.project.ev.paper_loaded).range(0..=2000).suffix(" sheets")).changed();
                widgets::dim_text(ui, "0 = do not count");
            });
            ui.end_row();

            ui.label("Price per magnet");
            ui.horizontal(|ui| {
                changed |= ui.add(egui::DragValue::new(&mut self.project.ev.price).range(0.0..=1000.0).speed(0.1).max_decimals(2)).changed();
                changed |= ui.checkbox(&mut self.project.ev.show_price, "Show the running total").changed();
            });
            ui.end_row();

            ui.label("Options");
            ui.vertical(|ui| {
                changed |= ui.checkbox(&mut self.project.auto_print, "Print automatically when a sheet is full").changed();
                changed |= ui.checkbox(&mut self.project.ev.low_power, "Low power mode (smaller previews, no burst picking)").changed();
            });
            ui.end_row();
        });
        if changed {
            self.changed("Event setup");
        }
        ui.add_space(14.0);
        ui.horizontal(|ui| {
            let can = !self.event.folder.is_empty();
            let (rect, resp) = ui.allocate_exact_size(vec2(240.0, 52.0), Sense::click());
            let fill = if can { if resp.hovered() { theme::GREEN.gamma_multiply(0.85) } else { theme::GREEN } } else { theme::ui(Color32::from_rgb(64, 64, 68)) };
            ui.painter().rect_filled(rect, 10.0, fill);
            ui.painter().text(rect.center(), Align2::CENTER_CENTER, "Start event", FontId::proportional(20.0), Color32::WHITE);
            if resp.on_hover_text("Starts watching the hot folder").clicked() && can {
                self.start_event(false);
            }
            if ui.add_enabled(self.event.warm_rx.is_none() && !self.prefs.printer.is_empty(), egui::Button::new("Print warm-up sheet")).on_hover_text("Prints the test sheet so the printer is warm and the nozzles are clean").clicked() {
                self.warm_up();
            }
            if self.project.ev.on && ui.button("Back to the event").clicked() {
                self.event.screen = Screen::Live;
            }
        });
        if let Some(l) = self.paper_left() {
            ui.add_space(6.0);
            widgets::dim_text(ui, format!("{l} sheets of paper left"));
        }
    }

    fn big_button(&self, ui: &mut egui::Ui, size: egui::Vec2, text: &str, fill: Color32, on: bool) -> bool {
        let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
        let fill = if !on { theme::ui(Color32::from_rgb(64, 64, 68)) } else if resp.hovered() { fill.gamma_multiply(0.85) } else { fill };
        ui.painter().rect_filled(rect, 12.0, fill);
        ui.painter().text(rect.center(), Align2::CENTER_CENTER, text, FontId::proportional((size.y * 0.36).min(26.0)), Color32::WHITE);
        resp.clicked() && on
    }

    fn live_screen(&mut self, ctx: &egui::Context, root: &mut egui::Ui) {
        let big = self.project.ev.big;
        let bar = egui::Frame::new().fill(theme::panel()).inner_margin(egui::Margin::symmetric(12, 6));
        egui::Panel::top("event_bar").frame(bar).show(root, |ui| self.live_bar(ui));
        if !big {
            let side = egui::Frame::new().fill(theme::panel()).inner_margin(egui::Margin { left: 14, right: 12, top: 8, bottom: 4 });
            egui::Panel::right("event_side").resizable(false).exact_size(310.0).frame(side).show(root, |ui| self.live_side(ui));
        }
        let strip = egui::Frame::new().fill(theme::panel()).inner_margin(egui::Margin::symmetric(12, 6));
        egui::Panel::bottom("event_strip").frame(strip).show(root, |ui| {
            if big {
                self.big_buttons(ui);
            } else {
                self.filmstrip(ctx, ui);
            }
        });
        egui::CentralPanel::default().frame(egui::Frame::new().fill(theme::bg()).inner_margin(10.0)).show(root, |ui| {
            self.resume_banner(ui);
            self.banners(ui);
            self.live_preview(ctx, ui);
        });
    }

    fn live_bar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            let e = &self.project.ev;
            let printed: u32 = self.project.magnets.iter().filter(|m| m.printed_n > 0).map(|m| m.qty).sum();
            let queued = self.pending_copies();
            ui.label(RichText::new(format!("{} magnets", self.project.magnets.iter().filter(|m| !m.hidden).count())).strong());
            widgets::dim_text(ui, format!("{queued} in the queue · {printed} printed · {} sheets used", self.sheets_used()));
            if e.show_price && e.price > 0.0 {
                widgets::dim_text(ui, format!("· total {:.2}", e.price * printed as f32));
            }
            if self.event.active {
                widgets::dim_text(ui, "· watching the hot folder");
            }
            let locked = self.event.locked;
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if locked {
                    if ui.add(egui::Button::new(RichText::new("Unlock").color(Color32::WHITE)).fill(theme::ACCENT)).on_hover_text("Enter the PIN to change settings").clicked() {
                        self.event.pin_ask = Some(PinAsk::Unlock);
                        self.event.pin_buf.clear();
                    }
                    widgets::dim_text(ui, "Locked");
                    return;
                }
                if ui.button("End event").on_hover_text("Stops watching and shows the report").clicked() {
                    self.end_event();
                }
                if ui.button("Setup").clicked() {
                    self.event.screen = Screen::Setup;
                }
                if ui.button("Report").clicked() {
                    self.event.screen = Screen::Report;
                }
                if ui.button("History").on_hover_text("Search what was printed, reprint, mark spoiled").clicked() {
                    self.event.screen = Screen::History;
                }
                if ui.button("Costs").on_hover_text("Sheets, magnets, waste, cost and profit").clicked() {
                    self.event.screen = Screen::Costs;
                }
                if ui.button("Sources").on_hover_text("Cards, watch folders and guest uploads").clicked() {
                    self.event.screen = Screen::Sources;
                }
                if ui.button("Kiosk").on_hover_text("The guest screen: pickup numbers and approval").clicked() {
                    self.event.screen = Screen::Kiosk;
                }
                if !self.prefs.pin.is_empty() && ui.button("Lock").on_hover_text("Only the event keys work until the PIN is entered").clicked() {
                    self.event.locked = true;
                }
                let big = self.project.ev.big;
                if ui.selectable_label(big, "Big buttons").on_hover_text("Touch-friendly screen with only Approve, Skip, Copies and Print").clicked() {
                    self.project.ev.big = !big;
                    self.event_saved("Big buttons");
                }
                let booth = self.project.ev.booth;
                if ui.selectable_label(booth, "Dark booth").on_hover_text("Dark theme, everything but the live picture dimmed").clicked() {
                    self.project.ev.booth = !booth;
                    self.event_saved("Dark booth");
                }
                let low = self.project.ev.low_power;
                if ui.selectable_label(low, "Low power").on_hover_text("Smaller previews and no burst picking").clicked() {
                    self.project.ev.low_power = !low;
                    self.event_saved("Low power");
                }
                let second = self.project.ev.second;
                if ui.selectable_label(second, "Guest screen").on_hover_text("Shows the latest magnets and their numbers full screen on another monitor").clicked() {
                    self.project.ev.second = !second;
                    self.event_saved("Guest screen");
                }
            });
        });
    }

    fn banners(&mut self, ui: &mut egui::Ui) {
        if let Some(msg) = self.event.paused.clone() {
            let mut retry = false;
            let mut dismiss = false;
            egui::Frame::new().fill(theme::RED.gamma_multiply(0.35)).corner_radius(10.0).inner_margin(10.0).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Printing is paused").strong());
                    widgets::dim_text(ui, format!("{msg}. Nothing is lost."));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.add(egui::Button::new(RichText::new("Retry").color(Color32::WHITE)).fill(theme::ACCENT)).clicked() {
                            retry = true;
                        }
                        if ui.button("Give up").on_hover_text("The magnets go back to the queue").clicked() {
                            dismiss = true;
                        }
                    });
                });
            });
            if retry {
                self.retry();
            }
            if dismiss {
                self.drop_failed();
            }
            ui.add_space(6.0);
        }
        if let Some(n) = self.event.notice.clone() {
            let mut close = false;
            egui::Frame::new().fill(Color32::from_rgb(200, 130, 20).gamma_multiply(0.45)).corner_radius(10.0).inner_margin(8.0).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.label(n);
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| close = ui.button("OK").clicked());
                });
            });
            if close {
                self.event.notice = None;
            }
            ui.add_space(6.0);
        }
        if let Some(card) = self.event.ingest.as_ref().filter(|i| i.import.is_none()).and_then(|i| i.cards.first().cloned()) {
            let mut go = false;
            egui::Frame::new().fill(theme::ACCENT.gamma_multiply(0.25)).corner_radius(10.0).inner_margin(8.0).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.label(format!("A memory card was inserted ({card})"));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| go = ui.add(egui::Button::new(RichText::new(format!("Import from card {card}")).color(Color32::WHITE)).fill(theme::ACCENT)).clicked());
                });
            });
            if go {
                let ctx = self.ctx.clone();
                if let Some(i) = &mut self.event.ingest {
                    i.import_card(&card, ctx);
                }
            }
            ui.add_space(6.0);
        }
        if let (None, Some(l)) = (&self.event.paused, self.paper_left().filter(|l| *l <= 5)) {
            egui::Frame::new().fill(Color32::from_rgb(200, 130, 20).gamma_multiply(0.45)).corner_radius(10.0).inner_margin(8.0).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(if l <= 0 { "Out of paper. Load paper, then press + Reload".to_string() } else { format!("Only {l} sheets of paper left") });
            });
            ui.add_space(6.0);
        }
    }

    fn live_preview(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        let area = ui.available_rect_before_wrap();
        let Some(uid) = self.cur.filter(|u| self.project.get(*u).is_some()).or_else(|| self.nav().last().copied()) else {
            ui.centered_and_justified(|ui| {
                widgets::dim_text(ui, if self.event.active { "Waiting for the first photo…" } else { "No magnets yet" });
            });
            return;
        };
        self.cur = Some(uid);
        self.ensure_upscale(uid);
        let Some(m) = self.project.get(uid) else { return };
        let (mw, mh) = self.project.settings_of(m).size();
        let (num, decision, qty, printed, collected, burst, name) = (m.num, m.decision, m.qty, m.printed_n, m.collected, m.burst, super::bidi::visual(&if m.caption.is_empty() { m.stem() } else { m.caption.clone() }));
        let (auto_exp, upscaled, guest_choice, source, spoiled) = (m.auto_exp, m.upscale, m.guest_choice, m.source.clone(), m.spoiled);
        let hint_h = 54.0;
        let avail = vec2(area.width() - 20.0, area.height() - hint_h - 30.0 - if burst != 0 { 60.0 } else { 0.0 });
        let k = (avail.x / mw).min(avail.y / mh).max(0.1);
        let size = vec2(mw * k, mh * k);
        let rect = Rect::from_center_size(pos2(area.center().x, area.min.y + 10.0 + size.y / 2.0), size);
        let ppp = ctx.pixels_per_point();
        let scale = if self.project.ev.low_power { 0.6 } else { 1.0 };
        let id = self.preview_min(uid, (size.x * ppp * scale) as u32, Prio::Editor).map(|t| t.hs[0].id());
        self.event.preview_rect = Some(rect);
        let resp = ui.allocate_rect(rect, Sense::click_and_drag());
        let p = ui.painter_at(area);
        p.rect_filled(rect.translate(vec2(0.0, 4.0)).expand(2.0), 6.0, Color32::from_black_alpha(60));
        match id {
            Some(t) => {
                p.image(t, rect, super::super::UV, Color32::WHITE);
            }
            None => {
                p.rect_filled(rect, 6.0, theme::ui(Color32::from_rgb(52, 52, 55)));
                p.text(rect.center(), Align2::CENTER_CENTER, "Preparing…", FontId::proportional(16.0), theme::text_dim());
            }
        }
        // Guest number, big.
        if num > 0 {
            let r = Rect::from_min_size(rect.min + vec2(10.0, 10.0), vec2(14.0 + 22.0 * (num.to_string().len() as f32), 46.0));
            p.rect_filled(r, 10.0, Color32::from_black_alpha(170));
            p.text(r.center(), Align2::CENTER_CENTER, format!("{num}"), FontId::proportional(32.0), Color32::WHITE);
        }
        let (tag, col) = if printed > 0 {
            (if collected { "Collected" } else { "Printed" }, Color32::from_rgb(10, 100, 200))
        } else {
            match decision {
                1 => ("In the queue", theme::GREEN),
                2 => ("Skipped", theme::RED),
                _ => ("", Color32::TRANSPARENT),
            }
        };
        if !tag.is_empty() {
            let text = if decision == 1 && printed == 0 && qty > 1 { format!("{tag} ×{qty}") } else { tag.to_string() };
            let r = Rect::from_min_size(pos2(rect.max.x - 150.0, rect.min.y + 10.0), vec2(140.0, 32.0));
            p.rect_filled(r, 8.0, col);
            p.text(r.center(), Align2::CENTER_CENTER, text, FontId::proportional(16.0), Color32::WHITE);
        }
        // Small badges: what is switched on for this magnet and what the guest chose.
        let mut badges: Vec<(String, Color32)> = Vec::new();
        match guest_choice {
            1 => badges.push((format!("Guest approved ×{qty}"), theme::GREEN)),
            2 => badges.push(("Guest wants a retake".into(), theme::RED)),
            _ => {}
        }
        if auto_exp {
            badges.push(("Auto exposure".into(), Color32::from_rgb(90, 90, 100)));
        }
        if upscaled {
            badges.push(("Upscaled".into(), Color32::from_rgb(90, 90, 100)));
        }
        if !source.is_empty() {
            badges.push((source, Color32::from_rgb(130, 80, 200)));
        }
        if spoiled > 0 {
            badges.push(("Spoiled".into(), theme::RED));
        }
        let mut by = rect.max.y - 10.0;
        for (t, c) in badges {
            let w = 14.0 + 7.5 * t.chars().count() as f32;
            let r = Rect::from_min_size(pos2(rect.min.x + 10.0, by - 26.0), vec2(w, 26.0));
            p.rect_filled(r, 7.0, c);
            p.text(r.center(), Align2::CENTER_CENTER, t, FontId::proportional(13.0), Color32::WHITE);
            by -= 32.0;
        }
        // Drag moves the picture, the wheel zooms: a quick tweak without leaving the screen.
        let (drag, scroll) = ui.input(|i| (resp.drag_delta(), if resp.hovered() { i.smooth_scroll_delta.y } else { 0.0 }));
        if drag != egui::Vec2::ZERO || scroll != 0.0 {
            if let Some(m) = self.project.get_mut(uid) {
                m.crop.auto = false;
                let z = m.crop.zoom.max(0.5);
                m.crop.cx = (m.crop.cx - drag.x / rect.width() * 0.9 / z).clamp(0.0, 1.0);
                m.crop.cy = (m.crop.cy - drag.y / rect.height() * 0.9 / z).clamp(0.0, 1.0);
                m.crop.zoom = (m.crop.zoom * (1.0 + scroll * 0.002)).clamp(1.0, 6.0);
                self.touch(uid);
                self.changed("Crop");
            }
        }
        let mut y = rect.max.y + 8.0;
        p.text(pos2(area.center().x, y + 10.0), Align2::CENTER_CENTER, name, FontId::proportional(15.0), theme::text());
        y += 24.0;
        let hint = format!(
            "{} add to queue  ·  {} skip  ·  1-9 copies  ·  {} {} browse  ·  {} newest  ·  {} print now  ·  {} auto exposure  ·  {} turn  ·  drag / wheel to adjust",
            self.key_name(Act::Approve),
            self.key_name(Act::Skip),
            self.key_name(Act::Prev),
            self.key_name(Act::Next),
            self.key_name(Act::Newest),
            self.key_name(Act::Print),
            self.key_name(Act::AutoExp),
            self.key_name(Act::Orient)
        );
        p.text(pos2(area.center().x, y + 8.0), Align2::CENTER_CENTER, hint, FontId::proportional(12.0), theme::text_dim());
        y += 24.0;
        if burst != 0 {
            let members: Vec<u64> = self.project.magnets.iter().filter(|m| m.burst == burst).map(|m| m.uid).collect();
            if members.len() > 1 {
                let w = 40.0 * members.len() as f32 + 70.0;
                let mut x = area.center().x - w / 2.0;
                p.text(pos2(x + 28.0, y + 22.0), Align2::CENTER_CENTER, "Burst", FontId::proportional(12.0), theme::text_dim());
                x += 60.0;
                for u in members {
                    let r = Rect::from_min_size(pos2(x, y + 2.0), vec2(34.0, 44.0));
                    let tid = self.preview_min(u, 80, Prio::Grid).map(|t| t.hs[0].id());
                    if let Some(t) = tid {
                        p.image(t, r, super::super::UV, Color32::WHITE);
                    }
                    let hidden = self.project.get(u).is_some_and(|m| m.hidden);
                    p.rect_stroke(r, 3.0, egui::Stroke::new(if u == uid { 2.0 } else { 1.0 }, if u == uid { theme::ACCENT } else if hidden { theme::text_dim() } else { theme::GREEN }), egui::StrokeKind::Outside);
                    if ui.interact(r, ui.scope_id().with(("burst", u)), Sense::click()).on_hover_text("Use this one").clicked() {
                        self.pick_from_burst(u);
                    }
                    x += 40.0;
                }
            }
        }
    }

    pub fn key_name(&self, a: Act) -> String {
        let k = operator::key_for(&self.prefs.keys, a);
        match k {
            egui::Key::ArrowLeft => "←".into(),
            egui::Key::ArrowRight => "→".into(),
            k => k.name().to_string(),
        }
    }

    fn filmstrip(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        let ids: Vec<u64> = self.project.magnets.iter().rev().filter(|m| !m.hidden).take(14).map(|m| m.uid).collect();
        let ppp = ctx.pixels_per_point();
        ui.horizontal(|ui| {
            for u in ids {
                let Some(m) = self.project.get(u) else { continue };
                let (w, h) = self.project.settings_of(m).size();
                let (decision, printed, num) = (m.decision, m.printed_n, m.num);
                let k = 64.0 / h;
                let size = vec2(w * k, 64.0);
                let (r, resp) = ui.allocate_exact_size(size, Sense::click());
                match self.preview_min(u, (size.x * ppp) as u32, Prio::Grid).map(|t| t.hs[0].id()) {
                    Some(t) => {
                        ui.painter().image(t, r, super::super::UV, Color32::WHITE);
                    }
                    None => {
                        ui.painter().rect_filled(r, 3.0, theme::ui(Color32::from_rgb(52, 52, 55)));
                    }
                }
                let col = if printed > 0 { Color32::from_rgb(10, 100, 200) } else if decision == 1 { theme::GREEN } else if decision == 2 { theme::RED } else { Color32::TRANSPARENT };
                let sel = self.cur == Some(u);
                ui.painter().rect_stroke(r, 3.0, egui::Stroke::new(if sel { 2.5 } else { 1.5 }, if sel { theme::ACCENT } else { col }), egui::StrokeKind::Outside);
                if num > 0 {
                    ui.painter().text(r.min + vec2(3.0, 2.0), Align2::LEFT_TOP, format!("{num}"), FontId::proportional(11.0), Color32::WHITE);
                }
                if resp.clicked() {
                    self.cur = Some(u);
                }
            }
        });
    }

    fn big_buttons(&mut self, ui: &mut egui::Ui) {
        let cur = self.cur;
        let cap = self.sheet_capacity().max(1);
        let q = self.pending_copies();
        let filled = if q == 0 { 0 } else if q % cap == 0 { cap } else { q % cap };
        let qty = cur.and_then(|u| self.project.get(u)).map_or(1, |m| m.qty);
        let h = 84.0;
        ui.horizontal(|ui| {
            let w = (ui.available_width() - 4.0 * 10.0) / 5.0;
            if self.big_button(ui, vec2(w, h), "Approve", theme::GREEN, cur.is_some()) {
                if let Some(u) = cur {
                    self.approve(u);
                }
            }
            if self.big_button(ui, vec2(w, h), "Skip", theme::RED, cur.is_some()) {
                if let Some(u) = cur {
                    self.skip(u);
                }
            }
            let (rect, _) = ui.allocate_exact_size(vec2(w, h), Sense::hover());
            ui.painter().rect_filled(rect, 12.0, theme::bg());
            let third = rect.width() / 3.0;
            let minus = Rect::from_min_size(rect.min, vec2(third, h));
            let plus = Rect::from_min_size(rect.min + vec2(2.0 * third, 0.0), vec2(third, h));
            ui.painter().text(rect.center(), Align2::CENTER_CENTER, format!("{qty}"), FontId::proportional(36.0), theme::text());
            ui.painter().text(minus.center(), Align2::CENTER_CENTER, "−", FontId::proportional(40.0), theme::text());
            ui.painter().text(plus.center(), Align2::CENTER_CENTER, "+", FontId::proportional(40.0), theme::text());
            if ui.interact(minus, ui.scope_id().with("big_minus"), Sense::click()).clicked() {
                if let Some(u) = cur {
                    self.set_copies(u, qty.saturating_sub(1));
                }
            }
            if ui.interact(plus, ui.scope_id().with("big_plus"), Sense::click()).clicked() {
                if let Some(u) = cur {
                    self.set_copies(u, qty + 1);
                }
            }
            let busy = self.printing();
            if self.big_button(ui, vec2(w, h), if busy { "Printing…" } else { "Print" }, theme::ACCENT, !busy && q > 0) {
                self.print_now();
            }
            let (rect, _) = ui.allocate_exact_size(vec2(w, h), Sense::hover());
            ui.painter().rect_filled(rect, 12.0, theme::bg());
            ui.painter().text(rect.center() - vec2(0.0, 12.0), Align2::CENTER_CENTER, format!("{filled} of {cap}"), FontId::proportional(30.0), theme::text());
            ui.painter().text(rect.center() + vec2(0.0, 24.0), Align2::CENTER_CENTER, "slots on this sheet", FontId::proportional(13.0), theme::text_dim());
        });
    }

    fn live_side(&mut self, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            ui.set_width(ui.available_width());
            // Go to a guest number.
            ui.horizontal(|ui| {
                let r = ui.add(egui::TextEdit::singleline(&mut self.event.jump).desired_width(120.0).hint_text("Go to number"));
                if (r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter))) || ui.button("Go").clicked() {
                    self.jump_to_number();
                }
            });
            ui.add_space(8.0);

            // Sheet filling.
            let cap = self.sheet_capacity().max(1);
            let q = self.pending_copies();
            let filled = if q == 0 { 0 } else if q % cap == 0 { cap } else { q % cap };
            let sheet_no = self.sheets_used() + 1 + q.saturating_sub(1) / cap;
            ui.label(RichText::new(format!("Sheet {sheet_no}: {filled} of {cap} slots")).size(15.0).strong());
            let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 14.0), Sense::hover());
            ui.painter().rect_filled(r, 7.0, theme::bg());
            let f = if q > 0 && q % cap == 0 { 1.0 } else { (q % cap) as f32 / cap as f32 };
            ui.painter().rect_filled(Rect::from_min_size(r.min, vec2(r.width() * f, r.height())), 7.0, theme::GREEN);
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                let busy = self.printing();
                let on = !busy && q > 0;
                if ui.add_enabled(on, egui::Button::new(RichText::new(if busy { "Printing…" } else { "Print now" }).color(Color32::WHITE)).fill(theme::ACCENT).min_size(vec2(110.0, 30.0))).on_hover_text("P").clicked() {
                    self.print_now();
                }
                let mut a = self.project.auto_print;
                if ui.checkbox(&mut a, "Auto").on_hover_text("Print automatically when a sheet is full").changed() {
                    self.project.auto_print = a;
                    self.event_saved("Auto print");
                }
            });
            if let Some(j) = &self.layout.job {
                let (d, t) = (j.done_count(), j.total_count());
                ui.add(egui::ProgressBar::new(d as f32 / t.max(1) as f32).desired_width(ui.available_width()).text(format!("{} {d} of {t}", j.what)));
            }
            if let Some(h) = &self.event.hub {
                for (name, jobs, d, t) in h.status() {
                    ui.add(egui::ProgressBar::new(d as f32 / t.max(1) as f32).desired_width(ui.available_width()).text(format!("{name}: {d} of {t}{}", if jobs > 1 { format!(" (+{} waiting)", jobs - 1) } else { String::new() })));
                }
            }
            ui.add_space(10.0);

            // Paper.
            match self.paper_left() {
                Some(l) => {
                    let col = if l <= 0 { theme::RED } else if l <= 5 { Color32::from_rgb(220, 150, 30) } else { theme::text() };
                    ui.label(RichText::new(format!("Paper: {l} sheets left")).color(col).strong());
                }
                None => widgets::dim_text(ui, "Paper is not counted (set it on the setup card)"),
            }
            ui.horizontal(|ui| {
                ui.add(egui::DragValue::new(&mut self.event.reload).range(1..=2000));
                if ui.button("+ Reload").on_hover_text("Adds this many sheets to what is loaded").clicked() {
                    let n = self.event.reload;
                    self.project.ev.paper_loaded += n;
                    if self.event.paused.as_deref().is_some_and(|m| m.starts_with("Out of paper")) {
                        self.event.paused = None;
                    }
                    self.event_saved("Reload paper");
                }
            });
            if self.project.ev.show_price && self.project.ev.price > 0.0 {
                let printed: u32 = self.project.magnets.iter().filter(|m| m.printed_n > 0).map(|m| m.qty).sum();
                ui.add_space(6.0);
                ui.label(format!("Total: {:.2}", self.project.ev.price * printed as f32));
            }
            ui.add_space(10.0);
            self.side_extras(ui);
            self.waiting_list(ui);
        });
    }

    /// Printed but not collected yet, the longest wait first.
    fn waiting_list(&mut self, ui: &mut egui::Ui) {
        let now = project::unix_secs();
        let mut rows: Vec<(u64, u32, String, u64)> = self.project.magnets.iter().filter(|m| m.printed_n > 0 && !m.collected).map(|m| (m.uid, m.num, m.stem(), m.printed_at)).collect();
        rows.sort_by_key(|r| r.3);
        ui.label(RichText::new(format!("Waiting for pickup ({})", rows.len())).strong());
        if rows.is_empty() {
            widgets::dim_text(ui, "Printed magnets appear here until the guest has them");
        }
        let mut collect = None;
        let mut again = None;
        let mut sheet = None;
        for (u, num, name, at) in rows.iter().take(40) {
            ui.horizontal(|ui| {
                if ui.add(egui::Button::new(RichText::new(format!("{num}")).strong()).min_size(vec2(38.0, 24.0))).on_hover_text(name.clone()).clicked() {
                    self.cur = Some(*u);
                }
                widgets::dim_text(ui, format!("{} min", now.saturating_sub(*at) / 60));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.small_button("Got it").on_hover_text("The guest has collected it").clicked() {
                        collect = Some(*u);
                    }
                    if ui.small_button("Reprint").on_hover_text("Reprint this magnet").clicked() {
                        again = Some(*u);
                    }
                    if ui.small_button("Sheet").on_hover_text("Reprint the whole sheet it was on").clicked() {
                        sheet = Some(*at);
                    }
                });
            });
        }
        if let Some(u) = collect {
            if let Some(m) = self.project.get_mut(u) {
                m.collected = true;
            }
            self.event_saved("Collected");
        }
        if let Some(u) = again {
            self.reprint(vec![u]);
        }
        if let Some(at) = sheet {
            let uids: Vec<u64> = self.project.magnets.iter().filter(|m| m.printed_at == at && m.printed_n > 0).map(|m| m.uid).collect();
            self.reprint(uids);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn smiling_open_eyed_photos_score_higher() {
        let mut a = tseva_cull::analyze(&image::DynamicImage::new_rgb8(64, 64));
        a.faces = 1;
        a.smiling = 1;
        a.eyes_closed = 0;
        let mut b = a;
        b.smiling = 0;
        b.eyes_closed = 1;
        assert!(quality(&a) > quality(&b));
    }
}
