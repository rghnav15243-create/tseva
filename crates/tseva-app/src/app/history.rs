//! Undo / redo for every change to a photo's marks (stars, flag, colour label),
//! including batch changes like "Accept suggestion" which undo as one step, and for
//! library changes: keywords, title / caption / IPTC fields, collection membership and
//! capture time.

use std::collections::HashSet;

use tseva_catalog::{ColorLabel, Flag, MetaField};

use super::TsevaApp;

/// How many steps are kept.
const MAX_STEPS: usize = 500;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Marks {
    pub rating: u8,
    pub flag: Flag,
    pub color: ColorLabel,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Change {
    pub id: i64,
    pub before: Marks,
    pub after: Marks,
}

/// A library change of one photo or collection, with what it was before and after.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum LibChange {
    Keywords { id: i64, before: Vec<String>, after: Vec<String> },
    Meta { id: i64, field: MetaField, before: String, after: String },
    /// Photos put into (`added`) and taken out of (`removed`) collection `id`.
    Collection { id: i64, added: Vec<i64>, removed: Vec<i64> },
    CaptureTime { id: i64, before: i64, after: i64 },
}

impl LibChange {
    fn is_noop(&self) -> bool {
        match self {
            LibChange::Keywords { before, after, .. } => {
                let set = |v: &Vec<String>| v.iter().map(|k| k.to_lowercase()).collect::<HashSet<_>>();
                set(before) == set(after)
            }
            LibChange::Meta { before, after, .. } => before == after,
            LibChange::Collection { added, removed, .. } => added.is_empty() && removed.is_empty(),
            LibChange::CaptureTime { before, after, .. } => before == after,
        }
    }

    /// The photo to show after undoing or redoing this.
    fn photo(&self) -> Option<i64> {
        match self {
            LibChange::Keywords { id, .. } | LibChange::Meta { id, .. } | LibChange::CaptureTime { id, .. } => Some(*id),
            LibChange::Collection { added, removed, .. } => added.first().or(removed.first()).copied(),
        }
    }
}

#[derive(Debug, Clone)]
pub(super) struct Step {
    pub label: String,
    pub changes: Vec<Change>,
    pub lib: Vec<LibChange>,
}

#[derive(Default)]
pub(super) struct History {
    undo: Vec<Step>,
    redo: Vec<Step>,
}

impl History {
    /// Records a new step. Steps that change nothing are ignored. A new edit clears redo.
    pub fn push(&mut self, label: String, changes: Vec<Change>) {
        let changes: Vec<Change> = changes.into_iter().filter(|c| c.before != c.after).collect();
        if changes.is_empty() {
            return;
        }
        self.push_step(Step { label, changes, lib: Vec::new() });
    }

    /// Records a library step (keywords, metadata, collections, capture time).
    pub fn push_lib(&mut self, label: String, lib: Vec<LibChange>) {
        let lib: Vec<LibChange> = lib.into_iter().filter(|c| !c.is_noop()).collect();
        if lib.is_empty() {
            return;
        }
        self.push_step(Step { label, changes: Vec::new(), lib });
    }

    fn push_step(&mut self, step: Step) {
        self.redo.clear();
        self.undo.push(step);
        if self.undo.len() > MAX_STEPS {
            self.undo.remove(0);
        }
    }

    pub fn take_undo(&mut self) -> Option<Step> {
        let s = self.undo.pop()?;
        self.redo.push(s.clone());
        Some(s)
    }

    pub fn take_redo(&mut self) -> Option<Step> {
        let s = self.redo.pop()?;
        self.undo.push(s.clone());
        Some(s)
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    pub fn next_undo_label(&self) -> Option<&str> {
        self.undo.last().map(|s| s.label.as_str())
    }

    pub fn next_redo_label(&self) -> Option<&str> {
        self.redo.last().map(|s| s.label.as_str())
    }

    pub fn clear(&mut self) {
        self.undo.clear();
        self.redo.clear();
    }
}

/// Short description of a change, e.g. "3 stars on DSC0001.ARW".
pub(super) fn describe(before: Marks, after: Marks, name: &str) -> String {
    let what = if before.flag != after.flag {
        match after.flag {
            Flag::Pick => "Pick".to_string(),
            Flag::Rejected => "Reject".to_string(),
            Flag::None => "Unflag".to_string(),
        }
    } else if before.rating != after.rating {
        match after.rating {
            0 => "Clear stars".to_string(),
            1 => "1 star".to_string(),
            n => format!("{n} stars"),
        }
    } else {
        match after.color {
            ColorLabel::None => "Clear colour label".to_string(),
            c => format!("{c:?} label"),
        }
    };
    format!("{what} on {name}")
}

impl TsevaApp {
    pub(super) fn marks_at(&self, idx: usize) -> Marks {
        let r = &self.records[idx];
        Marks { rating: r.rating, flag: r.flag, color: r.color_label }
    }

    /// Writes marks to the catalog and the in-memory record.
    fn set_marks(&mut self, id: i64, m: Marks) -> Result<(), tseva_catalog::DbError> {
        let Some(idx) = self.records.iter().position(|r| r.id == id) else { return Ok(()) };
        let cur = self.marks_at(idx);
        if cur.rating != m.rating {
            self.catalog.set_rating(id, m.rating)?;
        }
        if cur.flag != m.flag {
            self.catalog.set_flag(id, m.flag)?;
        }
        if cur.color != m.color {
            self.catalog.set_color_label(id, m.color)?;
        }
        let r = &mut self.records[idx];
        r.rating = m.rating;
        r.flag = m.flag;
        r.color_label = m.color;
        Ok(())
    }

    pub(super) fn undo(&mut self) {
        match self.history.take_undo() {
            Some(step) => {
                self.restore(&step, true);
                self.status = format!("Undid: {}", step.label);
            }
            None => self.status = "Nothing to undo".into(),
        }
    }

    pub(super) fn redo(&mut self) {
        match self.history.take_redo() {
            Some(step) => {
                self.restore(&step, false);
                self.status = format!("Redid: {}", step.label);
            }
            None => self.status = "Nothing to redo".into(),
        }
    }

    /// Puts every photo in `step` back to its before (undo) or after (redo) marks,
    /// then selects and shows the photo that changed.
    fn restore(&mut self, step: &super::history::Step, undo: bool) {
        for c in &step.changes {
            if let Err(e) = self.set_marks(c.id, if undo { c.before } else { c.after }) {
                self.status = format!("Could not save: {e}");
                return;
            }
        }
        if !step.lib.is_empty() {
            if let Err(e) = self.restore_lib(&step.lib, undo) {
                self.status = format!("Could not save: {e}");
                return;
            }
        }
        let Some(target) = step.changes.first().map(|c| c.id).or_else(|| step.lib.iter().find_map(|c| c.photo())) else { return };
        let fallback = self.selected_pos().unwrap_or(0);
        self.selected = Some(target);
        self.rebuild_visible(fallback);
        self.scroll_to_selected = true;
    }

    /// Puts library changes back (in reverse order for undo) and refreshes what's in memory.
    fn restore_lib(&mut self, changes: &[LibChange], undo: bool) -> Result<(), tseva_catalog::DbError> {
        let (mut keywords, mut collections, mut times) = (false, false, false);
        let ordered: Vec<&LibChange> = if undo { changes.iter().rev().collect() } else { changes.iter().collect() };
        for c in ordered {
            match c {
                LibChange::Keywords { id, before, after } => {
                    let want = if undo { before } else { after };
                    let have = self.lib.keywords.get(id).cloned().unwrap_or_default();
                    let lower = |v: &Vec<String>| v.iter().map(|k| k.to_lowercase()).collect::<HashSet<_>>();
                    let (want_l, have_l) = (lower(want), lower(&have));
                    let add: Vec<String> = want.iter().filter(|k| !have_l.contains(&k.to_lowercase())).cloned().collect();
                    let remove: Vec<String> = have.iter().filter(|k| !want_l.contains(&k.to_lowercase())).cloned().collect();
                    self.catalog.add_keywords(&[*id], &add)?;
                    self.catalog.remove_keywords(&[*id], &remove)?;
                    // Keep the in-memory list current for the next change in this step.
                    self.lib.keywords.insert(*id, want.clone());
                    keywords = true;
                }
                LibChange::Meta { id, field, before, after } => {
                    let v = if undo { before } else { after };
                    self.catalog.set_meta_field(&[*id], *field, v)?;
                    self.lib.meta.entry(*id).or_default().set(*field, v.clone());
                    self.meta_edit = None;
                    self.lib.search_dirty = true;
                }
                LibChange::Collection { id, added, removed } => {
                    let (put_in, take_out) = if undo { (removed, added) } else { (added, removed) };
                    self.catalog.add_to_collection(*id, put_in)?;
                    self.catalog.remove_from_collection(*id, take_out)?;
                    collections = true;
                }
                LibChange::CaptureTime { id, before, after } => {
                    self.catalog.set_capture_times(&[(*id, if undo { *before } else { *after })])?;
                    times = true;
                }
            }
        }
        if keywords {
            self.lib.reload_keywords(&self.catalog);
        }
        if collections {
            self.after_collection_change();
        }
        if times {
            let pos = self.selected_pos().unwrap_or(0);
            self.reload_records_keep(pos);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(rating: u8, flag: Flag) -> Marks {
        Marks { rating, flag, color: ColorLabel::None }
    }

    #[test]
    fn undo_redo_cycle() {
        let mut h = History::default();
        h.push("a".into(), vec![Change { id: 1, before: m(0, Flag::None), after: m(3, Flag::None) }]);
        h.push("b".into(), vec![Change { id: 1, before: m(3, Flag::None), after: m(3, Flag::Pick) }]);
        assert_eq!(h.take_undo().unwrap().label, "b");
        assert_eq!(h.take_undo().unwrap().label, "a");
        assert!(h.take_undo().is_none());
        assert_eq!(h.take_redo().unwrap().label, "a");
        // A new edit after undo drops the redo branch.
        h.push("c".into(), vec![Change { id: 2, before: m(0, Flag::None), after: m(1, Flag::None) }]);
        assert!(!h.can_redo());
        assert_eq!(h.next_undo_label(), Some("c"));
    }

    #[test]
    fn no_op_steps_are_ignored() {
        let mut h = History::default();
        h.push("same".into(), vec![Change { id: 1, before: m(2, Flag::None), after: m(2, Flag::None) }]);
        assert!(!h.can_undo());
    }

    #[test]
    fn history_is_capped() {
        let mut h = History::default();
        for i in 0..(MAX_STEPS + 10) {
            h.push(i.to_string(), vec![Change { id: 1, before: m(0, Flag::None), after: m(1, Flag::None) }]);
        }
        let mut n = 0;
        while h.take_undo().is_some() {
            n += 1;
        }
        assert_eq!(n, MAX_STEPS);
    }

    #[test]
    fn library_steps() {
        let mut h = History::default();
        // Same keywords in another order or case, unchanged fields, empty collection changes: nothing.
        h.push_lib(
            "noop".into(),
            vec![
                LibChange::Keywords { id: 1, before: vec!["a".into(), "B".into()], after: vec!["b".into(), "a".into()] },
                LibChange::Meta { id: 1, field: MetaField::City, before: "x".into(), after: "x".into() },
                LibChange::Collection { id: 3, added: vec![], removed: vec![] },
                LibChange::CaptureTime { id: 1, before: 5, after: 5 },
            ],
        );
        assert!(!h.can_undo());
        h.push_lib("kw".into(), vec![LibChange::Keywords { id: 1, before: vec![], after: vec!["a".into()] }, LibChange::Collection { id: 3, added: vec![], removed: vec![] }]);
        let s = h.take_undo().unwrap();
        assert_eq!((s.label.as_str(), s.lib.len(), s.changes.len()), ("kw", 1, 0));
        assert_eq!(s.lib[0].photo(), Some(1));
        assert_eq!(LibChange::Collection { id: 3, added: vec![], removed: vec![7] }.photo(), Some(7));
    }

    #[test]
    fn descriptions() {
        assert_eq!(describe(m(0, Flag::None), m(0, Flag::Pick), "a.ARW"), "Pick on a.ARW");
        assert_eq!(describe(m(0, Flag::None), m(3, Flag::None), "a.ARW"), "3 stars on a.ARW");
    }
}
