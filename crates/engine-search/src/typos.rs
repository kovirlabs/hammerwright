//! Typo tolerance: when a query finds nothing, its unknown words are
//! replaced by the nearest words of the published documents
//! (`engine_search_words`, migration 0006) and the search runs once more.
//!
//! A word is left as typed when it is quoted or excluded (`-word`), has a
//! digit or other punctuation than hyphens, is shorter than [`MIN_LETTERS`],
//! is written in Chinese characters or kana (another character is another
//! word there), has synonyms, or is found in some document.

use std::ops::Range;

use crate::synonyms;

/// Words of a query that are looked up; the ones after stay as typed.
pub const MAX_WORDS: usize = 5;
/// Near words read per word, those in the most documents first.
pub const MAX_CANDIDATES: i64 = 50;
/// Shorter words have too many neighbours to guess from.
const MIN_LETTERS: usize = 4;
/// From this length, a letter missing in one place and one too many in
/// another are accepted (two slips the index finds).
const LONG: usize = 8;

fn ideographic(c: char) -> bool {
    matches!(c, '\u{3040}'..='\u{30ff}' | '\u{3400}'..='\u{9fff}'
        | '\u{f900}'..='\u{faff}' | '\u{20000}'..='\u{3ffff}')
}

/// Where the words that may be corrected stand in a query.
pub fn words(query: &str) -> Vec<Range<usize>> {
    let mut out = Vec::new();
    for atom in synonyms::plain_words(query) {
        let text = &query[atom.clone()];
        let trimmed = text.trim_start_matches(|c: char| !c.is_alphanumeric());
        let mut at = atom.start + text.len() - trimmed.len();
        let trimmed = trimmed.trim_end_matches(|c: char| !c.is_alphanumeric());
        if !trimmed
            .chars()
            .all(|c| c == '-' || c.is_alphabetic() && !ideographic(c))
        {
            continue;
        }
        for part in trimmed.split('-') {
            if (MIN_LETTERS..=40).contains(&part.chars().count()) {
                out.push(at..at + part.len());
            }
            at += part.len() + 1;
        }
    }
    out.truncate(MAX_WORDS);
    out
}

/// Slips between two words: letters missing, added or wrong, and
/// neighbours swapped.
fn slips(a: &[char], b: &[char]) -> usize {
    let mut before = vec![0; b.len() + 1];
    let mut last: Vec<usize> = (0..=b.len()).collect();
    for i in 1..=a.len() {
        let mut row = vec![i; b.len() + 1];
        for j in 1..=b.len() {
            let wrong = usize::from(a[i - 1] != b[j - 1]);
            row[j] = (last[j] + 1).min(row[j - 1] + 1).min(last[j - 1] + wrong);
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                row[j] = row[j].min(before[j - 2] + 1);
            }
        }
        before = std::mem::replace(&mut last, row);
    }
    last[b.len()]
}

/// The best of the near words: the fewest slips, then the same first letter
/// (people rarely miss it), then the most documents.
pub fn best<'a>(
    typed: &str,
    candidates: impl IntoIterator<Item = (&'a str, i64)>,
) -> Option<&'a str> {
    let typed: Vec<char> = typed.to_lowercase().chars().collect();
    let most = if typed.len() >= LONG { 2 } else { 1 };
    candidates
        .into_iter()
        .filter_map(|(word, docs)| {
            let w: Vec<char> = word.chars().collect();
            let n = slips(&typed, &w);
            (1..=most)
                .contains(&n)
                .then(|| ((n, typed[0] != w[0], -docs, word), word))
        })
        .min_by(|a, b| a.0.cmp(&b.0))
        .map(|(_, word)| word)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(q: &str) -> Vec<&str> {
        words(q).into_iter().map(|r| &q[r]).collect()
    }

    #[test]
    fn only_plain_words_are_looked_up() {
        assert_eq!(read("Irn gaets, (forgd)"), ["gaets", "forgd"]);
        assert_eq!(
            read("\"wrougt iron\" -raling sm1th 1851 a.b.cdef o'neill"),
            [""; 0]
        );
        assert_eq!(
            read("wrougt-irno -not-this or żelazoo"),
            ["wrougt", "irno", "żelazoo"]
        );
        assert_eq!(read("锻造铁门工 \"open quote"), [""; 0]);
        assert_eq!(read("aaaa bbbb cccc dddd eeee ffff").len(), MAX_WORDS);
    }

    #[test]
    fn the_nearest_word_wins() {
        let list = [("torn", 90), ("iron", 3), ("ironed", 50), ("horn", 9)];
        assert_eq!(best("iorn", list), Some("iron"));
        assert_eq!(best("IRONN", list), Some("iron"));
        assert_eq!(best("gate", list), None);
        // Two slips only in long words.
        assert_eq!(best("blaksmithe", [("blacksmith", 1)]), Some("blacksmith"));
        assert_eq!(best("frgoe", [("forge", 1)]), None);
        // More documents first, between equals.
        assert_eq!(best("gatt", [("gate", 2), ("gats", 5)]), Some("gats"));
    }
}
