//! Spot removal and red eye, as in Lightroom Classic's Remove tool: circles that cover a
//! spot with pixels from somewhere else in the photo.
//!
//! - Remove: TSEVA picks where the cover comes from (the patch whose surroundings match
//!   best) and blends it in like Heal.
//! - Heal: the source patch, recoloured to match the brightness and colour around the spot.
//! - Clone: the source patch as is.
//! - Red Eye: takes the red out of pupils.
//!
//! Positions are fractions of the photo as shot (like masks), so spots stay put when you crop.

use crate::Linear;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpotKind {
    Remove,
    Heal,
    Clone,
    RedEye,
}

impl SpotKind {
    pub const ALL: [SpotKind; 4] = [SpotKind::Remove, SpotKind::Heal, SpotKind::Clone, SpotKind::RedEye];
    pub fn name(self) -> &'static str {
        match self {
            SpotKind::Remove => "Remove",
            SpotKind::Heal => "Heal",
            SpotKind::Clone => "Clone",
            SpotKind::RedEye => "Red Eye",
        }
    }
    fn code(self) -> u8 {
        self as u8
    }
    fn from_code(c: u8) -> Self {
        Self::ALL.get(c as usize).copied().unwrap_or(SpotKind::Heal)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Spot {
    pub kind: SpotKind,
    /// The spot, and where its cover comes from (fractions of the photo).
    pub dst: [f32; 2],
    pub src: [f32; 2],
    /// Radius as a fraction of the photo's long side.
    pub r: f32,
    /// 0..1: soft edge width; 0..1 strength.
    pub feather: f32,
    pub opacity: f32,
}

impl Spot {
    pub(crate) fn to_text(&self) -> String {
        format!(
            "{},{},{},{},{},{},{},{}",
            self.kind.code(),
            self.dst[0],
            self.dst[1],
            self.src[0],
            self.src[1],
            self.r,
            self.feather,
            self.opacity
        )
    }
    pub(crate) fn from_text(s: &str) -> Option<Self> {
        let v: Vec<f32> = s.split(',').map(|x| x.trim().parse().ok()).collect::<Option<_>>()?;
        let [k, dx, dy, sx, sy, r, f, o] = v[..] else { return None };
        Some(Self { kind: SpotKind::from_code(k as u8), dst: [dx, dy], src: [sx, sy], r, feather: f, opacity: o })
    }
}

fn mean_ring(img: &Linear, c: [f32; 2], r: f32, inner: f32, outer: f32) -> Option<[f32; 3]> {
    let long = img.width.max(img.height) as f32;
    let (mut acc, mut n) = ([0f32; 3], 0.0);
    for i in 0..32 {
        let a = i as f32 / 32.0 * std::f32::consts::TAU;
        let rr = r * if i % 2 == 0 { inner } else { outer };
        let (x, y) = (c[0] + a.cos() * rr * long / img.width as f32, c[1] + a.sin() * rr * long / img.height as f32);
        if (0.0..1.0).contains(&x) && (0.0..1.0).contains(&y) {
            let p = img.sample_at(x, y, 1);
            for k in 0..3 {
                acc[k] += p[k];
            }
            n += 1.0;
        }
    }
    (n > 8.0).then(|| acc.map(|v| v / n))
}

/// Samples of brightness on a ring, for comparing surroundings.
fn ring(img: &Linear, c: [f32; 2], r: f32, scale: f32) -> Option<Vec<f32>> {
    let long = img.width.max(img.height) as f32;
    (0..24)
        .map(|i| {
            let a = i as f32 / 24.0 * std::f32::consts::TAU;
            let (x, y) = (c[0] + a.cos() * r * scale * long / img.width as f32, c[1] + a.sin() * r * scale * long / img.height as f32);
            ((0.0..1.0).contains(&x) && (0.0..1.0).contains(&y)).then(|| {
                let p = img.sample_at(x, y, 1);
                (0.2126 * p[0] + 0.7152 * p[1] + 0.0722 * p[2] + 1e-4).ln()
            })
        })
        .collect()
}

/// Where Remove takes the cover from: the nearby patch whose surroundings look most like
/// the spot's, and whose inside looks like those surroundings (so it brings no new spot).
pub fn find_source(img: &Linear, dst: [f32; 2], r: f32) -> [f32; 2] {
    let long = img.width.max(img.height) as f32;
    let around = ring(img, dst, r, 1.25);
    let fallback = [dst[0] + 2.5 * r * long / img.width as f32, dst[1]];
    let Some(around) = around else { return fallback };
    let mean_around = around.iter().sum::<f32>() / around.len() as f32;
    let mut best = (f32::MAX, fallback);
    for dist in [2.3f32, 3.2, 4.5] {
        for i in 0..16 {
            let a = i as f32 / 16.0 * std::f32::consts::TAU + dist;
            let c = [dst[0] + a.cos() * dist * r * long / img.width as f32, dst[1] + a.sin() * dist * r * long / img.height as f32];
            let (Some(edge), Some(inside)) = (ring(img, c, r, 1.25), ring(img, c, r, 0.55)) else { continue };
            let m = edge.iter().sum::<f32>() / edge.len() as f32;
            // Compare the shape of the surroundings (brightness differences are healed away).
            let shape: f32 = edge.iter().zip(&around).map(|(a, b)| ((a - m) - (b - mean_around)).powi(2)).sum::<f32>() / 24.0;
            let level = (m - mean_around).powi(2) * 0.3;
            let busy: f32 = inside.iter().map(|v| (v - m).powi(2)).sum::<f32>() / 24.0;
            let score = shape + level + busy * 1.5 + dist * 0.002;
            if score < best.0 {
                best = (score, c);
            }
        }
    }
    best.1
}

/// Spots ready to render: pixel positions and the colour match for healing.
pub(crate) struct PreparedSpots {
    list: Vec<Prep>,
}

struct Prep {
    kind: SpotKind,
    /// Centre and radius in source pixels; offset to the cover's pixels.
    cx: f32,
    cy: f32,
    rp: f32,
    off: [f32; 2],
    gain: [f32; 3],
    feather: f32,
    opacity: f32,
}

impl PreparedSpots {
    pub(crate) fn new(img: &Linear, spots: &[Spot]) -> Option<Self> {
        if spots.is_empty() {
            return None;
        }
        let (w, h) = (img.width as f32, img.height as f32);
        let long = w.max(h);
        let list = spots
            .iter()
            .map(|s| {
                let gain = match s.kind {
                    SpotKind::Heal | SpotKind::Remove => match (mean_ring(img, s.dst, s.r, 1.08, 1.3), mean_ring(img, s.src, s.r, 1.08, 1.3)) {
                        (Some(a), Some(b)) => [0, 1, 2].map(|k| ((a[k] + 1e-4) / (b[k] + 1e-4)).clamp(0.33, 3.0)),
                        _ => [1.0; 3],
                    },
                    _ => [1.0; 3],
                };
                Prep {
                    kind: s.kind,
                    cx: s.dst[0] * w,
                    cy: s.dst[1] * h,
                    rp: (s.r * long).max(1.0),
                    off: [(s.src[0] - s.dst[0]) * w, (s.src[1] - s.dst[1]) * h],
                    gain,
                    feather: s.feather.clamp(0.0, 1.0),
                    opacity: s.opacity.clamp(0.0, 1.0),
                }
            })
            .collect();
        Some(Self { list })
    }

    /// The pixel at source position (x, y) after the spots, and whether a spot touched it.
    #[inline]
    pub(crate) fn apply(&self, img: &Linear, x: f32, y: f32, mut px: [f32; 3]) -> ([f32; 3], bool) {
        let mut touched = false;
        for s in &self.list {
            let (dx, dy) = (x - s.cx, y - s.cy);
            if dx.abs() >= s.rp || dy.abs() >= s.rp {
                continue;
            }
            let t = (dx * dx + dy * dy).sqrt() / s.rp;
            if t >= 1.0 {
                continue;
            }
            // Full strength inside, fading over the feathered edge.
            let edge = if s.feather > 0.0 { ((1.0 - t) / s.feather).min(1.0) } else { 1.0 };
            let wgt = s.opacity * edge * edge * (3.0 - 2.0 * edge);
            if wgt <= 0.0 {
                continue;
            }
            let new = match s.kind {
                SpotKind::RedEye => {
                    let gb = (px[1] + px[2]) * 0.5;
                    if px[0] > gb * 1.4 && px[0] > 0.01 {
                        // Red pupil: red down to the other channels, and darker.
                        [gb * 0.85, px[1] * 0.85, px[2] * 0.85]
                    } else {
                        px
                    }
                }
                _ => {
                    let (sx, sy) = ((x + s.off[0]).round(), (y + s.off[1]).round());
                    let (iw, ih) = (img.width as f32, img.height as f32);
                    let (sx, sy) = (sx.clamp(0.0, iw - 1.0) as usize, sy.clamp(0.0, ih - 1.0) as usize);
                    let i = (sy * img.width as usize + sx) * 3;
                    let c = [img.data[i], img.data[i + 1], img.data[i + 2]];
                    if s.kind == SpotKind::Clone {
                        c
                    } else {
                        [c[0] * s.gain[0], c[1] * s.gain[1], c[2] * s.gain[2]]
                    }
                }
            };
            touched = true;
            for k in 0..3 {
                px[k] += (new[k] - px[k]) * wgt;
            }
        }
        (px, touched)
    }
}
