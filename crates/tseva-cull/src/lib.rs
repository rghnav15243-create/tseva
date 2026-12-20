//! Assisted culling, part 1: per-photo measurements (sharpness, exposure,
//! a similarity hash), grouping into bursts, and picking the best of each burst.
//! With the local AI models (tseva-ai) it also counts faces, closed eyes and smiles, and
//! measures sharpness on the subject itself (faces, people, birds, animals).

use std::path::Path;

use image::{imageops, DynamicImage, GrayImage, ImageFormat};
use tseva_ai::timing;
use tseva_raw::{Preview, RawFile};

/// Bump when measurements change so stored results get recomputed.
/// Results without the AI models use the previous version, so they are redone once the
/// models are installed.
pub const ANALYSIS_VERSION: i64 = 3;
pub const ANALYSIS_VERSION_NO_AI: i64 = 2;

/// Size of the brightness map used to tell whether two frames show the same composition.
pub const LOOK_W: u32 = 12;
pub const LOOK_H: u32 = 8;
pub const LOOK_LEN: usize = (LOOK_W * LOOK_H) as usize;

/// Long edge of the image we measure. Big enough to see focus, small enough to
/// average away high-ISO noise, which would otherwise look like detail.
const ANALYSIS_EDGE: u32 = 1200;
const TILES: u32 = 8;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Analysis {
    /// Variance of the Laplacian over the whole frame.
    pub sharpness: f32,
    /// Sharpness of the most detailed part of the frame (90th-percentile tile).
    /// Tracks the subject even when the background is blurred.
    pub detail: f32,
    /// Mean brightness, 0..1.
    pub mean_luma: f32,
    /// Fraction of pixels blown out (>= 250).
    pub clip_hi: f32,
    /// Fraction of pixels crushed to black (<= 4).
    pub clip_lo: f32,
    /// 64-bit difference hash: near-identical frames have a small Hamming distance.
    pub dhash: u64,
    /// 12x8 brightness map of the frame, for comparing compositions.
    pub look: [u8; LOOK_LEN],
    /// Whether the AI models were run (the fields below are only meaningful if so).
    pub ai: bool,
    pub faces: u8,
    /// Faces with both eyes closed.
    pub eyes_closed: u8,
    /// Faces judged smiling.
    pub smiling: u8,
    /// Sharpness measured on the main subject (faces, else people/animals), or -1 if none found.
    pub subject_sharp: f32,
    pub subject: SubjectKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SubjectKind {
    #[default]
    None = 0,
    Face = 1,
    Person = 2,
    Bird = 3,
    Animal = 4,
    Vehicle = 5,
}

impl SubjectKind {
    pub fn from_i64(v: i64) -> Self {
        match v {
            1 => Self::Face,
            2 => Self::Person,
            3 => Self::Bird,
            4 => Self::Animal,
            5 => Self::Vehicle,
            _ => Self::None,
        }
    }
    fn of_class(c: &str) -> Self {
        match c {
            "person" => Self::Person,
            "bird" => Self::Bird,
            "bicycle" | "car" | "motorcycle" | "airplane" | "train" | "boat" => Self::Vehicle,
            _ => Self::Animal,
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::None => "",
            Self::Face => "faces",
            Self::Person => "person",
            Self::Bird => "bird",
            Self::Animal => "animal",
            Self::Vehicle => "vehicle",
        }
    }
}

#[derive(Debug)]
pub struct Error(pub String);

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

fn decode_preview(preview: Preview) -> Result<DynamicImage, Error> {
    match preview {
        Preview::Jpeg(bytes) => image::load_from_memory_with_format(&bytes, ImageFormat::Jpeg)
            .map_err(|e| Error(format!("decode: {e}"))),
        Preview::Rgb8 { width, height, data } => image::RgbImage::from_raw(width, height, data)
            .map(DynamicImage::ImageRgb8)
            .ok_or_else(|| Error("bad bitmap preview".into())),
    }
}

fn orient(img: DynamicImage, flip: i32) -> DynamicImage {
    match flip {
        3 => img.rotate180(),
        5 => img.rotate270(),
        6 => img.rotate90(),
        _ => img,
    }
}

/// The upright medium-size preview used for analysis (faces must be upright for the models).
pub fn load_analysis_image(path: &Path) -> Result<DynamicImage, Error> {
    let mut raw = timing::time("raw open", || RawFile::open(path)).map_err(|e| Error(e.to_string()))?;
    let flip = raw.info().flip;
    let preview = timing::time("preview extract", || raw.preview_for_width(ANALYSIS_EDGE)).map_err(|e| Error(e.to_string()))?;
    Ok(orient(timing::time("preview decode", || decode_preview(preview))?, flip))
}

/// Measures a photo from its embedded preview (no RAW decode). Pass the models to also
/// check faces, eyes, smiles and subject sharpness.
pub fn analyze_file(path: &Path, models: Option<&tseva_ai::Models>) -> Result<Analysis, Error> {
    let img = load_analysis_image(path)?;
    let mut a = timing::time("measure", || analyze(&img));
    if let Some(m) = models {
        let rgb = img.into_rgb8(); // no copy: the preview is already RGB
        timing::time("ai total", || add_ai(&mut a, path, &rgb, m))?;
    }
    Ok(a)
}

/// Subjects smaller than this (long side, in analysis-image pixels) are measured on the
/// full-size preview instead, so a distant bird is judged on real pixels.
const SMALL_SUBJECT: f32 = 200.0;
/// Subject crops are resampled so their long side is this many pixels, making the
/// measurement independent of how big the subject is in the frame.
const SUBJECT_EDGE: u32 = 256;

fn add_ai(a: &mut Analysis, path: &Path, img: &image::RgbImage, m: &tseva_ai::Models) -> Result<(), Error> {
    let err = |e: tseva_ai::AiError| Error(format!("ai: {e}"));
    // Find the faces first, drop the ones that don't count (see [key_faces]) and only then
    // run the eye and expression models, which cost far more than the detector.
    let all_faces = timing::time("faces", || m.detect_faces(img)).map_err(err)?;
    let gray = timing::time("gray", || DynamicImage::ImageRgb8(img.clone()).to_luma8());
    let mut faces = timing::time("key faces", || key_faces(all_faces, &gray));
    timing::time("judge faces", || m.judge_faces_quick(img, &mut faces)).map_err(err)?;
    a.ai = true;
    a.faces = faces.len().min(255) as u8;
    a.eyes_closed = faces.iter().filter(|f| f.eyes_closed()).count().min(255) as u8;
    a.smiling = faces.iter().filter(|f| f.smiling()).count().min(255) as u8;

    // Main subject: the faces if there are any, else the strongest people/animal detections.
    let (kind, mut boxes): (SubjectKind, Vec<tseva_ai::BBox>) = if !faces.is_empty() {
        let mut f = faces.clone();
        f.sort_by(|x, y| y.bbox.area().total_cmp(&x.bbox.area()));
        (SubjectKind::Face, f.iter().take(4).map(|f| f.bbox).collect())
    } else {
        let mut s = timing::time("subjects", || m.subjects(img)).map_err(err)?;
        s.sort_by(|x, y| (y.score * y.bbox.area().sqrt()).total_cmp(&(x.score * x.bbox.area().sqrt())));
        match s.first() {
            Some(top) => (SubjectKind::of_class(top.class), s.iter().take(3).map(|s| s.bbox).collect()),
            None => (SubjectKind::None, Vec::new()),
        }
    };
    a.subject = kind;
    if boxes.is_empty() {
        a.subject_sharp = -1.0;
        return Ok(());
    }
    // Small subjects: measure on the full-size preview (decoded once, only if needed).
    let small = boxes.iter().any(|b| b.w.max(b.h) < SMALL_SUBJECT);
    let mut full: Option<(FullPreview, f32)> = None;
    if small {
        timing::time("full preview", || {
            if let Ok(mut raw) = RawFile::open(path) {
                let flip = raw.info().flip;
                if let Ok(big) = raw.preview().map_err(|e| Error(e.to_string())).and_then(decode_preview) {
                    let big = FullPreview { rgb: big.into_rgb8(), flip };
                    let s = big.size().0 as f32 / img.width() as f32;
                    if s > 1.2 {
                        full = Some((big, s));
                    }
                }
            }
        });
    }
    let mut vals = Vec::new();
    for b in boxes.drain(..) {
        let v = timing::time("crop sharp", || match &full {
            Some((big, s)) if b.w.max(b.h) < SMALL_SUBJECT => {
                let (w, h) = big.size();
                crop_rect(w, h, &b, *s).map(|r| crop_sharpness_of(big.grey_crop(r)))
            }
            _ => crop_sharpness(&gray, &b, 1.0),
        });
        if let Some(v) = v {
            vals.push(v);
        }
    }
    a.subject_sharp = if vals.is_empty() {
        -1.0
    } else if kind == SubjectKind::Face {
        vals.iter().sum::<f32>() / vals.len() as f32 // everyone should be sharp
    } else {
        vals.iter().cloned().fold(0.0, f32::max) // the sharpest animal is where focus is
    };
    Ok(())
}

/// The faces a photographer cares about: not tiny next to the main faces, not blurred
/// background people, and turned towards the camera enough for both eyes to be judged.
pub fn key_faces(faces: Vec<tseva_ai::Face>, gray: &GrayImage) -> Vec<tseva_ai::Face> {
    // Detector confidence: on 728 test photos every false face (fabric, food, the top of a
    // head) scored under 0.73 and every real one over 0.78.
    let faces: Vec<tseva_ai::Face> = faces.into_iter().filter(|f| f.score >= 0.75).collect();
    let biggest = faces.iter().map(|f| f.bbox.w).fold(0.0f32, f32::max);
    let sharp: Vec<f32> = faces.iter().map(|f| crop_sharpness(gray, &f.bbox, 1.0).unwrap_or(0.0)).collect();
    let sharpest = sharp.iter().cloned().fold(0.0f32, f32::max);
    faces
        .into_iter()
        .zip(sharp)
        .filter(|(f, s)| {
            f.bbox.w >= 0.5 * biggest && *s >= 0.3 * sharpest && f.turn() <= 0.5 && f.eye_distance() >= 12.0
        })
        .map(|(f, _)| f)
        .collect()
}

/// The full-size preview, kept as decoded RGB. Grey crops are cut from it on demand, so
/// the whole frame (often 24 megapixels) never has to be turned grey or rotated upright.
struct FullPreview {
    rgb: image::RgbImage,
    /// EXIF-style orientation code, as for [orient].
    flip: i32,
}

impl FullPreview {
    /// Width and height after turning the picture upright.
    fn size(&self) -> (u32, u32) {
        let (w, h) = self.rgb.dimensions();
        if matches!(self.flip, 5 | 6) { (h, w) } else { (w, h) }
    }

    /// The grey pixels of an upright rectangle (x, y, w, h), identical to cutting the same
    /// rectangle from the upright grey picture.
    fn grey_crop(&self, (x, y, w, h): (u32, u32, u32, u32)) -> GrayImage {
        let (sw, sh) = self.rgb.dimensions();
        // The same rectangle in the picture as stored, and how to turn the cut-out upright.
        let (rect, turn): ((u32, u32, u32, u32), fn(&GrayImage) -> GrayImage) = match self.flip {
            3 => ((sw - x - w, sh - y - h, w, h), |g| imageops::rotate180(g)),
            6 => ((y, sh - x - w, h, w), |g| imageops::rotate90(g)),
            5 => ((sw - y - h, x, h, w), |g| imageops::rotate270(g)),
            _ => ((x, y, w, h), |g| g.clone()),
        };
        let part = imageops::crop_imm(&self.rgb, rect.0, rect.1, rect.2, rect.3).to_image();
        turn(&DynamicImage::ImageRgb8(part).to_luma8())
    }
}

/// The rectangle (x, y, w, h) of box `b` (analysis-image pixels, scaled by `s`) inside a
/// picture of the given size, or None if it is too small to measure.
fn crop_rect(width: u32, height: u32, b: &tseva_ai::BBox, s: f32) -> Option<(u32, u32, u32, u32)> {
    let x = ((b.x * s).max(0.0) as u32).min(width.saturating_sub(2));
    let y = ((b.y * s).max(0.0) as u32).min(height.saturating_sub(2));
    let w = ((b.w * s) as u32).min(width - x);
    let h = ((b.h * s) as u32).min(height - y);
    if w < 8 || h < 8 {
        return None;
    }
    Some((x, y, w, h))
}

/// Laplacian variance inside box `b` (given in analysis-image pixels, scaled by `s` into `g`).
fn crop_sharpness(g: &GrayImage, b: &tseva_ai::BBox, s: f32) -> Option<f32> {
    let (x, y, w, h) = crop_rect(g.width(), g.height(), b, s)?;
    Some(crop_sharpness_of(imageops::crop_imm(g, x, y, w, h).to_image()))
}

/// Laplacian variance of a crop, after resampling it to a standard size.
fn crop_sharpness_of(crop: GrayImage) -> f32 {
    let (w, h) = crop.dimensions();
    let k = SUBJECT_EDGE as f32 / w.max(h) as f32;
    let crop = imageops::resize(&crop, ((w as f32 * k) as u32).max(8), ((h as f32 * k) as u32).max(8), imageops::FilterType::Triangle);
    laplacian_var(&crop)
}

fn laplacian_var(g: &GrayImage) -> f32 {
    let (w, h) = (g.width() as usize, g.height() as usize);
    let px = g.as_raw();
    // Whole-number sums: exactly what f64 sums would give here (every partial sum is far
    // below 2^53), but quicker.
    let (mut s, mut q, mut n) = (0i64, 0i64, 0i64);
    for y in 1..h.saturating_sub(1) {
        let row = &px[y * w..(y + 1) * w];
        let (above, below) = (&px[(y - 1) * w..y * w], &px[(y + 1) * w..(y + 2) * w]);
        for x in 1..w.saturating_sub(1) {
            let l = 4 * row[x] as i32 - row[x - 1] as i32 - row[x + 1] as i32 - above[x] as i32 - below[x] as i32;
            s += l as i64;
            q += (l * l) as i64;
        }
        n += w.saturating_sub(2) as i64;
    }
    if n == 0 { 0.0 } else { (q as f64 / n as f64 - (s as f64 / n as f64).powi(2)).max(0.0) as f32 }
}

pub fn analyze(img: &DynamicImage) -> Analysis {
    let gray = img.to_luma8();
    let (w, h) = gray.dimensions();
    let gray = if w.max(h) > ANALYSIS_EDGE {
        let s = ANALYSIS_EDGE as f32 / w.max(h) as f32;
        imageops::thumbnail(&gray, ((w as f32 * s) as u32).max(16), ((h as f32 * s) as u32).max(16))
    } else {
        gray
    };
    analyze_gray(&gray)
}

pub fn analyze_gray(g: &GrayImage) -> Analysis {
    let (w, h) = g.dimensions();
    let px = g.as_raw();
    let n = (w * h) as f32;

    let (mut sum, mut hi, mut lo) = (0u64, 0u32, 0u32);
    for &v in px {
        sum += v as u64;
        if v >= 250 {
            hi += 1;
        }
        if v <= 4 {
            lo += 1;
        }
    }

    // Laplacian variance, overall and per tile.
    let t = TILES as usize;
    // Whole-number sums: exactly what f64 sums would give here (every partial sum is far
    // below 2^53), but quicker.
    let mut tile_sum = vec![0i64; t * t];
    let mut tile_sq = vec![0i64; t * t];
    let mut tile_n = vec![0i64; t * t];
    let w_us = w as usize;
    let tile_col: Vec<usize> = (0..w_us).map(|x| (x * t / w_us).min(t - 1)).collect();
    for y in 1..h.saturating_sub(1) as usize {
        let ty = (y * t / h as usize).min(t - 1);
        let row = &px[y * w_us..(y + 1) * w_us];
        let (above, below) = (&px[(y - 1) * w_us..y * w_us], &px[(y + 1) * w_us..(y + 2) * w_us]);
        let tiles = ty * t;
        for x in 1..w_us.saturating_sub(1) {
            let l = 4 * row[x] as i32 - row[x - 1] as i32 - row[x + 1] as i32 - above[x] as i32 - below[x] as i32;
            let ti = tiles + tile_col[x];
            tile_sum[ti] += l as i64;
            tile_sq[ti] += (l * l) as i64;
            tile_n[ti] += 1;
        }
    }
    let (all_sum, all_sq, all_n) = (tile_sum.iter().sum::<i64>(), tile_sq.iter().sum::<i64>(), tile_n.iter().sum::<i64>());
    let var = |s: i64, q: i64, n: i64| {
        if n > 0 {
            (q as f64 / n as f64 - (s as f64 / n as f64).powi(2)).max(0.0)
        } else {
            0.0
        }
    };
    let sharpness = var(all_sum, all_sq, all_n) as f32;
    let mut tiles: Vec<f32> = (0..t * t).map(|i| var(tile_sum[i], tile_sq[i], tile_n[i]) as f32).collect();
    tiles.sort_by(|a, b| a.total_cmp(b));
    let detail = tiles[(tiles.len() * 9 / 10).min(tiles.len() - 1)];

    Analysis {
        sharpness,
        detail,
        mean_luma: sum as f32 / n / 255.0,
        clip_hi: hi as f32 / n,
        clip_lo: lo as f32 / n,
        dhash: dhash(g),
        look: look_map(g),
        ai: false,
        faces: 0,
        eyes_closed: 0,
        smiling: 0,
        subject_sharp: -1.0,
        subject: SubjectKind::None,
    }
}

fn dhash(g: &GrayImage) -> u64 {
    let small = imageops::thumbnail(g, 9, 8);
    let mut bits = 0u64;
    for y in 0..8 {
        for x in 0..8 {
            bits <<= 1;
            if small.get_pixel(x, y)[0] > small.get_pixel(x + 1, y)[0] {
                bits |= 1;
            }
        }
    }
    bits
}

fn look_map(g: &GrayImage) -> [u8; LOOK_LEN] {
    let small = imageops::thumbnail(g, LOOK_W, LOOK_H);
    let mut out = [0u8; LOOK_LEN];
    out.copy_from_slice(small.as_raw());
    out
}

/// How different two compositions look, 0 = identical. Mean absolute difference of the
/// brightness maps after removing each frame's average brightness, so an exposure change
/// alone doesn't count, but the camera pointing somewhere else does.
pub fn look_distance(a: &[u8; LOOK_LEN], b: &[u8; LOOK_LEN]) -> f32 {
    let mean = |m: &[u8; LOOK_LEN]| m.iter().map(|&v| v as f32).sum::<f32>() / LOOK_LEN as f32;
    let (ma, mb) = (mean(a), mean(b));
    a.iter().zip(b).map(|(&x, &y)| ((x as f32 - ma) - (y as f32 - mb)).abs()).sum::<f32>() / LOOK_LEN as f32
}

pub fn hash_distance(a: u64, b: u64) -> u32 {
    (a ^ b).count_ones()
}

// ------------------------------------------------------------------ grouping

#[derive(Debug, Clone, Copy)]
pub struct GroupParams {
    /// Shots further apart than this start a new group.
    pub max_gap_secs: i64,
    /// Shots whose compositions differ more than this (see [look_distance]) start a new group.
    pub max_look_distance: f32,
}

impl Default for GroupParams {
    fn default() -> Self {
        // Tuned on a 1,643-frame wildlife shoot and 728 family portraits, checked on contact
        // sheets: same framing measures ~2-4 for wildlife; people shifting within one pose up
        // to ~10; a new pose or composition 15+. Pose changes take a few seconds, hence 4 s.
        Self { max_gap_secs: 4, max_look_distance: 10.0 }
    }
}

/// Splits photos (already in shooting order) into groups of near-identical shots.
/// `items` are (capture_time, brightness map); returns ranges of indices.
pub fn group(items: &[(i64, &[u8; LOOK_LEN])], p: GroupParams) -> Vec<std::ops::Range<usize>> {
    let mut groups = Vec::new();
    let mut start = 0;
    for i in 1..items.len() {
        let (t0, l0) = items[i - 1];
        let (t1, l1) = items[i];
        // Compared with the previous frame *and* the burst's first frame: otherwise a slow pan
        // or a long session chains frame by frame into one "burst" whose ends are different shots.
        let first = items[start].1;
        if (t1 - t0).abs() > p.max_gap_secs
            || look_distance(l0, l1) > p.max_look_distance
            || look_distance(first, l1) > p.max_look_distance
        {
            groups.push(start..i);
            start = i;
        }
    }
    if !items.is_empty() {
        groups.push(start..items.len());
    }
    groups
}

// ------------------------------------------------------------------ fingerprints (auto-stack)

/// Bins per colour channel in a [Fingerprint]'s histogram.
pub const HIST_BINS: usize = 16;
pub const HIST_LEN: usize = HIST_BINS * 3;

/// A tiny description of how a photo looks, for finding near-duplicates quickly: the
/// same difference hash and brightness map the culling uses, plus a colour histogram.
/// Made from a small thumbnail, so it costs a few milliseconds per photo.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Fingerprint {
    pub dhash: u64,
    pub look: [u8; LOOK_LEN],
    /// R, G and B histograms, HIST_BINS each; every channel sums to about 255.
    pub hist: [u8; HIST_LEN],
}

pub fn fingerprint(img: &DynamicImage) -> Fingerprint {
    // 64 px on the long edge is plenty for a 12x8 map, a 9x8 hash and a histogram.
    let small = img.thumbnail(64, 64).to_rgb8();
    let gray = DynamicImage::ImageRgb8(small.clone()).to_luma8();
    let mut counts = [0u32; HIST_LEN];
    for p in small.pixels() {
        for c in 0..3 {
            counts[c * HIST_BINS + p[c] as usize * HIST_BINS / 256] += 1;
        }
    }
    let n = (small.width() * small.height()).max(1) as f32;
    let mut hist = [0u8; HIST_LEN];
    for (h, c) in hist.iter_mut().zip(counts) {
        *h = (c as f32 / n * 255.0).round() as u8;
    }
    Fingerprint { dhash: dhash(&gray), look: look_map(&gray), hist }
}

/// Difference of two colour histograms: 0 = same colours, 1 = everything moved from
/// black to white. The distance between the cumulative histograms (earth mover's
/// distance), averaged over R, G and B, so a slight exposure change counts a little
/// instead of jumping a whole bin.
pub fn hist_distance(a: &[u8; HIST_LEN], b: &[u8; HIST_LEN]) -> f32 {
    let mut total = 0.0;
    for c in 0..3 {
        let (mut ca, mut cb) = (0.0f32, 0.0f32);
        for k in 0..HIST_BINS {
            ca += a[c * HIST_BINS + k] as f32;
            cb += b[c * HIST_BINS + k] as f32;
            total += (ca - cb).abs();
        }
    }
    total / 255.0 / HIST_BINS as f32 / 3.0
}

/// How alike two photos must look to be stacked together.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Similarity {
    /// Same scene, small changes in framing or light allowed.
    Loose,
    #[default]
    Normal,
    /// Practically the same frame.
    Strict,
}

impl Similarity {
    pub const ALL: [Similarity; 3] = [Similarity::Loose, Similarity::Normal, Similarity::Strict];

    pub fn label(self) -> &'static str {
        match self {
            Similarity::Loose => "Loose",
            Similarity::Normal => "Normal",
            Similarity::Strict => "Strict",
        }
    }

    /// Limits: (brightness-map distance, histogram distance, hash bits).
    fn limits(self) -> (f32, f32, u32) {
        // Same framing in a burst measures ~2-4 on the brightness map (see GroupParams);
        // people moving within one pose up to ~10; a new composition 15+. Checked on 60
        // sample frames: same-scene neighbours had hash distances up to 9, new scenes 10+.
        match self {
            Similarity::Strict => (6.0, 0.05, 8),
            Similarity::Normal => (10.0, 0.08, 12),
            Similarity::Loose => (15.0, 0.13, 18),
        }
    }

    pub fn from_code(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|v| v.label().eq_ignore_ascii_case(s.trim()))
    }
}

/// Whether two photos look alike enough at this level.
pub fn similar(a: &Fingerprint, b: &Fingerprint, level: Similarity) -> bool {
    let (look, hist, bits) = level.limits();
    look_distance(&a.look, &b.look) <= look && hist_distance(&a.hist, &b.hist) <= hist && hash_distance(a.dhash, b.dhash) <= bits
}

/// Splits photos (in capture order) into runs of near-duplicates. `items` are
/// (capture time, fingerprint); a photo joins the run if it looks like both the previous
/// photo and the run's first one (so a slow pan doesn't chain into one run) and, with
/// `max_gap_secs`, was taken at most that long after the previous one. A photo without a
/// fingerprint or (with a time limit) without a capture time always stands alone.
/// Returns index ranges of two or more photos.
pub fn similar_runs(items: &[(i64, Option<&Fingerprint>)], max_gap_secs: Option<i64>, level: Similarity) -> Vec<std::ops::Range<usize>> {
    let mut out = Vec::new();
    let mut start = 0;
    let joins = |i: usize, start: usize| -> bool {
        let (t0, f0) = items[i - 1];
        let (t1, f1) = items[i];
        let (Some(f0), Some(f1), Some(first)) = (f0, f1, items[start].1) else { return false };
        if let Some(gap) = max_gap_secs {
            if t0 <= 0 || t1 <= 0 || (t1 - t0).abs() > gap {
                return false;
            }
        }
        similar(f0, f1, level) && (start == i - 1 || similar(first, f1, level))
    };
    for i in 1..=items.len() {
        if i == items.len() || !joins(i, start) {
            if i - start > 1 {
                out.push(start..i);
            }
            start = i;
        }
    }
    out
}

// ------------------------------------------------------------------ ranking

#[derive(Debug, Clone, PartialEq)]
pub struct Verdict {
    /// 0..1, higher is better; comparable only within a group.
    pub score: f32,
    pub best: bool,
    /// Short human-readable notes, e.g. "Softer than best (62%)".
    pub reasons: Vec<String>,
}

/// Ranks the photos of one group. Closed eyes cost the most, then sharpness (on the
/// subject when the AI found one in every frame), then smiles and exposure.
pub fn rank(group: &[Analysis]) -> Vec<Verdict> {
    let on_subject = group.iter().all(|a| a.ai && a.subject_sharp >= 0.0);
    let sharp_of = |a: &Analysis| if on_subject { a.subject_sharp } else { a.detail };
    let max_sharp = group.iter().map(sharp_of).fold(0.0f32, f32::max).max(1e-6);
    let max_smiling = group.iter().map(|a| a.smiling).max().unwrap_or(0);
    let kind = group.first().map(|a| a.subject).unwrap_or_default();
    let mut out: Vec<Verdict> = group
        .iter()
        .map(|a| {
            let sharp = (sharp_of(a) / max_sharp).clamp(0.0, 1.0);
            let blown = (a.clip_hi * 10.0).min(1.0);
            let crushed = (a.clip_lo * 6.0).min(1.0);
            let exposure = 1.0 - 0.5 * blown - 0.3 * crushed;
            let faces = a.faces.max(1) as f32;
            let closed = if a.faces > 0 { a.eyes_closed as f32 / faces } else { 0.0 };
            let smile = if a.faces > 0 { a.smiling as f32 / faces } else { 0.0 };
            let score = 0.55 * sharp + 0.2 * exposure + 0.15 * smile - 0.6 * closed + 0.6;
            let mut reasons = Vec::new();
            if a.eyes_closed > 0 {
                reasons.push(if a.faces == 1 { "Eyes closed".to_string() } else { format!("Eyes closed ({} of {})", a.eyes_closed, a.faces) });
            }
            // Small differences are mostly framing/content, not focus: only flag clear ones.
            if group.len() > 1 && sharp < 0.7 {
                let what = if on_subject { "Subject softer" } else { "Softer" };
                reasons.push(format!("{what} than best ({:.0}%)", sharp * 100.0));
            }
            if a.faces > 0 && a.smiling < max_smiling {
                reasons.push(if a.faces == 1 { "Not smiling".to_string() } else { format!("Fewer smiles ({} of {})", a.smiling, a.faces) });
            }
            if a.clip_hi > 0.02 {
                reasons.push(format!("Blown highlights ({:.0}%)", a.clip_hi * 100.0));
            }
            if a.clip_lo > 0.08 {
                reasons.push(format!("Crushed shadows ({:.0}%)", a.clip_lo * 100.0));
            }
            Verdict { score, best: false, reasons }
        })
        .collect();
    // Ties go to the earliest frame.
    let best = out.iter().enumerate().fold(None::<(usize, f32)>, |acc, (i, v)| match acc {
        Some((_, s)) if s >= v.score => acc,
        _ => Some((i, v.score)),
    });
    if let Some((i, _)) = best {
        out[i].best = true;
        if group.len() > 1 {
            let a = &group[i];
            let mut why = vec![if on_subject && kind != SubjectKind::None {
                format!("Sharpest {}", kind.label())
            } else {
                "Sharpest".to_string()
            }];
            if a.faces > 0 && a.eyes_closed == 0 {
                why.push("eyes open".into());
            }
            if a.faces > 0 && a.smiling == a.faces {
                why.push(if a.faces == 1 { "smiling".into() } else { "everyone smiling".into() });
            }
            out[i].reasons.insert(0, why.join(", "));
        }
    }
    out
}
#[cfg(test)]
mod tests {
    use super::*;
    use image::Luma;

    /// Some deterministic noise, so every pixel differs.
    fn noisy_rgb(w: u32, h: u32) -> image::RgbImage {
        image::RgbImage::from_fn(w, h, |x, y| {
            let v = x.wrapping_mul(2654435761).wrapping_add(y.wrapping_mul(40503)).wrapping_mul(2246822519);
            image::Rgb([(v >> 8) as u8, (v >> 16) as u8, (v >> 24) as u8])
        })
    }

    #[test]
    fn grey_crop_matches_upright_picture() {
        let rgb = noisy_rgb(70, 45);
        for flip in [0, 1, 3, 5, 6] {
            let upright = orient(DynamicImage::ImageRgb8(rgb.clone()), flip).to_luma8();
            let full = FullPreview { rgb: rgb.clone(), flip };
            assert_eq!(full.size(), upright.dimensions(), "flip {flip}");
            for rect in [(0, 0, 20, 10), (5, 7, 30, 30), (40, 3, 25, 20), (0, 30, 25, 15), (10, 0, 8, 40)] {
                let (x, y, w, h) = rect;
                if x + w > upright.width() || y + h > upright.height() {
                    continue;
                }
                let want = imageops::crop_imm(&upright, x, y, w, h).to_image();
                let got = full.grey_crop(rect);
                assert_eq!(got.dimensions(), want.dimensions(), "flip {flip} rect {rect:?}");
                assert_eq!(got.as_raw(), want.as_raw(), "flip {flip} rect {rect:?}");
            }
        }
    }

    /// A synthetic "photo": fine checker texture in the middle, flat elsewhere.
    fn textured(w: u32, h: u32) -> GrayImage {
        GrayImage::from_fn(w, h, |x, y| {
            let centre = x > w / 3 && x < 2 * w / 3 && y > h / 3 && y < 2 * h / 3;
            if centre && (x / 2 + y / 2) % 2 == 0 { Luma([200]) } else if centre { Luma([60]) } else { Luma([120]) }
        })
    }

    #[test]
    fn blur_lowers_sharpness() {
        let sharp = textured(600, 400);
        let soft = imageops::blur(&sharp, 2.0);
        let (a, b) = (analyze_gray(&sharp), analyze_gray(&soft));
        assert!(a.detail > b.detail * 3.0, "{} vs {}", a.detail, b.detail);
        let v = rank(&[b, a]);
        assert!(v[1].best && !v[0].best);
        assert!(v[0].reasons[0].starts_with("Softer"));
    }

    #[test]
    fn closed_eyes_lose_even_if_sharper() {
        let base = analyze_gray(&textured(300, 200));
        let open = Analysis { ai: true, faces: 2, eyes_closed: 0, smiling: 2, subject: SubjectKind::Face, subject_sharp: 80.0, ..base };
        let blink = Analysis { eyes_closed: 1, subject_sharp: 100.0, ..open };
        let v = rank(&[blink, open]);
        assert!(v[1].best, "{v:?}");
        assert!(v[0].reasons.iter().any(|r| r.starts_with("Eyes closed (1 of 2)")));
        assert!(v[1].reasons[0].contains("eyes open"));
    }

    #[test]
    fn subject_sharpness_used_when_every_frame_has_one() {
        let base = analyze_gray(&textured(300, 200));
        // Frame 0 has more background detail, frame 1 has the sharper bird.
        let a = Analysis { ai: true, subject: SubjectKind::Bird, subject_sharp: 10.0, detail: 900.0, ..base };
        let b = Analysis { subject_sharp: 40.0, detail: 300.0, ..a };
        let v = rank(&[a, b]);
        assert!(v[1].best);
        assert_eq!(v[1].reasons[0], "Sharpest bird");
        assert!(v[0].reasons[0].starts_with("Subject softer"));
    }

    #[test]
    fn ties_pick_first_frame() {
        let a = analyze_gray(&textured(300, 200));
        let v = rank(&[a, a, a]);
        assert!(v[0].best && !v[1].best && !v[2].best);
    }

    #[test]
    fn exposure_clipping() {
        let white = GrayImage::from_pixel(100, 100, Luma([255]));
        let a = analyze_gray(&white);
        assert!(a.clip_hi > 0.99 && a.mean_luma > 0.99);
    }

    #[test]
    fn similar_frames_hash_close() {
        let a = textured(600, 400);
        let b = imageops::blur(&a, 1.0);
        let c = GrayImage::from_fn(600, 400, |x, _| Luma([(x * 255 / 600) as u8]));
        let (ha, hb, hc) = (analyze_gray(&a).dhash, analyze_gray(&b).dhash, analyze_gray(&c).dhash);
        assert!(hash_distance(ha, hb) < hash_distance(ha, hc));
    }

    #[test]
    fn grouping_by_time_and_look() {
        let flat = [100u8; LOOK_LEN];
        let brighter = [140u8; LOOK_LEN]; // same scene, exposed brighter
        let mut other = [100u8; LOOK_LEN]; // camera moved: bottom third now dark
        other[64..].fill(20);
        let items = [(0, &flat), (1, &flat), (2, &brighter), (30, &flat), (31, &flat), (32, &other)];
        let g = group(&items, GroupParams::default());
        assert_eq!(g, vec![0..3, 3..5, 5..6]);
    }

    /// Real samples: a blurred copy of each must rank below the original.
    #[test]
    fn samples_blurred_copy_loses() {
        let Ok(dir) = std::env::var("TSEVA_SAMPLES") else { return };
        // The samples folder can hold hundreds of photos; a few are enough here.
        for e in std::fs::read_dir(dir).unwrap().take(4) {
            let p = e.unwrap().path();
            if !p.extension().and_then(|x| x.to_str()).is_some_and(tseva_raw::is_raw_extension) {
                continue;
            }
            let mut raw = RawFile::open(&p).unwrap();
            let Preview::Jpeg(j) = raw.preview_for_width(ANALYSIS_EDGE).unwrap() else { continue };
            let img = image::load_from_memory_with_format(&j, ImageFormat::Jpeg).unwrap();
            let orig = analyze(&img);
            let soft = analyze(&DynamicImage::ImageRgba8(imageops::blur(&img.to_rgba8(), 1.5)));
            let v = rank(&[soft, orig]);
            assert!(v[1].best, "{}: orig {} vs soft {}", p.display(), orig.detail, soft.detail);
            assert!(hash_distance(orig.dhash, soft.dhash) <= 16, "{}", p.display());
        }
    }

    fn fp_of(f: impl Fn(u32, u32) -> image::Rgb<u8>) -> Fingerprint {
        fingerprint(&DynamicImage::ImageRgb8(image::RgbImage::from_fn(120, 80, f)))
    }

    #[test]
    fn similarity_runs() {
        // A scene, the same scene a touch brighter, and a different scene.
        let scene = fp_of(|x, y| image::Rgb([(x * 2) as u8, (y * 3) as u8, 90]));
        let brighter = fp_of(|x, y| image::Rgb([(x * 2 + 6) as u8, (y * 3 + 6) as u8, 96]));
        let other = fp_of(|x, y| if y > 40 { image::Rgb([20, 160, 30]) } else { image::Rgb([230, 230, 250 - x as u8]) });
        assert!(similar(&scene, &brighter, Similarity::Strict));
        assert!(!similar(&scene, &other, Similarity::Loose));
        let items = [(10, Some(&scene)), (11, Some(&brighter)), (12, Some(&other)), (13, Some(&other)), (100, Some(&other)), (101, None), (102, Some(&scene))];
        // With a time limit: 100 is too late to join 13.
        assert_eq!(similar_runs(&items, Some(5), Similarity::Normal), vec![0..2, 2..4]);
        // By look alone: 12, 13 and 100 are one run; no fingerprint breaks a run.
        assert_eq!(similar_runs(&items, None, Similarity::Normal), vec![0..2, 2..5]);
        // No capture time: never stacked by time.
        let untimed = [(0, Some(&scene)), (0, Some(&scene))];
        assert!(similar_runs(&untimed, Some(5), Similarity::Normal).is_empty());
        assert_eq!(similar_runs(&untimed, None, Similarity::Normal), vec![0..2]);
        assert_eq!(Similarity::from_code("strict"), Some(Similarity::Strict));
    }

    /// Real samples: prints neighbour distances (run with --nocapture to tune the levels).
    #[test]
    fn samples_fingerprint_distances() {
        let Ok(dir) = std::env::var("TSEVA_SAMPLES") else { return };
        let mut files: Vec<_> = std::fs::read_dir(dir).unwrap().filter_map(|e| e.ok().map(|e| e.path())).filter(|p| p.extension().and_then(|x| x.to_str()).is_some_and(tseva_raw::is_raw_extension)).collect();
        files.sort();
        let n: usize = std::env::var("TSEVA_FP_COUNT").ok().and_then(|v| v.parse().ok()).unwrap_or(6);
        let fps: Vec<(String, Fingerprint)> = files
            .iter()
            .take(n)
            .filter_map(|p| {
                let mut raw = RawFile::open(p).ok()?;
                let flip = raw.info().flip;
                let img = orient(decode_preview(raw.preview_for_width(384).ok()?).ok()?, flip);
                Some((p.file_name()?.to_string_lossy().into_owned(), fingerprint(&img)))
            })
            .collect();
        for w in fps.windows(2) {
            let (a, b) = (&w[0].1, &w[1].1);
            println!("{} -> {}: look {:.1} hist {:.2} hash {} | {}", w[0].0, w[1].0, look_distance(&a.look, &b.look), hist_distance(&a.hist, &b.hist), hash_distance(a.dhash, b.dhash), Similarity::ALL.iter().filter(|l| similar(a, b, **l)).map(|l| l.label()).collect::<Vec<_>>().join(","));
        }
    }
}
