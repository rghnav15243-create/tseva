//! Background image loading. The UI thread never decodes anything: it says what it
//! wants each frame, and worker threads deliver pixels as they finish.

use std::collections::{HashSet, VecDeque};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex};

use image::RgbaImage;
use tseva_preview::{Source, ThumbCache};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    /// Grid thumbnail (disk-cached).
    Thumb,
    /// Screen-size preview for the loupe.
    Display,
    /// Full-resolution preview for 1:1 zoom.
    Full,
    /// Mid-size preview (TILE_EDGE) for the many small tiles of the Survey view.
    Tile,
}

/// Long edge of Survey tile previews: sharp enough for a tile, a fifth of a Display's memory.
pub const TILE_EDGE: u32 = 1400;

struct Job {
    id: i64,
    kind: Kind,
    src: Source,
}

pub struct Done {
    pub id: i64,
    pub kind: Kind,
    pub result: Result<RgbaImage, String>,
}

type Queue = Arc<(Mutex<VecDeque<Job>>, Condvar)>;

pub struct Loader {
    queue: Queue,
    rx: Receiver<Done>,
    in_flight: HashSet<(i64, Kind)>,
}

impl Loader {
    pub fn new(ctx: eframe::egui::Context, cache: Arc<ThumbCache>, display_edge: u32) -> Self {
        let queue: Queue = Arc::new((Mutex::new(VecDeque::new()), Condvar::new()));
        let (tx, rx) = channel();
        // Leave a core for the UI.
        let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).saturating_sub(1).max(2);
        for i in 0..threads {
            let queue = queue.clone();
            let tx: Sender<Done> = tx.clone();
            let ctx = ctx.clone();
            let cache = cache.clone();
            std::thread::Builder::new()
                .name(format!("tseva-loader-{i}"))
                .spawn(move || worker(queue, tx, ctx, cache, display_edge))
                .expect("spawn loader thread");
        }
        Self { queue, rx, in_flight: HashSet::new() }
    }

    /// Finished work since the last call.
    pub fn poll(&mut self) -> Vec<Done> {
        let done: Vec<Done> = self.rx.try_iter().collect();
        for d in &done {
            self.in_flight.remove(&(d.id, d.kind));
        }
        done
    }

    /// Replaces all queued thumbnail jobs with `wanted` (most important first).
    /// Thumbnails that scrolled out of view are dropped before they're decoded.
    pub fn want_thumbs(&mut self, wanted: impl IntoIterator<Item = (i64, Source)>) {
        let (lock, cvar) = &*self.queue;
        let mut q = lock.lock().unwrap();
        let in_flight = &mut self.in_flight;
        q.retain(|j| {
            let keep = j.kind != Kind::Thumb;
            if !keep {
                in_flight.remove(&(j.id, j.kind));
            }
            keep
        });
        let mut added = false;
        for (id, src) in wanted {
            if in_flight.insert((id, Kind::Thumb)) {
                q.push_back(Job { id, kind: Kind::Thumb, src });
                added = true;
            }
        }
        if added {
            cvar.notify_all();
        }
    }

    /// Queues a loupe image ahead of thumbnails. `urgent` puts it at the very front.
    pub fn want(&mut self, id: i64, kind: Kind, src: Source, urgent: bool) {
        if !self.in_flight.insert((id, kind)) {
            return;
        }
        let (lock, cvar) = &*self.queue;
        let mut q = lock.lock().unwrap();
        let job = Job { id, kind, src };
        if urgent {
            q.push_front(job);
        } else {
            let pos = q.iter().position(|j| j.kind == Kind::Thumb).unwrap_or(q.len());
            q.insert(pos, job);
        }
        cvar.notify_one();
    }
}

fn worker(queue: Queue, tx: Sender<Done>, ctx: eframe::egui::Context, cache: Arc<ThumbCache>, display_edge: u32) {
    let (lock, cvar) = &*queue;
    loop {
        let job = {
            let mut q = lock.lock().unwrap();
            loop {
                if let Some(j) = q.pop_front() {
                    break j;
                }
                q = cvar.wait(q).unwrap();
            }
        };
        let result = match job.kind {
            Kind::Thumb => cache.get(&job.src).map(|(img, _)| img),
            Kind::Display => tseva_preview::load_display(&job.src, display_edge),
            Kind::Full => tseva_preview::load_full(&job.src),
            Kind::Tile => tseva_preview::load_display(&job.src, TILE_EDGE),
        }
        .map_err(|e| e.to_string());
        if tx.send(Done { id: job.id, kind: job.kind, result }).is_err() {
            return; // UI closed
        }
        ctx.request_repaint();
    }
}
