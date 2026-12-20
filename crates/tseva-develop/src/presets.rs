//! Preset helpers that don't depend on the app: ISO-adaptive presets (settings blended by
//! the photo's ISO on a log scale, like Lightroom's) and reading Lightroom `.xmp` presets.

use crate::{Curve, Params, LOOK_NAMES};

/// Settings that are choices, not amounts: never blended, the nearer version wins.
const DISCRETE: [&str; 6] = ["profile", "bw", "rot90", "flip", "no_constrain", "lens.profile"];

/// `a` blended towards `b` by `t` (0 = a, 1 = b). Numbers are interpolated; curves, masks,
/// spots and on/off choices come from whichever is nearer.
pub fn lerp_params(a: &Params, b: &Params, t: f32) -> Params {
    let t = t.clamp(0.0, 1.0);
    let near = if t < 0.5 { a } else { b };
    let mut out = near.clone();
    for ((name, va), (_, vb)) in a.scalars().into_iter().zip(b.scalars()) {
        if DISCRETE.contains(&name.as_str()) {
            continue;
        }
        if let Some(v) = out.scalar_mut(&name) {
            *v = va + (vb - va) * t;
        }
    }
    for i in 0..LOOK_NAMES.len() {
        out.look.0[i] = a.look.0[i] + (b.look.0[i] - a.look.0[i]) * t;
    }
    out
}

/// The settings for a photo at `iso`, from versions made at different ISOs: between two
/// versions, blended on a log scale (ISO 400 is halfway between 100 and 1600); outside them,
/// the nearest version. `None` when there are no versions.
pub fn params_for_iso(versions: &[(f32, Params)], iso: f32) -> Option<Params> {
    let mut v: Vec<&(f32, Params)> = versions.iter().filter(|(i, _)| *i > 0.0).collect();
    v.sort_by(|a, b| a.0.total_cmp(&b.0));
    let (first, last) = (v.first()?, v.last()?);
    if iso <= first.0 || v.len() == 1 || iso <= 0.0 {
        return Some(first.1.clone());
    }
    if iso >= last.0 {
        return Some(last.1.clone());
    }
    let i = v.partition_point(|x| x.0 <= iso).clamp(1, v.len() - 1);
    let (lo, hi) = (v[i - 1], v[i]);
    let t = (iso.ln() - lo.0.ln()) / (hi.0.ln() - lo.0.ln()).max(1e-6);
    Some(lerp_params(&lo.1, &hi.1, t))
}

/// A Lightroom preset read from its `.xmp` file.
#[derive(Debug, Clone)]
pub struct LrPreset {
    pub name: String,
    pub params: Params,
    /// TSEVA setting names the preset sets (as in [`Params::to_text`]).
    pub keys: Vec<String>,
    /// Lightroom settings with no TSEVA equivalent, left out.
    pub skipped: usize,
}

/// Lightroom name → (TSEVA name, scale).
const LR_MAP: &[(&str, &str, f32)] = &[
    ("Exposure2012", "exposure", 1.0),
    ("Contrast2012", "contrast", 1.0),
    ("Highlights2012", "highlights", 1.0),
    ("Shadows2012", "shadows", 1.0),
    ("Whites2012", "whites", 1.0),
    ("Blacks2012", "blacks", 1.0),
    ("Texture", "texture", 1.0),
    ("Clarity2012", "clarity", 1.0),
    ("Dehaze", "dehaze", 1.0),
    ("Vibrance", "vibrance", 1.0),
    ("Saturation", "saturation", 1.0),
    ("IncrementalTemperature", "temp", 1.0),
    ("IncrementalTint", "tint", 1.0),
    ("Sharpness", "sharp.amount", 1.0),
    ("SharpenRadius", "sharp.radius", 1.0),
    ("SharpenDetail", "sharp.detail", 1.0),
    ("SharpenEdgeMasking", "sharp.masking", 1.0),
    ("LuminanceSmoothing", "nr.lum", 1.0),
    ("LuminanceNoiseReductionDetail", "nr.lum_detail", 1.0),
    ("ColorNoiseReduction", "nr.color", 1.0),
    ("ColorNoiseReductionDetail", "nr.color_detail", 1.0),
    ("PostCropVignetteAmount", "vig.amount", 1.0),
    ("PostCropVignetteMidpoint", "vig.mid", 1.0),
    ("PostCropVignetteRoundness", "vig.round", 1.0),
    ("PostCropVignetteFeather", "vig.feather", 1.0),
    ("PostCropVignetteHighlightContrast", "vig.highlights", 1.0),
    ("GrainAmount", "grain.amount", 1.0),
    ("GrainSize", "grain.size", 1.0),
    ("GrainFrequency", "grain.rough", 1.0),
    ("ParametricShadows", "pc.shadows", 1.0),
    ("ParametricDarks", "pc.darks", 1.0),
    ("ParametricLights", "pc.lights", 1.0),
    ("ParametricHighlights", "pc.highlights", 1.0),
    ("ParametricShadowSplit", "pc.split1", 1.0),
    ("ParametricMidtoneSplit", "pc.split2", 1.0),
    ("ParametricHighlightSplit", "pc.split3", 1.0),
    ("SplitToningShadowHue", "cg.sh.hue", 1.0),
    ("SplitToningShadowSaturation", "cg.sh.sat", 1.0),
    ("SplitToningHighlightHue", "cg.hi.hue", 1.0),
    ("SplitToningHighlightSaturation", "cg.hi.sat", 1.0),
    ("SplitToningBalance", "cg.balance", 1.0),
    ("ColorGradeShadowLum", "cg.sh.lum", 1.0),
    ("ColorGradeHighlightLum", "cg.hi.lum", 1.0),
    ("ColorGradeMidtoneHue", "cg.mid.hue", 1.0),
    ("ColorGradeMidtoneSat", "cg.mid.sat", 1.0),
    ("ColorGradeMidtoneLum", "cg.mid.lum", 1.0),
    ("ColorGradeGlobalHue", "cg.all.hue", 1.0),
    ("ColorGradeGlobalSat", "cg.all.sat", 1.0),
    ("ColorGradeGlobalLum", "cg.all.lum", 1.0),
    ("ColorGradeBlending", "cg.blend", 1.0),
    ("ShadowTint", "cal.shadow_tint", 1.0),
    ("RedHue", "cal.red.hue", 1.0),
    ("RedSaturation", "cal.red.sat", 1.0),
    ("GreenHue", "cal.green.hue", 1.0),
    ("GreenSaturation", "cal.green.sat", 1.0),
    ("BlueHue", "cal.blue.hue", 1.0),
    ("BlueSaturation", "cal.blue.sat", 1.0),
    ("DefringePurpleAmount", "fringe.purple", 1.0),
    ("DefringePurpleHueLo", "fringe.purple_lo", 1.0),
    ("DefringePurpleHueHi", "fringe.purple_hi", 1.0),
    ("DefringeGreenAmount", "fringe.green", 1.0),
    ("DefringeGreenHueLo", "fringe.green_lo", 1.0),
    ("DefringeGreenHueHi", "fringe.green_hi", 1.0),
    ("LensManualDistortionAmount", "lens.distortion", 1.0),
    ("VignetteAmount", "lens.vignette", 1.0),
    ("VignetteMidpoint", "lens.vig_mid", 1.0),
    ("PerspectiveVertical", "tr.vertical", 1.0),
    ("PerspectiveHorizontal", "tr.horizontal", 1.0),
    ("PerspectiveAspect", "tr.aspect", 1.0),
    ("PerspectiveX", "tr.x", 1.0),
    ("PerspectiveY", "tr.y", 1.0),
];

/// Colour bands: Lightroom's names = TSEVA's.
const LR_BANDS: [&str; 8] = ["Red", "Orange", "Yellow", "Green", "Aqua", "Blue", "Purple", "Magenta"];

/// Preset bookkeeping, not settings: neither applied nor counted as skipped.
const LR_META: &[&str] = &[
    "Version", "ProcessVersion", "PresetType", "Cluster", "UUID", "SupportsAmount", "SupportsAmount2", "SupportsColor", "SupportsMonochrome",
    "SupportsHighDynamicRange", "SupportsNormalDynamicRange", "SupportsSceneReferredProfiles", "SupportsOutputReferred", "RequiresRGBTables",
    "CameraModelRestriction", "Copyright", "ContactInfo", "ShowInPresets", "HasSettings", "AlreadyApplied", "Name", "ShortName", "SortName",
    "Group", "Description", "WhiteBalance", "Temperature", "Tint", "ConvertToGrayscale", "ToneCurveName2012", "ToneCurveName",
    "OverrideLookVignette", "HasCrop", "Look", "Amount",
];

/// Reads a Lightroom/Camera Raw preset (`.xmp`). Settings with a TSEVA equivalent are
/// mapped; the rest are counted in `skipped`. `None` if the text isn't a Camera Raw preset.
pub fn from_lightroom_xmp(text: &str) -> Option<LrPreset> {
    let values = crs_values(text);
    if values.is_empty() {
        return None;
    }
    let r = from_lightroom_settings(&values);
    let name = xmp_name(text).unwrap_or_default();
    Some(LrPreset { name, params: r.params, keys: r.keys, skipped: r.unsupported.len() })
}

/// What a set of Lightroom develop settings became in TSEVA.
#[derive(Debug, Clone, Default)]
pub struct LrSettings {
    pub params: Params,
    /// TSEVA setting names that were set (as in [`Params::to_text`]).
    pub keys: Vec<String>,
    /// Lightroom setting names that were in use and carried over.
    pub applied: Vec<String>,
    /// Lightroom setting names that were in use but have no TSEVA equivalent.
    pub unsupported: Vec<String>,
}

/// Is this Lightroom value "in use" (not zero, empty, false or an empty table)?
fn in_use(v: &str) -> bool {
    let t = v.trim();
    if t.is_empty() || t.eq_ignore_ascii_case("false") || t == "{}" {
        return false;
    }
    t.trim_start_matches('+').parse::<f64>().map_or(true, |x| x != 0.0)
}

/// Maps Lightroom develop settings (`crs:` names and values as text, from a preset's XMP
/// or a catalog's develop settings) to TSEVA's. Tone curves are `"x, y;x, y"`. Settings in
/// neither list (and not bookkeeping) are reported in `unsupported` when they are in use.
pub fn from_lightroom_settings(values: &[(String, String)]) -> LrSettings {
    let mut p = Params::default();
    let mut keys: Vec<String> = Vec::new();
    let mut applied: Vec<String> = Vec::new();
    let mut unsupported: Vec<String> = Vec::new();
    let num = |v: &str| v.trim().trim_start_matches('+').parse::<f32>().ok();
    let set = |p: &mut Params, key: &str, v: f32, keys: &mut Vec<String>| {
        if let Some(d) = p.scalar_mut(key) {
            *d = v;
        } else if let Some(d) = p.look.get_mut(key) {
            *d = v;
        } else {
            return;
        }
        if !keys.iter().any(|k| k == key) {
            keys.push(key.to_string());
        }
    };
    let get = |name: &str| values.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str());
    for (k, v) in values {
        let k = k.as_str();
        let skip = |unsupported: &mut Vec<String>| {
            if in_use(v) {
                unsupported.push(k.to_string());
            }
        };
        if let Some((_, lumen, scale)) = LR_MAP.iter().find(|(lr, _, _)| *lr == k) {
            match num(v) {
                Some(x) => {
                    set(&mut p, lumen, x * scale, &mut keys);
                    if x != 0.0 {
                        applied.push(k.to_string());
                    }
                }
                None => skip(&mut unsupported),
            }
            continue;
        }
        let band = ["HueAdjustment", "SaturationAdjustment", "LuminanceAdjustment", "GrayMixer"].iter().enumerate().find_map(|(i, pre)| {
            let b = k.strip_prefix(pre)?;
            LR_BANDS.iter().position(|x| *x == b).map(|bi| (i, bi))
        });
        if let Some((kind, b)) = band {
            let lumen = format!("{}.{}", ["hue", "sat", "lum", "bw"][kind], LR_BANDS[b].to_ascii_lowercase());
            match num(v) {
                Some(x) => {
                    set(&mut p, &lumen, x, &mut keys);
                    if x != 0.0 {
                        applied.push(k.to_string());
                    }
                }
                None => skip(&mut unsupported),
            }
            continue;
        }
        if let Some(chan) = k.strip_prefix("ToneCurvePV2012") {
            let key = match chan {
                "" => "curve",
                "Red" => "curve.r",
                "Green" => "curve.g",
                "Blue" => "curve.b",
                _ => {
                    skip(&mut unsupported);
                    continue;
                }
            };
            let pts: Vec<[f32; 2]> = v
                .split(';')
                .filter_map(|pt| {
                    let (x, y) = pt.split_once(',')?;
                    Some([num(x)? / 255.0, num(y)? / 255.0])
                })
                .collect();
            if pts.len() >= 2 {
                let mut c = Curve::default();
                c.set_points(&pts);
                // A straight line is no edit.
                let is_line = pts.iter().all(|p| (p[0] - p[1]).abs() < 1e-4);
                for (name, slot) in p.curves_mut() {
                    if name == key {
                        *slot = c;
                    }
                }
                keys.push(key.to_string());
                if !is_line {
                    applied.push(k.to_string());
                }
            }
            continue;
        }
        if matches!(k, "CropLeft" | "CropTop" | "CropRight" | "CropBottom" | "CropAngle") {
            continue; // handled below
        }
        if !LR_META.contains(&k) && !k.starts_with("ToneCurve") {
            skip(&mut unsupported);
        }
    }
    // Crop: Lightroom stores where the edges are (0..1); TSEVA stores insets.
    // The angle's sign is a guess (not checked against Lightroom).
    let edge = |n: &str, d: f32| get(n).and_then(num).map(|x| x.clamp(0.0, 1.0)).unwrap_or(d);
    let (cl, ct, cr, cb) = (edge("CropLeft", 0.0), edge("CropTop", 0.0), edge("CropRight", 1.0), edge("CropBottom", 1.0));
    if cl < cr && ct < cb && (cl > 0.0 || ct > 0.0 || cr < 1.0 || cb < 1.0) {
        (p.crop_l, p.crop_t, p.crop_r, p.crop_b) = (cl, ct, 1.0 - cr, 1.0 - cb);
        keys.extend(["crop.l", "crop.t", "crop.r", "crop.b"].map(String::from));
        applied.push("Crop".to_string());
    }
    if let Some(a) = get("CropAngle").and_then(num).filter(|a| *a != 0.0) {
        p.angle = a.clamp(-45.0, 45.0);
        keys.push("angle".into());
        applied.push("CropAngle".to_string());
    }
    // Black & white.
    if let Some(g) = get("ConvertToGrayscale") {
        p.bw = if g.eq_ignore_ascii_case("true") { 1.0 } else { 0.0 };
        keys.push("bw".into());
        if p.bw > 0.0 {
            applied.push("ConvertToGrayscale".to_string());
        }
    }
    // White balance: As Shot = no shift; a Kelvin value becomes a shift from daylight (the
    // Kelvin itself depends on each photo, which a preset doesn't know).
    let wb = get("WhiteBalance").unwrap_or("");
    if wb.eq_ignore_ascii_case("As Shot") && get("IncrementalTemperature").is_none() {
        (p.temp, p.tint) = (0.0, 0.0);
        keys.extend(["temp".to_string(), "tint".to_string()]);
    } else if let Some(k) = get("Temperature").and_then(num).filter(|k| *k >= 1500.0) {
        p.temp = ((crate::planck_rb(5500.0) - crate::planck_rb(k)) * 100.0).clamp(-200.0, 200.0);
        keys.push("temp".into());
        applied.push("Temperature".to_string());
        if let Some(t) = get("Tint").and_then(num) {
            p.tint = (t * 2.0 / 3.0).clamp(-100.0, 100.0);
            keys.push("tint".into());
            applied.push("Tint".to_string());
        }
    }
    keys.dedup();
    LrSettings { params: p, keys, applied, unsupported }
}

/// Every `crs:` setting in the file: attributes (`crs:Exposure2012="+0.50"`), simple
/// elements (`<crs:Exposure2012>0.5</crs:Exposure2012>`) and tone curve lists (points
/// joined with ';').
fn crs_values(text: &str) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    let mut rest = text;
    while let Some(i) = rest.find("crs:") {
        let after = &rest[i + 4..];
        let name_len = after.find(|c: char| !c.is_ascii_alphanumeric() && c != '_').unwrap_or(after.len());
        let name = &after[..name_len];
        let tail = &after[name_len..];
        let is_open_tag = rest[..i].ends_with('<');
        if !is_open_tag && tail.starts_with("=\"") {
            // Attribute.
            if let Some(end) = tail[2..].find('"') {
                out.push((name.to_string(), unescape(&tail[2..2 + end])));
            }
        } else if is_open_tag && tail.starts_with('>') && !name.is_empty() {
            let close = format!("</crs:{name}>");
            if let Some(end) = tail.find(&close) {
                let inner = &tail[1..end];
                if inner.contains("<rdf:Seq") {
                    let items: Vec<String> = inner.split("<rdf:li>").skip(1).filter_map(|s| s.split("</rdf:li>").next()).map(|s| s.trim().to_string()).collect();
                    out.push((name.to_string(), items.join(";")));
                } else if !inner.contains('<') {
                    out.push((name.to_string(), unescape(inner.trim())));
                }
            }
        }
        rest = &after[name_len..];
    }
    // The same name twice (attribute and element): keep the first.
    let mut seen = std::collections::HashSet::new();
    out.retain(|(k, _)| seen.insert(k.clone()));
    out
}

fn unescape(s: &str) -> String {
    s.replace("&quot;", "\"").replace("&apos;", "'").replace("&lt;", "<").replace("&gt;", ">").replace("&amp;", "&")
}

/// The preset's name: `<crs:Name><rdf:Alt><rdf:li ...>Name</rdf:li>`.
fn xmp_name(text: &str) -> Option<String> {
    let block = text.split("<crs:Name>").nth(1)?.split("</crs:Name>").next()?;
    let li = block.split("<rdf:li").nth(1)?;
    let name = li.split_once('>')?.1.split("</rdf:li>").next()?;
    Some(unescape(name.trim())).filter(|n| !n.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    const XMP: &str = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/" x:xmptk="Adobe XMP Core 7.0">
 <rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
  <rdf:Description rdf:about="" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/"
   crs:PresetType="Normal" crs:Cluster="" crs:UUID="ABC" crs:SupportsAmount="False" crs:Version="15.0"
   crs:ProcessVersion="11.0" crs:WhiteBalance="Custom" crs:Temperature="4500" crs:Tint="+15"
   crs:Exposure2012="+0.50" crs:Contrast2012="+20" crs:Highlights2012="-40" crs:Shadows2012="+30"
   crs:Whites2012="+5" crs:Blacks2012="-10" crs:Texture="+8" crs:Clarity2012="+12" crs:Dehaze="+6"
   crs:Vibrance="+15" crs:Saturation="-5" crs:HueAdjustmentRed="+4" crs:SaturationAdjustmentBlue="-20"
   crs:LuminanceAdjustmentOrange="+10" crs:Sharpness="55" crs:LuminanceSmoothing="30" crs:ColorNoiseReduction="35"
   crs:PostCropVignetteAmount="-18" crs:GrainAmount="22" crs:GrainSize="30" crs:GrainFrequency="60"
   crs:ConvertToGrayscale="False" crs:CameraProfile="Adobe Standard" crs:AutoLateralCA="1" crs:LensProfileEnable="1"
   crs:HasSettings="True">
   <crs:Name><rdf:Alt><rdf:li xml:lang="x-default">Moody &amp; Warm</rdf:li></rdf:Alt></crs:Name>
   <crs:ToneCurvePV2012><rdf:Seq><rdf:li>0, 20</rdf:li><rdf:li>128, 128</rdf:li><rdf:li>255, 240</rdf:li></rdf:Seq></crs:ToneCurvePV2012>
  </rdf:Description>
 </rdf:RDF>
</x:xmpmeta>"#;

    #[test]
    fn lightroom_xmp_preset() {
        let lr = from_lightroom_xmp(XMP).unwrap();
        assert_eq!(lr.name, "Moody & Warm");
        let p = &lr.params;
        assert_eq!((p.exposure, p.contrast, p.highlights, p.shadows, p.whites, p.blacks), (0.5, 20.0, -40.0, 30.0, 5.0, -10.0));
        assert_eq!((p.texture, p.clarity, p.dehaze, p.vibrance, p.saturation), (8.0, 12.0, 6.0, 15.0, -5.0));
        assert_eq!(p.hsl[0][0], 4.0);
        assert_eq!(p.hsl[5][1], -20.0);
        assert_eq!(p.hsl[1][2], 10.0);
        assert_eq!(p.look.get("sharp.amount"), 55.0);
        assert_eq!(p.look.get("nr.lum"), 30.0);
        assert_eq!(p.look.get("nr.color"), 35.0);
        assert_eq!(p.look.get("vig.amount"), -18.0);
        assert_eq!((p.look.get("grain.amount"), p.look.get("grain.size"), p.look.get("grain.rough")), (22.0, 30.0, 60.0));
        assert_eq!(p.bw, 0.0);
        // 4500 K is warmer-looking light than daylight: the photo is made cooler (negative).
        assert!(p.temp < 0.0, "{}", p.temp);
        assert!(p.tint > 0.0);
        let pts = p.curve.points();
        assert_eq!(pts.len(), 3);
        assert!((pts[0][1] - 20.0 / 255.0).abs() < 1e-4);
        // CameraProfile, AutoLateralCA, LensProfileEnable have no equivalent.
        assert_eq!(lr.skipped, 3);
        for k in ["exposure", "contrast", "sharp.amount", "hue.red", "curve", "temp", "tint", "bw"] {
            assert!(lr.keys.iter().any(|x| x == k), "{k} missing from {:?}", lr.keys);
        }
        // Elements instead of attributes work too.
        let el = from_lightroom_xmp(r#"<rdf:Description xmlns:crs="x"><crs:Exposure2012>-1.25</crs:Exposure2012><crs:Vibrance>+30</crs:Vibrance></rdf:Description>"#).unwrap();
        assert_eq!((el.params.exposure, el.params.vibrance), (-1.25, 30.0));
        assert!(from_lightroom_xmp("<html>not a preset</html>").is_none());
    }

    #[test]
    fn iso_adaptive_interpolation() {
        let mut low = Params::default();
        *low.look.get_mut("nr.lum").unwrap() = 0.0;
        low.exposure = 0.0;
        low.bw = 0.0;
        let mut high = Params::default();
        *high.look.get_mut("nr.lum").unwrap() = 40.0;
        high.exposure = 1.0;
        high.bw = 1.0;
        let v = vec![(6400.0, high.clone()), (100.0, low.clone())];
        // Outside the range: the nearest version.
        assert_eq!(params_for_iso(&v, 50.0).unwrap(), low);
        assert_eq!(params_for_iso(&v, 12800.0).unwrap(), high);
        // ISO 800 is halfway between 100 and 6400 on a log scale (3 of 6 stops).
        let mid = params_for_iso(&v, 800.0).unwrap();
        assert!((mid.look.get("nr.lum") - 20.0).abs() < 1e-3, "{}", mid.look.get("nr.lum"));
        assert!((mid.exposure - 0.5).abs() < 1e-4);
        // 1600 = 4 of 6 stops.
        let p = params_for_iso(&v, 1600.0).unwrap();
        assert!((p.look.get("nr.lum") - 40.0 * 4.0 / 6.0).abs() < 1e-3);
        assert_eq!(p.bw, 1.0, "choices come from the nearer version");
        assert_eq!(params_for_iso(&v, 200.0).unwrap().bw, 0.0);
        // Three versions: between the upper two.
        let mut top = high.clone();
        *top.look.get_mut("nr.lum").unwrap() = 80.0;
        let v3 = vec![(100.0, low), (6400.0, high), (25600.0, top)];
        let p = params_for_iso(&v3, 12800.0).unwrap();
        assert!((p.look.get("nr.lum") - 60.0).abs() < 1e-3);
        assert!(params_for_iso(&[], 100.0).is_none());
    }
}
