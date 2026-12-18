//! Plain float images (RGB and grey) and the few operations merging needs.

use rayon::prelude::*;

/// Interleaved linear RGB.
#[derive(Clone)]
pub struct Img {
    pub w: usize,
    pub h: usize,
    pub data: Vec<f32>,
}

/// One channel.
#[derive(Clone)]
pub struct Gray {
    pub w: usize,
    pub h: usize,
    pub data: Vec<f32>,
}

#[inline]
pub fn lum(c: &[f32]) -> f32 {
    0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2]
}

impl Img {
    pub fn new(w: usize, h: usize) -> Self {
        Self { w, h, data: vec![0.0; w * h * 3] }
    }

    /// Bilinear sample at (x, y) in pixel coordinates (pixel centres on integers).
    /// `None` outside the image.
    #[inline]
    pub fn sample(&self, x: f64, y: f64) -> Option<[f32; 3]> {
        if !(x >= -0.5 && y >= -0.5 && x <= self.w as f64 - 0.5 && y <= self.h as f64 - 0.5) {
            return None;
        }
        let x = x.clamp(0.0, (self.w - 1) as f64);
        let y = y.clamp(0.0, (self.h - 1) as f64);
        let (x0, y0) = (x.floor() as usize, y.floor() as usize);
        let (x1, y1) = ((x0 + 1).min(self.w - 1), (y0 + 1).min(self.h - 1));
        let (fx, fy) = ((x - x0 as f64) as f32, (y - y0 as f64) as f32);
        let p = |xx: usize, yy: usize| (yy * self.w + xx) * 3;
        let (a, b, c, d) = (p(x0, y0), p(x1, y0), p(x0, y1), p(x1, y1));
        let s = &self.data;
        Some(std::array::from_fn(|k| {
            let top = s[a + k] + (s[b + k] - s[a + k]) * fx;
            let bot = s[c + k] + (s[d + k] - s[c + k]) * fx;
            top + (bot - top) * fy
        }))
    }

    pub fn luminance(&self) -> Gray {
        Gray { w: self.w, h: self.h, data: self.data.par_chunks_exact(3).map(lum).collect() }
    }

    /// Box-filter shrink by a whole factor so the long side is ≤ `max_edge`.
    pub fn shrink(&self, max_edge: usize) -> Img {
        let f = self.w.max(self.h).div_ceil(max_edge.max(1));
        if f <= 1 {
            return self.clone();
        }
        let (w, h) = (self.w / f, self.h / f);
        let mut data = vec![0f32; w * h * 3];
        let inv = 1.0 / (f * f) as f32;
        data.par_chunks_mut(w * 3).enumerate().for_each(|(y, row)| {
            for x in 0..w {
                let mut acc = [0f32; 3];
                for dy in 0..f {
                    let base = ((y * f + dy) * self.w + x * f) * 3;
                    for dx in 0..f {
                        for k in 0..3 {
                            acc[k] += self.data[base + dx * 3 + k];
                        }
                    }
                }
                for k in 0..3 {
                    row[x * 3 + k] = acc[k] * inv;
                }
            }
        });
        Img { w, h, data }
    }

    /// Bilinear resize to exactly `w`×`h`.
    pub fn resize(&self, w: usize, h: usize) -> Img {
        let (sx, sy) = (self.w as f64 / w as f64, self.h as f64 / h as f64);
        let mut data = vec![0f32; w * h * 3];
        data.par_chunks_mut(w * 3).enumerate().for_each(|(y, row)| {
            for x in 0..w {
                let c = self.sample((x as f64 + 0.5) * sx - 0.5, (y as f64 + 0.5) * sy - 0.5).unwrap_or([0.0; 3]);
                row[x * 3..x * 3 + 3].copy_from_slice(&c);
            }
        });
        Img { w, h, data }
    }
}

impl Gray {
    pub fn new(w: usize, h: usize) -> Self {
        Self { w, h, data: vec![0.0; w * h] }
    }

    #[inline]
    pub fn at(&self, x: usize, y: usize) -> f32 {
        self.data[y * self.w + x]
    }

    /// Bilinear sample, clamped at the edges.
    #[inline]
    pub fn sample(&self, x: f64, y: f64) -> f32 {
        let x = x.clamp(0.0, (self.w - 1) as f64);
        let y = y.clamp(0.0, (self.h - 1) as f64);
        let (x0, y0) = (x.floor() as usize, y.floor() as usize);
        let (x1, y1) = ((x0 + 1).min(self.w - 1), (y0 + 1).min(self.h - 1));
        let (fx, fy) = ((x - x0 as f64) as f32, (y - y0 as f64) as f32);
        let top = self.at(x0, y0) + (self.at(x1, y0) - self.at(x0, y0)) * fx;
        let bot = self.at(x0, y1) + (self.at(x1, y1) - self.at(x0, y1)) * fx;
        top + (bot - top) * fy
    }

    /// Box blur of radius `r` (separable running sums).
    pub fn box_blur(&self, r: usize) -> Gray {
        if r == 0 {
            return self.clone();
        }
        let (w, h) = (self.w, self.h);
        let mut tmp = vec![0f32; w * h];
        tmp.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
            let src = &self.data[y * w..(y + 1) * w];
            let mut acc = 0f32;
            let n = (2 * r + 1) as f32;
            for i in 0..=r {
                acc += src[i.min(w - 1)];
            }
            acc += src[0] * r as f32;
            for x in 0..w {
                row[x] = acc / n;
                let add = src[(x + r + 1).min(w - 1)];
                let sub = src[x.saturating_sub(r)];
                acc += add - sub;
            }
        });
        let mut out = vec![0f32; w * h];
        // Vertical pass, column blocks in parallel.
        out.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
            let n = (2 * r + 1) as f32;
            let y0 = y as isize - r as isize;
            for x in 0..w {
                let mut acc = 0f32;
                for k in 0..(2 * r + 1) as isize {
                    let yy = (y0 + k).clamp(0, h as isize - 1) as usize;
                    acc += tmp[yy * w + x];
                }
                row[x] = acc / n;
            }
        });
        Gray { w, h, data: out }
    }

    /// Minimum over a (2r+1)² window.
    pub fn erode(&self, r: usize) -> Gray {
        let (w, h) = (self.w, self.h);
        let mut tmp = vec![0f32; w * h];
        tmp.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
            for x in 0..w {
                let mut m = f32::MAX;
                for xx in x.saturating_sub(r)..=(x + r).min(w - 1) {
                    m = m.min(self.data[y * w + xx]);
                }
                row[x] = m;
            }
        });
        let mut out = vec![0f32; w * h];
        out.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
            for x in 0..w {
                let mut m = f32::MAX;
                for yy in y.saturating_sub(r)..=(y + r).min(h - 1) {
                    m = m.min(tmp[yy * w + x]);
                }
                row[x] = m;
            }
        });
        Gray { w, h, data: out }
    }
}

/// Smooth 0→1 step between `a` and `b`.
#[inline]
pub fn smoothstep(a: f32, b: f32, x: f32) -> f32 {
    let t = ((x - a) / (b - a)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Fills pixels with zero weight from their surroundings (push-pull: a pyramid of
/// weighted averages, then holes filled from the coarser levels, smoothly upsampled).
/// Used for Fill Edges. `valid` is 0..1 per pixel.
pub fn push_pull_fill(img: &mut Img, valid: &[f32]) {
    // Each level: size, colour (not premultiplied) and weight 0..1.
    let mut levels: Vec<(usize, usize, Vec<f32>, Vec<f32>)> = vec![(img.w, img.h, img.data.clone(), valid.iter().map(|v| v.clamp(0.0, 1.0)).collect())];
    while levels.last().is_some_and(|l| l.0 > 1 || l.1 > 1) {
        let (pw, ph, pc, pv) = levels.last().unwrap();
        let (pw, ph) = (*pw, *ph);
        let (nw, nh) = (pw.div_ceil(2), ph.div_ceil(2));
        let mut nc = vec![0f32; nw * nh * 3];
        let mut nv = vec![0f32; nw * nh];
        nc.par_chunks_mut(nw * 3).zip(nv.par_chunks_mut(nw)).enumerate().for_each(|(y, (crow, vrow))| {
            for x in 0..nw {
                let mut acc = [0f32; 4];
                for dy in 0..2 {
                    for dx in 0..2 {
                        let (sx, sy) = ((2 * x + dx).min(pw - 1), (2 * y + dy).min(ph - 1));
                        let i = sy * pw + sx;
                        let v = pv[i];
                        acc[0] += pc[i * 3] * v;
                        acc[1] += pc[i * 3 + 1] * v;
                        acc[2] += pc[i * 3 + 2] * v;
                        acc[3] += v;
                    }
                }
                if acc[3] > 0.0 {
                    for k in 0..3 {
                        crow[x * 3 + k] = acc[k] / acc[3];
                    }
                    vrow[x] = acc[3].min(1.0);
                }
            }
        });
        levels.push((nw, nh, nc, nv));
    }
    for l in (0..levels.len() - 1).rev() {
        let (fine, coarse) = levels.split_at_mut(l + 1);
        let (cw, ch, cc, _) = &coarse[0];
        let coarse_img = Img { w: *cw, h: *ch, data: cc.clone() };
        let (fw, _, fc, fv) = &mut fine[l];
        let fw = *fw;
        let (sx, sy) = (*cw as f64 / fw as f64, *ch as f64 / (fc.len() / 3 / fw) as f64);
        fc.par_chunks_mut(fw * 3).zip(fv.par_chunks_mut(fw)).enumerate().for_each(|(y, (crow, vrow))| {
            for x in 0..fw {
                let v = vrow[x];
                if v >= 1.0 {
                    continue;
                }
                let c = coarse_img.sample((x as f64 + 0.5) * sx - 0.5, (y as f64 + 0.5) * sy - 0.5).unwrap_or([0.0; 3]);
                for k in 0..3 {
                    crow[x * 3 + k] = crow[x * 3 + k] * v + c[k] * (1.0 - v);
                }
                vrow[x] = 1.0;
            }
        });
    }
    img.data = std::mem::take(&mut levels[0].2);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fill_keeps_valid_and_fills_holes() {
        let (w, h) = (64, 48);
        let mut img = Img::new(w, h);
        let mut valid = vec![0f32; w * h];
        for y in 0..h {
            for x in 10..w {
                img.data[(y * w + x) * 3] = 0.5;
                img.data[(y * w + x) * 3 + 1] = 0.25;
                valid[y * w + x] = 1.0;
            }
        }
        push_pull_fill(&mut img, &valid);
        for y in 0..h {
            for x in 0..w {
                let r = img.data[(y * w + x) * 3];
                assert!((r - 0.5).abs() < 0.02, "{x},{y}: {r}");
            }
        }
    }
}
