//! Library organisation kept in the catalog: collections (plain, smart, the Quick
//! Collection), keywords, title, caption and IPTC fields, capture-time edits, stacks,
//! folder favourites and labels, visual fingerprints, and XMP sidecars.
//! Photo ids may be negative (virtual copies): each copy has its own keywords,
//! collections and stack place.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use tseva_cull::{Fingerprint, HIST_LEN, LOOK_LEN};
use rusqlite::{params, OptionalExtension};

use crate::xmp::{self, XmpData};
use crate::{Catalog, ColorLabel, DbError, Flag, ImageRecord};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CollectionKind {
    Normal = 0,
    /// Shows every photo in the catalog that matches a saved filter.
    Smart = 1,
    /// The one Quick Collection (B).
    Quick = 2,
}

impl CollectionKind {
    fn from_i64(v: i64) -> Self {
        match v {
            1 => CollectionKind::Smart,
            2 => CollectionKind::Quick,
            _ => CollectionKind::Normal,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Collection {
    pub id: i64,
    pub name: String,
    pub kind: CollectionKind,
    /// The saved filter of a smart collection (the app's text form).
    pub filter: String,
    /// Photos in it (0 for smart collections: they're counted when shown).
    pub count: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Stack {
    pub id: i64,
    pub collapsed: bool,
    /// Photo ids, the top photo first.
    pub members: Vec<i64>,
}

/// The text fields of the metadata panel: title and caption plus the main IPTC fields.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MetaField {
    Title,
    Caption,
    Creator,
    Copyright,
    Headline,
    City,
    State,
    Country,
    Location,
}

impl MetaField {
    pub const ALL: [MetaField; 9] = [
        MetaField::Title,
        MetaField::Caption,
        MetaField::Headline,
        MetaField::Creator,
        MetaField::Copyright,
        MetaField::Location,
        MetaField::City,
        MetaField::State,
        MetaField::Country,
    ];

    fn column(self) -> &'static str {
        match self {
            MetaField::Title => "title",
            MetaField::Caption => "caption",
            MetaField::Creator => "creator",
            MetaField::Copyright => "copyright",
            MetaField::Headline => "headline",
            MetaField::City => "city",
            MetaField::State => "state",
            MetaField::Country => "country",
            MetaField::Location => "location",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            MetaField::Title => "Title",
            MetaField::Caption => "Caption",
            MetaField::Creator => "Creator",
            MetaField::Copyright => "Copyright",
            MetaField::Headline => "Headline",
            MetaField::City => "City",
            MetaField::State => "State / Province",
            MetaField::Country => "Country",
            MetaField::Location => "Sublocation",
        }
    }
}

/// A photo's metadata-panel text, one string per [MetaField].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Meta {
    pub fields: [String; 9],
}

impl Meta {
    fn idx(f: MetaField) -> usize {
        MetaField::ALL.iter().position(|x| *x == f).unwrap()
    }
    pub fn get(&self, f: MetaField) -> &str {
        &self.fields[Self::idx(f)]
    }
    pub fn set(&mut self, f: MetaField, v: impl Into<String>) {
        self.fields[Self::idx(f)] = v.into();
    }
    pub fn is_empty(&self) -> bool {
        self.fields.iter().all(|f| f.is_empty())
    }
}

/// A folder of the catalog as the Folders panel shows it.
#[derive(Debug, Clone, PartialEq)]
pub struct FolderInfo {
    pub path: PathBuf,
    /// Photos directly in it.
    pub count: usize,
    pub favorite: bool,
    pub label: ColorLabel,
}

/// "2026-12-15T14:03:22" from capture-time seconds (as XMP writes dates).
pub fn format_capture_time(secs: i64) -> String {
    let days = secs.div_euclid(86_400);
    let t = secs.rem_euclid(86_400);
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}", t / 3600, t / 60 % 60, t % 60)
}

/// Reads "2026-12-15 14:03:22" or "2026-12-15T14:03" (seconds, fractions and a time zone
/// after them are optional and ignored) back into capture-time seconds.
pub fn parse_capture_time(s: &str) -> Option<i64> {
    let s = s.trim();
    let (date, time) = match s.find(['T', ' ']) {
        Some(i) => (&s[..i], s[i + 1..].trim()),
        None => (s, ""),
    };
    let mut d = date.split('-').map(|v| v.trim().parse::<i64>().ok());
    let (y, m, day) = (d.next()??, d.next()??, d.next()??);
    if d.next().is_some() || !(1..=12).contains(&m) || !(1..=31).contains(&day) {
        return None;
    }
    // Cut a time zone (+01:00, Z) and fractions off the time.
    let time = time.split(['+', 'Z', 'z']).next().unwrap_or("");
    let time = match time.rfind('-') {
        Some(i) if i > 0 => &time[..i],
        _ => time,
    };
    let mut t = time.split(':').filter(|v| !v.trim().is_empty()).map(|v| v.trim().split('.').next().unwrap_or("").parse::<i64>().ok());
    let hh = t.next().map_or(Some(0), |v| v)?;
    let mm = t.next().map_or(Some(0), |v| v)?;
    let ss = t.next().map_or(Some(0), |v| v)?;
    if hh > 23 || mm > 59 || ss > 60 {
        return None;
    }
    // Days from civil (Howard Hinnant's algorithm).
    let y2 = if m <= 2 { y - 1 } else { y };
    let era = y2.div_euclid(400);
    let yoe = y2 - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(days * 86_400 + hh * 3600 + mm * 60 + ss)
}

fn label_name(l: ColorLabel) -> Option<&'static str> {
    match l {
        ColorLabel::None => None,
        ColorLabel::Red => Some("Red"),
        ColorLabel::Yellow => Some("Yellow"),
        ColorLabel::Green => Some("Green"),
        ColorLabel::Blue => Some("Blue"),
        ColorLabel::Purple => Some("Purple"),
    }
}

pub(crate) fn label_from_name(s: &str) -> ColorLabel {
    match s.trim().to_ascii_lowercase().as_str() {
        "red" => ColorLabel::Red,
        "yellow" => ColorLabel::Yellow,
        "green" => ColorLabel::Green,
        "blue" => ColorLabel::Blue,
        "purple" => ColorLabel::Purple,
        _ => ColorLabel::None,
    }
}

impl Catalog {
    // ------------------------------------------------------------ photos

    /// Every photo in the catalog (all folders), with virtual copies.
    pub fn all_images(&self) -> Result<Vec<ImageRecord>, DbError> {
        self.images_where("1", params![])
    }

    /// The photos of a plain collection or the Quick Collection, in capture order.
    pub fn images_in_collection(&self, id: i64) -> Result<Vec<ImageRecord>, DbError> {
        let members: HashSet<i64> = self.collection_members(id)?.into_iter().collect();
        let mut all = self.images_where(
            "id IN (SELECT abs(image_id) FROM collection_images WHERE collection_id = ?1)",
            [id],
        )?;
        all.retain(|r| members.contains(&r.id));
        Ok(all)
    }

    /// Ids of photos that have an edit (develop settings).
    pub fn edited_ids(&self) -> Result<HashSet<i64>, DbError> {
        let mut st = self.conn.prepare("SELECT image_id FROM edits UNION ALL SELECT -id FROM copies WHERE params != ''")?;
        let rows = st.query_map([], |r| r.get::<_, i64>(0))?;
        rows.collect()
    }

    /// Takes forgotten photos out of collections, keywords, titles and stacks.
    pub(crate) fn forget_ids(&self, ids: &[i64]) -> Result<(), DbError> {
        for id in ids {
            for sql in [
                "DELETE FROM collection_images WHERE image_id = ?1",
                "DELETE FROM image_keywords WHERE image_id = ?1",
                "DELETE FROM meta WHERE image_id = ?1",
                "DELETE FROM stack_members WHERE image_id = ?1",
                "DELETE FROM fingerprints WHERE image_id = ?1",
            ] {
                self.conn.execute(sql, [id])?;
            }
            for t in crate::people::PHOTO_TABLES {
                self.conn.execute(&format!("DELETE FROM {t} WHERE image_id = ?1"), [id])?;
            }
        }
        self.conn.execute("DELETE FROM stacks WHERE id NOT IN (SELECT stack FROM stack_members)", [])?;
        Ok(())
    }

    // ------------------------------------------------------------ collections

    /// All collections, the Quick Collection first, then by name.
    pub fn collections(&self) -> Result<Vec<Collection>, DbError> {
        let mut st = self.conn.prepare(
            "SELECT c.id, c.name, c.kind, c.filter, (SELECT COUNT(*) FROM collection_images m WHERE m.collection_id = c.id)
             FROM collections c ORDER BY c.kind != 2, c.name COLLATE NOCASE",
        )?;
        let rows = st.query_map([], |r| {
            Ok(Collection {
                id: r.get(0)?,
                name: r.get(1)?,
                kind: CollectionKind::from_i64(r.get(2)?),
                filter: r.get(3)?,
                count: r.get::<_, i64>(4)? as usize,
            })
        })?;
        rows.collect()
    }

    pub fn create_collection(&self, name: &str, kind: CollectionKind, filter: &str) -> Result<i64, DbError> {
        self.conn.execute("INSERT INTO collections (name, kind, filter) VALUES (?1, ?2, ?3)", params![name, kind as i64, filter])?;
        Ok(self.conn.last_insert_rowid())
    }

    pub fn rename_collection(&self, id: i64, name: &str) -> Result<(), DbError> {
        self.conn.execute("UPDATE collections SET name = ?2 WHERE id = ?1", params![id, name])?;
        Ok(())
    }

    pub fn set_collection_filter(&self, id: i64, filter: &str) -> Result<(), DbError> {
        self.conn.execute("UPDATE collections SET filter = ?2 WHERE id = ?1", params![id, filter])?;
        Ok(())
    }

    /// Deletes a collection (the photos stay in the catalog).
    pub fn delete_collection(&self, id: i64) -> Result<(), DbError> {
        self.conn.execute("DELETE FROM collection_images WHERE collection_id = ?1", [id])?;
        self.conn.execute("DELETE FROM collections WHERE id = ?1", [id])?;
        Ok(())
    }

    /// The Quick Collection's id (made the first time it's needed).
    pub fn quick_collection(&self) -> Result<i64, DbError> {
        let id: Option<i64> = self.conn.query_row("SELECT id FROM collections WHERE kind = 2 ORDER BY id LIMIT 1", [], |r| r.get(0)).optional()?;
        match id {
            Some(id) => Ok(id),
            None => self.create_collection("Quick Collection", CollectionKind::Quick, ""),
        }
    }

    pub fn collection_members(&self, id: i64) -> Result<Vec<i64>, DbError> {
        let mut st = self.conn.prepare("SELECT image_id FROM collection_images WHERE collection_id = ?1")?;
        let rows = st.query_map([id], |r| r.get(0))?;
        rows.collect()
    }

    pub fn add_to_collection(&self, id: i64, photos: &[i64]) -> Result<(), DbError> {
        let tx = self.conn.unchecked_transaction()?;
        {
            let mut st = tx.prepare("INSERT OR IGNORE INTO collection_images (collection_id, image_id) VALUES (?1, ?2)")?;
            for p in photos {
                st.execute([id, *p])?;
            }
        }
        tx.commit()
    }

    pub fn remove_from_collection(&self, id: i64, photos: &[i64]) -> Result<(), DbError> {
        let tx = self.conn.unchecked_transaction()?;
        {
            let mut st = tx.prepare("DELETE FROM collection_images WHERE collection_id = ?1 AND image_id = ?2")?;
            for p in photos {
                st.execute([id, *p])?;
            }
        }
        tx.commit()
    }

    // ------------------------------------------------------------ keywords, title, caption

    /// Every photo's keywords (sorted), for the whole catalog in one read.
    pub fn image_keywords(&self) -> Result<HashMap<i64, Vec<String>>, DbError> {
        let mut st = self.conn.prepare(
            "SELECT ik.image_id, k.name FROM image_keywords ik JOIN keywords k ON k.id = ik.keyword_id ORDER BY k.name COLLATE NOCASE",
        )?;
        let mut out: HashMap<i64, Vec<String>> = HashMap::new();
        for row in st.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))? {
            let (id, k) = row?;
            out.entry(id).or_default().push(k);
        }
        Ok(out)
    }

    /// Every keyword in the catalog with how many photos have it (unused ones included).
    pub fn keyword_counts(&self) -> Result<Vec<(String, usize)>, DbError> {
        let mut st = self.conn.prepare(
            "SELECT k.name, (SELECT COUNT(*) FROM image_keywords ik WHERE ik.keyword_id = k.id) FROM keywords k ORDER BY k.name COLLATE NOCASE",
        )?;
        let rows = st.query_map([], |r| Ok((r.get(0)?, r.get::<_, i64>(1)? as usize)))?;
        rows.collect()
    }

    pub(crate) fn keyword_id(&self, name: &str) -> Result<i64, DbError> {
        self.conn.execute("INSERT OR IGNORE INTO keywords (name) VALUES (?1)", [name])?;
        self.conn.query_row("SELECT id FROM keywords WHERE name = ?1", [name], |r| r.get(0))
    }

    pub fn add_keywords(&self, photos: &[i64], names: &[String]) -> Result<(), DbError> {
        let tx = self.conn.unchecked_transaction()?;
        for n in names.iter().map(|n| n.trim()).filter(|n| !n.is_empty()) {
            let k = self.keyword_id(n)?;
            let mut st = tx.prepare_cached("INSERT OR IGNORE INTO image_keywords (image_id, keyword_id) VALUES (?1, ?2)")?;
            for p in photos {
                st.execute([*p, k])?;
            }
        }
        tx.commit()
    }

    pub fn remove_keywords(&self, photos: &[i64], names: &[String]) -> Result<(), DbError> {
        let tx = self.conn.unchecked_transaction()?;
        for n in names {
            let k: Option<i64> = tx.query_row("SELECT id FROM keywords WHERE name = ?1", [n], |r| r.get(0)).optional()?;
            let Some(k) = k else { continue };
            let mut st = tx.prepare_cached("DELETE FROM image_keywords WHERE image_id = ?1 AND keyword_id = ?2")?;
            for p in photos {
                st.execute([*p, k])?;
            }
        }
        tx.commit()
    }

    /// Removes a keyword from every photo and from the keyword list.
    pub fn delete_keyword(&self, name: &str) -> Result<(), DbError> {
        if let Some(k) = self.conn.query_row("SELECT id FROM keywords WHERE name = ?1", [name], |r| r.get::<_, i64>(0)).optional()? {
            self.conn.execute("DELETE FROM image_keywords WHERE keyword_id = ?1", [k])?;
            self.conn.execute("DELETE FROM keywords WHERE id = ?1", [k])?;
        }
        Ok(())
    }

    /// Every photo's (title, caption) that has one.
    pub fn titles(&self) -> Result<HashMap<i64, (String, String)>, DbError> {
        let mut st = self.conn.prepare("SELECT image_id, title, caption FROM meta WHERE title != '' OR caption != ''")?;
        let rows = st.query_map([], |r| Ok((r.get(0)?, (r.get(1)?, r.get(2)?))))?;
        rows.collect()
    }

    /// Every photo's metadata-panel text (title, caption, IPTC) that has any.
    pub fn metadata(&self) -> Result<HashMap<i64, Meta>, DbError> {
        let cols: Vec<&str> = MetaField::ALL.iter().map(|f| f.column()).collect();
        let sql = format!("SELECT image_id, {} FROM meta WHERE {}", cols.join(", "), cols.iter().map(|c| format!("{c} != ''")).collect::<Vec<_>>().join(" OR "));
        let mut st = self.conn.prepare(&sql)?;
        let rows = st.query_map([], |r| {
            let mut m = Meta::default();
            for (i, f) in m.fields.iter_mut().enumerate() {
                *f = r.get(i + 1)?;
            }
            Ok((r.get::<_, i64>(0)?, m))
        })?;
        rows.collect()
    }

    /// Sets one metadata-panel field of these photos.
    pub fn set_meta_field(&self, photos: &[i64], field: MetaField, v: &str) -> Result<(), DbError> {
        self.set_meta(photos, field.column(), v)
    }

    fn set_meta(&self, photos: &[i64], col: &str, v: &str) -> Result<(), DbError> {
        let tx = self.conn.unchecked_transaction()?;
        {
            let mut st = tx.prepare(&format!(
                "INSERT INTO meta (image_id, {col}) VALUES (?1, ?2) ON CONFLICT(image_id) DO UPDATE SET {col} = excluded.{col}"
            ))?;
            for p in photos {
                st.execute(params![*p, v])?;
            }
        }
        tx.commit()
    }

    pub fn set_title(&self, photos: &[i64], title: &str) -> Result<(), DbError> {
        self.set_meta(photos, "title", title)
    }

    pub fn set_caption(&self, photos: &[i64], caption: &str) -> Result<(), DbError> {
        self.set_meta(photos, "caption", caption)
    }

    // ------------------------------------------------------------ capture time

    /// Sets photos' capture times ((photo, seconds) pairs). A virtual copy changes its
    /// master photo, whose time it shares.
    pub fn set_capture_times(&self, times: &[(i64, i64)]) -> Result<(), DbError> {
        let tx = self.conn.unchecked_transaction()?;
        {
            let mut st = tx.prepare(
                "UPDATE images SET capture_time = ?2 WHERE id = (CASE WHEN ?1 < 0 THEN (SELECT master FROM copies WHERE id = -?1) ELSE ?1 END)",
            )?;
            for (id, t) in times {
                st.execute(params![*id, *t])?;
            }
        }
        tx.commit()
    }

    /// Moves photos' capture times by `offset` seconds (each photo once, even if a virtual
    /// copy of it is in the list too). Returns the (photo, new time) pairs.
    pub fn shift_capture_times(&self, photos: &[i64], offset: i64) -> Result<Vec<(i64, i64)>, DbError> {
        let mut masters = Vec::new();
        for &id in photos {
            let m = if id < 0 { self.conn.query_row("SELECT master FROM copies WHERE id = ?1", [-id], |r| r.get(0)).optional()? } else { Some(id) };
            if let Some(m) = m.filter(|m| !masters.contains(m)) {
                masters.push(m);
            }
        }
        let mut out = Vec::new();
        for m in masters {
            if let Some(t) = self.conn.query_row("SELECT capture_time FROM images WHERE id = ?1", [m], |r| r.get::<_, i64>(0)).optional()? {
                out.push((m, t + offset));
            }
        }
        self.set_capture_times(&out)?;
        Ok(out)
    }

    // ------------------------------------------------------------ folders

    /// The catalog's folders with photo counts, favourites and colour labels, by path.
    pub fn folder_infos(&self) -> Result<Vec<FolderInfo>, DbError> {
        let mut st = self.conn.prepare(
            "SELECT i.folder, COUNT(*), COALESCE(f.favorite, 0), COALESCE(f.label, 0)
             FROM images i LEFT JOIN folders f ON f.path = i.folder GROUP BY i.folder ORDER BY i.folder",
        )?;
        let rows = st.query_map([], |r| {
            Ok(FolderInfo {
                path: PathBuf::from(r.get::<_, String>(0)?),
                count: r.get::<_, i64>(1)? as usize,
                favorite: r.get::<_, i64>(2)? != 0,
                label: ColorLabel::from_i64(r.get(3)?),
            })
        })?;
        rows.collect()
    }

    pub fn set_folder_favorite(&self, folder: &Path, on: bool) -> Result<(), DbError> {
        self.conn.execute(
            "INSERT INTO folders (path, favorite) VALUES (?1, ?2) ON CONFLICT(path) DO UPDATE SET favorite = excluded.favorite",
            params![folder.to_string_lossy(), on as i64],
        )?;
        Ok(())
    }

    pub fn set_folder_label(&self, folder: &Path, label: ColorLabel) -> Result<(), DbError> {
        self.conn.execute(
            "INSERT INTO folders (path, label) VALUES (?1, ?2) ON CONFLICT(path) DO UPDATE SET label = excluded.label",
            params![folder.to_string_lossy(), label as i64],
        )?;
        Ok(())
    }

    /// Find Missing Folder: points every photo in `old` (and its subfolders) at the same
    /// file under `new`, keeping marks, edits, keywords and everything else. Fails (and
    /// changes nothing) if a photo with one of the new paths is already in the catalog.
    /// Returns how many photos moved.
    pub fn relink_folder(&self, old: &Path, new: &Path) -> Result<usize, DbError> {
        let (old_s, new_s) = (old.to_string_lossy().into_owned(), new.to_string_lossy().into_owned());
        let moved = |p: &str| -> Option<String> {
            let rest = p.strip_prefix(old_s.as_str())?;
            (rest.is_empty() || rest.starts_with(['\\', '/'])).then(|| format!("{new_s}{rest}"))
        };
        let tx = self.conn.unchecked_transaction()?;
        let rows: Vec<(i64, String, String)> = {
            let mut st = tx.prepare("SELECT id, path, folder FROM images")?;
            let v: Vec<(i64, String, String)> = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.collect::<Result<_, _>>()?;
            v.into_iter().filter(|(_, _, f)| moved(f).is_some()).collect()
        };
        {
            let mut st = tx.prepare("UPDATE images SET path = ?2, folder = ?3 WHERE id = ?1")?;
            for (id, path, folder) in &rows {
                st.execute(params![id, moved(path).unwrap_or_else(|| path.clone()), moved(folder).unwrap()])?;
            }
            let folders: Vec<String> = tx.prepare("SELECT path FROM folders")?.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?;
            for f in folders {
                if let Some(n) = moved(&f) {
                    tx.execute("UPDATE OR REPLACE folders SET path = ?2 WHERE path = ?1", params![f, n])?;
                }
            }
            let excluded: Vec<String> = tx.prepare("SELECT path FROM excluded")?.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?;
            for e in excluded {
                if let Some(n) = moved(&e) {
                    tx.execute("UPDATE OR REPLACE excluded SET path = ?2 WHERE path = ?1", params![e, n])?;
                }
            }
        }
        tx.commit()?;
        Ok(rows.len())
    }

    // ------------------------------------------------------------ fingerprints

    /// Every stored fingerprint with the file time it was made from.
    pub fn fingerprints(&self) -> Result<HashMap<i64, (i64, Fingerprint)>, DbError> {
        let mut st = self.conn.prepare("SELECT image_id, mtime, dhash, look, hist FROM fingerprints")?;
        let mut out = HashMap::new();
        for row in st.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?, r.get::<_, Vec<u8>>(3)?, r.get::<_, Vec<u8>>(4)?)))? {
            let (id, mtime, dhash, look, hist) = row?;
            let (Ok(look), Ok(hist)) = (<[u8; LOOK_LEN]>::try_from(look.as_slice()), <[u8; HIST_LEN]>::try_from(hist.as_slice())) else { continue };
            out.insert(id, (mtime, Fingerprint { dhash: dhash as u64, look, hist }));
        }
        Ok(out)
    }

    /// Stores fingerprints ((photo, file time, fingerprint)) in one transaction.
    pub fn save_fingerprints(&self, items: &[(i64, i64, Fingerprint)]) -> Result<(), DbError> {
        let tx = self.conn.unchecked_transaction()?;
        {
            let mut st = tx.prepare("INSERT OR REPLACE INTO fingerprints (image_id, mtime, dhash, look, hist) VALUES (?1, ?2, ?3, ?4, ?5)")?;
            for (id, mtime, f) in items {
                st.execute(params![id, mtime, f.dhash as i64, &f.look[..], &f.hist[..]])?;
            }
        }
        tx.commit()
    }

    // ------------------------------------------------------------ stacks

    pub fn stacks(&self) -> Result<Vec<Stack>, DbError> {
        let mut st = self.conn.prepare(
            "SELECT s.id, s.collapsed, m.image_id FROM stacks s JOIN stack_members m ON m.stack = s.id ORDER BY s.id, m.pos",
        )?;
        let mut out: Vec<Stack> = Vec::new();
        for row in st.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)? != 0, r.get::<_, i64>(2)?)))? {
            let (id, collapsed, m) = row?;
            match out.last_mut() {
                Some(s) if s.id == id => s.members.push(m),
                _ => out.push(Stack { id, collapsed, members: vec![m] }),
            }
        }
        Ok(out)
    }

    /// Groups photos into a new stack, the first one on top (collapsed). Photos leave any
    /// stack they were in. Returns the stack's id.
    pub fn create_stack(&self, photos: &[i64]) -> Result<i64, DbError> {
        let tx = self.conn.unchecked_transaction()?;
        tx.execute("INSERT INTO stacks (collapsed) VALUES (1)", [])?;
        let id = tx.last_insert_rowid();
        {
            let mut st = tx.prepare("INSERT OR REPLACE INTO stack_members (image_id, stack, pos) VALUES (?1, ?2, ?3)")?;
            for (i, p) in photos.iter().enumerate() {
                st.execute(params![*p, id, i as i64])?;
            }
        }
        tx.execute("DELETE FROM stacks WHERE id NOT IN (SELECT stack FROM stack_members)", [])?;
        tx.commit()?;
        Ok(id)
    }

    /// Breaks up every stack these photos are in.
    pub fn unstack(&self, photos: &[i64]) -> Result<(), DbError> {
        let tx = self.conn.unchecked_transaction()?;
        for p in photos {
            let s: Option<i64> = tx.query_row("SELECT stack FROM stack_members WHERE image_id = ?1", [*p], |r| r.get(0)).optional()?;
            if let Some(s) = s {
                tx.execute("DELETE FROM stack_members WHERE stack = ?1", [s])?;
                tx.execute("DELETE FROM stacks WHERE id = ?1", [s])?;
            }
        }
        tx.commit()
    }

    pub fn set_stack_collapsed(&self, stack: i64, collapsed: bool) -> Result<(), DbError> {
        self.conn.execute("UPDATE stacks SET collapsed = ?2 WHERE id = ?1", params![stack, collapsed as i64])?;
        Ok(())
    }

    // ------------------------------------------------------------ XMP sidecars

    /// What a photo's sidecar should hold.
    fn xmp_data(&self, id: i64) -> Result<Option<(PathBuf, XmpData)>, DbError> {
        let Some(r) = self.image(id)? else { return Ok(None) };
        let mut st = self.conn.prepare_cached(
            "SELECT k.name FROM image_keywords ik JOIN keywords k ON k.id = ik.keyword_id WHERE ik.image_id = ?1 ORDER BY k.name COLLATE NOCASE",
        )?;
        let keywords: Vec<String> = st.query_map([id], |r| r.get(0))?.collect::<Result<_, _>>()?;
        let cols: Vec<&str> = MetaField::ALL.iter().map(|f| f.column()).collect();
        let m: Meta = self
            .conn
            .query_row(&format!("SELECT {} FROM meta WHERE image_id = ?1", cols.join(", ")), [id], |r| {
                let mut m = Meta::default();
                for (i, f) in m.fields.iter_mut().enumerate() {
                    *f = r.get(i)?;
                }
                Ok(m)
            })
            .optional()?
            .unwrap_or_default();
        let rating = if r.flag == Flag::Rejected { -1 } else { r.rating as i32 };
        let get = |f: MetaField| Some(m.get(f).to_string());
        let data = XmpData {
            rating: Some(rating),
            label: label_name(r.color_label).map(String::from),
            keywords,
            title: get(MetaField::Title),
            caption: get(MetaField::Caption),
            creator: get(MetaField::Creator),
            rights: get(MetaField::Copyright),
            headline: get(MetaField::Headline),
            city: get(MetaField::City),
            state: get(MetaField::State),
            country: get(MetaField::Country),
            location: get(MetaField::Location),
            date_time_original: (r.capture_time > 0).then(|| format_capture_time(r.capture_time)),
        };
        Ok(Some((r.path, data)))
    }

    /// Writes the photo's rating, label, keywords, title, caption, IPTC fields and capture
    /// time to its XMP sidecar.
    /// Virtual copies have no file of their own and are skipped (Ok(None)).
    pub fn write_xmp(&self, id: i64) -> Result<Option<PathBuf>, String> {
        if id < 0 {
            return Ok(None);
        }
        let Some((path, data)) = self.xmp_data(id).map_err(|e| e.to_string())? else { return Ok(None) };
        xmp::write(&path, &data).map(Some).map_err(|e| e.to_string())
    }

    /// Reads the photo's XMP sidecar (if it has one) into the catalog. Returns whether
    /// there was one.
    pub fn read_xmp(&self, id: i64) -> Result<bool, DbError> {
        if id < 0 {
            return Ok(false);
        }
        let Some(r) = self.image(id)? else { return Ok(false) };
        let Some(d) = xmp::read(&r.path) else { return Ok(false) };
        self.apply_xmp(id, &d)?;
        Ok(true)
    }

    pub(crate) fn apply_xmp(&self, id: i64, d: &XmpData) -> Result<(), DbError> {
        match d.rating {
            Some(-1) => self.set_flag(id, Flag::Rejected)?,
            Some(n) => self.set_rating(id, n.clamp(0, 5) as u8)?,
            None => {}
        }
        if let Some(l) = &d.label {
            self.set_color_label(id, label_from_name(l))?;
        }
        if !d.keywords.is_empty() {
            self.add_keywords(&[id], &d.keywords)?;
        }
        for (f, v) in [
            (MetaField::Title, &d.title),
            (MetaField::Caption, &d.caption),
            (MetaField::Creator, &d.creator),
            (MetaField::Copyright, &d.rights),
            (MetaField::Headline, &d.headline),
            (MetaField::City, &d.city),
            (MetaField::State, &d.state),
            (MetaField::Country, &d.country),
            (MetaField::Location, &d.location),
        ] {
            if let Some(v) = v.as_ref().filter(|v| !v.is_empty()) {
                self.set_meta_field(&[id], f, v)?;
            }
        }
        // A capture time edited in TSEVA or Lightroom travels in the sidecar.
        if let Some(t) = d.date_time_original.as_deref().and_then(parse_capture_time).filter(|t| *t > 0) {
            if id > 0 {
                self.set_capture_times(&[(id, t)])?;
            }
        }
        Ok(())
    }

    // ------------------------------------------------------------ settings groups

    /// Settings whose key starts with `prefix` (the prefix cut off), by key.
    pub fn settings_with_prefix(&self, prefix: &str) -> Result<Vec<(String, String)>, DbError> {
        let mut st = self.conn.prepare("SELECT key, value FROM settings WHERE substr(key, 1, ?2) = ?1 ORDER BY key COLLATE NOCASE")?;
        let rows = st.query_map(params![prefix, prefix.chars().count() as i64], |r| {
            Ok((r.get::<_, String>(0)?.chars().skip(prefix.chars().count()).collect(), r.get(1)?))
        })?;
        rows.collect()
    }

    pub fn delete_setting(&self, key: &str) -> Result<(), DbError> {
        self.conn.execute("DELETE FROM settings WHERE key = ?1", [key])?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn cat_with(n: usize) -> (Catalog, Vec<i64>) {
        let c = Catalog::open_in_memory().unwrap();
        for i in 0..n {
            c.conn
                .execute(
                    "INSERT INTO images (path, folder, file_name, file_size, mtime, capture_time) VALUES (?1, 'd', ?2, 1, 1, ?3)",
                    params![format!("d/{i}.ARW"), format!("{i}.ARW"), i as i64],
                )
                .unwrap();
        }
        let ids = c.images_in_folder(Path::new("d")).unwrap().iter().map(|r| r.id).collect();
        (c, ids)
    }

    #[test]
    fn collections() {
        let (c, ids) = cat_with(4);
        let a = c.create_collection("Best", CollectionKind::Normal, "").unwrap();
        c.add_to_collection(a, &[ids[1], ids[3], ids[3]]).unwrap();
        let v = c.create_virtual_copy(ids[0], "").unwrap();
        c.add_to_collection(a, &[v]).unwrap();
        let got: Vec<i64> = c.images_in_collection(a).unwrap().iter().map(|r| r.id).collect();
        assert_eq!(got, vec![v, ids[1], ids[3]]);
        c.remove_from_collection(a, &[ids[1]]).unwrap();
        assert_eq!(c.images_in_collection(a).unwrap().len(), 2);
        let q = c.quick_collection().unwrap();
        assert_eq!(c.quick_collection().unwrap(), q);
        c.rename_collection(a, "Keepers").unwrap();
        let all = c.collections().unwrap();
        assert_eq!(all[0].kind, CollectionKind::Quick);
        assert_eq!((all[1].name.as_str(), all[1].count), ("Keepers", 2));
        c.delete_collection(a).unwrap();
        assert_eq!(c.collections().unwrap().len(), 1);
        assert_eq!(c.all_images().unwrap().len(), 5);
    }

    #[test]
    fn keywords_and_meta() {
        let (c, ids) = cat_with(3);
        c.add_keywords(&ids[..2], &["Beach".into(), " Sun ".into(), "".into()]).unwrap();
        c.add_keywords(&ids[..1], &["beach".into()]).unwrap(); // same keyword, any case
        let m = c.image_keywords().unwrap();
        assert_eq!(m[&ids[0]], vec!["Beach".to_string(), "Sun".to_string()]);
        assert_eq!(c.keyword_counts().unwrap(), vec![("Beach".to_string(), 2), ("Sun".to_string(), 2)]);
        c.remove_keywords(&ids[..1], &["Sun".into()]).unwrap();
        assert_eq!(c.keyword_counts().unwrap()[1].1, 1);
        c.delete_keyword("Beach").unwrap();
        assert_eq!(c.keyword_counts().unwrap().len(), 1);
        c.set_title(&ids[..2], "T").unwrap();
        c.set_caption(&ids[1..2], "C").unwrap();
        let t = c.titles().unwrap();
        assert_eq!(t[&ids[1]], ("T".to_string(), "C".to_string()));
        c.exclude_files(&[PathBuf::from("d/1.ARW")]).unwrap();
        assert!(!c.titles().unwrap().contains_key(&ids[1]));
    }

    #[test]
    fn stacks() {
        let (c, ids) = cat_with(5);
        let s = c.create_stack(&[ids[2], ids[0], ids[1]]).unwrap();
        assert_eq!(c.stacks().unwrap(), vec![Stack { id: s, collapsed: true, members: vec![ids[2], ids[0], ids[1]] }]);
        // A photo moves to a newer stack; the old one loses it.
        let s2 = c.create_stack(&[ids[1], ids[3]]).unwrap();
        let all = c.stacks().unwrap();
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].members, vec![ids[2], ids[0]]);
        c.set_stack_collapsed(s2, false).unwrap();
        assert!(!c.stacks().unwrap()[1].collapsed);
        c.unstack(&[ids[0]]).unwrap();
        assert_eq!(c.stacks().unwrap().len(), 1);
    }

    #[test]
    fn xmp_write_and_read() {
        let dir = std::env::temp_dir().join(format!("tseva-xmp-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let raw = dir.join("a.ARW");
        let c = Catalog::open_in_memory().unwrap();
        c.conn
            .execute("INSERT INTO images (path, folder, file_name, file_size, mtime) VALUES (?1, ?2, 'a.ARW', 1, 1)", params![raw.to_string_lossy(), dir.to_string_lossy()])
            .unwrap();
        let id = c.images_in_folder(&dir).unwrap()[0].id;
        c.set_rating(id, 3).unwrap();
        c.set_color_label(id, ColorLabel::Green).unwrap();
        c.add_keywords(&[id], &["Dog".into()]).unwrap();
        c.set_title(&[id], "Rex").unwrap();
        c.set_meta_field(&[id], MetaField::Country, "Belgium").unwrap();
        c.set_capture_times(&[(id, 1_700_000_000)]).unwrap();
        let p = c.write_xmp(id).unwrap().unwrap();
        assert_eq!(p, dir.join("a.xmp"));
        // A fresh catalog picks the marks up from the sidecar.
        let c2 = Catalog::open_in_memory().unwrap();
        c2.conn
            .execute("INSERT INTO images (path, folder, file_name, file_size, mtime) VALUES (?1, ?2, 'a.ARW', 1, 1)", params![raw.to_string_lossy(), dir.to_string_lossy()])
            .unwrap();
        let id2 = c2.images_in_folder(&dir).unwrap()[0].id;
        assert!(c2.read_xmp(id2).unwrap());
        let r = c2.image(id2).unwrap().unwrap();
        assert_eq!((r.rating, r.color_label), (3, ColorLabel::Green));
        assert_eq!(c2.image_keywords().unwrap()[&id2], vec!["Dog".to_string()]);
        assert_eq!(c2.titles().unwrap()[&id2].0, "Rex");
        assert_eq!(c2.metadata().unwrap()[&id2].get(MetaField::Country), "Belgium");
        assert_eq!(c2.image(id2).unwrap().unwrap().capture_time, 1_700_000_000);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn settings_prefix() {
        let c = Catalog::open_in_memory().unwrap();
        c.set_setting("filter_preset:B", "2").unwrap();
        c.set_setting("filter_preset:a", "1").unwrap();
        c.set_setting("other", "x").unwrap();
        assert_eq!(c.settings_with_prefix("filter_preset:").unwrap(), vec![("a".into(), "1".into()), ("B".into(), "2".into())]);
        c.delete_setting("filter_preset:a").unwrap();
        assert_eq!(c.settings_with_prefix("filter_preset:").unwrap().len(), 1);
    }

    #[test]
    fn capture_time_edits() {
        let (c, ids) = cat_with(3); // capture times 0, 1, 2
        let v = c.create_virtual_copy(ids[1], "").unwrap();
        // The copy and its master move once, together.
        let got = c.shift_capture_times(&[ids[1], v, ids[2]], 3600).unwrap();
        assert_eq!(got, vec![(ids[1], 3601), (ids[2], 3602)]);
        assert_eq!(c.image(v).unwrap().unwrap().capture_time, 3601);
        c.shift_capture_times(&[ids[2]], -2).unwrap();
        assert_eq!(c.image(ids[2]).unwrap().unwrap().capture_time, 3600);
        c.set_capture_times(&[(ids[0], 1_700_000_000)]).unwrap();
        // The folder is shown in capture order.
        let order: Vec<i64> = c.images_in_folder(Path::new("d")).unwrap().iter().map(|r| r.id).collect();
        assert_eq!(order, vec![ids[2], ids[1], v, ids[0]]);
    }

    #[test]
    fn capture_time_text() {
        assert_eq!(format_capture_time(1_700_000_000), "2023-11-14T22:13:20");
        for t in [0, 951_782_400, 1_700_000_000, 4_102_444_799] {
            assert_eq!(parse_capture_time(&format_capture_time(t)), Some(t));
        }
        assert_eq!(parse_capture_time("2023-11-14 22:13"), Some(1_700_000_000 - 20));
        assert_eq!(parse_capture_time("2023-11-14T22:13:20.50+01:00"), Some(1_700_000_000));
        assert_eq!(parse_capture_time("2023-11-14T22:13:20-05:00"), Some(1_700_000_000));
        assert_eq!(parse_capture_time("2023-11-14"), Some(1_699_920_000));
        assert_eq!(parse_capture_time("2023-13-14"), None);
        assert_eq!(parse_capture_time("yesterday"), None);
    }

    #[test]
    fn meta_fields() {
        let (c, ids) = cat_with(2);
        c.set_meta_field(&ids, MetaField::City, "Ghent").unwrap();
        c.set_meta_field(&ids[..1], MetaField::Creator, "Ann").unwrap();
        c.set_title(&ids[..1], "T").unwrap();
        let m = c.metadata().unwrap();
        assert_eq!((m[&ids[0]].get(MetaField::City), m[&ids[0]].get(MetaField::Creator), m[&ids[0]].get(MetaField::Title)), ("Ghent", "Ann", "T"));
        assert_eq!(m[&ids[1]].get(MetaField::Creator), "");
        c.set_meta_field(&ids[1..], MetaField::City, "").unwrap();
        assert!(!c.metadata().unwrap().contains_key(&ids[1]));
        assert_eq!(c.titles().unwrap()[&ids[0]].0, "T");
    }

    #[test]
    fn folders_and_relink() {
        let c = Catalog::open_in_memory().unwrap();
        for (path, folder) in [("old/a.ARW", "old"), ("old/sub/b.ARW", "old/sub"), ("older/c.ARW", "older")] {
            c.conn.execute("INSERT INTO images (path, folder, file_name, file_size, mtime) VALUES (?1, ?2, 'x', 1, 1)", params![path, folder]).unwrap();
        }
        let a = c.images_in_folder(Path::new("old")).unwrap()[0].id;
        c.set_rating(a, 4).unwrap();
        c.set_folder_favorite(Path::new("old"), true).unwrap();
        c.set_folder_label(Path::new("old"), ColorLabel::Green).unwrap();
        c.set_folder_label(Path::new("older"), ColorLabel::Red).unwrap();
        let f = c.folder_infos().unwrap();
        assert_eq!(f.len(), 3);
        assert_eq!((f[0].path.as_path(), f[0].count, f[0].favorite, f[0].label), (Path::new("old"), 1, true, ColorLabel::Green));
        assert!(!f[1].favorite);
        // Relinking "old" moves its subfolder too, but not "older"; marks stay.
        assert_eq!(c.relink_folder(Path::new("old"), Path::new("new")).unwrap(), 2);
        let f = c.folder_infos().unwrap();
        let names: Vec<&Path> = f.iter().map(|f| f.path.as_path()).collect();
        assert_eq!(names, vec![Path::new("new"), Path::new("new/sub"), Path::new("older")]);
        assert!(f[0].favorite && f[0].label == ColorLabel::Green);
        let r = c.image(a).unwrap().unwrap();
        assert_eq!((r.path, r.rating), (PathBuf::from("new/a.ARW"), 4));
        // A clash with a photo already in the catalog changes nothing.
        c.conn.execute("INSERT INTO images (path, folder, file_name, file_size, mtime) VALUES ('x/a.ARW', 'x', 'a', 1, 1)", []).unwrap();
        assert!(c.relink_folder(Path::new("new"), Path::new("x")).is_err());
        assert_eq!(c.image(a).unwrap().unwrap().path, PathBuf::from("new/a.ARW"));
    }

    #[test]
    fn fingerprints_roundtrip() {
        let (c, ids) = cat_with(2);
        let fp = Fingerprint { dhash: u64::MAX - 5, look: [7; LOOK_LEN], hist: [3; HIST_LEN] };
        c.save_fingerprints(&[(ids[0], 99, fp)]).unwrap();
        assert_eq!(c.fingerprints().unwrap()[&ids[0]], (99, fp));
        c.exclude_files(&[PathBuf::from("d/0.ARW")]).unwrap();
        assert!(c.fingerprints().unwrap().is_empty());
    }
}
