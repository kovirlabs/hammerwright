//! Message catalogues in Fluent syntax (<https://projectfluent.org>), the
//! subset the engine needs, parsed once into patterns that format with one
//! binary search and no allocation beyond the result.
//!
//! Supported (DECISIONS.md, "Internationalisation"):
//!
//! * messages (`id = text`), terms (`-brand = Hammerwright`) and attributes
//!   (`.title = ...`, looked up as `id.title`);
//! * multi-line patterns (indented continuation lines, dedented as Fluent
//!   does) and comments (`#`, `##`, `###`);
//! * placeables: variables (`{ $count }`), string literals (`{ "{" }`),
//!   number literals, message and term references (`{ -brand }`,
//!   `{ other.attr }`), and `NUMBER($n)` (a number, formatted for the
//!   locale like any number variable);
//! * select expressions on a variable, a literal or a term attribute, with
//!   exact numbers (`[0]`), CLDR plural categories (`[one]`, `[few]`...)
//!   and plain keys (`[masculine]`), and the required default (`*[other]`).
//!
//! Not supported: `DATETIME()`, named arguments of functions, and Unicode
//! isolation marks around placeables (the result is HTML-escaped text; a
//! template uses `<bdi>` where direction matters). A broken entry is
//! reported with its line and skipped; the rest of the file is kept.

use std::borrow::Cow;
use std::sync::{Arc, OnceLock};

use minijinja::Value;

use super::plural::{Category, Operands};

/// Text of a catalogue: borrowed from the binary for the engine's own
/// catalogues, owned for a site's files.
#[derive(Debug, Clone)]
pub enum Text {
    Static(&'static str),
    Owned(Arc<str>),
}

impl Text {
    fn owned(s: &str) -> Text {
        Text::Owned(s.into())
    }
}

impl std::ops::Deref for Text {
    type Target = str;

    fn deref(&self) -> &str {
        match self {
            Text::Static(s) => s,
            Text::Owned(s) => s,
        }
    }
}

impl PartialEq for Text {
    fn eq(&self, other: &Text) -> bool {
        **self == **other
    }
}

/// One piece of a pattern. Kept small (40 bytes): every catalogue holds
/// about a thousand of them for the life of the process, so the rare
/// select expression keeps its parts behind pointers.
#[derive(Debug, Clone, PartialEq)]
pub enum Seg {
    Text(Text),
    /// A variable: `{ $name }`.
    Var(Text),
    /// A message (`term: false`) or term reference, maybe of an attribute.
    Ref {
        term: bool,
        id: Box<str>,
        attr: Option<Box<str>>,
    },
    Select {
        selector: Box<Selector>,
        variants: Box<[(Key, Pattern)]>,
        default: usize,
    },
}

/// What a select expression chooses on.
#[derive(Debug, Clone, PartialEq)]
pub enum Selector {
    Var(Text),
    Num(f64),
    Str(Box<str>),
    TermAttr(Box<str>, Box<str>),
}

/// A variant's key.
#[derive(Debug, Clone, PartialEq)]
pub enum Key {
    Ident(Box<str>),
    Num(f64),
}

/// What a message, an attribute or a variant says. Most are plain text,
/// which is held in place, without a list of pieces.
#[derive(Debug, Clone, PartialEq)]
pub enum Pattern {
    Text(Text),
    Segs(Box<[Seg]>),
}

impl Pattern {
    /// The pieces of a pattern with placeables; none for plain text.
    pub fn segs(&self) -> &[Seg] {
        match self {
            Pattern::Text(_) => &[],
            Pattern::Segs(s) => s,
        }
    }
}

/// A message or term: its value and attributes. Small (48 bytes): a
/// catalogue holds one per message.
#[derive(Debug, Clone)]
pub struct Entry {
    pub value: Option<Pattern>,
    pub attrs: Box<[(Text, Pattern)]>,
    /// The line it starts on (for reports).
    pub line: u32,
    /// Its place in [`Table::shared`], or [`NOT_SHARED`].
    shared: u32,
}

impl Entry {
    /// The value's text when it is plain text (no placeables).
    pub fn simple(&self) -> Option<&Text> {
        match &self.value {
            Some(Pattern::Text(t)) => Some(t),
            _ => None,
        }
    }

    /// The value, or the attribute `name`.
    pub fn pattern(&self, name: Option<&str>) -> Option<&Pattern> {
        match name {
            Some(a) => self.attrs.iter().find(|(n, _)| **n == *a).map(|(_, p)| p),
            None => self.value.as_ref(),
        }
    }
}

const NOT_SHARED: u32 = u32::MAX;

/// The longest text a template value holds in place (minijinja's
/// `SmallStr`): shorter ones need no shared copy.
const INLINE: usize = 22;

/// Messages (or terms) by id: exactly as long as it has entries, sorted by
/// id, found by binary search. It stays for the life of the process, so
/// there is no spare room as in a hash table.
#[derive(Debug, Default, Clone)]
pub struct Table {
    rows: Box<[(Text, Entry)]>,
    /// The copies [`Table::simple`] hands out of long texts borrowed from
    /// the binary, each made at its first use.
    shared: Box<[OnceLock<Arc<str>>]>,
}

impl Table {
    /// From `rows` in the order they were defined: the last one of an id
    /// is kept. `twice` is told of each later definition.
    fn new(mut rows: Vec<(Text, Entry)>, mut twice: impl FnMut(&str, &Entry)) -> Table {
        // Stable: definitions of one id stay in order.
        rows.sort_by(|a, b| a.0.cmp(&b.0));
        rows.dedup_by(|later, kept| {
            let same = *later.0 == *kept.0;
            if same {
                twice(&later.0, &later.1);
                std::mem::swap(later, kept);
            }
            same
        });
        let mut n = 0;
        for (_, e) in &mut rows {
            e.shared = match e.simple() {
                Some(Text::Static(s)) if s.len() > INLINE => {
                    n += 1;
                    n - 1
                }
                _ => NOT_SHARED,
            };
        }
        Table {
            rows: rows.into_boxed_slice(),
            shared: (0..n).map(|_| OnceLock::new()).collect(),
        }
    }

    pub fn get(&self, id: &str) -> Option<&Entry> {
        let i = self.rows.binary_search_by(|(k, _)| (**k).cmp(id)).ok()?;
        Some(&self.rows[i].1)
    }

    pub fn contains_key(&self, id: &str) -> bool {
        self.get(id).is_some()
    }

    /// The ids, sorted.
    pub fn keys(&self) -> impl Iterator<Item = &str> {
        self.rows.iter().map(|(k, _)| &**k)
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, &Entry)> {
        self.rows.iter().map(|(k, e)| (&**k, e))
    }

    /// `e`'s text when it is plain text (no placeables), as a template
    /// value: handed out without formatting, and without an allocation
    /// after its first use.
    pub fn simple(&self, e: &Entry) -> Option<Value> {
        Some(match e.simple()? {
            Text::Owned(s) => Value::from(s.clone()),
            Text::Static(s) => match self.shared.get(e.shared as usize) {
                Some(copy) => Value::from(copy.get_or_init(|| (*s).into()).clone()),
                None => Value::from(*s),
            },
        })
    }

    /// Leave out the entries whose id `drop` names.
    pub fn remove(&mut self, drop: impl Fn(&str) -> bool) {
        let mut rows = std::mem::take(&mut self.rows).into_vec();
        rows.retain(|(id, _)| !drop(id));
        *self = Table::new(rows, |_, _| {});
    }

    /// Put `over`'s entries over these.
    pub fn extend(&mut self, over: Table) {
        let mut rows = std::mem::take(&mut self.rows).into_vec();
        rows.extend(over.rows);
        *self = Table::new(rows, |_, _| {});
    }
}

/// A parsed file: messages and terms by id.
#[derive(Debug, Default, Clone)]
pub struct Resource {
    pub messages: Table,
    pub terms: Table,
}

/// A problem found while parsing, with its line (1-based).
#[derive(Debug, Clone, PartialEq)]
pub struct ParseError {
    pub line: usize,
    pub message: String,
}

impl std::fmt::Display for ParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "line {}: {}", self.line, self.message)
    }
}

fn is_ident_start(c: u8) -> bool {
    c.is_ascii_alphabetic()
}

fn is_ident_char(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_' || c == b'-'
}

/// The identifier at the start of `s`, if any.
fn ident_prefix(s: &str) -> Option<&str> {
    let b = s.as_bytes();
    if b.is_empty() || !is_ident_start(b[0]) {
        return None;
    }
    let n = b.iter().take_while(|c| is_ident_char(**c)).count();
    Some(&s[..n])
}

/// Brace depth change of one line, ignoring braces inside string literals.
fn depth_change(line: &str) -> i32 {
    let mut d = 0;
    let mut in_str = false;
    let mut esc = false;
    for c in line.bytes() {
        if in_str {
            match (esc, c) {
                (true, _) => esc = false,
                (false, b'\\') => esc = true,
                (false, b'"') => in_str = false,
                _ => {}
            }
            continue;
        }
        match c {
            b'"' => in_str = true,
            b'{' => d += 1,
            b'}' => d -= 1,
            _ => {}
        }
    }
    d
}

/// Parse a catalogue. Entries that fail are reported and left out.
pub fn parse(src: &str) -> (Resource, Vec<ParseError>) {
    parse_with(src, Text::owned)
}

/// [`parse`] for a catalogue built into the binary: ids and text that stand
/// in it as they are read are borrowed from it, not copied.
pub fn parse_static(src: &'static str) -> (Resource, Vec<ParseError>) {
    parse_with(src, Text::Static)
}

/// `keep` makes the text to hold of a piece of `src`.
fn parse_with<'a>(src: &'a str, keep: fn(&'a str) -> Text) -> (Resource, Vec<ParseError>) {
    let mut messages = Vec::new();
    let mut terms = Vec::new();
    let mut errors = Vec::new();
    let lines: Vec<&str> = src.lines().collect();
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i].trim_end_matches('\r');
        if line.trim().is_empty() || line.starts_with('#') {
            i += 1;
            continue;
        }
        let start = i;
        // The entry's continuation: indented or blank lines, up to the next
        // line in column 0 (blank lines at the end are not part of it).
        // Inside an open placeable a line may start in column 0 (Fluent's
        // `blank` includes line ends): `}` closing a select expression.
        let mut end = i + 1;
        let mut depth = depth_change(line);
        while end < lines.len() {
            let l = lines[end];
            // ...but a line that starts a new entry ends an unclosed one,
            // so one broken message cannot swallow the rest of the file.
            let closes = depth > 0 && matches!(l.as_bytes().first(), Some(b'}' | b'[' | b'*'));
            if l.starts_with(' ') || l.trim().is_empty() || closes {
                depth += depth_change(l);
                end += 1;
            } else {
                break;
            }
        }
        while end > start + 1 && lines[end - 1].trim().is_empty() {
            end -= 1;
        }
        i = end.max(start + 1);
        if line.starts_with(' ') {
            errors.push(ParseError {
                line: start + 1,
                message: "an indented line outside any message".into(),
            });
            continue;
        }
        match entry(&lines[start..end], start + 1, keep) {
            Ok((term, id, e)) => {
                let rows = if term { &mut terms } else { &mut messages };
                rows.push((keep(id), e));
            }
            Err(message) => errors.push(ParseError {
                line: start + 1,
                message,
            }),
        }
    }
    let mut twice = |id: &str, e: &Entry| {
        errors.push(ParseError {
            line: e.line as usize,
            message: format!("`{id}` is defined twice (the last one is kept)"),
        });
    };
    let res = Resource {
        messages: Table::new(messages, &mut twice),
        terms: Table::new(terms, &mut twice),
    };
    errors.sort_by_key(|e| e.line);
    (res, errors)
}

/// One entry: its first line and continuation lines.
fn entry<'a>(
    lines: &[&'a str],
    line_no: usize,
    keep: fn(&'a str) -> Text,
) -> Result<(bool, &'a str, Entry), String> {
    let first = lines[0].trim_end_matches('\r');
    let (term, rest) = match first.strip_prefix('-') {
        Some(r) => (true, r),
        None => (false, first),
    };
    let id = ident_prefix(rest).ok_or_else(|| {
        format!(
            "expected a message id at the start of the line, found `{}`",
            first.chars().take(20).collect::<String>()
        )
    })?;
    let after = rest[id.len()..].trim_start_matches(' ');
    let value_first = after
        .strip_prefix('=')
        .ok_or_else(|| format!("expected `=` after `{id}`"))?
        .trim_start_matches(' ');
    // Split the continuation into the value's lines and attributes.
    let mut value_lines: Vec<&'a str> = vec![value_first];
    let mut attrs: Vec<(&'a str, Vec<&'a str>)> = Vec::new();
    let mut depth = depth_change(value_first);
    for l in &lines[1..] {
        let l = l.trim_end_matches('\r');
        let t = l.trim_start();
        if depth <= 0
            && let Some(a) = t.strip_prefix('.')
            && let Some(name) = ident_prefix(a)
        {
            let rest = a[name.len()..].trim_start_matches(' ');
            let v = rest
                .strip_prefix('=')
                .ok_or_else(|| format!("expected `=` after `.{name}`"))?
                .trim_start_matches(' ');
            depth = depth_change(v);
            attrs.push((name, vec![v]));
            continue;
        }
        depth += depth_change(l);
        match attrs.last_mut() {
            Some((_, a)) => a.push(l),
            None => value_lines.push(l),
        }
    }
    let full_id = if term { format!("-{id}") } else { id.into() };
    let value = pattern_text(&value_lines);
    let value = if value.is_empty() {
        None
    } else {
        Some(parse_pattern(value, keep).map_err(|e| format!("`{full_id}`: {e}"))?)
    };
    let mut out_attrs = Vec::with_capacity(attrs.len());
    for (name, ls) in attrs {
        let text = pattern_text(&ls);
        out_attrs.push((
            keep(name),
            parse_pattern(text, keep).map_err(|e| format!("`{full_id}.{name}`: {e}"))?,
        ));
    }
    if value.is_none() && out_attrs.is_empty() {
        return Err(format!("`{full_id}` has no value"));
    }
    if term && value.is_none() {
        return Err(format!("the term `{full_id}` needs a value"));
    }
    Ok((
        term,
        id,
        Entry {
            value,
            attrs: out_attrs.into_boxed_slice(),
            line: u32::try_from(line_no).unwrap_or(u32::MAX),
            shared: NOT_SHARED,
        },
    ))
}

/// A pattern's text from its first line (after `=`) and its continuation
/// lines: the common indentation removed, a block pattern's empty first
/// line dropped, trailing blank space trimmed.
/// Text on one line is borrowed as it stands.
fn pattern_text<'a>(lines: &[&'a str]) -> Cow<'a, str> {
    if let [line] = lines {
        return Cow::Borrowed(line.trim_end());
    }
    let indent = lines[1..]
        .iter()
        .filter(|l| !l.trim().is_empty())
        .map(|l| l.len() - l.trim_start_matches(' ').len())
        .min()
        .unwrap_or(0);
    let mut out = String::new();
    let mut started = false;
    for (n, l) in lines.iter().enumerate() {
        let l = if n == 0 {
            *l
        } else if l.trim().is_empty() {
            ""
        } else {
            &l[indent.min(l.len())..]
        };
        if !started {
            if l.is_empty() {
                continue;
            }
            started = true;
        } else {
            out.push('\n');
        }
        out.push_str(l);
    }
    out.truncate(out.trim_end().len());
    Cow::Owned(out)
}

struct P<'a> {
    s: &'a str,
    pos: usize,
    keep: fn(&'a str) -> Text,
}

/// Parse a pattern's text; `keep` is for text that is still the source's.
fn parse_pattern<'a>(s: Cow<'a, str>, keep: fn(&'a str) -> Text) -> Result<Pattern, String> {
    match s {
        Cow::Borrowed(s) => P { s, pos: 0, keep }.whole(),
        Cow::Owned(s) => P {
            s: &s,
            pos: 0,
            keep: Text::owned,
        }
        .whole(),
    }
}

impl<'a> P<'a> {
    fn whole(mut self) -> Result<Pattern, String> {
        let out = self.pattern(false, 0)?;
        if self.pos < self.s.len() {
            return Err("unexpected `}`".into());
        }
        Ok(out)
    }

    fn peek(&self) -> Option<u8> {
        self.s.as_bytes().get(self.pos).copied()
    }

    fn rest(&self) -> &'a str {
        &self.s[self.pos..]
    }

    fn skip_ws(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\n' | b'\r' | b'\t')) {
            self.pos += 1;
        }
    }

    fn skip_blank_inline(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t')) {
            self.pos += 1;
        }
    }

    fn expect(&mut self, c: u8) -> Result<(), String> {
        if self.peek() == Some(c) {
            self.pos += 1;
            Ok(())
        } else {
            Err(format!(
                "expected `{}`, found {}",
                c as char,
                match self.peek() {
                    Some(x) => format!("`{}`", x as char),
                    None => "the end".into(),
                }
            ))
        }
    }

    fn ident(&mut self) -> Result<&'a str, String> {
        let id = ident_prefix(self.rest()).ok_or("expected a name")?;
        self.pos += id.len();
        Ok(id)
    }

    /// Text and placeables up to the end, or (in a variant) up to the next
    /// variant or the end of the select expression.
    fn pattern(&mut self, in_variant: bool, depth: usize) -> Result<Pattern, String> {
        if depth > 8 {
            return Err("placeables nested too deeply".into());
        }
        let mut out = Vec::new();
        // The text being read is `s[from..pos]`.
        let mut from = self.pos;
        let mut to = None;
        while let Some(c) = self.peek() {
            match c {
                b'{' => {
                    self.text(from, self.pos, &mut out);
                    self.pos += 1;
                    out.push(self.placeable(depth + 1)?);
                    from = self.pos;
                }
                b'}' => {
                    if in_variant {
                        break;
                    }
                    return Err("unexpected `}`".into());
                }
                b'\n' if in_variant => {
                    let save = self.pos;
                    self.skip_ws();
                    if matches!(self.peek(), Some(b'[' | b'*' | b'}') | None) {
                        to = Some(save);
                        break;
                    }
                    self.pos = save + 1;
                }
                // Only ASCII is looked for, so bytes will do.
                _ => self.pos += 1,
            }
        }
        self.text(from, to.unwrap_or(self.pos), &mut out);
        if in_variant {
            trim_pattern(&mut out);
        }
        // Kept for the life of the process: no spare capacity.
        Ok(match <[Seg; 1]>::try_from(out) {
            Ok([Seg::Text(t)]) => Pattern::Text(t),
            Ok(one) => Pattern::Segs(Box::new(one)),
            Err(out) => Pattern::Segs(out.into_boxed_slice()),
        })
    }

    fn text(&self, from: usize, to: usize, out: &mut Vec<Seg>) {
        if from < to {
            out.push(Seg::Text((self.keep)(&self.s[from..to])));
        }
    }

    fn string_literal(&mut self) -> Result<String, String> {
        self.expect(b'"')?;
        let mut out = String::new();
        loop {
            let Some(ch) = self.rest().chars().next() else {
                return Err("a string literal is not closed".into());
            };
            self.pos += ch.len_utf8();
            match ch {
                '"' => return Ok(out),
                '\n' => return Err("a string literal cannot span lines".into()),
                '\\' => {
                    let e = self.rest().chars().next().ok_or("bad escape")?;
                    self.pos += e.len_utf8();
                    match e {
                        '"' | '\\' => out.push(e),
                        'u' | 'U' => {
                            let n = if e == 'u' { 4 } else { 6 };
                            let hex = self.s.get(self.pos..self.pos + n).ok_or("bad escape")?;
                            let cp = u32::from_str_radix(hex, 16).map_err(|_| "bad escape")?;
                            out.push(char::from_u32(cp).ok_or("bad escape")?);
                            self.pos += n;
                        }
                        _ => return Err(format!("unknown escape `\\{e}`")),
                    }
                }
                c => out.push(c),
            }
        }
    }

    fn number(&mut self) -> Result<f64, String> {
        let r = self.rest();
        let n = r
            .bytes()
            .enumerate()
            .take_while(|(i, b)| b.is_ascii_digit() || *b == b'.' || (*i == 0 && *b == b'-'))
            .count();
        let v = r[..n].parse::<f64>().map_err(|_| "bad number")?;
        self.pos += n;
        Ok(v)
    }

    /// After `{`: an expression, maybe a select expression, then `}`.
    fn placeable(&mut self, depth: usize) -> Result<Seg, String> {
        self.skip_ws();
        let (seg, selector) = self.inline(depth)?;
        self.skip_ws();
        if self.rest().starts_with("->") {
            self.pos += 2;
            let selector = selector.ok_or("this expression cannot select a variant")?;
            let (variants, default) = self.variants(depth)?;
            self.skip_ws();
            self.expect(b'}')?;
            return Ok(Seg::Select {
                selector: Box::new(selector),
                variants: variants.into_boxed_slice(),
                default,
            });
        }
        self.expect(b'}')?;
        seg.ok_or_else(|| "a term attribute can only select a variant".into())
    }

    /// An inline expression: the segment it prints (if it can be printed)
    /// and the selector it makes (if it can select).
    fn inline(&mut self, depth: usize) -> Result<(Option<Seg>, Option<Selector>), String> {
        match self.peek() {
            Some(b'"') => {
                let s = self.string_literal()?;
                Ok((
                    Some(Seg::Text(Text::owned(&s))),
                    Some(Selector::Str(s.into())),
                ))
            }
            Some(b'$') => {
                self.pos += 1;
                let v = self.ident()?;
                let v = (self.keep)(v);
                Ok((Some(Seg::Var(v.clone())), Some(Selector::Var(v))))
            }
            Some(b'-')
                if self
                    .s
                    .as_bytes()
                    .get(self.pos + 1)
                    .is_some_and(|c| c.is_ascii_digit()) =>
            {
                let n = self.number()?;
                Ok((
                    Some(Seg::Text(Text::owned(&fmt_plain(n)))),
                    Some(Selector::Num(n)),
                ))
            }
            Some(b'-') => {
                self.pos += 1;
                let id = self.ident()?;
                let attr = self.attr()?;
                self.skip_call_args()?;
                let sel = attr
                    .as_ref()
                    .map(|a| Selector::TermAttr(id.into(), a.clone()));
                let seg = if attr.is_some() {
                    None
                } else {
                    Some(Seg::Ref {
                        term: true,
                        id: id.into(),
                        attr: None,
                    })
                };
                Ok((seg, sel))
            }
            Some(c) if c.is_ascii_digit() => {
                let n = self.number()?;
                Ok((
                    Some(Seg::Text(Text::owned(&fmt_plain(n)))),
                    Some(Selector::Num(n)),
                ))
            }
            Some(b'{') => {
                self.pos += 1;
                let s = self.placeable(depth + 1)?;
                Ok((Some(s), None))
            }
            Some(c) if is_ident_start(c) => {
                let id = self.ident()?;
                if self.peek() == Some(b'(') {
                    // A function: NUMBER($n) only.
                    if id != "NUMBER" {
                        return Err(format!("the function `{id}` is not supported"));
                    }
                    self.pos += 1;
                    self.skip_ws();
                    let (seg, sel) = self.inline(depth)?;
                    self.skip_ws();
                    // Named options (`minimumFractionDigits: 2`) are not
                    // supported; refuse rather than ignore them.
                    self.expect(b')')?;
                    return Ok((seg, sel));
                }
                let attr = self.attr()?;
                Ok((
                    Some(Seg::Ref {
                        term: false,
                        id: id.into(),
                        attr,
                    }),
                    None,
                ))
            }
            _ => Err("expected an expression".into()),
        }
    }

    fn attr(&mut self) -> Result<Option<Box<str>>, String> {
        if self.peek() == Some(b'.') {
            self.pos += 1;
            return Ok(Some(self.ident()?.into()));
        }
        Ok(None)
    }

    /// Term arguments (`-brand(case: "genitive")`) are accepted and ignored.
    fn skip_call_args(&mut self) -> Result<(), String> {
        if self.peek() != Some(b'(') {
            return Ok(());
        }
        let close = self.rest().find(')').ok_or("`(` without `)`")?;
        self.pos += close + 1;
        Ok(())
    }

    fn variants(&mut self, depth: usize) -> Result<(Vec<(Key, Pattern)>, usize), String> {
        let mut variants = Vec::new();
        let mut default = None;
        loop {
            self.skip_ws();
            match self.peek() {
                Some(b'}') | None => break,
                _ => {}
            }
            let is_default = self.peek() == Some(b'*');
            if is_default {
                self.pos += 1;
            }
            self.expect(b'[')?;
            self.skip_blank_inline();
            let key = match self.peek() {
                Some(c) if c.is_ascii_digit() || c == b'-' => Key::Num(self.number()?),
                _ => Key::Ident(self.ident()?.into()),
            };
            self.skip_blank_inline();
            self.expect(b']')?;
            self.skip_blank_inline();
            let value = self.pattern(true, depth)?;
            if is_default {
                if default.is_some() {
                    return Err("a select expression has two default variants".into());
                }
                default = Some(variants.len());
            }
            variants.push((key, value));
        }
        let default = default.ok_or("a select expression needs a default variant (`*[other]`)")?;
        variants.shrink_to_fit();
        Ok((variants, default))
    }
}

/// Trim a variant's pattern: leading blank space of its first text,
/// trailing blank space of its last.
fn trim_pattern(p: &mut Vec<Seg>) {
    fn trim(t: &mut Text, f: fn(&str) -> &str) {
        match t {
            Text::Static(s) => *s = f(s),
            Text::Owned(s) if f(s).len() < s.len() => *t = Text::owned(f(s)),
            Text::Owned(_) => {}
        }
    }
    if let Some(Seg::Text(t)) = p.first_mut() {
        trim(t, str::trim_start);
    }
    if let Some(Seg::Text(t)) = p.last_mut() {
        trim(t, str::trim_end);
    }
    p.retain(|s| !matches!(s, Seg::Text(t) if t.is_empty()));
}

/// A number literal as written back (integers without `.0`).
fn fmt_plain(n: f64) -> String {
    if n.fract() == 0.0 && n.abs() < 1e15 {
        format!("{}", n as i64)
    } else {
        format!("{n}")
    }
}

/// A value given to a message.
#[derive(Debug, Clone, PartialEq)]
pub enum Arg {
    Str(String),
    Num(f64),
}

/// How a pattern is formatted: the message's arguments, the number format
/// and plural rules of its locale, and where references are found.
pub struct Formatter<'a> {
    pub args: &'a [(&'a str, Arg)],
    pub number: &'a dyn Fn(f64) -> String,
    pub plural: &'a dyn Fn(&Operands) -> Category,
    /// Find a message (`false`) or term (`true`) by id.
    pub lookup: &'a dyn Fn(bool, &str) -> Option<&'a Entry>,
}

impl Formatter<'_> {
    fn arg(&self, name: &str) -> Option<&Arg> {
        self.args.iter().find(|(n, _)| *n == name).map(|(_, a)| a)
    }

    /// Write `p` into `out`.
    pub fn write(&self, p: &Pattern, out: &mut String, depth: usize) {
        let segs = match p {
            Pattern::Text(t) => return out.push_str(t),
            Pattern::Segs(s) => s,
        };
        for seg in segs {
            match seg {
                Seg::Text(t) => out.push_str(t),
                Seg::Var(name) => match self.arg(name) {
                    Some(Arg::Str(s)) => out.push_str(s),
                    Some(Arg::Num(n)) => out.push_str(&(self.number)(*n)),
                    None => {
                        out.push_str("{$");
                        out.push_str(name);
                        out.push('}');
                    }
                },
                Seg::Ref { term, id, attr } => {
                    let pat = if depth < 8 {
                        (self.lookup)(*term, id).and_then(|e| e.pattern(attr.as_deref()))
                    } else {
                        None
                    };
                    match pat {
                        Some(p) => self.write(p, out, depth + 1),
                        None => {
                            out.push('{');
                            if *term {
                                out.push('-');
                            }
                            out.push_str(id);
                            if let Some(a) = attr {
                                out.push('.');
                                out.push_str(a);
                            }
                            out.push('}');
                        }
                    }
                }
                Seg::Select {
                    selector,
                    variants,
                    default,
                } => {
                    let chosen = self.choose(selector, variants).unwrap_or(*default);
                    self.write(&variants[chosen].1, out, depth + 1);
                }
            }
        }
    }

    fn choose(&self, sel: &Selector, variants: &[(Key, Pattern)]) -> Option<usize> {
        enum V {
            N(f64),
            S(String),
        }
        let v = match sel {
            Selector::Var(name) => match self.arg(name)? {
                Arg::Num(n) => V::N(*n),
                // A number given as text still selects plurals.
                Arg::Str(s) => match s.trim().parse::<f64>() {
                    Ok(n) => V::N(n),
                    Err(_) => V::S(s.clone()),
                },
            },
            Selector::Num(n) => V::N(*n),
            Selector::Str(s) => V::S(s.to_string()),
            Selector::TermAttr(id, attr) => {
                let e = (self.lookup)(true, id)?;
                let p = e.pattern(Some(attr))?;
                let mut s = String::new();
                self.write(p, &mut s, 1);
                V::S(s)
            }
        };
        match v {
            V::N(n) => variants
                .iter()
                .position(|(k, _)| matches!(k, Key::Num(x) if *x == n))
                .or_else(|| {
                    let cat = (self.plural)(&Operands::from_f64(n)).as_str();
                    variants
                        .iter()
                        .position(|(k, _)| matches!(k, Key::Ident(x) if &**x == cat))
                }),
            V::S(s) => variants
                .iter()
                .position(|(k, _)| matches!(k, Key::Ident(x) if **x == *s)),
        }
    }
}

/// The ids of variables a pattern uses (for checking a translation against
/// its source).
pub fn variables(p: &Pattern, out: &mut Vec<String>) {
    for s in p.segs() {
        match s {
            Seg::Var(v) => out.push(v.to_string()),
            Seg::Select {
                selector, variants, ..
            } => {
                if let Selector::Var(v) = &**selector {
                    out.push(v.to_string());
                }
                for (_, p) in variants {
                    variables(p, out);
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i18n::plural;

    fn fmt(res: &Resource, id: &str, args: &[(&str, Arg)], lang: &str) -> String {
        let rules = plural::rules_for(lang);
        let number = |n: f64| fmt_plain(n);
        let lookup = |term: bool, id: &str| {
            if term {
                res.terms.get(id)
            } else {
                res.messages.get(id)
            }
        };
        let f = Formatter {
            args,
            number: &number,
            plural: &rules,
            lookup: &lookup,
        };
        let (msg, attr) = match id.split_once('.') {
            Some((m, a)) => (m, Some(a)),
            None => (id, None),
        };
        let e = res.messages.get(msg).expect("message");
        let p = e.pattern(attr).unwrap();
        let mut out = String::new();
        f.write(p, &mut out, 0);
        out
    }

    const SRC: &str = r#"
### A resource comment
# A message comment
-brand = Hammerwright
    .gender = neuter
hello = Hello, { $name }!
about = About { -brand }
items =
    { $count ->
        [0] No items
        [one] One item
       *[other] { $count } items
    }
multi = First line
    second line

    after a blank line
login = Sign in
    .title = Sign in to { -brand }
brace = A literal {"{"} brace
refs = { hello } and { login.title }
it = { -brand.gender ->
    [neuter] It
   *[other] They
    } works
"#;

    #[test]
    fn parses_and_formats_the_subset() {
        let (res, errs) = parse(SRC);
        assert!(errs.is_empty(), "{errs:?}");
        let a = [("name", Arg::Str("Ada".into()))];
        assert_eq!(fmt(&res, "hello", &a, "en"), "Hello, Ada!");
        assert_eq!(fmt(&res, "about", &[], "en"), "About Hammerwright");
        let n = |x: f64| [("count", Arg::Num(x))];
        assert_eq!(fmt(&res, "items", &n(0.0), "en"), "No items");
        assert_eq!(fmt(&res, "items", &n(1.0), "en"), "One item");
        assert_eq!(fmt(&res, "items", &n(5.0), "en"), "5 items");
        assert_eq!(
            fmt(&res, "multi", &[], "en"),
            "First line\nsecond line\n\nafter a blank line"
        );
        assert_eq!(
            fmt(&res, "login.title", &[], "en"),
            "Sign in to Hammerwright"
        );
        assert_eq!(fmt(&res, "brace", &[], "en"), "A literal { brace");
        assert_eq!(
            fmt(&res, "refs", &a, "en"),
            "Hello, Ada! and Sign in to Hammerwright"
        );
        assert_eq!(fmt(&res, "it", &[], "en"), "It works");
        assert_eq!(
            res.messages.get("login").unwrap().simple().map(|t| &**t),
            Some("Sign in")
        );
        assert!(res.messages.get("hello").unwrap().simple().is_none());
        // A missing variable shows its name, as Fluent does.
        assert_eq!(fmt(&res, "hello", &[], "en"), "Hello, {$name}!");
    }

    /// The parsed catalogues stay for the life of the process (English is
    /// read at the first engine page), so their pieces stay small: the
    /// idle memory budget (scripts/check-memory.sh) has little headroom.
    /// A plain-text message's text is held once, by its value.
    #[test]
    fn parsed_catalogues_stay_compact() {
        assert!(
            std::mem::size_of::<Seg>() <= 40,
            "{}",
            std::mem::size_of::<Seg>()
        );
        assert!(
            std::mem::size_of::<Entry>() <= 48,
            "{}",
            std::mem::size_of::<Entry>()
        );
        assert!(std::mem::size_of::<(Text, Entry)>() <= 72);

        // The engine's English, as the engine loads it. The table is a
        // boxed slice, which cannot hold spare room; what it holds is
        // borrowed from the binary wherever the source has it as it is.
        let src = crate::i18n::ENGINE_CATALOGUES
            .iter()
            .find(|(t, _)| *t == "en")
            .unwrap()
            .1;
        let (res, errs) = parse_static(src);
        assert!(errs.is_empty(), "{errs:?}");
        // Two boxed slices, each a pointer and a length: no capacity.
        assert_eq!(std::mem::size_of::<Table>(), 32);
        let rows = &res.messages.rows;
        assert!(rows.len() > 1_000);
        let within = |t: &str| src.as_bytes().as_ptr_range().contains(&t.as_ptr());
        let lines: Vec<&str> = src.lines().collect();
        let mut plain = 0;
        for (id, e) in rows.iter() {
            assert!(matches!(id, Text::Static(s) if within(s)), "{}", &**id);
            let Some(text) = e.simple() else { continue };
            // On its own line, not continued below.
            if lines[e.line as usize - 1].ends_with(&**text) {
                assert!(matches!(text, Text::Static(s) if within(s)), "{}", &**id);
                plain += 1;
            }
        }
        assert!(plain > 1_000, "{plain}");
        // No copy is made before a message is used.
        assert!(res.messages.shared.iter().all(|s| s.get().is_none()));
    }

    #[test]
    fn plain_text_is_handed_out_without_a_copy_each_time() {
        let src =
            "long = A text too long to be held inside a value\nshort = Sign in\nvar = { $x }\n";
        for (res, _) in [parse(src), parse_static(src)] {
            let value = |id: &str| res.messages.simple(res.messages.get(id).unwrap());
            let (a, b) = (value("long").unwrap(), value("long").unwrap());
            assert_eq!(
                a.as_str(),
                Some("A text too long to be held inside a value")
            );
            assert_eq!(a.as_str().unwrap().as_ptr(), b.as_str().unwrap().as_ptr());
            assert_eq!(value("short").unwrap().as_str(), Some("Sign in"));
            assert!(value("var").is_none());
        }
    }

    #[test]
    fn a_table_finds_every_id_and_nothing_else() {
        // Not in order, and ids that are prefixes of others.
        let src = "b = 1\na-b = 2\na = 3\nZ = 4\na_b = 5\nab = 6\n-a = term\n";
        let (res, errs) = parse(src);
        assert!(errs.is_empty(), "{errs:?}");
        for (id, text) in [
            ("b", "1"),
            ("a-b", "2"),
            ("a", "3"),
            ("Z", "4"),
            ("a_b", "5"),
        ] {
            assert_eq!(fmt(&res, id, &[], "en"), text);
        }
        for id in ["", "A", "a-", "abc", "c", "-a"] {
            assert!(!res.messages.contains_key(id), "{id}");
        }
        let keys: Vec<&str> = res.messages.keys().collect();
        assert_eq!(keys, ["Z", "a", "a-b", "a_b", "ab", "b"]);
        assert_eq!(res.terms.keys().collect::<Vec<_>>(), ["a"]);
        assert!(Table::default().get("a").is_none());
    }

    #[test]
    fn the_last_definition_wins_and_each_repeat_is_reported() {
        let src = "a = 1\n-t = x\nbad\na = 2\nb = 1\n-t = y\na = 3\n";
        for (res, errs) in [parse(src), parse_static(src)] {
            assert_eq!(fmt(&res, "a", &[], "en"), "3");
            assert_eq!(res.messages.keys().count(), 2);
            assert_eq!(
                res.terms.get("t").unwrap().simple().map(|t| &**t),
                Some("y")
            );
            let got: Vec<(usize, bool)> = errs
                .iter()
                .map(|e| (e.line, e.message.contains("is defined twice")))
                .collect();
            assert_eq!(got, [(3, false), (4, true), (6, true), (7, true)]);
        }
    }

    #[test]
    fn tables_merge_with_the_later_one_over_the_first() {
        let (mut base, _) = parse_static(
            "a = base a, longer than a value holds\nb = base b\nd = base d\n-t = base\n",
        );
        let (over, _) = parse("c = over c\nb = over b\n-t = over\n");
        base.messages.remove(|id| id == "d");
        base.messages.extend(over.messages);
        base.terms.extend(over.terms);
        assert_eq!(base.messages.keys().collect::<Vec<_>>(), ["a", "b", "c"]);
        assert_eq!(fmt(&base, "b", &[], "en"), "over b");
        assert_eq!(fmt(&base, "c", &[], "en"), "over c");
        assert_eq!(
            base.terms.get("t").unwrap().simple().map(|t| &**t),
            Some("over")
        );
        let a = base.messages.simple(base.messages.get("a").unwrap());
        assert_eq!(
            a.unwrap().as_str(),
            Some("base a, longer than a value holds")
        );
    }

    #[test]
    fn plural_categories_follow_the_locale() {
        let src = "files = { $n ->\n    [one] { $n } plik\n    [few] { $n } pliki\n    [many] { $n } plików\n   *[other] { $n } pliku\n}\n";
        let (res, errs) = parse(src);
        assert!(errs.is_empty(), "{errs:?}");
        let n = |x: f64| [("n", Arg::Num(x))];
        assert_eq!(fmt(&res, "files", &n(1.0), "pl"), "1 plik");
        assert_eq!(fmt(&res, "files", &n(3.0), "pl"), "3 pliki");
        assert_eq!(fmt(&res, "files", &n(5.0), "pl"), "5 plików");
        assert_eq!(fmt(&res, "files", &n(22.0), "pl"), "22 pliki");
        assert_eq!(fmt(&res, "files", &n(12.0), "pl"), "12 plików");
        assert_eq!(fmt(&res, "files", &n(1.5), "pl"), "1.5 pliku");
    }

    #[test]
    fn broken_entries_are_reported_and_skipped() {
        let src = "good = Fine\nbad = { $x\nalso-bad\n  stray\nsel = { $n ->\n    [one] x\n}\nfine-too = Yes\n";
        let (res, errs) = parse(src);
        assert!(res.messages.contains_key("good"));
        assert!(res.messages.contains_key("fine-too"));
        assert!(!res.messages.contains_key("bad"));
        assert!(!res.messages.contains_key("sel"));
        assert_eq!(errs.len(), 3, "{errs:?}");
        assert_eq!(errs[0].line, 2);
    }
}
