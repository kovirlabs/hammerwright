//! Redirects served from the published output (the contrib set's
//! redirects manager; DECISIONS.md, "Contrib set and SEO").
//!
//! The redirects are kept in the site's database (engine-content's
//! `redirects`), and every change is written to [`FILE`] in the output
//! folder, one line per redirect:
//!
//! ```text
//! # hammerwright redirects 1
//! 301  /old-page/  /new-page/
//! 410  /gone/
//! 302  /promo/  https://shop.example.org/winter/
//! ```
//!
//! The file server reads it into memory ([`Table`]) and answers a request
//! for a path that has no file from that table: no database query, and a
//! request that finds its file never looks at it. The file is a dotfile, so
//! the front door never serves it by name.
//!
//! The checks here ([`check_from`], [`check_to`], [`find_loop`]) are the
//! only way into the file: the admin, the import and the redirect added
//! when a published slug changes all go through them, and the reader skips
//! a line that fails them.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// The redirect file's name in the output folder.
pub const FILE: &str = ".engine-redirects";

const HEADER: &str = "# hammerwright redirects 1";

/// Longest source path or target, in bytes.
pub const MAX_LEN: usize = 2000;

/// The statuses a redirect may answer with.
pub const STATUSES: [u16; 3] = [301, 302, 410];

/// How many redirects one target may chain through before it is refused
/// as too long (each hop is a round trip for the visitor).
pub const MAX_HOPS: usize = 5;

/// Paths the engine answers itself: never the source of a redirect.
const RESERVED: [&str; 5] = ["/admin", "/_engine", "/account", "/api", "/media"];

/// One redirect.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Redirect {
    pub from: String,
    /// Empty for `410`.
    pub to: String,
    pub status: u16,
}

fn bad_char(c: char) -> bool {
    c.is_control() || c.is_whitespace() || c == '\\' || c == '"' || c == '<' || c == '>'
}

/// A source path, checked: it starts with one `/`, has no query, fragment,
/// `..` segment, space or control character, and is not one of the
/// engine's own paths. Returns it as stored.
pub fn check_from(from: &str) -> Result<String, String> {
    let from = from.trim();
    if from.is_empty() {
        return Err("is required".into());
    }
    if !from.starts_with('/') || from.starts_with("//") {
        return Err("must be a path on this site, starting with one `/`".into());
    }
    if from.len() > MAX_LEN {
        return Err(format!("is longer than {MAX_LEN} characters"));
    }
    if from.contains('?') || from.contains('#') {
        return Err("must be a path without `?` or `#`".into());
    }
    if from.chars().any(bad_char) {
        return Err("must not contain spaces, quotes, `\\`, `<`, `>` or control characters".into());
    }
    if from.split('/').any(|s| s == ".." || s == ".") {
        return Err("must not contain `.` or `..` segments".into());
    }
    if from.split('/').any(|s| s.starts_with('.') && !s.is_empty()) {
        return Err("must not name a hidden file".into());
    }
    if RESERVED.iter().any(|r| {
        from.strip_prefix(r)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
    }) {
        return Err("is one of the engine's own paths".into());
    }
    if from == "/" {
        return Err("cannot be the home page".into());
    }
    Ok(from.to_string())
}

/// A target, checked: a path on this site (starting with one `/`) or an
/// `http://` / `https://` address with a host and no user name, with no
/// space, quote, backslash or control character. A redirect never sends a
/// visitor to `javascript:`, `data:` or a protocol-relative `//host`.
pub fn check_to(to: &str) -> Result<String, String> {
    let to = to.trim();
    if to.is_empty() {
        return Err("is required (except for 410 Gone)".into());
    }
    if to.len() > MAX_LEN {
        return Err(format!("is longer than {MAX_LEN} characters"));
    }
    if to.chars().any(bad_char) {
        return Err("must not contain spaces, quotes, `\\`, `<`, `>` or control characters".into());
    }
    if to.starts_with('/') {
        if to.starts_with("//") {
            return Err("must be a path starting with one `/`, or a full http(s) address".into());
        }
        return Ok(to.to_string());
    }
    let rest = to
        .strip_prefix("https://")
        .or_else(|| to.strip_prefix("http://"))
        .ok_or("must be a path starting with `/`, or a full http:// or https:// address")?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() {
        return Err("must name a host".into());
    }
    if authority.contains('@') {
        return Err("must not contain a user name (`@` before the host)".into());
    }
    let host = authority
        .rsplit_once(':')
        .filter(|(_, port)| !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()))
        .map_or(authority, |(h, _)| h);
    if host.is_empty()
        || !host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'[' | b']' | b':'))
    {
        return Err("must name a valid host".into());
    }
    Ok(to.to_string())
}

/// A status, checked.
pub fn check_status(status: u16) -> Result<u16, String> {
    if STATUSES.contains(&status) {
        Ok(status)
    } else {
        Err("must be 301 (moved permanently), 302 (found, temporary) or 410 (gone)".into())
    }
}

/// The path a target leads to on this site (its query and fragment cut),
/// or `None` for an outside address.
fn local_path(to: &str) -> Option<&str> {
    if to.starts_with('/') && !to.starts_with("//") {
        to.split(['?', '#']).next()
    } else {
        None
    }
}

/// Both spellings of a path: with and without its trailing slash.
pub fn twins(path: &str) -> [String; 2] {
    match path.strip_suffix('/') {
        Some(p) if !p.is_empty() => [path.to_string(), p.to_string()],
        _ => [path.to_string(), format!("{path}/")],
    }
}

/// The chain a new redirect `from → to` would make with `existing` (the
/// other redirects, keyed by source) if it loops back to `from` or runs
/// longer than [`MAX_HOPS`]: the paths in order, for the error message.
/// `None` when it ends, at a page or outside the site, in time.
pub fn find_loop(existing: &HashMap<String, String>, from: &str, to: &str) -> Option<Vec<String>> {
    let mut chain = vec![from.to_string()];
    let mut next = local_path(to).map(str::to_string);
    let start = twins(from);
    while let Some(p) = next {
        chain.push(p.clone());
        if twins(&p).iter().any(|t| start.contains(t)) || chain.len() > MAX_HOPS + 1 {
            return Some(chain);
        }
        next = twins(&p)
            .iter()
            .find_map(|t| existing.get(t))
            .and_then(|t| local_path(t).map(str::to_string));
    }
    None
}

/// The file's text for `list` (sorted by source, so an unchanged list
/// writes the same bytes).
pub fn to_file(list: &[Redirect]) -> String {
    let mut sorted: Vec<&Redirect> = list.iter().collect();
    sorted.sort_by(|a, b| a.from.cmp(&b.from));
    let mut s = String::with_capacity(32 + list.len() * 48);
    s.push_str(HEADER);
    s.push('\n');
    for r in sorted {
        s.push_str(&r.status.to_string());
        s.push('\t');
        s.push_str(&r.from);
        if !r.to.is_empty() {
            s.push('\t');
            s.push_str(&r.to);
        }
        s.push('\n');
    }
    s
}

/// The redirects in a file's text. A line that fails the checks is
/// skipped and reported in the second list; the rest still apply.
pub fn parse(text: &str) -> (Vec<Redirect>, Vec<String>) {
    let mut out = Vec::new();
    let mut bad = Vec::new();
    for (n, line) in text.lines().enumerate() {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut parts = line.split('\t');
        let (status, from, to) = (parts.next(), parts.next(), parts.next().unwrap_or(""));
        let r = (|| -> Result<Redirect, String> {
            let status: u16 = status.and_then(|s| s.parse().ok()).ok_or("no status")?;
            let status = check_status(status)?;
            let from = check_from(from.ok_or("no source")?)?;
            let to = if status == 410 {
                String::new()
            } else {
                check_to(to)?
            };
            Ok(Redirect { from, to, status })
        })();
        match r {
            Ok(r) => out.push(r),
            Err(e) => bad.push(format!("line {}: {e}", n + 1)),
        }
    }
    (out, bad)
}

/// Write `list` to `dir`'s redirect file atomically (a temporary file
/// renamed over it), unless it already holds exactly that.
pub fn write(dir: &Path, list: &[Redirect]) -> std::io::Result<bool> {
    let body = to_file(list);
    let path = dir.join(FILE);
    if std::fs::read(&path).is_ok_and(|old| old == body.as_bytes()) {
        return Ok(false);
    }
    std::fs::create_dir_all(dir)?;
    let tmp = dir.join(format!("{FILE}.{}.tmp", std::process::id()));
    std::fs::write(&tmp, body.as_bytes())?;
    std::fs::rename(&tmp, &path)?;
    Ok(true)
}

/// What a request finds: the status and, unless it is `410`, where to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub status: u16,
    pub to: String,
}

type Map = HashMap<String, (u16, Arc<str>)>;

#[derive(Default, PartialEq, Eq, Clone, Copy)]
struct Stamp {
    len: u64,
    modified_ns: u128,
}

/// The redirects of one output folder, in memory. The file is looked at
/// again at most once a second, and read again only when its size or time
/// changed; a file that cannot be read keeps the table it had.
pub struct Table {
    file: PathBuf,
    map: RwLock<(Stamp, Arc<Map>)>,
    /// Milliseconds since the epoch of the last look at the file.
    looked: AtomicU64,
}

impl Table {
    pub fn new(root: &Path) -> Table {
        Table {
            file: root.join(FILE),
            map: RwLock::new((Stamp::default(), Arc::new(Map::new()))),
            looked: AtomicU64::new(0),
        }
    }

    fn now_ms() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or(Duration::ZERO)
            .as_millis() as u64
    }

    fn refresh(&self) {
        let now = Self::now_ms();
        let last = self.looked.load(Ordering::Relaxed);
        if now.saturating_sub(last) < 1000
            || self
                .looked
                .compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed)
                .is_err()
        {
            return;
        }
        let stamp = match std::fs::metadata(&self.file) {
            Ok(m) => Stamp {
                len: m.len(),
                modified_ns: m
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map_or(0, |d| d.as_nanos()),
            },
            Err(_) => Stamp::default(),
        };
        if self.map.read().unwrap_or_else(|p| p.into_inner()).0 == stamp {
            return;
        }
        let map = if stamp == Stamp::default() {
            Map::new()
        } else {
            match std::fs::read_to_string(&self.file) {
                Ok(text) => {
                    let (list, bad) = parse(&text);
                    for b in bad.iter().take(5) {
                        eprintln!("redirects: {}: skipped {b}", self.file.display());
                    }
                    list.into_iter()
                        .map(|r| (r.from, (r.status, Arc::from(r.to.as_str()))))
                        .collect()
                }
                Err(e) => {
                    // Keep what we had; look again in a second.
                    eprintln!("redirects: reading {}: {e}", self.file.display());
                    return;
                }
            }
        };
        *self.map.write().unwrap_or_else(|p| p.into_inner()) = (stamp, Arc::new(map));
    }

    /// The redirect for `path` (either spelling of a trailing slash), if
    /// any.
    pub fn lookup(&self, path: &str) -> Option<Found> {
        self.refresh();
        let map = self.map.read().unwrap_or_else(|p| p.into_inner()).1.clone();
        if map.is_empty() {
            return None;
        }
        twins(path).iter().find_map(|p| {
            map.get(p).map(|(status, to)| Found {
                status: *status,
                to: to.to_string(),
            })
        })
    }

    /// Forget when the file was last looked at (tests, and the admin right
    /// after it wrote the file): the next lookup reads it.
    pub fn touch(&self) {
        self.looked.store(0, Ordering::Relaxed);
    }
}

/// `to` with the request's query string added when it has none of its own
/// (a campaign link keeps its parameters through the redirect).
pub fn location(to: &str, query: Option<&str>) -> String {
    match query.filter(|q| !q.is_empty()) {
        Some(q) if !to.contains('?') => match to.split_once('#') {
            Some((base, frag)) => format!("{base}?{q}#{frag}"),
            None => format!("{to}?{q}"),
        },
        _ => to.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sources_and_targets_are_checked() {
        assert_eq!(check_from(" /old/ ").unwrap(), "/old/");
        for bad in [
            "",
            "old",
            "//evil.example/",
            "/a b",
            "/a?x=1",
            "/a/../b",
            "/admin/",
            "/admin",
            "/_engine/x",
            "/.engine-redirects",
            "/",
            "/a\\b",
        ] {
            assert!(check_from(bad).is_err(), "{bad}");
        }
        assert!(check_from("/administration/").is_ok());
        for good in [
            "/new/",
            "/new/?ref=a#top",
            "https://example.org/x",
            "http://example.org:8080/",
            "https://[::1]/",
        ] {
            assert!(check_to(good).is_ok(), "{good}");
        }
        for bad in [
            "",
            "//evil.example/",
            "javascript:alert(1)",
            "data:text/html,x",
            "https://",
            "https://user@evil.example/",
            "https://evil.example\\@good/",
            "ftp://example.org/",
            "/a b",
            "/x\"onmouseover",
            "https://exa mple.org/",
        ] {
            assert!(check_to(bad).is_err(), "{bad}");
        }
        assert!(check_status(301).is_ok() && check_status(307).is_err());
    }

    #[test]
    fn loops_and_long_chains_are_found() {
        let mut m = HashMap::new();
        m.insert("/b/".to_string(), "/c/".to_string());
        m.insert("/c/".to_string(), "/a".to_string());
        // /a/ -> /b/ -> /c/ -> /a: back where it started (either spelling).
        let chain = find_loop(&m, "/a/", "/b/").unwrap();
        assert_eq!(chain, vec!["/a/", "/b/", "/c/", "/a"]);
        assert_eq!(find_loop(&m, "/x/", "/x/").unwrap(), vec!["/x/", "/x/"]);
        assert!(find_loop(&m, "/z/", "/b/").is_none());
        assert!(find_loop(&m, "/z/", "https://example.org/a/").is_none());
        let mut long = HashMap::new();
        for i in 0..10 {
            long.insert(format!("/p{i}/"), format!("/p{}/", i + 1));
        }
        assert!(find_loop(&long, "/start/", "/p0/").is_some());
    }

    #[test]
    fn the_file_round_trips_and_skips_bad_lines() {
        let list = vec![
            Redirect {
                from: "/old/".into(),
                to: "/new/".into(),
                status: 301,
            },
            Redirect {
                from: "/gone/".into(),
                to: String::new(),
                status: 410,
            },
        ];
        let text = to_file(&list);
        assert!(text.starts_with(HEADER));
        let (back, bad) = parse(&text);
        assert!(bad.is_empty());
        assert_eq!(back.len(), 2);
        let (some, bad) =
            parse("301\t/ok/\t/fine/\n301\t/x/\tjavascript:alert(1)\n999\t/y/\t/z/\n");
        assert_eq!(some.len(), 1);
        assert_eq!(bad.len(), 2, "{bad:?}");
    }

    #[test]
    fn the_table_follows_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let t = Table::new(dir.path());
        assert!(t.lookup("/old/").is_none());
        write(
            dir.path(),
            &[Redirect {
                from: "/old/".into(),
                to: "/new/".into(),
                status: 301,
            }],
        )
        .unwrap();
        t.touch();
        let f = t.lookup("/old").unwrap();
        assert_eq!((f.status, f.to.as_str()), (301, "/new/"));
        // A broken file keeps the table it had.
        std::fs::write(dir.path().join(FILE), [0xff, 0xfe, 0x00]).unwrap();
        t.touch();
        assert!(t.lookup("/old/").is_some());
        assert_eq!(location("/new/", Some("a=1")), "/new/?a=1");
        assert_eq!(location("/new/?b=2", Some("a=1")), "/new/?b=2");
        assert_eq!(location("/new/#x", Some("a=1")), "/new/?a=1#x");
    }
}
