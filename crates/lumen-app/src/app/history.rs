//! Undo / redo for every change to a photo's marks (stars, flag, colour label),
//! including batch changes like "Accept suggestion" which undo as one step.

use lumen_catalog::{ColorLabel, Flag};

use super::LumenApp;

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

#[derive(Debug, Clone)]
pub(super) struct Step {
    pub label: String,
    pub changes: Vec<Change>,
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
        self.redo.clear();
        self.undo.push(Step { label, changes });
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

impl LumenApp {
    pub(super) fn marks_at(&self, idx: usize) -> Marks {
        let r = &self.records[idx];
        Marks { rating: r.rating, flag: r.flag, color: r.color_label }
    }

    /// Writes marks to the catalog and the in-memory record.
    fn set_marks(&mut self, id: i64, m: Marks) -> Result<(), lumen_catalog::DbError> {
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
        let target = step.changes[0].id;
        let fallback = self.selected_pos().unwrap_or(0);
        self.selected = Some(target);
        self.rebuild_visible(fallback);
        self.scroll_to_selected = true;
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
    fn descriptions() {
        assert_eq!(describe(m(0, Flag::None), m(0, Flag::Pick), "a.ARW"), "Pick on a.ARW");
        assert_eq!(describe(m(0, Flag::None), m(3, Flag::None), "a.ARW"), "3 stars on a.ARW");
    }
}
