//! Fuzzy matching for pickers.

/// How well a query matched a candidate, and which chars matched.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Match {
    pub score: i64,
    /// Char indices into the candidate, ascending.
    pub positions: Vec<usize>,
}

fn is_boundary(chars: &[char], index: usize) -> bool {
    if index == 0 {
        return true;
    }
    let previous = chars[index - 1];
    matches!(previous, '/' | '\\' | '_' | '-' | '.' | ' ' | ':')
        || (previous.is_lowercase() && chars[index].is_uppercase())
}

fn eq(a: char, b: char, ignore_case: bool) -> bool {
    if ignore_case { a.to_lowercase().eq(b.to_lowercase()) } else { a == b }
}

/// Matches `term` as a contiguous run, preferring runs at word starts.
fn substring(chars: &[char], term: &[char], ignore_case: bool, basename: usize) -> Option<Match> {
    let mut best: Option<Match> = None;
    for start in 0..=chars.len().checked_sub(term.len())? {
        if !term.iter().enumerate().all(|(offset, ch)| eq(chars[start + offset], *ch, ignore_case)) {
            continue;
        }
        let mut score = 100 + 24 * term.len() as i64;
        if is_boundary(chars, start) {
            score += 40;
        }
        if start >= basename {
            score += 30;
        }
        if best.as_ref().is_none_or(|current| score > current.score) {
            best = Some(Match { score, positions: (start..start + term.len()).collect() });
        }
    }
    best
}

/// Matches the chars of `term` in order, starting the scan at `from`.
fn subsequence(chars: &[char], term: &[char], ignore_case: bool, from: usize) -> Option<Match> {
    let mut positions = Vec::with_capacity(term.len());
    let mut score = 0i64;
    let mut index = from;
    for ch in term {
        while index < chars.len() && !eq(chars[index], *ch, ignore_case) {
            index += 1;
        }
        if index >= chars.len() {
            return None;
        }
        score += 16;
        if is_boundary(chars, index) {
            score += 10;
        }
        match positions.last() {
            Some(last) if last + 1 == index => score += 8,
            Some(last) => score -= ((index - last - 1) as i64).min(4),
            None => {}
        }
        positions.push(index);
        index += 1;
    }
    Some(Match { score, positions })
}

fn match_term(chars: &[char], term: &[char], basename: usize) -> Option<Match> {
    let ignore_case = !term.iter().any(|ch| ch.is_uppercase());
    if let Some(found) = substring(chars, term, ignore_case, basename) {
        return Some(found);
    }
    let in_name = subsequence(chars, term, ignore_case, basename).map(|mut found| {
        found.score += 20;
        found
    });
    let anywhere = subsequence(chars, term, ignore_case, 0);
    match (in_name, anywhere) {
        (Some(a), Some(b)) => Some(if a.score >= b.score { a } else { b }),
        (a, b) => a.or(b),
    }
}

/// Scores `candidate` against `query`. The query's words must all match, in
/// any order. A word without uppercase letters ignores case. An empty query
/// matches everything with score 0.
pub fn fuzzy_match(query: &str, candidate: &str) -> Option<Match> {
    let chars: Vec<char> = candidate.chars().collect();
    let basename = chars.iter().rposition(|ch| *ch == '/').map_or(0, |slash| slash + 1);
    let mut total = Match { score: 0, positions: Vec::new() };
    for word in query.split_whitespace() {
        let term: Vec<char> = word.chars().collect();
        let found = match_term(&chars, &term, basename)?;
        total.score += found.score;
        total.positions.extend(found.positions);
    }
    if !total.positions.is_empty() {
        // Among equal matches, the shorter candidate is the closer one.
        total.score -= (chars.len() as i64) / 8;
        total.positions.sort_unstable();
        total.positions.dedup();
    }
    Some(total)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rank<'a>(query: &str, candidates: &[&'a str]) -> Vec<&'a str> {
        let mut scored: Vec<(i64, &str)> = candidates
            .iter()
            .filter_map(|candidate| fuzzy_match(query, candidate).map(|found| (found.score, *candidate)))
            .collect();
        scored.sort_by_key(|(score, _)| -score);
        scored.into_iter().map(|(_, candidate)| candidate).collect()
    }

    #[test]
    fn file_name_matches_outrank_directory_matches() {
        let ranked = rank("main", &["src/maintenance/notes.txt", "src/main.rs", "domain/x.rs"]);
        assert_eq!(ranked[0], "src/main.rs");
        assert_eq!(ranked.len(), 3);
    }

    #[test]
    fn subsequences_match_and_report_positions() {
        let found = fuzzy_match("srv", "crates/editor/src/server.rs").unwrap();
        assert_eq!(found.positions, vec![18, 20, 21]);
        assert!(fuzzy_match("xyz", "src/server.rs").is_none());
    }

    #[test]
    fn every_word_must_match_and_case_is_smart() {
        assert!(fuzzy_match("core sel", "crates/core/src/selection.rs").is_some());
        assert!(fuzzy_match("core zzz", "crates/core/src/selection.rs").is_none());
        assert!(fuzzy_match("readme", "README.md").is_some());
        assert!(fuzzy_match("Readme", "README.md").is_none());
        assert_eq!(fuzzy_match("", "anything").unwrap().score, 0);
    }
}
