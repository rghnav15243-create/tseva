//! Photo catalog: one SQLite file holding metadata, ratings, flags and labels.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::UNIX_EPOCH;

use lumen_cull::{Analysis, SubjectKind, ANALYSIS_VERSION, ANALYSIS_VERSION_NO_AI};
use rusqlite::{params, Connection, OptionalExtension};

pub use rusqlite::Error as DbError;

mod library;
mod people;
pub use people::{FaceRow, NewFace, Person};
pub mod xmp;
pub use library::{format_capture_time, parse_capture_time, Collection, CollectionKind, FolderInfo, Meta, MetaField, Stack};

#[derive(Debug)]
pub enum ImportError {
    Io(std::io::Error),
    Db(DbError),
}

impl std::fmt::Display for ImportError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ImportError::Io(e) => write!(f, "cannot read folder: {e}"),
            ImportError::Db(e) => write!(f, "catalog error: {e}"),
        }
    }
}

impl std::error::Error for ImportError {}

impl From<DbError> for ImportError {
    fn from(e: DbError) -> Self {
        ImportError::Db(e)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Flag {
    Rejected = -1,
    #[default]
    None = 0,
    Pick = 1,
}

impl Flag {
    fn from_i64(v: i64) -> Self {
        match v {
            -1 => Flag::Rejected,
            1 => Flag::Pick,
            _ => Flag::None,
        }
    }
}

/// Colour labels, numbered like Lightroom's keys 6–9 (+ purple).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ColorLabel {
    #[default]
    None = 0,
    Red = 1,
    Yellow = 2,
    Green = 3,
    Blue = 4,
    Purple = 5,
}

impl ColorLabel {
    fn from_i64(v: i64) -> Self {
        match v {
            1 => ColorLabel::Red,
            2 => ColorLabel::Yellow,
            3 => ColorLabel::Green,
            4 => ColorLabel::Blue,
            5 => ColorLabel::Purple,
            _ => ColorLabel::None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ImageRecord {
    pub id: i64,
    pub path: PathBuf,
    pub file_name: String,
    pub file_size: u64,
    pub mtime: i64,
    pub capture_time: i64,
    pub camera: String,
    pub lens: String,
    pub iso: f32,
    pub shutter: f32,
    pub aperture: f32,
    pub focal_len: f32,
    pub width: u32,
    pub height: u32,
    pub flip: i32,
    pub rating: u8,
    pub flag: Flag,
    pub color_label: ColorLabel,
    /// Videos: length in seconds (0 for photos).
    pub duration: f32,
    /// Sensor crop factor as read from the file (0 = not known; see [`ImageRecord::crop_factor`]).
    pub crop: f32,
}

impl ImageRecord {
    /// True for videos (MP4, MOV, …), decided by the file's extension.
    pub fn is_video(&self) -> bool {
        lumen_raw::is_video_path(&self.path)
    }

    /// The sensor's crop factor: from the file when it said, else guessed from the camera.
    pub fn crop_factor(&self) -> f32 {
        if self.crop > 0.0 {
            self.crop
        } else {
            lumen_raw::crop_factor_guess(&self.camera)
        }
    }
}

#[derive(Debug, Default, Clone)]
pub struct ImportReport {
    pub added: usize,
    pub updated: usize,
    pub unchanged: usize,
    pub removed: usize,
    pub failed: Vec<(PathBuf, String)>,
}

pub struct Catalog {
    conn: Connection,
    /// Goes up whenever a photo's edit is stored, so the app knows when its cached
    /// "edited" set is stale (no query per frame).
    edit_gen: std::cell::Cell<u64>,
    /// "Include Subfolders": a folder shows (and reads) the photos of its subfolders too.
    subfolders: std::cell::Cell<bool>,
}

/// The catalog's layout version (PRAGMA user_version). Older catalogs are brought up to
/// date when opened; nothing in them is lost.
const SCHEMA_VERSION: i64 = 4;

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS images (
    id           INTEGER PRIMARY KEY,
    path         TEXT NOT NULL UNIQUE,
    folder       TEXT NOT NULL,
    file_name    TEXT NOT NULL,
    file_size    INTEGER NOT NULL,
    mtime        INTEGER NOT NULL,
    capture_time INTEGER NOT NULL DEFAULT 0,
    camera       TEXT NOT NULL DEFAULT '',
    lens         TEXT NOT NULL DEFAULT '',
    iso          REAL NOT NULL DEFAULT 0,
    shutter      REAL NOT NULL DEFAULT 0,
    aperture     REAL NOT NULL DEFAULT 0,
    focal_len    REAL NOT NULL DEFAULT 0,
    width        INTEGER NOT NULL DEFAULT 0,
    height       INTEGER NOT NULL DEFAULT 0,
    flip         INTEGER NOT NULL DEFAULT 0,
    rating       INTEGER NOT NULL DEFAULT 0,
    flag         INTEGER NOT NULL DEFAULT 0,
    color_label  INTEGER NOT NULL DEFAULT 0,
    duration     REAL NOT NULL DEFAULT 0,
    crop         REAL NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS images_by_folder ON images(folder, capture_time, file_name);
CREATE TABLE IF NOT EXISTS settings (key TEXT PRIMARY KEY, value TEXT NOT NULL);
-- Files left out on import or removed from the catalog: re-reading the folder skips them.
CREATE TABLE IF NOT EXISTS excluded (path TEXT PRIMARY KEY);
-- Virtual copies: another version of a photo with its own edit and marks, no extra file.
-- They show up as photos whose id is minus the copy's id.
CREATE TABLE IF NOT EXISTS copies (
    id          INTEGER PRIMARY KEY,
    master      INTEGER NOT NULL REFERENCES images(id) ON DELETE CASCADE,
    name        TEXT NOT NULL,
    rating      INTEGER NOT NULL DEFAULT 0,
    flag        INTEGER NOT NULL DEFAULT 0,
    color_label INTEGER NOT NULL DEFAULT 0,
    params      TEXT NOT NULL DEFAULT ''
);
CREATE TABLE IF NOT EXISTS edits (
    image_id INTEGER PRIMARY KEY REFERENCES images(id) ON DELETE CASCADE,
    params   TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS analysis (
    image_id   INTEGER PRIMARY KEY REFERENCES images(id) ON DELETE CASCADE,
    version    INTEGER NOT NULL,
    sharpness  REAL NOT NULL,
    detail     REAL NOT NULL,
    mean_luma  REAL NOT NULL,
    clip_hi    REAL NOT NULL,
    clip_lo    REAL NOT NULL,
    dhash      INTEGER NOT NULL,
    look       BLOB,
    faces         INTEGER NOT NULL DEFAULT 0,
    eyes_closed   INTEGER NOT NULL DEFAULT 0,
    smiling       INTEGER NOT NULL DEFAULT 0,
    subject_sharp REAL NOT NULL DEFAULT -1,
    subject       INTEGER NOT NULL DEFAULT 0
);
-- Version 2: library organisation. Photo ids here may be negative (virtual copies).
CREATE TABLE IF NOT EXISTS keywords (id INTEGER PRIMARY KEY, name TEXT NOT NULL UNIQUE COLLATE NOCASE);
CREATE TABLE IF NOT EXISTS image_keywords (
    image_id   INTEGER NOT NULL,
    keyword_id INTEGER NOT NULL,
    PRIMARY KEY (image_id, keyword_id)
);
CREATE INDEX IF NOT EXISTS image_keywords_by_keyword ON image_keywords(keyword_id);
CREATE TABLE IF NOT EXISTS meta (
    image_id  INTEGER PRIMARY KEY,
    title     TEXT NOT NULL DEFAULT '',
    caption   TEXT NOT NULL DEFAULT '',
    creator   TEXT NOT NULL DEFAULT '',
    copyright TEXT NOT NULL DEFAULT '',
    headline  TEXT NOT NULL DEFAULT '',
    city      TEXT NOT NULL DEFAULT '',
    state     TEXT NOT NULL DEFAULT '',
    country   TEXT NOT NULL DEFAULT '',
    location  TEXT NOT NULL DEFAULT ''
);
-- kind: 0 collection, 1 smart collection (filter), 2 the Quick Collection.
CREATE TABLE IF NOT EXISTS collections (
    id     INTEGER PRIMARY KEY,
    name   TEXT NOT NULL,
    kind   INTEGER NOT NULL DEFAULT 0,
    filter TEXT NOT NULL DEFAULT ''
);
CREATE TABLE IF NOT EXISTS collection_images (
    collection_id INTEGER NOT NULL,
    image_id      INTEGER NOT NULL,
    PRIMARY KEY (collection_id, image_id)
);
CREATE TABLE IF NOT EXISTS stacks (id INTEGER PRIMARY KEY, collapsed INTEGER NOT NULL DEFAULT 1);
CREATE TABLE IF NOT EXISTS stack_members (
    image_id INTEGER PRIMARY KEY,
    stack    INTEGER NOT NULL,
    pos      INTEGER NOT NULL
);
-- Version 3: the Folders panel's favourites and colour labels (by folder path), and
-- visual fingerprints for Auto-Stack by similarity (redone when the file changes).
CREATE TABLE IF NOT EXISTS folders (
    path     TEXT PRIMARY KEY,
    favorite INTEGER NOT NULL DEFAULT 0,
    label    INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS fingerprints (
    image_id INTEGER PRIMARY KEY,
    mtime    INTEGER NOT NULL,
    dhash    INTEGER NOT NULL,
    look     BLOB NOT NULL,
    hist     BLOB NOT NULL
);
";

const SELECT_COLS: &str = "id, path, file_name, file_size, mtime, capture_time, camera, lens, iso, \
    shutter, aperture, focal_len, width, height, flip, rating, flag, color_label, duration, crop";

fn row_to_record(r: &rusqlite::Row<'_>) -> rusqlite::Result<ImageRecord> {
    Ok(ImageRecord {
        id: r.get(0)?,
        path: PathBuf::from(r.get::<_, String>(1)?),
        file_name: r.get(2)?,
        file_size: r.get::<_, i64>(3)? as u64,
        mtime: r.get(4)?,
        capture_time: r.get(5)?,
        camera: r.get(6)?,
        lens: r.get(7)?,
        iso: r.get::<_, f64>(8)? as f32,
        shutter: r.get::<_, f64>(9)? as f32,
        aperture: r.get::<_, f64>(10)? as f32,
        focal_len: r.get::<_, f64>(11)? as f32,
        width: r.get::<_, i64>(12)? as u32,
        height: r.get::<_, i64>(13)? as u32,
        flip: r.get::<_, i64>(14)? as i32,
        rating: r.get::<_, i64>(15)?.clamp(0, 5) as u8,
        flag: Flag::from_i64(r.get(16)?),
        color_label: ColorLabel::from_i64(r.get(17)?),
        duration: r.get::<_, f64>(18)? as f32,
        crop: r.get::<_, f64>(19)? as f32,
    })
}

fn path_key(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

/// Size and modification time (unix seconds), used to detect changed files.
pub fn file_stamp(path: &Path) -> std::io::Result<(u64, i64)> {
    let md = std::fs::metadata(path)?;
    let mtime = md
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    Ok((md.len(), mtime))
}

/// Photos (RAW, JPEG, PNG, TIFF, HEIC) directly inside `folder` (not recursive), sorted by
/// name. A JPEG/HEIC with a RAW of the same name beside it counts as part of that RAW.
pub fn list_photo_files(folder: &Path) -> std::io::Result<Vec<PathBuf>> {
    let files = std::fs::read_dir(folder)?.filter_map(|e| e.ok().map(|e| e.path())).filter(|p| p.is_file());
    let mut files = lumen_raw::photo_files(files);
    files.sort();
    Ok(files)
}

/// Older name of [`list_photo_files`].
pub fn list_raw_files(folder: &Path) -> std::io::Result<Vec<PathBuf>> {
    list_photo_files(folder)
}

/// Photos in `folder` and its subfolders, up to `depth` levels down (hidden folders
/// skipped), folder by folder in name order. Only `folder` itself must be readable.
pub fn list_photo_files_deep(folder: &Path, depth: u32) -> std::io::Result<Vec<PathBuf>> {
    let mut out = list_photo_files(folder)?;
    if depth > 0 {
        let mut subs: Vec<PathBuf> = std::fs::read_dir(folder)?
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_dir() && !p.file_name().is_some_and(|n| n.to_string_lossy().starts_with('.')))
            .collect();
        subs.sort();
        for d in subs {
            if let Ok(mut v) = list_photo_files_deep(&d, depth - 1) {
                out.append(&mut v);
            }
        }
    }
    Ok(out)
}

/// How deep "Include Subfolders" looks.
pub const SUBFOLDER_DEPTH: u32 = 8;
const SUBFOLDERS_KEY: &str = "include_subfolders";

impl Catalog {
    pub fn open(path: &Path) -> Result<Self, DbError> {
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let conn = Connection::open(path)?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        conn.execute_batch(SCHEMA)?;
        // Older catalogs: add columns that were introduced later.
        for (col, def) in [
            ("look", "BLOB"),
            ("faces", "INTEGER NOT NULL DEFAULT 0"),
            ("eyes_closed", "INTEGER NOT NULL DEFAULT 0"),
            ("smiling", "INTEGER NOT NULL DEFAULT 0"),
            ("subject_sharp", "REAL NOT NULL DEFAULT -1"),
            ("subject", "INTEGER NOT NULL DEFAULT 0"),
        ] {
            let exists: bool = conn
                .prepare("SELECT 1 FROM pragma_table_info('analysis') WHERE name = ?1")?
                .exists([col])?;
            if !exists {
                conn.execute_batch(&format!("ALTER TABLE analysis ADD COLUMN {col} {def}"))?;
            }
        }
        // Older catalogs: video length and sensor crop factor (older Lumen versions ignore them).
        for (col, def) in [("duration", "REAL NOT NULL DEFAULT 0"), ("crop", "REAL NOT NULL DEFAULT 0")] {
            let exists: bool = conn.prepare("SELECT 1 FROM pragma_table_info('images') WHERE name = ?1")?.exists([col])?;
            if !exists {
                conn.execute_batch(&format!("ALTER TABLE images ADD COLUMN {col} {def}"))?;
            }
        }
        // Version 2 catalogs: the IPTC fields of the metadata panel.
        for col in ["creator", "copyright", "headline", "city", "state", "country", "location"] {
            let exists: bool = conn.prepare("SELECT 1 FROM pragma_table_info('meta') WHERE name = ?1")?.exists([col])?;
            if !exists {
                conn.execute_batch(&format!("ALTER TABLE meta ADD COLUMN {col} TEXT NOT NULL DEFAULT ''"))?;
            }
        }
        // Version 4: duplicates, faces and Visual Search (people.rs).
        people::migrate_v4(&conn)?;
        // Version 1 and 2 catalogs got the newer tables from SCHEMA above.
        let v: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
        if v < SCHEMA_VERSION {
            conn.pragma_update(None, "user_version", SCHEMA_VERSION)?;
        }
        let c = Self { conn, edit_gen: Default::default(), subfolders: Default::default() };
        c.subfolders.set(c.setting(SUBFOLDERS_KEY)?.as_deref() == Some("1"));
        Ok(c)
    }

    pub fn open_in_memory() -> Result<Self, DbError> {
        let conn = Connection::open_in_memory()?;
        conn.execute_batch(SCHEMA)?;
        people::migrate_v4(&conn)?;
        let c = Self { conn, edit_gen: Default::default(), subfolders: Default::default() };
        c.subfolders.set(c.setting(SUBFOLDERS_KEY)?.as_deref() == Some("1"));
        Ok(c)
    }

    /// Whether a folder includes its subfolders' photos (remembered in the catalog).
    pub fn include_subfolders(&self) -> bool {
        self.subfolders.get()
    }

    pub fn set_include_subfolders(&self, on: bool) -> Result<(), DbError> {
        self.subfolders.set(on);
        self.set_setting(SUBFOLDERS_KEY, if on { "1" } else { "0" })
    }

    /// SQL condition on column `col` for "in this folder" (with its subfolders when they are
    /// included), using parameters ?1 and ?2, and those two values.
    fn folder_scope(&self, folder: &Path, col: &str) -> (String, [String; 2]) {
        let key = path_key(folder);
        let mut prefix = key.clone();
        if !prefix.ends_with(['\\', '/']) {
            prefix.push(std::path::MAIN_SEPARATOR);
        }
        let cond = if self.subfolders.get() {
            format!("({col} = ?1 OR substr({col}, 1, length(?2)) = ?2)")
        } else {
            format!("({col} = ?1 AND ?2 = ?2)")
        };
        (cond, [key, prefix])
    }

    /// Changes whenever any photo's edit is stored.
    pub fn edit_generation(&self) -> u64 {
        self.edit_gen.get()
    }

    /// Scans `folder`, reads metadata of new/changed RAW files in parallel, and
    /// syncs the catalog. Ratings and flags of unchanged files are kept.
    /// `progress(done, total)` is called from worker threads.
    pub fn import_folder(
        &mut self,
        folder: &Path,
        progress: &(dyn Fn(usize, usize) + Sync),
    ) -> Result<ImportReport, ImportError> {
        self.import_folder_with(folder, self.subfolders.get(), progress)
    }

    /// [`Catalog::import_folder`], with or without the subfolders whatever the setting.
    pub fn import_folder_with(
        &mut self,
        folder: &Path,
        subfolders: bool,
        progress: &(dyn Fn(usize, usize) + Sync),
    ) -> Result<ImportReport, ImportError> {
        let files = if subfolders { list_photo_files_deep(folder, SUBFOLDER_DEPTH) } else { list_photo_files(folder) }.map_err(ImportError::Io)?;

        let mut known: HashMap<String, (i64, u64, i64)> = HashMap::new();
        {
            let saved = self.subfolders.replace(subfolders);
            let (cond, args) = self.folder_scope(folder, "folder");
            self.subfolders.set(saved);
            let mut st = self.conn.prepare(&format!("SELECT path, id, file_size, mtime FROM images WHERE {cond}"))?;
            let rows = st.query_map(args, |r| {
                Ok((r.get::<_, String>(0)?, (r.get(1)?, r.get::<_, i64>(2)? as u64, r.get(3)?)))
            })?;
            for row in rows {
                let (p, v) = row?;
                known.insert(p, v);
            }
        }

        let mut report = ImportReport::default();
        let mut added_ids: Vec<(i64, PathBuf)> = Vec::new();
        let mut todo: Vec<(PathBuf, u64, i64)> = Vec::new();
        let mut present = std::collections::HashSet::new();
        let excluded: std::collections::HashSet<String> = {
            let mut st = self.conn.prepare("SELECT path FROM excluded")?;
            let rows = st.query_map([], |r| r.get::<_, String>(0))?;
            rows.collect::<Result<_, _>>()?
        };
        for f in &files {
            let key = path_key(f);
            if excluded.contains(&key) {
                continue;
            }
            present.insert(key.clone());
            let Ok((size, mtime)) = file_stamp(f) else { continue };
            match known.get(&key) {
                Some(&(_, s, m)) if s == size && m == mtime => report.unchanged += 1,
                _ => todo.push((f.clone(), size, mtime)),
            }
        }

        // Parallel metadata reads (LibRaw only reads file headers here).
        let total = todo.len();
        let next = AtomicUsize::new(0);
        let done = AtomicUsize::new(0);
        let results: Mutex<Vec<(usize, Result<lumen_raw::RawInfo, String>)>> = Mutex::new(Vec::with_capacity(total));
        let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).min(total.max(1));
        std::thread::scope(|s| {
            for _ in 0..threads {
                s.spawn(|| loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some((path, _, _)) = todo.get(i) else { break };
                    let r = lumen_raw::RawFile::open(path).map(|raw| raw.info()).map_err(|e| e.to_string());
                    results.lock().unwrap().push((i, r));
                    progress(done.fetch_add(1, Ordering::Relaxed) + 1, total);
                });
            }
        });

        let mut gone: Vec<i64> = Vec::new();
        let tx = self.conn.transaction()?;
        {
            let mut upsert = tx.prepare(
                "INSERT INTO images (path, folder, file_name, file_size, mtime, capture_time, camera, lens,
                    iso, shutter, aperture, focal_len, width, height, flip, duration, crop)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17)
                 ON CONFLICT(path) DO UPDATE SET
                    file_size = excluded.file_size, mtime = excluded.mtime,
                    capture_time = excluded.capture_time, camera = excluded.camera, lens = excluded.lens,
                    iso = excluded.iso, shutter = excluded.shutter, aperture = excluded.aperture,
                    focal_len = excluded.focal_len, width = excluded.width, height = excluded.height,
                    flip = excluded.flip, duration = excluded.duration, crop = excluded.crop",
            )?;
            for (i, res) in results.into_inner().unwrap() {
                let (path, size, mtime) = &todo[i];
                match res {
                    Ok(info) => {
                        let key = path_key(path);
                        // Each photo belongs to the folder it is in (a subfolder's own).
                        let folder_key = path.parent().map_or_else(|| path_key(folder), path_key);
                        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                        let camera = format!("{} {}", info.make, info.model).trim().to_string();
                        upsert.execute(params![
                            key, folder_key, name, *size as i64, mtime, info.timestamp, camera, info.lens,
                            info.iso, info.shutter, info.aperture, info.focal_len,
                            info.width, info.height, info.flip, info.duration, info.crop_factor
                        ])?;
                        if let Some((id, _, _)) = known.get(&key) {
                            // The file changed: its old measurements are stale.
                            tx.execute("DELETE FROM analysis WHERE image_id = ?1", [id])?;
                            report.updated += 1;
                        } else {
                            report.added += 1;
                            added_ids.push((tx.last_insert_rowid(), path.clone()));
                        }
                    }
                    Err(e) => report.failed.push((path.clone(), e)),
                }
            }
            let mut del = tx.prepare("DELETE FROM images WHERE id = ?1")?;
            for (p, (id, _, _)) in &known {
                if !present.contains(p) {
                    tx.execute("DELETE FROM analysis WHERE image_id = ?1", [id])?;
                    del.execute([id])?;
                    gone.push(*id);
                    report.removed += 1;
                }
            }
        }
        tx.commit()?;
        self.forget_ids(&gone)?;
        // New photos take their rating, label, keywords, title and caption from an XMP
        // sidecar written by Lightroom, Bridge or Lumen, if there is one.
        for (id, path) in added_ids {
            if let Some(d) = xmp::read(&path) {
                self.apply_xmp(id, &d)?;
            }
        }
        Ok(report)
    }

    /// Keeps these files out of the catalog (and takes them out if they're in it). The
    /// files themselves are never touched.
    pub fn exclude_files(&self, paths: &[PathBuf]) -> Result<(), DbError> {
        for p in paths {
            let key = path_key(p);
            self.conn.execute("INSERT OR IGNORE INTO excluded (path) VALUES (?1)", [&key])?;
            if let Some(id) = self.conn.query_row("SELECT id FROM images WHERE path = ?1", [&key], |r| r.get::<_, i64>(0)).optional()? {
                let copies: Vec<i64> = {
                    let mut st = self.conn.prepare("SELECT -id FROM copies WHERE master = ?1")?;
                    let rows = st.query_map([id], |r| r.get(0))?;
                    rows.collect::<Result<_, _>>()?
                };
                for sql in ["DELETE FROM analysis WHERE image_id = ?1", "DELETE FROM edits WHERE image_id = ?1", "DELETE FROM copies WHERE master = ?1", "DELETE FROM images WHERE id = ?1"] {
                    self.conn.execute(sql, [id])?;
                }
                self.forget_ids(&[id])?;
                self.forget_ids(&copies)?;
            }
        }
        Ok(())
    }

    /// Lets these files into the catalog again (an explicit import).
    pub fn include_files(&self, paths: &[PathBuf]) -> Result<(), DbError> {
        for p in paths {
            self.conn.execute("DELETE FROM excluded WHERE path = ?1", [path_key(p)])?;
        }
        Ok(())
    }

    /// Whether a file with this name and size is already in the catalog (any folder):
    /// "Don't import suspected duplicates".
    pub fn has_file_like(&self, name: &str, size: u64) -> Result<bool, DbError> {
        Ok(self.conn.prepare("SELECT 1 FROM images WHERE file_name = ?1 AND file_size = ?2")?.exists(params![name, size as i64])?)
    }

    /// The folders in this catalog, with how many photos each has.
    pub fn folders(&self) -> Result<Vec<(PathBuf, usize)>, DbError> {
        let mut st = self.conn.prepare("SELECT folder, COUNT(*) FROM images GROUP BY folder ORDER BY folder")?;
        let rows = st.query_map([], |r| Ok((PathBuf::from(r.get::<_, String>(0)?), r.get::<_, i64>(1)? as usize)))?;
        rows.collect()
    }

    /// A consistent copy of the whole catalog (safe while it's open).
    pub fn back_up(&self, to: &Path) -> Result<(), DbError> {
        let _ = std::fs::remove_file(to);
        self.conn.execute("VACUUM INTO ?1", [to.to_string_lossy()])?;
        Ok(())
    }

    /// Writes everything waiting in the journal into the catalog file itself.
    pub fn flush(&self) -> Result<(), DbError> {
        self.conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")
    }

    /// The folder's photos in capture order, each followed by its virtual copies.
    pub fn images_in_folder(&self, folder: &Path) -> Result<Vec<ImageRecord>, DbError> {
        let (cond, args) = self.folder_scope(folder, "folder");
        self.images_where(&cond, args)
    }

    /// Photos matching `cond` (on `images`), in capture order, each followed by its
    /// virtual copies.
    pub(crate) fn images_where<P: rusqlite::Params + Clone>(&self, cond: &str, args: P) -> Result<Vec<ImageRecord>, DbError> {
        let sql = format!("SELECT {SELECT_COLS} FROM images WHERE {cond} ORDER BY capture_time, file_name");
        let mut st = self.conn.prepare(&sql)?;
        let masters: Vec<ImageRecord> = st.query_map(args.clone(), row_to_record)?.collect::<Result<_, _>>()?;
        let mut copies: HashMap<i64, Vec<(i64, String, u8, Flag, ColorLabel)>> = HashMap::new();
        let mut st = self.conn.prepare(&format!(
            "SELECT c.id, c.master, c.name, c.rating, c.flag, c.color_label FROM copies c
             WHERE c.master IN (SELECT id FROM images WHERE {cond}) ORDER BY c.id"
        ))?;
        for row in st.query_map(args, |r| {
            Ok((r.get::<_, i64>(1)?, (r.get::<_, i64>(0)?, r.get::<_, String>(2)?, r.get::<_, i64>(3)?.clamp(0, 5) as u8, Flag::from_i64(r.get(4)?), ColorLabel::from_i64(r.get(5)?))))
        })? {
            let (m, c) = row?;
            copies.entry(m).or_default().push(c);
        }
        let mut out = Vec::with_capacity(masters.len());
        for m in masters {
            let extra = copies.remove(&m.id).unwrap_or_default();
            let base = m.clone();
            out.push(m);
            for (cid, name, rating, flag, color_label) in extra {
                out.push(ImageRecord { id: -cid, file_name: format!("{} · {name}", base.file_name), rating, flag, color_label, ..base.clone() });
            }
        }
        Ok(out)
    }

    pub fn image(&self, id: i64) -> Result<Option<ImageRecord>, DbError> {
        if id < 0 {
            let Some((master, name, rating, flag, color)) = self
                .conn
                .query_row("SELECT master, name, rating, flag, color_label FROM copies WHERE id = ?1", [-id], |r| {
                    Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?, r.get::<_, i64>(3)?, r.get::<_, i64>(4)?))
                })
                .optional()?
            else {
                return Ok(None);
            };
            return Ok(self.image(master)?.map(|m| ImageRecord {
                id,
                file_name: format!("{} · {name}", m.file_name),
                rating: rating.clamp(0, 5) as u8,
                flag: Flag::from_i64(flag),
                color_label: ColorLabel::from_i64(color),
                ..m
            }));
        }
        let sql = format!("SELECT {SELECT_COLS} FROM images WHERE id = ?1");
        self.conn.query_row(&sql, [id], row_to_record).optional()
    }

    /// Makes a virtual copy of photo `id` (or of a copy's master) with `params` as its edit.
    /// Returns the copy's id (negative).
    pub fn create_virtual_copy(&self, id: i64, params: &str) -> Result<i64, DbError> {
        let master = if id < 0 { self.conn.query_row("SELECT master FROM copies WHERE id = ?1", [-id], |r| r.get(0))? } else { id };
        let n: i64 = self.conn.query_row("SELECT COUNT(*) FROM copies WHERE master = ?1", [master], |r| r.get(0))?;
        self.conn.execute("INSERT INTO copies (master, name, params) VALUES (?1, ?2, ?3)", params![master, format!("Copy {}", n + 1), params])?;
        self.edit_gen.set(self.edit_gen.get() + 1);
        Ok(-self.conn.last_insert_rowid())
    }

    /// Removes a virtual copy (the photo itself is never touched).
    pub fn remove_virtual_copy(&self, id: i64) -> Result<(), DbError> {
        if id < 0 {
            self.conn.execute("DELETE FROM copies WHERE id = ?1", [-id])?;
            self.forget_ids(&[id])?;
            self.edit_gen.set(self.edit_gen.get() + 1);
        }
        Ok(())
    }

    /// Marks columns live in `images`, or in `copies` for a virtual copy.
    fn set_mark(&self, id: i64, col: &str, v: i64) -> Result<(), DbError> {
        let (table, key) = if id < 0 { ("copies", -id) } else { ("images", id) };
        self.conn.execute(&format!("UPDATE {table} SET {col} = ?2 WHERE id = ?1"), params![key, v])?;
        Ok(())
    }

    pub fn set_rating(&self, id: i64, rating: u8) -> Result<(), DbError> {
        self.set_mark(id, "rating", rating.min(5) as i64)
    }

    pub fn set_flag(&self, id: i64, flag: Flag) -> Result<(), DbError> {
        self.set_mark(id, "flag", flag as i64)
    }

    pub fn set_color_label(&self, id: i64, label: ColorLabel) -> Result<(), DbError> {
        self.set_mark(id, "color_label", label as i64)
    }

    /// Stored measurements for a folder's photos. With with_ai, only results that
    /// include the AI checks count; otherwise results with or without them do.
    pub fn analyses_in_folder(&self, folder: &Path, with_ai: bool) -> Result<HashMap<i64, Analysis>, DbError> {
        let (cond, [key, prefix]) = self.folder_scope(folder, "i.folder");
        let mut st = self.conn.prepare(&format!(
            "SELECT a.image_id, a.sharpness, a.detail, a.mean_luma, a.clip_hi, a.clip_lo, a.dhash, a.look,
                    a.version, a.faces, a.eyes_closed, a.smiling, a.subject_sharp, a.subject
             FROM analysis a JOIN images i ON i.id = a.image_id
             WHERE {cond} AND a.version >= ?3 AND a.version <= ?4"
        ))?;
        let min = if with_ai { ANALYSIS_VERSION } else { ANALYSIS_VERSION_NO_AI };
        let rows = st.query_map(params![key, prefix, min, ANALYSIS_VERSION], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                Analysis {
                    sharpness: r.get::<_, f64>(1)? as f32,
                    detail: r.get::<_, f64>(2)? as f32,
                    mean_luma: r.get::<_, f64>(3)? as f32,
                    clip_hi: r.get::<_, f64>(4)? as f32,
                    clip_lo: r.get::<_, f64>(5)? as f32,
                    dhash: r.get::<_, i64>(6)? as u64,
                    look: r
                        .get::<_, Option<Vec<u8>>>(7)?
                        .and_then(|v| v.try_into().ok())
                        .unwrap_or([0; lumen_cull::LOOK_LEN]),
                    ai: r.get::<_, i64>(8)? == ANALYSIS_VERSION,
                    faces: r.get::<_, i64>(9)?.clamp(0, 255) as u8,
                    eyes_closed: r.get::<_, i64>(10)?.clamp(0, 255) as u8,
                    smiling: r.get::<_, i64>(11)?.clamp(0, 255) as u8,
                    subject_sharp: r.get::<_, f64>(12)? as f32,
                    subject: SubjectKind::from_i64(r.get(13)?),
                },
            ))
        })?;
        rows.collect()
    }

    pub fn save_analysis(&self, id: i64, a: &Analysis) -> Result<(), DbError> {
        if id < 0 {
            return Ok(()); // virtual copies share their photo's measurements
        }
        self.conn.execute(
            "INSERT OR REPLACE INTO analysis (image_id, version, sharpness, detail, mean_luma, clip_hi, clip_lo, dhash, look,
                                               faces, eyes_closed, smiling, subject_sharp, subject)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
            params![
                id,
                if a.ai { ANALYSIS_VERSION } else { ANALYSIS_VERSION_NO_AI },
                a.sharpness, a.detail, a.mean_luma, a.clip_hi, a.clip_lo, a.dhash as i64, &a.look[..],
                a.faces, a.eyes_closed, a.smiling, a.subject_sharp, a.subject as i64
            ],
        )?;
        Ok(())
    }

    /// A photo's develop settings (lumen-develop's text form), if it has been edited.
    pub fn edit_params(&self, id: i64) -> Result<Option<String>, DbError> {
        if id < 0 {
            let p: Option<String> = self.conn.query_row("SELECT params FROM copies WHERE id = ?1", [-id], |r| r.get(0)).optional()?;
            return Ok(p.filter(|p| !p.is_empty()));
        }
        self.conn.query_row("SELECT params FROM edits WHERE image_id = ?1", [id], |r| r.get(0)).optional()
    }

    /// Stores develop settings; an empty string removes the edit.
    pub fn set_edit_params(&self, id: i64, params: &str) -> Result<(), DbError> {
        self.edit_gen.set(self.edit_gen.get() + 1);
        if id < 0 {
            self.conn.execute("UPDATE copies SET params = ?2 WHERE id = ?1", params![-id, params])?;
            return Ok(());
        }
        if params.is_empty() {
            self.conn.execute("DELETE FROM edits WHERE image_id = ?1", [id])?;
        } else {
            self.conn.execute(
                "INSERT INTO edits (image_id, params) VALUES (?1, ?2)
                 ON CONFLICT(image_id) DO UPDATE SET params = excluded.params",
                params![id, params],
            )?;
        }
        Ok(())
    }

    /// (image id, develop settings) for every edited photo in a folder.
    pub fn edits_in_folder(&self, folder: &Path) -> Result<Vec<(i64, String)>, DbError> {
        let (cond, args) = self.folder_scope(folder, "i.folder");
        let mut st = self.conn.prepare(&format!("SELECT e.image_id, e.params FROM edits e JOIN images i ON i.id = e.image_id WHERE {cond}"))?;
        let rows = st.query_map(args.clone(), |r| Ok((r.get(0)?, r.get(1)?)))?;
        let mut out: Vec<(i64, String)> = rows.collect::<Result<_, _>>()?;
        let mut st = self.conn.prepare(&format!(
            "SELECT -c.id, c.params FROM copies c JOIN images i ON i.id = c.master WHERE {cond} AND c.params != ''"
        ))?;
        for row in st.query_map(args, |r| Ok((r.get(0)?, r.get(1)?)))? {
            out.push(row?);
        }
        Ok(out)
    }

    pub fn setting(&self, key: &str) -> Result<Option<String>, DbError> {
        self.conn
            .query_row("SELECT value FROM settings WHERE key = ?1", [key], |r| r.get(0))
            .optional()
    }

    pub fn set_setting(&self, key: &str, value: &str) -> Result<(), DbError> {
        self.conn.execute(
            "INSERT INTO settings (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_roundtrip() {
        let c = Catalog::open_in_memory().unwrap();
        assert_eq!(c.setting("x").unwrap(), None);
        c.set_setting("x", "1").unwrap();
        c.set_setting("x", "2").unwrap();
        assert_eq!(c.setting("x").unwrap().as_deref(), Some("2"));
    }

    /// JPEGs import like RAWs; with Include Subfolders a folder takes in its subfolders'
    /// photos (each kept under its own folder), without it only its own.
    #[test]
    fn subfolders_and_jpegs() {
        let root = std::env::temp_dir().join(format!("lumen-sub-{}", std::process::id()));
        let sub = root.join("day2");
        std::fs::create_dir_all(&sub).unwrap();
        let px = image::RgbImage::from_pixel(8, 8, image::Rgb([200, 100, 50]));
        for p in [root.join("a.jpg"), sub.join("b.jpg"), sub.join("c.png")] {
            px.save(&p).unwrap();
        }
        std::fs::write(root.join("notes.txt"), "x").unwrap();
        let mut c = Catalog::open_in_memory().unwrap();
        let r = c.import_folder(&root, &|_, _| {}).unwrap();
        assert_eq!((r.added, r.failed.len()), (1, 0));
        c.set_include_subfolders(true).unwrap();
        assert!(c.include_subfolders());
        let r = c.import_folder(&root, &|_, _| {}).unwrap();
        assert_eq!((r.added, r.unchanged), (2, 1));
        assert_eq!(c.images_in_folder(&root).unwrap().len(), 3);
        assert_eq!(c.images_in_folder(&sub).unwrap().len(), 2);
        let folders: Vec<PathBuf> = c.folders().unwrap().into_iter().map(|f| f.0).collect();
        assert!(folders.contains(&sub) && folders.contains(&root));
        c.set_include_subfolders(false).unwrap();
        assert_eq!(c.images_in_folder(&root).unwrap().len(), 1);
        // Reading the folder alone again doesn't drop the subfolder's photos.
        let r = c.import_folder(&root, &|_, _| {}).unwrap();
        assert_eq!(r.removed, 0);
        assert_eq!(c.images_in_folder(&sub).unwrap().len(), 2);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Imports $LUMEN_SAMPLES twice; ratings survive a re-import.
    #[test]
    fn import_samples() {
        let Ok(dir) = std::env::var("LUMEN_SAMPLES") else { return };
        let dir = PathBuf::from(dir);
        let mut c = Catalog::open_in_memory().unwrap();
        let r = c.import_folder(&dir, &|_, _| {}).unwrap();
        assert!(r.added > 0 && r.failed.is_empty(), "{r:?}");
        let imgs = c.images_in_folder(&dir).unwrap();
        assert_eq!(imgs.len(), r.added);
        c.set_rating(imgs[0].id, 4).unwrap();
        c.set_flag(imgs[0].id, Flag::Pick).unwrap();
        let r2 = c.import_folder(&dir, &|_, _| {}).unwrap();
        assert_eq!(r2.unchanged, imgs.len());
        let a = Analysis { sharpness: 1.0, detail: 2.0, mean_luma: 0.5, clip_hi: 0.0, clip_lo: 0.0, dhash: u64::MAX, look: [7; lumen_cull::LOOK_LEN], ai: true, faces: 3, eyes_closed: 1, smiling: 2, subject_sharp: 55.0, subject: SubjectKind::Face };
        c.save_analysis(imgs[0].id, &a).unwrap();
        assert_eq!(c.analyses_in_folder(&dir, true).unwrap().get(&imgs[0].id), Some(&a));
        // Results without AI are kept when the models are missing, and redone once they exist.
        let plain = Analysis { ai: false, faces: 0, eyes_closed: 0, smiling: 0, subject_sharp: -1.0, subject: SubjectKind::None, ..a };
        c.save_analysis(imgs[0].id, &plain).unwrap();
        assert_eq!(c.analyses_in_folder(&dir, false).unwrap().get(&imgs[0].id), Some(&plain));
        assert!(c.analyses_in_folder(&dir, true).unwrap().get(&imgs[0].id).is_none());
        let again = c.image(imgs[0].id).unwrap().unwrap();
        assert_eq!((again.rating, again.flag), (4, Flag::Pick));
    }

    /// A catalog made before the library tables existed opens with its photos intact.
    #[test]
    fn old_catalog_migrates() {
        let path = std::env::temp_dir().join(format!("lumen-migrate-{}.sqlite", std::process::id()));
        let _ = std::fs::remove_file(&path);
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(
                "CREATE TABLE images (id INTEGER PRIMARY KEY, path TEXT NOT NULL UNIQUE, folder TEXT NOT NULL, file_name TEXT NOT NULL,
                    file_size INTEGER NOT NULL, mtime INTEGER NOT NULL, capture_time INTEGER NOT NULL DEFAULT 0,
                    camera TEXT NOT NULL DEFAULT '', lens TEXT NOT NULL DEFAULT '', iso REAL NOT NULL DEFAULT 0,
                    shutter REAL NOT NULL DEFAULT 0, aperture REAL NOT NULL DEFAULT 0, focal_len REAL NOT NULL DEFAULT 0,
                    width INTEGER NOT NULL DEFAULT 0, height INTEGER NOT NULL DEFAULT 0, flip INTEGER NOT NULL DEFAULT 0,
                    rating INTEGER NOT NULL DEFAULT 0, flag INTEGER NOT NULL DEFAULT 0, color_label INTEGER NOT NULL DEFAULT 0);
                 CREATE TABLE analysis (image_id INTEGER PRIMARY KEY, version INTEGER NOT NULL, sharpness REAL NOT NULL,
                    detail REAL NOT NULL, mean_luma REAL NOT NULL, clip_hi REAL NOT NULL, clip_lo REAL NOT NULL, dhash INTEGER NOT NULL);
                 INSERT INTO images (path, folder, file_name, file_size, mtime, rating) VALUES ('d/a.ARW', 'd', 'a.ARW', 1, 1, 4);",
            )
            .unwrap();
        }
        let c = Catalog::open(&path).unwrap();
        let imgs = c.images_in_folder(Path::new("d")).unwrap();
        assert_eq!((imgs.len(), imgs[0].rating), (1, 4));
        c.add_keywords(&[imgs[0].id], &["Kept".into()]).unwrap();
        assert!(c.collections().unwrap().is_empty());
        let v: i64 = c.conn.pragma_query_value(None, "user_version", |r| r.get(0)).unwrap();
        assert_eq!(v, SCHEMA_VERSION);
        drop(c);
        let _ = std::fs::remove_file(&path);
    }

    /// A version 2 catalog (library tables, no IPTC columns, folders or fingerprints)
    /// opens with its titles intact and gains the new fields.
    #[test]
    fn version2_catalog_migrates() {
        let path = std::env::temp_dir().join(format!("lumen-migrate2-{}.sqlite", std::process::id()));
        let _ = std::fs::remove_file(&path);
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(
                "CREATE TABLE images (id INTEGER PRIMARY KEY, path TEXT NOT NULL UNIQUE, folder TEXT NOT NULL, file_name TEXT NOT NULL,
                    file_size INTEGER NOT NULL, mtime INTEGER NOT NULL, capture_time INTEGER NOT NULL DEFAULT 0,
                    camera TEXT NOT NULL DEFAULT '', lens TEXT NOT NULL DEFAULT '', iso REAL NOT NULL DEFAULT 0,
                    shutter REAL NOT NULL DEFAULT 0, aperture REAL NOT NULL DEFAULT 0, focal_len REAL NOT NULL DEFAULT 0,
                    width INTEGER NOT NULL DEFAULT 0, height INTEGER NOT NULL DEFAULT 0, flip INTEGER NOT NULL DEFAULT 0,
                    rating INTEGER NOT NULL DEFAULT 0, flag INTEGER NOT NULL DEFAULT 0, color_label INTEGER NOT NULL DEFAULT 0);
                 CREATE TABLE meta (image_id INTEGER PRIMARY KEY, title TEXT NOT NULL DEFAULT '', caption TEXT NOT NULL DEFAULT '');
                 INSERT INTO images (path, folder, file_name, file_size, mtime) VALUES ('d/a.ARW', 'd', 'a.ARW', 1, 1);
                 INSERT INTO meta (image_id, title, caption) VALUES (1, 'Old title', 'Old caption');
                 PRAGMA user_version = 2;",
            )
            .unwrap();
        }
        let c = Catalog::open(&path).unwrap();
        assert_eq!(c.titles().unwrap()[&1], ("Old title".to_string(), "Old caption".to_string()));
        c.set_meta_field(&[1], MetaField::Country, "Belgium").unwrap();
        let m = c.metadata().unwrap();
        assert_eq!((m[&1].get(MetaField::Title), m[&1].get(MetaField::Country)), ("Old title", "Belgium"));
        c.set_folder_favorite(Path::new("d"), true).unwrap();
        assert!(c.folder_infos().unwrap()[0].favorite);
        assert!(c.fingerprints().unwrap().is_empty());
        let v: i64 = c.conn.pragma_query_value(None, "user_version", |r| r.get(0)).unwrap();
        assert_eq!(v, SCHEMA_VERSION);
        assert!(c.faces().unwrap().is_empty() && c.people().unwrap().is_empty());
        drop(c);
        // Opening again is a no-op.
        let c = Catalog::open(&path).unwrap();
        assert_eq!(c.metadata().unwrap()[&1].get(MetaField::Country), "Belgium");
        drop(c);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn virtual_copies() {
        let c = Catalog::open_in_memory().unwrap();
        c.conn
            .execute("INSERT INTO images (path, folder, file_name, file_size, mtime) VALUES ('d/a.ARW', 'd', 'a.ARW', 1, 1)", [])
            .unwrap();
        let dir = Path::new("d");
        let master = c.images_in_folder(dir).unwrap()[0].id;
        c.set_edit_params(master, "exposure=1").unwrap();
        let v = c.create_virtual_copy(master, "bw=1").unwrap();
        assert!(v < 0);
        let all = c.images_in_folder(dir).unwrap();
        assert_eq!(all.iter().map(|r| r.id).collect::<Vec<_>>(), vec![master, v]);
        assert_eq!(all[1].file_name, "a.ARW · Copy 1");
        assert_eq!(all[1].path, all[0].path);
        // Own edit and marks.
        assert_eq!(c.edit_params(v).unwrap().as_deref(), Some("bw=1"));
        assert_eq!(c.edit_params(master).unwrap().as_deref(), Some("exposure=1"));
        c.set_rating(v, 3).unwrap();
        c.set_flag(v, Flag::Pick).unwrap();
        assert_eq!(c.image(v).unwrap().map(|r| (r.rating, r.flag)), Some((3, Flag::Pick)));
        assert_eq!(c.image(master).unwrap().map(|r| r.rating), Some(0));
        assert_eq!(c.edits_in_folder(dir).unwrap().len(), 2);
        // A copy of a copy is another copy of the photo.
        let v2 = c.create_virtual_copy(v, "").unwrap();
        assert_eq!(c.image(v2).unwrap().unwrap().file_name, "a.ARW · Copy 2");
        c.remove_virtual_copy(v).unwrap();
        assert_eq!(c.images_in_folder(dir).unwrap().len(), 2);
    }
}
