//! Segmentation for AI masks: Subject (U²-Net small, Apache-2.0) and People (PP-HumanSeg,
//! Apache-2.0). Each model loads on first use. Results are coarse probability maps (0..1);
//! the editing engine sharpens their edges against the photo.

use super::*;
use std::sync::OnceLock;

pub const SUBJECT_FILE: &str = "subject_u2netp.onnx";
pub const PERSON_FILE: &str = "person_segmentation_pphumanseg.onnx";
/// MobileSAM (Apache-2.0): outlines a whole object from a box around it.
pub const SAM_ENCODER_FILE: &str = "mobile_sam_image_encoder.onnx";
pub const SAM_DECODER_FILE: &str = "sam_mask_decoder_multi.onnx";

pub struct Segmenter {
    dir: PathBuf,
    subject: OnceLock<Option<Plan>>,
    person: OnceLock<Option<Plan>>,
    nanodet: OnceLock<Option<Plan>>,
    sam: OnceLock<Option<(crate::gpuexec::Runner, Plan)>>,
    /// The last image's SAM embedding (encoding is the slow half): a key for the image, the
    /// embedding and its scale.
    sam_emb: std::sync::Mutex<Option<(u64, TValue, f32)>>,
}

/// The SAM models with fixed input sizes: a 1024² image, and one box (two corner points).
fn load_sam(dir: &Path) -> Result<(crate::gpuexec::Runner, Plan)> {
    let (e, d) = (dir.join(SAM_ENCODER_FILE), dir.join(SAM_DECODER_FILE));
    if !e.is_file() || !d.is_file() {
        return Err(AiError("SAM model missing".into()));
    }
    let fact = |s: &[usize]| InferenceFact::dt_shape(f32::datum_type(), s);
    let e2 = e.clone();
    let enc = crate::gpuexec::Runner::new(&e, &[(f32::datum_type(), &[1024, 1024, 3])], move || {
        let fact = |s: &[usize]| InferenceFact::dt_shape(f32::datum_type(), s);
        Ok(tract_onnx::onnx().model_for_path(&e2)?.with_input_fact(0, fact(&[1024, 1024, 3]))?.into_optimized()?.into_runnable()?)
    });
    let mut dec = tract_onnx::onnx()
        .model_for_path(&d)?
        .with_input_fact(0, fact(&[1, 256, 64, 64]))?
        .with_input_fact(1, fact(&[1, 2, 2]))?
        .with_input_fact(2, fact(&[1, 2]))?
        .with_input_fact(3, fact(&[1, 1, 256, 256]))?
        .with_input_fact(4, fact(&[1]))?
        .with_input_fact(5, fact(&[2]))?;
    // Only the scores and the 256² masks: the full-size output depends on a runtime size.
    let outs = dec.output_outlets()?.to_vec();
    dec.select_output_outlets(&[outs[1], outs[2]])?;
    Ok((enc, dec.into_optimized()?.into_runnable()?))
}

impl Segmenter {
    pub fn new(dir: &Path) -> Self {
        Self { dir: dir.to_path_buf(), subject: OnceLock::new(), person: OnceLock::new(), nanodet: OnceLock::new(), sam: OnceLock::new(), sam_emb: Default::default() }
    }

    /// Each box's object, outlined by SAM: full-size maps (w×h, 0..1). None without SAM.
    fn sam_boxes(&self, img: &RgbImage, boxes: &[BBox]) -> Option<Vec<Vec<f32>>> {
        let (enc, dec) = self.sam.get_or_init(|| load_sam(&self.dir).map_err(|e| eprintln!("{e}")).ok()).as_ref()?;
        let (w, h) = (img.width() as usize, img.height() as usize);
        let (emb, s) = self.sam_embed(enc, img)?;
        let mut maps = Vec::new();
        for b in boxes {
            // A box is its two corners (labels 2, 3); a click is one point (label 1) and the
            // padding point (label -1).
            let click = b.w < 1.0 && b.h < 1.0;
            let pts = if click { vec![b.x * s, b.y * s, 0.0, 0.0] } else { vec![b.x * s, b.y * s, (b.x + b.w) * s, (b.y + b.h) * s] };
            let pts: Tensor = tract_ndarray::Array3::from_shape_vec((1, 2, 2), pts).ok()?.into();
            let labels: Tensor = tract_ndarray::Array2::from_shape_vec((1, 2), if click { vec![1f32, -1.0] } else { vec![2f32, 3.0] }).ok()?.into();
            let mask_in: Tensor = tract_ndarray::Array4::<f32>::zeros((1, 1, 256, 256)).into();
            let out = dec
                .run(tvec!(emb.clone(), pts.into(), labels.into(), mask_in.into(), tensor1(&[0f32]).into(), tensor1(&[1024f32, 1024.0]).into()))
                .map_err(|e| eprintln!("SAM: {e}"))
                .ok()?;
            let iou = f32s(&out[0]).ok()?;
            let low = f32s(&out[1]).ok()?;
            let n = low.len() / (256 * 256);
            // The candidate the model is surest of; a bigger one when it's nearly as sure
            // (the whole animal rather than a part of it).
            let area = |k: usize| low[k * 65536..(k + 1) * 65536].iter().filter(|v| **v > 0.0).count() as f32;
            let best = (0..n.min(iou.len())).max_by(|a, b| (iou[*a] + 0.05 * (area(*a) / area(*b).max(1.0)).min(2.0).ln()).total_cmp(&(iou[*b] + 0.05 * (area(*b) / area(*a).max(1.0)).min(2.0).ln())))?;
            let m = &low[best * 65536..(best + 1) * 65536];
            // Logits on a 256² grid over the 1024² frame → this image, 0..1.
            let k = s / 4.0;
            let mut map = vec![0f32; w * h];
            for y in 0..h {
                let gy = ((y as f32 + 0.5) * k - 0.5).clamp(0.0, 255.0);
                let (y0, fy) = (gy as usize, gy.fract());
                let y1 = (y0 + 1).min(255);
                for x in 0..w {
                    let gx = ((x as f32 + 0.5) * k - 0.5).clamp(0.0, 255.0);
                    let (x0, fx) = (gx as usize, gx.fract());
                    let x1 = (x0 + 1).min(255);
                    let v = (m[y0 * 256 + x0] * (1.0 - fx) + m[y0 * 256 + x1] * fx) * (1.0 - fy) + (m[y1 * 256 + x0] * (1.0 - fx) + m[y1 * 256 + x1] * fx) * fy;
                    map[y * w + x] = 1.0 / (1.0 + (-v * 2.0).exp());
                }
            }
            maps.push(map);
        }
        Some(maps)
    }

    /// The SAM image embedding, reused while the same image is asked about again.
    fn sam_embed(&self, enc: &crate::gpuexec::Runner, img: &RgbImage) -> Option<(TValue, f32)> {
        let (w, h) = (img.width() as usize, img.height() as usize);
        let mut key: u64 = 0xcbf29ce484222325 ^ ((w as u64) << 32 | h as u64);
        for b in img.as_raw().iter().step_by(97) {
            key = (key ^ *b as u64).wrapping_mul(0x100000001b3);
        }
        let s = 1024.0 / w.max(h) as f32;
        if let Some((k, e, sc)) = self.sam_emb.lock().ok()?.as_ref() {
            if *k == key {
                return Some((e.clone(), *sc));
            }
        }
        let (rw, rh) = (((w as f32 * s).round() as u32).clamp(1, 1024), ((h as f32 * s).round() as u32).clamp(1, 1024));
        let small = image::imageops::resize(img, rw, rh, image::imageops::FilterType::Triangle);
        // Padding with the mean colour: zero after the model's own normalising.
        let mean = [123.675f32, 116.28, 103.53];
        let mut data: Vec<f32> = (0..1024 * 1024).flat_map(|_| mean).collect();
        for (x, y, p) in small.enumerate_pixels() {
            let o = (y as usize * 1024 + x as usize) * 3;
            data[o..o + 3].copy_from_slice(&p.0.map(|v| v as f32));
        }
        let input: Tensor = tract_ndarray::Array3::from_shape_vec((1024, 1024, 3), data).ok()?.into();
        let emb = enc.run(tvec!(input.into())).map_err(|e| eprintln!("SAM: {e}")).ok()?.remove(0);
        *self.sam_emb.lock().ok()? = Some((key, emb.clone(), s));
        Some((emb, s))
    }

    /// Objects mask: the thing inside a box (or under a click: a box smaller than a pixel),
    /// given in pixels of `rgb`. A full-size map (w×h, 0..1).
    pub fn object(&self, rgb: &[u8], w: u32, h: u32, b: [f32; 4]) -> Option<Vec<f32>> {
        let img = RgbImage::from_raw(w, h, rgb.to_vec())?;
        let bb = BBox { x: b[0].min(b[2]), y: b[1].min(b[3]), w: (b[2] - b[0]).abs(), h: (b[3] - b[1]).abs() };
        self.sam_boxes(&img, &[bb])?.into_iter().next()
    }

    /// For the editing engine: RGB8 bytes → maps (width, height, 0..1) for kind 0 (subject,
    /// one map) or 1 (people, one map per person, biggest first).
    pub fn run_rgb(&self, rgb: &[u8], w: u32, h: u32, kind: u8) -> Option<Vec<(usize, usize, Vec<f32>)>> {
        let img = RgbImage::from_raw(w, h, rgb.to_vec())?;
        match kind {
            0 => self.subject(&img).ok().map(|(s, v)| vec![(s, s, v)]),
            1 => self.people(&img).ok().map(|maps| maps.into_iter().map(|v| (w as usize, h as usize, v)).collect()),
            3 => self.animals(&img).ok().map(|maps| maps.into_iter().map(|v| (w as usize, h as usize, v)).collect()),
            _ => None,
        }
    }

    /// Everyone in the photo: people are found with the object detector, then each one is
    /// cut out by the person model (made for portrait-shaped crops). Image-sized map.
    pub fn people(&self, img: &RgbImage) -> Result<Vec<Vec<f32>>> {
        let det = self.nanodet.get_or_init(|| load(&self.dir, NANODET_FILE).ok()).as_ref().ok_or_else(|| AiError("detector missing".into()))?;
        let (w, h) = (img.width() as usize, img.height() as usize);
        let mut maps = Vec::new();
        // Biggest people first; tiny far-away ones are skipped (they'd cost time for a few pixels).
        let mut found: Vec<(BBox, f32)> = detect_all(det, img)?.into_iter().filter(|s| s.class == "person" && s.score >= 0.4).map(|s| (s.bbox, s.score)).collect();
        found.sort_by(|a, b| (b.0.w * b.0.h).total_cmp(&(a.0.w * a.0.h)));
        if std::env::var_os("TSEVA_DEBUG_PEOPLE").is_some() {
            for (b, sc) in &found {
                eprintln!("  box x {:.0} y {:.0} w {:.0} h {:.0}  score {sc:.2}", b.x, b.y, b.w, b.h);
            }
        }
        // 0. One person boxed as a top half and a bottom half (stacked, same width): one box.
        loop {
            let pair = (0..found.len()).flat_map(|i| (0..found.len()).map(move |j| (i, j))).find(|&(i, j)| {
                let (a, b) = (&found[i].0, &found[j].0);
                if i == j || a.y > b.y {
                    return false;
                }
                let x_ov = ((a.x + a.w).min(b.x + b.w) - a.x.max(b.x)).max(0.0) / a.w.min(b.w);
                let x_span = (a.x + a.w).max(b.x + b.w) - a.x.min(b.x);
                let y_ov = ((a.y + a.h).min(b.y + b.h) - b.y).max(0.0);
                let gap = b.y - (a.y + a.h);
                x_ov > 0.75 && x_span < a.w.max(b.w) * 1.15 && y_ov < a.h.min(b.h) * 0.3 && gap < a.h.min(b.h) * 0.1
            });
            let Some((i, j)) = pair else { break };
            let (a, b) = (found[i].0, found[j].0);
            let u = BBox { x: a.x.min(b.x), y: a.y, w: (a.x + a.w).max(b.x + b.w) - a.x.min(b.x), h: (b.y + b.h).max(a.y + a.h) - a.y };
            let sc = found[i].1.max(found[j].1);
            found[i] = (u, sc);
            found.remove(j);
        }
        // 1. Parts of a person the detector boxed again: the head / upper body (inside a
        //    bigger box, at its top) or the lower body (inside, at its bottom, nearly as wide).
        //    A child held in someone's arms is neither, so keeps their own box.
        let part = |b: &BBox, big: &BBox| {
            big.overlap_of(b) > 0.8
                && b.area() < big.area() * 0.65
                && ((b.y - big.y < big.h * 0.15 && b.h < big.h * 0.75) || ((big.y + big.h) - (b.y + b.h) < big.h * 0.1 && b.w > big.w * 0.7))
        };
        let parts: Vec<usize> = (0..found.len()).filter(|&i| found.iter().enumerate().any(|(j, (big, _))| j != i && part(&found[i].0, big))).collect();
        let mut kept: Vec<(BBox, f32)> = found.iter().enumerate().filter(|(i, _)| !parts.contains(i)).map(|(_, b)| *b).collect();
        // 2. A weak box mostly over a stronger person (a tree trunk behind someone's head):
        //    only if the detector is fairly sure.
        let weak = |i: usize| kept.iter().enumerate().any(|(j, (o, sc))| j != i && *sc > kept[i].1 && o.overlap_of(&kept[i].0) > 0.35 && kept[i].1 < 0.65);
        let weak: Vec<usize> = (0..kept.len()).filter(|i| weak(*i)).collect();
        kept = kept.into_iter().enumerate().filter(|(i, _)| !weak.contains(i)).map(|(_, b)| b).collect();
        // 3. A box around two or more people side by side (people hugging, a group) isn't a
        //    person: the people in it have their own boxes.
        let group = |i: usize| {
            let a = &kept[i].0;
            let inside: Vec<&BBox> = kept.iter().enumerate().filter(|(j, (o, _))| *j != i && a.overlap_of(o) > 0.6 && o.area() < a.area() * 0.85).map(|(_, (o, _))| o).collect();
            let xs: Vec<f32> = inside.iter().map(|o| o.x + o.w / 2.0).collect();
            let spread = xs.iter().cloned().fold(f32::MIN, f32::max) - xs.iter().cloned().fold(f32::MAX, f32::min);
            inside.len() >= 2 && spread > a.w * 0.3
        };
        let groups: Vec<usize> = (0..kept.len()).filter(|i| group(*i)).collect();
        let mut boxes: Vec<BBox> = kept.into_iter().enumerate().filter(|(i, _)| !groups.contains(i)).map(|(_, (b, _))| b).collect();
        boxes.truncate(16);
        if boxes.is_empty() {
            return Ok(maps);
        }
        // Load both models once, then cut people out in parallel.
        self.person.get_or_init(|| load(&self.dir, PERSON_FILE).ok());
        self.subject.get_or_init(|| load(&self.dir, SUBJECT_FILE).ok());
        let next = std::sync::atomic::AtomicUsize::new(0);
        let threads = std::thread::available_parallelism().map_or(4, |n| n.get()).min(boxes.len()).max(1);
        let cut: Vec<Option<Cut>> = std::thread::scope(|sc| {
            let jobs: Vec<_> = (0..threads)
                .map(|_| {
                    sc.spawn(|| {
                        let mut out = Vec::new();
                        loop {
                            let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                            let Some(b) = boxes.get(i) else { break };
                            out.push((i, self.cut_person(img, b, i < 8)));
                        }
                        out
                    })
                })
                .collect();
            let mut all: Vec<Option<Cut>> = (0..boxes.len()).map(|_| None).collect();
            for j in jobs {
                for (i, c) in j.join().unwrap_or_default() {
                    all[i] = c;
                }
            }
            all
        });
        let kept: Vec<(BBox, Cut)> = boxes.iter().zip(cut).filter_map(|(b, c)| Some((*b, c?))).collect();
        for (bi, (_, c)) in kept.iter().enumerate() {
            let Cut { x0, y0, x1, y1, px, py, side, s, ref m, fade } = *c;
            let mut map = vec![0f32; w * h];
            let k = s as f32 / side as f32;
            for y in y0..y1 {
                // Fade out towards the box's edges (not at the photo's edges), so a box never
                // shows as a straight line through a neighbour.
                let fy = edge_fade(y as f32 + 0.5, y0 as f32, y1 as f32, fade[1], y0 == 0, y1 as usize == h);
                for x in x0..x1 {
                    let fx = edge_fade(x as f32 + 0.5, x0 as f32, x1 as f32, fade[0], x0 == 0, x1 as usize == w);
                    // Bilinear sample of the crop's map.
                    let gx = (((x - x0 + px) as f32 + 0.5) * k - 0.5).clamp(0.0, (s - 1) as f32);
                    let gy = (((y - y0 + py) as f32 + 0.5) * k - 0.5).clamp(0.0, (s - 1) as f32);
                    let (ix, iy) = (gx as usize, gy as usize);
                    let (jx, jy) = ((ix + 1).min(s - 1), (iy + 1).min(s - 1));
                    let (tx, ty) = (gx - ix as f32, gy - iy as f32);
                    let v = (m[iy * s + ix] * (1.0 - tx) + m[iy * s + jx] * tx) * (1.0 - ty) + (m[jy * s + ix] * (1.0 - tx) + m[jy * s + jx] * tx) * ty;
                    // Where boxes overlap, a pixel belongs to the person whose box it sits
                    // more centrally in, so two people hugging stay two people.
                    let (cx, cy) = (x as f32 + 0.5, y as f32 + 0.5);
                    let near = |b: &BBox| {
                        let (u, v) = ((cx - b.x - b.w / 2.0) / (b.w / 2.0), (cy - b.y - b.h / 2.0) / (b.h / 2.0));
                        (-(u * u + v * v) * 2.0).exp()
                    };
                    let mine = near(&kept[bi].0);
                    let best = kept.iter().enumerate().filter(|(j, (b, _))| *j != bi && b.contains(cx, cy)).map(|(_, (b, _))| near(b)).fold(0.0f32, f32::max);
                    let share = if best <= 0.0 { 1.0 } else { (mine / (mine + best) * 2.0).min(1.0).powi(3) };
                    map[y as usize * w + x as usize] = v * fx * fy * share;
                }
            }
            // A detection the cut-out found nothing in isn't a person to list.
            if map.iter().filter(|v| **v > 0.5).count() > 40 {
                maps.push(map);
            }
        }
        Ok(maps)
    }

    /// Birds and other animals: each one the detector finds is cut out with the salient-object
    /// model on a crop around it (with the real surroundings, which that model needs to tell
    /// feathers from leaves). With nothing found, the main subject. Image-sized map.
    /// Every animal in the photo: one full-size map (w×h, 0..1) each, biggest first.
    pub fn animals(&self, img: &RgbImage) -> Result<Vec<Vec<f32>>> {
        let det = self.nanodet.get_or_init(|| load(&self.dir, NANODET_FILE).ok()).as_ref().ok_or_else(|| AiError("detector missing".into()))?;
        let (w, h) = (img.width() as usize, img.height() as usize);
        const ANIMALS: [&str; 10] = ["bird", "cat", "dog", "horse", "sheep", "cow", "elephant", "bear", "zebra", "giraffe"];
        let min: f32 = std::env::var("TSEVA_ANIMAL_MIN").ok().and_then(|v| v.parse().ok()).unwrap_or(0.25);
        let found: Vec<(BBox, f32)> = detect_all(det, img)?.into_iter().filter(|s| ANIMALS.contains(&s.class) && s.score >= min).map(|s| (s.bbox, s.score)).collect();
        // The same animal boxed twice (whole, and a part of it): keep the surer, bigger one.
        let mut boxes: Vec<BBox> = Vec::new();
        let mut order: Vec<&(BBox, f32)> = found.iter().collect();
        order.sort_by(|a, b| (b.0.w * b.0.h).total_cmp(&(a.0.w * a.0.h)));
        for (b, _) in order {
            if !boxes.iter().any(|o| o.overlap_of(b) > 0.85) {
                boxes.push(*b);
            }
        }
        boxes.truncate(12);
        if std::env::var_os("TSEVA_DEBUG_PEOPLE").is_some() {
            for (b, sc) in &found {
                eprintln!("  animal x {:.0} y {:.0} w {:.0} h {:.0}  score {sc:.2}", b.x, b.y, b.w, b.h);
            }
        }
        if !boxes.is_empty() {
            if let Some(maps) = self.sam_boxes(img, &boxes) {
                return Ok(Self::merge_parts(maps));
            }
        }
        let mut map = vec![0f32; w * h];
        if boxes.is_empty() {
            let (s, m) = self.subject(img)?;
            for y in 0..h {
                for x in 0..w {
                    map[y * w + x] = m[(y * s / h) * s + x * s / w];
                }
            }
            return Ok(if map.iter().any(|v| *v > 0.3) { vec![map] } else { Vec::new() });
        }
        let mut maps = Vec::new();
        for b in &boxes {
            let mut map = vec![0f32; w * h];
            // A square crop around the animal, a little bigger than its box.
            let side = (b.w.max(b.h) * 1.3).min(w.max(h) as f32);
            let (cx, cy) = (b.x + b.w / 2.0, b.y + b.h / 2.0);
            let x0 = (cx - side / 2.0).clamp(0.0, (w as f32 - side).max(0.0)) as u32;
            let y0 = (cy - side / 2.0).clamp(0.0, (h as f32 - side).max(0.0)) as u32;
            let (cw, ch) = ((side as u32).min(w as u32 - x0), (side as u32).min(h as u32 - y0));
            if cw < 8 || ch < 8 {
                continue;
            }
            let crop = image::imageops::crop_imm(img, x0, y0, cw, ch).to_image();
            let Ok((s, m)) = self.subject(&crop) else { continue };
            // Keep it to the animal's box (softly), so other bright things nearby stay out.
            let (mx, my) = (b.w * 0.12 + 2.0, b.h * 0.12 + 2.0);
            let (bx0, by0, bx1, by1) = (b.x - mx, b.y - my, b.x + b.w + mx, b.y + b.h + my);
            for y in y0..y0 + ch {
                let fy = edge_fade(y as f32 + 0.5, by0, by1, my, by0 <= 0.0, by1 >= h as f32);
                if fy <= 0.0 {
                    continue;
                }
                for x in x0..x0 + cw {
                    let fx = edge_fade(x as f32 + 0.5, bx0, bx1, mx, bx0 <= 0.0, bx1 >= w as f32);
                    let gx = ((x - x0) as usize * s / cw as usize).min(s - 1);
                    let gy = ((y - y0) as usize * s / ch as usize).min(s - 1);
                    map[y as usize * w + x as usize] = m[gy * s + gx] * fx * fy;
                }
            }
            maps.push(map);
        }
        Ok(maps)
    }

    /// An outline that's mostly inside a bigger one is part of the same animal (its head, boxed
/// again by the detector): folded into it.
fn merge_parts(mut maps: Vec<Vec<f32>>) -> Vec<Vec<f32>> {
    let area = |m: &[f32]| m.iter().filter(|v| **v > 0.5).count();
    maps.sort_by_key(|m| std::cmp::Reverse(area(m)));
    let mut out: Vec<Vec<f32>> = Vec::new();
    for m in maps {
        let a = area(&m);
        if a == 0 {
            continue;
        }
        let host = out.iter().position(|o| o.iter().zip(&m).filter(|(x, y)| **x > 0.5 && **y > 0.5).count() as f32 > a as f32 * 0.6);
        match host {
            Some(i) => {
                for (o, v) in out[i].iter_mut().zip(&m) {
                    *o = o.max(*v);
                }
            }
            None => out.push(m),
        }
    }
    out
}

/// One person's box, padded to a square with neutral grey so they keep their shape, and
    /// cut out. `fine`: also use the salient-object model for a sharp outline (bigger people).
    fn cut_person(&self, img: &RgbImage, b: &BBox, fine: bool) -> Option<Cut> {
        let (w, h) = (img.width(), img.height());
        let (mx, my) = (b.w * 0.12, b.h * 0.08);
        let x0 = (b.x - mx).max(0.0) as u32;
        let y0 = (b.y - my).max(0.0) as u32;
        let x1 = ((b.x + b.w + mx).ceil() as u32).min(w);
        let y1 = ((b.y + b.h + my).ceil() as u32).min(h);
        if x1 <= x0 + 4 || y1 <= y0 + 4 {
            return None;
        }
        let (cw, ch) = (x1 - x0, y1 - y0);
        let side = cw.max(ch);
        let (px, py) = ((side - cw) / 2, (side - ch) / 2);
        let mut sq = RgbImage::from_pixel(side, side, image::Rgb([128, 128, 128]));
        image::imageops::replace(&mut sq, &image::imageops::crop_imm(img, x0, y0, cw, ch).to_image(), px as i64, py as i64);
        // Person model: who is a person; salient-object model: a sharp outline of them.
        // The product keeps the person's shape and drops the background in the box.
        let (ps, pm) = self.person(&sq).ok()?;
        let (s, m) = match fine.then(|| self.subject(&sq).ok()).flatten() {
            Some((ss, sm)) => (
                ss,
                (0..ss * ss)
                    .map(|i| {
                        let (x, y) = (i % ss, i / ss);
                        (sm[i] * (0.25 + 0.75 * pm[(y * ps / ss) * ps + x * ps / ss])).min(1.0)
                    })
                    .collect(),
            ),
            None => (ps, pm),
        };
        Some(Cut { x0, y0, x1, y1, px, py, side, s, m, fade: [mx.max(2.0), my.max(2.0)] })
    }

    /// Main subject (salient object): a `size`×`size` map, 0..1.
    pub fn subject(&self, img: &RgbImage) -> Result<(usize, Vec<f32>)> {
        const S: u32 = 320;
        let plan = self.subject.get_or_init(|| load(&self.dir, SUBJECT_FILE).ok()).as_ref().ok_or_else(|| AiError("subject model missing".into()))?;
        // As rembg feeds it: scaled by the brightest value, then ImageNet mean / std.
        let small = image::imageops::resize(img, S, S, image::imageops::FilterType::Triangle);
        let max = small.pixels().flat_map(|p| p.0).max().unwrap_or(255).max(1) as f32;
        let out = plan.run(tvec!(rgb_tensor(&small, max, [0.485, 0.456, 0.406], [0.229, 0.224, 0.225]).into()))?;
        let v = f32s(&out[0])?;
        let (lo, hi) = v.iter().fold((f32::MAX, f32::MIN), |(a, b), x| (a.min(*x), b.max(*x)));
        let span = (hi - lo).max(1e-6);
        Ok((S as usize, v.iter().map(|x| (x - lo) / span).collect()))
    }

    /// People: a `size`×`size` map, 0..1.
    pub fn person(&self, img: &RgbImage) -> Result<(usize, Vec<f32>)> {
        const S: u32 = 192;
        let plan = self.person.get_or_init(|| load(&self.dir, PERSON_FILE).ok()).as_ref().ok_or_else(|| AiError("person model missing".into()))?;
        let small = image::imageops::resize(img, S, S, image::imageops::FilterType::Triangle);
        let out = plan.run(tvec!(rgb_tensor(&small, 255.0, [0.5; 3], [0.5; 3]).into()))?;
        let v = f32s(&out[0])?;
        let n = (S * S) as usize;
        // Two channels (background, person) → softmax; one channel → already a probability.
        let p = if v.len() >= 2 * n {
            (0..n).map(|i| 1.0 / (1.0 + (v[i] - v[n + i]).exp())).collect()
        } else {
            v.into_iter().take(n).map(|x| x.clamp(0.0, 1.0)).collect()
        };
        Ok((S as usize, p))
    }
}

pub(crate) fn rgb_tensor(img: &RgbImage, scale: f32, mean: [f32; 3], std: [f32; 3]) -> Tensor {
    let (w, h) = (img.width() as usize, img.height() as usize);
    let mut data = vec![0f32; 3 * w * h];
    for (i, p) in img.pixels().enumerate() {
        for c in 0..3 {
            data[c * w * h + i] = (p[c] as f32 / scale - mean[c]) / std[c];
        }
    }
    tract_ndarray::Array4::from_shape_vec((1, 3, h, w), data).expect("shape").into()
}

/// A person cut out of their box: where the box is, and the square map.
struct Cut {
    x0: u32,
    y0: u32,
    x1: u32,
    y1: u32,
    px: u32,
    py: u32,
    side: u32,
    s: usize,
    m: Vec<f32>,
    fade: [f32; 2],
}

/// 1 inside, falling smoothly to 0 at a box edge over `margin` pixels (none at photo edges).
fn edge_fade(v: f32, lo: f32, hi: f32, margin: f32, lo_open: bool, hi_open: bool) -> f32 {
    let mut f: f32 = 1.0;
    if !lo_open {
        f = f.min(((v - lo) / margin).clamp(0.0, 1.0));
    }
    if !hi_open {
        f = f.min(((hi - v) / margin).clamp(0.0, 1.0));
    }
    f * f * (3.0 - 2.0 * f)
}
