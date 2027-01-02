//! Synonyms (`[search.synonyms]`), applied to the query and never to the
//! index, so a changed list needs no reindex.
//!
//! A visitor's query is read the way `websearch_to_tsquery` reads it
//! (`"phrases"`, `or`, `-word`), and each plain word or run of words the list
//! knows becomes `(word | synonym | 'a longer synonym')` in a `to_tsquery`
//! text. Every operand is quoted there, so PostgreSQL stems it with the
//! page's configuration exactly as `websearch_to_tsquery` would. A quoted
//! phrase means those words, and `-word` excludes that word: neither is
//! expanded. A query no synonym applies to is not rewritten at all.

use std::collections::{BTreeMap, HashMap};

use anyhow::{Result, bail};
use rust_stemmers::Stemmer;

use crate::snippet::Language;

/// Entries per language.
pub const MAX_ENTRIES: usize = 1000;
/// Words or phrases in one entry.
pub const MAX_TERMS: usize = 20;
/// Words in one term, and its length in characters.
pub const MAX_WORDS: usize = 4;
pub const MAX_CHARS: usize = 60;
/// Synonyms added to one query; words after that stay as they were typed.
pub const MAX_ADDED: usize = 32;

/// One entry, parsed: each of `from` also finds each of `to`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub from: Vec<String>,
    pub to: Vec<String>,
}

fn terms(side: &str, entry: &str) -> Result<Vec<String>> {
    let out: Vec<String> = side
        .split(',')
        .map(|t| t.split_whitespace().collect::<Vec<_>>().join(" "))
        .collect();
    for t in &out {
        if !t.split(' ').all(|w| w.chars().any(char::is_alphanumeric))
            || t.chars().any(|c| c.is_control() || c == '"')
        {
            bail!("synonyms `{entry}`: words separated by commas, without quotes");
        }
        if t.split(' ').count() > MAX_WORDS || t.chars().count() > MAX_CHARS {
            bail!("synonyms `{entry}`: `{t}` is over {MAX_WORDS} words or {MAX_CHARS} characters");
        }
    }
    Ok(out)
}

/// `sofa, couch, settee` (each finds the others) or
/// `laptop => notebook, ultrabook` (one way).
pub fn parse(entry: &str) -> Result<Entry> {
    let e = match entry.split_once("=>") {
        Some((a, b)) => Entry {
            from: terms(a, entry)?,
            to: terms(b, entry)?,
        },
        None => {
            let all = terms(entry, entry)?;
            if all.len() < 2 {
                bail!("synonyms `{entry}`: one word alone has no synonym");
            }
            Entry {
                from: all.clone(),
                to: all,
            }
        }
    };
    if e.from.len().max(e.to.len()) > MAX_TERMS {
        bail!("synonyms `{entry}`: over {MAX_TERMS} words or phrases");
    }
    Ok(e)
}

/// Check every list of the configuration.
pub fn check(lists: &BTreeMap<String, Vec<String>>) -> Result<()> {
    for (lang, list) in lists {
        if list.len() > MAX_ENTRIES {
            bail!("synonyms of `{lang}`: over {MAX_ENTRIES} entries");
        }
        for e in list {
            parse(e)?;
        }
    }
    Ok(())
}

/// The synonyms of one language, by the stems of the words that have them.
pub struct Synonyms {
    language: Option<Language>,
    map: HashMap<String, Vec<String>>,
}

impl Synonyms {
    /// `language`: how the words are stemmed to recognise them (`sofas`
    /// has the synonyms of `sofa`); `None` compares them as written.
    pub fn new(language: Option<Language>, list: &[String]) -> Result<Synonyms> {
        let mut s = Synonyms {
            language,
            map: HashMap::new(),
        };
        let stemmer = s.stemmer();
        for e in list {
            let e = parse(e)?;
            for from in &e.from {
                let key = phrase_key(stemmer.as_ref(), from);
                let known = s.map.entry(key.clone()).or_default();
                for to in &e.to {
                    if phrase_key(stemmer.as_ref(), to) != key && !known.contains(to) {
                        known.push(to.clone());
                    }
                }
            }
        }
        Ok(s)
    }

    fn stemmer(&self) -> Option<Stemmer> {
        match self.language {
            Some(Language::Snowball(a)) => Some(Stemmer::create(a)),
            _ => None,
        }
    }

    /// Whether a word alone has synonyms.
    pub(crate) fn knows(&self, word: &str) -> bool {
        self.map.contains_key(&key(self.stemmer().as_ref(), word))
    }

    /// The query with its synonyms, as `to_tsquery` text; `None` when none
    /// applies.
    pub fn expand(&self, query: &str) -> Option<String> {
        let stemmer = self.stemmer();
        let mut left = MAX_ADDED;
        let groups: Vec<String> = read(query)
            .iter()
            .map(|g| self.group(g, stemmer.as_ref(), &mut left))
            .collect();
        (left < MAX_ADDED).then(|| groups.join(" | "))
    }

    fn group(&self, atoms: &[Atom], stemmer: Option<&Stemmer>, left: &mut usize) -> String {
        let keys: Vec<Option<String>> = atoms
            .iter()
            .map(|a| (a.plain()).then(|| key(stemmer, &a.text)))
            .collect();
        let mut out = Vec::new();
        let mut i = 0;
        'atoms: while i < atoms.len() {
            // The longest run of plain words the list knows.
            for n in (1..=MAX_WORDS.min(atoms.len() - i)).rev() {
                let Some(run) = keys[i..i + n].iter().cloned().collect::<Option<Vec<_>>>() else {
                    continue;
                };
                let Some(to) = self.map.get(&run.join(" ")) else {
                    continue;
                };
                let to = &to[..to.len().min(*left)];
                if to.is_empty() {
                    continue;
                }
                *left -= to.len();
                let typed: Vec<String> = atoms[i..i + n].iter().map(Atom::operand).collect();
                let also: Vec<String> = to.iter().map(|t| quoted(t)).collect();
                out.push(format!("({} | {})", typed.join(" & "), also.join(" | ")));
                i += n;
                continue 'atoms;
            }
            out.push(atoms[i].operand());
            i += 1;
        }
        out.join(" & ")
    }
}

/// A word as the list knows it: no punctuation around it, lower case,
/// stemmed.
fn key(stemmer: Option<&Stemmer>, word: &str) -> String {
    let w = word
        .trim_matches(|c: char| !c.is_alphanumeric())
        .to_lowercase();
    match stemmer {
        Some(s) => s.stem(&w).into_owned(),
        None => w,
    }
}

fn phrase_key(stemmer: Option<&Stemmer>, term: &str) -> String {
    let words: Vec<String> = term.split(' ').map(|w| key(stemmer, w)).collect();
    words.join(" ")
}

/// A quoted `to_tsquery` operand: nothing in it is syntax.
fn quoted(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('\'');
    for c in s.chars() {
        if matches!(c, '\'' | '\\') {
            out.push(c);
        }
        out.push(c);
    }
    out.push('\'');
    out
}

/// A word or a quoted phrase of a query.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Atom {
    /// Where its text starts in the query.
    at: usize,
    text: String,
    phrase: bool,
    not: bool,
}

impl Atom {
    fn plain(&self) -> bool {
        !self.phrase && !self.not
    }

    fn operand(&self) -> String {
        format!("{}{}", if self.not { "!" } else { "" }, quoted(&self.text))
    }
}

/// Characters that end a word for `websearch_to_tsquery` and are skipped
/// before one.
fn skipped(c: char) -> bool {
    c.is_whitespace() || matches!(c, '!' | '&' | '|' | '(' | ')' | '<' | ':')
}

/// Whether an `or` between two operands starts `rest`.
fn or_here(rest: &str) -> bool {
    let b = rest.as_bytes();
    b.len() > 2
        && b[..2].eq_ignore_ascii_case(b"or")
        && !rest[2..].starts_with(|c: char| c == '-' || c == '_' || c.is_alphanumeric())
        && rest[2..].chars().any(|c| !skipped(c))
}

/// A query as `websearch_to_tsquery` reads it: groups joined by `or`, of
/// words and phrases that must all match.
fn read(query: &str) -> Vec<Vec<Atom>> {
    let mut groups = vec![Vec::new()];
    let mut rest = query;
    let mut not = false;
    loop {
        rest = rest.trim_start_matches(skipped);
        let last = groups.last_mut().expect("one group");
        if !not && !last.is_empty() && or_here(rest) {
            groups.push(Vec::new());
            rest = &rest[2..];
            continue;
        }
        let Some(first) = rest.chars().next() else {
            break;
        };
        if first == '-' {
            not = !not;
            rest = &rest[1..];
            continue;
        }
        let (text, phrase, after) = if first == '"' {
            let inner = &rest[1..];
            match inner.find('"') {
                Some(e) => (&inner[..e], true, &inner[e + 1..]),
                None => (inner, true, ""),
            }
        } else {
            let e = rest
                .find(|c: char| skipped(c) || c == '"')
                .unwrap_or(rest.len());
            (&rest[..e], false, &rest[e..])
        };
        if !text.trim().is_empty() {
            last.push(Atom {
                at: text.as_ptr() as usize - query.as_ptr() as usize,
                text: text.to_string(),
                phrase,
                not,
            });
        }
        not = false;
        rest = after;
    }
    groups.retain(|g| !g.is_empty());
    groups
}

/// Where the words of a query stand that are neither quoted nor excluded.
pub(crate) fn plain_words(query: &str) -> Vec<std::ops::Range<usize>> {
    read(query)
        .iter()
        .flatten()
        .filter(|a| a.plain())
        .map(|a| a.at..a.at + a.text.len())
        .collect()
}

/// A query rewritten without any synonym, for comparing the reading above
/// with PostgreSQL's own (tests).
#[doc(hidden)]
pub fn rewritten(query: &str) -> String {
    let groups: Vec<String> = read(query)
        .iter()
        .map(|g| {
            let atoms: Vec<String> = g.iter().map(Atom::operand).collect();
            atoms.join(" & ")
        })
        .collect();
    groups.join(" | ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn english(list: &[&str]) -> Synonyms {
        let list: Vec<String> = list.iter().map(|s| s.to_string()).collect();
        Synonyms::new(Language::for_config("english"), &list).unwrap()
    }

    #[test]
    fn both_ways_one_way_and_phrases() {
        let s = english(&["sofa, couch", "laptop => notebook", "nyc, new york"]);
        let e = |q: &str| s.expand(q);
        assert_eq!(e("red sofas").unwrap(), "'red' & ('sofas' | 'couch')");
        assert_eq!(e("couch").unwrap(), "('couch' | 'sofa')");
        assert_eq!(e("laptop").unwrap(), "('laptop' | 'notebook')");
        assert_eq!(e("notebook"), None, "one way");
        assert_eq!(
            e("New York hotel").unwrap(),
            "('New' & 'York' | 'nyc') & 'hotel'"
        );
        assert_eq!(e("nyc").unwrap(), "('nyc' | 'new york')");
        assert_eq!(e("bed or sofa").unwrap(), "'bed' | ('sofa' | 'couch')");
    }

    #[test]
    fn quotes_and_exclusions_are_left_alone() {
        let s = english(&["sofa, couch"]);
        for q in ["\"sofa\"", "-sofa bed", "\"red sofa\" bed", "bed", "", "-"] {
            assert_eq!(s.expand(q), None, "{q}");
        }
        assert_eq!(
            s.expand("sofa -couch \"it's\"").unwrap(),
            "('sofa' | 'couch') & !'couch' & 'it''s'"
        );
    }

    #[test]
    fn the_expansion_is_limited() {
        let long: Vec<String> = (0..MAX_TERMS).map(|i| format!("w{i}")).collect();
        let s = english(&[&long.join(", ")]);
        let q = s.expand(&long.join(" ")).unwrap();
        // What was typed stays whole; at most MAX_ADDED words are added.
        assert_eq!(q.matches('\'').count() / 2, MAX_TERMS + MAX_ADDED, "{q}");
    }

    #[test]
    fn entries_are_checked() {
        for bad in [
            "sofa",
            "",
            "a,,b",
            "a => ",
            "=> a",
            "a, \"b\"",
            "a, b c d e f",
            "-, a",
        ] {
            assert!(parse(bad).is_err(), "{bad:?}");
        }
        let many = (0..=MAX_TERMS).map(|i| format!("w{i}")).collect::<Vec<_>>();
        assert!(parse(&many.join(",")).is_err());
        let lists = |n: usize| BTreeMap::from([("en".to_string(), vec!["a, b".to_string(); n])]);
        assert!(check(&lists(MAX_ENTRIES)).is_ok());
        assert!(check(&lists(MAX_ENTRIES + 1)).is_err());
    }
}
