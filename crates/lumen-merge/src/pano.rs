//! Panorama Merge: features matched between every pair of photos, homographies by RANSAC,
//! the focal length estimated from them, camera rotations from a spanning tree refined by
//! bundle adjustment, the horizon straightened (wave correction), exposure differences
//! evened out, then the photos are projected (Spherical, Cylindrical or Perspective) and
//! blended with feathered seams. Boundary Warp bends the edges out to the frame, Fill Edges
//! fills what's left, Auto Crop cuts to the largest clean rectangle.
//! HDR Panorama: each camera position is a set of brackets, merged by HDR first.

use crate::features::{self, Features};
use crate::geom::{self, M3, P2};
use crate::hdr::{Deghost, HdrPlan};
use crate::image::{lum, push_pull_fill, Gray, Img};
use crate::{check, load_full, load_half, Progress, Source, SMALL_EDGE};
use lumen_develop::CameraLook;
use rayon::prelude::*;
use std::f64::consts::PI;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Projection {
    Spherical,
    Cylindrical,
    Perspective,
}

impl Projection {
    pub const ALL: [Projection; 3] = [Projection::Spherical, Projection::Cylindrical, Projection::Perspective];
    pub fn label(self) -> &'static str {
        match self {
            Projection::Spherical => "Spherical",
            Projection::Cylindrical => "Cylindrical",
            Projection::Perspective => "Perspective",
        }
    }

    /// Projection plane (u, v) of a world ray (x right, y down, z forward).
    #[inline]
    fn forward(self, d: [f64; 3]) -> Option<(f64, f64)> {
        match self {
            Projection::Spherical => {
                let r = (d[0] * d[0] + d[2] * d[2]).sqrt();
                Some((d[0].atan2(d[2]), d[1].atan2(r)))
            }
            Projection::Cylindrical => {
                let r = (d[0] * d[0] + d[2] * d[2]).sqrt();
                (r > 1e-6 && (d[1] / r).abs() < 6.0).then(|| (d[0].atan2(d[2]), d[1] / r))
            }
            Projection::Perspective => (d[2] > 0.05).then(|| (d[0] / d[2], d[1] / d[2])),
        }
    }

    #[inline]
    fn inverse(self, u: f64, v: f64) -> [f64; 3] {
        match self {
            Projection::Spherical => [u.sin() * v.cos(), v.sin(), u.cos() * v.cos()],
            Projection::Cylindrical => [u.sin(), v, u.cos()],
            Projection::Perspective => [u, v, 1.0],
        }
    }

    /// Most (u, v) allowed: beyond this the projection stretches without end.
    fn limit(self) -> (f64, f64) {
        match self {
            Projection::Spherical => (PI, PI / 2.0),
            Projection::Cylindrical => (PI, 4.0),
            Projection::Perspective => (3.0, 3.0),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct PanoOptions {
    pub projection: Projection,
    /// 0..100.
    pub boundary_warp: f32,
    pub fill_edges: bool,
    pub auto_crop: bool,
    /// For HDR Panorama.
    pub deghost: Deghost,
}

impl Default for PanoOptions {
    fn default() -> Self {
        Self { projection: Projection::Spherical, boundary_warp: 0.0, fill_edges: false, auto_crop: false, deghost: Deghost::None }
    }
}

enum Position {
    Photo(Source),
    Bracket(Box<HdrPlan>),
}

impl Position {
    fn source(&self) -> &Source {
        match self {
            Position::Photo(s) => s,
            Position::Bracket(p) => p.reference_source(),
        }
    }
}

/// The analysed panorama: where each photo points.
pub struct PanoPlan {
    positions: Vec<Position>,
    small: Vec<Img>,
    /// Focal length in small pixels.
    f: f64,
    /// World → camera, per position.
    rots: Vec<M3>,
    /// Exposure evening-out multipliers.
    gains: Vec<f32>,
    /// Full size ÷ small size.
    full_scale: f64,
    pub look: CameraLook,
    pub notes: Vec<String>,
    /// Horizontal and vertical field of view covered, degrees.
    pub span: (f64, f64),
}

/// Grey for matching: brightness normalised to the photo's median, gamma 2.2.
fn match_gray(img: &Img) -> Gray {
    let mut g = img.luminance();
    let mut s: Vec<f32> = g.data.iter().step_by(7).cloned().collect();
    let mid = s.len() / 2;
    let med = if s.is_empty() { 0.18 } else { *s.select_nth_unstable_by(mid, f32::total_cmp).1 }.max(1e-5);
    g.data.par_iter_mut().for_each(|v| *v = (*v / med * 0.18).clamp(0.0, 1.0).powf(1.0 / 2.2));
    g
}

/// OpenCV's focal length from a homography (in principal-point-centred coordinates).
fn focal_from_h(h: &M3) -> Option<f64> {
    let h = [h[0][0], h[0][1], h[0][2], h[1][0], h[1][1], h[1][2], h[2][0], h[2][1], h[2][2]];
    let pick = |v1: f64, v2: f64, d1: f64, d2: f64| -> Option<f64> {
        let (v1, v2) = if v1 < v2 { (v2, v1) } else { (v1, v2) };
        if v1 > 0.0 && v2 > 0.0 {
            Some(if d1.abs() > d2.abs() { v1 } else { v2 }.sqrt())
        } else if v1 > 0.0 {
            Some(v1.sqrt())
        } else {
            None
        }
    };
    let (d1, d2) = (h[6] * h[7], (h[7] - h[6]) * (h[7] + h[6]));
    let f1 = pick(-(h[0] * h[1] + h[3] * h[4]) / d1, (h[0] * h[0] + h[3] * h[3] - h[1] * h[1] - h[4] * h[4]) / d2, d1, d2);
    let (d1, d2) = (h[0] * h[3] + h[1] * h[4], h[0] * h[0] + h[1] * h[1] - h[3] * h[3] - h[4] * h[4]);
    let f0 = pick(-h[2] * h[5] / d1, (h[5] * h[5] - h[2] * h[2]) / d2, d1, d2);
    let f = (f0? * f1?).sqrt();
    f.is_finite().then_some(f)
}

/// Sensor width in mm from the camera name, for the fallback focal length.
fn sensor_mm(src: &Source) -> f64 {
    let m = format!("{} {}", src.info.make, src.info.model).to_ascii_uppercase();
    let apsc_canon = ["R10", "R7", "R50", "R100", "90D", "80D", "77D", "70D", "7D", "800D", "850D", "250D", "200D", "2000D", "4000D", "M50", "M6", "M200", "EOS M"];
    if m.contains("CANON") && apsc_canon.iter().any(|k| m.contains(k)) {
        22.3
    } else if ["ILCE-6", "NEX", "SLT-A", "FUJIFILM", "Z 50", "Z FC", "D3", "D5", "D7"].iter().any(|k| m.contains(k)) {
        23.5
    } else {
        36.0
    }
}

struct Edge {
    a: usize,
    b: usize,
    /// a pixel → b pixel.
    h: M3,
    pairs: Vec<(P2, P2)>,
}

#[inline]
fn kmat(f: f64, w: usize, h: usize) -> M3 {
    [[f, 0.0, w as f64 / 2.0], [0.0, f, h as f64 / 2.0], [0.0, 0.0, 1.0]]
}

/// Bracket sets in capture order: the smallest set size whose sets each span at least a
/// stop with the same pattern of exposures.
pub fn group_brackets(srcs: &[Source]) -> Option<Vec<Vec<usize>>> {
    let n = srcs.len();
    for k in 2..=9.min(n / 2) {
        if n % k != 0 {
            continue;
        }
        let sets: Vec<Vec<usize>> = (0..n / k).map(|g| (g * k..(g + 1) * k).collect()).collect();
        let pattern = |s: &Vec<usize>| -> Vec<f32> {
            let mut e: Vec<f32> = s.iter().map(|&i| srcs[i].ev()).collect();
            e.sort_by(f32::total_cmp);
            let lo = e[0];
            e.iter().map(|v| v - lo).collect()
        };
        let first = pattern(&sets[0]);
        let ok = sets.iter().all(|s| {
            let p = pattern(s);
            p[k - 1] >= 0.9 && p.windows(2).all(|w| w[1] - w[0] >= 0.3) && p.iter().zip(&first).all(|(a, b)| (a - b).abs() <= 0.4)
        });
        if ok {
            return Some(sets);
        }
    }
    None
}

impl PanoPlan {
    /// Reads small copies, matches them and works out where each points. With `hdr`, the
    /// photos are sets of brackets (one set per camera position).
    pub fn analyse(paths: &[PathBuf], hdr: bool, progress: Progress, cancel: &AtomicBool) -> Result<PanoPlan, String> {
        let mut srcs: Vec<Source> = paths.iter().map(|p| Source::read(p)).collect::<Result<_, _>>()?;
        srcs.sort_by(|a, b| a.info.timestamp.cmp(&b.info.timestamp).then_with(|| a.path.cmp(&b.path)));
        let mut notes = Vec::new();
        let groups: Vec<Vec<usize>> = if hdr {
            group_brackets(&srcs).ok_or("Couldn't find matching sets of brackets. Select every bracket of every position (2 to 9 per position, same pattern each time).")?
        } else {
            (0..srcs.len()).map(|i| vec![i]).collect()
        };
        if groups.len() < 2 {
            return Err("Panorama Merge needs at least 2 photos".into());
        }
        let n = groups.len();
        let mut positions = Vec::with_capacity(n);
        let mut small = Vec::with_capacity(n);
        let mut looks = Vec::with_capacity(n);
        let mut full_scale = 1.0;
        for (gi, g) in groups.iter().enumerate() {
            check(cancel)?;
            progress(0.6 * gi as f32 / n as f32, &format!("Reading {}", crate::name(&srcs[g[0]].path)));
            if g.len() == 1 {
                let s = srcs[g[0]].clone();
                let (half, look) = load_half(&s)?;
                let sm = half.shrink(SMALL_EDGE);
                full_scale = s.long_side() as f64 / sm.w.max(sm.h) as f64;
                small.push(sm);
                looks.push(look);
                positions.push(Position::Photo(s));
            } else {
                let ps: Vec<PathBuf> = g.iter().map(|&i| srcs[i].path.clone()).collect();
                let plan = HdrPlan::analyse(&ps, true, &|_, _| {}, cancel)?;
                notes.extend(plan.notes.iter().cloned());
                let (sm, _) = plan.preview(Deghost::None);
                full_scale = plan.reference_source().long_side() as f64 / sm.w.max(sm.h) as f64;
                small.push(sm);
                looks.push(plan.look.clone());
                positions.push(Position::Bracket(Box::new(plan)));
            }
        }
        progress(0.65, "Matching");
        let grays: Vec<Gray> = small.iter().map(match_gray).collect();
        let feats: Vec<Features> = grays.par_iter().map(|g| features::detect(g, 3000, &|_, _| true)).collect();
        let pairs: Vec<(usize, usize)> = (0..n).flat_map(|a| (a + 1..n).map(move |b| (a, b))).collect();
        let edges: Vec<Edge> = pairs
            .par_iter()
            .filter_map(|&(a, b)| {
                let m = features::match_features(&feats[a], &feats[b]);
                if m.len() < 12 {
                    return None;
                }
                let src: Vec<P2> = m.iter().map(|&(i, _)| feats[a].point(i)).collect();
                let dst: Vec<P2> = m.iter().map(|&(_, j)| feats[b].point(j)).collect();
                let (h, inl) = geom::ransac(&src, &dst, 4, 2000, 3.0, geom::homography)?;
                // OpenCV's test: enough inliers for the number of matches.
                if inl.len() < 15 || (inl.len() as f64) < 8.0 + 0.3 * m.len() as f64 {
                    return None;
                }
                Some(Edge { a, b, h, pairs: inl.iter().map(|&i| (src[i], dst[i])).collect() })
            })
            .collect();
        check(cancel)?;
        progress(0.75, "Placing photos");
        // Focal length: median of the homographies' estimates, else from the lens.
        let mut fs: Vec<f64> = edges
            .iter()
            .filter_map(|e| {
                let (wa, ha, wb, hb) = (small[e.a].w as f64, small[e.a].h as f64, small[e.b].w as f64, small[e.b].h as f64);
                let ta = [[1.0, 0.0, wa / 2.0], [0.0, 1.0, ha / 2.0], [0.0, 0.0, 1.0]];
                let tb_inv = [[1.0, 0.0, -wb / 2.0], [0.0, 1.0, -hb / 2.0], [0.0, 0.0, 1.0]];
                focal_from_h(&geom::mul(&geom::mul(&tb_inv, &e.h), &ta))
            })
            .filter(|f| *f > 50.0 && *f < 50_000.0)
            .collect();
        fs.sort_by(f64::total_cmp);
        let long = small[0].w.max(small[0].h) as f64;
        let lens_f = {
            let s = positions[0].source();
            (s.info.focal_len > 0.0).then(|| s.info.focal_len as f64 / sensor_mm(s) * long)
        };
        let mut f = if fs.is_empty() { lens_f.unwrap_or(long) } else { fs[fs.len() / 2] };
        // Maximum spanning tree by inliers, from the best-connected photo.
        let score = |i: usize| edges.iter().filter(|e| e.a == i || e.b == i).map(|e| e.pairs.len()).sum::<usize>();
        let root = (0..n).max_by_key(|&i| score(i)).unwrap_or(0);
        let mut rots: Vec<Option<M3>> = vec![None; n];
        rots[root] = Some(geom::IDENTITY);
        loop {
            let next = edges
                .iter()
                .filter(|e| rots[e.a].is_some() != rots[e.b].is_some())
                .max_by_key(|e| e.pairs.len());
            let Some(e) = next else { break };
            let (ka, kb) = (kmat(f, small[e.a].w, small[e.a].h), kmat(f, small[e.b].w, small[e.b].h));
            // b ~ Kb Rb Ra^T Ka^-1 a  →  Rb Ra^T = Kb^-1 H Ka.
            let m = geom::orthonormalize(&geom::mul(&geom::mul(&geom::inv(&kb).unwrap(), &e.h), &ka)).unwrap_or(geom::IDENTITY);
            if let Some(ra) = rots[e.a] {
                rots[e.b] = Some(geom::mul(&m, &ra));
            } else {
                let rb = rots[e.b].unwrap();
                rots[e.a] = Some(geom::mul(&geom::transpose(&m), &rb));
            }
        }
        let placed: Vec<usize> = (0..n).filter(|&i| rots[i].is_some()).collect();
        if placed.len() < 2 {
            return Err("Couldn't find enough overlap between the photos to make a panorama. Each photo should overlap the next by about a third.".into());
        }
        if placed.len() < n {
            let missing: Vec<String> = (0..n).filter(|&i| rots[i].is_none()).map(|i| crate::name(&positions[i].source().path)).collect();
            notes.push(format!("Left out (no overlap found): {}", missing.join(", ")));
        }
        // Keep only the placed photos.
        let keep = |v: Vec<Option<M3>>| v.into_iter().flatten().collect::<Vec<M3>>();
        let index: Vec<Option<usize>> = (0..n).map(|i| placed.iter().position(|&p| p == i)).collect();
        let mut rots = keep(rots);
        let edges: Vec<Edge> = edges.into_iter().filter_map(|e| Some(Edge { a: index[e.a]?, b: index[e.b]?, ..e })).collect();
        let mut pos_keep = Vec::new();
        let mut small_keep = Vec::new();
        let mut look_keep = Vec::new();
        for (i, ((p, s), l)) in positions.into_iter().zip(small).zip(looks).enumerate() {
            if index[i].is_some() {
                pos_keep.push(p);
                small_keep.push(s);
                look_keep.push(l);
            }
        }
        let (positions, small) = (pos_keep, small_keep);
        let root = index[root].unwrap();
        bundle_adjust(&mut rots, &mut f, root, &edges, &small);
        wave_correct(&mut rots);
        let gains = exposure_gains(&edges, &small);
        let look = look_keep.swap_remove(look_keep.len() / 2);
        let mut plan = PanoPlan { positions, small, f, rots, gains, full_scale, look, notes, span: (0.0, 0.0) };
        let b = plan.bounds(Projection::Spherical);
        plan.span = ((b.2 - b.0).to_degrees(), (b.3 - b.1).to_degrees());
        progress(1.0, "Ready");
        Ok(plan)
    }

    /// Lightroom's Auto Select: Perspective for narrow panoramas, Cylindrical for wide ones,
    /// Spherical for very wide or tall ones.
    pub fn auto_projection(&self) -> Projection {
        let (h, v) = self.span;
        if h > 200.0 || v > 90.0 {
            Projection::Spherical
        } else if h > 80.0 || v > 70.0 {
            Projection::Cylindrical
        } else {
            Projection::Perspective
        }
    }

    pub fn len(&self) -> usize {
        self.positions.len()
    }

    pub fn is_empty(&self) -> bool {
        self.positions.is_empty()
    }

    /// Every photo used (all brackets for HDR Panorama).
    pub fn paths(&self) -> Vec<PathBuf> {
        self.positions
            .iter()
            .flat_map(|p| match p {
                Position::Photo(s) => vec![s.path.clone()],
                Position::Bracket(b) => b.paths(),
            })
            .collect()
    }

    pub fn first_source(&self) -> &Source {
        self.positions[self.positions.len() / 2].source()
    }

    /// Where position `i` sees world ray `d`, in its small pixels.
    #[inline]
    fn project(&self, i: usize, d: [f64; 3]) -> Option<(f64, f64)> {
        let c = geom::mv(&self.rots[i], d);
        if c[2] <= 1e-6 {
            return None;
        }
        let s = &self.small[i];
        Some((self.f * c[0] / c[2] + s.w as f64 / 2.0 - 0.5, self.f * c[1] / c[2] + s.h as f64 / 2.0 - 0.5))
    }

    /// (u0, v0, u1, v1) covered by the photos in a projection.
    fn bounds(&self, proj: Projection) -> (f64, f64, f64, f64) {
        let (mut u0, mut v0, mut u1, mut v1) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
        let (lu, lv) = proj.limit();
        for (i, s) in self.small.iter().enumerate() {
            let rt = geom::transpose(&self.rots[i]);
            let (w, h) = (s.w as f64, s.h as f64);
            for k in 0..=40 {
                let t = k as f64 / 40.0;
                for (x, y) in [(t * w, 0.0), (t * w, h), (0.0, t * h), (w, t * h), (w / 2.0, h / 2.0)] {
                    let ray = geom::mv(&rt, [(x - w / 2.0) / self.f, (y - h / 2.0) / self.f, 1.0]);
                    if let Some((u, v)) = proj.forward(ray) {
                        u0 = u0.min(u);
                        u1 = u1.max(u);
                        v0 = v0.min(v);
                        v1 = v1.max(v);
                    }
                }
            }
        }
        (u0.max(-lu), v0.max(-lv), u1.min(lu), v1.min(lv))
    }

    /// Whether any photo sees the projection point (u, v).
    fn covered(&self, proj: Projection, u: f64, v: f64) -> bool {
        let d = proj.inverse(u, v);
        (0..self.small.len()).any(|i| {
            self.project(i, d).is_some_and(|(x, y)| x >= 0.5 && y >= 0.5 && x <= self.small[i].w as f64 - 1.5 && y <= self.small[i].h as f64 - 1.5)
        })
    }

    /// The panorama's shape for these options.
    pub fn layout(&self, o: &PanoOptions) -> Layout {
        let proj = o.projection;
        let (u0, v0, u1, v1) = self.bounds(proj);
        let mut lay = Layout { proj, u0, v0, u1, v1, warp: None, crop: (0.0, 0.0, 1.0, 1.0), cover: Vec::new(), gw: 0, gh: 0 };
        // Coverage grid of the unwarped canvas.
        let aspect = (v1 - v0) / (u1 - u0).max(1e-9);
        let gw = 320usize;
        let gh = ((gw as f64 * aspect).round() as usize).clamp(24, 640);
        let grid = |lay: &Layout| -> Vec<bool> {
            (0..gw * gh).into_par_iter().map(|i| {
                let (x, y) = (((i % gw) as f64 + 0.5) / gw as f64, ((i / gw) as f64 + 0.5) / gh as f64);
                let (u, v) = lay.plane(x, y);
                self.covered(proj, u, v)
            }).collect()
        };
        let plain = grid(&lay);
        let a = (o.boundary_warp as f64 / 100.0).clamp(0.0, 1.0);
        if a > 0.0 {
            lay.warp = Some(Warp::from_grid(&plain, gw, gh, a));
        }
        let warped = if lay.warp.is_some() { grid(&lay) } else { plain };
        if o.auto_crop {
            if let Some((x0, y0, x1, y1)) = largest_rect(&warped, gw, gh) {
                // One cell in, so no empty pixels show at the edges.
                lay.crop = ((x0 + 1) as f64 / gw as f64, (y0 + 1) as f64 / gh as f64, x1.saturating_sub(1).max(x0 + 2) as f64 / gw as f64, y1.saturating_sub(1).max(y0 + 2) as f64 / gh as f64);
            }
        }
        // Which photos cover each cell (for each photo's working area).
        lay.cover = (0..gw * gh)
            .into_par_iter()
            .map(|i| {
                let (x, y) = (((i % gw) as f64 + 0.5) / gw as f64, ((i / gw) as f64 + 0.5) / gh as f64);
                let (wx, wy) = lay.warped(x, y);
                let (u, v) = lay.plane_raw(wx, wy);
                let d = proj.inverse(u, v);
                let mut bits = 0u64;
                for k in 0..self.small.len().min(64) {
                    if self.project(k, d).is_some_and(|(px, py)| px >= -2.0 && py >= -2.0 && px <= self.small[k].w as f64 + 1.0 && py <= self.small[k].h as f64 + 1.0) {
                        bits |= 1 << k;
                    }
                }
                bits
            })
            .collect();
        lay.gw = gw;
        lay.gh = gh;
        lay
    }

    /// Size of the full-size result for a layout (scaled down past 400 MP).
    pub fn full_size(&self, lay: &Layout) -> (usize, usize, f64) {
        let k = self.f * self.full_scale;
        let (cw, ch) = ((lay.u1 - lay.u0) * k * (lay.crop.2 - lay.crop.0), (lay.v1 - lay.v0) * k * (lay.crop.3 - lay.crop.1));
        let shrink = (400e6 / (cw * ch).max(1.0)).sqrt().min(1.0);
        ((cw * shrink).round().max(1.0) as usize, (ch * shrink).round().max(1.0) as usize, shrink)
    }

    /// Adds position `i`'s image (`s` = its size ÷ the small size) into the sums.
    fn accumulate(&self, lay: &Layout, i: usize, img: &Img, s: f64, ow: usize, oh: usize, sum: &mut [f32], wsum: &mut [f32]) {
        let (sw, sh) = (self.small[i].w as f64, self.small[i].h as f64);
        let (fw, fh) = (img.w as f64, img.h as f64);
        let g = self.gains[i];
        let bit = 1u64 << i.min(63);
        let rows: Vec<bool> = (0..oh)
            .map(|y| {
                let gy = ((lay.crop.1 + (y as f64 + 0.5) / oh as f64 * (lay.crop.3 - lay.crop.1)) * lay.gh as f64) as usize;
                let gy = gy.min(lay.gh - 1);
                (gy.saturating_sub(1)..=(gy + 1).min(lay.gh - 1)).any(|r| lay.cover[r * lay.gw..(r + 1) * lay.gw].iter().any(|b| b & bit != 0))
            })
            .collect();
        sum.par_chunks_mut(ow * 3).zip(wsum.par_chunks_mut(ow)).enumerate().for_each(|(y, (srow, wrow))| {
            if !rows[y] {
                return;
            }
            let ny = lay.crop.1 + (y as f64 + 0.5) / oh as f64 * (lay.crop.3 - lay.crop.1);
            let gy = ((ny * lay.gh as f64) as usize).min(lay.gh - 1);
            for x in 0..ow {
                let nx = lay.crop.0 + (x as f64 + 0.5) / ow as f64 * (lay.crop.2 - lay.crop.0);
                let gx = ((nx * lay.gw as f64) as usize).min(lay.gw - 1);
                let near = (gy.saturating_sub(1)..=(gy + 1).min(lay.gh - 1)).any(|r| (gx.saturating_sub(1)..=(gx + 1).min(lay.gw - 1)).any(|c| lay.cover[r * lay.gw + c] & bit != 0));
                if !near {
                    continue;
                }
                let (wx, wy) = lay.warped(nx, ny);
                let (u, v) = lay.plane_raw(wx, wy);
                let Some((px, py)) = self.project(i, lay.proj.inverse(u, v)) else { continue };
                // Small pixels → this image's pixels.
                let (qx, qy) = (s * (px + 0.5) - 0.5, s * (py + 0.5) - 0.5);
                let Some(c) = img.sample(qx, qy) else { continue };
                // Feather: strongest in the middle of the photo, zero at its edges.
                let ex = ((px + 0.5).min(sw - 0.5 - px) / (sw / 2.0)).clamp(0.0, 1.0);
                let ey = ((py + 0.5).min(sh - 0.5 - py) / (sh / 2.0)).clamp(0.0, 1.0);
                let wgt = ((ex * ey).powi(2) as f32).max(0.0);
                if wgt <= 0.0 || !(qx < fw && qy < fh) {
                    continue;
                }
                let k = wgt * g;
                srow[x * 3] += c[0] * k;
                srow[x * 3 + 1] += c[1] * k;
                srow[x * 3 + 2] += c[2] * k;
                wrow[x] += wgt;
            }
        });
    }

    fn finish(&self, o: &PanoOptions, ow: usize, oh: usize, mut sum: Vec<f32>, wsum: Vec<f32>) -> Img {
        sum.par_chunks_exact_mut(3).zip(wsum.par_iter()).for_each(|(c, &w)| {
            let k = if w > 0.0 { 1.0 / w } else { 0.0 };
            c.iter_mut().for_each(|v| *v *= k);
        });
        let mut img = Img { w: ow, h: oh, data: sum };
        if o.fill_edges {
            let valid: Vec<f32> = wsum.par_iter().map(|&w| if w > 1e-4 { 1.0 } else { 0.0 }).collect();
            if valid.iter().any(|v| *v == 0.0) {
                push_pull_fill(&mut img, &valid);
            }
        }
        img
    }

    /// The panorama at preview size (long side ≤ `edge`) and its layout.
    pub fn preview(&self, o: &PanoOptions, edge: usize) -> (Img, Layout) {
        let lay = self.layout(o);
        let (fw, fh, _) = self.full_size(&lay);
        let k = (edge as f64 / fw.max(fh) as f64).min(1.0);
        let (ow, oh) = (((fw as f64 * k).round() as usize).max(1), ((fh as f64 * k).round() as usize).max(1));
        let mut sum = vec![0f32; ow * oh * 3];
        let mut wsum = vec![0f32; ow * oh];
        for i in 0..self.small.len() {
            self.accumulate(&lay, i, &self.small[i], 1.0, ow, oh, &mut sum, &mut wsum);
        }
        (self.finish(o, ow, oh, sum, wsum), lay)
    }

    /// The full-size panorama (each position read, or HDR-merged, in turn).
    pub fn merge_full(&self, o: &PanoOptions, progress: Progress, cancel: &AtomicBool) -> Result<Img, String> {
        let lay = self.layout(o);
        let (ow, oh, shrink) = self.full_size(&lay);
        let mut sum = vec![0f32; ow * oh * 3];
        let mut wsum = vec![0f32; ow * oh];
        let n = self.positions.len();
        for (i, p) in self.positions.iter().enumerate() {
            check(cancel)?;
            let base = i as f32 / n as f32;
            let img = match p {
                Position::Photo(s) => {
                    progress(base, &format!("Reading {}", crate::name(&s.path)));
                    load_full(s)?
                }
                Position::Bracket(b) => {
                    let sub = |f: f32, what: &str| progress(base + f / n as f32 * 0.8, what);
                    b.merge_full(o.deghost, &sub, cancel)?
                }
            };
            progress(base + 0.8 / n as f32, &format!("Blending {} of {n}", i + 1));
            let s = img.w.max(img.h) as f64 / self.small[i].w.max(self.small[i].h) as f64;
            // When the result is scaled down, sample a matching smaller copy.
            let (img, s) = if shrink < 0.7 {
                let small = img.resize((img.w as f64 * shrink).round() as usize, (img.h as f64 * shrink).round() as usize);
                (small, s * shrink)
            } else {
                (img, s)
            };
            self.accumulate(&lay, i, &img, s, ow, oh, &mut sum, &mut wsum);
        }
        Ok(self.finish(o, ow, oh, sum, wsum))
    }
}

/// The panorama's projection, extent, edge warp and crop.
pub struct Layout {
    pub proj: Projection,
    u0: f64,
    v0: f64,
    u1: f64,
    v1: f64,
    warp: Option<Warp>,
    /// x0, y0, x1, y1 as fractions of the canvas.
    pub crop: (f64, f64, f64, f64),
    /// Per cell of a coarse grid over the canvas: bit k = photo k covers it.
    cover: Vec<u64>,
    gw: usize,
    gh: usize,
}

impl Layout {
    #[inline]
    fn plane_raw(&self, x: f64, y: f64) -> (f64, f64) {
        (self.u0 + x * (self.u1 - self.u0), self.v0 + y * (self.v1 - self.v0))
    }
    #[inline]
    fn plane(&self, x: f64, y: f64) -> (f64, f64) {
        let (x, y) = self.warped(x, y);
        self.plane_raw(x, y)
    }
    #[inline]
    fn warped(&self, x: f64, y: f64) -> (f64, f64) {
        match &self.warp {
            Some(w) => w.apply(x, y),
            None => (x, y),
        }
    }
}

/// Boundary Warp: each column is stretched so its covered part reaches the top and bottom,
/// then each row so it reaches the sides; `a` blends between none and all of it.
struct Warp {
    a: f64,
    top: Vec<f64>,
    bot: Vec<f64>,
    left: Vec<f64>,
    right: Vec<f64>,
}

fn interp(t: &[f64], x: f64) -> f64 {
    let f = (x * t.len() as f64 - 0.5).clamp(0.0, (t.len() - 1) as f64);
    let i = f.floor() as usize;
    let j = (i + 1).min(t.len() - 1);
    t[i] + (t[j] - t[i]) * (f - i as f64)
}

/// Fills gaps (NaN) from neighbours, then smooths with a box of radius `r`.
fn tidy(v: &mut [f64], r: usize, default: f64) {
    let known: Vec<usize> = (0..v.len()).filter(|&i| v[i].is_finite()).collect();
    if known.is_empty() {
        v.iter_mut().for_each(|x| *x = default);
        return;
    }
    for i in 0..v.len() {
        if !v[i].is_finite() {
            let k = known.partition_point(|&k| k < i);
            v[i] = match (k.checked_sub(1).map(|p| known[p]), known.get(k)) {
                (Some(a), Some(&b)) => v[a] + (v[b] - v[a]) * (i - a) as f64 / (b - a) as f64,
                (Some(a), None) => v[a],
                (None, Some(&b)) => v[b],
                _ => default,
            };
        }
    }
    let src = v.to_vec();
    for i in 0..v.len() {
        let (a, b) = (i.saturating_sub(r), (i + r).min(v.len() - 1));
        v[i] = src[a..=b].iter().sum::<f64>() / (b - a + 1) as f64;
    }
}

impl Warp {
    fn from_grid(g: &[bool], w: usize, h: usize, a: f64) -> Warp {
        let (dy, dx) = (1.0 / h as f64, 1.0 / w as f64);
        let mut top = vec![f64::NAN; w];
        let mut bot = vec![f64::NAN; w];
        for x in 0..w {
            if let Some(y0) = (0..h).find(|&y| g[y * w + x]) {
                let y1 = (0..h).rev().find(|&y| g[y * w + x]).unwrap();
                top[x] = (y0 as f64 + 1.0) * dy;
                bot[x] = y1 as f64 * dy;
            }
        }
        let mut left = vec![f64::NAN; h];
        let mut right = vec![f64::NAN; h];
        for y in 0..h {
            if let Some(x0) = (0..w).find(|&x| g[y * w + x]) {
                let x1 = (0..w).rev().find(|&x| g[y * w + x]).unwrap();
                left[y] = (x0 as f64 + 1.0) * dx;
                right[y] = x1 as f64 * dx;
            }
        }
        tidy(&mut top, w / 60 + 1, 0.0);
        tidy(&mut bot, w / 60 + 1, 1.0);
        tidy(&mut left, h / 60 + 1, 0.0);
        tidy(&mut right, h / 60 + 1, 1.0);
        Warp { a, top, bot, left, right }
    }

    #[inline]
    fn apply(&self, x: f64, y: f64) -> (f64, f64) {
        let (t, b) = (interp(&self.top, x), interp(&self.bot, x));
        let y1 = y + self.a * (t + y * (b - t) - y);
        let (l, r) = (interp(&self.left, y1), interp(&self.right, y1));
        let x1 = x + self.a * (l + x * (r - l) - x);
        (x1, y1)
    }
}

/// Largest axis-aligned rectangle of covered cells: (x0, y0, x1, y1), x1/y1 exclusive.
fn largest_rect(g: &[bool], w: usize, h: usize) -> Option<(usize, usize, usize, usize)> {
    let mut heights = vec![0usize; w];
    let mut best = (0usize, (0, 0, 0, 0));
    for y in 0..h {
        for x in 0..w {
            heights[x] = if g[y * w + x] { heights[x] + 1 } else { 0 };
        }
        let mut stack: Vec<usize> = Vec::new();
        for x in 0..=w {
            let cur = if x < w { heights[x] } else { 0 };
            while let Some(&top) = stack.last() {
                if heights[top] <= cur {
                    break;
                }
                stack.pop();
                let hgt = heights[top];
                let left = stack.last().map_or(0, |&s| s + 1);
                let area = hgt * (x - left);
                if area > best.0 {
                    best = (area, (left, y + 1 - hgt, x, y + 1));
                }
            }
            stack.push(x);
        }
    }
    (best.0 > 0).then_some(best.1)
}

/// Refines rotations and the focal length so matched points line up (Levenberg-Marquardt).
fn bundle_adjust(rots: &mut [M3], f: &mut f64, root: usize, edges: &[Edge], small: &[Img]) {
    let n = rots.len();
    // Up to 60 pairs per edge, spread through its inliers.
    let obs: Vec<(usize, usize, P2, P2)> = edges
        .iter()
        .flat_map(|e| {
            let step = (e.pairs.len() / 60).max(1);
            e.pairs.iter().step_by(step).map(move |&(pa, pb)| (e.a, e.b, pa, pb))
        })
        .collect();
    if obs.is_empty() {
        return;
    }
    let others: Vec<usize> = (0..n).filter(|&i| i != root).collect();
    let mut x: Vec<f64> = std::iter::once(*f).chain(others.iter().flat_map(|&i| geom::rot_vec(&rots[i]))).collect();
    let unpack = |x: &[f64]| -> (f64, Vec<M3>) {
        let mut r = vec![geom::IDENTITY; n];
        for (k, &i) in others.iter().enumerate() {
            r[i] = geom::rodrigues([x[1 + 3 * k], x[2 + 3 * k], x[3 + 3 * k]]);
        }
        (x[0], r)
    };
    let residuals = |x: &[f64]| -> Vec<f64> {
        let (f, r) = unpack(x);
        obs.iter()
            .flat_map(|&(a, b, pa, pb)| {
                let (sa, sb) = (&small[a], &small[b]);
                let ray = [(pa.0 - sa.w as f64 / 2.0) / f, (pa.1 - sa.h as f64 / 2.0) / f, 1.0];
                let c = geom::mv(&r[b], geom::mv(&geom::transpose(&r[a]), ray));
                if c[2] <= 1e-6 {
                    return [200.0, 200.0];
                }
                [f * c[0] / c[2] + sb.w as f64 / 2.0 - pb.0, f * c[1] / c[2] + sb.h as f64 / 2.0 - pb.1]
            })
            .collect()
    };
    let cost = |r: &[f64]| r.iter().map(|v| v * v).sum::<f64>();
    let p = x.len();
    let mut res = residuals(&x);
    let mut c = cost(&res);
    let mut lambda = 1e-3;
    for _ in 0..60 {
        let m = res.len();
        let cols: Vec<Vec<f64>> = (0..p)
            .into_par_iter()
            .map(|j| {
                let h = if j == 0 { 1e-4 * x[0].abs().max(1.0) } else { 1e-6 };
                let mut xp = x.clone();
                xp[j] += h;
                let rp = residuals(&xp);
                rp.iter().zip(&res).map(|(a, b)| (a - b) / h).collect()
            })
            .collect();
        let mut jtj = vec![0.0; p * p];
        let mut jtr = vec![0.0; p];
        for i in 0..p {
            for k in i..p {
                let s: f64 = (0..m).map(|r| cols[i][r] * cols[k][r]).sum();
                jtj[i * p + k] = s;
                jtj[k * p + i] = s;
            }
            jtr[i] = (0..m).map(|r| cols[i][r] * res[r]).sum();
        }
        let mut improved = false;
        for _ in 0..8 {
            let mut a = jtj.clone();
            for i in 0..p {
                a[i * p + i] += lambda * jtj[i * p + i].max(1e-9);
            }
            let Some(d) = geom::solve(a, jtr.iter().map(|v| -v).collect()) else { lambda *= 10.0; continue };
            let xn: Vec<f64> = x.iter().zip(&d).map(|(a, b)| a + b).collect();
            if xn[0] <= 10.0 {
                lambda *= 10.0;
                continue;
            }
            let rn = residuals(&xn);
            let cn = cost(&rn);
            if cn < c {
                let gain = (c - cn) / c.max(1e-12);
                (x, res, c) = (xn, rn, cn);
                lambda = (lambda / 3.0).max(1e-9);
                improved = gain > 1e-7;
                break;
            }
            lambda *= 4.0;
        }
        if !improved {
            break;
        }
    }
    let (fx, r) = unpack(&x);
    *f = fx;
    rots.copy_from_slice(&r);
}

/// Straightens the horizon: "up" is the direction most at right angles to every camera's
/// x axis; the world is turned so it points straight up and the middle looks forward.
fn wave_correct(rots: &mut [M3]) {
    let mut moment = [[0.0; 3]; 3];
    let mut ysum = [0.0; 3];
    let mut zsum = [0.0; 3];
    for r in rots.iter() {
        let (x, y, z) = (r[0], r[1], r[2]);
        for i in 0..3 {
            for j in 0..3 {
                moment[i][j] += x[i] * x[j];
            }
            ysum[i] += y[i];
            zsum[i] += z[i];
        }
    }
    let (vals, vecs) = geom::sym_eigen(&moment);
    let mut up = if vals[1] > 1e-3 * vals[2].max(1e-12) {
        [vecs[0][0], vecs[1][0], vecs[2][0]]
    } else {
        // All photos in a line along one axis: keep the cameras' own up.
        ysum
    };
    let norm = |v: [f64; 3]| {
        let l = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt().max(1e-12);
        [v[0] / l, v[1] / l, v[2] / l]
    };
    up = norm(up);
    if up[0] * ysum[0] + up[1] * ysum[1] + up[2] * ysum[2] < 0.0 {
        up = up.map(|v| -v);
    }
    let dot = |a: [f64; 3], b: [f64; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
    let mut fwd = zsum;
    if dot(fwd, fwd) < 1e-6 {
        fwd = rots[0][2];
    }
    let k = dot(fwd, up);
    let fwd = norm([fwd[0] - k * up[0], fwd[1] - k * up[1], fwd[2] - k * up[2]]);
    let right = [up[1] * fwd[2] - up[2] * fwd[1], up[2] * fwd[0] - up[0] * fwd[2], up[0] * fwd[1] - up[1] * fwd[0]];
    let b: M3 = [right, up, fwd];
    let bt = geom::transpose(&b);
    for r in rots.iter_mut() {
        *r = geom::mul(r, &bt);
    }
}

/// Exposure evening-out: per photo, a multiplier so matched places have the same
/// brightness (least squares in stops, pulled gently towards no change).
fn exposure_gains(edges: &[Edge], small: &[Img]) -> Vec<f32> {
    let n = small.len();
    let patch = |img: &Img, p: P2| -> Option<f32> {
        let (cx, cy) = (p.0.round() as isize, p.1.round() as isize);
        let mut s = 0.0;
        let mut k = 0;
        for dy in -2..=2 {
            for dx in -2..=2 {
                let (x, y) = (cx + dx, cy + dy);
                if x >= 0 && y >= 0 && (x as usize) < img.w && (y as usize) < img.h {
                    s += lum(&img.data[(y as usize * img.w + x as usize) * 3..]);
                    k += 1;
                }
            }
        }
        (k > 0 && s > 0.0).then(|| s / k as f32)
    };
    let mut rows: Vec<(Vec<f64>, f64)> = Vec::new();
    for e in edges {
        let mut logs: Vec<f64> = e.pairs.iter().filter_map(|&(pa, pb)| Some(((patch(&small[e.b], pb)? / patch(&small[e.a], pa)?) as f64).log2())).collect();
        if logs.len() < 5 {
            continue;
        }
        logs.sort_by(f64::total_cmp);
        let med = logs[logs.len() / 2];
        let w = (logs.len() as f64).sqrt();
        let mut row = vec![0.0; n];
        // ga·Ia = gb·Ib  →  la − lb = log2(Ib/Ia).
        row[e.a] = w;
        row[e.b] = -w;
        rows.push((row, w * med));
    }
    for i in 0..n {
        let mut row = vec![0.0; n];
        row[i] = 0.3;
        rows.push((row, 0.0));
    }
    let l = geom::lsq(&rows, n).unwrap_or(vec![0.0; n]);
    l.iter().map(|v| 2f32.powf(v.clamp(-3.0, 3.0) as f32)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn largest_rect_finds_block() {
        let (w, h) = (10, 8);
        let mut g = vec![false; w * h];
        for y in 2..7 {
            for x in 1..9 {
                g[y * w + x] = true;
            }
        }
        g[3 * w + 1] = false;
        assert_eq!(largest_rect(&g, w, h), Some((2, 2, 9, 7)));
    }

    #[test]
    fn projections_invert() {
        for p in Projection::ALL {
            for &(u, v) in &[(0.1, -0.2), (-0.5, 0.3), (0.0, 0.0)] {
                let d = p.inverse(u, v);
                let (a, b) = p.forward(d).unwrap();
                assert!((a - u).abs() < 1e-9 && (b - v).abs() < 1e-9, "{p:?}");
            }
        }
    }

    #[test]
    fn brackets_are_grouped() {
        let mk = |ev: f32, t: i64| {
            let mut info = lumen_raw::RawInfo { make: String::new(), model: String::new(), lens: String::new(), iso: 100.0, shutter: 2f32.powf(ev) / 100.0, aperture: 1.0, focal_len: 0.0, timestamp: t, width: 0, height: 0, raw_width: 0, raw_height: 0, flip: 0, camera_wb: [0.0; 4], daylight_wb: [0.0; 4], duration: 0.0, crop_factor: 1.0 };
            info.iso = 100.0;
            Source { path: format!("{t}.arw").into(), info, meta: Default::default() }
        };
        let srcs: Vec<Source> = (0..9).map(|i| mk([0.0, -2.0, 2.0][i % 3], i as i64)).collect();
        let g = group_brackets(&srcs).unwrap();
        assert_eq!(g.len(), 3);
        assert_eq!(g[1], vec![3, 4, 5]);
        let flat: Vec<Source> = (0..6).map(|i| mk(0.0, i)).collect();
        assert!(group_brackets(&flat).is_none());
    }

    /// Two overlapping views of a synthetic scene: rotations and focal length come out right.
    #[test]
    fn pano_geometry_from_two_views() {
        let (w, h) = (480usize, 320usize);
        let f_true = 400.0;
        let tex = crate::features::tests::texture(1400, 600, 3);
        // The scene: a big image on a cylinder, seen by two cameras turned by 20 degrees.
        let view = |yaw: f64| {
            let r = geom::rodrigues([0.0, yaw, 0.0]);
            let rt = geom::transpose(&r);
            let mut img = Img::new(w, h);
            for y in 0..h {
                for x in 0..w {
                    let d = geom::mv(&rt, [(x as f64 - w as f64 / 2.0) / f_true, (y as f64 - h as f64 / 2.0) / f_true, 1.0]);
                    let (u, v) = Projection::Cylindrical.forward(d).unwrap();
                    let g = tex.sample(700.0 + u * f_true, 300.0 + v * f_true);
                    img.data[(y * w + x) * 3..(y * w + x) * 3 + 3].copy_from_slice(&[g, g, g]);
                }
            }
            img
        };
        let a = view(-0.17);
        let b = view(0.17);
        let fa = features::detect(&match_gray(&a), 2000, &|_, _| true);
        let fb = features::detect(&match_gray(&b), 2000, &|_, _| true);
        let m = features::match_features(&fa, &fb);
        let src: Vec<P2> = m.iter().map(|&(i, _)| fa.point(i)).collect();
        let dst: Vec<P2> = m.iter().map(|&(_, j)| fb.point(j)).collect();
        let (hm, inl) = geom::ransac(&src, &dst, 4, 2000, 3.0, geom::homography).unwrap();
        assert!(inl.len() > 30, "{} inliers", inl.len());
        let edges = vec![Edge { a: 0, b: 1, h: hm, pairs: inl.iter().map(|&i| (src[i], dst[i])).collect() }];
        let small = vec![a, b];
        let mut f = 300.0; // a poor first guess
        let k = kmat(f, w, h);
        let mr = geom::orthonormalize(&geom::mul(&geom::mul(&geom::inv(&k).unwrap(), &hm), &k)).unwrap();
        let mut rots = vec![geom::IDENTITY, mr];
        bundle_adjust(&mut rots, &mut f, 0, &edges, &small);
        assert!((f - f_true).abs() < 12.0, "f = {f}");
        let rel = geom::rot_vec(&geom::mul(&rots[1], &geom::transpose(&rots[0])));
        assert!((rel[1] - 0.34).abs() < 0.01, "{rel:?}");
    }
}
