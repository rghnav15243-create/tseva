//! Flat-Field Correction, like Lightroom's flat-field plugin: a photo of an evenly lit
//! white card or diffuser shows the lens's vignetting and the sensor's colour shading. Its
//! smoothed brightness map becomes a correction profile (kept per camera, lens, focal
//! length and aperture, reusable), applied to other photos as new DNG files.
//!
//! The map is stored in sensor orientation, so portrait and landscape photos both match.

use crate::image::{Gray, Img};
use crate::{check, load_full, load_half, Progress, Source};
use rayon::prelude::*;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

const GRID_W: usize = 48;

#[derive(Clone, Debug, PartialEq)]
pub struct FlatProfile {
    pub camera: String,
    pub lens: String,
    pub focal_len: f32,
    pub aperture: f32,
    /// Grid size (sensor orientation) and per-cell R, G, B gains.
    pub gw: usize,
    pub gh: usize,
    pub gains: Vec<[f32; 3]>,
    /// The flat frame it was made from.
    pub source: String,
}

/// Displayed (upright) position → sensor position, both 0..1, for a LibRaw flip code.
#[inline]
fn to_sensor(flip: i32, x: f64, y: f64) -> (f64, f64) {
    match flip {
        3 => (1.0 - x, 1.0 - y),
        6 => (y, 1.0 - x),
        5 => (1.0 - y, x),
        _ => (x, y),
    }
}

impl FlatProfile {
    /// "Sony ILCE-7M4 · FE 24-70mm F2.8 GM · 35 mm · f/8".
    pub fn name(&self) -> String {
        let mut parts = vec![self.camera.clone()];
        if !self.lens.is_empty() {
            parts.push(self.lens.clone());
        }
        if self.focal_len > 0.0 {
            parts.push(format!("{:.0} mm", self.focal_len));
        }
        if self.aperture > 0.0 {
            parts.push(format!("f/{:.1}", self.aperture).replace(".0", ""));
        }
        parts.join(" · ")
    }

    /// Makes a profile from a flat frame (white card, diffuser, evenly lit sky).
    pub fn from_flat(path: &Path) -> Result<FlatProfile, String> {
        let src = Source::read(path)?;
        let (img, _) = load_half(&src)?;
        let flip = src.info.flip;
        // Block averages in sensor orientation.
        let (sw, sh) = if matches!(flip, 5 | 6) { (img.h, img.w) } else { (img.w, img.h) };
        let gw = GRID_W;
        let gh = ((gw as f64 * sh as f64 / sw as f64).round() as usize).max(8);
        let mut sums = vec![[0f64; 4]; gw * gh];
        for y in 0..img.h {
            for x in 0..img.w {
                let (u, v) = to_sensor(flip, (x as f64 + 0.5) / img.w as f64, (y as f64 + 0.5) / img.h as f64);
                let (cx, cy) = (((u * gw as f64) as usize).min(gw - 1), ((v * gh as f64) as usize).min(gh - 1));
                let p = &img.data[(y * img.w + x) * 3..];
                let s = &mut sums[cy * gw + cx];
                s[0] += p[0] as f64;
                s[1] += p[1] as f64;
                s[2] += p[2] as f64;
                s[3] += 1.0;
            }
        }
        let mean: Vec<[f32; 3]> = sums.iter().map(|s| std::array::from_fn(|k| (s[k] / s[3].max(1.0)) as f32)).collect();
        // Smooth (dust on the card mustn't become part of the profile), per channel.
        let chans: Vec<Gray> = (0..3)
            .map(|k| Gray { w: gw, h: gh, data: mean.iter().map(|m| m[k]).collect() }.box_blur(1).box_blur(1))
            .collect();
        let centre = |g: &Gray| {
            let (cx, cy) = (gw / 2, gh / 2);
            let mut s = 0.0;
            for y in cy - 1..=cy {
                for x in cx - 1..=cx {
                    s += g.at(x, y);
                }
            }
            s / 4.0
        };
        let c: Vec<f32> = chans.iter().map(centre).collect();
        let white = img.data.par_iter().cloned().reduce(|| 0.0, f32::max).max(1e-6);
        // Clipping leaves a plateau of the very same top value; a real flat field only
        // touches its maximum at a few (noisy) pixels.
        let top: [f32; 3] = std::array::from_fn(|k| img.data.iter().skip(k).step_by(3).cloned().fold(0.0, f32::max));
        let clipped = img.data.par_chunks_exact(3).filter(|p| (0..3).any(|k| p[k] >= top[k] * 0.9995)).count();
        if c[1] <= 0.01 * white || clipped * 200 > img.w * img.h {
            return Err("This photo can't be a flat field: it is too dark or clipped. Use an evenly lit white card or diffuser, exposed so it is bright but not clipped.".into());
        }
        let gains = (0..gw * gh).map(|i| std::array::from_fn(|k| (c[k] / chans[k].data[i].max(1e-6)).clamp(0.2, 8.0))).collect();
        Ok(FlatProfile {
            camera: format!("{} {}", src.info.make, src.info.model).trim().to_string(),
            lens: src.info.lens.clone(),
            focal_len: src.info.focal_len,
            aperture: src.info.aperture,
            gw,
            gh,
            gains,
            source: crate::name(path),
        })
    }

    /// Gain at a sensor position (0..1), bilinear between cell centres.
    #[inline]
    fn gain(&self, u: f64, v: f64) -> [f32; 3] {
        let fx = (u * self.gw as f64 - 0.5).clamp(0.0, (self.gw - 1) as f64);
        let fy = (v * self.gh as f64 - 0.5).clamp(0.0, (self.gh - 1) as f64);
        let (x0, y0) = (fx.floor() as usize, fy.floor() as usize);
        let (x1, y1) = ((x0 + 1).min(self.gw - 1), (y0 + 1).min(self.gh - 1));
        let (tx, ty) = ((fx - x0 as f64) as f32, (fy - y0 as f64) as f32);
        let g = |x: usize, y: usize| self.gains[y * self.gw + x];
        std::array::from_fn(|k| {
            let top = g(x0, y0)[k] + (g(x1, y0)[k] - g(x0, y0)[k]) * tx;
            let bot = g(x0, y1)[k] + (g(x1, y1)[k] - g(x0, y1)[k]) * tx;
            top + (bot - top) * ty
        })
    }

    /// Corrects an upright image taken with LibRaw flip `flip`. `vignetting`: even out
    /// brightness; `color`: even out colour shading.
    pub fn apply(&self, img: &mut Img, flip: i32, vignetting: bool, color: bool) {
        let (w, h) = (img.w, img.h);
        img.data.par_chunks_mut(w * 3).enumerate().for_each(|(y, row)| {
            for x in 0..w {
                let (u, v) = to_sensor(flip, (x as f64 + 0.5) / w as f64, (y as f64 + 0.5) / h as f64);
                let g = self.gain(u, v);
                // Split into a brightness part (green's gain) and colour ratios.
                let l = g[1];
                let k: [f32; 3] = std::array::from_fn(|c| {
                    let lum = if vignetting { l } else { 1.0 };
                    let col = if color { g[c] / l } else { 1.0 };
                    lum * col
                });
                for c in 0..3 {
                    row[x * 3 + c] *= k[c];
                }
            }
        });
    }

    /// How well this profile fits a photo: lower is better; `None` = other camera or lens.
    pub fn distance(&self, src: &Source) -> Option<f32> {
        let camera = format!("{} {}", src.info.make, src.info.model).trim().to_string();
        if camera != self.camera || src.info.lens != self.lens {
            return None;
        }
        let stops = |a: f32, b: f32| if a > 0.0 && b > 0.0 { (a / b).log2().abs() * 2.0 } else { 0.0 };
        let focal = |a: f32, b: f32| if a > 0.0 && b > 0.0 { (a / b).ln().abs() * 4.0 } else { 0.0 };
        Some(stops(self.aperture, src.info.aperture) + focal(self.focal_len, src.info.focal_len))
    }

    pub fn to_text(&self) -> String {
        let mut s = format!("LUMENFF1\ncamera={}\nlens={}\nfocal={}\naperture={}\nsource={}\ngrid={}x{}\n", self.camera, self.lens, self.focal_len, self.aperture, self.source, self.gw, self.gh);
        for g in &self.gains {
            s += &format!("{:.5} {:.5} {:.5}\n", g[0], g[1], g[2]);
        }
        s
    }

    pub fn from_text(t: &str) -> Option<FlatProfile> {
        let mut lines = t.lines();
        (lines.next()? == "LUMENFF1").then_some(())?;
        let mut p = FlatProfile { camera: String::new(), lens: String::new(), focal_len: 0.0, aperture: 0.0, gw: 0, gh: 0, gains: Vec::new(), source: String::new() };
        for l in lines {
            if let Some((k, v)) = l.split_once('=') {
                match k {
                    "camera" => p.camera = v.into(),
                    "lens" => p.lens = v.into(),
                    "focal" => p.focal_len = v.parse().unwrap_or(0.0),
                    "aperture" => p.aperture = v.parse().unwrap_or(0.0),
                    "source" => p.source = v.into(),
                    "grid" => {
                        let (a, b) = v.split_once('x')?;
                        (p.gw, p.gh) = (a.parse().ok()?, b.parse().ok()?);
                    }
                    _ => {}
                }
            } else {
                let n: Vec<f32> = l.split_whitespace().filter_map(|x| x.parse().ok()).collect();
                if n.len() == 3 {
                    p.gains.push([n[0], n[1], n[2]]);
                }
            }
        }
        (p.gw > 1 && p.gh > 1 && p.gains.len() == p.gw * p.gh).then_some(p)
    }

    /// Saves into `dir` under a name from camera, lens, focal length and aperture.
    pub fn save(&self, dir: &Path) -> std::io::Result<PathBuf> {
        std::fs::create_dir_all(dir)?;
        let safe: String = self.name().chars().map(|c| if c.is_ascii_alphanumeric() || c == '.' || c == '-' { c } else { '_' }).collect();
        let path = dir.join(format!("{safe}.lumenff"));
        std::fs::write(&path, self.to_text())?;
        Ok(path)
    }

    pub fn load_all(dir: &Path) -> Vec<(PathBuf, FlatProfile)> {
        let mut v: Vec<(PathBuf, FlatProfile)> = std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|e| e == "lumenff"))
            .filter_map(|p| Some((p.clone(), FlatProfile::from_text(&std::fs::read_to_string(&p).ok()?)?)))
            .collect();
        v.sort_by_key(|a| a.1.name());
        v
    }

    /// Corrects one photo at full size and writes "<name>-FlatField.dng" next to it.
    pub fn correct_file(&self, path: &Path, vignetting: bool, color: bool, auto: bool, cancel: &AtomicBool) -> Result<crate::Merged, String> {
        check(cancel)?;
        let src = Source::read(path)?;
        let (_, look) = load_half(&src)?;
        let mut img = load_full(&src)?;
        check(cancel)?;
        self.apply(&mut img, src.info.flip, vignetting, color);
        let out = crate::output_path(path, "FlatField");
        crate::write_result(&img, &look, &src, "Flat-Field Correction", &[path.to_path_buf()], &out, auto)
    }
}

/// Corrects every photo in turn.
pub fn correct_all(p: &FlatProfile, paths: &[PathBuf], vignetting: bool, color: bool, progress: Progress, cancel: &AtomicBool) -> Vec<Result<crate::Merged, String>> {
    paths
        .iter()
        .enumerate()
        .map(|(i, path)| {
            progress(i as f32 / paths.len() as f32, &format!("Correcting {}", crate::name(path)));
            p.correct_file(path, vignetting, color, false, cancel)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn profile() -> FlatProfile {
        // Brighter in the middle, a red cast towards the left edge.
        let (gw, gh) = (8, 6);
        let gains = (0..gw * gh)
            .map(|i| {
                let (x, y) = ((i % gw) as f32 / (gw - 1) as f32, (i / gw) as f32 / (gh - 1) as f32);
                let v = 1.0 + 0.8 * ((x - 0.5).powi(2) + (y - 0.5).powi(2));
                [v * (1.0 - 0.2 * (1.0 - x)), v, v]
            })
            .collect();
        FlatProfile { camera: "Sony ILCE-7M4".into(), lens: "FE 35mm F1.8".into(), focal_len: 35.0, aperture: 8.0, gw, gh, gains, source: "flat.arw".into() }
    }

    #[test]
    fn text_round_trip() {
        let p = profile();
        let q = FlatProfile::from_text(&p.to_text()).unwrap();
        assert_eq!((q.gw, q.gh, q.camera.as_str(), q.aperture), (p.gw, p.gh, p.camera.as_str(), p.aperture));
        assert!(q.gains.iter().zip(&p.gains).all(|(a, b)| (a[0] - b[0]).abs() < 1e-4));
    }

    #[test]
    fn orientation_maps_back_to_sensor() {
        // Sensor corner (0, 0) shows top-right after a 90° clockwise turn (flip 6).
        let (u, v) = to_sensor(6, 1.0, 0.0);
        assert!(u.abs() < 1e-9 && v.abs() < 1e-9);
        let (u, v) = to_sensor(5, 0.0, 1.0);
        assert!(u.abs() < 1e-9 && v.abs() < 1e-9);
    }

    #[test]
    fn options_split_brightness_and_colour() {
        let p = profile();
        let mut a = Img { w: 40, h: 30, data: vec![0.5; 40 * 30 * 3] };
        let mut b = a.clone();
        p.apply(&mut a, 0, true, false);
        p.apply(&mut b, 0, false, true);
        let i = (15 * 40) * 3; // left edge, middle row
        assert!((a.data[i] - a.data[i + 1]).abs() < 1e-6, "vignetting only keeps colour");
        assert!(a.data[i + 1] > 0.5);
        assert!((b.data[i + 1] - 0.5).abs() < 1e-6, "colour only keeps green");
        assert!(b.data[i] < 0.5);
    }
}
