//! Quality checks before publish (spec v1.2): one page's rendered HTML
//! checked for broken internal links, images without alt text, headings
//! out of order, a missing or long title or description, and a missing
//! language. External links are listed, never fetched.
//!
//! The page is the draft rendered as the public would see it; the links,
//! images and headings are those inside its `<main>` (the editor's
//! content; the theme's own chrome is the theme's to fix, and
//! `scripts/check-a11y.sh` checks it). Title, description and language
//! are read from the whole page. Scanning is one pass over the HTML with
//! no tree built: the renderer's output is well formed, and an odd page
//! can only make a check report more, never panic.

use std::collections::HashSet;

/// One check.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Check {
    /// Internal links resolve to a published or same-release page.
    Links,
    /// Images have alt text.
    Alt,
    /// Headings never skip a level going down.
    Headings,
    /// A title, at most [`TITLE_MAX`] characters.
    Title,
    /// A description, at most [`DESCRIPTION_MAX`] characters.
    Description,
    /// The page's language (`<html lang>`).
    Language,
}

impl Check {
    pub const ALL: [Check; 6] = [
        Check::Links,
        Check::Alt,
        Check::Headings,
        Check::Title,
        Check::Description,
        Check::Language,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Check::Links => "links",
            Check::Alt => "alt",
            Check::Headings => "headings",
            Check::Title => "title",
            Check::Description => "description",
            Check::Language => "language",
        }
    }

    pub fn parse(s: &str) -> Option<Check> {
        Check::ALL.into_iter().find(|c| c.as_str() == s)
    }

    /// The reversible default: broken internal links and missing alt text
    /// block; the rest warn.
    pub fn default_severity(self) -> Severity {
        match self {
            Check::Links | Check::Alt => Severity::Block,
            _ => Severity::Warn,
        }
    }
}

/// What a failed check does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Severity {
    /// Publishing is refused; nobody may waive it.
    Block,
    /// Shown; an editor who may publish can override it with a reason.
    Warn,
}

impl Severity {
    pub fn as_str(self) -> &'static str {
        match self {
            Severity::Block => "block",
            Severity::Warn => "warn",
        }
    }

    pub fn parse(s: &str) -> Option<Severity> {
        match s {
            "block" => Some(Severity::Block),
            "warn" => Some(Severity::Warn),
            _ => None,
        }
    }
}

/// Each check's severity. Stored as `check=severity` pairs separated by
/// commas, only those that differ from the default (`''` is all defaults).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rules([Severity; 6]);

impl Default for Rules {
    fn default() -> Self {
        Rules(Check::ALL.map(Check::default_severity))
    }
}

impl Rules {
    pub fn get(&self, c: Check) -> Severity {
        self.0[c as usize]
    }

    pub fn set(&mut self, c: Check, s: Severity) {
        self.0[c as usize] = s;
    }

    /// Unknown checks or severities are ignored (a newer release's rules
    /// read by an older one keep their defaults).
    pub fn parse(s: &str) -> Rules {
        let mut r = Rules::default();
        for pair in s.split(',') {
            if let Some((c, v)) = pair.trim().split_once('=')
                && let (Some(c), Some(v)) = (Check::parse(c.trim()), Severity::parse(v.trim()))
            {
                r.set(c, v);
            }
        }
        r
    }

    pub fn to_text(&self) -> String {
        Check::ALL
            .into_iter()
            .filter(|c| self.get(*c) != c.default_severity())
            .map(|c| format!("{}={}", c.as_str(), self.get(c).as_str()))
            .collect::<Vec<_>>()
            .join(",")
    }
}

/// Longest title before it is cut in search results (characters).
pub const TITLE_MAX: usize = 60;
/// Longest description before it is cut in search results (characters).
pub const DESCRIPTION_MAX: usize = 160;

/// One failed check: `detail` is data (a link, an image's address, the
/// headings, a length), shown beside the check's label.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Finding {
    pub check: Check,
    pub severity: Severity,
    pub detail: String,
}

/// A page's results.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Report {
    pub findings: Vec<Finding>,
    /// External links, listed for a person to follow (never fetched).
    pub external: Vec<String>,
}

impl Report {
    pub fn blocks(&self) -> bool {
        self.findings.iter().any(|f| f.severity == Severity::Block)
    }

    pub fn warns(&self) -> bool {
        self.findings.iter().any(|f| f.severity == Severity::Warn)
    }
}

/// What [`scan`] read from a page.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Scan {
    /// `href`s of `<a>` inside `<main>`, entities decoded.
    pub links: Vec<String>,
    /// `src` and `alt` (if any) of `<img>` inside `<main>`.
    pub images: Vec<(String, Option<String>)>,
    /// Heading levels inside `<main>`, in order.
    pub headings: Vec<u8>,
    pub title: Option<String>,
    pub description: Option<String>,
    pub lang: Option<String>,
}

/// Read a page in one pass.
pub fn scan(html: &str) -> Scan {
    let mut out = Scan::default();
    // Whether the page has a <main> at all: without one, the whole body
    // counts as the content.
    let has_main = find_tag(html, "main");
    let mut in_main = !has_main;
    let mut title_from: Option<usize> = None;
    let mut i = 0;
    while let Some(off) = html[i..].find('<') {
        let at = i + off;
        let rest = &html[at..];
        if rest.starts_with("<!--") {
            i = match rest.find("-->") {
                Some(e) => at + e + 3,
                None => break,
            };
            continue;
        }
        let Some(end) = tag_end(rest) else { break };
        let tag = &rest[1..end];
        i = at + end + 1;
        let closing = tag.starts_with('/');
        let body = tag.trim_start_matches('/');
        let name_len = body
            .find(|c: char| c.is_ascii_whitespace() || c == '/' || c == '>')
            .unwrap_or(body.len());
        let name = body[..name_len].to_ascii_lowercase();
        let attrs = &body[name_len..];
        match (name.as_str(), closing) {
            ("script" | "style", false) => {
                // Raw text: skip to its end tag.
                let close = format!("</{name}");
                i = match html[i..].to_ascii_lowercase().find(&close) {
                    Some(e) => i + e,
                    None => break,
                };
            }
            ("main", c) if has_main => in_main = !c,
            ("html", false) if out.lang.is_none() => out.lang = attr(attrs, "lang"),
            ("title", false) if out.title.is_none() => title_from = Some(i),
            ("title", true) => {
                if let Some(f) = title_from.take() {
                    out.title = Some(text(&html[f..at]));
                }
            }
            ("meta", false)
                if out.description.is_none()
                    && attr(attrs, "name")
                        .is_some_and(|n| n.eq_ignore_ascii_case("description")) =>
            {
                out.description = Some(attr(attrs, "content").unwrap_or_default());
            }
            ("a", false) if in_main => {
                if let Some(h) = attr(attrs, "href") {
                    out.links.push(h);
                }
            }
            ("img", false) if in_main => out
                .images
                .push((attr(attrs, "src").unwrap_or_default(), attr(attrs, "alt"))),
            (h, false) if in_main && h.len() == 2 && h.starts_with('h') => {
                if let Some(l @ b'1'..=b'6') = h.as_bytes().get(1).copied() {
                    out.headings.push(l - b'0');
                }
            }
            _ => {}
        }
    }
    out
}

/// Whether `<name` opens a tag anywhere (outside comments is close
/// enough: a `<main` in a comment only narrows what is checked).
fn find_tag(html: &str, name: &str) -> bool {
    let pat = format!("<{name}");
    html.match_indices(&pat).any(|(i, _)| {
        html[i + pat.len()..]
            .chars()
            .next()
            .is_some_and(|c| c == '>' || c.is_ascii_whitespace())
    })
}

/// Where the tag starting at `s[0] == '<'` ends (the `>`), skipping quoted
/// attribute values.
fn tag_end(s: &str) -> Option<usize> {
    let mut quote: Option<u8> = None;
    for (i, c) in s.bytes().enumerate().skip(1) {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some(_), _) => {}
            (None, b'"' | b'\'') => quote = Some(c),
            (None, b'>') => return Some(i),
            _ => {}
        }
    }
    None
}

/// An attribute's value (decoded), `Some("")` for one without a value.
fn attr(attrs: &str, want: &str) -> Option<String> {
    let b = attrs.as_bytes();
    let mut i = 0;
    while i < b.len() {
        while i < b.len() && (b[i].is_ascii_whitespace() || b[i] == b'/') {
            i += 1;
        }
        let start = i;
        while i < b.len() && !b[i].is_ascii_whitespace() && b[i] != b'=' && b[i] != b'/' {
            i += 1;
        }
        if start == i {
            break;
        }
        let name = &attrs[start..i];
        while i < b.len() && b[i].is_ascii_whitespace() {
            i += 1;
        }
        let value = if i < b.len() && b[i] == b'=' {
            i += 1;
            while i < b.len() && b[i].is_ascii_whitespace() {
                i += 1;
            }
            if i < b.len() && (b[i] == b'"' || b[i] == b'\'') {
                let q = b[i];
                let s = i + 1;
                let e = attrs[s..]
                    .bytes()
                    .position(|c| c == q)
                    .map_or(b.len(), |p| s + p);
                i = (e + 1).min(b.len());
                &attrs[s..e]
            } else {
                let s = i;
                while i < b.len() && !b[i].is_ascii_whitespace() {
                    i += 1;
                }
                &attrs[s..i]
            }
        } else {
            ""
        };
        if name.eq_ignore_ascii_case(want) {
            return Some(decode(value));
        }
    }
    None
}

/// Text with tags removed, entities decoded and white space collapsed.
fn text(html: &str) -> String {
    let mut s = String::with_capacity(html.len());
    let mut in_tag = false;
    for c in html.chars() {
        match c {
            '<' => in_tag = true,
            '>' => in_tag = false,
            c if !in_tag => s.push(c),
            _ => {}
        }
    }
    decode(&s).split_whitespace().collect::<Vec<_>>().join(" ")
}

/// HTML's common entities and character references.
fn decode(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(p) = rest.find('&') {
        out.push_str(&rest[..p]);
        rest = &rest[p..];
        let Some(semi) = rest[..rest.len().min(12)].find(';') else {
            out.push('&');
            rest = &rest[1..];
            continue;
        };
        let ent = &rest[1..semi];
        let ch = match ent {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            "nbsp" => Some('\u{a0}'),
            e if e.starts_with("#x") || e.starts_with("#X") => u32::from_str_radix(&e[2..], 16)
                .ok()
                .and_then(char::from_u32),
            e if e.starts_with('#') => e[1..].parse().ok().and_then(char::from_u32),
            _ => None,
        };
        match ch {
            Some(c) => {
                out.push(c);
                rest = &rest[semi + 1..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// What a link points at.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    /// A page of this site, by its normalised path (`/a/b/`).
    Page(String),
    /// An `http(s)` address elsewhere.
    External(String),
    /// Not checked: an anchor on the same page, a file or asset, the admin,
    /// `mailto:`, `tel:` and other schemes.
    Other,
}

/// Classify `href` found on the page at `base` (a path ending in `/`).
/// `public_url` is the site's public address: links written with it are
/// internal.
pub fn target(href: &str, base: &str, public_url: &str) -> Target {
    let href = href.trim();
    let public = public_url.trim_end_matches('/');
    let path = if !public.is_empty()
        && let Some(rest) = href.strip_prefix(public)
        && (rest.is_empty() || rest.starts_with(['/', '?', '#']))
    {
        if rest.is_empty() { "/" } else { rest }.to_string()
    } else if href.starts_with("//") {
        return Target::External(format!("https:{href}"));
    } else if href.starts_with('/') {
        href.to_string()
    } else if href.starts_with('#') || href.is_empty() {
        return Target::Other;
    } else if let Some(colon) = href.find(':')
        && !href[..colon].contains(['/', '?', '#'])
    {
        let scheme = href[..colon].to_ascii_lowercase();
        return if scheme == "http" || scheme == "https" {
            Target::External(href.to_string())
        } else {
            Target::Other
        };
    } else {
        // Relative to the page.
        format!("{}{href}", base)
    };
    let path = path
        .split(['#', '?'])
        .next()
        .unwrap_or_default()
        .to_string();
    if path.starts_with("/admin/")
        || path == "/admin"
        || path.starts_with("/_engine/")
        || path.starts_with("/assets/")
        || path.starts_with("/media/")
    {
        return Target::Other;
    }
    // `.` and `..` segments.
    let mut segs: Vec<&str> = Vec::new();
    for s in path.split('/') {
        match s {
            "" | "." => {}
            ".." => {
                segs.pop();
            }
            s => segs.push(s),
        }
    }
    // A last segment with an extension is a file, not a page.
    if segs.last().is_some_and(|s| s.contains('.')) {
        return Target::Other;
    }
    let mut p = String::from("/");
    for s in segs {
        p.push_str(s);
        p.push('/');
    }
    Target::Page(p)
}

/// Check a scanned page. `resolves` says whether a page path exists on the
/// site the page is checked against (published pages, paths with a
/// redirect, and with a release its own drafts); it is asked once per
/// distinct path.
pub fn check(
    page: &Scan,
    base: &str,
    public_url: &str,
    rules: &Rules,
    mut resolves: impl FnMut(&str) -> bool,
) -> Report {
    let mut r = Report::default();
    let add = |r: &mut Report, check: Check, detail: String| {
        r.findings.push(Finding {
            check,
            severity: rules.get(check),
            detail,
        })
    };
    let mut seen: HashSet<String> = HashSet::new();
    for href in &page.links {
        match target(href, base, public_url) {
            Target::Page(p) => {
                if p == base {
                    continue;
                }
                if seen.insert(p.clone()) && !resolves(&p) {
                    add(&mut r, Check::Links, href.clone());
                }
            }
            Target::External(u) => {
                if !r.external.contains(&u) {
                    r.external.push(u);
                }
            }
            Target::Other => {}
        }
    }
    for (src, alt) in &page.images {
        if alt.as_deref().is_none_or(|a| a.trim().is_empty()) {
            add(&mut r, Check::Alt, src.clone());
        }
    }
    let mut last: Option<u8> = None;
    for &h in &page.headings {
        if let Some(l) = last
            && h > l + 1
        {
            add(&mut r, Check::Headings, format!("h{l} → h{h}"));
        }
        last = Some(h);
    }
    match page.title.as_deref().map(str::trim) {
        None | Some("") => add(&mut r, Check::Title, String::new()),
        Some(t) if t.chars().count() > TITLE_MAX => {
            add(&mut r, Check::Title, t.chars().count().to_string())
        }
        _ => {}
    }
    match page.description.as_deref().map(str::trim) {
        None | Some("") => add(&mut r, Check::Description, String::new()),
        Some(d) if d.chars().count() > DESCRIPTION_MAX => {
            add(&mut r, Check::Description, d.chars().count().to_string())
        }
        _ => {}
    }
    if page.lang.as_deref().is_none_or(|l| l.trim().is_empty()) {
        add(&mut r, Check::Language, String::new());
    }
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    const PUBLIC: &str = "https://example.test";

    fn page(main: &str) -> String {
        format!(
            "<!doctype html><html lang=\"en\"><head><title>A page</title>\
             <meta name=\"description\" content=\"About the page.\"></head>\
             <body><nav><a href=\"/nowhere/\">x</a><img src=\"/logo.svg\"></nav>\
             <main>{main}</main></body></html>"
        )
    }

    fn run(html: &str, rules: &Rules) -> Report {
        check(&scan(html), "/news/a/", PUBLIC, rules, |p| {
            ["/", "/about/", "/news/b/"].contains(&p)
        })
    }

    fn checks(r: &Report) -> Vec<(Check, Severity)> {
        r.findings.iter().map(|f| (f.check, f.severity)).collect()
    }

    #[test]
    fn a_clean_page_passes_and_the_theme_outside_main_is_not_checked() {
        let r = run(
            &page(
                "<h2>One</h2><h3>Two</h3><p><a href=\"/about/\">About</a> <a href=\"../b/#x\">B</a> <img src=\"/a.png\" alt=\"A cat\"></p>",
            ),
            &Rules::default(),
        );
        assert_eq!(r, Report::default());
    }

    #[test]
    fn broken_internal_links_block_by_default_and_are_named_once() {
        let r = run(
            &page(
                "<a href=\"/gone/\">x</a><a href=\"https://example.test/gone/?q=1\">y</a><a href=\"/about\">ok</a>",
            ),
            &Rules::default(),
        );
        assert_eq!(checks(&r), vec![(Check::Links, Severity::Block)]);
        assert_eq!(r.findings[0].detail, "/gone/");
        assert!(r.blocks());
    }

    #[test]
    fn external_links_are_listed_not_fetched() {
        let r = run(
            &page(
                "<a href=\"https://other.test/x\">o</a><a href=\"https://other.test/x\">o</a><a href=\"mailto:a@b.test\">m</a><a href=\"#top\">t</a><a href=\"/files/a.pdf\">f</a>",
            ),
            &Rules::default(),
        );
        assert!(r.findings.is_empty());
        assert_eq!(r.external, vec!["https://other.test/x".to_string()]);
    }

    #[test]
    fn images_without_alt_text_block() {
        let r = run(
            &page(
                "<img src=\"/a.png\"><img src=\"/b.png\" alt=\"\"><img src=\"/c.png\" alt=\" ok \">",
            ),
            &Rules::default(),
        );
        assert_eq!(
            r.findings
                .iter()
                .map(|f| f.detail.as_str())
                .collect::<Vec<_>>(),
            ["/a.png", "/b.png"]
        );
        assert!(r.blocks());
    }

    #[test]
    fn a_skipped_heading_level_warns() {
        let r = run(
            &page("<h2>a</h2><h4>b</h4><h2>c</h2><h3>d</h3>"),
            &Rules::default(),
        );
        assert_eq!(checks(&r), vec![(Check::Headings, Severity::Warn)]);
        assert_eq!(r.findings[0].detail, "h2 → h4");
        assert!(!r.blocks() && r.warns());
    }

    #[test]
    fn title_description_and_language_warn_when_missing_or_long() {
        let html = "<html><head><title> </title></head><body><main></main></body></html>";
        let r = run(html, &Rules::default());
        assert_eq!(
            checks(&r),
            vec![
                (Check::Title, Severity::Warn),
                (Check::Description, Severity::Warn),
                (Check::Language, Severity::Warn)
            ]
        );
        let long = format!(
            "<html lang=\"fr\"><title>{}</title><meta content=\"{}\" name=\"description\"><main></main>",
            "t".repeat(61),
            "d".repeat(161)
        );
        let r = run(&long, &Rules::default());
        assert_eq!(
            r.findings
                .iter()
                .map(|f| f.detail.as_str())
                .collect::<Vec<_>>(),
            ["61", "161"]
        );
    }

    #[test]
    fn severities_follow_the_rules_and_round_trip_as_text() {
        let mut rules = Rules::default();
        assert_eq!(rules.to_text(), "");
        rules.set(Check::Alt, Severity::Warn);
        rules.set(Check::Headings, Severity::Block);
        let t = rules.to_text();
        assert_eq!(t, "alt=warn,headings=block");
        assert_eq!(Rules::parse(&t), rules);
        assert_eq!(Rules::parse("bogus=block, links = warn,alt=never"), {
            let mut r = Rules::default();
            r.set(Check::Links, Severity::Warn);
            r
        });
        let r = run(&page("<img src=\"/a.png\"><h2>a</h2><h5>b</h5>"), &rules);
        assert_eq!(
            checks(&r),
            vec![
                (Check::Alt, Severity::Warn),
                (Check::Headings, Severity::Block)
            ]
        );
    }

    #[test]
    fn scan_skips_comments_scripts_and_quoted_brackets() {
        let s = scan(
            "<html lang=\"de\"><main><!-- <a href=\"/c/\"> --><script>var a = '<a href=\"/s/\">';</script>\
             <a title=\"a > b\" href=\"/x/?a=1&amp;b=2\">x</a></main>",
        );
        assert_eq!(s.links, vec!["/x/?a=1&b=2".to_string()]);
        assert_eq!(s.lang.as_deref(), Some("de"));
    }

    #[test]
    fn targets() {
        assert_eq!(target("sub", "/a/", PUBLIC), Target::Page("/a/sub/".into()));
        assert_eq!(
            target("https://example.test", "/a/", PUBLIC),
            Target::Page("/".into())
        );
        assert_eq!(
            target("//cdn.test/x", "/a/", PUBLIC),
            Target::External("https://cdn.test/x".into())
        );
        assert_eq!(target("/admin/content/", "/a/", PUBLIC), Target::Other);
        assert_eq!(target("tel:123", "/a/", PUBLIC), Target::Other);
        assert_eq!(
            target("https://example.testing/", "/a/", PUBLIC),
            Target::External("https://example.testing/".into())
        );
    }
}
