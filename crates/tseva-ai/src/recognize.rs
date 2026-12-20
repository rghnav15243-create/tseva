//! Face recognition for the People view: YuNet finds faces (whole frame plus tiles, so
//! small faces in group photos are found too), SFace (Apache-2.0, OpenCV zoo) turns each
//! into a 128-number description. Two faces of the same person have a cosine similarity
//! above ~0.36 (OpenCV's published threshold). Everything runs here; nothing is sent out.

use super::*;

pub const SFACE_FILE: &str = "face_recognition_sface_2021dec.onnx";
/// Length of a face description.
pub const FACE_DIM: usize = 128;
/// OpenCV's threshold for "same person" (cosine).
pub const SAME_PERSON: f32 = 0.363;

/// SFace's alignment template for 112×112 crops (ArcFace's five points).
const TEMPLATE: [[f32; 2]; 5] = [[38.2946, 51.6963], [73.5318, 51.5014], [56.0252, 71.7366], [41.5493, 92.3655], [70.7299, 92.2041]];

#[derive(Debug, Clone)]
pub struct FoundFace {
    pub bbox: BBox,
    pub score: f32,
    pub points: [[f32; 2]; 5],
    /// Unit-length description (FACE_DIM numbers).
    pub embedding: Vec<f32>,
    /// A small square JPEG of the face (for the People view's cards).
    pub crop: Vec<u8>,
}

pub struct FaceRecognizer {
    yunet: Plan,
    sface: Plan,
}

/// The first model folder that has `file` (see [model_dirs]).
pub fn find_model_file(data_dir: Option<&Path>, file: &str) -> Option<PathBuf> {
    model_dirs(data_dir).into_iter().map(|d| d.join(file)).find(|p| p.is_file())
}

pub fn cosine(a: &[f32], b: &[f32]) -> f32 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}

pub fn normalize(v: &mut [f32]) {
    let n = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    if n > 0.0 {
        v.iter_mut().for_each(|x| *x /= n);
    }
}

impl FaceRecognizer {
    /// Loads YuNet and SFace from the model folders. None if either is missing.
    pub fn load(data_dir: Option<&Path>) -> Result<Self> {
        let y = find_model_file(data_dir, YUNET_FILE).ok_or_else(|| AiError(format!("{YUNET_FILE} missing")))?;
        let s = find_model_file(data_dir, SFACE_FILE).ok_or_else(|| AiError(format!("{SFACE_FILE} missing")))?;
        let yunet = load(y.parent().unwrap(), YUNET_FILE)?;
        let sface = tract_onnx::onnx()
            .model_for_path(&s)?
            .with_input_fact(0, InferenceFact::dt_shape(f32::datum_type(), [1usize, 3, 112, 112]))?
            .into_optimized()?
            .into_runnable()?;
        Ok(Self { yunet, sface })
    }

    /// Faces big enough to recognise (eyes at least 14 px apart, not in full profile),
    /// each with its description.
    pub fn find(&self, img: &RgbImage) -> Result<Vec<FoundFace>> {
        let (w, h) = (img.width(), img.height());
        let mut found = yunet_detect(&self.yunet, img, 0.7)?;
        // Small faces: 2×2 overlapping tiles on big images.
        if w.max(h) > 900 {
            let (tw, th) = ((w as f32 * 0.6) as u32, (h as f32 * 0.6) as u32);
            for (ox, oy) in [(0, 0), (w - tw, 0), (0, h - th), (w - tw, h - th)] {
                let tile = image::imageops::crop_imm(img, ox, oy, tw, th).to_image();
                for (b, s, mut p) in yunet_detect(&self.yunet, &tile, 0.7)? {
                    p.iter_mut().for_each(|q| *q = [q[0] + ox as f32, q[1] + oy as f32]);
                    found.push((BBox { x: b.x + ox as f32, y: b.y + oy as f32, ..b }, s, p));
                }
            }
            found = nms(found, 0.3);
        }
        let mut out = Vec::new();
        for (bbox, score, points) in found {
            let f = Face { bbox, score, points, eyes_open: [1.0; 2], smile: 0.0 };
            if f.eye_distance() < 14.0 || f.turn() > 0.7 {
                continue;
            }
            let embedding = self.embed(img, &points)?;
            out.push(FoundFace { bbox, score, points, embedding, crop: face_jpeg(img, &bbox) });
        }
        Ok(out)
    }

    /// The face aligned to SFace's 112×112 template, as an image (for checks).
    pub fn aligned(img: &RgbImage, pts: &[[f32; 2]; 5]) -> RgbImage {
        // Maps template pixels to photo pixels.
        let (a, b, tx, ty) = similarity(&TEMPLATE, pts);
        RgbImage::from_fn(112, 112, |x, y| {
            let (x, y) = (x as f32, y as f32);
            let p = sample(img, a * x - b * y + tx, b * x + a * y + ty);
            image::Rgb([p[0].round() as u8, p[1].round() as u8, p[2].round() as u8])
        })
    }

    /// A close-up of the face for looking at expressions: turned upright (eyes level) and
    /// centred, with some hair and chin around it, `size` px square.
    pub fn closeup(img: &RgbImage, pts: &[[f32; 2]; 5], size: u32) -> RgbImage {
        let (a, b, tx, ty) = similarity(&TEMPLATE, pts);
        // The SFace template spans 112 px; this frame is 160 px wide, a bit higher up.
        let span = 160.0 / size as f32;
        RgbImage::from_fn(size, size, |x, y| {
            let u = -24.0 + (x as f32 + 0.5) * span;
            let v = -14.0 + (y as f32 + 0.5) * span;
            let p = sample(img, a * u - b * v + tx, b * u + a * v + ty);
            image::Rgb([p[0].round() as u8, p[1].round() as u8, p[2].round() as u8])
        })
    }

    /// The unit-length description of the face with these five points.
    pub fn embed(&self, img: &RgbImage, pts: &[[f32; 2]; 5]) -> Result<Vec<f32>> {
        let crop = Self::aligned(img, pts);
        // RGB, 0..255, no normalising (OpenCV's FaceRecognizerSF).
        let mut data = vec![0f32; 3 * 112 * 112];
        for (i, p) in crop.pixels().enumerate() {
            for c in 0..3 {
                data[c * 112 * 112 + i] = p[c] as f32;
            }
        }
        let t: Tensor = tract_ndarray::Array4::from_shape_vec((1, 3, 112, 112), data).expect("shape").into();
        let out = self.sface.run(tvec!(t.into()))?;
        let mut v = f32s(&out[0])?;
        normalize(&mut v);
        Ok(v)
    }
}

/// The face with some room around it, 128 px square, as JPEG.
pub fn face_jpeg(img: &RgbImage, b: &BBox) -> Vec<u8> {
    let side = (b.w.max(b.h) * 1.6).max(8.0);
    let (cx, cy) = (b.x + b.w / 2.0, b.y + b.h / 2.0);
    let n = 128u32;
    let s = side / n as f32;
    let crop = RgbImage::from_fn(n, n, |x, y| {
        let p = sample(img, cx - side / 2.0 + (x as f32 + 0.5) * s, cy - side / 2.0 + (y as f32 + 0.5) * s);
        image::Rgb([p[0] as u8, p[1] as u8, p[2] as u8])
    });
    let mut out = Vec::new();
    let _ = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 85).encode_image(&crop);
    out
}

/// Groups face descriptions: average-linkage clustering, merging while the average
/// similarity between two groups is at least `min_sim`. Returns a group number per face
/// (groups numbered from 0 by size, biggest first).
pub fn cluster(embs: &[&[f32]], min_sim: f32) -> Vec<usize> {
    let n = embs.len();
    if n == 0 {
        return Vec::new();
    }
    // Start from single faces; join the closest pair each round (n is a few thousand at most).
    let mut groups: Vec<Vec<usize>> = (0..n).map(|i| vec![i]).collect();
    // Pairwise similarity, recomputed for merged groups as an average.
    let mut sim = vec![0f32; n * n];
    for i in 0..n {
        for j in i + 1..n {
            let s = cosine(embs[i], embs[j]);
            sim[i * n + j] = s;
            sim[j * n + i] = s;
        }
    }
    let mut alive: Vec<bool> = vec![true; n];
    // Each group's most similar other group (cached; rows are redone only when needed).
    let row_best = |sim: &[f32], alive: &[bool], i: usize| -> (f32, usize) {
        let mut b = (f32::MIN, usize::MAX);
        for k in 0..n {
            if k != i && alive[k] && sim[i * n + k] > b.0 {
                b = (sim[i * n + k], k);
            }
        }
        b
    };
    let mut best: Vec<(f32, usize)> = (0..n).map(|i| row_best(&sim, &alive, i)).collect();
    loop {
        let Some(i) = (0..n).filter(|&i| alive[i] && best[i].1 != usize::MAX).max_by(|&a, &b| best[a].0.total_cmp(&best[b].0)) else { break };
        let (s, j) = best[i];
        if s < min_sim {
            break;
        }
        let (ni, nj) = (groups[i].len() as f32, groups[j].len() as f32);
        for k in 0..n {
            if alive[k] && k != i && k != j {
                let s = (sim[i * n + k] * ni + sim[j * n + k] * nj) / (ni + nj);
                sim[i * n + k] = s;
                sim[k * n + i] = s;
            }
        }
        let moved = std::mem::take(&mut groups[j]);
        groups[i].extend(moved);
        alive[j] = false;
        best[j] = (f32::MIN, usize::MAX);
        best[i] = row_best(&sim, &alive, i);
        for k in 0..n {
            if !alive[k] || k == i {
                continue;
            }
            if best[k].1 == i || best[k].1 == j {
                best[k] = row_best(&sim, &alive, k);
            } else if sim[k * n + i] > best[k].0 {
                best[k] = (sim[k * n + i], i);
            }
        }
    }
    let mut live: Vec<&Vec<usize>> = groups.iter().filter(|g| !g.is_empty()).collect();
    live.sort_by_key(|g| std::cmp::Reverse(g.len()));
    let mut out = vec![0; n];
    for (gi, g) in live.iter().enumerate() {
        for &f in g.iter() {
            out[f] = gi;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clusters_by_similarity() {
        let v = |a: f32, b: f32| {
            let mut x = vec![a, b, 0.1];
            normalize(&mut x);
            x
        };
        let e = [v(1.0, 0.0), v(0.95, 0.05), v(0.0, 1.0), v(0.05, 0.97), v(0.02, 1.0)];
        let refs: Vec<&[f32]> = e.iter().map(|x| x.as_slice()).collect();
        let g = cluster(&refs, 0.8);
        assert_eq!(g[2], g[3]);
        assert_eq!(g[3], g[4]);
        assert_eq!(g[0], g[1]);
        assert_ne!(g[0], g[2]);
        assert_eq!(g[2], 0, "biggest group first");
    }
}
