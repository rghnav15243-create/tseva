//! 3D colour lookup tables (`.cube`): applied as the last colour step of an edit
//! (`Params::lut`, by file name in the LUT folder), and made from an edit, so a photo's look
//! can be used in video editors (DaVinci Resolve, Premiere, Final Cut, CapCut and others).

use crate::{CameraLook, Linear, Params, Prepared};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, RwLock};

/// A 3D LUT: `n`³ output colours, red varying fastest (the `.cube` order), for inputs
/// spread evenly over 0..1 (display values, sRGB / Rec.709 encoding).
#[derive(Clone, PartialEq)]
pub struct Cube {
    pub n: usize,
    pub data: Vec<[f32; 3]>,
}

impl std::fmt::Debug for Cube {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Cube({}³)", self.n)
    }
}

impl Cube {
    /// Reads `.cube` text (Adobe / Resolve format). 1D tables are refused; a DOMAIN other
    /// than 0..1 is folded into the table.
    pub fn parse(text: &str) -> Result<Cube, String> {
        let mut n = 0usize;
        let (mut dmin, mut dmax) = ([0f32; 3], [1f32; 3]);
        let mut data: Vec<[f32; 3]> = Vec::new();
        for line in text.lines() {
            let l = line.trim().trim_start_matches('\u{feff}');
            if l.is_empty() || l.starts_with('#') {
                continue;
            }
            let mut it = l.split_whitespace();
            let first = it.next().unwrap_or("");
            match first {
                "LUT_3D_SIZE" => n = it.next().and_then(|v| v.parse().ok()).ok_or("the LUT size is unreadable")?,
                "LUT_1D_SIZE" => return Err("this is a 1D LUT; TSEVA reads 3D LUTs".into()),
                "DOMAIN_MIN" | "DOMAIN_MAX" | "LUT_3D_INPUT_RANGE" => {
                    let v: Vec<f32> = it.filter_map(|v| v.parse().ok()).collect();
                    match (first, v.len()) {
                        ("DOMAIN_MIN", 3) => dmin = [v[0], v[1], v[2]],
                        ("DOMAIN_MAX", 3) => dmax = [v[0], v[1], v[2]],
                        ("LUT_3D_INPUT_RANGE", 2) => (dmin, dmax) = ([v[0]; 3], [v[1]; 3]),
                        _ => {}
                    }
                }
                _ if first.starts_with(|c: char| c.is_ascii_digit() || c == '-' || c == '.') => {
                    let v: Vec<f32> = l.split_whitespace().filter_map(|v| v.parse().ok()).collect();
                    if v.len() >= 3 {
                        data.push([v[0], v[1], v[2]]);
                    }
                }
                // TITLE and other keywords.
                _ => {}
            }
        }
        if !(2..=256).contains(&n) {
            return Err("not a 3D .cube LUT".into());
        }
        if data.len() != n * n * n {
            return Err(format!("the LUT should have {} entries but has {}", n * n * n, data.len()));
        }
        let mut c = Cube { n, data };
        if dmin != [0.0; 3] || dmax != [1.0; 3] {
            // Resample onto a 0..1 grid: input x maps to table position (x − min) / (max − min).
            let src = c.clone();
            let m = n - 1;
            for b in 0..n {
                for g in 0..n {
                    for r in 0..n {
                        let x = [r, g, b].map(|i| i as f32 / m as f32);
                        let t = [0, 1, 2].map(|k| ((x[k] - dmin[k]) / (dmax[k] - dmin[k]).max(1e-6)).clamp(0.0, 1.0));
                        c.data[(b * n + g) * n + r] = src.at(t);
                    }
                }
            }
        }
        Ok(c)
    }

    /// The table's colour for display values `c` (clamped to 0..1), trilinear.
    pub fn at(&self, c: [f32; 3]) -> [f32; 3] {
        let m = (self.n - 1) as f32;
        let mut i0 = [0usize; 3];
        let mut f = [0f32; 3];
        for k in 0..3 {
            let x = if c[k].is_finite() { c[k].clamp(0.0, 1.0) * m } else { 0.0 };
            let i = (x.floor() as usize).min(self.n - 2);
            i0[k] = i;
            f[k] = x - i as f32;
        }
        let n = self.n;
        let idx = |r: usize, g: usize, b: usize| (b * n + g) * n + r;
        let mut out = [0f32; 3];
        for (db, wb) in [(0, 1.0 - f[2]), (1, f[2])] {
            for (dg, wg) in [(0, 1.0 - f[1]), (1, f[1])] {
                for (dr, wr) in [(0, 1.0 - f[0]), (1, f[0])] {
                    let w = wr * wg * wb;
                    if w == 0.0 {
                        continue;
                    }
                    let v = self.data[idx(i0[0] + dr, i0[1] + dg, i0[2] + db)];
                    for k in 0..3 {
                        out[k] += w * v[k];
                    }
                }
            }
        }
        out
    }

    /// The table as `.cube` text.
    pub fn to_text(&self, title: &str) -> String {
        let title: String = title.chars().filter(|c| *c != '"' && !c.is_control()).collect();
        let mut t = String::with_capacity(self.data.len() * 26 + 200);
        t += &format!("TITLE \"{title}\"\n# Made by TSEVA. Input and output: Rec.709 / sRGB display values.\nLUT_3D_SIZE {}\nDOMAIN_MIN 0.0 0.0 0.0\nDOMAIN_MAX 1.0 1.0 1.0\n", self.n);
        for v in &self.data {
            t += &format!("{:.6} {:.6} {:.6}\n", v[0].clamp(0.0, 1.0), v[1].clamp(0.0, 1.0), v[2].clamp(0.0, 1.0));
        }
        t
    }
}

// ------------------------------------------------------------------ the LUT folder

static DIR: RwLock<Option<PathBuf>> = RwLock::new(None);
static CACHE: LazyLock<Mutex<HashMap<String, Option<Arc<Cube>>>>> = LazyLock::new(Default::default);

/// Where `Params::lut` names are looked up (the app's LUTs folder).
pub fn set_lut_dir(dir: PathBuf) {
    *DIR.write().unwrap() = Some(dir);
    CACHE.lock().unwrap().clear();
}

pub fn lut_dir() -> Option<PathBuf> {
    DIR.read().unwrap().clone()
}

/// The LUT named `name` in the LUT folder, read once (None when missing or unreadable).
pub fn named(name: &str) -> Option<Arc<Cube>> {
    if name.is_empty() {
        return None;
    }
    let mut cache = CACHE.lock().unwrap();
    if let Some(c) = cache.get(name) {
        return c.clone();
    }
    let c = lut_dir().and_then(|d| std::fs::read(d.join(name)).ok()).and_then(|b| Cube::parse(&String::from_utf8_lossy(&b)).ok()).map(Arc::new);
    cache.insert(name.to_string(), c.clone());
    c
}

/// Forgets a cached LUT (after its file was replaced or deleted).
pub fn forget(name: &str) {
    CACHE.lock().unwrap().remove(name);
}

/// The `.cube` files in the LUT folder, by name.
pub fn list() -> Vec<String> {
    let Some(d) = lut_dir() else { return Vec::new() };
    let mut v: Vec<String> = std::fs::read_dir(d)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x.eq_ignore_ascii_case("cube")))
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    v.sort_by_key(|s| s.to_lowercase());
    v
}

/// Copies a `.cube` file into the LUT folder after checking it reads. Returns the name it
/// is kept under (a number is added if another LUT already has the name).
pub fn import(file: &Path) -> Result<String, String> {
    let dir = lut_dir().ok_or("no LUT folder")?;
    let bytes = std::fs::read(file).map_err(|e| e.to_string())?;
    Cube::parse(&String::from_utf8_lossy(&bytes))?;
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let stem: String = file
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default()
        .chars()
        .map(|c| if c.is_alphanumeric() || " -_&()+".contains(c) { c } else { '_' })
        .collect();
    let stem = if stem.trim().is_empty() { "LUT".to_string() } else { stem.trim().to_string() };
    let mut name = format!("{stem}.cube");
    let mut i = 2;
    while let Ok(old) = std::fs::read(dir.join(&name)) {
        if old == bytes {
            return Ok(name);
        }
        name = format!("{stem} {i}.cube");
        i += 1;
    }
    std::fs::write(dir.join(&name), &bytes).map_err(|e| e.to_string())?;
    forget(&name);
    Ok(name)
}

/// A LUT's name without `.cube`, for menus.
pub fn display_name(name: &str) -> &str {
    name.strip_suffix(".cube").or_else(|| name.strip_suffix(".CUBE")).unwrap_or(name)
}

// ------------------------------------------------------------------ making a LUT from an edit

/// What [`bake`] leaves out: settings that depend on where a pixel is or on its neighbours,
/// which a LUT can't hold. Shown to the user next to Export as LUT.
pub const NOT_IN_LUT: &str = "Masks, Texture, Clarity, Dehaze, Highlights, Shadows, sharpening, noise reduction, vignette, grain, crop and retouching";

/// The settings of `p` that a LUT can carry: colour and tone that act on each pixel alone.
fn lut_settings(p: &Params) -> Params {
    let mut q = p.clone();
    q.masks.clear();
    q.spots.clear();
    q.fills.clear();
    q.lens_blur_dabs.clear();
    (q.texture, q.clarity, q.dehaze, q.highlights, q.shadows) = (0.0, 0.0, 0.0, 0.0, 0.0);
    (q.crop_l, q.crop_t, q.crop_r, q.crop_b, q.angle, q.rot90, q.flip_h, q.no_constrain) = Default::default();
    (q.tr_vertical, q.tr_horizontal, q.tr_aspect, q.tr_scale, q.tr_x, q.tr_y) = Default::default();
    (q.lens_distortion, q.lens_vignette, q.lens_vig_mid, q.ca_red, q.ca_blue, q.lens_profile) = Default::default();
    for prefix in ["sharp.", "nr.", "fringe.", "vig.", "grain.", "lb.", "hdr."] {
        q.look.reset(prefix);
    }
    // Detail off even where its default is on.
    for k in ["sharp.amount", "nr.lum", "nr.color", "nr.ai"] {
        if let Some(v) = q.look.get_mut(k) {
            *v = 0.0;
        }
    }
    q
}

/// Renders single colours (linear, before white balance) through the pixel pipeline with
/// settings `p`, as display values.
fn shade_colours(look: &CameraLook, p: &Params, colours: &[[f32; 3]]) -> Vec<[f32; 3]> {
    let data: Vec<f32> = colours.iter().flat_map(|c| *c).collect();
    let img = Linear::new(colours.len() as u32, 1, data, look.clone());
    let prep = Prepared::new(&img, p);
    let w = colours.len() as f32;
    colours
        .iter()
        .enumerate()
        .map(|(i, c)| prep.shade(c, (i as f32 + 0.5) / w, 0.5, i, 0.5, 0.5))
        .collect()
}

/// Makes a `size`³ LUT that turns a photo rendered with no edits (TSEVA's default
/// rendering, `look`) into the same photo with edit `p`: the colour and tone of the edit,
/// for footage in Rec.709. Settings in [`NOT_IN_LUT`] are left out.
pub fn bake(look: &CameraLook, p: &Params, size: usize) -> Cube {
    let size = size.clamp(2, 65);
    let q = lut_settings(p);
    let neutral = lut_settings(&Params::default());
    // The default rendering per channel, from a fine grey ramp of linear values, so a
    // display value can be turned back into the linear value that renders to it.
    const RAMP: usize = 2048;
    let top = 16.0f32;
    let lin: Vec<f32> = (0..RAMP).map(|i| top * (i as f32 / (RAMP - 1) as f32).powi(3)).collect();
    let greys: Vec<[f32; 3]> = lin.iter().map(|&v| [v; 3]).collect();
    let shown = shade_colours(look, &neutral, &greys);
    let to_linear = |k: usize, v: f32| -> f32 {
        // The ramp's display values rise with the linear value; find where v falls.
        let col = |i: usize| shown[i][k];
        if v <= col(0) {
            return lin[0];
        }
        let (mut lo, mut hi) = (0usize, RAMP - 1);
        if v >= col(hi) {
            return lin[hi];
        }
        while hi - lo > 1 {
            let mid = (lo + hi) / 2;
            if col(mid) <= v { lo = mid } else { hi = mid }
        }
        let (a, b) = (col(lo), col(hi));
        let t = if b > a { (v - a) / (b - a) } else { 0.0 };
        lin[lo] + t * (lin[hi] - lin[lo])
    };
    let m = (size - 1) as f32;
    let tables: [Vec<f32>; 3] = std::array::from_fn(|k| (0..size).map(|i| to_linear(k, i as f32 / m)).collect());
    let mut colours = Vec::with_capacity(size * size * size);
    for b in 0..size {
        for g in 0..size {
            for r in 0..size {
                colours.push([tables[0][r], tables[1][g], tables[2][b]]);
            }
        }
    }
    // The edit's rendering, corrected by how far the plain rendering misses each grid point,
    // so no edit gives exactly no change and the edit's own changes carry over.
    let edited = shade_colours(look, &q, &colours);
    let plain = shade_colours(look, &neutral, &colours);
    let mut data = Vec::with_capacity(colours.len());
    for b in 0..size {
        for g in 0..size {
            for r in 0..size {
                let i = (b * size + g) * size + r;
                let v = [r, g, b].map(|j| j as f32 / m);
                data.push([0, 1, 2].map(|k| {
                    let o = edited[i][k] - plain[i][k] + v[k];
                    if o.is_finite() { o.clamp(0.0, 1.0) } else { v[k] }
                }));
            }
        }
    }
    Cube { n: size, data }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn identity(n: usize) -> Cube {
        let m = (n - 1) as f32;
        let mut data = Vec::new();
        for b in 0..n {
            for g in 0..n {
                for r in 0..n {
                    data.push([r as f32 / m, g as f32 / m, b as f32 / m]);
                }
            }
        }
        Cube { n, data }
    }

    #[test]
    fn reads_writes_and_interpolates() {
        let c = identity(5);
        let back = Cube::parse(&c.to_text("Test")).unwrap();
        assert_eq!(back.n, 5);
        let v = back.at([0.3, 0.61, 0.9]);
        assert!((v[0] - 0.3).abs() < 1e-4 && (v[1] - 0.61).abs() < 1e-4 && (v[2] - 0.9).abs() < 1e-4);
        assert!(Cube::parse("LUT_1D_SIZE 2\n0 0 0\n1 1 1\n").is_err());
        assert!(Cube::parse("LUT_3D_SIZE 2\n0 0 0\n").is_err());
    }

    #[test]
    fn domain_is_folded_in() {
        // A table over 0..2 that halves: input 1.0 is the middle of the table → 0.5 output... after folding,
        // input 0.5 maps to table position 0.25.
        let mut t = String::from("LUT_3D_SIZE 3\nDOMAIN_MIN 0 0 0\nDOMAIN_MAX 2 2 2\n");
        for b in 0..3 {
            for g in 0..3 {
                for r in 0..3 {
                    t += &format!("{} {} {}\n", r as f32, g as f32, b as f32);
                }
            }
        }
        let c = Cube::parse(&t).unwrap();
        let v = c.at([0.5, 0.5, 0.5]);
        assert!((v[0] - 0.5).abs() < 1e-4, "{v:?}");
    }

    #[test]
    fn edits_apply_the_named_lut_at_its_amount_and_keep_it_in_text() {
        let dir = std::env::temp_dir().join(format!("tseva-lut-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // A LUT that inverts colours.
        let mut inv = identity(5);
        for v in &mut inv.data {
            *v = v.map(|x| 1.0 - x);
        }
        std::fs::write(dir.join("Invert.cube"), inv.to_text("Invert")).unwrap();
        set_lut_dir(dir.clone());
        let look = CameraLook::model();
        let grey = [[0.05f32, 0.05, 0.05]];
        let plain = shade_colours(&look, &Params::default(), &grey)[0];
        let mut p = Params { lut: "Invert.cube".into(), ..Default::default() };
        let full = shade_colours(&look, &p, &grey)[0];
        assert!((full[0] - (1.0 - plain[0])).abs() < 0.01, "{plain:?} {full:?}");
        *p.look.get_mut("lut.amount").unwrap() = 50.0;
        let half = shade_colours(&look, &p, &grey)[0];
        assert!((half[0] - 0.5).abs() < 0.01, "{half:?}");
        let back = Params::from_text(&p.to_text());
        assert_eq!(back.lut, "Invert.cube");
        assert_eq!(back.look.get("lut.amount"), 50.0);
        assert_eq!(list(), vec!["Invert.cube".to_string()]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn baking_no_edit_gives_nearly_identity_and_warm_edit_warms() {
        let look = CameraLook::model();
        let none = bake(&look, &Params::default(), 17);
        for probe in [[0.2, 0.4, 0.6], [0.5, 0.5, 0.5], [0.8, 0.3, 0.1]] {
            let v = none.at(probe);
            for k in 0..3 {
                assert!((v[k] - probe[k]).abs() < 0.005, "{probe:?} → {v:?}");
            }
        }
        let warm = Params { temp: 40.0, ..Default::default() };
        let w = bake(&look, &warm, 17).at([0.5, 0.5, 0.5]);
        assert!(w[0] > w[2] + 0.03, "{w:?}");
    }
}
