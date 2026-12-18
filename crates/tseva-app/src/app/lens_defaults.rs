//! Manual lens corrections saved per lens, for lenses whose RAW files carry no profile
//! (the Canon R10's CR3s with Yongnuo or adapted lenses). New photos and Reset start from them.

use std::collections::HashMap;
use std::path::Path;

use tseva_develop::Params;

const FILE: &str = "lens_defaults.txt";

/// Distortion, vignetting, midpoint, red/cyan and blue/yellow fringe.
pub(crate) type LensValues = [f32; 5];

pub(crate) fn load(data_dir: &Path) -> HashMap<String, LensValues> {
    let text = std::fs::read_to_string(data_dir.join(FILE)).unwrap_or_default();
    text.lines()
        .filter_map(|line| {
            let mut parts = line.split('\t');
            let lens = parts.next()?.trim().to_string();
            let v: Vec<f32> = parts.filter_map(|s| s.trim().parse().ok()).collect();
            (!lens.is_empty() && v.len() == 5).then(|| (lens, [v[0], v[1], v[2], v[3], v[4]]))
        })
        .collect()
}

pub(crate) fn save(data_dir: &Path, all: &HashMap<String, LensValues>) {
    let mut names: Vec<&String> = all.keys().collect();
    names.sort();
    let text: String = names.iter().map(|n| {
        let v = all[*n];
        format!("{n}\t{}\t{}\t{}\t{}\t{}\n", v[0], v[1], v[2], v[3], v[4])
    }).collect();
    let _ = std::fs::write(data_dir.join(FILE), text);
}

pub(crate) fn of(p: &Params) -> LensValues {
    [p.lens_distortion, p.lens_vignette, p.lens_vig_mid, p.ca_red, p.ca_blue]
}

pub(crate) fn apply(p: &mut Params, v: LensValues) {
    [p.lens_distortion, p.lens_vignette, p.lens_vig_mid, p.ca_red, p.ca_blue] = v;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lens_defaults_round_trip() {
        let dir = std::env::temp_dir().join(format!("tseva-lensdef-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut all = HashMap::new();
        all.insert("YN23mm F/1.4R DA DSM".to_string(), [12.0, 30.0, -5.0, 0.0, 2.5]);
        save(&dir, &all);
        assert_eq!(load(&dir), all);
        let mut p = Params::default();
        apply(&mut p, all["YN23mm F/1.4R DA DSM"]);
        assert_eq!(of(&p), [12.0, 30.0, -5.0, 0.0, 2.5]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
