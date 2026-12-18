//! Library > Find Duplicates: exact copies (same file content: same size and BLAKE3
//! hash) and near-duplicates (the auto-stack fingerprints), grouped for review. Each photo
//! gets a choice: Keep, Reject (flag), Remove from Catalog, or Move to Recycle Bin. Nothing
//! happens until Apply, and the Recycle Bin is used only when chosen for a photo and
//! confirmed once more. Removing from the catalog never touches the file.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;

use eframe::egui::{self, vec2, Color32, RichText, Sense};
use lumen_catalog::{Flag, ImageRecord};
use lumen_cull::{Fingerprint, Similarity};

use super::find::paint_thumb;
use super::library::plural;
use super::LumenApp;
use crate::theme;
use crate::widgets;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Choice {
    Keep,
    Reject,
    Remove,
    Bin,
}

impl Choice {
    const ALL: [Choice; 4] = [Choice::Keep, Choice::Reject, Choice::Remove, Choice::Bin];
    fn label(self) -> &'static str {
        match self {
            Choice::Keep => "Keep",
            Choice::Reject => "Reject",
            Choice::Remove => "Remove from Catalog",
            Choice::Bin => "Move to Recycle Bin",
        }
    }
    fn short(self) -> &'static str {
        match self {
            Choice::Keep => "Keep",
            Choice::Reject => "Reject",
            Choice::Remove => "Remove",
            Choice::Bin => "Recycle Bin",
        }
    }
}

pub(super) struct DupGroup {
    /// Every photo has the same content.
    pub exact: bool,
    pub ids: Vec<i64>,
    pub choice: Vec<Choice>,
}

struct Found {
    hashes: Vec<(i64, i64, u64, String)>,
    fingerprints: Vec<(i64, i64, Fingerprint)>,
    groups: Vec<(bool, Vec<i64>)>,
}

struct DupJob {
    rx: Receiver<Found>,
    cancel: Arc<AtomicBool>,
    done: Arc<AtomicUsize>,
    total: Arc<AtomicUsize>,
    stage: Arc<std::sync::Mutex<&'static str>>,
}

impl Drop for DupJob {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

pub(super) struct DupDialog {
    /// Look in the whole catalog (else the photos shown).
    pub all: bool,
    /// Also near-duplicates, at this level.
    pub level: Option<Similarity>,
    job: Option<DupJob>,
    pub groups: Option<Vec<DupGroup>>,
    records: HashMap<i64, ImageRecord>,
    confirm_bin: bool,
}

impl DupDialog {
    pub fn busy(&self) -> bool {
        self.job.is_some()
    }
}

/// BLAKE3 of a file's content, as hex.
fn hash_file(path: &std::path::Path) -> Option<String> {
    let mut f = std::fs::File::open(path).ok()?;
    let mut h = blake3::Hasher::new();
    std::io::copy(&mut f, &mut h).ok()?;
    Some(h.finalize().to_hex().to_string())
}

/// The photo to keep by default: most stars, a pick, edited, biggest file, imported first.
fn keeper(rs: &[&ImageRecord], edited: &std::collections::HashSet<i64>) -> usize {
    (0..rs.len())
        .max_by_key(|&i| {
            let r = rs[i];
            (r.rating, r.flag == Flag::Pick, edited.contains(&r.id), r.file_size, std::cmp::Reverse(r.id))
        })
        .unwrap_or(0)
}

/// Groups photos: exact copies by (size, hash), near-duplicates by fingerprint (any time
/// apart). Returns (all exact, ids) for groups of two or more.
fn group(recs: &[ImageRecord], hashes: &HashMap<i64, (u64, String)>, fps: &HashMap<i64, Fingerprint>, level: Option<Similarity>, cancel: &AtomicBool) -> Vec<(bool, Vec<i64>)> {
    let n = recs.len();
    let mut parent: Vec<usize> = (0..n).collect();
    fn root(p: &mut [usize], mut i: usize) -> usize {
        while p[i] != i {
            p[i] = p[p[i]];
            i = p[i];
        }
        i
    }
    let mut by_hash: HashMap<(u64, &str), usize> = HashMap::new();
    for (i, r) in recs.iter().enumerate() {
        if let Some((size, h)) = hashes.get(&r.id) {
            if let Some(&j) = by_hash.get(&(*size, h.as_str())) {
                let (a, b) = (root(&mut parent, i), root(&mut parent, j));
                parent[a] = b;
            } else {
                by_hash.insert((*size, h.as_str()), i);
            }
        }
    }
    let mut comps: HashMap<usize, Vec<usize>> = HashMap::new();
    for i in 0..n {
        let r = root(&mut parent, i);
        comps.entry(r).or_default().push(i);
    }
    // Exact copies, each group on its own.
    let mut out: Vec<(bool, Vec<i64>)> = comps.values().filter(|c| c.len() > 1).map(|c| (true, c.iter().map(|&i| recs[i].id).collect())).collect();
    // Look-alikes: one photo per exact group (its first) is compared with the others.
    if let Some(level) = level {
        let reps: Vec<usize> = (0..n).filter(|&i| comps.get(&root(&mut parent, i)).is_some_and(|c| c[0] == i)).collect();
        let f: Vec<Option<&Fingerprint>> = reps.iter().map(|&i| fps.get(&recs[i].id)).collect();
        let m = reps.len();
        let mut near: Vec<usize> = (0..m).collect();
        for i in 0..m {
            if cancel.load(Ordering::Relaxed) {
                return Vec::new();
            }
            let Some(a) = f[i] else { continue };
            for j in i + 1..m {
                let Some(b) = f[j] else { continue };
                if lumen_cull::hash_distance(a.dhash, b.dhash) <= 18 && lumen_cull::similar(a, b, level) {
                    let (x, y) = (root(&mut near, i), root(&mut near, j));
                    if x != y {
                        near[x] = y;
                    }
                }
            }
        }
        let mut groups: HashMap<usize, Vec<i64>> = HashMap::new();
        for i in 0..m {
            let r = root(&mut near, i);
            groups.entry(r).or_default().push(recs[reps[i]].id);
        }
        out.extend(groups.into_values().filter(|g| g.len() > 1).map(|g| (false, g)));
    }
    out.sort_by_key(|(e, ids)| (!e, ids[0]));
    out
}

#[cfg(windows)]
/// Moves files to the Recycle Bin (they can be restored from there). Returns the ones moved.
fn recycle(paths: &[std::path::PathBuf]) -> Vec<std::path::PathBuf> {
    use std::os::windows::ffi::OsStrExt;
    #[repr(C)]
    struct ShFileOp {
        hwnd: isize,
        func: u32,
        from: *const u16,
        to: *const u16,
        flags: u16,
        aborted: i32,
        mappings: *mut core::ffi::c_void,
        title: *const u16,
    }
    #[link(name = "shell32")]
    unsafe extern "system" {
        fn SHFileOperationW(op: *mut ShFileOp) -> i32;
    }
    const FO_DELETE: u32 = 3;
    const FOF_SILENT: u16 = 0x4;
    const FOF_NOCONFIRMATION: u16 = 0x10;
    const FOF_ALLOWUNDO: u16 = 0x40;
    const FOF_NOERRORUI: u16 = 0x400;
    let mut moved = Vec::new();
    for p in paths {
        // One file at a time, so a failure only skips that file. Double-NUL terminated.
        let mut from: Vec<u16> = p.as_os_str().encode_wide().collect();
        from.extend([0, 0]);
        let mut op = ShFileOp {
            hwnd: 0,
            func: FO_DELETE,
            from: from.as_ptr(),
            to: std::ptr::null(),
            flags: FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_SILENT | FOF_NOERRORUI,
            aborted: 0,
            mappings: std::ptr::null_mut(),
            title: std::ptr::null(),
        };
        // SAFETY: a valid, double-NUL-terminated path list and a zeroed operation struct.
        let r = unsafe { SHFileOperationW(&mut op) };
        if r == 0 && op.aborted == 0 && !p.exists() {
            moved.push(p.clone());
        }
    }
    moved
}

#[cfg(not(windows))]
fn recycle(_: &[std::path::PathBuf]) -> Vec<std::path::PathBuf> {
    Vec::new()
}

impl LumenApp {
    pub(super) fn open_duplicates(&mut self) {
        if self.find.dup.is_none() {
            self.find.dup = Some(DupDialog { all: false, level: Some(Similarity::Strict), job: None, groups: None, records: HashMap::new(), confirm_bin: false });
        }
    }

    pub(super) fn start_duplicates(&mut self, ctx: &egui::Context) {
        let Some(d) = &mut self.find.dup else { return };
        let recs: Vec<ImageRecord> = if d.all { self.catalog.all_images().unwrap_or_default() } else { self.records.clone() };
        let recs: Vec<ImageRecord> = recs.into_iter().filter(|r| r.id > 0).collect();
        let stored = self.catalog.file_hashes().unwrap_or_default();
        let fps = if d.level.is_some() { self.catalog.fingerprints().unwrap_or_default() } else { HashMap::new() };
        d.records = recs.iter().map(|r| (r.id, r.clone())).collect();
        d.groups = None;
        let level = d.level;
        let cancel = Arc::new(AtomicBool::new(false));
        let done = Arc::new(AtomicUsize::new(0));
        let total = Arc::new(AtomicUsize::new(0));
        let stage = Arc::new(std::sync::Mutex::new("Comparing files"));
        let (tx, rx) = channel();
        let cache = lumen_preview::ThumbCache::new(self.data_dir.join("thumbs"));
        let (c2, d2, t2, s2, ctx2) = (cancel.clone(), done.clone(), total.clone(), stage.clone(), ctx.clone());
        std::thread::spawn(move || {
            // Exact copies: only files sharing a size can match, so only those are read.
            let mut by_size: HashMap<u64, usize> = HashMap::new();
            for r in &recs {
                *by_size.entry(r.file_size).or_default() += 1;
            }
            let mut hashes: HashMap<i64, (u64, String)> = HashMap::new();
            let mut todo = Vec::new();
            for r in recs.iter().filter(|r| by_size[&r.file_size] > 1) {
                match stored.get(&r.id) {
                    Some((m, s, h)) if *m == r.mtime && *s == r.file_size => {
                        hashes.insert(r.id, (r.file_size, h.clone()));
                    }
                    _ => todo.push(r),
                }
            }
            let fp_todo: Vec<&ImageRecord> = if level.is_some() { recs.iter().filter(|r| fps.get(&r.id).is_none_or(|(m, _)| *m != r.mtime)).collect() } else { Vec::new() };
            t2.store(todo.len() + fp_todo.len(), Ordering::Relaxed);
            let new_hashes: Vec<(i64, i64, u64, String)> = std::thread::scope(|s| {
                let chunks: Vec<&[&ImageRecord]> = todo.chunks(todo.len().div_ceil(4).max(1)).collect();
                let hs: Vec<_> = chunks
                    .into_iter()
                    .map(|ch| {
                        let (c2, d2, ctx2) = (&c2, &d2, &ctx2);
                        s.spawn(move || {
                            let mut v = Vec::new();
                            for r in ch {
                                if c2.load(Ordering::Relaxed) {
                                    break;
                                }
                                if let Some(h) = hash_file(&r.path) {
                                    v.push((r.id, r.mtime, r.file_size, h));
                                }
                                if d2.fetch_add(1, Ordering::Relaxed) % 8 == 0 {
                                    ctx2.request_repaint();
                                }
                            }
                            v
                        })
                    })
                    .collect();
                hs.into_iter().flat_map(|h| h.join().unwrap_or_default()).collect()
            });
            for (id, _, size, h) in &new_hashes {
                hashes.insert(*id, (*size, h.clone()));
            }
            *s2.lock().unwrap() = "Comparing how photos look";
            let new_fps: Vec<(i64, i64, Fingerprint)> = std::thread::scope(|s| {
                let chunks: Vec<&[&ImageRecord]> = fp_todo.chunks(fp_todo.len().div_ceil(4).max(1)).collect();
                let hs: Vec<_> = chunks
                    .into_iter()
                    .map(|ch| {
                        let (c2, d2, ctx2, cache) = (&c2, &d2, &ctx2, &cache);
                        s.spawn(move || {
                            let mut v = Vec::new();
                            for r in ch {
                                if c2.load(Ordering::Relaxed) {
                                    break;
                                }
                                if let Ok((img, _)) = cache.get(&super::source(r)) {
                                    v.push((r.id, r.mtime, lumen_cull::fingerprint(&image::DynamicImage::ImageRgba8(img))));
                                }
                                if d2.fetch_add(1, Ordering::Relaxed) % 8 == 0 {
                                    ctx2.request_repaint();
                                }
                            }
                            v
                        })
                    })
                    .collect();
                hs.into_iter().flat_map(|h| h.join().unwrap_or_default()).collect()
            });
            if c2.load(Ordering::Relaxed) {
                return;
            }
            let mtimes: HashMap<i64, i64> = recs.iter().map(|r| (r.id, r.mtime)).collect();
            let mut fmap: HashMap<i64, Fingerprint> = fps.into_iter().filter(|(id, (m, _))| mtimes.get(id) == Some(m)).map(|(id, (_, f))| (id, f)).collect();
            for (id, _, f) in &new_fps {
                fmap.insert(*id, *f);
            }
            *s2.lock().unwrap() = "Grouping";
            let mut sorted = recs.clone();
            sorted.sort_by_key(|r| (r.capture_time, r.id));
            let groups = group(&sorted, &hashes, &fmap, level, &c2);
            let _ = tx.send(Found { hashes: new_hashes, fingerprints: new_fps, groups });
            ctx2.request_repaint();
        });
        d.job = Some(DupJob { rx, cancel, done, total, stage });
    }

    pub(super) fn poll_duplicates(&mut self, _ctx: &egui::Context) {
        let Some(d) = &mut self.find.dup else { return };
        let Some(job) = &d.job else { return };
        let Ok(found) = job.rx.try_recv() else { return };
        d.job = None;
        let _ = self.catalog.save_file_hashes(&found.hashes);
        let _ = self.catalog.save_fingerprints(&found.fingerprints);
        if let Some(map) = &mut self.lib.fingerprints {
            for (id, m, f) in &found.fingerprints {
                map.insert(*id, (*m, *f));
            }
        }
        self.lib.refresh_edited(&self.catalog);
        let edited = &self.lib.edited;
        let groups: Vec<DupGroup> = found
            .groups
            .into_iter()
            .map(|(exact, ids)| {
                let rs: Vec<&ImageRecord> = ids.iter().filter_map(|i| d.records.get(i)).collect();
                let k = keeper(&rs, edited);
                // Default for the others: exact copies leave the catalog, look-alikes get
                // the Reject flag. The files stay either way.
                let other = if exact { Choice::Remove } else { Choice::Reject };
                let choice = (0..ids.len()).map(|i| if i == k { Choice::Keep } else { other }).collect();
                DupGroup { exact, ids, choice }
            })
            .collect();
        let n: usize = groups.iter().map(|g| g.ids.len()).sum();
        self.status = format!("Find Duplicates: {} group{} ({n} photos)", groups.len(), plural(groups.len()));
        d.groups = Some(groups);
    }

    /// The Find Duplicates dialog: options, progress, then the groups to review.
    pub(super) fn duplicates_dialog_ui(&mut self, ctx: &egui::Context) {
        let Some(d) = &mut self.find.dup else { return };
        let mut start = false;
        let mut close = false;
        let mut apply = false;
        let shown = self.records.len();
        let data_dir = self.data_dir.clone();
        let thumbs = &mut self.find.thumbs;
        egui::Modal::new(egui::Id::unique("duplicates")).show(ctx, |ui| {
            ui.set_width(860.0);
            ui.label(RichText::new("Find Duplicates").size(16.0).strong());
            widgets::dim_text(ui, "Exact copies have the same file content. Near-duplicates look alike (same scene, any time apart).");
            ui.add_space(6.0);
            ui.add_enabled_ui(d.job.is_none(), |ui| {
                ui.horizontal(|ui| {
                    ui.radio_value(&mut d.all, false, format!("Photos shown ({shown})"));
                    ui.radio_value(&mut d.all, true, "All photos in the catalog");
                    widgets::vline(ui);
                    let mut near = d.level.is_some();
                    ui.checkbox(&mut near, "Also near-duplicates");
                    if !near {
                        d.level = None;
                    } else {
                        let mut l = d.level.unwrap_or(Similarity::Strict);
                        for s in Similarity::ALL {
                            ui.selectable_value(&mut l, s, s.label()).on_hover_text(super::organize::similarity_tip(s));
                        }
                        d.level = Some(l);
                    }
                    if ui.add(egui::Button::new(if d.groups.is_some() { "Search Again" } else { "Find" })).clicked() {
                        start = true;
                    }
                });
            });
            ui.add_space(6.0);
            if let Some(job) = &d.job {
                ui.horizontal(|ui| {
                    ui.spinner();
                    let stage = *job.stage.lock().unwrap();
                    widgets::dim_text(ui, format!("{stage}… {} / {}", job.done.load(Ordering::Relaxed), job.total.load(Ordering::Relaxed)));
                });
            }
            if let Some(groups) = &mut d.groups {
                if groups.is_empty() {
                    ui.add_space(20.0);
                    ui.label("No duplicates found.");
                    ui.add_space(20.0);
                } else {
                    let mut count = [0usize; 4];
                    for g in groups.iter() {
                        for c in &g.choice {
                            count[Choice::ALL.iter().position(|x| x == c).unwrap()] += 1;
                        }
                    }
                    ui.horizontal(|ui| {
                        widgets::dim_text(ui, format!("{} group{}. Set all others to:", groups.len(), plural(groups.len())));
                        for c in [Choice::Reject, Choice::Remove] {
                            if ui.small_button(c.label()).clicked() {
                                for g in groups.iter_mut() {
                                    for x in g.choice.iter_mut().filter(|x| **x != Choice::Keep) {
                                        *x = c;
                                    }
                                }
                            }
                        }
                    });
                    egui::ScrollArea::vertical().max_height(520.0).auto_shrink([false, true]).show(ui, |ui| {
                        for (gi, g) in groups.iter_mut().enumerate() {
                            ui.add_space(6.0);
                            ui.horizontal(|ui| {
                                ui.label(RichText::new(if g.exact { "Exact copies" } else { "Look alike" }).strong().color(theme::text()));
                                widgets::dim_text(ui, format!("{} photos", g.ids.len()));
                                if !g.choice.contains(&Choice::Keep) {
                                    ui.label(RichText::new("No photo of this group is kept").size(12.0).color(Color32::from_rgb(230, 120, 90)));
                                }
                            });
                            ui.horizontal_wrapped(|ui| {
                                for (k, id) in g.ids.iter().enumerate() {
                                    let Some(r) = d.records.get(id) else { continue };
                                    ui.allocate_ui(vec2(150.0, 210.0), |ui| {
                                        ui.vertical(|ui| {
                                            let (rect, _) = ui.allocate_exact_size(vec2(146.0, 110.0), Sense::hover());
                                            let src = super::source(r);
                                            let tex = thumbs.get(ui.ctx(), &data_dir, *id, || Some(src));
                                            paint_thumb(ui.painter(), rect, tex);
                                            if g.choice[k] != Choice::Keep {
                                                ui.painter().rect_filled(rect, 4.0, Color32::from_black_alpha(110));
                                            }
                                            ui.label(RichText::new(&r.file_name).size(12.0).color(theme::text()));
                                            let folder = r.path.parent().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                                            widgets::dim_text(ui, format!("{folder} · {:.1} MB{}", r.file_size as f64 / 1e6, if r.rating > 0 { format!(" · {}", super::stars(r.rating)) } else { String::new() }))
                                                ;
                                            egui::ComboBox::from_id_salt(("dup", gi, k)).width(140.0).selected_text(g.choice[k].short()).show_ui(ui, |ui| {
                                                for c in Choice::ALL {
                                                    ui.selectable_value(&mut g.choice[k], c, c.label());
                                                }
                                            });
                                        });
                                    })
                                    .response
                                    .on_hover_text(r.path.to_string_lossy());
                                }
                            });
                            ui.separator();
                        }
                    });
                    ui.add_space(4.0);
                    widgets::dim_text(
                        ui,
                        format!("Keep {} · Reject {} · Remove from catalog {} · Recycle Bin {}. Removing keeps the files on disk.", count[0], count[1], count[2], count[3]),
                    );
                }
            }
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let any = d.groups.as_ref().is_some_and(|g| g.iter().any(|g| g.choice.iter().any(|c| *c != Choice::Keep)));
                    if ui.add_enabled(any && d.job.is_none(), egui::Button::new(RichText::new("Apply").color(Color32::WHITE)).fill(theme::ACCENT).min_size(vec2(84.0, 28.0))).clicked() {
                        apply = true;
                    }
                    if ui.add(egui::Button::new(if d.groups.is_some() { "Close" } else { "Cancel" }).min_size(vec2(80.0, 28.0))).clicked()
                        || (ui.input(|i| i.key_pressed(egui::Key::Escape)) && !d.confirm_bin)
                    {
                        close = true;
                    }
                });
            });
        });
        if start {
            self.start_duplicates(ctx);
            return;
        }
        if close {
            self.find.dup = None;
            return;
        }
        let d = self.find.dup.as_mut().unwrap();
        let bin: Vec<i64> = d.groups.iter().flatten().flat_map(|g| g.ids.iter().zip(&g.choice).filter(|(_, c)| **c == Choice::Bin).map(|(id, _)| *id)).collect();
        if apply {
            if bin.is_empty() {
                self.apply_duplicates(false);
            } else {
                d.confirm_bin = true;
            }
        }
        let d = self.find.dup.as_mut().unwrap();
        if d.confirm_bin {
            let mut answer = None;
            egui::Modal::new(egui::Id::unique("dup_bin")).show(ctx, |ui| {
                ui.set_width(400.0);
                ui.label(RichText::new(format!("Move {} file{} to the Recycle Bin?", bin.len(), plural(bin.len()))).size(16.0).strong());
                ui.add_space(6.0);
                ui.label("The files are deleted from your disk (they can be restored from the Recycle Bin) and removed from the catalog, with their XMP sidecars.");
                for id in bin.iter().take(6) {
                    if let Some(r) = d.records.get(id) {
                        widgets::dim_text(ui, r.path.to_string_lossy());
                    }
                }
                if bin.len() > 6 {
                    widgets::dim_text(ui, format!("…and {} more", bin.len() - 6));
                }
                ui.add_space(12.0);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.add(egui::Button::new(RichText::new("Move to Recycle Bin").color(Color32::WHITE)).fill(Color32::from_rgb(200, 60, 55)).min_size(vec2(150.0, 28.0))).clicked() {
                        answer = Some(true);
                    }
                    if ui.add(egui::Button::new("Cancel").min_size(vec2(80.0, 28.0))).clicked() || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                        answer = Some(false);
                    }
                });
            });
            match answer {
                Some(true) => {
                    d.confirm_bin = false;
                    self.apply_duplicates(true);
                }
                Some(false) => d.confirm_bin = false,
                None => {}
            }
        }
    }

    /// Carries out the choices (the Recycle Bin ones only if `bin_ok`).
    fn apply_duplicates(&mut self, bin_ok: bool) {
        let Some(d) = self.find.dup.take() else { return };
        self.commit_develop();
        let (mut rejected, mut removed, mut binned, mut failed) = (0, Vec::new(), 0, 0);
        let mut to_bin = Vec::new();
        for g in d.groups.iter().flatten() {
            for (id, c) in g.ids.iter().zip(&g.choice) {
                let Some(r) = d.records.get(id) else { continue };
                match c {
                    Choice::Keep => {}
                    Choice::Reject => {
                        if self.catalog.set_flag(*id, Flag::Rejected).is_ok() {
                            rejected += 1;
                        }
                    }
                    Choice::Remove => removed.push(r.path.clone()),
                    Choice::Bin if bin_ok => to_bin.push(r.path.clone()),
                    Choice::Bin => {}
                }
            }
        }
        if !to_bin.is_empty() {
            let mut with_xmp = to_bin.clone();
            let moved = recycle(&to_bin);
            failed = to_bin.len() - moved.len();
            binned = moved.len();
            // Sidecars of the moved files go too.
            with_xmp.retain(|p| moved.contains(p));
            let xmps: Vec<_> = with_xmp.iter().map(|p| p.with_extension("xmp")).filter(|x| x.is_file()).collect();
            recycle(&xmps);
            removed.extend(moved);
        }
        let n_removed = removed.len() - binned;
        if let Err(e) = self.catalog.exclude_files(&removed) {
            self.status = format!("Couldn't remove from the catalog: {e}");
        }
        if self.dev.as_ref().is_some_and(|dv| d.records.get(&dv.id).is_some_and(|r| removed.contains(&r.path))) {
            self.dev = None;
            self.view = super::View::Grid;
        }
        let pos = self.selected_pos().unwrap_or(0);
        self.reload_records_keep(pos);
        self.groups_dirty = true;
        self.lib.reload_folders(&self.catalog);
        let mut parts = Vec::new();
        if rejected > 0 {
            parts.push(format!("rejected {rejected}"));
        }
        if n_removed > 0 {
            parts.push(format!("removed {n_removed} from the catalog"));
        }
        if binned > 0 {
            parts.push(format!("moved {binned} to the Recycle Bin"));
        }
        if failed > 0 {
            parts.push(format!("{failed} couldn't be moved to the Recycle Bin"));
        }
        self.status = format!("Duplicates: {}", if parts.is_empty() { "nothing changed".into() } else { parts.join(", ") });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(id: i64, size: u64) -> ImageRecord {
        ImageRecord {
            id,
            path: format!("p{id}.jpg").into(),
            file_name: format!("p{id}.jpg"),
            file_size: size,
            mtime: 1,
            capture_time: id,
            camera: String::new(),
            lens: String::new(),
            iso: 0.0,
            shutter: 0.0,
            aperture: 0.0,
            focal_len: 0.0,
            width: 0,
            height: 0,
            flip: 0,
            rating: 0,
            flag: Flag::None,
            color_label: lumen_catalog::ColorLabel::None,
            duration: 0.0,
            crop: 1.0,
        }
    }

    #[test]
    fn groups_exact_and_near() {
        let recs = vec![rec(1, 10), rec(2, 10), rec(3, 10), rec(4, 20), rec(5, 30)];
        let hashes: HashMap<i64, (u64, String)> = [(1, (10, "a".into())), (2, (10, "a".into())), (3, (10, "b".into()))].into_iter().collect();
        let fp = |v: u8| Fingerprint { dhash: 0, look: [v; lumen_cull::LOOK_LEN], hist: [5; lumen_cull::HIST_LEN] };
        let far = Fingerprint { dhash: u64::MAX, look: [250; lumen_cull::LOOK_LEN], hist: [0; lumen_cull::HIST_LEN] };
        let fps: HashMap<i64, Fingerprint> = [(4, fp(100)), (5, fp(101)), (3, far)].into_iter().collect();
        let stop = AtomicBool::new(false);
        let g = group(&recs, &hashes, &fps, None, &stop);
        assert_eq!(g, vec![(true, vec![1, 2])]);
        let g = group(&recs, &hashes, &fps, Some(Similarity::Strict), &stop);
        assert_eq!(g, vec![(true, vec![1, 2]), (false, vec![4, 5])]);
    }

    #[test]
    fn keeps_the_best() {
        let (mut a, b, mut c) = (rec(1, 10), rec(2, 50), rec(3, 10));
        c.rating = 3;
        a.flag = Flag::Pick;
        let none = Default::default();
        assert_eq!(keeper(&[&a, &b, &c], &none), 2);
        assert_eq!(keeper(&[&a, &b], &none), 0);
        let h = hash_file(std::path::Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml"))).unwrap();
        assert_eq!(h.len(), 64);
    }
}
