//! Lens profiles stored by the camera in the RAW file. Sony writes the lens's own
//! distortion, vignetting and lateral chromatic aberration curves into every ARW
//! (tags 0x7032, 0x7035, 0x7037), so third-party lenses that no profile database
//! knows are still corrected. Each curve is a list of knots evenly spaced from the
//! centre (radius 0) to the corner (radius 1, half the diagonal).

use std::path::Path;

#[derive(Clone, Debug, PartialEq)]
pub struct LensProfile {
    /// Source radius ÷ output radius (distortion).
    pub dist: Vec<f32>,
    /// Extra radial scale for red and blue (chromatic aberration).
    pub ca_r: Vec<f32>,
    pub ca_b: Vec<f32>,
    /// Brightness gain that undoes vignetting (≥ 1 towards the corners).
    pub vig: Vec<f32>,
}

/// Linear interpolation of evenly spaced knots at radius r (0..1, clamped).
#[inline]
pub fn knot(v: &[f32], r: f32) -> f32 {
    match v.len() {
        0 => 1.0,
        1 => v[0],
        n => {
            let t = (r.max(0.0) * (n - 1) as f32).min((n - 1) as f32);
            let i = (t as usize).min(n - 2);
            let f = t - i as f32;
            v[i] * (1.0 - f) + v[i + 1] * f
        }
    }
}

impl LensProfile {
    /// Reads the profile from a Sony ARW; None for other files or when absent.
    pub fn from_raw(path: &Path) -> Option<Self> {
        let ext = path.extension()?.to_str()?.to_ascii_lowercase();
        if ext != "arw" {
            return None;
        }
        use std::io::Read;
        let mut head = Vec::new();
        std::fs::File::open(path).ok()?.take(4 << 20).read_to_end(&mut head).ok()?;
        Self::from_tiff(&head)
    }

    pub fn from_tiff(b: &[u8]) -> Option<Self> {
        let le = match b.get(..2)? {
            b"II" => true,
            b"MM" => false,
            _ => return None,
        };
        let u16_at = |o: usize| b.get(o..o + 2).map(|s| if le { u16::from_le_bytes([s[0], s[1]]) } else { u16::from_be_bytes([s[0], s[1]]) });
        let u32_at = |o: usize| b.get(o..o + 4).map(|s| if le { u32::from_le_bytes([s[0], s[1], s[2], s[3]]) } else { u32::from_be_bytes([s[0], s[1], s[2], s[3]]) });
        let mut tags: [Option<Vec<i16>>; 3] = [None, None, None];
        let mut todo = vec![u32_at(4)? as usize];
        let mut seen = 0;
        while let Some(ifd) = todo.pop() {
            seen += 1;
            if ifd == 0 || seen > 64 {
                continue;
            }
            let Some(n) = u16_at(ifd) else { continue };
            for e in 0..n as usize {
                let at = ifd + 2 + e * 12;
                let (Some(tag), Some(typ), Some(cnt), Some(val)) = (u16_at(at), u16_at(at + 2), u32_at(at + 4), u32_at(at + 8)) else { break };
                let cnt = cnt as usize;
                match tag {
                    0x14A => {
                        if cnt == 1 {
                            todo.push(val as usize);
                        } else {
                            for i in 0..cnt.min(8) {
                                if let Some(o) = u32_at(val as usize + i * 4) {
                                    todo.push(o as usize);
                                }
                            }
                        }
                    }
                    0x7032 | 0x7035 | 0x7037 if (typ == 8 || typ == 3) && cnt >= 2 && cnt <= 64 => {
                        let off = if cnt * 2 <= 4 { at + 8 } else { val as usize };
                        let v: Option<Vec<i16>> = (0..cnt).map(|i| u16_at(off + i * 2).map(|x| x as i16)).collect();
                        let slot = match tag { 0x7032 => 0, 0x7035 => 1, _ => 2 };
                        if tags[slot].is_none() {
                            tags[slot] = v;
                        }
                    }
                    _ => {}
                }
            }
            if let Some(next) = u32_at(ifd + 2 + n as usize * 12) {
                todo.push(next as usize);
            }
        }
        let body = |v: &Option<Vec<i16>>| -> Vec<i16> {
            match v {
                Some(v) if !v.is_empty() => {
                    let n = (v[0].max(0) as usize).min(v.len() - 1);
                    v[1..=n].to_vec()
                }
                _ => Vec::new(),
            }
        };
        let (vig, ca, dist) = (body(&tags[0]), body(&tags[1]), body(&tags[2]));
        if vig.len() < 2 && ca.len() < 4 && dist.len() < 2 {
            return None;
        }
        let half = ca.len() / 2;
        let p = Self {
            dist: dist.iter().map(|&v| 1.0 + v as f32 / 16384.0).collect(),
            ca_r: ca[..half].iter().map(|&v| 1.0 + v as f32 / 2_097_152.0).collect(),
            ca_b: ca[half..].iter().map(|&v| 1.0 + v as f32 / 2_097_152.0).collect(),
            vig: vig.iter().map(|&v| 1.0 / (0.5 - (v as f32 / 8192.0 - 1.0).exp2()).exp2()).collect(),
        };
        let sane = p.dist.iter().chain(&p.ca_r).chain(&p.ca_b).all(|f| (0.7..1.3).contains(f)) && p.vig.iter().all(|g| (0.9..8.0).contains(g));
        sane.then_some(p)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn knots_interpolate() {
        let v = [1.0, 2.0, 4.0];
        assert_eq!(knot(&v, 0.0), 1.0);
        assert_eq!(knot(&v, 0.25), 1.5);
        assert_eq!(knot(&v, 1.0), 4.0);
        assert_eq!(knot(&v, 2.0), 4.0);
    }

    #[test]
    fn reads_sample_arw() {
        let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../samples/DSC05825.ARW");
        if !p.exists() { return; }
        let prof = LensProfile::from_raw(&p).expect("profile in sample");
        assert!(prof.vig[0] > 0.99 && prof.vig[0] < 1.01);
        assert!(*prof.vig.last().unwrap() > 1.2, "corners brightened: {:?}", prof.vig);
        assert!(*prof.dist.last().unwrap() > 1.0);
    }
}
