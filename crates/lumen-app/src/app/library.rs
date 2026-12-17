//! Library organisation: the Library Filter bar (\) and filter presets, collections
//! (plain, smart, Quick Collection or the target collection with B), keywords (Ctrl+K),
//! title, caption and IPTC fields, stacks (Ctrl+G, S) and XMP sidecars (Ctrl+S).
//! Keyword sets, capture-time edits and auto-stack by similarity are in organize.rs, the
//! Folders panel in folders.rs.
//!
//! Everything the filters look at is read from the catalog once and kept in memory
//! (`LibData`), so filtering even 50,000 photos is a plain loop with no queries.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::PathBuf;

use eframe::egui::{self, vec2, Color32, RichText};
use lumen_catalog::{Catalog, Collection, CollectionKind, ColorLabel, Flag, FolderInfo, Meta, MetaField, Stack};
use lumen_cull::{Fingerprint, Similarity};

use super::history::LibChange;
use super::organize;
use super::{label_color, stars, FlagFilter, LumenApp, View};
use crate::theme;
use crate::widgets;

const PRESET_PREFIX: &str = "filter_preset:";
const TARGET_KEY: &str = "target_collection";

// ---------------------------------------------------------------- the filter

/// Everything the Library Filter bar (and the Filter menu) can filter on.
#[derive(Clone, PartialEq, Debug)]
pub(super) struct LibraryFilter {
    /// Words to find in the file name, keywords, title, caption, camera or lens (all must match).
    pub text: String,
    pub flag: FlagFilter,
    pub min_rating: u8,
    /// Colour labels shown, one bit per label (bit 0 = no label). 0 = any.
    pub labels: u8,
    /// 0 any, 1 edited only, 2 unedited only.
    pub edited: u8,
    /// Empty = any.
    pub camera: String,
    pub lens: String,
    pub keyword: String,
    /// ISO and focal length ranges; 0 = no limit.
    pub iso: (f32, f32),
    pub focal: (f32, f32),
}

impl Default for LibraryFilter {
    fn default() -> Self {
        Self {
            text: String::new(),
            flag: FlagFilter::All,
            min_rating: 0,
            labels: 0,
            edited: 0,
            camera: String::new(),
            lens: String::new(),
            keyword: String::new(),
            iso: (0.0, 0.0),
            focal: (0.0, 0.0),
        }
    }
}

fn flag_code(f: FlagFilter) -> u8 {
    match f {
        FlagFilter::All => 0,
        FlagFilter::HideRejected => 1,
        FlagFilter::Picks => 2,
        FlagFilter::Unflagged => 3,
        FlagFilter::Rejected => 4,
    }
}

fn flag_from(c: u8) -> FlagFilter {
    match c {
        1 => FlagFilter::HideRejected,
        2 => FlagFilter::Picks,
        3 => FlagFilter::Unflagged,
        4 => FlagFilter::Rejected,
        _ => FlagFilter::All,
    }
}

/// Values in the saved text form can't hold `;`, `=` or `%`.
fn enc(s: &str) -> String {
    s.replace('%', "%25").replace(';', "%3B").replace('=', "%3D")
}

fn dec(s: &str) -> String {
    s.replace("%3B", ";").replace("%3D", "=").replace("%25", "%")
}

impl LibraryFilter {
    pub fn is_active(&self) -> bool {
        *self != Self::default()
    }

    /// `text=…;flag=2;…` (only what differs from the default), for presets and smart collections.
    pub fn to_text(&self) -> String {
        let mut p: Vec<String> = Vec::new();
        let mut put = |k: &str, v: String| p.push(format!("{k}={v}"));
        if !self.text.is_empty() {
            put("text", enc(&self.text));
        }
        if self.flag != FlagFilter::All {
            put("flag", flag_code(self.flag).to_string());
        }
        if self.min_rating > 0 {
            put("rating", self.min_rating.to_string());
        }
        if self.labels != 0 {
            put("labels", self.labels.to_string());
        }
        if self.edited != 0 {
            put("edited", self.edited.to_string());
        }
        for (k, v) in [("camera", &self.camera), ("lens", &self.lens), ("keyword", &self.keyword)] {
            if !v.is_empty() {
                put(k, enc(v));
            }
        }
        for (k, (a, b)) in [("iso", self.iso), ("focal", self.focal)] {
            if a > 0.0 || b > 0.0 {
                put(k, format!("{a},{b}"));
            }
        }
        p.join(";")
    }

    pub fn from_text(s: &str) -> Self {
        let mut f = Self::default();
        let range = |v: &str| {
            let (a, b) = v.split_once(',').unwrap_or((v, "0"));
            (a.trim().parse().unwrap_or(0.0f32).max(0.0), b.trim().parse().unwrap_or(0.0f32).max(0.0))
        };
        for kv in s.split(';') {
            let Some((k, v)) = kv.split_once('=') else { continue };
            match k.trim() {
                "text" => f.text = dec(v),
                "flag" => f.flag = flag_from(v.parse().unwrap_or(0)),
                "rating" => f.min_rating = v.parse::<u8>().unwrap_or(0).min(5),
                "labels" => f.labels = v.parse().unwrap_or(0),
                "edited" => f.edited = v.parse::<u8>().unwrap_or(0).min(2),
                "camera" => f.camera = dec(v),
                "lens" => f.lens = dec(v),
                "keyword" => f.keyword = dec(v),
                "iso" => f.iso = range(v),
                "focal" => f.focal = range(v),
                _ => {}
            }
        }
        f
    }

    /// A short description, e.g. "Picks, 3+ stars, Canon EOS R5".
    pub fn summary(&self) -> String {
        let mut p: Vec<String> = Vec::new();
        if !self.text.is_empty() {
            p.push(format!("\"{}\"", self.text));
        }
        if self.flag != FlagFilter::All {
            p.push(self.flag.label().to_string());
        }
        if self.min_rating > 0 {
            p.push(format!("{}+ stars", self.min_rating));
        }
        if self.labels != 0 {
            p.push("labels".into());
        }
        match self.edited {
            1 => p.push("edited".into()),
            2 => p.push("unedited".into()),
            _ => {}
        }
        for v in [&self.camera, &self.lens, &self.keyword] {
            if !v.is_empty() {
                p.push(v.clone());
            }
        }
        if self.iso != (0.0, 0.0) {
            p.push("ISO range".into());
        }
        if self.focal != (0.0, 0.0) {
            p.push("focal range".into());
        }
        if p.is_empty() {
            "All photos".into()
        } else {
            p.join(", ")
        }
    }
}

/// A filter made ready to test many photos quickly (lower-cased words etc.).
pub(super) struct Matcher<'a> {
    f: &'a LibraryFilter,
    words: Vec<String>,
}

impl<'a> Matcher<'a> {
    pub fn new(f: &'a LibraryFilter) -> Self {
        Self { f, words: f.text.to_lowercase().split_whitespace().map(String::from).collect() }
    }

    pub fn needs_search(&self) -> bool {
        !self.words.is_empty()
    }

    pub fn needs_edited(&self) -> bool {
        self.f.edited != 0
    }

    /// Whether record `i` of `app.records` passes.
    pub fn test(&self, app: &LumenApp, i: usize) -> bool {
        let r = &app.records[i];
        let f = self.f;
        let flag_ok = match f.flag {
            FlagFilter::All => true,
            FlagFilter::HideRejected => r.flag != Flag::Rejected,
            FlagFilter::Picks => r.flag == Flag::Pick,
            FlagFilter::Unflagged => r.flag == Flag::None,
            FlagFilter::Rejected => r.flag == Flag::Rejected,
        };
        if !flag_ok || r.rating < f.min_rating {
            return false;
        }
        if f.labels != 0 && f.labels & (1 << (r.color_label as u8)) == 0 {
            return false;
        }
        if f.edited != 0 && app.lib.edited.contains(&r.id) != (f.edited == 1) {
            return false;
        }
        if (!f.camera.is_empty() && r.camera != f.camera) || (!f.lens.is_empty() && r.lens != f.lens) {
            return false;
        }
        let in_range = |v: f32, (lo, hi): (f32, f32)| (lo <= 0.0 || v >= lo - 0.01) && (hi <= 0.0 || v <= hi + 0.01);
        if !in_range(r.iso, f.iso) || !in_range(r.focal_len, f.focal) {
            return false;
        }
        if !f.keyword.is_empty() && !app.lib.keywords.get(&r.id).is_some_and(|k| k.iter().any(|k| k.eq_ignore_ascii_case(&f.keyword))) {
            return false;
        }
        if !self.words.is_empty() {
            let Some(hay) = app.lib.search.get(i) else { return false };
            if !self.words.iter().all(|w| hay.contains(w.as_str())) {
                return false;
            }
        }
        true
    }
}

// ---------------------------------------------------------------- cached library data

/// The catalog's library data, read once and kept up to date as it changes, plus the
/// Library's own panels, dialogs and background jobs.
#[derive(Default)]
pub(super) struct LibData {
    pub keywords: HashMap<i64, Vec<String>>,
    /// Title, caption and IPTC fields of the photos that have any.
    pub meta: HashMap<i64, Meta>,
    pub stacks: HashMap<i64, Stack>,
    pub stack_of: HashMap<i64, i64>,
    pub collections: Vec<Collection>,
    pub quick: HashSet<i64>,
    /// The target collection (B adds to it instead of the Quick Collection) and its photos.
    pub target: Option<i64>,
    pub target_members: HashSet<i64>,
    /// Keyword sets (Alt+1..9 apply a keyword of the active one).
    pub kw_sets: Vec<organize::KeywordSet>,
    pub kw_set_active: usize,
    /// The catalog's folders, and those no longer found on disk (checked when read).
    pub folders: Vec<FolderInfo>,
    pub missing: HashSet<PathBuf>,
    /// The Folders panel (F7) and the folders folded shut in it.
    pub show_folders: bool,
    pub folded: HashSet<PathBuf>,
    /// Visual fingerprints with the file time they were made from (read on first use).
    pub fingerprints: Option<HashMap<i64, (i64, Fingerprint)>>,
    pub fp_job: Option<organize::FingerprintJob>,
    /// Auto-Stack by Capture Time also requires photos to look alike (None: time only).
    pub stack_similarity: Option<Similarity>,
    pub capture_dialog: Option<organize::CaptureDialog>,
    pub kw_set_dialog: Option<organize::KeywordSetDialog>,
    pub kw_counts: Vec<(String, usize)>,
    pub presets: Vec<(String, String)>,
    /// Edited photos, and the catalog's edit generation they were read at.
    pub edited: HashSet<i64>,
    edited_gen: Option<u64>,
    /// Per record (same order as `records`): lower-cased text the search looks in.
    pub search: Vec<String>,
    pub search_dirty: bool,
    /// Distinct cameras and lenses of the photos shown, for the filter bar's menus.
    pub cameras: Vec<String>,
    pub lenses: Vec<String>,
}

impl LibData {
    pub fn load(c: &Catalog) -> Self {
        let mut d = Self::default();
        d.reload(c);
        d.show_folders = c.setting("show_folders").ok().flatten().as_deref() == Some("1");
        d.stack_similarity = c.setting("autostack_similarity").ok().flatten().and_then(|s| Similarity::from_code(&s));
        d
    }

    /// Reads the catalog's library data again (panels, dialogs and jobs stay as they are).
    pub fn reload(&mut self, c: &Catalog) {
        self.search_dirty = true;
        self.keywords = c.image_keywords().unwrap_or_default();
        self.meta = c.metadata().unwrap_or_default();
        self.set_stacks(c.stacks().unwrap_or_default());
        self.target = c.setting(TARGET_KEY).ok().flatten().and_then(|v| v.parse().ok());
        self.reload_collections(c);
        self.kw_counts = c.keyword_counts().unwrap_or_default();
        self.presets = c.settings_with_prefix(PRESET_PREFIX).unwrap_or_default();
        (self.kw_sets, self.kw_set_active) = organize::load_keyword_sets(c);
        self.reload_folders(c);
        self.edited_gen = None;
        self.fingerprints = None;
    }

    /// Reads the folder list again and checks which folders are missing on disk.
    pub fn reload_folders(&mut self, c: &Catalog) {
        self.folders = c.folder_infos().unwrap_or_default();
        self.missing = self.folders.iter().filter(|f| !f.path.is_dir()).map(|f| f.path.clone()).collect();
    }

    fn set_stacks(&mut self, list: Vec<Stack>) {
        self.stack_of = list.iter().flat_map(|s| s.members.iter().map(move |m| (*m, s.id))).collect();
        self.stacks = list.into_iter().map(|s| (s.id, s)).collect();
    }

    pub fn reload_stacks(&mut self, c: &Catalog) {
        self.set_stacks(c.stacks().unwrap_or_default());
    }

    pub fn reload_collections(&mut self, c: &Catalog) {
        self.collections = c.collections().unwrap_or_default();
        self.quick = self
            .collections
            .iter()
            .find(|c| c.kind == CollectionKind::Quick)
            .and_then(|q| c.collection_members(q.id).ok())
            .unwrap_or_default()
            .into_iter()
            .collect();
        // Only a plain collection can be the target.
        if self.target.is_some_and(|t| !self.collections.iter().any(|x| x.id == t && x.kind == CollectionKind::Normal)) {
            self.target = None;
        }
        self.target_members = self.target.and_then(|t| c.collection_members(t).ok()).unwrap_or_default().into_iter().collect();
    }

    /// The target collection's name, if one is set.
    pub fn target_name(&self) -> Option<&str> {
        self.target.and_then(|t| self.collection(t)).map(|c| c.name.as_str())
    }

    /// The photos B adds to: the target collection's, else the Quick Collection's.
    pub fn b_members(&self) -> &HashSet<i64> {
        if self.target.is_some() { &self.target_members } else { &self.quick }
    }

    /// A photo's text field ("" if it has none).
    pub fn meta_of(&self, id: i64, f: MetaField) -> &str {
        self.meta.get(&id).map_or("", |m| m.get(f))
    }

    pub fn reload_keywords(&mut self, c: &Catalog) {
        self.keywords = c.image_keywords().unwrap_or_default();
        self.kw_counts = c.keyword_counts().unwrap_or_default();
        self.search_dirty = true;
    }

    pub fn collection(&self, id: i64) -> Option<&Collection> {
        self.collections.iter().find(|c| c.id == id)
    }

    /// Reads the edited set again if any edit was stored since.
    pub fn refresh_edited(&mut self, c: &Catalog) {
        let gen = c.edit_generation();
        if self.edited_gen != Some(gen) {
            self.edited = c.edited_ids().unwrap_or_default();
            self.edited_gen = Some(gen);
        }
    }
}

/// "2026-12-15 14:03:22" from unix seconds (no date crate needed).
pub(super) fn fmt_time(secs: i64) -> String {
    if secs <= 0 {
        return "Unknown".into();
    }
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
    format!("{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02}", t / 3600, t / 60 % 60, t % 60)
}

/// Comma-separated keywords, trimmed, without empty or repeated ones.
pub(super) fn split_keywords(s: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    s.split([',', ';'])
        .map(|k| k.trim().to_string())
        .filter(|k| !k.is_empty() && seen.insert(k.to_lowercase()))
        .collect()
}

/// Groups photos (sorted by capture time) whose shots are at most `secs` apart.
/// Returns index groups of two or more.
pub(super) fn time_groups(times: &[(usize, i64)], secs: i64) -> Vec<Vec<usize>> {
    let mut out: Vec<Vec<usize>> = Vec::new();
    let mut cur: Vec<usize> = Vec::new();
    let mut last = i64::MIN;
    for &(i, t) in times {
        if !cur.is_empty() && (t <= 0 || t - last > secs) {
            if cur.len() > 1 {
                out.push(std::mem::take(&mut cur));
            }
            cur.clear();
        }
        if t > 0 {
            cur.push(i);
            last = t;
        }
    }
    if cur.len() > 1 {
        out.push(cur);
    }
    out
}

// ---------------------------------------------------------------- dialogs

#[derive(Clone, PartialEq)]
pub(super) enum PromptKind {
    /// A new collection; with the selected photos in it if true.
    NewCollection(bool),
    NewSmartCollection,
    RenameCollection(i64),
    SavePreset,
}

pub(super) struct Prompt {
    pub kind: PromptKind,
    pub text: String,
}

/// The Ctrl+K keyword dialog.
pub(super) struct KeywordDialog {
    pub text: String,
}

/// Title, caption and IPTC fields being typed for the active photo (by MetaField::ALL).
pub(super) struct MetaEdit {
    pub id: i64,
    pub fields: Meta,
    pub add: String,
}

// ---------------------------------------------------------------- app side

impl LumenApp {
    /// The search text of every record, rebuilt only when records or keywords changed.
    pub(super) fn ensure_search(&mut self) {
        if !self.lib.search_dirty && self.lib.search.len() == self.records.len() {
            return;
        }
        let lib = &self.lib;
        self.lib.search = self
            .records
            .iter()
            .map(|r| {
                let mut s = String::with_capacity(96);
                for part in [r.file_name.as_str(), r.camera.as_str(), r.lens.as_str()] {
                    s.push_str(part);
                    s.push('\n');
                }
                if let Some(k) = lib.keywords.get(&r.id) {
                    for k in k {
                        s.push_str(k);
                        s.push('\n');
                    }
                }
                if let Some(m) = lib.meta.get(&r.id) {
                    for f in &m.fields {
                        s.push_str(f);
                        s.push('\n');
                    }
                }
                s.to_lowercase()
            })
            .collect();
        self.lib.search_dirty = false;
    }

    /// Distinct cameras and lenses of the loaded records (for the filter bar).
    pub(super) fn refresh_metadata_lists(&mut self) {
        let cams: BTreeSet<&str> = self.records.iter().map(|r| r.camera.as_str()).filter(|s| !s.is_empty()).collect();
        let lenses: BTreeSet<&str> = self.records.iter().map(|r| r.lens.as_str()).filter(|s| !s.is_empty()).collect();
        self.lib.cameras = cams.into_iter().map(String::from).collect();
        self.lib.lenses = lenses.into_iter().map(String::from).collect();
    }

    /// Whether record `idx` passes the filter, the smart collection shown and Best Only.
    pub(super) fn passes_idx(&self, idx: usize) -> bool {
        let user = Matcher::new(&self.filter);
        let smart = self.smart_filter.as_ref().map(Matcher::new);
        self.passes_with(idx, &user, smart.as_ref())
    }

    pub(super) fn passes_with(&self, idx: usize, user: &Matcher<'_>, smart: Option<&Matcher<'_>>) -> bool {
        (!self.best_only || self.best_ids.contains(&self.records[idx].id)) && user.test(self, idx) && smart.is_none_or(|m| m.test(self, idx))
    }

    /// The indices passing the filters, with stacks applied: a stack's photos sit together
    /// at the place of its first photo, and a collapsed stack shows only its top photo.
    pub(super) fn filtered_indices(&mut self) -> Vec<usize> {
        let (needs_search, needs_edited) = {
            let u = Matcher::new(&self.filter);
            let s = self.smart_filter.as_ref().map(Matcher::new);
            (u.needs_search() || s.as_ref().is_some_and(|m| m.needs_search()), u.needs_edited() || s.as_ref().is_some_and(|m| m.needs_edited()))
        };
        if needs_search {
            self.ensure_search();
        }
        if needs_edited {
            self.lib.refresh_edited(&self.catalog);
        }
        let user = Matcher::new(&self.filter);
        let smart = self.smart_filter.as_ref().map(Matcher::new);
        let pass: Vec<usize> = (0..self.records.len()).filter(|&i| self.passes_with(i, &user, smart.as_ref())).collect();
        if self.lib.stack_of.is_empty() {
            return pass;
        }
        let by_id: HashMap<i64, usize> = pass.iter().map(|&i| (self.records[i].id, i)).collect();
        let mut out = Vec::with_capacity(pass.len());
        let mut done: HashSet<i64> = HashSet::new();
        for &i in &pass {
            let id = self.records[i].id;
            let Some(&s) = self.lib.stack_of.get(&id) else {
                out.push(i);
                continue;
            };
            if !done.insert(s) {
                continue;
            }
            let st = &self.lib.stacks[&s];
            let members = st.members.iter().filter_map(|m| by_id.get(m).copied());
            if st.collapsed {
                out.extend(members.take(1));
            } else {
                out.extend(members);
            }
        }
        out
    }

    /// Refilters after the filter changed.
    pub(super) fn filter_changed(&mut self) {
        let pos = self.selected_pos().unwrap_or(0);
        self.rebuild_visible(pos);
    }

    // ------------------------------------------------------------ what's shown

    /// Shows a collection instead of the folder (None: back to the folder).
    pub(super) fn show_collection(&mut self, ctx: &egui::Context, id: Option<i64>) {
        self.commit_develop();
        if matches!(self.view, View::Develop | View::Cull | View::Import) {
            self.view = View::Grid;
        }
        self.shown = id;
        self.smart_filter = None;
        self.also.clear();
        self.selected = None;
        self.best_only = false;
        self.grid_scroll = 0.0;
        self.reload_records();
        self.load_edited_thumbs();
        let title = match id.and_then(|i| self.lib.collection(i)) {
            Some(c) => c.name.clone(),
            None => self.folder.as_ref().and_then(|f| f.file_name()).map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
        };
        ctx.send_viewport_cmd(egui::ViewportCommand::Title(format!("Lumen — {title}")));
        self.status = match id.and_then(|i| self.lib.collection(i)) {
            Some(c) => format!("{}: {} photos", c.name, self.records.len()),
            None => String::new(),
        };
    }

    /// The name of what's shown: the collection's, else the folder's.
    pub(super) fn shown_name(&self) -> Option<String> {
        if let Some(c) = self.shown.and_then(|i| self.lib.collection(i)) {
            return Some(c.name.clone());
        }
        let f = self.folder.as_ref()?;
        Some(f.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| f.to_string_lossy().into_owned()))
    }

    /// The records of the collection shown, or None when a folder is shown.
    pub(super) fn collection_records(&mut self) -> Option<Result<Vec<lumen_catalog::ImageRecord>, lumen_catalog::DbError>> {
        let c = self.lib.collection(self.shown?)?.clone();
        if c.kind == CollectionKind::Smart {
            self.smart_filter = Some(LibraryFilter::from_text(&c.filter));
            Some(self.catalog.all_images())
        } else {
            self.smart_filter = None;
            Some(self.catalog.images_in_collection(c.id))
        }
    }

    // ------------------------------------------------------------ collections

    pub(super) fn after_collection_change(&mut self) {
        self.lib.reload_collections(&self.catalog);
        if self.shown.is_some_and(|id| self.lib.collection(id).is_none()) {
            self.shown = None;
            self.smart_filter = None;
        }
        if self.shown.is_some() {
            let pos = self.selected_pos().unwrap_or(0);
            self.reload_records_keep(pos);
        }
    }

    /// Puts photos into (`add`) or takes them out of collection `id`, as one undo step.
    /// Returns false (with the error in the status line) if it couldn't be saved.
    fn change_collection(&mut self, id: i64, photos: &[i64], add: bool) -> bool {
        let before: HashSet<i64> = self.catalog.collection_members(id).unwrap_or_default().into_iter().collect();
        let res = if add { self.catalog.add_to_collection(id, photos) } else { self.catalog.remove_from_collection(id, photos) };
        if let Err(e) = res {
            self.status = format!("Couldn't change the collection: {e}");
            return false;
        }
        let mut seen = HashSet::new();
        let changed: Vec<i64> = photos.iter().copied().filter(|p| before.contains(p) != add && seen.insert(*p)).collect();
        let name = self.lib.collection(id).map(|c| c.name.clone()).unwrap_or_else(|| "Quick Collection".into());
        let n = photos.len();
        let label = if add { format!("Add {n} photo{} to {name}", plural(n)) } else { format!("Remove {n} photo{} from {name}", plural(n)) };
        let change = if add { LibChange::Collection { id, added: changed, removed: Vec::new() } } else { LibChange::Collection { id, added: Vec::new(), removed: changed } };
        self.history.push_lib(label, vec![change]);
        self.after_collection_change();
        true
    }

    pub(super) fn add_to_collection(&mut self, id: i64, photos: &[i64]) {
        if self.change_collection(id, photos, true) {
            let name = self.lib.collection(id).map(|c| c.name.clone()).unwrap_or_default();
            self.status = format!("Added {} photo{} to {name}", photos.len(), plural(photos.len()));
        }
    }

    pub(super) fn remove_from_collection(&mut self, id: i64, photos: &[i64]) {
        if self.change_collection(id, photos, false) {
            let name = self.lib.collection(id).map(|c| c.name.clone()).unwrap_or_default();
            self.status = format!("Removed {} photo{} from {name}", photos.len(), plural(photos.len()));
        }
    }

    /// B: adds the selected photos to the target collection (the Quick Collection when no
    /// target is set), or takes them out if they're all in it already.
    pub(super) fn toggle_quick(&mut self) {
        let sel = self.selection();
        if sel.is_empty() {
            return;
        }
        let (coll, name) = match (self.lib.target, self.lib.target_name()) {
            (Some(t), Some(name)) => (t, name.to_string()),
            _ => match self.catalog.quick_collection() {
                Ok(q) => (q, "the Quick Collection".to_string()),
                Err(_) => return,
            },
        };
        let all_in = sel.iter().all(|id| self.lib.b_members().contains(id));
        if !self.change_collection(coll, &sel, !all_in) {
            return;
        }
        let n = sel.len();
        self.status = if all_in { format!("Removed {n} photo{} from {name}", plural(n)) } else { format!("Added {n} photo{} to {name} (B)", plural(n)) };
    }

    /// Makes a plain collection the target of B (None: back to the Quick Collection).
    pub(super) fn set_target_collection(&mut self, id: Option<i64>) {
        let _ = match id {
            Some(t) => self.catalog.set_setting(TARGET_KEY, &t.to_string()),
            None => self.catalog.delete_setting(TARGET_KEY),
        };
        self.lib.target = id;
        self.lib.reload_collections(&self.catalog);
        self.status = match self.lib.target_name() {
            Some(n) => format!("{n} is the target collection: B adds photos to it"),
            None => "B adds photos to the Quick Collection".into(),
        };
    }

    pub(super) fn delete_collection(&mut self, ctx: &egui::Context, id: i64) {
        let name = self.lib.collection(id).map(|c| c.name.clone()).unwrap_or_default();
        if let Err(e) = self.catalog.delete_collection(id) {
            self.status = format!("Couldn't delete: {e}");
            return;
        }
        let was_shown = self.shown == Some(id);
        self.lib.reload_collections(&self.catalog);
        if was_shown {
            self.show_collection(ctx, None);
        }
        self.status = format!("Deleted the collection {name} (the photos stay in the catalog)");
    }

    /// Makes a smart collection's filter the current filter.
    pub(super) fn update_smart_collection(&mut self, id: i64) {
        let text = self.filter.to_text();
        if let Err(e) = self.catalog.set_collection_filter(id, &text) {
            self.status = format!("Couldn't save: {e}");
            return;
        }
        self.after_collection_change();
        self.status = format!("Smart collection now shows: {}", self.filter.summary());
    }

    fn finish_prompt(&mut self, ctx: &egui::Context, kind: PromptKind, name: String) {
        let name = name.trim().to_string();
        if name.is_empty() {
            return;
        }
        match kind {
            PromptKind::NewCollection(with_sel) => match self.catalog.create_collection(&name, CollectionKind::Normal, "") {
                Ok(id) => {
                    if with_sel {
                        let sel = self.selection();
                        let _ = self.catalog.add_to_collection(id, &sel);
                    }
                    self.lib.reload_collections(&self.catalog);
                    self.status = format!("Made the collection {name}");
                }
                Err(e) => self.status = format!("Couldn't make it: {e}"),
            },
            PromptKind::NewSmartCollection => {
                let filter = self.filter.to_text();
                match self.catalog.create_collection(&name, CollectionKind::Smart, &filter) {
                    Ok(id) => {
                        self.lib.reload_collections(&self.catalog);
                        // Show it: the user filter is now part of the collection.
                        self.filter = LibraryFilter::default();
                        self.show_collection(ctx, Some(id));
                    }
                    Err(e) => self.status = format!("Couldn't make it: {e}"),
                }
            }
            PromptKind::RenameCollection(id) => {
                if let Err(e) = self.catalog.rename_collection(id, &name) {
                    self.status = format!("Couldn't rename: {e}");
                }
                self.lib.reload_collections(&self.catalog);
            }
            PromptKind::SavePreset => {
                let _ = self.catalog.set_setting(&format!("{PRESET_PREFIX}{name}"), &self.filter.to_text());
                self.lib.presets = self.catalog.settings_with_prefix(PRESET_PREFIX).unwrap_or_default();
                self.status = format!("Saved the filter preset {name}");
            }
        }
    }

    pub(super) fn prompt_ui(&mut self, ctx: &egui::Context) {
        let Some(p) = &mut self.prompt else { return };
        let (title, hint, button) = match p.kind {
            PromptKind::NewCollection(_) => ("New Collection", "Collection name", "Create"),
            PromptKind::NewSmartCollection => ("New Smart Collection", "Smart collection name", "Create"),
            PromptKind::RenameCollection(_) => ("Rename Collection", "New name", "Rename"),
            PromptKind::SavePreset => ("Save Filter Preset", "Preset name", "Save"),
        };
        let mut done = None;
        egui::Modal::new(egui::Id::unique("lib_prompt")).show(ctx, |ui| {
            ui.set_width(360.0);
            ui.label(RichText::new(title).size(16.0).strong());
            if p.kind == PromptKind::NewSmartCollection {
                widgets::dim_text(ui, format!("Shows every photo in the catalog that matches: {}", self.filter.summary()));
            }
            ui.add_space(8.0);
            let r = ui.add(egui::TextEdit::singleline(&mut p.text).hint_text(hint).desired_width(f32::INFINITY));
            if !r.has_focus() && !r.lost_focus() {
                r.request_focus();
            }
            let enter = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            ui.add_space(12.0);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let ok = ui.add_enabled(!p.text.trim().is_empty(), egui::Button::new(RichText::new(button).color(Color32::WHITE)).fill(theme::ACCENT).min_size(vec2(84.0, 28.0)));
                if ok.clicked() || (enter && !p.text.trim().is_empty()) {
                    done = Some(true);
                }
                if ui.add(egui::Button::new("Cancel").min_size(vec2(80.0, 28.0))).clicked() || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                    done = Some(false);
                }
            });
        });
        match done {
            Some(true) => {
                let p = self.prompt.take().unwrap();
                self.finish_prompt(ctx, p.kind, p.text);
            }
            Some(false) => self.prompt = None,
            None => {}
        }
    }

    // ------------------------------------------------------------ keywords, title, caption

    /// Runs a keyword change on `photos` and records it as one undo step.
    fn keyword_change(&mut self, photos: &[i64], label: String, f: impl FnOnce(&Catalog) -> Result<(), lumen_catalog::DbError>) -> bool {
        let before: Vec<(i64, Vec<String>)> = photos.iter().map(|id| (*id, self.lib.keywords.get(id).cloned().unwrap_or_default())).collect();
        if let Err(e) = f(&self.catalog) {
            self.status = format!("Couldn't change keywords: {e}");
            return false;
        }
        self.lib.reload_keywords(&self.catalog);
        let changes = before
            .into_iter()
            .map(|(id, before)| LibChange::Keywords { id, before, after: self.lib.keywords.get(&id).cloned().unwrap_or_default() })
            .collect();
        self.history.push_lib(label, changes);
        if !self.filter.keyword.is_empty() || !self.filter.text.is_empty() {
            self.filter_changed();
        }
        true
    }

    pub(super) fn add_keywords(&mut self, photos: &[i64], names: &[String]) {
        if photos.is_empty() || names.is_empty() {
            return;
        }
        let what = format!("{} to {} photo{}", names.join(", "), photos.len(), plural(photos.len()));
        if self.keyword_change(photos, format!("Add {what}"), |c| c.add_keywords(photos, names)) {
            self.status = format!("Added {what}");
        }
    }

    pub(super) fn remove_keywords(&mut self, photos: &[i64], names: &[String]) {
        let what = format!("{} from {} photo{}", names.join(", "), photos.len(), plural(photos.len()));
        if self.keyword_change(photos, format!("Remove {what}"), |c| c.remove_keywords(photos, names)) {
            self.status = format!("Removed {what}");
        }
    }

    pub(super) fn delete_keyword(&mut self, name: &str) {
        // Undo puts it back on every photo that had it.
        let had: Vec<i64> = self.lib.keywords.iter().filter(|(_, k)| k.iter().any(|k| k.eq_ignore_ascii_case(name))).map(|(id, _)| *id).collect();
        let n = name.to_string();
        if self.keyword_change(&had, format!("Delete keyword {name}"), |c| c.delete_keyword(&n)) {
            if self.filter.keyword.eq_ignore_ascii_case(name) {
                self.filter.keyword.clear();
                self.filter_changed();
            }
            self.status = format!("Deleted the keyword {name} (Ctrl+Z brings it back)");
        }
    }

    pub(super) fn open_keyword_dialog(&mut self) {
        if self.selected.is_some() {
            self.keyword_dialog = Some(KeywordDialog { text: String::new() });
        }
    }

    /// Ctrl+K: type keywords (comma between them) for the selected photos.
    pub(super) fn keyword_dialog_ui(&mut self, ctx: &egui::Context) {
        let n = self.selection().len();
        let Some(d) = &mut self.keyword_dialog else { return };
        let mut done = None;
        // Suggestions: existing keywords starting with what's being typed.
        let last = d.text.rsplit([',', ';']).next().unwrap_or("").trim().to_lowercase();
        let suggestions: Vec<String> = if last.is_empty() {
            Vec::new()
        } else {
            self.lib.kw_counts.iter().filter(|(k, _)| k.to_lowercase().starts_with(&last) && k.to_lowercase() != last).take(8).map(|(k, _)| k.clone()).collect()
        };
        let mut pick = None;
        egui::Modal::new(egui::Id::unique("keyword_dialog")).show(ctx, |ui| {
            ui.set_width(400.0);
            ui.label(RichText::new(format!("Add Keywords to {n} Photo{}", plural(n))).size(16.0).strong());
            widgets::dim_text(ui, "Separate keywords with commas.");
            ui.add_space(8.0);
            let r = ui.add(egui::TextEdit::singleline(&mut d.text).hint_text("e.g. Beach, Family, Summer").desired_width(f32::INFINITY));
            if !r.has_focus() && !r.lost_focus() {
                r.request_focus();
            }
            let enter = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if !suggestions.is_empty() {
                ui.horizontal_wrapped(|ui| {
                    for s in &suggestions {
                        if ui.small_button(s).clicked() {
                            pick = Some(s.clone());
                        }
                    }
                });
            }
            ui.add_space(12.0);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.add(egui::Button::new(RichText::new("Add").color(Color32::WHITE)).fill(theme::ACCENT).min_size(vec2(84.0, 28.0))).clicked() || enter {
                    done = Some(true);
                }
                if ui.add(egui::Button::new("Cancel").min_size(vec2(80.0, 28.0))).clicked() || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                    done = Some(false);
                }
            });
        });
        if let Some(s) = pick {
            // Replace the word being typed with the suggestion.
            let cut = d.text.rfind([',', ';']).map_or(0, |i| i + 1);
            d.text.truncate(cut);
            if cut > 0 {
                d.text.push(' ');
            }
            d.text.push_str(&s);
            d.text.push_str(", ");
        }
        match done {
            Some(true) => {
                let names = split_keywords(&self.keyword_dialog.take().unwrap().text);
                let sel = self.selection();
                self.add_keywords(&sel, &names);
            }
            Some(false) => self.keyword_dialog = None,
            None => {}
        }
    }

    /// Sets a text field (title, caption, IPTC) of `photos`, as one undo step.
    pub(super) fn set_meta_field(&mut self, photos: &[i64], field: MetaField, value: &str) {
        if let Err(e) = self.catalog.set_meta_field(photos, field, value) {
            self.status = format!("Couldn't save: {e}");
            return;
        }
        let mut changes = Vec::new();
        for id in photos {
            let m = self.lib.meta.entry(*id).or_default();
            changes.push(LibChange::Meta { id: *id, field, before: m.get(field).to_string(), after: value.to_string() });
            m.set(field, value);
        }
        let n = photos.len();
        self.history.push_lib(format!("{} of {n} photo{}", field.label(), plural(n)), changes);
        self.lib.search_dirty = true;
        if !self.filter.text.is_empty() {
            self.filter_changed();
        }
    }

    // ------------------------------------------------------------ stacks

    /// Ctrl+G: the selected photos become one stack, the active photo on top.
    pub(super) fn stack_selection(&mut self) {
        let mut sel = self.selection();
        if sel.len() < 2 {
            self.status = "Select two or more photos to stack them (Ctrl+G)".into();
            return;
        }
        if let Some(a) = self.selected {
            sel.retain(|x| *x != a);
            sel.insert(0, a);
        }
        // Members of collapsed stacks in the selection come along.
        let mut all = Vec::new();
        for id in sel {
            match self.lib.stack_of.get(&id).and_then(|s| self.lib.stacks.get(s)) {
                Some(st) if st.collapsed => all.extend(st.members.iter().copied()),
                _ => all.push(id),
            }
        }
        let mut seen = HashSet::new();
        all.retain(|x| seen.insert(*x));
        let n = all.len();
        match self.catalog.create_stack(&all) {
            Ok(_) => {
                self.lib.reload_stacks(&self.catalog);
                self.also.clear();
                self.filter_changed();
                self.status = format!("Stacked {n} photos (S expands, Ctrl+Shift+G unstacks)");
            }
            Err(e) => self.status = format!("Couldn't stack: {e}"),
        }
    }

    /// Ctrl+Shift+G: breaks up the stacks of the selected photos.
    pub(super) fn unstack_selection(&mut self) {
        let sel = self.selection();
        let stacks: HashSet<i64> = sel.iter().filter_map(|id| self.lib.stack_of.get(id).copied()).collect();
        if stacks.is_empty() {
            return;
        }
        match self.catalog.unstack(&sel) {
            Ok(()) => {
                self.lib.reload_stacks(&self.catalog);
                self.filter_changed();
                self.status = format!("Unstacked {} stack{}", stacks.len(), plural(stacks.len()));
            }
            Err(e) => self.status = format!("Couldn't unstack: {e}"),
        }
    }

    /// S: expands or collapses the active photo's stack.
    pub(super) fn toggle_stack(&mut self) {
        let Some(id) = self.selected else { return };
        let Some(&s) = self.lib.stack_of.get(&id) else { return };
        let st = &self.lib.stacks[&s];
        let collapse = !st.collapsed;
        let top = st.members[0];
        let _ = self.catalog.set_stack_collapsed(s, collapse);
        if let Some(st) = self.lib.stacks.get_mut(&s) {
            st.collapsed = collapse;
        }
        if collapse {
            self.selected = Some(top);
            self.also.retain(|x| self.lib.stack_of.get(x) != Some(&s));
        }
        self.filter_changed();
        self.scroll_to_selected = true;
    }

    /// Expands (false) or collapses (true) every stack.
    pub(super) fn set_all_stacks(&mut self, collapse: bool) {
        let ids: Vec<i64> = self.lib.stacks.keys().copied().collect();
        for s in ids {
            let _ = self.catalog.set_stack_collapsed(s, collapse);
            if let Some(st) = self.lib.stacks.get_mut(&s) {
                st.collapsed = collapse;
                if collapse && self.selected.is_some_and(|x| st.members.contains(&x)) {
                    self.selected = Some(st.members[0]);
                }
            }
        }
        self.filter_changed();
    }

    /// Stacks the photos shown that were taken within `secs` seconds of each other
    /// (photos already in a stack and virtual copies are left alone).
    pub(super) fn auto_stack(&mut self, secs: i64) {
        if let Some(level) = self.lib.stack_similarity {
            self.start_auto_stack(organize::StackRequest::Time(secs, level));
            return;
        }
        let mut times: Vec<(usize, i64)> = (0..self.records.len())
            .filter(|&i| self.records[i].id > 0 && !self.lib.stack_of.contains_key(&self.records[i].id))
            .map(|i| (i, self.records[i].capture_time))
            .collect();
        times.sort_by_key(|&(i, t)| (t, i));
        let groups = time_groups(&times, secs);
        let mut made = 0;
        for g in &groups {
            let ids: Vec<i64> = g.iter().map(|&i| self.records[i].id).collect();
            if self.catalog.create_stack(&ids).is_ok() {
                made += 1;
            }
        }
        self.lib.reload_stacks(&self.catalog);
        self.filter_changed();
        self.status = if made == 0 {
            format!("No photos taken within {secs} s of each other")
        } else {
            format!("Made {made} stack{} of photos taken within {secs} s", plural(made))
        };
    }

    // ------------------------------------------------------------ XMP

    /// Writes the selected photos' sidecars. Returns how many were written.
    pub(super) fn save_xmp(&mut self, photos: &[i64]) -> usize {
        let mut n = 0;
        let mut err = None;
        for id in photos {
            match self.catalog.write_xmp(*id) {
                Ok(Some(_)) => n += 1,
                Ok(None) => {}
                Err(e) => err = Some(e),
            }
        }
        if let Some(e) = err {
            self.status = format!("Couldn't write some sidecars: {e}");
        }
        n
    }

    /// Ctrl+S: saves the catalog and writes the selected photos' XMP sidecars.
    pub(super) fn save_all(&mut self) {
        self.save_catalog();
        let sel = self.selection();
        let n = self.save_xmp(&sel);
        if n > 0 && !self.status.starts_with("Couldn't") {
            self.status = format!("Saved; metadata written to {n} XMP sidecar{}", plural(n));
        }
    }

    /// Reads the selected photos' sidecars into the catalog.
    pub(super) fn read_xmp(&mut self) {
        let sel = self.selection();
        let mut n = 0;
        for id in &sel {
            if self.catalog.read_xmp(*id).unwrap_or(false) {
                n += 1;
            }
        }
        self.lib.reload_keywords(&self.catalog);
        self.lib.meta = self.catalog.metadata().unwrap_or_default();
        self.meta_edit = None;
        let pos = self.selected_pos().unwrap_or(0);
        self.reload_records_keep(pos);
        self.status = if n == 0 { "No XMP sidecars found for the selected photos".into() } else { format!("Read metadata from {n} sidecar{}", plural(n)) };
    }

    // ------------------------------------------------------------ menus

    /// The Collections part of the folder menu in the header. Returns a collection to show.
    pub(super) fn collections_menu(&mut self, ui: &mut egui::Ui) -> Option<Option<i64>> {
        let mut show = None;
        widgets::dim_text(ui, "Collections");
        let has_quick = self.lib.collections.iter().any(|c| c.kind == CollectionKind::Quick);
        if !has_quick {
            let label = format!("Quick Collection   {}", self.lib.quick.len());
            if ui.add(egui::Button::selectable(false, label).shortcut_text("B")).clicked() {
                if let Ok(q) = self.catalog.quick_collection() {
                    self.lib.reload_collections(&self.catalog);
                    show = Some(Some(q));
                }
                ui.close();
            }
        }
        for c in &self.lib.collections {
            let count = if c.kind == CollectionKind::Smart { "smart".to_string() } else { c.count.to_string() };
            let is_target = self.lib.target == Some(c.id);
            let b_here = is_target || (c.kind == CollectionKind::Quick && self.lib.target.is_none());
            let key = if b_here { format!("{count}   B") } else { count };
            let name = if is_target { format!("{}  +", c.name) } else { c.name.clone() };
            let b = egui::Button::selectable(self.shown == Some(c.id), name).shortcut_text(key);
            let tip = match c.kind {
                CollectionKind::Smart => format!("Smart collection: {}", LibraryFilter::from_text(&c.filter).summary()),
                CollectionKind::Quick if b_here => "Add or remove the selected photos with B".to_string(),
                CollectionKind::Quick => "The Quick Collection (B adds to the target collection now)".to_string(),
                CollectionKind::Normal if is_target => "The target collection (+): B adds the selected photos to it".to_string(),
                CollectionKind::Normal => "A collection: right-click photos to add them".to_string(),
            };
            if ui.add(b).on_hover_text(tip).clicked() {
                show = Some(Some(c.id));
                ui.close();
            }
        }
        let sel = self.selection();
        let mut prompt = None;
        let mut act: Option<(u8, i64)> = None;
        if ui.button("New Collection…").clicked() {
            prompt = Some(PromptKind::NewCollection(false));
            ui.close();
        }
        if !sel.is_empty() && ui.button(format!("New Collection with {} Selected…", sel.len())).clicked() {
            prompt = Some(PromptKind::NewCollection(true));
            ui.close();
        }
        if ui
            .add_enabled(self.filter.is_active(), egui::Button::new("New Smart Collection from Filter…"))
            .on_disabled_hover_text("Set a filter first (Library Filter bar, \\)")
            .clicked()
        {
            prompt = Some(PromptKind::NewSmartCollection);
            ui.close();
        }
        let editable: Vec<Collection> = self.lib.collections.iter().filter(|c| c.kind != CollectionKind::Quick).cloned().collect();
        if !editable.is_empty() || !self.lib.quick.is_empty() {
            ui.menu_button("Manage Collections", |ui| {
                for c in &editable {
                    ui.menu_button(&c.name, |ui| {
                        if c.kind == CollectionKind::Normal && !sel.is_empty() {
                            if ui.button(format!("Add {} Selected Photo{}", sel.len(), plural(sel.len()))).clicked() {
                                act = Some((0, c.id));
                                ui.close();
                            }
                            if ui.button(format!("Remove {} Selected Photo{}", sel.len(), plural(sel.len()))).clicked() {
                                act = Some((1, c.id));
                                ui.close();
                            }
                        }
                        if c.kind == CollectionKind::Normal {
                            let is_target = self.lib.target == Some(c.id);
                            if ui.button(if is_target { "Unset Target Collection" } else { "Set as Target Collection" }).on_hover_text("B adds photos to the target collection instead of the Quick Collection").clicked() {
                                act = Some((if is_target { 7 } else { 6 }, c.id));
                                ui.close();
                            }
                        }
                        if c.kind == CollectionKind::Smart && ui.add_enabled(self.filter.is_active(), egui::Button::new("Use the Current Filter")).clicked() {
                            act = Some((2, c.id));
                            ui.close();
                        }
                        if ui.button("Rename…").clicked() {
                            act = Some((3, c.id));
                            ui.close();
                        }
                        if ui.button("Delete").clicked() {
                            act = Some((4, c.id));
                            ui.close();
                        }
                    });
                }
                if let Some(q) = self.lib.collections.iter().find(|c| c.kind == CollectionKind::Quick) {
                    if !self.lib.quick.is_empty() && ui.button("Clear the Quick Collection").clicked() {
                        act = Some((5, q.id));
                        ui.close();
                    }
                }
            });
        }
        if let Some(k) = prompt {
            self.prompt = Some(Prompt { kind: k, text: String::new() });
        }
        match act {
            Some((0, id)) => self.add_to_collection(id, &sel),
            Some((1, id)) => self.remove_from_collection(id, &sel),
            Some((2, id)) => self.update_smart_collection(id),
            Some((3, id)) => {
                let name = self.lib.collection(id).map(|c| c.name.clone()).unwrap_or_default();
                self.prompt = Some(Prompt { kind: PromptKind::RenameCollection(id), text: name });
            }
            Some((4, id)) => {
                let ctx = ui.ctx().clone();
                self.delete_collection(&ctx, id);
            }
            Some((5, id)) => {
                let all: Vec<i64> = self.lib.quick.iter().copied().collect();
                self.remove_from_collection(id, &all);
            }
            Some((6, id)) => self.set_target_collection(Some(id)),
            Some((7, _)) => self.set_target_collection(None),
            _ => {}
        }
        show
    }

    /// The header's Library menu: filter bar, keywords, metadata, stacks, sidecars.
    pub(super) fn library_menu(&mut self, ui: &mut egui::Ui) -> Vec<super::Action> {
        use super::Action;
        use organize::LibAction;
        let mut out = Vec::new();
        let has_sel = self.selected.is_some();
        ui.menu_button(RichText::new("Library  ▾").color(theme::TEXT), |ui| {
            ui.set_min_width(250.0);
            let mut item = |ui: &mut egui::Ui, on: bool, label: &str, key: &str, a: Action| {
                if ui.add_enabled(on, egui::Button::new(label).shortcut_text(key)).clicked() {
                    out.push(a);
                    ui.close();
                }
            };
            item(ui, true, if self.lib.show_folders { "Hide Folders Panel" } else { "Show Folders Panel" }, "F7", Action::Lib(LibAction::FoldersPanel));
            item(ui, true, if self.show_filter_bar { "Hide Filter Bar" } else { "Show Filter Bar" }, "\\", Action::FilterBar);
            item(ui, true, if self.show_meta { "Hide Metadata Panel" } else { "Show Metadata Panel" }, "I", Action::MetaPanel);
            ui.separator();
            let in_b = self.selected.is_some_and(|id| self.lib.b_members().contains(&id));
            let b_label = match (self.lib.target_name(), in_b) {
                (Some(n), true) => format!("Remove from {n} (Target)"),
                (Some(n), false) => format!("Add to {n} (Target)"),
                (None, true) => "Remove from Quick Collection".to_string(),
                (None, false) => "Add to Quick Collection".to_string(),
            };
            item(ui, has_sel, &b_label, "B", Action::QuickCollection);
            item(ui, has_sel, "Add Keywords…", "Ctrl+K", Action::Keywords);
            item(ui, true, "Deselect All", "Ctrl+D", Action::DeselectAll);
            ui.menu_button("Keyword Sets", |ui| {
                ui.set_min_width(230.0);
                for (i, set) in self.lib.kw_sets.iter().enumerate() {
                    if ui.add(egui::Button::selectable(i == self.lib.kw_set_active, set.name.as_str())).on_hover_text(set.words.iter().filter(|w| !w.is_empty()).cloned().collect::<Vec<_>>().join(", ")).clicked() {
                        out.push(Action::Lib(LibAction::ChooseKeywordSet(i)));
                        ui.close();
                    }
                }
                ui.separator();
                let mut item = |ui: &mut egui::Ui, on: bool, label: &str, key: &str, a: Action| {
                    if ui.add_enabled(on, egui::Button::new(label).shortcut_text(key)).clicked() {
                        out.push(a);
                        ui.close();
                    }
                };
                item(ui, has_sel, "Apply Keyword 1–9", "Alt+1–9", Action::Lib(LibAction::KeywordSlot(1)));
                item(ui, self.lib.kw_sets.len() > 1, "Next Keyword Set", "Alt+0", Action::Lib(LibAction::NextKeywordSet));
                item(ui, !self.lib.kw_sets.is_empty(), "Edit Keyword Set…", "", Action::Lib(LibAction::EditKeywordSet));
                item(ui, true, "New Keyword Set…", "", Action::Lib(LibAction::NewKeywordSet));
            });
            let mut item = |ui: &mut egui::Ui, on: bool, label: &str, key: &str, a: Action| {
                if ui.add_enabled(on, egui::Button::new(label).shortcut_text(key)).clicked() {
                    out.push(a);
                    ui.close();
                }
            };
            item(ui, has_sel, "Edit Capture Time…", "", Action::Lib(LibAction::CaptureTime));
            ui.separator();
            widgets::dim_text(ui, "Stacking");
            item(ui, self.selection().len() > 1, "Group into Stack", "Ctrl+G", Action::Stack);
            let stacked = self.selected.is_some_and(|id| self.lib.stack_of.contains_key(&id));
            item(ui, stacked, "Unstack", "Ctrl+Shift+G", Action::Unstack);
            item(ui, stacked, "Expand / Collapse Stack", "S", Action::ToggleStack);
            let any = !self.lib.stacks.is_empty();
            item(ui, any, "Expand All Stacks", "", Action::AllStacks(false));
            item(ui, any, "Collapse All Stacks", "", Action::AllStacks(true));
            ui.menu_button("Auto-Stack by Capture Time", |ui| {
                ui.set_min_width(220.0);
                widgets::dim_text(ui, "Also require a similar look");
                let cur = self.lib.stack_similarity;
                if ui.add(egui::Button::selectable(cur.is_none(), "Off (time only)")).clicked() {
                    out.push(Action::Lib(LibAction::StackSimilarity(None)));
                }
                for l in Similarity::ALL {
                    if ui.add(egui::Button::selectable(cur == Some(l), format!("Similarity: {}", l.label()))).on_hover_text(organize::similarity_tip(l)).clicked() {
                        out.push(Action::Lib(LibAction::StackSimilarity(Some(l))));
                    }
                }
                ui.separator();
                for s in [1, 2, 5, 10, 30, 60] {
                    if ui.button(format!("Within {s} second{}", plural(s as usize))).clicked() {
                        out.push(Action::AutoStack(s));
                        ui.close();
                    }
                }
            });
            ui.menu_button("Auto-Stack by Similarity", |ui| {
                ui.set_min_width(200.0);
                widgets::dim_text(ui, "Near-duplicates in capture order, any time apart");
                for l in Similarity::ALL {
                    if ui.button(l.label()).on_hover_text(organize::similarity_tip(l)).clicked() {
                        out.push(Action::Lib(LibAction::AutoStackSimilar(l)));
                        ui.close();
                    }
                }
            });
            ui.separator();
            widgets::dim_text(ui, "XMP sidecars");
            let mut item = |ui: &mut egui::Ui, on: bool, label: &str, key: &str, a: Action| {
                if ui.add_enabled(on, egui::Button::new(label).shortcut_text(key)).clicked() {
                    out.push(a);
                    ui.close();
                }
            };
            item(ui, has_sel, "Save Metadata to Files", "Ctrl+S", Action::Save);
            item(ui, has_sel, "Read Metadata from Files", "", Action::ReadXmp);
        })
        .response
        .on_hover_text("Folders panel, filter bar, keywords, capture time, stacks and XMP sidecars");
        out
    }

    // ------------------------------------------------------------ the filter bar

    /// The Library Filter bar under the header (Grid view, toggled with \).
    pub(super) fn filter_bar(&mut self, ui: &mut egui::Ui) {
        let before = self.filter.clone();
        let mut prompt = None;
        let mut delete_preset = None;
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            let f = &mut self.filter;
            ui.add(egui::TextEdit::singleline(&mut f.text).hint_text("Search name, keyword, camera, lens").desired_width(220.0))
                .on_hover_text("Every word must match: file name, keywords, title, caption, camera or lens");
            widgets::vline(ui);

            // Attributes: flag, stars, colour labels, edited.
            egui::ComboBox::from_id_salt("lf_flag").width(120.0).selected_text(f.flag.label()).show_ui(ui, |ui| {
                for v in [FlagFilter::All, FlagFilter::HideRejected, FlagFilter::Picks, FlagFilter::Unflagged, FlagFilter::Rejected] {
                    ui.selectable_value(&mut f.flag, v, v.label());
                }
            });
            for n in 1..=5u8 {
                let on = n <= f.min_rating;
                let col = if on { Color32::from_rgb(255, 204, 0) } else { Color32::from_rgb(90, 90, 95) };
                let r = ui.add(egui::Button::new(RichText::new(if on { "★" } else { "☆" }).color(col).size(15.0)).frame(false).min_size(vec2(16.0, 22.0)));
                if r.on_hover_text(format!("{n} stars and up (click again for any rating)")).clicked() {
                    f.min_rating = if f.min_rating == n { 0 } else { n };
                }
            }
            widgets::vline(ui);
            for l in [ColorLabel::Red, ColorLabel::Yellow, ColorLabel::Green, ColorLabel::Blue, ColorLabel::Purple, ColorLabel::None] {
                let bit = 1u8 << (l as u8);
                let on = f.labels & bit != 0;
                let (r, resp) = ui.allocate_exact_size(vec2(18.0, 22.0), egui::Sense::click());
                let p = ui.painter();
                match label_color(l) {
                    Some(c) => {
                        p.circle_filled(r.center(), if on || resp.hovered() { 6.5 } else { 5.5 }, if on || f.labels == 0 { c } else { c.gamma_multiply(0.4) });
                    }
                    None => {
                        p.circle_stroke(r.center(), 5.5, egui::Stroke::new(1.5, if on { theme::TEXT } else { theme::TEXT_DIM }));
                    }
                }
                if on {
                    p.circle_stroke(r.center(), 8.5, egui::Stroke::new(1.5, theme::TEXT));
                }
                let name = if l == ColorLabel::None { "No label".to_string() } else { format!("{l:?} label") };
                if resp.on_hover_text(format!("{name}: click to show only these (click more to add)")).clicked() {
                    f.labels ^= bit;
                }
            }
            widgets::vline(ui);
            egui::ComboBox::from_id_salt("lf_edited").width(90.0).selected_text(["Any edit", "Edited", "Unedited"][f.edited as usize]).show_ui(ui, |ui| {
                for (v, l) in [(0u8, "Any edit"), (1, "Edited"), (2, "Unedited")] {
                    ui.selectable_value(&mut f.edited, v, l);
                }
            });
            widgets::vline(ui);

            // Metadata columns.
            let any = |s: &str, what: &str| if s.is_empty() { format!("Any {what}") } else { s.to_string() };
            egui::ComboBox::from_id_salt("lf_camera").width(130.0).selected_text(any(&f.camera, "camera")).show_ui(ui, |ui| {
                ui.selectable_value(&mut f.camera, String::new(), "Any camera");
                for c in &self.lib.cameras {
                    ui.selectable_value(&mut f.camera, c.clone(), c);
                }
            });
            egui::ComboBox::from_id_salt("lf_lens").width(150.0).selected_text(any(&f.lens, "lens")).show_ui(ui, |ui| {
                ui.selectable_value(&mut f.lens, String::new(), "Any lens");
                for c in &self.lib.lenses {
                    ui.selectable_value(&mut f.lens, c.clone(), c);
                }
            });
            egui::ComboBox::from_id_salt("lf_keyword").width(110.0).selected_text(any(&f.keyword, "keyword")).show_ui(ui, |ui| {
                ui.selectable_value(&mut f.keyword, String::new(), "Any keyword");
                for (k, n) in &self.lib.kw_counts {
                    ui.selectable_value(&mut f.keyword, k.clone(), format!("{k}   {n}"));
                }
            });
            let num = |v: f64, _: std::ops::RangeInclusive<usize>| if v <= 0.0 { "any".to_string() } else { format!("{v:.0}") };
            let parse = |s: &str| if s.trim().eq_ignore_ascii_case("any") || s.trim().is_empty() { Some(0.0) } else { s.trim().parse::<f64>().ok() };
            ui.label(RichText::new("ISO").size(12.0).color(theme::TEXT_DIM));
            ui.add(egui::DragValue::new(&mut f.iso.0).range(0.0..=409_600.0).speed(25.0).custom_formatter(num).custom_parser(parse)).on_hover_text("Lowest ISO (drag or type; 0 = any)");
            ui.label(RichText::new("–").color(theme::TEXT_DIM));
            ui.add(egui::DragValue::new(&mut f.iso.1).range(0.0..=409_600.0).speed(25.0).custom_formatter(num).custom_parser(parse)).on_hover_text("Highest ISO");
            ui.label(RichText::new("mm").size(12.0).color(theme::TEXT_DIM));
            ui.add(egui::DragValue::new(&mut f.focal.0).range(0.0..=2000.0).speed(1.0).custom_formatter(num).custom_parser(parse)).on_hover_text("Shortest focal length");
            ui.label(RichText::new("–").color(theme::TEXT_DIM));
            ui.add(egui::DragValue::new(&mut f.focal.1).range(0.0..=2000.0).speed(1.0).custom_formatter(num).custom_parser(parse)).on_hover_text("Longest focal length");
            widgets::vline(ui);

            // Presets.
            let presets = self.lib.presets.clone();
            let active = f.is_active();
            ui.menu_button("Presets  ▾", |ui| {
                ui.set_min_width(200.0);
                if presets.is_empty() {
                    widgets::dim_text(ui, "No saved presets yet");
                }
                for (name, text) in &presets {
                    let on = *f == LibraryFilter::from_text(text);
                    if ui.add(egui::Button::selectable(on, name.as_str())).on_hover_text(LibraryFilter::from_text(text).summary()).clicked() {
                        *f = LibraryFilter::from_text(text);
                        ui.close();
                    }
                }
                ui.separator();
                if ui.add_enabled(active, egui::Button::new("Save Current as Preset…")).clicked() {
                    prompt = Some(PromptKind::SavePreset);
                    ui.close();
                }
                if ui.add_enabled(active, egui::Button::new("Make Smart Collection…")).clicked() {
                    prompt = Some(PromptKind::NewSmartCollection);
                    ui.close();
                }
                if !presets.is_empty() {
                    ui.menu_button("Delete Preset", |ui| {
                        for (name, _) in &presets {
                            if ui.button(name).clicked() {
                                delete_preset = Some(name.clone());
                                ui.close();
                            }
                        }
                    });
                }
            });
            if ui.add_enabled(active, egui::Button::new("Clear")).on_hover_text("Show all photos").clicked() {
                *f = LibraryFilter::default();
            }
            let n = self.visible.len();
            widgets::dim_text(ui, format!("{n} of {}", self.records.len()));
        });
        if let Some(k) = prompt {
            self.prompt = Some(Prompt { kind: k, text: String::new() });
        }
        if let Some(name) = delete_preset {
            let _ = self.catalog.delete_setting(&format!("{PRESET_PREFIX}{name}"));
            self.lib.presets = self.catalog.settings_with_prefix(PRESET_PREFIX).unwrap_or_default();
        }
        if self.filter != before {
            self.filter_changed();
        }
    }

    // ------------------------------------------------------------ the metadata panel

    /// The right panel in the Library: capture info, title, caption, keywords, the keyword
    /// set, IPTC fields and the keyword list.
    pub(super) fn meta_panel(&mut self, ui: &mut egui::Ui) {
        let Some(r) = self.selected_pos().and_then(|p| self.record_at(p)).cloned() else {
            widgets::dim_text(ui, "No photo selected");
            return;
        };
        let sel = self.selection();
        if self.meta_edit.as_ref().is_none_or(|m| m.id != r.id) {
            let fields = self.lib.meta.get(&r.id).cloned().unwrap_or_default();
            self.meta_edit = Some(MetaEdit { id: r.id, fields, add: String::new() });
        }
        let mut add_kw: Option<Vec<String>> = None;
        let mut remove_kw: Option<String> = None;
        let mut save: Vec<MetaField> = Vec::new();
        let mut kw_cmd: Option<(u8, String)> = None;
        let mut lib_act: Option<organize::LibAction> = None;
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            ui.add_space(4.0);
            ui.label(RichText::new(&r.file_name).size(14.0).strong().color(theme::TEXT));
            if sel.len() > 1 {
                widgets::dim_text(ui, format!("{} photos selected: text fields and keywords go to all of them", sel.len()));
            }
            ui.add_space(4.0);
            egui::Grid::new("meta_info").num_columns(2).spacing(vec2(10.0, 3.0)).show(ui, |ui| {
                let row = |ui: &mut egui::Ui, k: &str, v: String| {
                    ui.label(RichText::new(k).size(12.0).color(theme::TEXT_DIM));
                    ui.label(RichText::new(v).size(12.0).color(theme::TEXT));
                    ui.end_row();
                };
                ui.label(RichText::new("Captured").size(12.0).color(theme::TEXT_DIM));
                ui.horizontal(|ui| {
                    ui.label(RichText::new(fmt_time(r.capture_time)).size(12.0).color(theme::TEXT));
                    if ui.add(egui::Button::new(RichText::new("Edit").size(11.0).color(theme::ACCENT)).frame(false)).on_hover_text("Edit Capture Time (Library menu)").clicked() {
                        lib_act = Some(organize::LibAction::CaptureTime);
                    }
                });
                ui.end_row();
                row(ui, "Camera", r.camera.clone());
                if !r.lens.is_empty() {
                    row(ui, "Lens", r.lens.clone());
                }
                row(ui, "Exposure", format!("{}  f/{:.1}  ISO {}", super::fmt_shutter(r.shutter), r.aperture, r.iso));
                row(ui, "Focal length", format!("{:.0} mm", r.focal_len));
                row(ui, "Size", format!("{} × {}", r.width, r.height));
                row(ui, "Rating", if r.rating == 0 { "None".into() } else { stars(r.rating) });
                row(ui, "Folder", r.path.parent().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned()).unwrap_or_default());
            });
            ui.add_space(6.0);
            let m = self.meta_edit.as_mut().unwrap();
            let mut field = |ui: &mut egui::Ui, m: &mut MetaEdit, f: MetaField, multiline: bool| {
                widgets::dim_text(ui, f.label());
                let mut v = m.fields.get(f).to_string();
                let edit = if multiline { egui::TextEdit::multiline(&mut v).desired_rows(2) } else { egui::TextEdit::singleline(&mut v) };
                let resp = ui.add(edit.desired_width(f32::INFINITY));
                m.fields.set(f, v);
                if resp.lost_focus() {
                    save.push(f);
                }
            };
            field(ui, m, MetaField::Title, false);
            field(ui, m, MetaField::Caption, true);
            ui.add_space(4.0);
            widgets::dim_text(ui, "Keywords");
            let kws = self.lib.keywords.get(&r.id).cloned().unwrap_or_default();
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(4.0, 4.0);
                if kws.is_empty() {
                    widgets::dim_text(ui, "None yet");
                }
                for k in &kws {
                    if ui.add(egui::Button::new(RichText::new(format!("{k}  ×")).size(12.0)).corner_radius(10.0)).on_hover_text("Remove this keyword").clicked() {
                        remove_kw = Some(k.clone());
                    }
                }
            });
            let a = ui.add(egui::TextEdit::singleline(&mut m.add).hint_text("Add keywords (Ctrl+K)").desired_width(f32::INFINITY));
            if a.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                add_kw = Some(split_keywords(&std::mem::take(&mut m.add)));
            }
            ui.add_space(8.0);
            if widgets::section(ui, "Keyword Set", |_| {}) {
                if let Some(a) = self.keyword_set_ui(ui, &kws) {
                    lib_act = Some(a);
                }
            }
            if widgets::section_with(ui, "IPTC", false, |_| {}) {
                let m = self.meta_edit.as_mut().unwrap();
                for f in [MetaField::Headline, MetaField::Creator, MetaField::Copyright, MetaField::Location, MetaField::City, MetaField::State, MetaField::Country] {
                    field(ui, m, f, false);
                }
                widgets::dim_text(ui, "Saved in the catalog; Ctrl+S writes them to the XMP sidecars.");
            }
            if widgets::section(ui, "Keyword List", |_| {}) {
                if self.lib.kw_counts.is_empty() {
                    widgets::dim_text(ui, "Keywords you add show up here.");
                }
                for (k, n) in &self.lib.kw_counts {
                    let on = self.filter.keyword.eq_ignore_ascii_case(k);
                    let resp = ui
                        .add(egui::Button::selectable(on, k.as_str()).shortcut_text(n.to_string()))
                        .on_hover_text("Click to show only photos with this keyword; right-click for more");
                    if resp.clicked() {
                        kw_cmd = Some((0, k.clone()));
                    }
                    resp.context_menu(|ui| {
                        if ui.button("Add to Selected Photos").clicked() {
                            kw_cmd = Some((1, k.clone()));
                            ui.close();
                        }
                        if ui.button("Remove from Selected Photos").clicked() {
                            kw_cmd = Some((2, k.clone()));
                            ui.close();
                        }
                        if ui.button("Delete Keyword").clicked() {
                            kw_cmd = Some((3, k.clone()));
                            ui.close();
                        }
                    });
                }
            }
        });
        for f in save {
            let v = self.meta_edit.as_ref().map(|m| m.fields.get(f).to_string()).unwrap_or_default();
            // Only when it changed for some selected photo (tabbing through fields saves nothing).
            if sel.iter().any(|id| self.lib.meta_of(*id, f) != v) {
                self.set_meta_field(&sel, f, &v);
            }
        }
        if let Some(k) = add_kw {
            self.add_keywords(&sel, &k);
        }
        if let Some(k) = remove_kw {
            self.remove_keywords(&sel, &[k]);
        }
        match kw_cmd {
            Some((0, k)) => {
                self.filter.keyword = if self.filter.keyword.eq_ignore_ascii_case(&k) { String::new() } else { k };
                self.filter_changed();
            }
            Some((1, k)) => self.add_keywords(&sel, &[k]),
            Some((2, k)) => self.remove_keywords(&sel, &[k]),
            Some((3, k)) => self.delete_keyword(&k),
            _ => {}
        }
        if let Some(a) = lib_act {
            let ctx = ui.ctx().clone();
            self.run_lib_action(&ctx, a);
        }
    }
}

pub(super) fn plural(n: usize) -> &'static str {
    if n == 1 { "" } else { "s" }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filter_text_roundtrip() {
        let f = LibraryFilter {
            text: "a;b=c%".into(),
            flag: FlagFilter::Picks,
            min_rating: 3,
            labels: 0b101,
            edited: 2,
            camera: "Sony ILCE-7M4".into(),
            lens: "FE 24-70".into(),
            keyword: "Beach".into(),
            iso: (100.0, 3200.0),
            focal: (0.0, 85.0),
        };
        assert_eq!(LibraryFilter::from_text(&f.to_text()), f);
        assert_eq!(LibraryFilter::default().to_text(), "");
        assert!(!LibraryFilter::from_text("").is_active());
    }

    #[test]
    fn keywords_split() {
        assert_eq!(split_keywords(" Beach, sun ,, beach; Tom "), vec!["Beach", "sun", "Tom"]);
    }

    #[test]
    fn groups_by_time() {
        let t = [(0, 100), (1, 101), (2, 103), (3, 200), (4, 0), (5, 300), (6, 301)];
        assert_eq!(time_groups(&t, 2), vec![vec![0, 1, 2], vec![5, 6]]);
        assert_eq!(time_groups(&t, 0), Vec::<Vec<usize>>::new());
    }

    #[test]
    fn time_format() {
        assert_eq!(fmt_time(0), "Unknown");
        assert_eq!(fmt_time(1_700_000_000), "2023-11-14 22:13:20");
    }
}
