//! Cursor motions. Each takes a range and returns where it moves to.

use ropey::RopeSlice;

use crate::selection::Range;
use crate::text::{CharCategory, categorize, col_at, last_line, next_grapheme, pos_at_col, prev_grapheme};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Forward,
    Backward,
}

/// The last position a block cursor can be on: the final char of the text.
pub fn max_cursor(text: RopeSlice) -> usize {
    prev_grapheme(text, text.len_chars())
}

pub fn move_horizontally(text: RopeSlice, range: Range, direction: Direction, count: usize, extend: bool) -> Range {
    let mut pos = range.cursor(text);
    for _ in 0..count {
        pos = match direction {
            Direction::Forward => next_grapheme(text, pos),
            Direction::Backward => prev_grapheme(text, pos),
        };
    }
    range.put_cursor(text, pos.min(max_cursor(text)), extend)
}

/// Moves up or down by lines, keeping the display column the range started
/// its vertical run in.
pub fn move_vertically(
    text: RopeSlice,
    range: Range,
    direction: Direction,
    count: usize,
    extend: bool,
    tab_width: usize,
) -> Range {
    let pos = range.cursor(text);
    let line = text.char_to_line(pos);
    let col = range.goal_col.unwrap_or_else(|| col_at(text, pos, tab_width));
    let target = match direction {
        Direction::Forward => (line + count).min(last_line(text)),
        Direction::Backward => line.saturating_sub(count),
    };
    let new_pos = pos_at_col(text, target, col, tab_width);
    range.put_cursor(text, new_pos, extend).with_goal(Some(col))
}

fn is_space(category: CharCategory) -> bool {
    matches!(category, CharCategory::Whitespace | CharCategory::Eol)
}

/// Selects from the cursor to the start of the next word, including the
/// blanks before it.
pub fn next_word_start(text: RopeSlice, range: Range, count: usize, long: bool, extend: bool) -> Range {
    let len = text.len_chars();
    let category = |index: usize| categorize(text.char(index), long);
    let mut current = range;
    for _ in 0..count {
        let cursor = current.cursor(text);
        if cursor + 1 >= len {
            break;
        }
        // On the last char of a run, the motion starts from the next run.
        let mut start = if category(cursor) != category(cursor + 1) { cursor + 1 } else { cursor };
        while start < len && category(start) == CharCategory::Eol {
            start += 1;
        }
        if start >= len {
            break;
        }
        let mut head = start;
        let first = category(head);
        if first != CharCategory::Whitespace {
            while head < len && category(head) == first {
                head += 1;
            }
        }
        while head < len && category(head) == CharCategory::Whitespace {
            head += 1;
        }
        current =
            if extend { current.put_cursor(text, prev_grapheme(text, head), true) } else { Range::new(start, head) };
    }
    current
}

/// Selects from the cursor to the end of the next word.
pub fn next_word_end(text: RopeSlice, range: Range, count: usize, long: bool, extend: bool) -> Range {
    let len = text.len_chars();
    let category = |index: usize| categorize(text.char(index), long);
    let mut current = range;
    for _ in 0..count {
        let cursor = current.cursor(text);
        if cursor + 1 >= len {
            break;
        }
        let start = if category(cursor) != category(cursor + 1) { cursor + 1 } else { cursor };
        let mut head = start;
        while head < len && is_space(category(head)) {
            head += 1;
        }
        if head >= len {
            break;
        }
        let first = category(head);
        while head < len && category(head) == first {
            head += 1;
        }
        current =
            if extend { current.put_cursor(text, prev_grapheme(text, head), true) } else { Range::new(start, head) };
    }
    current
}

/// Selects from the cursor back to the start of the word before it.
pub fn prev_word_start(text: RopeSlice, range: Range, count: usize, long: bool, extend: bool) -> Range {
    let len = text.len_chars();
    let category = |index: usize| categorize(text.char(index), long);
    let mut current = range;
    for _ in 0..count {
        let cursor = current.cursor(text).min(len);
        if cursor == 0 {
            break;
        }
        // On the first char of a run, the motion covers the run before it.
        let anchor = if cursor >= len || category(cursor - 1) != category(cursor) {
            cursor
        } else {
            next_grapheme(text, cursor)
        };
        let mut head = anchor;
        while head > 0 && is_space(category(head - 1)) {
            head -= 1;
        }
        if head > 0 {
            let first = category(head - 1);
            while head > 0 && category(head - 1) == first {
                head -= 1;
            }
        }
        current = if extend { current.put_cursor(text, head, true) } else { Range::new(anchor, head) };
    }
    current
}

/// Selects from the cursor to the `count`th `ch` after or before it. Without
/// `inclusive`, the selection stops one char short of the match.
pub fn find_char(
    text: RopeSlice,
    range: Range,
    ch: char,
    direction: Direction,
    inclusive: bool,
    count: usize,
    extend: bool,
) -> Option<Range> {
    let len = text.len_chars();
    let cursor = range.cursor(text);
    let mut pos = cursor;
    for round in 0..count.max(1) {
        match direction {
            Direction::Forward => {
                let mut index = pos + 1;
                // Already right before a match: look for the one after it.
                if round == 0 && !inclusive && index < len && text.char(index) == ch {
                    index += 1;
                }
                while index < len && text.char(index) != ch {
                    index += 1;
                }
                if index >= len {
                    return None;
                }
                pos = index;
            }
            Direction::Backward => {
                let mut index = pos.checked_sub(1)?;
                if round == 0 && !inclusive && text.char(index) == ch {
                    index = index.checked_sub(1)?;
                }
                while text.char(index) != ch {
                    index = index.checked_sub(1)?;
                }
                pos = index;
            }
        }
    }
    let target = match (inclusive, direction) {
        (true, _) => pos,
        (false, Direction::Forward) => pos - 1,
        (false, Direction::Backward) => pos + 1,
    };
    let base = if extend { range } else { Range::point(cursor) };
    Some(base.put_cursor(text, target, true))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ropey::Rope;

    fn selected(text: RopeSlice, range: Range) -> String {
        text.slice(range.from()..range.to()).to_string()
    }

    #[test]
    fn word_motions_select_what_they_cross() {
        let rope = Rope::from_str("hello world, foo\n");
        let text = rope.slice(..);
        let start = Range::new(0, 1);

        let first = next_word_start(text, start, 1, false, false);
        assert_eq!(selected(text, first), "hello ");
        let second = next_word_start(text, first, 1, false, false);
        assert_eq!(selected(text, second), "world");
        // Punctuation is its own word; a WORD runs to the next blank.
        assert_eq!(selected(text, next_word_start(text, first, 1, true, false)), "world, ");

        assert_eq!(selected(text, next_word_end(text, start, 1, false, false)), "hello");
        // From the last char of a word, `e` takes the blank and the next word.
        assert_eq!(selected(text, next_word_end(text, Range::new(4, 5), 1, false, false)), " world");

        // From inside a word, `b` selects back to its start, cursor included.
        let back = prev_word_start(text, Range::new(8, 9), 1, false, false);
        assert_eq!(selected(text, back), "wor");
        assert_eq!(back.head, 6);
        // From a word's first char, `b` selects the word before it.
        assert_eq!(selected(text, prev_word_start(text, Range::new(6, 7), 1, false, false)), "hello ");
    }

    #[test]
    fn word_motion_in_extend_mode_keeps_the_anchor() {
        let rope = Rope::from_str("one two three");
        let text = rope.slice(..);
        let range = next_word_start(text, Range::new(0, 1), 2, false, true);
        assert_eq!(selected(text, range), "one two ");
    }

    #[test]
    fn vertical_motion_returns_to_its_column() {
        let rope = Rope::from_str("long line here\nab\nanother long one\n");
        let text = rope.slice(..);
        let start = Range::new(10, 11);
        let down = move_vertically(text, start, Direction::Forward, 1, false, 4);
        // The short line clamps the cursor to its line break.
        assert_eq!(down.cursor(text), 17);
        let down_again = move_vertically(text, down, Direction::Forward, 1, false, 4);
        assert_eq!(col_at(text, down_again.cursor(text), 4), 10);
        // The trailing break is not a line to move onto.
        let bottom = move_vertically(text, down_again, Direction::Forward, 5, false, 4);
        assert_eq!(text.char_to_line(bottom.cursor(text)), 2);
    }

    #[test]
    fn horizontal_motion_stops_at_the_last_char() {
        let rope = Rope::from_str("ab");
        let text = rope.slice(..);
        let range = move_horizontally(text, Range::new(0, 1), Direction::Forward, 10, false);
        assert_eq!(range.cursor(text), 1);
    }

    #[test]
    fn find_char_selects_to_or_before_the_match() {
        let rope = Rope::from_str("a(b)c(d)");
        let text = rope.slice(..);
        let start = Range::new(0, 1);
        let to = find_char(text, start, '(', Direction::Forward, true, 2, false).unwrap();
        assert_eq!(selected(text, to), "a(b)c(");
        let till = find_char(text, start, ')', Direction::Forward, false, 1, false).unwrap();
        assert_eq!(selected(text, till), "a(b");
        // Repeating `t` from right before a match finds the next one.
        let again = find_char(text, till, ')', Direction::Forward, false, 1, false).unwrap();
        assert_eq!(selected(text, again), "b)c(d");
        let back = find_char(text, Range::new(7, 8), '(', Direction::Backward, true, 1, false).unwrap();
        assert_eq!(selected(text, back), "(d)");
        assert!(find_char(text, start, 'z', Direction::Forward, true, 1, false).is_none());
    }
}
