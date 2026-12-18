//! The depth map behind Lens Blur and the Depth Range mask: made once per photo by a
//! monocular depth model (run by the app through `set_depth_model`), its edges snapped to
//! the photo, and saved next to the AI masks so reopening is instant.

use crate::{ai, Grid, Linear};
use std::sync::OnceLock;

/// (RGB8 image, width, height) → (width, height, depth 0..1 with 1 = nearest).
pub type DepthModel = Box<dyn Fn(&[u8], u32, u32) -> Option<(usize, usize, Vec<f32>)> + Send + Sync>;

static MODEL: OnceLock<DepthModel> = OnceLock::new();

/// True when a depth model is registered.
pub fn depth_model_available() -> bool {
    MODEL.get().is_some()
}

/// Registers the depth model runner (once, at startup).
pub fn set_depth_model(f: DepthModel) {
    let _ = MODEL.set(f);
}

thread_local! {
    static VIEW: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Renders on this thread show the depth map instead of the photo (Lens Blur's Visualize
/// Depth): near is warm, far is cool, and the in-focus range is shown bright.
pub fn set_depth_view(on: bool) {
    VIEW.with(|v| v.set(on));
}

pub(crate) fn depth_view() -> bool {
    VIEW.with(|v| v.get())
}

impl Linear {
    /// The depth map, if made (doesn't wait, unless renders on this thread may wait for AI).
    pub(crate) fn depth_map(&self) -> Option<&Grid> {
        if ai::no_wait() {
            return self.depth.get().and_then(|g| g.as_ref());
        }
        self.depth.get_or_init(|| make(self)).as_ref()
    }

    /// Makes the depth map now (for a background thread). True if it exists.
    pub fn prepare_depth(&self) -> bool {
        self.depth.get_or_init(|| make(self)).is_some()
    }

    pub fn depth_ready(&self) -> bool {
        self.depth.get().is_some()
    }

    /// Depth (0 far .. 1 near) at a photo point, once the map is made.
    pub fn depth_at(&self, fx: f32, fy: f32) -> Option<f32> {
        self.depth.get()?.as_ref().map(|g| g.at(fx, fy))
    }

    /// Histogram of the depth map (`n` bins, far to near, each 0..1 of the biggest), for
    /// the focus-range slider.
    pub fn depth_histogram(&self, n: usize) -> Option<Vec<f32>> {
        let g = self.depth.get()?.as_ref()?;
        let mut bins = vec![0f32; n.max(1)];
        for v in &g.data {
            bins[((v.clamp(0.0, 1.0) * n as f32) as usize).min(n - 1)] += 1.0;
        }
        let m = bins.iter().cloned().fold(1.0, f32::max);
        Some(bins.into_iter().map(|b| b / m).collect())
    }
}

fn make(img: &Linear) -> Option<Grid> {
    let path = crate::ai_file(img, "depth");
    if let Some((g, _)) = path.as_ref().and_then(|p| ai::read_grid_file(p)) {
        return Some(g);
    }
    let (rgb, w, h) = ai::display(img, 768);
    let (gw, gh, v) = MODEL.get()?(&rgb, w as u32, h as u32)?;
    let g = img.refined(&Grid { w: gw, h: gh, data: v });
    if let Some(p) = path {
        ai::write_grid_file(&p, &g, &[]);
    }
    Some(g)
}

/// Depth shown as colour: far blue, near orange; the in-focus range [lo, hi] bright, the
/// rest dimmed by how blurred it will be.
#[inline]
pub(crate) fn view_colour(d: f32, lo: f32, hi: f32) -> [f32; 3] {
    let far = [0.15, 0.35, 0.9];
    let near = [1.0, 0.55, 0.12];
    let c: [f32; 3] = std::array::from_fn(|k| far[k] + (near[k] - far[k]) * d);
    let out = (lo - d).max(d - hi).max(0.0);
    let k = if out <= 0.0 { 1.0 } else { 0.55 - (out * 1.5).min(0.35) };
    let focus = if out <= 0.0 { 0.25 } else { 0.0 };
    c.map(|v| (v * k + focus).min(1.0))
}
