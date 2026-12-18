//! Masks: local adjustments limited to part of the photo, as in Lightroom Classic.
//!
//! A mask is one or more parts (brush, gradients, ranges, AI) combined with Add, Subtract or
//! Intersect, plus its own adjustments and an Amount. Positions are fractions (0..1) of the
//! source photo, so masks stay on the subject when you crop or straighten. At render time
//! every mask gets its own lookup tables, so a masked pixel costs a few table lookups.

/// The adjustments a mask can make (deltas on top of the global ones).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct LocalAdj {
    pub temp: f32,
    pub tint: f32,
    pub exposure: f32,
    pub contrast: f32,
    pub highlights: f32,
    pub shadows: f32,
    pub whites: f32,
    pub blacks: f32,
    pub texture: f32,
    pub clarity: f32,
    pub dehaze: f32,
    /// Hue shift in degrees (−180..180).
    pub hue: f32,
    pub saturation: f32,
    /// Colour tint ("Color" swatch): hue in degrees and strength 0..100.
    pub color_hue: f32,
    pub color_sat: f32,
}

/// Text names, in panel order.
pub const LOCAL_NAMES: [&str; 15] =
    ["temp", "tint", "exposure", "contrast", "highlights", "shadows", "whites", "blacks", "texture", "clarity", "dehaze", "hue", "saturation", "color_hue", "color_sat"];

impl LocalAdj {
    pub fn get_mut(&mut self, name: &str) -> Option<&mut f32> {
        Some(match name {
            "temp" => &mut self.temp,
            "tint" => &mut self.tint,
            "exposure" => &mut self.exposure,
            "contrast" => &mut self.contrast,
            "highlights" => &mut self.highlights,
            "shadows" => &mut self.shadows,
            "whites" => &mut self.whites,
            "blacks" => &mut self.blacks,
            "texture" => &mut self.texture,
            "clarity" => &mut self.clarity,
            "dehaze" => &mut self.dehaze,
            "hue" => &mut self.hue,
            "saturation" => &mut self.saturation,
            "color_hue" => &mut self.color_hue,
            "color_sat" => &mut self.color_sat,
            _ => return None,
        })
    }

    /// The adjustments at `amount` percent (Amount slider); the tint hue stays.
    pub fn scaled(&self, amount: f32) -> Self {
        let k = amount / 100.0;
        let mut o = *self;
        for n in LOCAL_NAMES {
            if n != "color_hue" {
                *o.get_mut(n).unwrap() *= k;
            }
        }
        o
    }

    /// Text form `k=v,k=v` (only non-zero values).
    pub fn to_text(&self) -> String {
        let mut me = *self;
        LOCAL_NAMES
            .iter()
            .filter_map(|n| {
                let v = *me.get_mut(n).unwrap();
                (v != 0.0).then(|| format!("{n}={}", round4(v)))
            })
            .collect::<Vec<_>>()
            .join(",")
    }

    pub fn from_text(s: &str) -> Self {
        let mut a = Self::default();
        for kv in s.split(',') {
            if let Some((k, v)) = kv.split_once('=') {
                if let (Some(slot), Ok(v)) = (a.get_mut(k.trim()), v.trim().parse::<f32>()) {
                    *slot = v;
                }
            }
        }
        a
    }
}

fn round4(v: f32) -> f32 {
    (v * 10000.0).round() / 10000.0
}

/// One brush dab: centre (photo fractions), radius (fraction of the long side), flow 0..1,
/// density (the most it paints, 0..1), and whether it erases.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Dab {
    pub x: f32,
    pub y: f32,
    pub r: f32,
    pub flow: f32,
    pub density: f32,
    pub erase: bool,
    /// Auto Mask: paints only where the colour is like the one under the brush's centre.
    pub auto: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum MaskKind {
    /// Full effect at `a`, fading to none at `b`.
    Linear { a: [f32; 2], b: [f32; 2] },
    /// Ellipse: centre, radii (fractions of the long side), rotation (degrees), feather 0..100.
    Radial { c: [f32; 2], r: [f32; 2], angle: f32, feather: f32 },
    /// Painted: dabs, with feather 0..100 for the brush edge.
    Brush { dabs: Vec<Dab>, feather: f32 },
    /// Brightness range of the photo (0..100), with smooth edges.
    Luminance { lo: f32, hi: f32, smooth: f32 },
    /// Colours near up to five picked ones (hue in degrees, saturation 0..1); Refine 0..100.
    Color { samples: Vec<[f32; 2]>, tolerance: f32 },
    /// Found by AI: 0 Subject, 1 People, 2 Sky.
    /// Subject, People or Sky. `exclude`: people taken out of a People mask (their centres).
    Ai { what: u8, exclude: Vec<[f32; 2]> },
    /// Drawn outline (photo fractions), filled, with a soft edge (feather 0..100).
    Lasso { pts: Vec<[f32; 2]>, feather: f32 },
    /// Objects: the thing in a box from `a` to `b` (photo fractions), outlined by SAM; a
    /// click when `a == b`.
    Object { a: [f32; 2], b: [f32; 2] },
    /// Depth Range: distances from the depth map (0 far .. 100 near), with smooth edges.
    Depth { lo: f32, hi: f32, smooth: f32 },
}

impl MaskKind {
    pub fn label(&self) -> &'static str {
        match self {
            MaskKind::Linear { .. } => "Linear Gradient",
            MaskKind::Radial { .. } => "Radial Gradient",
            MaskKind::Brush { .. } => "Brush",
            MaskKind::Luminance { .. } => "Luminance Range",
            MaskKind::Color { .. } => "Color Range",
            MaskKind::Lasso { .. } => "Lasso",
            MaskKind::Object { .. } => "Object",
            MaskKind::Depth { .. } => "Depth Range",
            MaskKind::Ai { what, .. } => crate::AI_KINDS.get(*what as usize).copied().unwrap_or("AI"),
        }
    }

    fn to_text(&self) -> String {
        let f = |v: f32| round4(v).to_string();
        match self {
            MaskKind::Linear { a, b } => format!("linear:ax={},ay={},bx={},by={}", f(a[0]), f(a[1]), f(b[0]), f(b[1])),
            MaskKind::Radial { c, r, angle, feather } => format!("radial:cx={},cy={},rx={},ry={},angle={},feather={}", f(c[0]), f(c[1]), f(r[0]), f(r[1]), f(*angle), f(*feather)),
            MaskKind::Brush { feather, .. } => format!("brush:feather={}", f(*feather)),
            MaskKind::Luminance { lo, hi, smooth } => format!("luminance:lo={},hi={},smooth={}", f(*lo), f(*hi), f(*smooth)),
            MaskKind::Color { samples, tolerance } => {
                let mut s = format!("color:tol={}", f(*tolerance));
                for (i, [h, sat]) in samples.iter().enumerate() {
                    let k = if i == 0 { String::new() } else { i.to_string() };
                    s += &format!(",hue{k}={},sat{k}={}", f(*h), f(*sat));
                }
                s
            }
            MaskKind::Lasso { feather, .. } => format!("lasso:feather={}", f(*feather)),
            MaskKind::Object { a, b } => format!("object:ax={},ay={},bx={},by={}", f(a[0]), f(a[1]), f(b[0]), f(b[1])),
            MaskKind::Depth { lo, hi, smooth } => format!("depth:lo={},hi={},smooth={}", f(*lo), f(*hi), f(*smooth)),
            MaskKind::Ai { what, exclude } => {
                let mut s = format!("ai:what={what}");
                for (i, p) in exclude.iter().enumerate() {
                    s += &format!(",ex{i}x={},ex{i}y={}", f(p[0]), f(p[1]));
                }
                s
            }
        }
    }

    /// `kind:k=v,..` → the kind and the remaining values (op, invert, …).
    fn from_text(seg: &str) -> Option<(Self, std::collections::HashMap<String, f32>)> {
        let (kind, kv) = seg.split_once(':')?;
        let mut vals = std::collections::HashMap::new();
        for p in kv.split(',') {
            if let Some((k, v)) = p.split_once('=') {
                if let Ok(v) = v.trim().parse::<f32>() {
                    vals.insert(k.trim().to_string(), v);
                }
            }
        }
        let g = |k: &str, d: f32| *vals.get(k).unwrap_or(&d);
        let kind = match kind {
            "linear" => MaskKind::Linear { a: [g("ax", 0.5), g("ay", 0.2)], b: [g("bx", 0.5), g("by", 0.5)] },
            "radial" => MaskKind::Radial { c: [g("cx", 0.5), g("cy", 0.5)], r: [g("rx", 0.2), g("ry", 0.2)], angle: g("angle", 0.0), feather: g("feather", 50.0) },
            "brush" => MaskKind::Brush { dabs: Vec::new(), feather: g("feather", 50.0) },
            "lasso" => MaskKind::Lasso { pts: Vec::new(), feather: g("feather", 20.0) },
            "object" => MaskKind::Object { a: [g("ax", 0.4), g("ay", 0.4)], b: [g("bx", 0.6), g("by", 0.6)] },
            "depth" => MaskKind::Depth { lo: g("lo", 60.0), hi: g("hi", 100.0), smooth: g("smooth", 20.0) },
            "luminance" => MaskKind::Luminance { lo: g("lo", 50.0), hi: g("hi", 100.0), smooth: g("smooth", 20.0) },
            "color" => {
                let mut samples = Vec::new();
                for i in 0..5 {
                    let k = if i == 0 { String::new() } else { i.to_string() };
                    if let (Some(h), Some(s)) = (vals.get(&format!("hue{k}")), vals.get(&format!("sat{k}"))) {
                        samples.push([*h, *s]);
                    }
                }
                MaskKind::Color { samples, tolerance: g("tol", 30.0) }
            }
            "ai" => MaskKind::Ai {
                what: g("what", 0.0) as u8,
                exclude: (0..64).map_while(|i| Some([*vals.get(&format!("ex{i}x"))?, *vals.get(&format!("ex{i}y"))?])).collect(),
            },
            _ => return None,
        };
        Some((kind, vals))
    }
}

/// How a part combines with the parts before it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Op {
    #[default]
    Add,
    Subtract,
    Intersect,
}

/// One tool selection inside a mask.
#[derive(Debug, Clone, PartialEq)]
pub struct Part {
    pub kind: MaskKind,
    pub invert: bool,
    pub op: Op,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Mask {
    pub name: String,
    pub parts: Vec<Part>,
    /// Invert the whole mask.
    pub invert: bool,
    /// Hidden masks keep their settings but don't apply.
    pub hidden: bool,
    /// Amount, percent (scales every adjustment; 0..200).
    pub amount: f32,
    pub adj: LocalAdj,
}

impl Mask {
    pub fn new(kind: MaskKind) -> Self {
        let name = kind.label().to_string();
        Self { name, parts: vec![Part { kind, invert: false, op: Op::Add }], invert: false, hidden: false, amount: 100.0, adj: LocalAdj::default() }
    }

    /// Names can't hold the text format's separators.
    pub fn clean_name(s: &str) -> String {
        s.chars().filter(|c| !"|;,:=\n\r\t".contains(*c)).collect::<String>().trim().chars().take(40).collect()
    }

    /// Text form (no ';' inside):
    /// `mask:name=..,invert=0,hidden=0,amount=100|adj:k=v,..|part:linear:..,op=0,invert=0|dabs:..|part:..`
    pub fn to_text(&self) -> String {
        let mut s = format!("mask:name={},invert={},hidden={},amount={}|adj:{}", Self::clean_name(&self.name), u8::from(self.invert), u8::from(self.hidden), round4(self.amount), self.adj.to_text());
        for p in &self.parts {
            let op = match p.op {
                Op::Add => 0,
                Op::Subtract => 1,
                Op::Intersect => 2,
            };
            s += &format!("|part:{},op={op},invert={}", p.kind.to_text(), u8::from(p.invert));
            if let MaskKind::Brush { dabs, .. } = &p.kind {
                s += &format!("|dabs:{}", dabs_to_text(dabs));
            }
            if let MaskKind::Lasso { pts, .. } = &p.kind {
                let d: Vec<String> = pts.iter().map(|q| format!("{} {}", round4(q[0]), round4(q[1]))).collect();
                s += &format!("|pts:{}", d.join("/"));
            }
        }
        s
    }

    pub fn from_text(s: &str) -> Option<Self> {
        let mut segs = s.split('|');
        let first = segs.next()?;
        let mut m;
        if let Some(head) = first.strip_prefix("mask:") {
            m = Mask { name: String::new(), parts: Vec::new(), invert: false, hidden: false, amount: 100.0, adj: LocalAdj::default() };
            for kv in head.split(',') {
                match kv.split_once('=') {
                    Some(("name", v)) => m.name = v.to_string(),
                    Some(("invert", v)) => m.invert = v == "1",
                    Some(("hidden", v)) => m.hidden = v == "1",
                    Some(("amount", v)) => m.amount = v.parse().unwrap_or(100.0),
                    _ => {}
                }
            }
        } else {
            // Older single-part form: `kind:..,invert=,hidden=|adj:..|dabs:..`.
            let (kind, vals) = MaskKind::from_text(first)?;
            m = Mask::new(kind);
            m.parts[0].invert = vals.get("invert").is_some_and(|v| *v != 0.0);
            m.hidden = vals.get("hidden").is_some_and(|v| *v != 0.0);
        }
        for seg in segs {
            if let Some(a) = seg.strip_prefix("adj:") {
                m.adj = LocalAdj::from_text(a);
            } else if let Some(p) = seg.strip_prefix("part:") {
                if let Some((kind, vals)) = MaskKind::from_text(p) {
                    let op = match vals.get("op").copied().unwrap_or(0.0) as i32 {
                        1 => Op::Subtract,
                        2 => Op::Intersect,
                        _ => Op::Add,
                    };
                    m.parts.push(Part { kind, invert: vals.get("invert").is_some_and(|v| *v != 0.0), op });
                }
            } else if let Some(d) = seg.strip_prefix("pts:") {
                if let Some(Part { kind: MaskKind::Lasso { pts, .. }, .. }) = m.parts.last_mut() {
                    for one in d.split('/') {
                        let v: Vec<f32> = one.split(' ').filter_map(|x| x.parse().ok()).collect();
                        if v.len() >= 2 {
                            pts.push([v[0], v[1]]);
                        }
                    }
                }
            } else if let Some(d) = seg.strip_prefix("dabs:") {
                if let Some(Part { kind: MaskKind::Brush { dabs, .. }, .. }) = m.parts.last_mut() {
                    dabs.extend(dabs_from_text(d));
                }
            }
        }
        if m.name.is_empty() {
            m.name = m.parts.first().map_or("Mask", |p| p.kind.label()).to_string();
        }
        (!m.parts.is_empty()).then_some(m)
    }
}

/// Dabs as text: `x y r flow erase density auto/…` (no ';', ',' or '|').
pub(crate) fn dabs_to_text(dabs: &[Dab]) -> String {
    let d: Vec<String> = dabs.iter().map(|d| format!("{} {} {} {} {} {} {}", round4(d.x), round4(d.y), round4(d.r), round4(d.flow), u8::from(d.erase), round4(d.density), u8::from(d.auto))).collect();
    d.join("/")
}

pub(crate) fn dabs_from_text(t: &str) -> Vec<Dab> {
    t.split('/')
        .filter_map(|one| {
            let v: Vec<f32> = one.split(' ').filter_map(|x| x.parse().ok()).collect();
            (v.len() >= 5).then(|| Dab { x: v[0], y: v[1], r: v[2], flow: v[3], erase: v[4] != 0.0, density: v.get(5).copied().unwrap_or(1.0), auto: v.get(6).is_some_and(|a| *a != 0.0) })
        })
        .collect()
}

/// A mask ready for rendering: the shape part of its weight.
pub(crate) enum Shape<'a> {
    Linear { a: [f32; 2], dir: [f32; 2], len2: f32 },
    Radial { c: [f32; 2], cos: f32, sin: f32, inv_r: [f32; 2], inner: f32 },
    Brush(crate::Grid),
    Luminance { lo: f32, hi: f32, s: f32 },
    Color { samples: Vec<[f32; 2]>, tol: f32 },
    /// AI mask (None while not ready: no effect).
    Ai(Option<&'a crate::Grid>),
    /// People mask without some people; an Objects mask.
    AiCut(Option<std::sync::Arc<crate::Grid>>),
    /// Depth Range (0..1 of the depth map; None while it isn't ready).
    Depth { g: Option<&'a crate::Grid>, lo: f32, hi: f32, s: f32 },
}

/// Photo fractions → square units (fractions of the long side), so circles stay round.
#[inline]
fn sq(fx: f32, fy: f32, aw: f32, ah: f32) -> [f32; 2] {
    [fx * aw, fy * ah]
}

impl<'a> Shape<'a> {
    /// `aw`, `ah`: width and height as fractions of the long side.
    pub(crate) fn new(kind: &MaskKind, img: &'a crate::Linear, aw: f32, ah: f32) -> Self {
        match kind {
            MaskKind::Linear { a, b } => {
                let (a, b) = (sq(a[0], a[1], aw, ah), sq(b[0], b[1], aw, ah));
                let dir = [b[0] - a[0], b[1] - a[1]];
                Shape::Linear { a, dir, len2: (dir[0] * dir[0] + dir[1] * dir[1]).max(1e-8) }
            }
            MaskKind::Radial { c, r, angle, feather } => {
                let t = angle.to_radians();
                Shape::Radial {
                    c: sq(c[0], c[1], aw, ah),
                    cos: t.cos(),
                    sin: t.sin(),
                    inv_r: [1.0 / r[0].max(1e-4), 1.0 / r[1].max(1e-4)],
                    inner: (1.0 - feather / 100.0).clamp(0.0, 0.999),
                }
            }
            MaskKind::Brush { dabs, feather } => Shape::Brush(rasterize(dabs, *feather, aw, ah, img)),
            MaskKind::Lasso { pts, feather } => Shape::Brush(fill_outline(pts, *feather, aw, ah)),
            MaskKind::Luminance { lo, hi, smooth } => Shape::Luminance { lo: lo / 100.0, hi: hi / 100.0, s: (smooth / 100.0 * 0.3).max(0.005) },
            MaskKind::Color { samples, tolerance } => Shape::Color { samples: samples.clone(), tol: (tolerance / 100.0 * 60.0).max(2.0) },
            MaskKind::Object { a, b } => Shape::AiCut(img.object_mask(*a, *b)),
            MaskKind::Depth { lo, hi, smooth } => Shape::Depth { g: img.depth_map(), lo: lo / 100.0, hi: hi / 100.0, s: (smooth / 100.0 * 0.3).max(0.005) },
            MaskKind::Ai { what: w @ (1 | 3), exclude } if !exclude.is_empty() => Shape::AiCut(img.found_without(*w, exclude)),
            MaskKind::Ai { what, .. } => Shape::Ai(img.ai_mask(*what)),
        }
    }

    /// Weight 0..1 at photo position (fx, fy) for a pixel whose global result is `c`
    /// (display RGB) with HSV (h, s, v).
    #[inline]
    pub(crate) fn weight(&self, fx: f32, fy: f32, aw: f32, ah: f32, c: [f32; 3]) -> f32 {
        match self {
            Shape::Linear { a, dir, len2 } => {
                let p = sq(fx, fy, aw, ah);
                let t = ((p[0] - a[0]) * dir[0] + (p[1] - a[1]) * dir[1]) / len2;
                let t = t.clamp(0.0, 1.0);
                1.0 - t * t * (3.0 - 2.0 * t)
            }
            Shape::Radial { c: ctr, cos, sin, inv_r, inner } => {
                let p = sq(fx, fy, aw, ah);
                let (dx, dy) = (p[0] - ctr[0], p[1] - ctr[1]);
                let (u, v) = ((dx * cos + dy * sin) * inv_r[0], (-dx * sin + dy * cos) * inv_r[1]);
                let d = (u * u + v * v).sqrt();
                let t = ((d - inner) / (1.0 - inner)).clamp(0.0, 1.0);
                1.0 - t * t * (3.0 - 2.0 * t)
            }
            Shape::Brush(g) => g.at(fx, fy),
            Shape::Ai(g) => g.map_or(0.0, |g| g.at(fx, fy)),
            Shape::AiCut(g) => g.as_ref().map_or(0.0, |g| g.at(fx, fy)),
            Shape::Depth { g, lo, hi, s } => {
                let Some(g) = g else { return 0.0 };
                let d = g.at(fx, fy);
                let a = ((d - (lo - s)) / (2.0 * s)).clamp(0.0, 1.0);
                let b = (((hi + s) - d) / (2.0 * s)).clamp(0.0, 1.0);
                let t = a.min(b);
                t * t * (3.0 - 2.0 * t)
            }
            Shape::Luminance { lo, hi, s } => {
                let y = 0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2];
                let a = ((y - (lo - s)) / (2.0 * s)).clamp(0.0, 1.0);
                let b = (((hi + s) - y) / (2.0 * s)).clamp(0.0, 1.0);
                a.min(b)
            }
            Shape::Color { samples, tol } => {
                let (h, s, _) = crate::rgb_to_hsv(c);
                let mut best = 0f32;
                for [hue, sat] in samples {
                    let mut dh = (h - hue).abs();
                    if dh > 180.0 {
                        dh = 360.0 - dh;
                    }
                    // Very different saturation counts as distance too.
                    let ds = (s - sat).abs() * 90.0;
                    let d = (dh * dh + ds * ds).sqrt();
                    best = best.max((1.0 - (d - tol * 0.5) / (tol * 0.5 + 1.0)).clamp(0.0, 1.0));
                }
                // Greys have no hue: the weight fades with saturation.
                best * (s * 4.0).min(1.0)
            }
        }
    }
}

/// Paints brush dabs into a grid (long side 1024 cells).
/// Fills a closed outline (even-odd, so a loop drawn inside cuts a hole) on a grid, then
/// softens its edge by `feather` (0..100 = up to ~4% of the long side).
fn fill_outline(pts: &[[f32; 2]], feather: f32, aw: f32, ah: f32) -> crate::Grid {
    const N: f32 = 768.0;
    let (w, h) = (((aw * N).round() as usize).max(1), ((ah * N).round() as usize).max(1));
    let mut data = vec![0f32; w * h];
    if pts.len() >= 3 {
        let p: Vec<[f32; 2]> = pts.iter().map(|q| [q[0] * w as f32, q[1] * h as f32]).collect();
        let mut xs: Vec<f32> = Vec::new();
        for y in 0..h {
            let yc = y as f32 + 0.5;
            xs.clear();
            for i in 0..p.len() {
                let (a, b) = (p[i], p[(i + 1) % p.len()]);
                if (a[1] <= yc) != (b[1] <= yc) {
                    xs.push(a[0] + (yc - a[1]) / (b[1] - a[1]) * (b[0] - a[0]));
                }
            }
            xs.sort_by(f32::total_cmp);
            for pair in xs.chunks_exact(2) {
                let (x0, x1) = ((pair[0] - 0.5).ceil().max(0.0) as usize, ((pair[1] - 0.5).floor() + 1.0).clamp(0.0, w as f32) as usize);
                for v in &mut data[y * w + x0.min(w)..y * w + x1.max(x0.min(w))] {
                    *v = 1.0;
                }
            }
        }
        let r = (feather / 100.0 * 0.04 * N * 0.5).round() as usize;
        if r > 0 {
            crate::blur(&mut data, w, h, r);
        }
    }
    crate::Grid { w, h, data }
}

/// The photo's colour on the brush grid (square-rooted, so differences in the shadows count
/// about as much as in the highlights), for Auto Mask.
fn colour_guide(img: &crate::Linear, w: usize, h: usize) -> Vec<[f32; 3]> {
    use rayon::prelude::*;
    let (iw, ih) = (img.width as usize, img.height as usize);
    (0..w * h)
        .into_par_iter()
        .map(|i| {
            let (x, y) = (i % w, i / w);
            let sx = ((x as f32 + 0.5) / w as f32 * iw as f32) as usize;
            let sy = ((y as f32 + 0.5) / h as f32 * ih as f32) as usize;
            let j = (sy.min(ih - 1) * iw + sx.min(iw - 1)) * 3;
            [0, 1, 2].map(|k| img.data.get(j + k).copied().unwrap_or(0.0).max(0.0).sqrt())
        })
        .collect()
}

pub(crate) fn rasterize(dabs: &[Dab], feather: f32, aw: f32, ah: f32, img: &crate::Linear) -> crate::Grid {
    const N: f32 = 1024.0;
    let (w, h) = (((aw * N).round() as usize).max(1), ((ah * N).round() as usize).max(1));
    let mut data = vec![0f32; w * h];
    let inner = (1.0 - feather / 100.0).clamp(0.0, 0.999);
    let guide = dabs.iter().any(|d| d.auto).then(|| colour_guide(img, w, h));
    for d in dabs {
        // Auto Mask: the colour under the centre; pixels unlike it are left alone.
        let reference = guide.as_ref().filter(|_| d.auto).map(|g| {
            let (x, y) = (((d.x * w as f32) as usize).min(w - 1), ((d.y * h as f32) as usize).min(h - 1));
            g[y * w + x]
        });
        let (cx, cy, r) = (d.x * w as f32, d.y * h as f32, (d.r * N).max(0.5));
        let (x0, x1) = (((cx - r).floor().max(0.0)) as usize, ((cx + r).ceil() as usize).min(w));
        let (y0, y1) = (((cy - r).floor().max(0.0)) as usize, ((cy + r).ceil() as usize).min(h));
        for y in y0..y1 {
            for x in x0..x1 {
                let dist = (((x as f32 + 0.5 - cx).powi(2) + (y as f32 + 0.5 - cy).powi(2)).sqrt()) / r;
                if dist >= 1.0 {
                    continue;
                }
                let t = ((dist - inner) / (1.0 - inner)).clamp(0.0, 1.0);
                let mut a = d.flow * (1.0 - t * t * (3.0 - 2.0 * t));
                if let (Some(r), Some(g)) = (reference, &guide) {
                    let c = g[y * w + x];
                    let diff = ((c[0] - r[0]).powi(2) + (c[1] - r[1]).powi(2) + (c[2] - r[2]).powi(2)).sqrt();
                    let s = ((diff - 0.04) / 0.08).clamp(0.0, 1.0);
                    a *= 1.0 - s * s * (3.0 - 2.0 * s);
                }
                let v = &mut data[y * w + x];
                if d.erase {
                    *v *= 1.0 - a;
                } else if *v < d.density {
                    // Density: the most this stroke can paint.
                    *v += (d.density - *v) * a;
                }
            }
        }
    }
    crate::Grid { w, h, data }
}
