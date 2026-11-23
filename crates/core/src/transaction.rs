//! Changes to a text, and how positions move across them.

use ropey::Rope;

/// Replaces the chars `from..to` with `text`. An insertion has `from == to`,
/// and a deletion has an empty `text`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    pub from: usize,
    pub to: usize,
    pub text: String,
}

impl Change {
    pub fn new(from: usize, to: usize, text: impl Into<String>) -> Self {
        Self { from, to, text: text.into() }
    }

    pub fn insert(at: usize, text: impl Into<String>) -> Self {
        Self::new(at, at, text)
    }

    pub fn delete(from: usize, to: usize) -> Self {
        Self::new(from, to, "")
    }

    fn inserted(&self) -> usize {
        self.text.chars().count()
    }

    fn deleted(&self) -> usize {
        self.to - self.from
    }
}

/// Which side of an insertion a position at the insertion point ends up on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Assoc {
    Before,
    After,
}

/// Changes to one text, all in the coordinates of the text before any of
/// them is applied. They are sorted and do not overlap.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ChangeSet {
    changes: Vec<Change>,
    /// For each change, how far the changes before it move the text after
    /// them. This lets a position be mapped without visiting every change,
    /// which matters when there is a change per cursor and many cursors.
    shifts: Vec<isize>,
}

impl ChangeSet {
    /// Builds a change set. Changes that do nothing are dropped, and a change
    /// that overlaps an earlier one is clipped to start where that one ends.
    pub fn new(mut changes: Vec<Change>) -> Self {
        changes.retain(|change| change.from != change.to || !change.text.is_empty());
        changes.sort_by_key(|change| (change.from, change.to));
        let mut end = 0;
        for change in &mut changes {
            change.from = change.from.max(end);
            change.to = change.to.max(change.from);
            end = change.to;
        }
        changes.retain(|change| change.from != change.to || !change.text.is_empty());
        Self::from_sorted(changes)
    }

    fn from_sorted(changes: Vec<Change>) -> Self {
        let mut shift = 0;
        let shifts = changes
            .iter()
            .map(|change| {
                let before = shift;
                shift += change.inserted() as isize - change.deleted() as isize;
                before
            })
            .collect();
        Self { changes, shifts }
    }

    pub fn changes(&self) -> &[Change] {
        &self.changes
    }

    pub fn is_empty(&self) -> bool {
        self.changes.is_empty()
    }

    /// Applies the changes to `rope`. Positions past the end are clamped.
    pub fn apply(&self, rope: &mut Rope) {
        for change in self.changes.iter().rev() {
            let len = rope.len_chars();
            let from = change.from.min(len);
            let to = change.to.min(len);
            if from < to {
                rope.remove(from..to);
            }
            if !change.text.is_empty() {
                rope.insert(from, &change.text);
            }
        }
    }

    /// The change set that undoes this one. `original` is the text this one
    /// applies to.
    pub fn invert(&self, original: &Rope) -> ChangeSet {
        let mut delta: isize = 0;
        let mut inverse = Vec::with_capacity(self.changes.len());
        for change in &self.changes {
            let from = (change.from as isize + delta) as usize;
            inverse.push(Change {
                from,
                to: from + change.inserted(),
                text: original.slice(change.from..change.to).to_string(),
            });
            delta += change.inserted() as isize - change.deleted() as isize;
        }
        ChangeSet::from_sorted(inverse)
    }

    /// Where a position in the old text is in the new text.
    ///
    /// A position inside replaced text moves to the start of the replacement
    /// with [`Assoc::Before`] and to its end with [`Assoc::After`]. `assoc`
    /// also decides the side for a position exactly at an insertion.
    pub fn map_pos(&self, pos: usize, assoc: Assoc) -> usize {
        // Changes that end before `pos` only shift it; skip them at once.
        let first = self.changes.partition_point(|change| change.to < pos);
        let mut delta = match self.shifts.get(first) {
            Some(shift) => *shift,
            None => self
                .shifts
                .last()
                .zip(self.changes.last())
                .map_or(0, |(shift, change)| shift + change.inserted() as isize - change.deleted() as isize),
        };
        let shift = |pos: usize, delta: isize| (pos as isize + delta) as usize;
        for change in &self.changes[first..] {
            if pos < change.from {
                break;
            }
            let net = change.inserted() as isize - change.deleted() as isize;
            if pos > change.to {
                delta += net;
                continue;
            }
            if change.from == change.to {
                // An insertion exactly at `pos`.
                if assoc == Assoc::Before {
                    return shift(pos, delta);
                }
                delta += net;
                continue;
            }
            if pos == change.to {
                // Right after the replaced text: stay after the replacement.
                delta += net;
                continue;
            }
            if pos == change.from {
                return shift(pos, delta);
            }
            return match assoc {
                Assoc::Before => shift(change.from, delta),
                Assoc::After => shift(change.from, delta) + change.inserted(),
            };
        }
        shift(pos, delta)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn apply(text: &str, changes: Vec<Change>) -> (String, ChangeSet) {
        let mut rope = Rope::from_str(text);
        let set = ChangeSet::new(changes);
        set.apply(&mut rope);
        (rope.to_string(), set)
    }

    #[test]
    fn applies_several_changes_in_old_coordinates() {
        let (text, _) =
            apply("hello world", vec![Change::delete(0, 6), Change::insert(11, "!"), Change::new(6, 7, "W")]);
        assert_eq!(text, "World!");
    }

    #[test]
    fn inverse_restores_the_original() {
        let original = Rope::from_str("one two three");
        let set = ChangeSet::new(vec![Change::new(0, 3, "1"), Change::insert(4, "and "), Change::delete(7, 13)]);
        let inverse = set.invert(&original);
        let mut rope = original.clone();
        set.apply(&mut rope);
        assert_eq!(rope.to_string(), "1 and two");
        inverse.apply(&mut rope);
        assert_eq!(rope.to_string(), "one two three");
    }

    #[test]
    fn positions_follow_the_text_they_are_next_to() {
        // "ab|cd" with "XY" inserted at 2.
        let insert = ChangeSet::new(vec![Change::insert(2, "XY")]);
        assert_eq!(insert.map_pos(1, Assoc::After), 1);
        assert_eq!(insert.map_pos(2, Assoc::Before), 2);
        assert_eq!(insert.map_pos(2, Assoc::After), 4);
        assert_eq!(insert.map_pos(3, Assoc::Before), 5);

        // "a[bcd]e" replaced by "Z".
        let replace = ChangeSet::new(vec![Change::new(1, 4, "Z")]);
        assert_eq!(replace.map_pos(1, Assoc::After), 1);
        assert_eq!(replace.map_pos(2, Assoc::Before), 1);
        assert_eq!(replace.map_pos(2, Assoc::After), 2);
        assert_eq!(replace.map_pos(4, Assoc::Before), 2);
        assert_eq!(replace.map_pos(5, Assoc::Before), 3);
    }

    /// `map_pos` as a plain walk over every change, to check the fast one.
    fn map_pos_by_walking(set: &ChangeSet, pos: usize, assoc: Assoc) -> usize {
        let mut delta: isize = 0;
        let shift = |pos: usize, delta: isize| (pos as isize + delta) as usize;
        for change in set.changes() {
            let net = change.inserted() as isize - change.deleted() as isize;
            if pos < change.from {
                break;
            } else if pos > change.to || (pos == change.to && change.from < change.to) {
                delta += net;
            } else if change.from == change.to {
                if assoc == Assoc::Before {
                    break;
                }
                delta += net;
            } else if pos == change.from {
                break;
            } else {
                return shift(change.from, delta) + if assoc == Assoc::After { change.inserted() } else { 0 };
            }
        }
        shift(pos, delta)
    }

    #[test]
    fn positions_map_across_many_changes() {
        // A deletion, an insertion, and a replacement that touch each other,
        // then changes further along, so positions sit on every kind of edge.
        let set = ChangeSet::new(vec![
            Change::delete(2, 4),
            Change::insert(4, "INS"),
            Change::new(4, 6, "r"),
            Change::insert(9, "x"),
            Change::insert(9, "y"),
            Change::new(12, 15, "longer"),
            Change::delete(20, 21),
        ]);
        let mut rope = Rope::from_str("abcdefghijklmnopqrstuvwxyz");
        set.apply(&mut rope);
        assert_eq!(rope.to_string(), "abINSrghixyjkllongerpqrstvwxyz");

        // Worked out by hand from the two texts above.
        assert_eq!(set.map_pos(1, Assoc::After), 1);
        assert_eq!(set.map_pos(3, Assoc::After), 2);
        assert_eq!(set.map_pos(4, Assoc::Before), 2);
        assert_eq!(set.map_pos(5, Assoc::Before), 5);
        assert_eq!(set.map_pos(5, Assoc::After), 6);
        assert_eq!(set.map_pos(6, Assoc::Before), 6);
        assert_eq!(set.map_pos(9, Assoc::Before), 9);
        assert_eq!(set.map_pos(9, Assoc::After), 11);
        assert_eq!(set.map_pos(10, Assoc::Before), 12);
        assert_eq!(set.map_pos(15, Assoc::Before), 20);
        assert_eq!(set.map_pos(21, Assoc::Before), 25);
        assert_eq!(set.map_pos(26, Assoc::After), 30);
        for pos in 0..=27 {
            for assoc in [Assoc::Before, Assoc::After] {
                assert_eq!(set.map_pos(pos, assoc), map_pos_by_walking(&set, pos, assoc), "position {pos} {assoc:?}");
            }
        }
    }

    #[test]
    fn overlapping_changes_are_clipped() {
        let (text, set) = apply("abcdef", vec![Change::delete(0, 4), Change::delete(2, 5)]);
        assert_eq!(text, "f");
        assert_eq!(set.changes().len(), 2);
    }
}
