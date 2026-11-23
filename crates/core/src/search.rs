//! Regex search over a rope.
//!
//! Each search copies the searched text into a `String`, because the `regex`
//! crate needs contiguous input. That is linear in the size of the text.

use regex::{Regex, RegexBuilder};
use ropey::Rope;

/// Compiles a search pattern. A pattern without uppercase letters ignores
/// case. `^` and `$` match at line boundaries.
pub fn compile(pattern: &str) -> Result<Regex, String> {
    let ignore_case = !pattern.chars().any(char::is_uppercase);
    RegexBuilder::new(pattern).case_insensitive(ignore_case).multi_line(true).build().map_err(|error| match error {
        regex::Error::Syntax(message) => message.lines().last().unwrap_or("invalid pattern").trim().to_string(),
        other => other.to_string(),
    })
}

/// Every non-empty match within the chars `from..to`, as char ranges.
pub fn matches_in(rope: &Rope, regex: &Regex, from: usize, to: usize) -> Vec<(usize, usize)> {
    let slice = rope.slice(from..to);
    let haystack = slice.to_string();
    regex
        .find_iter(&haystack)
        .filter(|found| !found.is_empty())
        .map(|found| (from + slice.byte_to_char(found.start()), from + slice.byte_to_char(found.end())))
        .collect()
}

/// The first match that starts at or after `from`. With `wrap`, the search
/// continues from the top of the text.
pub fn next_match(rope: &Rope, regex: &Regex, from: usize, wrap: bool) -> Option<(usize, usize)> {
    let haystack = rope.to_string();
    let start = rope.char_to_byte(from.min(rope.len_chars()));
    let found = regex
        .find_iter(&haystack[start..])
        .find(|found| !found.is_empty())
        .map(|found| (start + found.start(), start + found.end()))
        .or_else(|| {
            wrap.then(|| {
                regex.find_iter(&haystack).find(|found| !found.is_empty()).map(|found| (found.start(), found.end()))
            })
            .flatten()
        })?;
    Some((rope.byte_to_char(found.0), rope.byte_to_char(found.1)))
}

/// The last match that starts before `before`. With `wrap`, the search
/// continues from the bottom of the text.
pub fn prev_match(rope: &Rope, regex: &Regex, before: usize, wrap: bool) -> Option<(usize, usize)> {
    let all = matches_in(rope, regex, 0, rope.len_chars());
    all.iter().rev().find(|(start, _)| *start < before).or_else(|| if wrap { all.last() } else { None }).copied()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_wraps_and_reports_char_ranges() {
        // "é" is two bytes, so byte and char offsets differ after it.
        let rope = Rope::from_str("é foo\nbar foo\n");
        let regex = compile("foo").unwrap();
        assert_eq!(next_match(&rope, &regex, 0, false), Some((2, 5)));
        assert_eq!(next_match(&rope, &regex, 3, false), Some((10, 13)));
        assert_eq!(next_match(&rope, &regex, 11, false), None);
        assert_eq!(next_match(&rope, &regex, 11, true), Some((2, 5)));
        assert_eq!(prev_match(&rope, &regex, 10, false), Some((2, 5)));
        assert_eq!(prev_match(&rope, &regex, 2, true), Some((10, 13)));
    }

    #[test]
    fn lowercase_patterns_ignore_case() {
        let rope = Rope::from_str("Foo foo");
        assert_eq!(matches_in(&rope, &compile("foo").unwrap(), 0, 7).len(), 2);
        assert_eq!(matches_in(&rope, &compile("Foo").unwrap(), 0, 7), vec![(0, 3)]);
        assert!(compile("(").is_err());
    }

    #[test]
    fn matches_in_a_range_stay_inside_it() {
        let rope = Rope::from_str("ab ab ab");
        assert_eq!(matches_in(&rope, &compile("ab").unwrap(), 2, 8), vec![(3, 5), (6, 8)]);
    }
}
