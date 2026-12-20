//! Develop workflow, as in Lightroom Classic: presets (with a live preview while hovering),
//! Copy / Paste Settings (Ctrl+Shift+C / V), the History list, Snapshots and the Reference
//! view (Shift+R: another photo beside this one, to match the look).

use super::sync::{copy_group, default_groups, GROUPS};
use super::*;
use crate::widgets;
use tseva_develop::Params;
use std::path::{Path, PathBuf};

// ------------------------------------------------------------------- presets

pub(super) struct Preset {
    pub name: String,
    pub folder: &'static str,
    pub groups: [bool; GROUPS.len()],
    pub params: Params,
    /// Where a preset of yours is saved (None for TSEVA's own).
    pub file: Option<PathBuf>,
    /// The ISO of the photo the settings were saved from (0 = unknown).
    pub iso: f32,
    /// ISO-adaptive presets: the settings at two or more ISOs, blended for each photo by
    /// its ISO on a log scale (Lightroom's ISO adaptive presets). Empty for plain presets.
    pub versions: Vec<(f32, Params)>,
    /// A line shown when hovering a built-in preset (empty for none).
    pub note: &'static str,
}

impl Preset {
    pub fn adaptive(&self) -> bool {
        self.versions.len() >= 2
    }

    /// The preset's settings for a photo shot at `iso` (0 = unknown).
    pub fn settings_at(&self, iso: f32) -> Params {
        match self.adaptive() && iso > 0.0 {
            true => tseva_develop::params_for_iso(&self.versions, iso).unwrap_or_else(|| self.params.clone()),
            false => self.params.clone(),
        }
    }

    /// `base` with this preset's settings for a photo at `iso` on top.
    pub fn apply_iso(&self, base: &Params, iso: f32) -> Params {
        let from = self.settings_at(iso);
        let mut p = base.clone();
        for (g, on) in self.groups.iter().enumerate() {
            if *on {
                copy_group(g, &from, &mut p);
            }
        }
        p
    }

    /// The preset as the text of a .lumenpreset file: name, groups, settings, then the
    /// source ISO and the ISO versions (older TSEVA versions read the first three lines).
    pub fn to_file_text(&self) -> String {
        let gs: Vec<&str> = GROUPS.iter().zip(&self.groups).filter(|(_, on)| **on).map(|(n, _)| *n).collect();
        let mut t = format!("{}\ngroups={}\n{}\n", self.name.replace('\n', " "), gs.join("|"), self.params.to_text());
        if self.iso > 0.0 {
            t += &format!("source_iso={}\n", self.iso);
        }
        for (iso, p) in &self.versions {
            t += &format!("iso={iso}\t{}\n", p.to_text());
        }
        t
    }

    pub fn from_file_text(text: &str, file: Option<PathBuf>) -> Option<Preset> {
        let mut lines = text.lines();
        let name = lines.next()?.trim().trim_start_matches('\u{feff}').to_string();
        let groups_line = lines.next()?.strip_prefix("groups=")?.to_string();
        let params = Params::from_text(lines.next().unwrap_or(""));
        let names: Vec<&str> = groups_line.split('|').collect();
        let groups = std::array::from_fn(|g| names.contains(&GROUPS[g]));
        let (mut iso, mut versions) = (0.0, Vec::new());
        for l in lines {
            if let Some(v) = l.strip_prefix("source_iso=") {
                iso = v.trim().parse().unwrap_or(0.0);
            } else if let Some((i, p)) = l.strip_prefix("iso=").and_then(|r| r.split_once('\t')) {
                if let Ok(i) = i.trim().parse::<f32>() {
                    versions.push((i, Params::from_text(p)));
                }
            }
        }
        versions.sort_by(|a: &(f32, Params), b| a.0.total_cmp(&b.0));
        (!name.is_empty()).then_some(Preset { name, folder: "My Presets", groups, params, file, iso, versions, note: "" })
    }
}

/// The groups a list of setting names (as in `Params::to_text`) belong to.
fn groups_of_keys(keys: &[String]) -> [bool; GROUPS.len()] {
    let mut out = [false; GROUPS.len()];
    for k in keys {
        let text = if k.starts_with("curve") { format!("{k}=0:0.1,1:1") } else { format!("{k}={}", tseva_develop::Look::default_of(k) + 1.0) };
        for (o, t) in out.iter_mut().zip(touched_groups(&Params::from_text(&text))) {
            *o |= t;
        }
    }
    out
}

/// A file name for a preset (no characters Windows refuses).
fn safe_name(name: &str) -> String {
    let s: String = name.chars().map(|c| if c.is_alphanumeric() || " -_&".contains(c) { c } else { '_' }).collect();
    let s = s.trim().to_string();
    if s.is_empty() { "Preset".into() } else { s }
}

/// TSEVA's own presets. Each only touches the settings it sets.
fn builtin() -> Vec<Preset> {
    const LIST: [(&str, &str, &str); 15] = [
        ("Color", "Punchy", "contrast=25;vibrance=25;clarity=10;pc.darks=-10;pc.lights=10"),
        ("Color", "Soft & Bright", "exposure=0.3;contrast=-15;highlights=-20;shadows=20;clarity=-10;vibrance=10"),
        ("Color", "Matte", "contrast=-10;saturation=-10;curve=0:0.08,0.25:0.24,0.75:0.78,1:0.97;cg.sh.hue=210;cg.sh.sat=12"),
        ("Color", "Warm Film", "temp=12;contrast=10;cg.sh.hue=200;cg.sh.sat=15;cg.hi.hue=40;cg.hi.sat=20;grain.amount=20;vig.amount=-15"),
        ("Color", "Cool Fade", "temp=-10;contrast=-10;saturation=-15;cg.hi.hue=200;cg.hi.sat=10;curve=0:0.06,1:1"),
        ("Color", "Landscape", "vibrance=30;clarity=15;dehaze=10;highlights=-30;shadows=20;sat.blue=10;lum.blue=-10;sat.green=10"),
        ("Color", "Portrait", "clarity=-10;texture=-15;highlights=-15;shadows=15;sat.orange=-5;lum.orange=8;vibrance=5"),
        ("B&W", "High Contrast", "bw=1;contrast=35;clarity=15;bw.blue=-30;bw.red=10"),
        ("B&W", "Soft", "bw=1;contrast=-10;highlights=-20;shadows=25;bw.orange=20"),
        ("B&W", "Infrared Look", "bw=1;contrast=20;bw.green=80;bw.yellow=60;bw.blue=-60;bw.aqua=-40"),
        ("Effects", "Vignette", "vig.amount=-25"),
        ("Effects", "Film Grain", "grain.amount=25;grain.size=30;grain.rough=60"),
        ("Detail", "Sharpen: Landscape", "sharp.amount=60;sharp.radius=1;sharp.detail=35;sharp.masking=0"),
        ("Detail", "Sharpen: Portrait", "sharp.amount=35;sharp.radius=1.4;sharp.detail=15;sharp.masking=60"),
        ("Detail", "High ISO", "nr.lum=35;nr.color=40;sharp.masking=40"),
    ];
    LIST.iter()
        .map(|(folder, name, text)| (*folder, *name, *text, ""))
        .chain(FILM.iter().map(|(name, note, text)| ("Film Simulations", *name, *text, *note)))
        .chain(STOCKS.iter().map(|(name, note, text)| ("Film Stocks", *name, *text, *note)))
        .map(|(folder, name, text, note)| {
            let params = Params::from_text(text);
            Preset { name: name.into(), folder, groups: touched_groups(&params), params, file: None, iso: 0.0, versions: Vec::new(), note }
        })
        .collect()
}

/// Classic film stocks, colour negative, slide and black and white, in the spirit of the
/// looks photographers recreate from them. TSEVA's own approximations, named on their own;
/// the note says which film each follows. Not affiliated with the film makers.
const STOCKS: [(&str, &str, &str); 14] = [
    ("Portrait 160", "Soft, true skin and gentle contrast for people. After Kodak Portra 160",
     "temp=3;contrast=-12;highlights=-15;shadows=10;saturation=-12;curve=0:0.03,0.25:0.26,0.75:0.76,1:0.98;hue.orange=-3;sat.orange=-5;lum.orange=5;hue.green=-8;sat.green=-15;sat.blue=-10;cg.hi.hue=40;cg.hi.sat=6;grain.amount=10;grain.size=20"),
    ("Portrait 400", "Warm pastels, glowing skin, lifted shadows. After Kodak Portra 400",
     "temp=6;contrast=-8;highlights=-25;shadows=15;saturation=-8;vibrance=5;curve=0:0.05,0.25:0.27,0.75:0.77,1:0.97;hue.red=4;hue.orange=-4;sat.orange=-4;lum.orange=8;hue.yellow=-8;hue.green=-15;sat.green=-20;lum.green=5;hue.blue=-6;sat.blue=-15;lum.blue=6;cg.sh.hue=200;cg.sh.sat=6;cg.hi.hue=40;cg.hi.sat=10;grain.amount=18;grain.size=26"),
    ("Portrait 800", "Warmer, richer colour with visible grain. After Kodak Portra 800",
     "temp=8;contrast=-3;highlights=-25;shadows=12;saturation=2;vibrance=8;curve=0:0.05,0.25:0.26,0.75:0.78,1:0.97;hue.orange=-3;lum.orange=6;hue.green=-12;sat.green=-12;sat.blue=-8;cg.hi.hue=40;cg.hi.sat=14;cg.sh.hue=30;cg.sh.sat=5;grain.amount=30;grain.size=35"),
    ("Vivid 100", "Saturated, crisp colour with bold reds and blues. After Kodak Ektar 100",
     "contrast=18;highlights=-10;blacks=-8;saturation=18;vibrance=10;curve=0:0,0.25:0.21,0.75:0.79,1:1;sat.red=15;hue.orange=-3;sat.orange=-4;sat.yellow=8;sat.green=8;hue.blue=-5;sat.blue=18;lum.blue=-12;grain.amount=6;grain.size=15"),
    ("Gold 200", "Warm, golden everyday film with nostalgic yellows. After Kodak Gold 200",
     "temp=12;tint=2;contrast=5;highlights=-15;shadows=8;saturation=5;curve=0:0.04,0.25:0.25,0.75:0.78,1:0.97;hue.red=5;sat.orange=6;hue.yellow=-6;sat.yellow=12;hue.green=-15;sat.green=-10;sat.blue=-12;cg.hi.hue=48;cg.hi.sat=16;grain.amount=20;grain.size=26"),
    ("Everyday 400", "Punchy, warm consumer film with grain. After Kodak UltraMax 400",
     "temp=8;contrast=12;highlights=-12;saturation=10;vibrance=5;curve=0:0.03,0.25:0.23,0.75:0.79,1:0.98;sat.red=10;sat.yellow=8;hue.green=-10;hue.blue=-4;sat.blue=5;cg.hi.hue=45;cg.hi.sat=10;grain.amount=28;grain.size=30"),
    ("Slide 100", "Clean, cool slide film with deep blues. After Kodak Ektachrome E100",
     "temp=-4;contrast=20;highlights=-12;blacks=-10;saturation=10;vibrance=8;curve=0:0,0.25:0.2,0.75:0.8,1:1;sat.orange=-4;sat.green=6;hue.aqua=5;sat.blue=15;lum.blue=-10;cg.sh.hue=220;cg.sh.sat=6"),
    ("Classic Slide 64", "Rich reds, dense shadows, warm mid-century colour. After Kodachrome 64",
     "temp=4;contrast=25;highlights=-15;shadows=-12;blacks=-12;saturation=8;curve=0:0,0.25:0.19,0.5:0.49,0.75:0.79,1:0.98;sat.red=20;lum.red=-8;hue.orange=-5;hue.yellow=-8;sat.yellow=10;hue.green=-12;sat.green=-8;lum.green=-8;hue.blue=-8;sat.blue=10;lum.blue=-15;cg.sh.hue=20;cg.sh.sat=6;grain.amount=8"),
    ("Tungsten 800", "Cool, cinematic night colour with teal shadows. After CineStill 800T",
     "temp=-18;tint=4;contrast=8;highlights=-20;shadows=10;saturation=-5;curve=0:0.04,0.25:0.24,0.75:0.78,1:0.98;hue.red=-6;sat.red=10;hue.orange=-6;sat.orange=-6;hue.aqua=-8;sat.blue=8;cg.sh.hue=195;cg.sh.sat=18;cg.hi.hue=30;cg.hi.sat=10;grain.amount=28;grain.size=35"),
    ("Pastel 400", "Airy, bright pastels with minty greens. After Fujicolor Pro 400H",
     "exposure=0.15;temp=-2;contrast=-15;highlights=-25;shadows=20;saturation=-15;curve=0:0.06,0.25:0.28,0.75:0.78,1:0.97;hue.orange=-3;lum.orange=6;hue.green=20;sat.green=-10;lum.green=8;hue.aqua=-5;sat.blue=-15;lum.blue=10;cg.sh.hue=160;cg.sh.sat=8;cg.hi.hue=50;cg.hi.sat=5;grain.amount=15;grain.size=22"),
    ("Everyday Green 400", "Cool consumer film with a green cast and punch. After Fujicolor Superia 400",
     "temp=-4;tint=-5;contrast=12;highlights=-10;saturation=6;curve=0:0.03,0.25:0.23,0.75:0.79,1:0.98;sat.red=8;hue.green=10;sat.green=10;hue.blue=-6;sat.blue=6;cg.sh.hue=150;cg.sh.sat=10;grain.amount=25;grain.size=28"),
    ("Classic Mono 400", "Gritty, contrasty black and white. After Kodak Tri-X 400",
     "bw=1;contrast=30;highlights=-10;shadows=-10;blacks=-10;clarity=12;bw.red=10;bw.blue=-15;curve=0:0,0.25:0.19,0.75:0.81,1:1;grain.amount=40;grain.size=30;grain.rough=65"),
    ("Smooth Mono 100", "Fine-grained, smooth black and white. After Kodak T-Max 100",
     "bw=1;contrast=12;highlights=-12;shadows=8;clarity=5;bw.orange=8;bw.blue=-8;curve=0:0.01,0.25:0.23,0.75:0.78,1:1;grain.amount=12;grain.size=12;grain.rough=30"),
    ("Street Mono 400", "Classic, forgiving black and white with grain. After Ilford HP5 Plus",
     "bw=1;contrast=18;highlights=-15;shadows=5;clarity=8;bw.red=5;bw.yellow=5;bw.blue=-10;curve=0:0.02,0.25:0.22,0.75:0.79,1:0.99;grain.amount=32;grain.size=28;grain.rough=55"),
];

/// Film looks in the spirit of Fujifilm's film simulations and the recipes photographers build
/// from them: tone curve, colour mix, colour grading and grain. TSEVA's own approximations,
/// named on their own; the note says which look each follows. Not affiliated with Fujifilm.
const FILM: [(&str, &str, &str); 14] = [
    ("Reportage", "Muted colour, firm shadows, cyan-leaning skies. After Fujifilm's Classic Chrome",
     "contrast=10;highlights=-10;shadows=-15;saturation=-20;vibrance=-5;curve=0:0,0.25:0.22,0.5:0.5,0.75:0.77,1:0.98;hue.red=5;sat.red=-15;sat.orange=-5;hue.yellow=-5;sat.yellow=-20;hue.green=-10;sat.green=-25;hue.blue=-8;sat.blue=-15;lum.blue=-10;cg.sh.hue=190;cg.sh.sat=8;grain.amount=15;grain.size=20"),
    ("Street Negative", "Hard tones, teal shadows, warm highlights, faded greens. After Fujifilm's Classic Negative",
     "temp=-3;contrast=20;highlights=-20;shadows=-10;saturation=-15;curve=0:0.03,0.25:0.2,0.5:0.5,0.75:0.8,1:0.97;hue.red=-5;sat.red=10;hue.orange=-5;hue.yellow=-15;sat.yellow=-15;hue.green=-25;sat.green=-30;lum.green=-10;hue.aqua=-10;hue.blue=-10;sat.blue=-10;lum.blue=-10;cg.sh.hue=180;cg.sh.sat=15;cg.hi.hue=40;cg.hi.sat=12;grain.amount=25;grain.size=30;vig.amount=-8"),
    ("Vivid Slide", "Rich, saturated landscapes with deep blues and greens. After Fujifilm's Velvia",
     "contrast=25;highlights=-10;blacks=-10;saturation=20;vibrance=15;curve=0:0,0.25:0.2,0.75:0.8,1:1;sat.red=10;sat.orange=-5;sat.green=15;lum.green=-10;sat.blue=15;lum.blue=-15;sat.purple=10"),
    ("Standard Slide", "Clean, natural colour with a little life. After Fujifilm's Provia",
     "contrast=8;saturation=3;vibrance=8;sat.blue=5"),
    ("Soft Slide", "Gentle contrast, soft skin, clear blue skies. After Fujifilm's Astia",
     "contrast=-8;highlights=-15;shadows=10;vibrance=10;clarity=-5;sat.orange=-8;lum.orange=6;sat.green=5;sat.blue=12"),
    ("Studio Negative", "Low contrast and quiet colour for portraits. After Fujifilm's Pro Neg. Std",
     "contrast=-15;highlights=-10;shadows=12;saturation=-15;texture=-5;curve=0:0.02,1:0.99;sat.orange=-10;lum.orange=5"),
    ("Studio Negative Hi", "Portrait colour with more punch. After Fujifilm's Pro Neg. Hi",
     "contrast=5;highlights=-10;shadows=5;saturation=-5;sat.orange=-8;lum.orange=5;sat.blue=5"),
    ("Cinema", "Flat, low-saturation movie look with teal shadows. After Fujifilm's Eterna",
     "contrast=-25;highlights=-30;shadows=25;saturation=-30;vibrance=-5;curve=0:0.05,0.25:0.27,0.75:0.74,1:0.95;hue.green=-10;sat.green=-15;cg.sh.hue=190;cg.sh.sat=12;cg.hi.hue=45;cg.hi.sat=6;grain.amount=10"),
    ("Bleach Bypass", "Silvery, hard, almost colourless. After Fujifilm's Eterna Bleach Bypass",
     "contrast=40;highlights=-15;blacks=-10;saturation=-55;clarity=15;curve=0:0,0.25:0.18,0.75:0.82,1:1;grain.amount=20"),
    ("Golden Negative", "Amber highlights and soft, warm shadows. After Fujifilm's Nostalgic Neg.",
     "temp=10;tint=3;contrast=-5;highlights=-20;shadows=10;saturation=5;curve=0:0.04,1:0.98;hue.red=8;sat.orange=5;sat.blue=-15;cg.hi.hue=45;cg.hi.sat=20;cg.sh.hue=30;cg.sh.sat=8;grain.amount=20"),
    ("True Negative", "Faithful colour with crisp tones. After Fujifilm's Reala Ace",
     "contrast=12;highlights=-5;blacks=-5;vibrance=5;sat.orange=-3"),
    ("Fine Grain Mono", "Smooth black and white with fine grain. After Fujifilm's Acros",
     "bw=1;contrast=15;highlights=-10;shadows=-5;clarity=8;curve=0:0,0.25:0.22,0.75:0.79,1:1;grain.amount=30;grain.size=15;grain.rough=40"),
    ("Fine Grain Mono Red", "Black and white with a red filter: dark skies, bright skin. After Fujifilm's Acros+R",
     "bw=1;contrast=20;clarity=8;bw.red=40;bw.orange=30;bw.yellow=10;bw.aqua=-30;bw.blue=-50;grain.amount=30;grain.size=15;grain.rough=40"),
    ("Sepia", "Warm brown-toned black and white. After Fujifilm's Sepia",
     "bw=1;contrast=5;cg.all.hue=38;cg.all.sat=35;cg.sh.hue=30;cg.sh.sat=15"),
];

/// The groups where `p` differs from the default.
fn touched_groups(p: &Params) -> [bool; GROUPS.len()] {
    let def = Params::default();
    std::array::from_fn(|g| {
        let mut q = def.clone();
        copy_group(g, p, &mut q);
        q != def
    })
}

fn preset_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("presets")
}

const PRESET_EXT: &str = "tsevapreset";
/// Presets saved before the rename; still read.
const OLD_PRESET_EXT: &str = "lumenpreset";

/// Your presets: one small text file each (name, groups, settings).
fn load_user(data_dir: &Path) -> Vec<Preset> {
    let mut out: Vec<Preset> = std::fs::read_dir(preset_dir(data_dir))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == PRESET_EXT || x == OLD_PRESET_EXT))
        .filter_map(|e| Preset::from_file_text(&std::fs::read_to_string(e.path()).ok()?, Some(e.path())))
        .collect();
    out.sort_by_key(|p| p.name.to_lowercase());
    out
}

/// Saves a preset of yours (replacing one with the same name).
fn save_user(data_dir: &Path, p: &Preset) -> std::io::Result<PathBuf> {
    let dir = preset_dir(data_dir);
    std::fs::create_dir_all(&dir)?;
    let path = p.file.clone().unwrap_or_else(|| dir.join(format!("{}.{PRESET_EXT}", safe_name(&p.name))));
    std::fs::write(&path, p.to_file_text())?;
    Ok(path)
}

/// A name not yet used by one of your presets ("Name", else "Name 2", "Name 3"…).
fn free_name(data_dir: &Path, name: &str) -> String {
    let dir = preset_dir(data_dir);
    let taken = |n: &str| dir.join(format!("{}.{PRESET_EXT}", safe_name(n))).exists();
    if !taken(name) {
        return name.to_string();
    }
    (2..).map(|i| format!("{name} {i}")).find(|n| !taken(n)).unwrap()
}

/// Reads preset files: TSEVA's own (.lumenpreset) and Lightroom/Camera Raw (.xmp).
/// Returns the presets and how many Lightroom settings had no TSEVA equivalent.
fn read_preset_files(files: &[PathBuf]) -> (Vec<Preset>, usize, Vec<String>) {
    let (mut out, mut skipped, mut bad) = (Vec::new(), 0, Vec::new());
    for f in files {
        let text = std::fs::read(f).map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default();
        let stem = f.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        let is_xmp = f.extension().is_some_and(|e| e.eq_ignore_ascii_case("xmp"));
        let is_lrt = f.extension().is_some_and(|e| e.eq_ignore_ascii_case("lrtemplate"));
        let p = if is_lrt {
            tseva_catalog::lrcat::lrtemplate_settings(&text).map(|(title, values)| {
                let lr = tseva_develop::from_lightroom_settings(&values);
                skipped += lr.unsupported.len();
                let name = if title.is_empty() { stem.clone() } else { title };
                Preset { name, folder: "My Presets", groups: groups_of_keys(&lr.keys), params: lr.params, file: None, iso: 0.0, versions: Vec::new(), note: "" }
            })
        } else if is_xmp {
            tseva_develop::from_lightroom_xmp(&text).map(|lr| {
                skipped += lr.skipped;
                let name = if lr.name.is_empty() { stem.clone() } else { lr.name };
                Preset { name, folder: "My Presets", groups: groups_of_keys(&lr.keys), params: lr.params, file: None, iso: 0.0, versions: Vec::new(), note: "" }
            })
        } else {
            Preset::from_file_text(&text, None)
        };
        match p {
            Some(p) => out.push(p),
            None => bad.push(stem),
        }
    }
    (out, skipped, bad)
}

/// Preset menu commands that run once the menu has closed (some open a file dialog).
enum PresetCmd {
    Update(PathBuf),
    AddIso(PathBuf),
    Import,
    ExportLut,
    Export(String, String),
    ExportFolder(String),
}

// ------------------------------------------------------------------- the dialog

/// What the settings dialog is for.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Purpose {
    Sync,
    Copy,
    SavePreset,
}

// ------------------------------------------------------------------- snapshots / history

fn snap_key(id: i64) -> String {
    format!("snapshots:{id}")
}
fn history_key(id: i64) -> String {
    format!("history:{id}")
}

/// How many history steps are kept per photo.
const HISTORY_KEEP: usize = 60;

/// Saved history of a photo (oldest first).
pub(super) fn load_history(catalog: &Catalog, id: i64) -> Vec<Params> {
    catalog.setting(&history_key(id)).ok().flatten().map(|t| t.lines().map(Params::from_text).collect()).unwrap_or_default()
}

pub(super) fn save_history(catalog: &Catalog, id: i64, undo: &[Params]) {
    let from = undo.len().saturating_sub(HISTORY_KEEP);
    let text: Vec<String> = undo[from..].iter().map(Params::to_text).collect();
    let _ = catalog.set_setting(&history_key(id), &text.join("\n"));
}

fn load_snapshots(catalog: &Catalog, id: i64) -> Vec<(String, Params)> {
    catalog
        .setting(&snap_key(id))
        .ok()
        .flatten()
        .map(|t| t.lines().filter_map(|l| l.split_once('\t')).map(|(n, p)| (n.to_string(), Params::from_text(p))).collect())
        .unwrap_or_default()
}

fn save_snapshots(catalog: &Catalog, id: i64, snaps: &[(String, Params)]) {
    let text: Vec<String> = snaps.iter().map(|(n, p)| format!("{}\t{}", n.replace(['\t', '\n'], " "), p.to_text())).collect();
    let _ = catalog.set_setting(&snap_key(id), &text.join("\n"));
}

/// A short name for what changed between two states ("Exposure +0.50", "Masks", "Crop").
pub(super) fn change_label(a: &Params, b: &Params) -> String {
    let kv = |p: &Params| -> std::collections::BTreeMap<String, String> {
        let mut m = std::collections::BTreeMap::new();
        for part in p.to_text().split(';').filter(|s| !s.is_empty()) {
            if let Some((k, v)) = part.split_once('=') {
                m.entry(k.to_string()).and_modify(|e: &mut String| e.push_str(v)).or_insert_with(|| v.to_string());
            }
        }
        m
    };
    let (ma, mb) = (kv(a), kv(b));
    let keys: Vec<&String> = ma.keys().chain(mb.keys()).filter(|k| ma.get(*k) != mb.get(*k)).collect::<std::collections::BTreeSet<_>>().into_iter().collect();
    if keys.is_empty() {
        return "No change".into();
    }
    if keys.iter().any(|k| *k == "mask") {
        return "Masks".into();
    }
    if keys.iter().any(|k| *k == "spot") {
        let (na, nb) = (a.spots.len(), b.spots.len());
        return if nb > na { "Spot Added".into() } else if nb < na { "Spot Removed".into() } else { "Spot Edited".into() };
    }
    if keys.iter().all(|k| k.starts_with("crop.") || ["angle", "rot90", "flip", "no_constrain"].contains(&k.as_str())) {
        return if keys.len() == 1 && keys[0] == "angle" { "Straighten".into() } else { "Crop".into() };
    }
    if keys.iter().all(|k| *k == "temp" || *k == "tint") && keys.len() == 2 {
        return "White Balance".into();
    }
    if keys.len() == 1 {
        let k = keys[0].as_str();
        let v: f32 = mb.get(k).and_then(|v| v.parse().ok()).unwrap_or(tseva_develop::Look::default_of(k));
        let name = pretty(k);
        if k.starts_with("curve") {
            return name;
        }
        return if k == "exposure" { format!("{name} {v:+.2}") } else if k == "bw" { if v >= 0.5 { "Black & White".into() } else { "Color".into() } } else { format!("{name} {v:+.0}") };
    }
    let names: Vec<String> = keys.iter().take(2).map(|k| pretty(k)).collect();
    if keys.len() > 4 {
        format!("{} settings", keys.len())
    } else {
        format!("{}{}", names.join(", "), if keys.len() > 2 { format!(" +{}", keys.len() - 2) } else { String::new() })
    }
}

fn pretty(k: &str) -> String {
    let fixed = [
        ("temp", "Temperature"),
        ("tint", "Tint"),
        ("curve", "Tone Curve"),
        ("curve.r", "Red Curve"),
        ("curve.g", "Green Curve"),
        ("curve.b", "Blue Curve"),
        ("profile", "Profile"),
        ("pc.split1", "Curve Split"),
        ("pc.split2", "Curve Split"),
        ("pc.split3", "Curve Split"),
        ("cg.blend", "Grading Blending"),
        ("cg.balance", "Grading Balance"),
        ("cal.shadow_tint", "Shadows Tint"),
        ("lens.vig_mid", "Lens Vignetting Midpoint"),
        ("no_constrain", "Constrain"),
    ];
    if let Some((_, n)) = fixed.iter().find(|(key, _)| *key == k) {
        return (*n).into();
    }
    let cap = |s: &str| {
        let mut c = s.chars();
        c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default().replace('_', " ")
    };
    let parts: Vec<&str> = k.split('.').collect();
    match parts.as_slice() {
        [one] => cap(one),
        ["hue" | "sat" | "lum", band] => format!("{} {}", cap(band), match parts[0] { "hue" => "Hue", "sat" => "Saturation", _ => "Luminance" }),
        ["pc", r] => format!("Curve {}", cap(r)),
        ["cg", zone, what] => format!("{} {}", match *zone { "sh" => "Shadows", "mid" => "Midtones", "hi" => "Highlights", _ => "Global" }, cap(match *what { "sat" => "saturation", "lum" => "luminance", w => w })),
        ["sharp", w] => format!("Sharpening {}", cap(w)),
        ["nr", w] => format!("Noise Reduction {}", cap(w)),
        ["vig", w] => format!("Vignette {}", cap(w)),
        ["grain", w] => format!("Grain {}", cap(w)),
        ["bw", c] => format!("B&W {}", cap(c)),
        ["cal", c, w] => format!("{} Primary {}", cap(c), cap(w)),
        ["tr", w] => format!("Transform {}", cap(w)),
        ["lens", w] | ["ca", w] => format!("Lens {}", cap(w)),
        _ => cap(k),
    }
}

// ------------------------------------------------------------------- reference view

pub(super) struct Reference {
    pub id: i64,
    tex: Option<TextureHandle>,
    rx: Option<Receiver<Option<ColorImage>>>,
}

impl Reference {
    pub fn ready(&self) -> bool {
        self.rx.is_none()
    }
}

impl TsevaApp {
    // ---------------------------------------------------------- presets

    pub(super) fn presets(&self) -> Vec<Preset> {
        let mut v = builtin();
        v.extend(load_user(&self.data_dir));
        v
    }

    /// The Presets menu (Edit tab). Hovering a preset previews it on the photo.
    pub(super) fn presets_menu(&mut self, ui: &mut egui::Ui) -> bool {
        let Some(d) = &self.dev else { return false };
        let base = d.params.clone();
        let all = self.presets();
        let mut hovered: Option<Params> = None;
        let mut chosen: Option<Params> = None;
        let mut save = false;
        let mut delete: Option<PathBuf> = None;
        let mut cmd: Option<PresetCmd> = None;
        let iso = self.selected.and_then(|id| self.records.iter().find(|r| r.id == id)).map_or(0.0, |r| r.iso);
        let text = RichText::new("Presets").size(13.0);
        let resp = ui.add_sized([ui.available_width(), 26.0], egui::Button::new(text)).on_hover_text("TSEVA's looks and your own. Hover one to preview it on the photo");
        egui::Popup::menu(&resp).width(resp.rect.width()).show(|ui| {
            for folder in ["Color", "Film Simulations", "Film Stocks", "B&W", "Effects", "Detail", "My Presets"] {
                let items: Vec<&Preset> = all.iter().filter(|p| p.folder == folder).collect();
                if items.is_empty() {
                    continue;
                }
                ui.menu_button(folder, |ui| {
                    for p in items {
                        let r = ui.button(&p.name);
                        let r = if !p.note.is_empty() {
                            r.on_hover_text(p.note)
                        } else if p.adaptive() {
                            let isos: Vec<String> = p.versions.iter().map(|v| format!("{:.0}", v.0)).collect();
                            r.on_hover_text(format!("ISO adaptive: settings for ISO {}, blended for this photo's ISO", isos.join(", ")))
                        } else {
                            r
                        };
                        if r.hovered() {
                            hovered = Some(p.apply_iso(&base, iso));
                        }
                        if r.clicked() {
                            chosen = Some(p.apply_iso(&base, iso));
                            ui.close();
                        }
                    }
                });
            }
            ui.menu_button("LUTs", |ui| {
                let luts = tseva_develop::list_luts();
                if luts.is_empty() {
                    ui.label("No LUTs yet. Import .cube files to use them here.");
                }
                for name in &luts {
                    let mut p = base.clone();
                    p.lut = name.clone();
                    let r = ui.add(egui::Button::new(tseva_develop::lut_display_name(name)).selected(base.lut == *name));
                    if r.hovered() {
                        hovered = Some(p.clone());
                    }
                    if r.clicked() {
                        chosen = Some(p);
                        ui.close();
                    }
                }
                ui.separator();
                if !base.lut.is_empty() && ui.button("No LUT").clicked() {
                    let mut p = base.clone();
                    p.lut.clear();
                    chosen = Some(p);
                    ui.close();
                }
                if ui.button("Import LUTs…").on_hover_text("3D LUT files (.cube) from other apps or LUT packs").clicked() {
                    cmd = Some(PresetCmd::Import);
                    ui.close();
                }
            });
            ui.separator();
            if ui.button("Save Current Settings as Preset…").clicked() {
                save = true;
                ui.close();
            }
            let mine: Vec<&Preset> = all.iter().filter(|p| p.file.is_some()).collect();
            if !mine.is_empty() {
                ui.menu_button("Update with Current Settings", |ui| {
                    for p in &mine {
                        let tip = if p.adaptive() { "Replaces the version nearest this photo's ISO" } else { "The preset's settings become this photo's" };
                        if ui.button(&p.name).on_hover_text(tip).clicked() {
                            cmd = Some(PresetCmd::Update(p.file.clone().unwrap()));
                            ui.close();
                        }
                    }
                });
                let iso_label = if iso > 0.0 { format!("Add Version for ISO {iso:.0}") } else { "Add Version for This ISO".into() };
                ui.add_enabled_ui(iso > 0.0, |ui| {
                    ui.menu_button(iso_label, |ui| {
                        for p in &mine {
                            if ui.button(&p.name).on_hover_text("Makes the preset ISO adaptive: it blends between its versions by each photo's ISO").clicked() {
                                cmd = Some(PresetCmd::AddIso(p.file.clone().unwrap()));
                                ui.close();
                            }
                        }
                    });
                })
                .response
                .on_disabled_hover_text("This photo's ISO is unknown");
            }
            ui.separator();
            if ui.button("Import…").on_hover_text("TSEVA presets, Lightroom presets (.xmp and .lrtemplate) and LUTs (.cube)").clicked() {
                cmd = Some(PresetCmd::Import);
                ui.close();
            }
            if ui
                .button("Export as LUT for Video…")
                .on_hover_text(format!(
                    "Saves this photo's colour and tone as a .cube LUT for DaVinci Resolve, Premiere, Final Cut, CapCut and other video apps, for footage in Rec.709.\nLeft out: {}.",
                    tseva_develop::NOT_IN_LUT
                ))
                .clicked()
            {
                cmd = Some(PresetCmd::ExportLut);
                ui.close();
            }
            ui.menu_button("Export", |ui| {
                for folder in ["Color", "Film Simulations", "Film Stocks", "B&W", "Effects", "Detail", "My Presets"] {
                    let items: Vec<&Preset> = all.iter().filter(|p| p.folder == folder).collect();
                    if items.is_empty() {
                        continue;
                    }
                    ui.menu_button(folder, |ui| {
                        for p in items {
                            if ui.button(&p.name).clicked() {
                                cmd = Some(PresetCmd::Export(p.folder.to_string(), p.name.clone()));
                                ui.close();
                            }
                        }
                    });
                }
            });
            ui.menu_button("Export Folder", |ui| {
                for folder in ["Color", "Film Simulations", "Film Stocks", "B&W", "Effects", "Detail", "My Presets"] {
                    if all.iter().any(|p| p.folder == folder) && ui.button(folder).clicked() {
                        cmd = Some(PresetCmd::ExportFolder(folder.to_string()));
                        ui.close();
                    }
                }
            });
            if !mine.is_empty() {
                ui.separator();
                ui.menu_button("Delete a Preset", |ui| {
                    for p in mine {
                        if ui.button(&p.name).clicked() {
                            delete = p.file.clone();
                            ui.close();
                        }
                    }
                });
            }
        });
        if let Some(c) = cmd {
            self.preset_command(c, iso);
        }
        let Some(d) = &mut self.dev else { return false };
        if hovered != d.preview {
            d.preview = hovered;
            d.dirty = true;
        }
        let applied = chosen.is_some();
        if let Some(p) = chosen {
            d.preview = None;
            if p != d.params {
                d.undo.push(std::mem::replace(&mut d.params, p));
                d.redo.clear();
            }
            d.dirty = true;
            d.before = false;
            self.commit_develop();
        }
        if save {
            self.open_settings_dialog(Purpose::SavePreset);
        }
        if let Some(f) = delete {
            let _ = std::fs::remove_file(&f);
            self.status = "Preset deleted".into();
        }
        applied
    }

    // ---------------------------------------------------------- copy / paste / dialog

    /// Sync (Ctrl+Shift+S), Copy (Ctrl+Shift+C) and Save Preset all ask which settings.
    pub(super) fn open_settings_dialog(&mut self, purpose: Purpose) {
        if purpose == Purpose::Sync && self.selection().len() < 2 {
            self.status = "Select more photos to sync: Ctrl+click or Shift+click in the grid or filmstrip".into();
            return;
        }
        if self.selected.is_none() {
            return;
        }
        self.commit_develop();
        let groups = match purpose {
            Purpose::Sync => self.sync_groups,
            Purpose::Copy => self.copied.as_ref().map_or(self.sync_groups, |c| c.1),
            Purpose::SavePreset => default_groups(),
        };
        self.sync_dialog = Some(super::sync::SyncDialog { groups, purpose, name: String::new() });
    }

    pub(super) fn copy_settings(&mut self, groups: [bool; GROUPS.len()]) {
        let Some(id) = self.selected else { return };
        self.copied = Some((self.params_of(id), groups));
        self.status = "Settings copied. Select photos and press Ctrl+Shift+V to paste".into();
    }

    pub(super) fn paste_settings(&mut self) {
        let Some((from, groups)) = self.copied.clone() else {
            self.status = "Copy settings first: Ctrl+Shift+C".into();
            return;
        };
        let targets = self.selection();
        let n = self.apply_settings(&from, &groups, &targets);
        self.status = format!("Pasted settings to {n} photo{}", if n == 1 { "" } else { "s" });
    }

    pub(super) fn save_preset(&mut self, name: &str, groups: [bool; GROUPS.len()]) {
        let Some(id) = self.selected else { return };
        let params = self.params_of(id);
        let iso = self.records.iter().find(|r| r.id == id).map_or(0.0, |r| r.iso);
        let name = if name.trim().is_empty() { "My Preset" } else { name.trim() };
        let p = Preset { name: name.to_string(), folder: "My Presets", groups, params, file: None, iso, versions: Vec::new(), note: "" };
        match save_user(&self.data_dir, &p) {
            Ok(_) => self.status = format!("Saved preset \"{name}\""),
            Err(e) => self.status = format!("Couldn't save the preset: {e}"),
        }
    }

    /// Update, ISO versions, import and export from the Presets menu.
    fn preset_command(&mut self, cmd: PresetCmd, iso: f32) {
        let current = self.selected.map(|id| self.params_of(id));
        let find = |all: Vec<Preset>, f: &Path| all.into_iter().find(|p| p.file.as_deref() == Some(f));
        match cmd {
            PresetCmd::Update(f) => {
                let (Some(mut p), Some(cur)) = (find(self.presets(), &f), current) else { return };
                if p.adaptive() && iso > 0.0 {
                    // The version nearest this ISO (log scale) takes the current settings.
                    let i = (0..p.versions.len()).min_by(|a, b| (p.versions[*a].0.ln() - iso.ln()).abs().total_cmp(&(p.versions[*b].0.ln() - iso.ln()).abs())).unwrap();
                    let old = p.versions[i].0;
                    p.versions[i] = (iso, cur.clone());
                    p.versions.sort_by(|a, b| a.0.total_cmp(&b.0));
                    p.params = p.versions[0].1.clone();
                    self.status = format!("Updated \"{}\": its ISO {old:.0} version is now this photo's settings (ISO {iso:.0})", p.name);
                } else {
                    p.params = cur;
                    p.iso = iso;
                    p.versions.clear();
                    self.status = format!("Updated \"{}\" with the current settings", p.name);
                }
                if let Err(e) = save_user(&self.data_dir, &p) {
                    self.status = format!("Couldn't save the preset: {e}");
                }
            }
            PresetCmd::AddIso(f) => {
                let (Some(mut p), Some(cur)) = (find(self.presets(), &f), current) else { return };
                if p.versions.is_empty() {
                    // The preset's own settings are its first version, at the ISO they were
                    // saved from (ISO 100 when that wasn't recorded).
                    let base_iso = if p.iso > 0.0 { p.iso } else { 100.0 };
                    p.versions.push((base_iso, p.params.clone()));
                }
                p.versions.retain(|v| (v.0.ln() - iso.ln()).abs() > 0.2);
                p.versions.push((iso, cur));
                p.versions.sort_by(|a, b| a.0.total_cmp(&b.0));
                p.params = p.versions[0].1.clone();
                if p.versions.len() < 2 {
                    self.status = format!("\"{}\" now has only an ISO {iso:.0} version: add one from a photo at another ISO to make it adaptive", p.name);
                } else {
                    let isos: Vec<String> = p.versions.iter().map(|v| format!("{:.0}", v.0)).collect();
                    self.status = format!("\"{}\" is ISO adaptive: versions for ISO {}", p.name, isos.join(", "));
                }
                if let Err(e) = save_user(&self.data_dir, &p) {
                    self.status = format!("Couldn't save the preset: {e}");
                }
            }
            PresetCmd::Import => {
                let Some(files) = rfd::FileDialog::new()
                    .set_title("Import presets and LUTs")
                    .add_filter("Presets and LUTs", &[PRESET_EXT, OLD_PRESET_EXT, "xmp", "lrtemplate", "cube"])
                    .add_filter("LUTs", &["cube"])
                    .pick_files()
                else {
                    return;
                };
                let is_cube = |f: &PathBuf| f.extension().is_some_and(|e| e.eq_ignore_ascii_case("cube"));
                let (cubes, files): (Vec<PathBuf>, Vec<PathBuf>) = files.into_iter().partition(is_cube);
                let (mut luts, mut lut_errors) = (0, Vec::new());
                for f in &cubes {
                    match tseva_develop::import_lut(f) {
                        Ok(_) => luts += 1,
                        Err(e) => lut_errors.push(format!("{} ({e})", f.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default())),
                    }
                }
                let (presets, skipped, bad) = read_preset_files(&files);
                let mut n = 0;
                for mut p in presets {
                    p.name = free_name(&self.data_dir, &p.name);
                    if save_user(&self.data_dir, &p).is_ok() {
                        n += 1;
                    }
                }
                let mut parts = Vec::new();
                if n > 0 || cubes.is_empty() {
                    parts.push(format!("{n} preset{}", if n == 1 { "" } else { "s" }));
                }
                if luts > 0 {
                    parts.push(format!("{luts} LUT{} (in Presets, LUTs)", if luts == 1 { "" } else { "s" }));
                }
                let mut msg = format!("Imported {}", parts.join(" and "));
                if !lut_errors.is_empty() {
                    msg += &format!("; couldn't read: {}", lut_errors.join(", "));
                }
                if skipped > 0 {
                    msg += &format!("; {skipped} Lightroom setting{} with no TSEVA equivalent {} skipped", if skipped == 1 { "" } else { "s" }, if skipped == 1 { "was" } else { "were" });
                }
                if !bad.is_empty() {
                    msg += &format!("; not a preset: {}", bad.join(", "));
                }
                self.status = msg;
            }
            PresetCmd::ExportLut => {
                let Some(d) = &self.dev else { return };
                let Some(img) = d.small.clone().or_else(|| d.img.clone()) else { return };
                let params = d.params.clone();
                let stem = self.records.iter().find(|r| r.id == d.id).and_then(|r| r.path.file_stem().map(|s| s.to_string_lossy().into_owned())).unwrap_or_else(|| "TSEVA".into());
                let Some(to) = rfd::FileDialog::new().set_title("Export as LUT").set_file_name(format!("{} look.cube", safe_name(&stem))).add_filter("3D LUT", &["cube"]).save_file() else { return };
                let title = to.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
                let cube = tseva_develop::bake_lut(&img.look, &params, 33);
                self.status = match std::fs::write(&to, cube.to_text(&title)) {
                    Ok(()) => format!("Saved the LUT to {}. Use it on Rec.709 footage; masks, local and detail settings aren't included", to.display()),
                    Err(e) => format!("Couldn't save the LUT: {e}"),
                };
            }
            PresetCmd::Export(folder, name) => {
                let Some(p) = self.presets().into_iter().find(|p| p.folder == folder && p.name == name) else { return };
                let Some(to) = rfd::FileDialog::new().set_title("Export preset").set_file_name(format!("{}.{PRESET_EXT}", safe_name(&p.name))).add_filter("TSEVA preset", &[PRESET_EXT]).save_file() else { return };
                self.status = match std::fs::write(&to, p.to_file_text()) {
                    Ok(()) => format!("Exported \"{}\" to {}", p.name, to.display()),
                    Err(e) => format!("Couldn't export the preset: {e}"),
                };
            }
            PresetCmd::ExportFolder(folder) => {
                let Some(dir) = rfd::FileDialog::new().set_title(format!("Export the {folder} presets to")).pick_folder() else { return };
                let list: Vec<Preset> = self.presets().into_iter().filter(|p| p.folder == folder).collect();
                let mut n = 0;
                for p in &list {
                    if std::fs::write(dir.join(format!("{}.{PRESET_EXT}", safe_name(&p.name))), p.to_file_text()).is_ok() {
                        n += 1;
                    }
                }
                self.status = format!("Exported {n} preset{} to {}", if n == 1 { "" } else { "s" }, dir.display());
            }
        }
    }

    /// Applies a preset to photos (each at its own ISO for an ISO-adaptive preset).
    pub(super) fn apply_preset(&mut self, p: &Preset, targets: &[i64]) -> usize {
        let isos: std::collections::HashMap<i64, f32> = self.records.iter().map(|r| (r.id, r.iso)).collect();
        self.apply_settings_with(&|id| p.settings_at(isos.get(&id).copied().unwrap_or(0.0)), &p.groups, targets)
    }

    /// Copies `groups` of `from` onto each photo of `targets`; undo with Ctrl+Z. The photo
    /// open in Edit changes live. Returns how many photos changed.
    pub(super) fn apply_settings(&mut self, from: &Params, groups: &[bool; GROUPS.len()], targets: &[i64]) -> usize {
        self.apply_settings_with(&|_| from.clone(), groups, targets)
    }

    /// Like [`Self::apply_settings`], with the settings to copy chosen per photo.
    pub(super) fn apply_settings_with(&mut self, from: &dyn Fn(i64) -> Params, groups: &[bool; GROUPS.len()], targets: &[i64]) -> usize {
        let mut changed = Vec::new();
        // Videos have no edit settings.
        let targets: Vec<i64> = targets.iter().copied().filter(|id| !self.is_video_id(*id)).collect();
        let targets = &targets[..];
        for id in targets {
            let before = self.params_of(*id);
            let mut p = before.clone();
            let from = from(*id);
            for (g, on) in groups.iter().enumerate() {
                if *on {
                    copy_group(g, &from, &mut p);
                }
            }
            if p == before {
                continue;
            }
            match &mut self.dev {
                Some(d) if d.id == *id => {
                    d.undo.push(std::mem::replace(&mut d.params, p));
                    d.redo.clear();
                    d.dirty = true;
                    d.before = false;
                }
                _ => {
                    let _ = self.catalog.set_edit_params(*id, &p.to_text());
                    changed.push((*id, before.to_text()));
                }
            }
        }
        let n = changed.len() + usize::from(self.dev.as_ref().is_some_and(|d| targets.contains(&d.id) && d.params != d.saved));
        self.commit_develop();
        if !changed.is_empty() {
            let ids: Vec<i64> = changed.iter().map(|c| c.0).collect();
            self.last_sync = Some(changed);
            self.refresh_edited_thumbs(&ids);
        }
        n
    }

    // ---------------------------------------------------------- History tab

    /// The History tab: Snapshots, then every step (newest on top). Click one to go back to it.
    pub(super) fn history_panel(&mut self, ui: &mut egui::Ui) {
        let Some(id) = self.dev.as_ref().map(|d| d.id) else { return };
        let mut snaps = load_snapshots(&self.catalog, id);
        let mut snaps_changed = false;
        let mut go_to: Option<Params> = None;
        let mut step_back: Option<usize> = None;
        let mut hovering: Option<Params> = None;
        let Some(d) = &mut self.dev else { return };

        if widgets::section(ui, "Snapshots", |ui| {
            if ui.small_button("New").on_hover_text("Keep the current settings under a name (Ctrl+N)").clicked() {
                snaps.push((format!("Snapshot {}", snaps.len() + 1), d.params.clone()));
                snaps_changed = true;
            }
        }) {
            if snaps.is_empty() {
                widgets::dim_text(ui, "A snapshot keeps this photo's settings so you can come back to them, or compare versions. Press New.");
            }
            let mut remove = None;
            let mut update = None;
            let editing_id = egui::Id::unique("snapshot_rename");
            let mut editing: Option<usize> = ui.data(|m| m.get_temp(editing_id));
            for (i, (name, p)) in snaps.iter_mut().enumerate() {
                if editing == Some(i) {
                    let r = ui.add(egui::TextEdit::singleline(name).desired_width(f32::INFINITY));
                    r.request_focus();
                    if r.lost_focus() {
                        editing = None;
                        snaps_changed = true;
                    }
                    continue;
                }
                let current = *p == d.params;
                let r = ui.add_sized([ui.available_width(), 24.0], egui::Button::selectable(current, name.as_str()));
                if r.hovered() && !current {
                    hovering = Some(p.clone());
                }
                if r.clicked() {
                    go_to = Some(p.clone());
                }
                if r.double_clicked() {
                    editing = Some(i);
                }
                r.context_menu(|ui| {
                    if ui.button("Update with Current Settings").clicked() {
                        update = Some(i);
                        ui.close();
                    }
                    if ui.button("Rename").clicked() {
                        editing = Some(i);
                        ui.close();
                    }
                    if ui.button("Delete").clicked() {
                        remove = Some(i);
                        ui.close();
                    }
                });
            }
            ui.data_mut(|m| match editing {
                Some(i) => {
                    m.insert_temp(editing_id, i);
                }
                None => m.remove::<usize>(editing_id),
            });
            if let Some(i) = update {
                snaps[i].1 = d.params.clone();
                snaps_changed = true;
            }
            if let Some(i) = remove {
                snaps.remove(i);
                snaps_changed = true;
            }
        }
        if widgets::section(ui, "History", |ui| {
            if ui.small_button("Clear").on_hover_text("Forget the steps (the settings stay)").clicked() {
                d.undo.clear();
                d.redo.clear();
            }
        }) {
            // Redo steps (undone, still there until the next change) show dimmed above.
            let mut states: Vec<&Params> = d.undo.iter().collect();
            states.push(&d.params);
            let redo: Vec<&Params> = d.redo.iter().rev().collect();
            for (k, p) in redo.iter().enumerate().rev() {
                let prev = if k == 0 { &d.params } else { redo[k - 1] };
                let r = ui.add_sized([ui.available_width(), 22.0], egui::Button::selectable(false, RichText::new(change_label(prev, p)).color(theme::text_dim())));
                if r.clicked() {
                    go_to = Some((*p).clone());
                }
            }
            for i in (0..states.len()).rev() {
                let label = if i == 0 { "Opened".to_string() } else { change_label(states[i - 1], states[i]) };
                let current = i == states.len() - 1;
                let r = ui.add_sized([ui.available_width(), 22.0], egui::Button::selectable(current, label));
                if r.hovered() && !current {
                    hovering = Some(states[i].clone());
                }
                if r.clicked() && !current {
                    step_back = Some(states.len() - 1 - i);
                }
            }
            ui.add_space(6.0);
            widgets::dim_text(ui, "Hover a step to preview it, click to go back to it.");
        }
        hover_preview(d, hovering);
        if let Some(n) = step_back {
            d.preview = None;
            for _ in 0..n {
                if let Some(p) = d.undo.pop() {
                    d.redo.push(std::mem::replace(&mut d.params, p));
                }
            }
            d.dirty = true;
            self.commit_develop();
        } else if let Some(p) = go_to {
            d.preview = None;
            if p != d.params {
                d.undo.push(std::mem::replace(&mut d.params, p));
                d.redo.clear();
                d.dirty = true;
            }
            self.commit_develop();
        }
        if snaps_changed {
            save_snapshots(&self.catalog, id, &snaps);
        }
    }

    /// Ctrl+N in Edit.
    pub(super) fn new_snapshot(&mut self) {
        let Some(d) = &self.dev else { return };
        let mut snaps = load_snapshots(&self.catalog, d.id);
        snaps.push((format!("Snapshot {}", snaps.len() + 1), d.params.clone()));
        save_snapshots(&self.catalog, d.id, &snaps);
        self.status = format!("Saved Snapshot {}", snaps.len());
    }

    // ---------------------------------------------------------- virtual copies

    /// Ctrl+': another version of the selected photo, starting from its current settings.
    pub(super) fn create_virtual_copy(&mut self) {
        let Some(id) = self.selected else { return };
        self.commit_develop();
        let params = self.params_of(id).to_text();
        match self.catalog.create_virtual_copy(id, &params) {
            Ok(new) => {
                self.reload_records();
                if let Some(&pos) = self.pos_of.get(&new) {
                    self.select_pos(pos);
                }
                self.refresh_edited_thumbs(&[new]);
                self.status = "Made a virtual copy: edit it without changing the original".into();
            }
            Err(e) => self.status = format!("Couldn't make a copy: {e}"),
        }
    }

    pub(super) fn remove_virtual_copy(&mut self, id: i64) {
        if id >= 0 {
            return;
        }
        if self.dev.as_ref().is_some_and(|d| d.id == id) {
            self.dev = None;
        }
        let pos = self.pos_of.get(&id).copied().unwrap_or(0);
        let _ = self.catalog.remove_virtual_copy(id);
        self.edited_thumbs.remove(&id);
        if self.selected == Some(id) {
            self.selected = None;
        }
        self.reload_records();
        self.select_pos(pos.saturating_sub(1));
        self.status = "Removed the virtual copy".into();
    }

    // ---------------------------------------------------------- reference view

    /// Shift+R: shows the reference photo beside the one being edited (set it with a
    /// right-click in the filmstrip; at first it's the photo edited before this one).
    pub(super) fn toggle_reference(&mut self) {
        if self.reference.take().is_some() {
            return;
        }
        let cur = self.dev.as_ref().map(|d| d.id);
        let id = self.reference_id.or(self.last_edit.as_ref().map(|e| e.0)).filter(|id| Some(*id) != cur);
        match id {
            Some(id) => self.set_reference(id),
            None => self.status = "Right-click a photo in the filmstrip and choose Set as Reference".into(),
        }
    }

    pub(super) fn set_reference(&mut self, id: i64) {
        let Some(r) = self.records.iter().find(|r| r.id == id) else { return };
        self.reference_id = Some(id);
        let (path, params, ctx) = (r.path.clone(), self.params_of(id), self.egui_ctx.clone());
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            let img = tseva_develop::load(&path, 1600).ok().map(|img| {
                let (w, h) = tseva_develop::output_size(&img, &params);
                let mut buf = vec![0u8; (w * h * 4) as usize];
                tseva_develop::render(&img, &params, &mut buf);
                ColorImage::from_rgba_unmultiplied([w as usize, h as usize], &tseva_develop::display::convert_rgba(&buf))
            });
            let _ = tx.send(img);
            ctx.request_repaint();
        });
        self.reference = Some(Reference { id, tex: None, rx: Some(rx) });
    }

    /// Draws the reference photo in `area` (the left half of the Edit view).
    pub(super) fn reference_view(&mut self, ui: &mut egui::Ui, area: Rect) {
        let name = self.reference.as_ref().and_then(|r| self.records.iter().find(|x| x.id == r.id)).map(|r| r.file_name.clone()).unwrap_or_default();
        let Some(rf) = &mut self.reference else { return };
        if let Some(rx) = &rf.rx {
            if let Ok(img) = rx.try_recv() {
                rf.rx = None;
                rf.tex = img.map(|c| ui.ctx().load_texture(format!("reference-{}", rf.id), c, TextureOptions::LINEAR));
            }
        }
        let p = ui.painter_at(area);
        match &rf.tex {
            Some(t) => {
                let r = fit(t.resolution_vec2(), area.shrink(8.0));
                p.image(t.id(), r, UV, Color32::WHITE);
            }
            None if rf.rx.is_some() => {
                p.text(area.center(), egui::Align2::CENTER_CENTER, "Loading…", FontId::proportional(13.0), theme::text_dim());
            }
            None => {
                p.text(area.center(), egui::Align2::CENTER_CENTER, "Can't open the reference photo", FontId::proportional(13.0), theme::text_dim());
            }
        }
        pill(&p, area.left_top() + vec2(14.0, 14.0), false, &format!("Reference  ·  {name}"), Color32::from_black_alpha(170));
        p.line_segment([area.right_top(), area.right_bottom()], egui::Stroke::new(1.0, theme::separator()));
    }
}

/// Shows `p` on the photo while hovering (None = back to the real settings).
fn hover_preview(d: &mut super::develop::DevState, p: Option<Params>) {
    if d.preview != p {
        d.preview = p;
        d.dirty = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A .lumenpreset keeps its ISO versions; Lightroom .xmp presets import with the groups
    /// they set and a count of what was skipped.
    #[test]
    fn film_presets_use_only_real_settings() {
        for (name, note, text) in FILM.iter().chain(STOCKS.iter()) {
            assert!(!note.is_empty(), "{name}");
            for kv in text.split(';') {
                assert!(Params::from_text(kv) != Params::default(), "{name}: '{kv}' changes nothing");
            }
        }
        assert_eq!(builtin().iter().filter(|p| p.folder == "Film Simulations").count(), FILM.len());
    }

    #[test]
    fn preset_files() {
        let mut lo = Params::default();
        *lo.look.get_mut("nr.lum").unwrap() = 5.0;
        let mut hi = Params::default();
        *hi.look.get_mut("nr.lum").unwrap() = 45.0;
        let mut groups = [false; GROUPS.len()];
        groups[19] = true;
        let p = Preset { name: "NR".into(), folder: "My Presets", groups, params: lo.clone(), file: None, iso: 100.0, versions: vec![(100.0, lo), (6400.0, hi)], note: "" };
        let back = Preset::from_file_text(&p.to_file_text(), None).unwrap();
        assert_eq!((back.name.as_str(), back.groups, back.iso, back.versions.len()), ("NR", groups, 100.0, 2));
        assert!(back.adaptive());
        let mid = back.apply_iso(&Params::default(), 800.0);
        assert!((mid.look.get("nr.lum") - 25.0).abs() < 0.01);
        // Exposure is outside the preset's groups: untouched.
        let base = Params { exposure: 1.0, ..Params::default() };
        assert_eq!(back.apply_iso(&base, 800.0).exposure, 1.0);

        let dir = std::env::temp_dir().join(format!("tseva-presets-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let xmp = dir.join("Look.xmp");
        std::fs::write(&xmp, r#"<rdf:Description xmlns:crs="x" crs:Exposure2012="+0.30" crs:Sharpness="60" crs:CameraProfile="Adobe Color"/>"#).unwrap();
        let (list, skipped, bad) = read_preset_files(&[xmp]);
        assert_eq!((list.len(), skipped, bad.len()), (1, 1, 0));
        assert_eq!(list[0].name, "Look");
        assert!(list[0].groups[3] && list[0].groups[19] && !list[0].groups[4]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
