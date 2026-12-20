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

/// Each edited photo's settings, so View shows the edit rather than the camera's JPEG.
pub type Edits = Arc<std::sync::RwLock<std::collections::HashMap<i64, String>>>;

pub struct Loader {
    queue: Queue,
    rx: Receiver<Done>,
    in_flight: HashSet<(i64, Kind)>,
    pub edits: Edits,
}

impl Loader {
    pub fn new(ctx: eframe::egui::Context, cache: Arc<ThumbCache>, display_edge: u32) -> Self {
        let queue: Queue = Arc::new((Mutex::new(VecDeque::new()), Condvar::new()));
        let (tx, rx) = channel();
        let edits: Edits = Default::default();
        // Leave a core for the UI.
        let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).saturating_sub(1).max(2);
        for i in 0..threads {
            let queue = queue.clone();
            let tx: Sender<Done> = tx.clone();
            let ctx = ctx.clone();
            let cache = cache.clone();
            let edits = edits.clone();
            std::thread::Builder::new()
                .name(format!("tseva-loader-{i}"))
                .spawn(move || worker(queue, tx, ctx, cache, display_edge, edits))
                .expect("spawn loader thread");
        }
        Self { queue, rx, in_flight: HashSet::new(), edits }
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

/// The photo rendered from the RAW with `edit` (or default settings), long side at most
/// `edge` (0 = full size).
fn rendered(src: &Source, edit: Option<&str>, edge: u32) -> Result<image::RgbaImage, String> {
    let p = edit.map(tseva_develop::Params::from_text).unwrap_or_default();
    let img = tseva_develop::load(&src.path, edge).map_err(|e| e.to_string())?;
    let (w, h) = tseva_develop::output_size(&img, &p);
    let mut buf = vec![0u8; (w * h * 4) as usize];
    tseva_develop::render(&img, &p, &mut buf);
    image::RgbaImage::from_raw(w, h, buf).ok_or_else(|| "render".to_string())
}

fn is_raw(src: &Source) -> bool {
    src.path.extension().and_then(|e| e.to_str()).is_some_and(tseva_raw::is_raw_extension)
}

fn worker(queue: Queue, tx: Sender<Done>, ctx: eframe::egui::Context, cache: Arc<ThumbCache>, display_edge: u32, edits: Edits) {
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
        let edit = match job.kind {
            Kind::Thumb => None,
            _ => edits.read().ok().and_then(|m| m.get(&job.id).cloned()),
        };
        let result = match (job.kind, edit) {
            (Kind::Thumb, _) => cache.get(&job.src).map(|(img, _)| img).map_err(|e| e.to_string()),
            // Edited: rendered from the RAW with the edit, like Edit shows it.
            (Kind::Display, Some(e)) => rendered(&job.src, Some(&e), display_edge),
            (Kind::Tile, Some(e)) => rendered(&job.src, Some(&e), TILE_EDGE),
            // Zoomed in: the RAW's own pixels, not the camera's JPEG.
            (Kind::Full, e) if is_raw(&job.src) => rendered(&job.src, e.as_deref(), 0),
            (Kind::Display, None) => tseva_preview::load_display(&job.src, display_edge).map_err(|e| e.to_string()),
            (Kind::Tile, None) => tseva_preview::load_display(&job.src, TILE_EDGE).map_err(|e| e.to_string()),
            (Kind::Full, _) => tseva_preview::load_full(&job.src).map_err(|e| e.to_string()),
        };
        if tx.send(Done { id: job.id, kind: job.kind, result }).is_err() {
            return; // UI closed
        }
        ctx.request_repaint();
    }
}
