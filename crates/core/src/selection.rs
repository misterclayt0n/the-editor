//! Selections: one or more ranges, each with an anchor and a moving head.
//!
//! A range covers the chars `from()..to()`. In normal mode every range is at
//! least one grapheme wide, and the block cursor is drawn on the grapheme
//! before `head` when the range points forward. In insert mode ranges are
//! empty points and text goes in at `head`.

use ropey::RopeSlice;

use crate::text::{next_grapheme, prev_grapheme};
use crate::transaction::{Assoc, ChangeSet};

#[derive(Clone, Copy, Debug)]
pub struct Range {
    pub anchor: usize,
    pub head: usize,
    /// The display column vertical movement tries to return to.
    pub goal_col: Option<usize>,
}

impl PartialEq for Range {
    fn eq(&self, other: &Self) -> bool {
        self.anchor == other.anchor && self.head == other.head
    }
}

impl Eq for Range {}

impl Range {
    pub fn new(anchor: usize, head: usize) -> Self {
        Self { anchor, head, goal_col: None }
    }

    pub fn point(pos: usize) -> Self {
        Self::new(pos, pos)
    }

    pub fn from(&self) -> usize {
        self.anchor.min(self.head)
    }

    pub fn to(&self) -> usize {
        self.anchor.max(self.head)
    }

    pub fn len(&self) -> usize {
        self.to() - self.from()
    }

    pub fn is_empty(&self) -> bool {
        self.anchor == self.head
    }

    pub fn is_forward(&self) -> bool {
        self.head >= self.anchor
    }

    pub fn flip(&self) -> Self {
        Self::new(self.head, self.anchor)
    }

    pub fn with_goal(mut self, goal_col: Option<usize>) -> Self {
        self.goal_col = goal_col;
        self
    }

    /// The char the block cursor is on.
    pub fn cursor(&self, text: RopeSlice) -> usize {
        if self.head > self.anchor { prev_grapheme(text, self.head) } else { self.head }
    }

    /// Moves the block cursor onto the char at `pos`. With `extend` the
    /// anchor stays, and the range keeps covering the char it started on.
    pub fn put_cursor(&self, text: RopeSlice, pos: usize, extend: bool) -> Self {
        if !extend {
            return Self::point(pos);
        }
        let anchor = if self.head >= self.anchor && pos < self.anchor {
            next_grapheme(text, self.anchor)
        } else if self.head < self.anchor && pos >= self.anchor {
            prev_grapheme(text, self.anchor)
        } else {
            self.anchor
        };
        if anchor <= pos { Self::new(anchor, next_grapheme(text, pos)) } else { Self::new(anchor, pos) }
    }

    /// Widens an empty range to cover the grapheme at its position.
    pub fn min_width_1(&self, text: RopeSlice) -> Self {
        if self.is_empty() {
            Self { anchor: self.anchor, head: next_grapheme(text, self.head), goal_col: self.goal_col }
        } else {
            *self
        }
    }

    /// The first and last line the range touches. A range that ends right
    /// after a line break does not touch the following line.
    pub fn lines(&self, text: RopeSlice) -> (usize, usize) {
        let len = text.len_chars();
        let first = text.char_to_line(self.from().min(len));
        let end = if self.is_empty() { self.to() } else { self.to() - 1 };
        let last = text.char_to_line(end.min(len)).max(first);
        (first, last)
    }

    pub fn contains(&self, pos: usize) -> bool {
        self.from() <= pos && pos < self.to()
    }

    /// Where the range is after `changes`. Text inserted at either edge of a
    /// range stays outside it.
    pub fn map(&self, changes: &ChangeSet) -> Self {
        if self.is_empty() {
            return Self::point(changes.map_pos(self.head, Assoc::After));
        }
        let from = changes.map_pos(self.from(), Assoc::After);
        let to = changes.map_pos(self.to(), Assoc::Before).max(from);
        if self.is_forward() { Self::new(from, to) } else { Self::new(to, from) }
    }
}

/// A non-empty set of ranges, sorted by position, with none overlapping.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Selection {
    ranges: Vec<Range>,
    primary: usize,
}

impl Selection {
    pub fn single(anchor: usize, head: usize) -> Self {
        Self { ranges: vec![Range::new(anchor, head)], primary: 0 }
    }

    pub fn point(pos: usize) -> Self {
        Self::single(pos, pos)
    }

    /// Sorts the ranges and merges the ones that overlap. `primary` is an
    /// index into `ranges` as given.
    pub fn new(ranges: Vec<Range>, primary: usize) -> Self {
        assert!(!ranges.is_empty(), "a selection needs at least one range");
        let primary = primary.min(ranges.len() - 1);
        let mut indexed: Vec<(usize, Range)> = ranges.into_iter().enumerate().collect();
        indexed.sort_by_key(|(_, range)| (range.from(), range.to()));

        let mut merged: Vec<Range> = Vec::with_capacity(indexed.len());
        let mut new_primary = 0;
        for (index, range) in indexed {
            let overlaps = merged.last().is_some_and(|last: &Range| {
                last.to() > range.from() || (last.from() == range.from() && last.to() == range.to())
            });
            if overlaps {
                let last = merged.last_mut().expect("overlap implies a previous range");
                let (from, to) = (last.from(), last.to().max(range.to()));
                *last = if last.is_forward() { Range::new(from, to) } else { Range::new(to, from) };
            } else {
                merged.push(range);
            }
            if index == primary {
                new_primary = merged.len() - 1;
            }
        }
        Self { ranges: merged, primary: new_primary }
    }

    pub fn ranges(&self) -> &[Range] {
        &self.ranges
    }

    pub fn len(&self) -> usize {
        self.ranges.len()
    }

    pub fn is_empty(&self) -> bool {
        false
    }

    pub fn primary(&self) -> Range {
        self.ranges[self.primary]
    }

    pub fn primary_index(&self) -> usize {
        self.primary
    }

    pub fn with_primary(mut self, index: usize) -> Self {
        self.primary = index.min(self.ranges.len() - 1);
        self
    }

    /// Applies `f` to every range, then merges overlaps.
    pub fn transform(&self, mut f: impl FnMut(Range) -> Range) -> Self {
        Self::new(self.ranges.iter().map(|range| f(*range)).collect(), self.primary)
    }

    pub fn map(&self, changes: &ChangeSet) -> Self {
        self.transform(|range| range.map(changes))
    }

    pub fn min_width_1(&self, text: RopeSlice) -> Self {
        self.transform(|range| range.min_width_1(text))
    }

    /// Clamps every range to the text, for after the text got shorter.
    pub fn clamp(&self, len: usize) -> Self {
        self.transform(|range| Range::new(range.anchor.min(len), range.head.min(len)).with_goal(range.goal_col))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transaction::Change;
    use ropey::Rope;

    #[test]
    fn cursor_is_the_last_char_of_a_forward_range() {
        let rope = Rope::from_str("hello");
        let text = rope.slice(..);
        assert_eq!(Range::new(0, 3).cursor(text), 2);
        assert_eq!(Range::new(3, 0).cursor(text), 0);
        assert_eq!(Range::point(2).cursor(text), 2);
    }

    #[test]
    fn extending_backward_keeps_the_starting_char() {
        let rope = Rope::from_str("hello");
        let text = rope.slice(..);
        // The cursor is on "l" (index 2). Extending left to "e" must still
        // cover "l", so the anchor moves past it.
        let range = Range::new(2, 3).put_cursor(text, 1, true);
        assert_eq!(range, Range::new(3, 1));
        // Extending back across the anchor to the right restores it.
        assert_eq!(range.put_cursor(text, 4, true), Range::new(2, 5));
    }

    #[test]
    fn overlapping_ranges_merge_and_keep_the_primary() {
        let selection = Selection::new(vec![Range::new(5, 9), Range::new(0, 2), Range::new(8, 12)], 2);
        assert_eq!(selection.ranges(), &[Range::new(0, 2), Range::new(5, 12)]);
        assert_eq!(selection.primary(), Range::new(5, 12));
        // Touching ranges stay separate.
        let touching = Selection::new(vec![Range::new(0, 2), Range::new(2, 4)], 0);
        assert_eq!(touching.len(), 2);
    }

    #[test]
    fn inserting_at_a_range_edge_does_not_grow_it() {
        let range = Range::new(2, 5);
        let before = ChangeSet::new(vec![Change::insert(2, "xx")]);
        assert_eq!(range.map(&before), Range::new(4, 7));
        let after = ChangeSet::new(vec![Change::insert(5, "xx")]);
        assert_eq!(range.map(&after), Range::new(2, 5));
        // A point follows text typed at it.
        assert_eq!(Range::point(2).map(&before), Range::point(4));
    }

    #[test]
    fn a_range_ending_after_a_break_stays_on_its_line() {
        let rope = Rope::from_str("ab\ncd\n");
        let text = rope.slice(..);
        assert_eq!(Range::new(0, 3).lines(text), (0, 0));
        assert_eq!(Range::new(0, 4).lines(text), (0, 1));
        assert_eq!(Range::point(3).lines(text), (1, 1));
    }
}
