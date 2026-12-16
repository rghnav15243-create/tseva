//! Library organisation kept in the catalog: collections (plain, smart, the Quick
//! Collection), keywords, title and caption, stacks, and XMP sidecars.
//! Photo ids may be negative (virtual copies): each copy has its own keywords,
//! collections and stack place.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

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

fn label_from_name(s: &str) -> ColorLabel {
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
            ] {
                self.conn.execute(sql, [id])?;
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

    fn keyword_id(&self, name: &str) -> Result<i64, DbError> {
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
        let (title, caption): (String, String) = self
            .conn
            .query_row("SELECT title, caption FROM meta WHERE image_id = ?1", [id], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?
            .unwrap_or_default();
        let rating = if r.flag == Flag::Rejected { -1 } else { r.rating as i32 };
        let data = XmpData {
            rating: Some(rating),
            label: label_name(r.color_label).map(String::from),
            keywords,
            title: Some(title),
            caption: Some(caption),
        };
        Ok(Some((r.path, data)))
    }

    /// Writes the photo's rating, label, keywords, title and caption to its XMP sidecar.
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
        if let Some(t) = d.title.as_ref().filter(|t| !t.is_empty()) {
            self.set_title(&[id], t)?;
        }
        if let Some(c) = d.caption.as_ref().filter(|c| !c.is_empty()) {
            self.set_caption(&[id], c)?;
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
        let dir = std::env::temp_dir().join(format!("lumen-xmp-test-{}", std::process::id()));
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
}
