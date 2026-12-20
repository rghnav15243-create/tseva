//! Safe Copy and Move for imports, with a journal so an interrupted import can be resumed
//! or rolled back.
//!
//! A file is copied to a `.tseva-part` file, read back and compared (size and BLAKE3
//! hash) with the original, and only then renamed into place. A Move deletes the source
//! only after that check passed.

use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransferMode {
    Copy,
    Move,
}

const PART: &str = ".tseva-part";

fn hash_file(p: &Path) -> std::io::Result<(u64, blake3::Hash)> {
    let mut f = File::open(p)?;
    let mut h = blake3::Hasher::new();
    let mut buf = vec![0u8; 1 << 20];
    let mut n = 0u64;
    loop {
        let k = f.read(&mut buf)?;
        if k == 0 {
            break;
        }
        h.update(&buf[..k]);
        n += k as u64;
    }
    Ok((n, h.finalize()))
}

fn same_content(a: &Path, b: &Path) -> bool {
    match (a.metadata(), b.metadata()) {
        (Ok(x), Ok(y)) if x.len() == y.len() => matches!((hash_file(a), hash_file(b)), (Ok(p), Ok(q)) if p == q),
        _ => false,
    }
}

fn part_path(to: &Path) -> PathBuf {
    PathBuf::from(format!("{}{PART}", to.to_string_lossy()))
}

/// `to`, or `name (2).ext` and so on when a different file is already there.
fn free_name(to: &Path) -> PathBuf {
    let stem = to.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let ext = to.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
    (2..)
        .map(|n| to.with_file_name(format!("{stem} ({n}){ext}")))
        .find(|p| !p.exists())
        .unwrap()
}

/// Copies `from` to `to` and checks the copy. Returns the path written. Never overwrites a
/// different file: that gets a numbered name. The bool is true when an identical file was
/// already there (nothing was written).
fn copy_checked(from: &Path, to: &Path) -> Result<(PathBuf, bool), String> {
    let mut to = to.to_path_buf();
    if to.exists() {
        if same_content(from, &to) {
            return Ok((to, true));
        }
        to = free_name(&to);
    }
    let part = part_path(&to);
    let result = (|| -> Result<(), String> {
        let mut src = File::open(from).map_err(|e| format!("{}: {e}", from.display()))?;
        let mut dst = File::create(&part).map_err(|e| format!("{}: {e}", part.display()))?;
        let mut h = blake3::Hasher::new();
        let mut buf = vec![0u8; 1 << 20];
        let mut n = 0u64;
        loop {
            let k = src.read(&mut buf).map_err(|e| format!("{}: {e}", from.display()))?;
            if k == 0 {
                break;
            }
            h.update(&buf[..k]);
            dst.write_all(&buf[..k]).map_err(|e| format!("{}: {e}", part.display()))?;
            n += k as u64;
        }
        dst.sync_all().map_err(|e| format!("{}: {e}", part.display()))?;
        drop(dst);
        let (m, back) = hash_file(&part).map_err(|e| format!("{}: {e}", part.display()))?;
        if m != n || back != h.finalize() {
            return Err(format!("the copy of {} didn't match the original", from.display()));
        }
        std::fs::rename(&part, &to).map_err(|e| format!("{}: {e}", to.display()))
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    result.map(|()| (to, false))
}

/// Copies or moves one file safely. Returns where it ended up and whether an identical
/// file was already there.
pub fn transfer_file(from: &Path, to: &Path, mode: TransferMode) -> Result<(PathBuf, bool), String> {
    if mode == TransferMode::Move && !from.exists() && to.exists() {
        return Ok((to.to_path_buf(), true)); // moved just before an interruption
    }
    if mode == TransferMode::Move && !to.exists() && std::fs::rename(from, to).is_ok() {
        return Ok((to.to_path_buf(), false)); // same drive: the file itself moves, nothing to lose
    }
    let (dest, existed) = copy_checked(from, to)?;
    if mode == TransferMode::Move {
        // The copy has been read back and matched: now the original can go.
        std::fs::remove_file(from).map_err(|e| format!("copied, but couldn't remove {}: {e}", from.display()))?;
    }
    Ok((dest, existed))
}

#[derive(Debug, Clone)]
pub struct Item {
    pub from: PathBuf,
    /// Where it was meant to go; once done, where it went.
    pub to: PathBuf,
    pub done: bool,
    /// The file was already at the destination (so a rollback must leave it).
    pub preexisting: bool,
}

/// The record of one import, kept in the data folder until it has been finished.
#[derive(Debug)]
pub struct Journal {
    pub path: PathBuf,
    pub mode: TransferMode,
    pub catalog: PathBuf,
    pub items: Vec<Item>,
    log: Option<File>,
}

#[derive(Debug, Default)]
pub struct RollbackReport {
    pub restored: usize,
    pub removed: usize,
    pub left: Vec<String>,
}

fn esc(p: &Path) -> String {
    p.to_string_lossy().replace('\\', "\\\\").replace('\t', "\\t").replace('\n', "\\n")
}

fn unesc(s: &str) -> PathBuf {
    let mut out = String::new();
    let mut it = s.chars();
    while let Some(c) = it.next() {
        if c == '\\' {
            match it.next() {
                Some('t') => out.push('\t'),
                Some('n') => out.push('\n'),
                Some(o) => out.push(o),
                None => {}
            }
        } else {
            out.push(c);
        }
    }
    PathBuf::from(out)
}

impl Journal {
    /// Writes the plan (source, destination for every file) before anything is touched.
    pub fn create(dir: &Path, mode: TransferMode, catalog: &Path, plan: &[(PathBuf, PathBuf)]) -> std::io::Result<Journal> {
        std::fs::create_dir_all(dir)?;
        let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
        let path = dir.join(format!("import-{secs}.journal"));
        let mut text = format!("TSEVA-IMPORT-JOURNAL 1\nmode\t{}\ncatalog\t{}\n", if mode == TransferMode::Move { "move" } else { "copy" }, esc(catalog));
        for (f, t) in plan {
            text.push_str(&format!("P\t{}\t{}\n", esc(f), esc(t)));
        }
        let mut f = File::create(&path)?;
        f.write_all(text.as_bytes())?;
        f.sync_all()?;
        let log = std::fs::OpenOptions::new().append(true).open(&path)?;
        let items = plan.iter().map(|(f, t)| Item { from: f.clone(), to: t.clone(), done: false, preexisting: false }).collect();
        Ok(Journal { path, mode, catalog: catalog.to_path_buf(), items, log: Some(log) })
    }

    /// Reads a journal back (None if it isn't one).
    pub fn load(path: &Path) -> Option<Journal> {
        let text = std::fs::read_to_string(path).ok()?;
        let mut lines = text.lines();
        if lines.next()? != "TSEVA-IMPORT-JOURNAL 1" {
            return None;
        }
        let (mut mode, mut catalog, mut items) = (TransferMode::Copy, PathBuf::new(), Vec::<Item>::new());
        for l in lines {
            let parts: Vec<&str> = l.split('\t').collect();
            match parts.as_slice() {
                ["mode", m] => mode = if *m == "move" { TransferMode::Move } else { TransferMode::Copy },
                ["catalog", c] => catalog = unesc(c),
                ["P", f, t] => items.push(Item { from: unesc(f), to: unesc(t), done: false, preexisting: false }),
                [k @ ("D" | "E"), i, t] => {
                    // A torn last line simply doesn't parse and is ignored.
                    if let Some(item) = i.parse::<usize>().ok().and_then(|i| items.get_mut(i)) {
                        item.done = true;
                        item.preexisting = *k == "E";
                        item.to = unesc(t);
                    }
                }
                _ => {}
            }
        }
        let log = std::fs::OpenOptions::new().append(true).open(path).ok();
        Some(Journal { path: path.to_path_buf(), mode, catalog, items, log })
    }

    /// Journals in `dir` that were never finished.
    pub fn unfinished(dir: &Path) -> Vec<Journal> {
        let mut out: Vec<Journal> = std::fs::read_dir(dir)
            .map(|rd| rd.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e == "journal")).filter_map(|p| Journal::load(&p)).collect())
            .unwrap_or_default();
        out.sort_by(|a, b| a.path.cmp(&b.path));
        out
    }

    pub fn done_count(&self) -> usize {
        self.items.iter().filter(|i| i.done).count()
    }

    fn mark(&mut self, i: usize, to: &Path, existed: bool) {
        let it = &mut self.items[i];
        it.done = true;
        it.preexisting = existed;
        it.to = to.to_path_buf();
        if let Some(log) = &mut self.log {
            let _ = writeln!(log, "{}\t{i}\t{}", if existed { "E" } else { "D" }, esc(to));
            let _ = log.flush();
        }
    }

    /// Does the rest of the work, one file at a time, recording each as it's done.
    /// Returns (source, destination) for every file. Stops at the first problem; the
    /// journal stays, so it can be run again.
    pub fn run(&mut self, progress: &dyn Fn(usize)) -> Result<Vec<(PathBuf, PathBuf)>, String> {
        for i in 0..self.items.len() {
            if !self.items[i].done {
                let (from, to) = (self.items[i].from.clone(), self.items[i].to.clone());
                let (dest, existed) = transfer_file(&from, &to, self.mode)?;
                self.mark(i, &dest, existed);
            }
            progress(i + 1);
        }
        Ok(self.items.iter().map(|i| (i.from.clone(), i.to.clone())).collect())
    }

    /// The import is complete (and in the catalog): the journal isn't needed.
    pub fn finish(self) {
        drop(self.log);
        let _ = std::fs::remove_file(&self.path);
    }

    /// Undoes what was done: copies made are removed, moved files go back. A file is only
    /// ever removed when the other copy of it exists.
    pub fn rollback(self) -> RollbackReport {
        let mut r = RollbackReport::default();
        for it in &self.items {
            let _ = std::fs::remove_file(part_path(&it.to));
            if !it.done || it.preexisting {
                continue;
            }
            match self.mode {
                TransferMode::Copy => {
                    if it.from.exists() && it.to.exists() {
                        match std::fs::remove_file(&it.to) {
                            Ok(()) => r.removed += 1,
                            Err(e) => r.left.push(format!("{}: {e}", it.to.display())),
                        }
                    } else if it.to.exists() {
                        r.left.push(format!("{} (the original is gone, so the copy was kept)", it.to.display()));
                    }
                }
                TransferMode::Move => {
                    if !it.to.exists() {
                        continue;
                    }
                    if it.from.exists() {
                        if same_content(&it.from, &it.to) && std::fs::remove_file(&it.to).is_ok() {
                            r.removed += 1;
                        } else {
                            r.left.push(format!("{} (a different file is at the original place)", it.to.display()));
                        }
                    } else {
                        match transfer_file(&it.to, &it.from, TransferMode::Move) {
                            Ok(_) => r.restored += 1,
                            Err(e) => r.left.push(e),
                        }
                    }
                }
            }
        }
        drop(self.log);
        if r.left.is_empty() {
            let _ = std::fs::remove_file(&self.path);
        }
        r
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("tseva-xfer-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn make_sources(dir: &Path, n: usize) -> Vec<(PathBuf, PathBuf)> {
        std::fs::create_dir_all(dir.join("card")).unwrap();
        std::fs::create_dir_all(dir.join("dest")).unwrap();
        (0..n)
            .map(|i| {
                let f = dir.join("card").join(format!("IMG_{i}.cr3"));
                std::fs::write(&f, vec![i as u8; 3000 + i]).unwrap();
                (f, dir.join("dest").join(format!("IMG_{i}.cr3")))
            })
            .collect()
    }

    #[test]
    fn copy_is_checked_and_never_overwrites() {
        let dir = temp("copy");
        let plan = make_sources(&dir, 2);
        let (to, existed) = transfer_file(&plan[0].0, &plan[0].1, TransferMode::Copy).unwrap();
        assert!(!existed && to == plan[0].1 && same_content(&plan[0].0, &to));
        assert!(plan[0].0.exists());
        // Again: identical file is recognised.
        assert!(transfer_file(&plan[0].0, &plan[0].1, TransferMode::Copy).unwrap().1);
        // A different file with that name is kept; the new one gets another name.
        std::fs::write(&plan[1].1, b"someone else's file").unwrap();
        let (to, _) = transfer_file(&plan[1].0, &plan[1].1, TransferMode::Copy).unwrap();
        assert_ne!(to, plan[1].1);
        assert_eq!(std::fs::read(&plan[1].1).unwrap(), b"someone else's file");
        assert!(same_content(&plan[1].0, &to));
        assert!(!std::fs::read_dir(dir.join("dest")).unwrap().flatten().any(|e| e.file_name().to_string_lossy().ends_with(PART)));
    }

    #[test]
    fn move_keeps_the_source_until_verified() {
        let dir = temp("move");
        let plan = make_sources(&dir, 1);
        // A different file is at the destination, so the copy goes to a numbered name; make
        // writing that impossible (a folder is in the way): the source must stay.
        std::fs::write(&plan[0].1, b"different").unwrap();
        let numbered = free_name(&plan[0].1);
        std::fs::create_dir_all(part_path(&numbered)).unwrap();
        let r = transfer_file(&plan[0].0, &plan[0].1, TransferMode::Move);
        assert!(r.is_err());
        assert!(plan[0].0.exists(), "source must survive a failed copy");
        std::fs::remove_dir_all(part_path(&numbered)).unwrap();
        // Now it works, via the numbered name, and the source goes only afterwards.
        let (to, _) = transfer_file(&plan[0].0, &plan[0].1, TransferMode::Move).unwrap();
        assert!(!plan[0].0.exists() && to.exists());
        assert_eq!(std::fs::read(&to).unwrap().len(), 3000);
    }

    #[test]
    fn interrupted_import_resumes() {
        let dir = temp("resume");
        let plan = make_sources(&dir, 5);
        let jdir = dir.join("journals");
        let cat = dir.join("c.tsevacat");
        let mut j = Journal::create(&jdir, TransferMode::Copy, &cat, &plan).unwrap();
        // The program dies after two files (simulated: only do those, plus a stray part file).
        for i in 0..2 {
            let (d, e) = transfer_file(&plan[i].0, &plan[i].1, TransferMode::Copy).unwrap();
            j.mark(i, &d, e);
        }
        std::fs::write(part_path(&plan[2].1), b"half").unwrap();
        drop(j);
        let mut found = Journal::unfinished(&jdir);
        assert_eq!(found.len(), 1);
        let mut j = found.remove(0);
        assert_eq!((j.mode, j.catalog.clone(), j.items.len(), j.done_count()), (TransferMode::Copy, cat, 5, 2));
        let seen = std::cell::Cell::new(0);
        let all = j.run(&|n| seen.set(n)).unwrap();
        assert_eq!(seen.get(), 5);
        assert_eq!(all.len(), 5);
        for (from, to) in &all {
            assert!(same_content(from, to));
        }
        assert!(!part_path(&plan[2].1).exists() || same_content(&plan[2].0, &plan[2].1));
        j.finish();
        assert!(Journal::unfinished(&jdir).is_empty());
    }

    #[test]
    fn rollback_of_copy_and_move() {
        let dir = temp("rollback");
        let plan = make_sources(&dir, 3);
        let jdir = dir.join("journals");
        // Copy: the copies made go, the originals stay, a pre-existing identical file stays.
        std::fs::copy(&plan[2].0, &plan[2].1).unwrap();
        let mut j = Journal::create(&jdir, TransferMode::Copy, &dir.join("c"), &plan).unwrap();
        for i in 0..3 {
            let (d, e) = transfer_file(&plan[i].0, &plan[i].1, TransferMode::Copy).unwrap();
            j.mark(i, &d, e);
        }
        let r = Journal::load(&j.path).unwrap().rollback();
        assert_eq!(r.removed, 2);
        assert!(plan[0].0.exists() && !plan[0].1.exists() && !plan[1].1.exists() && plan[2].1.exists());
        let _ = std::fs::remove_file(&plan[2].1);
        let _ = std::fs::remove_file(&j.path);
        // Move: files go back where they came from.
        let mut j = Journal::create(&jdir, TransferMode::Move, &dir.join("c"), &plan).unwrap();
        for i in 0..2 {
            let (d, e) = transfer_file(&plan[i].0, &plan[i].1, TransferMode::Move).unwrap();
            j.mark(i, &d, e);
        }
        assert!(!plan[0].0.exists() && plan[0].1.exists());
        let r = Journal::load(&j.path).unwrap().rollback();
        assert_eq!(r.restored, 2);
        assert!(plan[0].0.exists() && plan[1].0.exists() && !plan[0].1.exists());
        assert!(Journal::unfinished(&jdir).is_empty());
    }

    #[test]
    fn paths_with_odd_characters_survive_the_journal() {
        let dir = temp("odd");
        let plan = vec![(dir.join("a\tb.cr3"), dir.join("x\\y é.cr3"))];
        let j = Journal::create(&dir, TransferMode::Move, Path::new("C:\\c.tsevacat"), &plan).unwrap();
        let back = Journal::load(&j.path).unwrap();
        assert_eq!(back.items[0].from, plan[0].0);
        assert_eq!(back.items[0].to, plan[0].1);
        assert_eq!(back.mode, TransferMode::Move);
    }
}
