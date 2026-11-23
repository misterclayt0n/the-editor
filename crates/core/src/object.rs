//! Text objects: words, bracket pairs, and quotes around a position.

use ropey::RopeSlice;

use crate::text::categorize;

/// How far a bracket search looks before giving up.
const MAX_SCAN: usize = 200_000;

const PAIRS: [(char, char); 4] = [('(', ')'), ('[', ']'), ('{', '}'), ('<', '>')];

/// The opening and closing char of the pair `ch` belongs to. A char that is
/// not a bracket pairs with itself, as quotes do.
pub fn pair_for(ch: char) -> (char, char) {
    PAIRS.iter().copied().find(|(open, close)| ch == *open || ch == *close).unwrap_or((ch, ch))
}

/// The run of same-category chars around `pos`, as a char range.
pub fn word_at(text: RopeSlice, pos: usize, long: bool) -> (usize, usize) {
    let len = text.len_chars();
    if pos >= len {
        return (len, len);
    }
    let category = categorize(text.char(pos), long);
    let mut from = pos;
    while from > 0 && categorize(text.char(from - 1), long) == category {
        from -= 1;
    }
    let mut to = pos + 1;
    while to < len && categorize(text.char(to), long) == category {
        to += 1;
    }
    (from, to)
}

fn scan_forward(text: RopeSlice, from: usize, open: char, close: char) -> Option<usize> {
    let mut depth = 0usize;
    let end = text.len_chars().min(from + MAX_SCAN);
    for index in from..end {
        let ch = text.char(index);
        if ch == open {
            depth += 1;
        } else if ch == close {
            if depth == 0 {
                return Some(index);
            }
            depth -= 1;
        }
    }
    None
}

fn scan_backward(text: RopeSlice, before: usize, open: char, close: char) -> Option<usize> {
    let mut depth = 0usize;
    let start = before.saturating_sub(MAX_SCAN);
    for index in (start..before).rev() {
        let ch = text.char(index);
        if ch == close {
            depth += 1;
        } else if ch == open {
            if depth == 0 {
                return Some(index);
            }
            depth -= 1;
        }
    }
    None
}

/// The bracket that matches the one at `pos`, if `pos` is on a bracket.
pub fn matching_bracket(text: RopeSlice, pos: usize) -> Option<usize> {
    if pos >= text.len_chars() {
        return None;
    }
    let ch = text.char(pos);
    let (open, close) = PAIRS.iter().copied().find(|(open, close)| ch == *open || ch == *close)?;
    if ch == open { scan_forward(text, pos + 1, open, close) } else { scan_backward(text, pos, open, close) }
}

/// The positions of the `open` and `close` chars that enclose `pos`. A
/// position on either char counts as inside. Quotes are searched for on the
/// position's line only.
pub fn surrounding_pair(text: RopeSlice, pos: usize, open: char, close: char) -> Option<(usize, usize)> {
    let len = text.len_chars();
    if pos >= len {
        return None;
    }
    if open == close {
        let line = text.char_to_line(pos);
        let start = text.line_to_char(line);
        let end = start + text.line(line).len_chars();
        let quotes: Vec<usize> = (start..end).filter(|index| text.char(*index) == open).collect();
        return quotes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| (pair[0], pair[1]))
            .find(|(first, second)| *first <= pos && pos <= *second);
    }
    let ch = text.char(pos);
    if ch == open {
        return Some((pos, scan_forward(text, pos + 1, open, close)?));
    }
    if ch == close {
        return Some((scan_backward(text, pos, open, close)?, pos));
    }
    let start = scan_backward(text, pos, open, close)?;
    Some((start, scan_forward(text, pos, open, close)?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ropey::Rope;

    #[test]
    fn brackets_match_across_nesting() {
        let rope = Rope::from_str("f(a, (b), c) + [x]");
        let text = rope.slice(..);
        assert_eq!(matching_bracket(text, 1), Some(11));
        assert_eq!(matching_bracket(text, 11), Some(1));
        assert_eq!(matching_bracket(text, 5), Some(7));
        assert_eq!(matching_bracket(text, 0), None);
    }

    #[test]
    fn surrounding_pair_finds_the_innermost_enclosing_pair() {
        let rope = Rope::from_str("f(a, (b), c) \"q r\" x");
        let text = rope.slice(..);
        assert_eq!(surrounding_pair(text, 6, '(', ')'), Some((5, 7)));
        assert_eq!(surrounding_pair(text, 9, '(', ')'), Some((1, 11)));
        assert_eq!(surrounding_pair(text, 1, '(', ')'), Some((1, 11)));
        assert_eq!(surrounding_pair(text, 15, '"', '"'), Some((13, 17)));
        assert_eq!(surrounding_pair(text, 19, '"', '"'), None);
        assert_eq!(surrounding_pair(text, 13, '{', '}'), None);
    }

    #[test]
    fn word_at_selects_one_category_run() {
        let rope = Rope::from_str("foo.bar baz");
        let text = rope.slice(..);
        assert_eq!(word_at(text, 1, false), (0, 3));
        assert_eq!(word_at(text, 1, true), (0, 7));
        assert_eq!(word_at(text, 3, false), (3, 4));
    }
}
