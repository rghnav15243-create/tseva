//! Import from a Lightroom Classic catalog (`.lrcat`, an SQLite file).
//!
//! The file is opened read-only with `immutable=1`, so a catalog that is open in
//! Lightroom (or has a `-wal` file next to it) is never touched. Photos are added in place
//! (no copying); their ratings, flags, labels, keywords, text, collections, stacks,
//! virtual copies and develop settings come along as far as TSEVA has an equivalent.
//!
//! Schema notes. Not verified against a real catalog (none was available) are marked
//! GUESS: the table and column names below are from memory of Lightroom Classic catalogs.
//! Optional columns are looked up with `PRAGMA table_info` and skipped if absent, and
//! optional tables that are missing count as empty.
//!  - `AgLibraryRootFolder(id_local, absolutePath)`: paths use `/` and end with `/`.
//!  - `AgLibraryFolder(id_local, pathFromRoot, rootFolder)`: `pathFromRoot` ends with `/`.
//!  - `AgLibraryFile(id_local, baseName, extension, folder)`.
//!  - `Adobe_images(id_local, rating, pick, colorLabels, captureTime, rootFile,
//!    masterImage, copyName)`: `masterImage` set = virtual copy.
//!  - `AgLibraryKeyword(id_local, name, parent)`, `AgLibraryKeywordImage(image, tag)`.
//!  - `AgLibraryCollection(id_local, creationId, name, parent)`,
//!    `AgLibraryCollectionImage(collection, image)`.
//!  - `AgLibraryIPTC(image, caption, copyright, ...)`: GUESS for everything but `caption`
//!    and `copyright`.
//!  - `Adobe_imageDevelopSettings(image, text, hasDevelopAdjustmentsEx)`.
//!  - `AgLibraryFolderStack(id_local, collapsed)`,
//!    `AgLibraryFolderStackImage(stack, image, position)`: GUESS that position 1 is the top.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Mutex;

use rusqlite::types::ValueRef;
use rusqlite::{params, Connection, OpenFlags};

use crate::library::{label_from_name, parse_capture_time};
use crate::{file_stamp, path_key, Catalog, ColorLabel, Flag};

// ---------------------------------------------------------------- Lua tables

/// A value of the Lua table text Lightroom stores develop settings in.
#[derive(Debug, Clone, PartialEq)]
pub enum Lua {
    Num(f64),
    Str(String),
    Bool(bool),
    Nil,
    /// (key, value); positional entries have no key.
    Table(Vec<(Option<String>, Lua)>),
}

struct LuaParser<'a> {
    s: &'a [u8],
    i: usize,
}

impl LuaParser<'_> {
    fn ws(&mut self) {
        loop {
            while self.i < self.s.len() && self.s[self.i].is_ascii_whitespace() {
                self.i += 1;
            }
            if self.s[self.i..].starts_with(b"--") {
                while self.i < self.s.len() && self.s[self.i] != b'\n' {
                    self.i += 1;
                }
            } else {
                break;
            }
        }
    }

    fn eat(&mut self, c: u8) -> bool {
        self.ws();
        if self.s.get(self.i) == Some(&c) {
            self.i += 1;
            true
        } else {
            false
        }
    }

    fn ident(&mut self) -> Option<String> {
        self.ws();
        let st = self.i;
        while self.i < self.s.len() && (self.s[self.i].is_ascii_alphanumeric() || self.s[self.i] == b'_') {
            self.i += 1;
        }
        if self.i > st && !self.s[st].is_ascii_digit() {
            return Some(String::from_utf8_lossy(&self.s[st..self.i]).into_owned());
        }
        self.i = st;
        None
    }

    fn string(&mut self) -> Option<String> {
        let q = *self.s.get(self.i)?;
        self.i += 1;
        let mut out: Vec<u8> = Vec::new();
        while let Some(&c) = self.s.get(self.i) {
            self.i += 1;
            if c == q {
                return Some(String::from_utf8_lossy(&out).into_owned());
            }
            if c == b'\\' {
                let e = *self.s.get(self.i)?;
                self.i += 1;
                match e {
                    b'n' => out.push(b'\n'),
                    b't' => out.push(b'\t'),
                    b'r' => out.push(b'\r'),
                    b'0'..=b'9' => {
                        let mut n = u32::from(e - b'0');
                        for _ in 0..2 {
                            match self.s.get(self.i) {
                                Some(d) if d.is_ascii_digit() => {
                                    n = n * 10 + u32::from(d - b'0');
                                    self.i += 1;
                                }
                                _ => break,
                            }
                        }
                        out.push(n.min(255) as u8);
                    }
                    other => out.push(other),
                }
            } else {
                out.push(c);
            }
        }
        None
    }

    fn value(&mut self, depth: u32) -> Option<Lua> {
        if depth > 48 {
            return None;
        }
        self.ws();
        match *self.s.get(self.i)? {
            b'{' => {
                self.i += 1;
                let mut items = Vec::new();
                loop {
                    if self.eat(b'}') {
                        return Some(Lua::Table(items));
                    }
                    // `[expr] = v`, `name = v` or a positional value.
                    let save = self.i;
                    let mut key: Option<String> = None;
                    if self.eat(b'[') {
                        self.ws();
                        let k = match self.value(depth + 1)? {
                            Lua::Str(s) => s,
                            Lua::Num(n) => n.to_string(),
                            _ => return None,
                        };
                        if !self.eat(b']') || !self.eat(b'=') {
                            return None;
                        }
                        key = Some(k);
                    } else if let Some(id) = self.ident() {
                        if self.eat(b'=') && self.s.get(self.i) != Some(&b'=') {
                            key = Some(id);
                        } else {
                            self.i = save;
                        }
                    }
                    let v = self.value(depth + 1)?;
                    items.push((key, v));
                    if !self.eat(b',') && !self.eat(b';') {
                        if self.eat(b'}') {
                            return Some(Lua::Table(items));
                        }
                        return None;
                    }
                }
            }
            b'"' | b'\'' => self.string().map(Lua::Str),
            b'-' | b'+' | b'.' | b'0'..=b'9' => {
                let st = self.i;
                self.i += 1;
                while self.i < self.s.len() && matches!(self.s[self.i], b'0'..=b'9' | b'.' | b'e' | b'E' | b'-' | b'+' | b'x' | b'a'..=b'f' | b'A'..=b'F') {
                    self.i += 1;
                }
                std::str::from_utf8(&self.s[st..self.i]).ok()?.parse::<f64>().ok().map(Lua::Num)
            }
            _ => match self.ident()?.as_str() {
                "true" => Some(Lua::Bool(true)),
                "false" => Some(Lua::Bool(false)),
                "nil" => Some(Lua::Nil),
                _ => None,
            },
        }
    }
}

/// Parses Lua table text such as `s = { Exposure2012 = 0.5, ToneCurvePV2012 = { 0, 0, 255, 255, }, }`
/// (an optional `name =` in front is ignored) into its entries.
pub fn parse_lua_table(text: &str) -> Option<Vec<(Option<String>, Lua)>> {
    let mut p = LuaParser { s: text.as_bytes(), i: 0 };
    p.ws();
    let st = p.i;
    if p.ident().is_none() || !p.eat(b'=') {
        p.i = st;
    }
    match p.value(0)? {
        Lua::Table(t) => Some(t),
        _ => None,
    }
}

/// Develop settings text → (name, value text) as `tseva_develop::from_lightroom_settings`
/// takes them: numbers and strings as they are, number lists (tone curves) as
/// `"x, y;x, y"`, other tables as `"{table}"` (`"{}"` when empty).
pub fn develop_settings(text: &str) -> Option<Vec<(String, String)>> {
    Some(settings_of(parse_lua_table(text)?))
}

/// A Lightroom `.lrtemplate` develop preset → (its title, its settings as
/// [`develop_settings`] gives them). `None` if the text isn't a develop preset.
pub fn lrtemplate_settings(text: &str) -> Option<(String, Vec<(String, String)>)> {
    let top = parse_lua_table(text.trim_start_matches('\u{feff}'))?;
    let get = |t: &[(Option<String>, Lua)], key: &str| t.iter().find(|(k, _)| k.as_deref() == Some(key)).map(|(_, v)| v.clone());
    let title = match get(&top, "title").or_else(|| get(&top, "internalName")) {
        Some(Lua::Str(s)) => s.strip_prefix("$$$/").map_or(s.clone(), |r| r.rsplit('=').next().unwrap_or(r).to_string()),
        _ => String::new(),
    };
    let Some(Lua::Table(value)) = get(&top, "value") else { return None };
    let Some(Lua::Table(settings)) = get(&value, "settings") else { return None };
    let s = settings_of(settings);
    (!s.is_empty()).then_some((title, s))
}

fn settings_of(t: Vec<(Option<String>, Lua)>) -> Vec<(String, String)> {
    let mut out = Vec::with_capacity(t.len());
    for (k, v) in t {
        let Some(k) = k else { continue };
        let v = match v {
            Lua::Num(n) => n.to_string(),
            Lua::Str(s) => s,
            Lua::Bool(b) => b.to_string(),
            Lua::Nil => continue,
            Lua::Table(items) if items.is_empty() => "{}".to_string(),
            Lua::Table(items) => {
                let nums: Vec<f64> = items.iter().filter_map(|(k, v)| if let (None, Lua::Num(n)) = (k, v) { Some(*n) } else { None }).collect();
                if nums.len() == items.len() && nums.len() % 2 == 0 {
                    nums.chunks(2).map(|c| format!("{}, {}", c[0], c[1])).collect::<Vec<_>>().join(";")
                } else {
                    "{table}".to_string()
                }
            }
        };
        out.push((k, v));
    }
    out
}

/// What a Lightroom setting is called in the report.
fn friendly(name: &str) -> String {
    match name {
        "MaskGroupBasedCorrections" => "Masks (subject, sky, brush, gradients)".into(),
        "GradientBasedCorrections" => "Graduated filters".into(),
        "CircularGradientBasedCorrections" => "Radial filters".into(),
        "PaintBasedCorrections" => "Adjustment brushes".into(),
        "RetouchAreas" => "Spot removal and healing".into(),
        "CameraProfile" => "Camera profile".into(),
        "LensProfileEnable" | "LensProfileSetup" | "LensProfileName" => "Lens profile".into(),
        "AutoLateralCA" => "Remove chromatic aberration".into(),
        other => other.to_string(),
    }
}

// ---------------------------------------------------------------- opening

/// `file:` URI for SQLite, read-only and immutable.
fn uri(path: &Path) -> String {
    let p = path.to_string_lossy().replace('\\', "/");
    let mut s = String::from(if p.starts_with('/') { "file://" } else { "file:///" });
    for b in p.bytes() {
        if b.is_ascii_alphanumeric() || b"/-_.~:".contains(&b) {
            s.push(b as char);
        } else {
            s.push_str(&format!("%{b:02X}"));
        }
    }
    s.push_str("?immutable=1");
    s
}

fn open(path: &Path) -> Result<Connection, String> {
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = Connection::open_with_flags(uri(path), flags)
        .or_else(|_| Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX))
        .map_err(|e| format!("Couldn't open the catalog: {e}"))?;
    // Make sure it's a Lightroom catalog.
    conn.query_row("SELECT COUNT(*) FROM Adobe_images", [], |r| r.get::<_, i64>(0)).map_err(|_| "This isn't a Lightroom Classic catalog (no photo table).".to_string())?;
    Ok(conn)
}

fn columns(conn: &Connection, table: &str) -> HashSet<String> {
    let Ok(mut st) = conn.prepare(&format!("PRAGMA table_info({table})")) else { return HashSet::new() };
    st.query_map([], |r| r.get::<_, String>(1)).map(|rows| rows.flatten().map(|c| c.to_ascii_lowercase()).collect()).unwrap_or_default()
}

fn count(conn: &Connection, sql: &str) -> usize {
    conn.query_row(sql, [], |r| r.get::<_, i64>(0)).unwrap_or(0).max(0) as usize
}

/// `/`-separated path with a trailing `/` (as Lightroom keeps root folders).
fn slashes(s: &str) -> String {
    let mut s = s.replace('\\', "/");
    if !s.is_empty() && !s.ends_with('/') {
        s.push('/');
    }
    s
}

fn same(a: &str, b: &str) -> bool {
    slashes(a).eq_ignore_ascii_case(&slashes(b))
}

fn native(s: &str) -> String {
    if cfg!(windows) {
        s.replace('/', "\\")
    } else {
        s.to_string()
    }
}

fn key_of(path: &str) -> String {
    if cfg!(windows) {
        path.to_lowercase()
    } else {
        path.to_string()
    }
}

// ---------------------------------------------------------------- summary

/// A folder Lightroom keeps photos under (a "root folder").
#[derive(Debug, Clone)]
pub struct LrRoot {
    /// As stored in the catalog, e.g. `D:/Photos/`.
    pub path: String,
    pub photos: usize,
    /// Is the folder there on this computer?
    pub exists: bool,
}

/// What a Lightroom catalog holds, for the dialog before importing.
#[derive(Debug, Clone, Default)]
pub struct LrSummary {
    pub photos: usize,
    pub virtual_copies: usize,
    pub folders: usize,
    pub keywords: usize,
    pub collections: usize,
    pub smart_collections: usize,
    pub edited: usize,
    pub stacks: usize,
    pub roots: Vec<LrRoot>,
}

/// Reads the counts from a catalog without importing anything.
pub fn summary(path: &Path) -> Result<LrSummary, String> {
    let conn = open(path)?;
    let mut s = LrSummary {
        photos: count(&conn, "SELECT COUNT(*) FROM Adobe_images WHERE masterImage IS NULL"),
        virtual_copies: count(&conn, "SELECT COUNT(*) FROM Adobe_images WHERE masterImage IS NOT NULL"),
        folders: count(&conn, "SELECT COUNT(*) FROM AgLibraryFolder"),
        keywords: count(&conn, "SELECT COUNT(*) FROM AgLibraryKeyword WHERE name IS NOT NULL"),
        collections: count(&conn, "SELECT COUNT(*) FROM AgLibraryCollection WHERE creationId = 'com.adobe.ag.library.collection'"),
        smart_collections: count(&conn, "SELECT COUNT(*) FROM AgLibraryCollection WHERE creationId = 'com.adobe.ag.library.smart_collection'"),
        stacks: count(&conn, "SELECT COUNT(*) FROM AgLibraryFolderStack"),
        ..Default::default()
    };
    let dc = columns(&conn, "Adobe_imageDevelopSettings");
    let flag = ["hasdevelopadjustmentsex", "hasdevelopadjustments"].into_iter().find(|c| dc.contains(*c));
    s.edited = match flag {
        Some(f) => count(&conn, &format!("SELECT COUNT(*) FROM Adobe_imageDevelopSettings WHERE {f} = 1")),
        None => count(&conn, "SELECT COUNT(*) FROM Adobe_imageDevelopSettings WHERE text IS NOT NULL AND text != ''"),
    };
    if let Ok(mut st) = conn.prepare(
        "SELECT r.absolutePath, COUNT(i.id_local) FROM AgLibraryRootFolder r
         LEFT JOIN AgLibraryFolder fo ON fo.rootFolder = r.id_local
         LEFT JOIN AgLibraryFile f ON f.folder = fo.id_local
         LEFT JOIN Adobe_images i ON i.rootFile = f.id_local AND i.masterImage IS NULL
         GROUP BY r.id_local ORDER BY r.absolutePath",
    ) {
        if let Ok(rows) = st.query_map([], |r| Ok((r.get::<_, Option<String>>(0)?.unwrap_or_default(), r.get::<_, i64>(1)?))) {
            for (p, n) in rows.flatten() {
                let exists = Path::new(&native(&p)).is_dir();
                s.roots.push(LrRoot { path: p, photos: n.max(0) as usize, exists });
            }
        }
    }
    Ok(s)
}

// ---------------------------------------------------------------- import

#[derive(Debug, Clone)]
pub struct LrOptions {
    pub ratings_labels: bool,
    pub keywords_text: bool,
    /// Collections and stacks.
    pub collections: bool,
    pub edits: bool,
    pub virtual_copies: bool,
    /// For photos that are already in the TSEVA catalog: replace their ratings, labels,
    /// keywords, text and edits with Lightroom's. Off: they are left as they are.
    pub overwrite_existing: bool,
    /// (root folder as stored in the Lightroom catalog, where it is now).
    pub relink: Vec<(String, PathBuf)>,
}

impl Default for LrOptions {
    fn default() -> Self {
        Self { ratings_labels: true, keywords_text: true, collections: true, edits: true, virtual_copies: true, overwrite_existing: false, relink: Vec::new() }
    }
}

/// One Lightroom setting in the report.
#[derive(Debug, Clone, PartialEq)]
pub struct SettingCount {
    pub name: String,
    pub photos: usize,
    pub imported: bool,
}

#[derive(Debug, Clone, Default)]
pub struct LrReport {
    pub cancelled: bool,
    pub folders: usize,
    /// Photos added to the catalog.
    pub added: usize,
    /// Photos that were in the catalog already.
    pub existing: usize,
    pub missing: Vec<String>,
    pub unreadable: Vec<String>,
    pub keywords: usize,
    pub collections: usize,
    pub stacks: usize,
    pub edits: usize,
    pub virtual_copies: usize,
    pub smart_collections: Vec<String>,
    pub settings: Vec<SettingCount>,
    /// Edited photos whose settings were all unsupported ones.
    pub edits_unsupported_only: usize,
}

impl LrReport {
    /// The report as plain text (shown on screen and saved next to the catalog).
    pub fn to_text(&self, source: &Path) -> String {
        let mut t = String::new();
        t += &format!("Lightroom catalog import: {}\n\n", source.display());
        if self.cancelled {
            t += "Cancelled. Nothing was added.\n";
            return t;
        }
        t += &format!("Folders: {}\n", self.folders);
        t += &format!("Photos added: {}\n", self.added);
        t += &format!("Photos already in the catalog: {}\n", self.existing);
        t += &format!("Photos with missing files (not imported): {}\n", self.missing.len());
        if !self.unreadable.is_empty() {
            t += &format!("Photos TSEVA couldn't read (not imported): {}\n", self.unreadable.len());
        }
        t += &format!("Keywords used: {}\n", self.keywords);
        t += &format!("Collections: {}\n", self.collections);
        t += &format!("Stacks: {}\n", self.stacks);
        t += &format!("Virtual copies: {}\n", self.virtual_copies);
        t += &format!("Photos with edits imported: {}\n", self.edits);
        if self.edits_unsupported_only > 0 {
            t += &format!("Edited photos with only unsupported settings: {}\n", self.edits_unsupported_only);
        }
        t += "\nNotes: keyword hierarchies are flattened to the keyword's own name. Smart collections are not imported.\n";
        if !self.smart_collections.is_empty() {
            t += &format!("\nSmart collections not imported ({}):\n", self.smart_collections.len());
            for n in &self.smart_collections {
                t += &format!("  {n}\n");
            }
        }
        let (no, yes): (Vec<&SettingCount>, Vec<&SettingCount>) = self.settings.iter().partition(|s| !s.imported);
        if !no.is_empty() {
            t += "\nDevelop settings not imported:\n";
            for s in no {
                t += &format!("  {}: {} photos - not imported\n", friendly(&s.name), s.photos);
            }
        }
        if !yes.is_empty() {
            t += "\nDevelop settings imported:\n";
            for s in yes {
                t += &format!("  {}: {} photos - imported\n", s.name, s.photos);
            }
        }
        if !self.missing.is_empty() {
            t += &format!("\nMissing files ({}):\n", self.missing.len());
            for m in self.missing.iter().take(5000) {
                t += &format!("  {m}\n");
            }
            if self.missing.len() > 5000 {
                t += &format!("  ... and {} more\n", self.missing.len() - 5000);
            }
        }
        if !self.unreadable.is_empty() {
            t += "\nUnreadable files:\n";
            for m in self.unreadable.iter().take(1000) {
                t += &format!("  {m}\n");
            }
        }
        t
    }
}

struct LrPhoto {
    id: i64,
    path: String,
    rating: i64,
    pick: i64,
    label: ColorLabel,
    capture: i64,
    master: Option<i64>,
    copy_name: String,
}

/// A converted develop edit.
struct Edit {
    text: String,
    applied: Vec<String>,
    unsupported: Vec<String>,
}

enum Probe {
    Missing,
    Unreadable(String),
    Ok(u64, i64, Box<tseva_raw::RawInfo>),
}

fn read_photos(conn: &Connection, opts: &LrOptions) -> Result<Vec<LrPhoto>, String> {
    let cols = columns(conn, "Adobe_images");
    let copy = if cols.contains("copyname") { "i.copyName" } else { "NULL" };
    let sql = format!(
        "SELECT i.id_local, r.absolutePath, fo.pathFromRoot, f.baseName, f.extension, i.rating, i.pick, i.colorLabels, i.captureTime, i.masterImage, {copy}
         FROM Adobe_images i
         JOIN AgLibraryFile f ON f.id_local = i.rootFile
         JOIN AgLibraryFolder fo ON fo.id_local = f.folder
         JOIN AgLibraryRootFolder r ON r.id_local = fo.rootFolder
         ORDER BY i.id_local"
    );
    let mut st = conn.prepare(&sql).map_err(|e| format!("Couldn't read the photos: {e}"))?;
    let rows = st
        .query_map([], |r| {
            let root: String = r.get::<_, Option<String>>(1)?.unwrap_or_default();
            let from_root: String = r.get::<_, Option<String>>(2)?.unwrap_or_default();
            let base: String = r.get::<_, Option<String>>(3)?.unwrap_or_default();
            let ext: String = r.get::<_, Option<String>>(4)?.unwrap_or_default();
            let root = match opts.relink.iter().find(|(old, _)| same(old, &root)) {
                Some((_, new)) => slashes(&new.to_string_lossy()),
                None => slashes(&root),
            };
            let name = if ext.is_empty() { base } else { format!("{base}.{ext}") };
            Ok(LrPhoto {
                id: r.get(0)?,
                path: native(&format!("{root}{}{name}", from_root.replace('\\', "/"))),
                rating: r.get::<_, Option<f64>>(5)?.unwrap_or(0.0) as i64,
                pick: r.get::<_, Option<f64>>(6)?.unwrap_or(0.0) as i64,
                label: label_from_name(&r.get::<_, Option<String>>(7)?.unwrap_or_default()),
                capture: r.get::<_, Option<String>>(8).ok().flatten().and_then(|t| parse_capture_time(&t)).unwrap_or(0),
                master: r.get::<_, Option<i64>>(9)?,
                copy_name: r.get::<_, Option<String>>(10)?.unwrap_or_default(),
            })
        })
        .map_err(|e| e.to_string())?;
    Ok(rows.flatten().collect())
}

/// Develop settings → TSEVA edits, for the photos in `wanted`.
fn read_edits(conn: &Connection, wanted: &HashSet<i64>) -> HashMap<i64, Edit> {
    let mut out = HashMap::new();
    let Ok(mut st) = conn.prepare("SELECT image, text FROM Adobe_imageDevelopSettings") else { return out };
    let Ok(mut rows) = st.query([]) else { return out };
    while let Ok(Some(r)) = rows.next() {
        let Ok(id) = r.get::<_, i64>(0) else { continue };
        if !wanted.contains(&id) {
            continue;
        }
        let text = match r.get_ref(1) {
            Ok(ValueRef::Text(t)) | Ok(ValueRef::Blob(t)) => String::from_utf8_lossy(t).into_owned(),
            _ => continue,
        };
        let Some(values) = develop_settings(&text) else { continue };
        let conv = tseva_develop::from_lightroom_settings(&values);
        let params_text = if conv.applied.is_empty() { String::new() } else { conv.params.to_text() };
        out.insert(id, Edit { text: params_text, applied: conv.applied, unsupported: conv.unsupported });
    }
    out
}

/// Imports a Lightroom catalog into `cat`. Nothing in `cat` changes until the files have
/// been checked; cancelling before that (or on an error) leaves it as it was.
/// `progress(stage, done, total)` is called from worker threads.
pub fn import(
    cat: &Catalog,
    lrcat: &Path,
    opts: &LrOptions,
    progress: &(dyn Fn(&str, usize, usize) + Sync),
    cancel: &AtomicBool,
) -> Result<LrReport, String> {
    let conn = open(lrcat)?;
    let mut report = LrReport::default();
    let db = |e: rusqlite::Error| e.to_string();

    let all = read_photos(&conn, opts)?;
    let masters: Vec<&LrPhoto> = all.iter().filter(|p| p.master.is_none()).collect();

    // What TSEVA has already.
    let mut known: HashMap<String, i64> = HashMap::new();
    {
        let mut st = cat.conn.prepare("SELECT path, id FROM images").map_err(db)?;
        for row in st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))).map_err(db)? {
            let (p, id) = row.map_err(db)?;
            known.insert(key_of(&p), id);
        }
    }

    // Which photos are new: look at the files (parallel; LibRaw reads headers only).
    let mut todo: Vec<usize> = Vec::new();
    for (i, p) in masters.iter().enumerate() {
        if !known.contains_key(&key_of(&p.path)) {
            todo.push(i);
        }
    }
    let total = todo.len();
    let next = AtomicUsize::new(0);
    let done = AtomicUsize::new(0);
    let probes: Mutex<Vec<(usize, Probe)>> = Mutex::new(Vec::with_capacity(total));
    let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).min(total.max(1));
    std::thread::scope(|s| {
        for _ in 0..threads {
            s.spawn(|| loop {
                if cancel.load(Ordering::Relaxed) {
                    break;
                }
                let k = next.fetch_add(1, Ordering::Relaxed);
                let Some(&i) = todo.get(k) else { break };
                let path = Path::new(&masters[i].path);
                let probe = match file_stamp(path) {
                    Err(_) => Probe::Missing,
                    Ok((size, mtime)) => match tseva_raw::RawFile::open(path) {
                        Ok(raw) => Probe::Ok(size, mtime, Box::new(raw.info())),
                        Err(e) => Probe::Unreadable(e.to_string()),
                    },
                };
                probes.lock().unwrap().push((i, probe));
                progress("Checking files", done.fetch_add(1, Ordering::Relaxed) + 1, total);
            });
        }
    });
    if cancel.load(Ordering::Relaxed) {
        report.cancelled = true;
        return Ok(report);
    }
    let mut probes = probes.into_inner().unwrap();
    probes.sort_by_key(|p| p.0);

    // Map Lightroom ids to TSEVA ids.
    let mut ids: HashMap<i64, i64> = HashMap::new();
    let mut is_new: HashSet<i64> = HashSet::new(); // Lightroom ids of new photos
    for p in &masters {
        if let Some(&id) = known.get(&key_of(&p.path)) {
            ids.insert(p.id, id);
            report.existing += 1;
        }
    }

    // Edits are converted before the catalog is touched.
    let wanted: HashSet<i64> = if opts.edits { all.iter().map(|p| p.id).collect() } else { HashSet::new() };
    let edits = if opts.edits { read_edits(&conn, &wanted) } else { HashMap::new() };
    let keywords = if opts.keywords_text { read_keywords(&conn) } else { HashMap::new() };
    let meta = if opts.keywords_text { read_meta(&conn) } else { HashMap::new() };

    let tx = cat.conn.unchecked_transaction().map_err(db)?;
    let mut folders: HashSet<String> = HashSet::new();
    {
        let mut ins = tx
            .prepare(
                "INSERT OR IGNORE INTO images (path, folder, file_name, file_size, mtime, capture_time, camera, lens,
                    iso, shutter, aperture, focal_len, width, height, flip, duration, crop)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17)",
            )
            .map_err(db)?;
        let mut id_of = tx.prepare("SELECT id FROM images WHERE path = ?1").map_err(db)?;
        let mut unexclude = tx.prepare("DELETE FROM excluded WHERE path = ?1").map_err(db)?;
        let n = probes.len();
        for (k, (i, probe)) in probes.into_iter().enumerate() {
            let p = masters[i];
            match probe {
                Probe::Missing => report.missing.push(p.path.clone()),
                Probe::Unreadable(e) => report.unreadable.push(format!("{}: {e}", p.path)),
                Probe::Ok(size, mtime, info) => {
                    let path = PathBuf::from(&p.path);
                    let key = path_key(&path);
                    let folder = path.parent().map_or_else(String::new, path_key);
                    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    let camera = format!("{} {}", info.make, info.model).trim().to_string();
                    let capture = if info.timestamp > 0 { info.timestamp } else { p.capture };
                    let changed = ins
                        .execute(params![
                            key, folder, name, size as i64, mtime, capture, camera, info.lens, info.iso, info.shutter, info.aperture, info.focal_len,
                            info.width, info.height, info.flip, info.duration, info.crop_factor
                        ])
                        .map_err(db)?;
                    let id = if changed == 1 { tx.last_insert_rowid() } else { id_of.query_row([&key], |r| r.get(0)).map_err(db)? };
                    unexclude.execute([&key]).map_err(db)?;
                    ids.insert(p.id, id);
                    if changed == 1 {
                        is_new.insert(p.id);
                        report.added += 1;
                    } else {
                        report.existing += 1;
                    }
                }
            }
            if k % 500 == 0 {
                progress("Writing the catalog", k, n);
            }
        }
    }
    for p in &masters {
        if ids.contains_key(&p.id) {
            if let Some(parent) = Path::new(&p.path).parent() {
                folders.insert(key_of(&path_key(parent)));
            }
        }
    }
    report.folders = folders.len();

    // Photos whose marks and text are written: new ones, and existing ones if asked.
    let apply = |lr: i64| is_new.contains(&lr) || opts.overwrite_existing;
    let mut setting_counts: BTreeMap<(String, bool), usize> = BTreeMap::new();
    let mut note_edit = |e: &Edit, stored: bool| {
        let mut seen: HashSet<&str> = HashSet::new();
        for n in &e.applied {
            if seen.insert(n) {
                *setting_counts.entry((n.clone(), true)).or_default() += 1;
            }
        }
        for n in &e.unsupported {
            if seen.insert(n) {
                *setting_counts.entry((n.clone(), false)).or_default() += 1;
            }
        }
        if stored {
            report.edits += 1;
        } else if !e.unsupported.is_empty() {
            report.edits_unsupported_only += 1;
        }
    };

    {
        let mut set_marks = tx.prepare("UPDATE images SET rating = ?2, flag = ?3, color_label = ?4 WHERE id = ?1").map_err(db)?;
        let mut set_edit = tx
            .prepare("INSERT INTO edits (image_id, params) VALUES (?1, ?2) ON CONFLICT(image_id) DO UPDATE SET params = excluded.params")
            .map_err(db)?;
        for p in &masters {
            let Some(&id) = ids.get(&p.id) else { continue };
            if !apply(p.id) {
                continue;
            }
            if opts.ratings_labels {
                let flag = match p.pick {
                    1 => Flag::Pick,
                    -1 => Flag::Rejected,
                    _ => Flag::None,
                };
                set_marks.execute(params![id, p.rating.clamp(0, 5), flag as i64, p.label as i64]).map_err(db)?;
            }
            if let Some(e) = edits.get(&p.id) {
                let stored = !e.text.is_empty();
                if stored {
                    set_edit.execute(params![id, e.text]).map_err(db)?;
                }
                note_edit(e, stored);
            }
        }
    }

    // Virtual copies.
    let mut copy_ids: HashMap<i64, i64> = HashMap::new(); // Lightroom id -> TSEVA id (negative)
    if opts.virtual_copies {
        let mut have: HashSet<(i64, String)> = HashSet::new();
        {
            let mut st = tx.prepare("SELECT master, name FROM copies").map_err(db)?;
            for row in st.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))).map_err(db)? {
                have.insert(row.map_err(db)?);
            }
        }
        let mut ins = tx.prepare("INSERT INTO copies (master, name, rating, flag, color_label, params) VALUES (?1, ?2, ?3, ?4, ?5, ?6)").map_err(db)?;
        let mut per_master: HashMap<i64, usize> = HashMap::new();
        for p in all.iter().filter(|p| p.master.is_some()) {
            let Some(&master) = p.master.and_then(|m| ids.get(&m)) else { continue };
            let n = per_master.entry(master).or_default();
            *n += 1;
            let name = if p.copy_name.trim().is_empty() { format!("Copy {n}") } else { p.copy_name.trim().to_string() };
            if !have.insert((master, name.clone())) {
                continue;
            }
            let edit = edits.get(&p.id);
            let params_text = edit.map(|e| e.text.clone()).unwrap_or_default();
            let (rating, flag, label) = if opts.ratings_labels { (p.rating.clamp(0, 5), p.pick.clamp(-1, 1), p.label as i64) } else { (0, 0, 0) };
            ins.execute(params![master, name, rating, flag, label, params_text]).map_err(db)?;
            copy_ids.insert(p.id, -tx.last_insert_rowid());
            report.virtual_copies += 1;
            if let Some(e) = edit {
                note_edit(e, !e.text.is_empty());
            }
        }
    }
    drop(note_edit);

    // Keywords and text.
    if opts.keywords_text {
        let mut kw_ids: HashMap<String, i64> = HashMap::new();
        {
            let mut st = tx.prepare("SELECT id, name FROM keywords").map_err(db)?;
            for row in st.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))).map_err(db)? {
                let (id, n) = row.map_err(db)?;
                kw_ids.insert(n.to_lowercase(), id);
            }
        }
        let mut used: HashSet<i64> = HashSet::new();
        let mut new_kw = tx.prepare("INSERT INTO keywords (name) VALUES (?1)").map_err(db)?;
        let mut link = tx.prepare("INSERT OR IGNORE INTO image_keywords (image_id, keyword_id) VALUES (?1, ?2)").map_err(db)?;
        let targets: Vec<(i64, i64, bool)> = ids
            .iter()
            .map(|(lr, id)| (*lr, *id, apply(*lr)))
            .chain(copy_ids.iter().map(|(lr, id)| (*lr, *id, true)))
            .collect();
        for (lr, id, ok) in &targets {
            if !*ok {
                continue;
            }
            for name in keywords.get(lr).into_iter().flatten() {
                let k = match kw_ids.get(&name.to_lowercase()) {
                    Some(k) => *k,
                    None => {
                        new_kw.execute([name]).map_err(db)?;
                        let k = tx.last_insert_rowid();
                        kw_ids.insert(name.to_lowercase(), k);
                        k
                    }
                };
                link.execute([*id, k]).map_err(db)?;
                used.insert(k);
            }
            if let Some(m) = meta.get(lr) {
                for (col, v) in m {
                    if !v.trim().is_empty() {
                        tx.prepare_cached(&format!("INSERT INTO meta (image_id, {col}) VALUES (?1, ?2) ON CONFLICT(image_id) DO UPDATE SET {col} = excluded.{col}"))
                            .and_then(|mut st| st.execute(params![*id, v.trim()]))
                            .map_err(db)?;
                    }
                }
            }
        }
        report.keywords = used.len();
    }

    // Collections and stacks.
    if opts.collections {
        let colls = read_collections(&conn);
        let mut find = tx.prepare("SELECT id FROM collections WHERE kind = 0 AND name = ?1 COLLATE NOCASE LIMIT 1").map_err(db)?;
        let mut make = tx.prepare("INSERT INTO collections (name, kind, filter) VALUES (?1, 0, '')").map_err(db)?;
        let mut add = tx.prepare("INSERT OR IGNORE INTO collection_images (collection_id, image_id) VALUES (?1, ?2)").map_err(db)?;
        for c in colls {
            if c.smart {
                report.smart_collections.push(c.name);
                continue;
            }
            let existing: Option<i64> = find.query_row([&c.name], |r| r.get(0)).ok();
            let cid = match existing {
                Some(i) => i,
                None => {
                    make.execute([&c.name]).map_err(db)?;
                    tx.last_insert_rowid()
                }
            };
            for lr in &c.members {
                if let Some(id) = ids.get(lr).or_else(|| copy_ids.get(lr)) {
                    add.execute([cid, *id]).map_err(db)?;
                }
            }
            report.collections += 1;
        }
        let mut stacked: HashSet<i64> = HashSet::new();
        {
            let mut st = tx.prepare("SELECT image_id FROM stack_members").map_err(db)?;
            for row in st.query_map([], |r| r.get::<_, i64>(0)).map_err(db)? {
                stacked.insert(row.map_err(db)?);
            }
        }
        let mut new_stack = tx.prepare("INSERT INTO stacks (collapsed) VALUES (?1)").map_err(db)?;
        let mut member = tx.prepare("INSERT OR REPLACE INTO stack_members (image_id, stack, pos) VALUES (?1, ?2, ?3)").map_err(db)?;
        for (collapsed, members) in read_stacks(&conn) {
            let m: Vec<i64> = members.iter().filter_map(|lr| ids.get(lr).copied()).filter(|id| !stacked.contains(id)).collect();
            if m.len() < 2 {
                continue;
            }
            new_stack.execute([i64::from(collapsed)]).map_err(db)?;
            let sid = tx.last_insert_rowid();
            for (pos, id) in m.iter().enumerate() {
                member.execute(params![id, sid, pos as i64]).map_err(db)?;
                stacked.insert(*id);
            }
            report.stacks += 1;
        }
    }

    if cancel.load(Ordering::Relaxed) {
        report.cancelled = true;
        report.added = 0;
        return Ok(report); // the transaction rolls back
    }
    tx.commit().map_err(db)?;
    cat.edit_gen.set(cat.edit_gen.get() + 1);

    report.settings = setting_counts.into_iter().map(|((name, imported), photos)| SettingCount { name, photos, imported }).collect();
    report.settings.sort_by(|a, b| a.imported.cmp(&b.imported).then(b.photos.cmp(&a.photos)).then(a.name.cmp(&b.name)));
    Ok(report)
}

/// Lightroom image id → keyword names (each keyword's own name; the hierarchy is dropped).
fn read_keywords(conn: &Connection) -> HashMap<i64, Vec<String>> {
    let mut out: HashMap<i64, Vec<String>> = HashMap::new();
    let Ok(mut st) = conn.prepare(
        "SELECT ki.image, k.name FROM AgLibraryKeywordImage ki JOIN AgLibraryKeyword k ON k.id_local = ki.tag WHERE k.name IS NOT NULL AND k.name != ''",
    ) else {
        return out;
    };
    if let Ok(rows) = st.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))) {
        for (img, n) in rows.flatten() {
            out.entry(img).or_default().push(n);
        }
    }
    out
}

/// Lightroom image id → (TSEVA meta column, value) from `AgLibraryIPTC`. Which columns
/// exist is looked up first.
fn read_meta(conn: &Connection) -> HashMap<i64, Vec<(&'static str, String)>> {
    let have = columns(conn, "AgLibraryIPTC");
    // (TSEVA column, candidate Lightroom columns): GUESS except caption and copyright.
    let wanted: [(&str, &[&str]); 9] = [
        ("title", &["title"]),
        ("caption", &["caption"]),
        ("creator", &["creator"]),
        ("copyright", &["copyright"]),
        ("headline", &["headline"]),
        ("city", &["city"]),
        ("state", &["state", "stateprovince"]),
        ("country", &["country"]),
        ("location", &["location", "sublocation"]),
    ];
    let cols: Vec<(&str, String)> = wanted.iter().filter_map(|(t, c)| c.iter().find(|c| have.contains(**c)).map(|c| (*t, (*c).to_string()))).collect();
    let mut out: HashMap<i64, Vec<(&'static str, String)>> = HashMap::new();
    if cols.is_empty() || !have.contains("image") {
        return out;
    }
    let sql = format!("SELECT image, {} FROM AgLibraryIPTC", cols.iter().map(|c| c.1.as_str()).collect::<Vec<_>>().join(", "));
    let Ok(mut st) = conn.prepare(&sql) else { return out };
    let Ok(mut rows) = st.query([]) else { return out };
    while let Ok(Some(r)) = rows.next() {
        let Ok(img) = r.get::<_, i64>(0) else { continue };
        let mut v = Vec::new();
        for (i, (t, _)) in cols.iter().enumerate() {
            if let Ok(Some(s)) = r.get::<_, Option<String>>(i + 1) {
                v.push((*t, s));
            }
        }
        out.insert(img, v);
    }
    out
}

struct LrCollection {
    name: String,
    smart: bool,
    members: Vec<i64>,
}

fn read_collections(conn: &Connection) -> Vec<LrCollection> {
    struct Row {
        name: String,
        kind: String,
        parent: Option<i64>,
    }
    let mut rows: HashMap<i64, Row> = HashMap::new();
    if let Ok(mut st) = conn.prepare("SELECT id_local, name, creationId, parent FROM AgLibraryCollection ORDER BY id_local") {
        if let Ok(it) = st.query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                Row { name: r.get::<_, Option<String>>(1)?.unwrap_or_default(), kind: r.get::<_, Option<String>>(2)?.unwrap_or_default(), parent: r.get(3)? },
            ))
        }) {
            rows.extend(it.flatten());
        }
    }
    let mut members: HashMap<i64, Vec<i64>> = HashMap::new();
    if let Ok(mut st) = conn.prepare("SELECT collection, image FROM AgLibraryCollectionImage") {
        if let Ok(it) = st.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))) {
            for (c, i) in it.flatten() {
                members.entry(c).or_default().push(i);
            }
        }
    }
    let mut ids: Vec<i64> = rows.keys().copied().collect();
    ids.sort_unstable();
    let mut out = Vec::new();
    for id in ids {
        let r = &rows[&id];
        let smart = r.kind.ends_with("smart_collection");
        if !(smart || r.kind.ends_with("library.collection")) || r.name.trim().is_empty() {
            continue; // collection sets, publish services and the like
        }
        // "Set / Sub set / Collection".
        let mut parts = vec![r.name.trim().to_string()];
        let mut p = r.parent;
        for _ in 0..8 {
            let Some(pr) = p.and_then(|p| rows.get(&p)) else { break };
            if !pr.name.trim().is_empty() {
                parts.push(pr.name.trim().to_string());
            }
            p = pr.parent;
        }
        parts.reverse();
        out.push(LrCollection { name: parts.join(" / "), smart, members: members.remove(&id).unwrap_or_default() });
    }
    out
}

/// (collapsed, Lightroom image ids top first) per stack.
fn read_stacks(conn: &Connection) -> Vec<(bool, Vec<i64>)> {
    let sc = columns(conn, "AgLibraryFolderStack");
    let collapsed: HashMap<i64, bool> = if sc.contains("collapsed") {
        conn.prepare("SELECT id_local, collapsed FROM AgLibraryFolderStack")
            .and_then(|mut st| st.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, Option<f64>>(1)?.unwrap_or(1.0) != 0.0))).map(|it| it.flatten().collect()))
            .unwrap_or_default()
    } else {
        HashMap::new()
    };
    let order = if columns(conn, "AgLibraryFolderStackImage").contains("position") { "position" } else { "image" };
    let mut out: Vec<(i64, Vec<i64>)> = Vec::new();
    if let Ok(mut st) = conn.prepare(&format!("SELECT stack, image FROM AgLibraryFolderStackImage ORDER BY stack, {order}")) {
        if let Ok(it) = st.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))) {
            for (s, i) in it.flatten() {
                match out.last_mut() {
                    Some((ls, v)) if *ls == s => v.push(i),
                    _ => out.push((s, vec![i])),
                }
            }
        }
    }
    out.into_iter().map(|(s, v)| (collapsed.get(&s).copied().unwrap_or(true), v)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_lrtemplate_presets() {
        let t = "s = { id = \"A1\", internalName = \"Warm Fade\", title = \"Warm Fade\", type = \"Develop\",\n value = { settings = { Exposure2012 = 0.35, Temperature = 6000, ToneCurvePV2012 = { 0, 20, 255, 240, }, }, uuid = \"A1\", }, version = 0, }";
        let (title, v) = lrtemplate_settings(t).unwrap();
        assert_eq!(title, "Warm Fade");
        assert!(v.contains(&("Exposure2012".to_string(), "0.35".to_string())));
        assert!(v.iter().any(|(k, c)| k == "ToneCurvePV2012" && c == "0, 20;255, 240"));
        assert!(lrtemplate_settings("s = { title = \"x\", value = { }, }").is_none());
    }

    const DEVELOP: &str = "s = { Exposure2012 = 0.5, Contrast2012 = 20, Highlights2012 = -40, WhiteBalance = \"Custom\", Temperature = 5200, \
        ToneCurvePV2012 = { 0, 0, 128, 140, 255, 255, }, CropTop = 0.1, CropLeft = 0.05, CropBottom = 0.9, CropRight = 0.95, CropAngle = 1.5, \
        GrainAmount = 30, CameraProfile = \"Adobe Standard\", ConvertToGrayscale = false, RetouchAreas = {}, \
        MaskGroupBasedCorrections = { { CorrectionName = \"AI Sky\", CorrectionAmount = 1, }, }, }";

    #[test]
    fn lua_parser() {
        let v = develop_settings(DEVELOP).unwrap();
        let get = |k: &str| v.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str());
        assert_eq!(get("Exposure2012"), Some("0.5"));
        assert_eq!(get("Highlights2012"), Some("-40"));
        assert_eq!(get("WhiteBalance"), Some("Custom"));
        assert_eq!(get("ToneCurvePV2012"), Some("0, 0;128, 140;255, 255"));
        assert_eq!(get("ConvertToGrayscale"), Some("false"));
        assert_eq!(get("RetouchAreas"), Some("{}"));
        assert_eq!(get("MaskGroupBasedCorrections"), Some("{table}"));
        // Escapes, comments, bracket keys, semicolons.
        let t = parse_lua_table("-- c\nx = { [\"a b\"] = 'q\\\"\\65', n = -1.5e1; 7, }").unwrap();
        assert_eq!(t[0], (Some("a b".into()), Lua::Str("q\"A".into())));
        assert_eq!(t[1], (Some("n".into()), Lua::Num(-15.0)));
        assert_eq!(t[2], (None, Lua::Num(7.0)));
        assert!(parse_lua_table("s = { a = ").is_none());
        assert!(parse_lua_table("garbage").is_none());
    }

    #[test]
    fn uri_is_escaped() {
        assert_eq!(uri(Path::new("C:\\My Photos\\a#b.lrcat")), "file:///C:/My%20Photos/a%23b.lrcat?immutable=1");
        assert_eq!(uri(Path::new("/tmp/x.lrcat")), "file:///tmp/x.lrcat?immutable=1");
    }

    /// A catalog with the real table and column names (only the ones read here).
    fn make_lrcat(path: &Path, root: &str) {
        let c = Connection::open(path).unwrap();
        c.execute_batch(
            "CREATE TABLE AgLibraryRootFolder (id_local INTEGER PRIMARY KEY, absolutePath TEXT, name TEXT);
             CREATE TABLE AgLibraryFolder (id_local INTEGER PRIMARY KEY, pathFromRoot TEXT, rootFolder INTEGER);
             CREATE TABLE AgLibraryFile (id_local INTEGER PRIMARY KEY, baseName TEXT, extension TEXT, folder INTEGER);
             CREATE TABLE Adobe_images (id_local INTEGER PRIMARY KEY, rating REAL, pick REAL, colorLabels TEXT, captureTime TEXT, rootFile INTEGER, masterImage INTEGER, copyName TEXT);
             CREATE TABLE AgLibraryKeyword (id_local INTEGER PRIMARY KEY, name TEXT, parent INTEGER);
             CREATE TABLE AgLibraryKeywordImage (id_local INTEGER PRIMARY KEY, image INTEGER, tag INTEGER);
             CREATE TABLE AgLibraryCollection (id_local INTEGER PRIMARY KEY, creationId TEXT, name TEXT, parent INTEGER);
             CREATE TABLE AgLibraryCollectionImage (id_local INTEGER PRIMARY KEY, collection INTEGER, image INTEGER);
             CREATE TABLE AgLibraryIPTC (id_local INTEGER PRIMARY KEY, image INTEGER, caption TEXT, copyright TEXT);
             CREATE TABLE Adobe_imageDevelopSettings (id_local INTEGER PRIMARY KEY, image INTEGER, text TEXT, hasDevelopAdjustmentsEx REAL);
             CREATE TABLE AgLibraryFolderStack (id_local INTEGER PRIMARY KEY, collapsed REAL);
             CREATE TABLE AgLibraryFolderStackImage (id_local INTEGER PRIMARY KEY, stack INTEGER, image INTEGER, position REAL);",
        )
        .unwrap();
        c.execute("INSERT INTO AgLibraryRootFolder VALUES (1, ?1, 'Photos')", [root]).unwrap();
        c.execute_batch(
            "INSERT INTO AgLibraryFolder VALUES (10, '', 1), (11, 'day2/', 1);
             INSERT INTO AgLibraryFile VALUES (100, 'a', 'jpg', 10), (101, 'b', 'jpg', 11), (102, 'gone', 'jpg', 10), (103, 'c', 'jpg', 10);
             INSERT INTO Adobe_images VALUES
               (1000, 4, 1, 'Red', '2024-05-01T10:00:00', 100, NULL, NULL),
               (1001, 2, -1, '', '2024-05-01T11:00:00', 101, NULL, NULL),
               (1002, 5, 0, 'Blue', '2024-05-01T12:00:00', 102, NULL, NULL),
               (1003, 0, 0, '', '2024-05-01T13:00:00', 103, NULL, NULL),
               (1004, 3, 0, 'Green', '2024-05-01T10:00:00', 100, 1000, 'B&W version');
             INSERT INTO AgLibraryKeyword VALUES (1, NULL, NULL), (2, 'Wedding', 1), (3, 'Smith', 2);
             INSERT INTO AgLibraryKeywordImage VALUES (1, 1000, 3), (2, 1000, 2), (3, 1001, 2);
             INSERT INTO AgLibraryCollection VALUES
               (20, 'com.adobe.ag.library.group', 'Clients', NULL),
               (21, 'com.adobe.ag.library.collection', 'Smiths', 20),
               (22, 'com.adobe.ag.library.smart_collection', 'Five stars', NULL);
             INSERT INTO AgLibraryCollectionImage VALUES (1, 21, 1000), (2, 21, 1001), (3, 21, 1002);
             INSERT INTO AgLibraryIPTC VALUES (1, 1000, 'The first kiss', '(c) Smith');
             INSERT INTO AgLibraryFolderStack VALUES (30, 1);
             INSERT INTO AgLibraryFolderStackImage VALUES (1, 30, 1000, 1), (2, 30, 1003, 2);",
        )
        .unwrap();
        let tx = |img: i64, text: &str, flag: i64| c.execute("INSERT INTO Adobe_imageDevelopSettings (image, text, hasDevelopAdjustmentsEx) VALUES (?1, ?2, ?3)", params![img, text, flag]).unwrap();
        tx(1000, DEVELOP, 1);
        tx(1001, "s = { Exposure2012 = 0, MaskGroupBasedCorrections = { { a = 1, }, }, }", 1);
        tx(1004, "s = { Saturation = -100, }", 1);
    }

    #[test]
    fn imports_a_synthetic_catalog() {
        let dir = std::env::temp_dir().join(format!("tseva-lrcat-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let old_root = dir.join("Old");
        let new_root = dir.join("Photos");
        std::fs::create_dir_all(new_root.join("day2")).unwrap();
        let px = image::RgbImage::from_pixel(8, 8, image::Rgb([200, 100, 50]));
        for f in ["a.jpg", "day2/b.jpg", "c.jpg"] {
            px.save(new_root.join(f)).unwrap();
        }
        let lr = dir.join("test.lrcat");
        make_lrcat(&lr, &format!("{}/", old_root.to_string_lossy().replace('\\', "/")));

        let s = summary(&lr).unwrap();
        assert_eq!((s.photos, s.virtual_copies, s.folders, s.keywords, s.collections, s.smart_collections, s.edited, s.stacks), (4, 1, 2, 2, 1, 1, 3, 1));
        assert!(!s.roots[0].exists && s.roots[0].photos == 4);

        // The catalog file is never changed.
        let before = std::fs::read(&lr).unwrap();
        let cat = Catalog::open_in_memory().unwrap();
        let opts = LrOptions { relink: vec![(s.roots[0].path.clone(), new_root.clone())], ..Default::default() };
        let r = import(&cat, &lr, &opts, &|_, _, _| {}, &AtomicBool::new(false)).unwrap();
        assert_eq!(std::fs::read(&lr).unwrap(), before);
        assert_eq!((r.added, r.existing, r.missing.len(), r.unreadable.len()), (3, 0, 1, 0), "{r:?}");
        assert!(r.missing[0].ends_with("gone.jpg"));
        assert_eq!((r.folders, r.keywords, r.collections, r.stacks, r.virtual_copies), (2, 2, 1, 1, 1));
        assert_eq!(r.smart_collections, vec!["Five stars".to_string()]);

        let all = cat.all_images().unwrap();
        let a = all.iter().find(|i| i.file_name == "a.jpg" && i.id > 0).unwrap();
        assert_eq!((a.rating, a.flag, a.color_label), (4, Flag::Pick, ColorLabel::Red));
        let b = all.iter().find(|i| i.file_name == "b.jpg").unwrap();
        assert_eq!((b.rating, b.flag, b.color_label), (2, Flag::Rejected, ColorLabel::None));
        assert!(a.path.starts_with(&new_root));
        // Keywords (leaf names only) and text.
        let kws = cat.image_keywords().unwrap();
        assert_eq!(kws[&a.id], vec!["Smith".to_string(), "Wedding".to_string()]);
        assert_eq!(cat.metadata().unwrap()[&a.id].get(crate::MetaField::Caption), "The first kiss");
        // Collection "Clients / Smiths" holds the two photos that exist.
        let cols = cat.collections().unwrap();
        let c = cols.iter().find(|c| c.name == "Clients / Smiths").unwrap();
        assert_eq!(c.count, 2);
        // Stack of a.jpg and c.jpg, a on top.
        let st = cat.stacks().unwrap();
        assert_eq!(st.len(), 1);
        assert_eq!(st[0].members[0], a.id);
        // Edit: crop, exposure, curve, white balance; the copy has its own.
        let text = cat.edit_params(a.id).unwrap().unwrap();
        let p = tseva_develop::Params::from_text(&text);
        assert_eq!((p.exposure, p.contrast, p.highlights), (0.5, 20.0, -40.0));
        assert!((p.crop_l - 0.05).abs() < 1e-6 && (p.crop_t - 0.1).abs() < 1e-6 && (p.crop_r - 0.05).abs() < 1e-6 && (p.crop_b - 0.1).abs() < 1e-6);
        assert_eq!(p.angle, 1.5);
        assert_eq!(p.curve.points().len(), 3);
        assert!(p.temp != 0.0);
        assert_eq!(p.look.get("grain.amount"), 30.0);
        let copy = all.iter().find(|i| i.id < 0).unwrap();
        assert_eq!(copy.rating, 3);
        assert_eq!(copy.color_label, ColorLabel::Green);
        assert_eq!(tseva_develop::Params::from_text(&cat.edit_params(copy.id).unwrap().unwrap()).saturation, -100.0);
        // Photo 1001 only had masks: no edit stored, counted as unsupported.
        assert!(cat.edit_params(b.id).unwrap().is_none());
        assert_eq!(r.edits, 2);
        assert_eq!(r.edits_unsupported_only, 1);
        let find = |n: &str| r.settings.iter().find(|s| s.name == n).unwrap_or_else(|| panic!("{n} missing in {:?}", r.settings));
        assert!(!find("MaskGroupBasedCorrections").imported && find("MaskGroupBasedCorrections").photos == 2);
        assert!(find("GrainAmount").imported);
        let text = r.to_text(&lr);
        assert!(text.contains("Masks (subject, sky, brush, gradients): 2 photos - not imported"), "{text}");
        assert!(text.contains("GrainAmount: 1 photos - imported"));
        assert!(text.contains("Smart collections not imported"));

        // Import again: nothing is duplicated, and marks are kept unless overwriting.
        cat.set_rating(a.id, 1).unwrap();
        let r2 = import(&cat, &lr, &opts, &|_, _, _| {}, &AtomicBool::new(false)).unwrap();
        assert_eq!((r2.added, r2.existing), (0, 3));
        assert_eq!(cat.image(a.id).unwrap().unwrap().rating, 1);
        assert_eq!(cat.all_images().unwrap().len(), 4);
        let r3 = import(&cat, &lr, &LrOptions { overwrite_existing: true, ..opts.clone() }, &|_, _, _| {}, &AtomicBool::new(false)).unwrap();
        assert_eq!(r3.added, 0);
        assert_eq!(cat.image(a.id).unwrap().unwrap().rating, 4);

        // Unticked groups leave things out; cancelling changes nothing.
        let cat2 = Catalog::open_in_memory().unwrap();
        let none = LrOptions { ratings_labels: false, keywords_text: false, collections: false, edits: false, virtual_copies: false, ..opts.clone() };
        let r4 = import(&cat2, &lr, &none, &|_, _, _| {}, &AtomicBool::new(false)).unwrap();
        assert_eq!((r4.added, r4.keywords, r4.collections, r4.edits, r4.virtual_copies), (3, 0, 0, 0, 0));
        assert!(cat2.collections().unwrap().is_empty() && cat2.edit_params(cat2.all_images().unwrap()[0].id).unwrap().is_none());
        let cat3 = Catalog::open_in_memory().unwrap();
        let r5 = import(&cat3, &lr, &opts, &|_, _, _| {}, &AtomicBool::new(true)).unwrap();
        assert!(r5.cancelled && cat3.all_images().unwrap().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
