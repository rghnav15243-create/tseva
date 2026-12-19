//! Where new photos come from at an event: the hot folder (and more watch folders), memory
//! cards that are plugged in, and guest uploads. Every source goes through one worker that
//! hashes the file with BLAKE3 and drops it when the same bytes were already imported in
//! this event. Hashing and copying never run on the UI thread.

use std::collections::HashSet;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub const SRC_HOT: u8 = 0;
pub const SRC_CARD: u8 = 1;
pub const SRC_GUEST: u8 = 2;

/// A photo that has arrived and is waiting for the duplicate check.
#[derive(Clone, Debug, PartialEq)]
pub struct Arrival {
    pub path: PathBuf,
    pub ms: u64,
    pub source: u8,
    /// Name typed by a guest who uploaded it.
    pub guest: String,
}

pub enum Msg {
    Arrived(Arrival),
    Duplicate,
    Cards(Vec<String>),
}

/// The hashes of everything imported in this event, kept in a file so a restart knows them.
pub struct Seen {
    set: HashSet<[u8; 32]>,
    file: Option<PathBuf>,
}

impl Seen {
    pub fn new(file: Option<PathBuf>) -> Self {
        let mut set = HashSet::new();
        if let Some(text) = file.as_ref().and_then(|f| std::fs::read_to_string(f).ok()) {
            for line in text.lines() {
                if let Some(h) = parse_hash(line.trim()) {
                    set.insert(h);
                }
            }
        }
        Self { set, file }
    }

    /// Remembers the hash; false if it was known already.
    pub fn insert(&mut self, h: [u8; 32]) -> bool {
        if !self.set.insert(h) {
            return false;
        }
        if let Some(f) = &self.file {
            if let Some(d) = f.parent() {
                let _ = std::fs::create_dir_all(d);
            }
            if let Ok(mut o) = std::fs::OpenOptions::new().create(true).append(true).open(f) {
                let _ = writeln!(o, "{}", blake3::Hash::from_bytes(h).to_hex());
            }
        }
        true
    }

    pub fn len(&self) -> usize {
        self.set.len()
    }
}

fn parse_hash(s: &str) -> Option<[u8; 32]> {
    blake3::Hash::from_hex(s).ok().map(|h| *h.as_bytes())
}

pub fn hash_file(p: &Path) -> std::io::Result<[u8; 32]> {
    let mut h = blake3::Hasher::new();
    h.update_reader(std::fs::File::open(p)?)?;
    Ok(*h.finalize().as_bytes())
}

/// A card import that is running.
pub struct Import {
    pub drive: String,
    pub done: Arc<AtomicUsize>,
    pub total: Arc<AtomicUsize>,
    pub dups: Arc<AtomicUsize>,
    pub finished: Arc<AtomicBool>,
}

pub struct Ingest {
    seen: Arc<Mutex<Seen>>,
    jobs: Sender<Arrival>,
    msg_tx: Sender<Msg>,
    rx: Receiver<Msg>,
    stop: Arc<AtomicBool>,
    /// Folder the copies from cards and uploads are written to.
    pub dir: PathBuf,
    /// Cards that are plugged in right now ("E:").
    pub cards: Vec<String>,
    pub import: Option<Import>,
    pub dups: u32,
}

impl Drop for Ingest {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

impl Ingest {
    pub fn start(dir: PathBuf, ctx: eframe::egui::Context) -> Self {
        let seen = Arc::new(Mutex::new(Seen::new(Some(dir.join("seen.txt")))));
        let (jobs, jrx) = channel::<Arrival>();
        let (msg_tx, rx) = channel::<Msg>();
        let stop = Arc::new(AtomicBool::new(false));
        {
            let (seen, tx, ctx) = (seen.clone(), msg_tx.clone(), ctx.clone());
            std::thread::spawn(move || {
                while let Ok(a) = jrx.recv() {
                    // A file that cannot be read yet is let through; the loader reports it.
                    let new = match hash_file(&a.path) {
                        Ok(h) => seen.lock().unwrap_or_else(|e| e.into_inner()).insert(h),
                        Err(_) => true,
                    };
                    let _ = tx.send(if new { Msg::Arrived(a) } else { Msg::Duplicate });
                    ctx.request_repaint();
                }
            });
        }
        {
            let (tx, stop, ctx) = (msg_tx.clone(), stop.clone(), ctx);
            std::thread::spawn(move || {
                let mut last: Vec<String> = Vec::new();
                while !stop.load(Ordering::Relaxed) {
                    let now = removable_cards();
                    if now != last {
                        last = now.clone();
                        let _ = tx.send(Msg::Cards(now));
                        ctx.request_repaint();
                    }
                    for _ in 0..20 {
                        if stop.load(Ordering::Relaxed) {
                            return;
                        }
                        std::thread::sleep(Duration::from_millis(100));
                    }
                }
            });
        }
        Self { seen, jobs, msg_tx, rx, stop, dir, cards: Vec::new(), import: None, dups: 0 }
    }

    pub fn submit(&self, a: Arrival) {
        let _ = self.jobs.send(a);
    }

    pub fn sender(&self) -> Sender<Arrival> {
        self.jobs.clone()
    }

    pub fn known(&self) -> usize {
        self.seen.lock().unwrap_or_else(|e| e.into_inner()).len()
    }

    /// New files that arrived since the last call (cards and duplicates are handled here).
    pub fn poll(&mut self) -> Vec<Arrival> {
        let mut out = Vec::new();
        while let Ok(m) = self.rx.try_recv() {
            match m {
                Msg::Arrived(a) => out.push(a),
                Msg::Duplicate => self.dups += 1,
                Msg::Cards(c) => self.cards = c,
            }
        }
        if self.import.as_ref().is_some_and(|i| i.finished.load(Ordering::Relaxed)) {
            if let Some(i) = self.import.take() {
                self.dups += i.dups.load(Ordering::Relaxed) as u32;
            }
        }
        out
    }

    /// Copies the new photos of the card's DCIM folder into the event, on a worker.
    pub fn import_card(&mut self, drive: &str, ctx: eframe::egui::Context) {
        if self.import.is_some() {
            return;
        }
        let imp = Import { drive: drive.to_string(), done: Default::default(), total: Default::default(), dups: Default::default(), finished: Default::default() };
        let (seen, tx, dir) = (self.seen.clone(), self.msg_tx.clone(), self.dir.join(format!("card {}", drive.trim_end_matches(':'))));
        let (done, total, dups, fin) = (imp.done.clone(), imp.total.clone(), imp.dups.clone(), imp.finished.clone());
        let root = PathBuf::from(format!("{drive}\\DCIM"));
        std::thread::spawn(move || {
            let mut files = Vec::new();
            walk(&root, &mut files, 0);
            files.sort();
            total.store(files.len(), Ordering::Relaxed);
            let _ = std::fs::create_dir_all(&dir);
            for f in files {
                let new = hash_file(&f).map(|h| seen.lock().unwrap_or_else(|e| e.into_inner()).insert(h)).unwrap_or(false);
                if new {
                    let name = f.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    let mut dest = dir.join(&name);
                    let mut n = 2;
                    while dest.exists() {
                        dest = dir.join(format!("{n} {name}"));
                        n += 1;
                    }
                    if std::fs::copy(&f, &dest).is_ok() {
                        let ms = std::fs::metadata(&f).and_then(|m| m.modified()).ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_millis() as u64);
                        let _ = tx.send(Msg::Arrived(Arrival { path: dest, ms, source: SRC_CARD, guest: String::new() }));
                    }
                } else {
                    dups.fetch_add(1, Ordering::Relaxed);
                }
                done.fetch_add(1, Ordering::Relaxed);
                ctx.request_repaint();
            }
            fin.store(true, Ordering::Relaxed);
            ctx.request_repaint();
        });
        self.import = Some(imp);
    }
}

fn walk(dir: &Path, out: &mut Vec<PathBuf>, depth: u32) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.filter_map(|e| e.ok()) {
        let p = e.path();
        match e.file_type() {
            Ok(t) if t.is_dir() && depth < 4 => walk(&p, out, depth + 1),
            Ok(t) if t.is_file() && super::is_photo(&p) => out.push(p),
            _ => {}
        }
    }
}

/// Removable drives with a DCIM folder ("E:").
#[cfg(windows)]
pub fn removable_cards() -> Vec<String> {
    extern "system" {
        fn GetDriveTypeW(root: *const u16) -> u32;
    }
    const DRIVE_REMOVABLE: u32 = 2;
    let mut v = Vec::new();
    for c in 'D'..='Z' {
        let root: Vec<u16> = format!("{c}:\\").encode_utf16().chain(std::iter::once(0)).collect();
        // SAFETY: `root` is a NUL-terminated UTF-16 string that lives through the call.
        let kind = unsafe { GetDriveTypeW(root.as_ptr()) };
        if kind == DRIVE_REMOVABLE && Path::new(&format!("{c}:\\DCIM")).is_dir() {
            v.push(format!("{c}:"));
        }
    }
    v
}

#[cfg(not(windows))]
pub fn removable_cards() -> Vec<String> {
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_same_bytes_are_skipped_even_under_another_name() {
        let dir = std::env::temp_dir().join(format!("tseva-ingest-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (a, b, c) = (dir.join("a.jpg"), dir.join("b.jpg"), dir.join("c.jpg"));
        std::fs::write(&a, b"same bytes").unwrap();
        std::fs::write(&b, b"same bytes").unwrap();
        std::fs::write(&c, b"other bytes").unwrap();
        let mut seen = Seen::new(Some(dir.join("seen.txt")));
        assert!(seen.insert(hash_file(&a).unwrap()));
        assert!(!seen.insert(hash_file(&b).unwrap()));
        assert!(seen.insert(hash_file(&c).unwrap()));
        // A restart knows them from the file.
        let again = Seen::new(Some(dir.join("seen.txt")));
        assert_eq!(again.len(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
