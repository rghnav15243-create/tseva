//! Match Look: one photo's edit carried to others from the same shoot, adapted to each.
//!
//! Copying settings gives every photo the same Exposure and Temperature *offsets*, so a frame
//! shot at a different shutter speed, or one where the camera's auto white balance drifted,
//! comes out brighter, darker or another colour than the one you edited. Here the edit is
//! copied, then:
//! - Exposure is corrected by the difference in the camera's own exposure (shutter,
//!   aperture, ISO), like Lightroom's Match Total Exposures. This doesn't depend on what's
//!   in the frame (a white wall or a dark suit doesn't fool it).
//! - Temperature is set so the photo gets the reference's white balance in Kelvin, whatever
//!   the camera chose for it.
//! - Without camera data (a JPEG, a scan), both fall back to matching the rendered result's
//!   brightness and neutral colour with small renders.

use crate::{output_size, render, Linear, Params};

/// A photo's exposure as the camera recorded it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Exposure {
    /// Seconds.
    pub shutter: f32,
    /// f-number.
    pub aperture: f32,
    pub iso: f32,
}

impl Exposure {
    /// log2 of the light this photo gathered relative to `other` (+1 = one stop more).
    pub fn stops_over(&self, other: &Exposure) -> Option<f32> {
        let ok = |e: &Exposure| e.shutter > 0.0 && e.aperture > 0.0 && e.iso > 0.0;
        (ok(self) && ok(other)).then(|| ((self.shutter / other.shutter) * (self.iso / other.iso) * (other.aperture / self.aperture).powi(2)).log2())
    }
}

/// `p` (the reference's edit already copied onto a photo) adapted to `img`: see the module
/// notes. `reference` is the edited photo, `ref_p` its settings; `exp` the two photos'
/// camera exposures (target, reference) when known.
pub fn adapt(reference: &Linear, ref_p: &Params, img: &Linear, mut p: Params, exp: Option<(Exposure, Exposure)>) -> Params {
    // Camera data decides only within the same light: a few stops of exposure change and a
    // modest white-balance move. Past that (indoors vs. daylight) the scene changed, and the
    // rendered look is matched instead.
    let stops = exp.and_then(|(t, r)| t.stops_over(&r)).filter(|s| s.abs() <= 2.0);
    let shift = match (img.wb_delta, reference.wb_delta) {
        (Some(t), Some(r)) => Some(-160.0 * (t - r)).filter(|d: &f32| d.abs() <= 40.0),
        _ => None,
    };
    let wb = shift.is_some();
    if let Some(d) = shift {
        p.temp = (ref_p.temp + d).clamp(-100.0, 100.0).round();
    }
    if let (Some(s), true) = (stops, wb) {
        p.exposure = ((ref_p.exposure - s).clamp(-5.0, 5.0) * 100.0).round() / 100.0;
        return p;
    }
    // Missing camera data: match the rendered look for whatever isn't known.
    let goal = look_stats(reference, ref_p);
    let m = match_to(img, p.clone(), goal);
    if let Some(s) = stops {
        p.exposure = ((ref_p.exposure - s).clamp(-5.0, 5.0) * 100.0).round() / 100.0;
    } else {
        p.exposure = m.exposure;
    }
    if !wb {
        p.temp = m.temp;
        p.tint = m.tint;
    }
    p
}

/// What is compared between the reference and each photo, on the rendered result.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LookStats {
    /// Mean log2 luminance of the middle 90% of tones (the photo's overall brightness).
    pub key: f32,
    /// log2(blue / red) of the near-neutral tones (warm < 0 < cool).
    pub temp: f32,
    /// log2(green / magenta) of the near-neutral tones.
    pub tint: f32,
}

/// Brightness and neutral colour of `p` rendered on `img` (geometry ignored).
pub fn look_stats(img: &Linear, p: &Params) -> LookStats {
    let mut q = p.clone();
    // Crop and rotation don't change the look; measure the whole frame.
    let d = Params::default();
    (q.crop_l, q.crop_t, q.crop_r, q.crop_b, q.angle, q.rot90) = (d.crop_l, d.crop_t, d.crop_r, d.crop_b, d.angle, d.rot90);
    let (w, h) = output_size(img, &q);
    let mut px = vec![0u8; (w * h * 4) as usize];
    render(img, &q, &mut px);
    stats_of(&px)
}

fn lin(v: u8) -> f32 {
    let c = v as f32 / 255.0;
    if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
}

/// Stats of an RGBA8 sRGB picture.
pub fn stats_of(px: &[u8]) -> LookStats {
    let mut lums: Vec<f32> = Vec::with_capacity(px.len() / 4);
    let mut cols: Vec<[f32; 3]> = Vec::with_capacity(px.len() / 4);
    for c in px.chunks_exact(4) {
        let l = [lin(c[0]), lin(c[1]), lin(c[2])];
        let y = 0.2126 * l[0] + 0.7152 * l[1] + 0.0722 * l[2];
        lums.push(y);
        cols.push(l);
    }
    let mut sorted = lums.clone();
    sorted.sort_by(f32::total_cmp);
    let n = sorted.len().max(1);
    let (lo, hi) = (sorted[n / 20], sorted[(n * 19 / 20).min(n - 1)]);
    let (mut sum, mut cnt) = (0f64, 0usize);
    for &y in &sorted[n / 20..(n * 19 / 20).max(n / 20 + 1).min(n)] {
        sum += (y.max(1e-4) as f64).log2();
        cnt += 1;
    }
    let key = (sum / cnt.max(1) as f64) as f32;
    // Neutral colour: tones that aren't clipped or near black and aren't strongly coloured,
    // weighted toward the greyest.
    let (mut tb, mut tg, mut wsum) = (0f64, 0f64, 0f64);
    for (y, l) in lums.iter().zip(&cols) {
        if *y < lo.max(0.01) || *y > hi.min(0.9) {
            continue;
        }
        let mx = l[0].max(l[1]).max(l[2]);
        let mn = l[0].min(l[1]).min(l[2]);
        let sat = if mx > 0.0 { (mx - mn) / mx } else { 1.0 };
        if sat > 0.35 {
            continue;
        }
        let w = (1.0 - sat / 0.35) as f64;
        let (r, g, b) = (l[0].max(1e-4), l[1].max(1e-4), l[2].max(1e-4));
        tb += w * (b / r).log2() as f64;
        tg += w * (g / (r * b).sqrt()).log2() as f64;
        wsum += w;
    }
    let (temp, tint) = if wsum > 1e-6 { ((tb / wsum) as f32, (tg / wsum) as f32) } else { (0.0, 0.0) };
    LookStats { key, temp, tint }
}

/// `p` (the reference's edit already copied onto a photo) with Exposure, Temperature and Tint
/// tuned so `img` rendered with it matches `goal` (the reference's [`look_stats`]).
/// Changes are bounded: ±3 EV and moderate white-balance moves, so an odd photo (a black
/// wall, a red room) can't be pushed far off.
pub fn match_to(img: &Linear, mut p: Params, goal: LookStats) -> Params {
    let (e0, t0, n0) = (p.exposure, p.temp, p.tint);
    for _ in 0..3 {
        let s = look_stats(img, &p);
        // How the measures respond to each slider here (one small step each).
        let mut pe = p.clone();
        pe.exposure += 0.25;
        let de = (look_stats(img, &pe).key - s.key) / 0.25;
        let mut pt = p.clone();
        pt.temp += 4.0;
        let dt = (look_stats(img, &pt).temp - s.temp) / 4.0;
        let mut pn = p.clone();
        pn.tint += 4.0;
        let dn = (look_stats(img, &pn).tint - s.tint) / 4.0;
        let step = |gap: f32, slope: f32| if slope.abs() > 1e-4 { gap / slope } else { 0.0 };
        p.exposure = (p.exposure + step(goal.key - s.key, de)).clamp(e0 - 3.0, e0 + 3.0);
        p.temp = (p.temp + step(goal.temp - s.temp, dt)).clamp(t0 - 30.0, t0 + 30.0);
        p.tint = (p.tint + step(goal.tint - s.tint, dn)).clamp(n0 - 20.0, n0 + 20.0);
        let after = look_stats(img, &p);
        if (after.key - goal.key).abs() < 0.03 && (after.temp - goal.temp).abs() < 0.01 && (after.tint - goal.tint).abs() < 0.01 {
            break;
        }
    }
    // Sliders show whole steps; keep exposure to two decimals.
    p.exposure = (p.exposure * 100.0).round() / 100.0;
    p.temp = p.temp.round();
    p.tint = p.tint.round();
    p
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::CameraLook;

    /// A test scene: grey card, skin-ish and blue patches, under `light` (per channel) at `ev`.
    fn scene(light: [f32; 3], ev: f32) -> Linear {
        let (w, h) = (96usize, 64usize);
        let mut data = Vec::with_capacity(w * h * 3);
        for y in 0..h {
            for x in 0..w {
                let base = match (x * 3 / w, y * 2 / h) {
                    (0, _) => [0.18, 0.18, 0.18],
                    (1, 0) => [0.45, 0.3, 0.22],
                    (1, _) => [0.08, 0.08, 0.08],
                    _ => [0.12, 0.2, 0.4],
                };
                let k = 2f32.powf(ev) * (0.9 + 0.2 * (x as f32 / w as f32));
                data.extend((0..3).map(|c| base[c] * light[c] * k));
            }
        }
        Linear::new(w as u32, h as u32, data, CameraLook::model())
    }

    #[test]
    fn darker_frame_is_brought_up_to_the_reference() {
        let edit = Params::from_text("exposure=0.3;contrast=15;vibrance=10");
        let goal = look_stats(&scene([1.0; 3], 0.0), &edit);
        let dark = scene([1.0; 3], -1.0);
        let copied = look_stats(&dark, &edit);
        assert!(goal.key - copied.key > 0.5, "plain copy stays darker: {goal:?} vs {copied:?}");
        let m = match_to(&dark, edit.clone(), goal);
        let got = look_stats(&dark, &m);
        assert!((got.key - goal.key).abs() < 0.08, "matched brightness: {got:?} vs {goal:?}, exposure {}", m.exposure);
        assert!(m.exposure > edit.exposure + 0.6 && m.exposure < edit.exposure + 1.4, "about +1 EV: {}", m.exposure);
        assert_eq!(m.contrast, edit.contrast, "the rest of the edit is kept");
    }

    #[test]
    fn warmer_light_is_neutralised_toward_the_reference() {
        let edit = Params::from_text("contrast=10");
        let goal = look_stats(&scene([1.0; 3], 0.0), &edit);
        let warm = scene([1.15, 1.0, 0.8], 0.0);
        let before = look_stats(&warm, &edit);
        let m = match_to(&warm, edit, goal);
        let after = look_stats(&warm, &m);
        assert!((after.temp - goal.temp).abs() < (before.temp - goal.temp).abs() * 0.5, "closer in colour: {before:?} -> {after:?}, goal {goal:?}, temp {}", m.temp);
    }

    #[test]
    fn camera_exposure_and_kelvin_are_matched_whatever_the_content() {
        let edit = Params::from_text("exposure=0.3;temp=6;contrast=10");
        let mut reference = scene([1.0; 3], 0.0);
        reference.wb_delta = Some(0.2);
        // The same light, shot one stop faster, with the camera's auto white balance warmer.
        let mut img = scene([1.0; 3], -1.0);
        img.wb_delta = Some(0.25);
        let r = Exposure { shutter: 1.0 / 80.0, aperture: 2.0, iso: 160.0 };
        let t = Exposure { shutter: 1.0 / 160.0, ..r };
        let m = adapt(&reference, &edit, &img, edit.clone(), Some((t, r)));
        assert!((m.exposure - 1.3).abs() < 0.01, "one stop up: {}", m.exposure);
        assert_eq!(m.temp, (6.0f32 - 160.0 * 0.05).round(), "same Kelvin as the reference");
        assert_eq!(m.contrast, 10.0);
        // Seven stops apart is other light: the camera numbers aren't used.
        let far = Exposure { shutter: 1.0 / 2000.0, aperture: 1.4, iso: 100.0 };
        let m2 = adapt(&reference, &edit, &img, edit.clone(), Some((far, r)));
        assert!(m2.exposure < 3.0, "not pushed by the camera math: {}", m2.exposure);
        let k = |img: &Linear, t: f32| crate::kelvin(img, t).unwrap();
        assert!((k(&img, m.temp) - k(&reference, edit.temp)).abs() < 60.0, "{} K vs {} K", k(&img, m.temp), k(&reference, edit.temp));
    }

    #[test]
    fn same_photo_needs_no_change() {
        let edit = Params::from_text("exposure=0.5;temp=5");
        let img = scene([1.0; 3], 0.0);
        let m = match_to(&img, edit.clone(), look_stats(&img, &edit));
        assert!((m.exposure - edit.exposure).abs() <= 0.02 && (m.temp - edit.temp).abs() <= 1.0, "{} {}", m.exposure, m.temp);
    }
}
