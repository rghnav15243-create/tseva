//! Quality check of a magnet: enough pixels for the size, sharp, not too dark, faces not cut
//! off, a frame, the file there, no duplicates. Pure functions on what the background
//! measuring found, so they cost nothing per frame.

use super::engine::Analysis;
use super::project::{Crop, Magnet, Settings};
use super::render::{orient_box, turned_dims, window};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Level {
    Warn,
    Error,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Fix {
    FitFace,
    ApplyFrame,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Warning {
    /// Stable name, used to remember "Ignore".
    pub key: &'static str,
    pub level: Level,
    pub text: String,
    pub fix: Option<Fix>,
}

pub const DPI_WARN: f32 = 200.0;
pub const DPI_ERROR: f32 = 150.0;
/// Detail score (Laplacian variance of the culling code) below which a photo looks soft.
pub const BLUR_DETAIL: f32 = 12.0;
pub const DARK_LUMA: f32 = 0.12;
/// More than this share of blown out pixels is a warning.
pub const CLIP_WARN: f32 = 0.03;

pub struct Inputs<'a> {
    pub magnet: &'a Magnet,
    pub settings: &'a Settings,
    pub analysis: Option<&'a Analysis>,
    /// Photo area on the magnet, mm: x, y, w, h.
    pub area: (f32, f32, f32, f32),
    pub has_frame: bool,
    pub unreadable: bool,
    pub duplicate: bool,
}

/// Effective resolution of the photo in its area, in dots per inch.
pub fn effective_dpi(a: &Analysis, crop: &Crop, area: (f32, f32, f32, f32)) -> f32 {
    let (iw, ih) = turned_dims(a.full.0, a.full.1, crop);
    let (_, _, vw, _) = window(iw as f32, ih as f32, area.2, area.3, crop);
    let shown_mm = if crop.fit && !crop.stretch {
        let s = (area.2 / iw.max(1) as f32).min(area.3 / ih.max(1) as f32);
        iw as f32 * s
    } else {
        area.2
    };
    vw * iw as f32 / (shown_mm / 25.4).max(0.1)
}

pub fn check(i: &Inputs) -> Vec<Warning> {
    let mut v = Vec::new();
    let m = i.magnet;
    if i.unreadable {
        v.push(Warning { key: "missing", level: Level::Error, text: "The photo is missing or cannot be read".into(), fix: None });
    }
    if !i.has_frame {
        v.push(Warning { key: "noframe", level: Level::Warn, text: "No frame".into(), fix: Some(Fix::ApplyFrame) });
    }
    if i.duplicate {
        v.push(Warning { key: "duplicate", level: Level::Warn, text: "The same photo is in the project more than once".into(), fix: None });
    }
    if let Some(a) = i.analysis {
        let dpi = effective_dpi(a, &m.crop, i.area);
        if dpi < DPI_ERROR {
            v.push(Warning { key: "dpi", level: Level::Error, text: format!("Too few pixels: {dpi:.0} DPI at this size (150 needed)"), fix: None });
        } else if dpi < DPI_WARN {
            v.push(Warning { key: "dpi", level: Level::Warn, text: format!("Low resolution: {dpi:.0} DPI (200 or more is best)"), fix: None });
        }
        if a.detail < BLUR_DETAIL {
            v.push(Warning { key: "blur", level: Level::Warn, text: "The photo looks blurry".into(), fix: None });
        }
        if a.clipped > CLIP_WARN {
            v.push(Warning { key: "clip", level: Level::Warn, text: format!("Highlights are blown out ({:.0}% of the picture is pure white)", a.clipped * 100.0), fix: None });
        }
        if a.luma < DARK_LUMA {
            v.push(Warning { key: "dark", level: Level::Warn, text: "The photo is very dark".into(), fix: None });
        }
        if a.faces_known {
            match face_state(a, &m.crop, i.settings, i.area) {
                FaceState::Cut => v.push(Warning { key: "face", level: Level::Error, text: "A face is cut off by the edge".into(), fix: Some(Fix::FitFace) }),
                FaceState::Near => v.push(Warning { key: "face", level: Level::Warn, text: "A face is outside the safe area".into(), fix: Some(Fix::FitFace) }),
                FaceState::Fine => {}
            }
        }
    }
    v.retain(|w| !m.ignored.iter().any(|k| k == w.key));
    v
}

/// Magnets in the queue that come from one burst: the guest probably wants only one.
/// Returns the groups (burst id, uids) with more than one queued magnet.
pub fn queued_bursts(magnets: &[&Magnet]) -> Vec<(u32, Vec<u64>)> {
    let mut v: Vec<(u32, Vec<u64>)> = Vec::new();
    for m in magnets.iter().filter(|m| m.burst != 0) {
        match v.iter_mut().find(|g| g.0 == m.burst) {
            Some(g) => g.1.push(m.uid),
            None => v.push((m.burst, vec![m.uid])),
        }
    }
    v.retain(|g| g.1.len() > 1);
    v
}

/// The magnet size does not fit the paper (or the printer's role): a message, or `None`.
pub fn paper_problem(size: (f32, f32), paper: &str, usable: (f32, f32), role_size: Option<(f32, f32)>) -> Option<String> {
    let (w, h) = (size.0.min(size.1), size.0.max(size.1));
    let (pw, ph) = (usable.0.min(usable.1), usable.0.max(usable.1));
    if w > pw + 0.01 || h > ph + 0.01 {
        return Some(format!("{:.1} x {:.1} cm does not fit on {paper}", w / 10.0, h / 10.0));
    }
    if let Some((rw, rh)) = role_size.filter(|r| r.0 > 0.0) {
        let (rw, rh) = (rw.min(rh), rw.max(rh));
        if (rw - w).abs() > 1.5 || (rh - h).abs() > 1.5 {
            return Some(format!("The printer is set up for {:.1} x {:.1} cm, not {:.1} x {:.1} cm", rw / 10.0, rh / 10.0, w / 10.0, h / 10.0));
        }
    }
    None
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FaceState {
    Fine,
    Near,
    Cut,
}

pub fn face_state(a: &Analysis, crop: &Crop, s: &Settings, area: (f32, f32, f32, f32)) -> FaceState {
    let (mw, mh) = s.size();
    let (iw, ih) = turned_dims(a.full.0.max(1), a.full.1.max(1), crop);
    let (cx, cy, vw, vh) = window(iw as f32, ih as f32, area.2, area.3, crop);
    let mut state = FaceState::Fine;
    for f in &a.faces {
        let b = orient_box(*f, crop);
        // Face box on the magnet, mm.
        let x0 = area.0 + (b[0] - (cx - vw / 2.0)) / vw * area.2;
        let x1 = area.0 + (b[0] + b[2] - (cx - vw / 2.0)) / vw * area.2;
        let y0 = area.1 + (b[1] - (cy - vh / 2.0)) / vh * area.3;
        let y1 = area.1 + (b[1] + b[3] - (cy - vh / 2.0)) / vh * area.3;
        let (l, r, t, bt) = (x0.max(area.0), x1.min(area.0 + area.2), y0.max(area.1), y1.min(area.1 + area.3));
        let visible = ((r - l).max(0.0) * (bt - t).max(0.0)) / ((x1 - x0) * (y1 - y0)).max(1e-3);
        if visible < 0.05 {
            continue; // not in the picture at all
        }
        if x0 < area.0 - 0.01 || x1 > area.0 + area.2 + 0.01 || y0 < area.1 - 0.01 || y1 > area.1 + area.3 + 0.01 || x0 < 0.0 || y0 < 0.0 || x1 > mw || y1 > mh {
            return FaceState::Cut;
        }
        if x0 < s.safe || y0 < s.safe || x1 > mw - s.safe || y1 > mh - s.safe {
            state = FaceState::Near;
        }
    }
    state
}

/// The crop that centres the faces (all of them if they fit), else the middle of the photo.
pub fn auto_crop(a: Option<&Analysis>, current: &Crop, area: (f32, f32, f32, f32)) -> Crop {
    let mut c = Crop { auto: true, zoom: 1.0, fit: false, cx: 0.5, cy: 0.5, ..*current };
    let Some(a) = a.filter(|a| !a.faces.is_empty()) else { return c };
    // Union of the faces in the turned photo, a little extra on top for hair.
    let boxes: Vec<[f32; 4]> = a.faces.iter().map(|f| orient_box(*f, &c)).collect();
    let x0 = boxes.iter().map(|b| b[0]).fold(1.0, f32::min);
    let x1 = boxes.iter().map(|b| b[0] + b[2]).fold(0.0, f32::max);
    let y0 = boxes.iter().map(|b| b[1] - 0.35 * b[3]).fold(1.0, f32::min).max(0.0);
    let y1 = boxes.iter().map(|b| b[1] + 1.2 * b[3]).fold(0.0, f32::max).min(1.0);
    // Head and shoulders: look a little below the faces.
    c.cx = (x0 + x1) / 2.0;
    c.cy = (y0 + y1) / 2.0;
    let _ = area;
    c
}

#[cfg(test)]
mod tests {
    use super::*;

    fn analysis(faces: Vec<[f32; 4]>) -> Analysis {
        Analysis { faces, faces_known: true, detail: 500.0, luma: 0.4, full: (6000, 4000), clipped: 0.0 }
    }

    #[test]
    fn face_in_the_middle_is_fine_and_at_the_edge_is_cut() {
        let s = Settings::default();
        let area = (0.0, 0.0, 50.0, 70.0);
        let crop = Crop::default();
        assert_eq!(face_state(&analysis(vec![[0.45, 0.4, 0.1, 0.15]]), &crop, &s, area), FaceState::Fine);
        // A face at the left edge of the photo is outside the 5:7 window.
        assert_eq!(face_state(&analysis(vec![[0.2, 0.4, 0.1, 0.15]]), &crop, &s, area), FaceState::Cut);
    }

    #[test]
    fn auto_crop_moves_to_the_faces_and_fixes_the_cut() {
        let s = Settings::default();
        let area = (0.0, 0.0, 50.0, 70.0);
        let a = analysis(vec![[0.2, 0.3, 0.1, 0.15]]);
        let c = auto_crop(Some(&a), &Crop::default(), area);
        assert!(c.cx < 0.3);
        assert_eq!(face_state(&a, &c, &s, area), FaceState::Fine);
    }

    #[test]
    fn blown_highlights_and_bursts_and_paper() {
        let m = Magnet::default();
        let s = Settings::default();
        let mut a = analysis(vec![]);
        a.clipped = 0.2;
        let w = check(&Inputs { magnet: &m, settings: &s, analysis: Some(&a), area: (0.0, 0.0, 50.0, 70.0), has_frame: true, unreadable: false, duplicate: false });
        assert!(w.iter().any(|w| w.key == "clip"));
        a.clipped = 0.01;
        assert!(!check(&Inputs { magnet: &m, settings: &s, analysis: Some(&a), area: (0.0, 0.0, 50.0, 70.0), has_frame: true, unreadable: false, duplicate: false }).iter().any(|w| w.key == "clip"));
        let (a1, b1, c1) = (Magnet { uid: 1, burst: 5, ..Default::default() }, Magnet { uid: 2, burst: 5, ..Default::default() }, Magnet { uid: 3, burst: 6, ..Default::default() });
        let g = queued_bursts(&[&a1, &b1, &c1]);
        assert_eq!(g, vec![(5, vec![1, 2])]);
        assert!(paper_problem((74.0, 105.0), "A4", (200.0, 287.0), None).is_none());
        assert!(paper_problem((74.0, 105.0), "10x15", (60.0, 90.0), None).is_some());
        assert!(paper_problem((74.0, 105.0), "A4", (200.0, 287.0), Some((50.0, 50.0))).is_some());
    }

    #[test]
    fn resolution_warning() {
        let m = Magnet::default();
        let s = Settings::default();
        let mut a = analysis(vec![]);
        a.full = (500, 330);
        let w = check(&Inputs { magnet: &m, settings: &s, analysis: Some(&a), area: (0.0, 0.0, 50.0, 70.0), has_frame: true, unreadable: false, duplicate: false });
        assert!(w.iter().any(|w| w.key == "dpi" && w.level == Level::Error), "{w:?}");
    }
}
