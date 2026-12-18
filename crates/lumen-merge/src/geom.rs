//! Small linear algebra for alignment and stitching: 3x3 matrices, least squares,
//! homographies, similarities, RANSAC, rotations.

pub type M3 = [[f64; 3]; 3];
pub type P2 = (f64, f64);

pub const IDENTITY: M3 = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];

pub fn mul(a: &M3, b: &M3) -> M3 {
    let mut o = [[0.0; 3]; 3];
    for i in 0..3 {
        for j in 0..3 {
            o[i][j] = a[i][0] * b[0][j] + a[i][1] * b[1][j] + a[i][2] * b[2][j];
        }
    }
    o
}

pub fn transpose(a: &M3) -> M3 {
    let mut o = [[0.0; 3]; 3];
    for i in 0..3 {
        for j in 0..3 {
            o[i][j] = a[j][i];
        }
    }
    o
}

pub fn det(a: &M3) -> f64 {
    a[0][0] * (a[1][1] * a[2][2] - a[1][2] * a[2][1]) - a[0][1] * (a[1][0] * a[2][2] - a[1][2] * a[2][0]) + a[0][2] * (a[1][0] * a[2][1] - a[1][1] * a[2][0])
}

pub fn inv(a: &M3) -> Option<M3> {
    let d = det(a);
    if d.abs() < 1e-15 {
        return None;
    }
    let c = |r0: usize, c0: usize, r1: usize, c1: usize| a[r0][c0] * a[r1][c1] - a[r0][c1] * a[r1][c0];
    Some([
        [c(1, 1, 2, 2) / d, -c(0, 1, 2, 2) / d, c(0, 1, 1, 2) / d],
        [-c(1, 0, 2, 2) / d, c(0, 0, 2, 2) / d, -c(0, 0, 1, 2) / d],
        [c(1, 0, 2, 1) / d, -c(0, 0, 2, 1) / d, c(0, 0, 1, 1) / d],
    ])
}

pub fn mv(a: &M3, v: [f64; 3]) -> [f64; 3] {
    [
        a[0][0] * v[0] + a[0][1] * v[1] + a[0][2] * v[2],
        a[1][0] * v[0] + a[1][1] * v[1] + a[1][2] * v[2],
        a[2][0] * v[0] + a[2][1] * v[1] + a[2][2] * v[2],
    ]
}

/// Maps a point through a homography (or any 3x3 transform).
#[inline]
pub fn apply(m: &M3, p: P2) -> P2 {
    let z = m[2][0] * p.0 + m[2][1] * p.1 + m[2][2];
    let z = if z.abs() < 1e-12 { 1e-12 } else { z };
    ((m[0][0] * p.0 + m[0][1] * p.1 + m[0][2]) / z, (m[1][0] * p.0 + m[1][1] * p.1 + m[1][2]) / z)
}

/// Pixel-centre scaling: a pixel at `x` in an image `s` times smaller sits at `s(x+½)-½`.
pub fn scale_m(s: f64) -> M3 {
    let t = 0.5 * s - 0.5;
    [[s, 0.0, t], [0.0, s, t], [0.0, 0.0, 1.0]]
}

/// A transform between two images of one size, carried to images `s` times bigger.
pub fn rescale(m: &M3, s: f64) -> M3 {
    let a = scale_m(s);
    mul(&mul(&a, m), &inv(&a).unwrap())
}

/// Solves `a x = b` (Gaussian elimination, partial pivoting). `a` is n×n row-major.
pub fn solve(mut a: Vec<f64>, mut b: Vec<f64>) -> Option<Vec<f64>> {
    let n = b.len();
    for c in 0..n {
        let p = (c..n).max_by(|&i, &j| a[i * n + c].abs().total_cmp(&a[j * n + c].abs()))?;
        if a[p * n + c].abs() < 1e-14 {
            return None;
        }
        if p != c {
            for k in 0..n {
                a.swap(p * n + k, c * n + k);
            }
            b.swap(p, c);
        }
        for r in c + 1..n {
            let f = a[r * n + c] / a[c * n + c];
            if f != 0.0 {
                for k in c..n {
                    a[r * n + k] -= f * a[c * n + k];
                }
                b[r] -= f * b[c];
            }
        }
    }
    let mut x = vec![0.0; n];
    for r in (0..n).rev() {
        let mut s = b[r];
        for k in r + 1..n {
            s -= a[r * n + k] * x[k];
        }
        x[r] = s / a[r * n + r];
    }
    Some(x)
}

/// Least squares: rows of `a` (each `n` long) and `b`, through the normal equations.
pub fn lsq(rows: &[(Vec<f64>, f64)], n: usize) -> Option<Vec<f64>> {
    let mut ata = vec![0.0; n * n];
    let mut atb = vec![0.0; n];
    for (r, y) in rows {
        for i in 0..n {
            atb[i] += r[i] * y;
            for j in 0..n {
                ata[i * n + j] += r[i] * r[j];
            }
        }
    }
    solve(ata, atb)
}

/// Hartley normalisation: centroid to 0, mean distance √2.
fn normaliser(p: &[P2]) -> M3 {
    let n = p.len().max(1) as f64;
    let (mx, my) = p.iter().fold((0.0, 0.0), |a, q| (a.0 + q.0, a.1 + q.1));
    let (mx, my) = (mx / n, my / n);
    let d = p.iter().map(|q| ((q.0 - mx).powi(2) + (q.1 - my).powi(2)).sqrt()).sum::<f64>() / n;
    let s = if d > 1e-9 { std::f64::consts::SQRT_2 / d } else { 1.0 };
    [[s, 0.0, -s * mx], [0.0, s, -s * my], [0.0, 0.0, 1.0]]
}

/// Homography mapping `src` to `dst` (≥ 4 pairs), least squares with h33 = 1.
pub fn homography(src: &[P2], dst: &[P2]) -> Option<M3> {
    if src.len() < 4 {
        return None;
    }
    let (ns, nd) = (normaliser(src), normaliser(dst));
    let mut rows = Vec::with_capacity(src.len() * 2);
    for (s, d) in src.iter().zip(dst) {
        let (x, y) = apply(&ns, *s);
        let (u, v) = apply(&nd, *d);
        rows.push((vec![x, y, 1.0, 0.0, 0.0, 0.0, -u * x, -u * y], u));
        rows.push((vec![0.0, 0.0, 0.0, x, y, 1.0, -v * x, -v * y], v));
    }
    let h = lsq(&rows, 8)?;
    let hn = [[h[0], h[1], h[2]], [h[3], h[4], h[5]], [h[6], h[7], 1.0]];
    let m = mul(&mul(&inv(&nd)?, &hn), &ns);
    let s = m[2][2];
    if s.abs() < 1e-12 || !m.iter().flatten().all(|v| v.is_finite()) {
        return None;
    }
    Some(m.map(|r| r.map(|v| v / s)))
}

/// Similarity (rotation, uniform scale, shift) mapping `src` to `dst`, least squares.
pub fn similarity(src: &[P2], dst: &[P2]) -> Option<M3> {
    if src.len() < 2 {
        return None;
    }
    let rows: Vec<(Vec<f64>, f64)> = src
        .iter()
        .zip(dst)
        .flat_map(|(s, d)| [(vec![s.0, -s.1, 1.0, 0.0], d.0), (vec![s.1, s.0, 0.0, 1.0], d.1)])
        .collect();
    let p = lsq(&rows, 4)?;
    Some([[p[0], -p[1], p[2]], [p[1], p[0], p[3]], [0.0, 0.0, 1.0]])
}

/// Tiny deterministic random numbers (xorshift).
pub struct Rng(pub u64);

impl Rng {
    pub fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    pub fn below(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }
    pub fn unit(&mut self) -> f64 {
        (self.next() >> 11) as f64 / (1u64 << 53) as f64
    }
}

/// RANSAC: fits `fit` to random minimal samples of `k` pairs, keeps the model with the most
/// pairs within `thr` pixels, then refits on those. Returns the model and its inliers.
pub fn ransac(src: &[P2], dst: &[P2], k: usize, iters: usize, thr: f64, fit: fn(&[P2], &[P2]) -> Option<M3>) -> Option<(M3, Vec<usize>)> {
    let n = src.len();
    if n < k + 2 {
        return None;
    }
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15 ^ n as u64);
    let thr2 = thr * thr;
    let inliers_of = |m: &M3| -> Vec<usize> {
        (0..n)
            .filter(|&i| {
                let (x, y) = apply(m, src[i]);
                (x - dst[i].0).powi(2) + (y - dst[i].1).powi(2) < thr2
            })
            .collect()
    };
    let mut best: Option<(M3, Vec<usize>)> = None;
    let mut idx = vec![0usize; k];
    for _ in 0..iters {
        for j in 0..k {
            loop {
                let c = rng.below(n);
                if !idx[..j].contains(&c) {
                    idx[j] = c;
                    break;
                }
            }
        }
        let s: Vec<P2> = idx.iter().map(|&i| src[i]).collect();
        let d: Vec<P2> = idx.iter().map(|&i| dst[i]).collect();
        let Some(m) = fit(&s, &d) else { continue };
        let inl = inliers_of(&m);
        if best.as_ref().is_none_or(|b| inl.len() > b.1.len()) {
            let done = inl.len() * 10 > n * 9;
            best = Some((m, inl));
            if done {
                break;
            }
        }
    }
    let (mut m, mut inl) = best?;
    // Refit on the inliers, twice (the set can grow).
    for _ in 0..2 {
        let s: Vec<P2> = inl.iter().map(|&i| src[i]).collect();
        let d: Vec<P2> = inl.iter().map(|&i| dst[i]).collect();
        let Some(m2) = fit(&s, &d) else { break };
        let inl2 = inliers_of(&m2);
        if inl2.len() < inl.len() {
            break;
        }
        (m, inl) = (m2, inl2);
    }
    Some((m, inl))
}

/// Rotation matrix from a rotation vector (axis × angle).
pub fn rodrigues(v: [f64; 3]) -> M3 {
    let t = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    if t < 1e-12 {
        return [[1.0, -v[2], v[1]], [v[2], 1.0, -v[0]], [-v[1], v[0], 1.0]];
    }
    let (x, y, z) = (v[0] / t, v[1] / t, v[2] / t);
    let (c, s) = (t.cos(), t.sin());
    let k = 1.0 - c;
    [
        [c + x * x * k, x * y * k - z * s, x * z * k + y * s],
        [y * x * k + z * s, c + y * y * k, y * z * k - x * s],
        [z * x * k - y * s, z * y * k + x * s, c + z * z * k],
    ]
}

/// The rotation vector of a rotation matrix.
pub fn rot_vec(r: &M3) -> [f64; 3] {
    let c = ((r[0][0] + r[1][1] + r[2][2] - 1.0) / 2.0).clamp(-1.0, 1.0);
    let t = c.acos();
    let v = [r[2][1] - r[1][2], r[0][2] - r[2][0], r[1][0] - r[0][1]];
    if t < 1e-9 {
        return [v[0] / 2.0, v[1] / 2.0, v[2] / 2.0];
    }
    let s = t / (2.0 * t.sin().max(1e-12));
    [v[0] * s, v[1] * s, v[2] * s]
}

/// The nearest rotation (polar decomposition by averaging with the inverse transpose).
pub fn orthonormalize(m: &M3) -> Option<M3> {
    let d = det(m);
    if d.abs() < 1e-12 {
        return None;
    }
    let s = d.signum() * d.abs().cbrt();
    let mut r = m.map(|row| row.map(|v| v / s));
    for _ in 0..30 {
        let it = transpose(&inv(&r)?);
        let next: M3 = std::array::from_fn(|i| std::array::from_fn(|j| 0.5 * (r[i][j] + it[i][j])));
        let diff: f64 = (0..3).flat_map(|i| (0..3).map(move |j| (i, j))).map(|(i, j)| (next[i][j] - r[i][j]).abs()).sum();
        r = next;
        if diff < 1e-12 {
            break;
        }
    }
    (det(&r) > 0.0).then_some(r)
}

/// Eigenvalues (ascending) and eigenvectors (columns of the matrix) of a symmetric 3x3.
pub fn sym_eigen(m: &M3) -> ([f64; 3], M3) {
    let mut a = *m;
    let mut v = IDENTITY;
    for _ in 0..50 {
        let (mut p, mut q, mut big) = (0, 1, 0.0);
        for i in 0..3 {
            for j in i + 1..3 {
                if a[i][j].abs() > big {
                    (p, q, big) = (i, j, a[i][j].abs());
                }
            }
        }
        if big < 1e-15 {
            break;
        }
        let th = 0.5 * (2.0 * a[p][q]).atan2(a[q][q] - a[p][p]);
        let (c, s) = (th.cos(), th.sin());
        let mut j = IDENTITY;
        j[p][p] = c;
        j[q][q] = c;
        j[p][q] = s;
        j[q][p] = -s;
        a = mul(&mul(&transpose(&j), &a), &j);
        v = mul(&v, &j);
    }
    let mut idx = [0usize, 1, 2];
    idx.sort_by(|&x, &y| a[x][x].total_cmp(&a[y][y]));
    let vals = idx.map(|i| a[i][i]);
    let vecs: M3 = std::array::from_fn(|r| std::array::from_fn(|c| v[r][idx[c]]));
    (vals, vecs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn homography_recovers_known() {
        let h: M3 = [[1.02, 0.03, 12.0], [-0.02, 0.98, -7.0], [1e-5, -2e-5, 1.0]];
        let src: Vec<P2> = (0..30).map(|i| ((i * 37 % 400) as f64, (i * 91 % 300) as f64)).collect();
        let dst: Vec<P2> = src.iter().map(|p| apply(&h, *p)).collect();
        let m = homography(&src, &dst).unwrap();
        for p in &src {
            let (a, b) = (apply(&m, *p), apply(&h, *p));
            assert!((a.0 - b.0).abs() < 1e-6 && (a.1 - b.1).abs() < 1e-6);
        }
    }

    #[test]
    fn rotations_round_trip() {
        let v = [0.1, -0.3, 0.05];
        let r = rodrigues(v);
        let back = rot_vec(&r);
        for k in 0..3 {
            assert!((back[k] - v[k]).abs() < 1e-9);
        }
        let noisy = r.map(|row| row.map(|x| x * 1.3 + 0.001));
        let o = orthonormalize(&noisy).unwrap();
        let i = mul(&o, &transpose(&o));
        for a in 0..3 {
            for b in 0..3 {
                assert!((i[a][b] - if a == b { 1.0 } else { 0.0 }).abs() < 1e-9);
            }
        }
    }

    #[test]
    fn eigen_sorted() {
        let m = [[2.0, 1.0, 0.0], [1.0, 2.0, 0.0], [0.0, 0.0, 5.0]];
        let (vals, vecs) = sym_eigen(&m);
        assert!((vals[0] - 1.0).abs() < 1e-9 && (vals[1] - 3.0).abs() < 1e-9 && (vals[2] - 5.0).abs() < 1e-9);
        let v0 = [vecs[0][0], vecs[1][0], vecs[2][0]];
        let mv0 = mv(&m, v0);
        for k in 0..3 {
            assert!((mv0[k] - v0[k]).abs() < 1e-9);
        }
    }
}
