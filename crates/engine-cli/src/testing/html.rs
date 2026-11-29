//! Just enough HTML for tests: a forgiving parser into a small tree and a
//! subset of CSS selectors over it. No dependency (the HTML5 parser in the
//! tree comes with `content` only, and a test of a `jobs` app has none):
//! the engine's pages are well formed, and a test needs to find elements,
//! not to render them.
//!
//! Selectors: `tag`, `*`, `#id`, `.class`, `[attr]`, `[attr=v]`,
//! `[attr~=v]`, `[attr^=v]`, `[attr$=v]`, `[attr*=v]` (values quoted or
//! not), compounds of those (`a.button[href^="/"]`), the descendant (` `)
//! and child (`>`) combinators, and lists (`h1, h2`).

use std::collections::BTreeMap;

/// Elements whose start tag has no end tag.
const VOID: &[&str] = &[
    "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "source", "track",
    "wbr",
];

/// Elements whose content is text up to their end tag.
const RAW: &[&str] = &["script", "style", "textarea", "title"];

#[derive(Debug)]
enum Node {
    Element {
        tag: String,
        attrs: BTreeMap<String, String>,
        children: Vec<usize>,
        parent: Option<usize>,
    },
    Text(String),
}

/// A parsed document.
#[derive(Debug)]
pub struct Document {
    nodes: Vec<Node>,
    /// Top-level nodes.
    roots: Vec<usize>,
}

/// An element of a [`Document`].
#[derive(Clone, Copy)]
pub struct Element<'a> {
    doc: &'a Document,
    id: usize,
}

impl std::fmt::Debug for Element<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "<{}", self.tag())?;
        for (k, v) in self.attrs() {
            write!(f, " {k}=\"{v}\"")?;
        }
        write!(f, ">{}", self.text())
    }
}

impl<'a> Element<'a> {
    fn node(
        &self,
    ) -> (
        &'a str,
        &'a BTreeMap<String, String>,
        &'a [usize],
        Option<usize>,
    ) {
        match &self.doc.nodes[self.id] {
            Node::Element {
                tag,
                attrs,
                children,
                parent,
            } => (tag, attrs, children, *parent),
            Node::Text(_) => unreachable!("elements are element nodes"),
        }
    }

    /// The tag name, lowercase.
    pub fn tag(&self) -> &'a str {
        self.node().0
    }

    /// An attribute's value (entities decoded).
    pub fn attr(&self, name: &str) -> Option<&'a str> {
        self.node().1.get(name).map(String::as_str)
    }

    /// Every attribute, by name.
    pub fn attrs(&self) -> &'a BTreeMap<String, String> {
        self.node().1
    }

    /// The text inside, whitespace collapsed (a `textarea`'s or `script`'s
    /// as it is).
    pub fn text(&self) -> String {
        let mut s = String::new();
        self.doc.text_into(self.id, &mut s);
        if RAW.contains(&self.tag()) && self.tag() != "title" {
            return s;
        }
        s.split_whitespace().collect::<Vec<_>>().join(" ")
    }

    /// The elements under this one that match `selector`, in document
    /// order.
    pub fn select(&self, selector: &str) -> Vec<Element<'a>> {
        let sel = Selector::parse(selector);
        let mut out = Vec::new();
        for &c in self.node().2 {
            self.doc.collect(c, &sel, &mut out);
        }
        out
    }

    fn parent(&self) -> Option<Element<'a>> {
        self.node().3.map(|id| Element { doc: self.doc, id })
    }

    fn has_class(&self, c: &str) -> bool {
        self.attr("class")
            .is_some_and(|v| v.split_whitespace().any(|x| x == c))
    }
}

impl Document {
    /// Parse `html` (never fails: what is not understood is text).
    pub fn parse(html: &str) -> Document {
        let mut d = Document {
            nodes: Vec::new(),
            roots: Vec::new(),
        };
        let mut open: Vec<usize> = Vec::new();
        let mut rest = html;
        while !rest.is_empty() {
            let Some(lt) = rest.find('<') else {
                d.text(&mut open, rest);
                break;
            };
            if lt > 0 {
                d.text(&mut open, &rest[..lt]);
            }
            rest = &rest[lt..];
            if let Some(r) = rest.strip_prefix("<!--") {
                rest = r.find("-->").map_or("", |e| &r[e + 3..]);
            } else if rest.starts_with("<!") || rest.starts_with("<?") {
                rest = rest.find('>').map_or("", |e| &rest[e + 1..]);
            } else if let Some(r) = rest.strip_prefix("</") {
                let end = r.find('>').unwrap_or(r.len());
                let name = r[..end].trim().to_ascii_lowercase();
                rest = r.get(end + 1..).unwrap_or("");
                if let Some(i) = open.iter().rposition(|&n| d.tag_of(n) == name) {
                    open.truncate(i);
                }
            } else if rest[1..].starts_with(|c: char| c.is_ascii_alphabetic()) {
                let (tag, attrs, self_closing, after) = start_tag(&rest[1..]);
                rest = after;
                d.close_implied(&mut open, &tag);
                let id = d.push(
                    &open,
                    Node::Element {
                        tag: tag.clone(),
                        attrs,
                        children: Vec::new(),
                        parent: open.last().copied(),
                    },
                );
                if RAW.contains(&tag.as_str()) {
                    let close = format!("</{tag}");
                    let end = find_ci(rest, &close).unwrap_or(rest.len());
                    let raw = &rest[..end];
                    if !raw.is_empty() {
                        let text = if tag == "script" || tag == "style" {
                            raw.to_string()
                        } else {
                            decode(raw)
                        };
                        let t = d.nodes.len();
                        d.nodes.push(Node::Text(text));
                        d.child(id, t);
                    }
                    rest = &rest[end..];
                    rest = rest.find('>').map_or("", |e| &rest[e + 1..]);
                } else if !self_closing && !VOID.contains(&tag.as_str()) {
                    open.push(id);
                }
            } else {
                d.text(&mut open, "<");
                rest = &rest[1..];
            }
        }
        d
    }

    /// The elements matching `selector`, in document order.
    pub fn select(&self, selector: &str) -> Vec<Element<'_>> {
        let sel = Selector::parse(selector);
        let mut out = Vec::new();
        for &r in &self.roots {
            self.collect(r, &sel, &mut out);
        }
        out
    }

    fn collect<'a>(&'a self, id: usize, sel: &Selector, out: &mut Vec<Element<'a>>) {
        if let Node::Element { children, .. } = &self.nodes[id] {
            let e = Element { doc: self, id };
            if sel.matches(e) {
                out.push(e);
            }
            for &c in children {
                self.collect(c, sel, out);
            }
        }
    }

    fn tag_of(&self, id: usize) -> &str {
        match &self.nodes[id] {
            Node::Element { tag, .. } => tag,
            Node::Text(_) => "",
        }
    }

    fn text_into(&self, id: usize, s: &mut String) {
        match &self.nodes[id] {
            Node::Text(t) => s.push_str(t),
            Node::Element { children, .. } => {
                for &c in children {
                    self.text_into(c, s);
                }
            }
        }
    }

    fn push(&mut self, open: &[usize], n: Node) -> usize {
        let id = self.nodes.len();
        self.nodes.push(n);
        match open.last() {
            Some(&p) => self.child(p, id),
            None => self.roots.push(id),
        }
        id
    }

    fn child(&mut self, parent: usize, id: usize) {
        if let Node::Element { children, .. } = &mut self.nodes[parent] {
            children.push(id);
        }
    }

    fn text(&mut self, open: &mut [usize], raw: &str) {
        let id = self.nodes.len();
        self.nodes.push(Node::Text(decode(raw)));
        match open.last() {
            Some(&p) => self.child(p, id),
            None => self.roots.push(id),
        }
    }

    /// The end tags HTML leaves out: a `p` ends at the next block, an
    /// `li` at the next `li` of its list, an `option`, `tr`, `td`/`th`,
    /// `dt`/`dd` at the next of their kind.
    fn close_implied(&self, open: &mut Vec<usize>, tag: &str) {
        const BLOCKS: &[&str] = &[
            "address",
            "article",
            "aside",
            "blockquote",
            "details",
            "div",
            "dl",
            "fieldset",
            "figure",
            "footer",
            "form",
            "h1",
            "h2",
            "h3",
            "h4",
            "h5",
            "h6",
            "header",
            "hr",
            "main",
            "nav",
            "ol",
            "p",
            "pre",
            "section",
            "table",
            "ul",
        ];
        let (closes, scope): (&[&str], &[&str]) = match tag {
            t if BLOCKS.contains(&t) => (&["p"], &["div", "section", "article", "main", "body"]),
            "li" => (&["li"], &["ul", "ol"]),
            "option" => (&["option"], &["select", "datalist", "optgroup"]),
            "tr" => (&["tr", "td", "th"], &["table", "thead", "tbody", "tfoot"]),
            "td" | "th" => (&["td", "th"], &["tr", "table"]),
            "dt" | "dd" => (&["dt", "dd"], &["dl"]),
            _ => return,
        };
        for i in (0..open.len()).rev() {
            let t = self.tag_of(open[i]);
            if closes.contains(&t) {
                open.truncate(i);
                return;
            }
            if scope.contains(&t) {
                return;
            }
        }
    }
}

/// Byte offset of `needle` in `hay`, ASCII case ignored.
fn find_ci(hay: &str, needle: &str) -> Option<usize> {
    let h = hay.as_bytes();
    let n = needle.as_bytes();
    (0..h.len().saturating_sub(n.len()) + 1)
        .find(|&i| h.len() >= i + n.len() && h[i..i + n.len()].eq_ignore_ascii_case(n))
}

/// A start tag after its `<`: name, attributes, `/>`, and the rest.
fn start_tag(s: &str) -> (String, BTreeMap<String, String>, bool, &str) {
    let name_end = s
        .find(|c: char| c.is_whitespace() || c == '>' || c == '/')
        .unwrap_or(s.len());
    let tag = s[..name_end].to_ascii_lowercase();
    let mut attrs = BTreeMap::new();
    let mut rest = &s[name_end..];
    let mut self_closing = false;
    loop {
        rest = rest.trim_start();
        if rest.is_empty() {
            break;
        }
        if let Some(r) = rest.strip_prefix('>') {
            rest = r;
            break;
        }
        if let Some(r) = rest.strip_prefix("/>") {
            self_closing = true;
            rest = r;
            break;
        }
        if let Some(r) = rest.strip_prefix('/') {
            rest = r;
            continue;
        }
        let end = rest
            .find(|c: char| c.is_whitespace() || c == '=' || c == '>' || c == '/')
            .unwrap_or(rest.len());
        let name = rest[..end].to_ascii_lowercase();
        rest = rest[end..].trim_start();
        let value = if let Some(r) = rest.strip_prefix('=') {
            let r = r.trim_start();
            if let Some(q @ ('"' | '\'')) = r.chars().next() {
                let body = &r[1..];
                let close = body.find(q).unwrap_or(body.len());
                rest = body.get(close + 1..).unwrap_or("");
                decode(&body[..close])
            } else {
                let e = r
                    .find(|c: char| c.is_whitespace() || c == '>')
                    .unwrap_or(r.len());
                rest = &r[e..];
                decode(&r[..e])
            }
        } else {
            String::new()
        };
        if !name.is_empty() {
            attrs.entry(name).or_insert(value);
        } else {
            // Not an attribute: skip a character.
            rest = rest.get(1..).unwrap_or("");
        }
    }
    (tag, attrs, self_closing, rest)
}

/// Character references: the named ones the engine writes and numeric ones.
pub(crate) fn decode(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let end = rest.find(';').filter(|e| *e <= 10);
        let ch = end.and_then(|e| {
            let name = &rest[1..e];
            match name {
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                "nbsp" => Some('\u{a0}'),
                _ => name
                    .strip_prefix("#x")
                    .or_else(|| name.strip_prefix("#X"))
                    .and_then(|h| u32::from_str_radix(h, 16).ok())
                    .or_else(|| name.strip_prefix('#').and_then(|d| d.parse().ok()))
                    .and_then(char::from_u32),
            }
        });
        match (ch, end) {
            (Some(c), Some(e)) => {
                out.push(c);
                rest = &rest[e + 1..];
            }
            _ => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

// ----- selectors ---------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
enum Op {
    Exists,
    Eq,
    Word,
    Prefix,
    Suffix,
    Contains,
}

#[derive(Debug, Clone, Default)]
struct Compound {
    tag: Option<String>,
    id: Option<String>,
    classes: Vec<String>,
    attrs: Vec<(String, Op, String)>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Comb {
    Descendant,
    Child,
}

/// A selector list: each one is compounds joined right to left.
#[derive(Debug)]
struct Selector(Vec<Vec<(Compound, Option<Comb>)>>);

impl Selector {
    fn parse(s: &str) -> Selector {
        let list = s
            .split(',')
            .map(|one| parse_one(one.trim(), s))
            .collect::<Vec<_>>();
        Selector(list)
    }

    fn matches(&self, e: Element<'_>) -> bool {
        self.0
            .iter()
            .any(|chain| chain_matches(chain, chain.len() - 1, e))
    }
}

/// One selector of a list: `(compound, combinator to the one before it)`.
fn parse_one(s: &str, whole: &str) -> Vec<(Compound, Option<Comb>)> {
    let bad = |why: &str| -> ! { panic!("selector `{whole}`: {why} (see engine_cli::testing)") };
    if s.is_empty() {
        bad("empty");
    }
    let mut out: Vec<(Compound, Option<Comb>)> = Vec::new();
    let mut pending: Option<Comb> = None;
    let chars: Vec<char> = s.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c.is_whitespace() {
            if pending.is_none() && !out.is_empty() {
                pending = Some(Comb::Descendant);
            }
            i += 1;
            continue;
        }
        if c == '>' {
            if out.is_empty() {
                bad("starts with `>`");
            }
            pending = Some(Comb::Child);
            i += 1;
            continue;
        }
        let mut comp = Compound::default();
        let ident = |i: &mut usize| {
            let start = *i;
            while *i < chars.len() && (chars[*i].is_alphanumeric() || "-_".contains(chars[*i])) {
                *i += 1;
            }
            chars[start..*i].iter().collect::<String>()
        };
        if c == '*' {
            i += 1;
        } else if c.is_alphabetic() {
            comp.tag = Some(ident(&mut i).to_ascii_lowercase());
        }
        while i < chars.len() && !chars[i].is_whitespace() && chars[i] != '>' {
            match chars[i] {
                '#' => {
                    i += 1;
                    comp.id = Some(ident(&mut i));
                }
                '.' => {
                    i += 1;
                    comp.classes.push(ident(&mut i));
                }
                '[' => {
                    let end = chars[i..]
                        .iter()
                        .position(|&c| c == ']')
                        .map(|p| p + i)
                        .unwrap_or_else(|| bad("`[` without `]`"));
                    let inner: String = chars[i + 1..end].iter().collect();
                    i = end + 1;
                    let ops = [
                        ("~=", Op::Word),
                        ("^=", Op::Prefix),
                        ("$=", Op::Suffix),
                        ("*=", Op::Contains),
                        ("=", Op::Eq),
                    ];
                    let found = ops.iter().find_map(|(t, op)| {
                        inner.find(t).map(|p| {
                            (
                                inner[..p].trim().to_ascii_lowercase(),
                                op.clone(),
                                inner[p + t.len()..]
                                    .trim()
                                    .trim_matches(|c| c == '"' || c == '\'')
                                    .to_string(),
                            )
                        })
                    });
                    comp.attrs.push(found.unwrap_or_else(|| {
                        (inner.trim().to_ascii_lowercase(), Op::Exists, String::new())
                    }));
                }
                ':' => bad("pseudo-classes are not supported"),
                other => bad(&format!("unexpected `{other}`")),
            }
        }
        out.push((comp, if out.is_empty() { None } else { pending.take() }));
        pending = None;
    }
    if pending == Some(Comb::Child) {
        bad("ends with `>`");
    }
    out
}

fn compound_matches(c: &Compound, e: Element<'_>) -> bool {
    if c.tag.as_deref().is_some_and(|t| t != e.tag()) {
        return false;
    }
    if c.id.as_deref().is_some_and(|id| e.attr("id") != Some(id)) {
        return false;
    }
    if !c.classes.iter().all(|cl| e.has_class(cl)) {
        return false;
    }
    c.attrs.iter().all(|(name, op, want)| {
        let Some(v) = e.attr(name) else {
            return false;
        };
        match op {
            Op::Exists => true,
            Op::Eq => v == want,
            Op::Word => v.split_whitespace().any(|w| w == want),
            Op::Prefix => v.starts_with(want.as_str()),
            Op::Suffix => v.ends_with(want.as_str()),
            Op::Contains => v.contains(want.as_str()),
        }
    })
}

fn chain_matches(chain: &[(Compound, Option<Comb>)], i: usize, e: Element<'_>) -> bool {
    let (comp, comb) = &chain[i];
    if !compound_matches(comp, e) {
        return false;
    }
    if i == 0 {
        return true;
    }
    match comb {
        Some(Comb::Child) => e.parent().is_some_and(|p| chain_matches(chain, i - 1, p)),
        _ => {
            let mut p = e.parent();
            while let Some(x) = p {
                if chain_matches(chain, i - 1, x) {
                    return true;
                }
                p = x.parent();
            }
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: &str = r#"<!doctype html><html><head><title>A &amp; B</title>
        <script>if (a < b && c > d) {}</script></head>
        <body><nav><ul><li><a href="/">Home</a><li class="on x"><a href="/notes/" aria-current=page>Notes</a></ul></nav>
        <main id=content><h1>Notes</h1><p>One<p>Two &lt;3 &#x2014; &#169;<br>
        <form method="post" action="/x/"><input type=hidden name=_csrf value="t&amp;k"><input name="email" required>
        <textarea name=body>a <b> c</textarea><select name=s><option value=1>One<option value=2 selected>Two</select></form>
        <!-- <h1>not this</h1> --></main></body></html>"#;

    #[test]
    fn finds_elements_and_text() {
        let d = Document::parse(PAGE);
        assert_eq!(d.select("title")[0].text(), "A & B");
        assert_eq!(d.select("h1").len(), 1);
        assert_eq!(d.select("h1")[0].text(), "Notes");
        let ps = d.select("main p");
        assert_eq!(ps.len(), 2, "{ps:?}");
        assert_eq!(ps[1].text(), "Two <3 \u{2014} \u{a9}");
        assert_eq!(d.select("nav li").len(), 2);
        assert_eq!(d.select("li.on > a")[0].attr("href"), Some("/notes/"));
        assert_eq!(d.select("a[aria-current=page]")[0].text(), "Notes");
        assert_eq!(d.select("a[href^='/n']").len(), 1);
        assert_eq!(d.select("#content > h1, nav a").len(), 3);
        assert_eq!(d.select("ul > a").len(), 0);
        assert_eq!(d.select("input[name=_csrf]")[0].attr("value"), Some("t&k"));
        assert_eq!(d.select("input[required]").len(), 1);
        assert_eq!(d.select("textarea")[0].text(), "a <b> c");
        assert_eq!(d.select("option[selected]")[0].attr("value"), Some("2"));
        assert_eq!(d.select("script")[0].text(), "if (a < b && c > d) {}");
        assert!(d.select("b").is_empty(), "inside textarea and comment only");
        let form = d.select("form")[0];
        assert_eq!(form.select("input").len(), 2);
    }

    #[test]
    #[should_panic(expected = "pseudo-classes")]
    fn unsupported_selectors_say_so() {
        Document::parse(PAGE).select("li:first-child");
    }
}
