//! AI masks: Subject and People come from models (run by the app through `set_segmenter`),
//! Sky from TSEVA's own detector. Each result is made once per image, then its edges are
//! sharpened against the photo with a guided filter, so hair and branches follow the photo
//! rather than the model's coarse grid.

use crate::{render, Grid, Linear, Params};
use std::sync::{Arc, Mutex, OnceLock};

/// Subject, People, Sky, Animals (birds and other animals), then the Landscape kinds (from a
/// panoptic segmentation model; its Sky is separate from TSEVA's own Sky detector).
pub const AI_KINDS: [&str; N_KINDS] = ["Subject", "People", "Sky", "Animals", "Sky", "Water", "Vegetation", "Mountains", "Natural Ground", "Artificial Ground", "Architecture"];
pub(crate) const N_KINDS: usize = 11;
/// The first Landscape kind; the seven kinds follow in `tseva_ai::LANDSCAPE_KINDS` order.
pub const LANDSCAPE_FIRST: u8 = 4;

/// (RGB8 image, width, height) → one map (width, height, 0..1) per Landscape kind.
pub type LandscapeModel = Box<dyn Fn(&[u8], u32, u32) -> Option<Vec<(usize, usize, Vec<f32>)>> + Send + Sync>;
/// (RGB8 image, width, height, box x0 y0 x1 y1 in its pixels) → a w×h map of the object.
pub type ObjectSegmenter = Box<dyn Fn(&[u8], u32, u32, [f32; 4]) -> Option<Vec<f32>> + Send + Sync>;

static LANDSCAPE: OnceLock<LandscapeModel> = OnceLock::new();
static OBJECTS: OnceLock<ObjectSegmenter> = OnceLock::new();

/// Registers the Landscape model runner (once, at startup).
pub fn set_landscape_model(f: LandscapeModel) {
    let _ = LANDSCAPE.set(f);
}

/// Registers the Objects runner (SAM; once, at startup).
pub fn set_object_segmenter(f: ObjectSegmenter) {
    let _ = OBJECTS.set(f);
}

type ObjectCache = Mutex<std::collections::HashMap<String, Option<Arc<Grid>>>>;
/// Objects masks made so far, by photo and box (shared by every size of a photo).
static OBJECT_CACHE: OnceLock<ObjectCache> = OnceLock::new();

/// (RGB8 image, width, height, kind 0 subject / 1 people) → maps (width, height, 0..1):
/// one for the subject, one per person for people.
pub type Segmenter = Box<dyn Fn(&[u8], u32, u32, u8) -> Option<Vec<(usize, usize, Vec<f32>)>> + Send + Sync>;

/// A person the People mask found. Positions are photo fractions.
#[derive(Clone)]
pub struct Person {
    /// Middle of the person (weighted by the map): how a removed person is remembered.
    pub centre: [f32; 2],
    /// Left, top, right, bottom.
    pub bbox: [f32; 4],
    map: Grid,
}

/// Per-image AI state besides the finished masks: the people, the edge guide, and the last
/// People mask made without some people.
#[derive(Default)]
pub(crate) struct AiExtra {
    /// The people (kind 1) and animals (kind 3) found, one each.
    found: [OnceLock<Vec<Person>>; 4],
    /// Which one is where (index, 255 for none), on the maps' grid: for colouring each one.
    labels: [OnceLock<(usize, usize, Vec<u8>)>; 4],
    guide: OnceLock<(Vec<u8>, usize, usize)>,
    cut: Mutex<Option<(u8, Vec<usize>, Arc<Grid>)>>,
}

/// Colours for telling found people or animals apart (overlay and list).
pub const INDIVIDUAL_COLORS: [[f32; 3]; 8] = [
    [1.0, 0.27, 0.23],
    [0.2, 0.6, 1.0],
    [1.0, 0.8, 0.0],
    [0.2, 0.85, 0.4],
    [0.75, 0.35, 1.0],
    [1.0, 0.55, 0.1],
    [0.1, 0.85, 0.85],
    [1.0, 0.4, 0.7],
];

/// The person a remembered point means: the nearest centre, if close enough.
fn person_at(people: &[Person], p: [f32; 2]) -> Option<usize> {
    people
        .iter()
        .enumerate()
        .map(|(i, q)| (i, (q.centre[0] - p[0]).powi(2) + (q.centre[1] - p[1]).powi(2)))
        .filter(|(_, d)| *d < 0.08 * 0.08)
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(i, _)| i)
}

static SEGMENTER: OnceLock<Segmenter> = OnceLock::new();

/// Registers the model runner (once, at startup).
pub fn set_segmenter(f: Segmenter) {
    let _ = SEGMENTER.set(f);
}

thread_local! {
    static NO_WAIT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub(crate) fn no_wait() -> bool {
    NO_WAIT.with(|c| c.get())
}

/// Interactive renders on this thread skip AI masks that aren't ready yet instead of waiting
/// (the app computes them in the background and re-renders).
pub fn set_ai_no_wait(on: bool) {
    NO_WAIT.with(|c| c.set(on));
}

impl Person {
    /// Brush dabs covering this one (a little bigger than its outline), for Generative
    /// Remove. `aw`, `ah`: the photo's width and height as fractions of its long side.
    pub fn dabs(&self, aw: f32, ah: f32) -> Vec<crate::Dab> {
        let (w, h) = (self.map.w, self.map.h);
        // About 40 dabs across the person.
        let bw = ((self.bbox[2] - self.bbox[0]) * w as f32).max((self.bbox[3] - self.bbox[1]) * h as f32);
        let step = ((bw / 40.0).round() as usize).max(1);
        let r = step as f32 * 1.6 / w as f32 * aw;
        let mut out = Vec::new();
        for y in (0..h).step_by(step) {
            for x in (0..w).step_by(step) {
                // Anything of the person near this cell (the outline, grown a little).
                let mut v = 0f32;
                for yy in y.saturating_sub(step)..(y + step + 1).min(h) {
                    for xx in x.saturating_sub(step)..(x + step + 1).min(w) {
                        v = v.max(self.map.data[yy * w + xx]);
                    }
                }
                if v > 0.3 {
                    out.push(crate::Dab { x: (x as f32 + 0.5) / w as f32, y: (y as f32 + 0.5) / h as f32, r: r.max(0.002 * aw.max(ah)), flow: 1.0, density: 1.0, erase: false, auto: false });
                }
            }
        }
        out
    }
}

impl Linear {
    /// The Objects mask for a box (or click) in photo fractions: None while it's being made.
    pub(crate) fn object_mask(&self, a: [f32; 2], b: [f32; 2]) -> Option<Arc<Grid>> {
        let key = object_key(self, a, b);
        let cache = OBJECT_CACHE.get_or_init(Default::default);
        if let Some(g) = cache.lock().ok()?.get(&key) {
            return g.clone();
        }
        if NO_WAIT.with(|c| c.get()) {
            return None;
        }
        self.prepare_object(a, b);
        cache.lock().ok()?.get(&key).cloned().flatten()
    }

    /// True once the Objects mask for this box is made (or can't be).
    pub fn object_ready(&self, a: [f32; 2], b: [f32; 2]) -> bool {
        OBJECT_CACHE.get_or_init(Default::default).lock().is_ok_and(|c| c.contains_key(&object_key(self, a, b)))
    }

    /// Makes the Objects mask for this box now (for a background thread), or reads it from disk.
    pub fn prepare_object(&self, a: [f32; 2], b: [f32; 2]) {
        let key = object_key(self, a, b);
        let cache = OBJECT_CACHE.get_or_init(Default::default);
        if cache.lock().is_ok_and(|c| c.contains_key(&key)) {
            return;
        }
        let path = crate::ai_file(self, &format!("obj-{key}"));
        let g = match path.as_ref().and_then(|p| read_maps(p)) {
            Some((g, _)) => Some(g),
            None => {
                let (rgb, w, h) = display(self, 1024);
                let bx = [a[0] * w as f32, a[1] * h as f32, b[0] * w as f32, b[1] * h as f32];
                let g = OBJECTS.get().and_then(|f| f(&rgb, w as u32, h as u32, bx)).map(|v| Grid { w, h, data: v });
                let g = g.map(|g| if g.data.iter().any(|v| *v > 0.05) { self.refined(&g) } else { g });
                if let (Some(g), Some(p)) = (&g, &path) {
                    write_maps(p, g, &[]);
                }
                g
            }
        };
        if let Ok(mut c) = cache.lock() {
            c.insert(key, g.map(Arc::new));
        }
    }

    /// The AI mask `kind` for this image (computed on first use; None if it can't be made).
    pub(crate) fn ai_mask(&self, kind: u8) -> Option<&Grid> {
        let cell = self.ai.get(kind as usize)?;
        if NO_WAIT.with(|c| c.get()) {
            return cell.get().and_then(|g| g.as_ref());
        }
        cell.get_or_init(|| make_saved(self, kind)).as_ref()
    }

    /// Computes the AI mask now (for a background thread). True if it exists.
    pub fn prepare_ai_mask(&self, kind: u8) -> bool {
        let was = NO_WAIT.with(|c| c.replace(false));
        let ok = self.ai_mask(kind).is_some();
        NO_WAIT.with(|c| c.set(was));
        ok
    }

    pub fn ai_mask_ready(&self, kind: u8) -> bool {
        self.ai.get(kind as usize).is_some_and(|c| c.get().is_some())
    }

    /// Reuses AI masks made on another size of the same photo (masks are 0..1 maps).
    pub fn copy_ai_masks(&self, from: &Linear) {
        if let (None, Some(g)) = (self.depth.get(), from.depth.get()) {
            let _ = self.depth.set(g.clone());
        }
        for (mine, theirs) in self.extra.found.iter().zip(&from.extra.found) {
            if let (None, Some(p)) = (mine.get(), theirs.get()) {
                let _ = mine.set(p.clone());
            }
        }
        if let (None, Some(g)) = (self.extra.guide.get(), from.extra.guide.get()) {
            let _ = self.extra.guide.set(g.clone());
        }
        for (mine, theirs) in self.ai.iter().zip(&from.ai) {
            if let (None, Some(g)) = (mine.get(), theirs.get()) {
                let _ = mine.set(g.clone());
            }
        }
    }

    /// The people the People mask found (once it's ready), biggest first.
    pub fn people(&self) -> Option<&[Person]> {
        self.found(1)
    }

    /// The person under a photo point (fractions), if any.
    pub fn person_under(&self, p: [f32; 2]) -> Option<usize> {
        self.found_under(1, p)
    }

    /// Which found person a remembered point means.
    pub fn person_at(&self, p: [f32; 2]) -> Option<usize> {
        self.found_at(1, p)
    }

    /// The people (kind 1) or animals (kind 3) the mask found, once it's ready.
    pub fn found(&self, kind: u8) -> Option<&[Person]> {
        self.ai.get(kind as usize)?.get()?;
        self.extra.found.get(kind as usize)?.get().map(|v| v.as_slice())
    }

    /// The one under a photo point (fractions), if any.
    pub fn found_under(&self, kind: u8, p: [f32; 2]) -> Option<usize> {
        self.found(kind)?
            .iter()
            .enumerate()
            .map(|(i, q)| (i, q.map.at(p[0], p[1])))
            .filter(|(_, v)| *v > 0.4)
            .max_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(i, _)| i)
    }

    /// Which found one a remembered point means.
    pub fn found_at(&self, kind: u8, p: [f32; 2]) -> Option<usize> {
        person_at(self.found(kind)?, p)
    }

    /// The colour of the found one at a photo point (for the overlay), if any.
    pub(crate) fn individual_colour(&self, kind: u8, fx: f32, fy: f32) -> Option<[f32; 3]> {
        let found = self.found(kind)?;
        let (w, h, l) = self.extra.labels.get(kind as usize)?.get_or_init(|| {
            let first = found.first().map_or((1, 1), |q| (q.map.w, q.map.h));
            let (w, h) = first;
            let l = (0..w * h)
                .map(|k| {
                    found
                        .iter()
                        .enumerate()
                        .filter(|(_, q)| q.map.w == w && q.map.h == h && q.map.data[k] > 0.2)
                        .max_by(|a, b| a.1.map.data[k].total_cmp(&b.1.map.data[k]))
                        .map_or(255, |(i, _)| i as u8)
                })
                .collect();
            (w, h, l)
        });
        let x = ((fx * *w as f32) as usize).min(w - 1);
        let y = ((fy * *h as f32) as usize).min(h - 1);
        let i = l[y * w + x];
        (i != 255).then(|| INDIVIDUAL_COLORS[i as usize % INDIVIDUAL_COLORS.len()])
    }

    /// The People (1) or Animals (3) mask without the ones at the `exclude` points.
    pub(crate) fn found_without(&self, kind: u8, exclude: &[[f32; 2]]) -> Option<Arc<Grid>> {
        self.ai_mask(kind)?;
        let people = self.extra.found.get(kind as usize)?.get()?;
        let gone: Vec<usize> = exclude.iter().filter_map(|p| person_at(people, *p)).collect();
        let keep: Vec<usize> = (0..people.len()).filter(|i| !gone.contains(i)).collect();
        let mut cache = self.extra.cut.lock().ok()?;
        if let Some((kd, k, g)) = cache.as_ref() {
            if *kd == kind && *k == keep {
                return Some(g.clone());
            }
        }
        let first = people.first()?;
        let mut coarse = Grid { w: first.map.w, h: first.map.h, data: vec![0.0; first.map.data.len()] };
        for i in &keep {
            for (o, v) in coarse.data.iter_mut().zip(&people[*i].map.data) {
                *o = o.max(*v);
            }
        }
        let g = Arc::new(if keep.is_empty() { coarse } else { self.refined(&coarse) });
        *cache = Some((kind, keep, g.clone()));
        Some(g)
    }

    /// A coarse mask with its edges snapped to the photo.
    pub(crate) fn refined(&self, coarse: &Grid) -> Grid {
        let (guide, gw, gh) = self.extra.guide.get_or_init(|| display(self, 1024));
        refine(coarse, guide, *gw, *gh)
    }
}

/// The AI mask from disk when this photo was searched before, else found now and saved.
fn make_saved(img: &Linear, kind: u8) -> Option<Grid> {
    let path = crate::ai_mask_path(img, kind);
    if let Some((g, extra)) = path.as_ref().and_then(|p| read_maps(p)) {
        if kind == 1 || kind == 3 {
            let _ = img.extra.found[kind as usize].set(extra.into_iter().map(person).collect());
        }
        return Some(g);
    }
    let g = make(img, kind)?;
    if let Some(p) = path {
        let extra: Vec<&Grid> = img.extra.found.get(kind as usize).and_then(|f| f.get()).map(|v| v.iter().map(|q| &q.map).collect()).unwrap_or_default();
        write_maps(&p, &g, &extra);
    }
    Some(g)
}

/// File: "LUMAI1", then maps (the mask, then one per person) as width, height (u32) and
/// 8-bit values.
pub(crate) fn write_maps(path: &std::path::Path, g: &Grid, extra: &[&Grid]) {
    let mut b = b"LUMAI1".to_vec();
    for m in std::iter::once(g).chain(extra.iter().copied()) {
        b.extend_from_slice(&(m.w as u32).to_le_bytes());
        b.extend_from_slice(&(m.h as u32).to_le_bytes());
        b.extend(m.data.iter().map(|v| (v.clamp(0.0, 1.0) * 255.0).round() as u8));
    }
    if let Some(d) = path.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    let tmp = path.with_extension("tmp");
    if std::fs::write(&tmp, &b).is_ok() {
        let _ = std::fs::rename(&tmp, path);
    }
}

pub(crate) fn read_maps(path: &std::path::Path) -> Option<(Grid, Vec<Grid>)> {
    let b = std::fs::read(path).ok()?;
    let mut rest = b.strip_prefix(b"LUMAI1")?;
    let mut maps = Vec::new();
    while rest.len() >= 8 {
        let w = u32::from_le_bytes(rest[0..4].try_into().ok()?) as usize;
        let h = u32::from_le_bytes(rest[4..8].try_into().ok()?) as usize;
        let data = rest.get(8..8 + w * h)?;
        maps.push(Grid { w, h, data: data.iter().map(|v| *v as f32 / 255.0).collect() });
        rest = &rest[8 + w * h..];
    }
    let mut it = maps.into_iter();
    let first = it.next()?;
    Some((first, it.collect()))
}

/// The Landscape kinds: one model run finds them all; each is refined and saved, and the one
/// asked for returned.
fn make_landscape(img: &Linear, kind: u8) -> Option<Grid> {
    // One run at a time; a run that finished while this one waited has saved this kind.
    static RUN: Mutex<()> = Mutex::new(());
    let _one = RUN.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((g, _)) = crate::ai_mask_path(img, kind).and_then(|p| read_maps(&p)) {
        return Some(g);
    }
    let (rgb, w, h) = display(img, 768);
    let maps = LANDSCAPE.get()?(&rgb, w as u32, h as u32)?;
    let mut mine = None;
    for (i, (gw, gh, v)) in maps.into_iter().enumerate() {
        let k = LANDSCAPE_FIRST as usize + i;
        let coarse = Grid { w: gw, h: gh, data: v };
        let g = if coarse.data.iter().all(|v| *v < 0.05) { coarse } else { img.refined(&coarse) };
        if k == kind as usize {
            mine = Some(g);
            continue;
        }
        // Saved only: the other kinds load from disk when asked for (setting their cells here
        // could wait on a thread that is making one of them).
        if let Some(p) = crate::ai_mask_path(img, k as u8) {
            write_maps(&p, &g, &[]);
        }
    }
    mine
}

fn make(img: &Linear, kind: u8) -> Option<Grid> {
    if kind >= LANDSCAPE_FIRST {
        return make_landscape(img, kind);
    }
    // Animals are outlined by SAM, which works on a bigger picture.
    let (rgb, w, h) = display(img, if kind == 3 { 768 } else { 512 });
    let coarse = match kind {
        2 => sky(&rgb, w, h)?,
        _ => {
            let maps = SEGMENTER.get()?(&rgb, w as u32, h as u32, kind)?;
            let (gw, gh) = maps.first().map_or((w, h), |m| (m.0, m.1));
            let mut all = Grid { w: gw, h: gh, data: vec![0.0; gw * gh] };
            for (_, _, v) in &maps {
                for (o, x) in all.data.iter_mut().zip(v) {
                    *o = o.max(*x);
                }
            }
            if kind == 1 || kind == 3 {
                let people = maps.into_iter().filter(|m| m.0 == gw && m.1 == gh).map(|(_, _, v)| person(Grid { w: gw, h: gh, data: v })).collect();
                let _ = img.extra.found[kind as usize].set(people);
            }
            all
        }
    };
    if coarse.data.iter().all(|v| *v < 0.05) {
        return Some(coarse);
    }
    Some(img.refined(&coarse))
}

/// Where a person's map is: its weighted middle and the box around it.
fn person(map: Grid) -> Person {
    let (w, h) = (map.w, map.h);
    let (mut sx, mut sy, mut sw) = (0f64, 0f64, 0f64);
    let (mut x0, mut y0, mut x1, mut y1) = (w, h, 0, 0);
    for y in 0..h {
        for x in 0..w {
            let v = map.data[y * w + x];
            if v > 0.3 {
                sx += x as f64 * v as f64;
                sy += y as f64 * v as f64;
                sw += v as f64;
                (x0, y0, x1, y1) = (x0.min(x), y0.min(y), x1.max(x + 1), y1.max(y + 1));
            }
        }
    }
    let sw = sw.max(1e-9);
    let (fw, fh) = (w as f32, h as f32);
    Person {
        centre: [((sx / sw) as f32 + 0.5) / fw, ((sy / sw) as f32 + 0.5) / fh],
        bbox: [x0.min(x1) as f32 / fw, y0.min(y1) as f32 / fh, x1 as f32 / fw, y1 as f32 / fh],
        map,
    }
}

/// The photo as the camera shows it (default settings), long side at most `long`, RGB8.
pub(crate) fn display(img: &Linear, long: usize) -> (Vec<u8>, usize, usize) {
    let (sw, sh) = (img.width as usize, img.height as usize);
    let k = sw.max(sh).div_ceil(long).max(1);
    let (w, h) = (sw / k, sh / k);
    let mut data = vec![0f32; w * h * 3];
    for y in 0..h {
        for x in 0..w {
            let mut acc = [0f32; 3];
            for yy in 0..k {
                let row = (y * k + yy) * sw;
                for xx in 0..k {
                    let i = (row + x * k + xx) * 3;
                    acc[0] += img.data[i];
                    acc[1] += img.data[i + 1];
                    acc[2] += img.data[i + 2];
                }
            }
            let n = (k * k) as f32;
            let o = (y * w + x) * 3;
            data[o..o + 3].copy_from_slice(&acc.map(|v| v / n));
        }
    }
    let mut small = Linear::new(w as u32, h as u32, data, img.look.clone());
    small.wb_delta = img.wb_delta;
    let mut out = vec![0u8; w * h * 4];
    render(&small, &Params::default(), &mut out);
    (out.chunks(4).flat_map(|c| [c[0], c[1], c[2]]).collect(), w, h)
}

/// Guided filter (He et al.): the mask's edges follow the guide image's edges.
fn refine(m: &Grid, rgb: &[u8], w: usize, h: usize) -> Grid {
    let i: Vec<f32> = rgb.chunks(3).map(|c| (0.299 * c[0] as f32 + 0.587 * c[1] as f32 + 0.114 * c[2] as f32) / 255.0).collect();
    let p: Vec<f32> = (0..w * h).map(|k| m.at(((k % w) as f32 + 0.5) / w as f32, ((k / w) as f32 + 0.5) / h as f32)).collect();
    let r = (w.max(h) / 128).max(2);
    let eps = 2e-3;
    let mean_i = box_mean(&i, w, h, r);
    let mean_p = box_mean(&p, w, h, r);
    let ip: Vec<f32> = i.iter().zip(&p).map(|(a, b)| a * b).collect();
    let ii: Vec<f32> = i.iter().map(|a| a * a).collect();
    let corr_ip = box_mean(&ip, w, h, r);
    let corr_ii = box_mean(&ii, w, h, r);
    let mut a = vec![0f32; w * h];
    let mut b = vec![0f32; w * h];
    for k in 0..w * h {
        let var = corr_ii[k] - mean_i[k] * mean_i[k];
        let cov = corr_ip[k] - mean_i[k] * mean_p[k];
        a[k] = cov / (var + eps);
        b[k] = mean_p[k] - a[k] * mean_i[k];
    }
    let ma = box_mean(&a, w, h, r);
    let mb = box_mean(&b, w, h, r);
    Grid { w, h, data: (0..w * h).map(|k| (ma[k] * i[k] + mb[k]).clamp(0.0, 1.0)).collect() }
}

/// Mean over a (2r+1)² box, via an integral image.
fn box_mean(v: &[f32], w: usize, h: usize, r: usize) -> Vec<f32> {
    let mut s = vec![0f64; (w + 1) * (h + 1)];
    for y in 0..h {
        let mut row = 0f64;
        for x in 0..w {
            row += v[y * w + x] as f64;
            s[(y + 1) * (w + 1) + x + 1] = s[y * (w + 1) + x + 1] + row;
        }
    }
    let mut out = vec![0f32; w * h];
    for y in 0..h {
        let (y0, y1) = (y.saturating_sub(r), (y + r + 1).min(h));
        for x in 0..w {
            let (x0, x1) = (x.saturating_sub(r), (x + r + 1).min(w));
            let sum = s[y1 * (w + 1) + x1] - s[y0 * (w + 1) + x1] - s[y1 * (w + 1) + x0] + s[y0 * (w + 1) + x0];
            out[y * w + x] = (sum / ((y1 - y0) * (x1 - x0)) as f64) as f32;
        }
    }
    out
}

/// Sky: smooth, bright, blue-or-grey areas connected to the top of the photo, plus patches of
/// the same colour between branches. None-like (all zero) when there's no sky.
fn sky(rgb: &[u8], w: usize, h: usize) -> Option<Grid> {
    let px = |k: usize| [rgb[k * 3] as f32 / 255.0, rgb[k * 3 + 1] as f32 / 255.0, rgb[k * 3 + 2] as f32 / 255.0];
    let luma: Vec<f32> = (0..w * h).map(|k| {
        let c = px(k);
        0.299 * c[0] + 0.587 * c[1] + 0.114 * c[2]
    }).collect();
    let cand: Vec<bool> = (0..w * h).map(|k| {
        let (x, y) = (k % w, k / w);
        let c = px(k);
        let y_ = luma[k];
        let (mx, mn) = (c[0].max(c[1]).max(c[2]), c[0].min(c[1]).min(c[2]));
        let sat = if mx > 0.0 { (mx - mn) / mx } else { 0.0 };
        let blue = c[2] >= c[0] - 0.02 && c[2] >= c[1] - 0.06;
        let grey = sat < 0.12 && y_ > 0.5;
        // Smooth: small change to the neighbours.
        let g = if x > 0 && y > 0 && x + 1 < w && y + 1 < h {
            (luma[k + 1] - luma[k - 1]).abs() + (luma[k + w] - luma[k - w]).abs()
        } else {
            0.0
        };
        y_ > 0.28 && (blue || grey) && g < 0.08
    }).collect();
    // Grow from the top row through similar neighbours.
    let mut sky = vec![false; w * h];
    let mut stack: Vec<usize> = (0..w).filter(|&x| cand[x]).collect();
    for &k in &stack {
        sky[k] = true;
    }
    while let Some(k) = stack.pop() {
        let (x, y) = (k % w, k / w);
        let c = px(k);
        let mut push = |n: usize| {
            if !sky[n] && cand[n] {
                let d = px(n);
                if (c[0] - d[0]).abs() + (c[1] - d[1]).abs() + (c[2] - d[2]).abs() < 0.12 {
                    sky[n] = true;
                    stack.push(n);
                }
            }
        };
        if x > 0 {
            push(k - 1);
        }
        if x + 1 < w {
            push(k + 1);
        }
        if y > 0 {
            push(k - w);
        }
        if y + 1 < h {
            push(k + w);
        }
    }
    let count = sky.iter().filter(|s| **s).count();
    let mut data = vec![0f32; w * h];
    if count < w * h / 50 {
        return Some(Grid { w, h, data });
    }
    // Sky colour per row (it changes from top to horizon), for patches between branches.
    let mut rows: Vec<Option<[f32; 3]>> = vec![None; h];
    let mut lowest = 0;
    for (y, row) in rows.iter_mut().enumerate() {
        let (mut acc, mut n) = ([0f32; 3], 0);
        for x in 0..w {
            if sky[y * w + x] {
                let c = px(y * w + x);
                acc = [acc[0] + c[0], acc[1] + c[1], acc[2] + c[2]];
                n += 1;
            }
        }
        if n > 0 {
            *row = Some(acc.map(|v| v / n as f32));
            lowest = y;
        }
    }
    let mut last = rows.iter().flatten().next().copied();
    for row in rows.iter_mut() {
        match row {
            Some(c) => last = Some(*c),
            None => *row = last,
        }
    }
    for k in 0..w * h {
        let y = k / w;
        data[k] = if sky[k] {
            1.0
        } else if let (Some(s), true, true) = (rows[y], y <= lowest, cand[k]) {
            let c = px(k);
            let d = (c[0] - s[0]).abs() + (c[1] - s[1]).abs() + (c[2] - s[2]).abs();
            (1.0 - d / 0.15).clamp(0.0, 1.0)
        } else {
            0.0
        };
    }
    Some(Grid { w, h, data })
}

/// Cache key for an Objects mask: the photo's file and the box.
fn object_key(img: &Linear, a: [f32; 2], b: [f32; 2]) -> String {
    let file = img.source.as_ref().and_then(|p| crate::file_key(p)).unwrap_or_else(|| format!("mem{:x}", img as *const _ as usize));
    let q = |v: f32| (v * 10000.0).round() as i32;
    format!("{file}-{}-{}-{}-{}", q(a[0]), q(a[1]), q(b[0]), q(b[1]))
}

pub(crate) use {read_maps as read_grid_file, write_maps as write_grid_file};
