//! Corner features and matching (our own ORB-like detector): Harris corners spread over the
//! frame, an orientation from the patch's intensity centroid, and a steered 256-bit BRIEF
//! descriptor compared by Hamming distance.

use crate::geom::{Rng, P2};
use crate::image::Gray;
use rayon::prelude::*;

const PATCH: i32 = 15;
const BORDER: usize = 24;

#[derive(Clone, Copy, Debug)]
pub struct Keypoint {
    pub x: f32,
    pub y: f32,
    pub score: f32,
}

pub struct Features {
    pub kps: Vec<Keypoint>,
    pub desc: Vec<[u64; 4]>,
}

impl Features {
    pub fn point(&self, i: usize) -> P2 {
        (self.kps[i].x as f64, self.kps[i].y as f64)
    }
}

/// Harris response map (Sobel gradients, structure tensor over a 5x5 box).
fn harris(g: &Gray) -> Gray {
    let (w, h) = (g.w, g.h);
    let mut ixx = Gray::new(w, h);
    let mut iyy = Gray::new(w, h);
    let mut ixy = Gray::new(w, h);
    ixx.data
        .par_chunks_mut(w)
        .zip(iyy.data.par_chunks_mut(w))
        .zip(ixy.data.par_chunks_mut(w))
        .enumerate()
        .for_each(|(y, ((a, b), c))| {
            if y == 0 || y + 1 >= h {
                return;
            }
            for x in 1..w - 1 {
                let p = |dx: isize, dy: isize| g.at((x as isize + dx) as usize, (y as isize + dy) as usize);
                let gx = (p(1, -1) + 2.0 * p(1, 0) + p(1, 1)) - (p(-1, -1) + 2.0 * p(-1, 0) + p(-1, 1));
                let gy = (p(-1, 1) + 2.0 * p(0, 1) + p(1, 1)) - (p(-1, -1) + 2.0 * p(0, -1) + p(1, -1));
                a[x] = gx * gx;
                b[x] = gy * gy;
                c[x] = gx * gy;
            }
        });
    let (sxx, syy, sxy) = (ixx.box_blur(2), iyy.box_blur(2), ixy.box_blur(2));
    let data = (0..w * h)
        .into_par_iter()
        .map(|i| {
            let (a, b, c) = (sxx.data[i], syy.data[i], sxy.data[i]);
            a * b - c * c - 0.04 * (a + b) * (a + b)
        })
        .collect();
    Gray { w, h, data }
}

/// Up to `max` strong corners, at most a few per grid cell so they cover the frame.
/// `mask(x, y)` can rule out places (e.g. clipped highlights).
pub fn corners(g: &Gray, max: usize, mask: &(dyn Fn(usize, usize) -> bool + Sync)) -> Vec<Keypoint> {
    let (w, h) = (g.w, g.h);
    if w <= 2 * BORDER + 2 || h <= 2 * BORDER + 2 {
        return Vec::new();
    }
    let r = harris(g);
    let peak = r.data.par_iter().cloned().reduce(|| 0.0, f32::max);
    let floor = peak * 1e-4;
    let cell = ((w * h) as f64 / (max as f64 / 2.0)).sqrt().max(8.0) as usize;
    let (cw, ch) = (w.div_ceil(cell), h.div_ceil(cell));
    let per_cell: Vec<Vec<Keypoint>> = (0..cw * ch)
        .into_par_iter()
        .map(|c| {
            let (x0, y0) = ((c % cw) * cell, (c / cw) * cell);
            let mut best: Vec<Keypoint> = Vec::new();
            for y in y0.max(BORDER)..(y0 + cell).min(h - BORDER) {
                for x in x0.max(BORDER)..(x0 + cell).min(w - BORDER) {
                    let v = r.at(x, y);
                    if v <= floor {
                        continue;
                    }
                    let is_max = (-1..=1isize).all(|dy| (-1..=1isize).all(|dx| (dx == 0 && dy == 0) || r.at((x as isize + dx) as usize, (y as isize + dy) as usize) < v));
                    if is_max && mask(x, y) {
                        // Sub-pixel peak (parabola through the neighbours).
                        let sub = |a: f32, b: f32, c: f32| {
                            let d = a - 2.0 * b + c;
                            if d.abs() > 1e-12 { (0.5 * (a - c) / d).clamp(-0.5, 0.5) } else { 0.0 }
                        };
                        let fx = sub(r.at(x - 1, y), v, r.at(x + 1, y));
                        let fy = sub(r.at(x, y - 1), v, r.at(x, y + 1));
                        best.push(Keypoint { x: x as f32 + fx, y: y as f32 + fy, score: v });
                    }
                }
            }
            best.sort_by(|a, b| b.score.total_cmp(&a.score));
            best.truncate(3);
            best
        })
        .collect();
    let mut all: Vec<Keypoint> = per_cell.into_iter().flatten().collect();
    all.sort_by(|a, b| b.score.total_cmp(&a.score));
    all.truncate(max);
    all
}

/// The BRIEF test pairs (fixed, Gaussian around the centre).
fn pairs() -> &'static [(i32, i32, i32, i32); 256] {
    static P: std::sync::OnceLock<[(i32, i32, i32, i32); 256]> = std::sync::OnceLock::new();
    P.get_or_init(|| {
        let mut rng = Rng(0x2545_F491_4F6C_DD1D);
        let mut g = || {
            // Box-Muller, σ = 31/5, clipped to the patch.
            let (u, v) = (rng.unit().max(1e-12), rng.unit());
            let n = (-2.0 * u.ln()).sqrt() * (std::f64::consts::TAU * v).cos() * (31.0 / 5.0);
            (n.round() as i32).clamp(-PATCH, PATCH)
        };
        std::array::from_fn(|_| (g(), g(), g(), g()))
    })
}

/// Features at the given corners of `g`.
pub fn describe(g: &Gray, kps: Vec<Keypoint>) -> Features {
    let s = g.box_blur(2);
    let pairs = pairs();
    let out: Vec<Option<(Keypoint, [u64; 4])>> = kps
        .par_iter()
        .map(|k| {
            let (cx, cy) = (k.x.round() as i32, k.y.round() as i32);
            let at = |x: i32, y: i32| -> Option<f32> {
                (x >= 0 && y >= 0 && (x as usize) < s.w && (y as usize) < s.h).then(|| s.at(x as usize, y as usize))
            };
            // Orientation: intensity centroid within radius 12.
            let (mut m10, mut m01) = (0f32, 0f32);
            for dy in -12..=12 {
                for dx in -12..=12i32 {
                    if dx * dx + dy * dy <= 144 {
                        let v = at(cx + dx, cy + dy)?;
                        m10 += dx as f32 * v;
                        m01 += dy as f32 * v;
                    }
                }
            }
            let a = m01.atan2(m10);
            let (ca, sa) = (a.cos(), a.sin());
            let rot = |x: i32, y: i32| ((x as f32 * ca - y as f32 * sa).round() as i32, (x as f32 * sa + y as f32 * ca).round() as i32);
            let mut d = [0u64; 4];
            for (i, &(x1, y1, x2, y2)) in pairs.iter().enumerate() {
                let (ax, ay) = rot(x1, y1);
                let (bx, by) = rot(x2, y2);
                if at(cx + ax, cy + ay)? < at(cx + bx, cy + by)? {
                    d[i / 64] |= 1 << (i % 64);
                }
            }
            Some((*k, d))
        })
        .collect();
    let (kps, desc) = out.into_iter().flatten().unzip();
    Features { kps, desc }
}

pub fn detect(g: &Gray, max: usize, mask: &(dyn Fn(usize, usize) -> bool + Sync)) -> Features {
    describe(g, corners(g, max, mask))
}

#[inline]
fn hamming(a: &[u64; 4], b: &[u64; 4]) -> u32 {
    (a[0] ^ b[0]).count_ones() + (a[1] ^ b[1]).count_ones() + (a[2] ^ b[2]).count_ones() + (a[3] ^ b[3]).count_ones()
}

fn best_two(d: &[u64; 4], set: &[[u64; 4]]) -> (usize, u32, u32) {
    let (mut bi, mut b1, mut b2) = (0, u32::MAX, u32::MAX);
    for (j, e) in set.iter().enumerate() {
        let h = hamming(d, e);
        if h < b1 {
            (b2, b1, bi) = (b1, h, j);
        } else if h < b2 {
            b2 = h;
        }
    }
    (bi, b1, b2)
}

/// Matches (index in `a`, index in `b`): best match both ways, clearly better than the
/// second best (ratio test).
pub fn match_features(a: &Features, b: &Features) -> Vec<(usize, usize)> {
    if a.desc.is_empty() || b.desc.is_empty() {
        return Vec::new();
    }
    let back: Vec<usize> = b.desc.par_iter().map(|d| best_two(d, &a.desc).0).collect();
    a.desc
        .par_iter()
        .enumerate()
        .filter_map(|(i, d)| {
            let (j, d1, d2) = best_two(d, &b.desc);
            (d1 < 80 && (d1 as f32) < 0.85 * d2 as f32 && back[j] == i).then_some((i, j))
        })
        .collect()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::geom;

    /// A textured test image: smooth random blobs.
    pub fn texture(w: usize, h: usize, seed: u64) -> Gray {
        let mut rng = Rng(seed);
        let blobs: Vec<(f32, f32, f32, f32)> = (0..(w * h / 400).max(400)).map(|_| (rng.unit() as f32 * w as f32, rng.unit() as f32 * h as f32, 3.0 + rng.unit() as f32 * 12.0, rng.unit() as f32)).collect();
        let mut g = Gray::new(w, h);
        g.data.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
            for x in 0..w {
                let mut v = 0.1;
                for &(bx, by, r, a) in &blobs {
                    let d2 = (x as f32 - bx).powi(2) + (y as f32 - by).powi(2);
                    if d2 < 9.0 * r * r {
                        v += a * (-d2 / (r * r)).exp();
                    }
                }
                row[x] = v.min(2.0) / 2.0;
            }
        });
        g
    }

    #[test]
    fn finds_a_known_shift_and_rotation() {
        let (w, h) = (420, 320);
        let big = texture(w + 60, h + 60, 7);
        // b = a rotated by 3 degrees and shifted, sampled from the same texture.
        let t = 3f64.to_radians();
        let m: geom::M3 = [[t.cos(), -t.sin(), 30.0 + 6.4], [t.sin(), t.cos(), 30.0 - 4.2], [0.0, 0.0, 1.0]];
        let mut a = Gray::new(w, h);
        let mut b = Gray::new(w, h);
        for y in 0..h {
            for x in 0..w {
                a.data[y * w + x] = big.sample(x as f64 + 30.0, y as f64 + 30.0);
                let (sx, sy) = geom::apply(&m, (x as f64, y as f64));
                b.data[y * w + x] = big.sample(sx, sy);
            }
        }
        let fa = detect(&a, 1500, &|_, _| true);
        let fb = detect(&b, 1500, &|_, _| true);
        let mt = match_features(&fb, &fa);
        assert!(mt.len() > 40, "{} matches", mt.len());
        let src: Vec<P2> = mt.iter().map(|&(i, _)| fb.point(i)).collect();
        let dst: Vec<P2> = mt.iter().map(|&(_, j)| fa.point(j)).collect();
        let (s, inl) = geom::ransac(&src, &dst, 2, 500, 2.0, geom::similarity).unwrap();
        assert!(inl.len() > 30);
        // b(x) = a(m(x) - 30): so s ≈ m - (30, 30).
        assert!((s[0][2] - 6.4).abs() < 0.3 && (s[1][2] + 4.2).abs() < 0.3, "{s:?}");
        assert!((s[1][0].atan2(s[0][0]) - t).abs() < 0.003);
    }
}
