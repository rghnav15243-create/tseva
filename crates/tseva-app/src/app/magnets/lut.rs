//! 3D colour lookup tables (.cube) applied to the photos of a project, trilinear.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, LazyLock, Mutex};

pub struct Lut {
    n: usize,
    /// n³ entries, red varying fastest (the .cube order), 0..1.
    data: Vec<[f32; 3]>,
}

impl std::fmt::Debug for Lut {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Lut({}³)", self.n)
    }
}

impl Lut {
    pub fn parse(text: &str) -> Result<Lut, String> {
        let mut n = 0usize;
        let (mut dmin, mut dmax) = ([0f32; 3], [1f32; 3]);
        let mut data: Vec<[f32; 3]> = Vec::new();
        for line in text.lines() {
            let l = line.trim();
            if l.is_empty() || l.starts_with('#') {
                continue;
            }
            let mut it = l.split_whitespace();
            let first = it.next().unwrap_or("");
            match first {
                "LUT_3D_SIZE" => n = it.next().and_then(|v| v.parse().ok()).ok_or("bad LUT_3D_SIZE")?,
                "LUT_1D_SIZE" => return Err("1D LUTs are not supported, use a 3D .cube".into()),
                "DOMAIN_MIN" | "DOMAIN_MAX" => {
                    let v: Vec<f32> = it.filter_map(|v| v.parse().ok()).collect();
                    if v.len() == 3 {
                        if first == "DOMAIN_MIN" { dmin = [v[0], v[1], v[2]] } else { dmax = [v[0], v[1], v[2]] }
                    }
                }
                _ => {
                    let v: Vec<f32> = l.split_whitespace().filter_map(|v| v.parse().ok()).collect();
                    if v.len() == 3 {
                        data.push([v[0], v[1], v[2]]);
                    }
                }
            }
        }
        if !(2..=129).contains(&n) || data.len() != n * n * n {
            return Err(format!("The .cube file is not a valid 3D LUT (size {n}, {} entries)", data.len()));
        }
        for d in &mut data {
            for k in 0..3 {
                d[k] = ((d[k] - dmin[k]) / (dmax[k] - dmin[k]).max(1e-6)).clamp(0.0, 1.0);
            }
        }
        Ok(Lut { n, data })
    }

    pub fn load(path: &Path) -> Result<Lut, String> {
        Lut::parse(&std::fs::read_to_string(path).map_err(|e| e.to_string())?)
    }

    /// Trilinear lookup of an 8 bit colour.
    #[inline]
    pub fn apply(&self, p: [u8; 3]) -> [u8; 3] {
        let m = (self.n - 1) as f32;
        let f = p.map(|v| v as f32 / 255.0 * m);
        let i = f.map(|v| (v as usize).min(self.n - 2));
        let t = [f[0] - i[0] as f32, f[1] - i[1] as f32, f[2] - i[2] as f32];
        let mut c = [0f32; 3];
        for corner in 0..8 {
            let (dr, dg, db) = (corner & 1, corner >> 1 & 1, corner >> 2 & 1);
            let w = (if dr == 1 { t[0] } else { 1.0 - t[0] }) * (if dg == 1 { t[1] } else { 1.0 - t[1] }) * (if db == 1 { t[2] } else { 1.0 - t[2] });
            if w == 0.0 {
                continue;
            }
            let e = self.data[(i[2] + db) * self.n * self.n + (i[1] + dg) * self.n + i[0] + dr];
            for k in 0..3 {
                c[k] += w * e[k];
            }
        }
        c.map(|v| (v * 255.0 + 0.5).clamp(0.0, 255.0) as u8)
    }
}

static CACHE: LazyLock<Mutex<HashMap<String, Option<Arc<Lut>>>>> = LazyLock::new(Default::default);

/// The LUT of a project (cached by path); `None` when there is none or it cannot be read.
pub fn cached(path: &str) -> Option<Arc<Lut>> {
    if path.is_empty() {
        return None;
    }
    let mut c = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    c.entry(path.to_string()).or_insert_with(|| Lut::load(Path::new(path)).ok().map(Arc::new)).clone()
}

/// Forgets a cached LUT (after the file was replaced).
pub fn forget(path: &str) {
    CACHE.lock().unwrap_or_else(|e| e.into_inner()).remove(path);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn identity(n: usize) -> String {
        let mut s = format!("TITLE \"id\"\nLUT_3D_SIZE {n}\n");
        for b in 0..n {
            for g in 0..n {
                for r in 0..n {
                    let q = |v: usize| v as f32 / (n - 1) as f32;
                    s += &format!("{} {} {}\n", q(r), q(g), q(b));
                }
            }
        }
        s
    }

    #[test]
    fn identity_and_invert() {
        let l = Lut::parse(&identity(5)).unwrap();
        for c in [[0, 0, 0], [255, 255, 255], [10, 200, 90], [128, 64, 250]] {
            let o = l.apply(c);
            assert!((0..3).all(|k| (o[k] as i32 - c[k] as i32).abs() <= 1), "{c:?} -> {o:?}");
        }
        // Swap red and blue: the first entries step red, so write blue-first data.
        let mut s = "LUT_3D_SIZE 2\n".to_string();
        for b in 0..2 {
            for g in 0..2 {
                for r in 0..2 {
                    s += &format!("{} {} {}\n", b, g, r);
                }
            }
        }
        let l = Lut::parse(&s).unwrap();
        assert_eq!(l.apply([255, 0, 0]), [0, 0, 255]);
        assert!(Lut::parse("LUT_3D_SIZE 2\n0 0 0\n").is_err());
    }
}
