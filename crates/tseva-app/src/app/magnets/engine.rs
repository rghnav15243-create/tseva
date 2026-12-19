//! Background work for the Magnets tab: decoding the (edited) photos, drawing previews and
//! measuring photos (faces, sharpness, brightness). The UI thread only queues work and picks
//! up finished pictures; it never decodes anything.

use std::collections::{HashMap, HashSet};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex, OnceLock};

use image::{DynamicImage, RgbImage, RgbaImage};

use super::project::PhotoKey;
use super::render::{self, Part, Quality, Spec};

/// Long edges of the three cache tiers: grid tiles, medium previews, the crop editor.
const TIER_EDGE: [u32; 3] = [480, 960, 1500];
const TIER_CAP: [usize; 3] = [700, 120, 10];

/// A decoded photo with its edits applied.
pub struct Photo {
    pub img: RgbImage,
    /// Pixel size of the full-resolution result (for the "enough pixels for this size" check).
    pub full: (u32, u32),
}

/// What the measuring found in a photo.
#[derive(Clone, Debug, PartialEq)]
pub struct Analysis {
    /// Faces as boxes x, y, w, h (0..1 of the unturned photo).
    pub faces: Vec<[f32; 4]>,
    /// Faces were searched for (the models were loaded).
    pub faces_known: bool,
    pub detail: f32,
    pub luma: f32,
    pub full: (u32, u32),
    /// Share of the pixels that are blown out (all channels 250 or more), 0..1.
    pub clipped: f32,
}

pub fn tier_of(edge: u32) -> usize {
    TIER_EDGE.iter().position(|&e| edge <= e).unwrap_or(2)
}

/// Decodes `key` with its edits at (at most) `edge` pixels on the long side.
pub fn load_photo(key: &PhotoKey, edge: u32) -> Result<Photo, String> {
    let params = if key.edit.is_empty() { tseva_develop::Params::default() } else { tseva_develop::Params::from_text(&key.edit) };
    let path = std::path::Path::new(&key.path);
    let lin = tseva_develop::load_edit(path, edge, &params).map_err(|e| e.to_string())?;
    let (w, h) = tseva_develop::output_size(&lin, &params);
    let mut buf = vec![0u8; (w * h * 4) as usize];
    tseva_develop::render(&lin, &params, &mut buf);
    let mut rgb = Vec::with_capacity((w * h * 3) as usize);
    for p in buf.chunks_exact(4) {
        rgb.extend_from_slice(&p[..3]);
    }
    let img = RgbImage::from_raw(w, h, rgb).ok_or("bad size")?;
    let scale = if lin.full_long > 0 { lin.full_long as f32 / lin.width.max(lin.height) as f32 } else { 1.0 };
    Ok(Photo { full: (((w as f32 * scale) as u32).max(w), ((h as f32 * scale) as u32).max(h)), img })
}

fn shrink(p: &Photo, edge: u32) -> Photo {
    let long = p.img.width().max(p.img.height());
    if long <= edge {
        return Photo { img: p.img.clone(), full: p.full };
    }
    let s = edge as f32 / long as f32;
    let (w, h) = (((p.img.width() as f32 * s) as u32).max(1), ((p.img.height() as f32 * s) as u32).max(1));
    Photo { img: image::imageops::thumbnail(&p.img, w, h), full: p.full }
}

#[derive(Default)]
struct Tier {
    map: HashMap<PhotoKey, (Arc<Photo>, u64)>,
}

#[derive(Default)]
pub struct PhotoCache {
    tiers: Mutex<[Tier; 3]>,
    tick: Mutex<u64>,
    loading: Mutex<HashMap<PhotoKey, Arc<Mutex<()>>>>,
}

impl PhotoCache {
    fn find(&self, key: &PhotoKey, tier: usize) -> Option<Arc<Photo>> {
        let mut t = self.tiers.lock().unwrap_or_else(|e| e.into_inner());
        let mut tick = self.tick.lock().unwrap_or_else(|e| e.into_inner());
        *tick += 1;
        // A bigger tier also serves a smaller request, but only exact tiers are preferred.
        for i in tier..3 {
            if let Some(e) = t[i].map.get_mut(key) {
                e.1 = *tick;
                return Some(e.0.clone());
            }
        }
        None
    }

    fn put(&self, key: &PhotoKey, tier: usize, p: Arc<Photo>) {
        let mut t = self.tiers.lock().unwrap_or_else(|e| e.into_inner());
        let tick = *self.tick.lock().unwrap_or_else(|e| e.into_inner());
        t[tier].map.insert(key.clone(), (p, tick));
        if t[tier].map.len() > TIER_CAP[tier] {
            let oldest = t[tier].map.iter().min_by_key(|(_, v)| v.1).map(|(k, _)| k.clone());
            if let Some(k) = oldest {
                t[tier].map.remove(&k);
            }
        }
    }

    /// A photo at least as large as tier `tier` (decoded once, whoever asks first).
    pub fn get(&self, key: &PhotoKey, tier: usize) -> Result<Arc<Photo>, String> {
        if let Some(p) = self.find(key, tier) {
            return Ok(p);
        }
        let lock = self.loading.lock().unwrap_or_else(|e| e.into_inner()).entry(key.clone()).or_default().clone();
        let _g = lock.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(p) = self.find(key, tier) {
            return Ok(p);
        }
        let want = tier.max(1);
        let big = Arc::new(load_photo(key, TIER_EDGE[want])?);
        self.put(key, want, big.clone());
        if want == 2 {
            self.put(key, 1, Arc::new(shrink(&big, TIER_EDGE[1])));
        }
        let small = Arc::new(shrink(&big, TIER_EDGE[0]));
        self.put(key, 0, small.clone());
        self.loading.lock().unwrap_or_else(|e| e.into_inner()).remove(key);
        Ok(if tier == 0 { small } else { big })
    }

}

pub enum Task {
    /// Draw a magnet (or its parts) at `px`; `photo` None = no picture.
    Render { slot: u64, rev: u64, spec: Box<Spec>, photo: Option<PhotoKey>, px: (u32, u32), parts: Vec<Part> },
    Analyse { uid: u64, photo: PhotoKey },
    /// The photo itself for the crop editor.
    Load { photo: PhotoKey },
}

pub enum Out {
    Rendered { slot: u64, rev: u64, imgs: Vec<RgbaImage> },
    Analysed { uid: u64, photo: PhotoKey, a: Analysis },
    Loaded { photo: PhotoKey, img: Arc<Photo> },
    Failed { slot: u64, uid: u64, msg: String },
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Prio {
    Editor = 0,
    Grid = 1,
    Background = 2,
}

struct Entry {
    prio: Prio,
    seq: u64,
    task: Task,
}

#[derive(Default)]
struct Queue {
    tasks: Vec<Entry>,
    seq: u64,
    inflight: HashSet<(u64, u64)>,
}

struct Shared {
    q: Mutex<Queue>,
    cv: Condvar,
    cache: PhotoCache,
    models: Arc<OnceLock<Option<Arc<tseva_ai::Models>>>>,
}

pub struct Engine {
    shared: Arc<Shared>,
    rx: Receiver<Out>,
}

fn identity(t: &Task) -> Option<(u64, u64)> {
    match t {
        Task::Render { slot, rev, .. } => Some((*slot, *rev)),
        _ => None,
    }
}

impl Engine {
    pub fn new(ctx: eframe::egui::Context, models: Arc<OnceLock<Option<Arc<tseva_ai::Models>>>>) -> Self {
        let shared = Arc::new(Shared { q: Default::default(), cv: Condvar::new(), cache: PhotoCache::default(), models });
        let (tx, rx) = channel();
        let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).saturating_sub(1).clamp(2, 6);
        for i in 0..threads {
            let (sh, tx, ctx) = (shared.clone(), tx.clone(), ctx.clone());
            std::thread::Builder::new().name(format!("tseva-magnets-{i}")).spawn(move || worker(sh, tx, ctx)).expect("spawn magnet worker");
        }
        Self { shared, rx }
    }

    pub fn poll(&self) -> Vec<Out> {
        self.rx.try_iter().collect()
    }

    pub fn push(&self, prio: Prio, task: Task) {
        let mut q = self.shared.q.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(id) = identity(&task) {
            // A newer request for the same picture replaces an older one still waiting.
            q.tasks.retain(|e| identity(&e.task).is_none_or(|i| i.0 != id.0));
        }
        q.seq += 1;
        let seq = q.seq;
        q.tasks.push(Entry { prio, seq, task });
        drop(q);
        self.shared.cv.notify_one();
    }

    /// Drops waiting grid renders for slots that are no longer wanted; returns them.
    pub fn retain_grid(&self, wanted: &HashSet<u64>) -> Vec<u64> {
        let mut q = self.shared.q.lock().unwrap_or_else(|e| e.into_inner());
        let mut dropped = Vec::new();
        q.tasks.retain(|e| {
            let keep = e.prio != Prio::Grid || identity(&e.task).is_none_or(|i| wanted.contains(&i.0));
            if !keep {
                dropped.extend(identity(&e.task).map(|i| i.0));
            }
            keep
        });
        dropped
    }

    pub fn pending(&self) -> usize {
        let q = self.shared.q.lock().unwrap_or_else(|e| e.into_inner());
        q.tasks.len() + q.inflight.len()
    }
}

fn worker(sh: Arc<Shared>, tx: Sender<Out>, ctx: eframe::egui::Context) {
    loop {
        let (task, id) = {
            let mut q = sh.q.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                let best = q.tasks.iter().enumerate().min_by_key(|(_, e)| (e.prio, e.seq)).map(|(i, _)| i);
                if let Some(i) = best {
                    let e = q.tasks.remove(i);
                    let id = identity(&e.task);
                    if let Some(id) = id {
                        q.inflight.insert(id);
                    }
                    break (e.task, id);
                }
                q = sh.cv.wait(q).unwrap_or_else(|e| e.into_inner());
            }
        };
        let out = run(&sh, task);
        if let Some(id) = id {
            sh.q.lock().unwrap_or_else(|e| e.into_inner()).inflight.remove(&id);
        }
        if let Some(o) = out {
            if tx.send(o).is_err() {
                return;
            }
            ctx.request_repaint();
        }
    }
}

/// The cache tier a render needs, from the photo area's size in pixels and the zoom.
fn tier_for(spec: &Spec, px: (u32, u32)) -> usize {
    let (_, _, aw, ah) = spec.photo_rect();
    let b = if spec.with_bleed { 2.0 * spec.bleed } else { 0.0 };
    let k = px.0 as f32 / (spec.size.0 + b).max(1.0);
    let need = (aw.max(ah) * k) * spec.crop.zoom.max(1.0) * 1.4;
    tier_of(need as u32)
}

fn run(sh: &Shared, task: Task) -> Option<Out> {
    match task {
        Task::Render { slot, rev, spec, photo, px, parts } => {
            let ph = match &photo {
                Some(k) => match sh.cache.get(k, tier_for(&spec, px)) {
                    Ok(p) => Some(p),
                    Err(msg) => return Some(Out::Failed { slot, uid: 0, msg }),
                },
                None => None,
            };
            let imgs = parts
                .iter()
                .map(|&part| {
                    let s = Spec { part, ..(*spec).clone() };
                    render::render(&s, ph.as_ref().map(|p| &p.img), px.0, px.1, Quality::Fast)
                })
                .collect();
            Some(Out::Rendered { slot, rev, imgs })
        }
        Task::Analyse { uid, photo } => match sh.cache.get(&photo, 1) {
            Ok(p) => Some(Out::Analysed { uid, a: analyse(sh, &p), photo }),
            Err(msg) => Some(Out::Failed { slot: 0, uid, msg }),
        },
        Task::Load { photo } => match sh.cache.get(&photo, 2) {
            Ok(img) => Some(Out::Loaded { photo, img }),
            Err(_) => None,
        },
    }
}

fn analyse(sh: &Shared, p: &Photo) -> Analysis {
    let a = tseva_cull::analyze(&DynamicImage::ImageRgb8(p.img.clone()));
    let (w, h) = (p.img.width() as f32, p.img.height() as f32);
    let (faces, faces_known) = match sh.models.get() {
        Some(Some(m)) => match m.faces(&p.img) {
            Ok(f) => (f.iter().map(|f| [f.bbox.x / w, f.bbox.y / h, f.bbox.w / w, f.bbox.h / h]).collect(), true),
            Err(_) => (Vec::new(), true),
        },
        // No models installed: nothing to wait for.
        Some(None) => (Vec::new(), true),
        None => (Vec::new(), false),
    };
    Analysis { faces, faces_known, detail: a.detail, luma: a.mean_luma, full: p.full, clipped: clipped_share(&p.img) }
}

/// Share of pixels with all three channels at 250 or more (every 2nd pixel is looked at).
pub fn clipped_share(img: &RgbImage) -> f32 {
    let (mut n, mut hot) = (0u32, 0u32);
    for p in img.pixels().step_by(2) {
        n += 1;
        if p[0] >= 250 && p[1] >= 250 && p[2] >= 250 {
            hot += 1;
        }
    }
    if n == 0 { 0.0 } else { hot as f32 / n as f32 }
}

/// Full-quality art for export and print: decodes only as much of the photo as the size needs.
pub fn render_full(spec: &Spec, photo: Option<&PhotoKey>, w_px: u32, h_px: u32) -> Result<RgbImage, String> {
    let img = match photo {
        Some(key) => {
            let (_, _, aw, ah) = spec.photo_rect();
            let b = if spec.with_bleed { 2.0 * spec.bleed } else { 0.0 };
            let k = w_px as f32 / (spec.size.0 + b).max(1.0);
            let edge = ((aw.max(ah) * k) * spec.crop.zoom.max(1.0) * 1.5).clamp(900.0, 6000.0) as u32;
            let p = load_photo(key, edge)?;
            render::render(spec, Some(&p.img), w_px, h_px, Quality::Best)
        }
        None => render::render(spec, None, w_px, h_px, Quality::Best),
    };
    Ok(render::flatten(&img, spec.bg))
}
