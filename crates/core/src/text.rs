//! Grapheme, line, and display-column helpers over a rope.

use ropey::RopeSlice;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

/// Chars read around a position to find a grapheme boundary. Clusters longer
/// than this are split, which only affects how far one cursor step moves.
const GRAPHEME_WINDOW: usize = 32;

/// The char index after the grapheme that starts at `pos`.
pub fn next_grapheme(text: RopeSlice, pos: usize) -> usize {
    let len = text.len_chars();
    if pos >= len {
        return len;
    }
    let end = (pos + GRAPHEME_WINDOW).min(len);
    let window = text.slice(pos..end).to_string();
    match window.graphemes(true).next() {
        Some(grapheme) => pos + grapheme.chars().count(),
        None => len,
    }
}

/// The char index where the grapheme that ends at `pos` starts.
pub fn prev_grapheme(text: RopeSlice, pos: usize) -> usize {
    let pos = pos.min(text.len_chars());
    if pos == 0 {
        return 0;
    }
    let start = pos.saturating_sub(GRAPHEME_WINDOW);
    let window = text.slice(start..pos).to_string();
    match window.graphemes(true).next_back() {
        Some(grapheme) => pos - grapheme.chars().count(),
        None => 0,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CharCategory {
    Whitespace,
    Eol,
    Word,
    Punctuation,
}

/// Classifies a char for word motions. With `long_word`, punctuation counts
/// as part of a word, so a WORD is any run of non-blank chars.
pub fn categorize(ch: char, long_word: bool) -> CharCategory {
    if ch == '\n' || ch == '\r' {
        CharCategory::Eol
    } else if ch.is_whitespace() {
        CharCategory::Whitespace
    } else if ch.is_alphanumeric() || ch == '_' || long_word {
        CharCategory::Word
    } else {
        CharCategory::Punctuation
    }
}

pub fn is_blank(ch: char) -> bool {
    ch.is_whitespace()
}

/// The index of the last line a cursor can be on. A trailing line break ends
/// the last line; it does not start another one.
pub fn last_line(text: RopeSlice) -> usize {
    let lines = text.len_lines();
    let len = text.len_chars();
    if lines > 1 && len > 0 && text.char(len - 1) == '\n' { lines - 2 } else { lines - 1 }
}

/// The number of lines to show a person.
pub fn line_count(text: RopeSlice) -> usize {
    last_line(text) + 1
}

pub fn line_start(text: RopeSlice, line: usize) -> usize {
    text.line_to_char(line.min(text.len_lines() - 1))
}

/// The char index of the line's line break, or of the end of the text for a
/// last line without one.
pub fn line_end(text: RopeSlice, line: usize) -> usize {
    let line = line.min(text.len_lines() - 1);
    let start = text.line_to_char(line);
    let slice = text.line(line);
    let mut len = slice.len_chars();
    if len > 0 && slice.char(len - 1) == '\n' {
        len -= 1;
        if len > 0 && slice.char(len - 1) == '\r' {
            len -= 1;
        }
    }
    start + len
}

/// The char index after the line's line break: the start of the next line.
pub fn line_end_with_break(text: RopeSlice, line: usize) -> usize {
    let line = line.min(text.len_lines() - 1);
    text.line_to_char(line) + text.line(line).len_chars()
}

/// The first char of the line that is not a space or tab, or the line's end
/// if it is blank.
pub fn first_non_blank(text: RopeSlice, line: usize) -> usize {
    let start = line_start(text, line);
    let end = line_end(text, line);
    let mut pos = start;
    while pos < end && matches!(text.char(pos), ' ' | '\t') {
        pos += 1;
    }
    pos
}

/// The line's leading spaces and tabs.
pub fn indent_of(text: RopeSlice, line: usize) -> String {
    let start = line_start(text, line);
    text.slice(start..first_non_blank(text, line)).to_string()
}

/// Cells a grapheme takes on screen when it starts at display column `col`.
pub fn grapheme_width(grapheme: &str, col: usize, tab_width: usize) -> usize {
    if grapheme == "\t" {
        tab_width - (col % tab_width)
    } else if grapheme.starts_with(['\n', '\r']) {
        1
    } else {
        UnicodeWidthStr::width(grapheme).max(1)
    }
}

/// The display column of `pos` within its line.
pub fn col_at(text: RopeSlice, pos: usize, tab_width: usize) -> usize {
    let pos = pos.min(text.len_chars());
    let line = text.char_to_line(pos);
    let start = text.line_to_char(line);
    let prefix = text.slice(start..pos).to_string();
    let mut col = 0;
    for grapheme in prefix.graphemes(true) {
        col += grapheme_width(grapheme, col, tab_width);
    }
    col
}

/// The char index on `line` of the grapheme that covers display column
/// `col`. A column past the end of the line gives the line's end.
pub fn pos_at_col(text: RopeSlice, line: usize, col: usize, tab_width: usize) -> usize {
    let start = line_start(text, line);
    let end = line_end(text, line);
    let content = text.slice(start..end).to_string();
    let mut pos = start;
    let mut at = 0;
    for grapheme in content.graphemes(true) {
        let width = grapheme_width(grapheme, at, tab_width);
        if at + width > col {
            return pos;
        }
        at += width;
        pos += grapheme.chars().count();
    }
    end
}

#[cfg(test)]
mod tests {
    use super::*;
    use ropey::Rope;

    #[test]
    fn grapheme_steps_cover_whole_clusters() {
        // "e" + combining acute, then a CRLF line break.
        let rope = Rope::from_str("e\u{301}x\r\ny");
        let text = rope.slice(..);
        assert_eq!(next_grapheme(text, 0), 2);
        assert_eq!(next_grapheme(text, 3), 5);
        assert_eq!(prev_grapheme(text, 5), 3);
        assert_eq!(prev_grapheme(text, 2), 0);
        assert_eq!(next_grapheme(text, 6), 6);
    }

    #[test]
    fn last_line_ignores_the_trailing_break() {
        assert_eq!(last_line(Rope::from_str("a\nb\n").slice(..)), 1);
        assert_eq!(last_line(Rope::from_str("a\nb").slice(..)), 1);
        assert_eq!(last_line(Rope::from_str("").slice(..)), 0);
        assert_eq!(last_line(Rope::from_str("\n").slice(..)), 0);
    }

    #[test]
    fn only_a_line_feed_ends_a_line() {
        // Other tools count lines by LF alone; `path:LINE` must agree with them.
        let rope = Rope::from_str("a\rb\u{2028}c\u{c}d\u{85}e\nf\n");
        assert_eq!(line_count(rope.slice(..)), 2);
        assert_eq!(line_start(rope.slice(..), 1), 10);
    }

    #[test]
    fn line_end_excludes_the_break() {
        let rope = Rope::from_str("ab\r\ncd\nef");
        let text = rope.slice(..);
        assert_eq!(line_end(text, 0), 2);
        assert_eq!(line_end_with_break(text, 0), 4);
        assert_eq!(line_end(text, 1), 6);
        assert_eq!(line_end(text, 2), 9);
    }

    #[test]
    fn columns_account_for_tabs_and_wide_chars() {
        let rope = Rope::from_str("\ta界b\n");
        let text = rope.slice(..);
        // Tab fills to column 4, "a" is 1 wide, "界" is 2 wide.
        assert_eq!(col_at(text, 1, 4), 4);
        assert_eq!(col_at(text, 3, 4), 7);
        assert_eq!(pos_at_col(text, 0, 2, 4), 0);
        assert_eq!(pos_at_col(text, 0, 6, 4), 2);
        assert_eq!(pos_at_col(text, 0, 7, 4), 3);
        assert_eq!(pos_at_col(text, 0, 99, 4), 4);
    }
}
