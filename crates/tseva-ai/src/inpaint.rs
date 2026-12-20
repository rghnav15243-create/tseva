//! Generative Remove: fills a painted area with what could have been behind it.
//!
//! * LaMa big-lama (Apache-2.0, Samsung AI; ONNX by Carve): best quality, 512×512, ~10 s on
//!   the CPU. Used when present.
//! * MI-GAN (MIT, Picsart AI Research; ONNX pipeline by its author): smaller and ~6× faster,
//!   used when LaMa isn't there.

use super::*;
use std::sync::{Mutex, OnceLock};

pub const LAMA_FILE: &str = "lama_fp32.onnx";
pub const MIGAN_FILE: &str = "migan_pipeline.onnx";
/// The square size both models work at.
pub const INPAINT_SIZE: usize = 512;

pub struct Inpainter {
    dir: PathBuf,
    plan: OnceLock<Option<(crate::gpuexec::Runner, bool)>>,
    /// One fill at a time: each run takes a lot of memory and all the cores already.
    busy: Mutex<()>,
}

impl Inpainter {
    pub fn new(dir: &Path) -> Option<Self> {
        (dir.join(LAMA_FILE).is_file() || dir.join(MIGAN_FILE).is_file()).then(|| Self { dir: dir.to_path_buf(), plan: OnceLock::new(), busy: Mutex::new(()) })
    }

    fn plan(&self) -> Option<&(crate::gpuexec::Runner, bool)> {
        self.plan
            .get_or_init(|| {
                let n = INPAINT_SIZE;
                let lama = self.dir.join(LAMA_FILE);
                let (path, dt, is_lama) = if lama.is_file() { (lama, f32::datum_type(), true) } else { (self.dir.join(MIGAN_FILE), u8::datum_type(), false) };
                let p2 = path.clone();
                let shapes = [[1, 3, n, n], [1, 1, n, n]];
                let r = crate::gpuexec::Runner::new(&path, &[(dt, &shapes[0]), (dt, &shapes[1])], move || depth::load_fixed(&p2, &[(dt, &shapes[0]), (dt, &shapes[1])]));
                Some((r, is_lama))
            })
            .as_ref()
    }

    /// `rgb`: 512² interleaved display values 0..1; `hole`: 512² with 1 where to fill.
    /// Returns the filled picture (512² interleaved, 0..1); outside the hole it's the input.
    pub fn run(&self, rgb: &[f32], hole: &[f32]) -> Option<Vec<f32>> {
        let n = INPAINT_SIZE;
        if rgb.len() != n * n * 3 || hole.len() != n * n {
            return None;
        }
        let (plan, lama) = self.plan()?;
        let _one = self.busy.lock().ok()?;
        let out = if *lama {
            let mut img = vec![0f32; 3 * n * n];
            for i in 0..n * n {
                for c in 0..3 {
                    img[c * n * n + i] = rgb[i * 3 + c].clamp(0.0, 1.0);
                }
            }
            let m: Vec<f32> = hole.iter().map(|v| if *v > 0.5 { 1.0 } else { 0.0 }).collect();
            let a: Tensor = tract_ndarray::Array4::from_shape_vec((1, 3, n, n), img).ok()?.into();
            let b: Tensor = tract_ndarray::Array4::from_shape_vec((1, 1, n, n), m).ok()?.into();
            let o = plan.run(tvec!(a.into(), b.into())).map_err(|e| eprintln!("LaMa: {e}")).ok()?;
            let v = f32s(&o[0]).ok()?;
            // The export scales to 0..255.
            let k = if v.iter().cloned().fold(0.0f32, f32::max) > 2.0 { 1.0 / 255.0 } else { 1.0 };
            (0..n * n).flat_map(|i| [0, 1, 2].map(|c| (v[c * n * n + i] * k).clamp(0.0, 1.0))).collect::<Vec<f32>>()
        } else {
            let mut img = vec![0u8; 3 * n * n];
            for i in 0..n * n {
                for c in 0..3 {
                    img[c * n * n + i] = (rgb[i * 3 + c].clamp(0.0, 1.0) * 255.0).round() as u8;
                }
            }
            // MI-GAN: 255 = keep, 0 = fill.
            let m: Vec<u8> = hole.iter().map(|v| if *v > 0.5 { 0 } else { 255 }).collect();
            let a: Tensor = tract_ndarray::Array4::from_shape_vec((1, 3, n, n), img).ok()?.into();
            let b: Tensor = tract_ndarray::Array4::from_shape_vec((1, 1, n, n), m).ok()?.into();
            let o = plan.run(tvec!(a.into(), b.into())).map_err(|e| eprintln!("MI-GAN: {e}")).ok()?;
            let v: Vec<f32> = o[0].to_plain_array_view::<u8>().ok()?.iter().map(|x| *x as f32 / 255.0).collect();
            (0..n * n).flat_map(|i| [0, 1, 2].map(|c| v[c * n * n + i])).collect()
        };
        Some(out)
    }
}
