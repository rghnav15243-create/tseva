//! Catalog version 4 (self-contained migration): file content hashes for Find Duplicates,
//! faces and people for the People view, and CLIP descriptions for Visual Search.
//! Faces and descriptions are numbers computed on this computer; they never leave it.
//! A named person is also a keyword on each photo with a confirmed face of them.

use std::collections::{HashMap, HashSet};

use rusqlite::{params, Connection, OptionalExtension};

use crate::{Catalog, DbError, ImageRecord};

pub(crate) const SCHEMA_V4: &str = "
CREATE TABLE IF NOT EXISTS file_hashes (
    image_id INTEGER PRIMARY KEY,
    mtime    INTEGER NOT NULL,
    size     INTEGER NOT NULL,
    hash     TEXT NOT NULL
);
-- Photos searched for faces (redone when the file changes or the method improves).
CREATE TABLE IF NOT EXISTS face_scans (
    image_id INTEGER PRIMARY KEY,
    mtime    INTEGER NOT NULL,
    version  INTEGER NOT NULL
);
-- Box as fractions of the upright photo. person_id NULL: unnamed; confirmed 0 with a
-- person: a suggestion waiting for the user.
CREATE TABLE IF NOT EXISTS faces (
    id        INTEGER PRIMARY KEY,
    image_id  INTEGER NOT NULL,
    x REAL NOT NULL, y REAL NOT NULL, w REAL NOT NULL, h REAL NOT NULL,
    score     REAL NOT NULL,
    embedding BLOB NOT NULL,
    person_id INTEGER,
    confirmed INTEGER NOT NULL DEFAULT 0,
    crop      BLOB
);
CREATE INDEX IF NOT EXISTS faces_by_image ON faces(image_id);
CREATE INDEX IF NOT EXISTS faces_by_person ON faces(person_id);
CREATE TABLE IF NOT EXISTS people (
    id    INTEGER PRIMARY KEY,
    name  TEXT NOT NULL UNIQUE COLLATE NOCASE,
    cover INTEGER
);
-- \"Not this person\" answers, so a rejected suggestion doesn't come back.
CREATE TABLE IF NOT EXISTS face_rejects (
    face_id   INTEGER NOT NULL,
    person_id INTEGER NOT NULL,
    PRIMARY KEY (face_id, person_id)
);
CREATE TABLE IF NOT EXISTS clip_embeddings (
    image_id  INTEGER PRIMARY KEY,
    mtime     INTEGER NOT NULL,
    embedding BLOB NOT NULL
);
";

/// Creates the version 4 tables (does nothing when they exist).
pub(crate) fn migrate_v4(conn: &Connection) -> Result<(), DbError> {
    conn.execute_batch(SCHEMA_V4)
}

/// Tables of this module keyed by photo, cleared when a photo leaves the catalog.
pub(crate) const PHOTO_TABLES: [&str; 4] = ["file_hashes", "face_scans", "faces", "clip_embeddings"];

fn to_blob(v: &[f32]) -> Vec<u8> {
    v.iter().flat_map(|x| x.to_le_bytes()).collect()
}

fn from_blob(b: &[u8]) -> Vec<f32> {
    b.chunks_exact(4).map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect()
}

/// A face found in a photo, ready to store.
#[derive(Debug, Clone)]
pub struct NewFace {
    /// x, y, w, h as fractions of the upright photo.
    pub rect: [f32; 4],
    pub score: f32,
    pub embedding: Vec<f32>,
    /// Small JPEG of the face for the People view.
    pub crop: Vec<u8>,
}

#[derive(Debug, Clone)]
pub struct FaceRow {
    pub id: i64,
    pub image_id: i64,
    pub rect: [f32; 4],
    pub score: f32,
    pub embedding: Vec<f32>,
    pub person: Option<i64>,
    pub confirmed: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Person {
    pub id: i64,
    pub name: String,
    /// The face shown on the person's card.
    pub cover: Option<i64>,
}

impl Catalog {
    // ------------------------------------------------------------ photos by id

    /// These photos (real ones; virtual copies come with their master), in the given order.
    pub fn images_by_ids(&self, ids: &[i64]) -> Result<Vec<ImageRecord>, DbError> {
        let want: HashSet<i64> = ids.iter().copied().collect();
        let mut out: HashMap<i64, ImageRecord> = HashMap::new();
        for chunk in ids.iter().filter(|i| **i > 0).collect::<Vec<_>>().chunks(500) {
            let list = chunk.iter().map(|i| i.to_string()).collect::<Vec<_>>().join(",");
            for r in self.images_where(&format!("id IN ({list})"), [])? {
                if want.contains(&r.id) {
                    out.insert(r.id, r);
                }
            }
        }
        Ok(ids.iter().filter_map(|i| out.remove(i)).collect())
    }

    // ------------------------------------------------------------ file hashes

    /// Stored content hashes: photo -> (file time, size, hash).
    pub fn file_hashes(&self) -> Result<HashMap<i64, (i64, u64, String)>, DbError> {
        let mut st = self.conn.prepare("SELECT image_id, mtime, size, hash FROM file_hashes")?;
        let rows = st.query_map([], |r| Ok((r.get::<_, i64>(0)?, (r.get::<_, i64>(1)?, r.get::<_, i64>(2)? as u64, r.get::<_, String>(3)?))))?;
        rows.collect()
    }

    pub fn save_file_hashes(&self, items: &[(i64, i64, u64, String)]) -> Result<(), DbError> {
        let tx = self.conn.unchecked_transaction()?;
        {
            let mut st = tx.prepare("INSERT OR REPLACE INTO file_hashes (image_id, mtime, size, hash) VALUES (?1, ?2, ?3, ?4)")?;
            for (id, mtime, size, h) in items {
                st.execute(params![id, mtime, *size as i64, h])?;
            }
        }
        tx.commit()
    }

    // ------------------------------------------------------------ face index

    /// Photos already searched for faces: photo -> (file time, method version).
    pub fn face_scans(&self) -> Result<HashMap<i64, (i64, i64)>, DbError> {
        let mut st = self.conn.prepare("SELECT image_id, mtime, version FROM face_scans")?;
        let rows = st.query_map([], |r| Ok((r.get::<_, i64>(0)?, (r.get::<_, i64>(1)?, r.get::<_, i64>(2)?))))?;
        rows.collect()
    }

    /// Stores the faces found in photos (replacing earlier results for them; names given
    /// to the old faces are kept for a new face in the same place).
    pub fn save_face_scans(&self, items: &[(i64, i64, i64, Vec<NewFace>)]) -> Result<(), DbError> {
        let tx = self.conn.unchecked_transaction()?;
        for (image, mtime, version, faces) in items {
            let old: Vec<([f32; 4], Option<i64>, bool)> = {
                let mut st = tx.prepare_cached("SELECT x, y, w, h, person_id, confirmed FROM faces WHERE image_id = ?1 AND person_id IS NOT NULL")?;
                let rows = st.query_map([image], |r| {
                    Ok(([r.get::<_, f64>(0)? as f32, r.get::<_, f64>(1)? as f32, r.get::<_, f64>(2)? as f32, r.get::<_, f64>(3)? as f32], r.get(4)?, r.get::<_, i64>(5)? != 0))
                })?;
                rows.collect::<Result<_, _>>()?
            };
            tx.execute("DELETE FROM faces WHERE image_id = ?1", [image])?;
            let mut st = tx.prepare_cached("INSERT INTO faces (image_id, x, y, w, h, score, embedding, person_id, confirmed, crop) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)")?;
            for f in faces {
                // Same place (centre within half a face) keeps its name.
                let keep = old.iter().find(|(r, _, _)| {
                    let (cx, cy) = (r[0] + r[2] / 2.0, r[1] + r[3] / 2.0);
                    ((f.rect[0] + f.rect[2] / 2.0) - cx).abs() < r[2] / 2.0 && ((f.rect[1] + f.rect[3] / 2.0) - cy).abs() < r[3] / 2.0
                });
                let (person, confirmed) = keep.map_or((None, false), |k| (k.1, k.2));
                let [x, y, w, h] = f.rect;
                st.execute(params![image, x, y, w, h, f.score, to_blob(&f.embedding), person, confirmed as i64, &f.crop])?;
            }
            tx.execute("INSERT OR REPLACE INTO face_scans (image_id, mtime, version) VALUES (?1, ?2, ?3)", params![image, mtime, version])?;
        }
        tx.commit()
    }

    /// Every face of photos still in the catalog.
    pub fn faces(&self) -> Result<Vec<FaceRow>, DbError> {
        let mut st = self.conn.prepare(
            "SELECT f.id, f.image_id, f.x, f.y, f.w, f.h, f.score, f.embedding, f.person_id, f.confirmed FROM faces f
             JOIN images i ON i.id = f.image_id ORDER BY i.capture_time, f.id",
        )?;
        let rows = st.query_map([], |r| {
            Ok(FaceRow {
                id: r.get(0)?,
                image_id: r.get(1)?,
                rect: [r.get::<_, f64>(2)? as f32, r.get::<_, f64>(3)? as f32, r.get::<_, f64>(4)? as f32, r.get::<_, f64>(5)? as f32],
                score: r.get::<_, f64>(6)? as f32,
                embedding: from_blob(&r.get::<_, Vec<u8>>(7)?),
                person: r.get(8)?,
                confirmed: r.get::<_, i64>(9)? != 0,
            })
        })?;
        rows.collect()
    }

    /// The face's small JPEG.
    pub fn face_crop(&self, face: i64) -> Result<Option<Vec<u8>>, DbError> {
        Ok(self.conn.query_row("SELECT crop FROM faces WHERE id = ?1", [face], |r| r.get::<_, Option<Vec<u8>>>(0)).optional()?.flatten())
    }

    pub fn people(&self) -> Result<Vec<Person>, DbError> {
        let mut st = self.conn.prepare("SELECT id, name, cover FROM people ORDER BY name COLLATE NOCASE")?;
        let rows = st.query_map([], |r| Ok(Person { id: r.get(0)?, name: r.get(1)?, cover: r.get(2)? }))?;
        rows.collect()
    }

    /// The person with this name, made if new.
    pub fn person_named(&self, name: &str) -> Result<i64, DbError> {
        let name = name.trim();
        self.conn.execute("INSERT OR IGNORE INTO people (name) VALUES (?1)", [name])?;
        self.conn.query_row("SELECT id FROM people WHERE name = ?1", [name], |r| r.get(0))
    }

    fn person_name(&self, id: i64) -> Result<Option<String>, DbError> {
        self.conn.query_row("SELECT name FROM people WHERE id = ?1", [id], |r| r.get(0)).optional()
    }

    pub fn set_person_cover(&self, person: i64, face: i64) -> Result<(), DbError> {
        self.conn.execute("UPDATE people SET cover = ?2 WHERE id = ?1", params![person, face])?;
        Ok(())
    }

    /// Photos with a confirmed face of the person.
    fn person_photos(&self, person: i64) -> Result<Vec<i64>, DbError> {
        let mut st = self.conn.prepare("SELECT DISTINCT image_id FROM faces WHERE person_id = ?1 AND confirmed = 1")?;
        let rows = st.query_map([person], |r| r.get(0))?;
        rows.collect()
    }

    /// Names faces (confirmed), or takes their name away (`person` None). The person's
    /// keyword follows: on photos that gain a confirmed face, off photos that lose the last.
    pub fn assign_faces(&self, faces: &[i64], person: Option<i64>) -> Result<(), DbError> {
        // Which people lose faces, and on which photos.
        let mut touched: Vec<(i64, i64)> = Vec::new(); // (person, photo)
        {
            let mut st = self.conn.prepare("SELECT person_id, image_id FROM faces WHERE id = ?1 AND person_id IS NOT NULL AND confirmed = 1")?;
            for f in faces {
                if let Some(row) = st.query_row([f], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))).optional()? {
                    touched.push(row);
                }
            }
        }
        let tx = self.conn.unchecked_transaction()?;
        {
            let mut st = tx.prepare("UPDATE faces SET person_id = ?2, confirmed = ?3 WHERE id = ?1")?;
            for f in faces {
                st.execute(params![f, person, person.is_some() as i64])?;
            }
        }
        tx.commit()?;
        for (p, photo) in touched {
            if Some(p) == person {
                continue;
            }
            let still: bool = self.conn.prepare("SELECT 1 FROM faces WHERE person_id = ?1 AND image_id = ?2 AND confirmed = 1")?.exists([p, photo])?;
            if !still {
                if let Some(name) = self.person_name(p)? {
                    self.remove_keywords(&[photo], &[name])?;
                }
            }
        }
        if let Some(p) = person {
            if let Some(name) = self.person_name(p)? {
                let photos = self.person_photos(p)?;
                self.add_keywords(&photos, &[name])?;
            }
            let has_cover: bool = self.conn.prepare("SELECT 1 FROM people WHERE id = ?1 AND cover IN (SELECT id FROM faces WHERE person_id = ?1)")?.exists([p])?;
            if !has_cover {
                if let Some(f) = faces.first() {
                    self.set_person_cover(p, *f)?;
                }
            }
        }
        Ok(())
    }

    /// Replaces every open suggestion ("is this X?") with these (face, person) pairs.
    pub fn set_face_suggestions(&self, pairs: &[(i64, i64)]) -> Result<(), DbError> {
        let tx = self.conn.unchecked_transaction()?;
        tx.execute("UPDATE faces SET person_id = NULL WHERE confirmed = 0", [])?;
        {
            let mut st = tx.prepare("UPDATE faces SET person_id = ?2 WHERE id = ?1 AND confirmed = 0")?;
            for (f, p) in pairs {
                st.execute([f, p])?;
            }
        }
        tx.commit()
    }

    /// "Not this person": the suggestion goes and won't be made again.
    pub fn reject_suggestion(&self, faces: &[i64], person: i64) -> Result<(), DbError> {
        for f in faces {
            self.conn.execute("INSERT OR IGNORE INTO face_rejects (face_id, person_id) VALUES (?1, ?2)", [f, &person])?;
            self.conn.execute("UPDATE faces SET person_id = NULL WHERE id = ?1 AND confirmed = 0", [f])?;
        }
        Ok(())
    }

    pub fn face_rejects(&self) -> Result<HashSet<(i64, i64)>, DbError> {
        let mut st = self.conn.prepare("SELECT face_id, person_id FROM face_rejects")?;
        let rows = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
        rows.collect()
    }

    /// Renames a person and their keyword (merging into an existing person of that name).
    pub fn rename_person(&self, id: i64, name: &str) -> Result<i64, DbError> {
        let name = name.trim();
        let Some(old) = self.person_name(id)? else { return Ok(id) };
        if old == name {
            return Ok(id);
        }
        let photos = self.person_photos(id)?;
        let other: Option<i64> = self.conn.query_row("SELECT id FROM people WHERE name = ?1 AND id != ?2", params![name, id], |r| r.get(0)).optional()?;
        self.remove_keywords(&photos, &[old.clone()])?;
        let target = match other {
            Some(o) => {
                self.conn.execute("UPDATE faces SET person_id = ?2 WHERE person_id = ?1", [id, o])?;
                self.conn.execute("UPDATE face_rejects SET person_id = ?2 WHERE person_id = ?1", [id, o])?;
                self.conn.execute("DELETE FROM people WHERE id = ?1", [id])?;
                o
            }
            None => {
                self.conn.execute("UPDATE people SET name = ?2 WHERE id = ?1", params![id, name])?;
                id
            }
        };
        // The old keyword goes if nothing else uses it.
        let used: bool = self.conn.prepare("SELECT 1 FROM image_keywords ik JOIN keywords k ON k.id = ik.keyword_id WHERE k.name = ?1")?.exists([&old])?;
        if !used {
            self.delete_keyword(&old)?;
        }
        let photos = self.person_photos(target)?;
        self.add_keywords(&photos, &[name.to_string()])?;
        Ok(target)
    }

    /// Forgets a person: their faces become unnamed and their keyword comes off.
    pub fn delete_person(&self, id: i64) -> Result<(), DbError> {
        let photos = self.person_photos(id)?;
        if let Some(name) = self.person_name(id)? {
            self.remove_keywords(&photos, &[name])?;
        }
        self.conn.execute("UPDATE faces SET person_id = NULL, confirmed = 0 WHERE person_id = ?1", [id])?;
        self.conn.execute("DELETE FROM face_rejects WHERE person_id = ?1", [id])?;
        self.conn.execute("DELETE FROM people WHERE id = ?1", [id])?;
        Ok(())
    }

    // ------------------------------------------------------------ visual search

    /// Stored CLIP descriptions: photo -> (file time, 512 numbers).
    pub fn clip_embeddings(&self) -> Result<HashMap<i64, (i64, Vec<f32>)>, DbError> {
        let mut st = self.conn.prepare("SELECT image_id, mtime, embedding FROM clip_embeddings")?;
        let rows = st.query_map([], |r| Ok((r.get::<_, i64>(0)?, (r.get::<_, i64>(1)?, from_blob(&r.get::<_, Vec<u8>>(2)?)))))?;
        rows.collect()
    }

    pub fn save_clip_embeddings(&self, items: &[(i64, i64, Vec<f32>)]) -> Result<(), DbError> {
        let tx = self.conn.unchecked_transaction()?;
        {
            let mut st = tx.prepare("INSERT OR REPLACE INTO clip_embeddings (image_id, mtime, embedding) VALUES (?1, ?2, ?3)")?;
            for (id, mtime, v) in items {
                st.execute(params![id, mtime, to_blob(v)])?;
            }
        }
        tx.commit()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn photo(c: &Catalog, name: &str) -> i64 {
        c.conn
            .execute("INSERT INTO images (path, folder, file_name, file_size, mtime) VALUES (?1, 'f', ?1, 1, 1)", [name])
            .unwrap();
        c.conn.last_insert_rowid()
    }

    #[test]
    fn people_become_keywords() {
        let c = Catalog::open_in_memory().unwrap();
        let (a, b) = (photo(&c, "a.jpg"), photo(&c, "b.jpg"));
        let face = |x: f32| NewFace { rect: [x, 0.1, 0.2, 0.2], score: 0.9, embedding: vec![1.0, 0.0], crop: vec![1, 2] };
        c.save_face_scans(&[(a, 1, 1, vec![face(0.1), face(0.6)]), (b, 1, 1, vec![face(0.3)])]).unwrap();
        let faces = c.faces().unwrap();
        assert_eq!(faces.len(), 3);
        assert_eq!(faces[0].embedding, vec![1.0, 0.0]);
        assert_eq!(c.face_crop(faces[0].id).unwrap(), Some(vec![1, 2]));
        let ann = c.person_named("Ann").unwrap();
        c.assign_faces(&[faces[0].id, faces[2].id], Some(ann)).unwrap();
        let kw = c.image_keywords().unwrap();
        assert_eq!(kw[&a], vec!["Ann".to_string()]);
        assert_eq!(kw[&b], vec!["Ann".to_string()]);
        // Renaming moves the keyword; a rescan keeps the name for a face in the same place.
        c.rename_person(ann, "Anna").unwrap();
        assert_eq!(c.image_keywords().unwrap()[&a], vec!["Anna".to_string()]);
        c.save_face_scans(&[(a, 2, 1, vec![face(0.11)])]).unwrap();
        let f = c.faces().unwrap();
        assert!(f.iter().any(|f| f.image_id == a && f.person == Some(ann) && f.confirmed));
        // Taking the face away removes the keyword from that photo only.
        let fb = f.iter().find(|f| f.image_id == b).unwrap().id;
        c.assign_faces(&[fb], None).unwrap();
        let kw = c.image_keywords().unwrap();
        assert!(kw.get(&b).is_none());
        assert_eq!(kw[&a], vec!["Anna".to_string()]);
        // Suggestions and rejections.
        c.set_face_suggestions(&[(fb, ann)]).unwrap();
        assert!(c.faces().unwrap().iter().any(|f| f.id == fb && f.person == Some(ann) && !f.confirmed));
        c.reject_suggestion(&[fb], ann).unwrap();
        assert!(c.face_rejects().unwrap().contains(&(fb, ann)));
        c.delete_person(ann).unwrap();
        assert!(c.image_keywords().unwrap().get(&a).is_none());
        assert!(c.people().unwrap().is_empty());
    }

    #[test]
    fn hashes_and_clip_roundtrip() {
        let c = Catalog::open_in_memory().unwrap();
        let a = photo(&c, "a.jpg");
        c.save_file_hashes(&[(a, 5, 100, "abc".into())]).unwrap();
        assert_eq!(c.file_hashes().unwrap()[&a], (5, 100, "abc".to_string()));
        c.save_clip_embeddings(&[(a, 5, vec![0.5, -0.25])]).unwrap();
        assert_eq!(c.clip_embeddings().unwrap()[&a], (5, vec![0.5, -0.25]));
        assert_eq!(c.images_by_ids(&[a, 999]).unwrap().len(), 1);
    }
}
