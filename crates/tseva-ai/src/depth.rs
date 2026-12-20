//! Depth map for Lens Blur and the Depth Range mask: Depth Anything V2 Small (Apache-2.0,
//! ONNX export by Hugging Face's onnx-community). One run per photo on a ~518 px copy.

use super::*;
use std::collections::HashMap;
use crate::gpuexec::Runner;
use std::sync::{Arc, Mutex};

pub const DEPTH_FILE: &str = "depth_anything_v2_small.onnx";

/// The model, optimised once per input shape (photos of one camera share a shape).
pub struct DepthModel {
    path: PathBuf,
    plans: Mutex<HashMap<(usize, usize), Arc<Runner>>>,
}

/// An ONNX file whose saved intermediate shapes use symbols tract can't unify with fixed
/// ones: those hints are skipped and the shapes worked out from the input.
pub(crate) fn load_fixed(path: &Path, inputs: &[(DatumType, &[usize])]) -> Result<Plan> {
    let mut m = tract_onnx::onnx().with_ignore_output_shapes(true).with_ignore_value_info(true).model_for_path(path)?;
    for (i, (dt, shape)) in inputs.iter().enumerate() {
        m = m.with_input_fact(i, InferenceFact::dt_shape(*dt, *shape))?;
    }
    Ok(m.into_optimized()?.into_runnable()?)
}

impl DepthModel {
    pub fn new(dir: &Path) -> Option<Self> {
        let path = dir.join(DEPTH_FILE);
        path.is_file().then(|| Self { path, plans: Mutex::new(HashMap::new()) })
    }

    /// RGB8 image → (width, height, depth) with depth 0..1, 1 = nearest (relative inverse
    /// depth, so blur grows with the difference as it does through a lens).
    pub fn run_rgb(&self, rgb: &[u8], w: u32, h: u32) -> Option<(usize, usize, Vec<f32>)> {
        let img = RgbImage::from_raw(w, h, rgb.to_vec())?;
        // Long side 518, both sides multiples of 14 (the model's patch size).
        let s = 518.0 / w.max(h) as f32;
        let side = |v: u32| (((v as f32 * s / 14.0).round() as usize).max(4) * 14) as u32;
        let (mw, mh) = (side(w), side(h));
        let small = image::imageops::resize(&img, mw, mh, image::imageops::FilterType::CatmullRom);
        let plan = {
            let mut plans = self.plans.lock().ok()?;
            match plans.get(&(mw as usize, mh as usize)) {
                Some(p) => p.clone(),
                None => {
                    let shape = [1, 3, mh as usize, mw as usize];
                    let path = self.path.clone();
                    let p = Arc::new(Runner::new(&self.path, &[(f32::datum_type(), &shape)], move || load_fixed(&path, &[(f32::datum_type(), &shape)])));
                    plans.insert((mw as usize, mh as usize), p.clone());
                    p
                }
            }
        };
        let input = segment::rgb_tensor(&small, 255.0, [0.485, 0.456, 0.406], [0.229, 0.224, 0.225]);
        let out = plan.run(tvec!(input.into())).map_err(|e| eprintln!("depth model: {e}")).ok()?;
        let v = f32s(&out[0]).ok()?;
        if v.len() != (mw * mh) as usize {
            return None;
        }
        // Robust range (1st..99.5th percentile) → 0..1.
        let mut sorted = v.clone();
        sorted.sort_by(f32::total_cmp);
        let lo = sorted[sorted.len() / 100];
        let hi = sorted[sorted.len() * 995 / 1000];
        let span = (hi - lo).max(1e-6);
        Some((mw as usize, mh as usize, v.iter().map(|x| ((x - lo) / span).clamp(0.0, 1.0)).collect()))
    }
}
