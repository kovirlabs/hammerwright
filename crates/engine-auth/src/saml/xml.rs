//! The XML a SAML response is read with: a small tree built from
//! quick-xml's events, and exclusive canonicalisation of a part of it.
//!
//! It takes less than XML allows, on purpose, as anyone can post a document
//! here: no DTD, so no entities but XML's five; no comments, processing
//! instructions or CDATA (what a signature covers and what a reader sees
//! must be the same text); UTF-8 only; element names in ASCII; and limits on
//! size, depth and the number of elements and attributes.
//!
//! A federation's metadata is read by the same code ([`stream`]), but a part
//! at a time, as it can be a hundred megabytes. Comments are passed over
//! there, as in the canonical form its signature covers.

use std::io::{BufRead, Read};

use quick_xml::events::{BytesStart, Event};

/// The largest document read (responses are a few KiB).
pub const MAX_BYTES: usize = 256 * 1024;
const MAX_DEPTH: usize = 32;
const MAX_ELEMENTS: usize = 4096;
/// Attributes and namespace declarations of one element.
const MAX_ATTRIBUTES: usize = 64;
/// Canonical text repeats namespace declarations, so it can be longer than
/// the document; past this it is refused.
const MAX_CANONICAL: usize = 2 * MAX_BYTES;
/// The same limits for one part of a [`stream`]: an entity's metadata, which
/// may hold logos and hundreds of addresses.
const MAX_PART_BYTES: usize = 2 * 1024 * 1024;
const MAX_PART_ELEMENTS: usize = 32 * 1024;

const XML_NS: &str = "http://www.w3.org/XML/1998/namespace";
const XMLNS_NS: &str = "http://www.w3.org/2000/xmlns/";

/// An element of a [`Doc`], by its place in it.
pub type Node = usize;

#[derive(Debug)]
struct Attr {
    prefix: String,
    local: String,
    ns: String,
    value: String,
}

#[derive(Debug)]
enum Child {
    Element(Node),
    Text(String),
}

#[derive(Debug)]
struct Element {
    parent: Option<Node>,
    prefix: String,
    local: String,
    ns: String,
    /// The namespaces declared here: (prefix, URI), the default's prefix "".
    decls: Vec<(String, String)>,
    attrs: Vec<Attr>,
    children: Vec<Child>,
}

/// A parsed document. The root is element 0.
#[derive(Debug)]
pub struct Doc {
    elements: Vec<Element>,
}

/// XML 1.0's `Char`.
fn is_xml_char(c: char) -> bool {
    matches!(c, '\t' | '\n' | '\r' | ' '..='\u{d7ff}' | '\u{e000}'..='\u{fffd}' | '\u{10000}'..)
}

fn is_name(s: &str) -> bool {
    s.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
}

/// `prefix:local` in its parts.
fn split_name(raw: &[u8]) -> Result<(String, String), String> {
    let name = std::str::from_utf8(raw).map_err(|_| "a name is not UTF-8")?;
    let (prefix, local) = name.split_once(':').unwrap_or(("", name));
    if !is_name(local) || (name.contains(':') && !is_name(prefix)) {
        return Err("an element or attribute name is not supported".into());
    }
    Ok((prefix.into(), local.into()))
}

/// The character `&name;` stands for: one of XML's five, or a number.
fn reference(name: &str) -> Result<char, String> {
    let number = |digits: &str, radix: u32| {
        (!digits.is_empty() && digits.chars().all(|c| c.is_digit(radix)))
            .then(|| u32::from_str_radix(digits, radix).ok())
            .flatten()
            .and_then(char::from_u32)
            .filter(|c| is_xml_char(*c))
    };
    let c = match name {
        "lt" => Some('<'),
        "gt" => Some('>'),
        "amp" => Some('&'),
        "quot" => Some('"'),
        "apos" => Some('\''),
        _ => match name.strip_prefix('#') {
            Some(n) => match n.strip_prefix('x') {
                Some(hex) => number(hex, 16),
                None => number(n, 10),
            },
            None => return Err("entities are not supported".into()),
        },
    };
    c.ok_or_else(|| "a bad character reference".into())
}

/// An attribute's value as XML reads it: references resolved, literal white
/// space made spaces.
fn attribute_value(raw: &str) -> Result<String, String> {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(c) = rest.chars().next() {
        rest = &rest[c.len_utf8()..];
        match c {
            '<' => return Err("a `<` in an attribute".into()),
            '&' => {
                let (name, after) = rest.split_once(';').ok_or("a bare `&`")?;
                out.push(reference(name)?);
                rest = after;
            }
            '\r' => {
                rest = rest.strip_prefix('\n').unwrap_or(rest);
                out.push(' ');
            }
            '\t' | '\n' => out.push(' '),
            c => out.push(c),
        }
    }
    Ok(out)
}

/// What an event did to the tree.
enum Step {
    Opened(Node),
    Closed(Node),
    Other,
}

/// A document being read: the one parser behind [`Doc::parse`] and
/// [`stream`].
struct Builder {
    doc: Doc,
    open: Vec<Node>,
    first: bool,
    /// Pass over comments (else they are refused).
    comments: bool,
    max_elements: usize,
}

impl Builder {
    fn new(comments: bool, max_elements: usize) -> Builder {
        Builder {
            doc: Doc {
                elements: Vec::new(),
            },
            open: Vec::new(),
            first: true,
            comments,
            max_elements,
        }
    }

    fn event(&mut self, ev: Event) -> Result<Step, String> {
        let doc = &mut self.doc;
        let first = std::mem::replace(&mut self.first, false);
        match ev {
            Event::Decl(d) if first => {
                if let Some(enc) = d.encoding() {
                    let enc = enc.map_err(|_| "a bad XML declaration")?;
                    if !enc.eq_ignore_ascii_case(b"utf-8") {
                        return Err("only UTF-8 is supported".into());
                    }
                }
            }
            Event::Start(e) => {
                if self.open.is_empty() && !doc.elements.is_empty() {
                    return Err("more than one root element".into());
                }
                if self.open.len() >= MAX_DEPTH {
                    return Err("elements are nested too deeply".into());
                }
                if doc.elements.len() >= self.max_elements {
                    return Err("too many elements".into());
                }
                let id = doc.element(&e, self.open.last().copied())?;
                self.open.push(id);
                return Ok(Step::Opened(id));
            }
            Event::End(_) => {
                let id = self.open.pop().ok_or("an end tag without its start")?;
                return Ok(Step::Closed(id));
            }
            Event::Text(t) => {
                let t = characters(&t)?;
                if t.contains("]]>") {
                    return Err("a `]]>` in text".into());
                }
                match self.open.last() {
                    Some(at) => doc.text(*at, &t.replace("\r\n", "\n").replace('\r', "\n")),
                    None if t.trim_matches([' ', '\t', '\r', '\n']).is_empty() => {}
                    None => return Err("text outside the root element".into()),
                }
            }
            Event::GeneralRef(g) => {
                let name = std::str::from_utf8(&g).map_err(|_| "text is not UTF-8")?;
                let c = reference(name)?;
                let at = self.open.last().ok_or("text outside the root element")?;
                doc.text(*at, c.encode_utf8(&mut [0; 4]));
            }
            // The text on both sides of it is one text, for a reader as for
            // a signature.
            Event::Comment(_) if self.comments => {}
            Event::DocType(_) => return Err("a document type (DTD) is refused".into()),
            Event::Comment(_) => return Err("comments are refused".into()),
            Event::CData(_) => return Err("CDATA is refused".into()),
            _ => return Err("processing instructions are refused".into()),
        }
        Ok(Step::Other)
    }

    fn finished(&self) -> Result<(), String> {
        if !self.open.is_empty() || self.doc.elements.is_empty() {
            return Err("the document is cut short".into());
        }
        Ok(())
    }
}

/// Text of the document, all of it characters XML allows.
fn characters(raw: &[u8]) -> Result<&str, String> {
    let t = std::str::from_utf8(raw).map_err(|_| "text is not UTF-8")?;
    if !t.chars().all(is_xml_char) {
        return Err("the document has a character XML does not allow".into());
    }
    Ok(t)
}

fn configure<R>(r: &mut quick_xml::Reader<R>) {
    let c = r.config_mut();
    c.check_end_names = true;
    c.allow_unmatched_ends = false;
    c.allow_dangling_amp = false;
    c.expand_empty_elements = true;
}

// ----- a part at a time -----------------------------------------------------------------

/// What [`stream`] is to do with a part.
pub enum Part {
    /// It belongs to the canonical form.
    Content,
    /// It is the signature of the document, left out of the canonical form,
    /// with the `InclusiveNamespaces` prefixes for all of it. Must come
    /// before any other part.
    Signature(Vec<String>),
}

/// What [`stream`] hands a document to.
pub trait Sink {
    /// Whether this element, just opened directly in the document or in
    /// another container, is read a child at a time.
    fn container(&self, doc: &Doc, at: Node) -> bool;
    /// A whole child of a container; it is dropped afterwards. The document
    /// has it and the start tags of the containers around it.
    fn part(&mut self, doc: &Doc, at: Node) -> Result<Part, String>;
    /// The next bytes of the document's canonical form.
    fn canonical(&mut self, bytes: &[u8]);
}

/// A reader that gives out so many bytes until it is told to go on.
struct Budget<R> {
    inner: R,
    left: usize,
}

impl<R: BufRead> Read for Budget<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.fill_buf()?.read(buf)?;
        self.consume(n);
        Ok(n)
    }
}

impl<R: BufRead> BufRead for Budget<R> {
    fn fill_buf(&mut self) -> std::io::Result<&[u8]> {
        let left = self.left;
        let b = self.inner.fill_buf()?;
        if left == 0 && !b.is_empty() {
            return Err(std::io::Error::other(format!(
                "one part of the document is over {} KiB",
                MAX_PART_BYTES / 1024
            )));
        }
        Ok(&b[..b.len().min(left)])
    }

    fn consume(&mut self, n: usize) {
        self.left -= n;
        self.inner.consume(n);
    }
}

/// A container whose end has not come.
struct Container {
    node: Node,
    /// Its start tag is in the canonical form.
    started: bool,
    /// How many declarations were written before it.
    before: usize,
}

/// The canonical form of a document being streamed.
#[derive(Default)]
struct Canon {
    containers: Vec<Container>,
    written: Vec<(String, String)>,
    inclusive: Vec<String>,
}

impl Canon {
    /// Write what is open and not written yet: start tags, and the text in
    /// the innermost container so far.
    fn catch_up(&mut self, doc: &mut Doc, out: &mut String) {
        for c in &mut self.containers {
            if !c.started {
                c.started = true;
                c.before = self.written.len();
                let mut w = refs(&self.written);
                doc.start_tag(c.node, &self.inclusive, &mut w, out);
                let new: Vec<_> = w[c.before..].iter().map(|(p, u)| own(p, u)).collect();
                self.written.extend(new);
            }
            for child in std::mem::take(&mut doc.elements[c.node].children) {
                if let Child::Text(t) = child {
                    escape(out, &t, false);
                }
            }
        }
    }
}

fn own(p: &str, u: &str) -> (String, String) {
    (p.to_string(), u.to_string())
}

fn refs(written: &[(String, String)]) -> Vec<(&str, &str)> {
    written
        .iter()
        .map(|(p, u)| (p.as_str(), u.as_str()))
        .collect()
}

/// Read a document of any length, with the memory of its largest part. A
/// root element that is no container is one part, given to `sink` whole and
/// with nothing of its canonical form.
pub fn stream(input: impl BufRead, sink: &mut impl Sink) -> Result<(), String> {
    let mut r = quick_xml::Reader::from_reader(Budget {
        inner: input,
        left: MAX_PART_BYTES,
    });
    configure(&mut r);
    let mut b = Builder::new(true, MAX_PART_ELEMENTS);
    let mut canon = Canon::default();
    let mut buf = Vec::new();
    let mut out = String::new();
    loop {
        buf.clear();
        let ev = match r.read_event_into(&mut buf) {
            Ok(Event::Eof) => break,
            Ok(ev) => ev,
            Err(quick_xml::Error::Io(e)) => return Err(e.to_string()),
            Err(_) => {
                return Err(format!(
                    "not well-formed XML at byte {}",
                    r.buffer_position()
                ));
            }
        };
        let at = match b.event(ev)? {
            Step::Other => continue,
            Step::Opened(at) => {
                let inside = b.open.len() - 1;
                if inside == canon.containers.len() && sink.container(&b.doc, at) {
                    canon.containers.push(Container {
                        node: at,
                        started: false,
                        before: 0,
                    });
                    r.get_mut().left = MAX_PART_BYTES;
                }
                continue;
            }
            Step::Closed(at) => at,
        };
        if canon.containers.last().is_some_and(|c| c.node == at) {
            canon.catch_up(&mut b.doc, &mut out);
            let e = &b.doc.elements[at];
            end_tag(&mut out, e);
            let c = canon
                .containers
                .pop()
                .ok_or("an end tag without its start")?;
            canon.written.truncate(c.before);
        } else if b.open.len() == canon.containers.len() {
            match sink.part(&b.doc, at)? {
                _ if canon.containers.is_empty() => {}
                Part::Content => {
                    canon.catch_up(&mut b.doc, &mut out);
                    let mut w = refs(&canon.written);
                    let max = out.len() + 2 * MAX_PART_BYTES;
                    b.doc
                        .write(at, None, &canon.inclusive, &mut w, max, &mut out)?;
                }
                Part::Signature(prefixes) => {
                    canon.inclusive = prefixes;
                    canon.catch_up(&mut b.doc, &mut out);
                }
            }
        } else {
            continue;
        }
        sink.canonical(out.as_bytes());
        out.clear();
        r.get_mut().left = MAX_PART_BYTES;
        // Done with it. The root stays: a second one is refused.
        if at != Doc::ROOT {
            b.doc.elements.truncate(at);
        }
    }
    b.finished()
}

impl Doc {
    /// Parse a whole document. The error says what is wrong, without
    /// quoting the document.
    pub fn parse(bytes: &[u8]) -> Result<Doc, String> {
        if bytes.len() > MAX_BYTES {
            return Err(format!("the document is over {} KiB", MAX_BYTES / 1024));
        }
        let text = std::str::from_utf8(bytes).map_err(|_| "the document is not UTF-8")?;
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        let mut r = quick_xml::Reader::from_str(text);
        configure(&mut r);
        let mut b = Builder::new(false, MAX_ELEMENTS);
        loop {
            let ev = r
                .read_event()
                .map_err(|_| format!("not well-formed XML at byte {}", r.buffer_position()))?;
            if matches!(ev, Event::Eof) {
                break;
            }
            b.event(ev)?;
        }
        b.finished()?;
        Ok(b.doc)
    }

    fn element(&mut self, e: &BytesStart, parent: Option<Node>) -> Result<Node, String> {
        let (prefix, local) = split_name(e.name().as_ref())?;
        let mut decls: Vec<(String, String)> = Vec::new();
        let mut attrs: Vec<Attr> = Vec::new();
        for a in e.attributes() {
            let a = a.map_err(|_| "a malformed attribute")?;
            if decls.len() + attrs.len() >= MAX_ATTRIBUTES {
                return Err("too many attributes".into());
            }
            let value = attribute_value(characters(&a.value)?)?;
            let (p, l) = split_name(a.key.as_ref())?;
            let declares = match (p.as_str(), l.as_str()) {
                ("", "xmlns") => Some(String::new()),
                ("xmlns", _) => Some(l.clone()),
                _ => None,
            };
            if let Some(d) = declares {
                if d == "xml"
                    || d == "xmlns"
                    || value == XML_NS
                    || value == XMLNS_NS
                    || (value.is_empty() && !d.is_empty())
                {
                    return Err("a namespace declaration XML does not allow".into());
                }
                decls.push((d, value));
            } else {
                attrs.push(Attr {
                    prefix: p,
                    local: l,
                    ns: String::new(),
                    value,
                });
            }
        }
        let id = self.elements.len();
        self.elements.push(Element {
            parent,
            prefix,
            local,
            ns: String::new(),
            decls,
            attrs: Vec::new(),
            children: Vec::new(),
        });
        let undeclared = || "a namespace prefix is not declared".to_string();
        let prefix = &self.elements[id].prefix;
        let ns = match self.in_scope(id, prefix) {
            Some(ns) => ns.to_string(),
            None if prefix.is_empty() => String::new(),
            None => return Err(undeclared()),
        };
        for a in &mut attrs {
            // An attribute without a prefix is in no namespace.
            if !a.prefix.is_empty() {
                a.ns = self
                    .in_scope(id, &a.prefix)
                    .ok_or_else(undeclared)?
                    .to_string();
            }
        }
        for (n, a) in attrs.iter().enumerate() {
            if attrs[..n]
                .iter()
                .any(|b| (&b.ns, &b.local) == (&a.ns, &a.local))
            {
                return Err("an attribute is there twice".into());
            }
        }
        self.elements[id].ns = ns;
        self.elements[id].attrs = attrs;
        if let Some(p) = parent {
            self.elements[p].children.push(Child::Element(id));
        }
        Ok(id)
    }

    fn text(&mut self, at: Node, t: &str) {
        let children = &mut self.elements[at].children;
        match children.last_mut() {
            Some(Child::Text(s)) => s.push_str(t),
            _ => children.push(Child::Text(t.into())),
        }
    }

    /// The namespace `prefix` means at `at` (`""`: the default one).
    fn in_scope(&self, at: Node, prefix: &str) -> Option<&str> {
        if prefix == "xml" {
            return Some(XML_NS);
        }
        let mut here = Some(at);
        while let Some(n) = here {
            let e = &self.elements[n];
            if let Some((_, uri)) = e.decls.iter().find(|(p, _)| p == prefix) {
                return Some(uri);
            }
            here = e.parent;
        }
        None
    }

    // ----- reading ------------------------------------------------------------------

    pub const ROOT: Node = 0;

    pub fn is(&self, at: Node, ns: &str, local: &str) -> bool {
        let e = &self.elements[at];
        e.ns == ns && e.local == local
    }

    pub fn parent(&self, at: Node) -> Option<Node> {
        self.elements[at].parent
    }

    /// Every element of the document with this name, wherever it is.
    pub fn everywhere(&self, ns: &str, local: &str) -> Vec<Node> {
        (0..self.elements.len())
            .filter(|n| self.is(*n, ns, local))
            .collect()
    }

    /// The elements directly inside `at`.
    pub fn elements(&self, at: Node) -> impl Iterator<Item = Node> + '_ {
        self.elements[at].children.iter().filter_map(|c| match c {
            Child::Element(n) => Some(*n),
            Child::Text(_) => None,
        })
    }

    /// The elements directly inside `at` with this name.
    pub fn children(&self, at: Node, ns: &str, local: &str) -> Vec<Node> {
        self.elements(at)
            .filter(|n| self.is(*n, ns, local))
            .collect()
    }

    /// The one element directly inside `at` with this name; an error when
    /// there is none, or more than one.
    pub fn child(&self, at: Node, ns: &str, local: &str) -> Result<Node, String> {
        match self.children(at, ns, local)[..] {
            [one] => Ok(one),
            [] => Err(format!("there is no {local}")),
            _ => Err(format!("there is more than one {local}")),
        }
    }

    /// An attribute in no namespace.
    pub fn attr(&self, at: Node, name: &str) -> Option<&str> {
        self.elements[at]
            .attrs
            .iter()
            .find(|a| a.ns.is_empty() && a.local == name)
            .map(|a| a.value.as_str())
    }

    /// An attribute in the namespace `ns`.
    pub fn attr_ns(&self, at: Node, ns: &str, name: &str) -> Option<&str> {
        self.elements[at]
            .attrs
            .iter()
            .find(|a| a.ns == ns && a.local == name)
            .map(|a| a.value.as_str())
    }

    /// The text of an element that holds only text, without the white space
    /// around it.
    pub fn value(&self, at: Node) -> Result<String, String> {
        let e = &self.elements[at];
        let mut out = String::new();
        for c in &e.children {
            match c {
                Child::Text(t) => out.push_str(t),
                Child::Element(_) => return Err(format!("{} holds elements", e.local)),
            }
        }
        Ok(out.trim_matches([' ', '\t', '\r', '\n']).to_string())
    }

    /// The element with this `ID`.
    #[cfg(any(test, feature = "softkey"))]
    pub fn with_id(&self, id: &str) -> Option<Node> {
        (0..self.elements.len()).find(|n| self.attr(*n, "ID") == Some(id))
    }

    /// The first element with this local name.
    #[cfg(test)]
    pub fn by_local(&self, local: &str) -> Option<Node> {
        self.elements.iter().position(|e| e.local == local)
    }

    /// Whether every ID in the document, whatever its attribute's case or
    /// namespace, is there once.
    pub fn ids_are_unique(&self) -> bool {
        let mut seen = std::collections::HashSet::new();
        self.elements
            .iter()
            .flat_map(|e| &e.attrs)
            .filter(|a| a.local.eq_ignore_ascii_case("id"))
            .all(|a| seen.insert(a.value.as_str()))
    }

    // ----- canonical form ---------------------------------------------------------------

    /// Exclusive XML Canonicalisation 1.0 (without comments: there are
    /// none) of `at` and what is in it, leaving out the element `without`.
    /// `inclusive` is the `InclusiveNamespaces` prefix list (`#default` as
    /// "").
    pub fn canonical(
        &self,
        at: Node,
        without: Option<Node>,
        inclusive: &[String],
    ) -> Result<Vec<u8>, String> {
        let mut out = String::new();
        self.write(
            at,
            without,
            inclusive,
            &mut Vec::new(),
            MAX_CANONICAL,
            &mut out,
        )?;
        Ok(out.into_bytes())
    }

    /// `written`: the declarations the output's enclosing elements have,
    /// innermost last.
    fn write<'a>(
        &'a self,
        at: Node,
        without: Option<Node>,
        inclusive: &'a [String],
        written: &mut Vec<(&'a str, &'a str)>,
        max: usize,
        out: &mut String,
    ) -> Result<(), String> {
        let before = written.len();
        self.start_tag(at, inclusive, written, out);
        let e = &self.elements[at];
        for c in &e.children {
            match c {
                Child::Text(t) => escape(out, t, false),
                Child::Element(n) if Some(*n) == without => {}
                Child::Element(n) => self.write(*n, without, inclusive, written, max, out)?,
            }
            if out.len() > max {
                return Err("the canonical form is too long".into());
            }
        }
        end_tag(out, e);
        written.truncate(before);
        Ok(())
    }

    /// The start tag of `at`; what it declares is added to `written`.
    fn start_tag<'a>(
        &'a self,
        at: Node,
        inclusive: &'a [String],
        written: &mut Vec<(&'a str, &'a str)>,
        out: &mut String,
    ) {
        let e = &self.elements[at];
        let mut prefixes: Vec<&str> = std::iter::once(e.prefix.as_str())
            .chain(
                e.attrs
                    .iter()
                    .map(|a| a.prefix.as_str())
                    .filter(|p| !p.is_empty()),
            )
            .chain(inclusive.iter().map(String::as_str))
            .filter(|p| *p != "xml")
            .collect();
        // By prefix, the default namespace first.
        prefixes.sort_unstable();
        prefixes.dedup();
        out.push('<');
        push_name(out, &e.prefix, &e.local);
        for p in prefixes {
            let uri = self.in_scope(at, p).unwrap_or("");
            let has = written
                .iter()
                .rev()
                .find(|(w, _)| *w == p)
                .map_or("", |(_, u)| u);
            if uri == has {
                continue;
            }
            out.push_str(if p.is_empty() { " xmlns" } else { " xmlns:" });
            out.push_str(p);
            out.push_str("=\"");
            escape(out, uri, true);
            out.push('"');
            written.push((p, uri));
        }
        let mut attrs: Vec<&Attr> = e.attrs.iter().collect();
        attrs.sort_unstable_by_key(|a| (a.ns.as_str(), a.local.as_str()));
        for a in attrs {
            out.push(' ');
            push_name(out, &a.prefix, &a.local);
            out.push_str("=\"");
            escape(out, &a.value, true);
            out.push('"');
        }
        out.push('>');
    }
}

fn end_tag(out: &mut String, e: &Element) {
    out.push_str("</");
    push_name(out, &e.prefix, &e.local);
    out.push('>');
}

fn push_name(out: &mut String, prefix: &str, local: &str) {
    if !prefix.is_empty() {
        out.push_str(prefix);
        out.push(':');
    }
    out.push_str(local);
}

/// Canonical XML's escapes, also right for any XML this module's users
/// write.
pub fn escape(out: &mut String, s: &str, attribute: bool) {
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' if !attribute => out.push_str("&gt;"),
            '"' if attribute => out.push_str("&quot;"),
            '\t' if attribute => out.push_str("&#x9;"),
            '\n' if attribute => out.push_str("&#xA;"),
            '\r' => out.push_str("&#xD;"),
            c => out.push(c),
        }
    }
}

/// `s` as the value of a double-quoted attribute.
pub fn attr(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    escape(&mut out, s, true);
    out
}
