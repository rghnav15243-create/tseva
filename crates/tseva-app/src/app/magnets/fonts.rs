//! Fonts for frame text: six bundled open (OFL) Hebrew display fonts plus the fonts installed
//! on Windows, Hebrew-capable ones first.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

use ab_glyph::{Font, FontRef};

const BUNDLED: [(&str, &[u8]); 6] = [
    ("Secular One", include_bytes!("../../../../../assets/fonts/SecularOne-Regular.ttf")),
    ("Suez One", include_bytes!("../../../../../assets/fonts/SuezOne-Regular.ttf")),
    ("Karantina", include_bytes!("../../../../../assets/fonts/Karantina-Regular.ttf")),
    ("Varela Round", include_bytes!("../../../../../assets/fonts/VarelaRound-Regular.ttf")),
    ("Rubik", include_bytes!("../../../../../assets/fonts/Rubik-Variable.ttf")),
    ("Amatic SC", include_bytes!("../../../../../assets/fonts/AmaticSC-Regular.ttf")),
];

#[derive(Clone, Debug)]
pub struct Info {
    pub name: String,
    pub hebrew: bool,
    pub bundled: bool,
    path: Option<PathBuf>,
}

/// Whether the font draws Hebrew (checks the letter alef).
pub fn has_hebrew(bytes: &[u8]) -> bool {
    FontRef::try_from_slice(bytes).is_ok_and(|f| f.glyph_id('א').0 != 0)
}

static LIST: OnceLock<Vec<Info>> = OnceLock::new();
static CACHE: Mutex<Option<HashMap<String, Option<&'static [u8]>>>> = Mutex::new(None);

fn scan() -> Vec<Info> {
    let mut v: Vec<Info> = BUNDLED.iter().map(|(n, b)| Info { name: format!("{n} (built in)"), hebrew: has_hebrew(b), bundled: true, path: None }).collect();
    let mut dirs = vec![PathBuf::from(r"C:\Windows\Fonts")];
    if let Some(l) = std::env::var_os("LOCALAPPDATA") {
        dirs.push(PathBuf::from(l).join(r"Microsoft\Windows\Fonts"));
    }
    for d in dirs {
        let Ok(rd) = std::fs::read_dir(d) else { continue };
        for e in rd.flatten() {
            let p = e.path();
            let ext = p.extension().map(|x| x.to_string_lossy().to_lowercase()).unwrap_or_default();
            if ext != "ttf" && ext != "otf" {
                continue;
            }
            let Ok(bytes) = std::fs::read(&p) else { continue };
            let Ok(f) = FontRef::try_from_slice(&bytes) else { continue };
            let name = p.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
            v.push(Info { name, hebrew: f.glyph_id('א').0 != 0, bundled: false, path: Some(p) });
        }
    }
    // Hebrew-capable first, then by name.
    v.sort_by(|a, b| b.hebrew.cmp(&a.hebrew).then(b.bundled.cmp(&a.bundled)).then(a.name.to_lowercase().cmp(&b.name.to_lowercase())));
    v
}

/// Starts looking for fonts in the background; `list()` has them once it is done.
pub fn warm() {
    if LIST.get().is_none() {
        std::thread::spawn(|| {
            let _ = LIST.set(scan());
        });
    }
}

pub fn list() -> Option<&'static Vec<Info>> {
    LIST.get()
}

/// The font called `name` (empty = none chosen), kept for the rest of the run.
pub fn named(name: &str) -> Option<FontRef<'static>> {
    if name.is_empty() {
        return None;
    }
    let mut g = CACHE.lock().ok()?;
    let c = g.get_or_insert_with(HashMap::new);
    let bytes = *c.entry(name.to_string()).or_insert_with(|| {
        let b: Option<Vec<u8>> = if let Some(n) = name.strip_suffix(" (built in)") {
            BUNDLED.iter().find(|(b, _)| *b == n).map(|(_, d)| d.to_vec())
        } else {
            let list = LIST.get().cloned().unwrap_or_else(scan);
            list.iter().find(|i| i.name == name).and_then(|i| i.path.as_ref()).and_then(|p| std::fs::read(p).ok())
        };
        b.map(|v| &*Box::leak(v.into_boxed_slice()))
    });
    FontRef::try_from_slice(bytes?).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundled_hebrew_fonts_cover_alef_and_a_latin_only_check_does_not() {
        for (n, b) in BUNDLED {
            assert!(has_hebrew(b), "{n}");
            assert!(named(&format!("{n} (built in)")).is_some(), "{n}");
        }
        assert!(!has_hebrew(b"not a font"));
    }

    #[test]
    fn hebrew_capable_fonts_are_listed_first() {
        let v = scan();
        let first_non = v.iter().position(|i| !i.hebrew).unwrap_or(v.len());
        assert!(v[first_non..].iter().all(|i| !i.hebrew));
        assert!(v[..6.min(first_non)].iter().all(|i| i.bundled));
    }
}
