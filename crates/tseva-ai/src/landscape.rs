//! Landscape masks: sky, water, vegetation, mountains, natural ground, artificial ground and
//! architecture, from DETR ResNet-50 panoptic (Apache-2.0, Facebook AI; ONNX by Hugging Face's
//! Xenova). Its COCO panoptic "stuff" classes are grouped into Lightroom's landscape kinds.
//! (SegFormer's ADE20K weights would fit too, but their licence forbids commercial use.)

use super::*;
use std::sync::OnceLock;

pub const LANDSCAPE_FILE: &str = "detr_resnet50_panoptic.onnx";

/// The kinds, in the order the maps are returned.
pub const LANDSCAPE_KINDS: [&str; 7] = ["Sky", "Water", "Vegetation", "Mountains", "Natural Ground", "Artificial Ground", "Architecture"];

/// COCO panoptic category ids in each kind.
const GROUPS: [&[usize]; 7] = [
    &[187],                                                 // sky-other-merged
    &[148, 155, 178],                                       // river, sea, water-other
    &[184, 193, 119, 64],                                   // tree, grass, flower, potted plant
    &[192, 198],                                            // mountain (incl. hill), rock
    &[194, 154, 159, 125, 145],                             // dirt, sand, snow, gravel, playing field
    &[149, 191, 147, 144, 161, 190],                        // road, pavement, railroad, platform, stairs, floor
    &[197, 128, 151, 95, 166, 185, 171, 175, 176, 177, 199], // building, house, roof, bridge, tent, fence, walls
];

/// Input size: long side 640, sides multiples of 32.
const LONG: u32 = 640;

pub struct Landscape {
    path: PathBuf,
    plan: OnceLock<Option<(crate::gpuexec::Runner, u32, u32)>>,
}

impl Landscape {
    pub fn new(dir: &Path) -> Option<Self> {
        let path = dir.join(LANDSCAPE_FILE);
        path.is_file().then(|| Self { path, plan: OnceLock::new() })
    }

    /// RGB8 → one map (width, height, 0..1) per kind in [`LANDSCAPE_KINDS`]. The model runs
    /// at a fixed landscape or portrait shape; the photo is fitted into it.
    pub fn run_rgb(&self, rgb: &[u8], w: u32, h: u32) -> Option<Vec<(usize, usize, Vec<f32>)>> {
        let img = RgbImage::from_raw(w, h, rgb.to_vec())?;
        let portrait = h > w;
        // One fixed shape (landscape); a portrait photo is turned to fit it.
        let img = if portrait { image::imageops::rotate90(&img) } else { img };
        let (iw, ih) = (img.width(), img.height());
        let (mw, mh) = (LONG, ((LONG as f32 * ih as f32 / iw as f32 / 32.0).round() as u32).clamp(4, 20) * 32);
        let (plan, pw, ph) = self
            .plan
            .get_or_init(|| {
                let shape = [1, 3, mh as usize, mw as usize];
                let path = self.path.clone();
                let r = crate::timing::time("landscape load", || {
                    crate::gpuexec::Runner::new(&self.path, &[(f32::datum_type(), &shape), (i64::datum_type(), &[1, 64, 64])], move || depth::load_fixed(&path, &[(f32::datum_type(), &shape), (i64::datum_type(), &[1, 64, 64])]))
                });
                Some((r, mw, mh))
            })
            .as_ref()?;
        let (pw, ph) = (*pw, *ph);
        let small = image::imageops::resize(&img, pw, ph, image::imageops::FilterType::Triangle);
        let input = segment::rgb_tensor(&small, 255.0, [0.485, 0.456, 0.406], [0.229, 0.224, 0.225]);
        let mask: Tensor = tract_ndarray::Array3::<i64>::ones((1, 64, 64)).into();
        let out = crate::timing::time("landscape run", || plan.run(tvec!(input.into(), mask.into()))).map_err(|e| eprintln!("landscape model: {e}")).ok()?;
        let logits = f32s(&out[0]).ok()?;
        let masks = f32s(&out[2]).ok()?;
        let shape = out[2].shape().to_vec();
        let (q, gh, gw) = (shape[1], shape[2], shape[3]);
        let classes = logits.len() / q;
        // Per query: class probabilities (the last class is "nothing").
        let probs: Vec<Vec<f32>> = (0..q).map(|i| softmax(&logits[i * classes..(i + 1) * classes])).collect();
        let n = gw * gh;
        let mut kinds = vec![vec![0f32; n]; 7];
        let mut total = vec![1e-4f32; n];
        for (i, p) in probs.iter().enumerate() {
            let thing = 1.0 - p[classes - 1];
            if thing < 0.05 {
                continue;
            }
            let share: Vec<f32> = GROUPS.iter().map(|g| g.iter().filter_map(|c| p.get(*c)).sum()).collect();
            let m = &masks[i * n..(i + 1) * n];
            for k in 0..n {
                let s = 1.0 / (1.0 + (-m[k]).exp());
                total[k] += thing * s;
                for (g, sh) in share.iter().enumerate() {
                    if *sh > 0.01 {
                        kinds[g][k] += sh * s;
                    }
                }
            }
        }
        let back = |v: &[f32]| -> (usize, usize, Vec<f32>) {
            // Grid → the photo's orientation (undo the turn for portraits).
            if !portrait {
                return (gw, gh, v.to_vec());
            }
            let mut o = vec![0f32; n];
            // rotate90 (clockwise) mapped (x, y) → (H-1-y, x); undo it.
            for y in 0..gh {
                for x in 0..gw {
                    o[(gw - 1 - x) * gh + y] = v[y * gw + x];
                }
            }
            (gh, gw, o)
        };
        Some(kinds.iter().map(|g| back(&g.iter().zip(&total).map(|(a, t)| (a / t).clamp(0.0, 1.0)).collect::<Vec<_>>())).collect())
    }
}
