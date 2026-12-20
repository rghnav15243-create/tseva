//! Keeping a catalog safe: integrity checks, verified backups, restore (the whole catalog or
//! one photo), repair of a damaged file, and relocating a library to another drive.
//!
//! Nothing here ever changes a damaged or replaced file in place: repairs write a new file,
//! and a restore moves the current catalog aside as `*.before-restore` first.

use super::*;
use rusqlite::OpenFlags;

/// File extension of catalogs and of their backups.
pub const EXT: &str = "tsevacat";
const OLD_EXT: &str = "lumencat";

pub fn now_secs() -> i64 {
    std::time::SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

/// (year, month, day, hour, minute, second) in UTC from unix seconds.
pub fn civil(secs: i64) -> (i64, u32, u32, u32, u32, u32) {
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400) as u32;
    // Howard Hinnant's days-to-civil algorithm.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, m, d, rem / 3600, rem % 3600 / 60, rem % 60)
}

/// "2026-12-15 143005": sorts by time, safe in a file name.
pub fn file_stamp_text(secs: i64) -> String {
    let (y, m, d, h, mi, s) = civil(secs);
    format!("{y:04}-{m:02}-{d:02} {h:02}{mi:02}{s:02}")
}

/// "2026-12-15 14:30" for people.
pub fn date_time_text(secs: i64) -> String {
    let (y, m, d, h, mi, _) = civil(secs);
    format!("{y:04}-{m:02}-{d:02} {h:02}:{mi:02}")
}

// ------------------------------------------------------------------ integrity

fn open_read_only(path: &Path) -> Result<Connection, String> {
    Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX).map_err(|e| e.to_string())
}

fn run_check(path: &Path, pragma: &str) -> Result<(), String> {
    let conn = open_read_only(path)?;
    let mut st = conn.prepare(&format!("PRAGMA {pragma}")).map_err(|e| e.to_string())?;
    let rows: Vec<String> = st
        .query_map([], |r| r.get::<_, String>(0))
        .map_err(|e| e.to_string())?
        .collect::<Result<_, _>>()
        .map_err(|e| e.to_string())?;
    if rows.len() == 1 && rows[0] == "ok" {
        Ok(())
    } else {
        let more = if rows.len() > 4 { format!(" (and {} more problems)", rows.len() - 4) } else { String::new() };
        Err(format!("{}{more}", rows.iter().take(4).cloned().collect::<Vec<_>>().join("; ")))
    }
}

/// SQLite's fast structural check of a catalog file; the file isn't changed.
pub fn quick_check(path: &Path) -> Result<(), String> {
    run_check(path, "quick_check")
}

/// The slow, complete check (every index against its table).
pub fn integrity_check(path: &Path) -> Result<(), String> {
    run_check(path, "integrity_check")
}

/// What a repair managed to save.
#[derive(Debug, Default, Clone)]
pub struct RepairReport {
    /// The whole file could be copied cleanly (nothing was lost).
    pub complete: bool,
    pub tables_copied: usize,
    pub tables_damaged: Vec<String>,
    pub rows: usize,
}

fn copy_with_sidecars(src: &Path, dst: &Path) -> std::io::Result<()> {
    std::fs::copy(src, dst)?;
    for suffix in ["-wal", "-shm"] {
        let s = PathBuf::from(format!("{}{suffix}", src.to_string_lossy()));
        if s.exists() {
            let _ = std::fs::copy(&s, format!("{}{suffix}", dst.to_string_lossy()));
        }
    }
    Ok(())
}

fn remove_with_sidecars(p: &Path) {
    let _ = std::fs::remove_file(p);
    for suffix in ["-wal", "-shm", "-journal"] {
        let _ = std::fs::remove_file(format!("{}{suffix}", p.to_string_lossy()));
    }
}

/// Writes what can be read from a damaged catalog into a new file `dst`. The damaged file
/// is only read (a scratch copy of it is worked on).
pub fn repair(src: &Path, dst: &Path) -> Result<RepairReport, String> {
    if dst.exists() {
        return Err(format!("{} already exists", dst.display()));
    }
    let scratch = PathBuf::from(format!("{}.repair-src", dst.to_string_lossy()));
    remove_with_sidecars(&scratch);
    copy_with_sidecars(src, &scratch).map_err(|e| format!("can't read the catalog: {e}"))?;
    let result = repair_from_scratch(&scratch, dst);
    remove_with_sidecars(&scratch);
    if result.is_err() {
        remove_with_sidecars(dst);
    }
    result
}

fn repair_from_scratch(scratch: &Path, dst: &Path) -> Result<RepairReport, String> {
    // First choice: a clean rewrite of the whole file.
    if let Ok(conn) = Connection::open(scratch) {
        let partial = PathBuf::from(format!("{}.partial", dst.to_string_lossy()));
        let _ = std::fs::remove_file(&partial);
        if conn.execute("VACUUM INTO ?1", [partial.to_string_lossy()]).is_ok() && quick_check(&partial).is_ok() {
            drop(conn);
            std::fs::rename(&partial, dst).map_err(|e| e.to_string())?;
            return Ok(RepairReport { complete: true, ..Default::default() });
        }
        let _ = std::fs::remove_file(&partial);
    }
    // Otherwise: a fresh catalog, and every table copied across, row ranges that can't be
    // read skipped.
    drop(Catalog::open(dst).map_err(|e| e.to_string())?);
    let conn = Connection::open(dst).map_err(|e| e.to_string())?;
    conn.execute("ATTACH DATABASE ?1 AS old", [scratch.to_string_lossy()]).map_err(|e| format!("the catalog can't be read at all: {e}"))?;
    let tables: Vec<String> = (|| -> rusqlite::Result<Vec<String>> {
        conn.prepare("SELECT name FROM old.sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%'")?.query_map([], |r| r.get(0))?.collect()
    })()
    .map_err(|e| format!("the catalog can't be read at all: {e}"))?;
    let mut report = RepairReport::default();
    for t in tables {
        let cols = |schema: &str| -> Vec<String> {
            conn.prepare(&format!("SELECT name FROM pragma_table_info('{}', '{schema}')", t.replace('\'', "''")))
                .and_then(|mut st| st.query_map([], |r| r.get::<_, String>(0))?.collect())
                .unwrap_or_default()
        };
        let (mine, theirs) = (cols("main"), cols("old"));
        let shared: Vec<String> = mine.into_iter().filter(|c| theirs.contains(c)).map(|c| format!("\"{}\"", c.replace('"', "\"\""))).collect();
        if shared.is_empty() {
            continue; // a table this version doesn't know
        }
        let list = shared.join(", ");
        let q = format!("\"{}\"", t.replace('"', "\"\""));
        let copy = |filter: &str| -> rusqlite::Result<usize> {
            conn.execute(&format!("INSERT OR IGNORE INTO main.{q} ({list}) SELECT {list} FROM old.{q} {filter}"), [])
        };
        match copy("") {
            Ok(n) => {
                report.rows += n;
                report.tables_copied += 1;
            }
            Err(_) => {
                // Damaged somewhere: take what can be read, in slices of rows.
                let max: i64 = conn.query_row(&format!("SELECT max(rowid) FROM old.{q}"), [], |r| r.get::<_, Option<i64>>(0)).ok().flatten().unwrap_or(0);
                let mut got = 0;
                let mut lost = false;
                let mut lo = 0;
                while lo <= max {
                    match copy(&format!("WHERE rowid >= {lo} AND rowid < {}", lo + 500)) {
                        Ok(n) => got += n,
                        Err(_) => lost = true,
                    }
                    lo += 500;
                }
                report.rows += got;
                if lost || max == 0 {
                    report.tables_damaged.push(t);
                } else {
                    report.tables_copied += 1;
                }
            }
        }
    }
    drop(conn);
    Ok(report)
}

// -------------------------------------------------------------------- backups

/// What opening a backup and checking it showed.
#[derive(Debug, Clone, PartialEq)]
pub enum Check {
    /// Never checked (a backup from an older version).
    Unchecked,
    /// Checked fine, at this time.
    Good(i64),
    Bad(String),
}

#[derive(Debug, Clone)]
pub struct BackupInfo {
    pub path: PathBuf,
    pub size: u64,
    /// When the file was written (unix seconds).
    pub made: i64,
    pub check: Check,
}

fn check_file(p: &Path) -> PathBuf {
    PathBuf::from(format!("{}.check", p.to_string_lossy()))
}

fn read_check(p: &Path) -> Check {
    let Ok(text) = std::fs::read_to_string(check_file(p)) else { return Check::Unchecked };
    let mut lines = text.lines();
    match lines.next() {
        Some("ok") => Check::Good(lines.next().and_then(|t| t.trim().parse().ok()).unwrap_or(0)),
        Some("bad") => Check::Bad(lines.next().unwrap_or("").to_string()),
        _ => Check::Unchecked,
    }
}

fn write_check(p: &Path, c: &Check) {
    let text = match c {
        Check::Good(t) => format!("ok\n{t}\n"),
        Check::Bad(m) => format!("bad\n{}\n", m.replace('\n', " ")),
        Check::Unchecked => return,
    };
    let _ = std::fs::write(check_file(p), text);
}

/// Opens the backup and runs the quick check on it, and remembers the result next to it.
pub fn verify_backup(p: &Path) -> Check {
    let c = match quick_check(p) {
        Ok(()) => Check::Good(now_secs()),
        Err(e) => Check::Bad(e),
    };
    write_check(p, &c);
    c
}

fn is_catalog_file(p: &Path) -> bool {
    p.extension().is_some_and(|e| e == EXT || e == OLD_EXT)
}

/// "<base> 2026-12-15 ...": the name followed by a date, so "Wedding" doesn't claim the
/// backups of "Wedding 2026".
fn is_backup_name(name: &str, prefix: &str) -> bool {
    name.strip_prefix(prefix).is_some_and(|rest| {
        let b = rest.as_bytes();
        b.len() >= 10 && b[..4].iter().all(u8::is_ascii_digit) && b[4] == b'-' && b[5..7].iter().all(u8::is_ascii_digit) && b[7] == b'-' && b[8..10].iter().all(u8::is_ascii_digit)
    })
}

/// The backups of the catalog called `base` in `dir`, newest first.
pub fn list_backups(dir: &Path, base: &str) -> Vec<BackupInfo> {
    let prefix = format!("{base} ");
    let mut out: Vec<BackupInfo> = std::fs::read_dir(dir)
        .map(|rd| {
            rd.flatten()
                .map(|e| e.path())
                .filter(|p| is_catalog_file(p) && p.file_name().is_some_and(|n| is_backup_name(&n.to_string_lossy(), &prefix)))
                .filter_map(|p| {
                    let md = p.metadata().ok()?;
                    let made = md.modified().ok()?.duration_since(UNIX_EPOCH).ok()?.as_secs() as i64;
                    Some(BackupInfo { check: read_check(&p), path: p, size: md.len(), made })
                })
                .collect()
        })
        .unwrap_or_default();
    out.sort_by(|a, b| b.path.file_name().cmp(&a.path.file_name()));
    out
}

/// Keeps the newest `keep` good backups of `base`; older ones go, and so do ones that failed
/// their check (as long as a good one exists).
pub fn prune_backups(dir: &Path, base: &str, keep: usize) {
    let all = list_backups(dir, base);
    let any_good = all.iter().any(|b| !matches!(b.check, Check::Bad(_)));
    let mut kept = 0;
    for b in all {
        let bad = matches!(b.check, Check::Bad(_));
        if bad && any_good {
            remove_backup(&b.path);
        } else if !bad {
            kept += 1;
            if kept > keep.max(1) {
                remove_backup(&b.path);
            }
        }
    }
}

fn remove_backup(p: &Path) {
    let _ = std::fs::remove_file(p);
    let _ = std::fs::remove_file(check_file(p));
}

/// How often a catalog is backed up.
pub const BACKUP_NEVER: u8 = 0;
pub const BACKUP_WEEKLY: u8 = 1;
pub const BACKUP_EVERY_CLOSE: u8 = 2;
pub const BACKUP_DAILY: u8 = 3;

#[derive(Debug, Clone, PartialEq)]
pub struct BackupSettings {
    pub schedule: u8,
    /// None: a Backups folder next to the catalog.
    pub dir: Option<PathBuf>,
    pub keep: usize,
}

impl Default for BackupSettings {
    fn default() -> Self {
        Self { schedule: BACKUP_WEEKLY, dir: None, keep: 5 }
    }
}

/// Whether a backup is due now (checked when TSEVA closes).
pub fn backup_due(schedule: u8, last: i64, now: i64) -> bool {
    match schedule {
        BACKUP_NEVER => false,
        BACKUP_WEEKLY => now - last >= 7 * 86_400,
        BACKUP_DAILY => now - last >= 20 * 3600,
        _ => true,
    }
}

/// What the backup state means for the person using the catalog.
#[derive(Debug, Clone, PartialEq)]
pub enum BackupHealth {
    Fine,
    /// Backups are on but none has been made yet.
    NoneYet,
    /// The last backup is older than the schedule allows.
    Overdue { days: i64 },
    /// The last backup couldn't be made or didn't pass its check.
    Failed(String),
}

const KEY_SCHEDULE: &str = "catalog.backup";
const KEY_DIR: &str = "catalog.backup_dir";
const KEY_KEEP: &str = "catalog.backup_keep";
const KEY_LAST: &str = "catalog.last_backup";
const KEY_RESULT: &str = "catalog.last_backup_result";

impl Catalog {
    /// Opens a catalog without changing anything in it (for looking at a damaged one).
    pub fn open_read_only(path: &Path) -> Result<Self, DbError> {
        let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        let c = Self { conn, edit_gen: Default::default(), subfolders: Default::default() };
        c.subfolders.set(c.setting("include_subfolders").ok().flatten().as_deref() == Some("1"));
        Ok(c)
    }

    pub fn backup_settings(&self) -> BackupSettings {
        let d = BackupSettings::default();
        BackupSettings {
            schedule: self.setting(KEY_SCHEDULE).ok().flatten().and_then(|s| s.parse().ok()).filter(|s| *s <= BACKUP_DAILY).unwrap_or(d.schedule),
            dir: self.setting(KEY_DIR).ok().flatten().filter(|s| !s.is_empty()).map(PathBuf::from),
            keep: self.setting(KEY_KEEP).ok().flatten().and_then(|s| s.parse().ok()).map_or(d.keep, |n: usize| n.clamp(1, 100)),
        }
    }

    pub fn save_backup_settings(&self, s: &BackupSettings) -> Result<(), DbError> {
        self.set_setting(KEY_SCHEDULE, &s.schedule.to_string())?;
        self.set_setting(KEY_DIR, &s.dir.as_ref().map(|d| d.to_string_lossy().into_owned()).unwrap_or_default())?;
        self.set_setting(KEY_KEEP, &s.keep.clamp(1, 100).to_string())
    }

    pub fn last_backup(&self) -> i64 {
        self.setting(KEY_LAST).ok().flatten().and_then(|s| s.parse().ok()).unwrap_or(0)
    }

    /// Makes a backup at `to` (a consistent copy even while the catalog is in use), opens it
    /// and checks it. If the check fails the copy is deleted and the error returned; an
    /// existing file at `to` is only replaced by a backup that passed.
    pub fn back_up_verified(&self, to: &Path) -> Result<(), String> {
        let partial = PathBuf::from(format!("{}.partial", to.to_string_lossy()));
        let _ = std::fs::remove_file(&partial);
        let fail = |e: String| -> Result<(), String> {
            let _ = std::fs::remove_file(&partial);
            let _ = self.set_setting(KEY_RESULT, &format!("failed: {e}"));
            Err(e)
        };
        if let Err(e) = self.conn.execute("VACUUM INTO ?1", [partial.to_string_lossy()]) {
            return fail(format!("couldn't write the backup: {e}"));
        }
        if let Err(e) = quick_check(&partial) {
            return fail(format!("the new backup didn't pass its check ({e})"));
        }
        let _ = std::fs::remove_file(to);
        if let Err(e) = std::fs::rename(&partial, to) {
            return fail(format!("couldn't finish the backup: {e}"));
        }
        write_check(to, &Check::Good(now_secs()));
        let _ = self.set_setting(KEY_LAST, &now_secs().to_string());
        let _ = self.set_setting(KEY_RESULT, "ok");
        Ok(())
    }

    /// A backup into `dir`, named after the catalog and the time, then the oldest beyond
    /// `keep` removed.
    pub fn back_up_into(&self, dir: &Path, base: &str, keep: usize) -> Result<BackupInfo, String> {
        std::fs::create_dir_all(dir).map_err(|e| {
            let _ = self.set_setting(KEY_RESULT, &format!("failed: {} isn't available ({e})", dir.display()));
            format!("{} isn't available: {e}", dir.display())
        })?;
        let file = dir.join(format!("{base} {}.{EXT}", file_stamp_text(now_secs())));
        self.back_up_verified(&file)?;
        prune_backups(dir, base, keep);
        let md = file.metadata().map_err(|e| e.to_string())?;
        Ok(BackupInfo { check: read_check(&file), path: file, size: md.len(), made: now_secs() })
    }

    /// Whether the backups need the person's attention.
    pub fn backup_health(&self, now: i64) -> BackupHealth {
        let s = self.backup_settings();
        if let Some(r) = self.setting(KEY_RESULT).ok().flatten() {
            if let Some(msg) = r.strip_prefix("failed: ") {
                return BackupHealth::Failed(msg.to_string());
            }
        }
        if s.schedule == BACKUP_NEVER {
            return BackupHealth::Fine;
        }
        let last = self.last_backup();
        if last == 0 {
            let has_photos = self.conn.query_row("SELECT EXISTS(SELECT 1 FROM images)", [], |r| r.get::<_, bool>(0)).unwrap_or(false);
            return if has_photos { BackupHealth::NoneYet } else { BackupHealth::Fine };
        }
        let limit_days = match s.schedule {
            BACKUP_DAILY => 2,
            BACKUP_WEEKLY => 9,
            _ => 4,
        };
        let days = (now - last) / 86_400;
        if days >= limit_days {
            BackupHealth::Overdue { days }
        } else {
            BackupHealth::Fine
        }
    }

    // ------------------------------------------------------------ one photo

    /// A photo's marks, develop settings, metadata and keywords as stored now.
    pub fn photo_snapshot(&self, id: i64) -> Result<PhotoSnapshot, DbError> {
        read_snapshot(&self.conn, id)
    }

    /// Puts a snapshot back on a photo of this catalog (in one transaction).
    pub fn apply_photo_snapshot(&self, id: i64, s: &PhotoSnapshot) -> Result<(), DbError> {
        let tx = self.conn.unchecked_transaction()?;
        self.set_rating(id, s.rating)?;
        self.set_flag(id, Flag::from_i64(s.flag))?;
        self.set_color_label(id, ColorLabel::from_i64(s.color_label))?;
        self.set_edit_params(id, s.params.as_deref().unwrap_or(""))?;
        if id > 0 {
            for col in META_COLUMNS {
                let v = s.meta.iter().find(|(c, _)| c == col).map(|(_, v)| v.as_str()).unwrap_or("");
                self.conn.execute(
                    &format!("INSERT INTO meta (image_id, {col}) VALUES (?1, ?2) ON CONFLICT(image_id) DO UPDATE SET {col} = excluded.{col}"),
                    params![id, v],
                )?;
            }
            self.conn.execute("DELETE FROM image_keywords WHERE image_id = ?1", [id])?;
            for k in s.keywords.iter().map(|k| k.trim()).filter(|k| !k.is_empty()) {
                let kid = self.keyword_id(k)?;
                self.conn.execute("INSERT OR IGNORE INTO image_keywords (image_id, keyword_id) VALUES (?1, ?2)", [id, kid])?;
            }
        }
        tx.commit()?;
        self.edit_gen.set(self.edit_gen.get() + 1);
        Ok(())
    }

    // ------------------------------------------------------------ relocation

    /// What "Relocate Folders" would do: how many folders and photos are under `old`, and how
    /// many of them are found under `new`.
    pub fn relocate_preview(&self, old: &Path, new: &Path) -> Result<RelocatePreview, DbError> {
        let (old_s, new_s) = (trim_sep(old), trim_sep(new));
        let moved = |p: &str| -> Option<String> {
            let rest = p.strip_prefix(old_s.as_str())?;
            (rest.is_empty() || rest.starts_with(['\\', '/'])).then(|| format!("{new_s}{rest}"))
        };
        let mut out = RelocatePreview::default();
        let mut seen_folders: HashMap<String, bool> = HashMap::new();
        let mut st = self.conn.prepare("SELECT path, folder FROM images")?;
        for row in st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
            let (path, folder) = row?;
            let (Some(np), Some(nf)) = (moved(&path), moved(&folder)) else { continue };
            out.photos += 1;
            let folder_found = *seen_folders.entry(nf.clone()).or_insert_with(|| {
                out.folders += 1;
                let found = Path::new(&nf).is_dir();
                if found {
                    out.found_folders += 1;
                }
                found
            });
            if folder_found && Path::new(&np).is_file() {
                out.found_photos += 1;
            }
        }
        Ok(out)
    }

    /// Points every folder (and photo) under `old` at the same place under `new`. Marks,
    /// edits and keywords stay. Returns how many photos moved; fails, changing nothing, if
    /// a photo already has one of the new paths.
    pub fn relocate(&self, old: &Path, new: &Path) -> Result<usize, DbError> {
        self.relink_folder(Path::new(&trim_sep(old)), Path::new(&trim_sep(new)))
    }
}

/// A path as text without a trailing separator ("D:\" stays "D:").
fn trim_sep(p: &Path) -> String {
    p.to_string_lossy().trim_end_matches(['\\', '/']).to_string()
}

#[derive(Debug, Default, Clone, PartialEq)]
pub struct RelocatePreview {
    pub folders: usize,
    pub photos: usize,
    pub found_folders: usize,
    pub found_photos: usize,
}

const META_COLUMNS: [&str; 9] = ["title", "caption", "creator", "copyright", "headline", "city", "state", "country", "location"];

/// A photo's own data: what "restore this photo from a backup" reads and writes.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PhotoSnapshot {
    pub rating: u8,
    pub flag: i64,
    pub color_label: i64,
    /// Develop settings; None if the photo isn't edited.
    pub params: Option<String>,
    pub meta: Vec<(String, String)>,
    pub keywords: Vec<String>,
}

fn read_snapshot(conn: &Connection, id: i64) -> Result<PhotoSnapshot, DbError> {
    let (table, key) = if id < 0 { ("copies", -id) } else { ("images", id) };
    let (rating, flag, color_label): (i64, i64, i64) =
        conn.query_row(&format!("SELECT rating, flag, color_label FROM {table} WHERE id = ?1"), [key], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
    let params: Option<String> = if id < 0 {
        conn.query_row("SELECT params FROM copies WHERE id = ?1", [key], |r| r.get(0)).optional()?
    } else {
        conn.query_row("SELECT params FROM edits WHERE image_id = ?1", [id], |r| r.get(0)).optional()?
    }
    .filter(|p: &String| !p.is_empty());
    let mut meta = Vec::new();
    let mut keywords = Vec::new();
    if id > 0 {
        for col in META_COLUMNS {
            // A backup from an older version may lack a column.
            let v: Option<String> = conn.query_row(&format!("SELECT {col} FROM meta WHERE image_id = ?1"), [id], |r| r.get(0)).optional().unwrap_or(None);
            if let Some(v) = v.filter(|v| !v.is_empty()) {
                meta.push((col.to_string(), v));
            }
        }
        keywords = conn
            .prepare("SELECT k.name FROM image_keywords ik JOIN keywords k ON k.id = ik.keyword_id WHERE ik.image_id = ?1 ORDER BY k.name COLLATE NOCASE")?
            .query_map([id], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
    }
    Ok(PhotoSnapshot { rating: rating.clamp(0, 5) as u8, flag, color_label, params, meta, keywords })
}

/// The photo with this file path as it was in a backup, if the backup has it.
pub fn photo_in_backup(backup: &Path, photo_path: &Path) -> Result<Option<PhotoSnapshot>, String> {
    let conn = open_read_only(backup)?;
    let id: Option<i64> = conn
        .query_row("SELECT id FROM images WHERE path = ?1", [path_key(photo_path)], |r| r.get(0))
        .optional()
        .map_err(|e| e.to_string())?;
    match id {
        Some(id) => read_snapshot(&conn, id).map(Some).map_err(|e| e.to_string()),
        None => Ok(None),
    }
}

// -------------------------------------------------------------------- restore

/// Replaces the catalog at `target` with `backup`. The backup is checked first; the
/// catalog being replaced is kept beside it as `<name>.before-restore` (with a number if
/// that's taken). The catalog must not be open. Returns where the old one went.
pub fn restore_backup(backup: &Path, target: &Path) -> Result<Option<PathBuf>, String> {
    quick_check(backup).map_err(|e| format!("That backup is damaged ({e}). Nothing was changed."))?;
    let staged = PathBuf::from(format!("{}.restoring", target.to_string_lossy()));
    remove_with_sidecars(&staged);
    std::fs::copy(backup, &staged).map_err(|e| format!("couldn't copy the backup: {e}"))?;
    let mut aside = None;
    if target.exists() {
        // Fold the journal into the file so the one kept aside is complete.
        if let Ok(c) = Connection::open(target) {
            let _ = c.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)");
        }
        let mut n = 1;
        let dest = loop {
            let cand = PathBuf::from(format!("{}.before-restore{}", target.to_string_lossy(), if n == 1 { String::new() } else { format!("-{n}") }));
            if !cand.exists() {
                break cand;
            }
            n += 1;
        };
        std::fs::rename(target, &dest).map_err(|e| {
            let _ = std::fs::remove_file(&staged);
            format!("couldn't set the current catalog aside: {e}")
        })?;
        for suffix in ["-wal", "-shm"] {
            let side = PathBuf::from(format!("{}{suffix}", target.to_string_lossy()));
            if side.exists() {
                let _ = std::fs::rename(&side, format!("{}{suffix}", dest.to_string_lossy()));
            }
        }
        aside = Some(dest);
    }
    if let Err(e) = std::fs::rename(&staged, target) {
        // Put things back.
        if let Some(a) = &aside {
            let _ = std::fs::rename(a, target);
        }
        return Err(format!("couldn't put the backup in place: {e}"));
    }
    Ok(aside)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("tseva-rel-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// A catalog on disk with `n` fake photos.
    fn make_catalog(dir: &Path, name: &str, n: usize) -> PathBuf {
        let path = dir.join(name);
        let c = Catalog::open(&path).unwrap();
        for i in 0..n {
            c.conn
                .execute(
                    "INSERT INTO images (id, path, folder, file_name, file_size, mtime) VALUES (?1, ?2, ?3, ?4, 1, 1)",
                    params![i as i64 + 1, format!("D:\\Photos\\2026\\img{i:05}.cr3"), "D:\\Photos\\2026", format!("img{i:05}.cr3")],
                )
                .unwrap();
        }
        c.flush().unwrap();
        path
    }

    #[test]
    fn dates() {
        assert_eq!(file_stamp_text(0), "1970-01-01 000000");
        assert_eq!(file_stamp_text(1_800_000_000), "2027-01-15 080000");
    }

    #[test]
    fn quick_check_catches_damage() {
        let dir = temp("check");
        let path = make_catalog(&dir, "a.tsevacat", 3000);
        assert!(quick_check(&path).is_ok());
        assert!(integrity_check(&path).is_ok());
        // Garbage over the middle of the file (inside the photo table).
        let bad = dir.join("bad.tsevacat");
        let mut bytes = std::fs::read(&path).unwrap();
        assert!(bytes.len() > 20_000);
        let mid = bytes.len() / 3;
        for b in &mut bytes[mid..mid + 4096] {
            *b = 0xA7;
        }
        std::fs::write(&bad, &bytes).unwrap();
        assert!(quick_check(&bad).is_err() || integrity_check(&bad).is_err());
        // A file that isn't a catalog at all.
        let junk = dir.join("junk.tsevacat");
        std::fs::write(&junk, vec![7u8; 5000]).unwrap();
        assert!(quick_check(&junk).is_err());
        // A missing one.
        assert!(quick_check(&dir.join("none.tsevacat")).is_err());
    }

    #[test]
    fn backup_is_verified_listed_and_pruned() {
        let dir = temp("backup");
        let cat = make_catalog(&dir, "Weddings.tsevacat", 50);
        let c = Catalog::open(&cat).unwrap();
        let bdir = dir.join("Backups");
        let b = c.back_up_into(&bdir, "Weddings", 2).unwrap();
        assert_eq!(b.check.clone(), read_check(&b.path));
        assert!(matches!(b.check, Check::Good(_)));
        assert!(quick_check(&b.path).is_ok());
        assert_eq!(c.setting("catalog.last_backup_result").unwrap().as_deref(), Some("ok"));
        // Three more with distinct names; only 2 stay.
        for i in 1..=3 {
            let p = bdir.join(format!("Weddings 2020-01-0{i} 000000.{EXT}"));
            c.back_up_verified(&p).unwrap();
        }
        prune_backups(&bdir, "Weddings", 2);
        let left = list_backups(&bdir, "Weddings");
        assert_eq!(left.len(), 2);
        // Another catalog's backups aren't touched.
        std::fs::copy(&b.path, bdir.join(format!("Other 2020-01-01 000000.{EXT}"))).unwrap();
        prune_backups(&bdir, "Weddings", 1);
        assert_eq!(list_backups(&bdir, "Other").len(), 1);
        assert_eq!(list_backups(&bdir, "Weddings").len(), 1);
        // No partial files left over.
        assert!(std::fs::read_dir(&bdir).unwrap().flatten().all(|e| !e.file_name().to_string_lossy().ends_with(".partial")));
        // A backup damaged later is reported when re-verified.
        let newest = list_backups(&bdir, "Weddings").remove(0);
        let mut bytes = std::fs::read(&newest.path).unwrap();
        bytes.truncate(100);
        std::fs::write(&newest.path, bytes).unwrap();
        assert!(matches!(verify_backup(&newest.path), Check::Bad(_)));
    }

    #[test]
    fn backup_health_follows_the_schedule() {
        let c = Catalog::open_in_memory().unwrap();
        let now = 1_800_000_000;
        assert_eq!(c.backup_health(now), BackupHealth::Fine); // empty catalog, nothing to lose
        c.conn.execute("INSERT INTO images (path, folder, file_name, file_size, mtime) VALUES ('a', 'f', 'a', 1, 1)", []).unwrap();
        assert_eq!(c.backup_health(now), BackupHealth::NoneYet);
        c.set_setting("catalog.last_backup", &(now - 3 * 86_400).to_string()).unwrap();
        c.save_backup_settings(&BackupSettings { schedule: BACKUP_DAILY, dir: None, keep: 5 }).unwrap();
        assert_eq!(c.backup_health(now), BackupHealth::Overdue { days: 3 });
        c.save_backup_settings(&BackupSettings { schedule: BACKUP_WEEKLY, dir: None, keep: 5 }).unwrap();
        assert_eq!(c.backup_health(now), BackupHealth::Fine);
        c.set_setting("catalog.last_backup_result", "failed: disk full").unwrap();
        assert_eq!(c.backup_health(now), BackupHealth::Failed("disk full".into()));
        assert!(backup_due(BACKUP_DAILY, now - 21 * 3600, now));
        assert!(!backup_due(BACKUP_DAILY, now - 3600, now));
        assert!(backup_due(BACKUP_EVERY_CLOSE, now, now));
        assert!(!backup_due(BACKUP_NEVER, 0, now));
    }

    #[test]
    fn restore_whole_catalog_keeps_the_old_one() {
        let dir = temp("restore");
        let cat = make_catalog(&dir, "Main.tsevacat", 10);
        let backup = dir.join("backup.tsevacat");
        {
            let c = Catalog::open(&cat).unwrap();
            c.back_up_verified(&backup).unwrap();
            // Work done after the backup.
            c.conn.execute("DELETE FROM images WHERE id > 5", []).unwrap();
        }
        let aside = restore_backup(&backup, &cat).unwrap().unwrap();
        assert!(aside.to_string_lossy().ends_with(".before-restore"));
        let count = |p: &Path| -> i64 { Connection::open(p).unwrap().query_row("SELECT COUNT(*) FROM images", [], |r| r.get(0)).unwrap() };
        assert_eq!(count(&cat), 10);
        assert_eq!(count(&aside), 5);
        // A second restore doesn't overwrite the first one kept aside.
        let aside2 = restore_backup(&backup, &cat).unwrap().unwrap();
        assert_ne!(aside, aside2);
        assert!(aside.exists() && aside2.exists());
        // A damaged backup is refused and nothing changes.
        let junk = dir.join("junk.tsevacat");
        std::fs::write(&junk, vec![1u8; 3000]).unwrap();
        assert!(restore_backup(&junk, &cat).is_err());
        assert_eq!(count(&cat), 10);
    }

    #[test]
    fn restore_one_photo_from_a_backup() {
        let dir = temp("photo");
        let cat = make_catalog(&dir, "Main.tsevacat", 3);
        let c = Catalog::open(&cat).unwrap();
        c.set_edit_params(1, "exposure=1.5").unwrap();
        c.set_rating(1, 4).unwrap();
        c.set_title(&[1], "Bride").unwrap();
        c.add_keywords(&[1], &["wedding".to_string(), "church".to_string()]).unwrap();
        let backup = dir.join("b.tsevacat");
        c.back_up_verified(&backup).unwrap();
        // Later: the edit is ruined.
        c.set_edit_params(1, "exposure=-4").unwrap();
        c.set_rating(1, 0).unwrap();
        c.set_title(&[1], "").unwrap();
        c.remove_keywords(&[1], &["church".to_string()]).unwrap();
        let before = c.photo_snapshot(1).unwrap();
        let snap = photo_in_backup(&backup, Path::new("D:\\Photos\\2026\\img00000.cr3")).unwrap().unwrap();
        assert_eq!(snap.params.as_deref(), Some("exposure=1.5"));
        assert_eq!(snap.rating, 4);
        assert!(photo_in_backup(&backup, Path::new("D:\\nope.cr3")).unwrap().is_none());
        c.apply_photo_snapshot(1, &snap).unwrap();
        let now = c.photo_snapshot(1).unwrap();
        assert_eq!(now, snap);
        assert_eq!(now.keywords, vec!["church".to_string(), "wedding".to_string()]);
        // Other photos untouched; the previous state can be put back.
        assert_eq!(c.photo_snapshot(2).unwrap().rating, 0);
        c.apply_photo_snapshot(1, &before).unwrap();
        assert_eq!(c.photo_snapshot(1).unwrap(), before);
    }

    #[test]
    fn repair_writes_a_new_catalog() {
        let dir = temp("repair");
        let cat = make_catalog(&dir, "a.tsevacat", 3000);
        let bytes = std::fs::read(&cat).unwrap();
        let mut bad = bytes.clone();
        let mid = bad.len() / 2;
        for b in &mut bad[mid..mid + 4096] {
            *b = 0;
        }
        let broken = dir.join("broken.tsevacat");
        std::fs::write(&broken, &bad).unwrap();
        let before = std::fs::read(&broken).unwrap();
        let out = dir.join("repaired.tsevacat");
        let rep = repair(&broken, &out).unwrap();
        assert!(out.exists());
        assert!(quick_check(&out).is_ok(), "repaired file must pass: {rep:?}");
        let n: i64 = Connection::open(&out).unwrap().query_row("SELECT COUNT(*) FROM images", [], |r| r.get(0)).unwrap();
        assert!(n > 0 && n <= 3000);
        // The damaged file wasn't touched, and no scratch files remain.
        assert_eq!(std::fs::read(&broken).unwrap(), before);
        assert!(!dir.join("repaired.tsevacat.repair-src").exists());
        // Refuses to overwrite.
        assert!(repair(&broken, &out).is_err());
        // A healthy catalog repairs completely.
        let out2 = dir.join("again.tsevacat");
        assert!(repair(&cat, &out2).unwrap().complete);
    }

    #[test]
    fn relocating_a_library() {
        let dir = temp("reloc");
        let (old, new) = (dir.join("old"), dir.join("new"));
        std::fs::create_dir_all(old.join("day1")).unwrap();
        std::fs::create_dir_all(new.join("day1")).unwrap();
        std::fs::write(new.join("day1").join("a.cr3"), b"x").unwrap();
        std::fs::write(new.join("day1").join("b.cr3"), b"x").unwrap();
        let c = Catalog::open_in_memory().unwrap();
        for (i, name) in ["a.cr3", "b.cr3", "c.cr3"].iter().enumerate() {
            let folder = old.join("day1");
            c.conn
                .execute(
                    "INSERT INTO images (id, path, folder, file_name, file_size, mtime) VALUES (?1, ?2, ?3, ?4, 1, 1)",
                    params![i as i64 + 1, folder.join(name).to_string_lossy(), folder.to_string_lossy(), name],
                )
                .unwrap();
        }
        // An unrelated library with a similar name isn't touched.
        c.conn.execute("INSERT INTO images (path, folder, file_name, file_size, mtime) VALUES ('X:\\older\\z.cr3', 'X:\\older', 'z.cr3', 1, 1)", []).unwrap();
        c.set_rating(2, 5).unwrap();
        let p = c.relocate_preview(&old, &new).unwrap();
        assert_eq!(p, RelocatePreview { folders: 1, photos: 3, found_folders: 1, found_photos: 2 });
        // Trailing separators don't matter.
        let with_slash = PathBuf::from(format!("{}\\", old.to_string_lossy()));
        assert_eq!(c.relocate_preview(&with_slash, &new).unwrap().photos, 3);
        assert_eq!(c.relocate(&old, &new).unwrap(), 3);
        let folders = c.folders().unwrap();
        assert!(folders.iter().any(|(f, n)| *f == new.join("day1") && *n == 3));
        assert!(folders.iter().any(|(f, _)| f.to_string_lossy() == "X:\\older"));
        assert_eq!(c.relocate_preview(&old, &new).unwrap().photos, 0);
        // Marks stay.
        let r = c.images_in_folder(&new.join("day1")).unwrap();
        assert_eq!(r.iter().find(|r| r.file_name == "b.cr3").unwrap().rating, 5);
    }
}
