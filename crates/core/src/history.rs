//! Linear undo and redo.

use crate::selection::Selection;
use crate::transaction::ChangeSet;

/// One undo step: the changes it made, in order, each with its inverse.
#[derive(Clone, Debug)]
pub struct Revision {
    pub steps: Vec<(ChangeSet, ChangeSet)>,
    /// The selection before the first change, restored by undo.
    pub before: Selection,
    /// The selection after the last change, restored by redo.
    pub after: Selection,
}

#[derive(Debug, Default)]
pub struct History {
    undo: Vec<Revision>,
    redo: Vec<Revision>,
    /// A revision still collecting changes, such as one stay in insert mode.
    open: Option<Revision>,
    /// The undo depth at the last save, or `None` if that state is gone.
    saved_depth: Option<usize>,
}

impl History {
    pub fn new() -> Self {
        Self { saved_depth: Some(0), ..Self::default() }
    }

    /// Records a change that was just applied. With `group`, it joins the
    /// open revision, so that one undo reverts everything since
    /// [`History::commit`] was last called.
    pub fn record(
        &mut self,
        forward: ChangeSet,
        inverse: ChangeSet,
        before: &Selection,
        after: &Selection,
        group: bool,
    ) {
        if !self.redo.is_empty() {
            self.redo.clear();
            // The saved state was only reachable through redo.
            if self.saved_depth.is_some_and(|depth| depth > self.undo.len()) {
                self.saved_depth = None;
            }
        }
        if group {
            match &mut self.open {
                Some(revision) => {
                    revision.steps.push((forward, inverse));
                    revision.after = after.clone();
                }
                None => {
                    self.open = Some(Revision {
                        steps: vec![(forward, inverse)],
                        before: before.clone(),
                        after: after.clone(),
                    });
                }
            }
        } else {
            self.commit();
            self.undo.push(Revision { steps: vec![(forward, inverse)], before: before.clone(), after: after.clone() });
        }
    }

    /// Closes the open revision, making it one undo step.
    pub fn commit(&mut self) {
        if let Some(revision) = self.open.take() {
            self.undo.push(revision);
        }
    }

    /// Takes the newest revision to undo. Apply its inverses last to first.
    pub fn undo(&mut self) -> Option<Revision> {
        self.commit();
        let revision = self.undo.pop()?;
        self.redo.push(revision.clone());
        Some(revision)
    }

    /// Takes the revision to redo. Apply its forward changes first to last.
    pub fn redo(&mut self) -> Option<Revision> {
        self.commit();
        let revision = self.redo.pop()?;
        self.undo.push(revision.clone());
        Some(revision)
    }

    pub fn mark_saved(&mut self) {
        self.commit();
        self.saved_depth = Some(self.undo.len());
    }

    pub fn is_modified(&self) -> bool {
        self.open.is_some() || self.saved_depth != Some(self.undo.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transaction::Change;
    use ropey::Rope;

    fn edit(rope: &mut Rope, history: &mut History, change: Change, group: bool) {
        let forward = ChangeSet::new(vec![change]);
        let inverse = forward.invert(rope);
        forward.apply(rope);
        let selection = Selection::point(0);
        history.record(forward, inverse, &selection, &selection, group);
    }

    fn undo(rope: &mut Rope, history: &mut History) -> bool {
        let Some(revision) = history.undo() else { return false };
        for (_, inverse) in revision.steps.iter().rev() {
            inverse.apply(rope);
        }
        true
    }

    #[test]
    fn grouped_changes_undo_together() {
        let mut rope = Rope::from_str("");
        let mut history = History::new();
        edit(&mut rope, &mut history, Change::insert(0, "a"), true);
        edit(&mut rope, &mut history, Change::insert(1, "b"), true);
        history.commit();
        edit(&mut rope, &mut history, Change::insert(2, "c"), false);
        assert_eq!(rope.to_string(), "abc");

        assert!(undo(&mut rope, &mut history));
        assert_eq!(rope.to_string(), "ab");
        assert!(undo(&mut rope, &mut history));
        assert_eq!(rope.to_string(), "");
        assert!(!undo(&mut rope, &mut history));
    }

    #[test]
    fn modified_tracks_the_saved_revision() {
        let mut rope = Rope::from_str("");
        let mut history = History::new();
        assert!(!history.is_modified());
        edit(&mut rope, &mut history, Change::insert(0, "a"), false);
        assert!(history.is_modified());
        history.mark_saved();
        assert!(!history.is_modified());

        // Undoing past the save is a modification; redoing returns to it.
        undo(&mut rope, &mut history);
        assert!(history.is_modified());
        history.redo();
        assert!(!history.is_modified());

        // A new edit after undo drops the saved state for good.
        undo(&mut rope, &mut history);
        edit(&mut rope, &mut history, Change::insert(0, "b"), false);
        undo(&mut rope, &mut history);
        assert!(history.is_modified());
    }
}
