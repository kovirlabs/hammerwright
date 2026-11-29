//! Shared caches and CDNs: surrogate keys, purge keys and the fallback
//! lifetime (`[cache.cdn]`; DECISIONS.md, "Surrogate keys and purge by tag").
//!
//! With `enabled = true`, every response that is the same for every
//! visitor and is not content-hashed (published pages, shared `request`
//! pages) carries
//!
//! * its cache tags as surrogate keys: `Cache-Tag` (comma-separated, read by
//!   Cloudflare and Akamai) and `Surrogate-Key` (space-separated, Fastly,
//!   Bunny and Varnish setups);
//! * a lifetime for shared caches only, `CDN-Cache-Control` (RFC 9213) and
//!   `Surrogate-Control`: `max-age=<shared_max_age>,
//!   stale-while-revalidate=<stale_while_revalidate>`. Browsers keep
//!   `Cache-Control: no-cache` with the ETag, so a refresh still shows an
//!   edit at once; a CDN that cannot purge by tag serves a page at most
//!   that long after a change.
//!
//! Personal responses never carry any of these (the serving layer removes
//! them from anything it makes `private`).
//!
//! **Keys.** A tag becomes a key unchanged when it is at most
//! [`MAX_KEY`] bytes of `A-Z a-z 0-9 . _ : -`; any other tag becomes
//! `h:` and the first 16 hex digits of its SHA-256, the same everywhere
//! (headers, markers, purges). Every page also carries [`ALL`], which a
//! purge of everything (a template change, a full rebuild) names. A
//! page's list is kept within [`MAX_LIST`] bytes: an item tag
//! (`i:<type>:<id>`) is left out when the page also has its collection tag
//! (`c:<type>`); if the list is still too long, every item tag becomes its
//! collection tag; if even that is too long the page carries [`ALL`] and
//! [`MORE`]. All three steps only ever widen what a purge reaches,
//! because every purge names the collection of each item it names
//! ([`CdnConfig::purge_keys`]) and always names [`MORE`].
//!
//! **Published files** are served by Caddy (or `engine serve`) without the
//! engine being asked: each page has a *marker* beside the output, under
//! [`KEYS_DIR`], whose path holds the header values (see [`write_marker`]).
//! Caddy finds it with one glob and copies it into the headers
//! (`deploy/hammerwright-site.caddy`, `HAMMERWRIGHT_CDN=on`).

use std::collections::BTreeSet;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::tags::CacheTag;

/// Folder inside the output that holds the markers (a dotfolder: never
/// served, never uploaded to a bucket).
pub const KEYS_DIR: &str = ".engine-keys";
/// The key every page carries: purging it purges the whole site.
pub const ALL: &str = "hw:all";
/// The key of pages whose own keys did not fit: named by every purge.
pub const MORE: &str = "hw:more";
/// Longest tag kept as it is (longer ones are hashed).
pub const MAX_KEY: usize = 64;
/// Longest key list of one page, in bytes (a marker's path component must
/// stay under the file system's 255 bytes with the lifetime beside it).
pub const MAX_LIST: usize = 180;
/// A purge of more keys than this purges [`ALL`] instead.
pub const MAX_PURGE: usize = 1000;

/// `[cache.cdn]` in `site.toml`.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct CdnConfig {
    /// Send surrogate keys and the shared-cache lifetime, and write the
    /// markers the front door reads. Off: nothing changes.
    #[serde(default)]
    pub enabled: bool,
    /// Put before every key, for several sites on one CDN zone (at most 16
    /// characters of `A-Z a-z 0-9 . _ : -`).
    #[serde(default)]
    pub key_prefix: String,
    /// Seconds a shared cache may serve a page without asking again (the
    /// fallback where purge by tag is unavailable). 1 s to one year.
    #[serde(default = "d_max_age")]
    pub shared_max_age: u64,
    /// Seconds after that a shared cache may still serve it while it asks
    /// again in the background (0: not sent).
    #[serde(default = "d_swr")]
    pub stale_while_revalidate: u64,
    /// How a publish purges the CDN: `none` (the default) or `webhook`.
    #[serde(default)]
    pub purge: PurgeKind,
    /// `[cache.cdn.webhook]`, for `purge = "webhook"` (kept as a table and
    /// read by [`CdnConfig::webhook`], so a secret pasted into it is refused
    /// by name, never echoed in an error).
    #[serde(default)]
    pub webhook: Option<toml::Table>,
}

fn d_max_age() -> u64 {
    60
}
fn d_swr() -> u64 {
    60
}

impl Default for CdnConfig {
    fn default() -> Self {
        CdnConfig {
            enabled: false,
            key_prefix: String::new(),
            shared_max_age: d_max_age(),
            stale_while_revalidate: d_swr(),
            purge: PurgeKind::None,
            webhook: None,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum PurgeKind {
    #[default]
    None,
    Webhook,
}

/// `[cache.cdn.webhook]`: an HTTP request per batch of keys, with a JSON
/// body `{"keys": [...]}`. The token comes from the environment variable
/// `token_env`, never from `site.toml`.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct WebhookConfig {
    /// `https://...` (plain `http://` only to this machine).
    pub url: String,
    /// `POST` (default), `PUT`, `PATCH` or `DELETE`.
    #[serde(default = "d_method")]
    pub method: String,
    /// The environment variable that holds the token (unset: no token).
    #[serde(default)]
    pub token_env: Option<String>,
    /// The header the token goes in.
    #[serde(default = "d_header")]
    pub header: String,
    /// Put before the token with a space (`Bearer`); empty: the token alone.
    #[serde(default = "d_scheme")]
    pub scheme: String,
    /// Keys per request (1..=1000).
    #[serde(default = "d_max_keys")]
    pub max_keys: usize,
    /// Least time between two requests, in milliseconds (the rate limit;
    /// also how long a batch waits for more keys before it is sent).
    #[serde(default = "d_interval")]
    pub interval_ms: u64,
    /// Seconds a request may take (1..=120).
    #[serde(default = "d_timeout")]
    pub timeout_seconds: u64,
}

fn d_method() -> String {
    "POST".into()
}
fn d_header() -> String {
    "Authorization".into()
}
fn d_scheme() -> String {
    "Bearer".into()
}
fn d_max_keys() -> usize {
    30
}
fn d_interval() -> u64 {
    1000
}
fn d_timeout() -> u64 {
    10
}

fn key_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | ':' | '-')
}

impl CdnConfig {
    /// Refuse settings that cannot work (called by `SiteConfig::validate`).
    pub fn check(&self) -> Result<(), String> {
        if self.key_prefix.len() > 16 || !self.key_prefix.chars().all(key_char) {
            return Err(
                "[cache.cdn] key_prefix: at most 16 characters of A-Z a-z 0-9 . _ : -".into(),
            );
        }
        if !(1..=31_536_000).contains(&self.shared_max_age)
            || self.stale_while_revalidate > 31_536_000
        {
            return Err(
                "[cache.cdn] shared_max_age is 1 s to a year, stale_while_revalidate 0 to a year"
                    .into(),
            );
        }
        match (self.purge, &self.webhook) {
            (PurgeKind::Webhook, None) => {
                return Err("[cache.cdn] purge = \"webhook\" needs [cache.cdn.webhook]".into());
            }
            (PurgeKind::None, Some(_)) => {
                return Err(
                    "[cache.cdn.webhook] is only used with [cache.cdn] purge = \"webhook\"".into(),
                );
            }
            _ => {}
        }
        self.webhook()?;
        Ok(())
    }

    /// `[cache.cdn.webhook]`, checked. A setting whose name looks like a
    /// secret is refused by name (its value is never shown).
    pub fn webhook(&self) -> Result<Option<WebhookConfig>, String> {
        let Some(t) = &self.webhook else {
            return Ok(None);
        };
        for k in t.keys() {
            let secret = k != "token_env"
                && ["token", "secret", "password", "credential", "api_key"]
                    .iter()
                    .any(|s| k.contains(s))
                || k == "key";
            if secret {
                return Err(format!(
                    "[cache.cdn.webhook] `{k}`: secrets never go in site.toml; put the token in \
                     an environment variable and name it with token_env"
                ));
            }
        }
        let w: WebhookConfig = t
            .clone()
            .try_into()
            .map_err(|e| format!("[cache.cdn.webhook] {e}"))?;
        w.check()?;
        Ok(Some(w))
    }

    /// The shared caches' lifetime header value (`CDN-Cache-Control`,
    /// `Surrogate-Control`).
    pub fn shared_cache_control(&self) -> String {
        if self.stale_while_revalidate == 0 {
            format!("max-age={}", self.shared_max_age)
        } else {
            format!(
                "max-age={}, stale-while-revalidate={}",
                self.shared_max_age, self.stale_while_revalidate
            )
        }
    }

    fn key(&self, tag: &str) -> String {
        format!("{}{}", self.key_prefix, key_of(tag))
    }

    /// The surrogate keys of a page that recorded `tags` (see the module
    /// documentation), sorted, prefixed, [`ALL`] included.
    pub fn page_keys<S: AsRef<str>>(&self, tags: &[S]) -> Vec<String> {
        let parsed: Vec<(&str, Option<CacheTag>)> = tags
            .iter()
            .map(|t| (t.as_ref(), t.as_ref().parse::<CacheTag>().ok()))
            .collect();
        let collections: BTreeSet<&str> = parsed
            .iter()
            .filter_map(|(_, t)| match t {
                Some(CacheTag::Collection { kind }) => Some(kind.as_str()),
                _ => None,
            })
            .collect();
        let mut keys: BTreeSet<String> = BTreeSet::from([self.key(ALL)]);
        for (raw, t) in &parsed {
            match t {
                Some(CacheTag::Item { kind, .. }) if collections.contains(kind.as_str()) => {}
                _ => {
                    keys.insert(self.key(raw));
                }
            }
        }
        if list_len(&keys) > MAX_LIST {
            keys = BTreeSet::from([self.key(ALL)]);
            for (raw, t) in &parsed {
                keys.insert(match t {
                    Some(CacheTag::Item { kind, .. }) => self.key(&format!("c:{kind}")),
                    _ => self.key(raw),
                });
            }
        }
        if list_len(&keys) > MAX_LIST {
            keys = BTreeSet::from([self.key(ALL), self.key(MORE)]);
        }
        keys.into_iter().collect()
    }

    /// The keys to purge after a publish batch that changed `changed` (the
    /// batch's tags, as the fragment cache gets them; `*` or `everything`:
    /// the whole site). Each item's collection and [`MORE`] are included,
    /// so no shortened page list is missed (module documentation).
    pub fn purge_keys<S: AsRef<str>>(&self, changed: &[S], everything: bool) -> Vec<String> {
        if everything || changed.iter().any(|t| t.as_ref() == "*") {
            return vec![self.key(ALL)];
        }
        if changed.is_empty() {
            return Vec::new();
        }
        let mut keys = BTreeSet::from([self.key(MORE)]);
        for t in changed {
            let t = t.as_ref();
            keys.insert(self.key(t));
            if let Ok(CacheTag::Item { kind, .. }) = t.parse::<CacheTag>() {
                keys.insert(self.key(&format!("c:{kind}")));
            }
        }
        if keys.len() > MAX_PURGE {
            return vec![self.key(ALL)];
        }
        keys.into_iter().collect()
    }
}

impl WebhookConfig {
    fn check(&self) -> Result<(), String> {
        let bad = |m: &str| Err(format!("[cache.cdn.webhook] {m}"));
        let Some((scheme, rest)) = self.url.split_once("://") else {
            return bad("url must start with https:// (or http:// to this machine)");
        };
        let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
        if authority.contains('@') {
            // May be a pasted credential: never echoed.
            return bad("url must not contain a user name or password (use token_env)");
        }
        if authority.is_empty() {
            return bad("url has no host");
        }
        match scheme {
            "https" => {}
            "http" if is_loopback_authority(authority) => {}
            _ => return bad("url must use https:// (plain http:// only to this machine)"),
        }
        if !["POST", "PUT", "PATCH", "DELETE"].contains(&self.method.as_str()) {
            return bad("method is POST, PUT, PATCH or DELETE");
        }
        if self.header.is_empty()
            || !self
                .header
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-')
        {
            return bad("header must be a header name (letters, digits and -)");
        }
        if let Some(env) = &self.token_env
            && (env.is_empty() || !env.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
        {
            return bad("token_env is the name of an environment variable (A-Z, 0-9, _)");
        }
        if self
            .scheme
            .chars()
            .any(|c| c.is_whitespace() || c.is_control())
        {
            return bad("scheme is one word (e.g. Bearer) or empty");
        }
        if !(1..=1000).contains(&self.max_keys) {
            return bad("max_keys is 1 to 1000");
        }
        if !(1..=120).contains(&self.timeout_seconds) || self.interval_ms > 600_000 {
            return bad("timeout_seconds is 1 to 120, interval_ms at most 600000");
        }
        Ok(())
    }
}

/// Whether `authority` (`host[:port]`) is this machine (127.0.0.0/8,
/// `[::1]`, `localhost`).
pub fn is_loopback_authority(authority: &str) -> bool {
    let host = if let Some(rest) = authority.strip_prefix('[') {
        rest.split(']').next().unwrap_or("")
    } else {
        authority.rsplit_once(':').map_or(authority, |(h, _)| h)
    };
    host.eq_ignore_ascii_case("localhost")
        || host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

/// One tag as a header-safe key (without prefix): itself, or `h:` and 16
/// hex digits of its SHA-256.
pub fn key_of(tag: &str) -> String {
    if !tag.is_empty() && tag.len() <= MAX_KEY && tag.chars().all(key_char) {
        tag.to_string()
    } else {
        let h = crate::builder::sha256_hex(tag.as_bytes());
        format!("h:{}", &h[..16])
    }
}

fn list_len(keys: &BTreeSet<String>) -> usize {
    keys.iter()
        .map(|k| k.len() + 1)
        .sum::<usize>()
        .saturating_sub(1)
}

/// The header values of a key list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyHeaders {
    /// `Surrogate-Key`: space-separated.
    pub surrogate_key: String,
    /// `Cache-Tag`: comma-separated.
    pub cache_tag: String,
    /// `CDN-Cache-Control` and `Surrogate-Control`.
    pub cdn_cache_control: String,
}

impl KeyHeaders {
    pub fn new(keys: &[String], cdn_cache_control: String) -> Self {
        KeyHeaders {
            surrogate_key: keys.join(" "),
            cache_tag: keys.join(","),
            cdn_cache_control,
        }
    }

    /// Add the headers to a response.
    pub fn apply(&self, h: &mut axum::http::HeaderMap) {
        for (name, value) in [
            ("surrogate-key", &self.surrogate_key),
            ("cache-tag", &self.cache_tag),
            ("cdn-cache-control", &self.cdn_cache_control),
            ("surrogate-control", &self.cdn_cache_control),
        ] {
            if let Ok(v) = axum::http::HeaderValue::from_str(value) {
                h.insert(name, v);
            }
        }
    }
}

/// The headers [`KeyHeaders::apply`] sets: removed from every personal
/// response.
pub const HEADERS: [&str; 4] = [
    "surrogate-key",
    "cache-tag",
    "cdn-cache-control",
    "surrogate-control",
];

/// The marker folder of the output file `rel`: `<root>/.engine-keys/<rel>/`.
fn marker_dir(root: &Path, rel: &Path) -> PathBuf {
    root.join(KEYS_DIR).join(rel)
}

/// Record the keys of the output file `rel` (e.g.
/// `articles/hello/index.html`) for the front door:
///
/// ```text
/// <root>/.engine-keys/articles/hello/index.html/#<Surrogate-Key>#<CDN-Cache-Control>/<Cache-Tag>
/// ```
///
/// A folder of its own per file, so the front door's glob reads one tiny
/// folder. `#` separates the parts: it can never be in a URL path, keys
/// never hold it or `/`. The new marker is in place before the old one is
/// removed, so a reader always finds one.
pub fn write_marker(root: &Path, rel: &Path, h: &KeyHeaders) -> io::Result<()> {
    let dir = marker_dir(root, rel);
    let want = format!("#{}#{}", h.surrogate_key, h.cdn_cache_control);
    std::fs::create_dir_all(&dir)?;
    let mut old = Vec::new();
    let mut have = false;
    for e in std::fs::read_dir(&dir)? {
        let e = e?;
        let name = e.file_name();
        if name.to_str() == Some(want.as_str()) && e.path().join(&h.cache_tag).is_file() {
            have = true;
        } else {
            old.push(e.path());
        }
    }
    if !have {
        let new = dir.join(&want);
        std::fs::create_dir_all(&new)?;
        std::fs::File::create(new.join(&h.cache_tag))?;
    }
    for p in old {
        if p.is_dir() {
            std::fs::remove_dir_all(&p)?;
        } else {
            std::fs::remove_file(&p)?;
        }
    }
    Ok(())
}

/// Forget the keys of the output file `rel` (it was deleted).
pub fn remove_marker(root: &Path, rel: &Path) -> io::Result<()> {
    match std::fs::remove_dir_all(marker_dir(root, rel)) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// The headers recorded for the output file `rel`, if any (one small
/// folder read; `engine serve`'s side of what Caddy does).
pub fn read_marker(root: &Path, rel: &Path) -> Option<KeyHeaders> {
    for e in std::fs::read_dir(marker_dir(root, rel)).ok()? {
        let name = e.ok()?.file_name();
        let name = name.to_str()?;
        let mut parts = name.strip_prefix('#')?.splitn(2, '#');
        if let (Some(keys), Some(cc)) = (parts.next(), parts.next()) {
            return Some(KeyHeaders {
                surrogate_key: keys.to_string(),
                cache_tag: keys.replace(' ', ","),
                cdn_cache_control: cc.to_string(),
            });
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn on() -> CdnConfig {
        CdnConfig {
            enabled: true,
            ..Default::default()
        }
    }

    #[test]
    fn keys_are_header_safe_and_long_ones_hashed_consistently() {
        assert_eq!(key_of("i:article:3"), "i:article:3");
        assert_eq!(key_of("s:main-menu"), "s:main-menu");
        let odd = key_of("i:docs:guide/intro page");
        assert!(odd.starts_with("h:") && odd.len() == 18, "{odd}");
        assert_eq!(
            odd,
            key_of("i:docs:guide/intro page"),
            "the same every time"
        );
        assert_ne!(odd, key_of("i:docs:guide/intro"));
        let long = format!("c:{}", "x".repeat(70));
        assert!(key_of(&long).starts_with("h:"));
        assert_eq!(key_of(&"c:".repeat(32)), "c:".repeat(32), "64 bytes stay");
        for bad in ["a,b", "a b", "ä", "a#b", "a/b", "*", ""] {
            let k = key_of(bad);
            assert!(k.starts_with("h:"), "{bad} -> {k}");
            assert!(k.chars().all(key_char));
        }
    }

    #[test]
    fn page_keys_drop_items_their_collection_covers() {
        let c = on();
        let k = c.page_keys(&[
            "i:article:1",
            "c:article",
            "i:article:2",
            "s:site",
            "i:page:9",
        ]);
        assert_eq!(k, ["c:article", "hw:all", "i:page:9", "s:site"]);
        let p = CdnConfig {
            key_prefix: "blog-".into(),
            ..on()
        };
        assert_eq!(p.page_keys(&["c:x"]), ["blog-c:x", "blog-hw:all"]);
        assert_eq!(c.page_keys::<&str>(&[]), ["hw:all"]);
    }

    #[test]
    fn long_lists_are_coarsened_then_marked() {
        let c = on();
        let many: Vec<String> = (0..40).map(|i| format!("i:article:{i}")).collect();
        let mut tags = many.clone();
        tags.push("i:page:1".into());
        assert_eq!(c.page_keys(&tags), ["c:article", "c:page", "hw:all"]);
        let types: Vec<String> = (0..40).map(|i| format!("c:type{i}")).collect();
        assert_eq!(c.page_keys(&types), ["hw:all", "hw:more"]);
        for tags in [many, types] {
            let len: usize = c.page_keys(&tags).iter().map(|k| k.len() + 1).sum();
            assert!(len <= MAX_LIST);
        }
    }

    #[test]
    fn purges_reach_every_shortened_page() {
        let c = on();
        assert_eq!(
            c.purge_keys(&["i:article:2"], false),
            ["c:article", "hw:more", "i:article:2"]
        );
        assert_eq!(c.purge_keys(&["c:search"], false), ["c:search", "hw:more"]);
        assert_eq!(c.purge_keys(&["i:x:1"], true), ["hw:all"]);
        assert_eq!(c.purge_keys(&["*"], false), ["hw:all"]);
        assert!(c.purge_keys::<&str>(&[], false).is_empty());
        let huge: Vec<String> = (0..2000).map(|i| format!("c:t{i}")).collect();
        assert_eq!(c.purge_keys(&huge, false), ["hw:all"]);
        // Whatever a page carries, a purge of any of its tags names one of
        // its keys.
        let page = c.page_keys(&["i:article:2", "c:article", "s:site"]);
        for t in ["i:article:2", "c:article", "s:site"] {
            let purge = c.purge_keys(&[t], false);
            assert!(purge.iter().any(|k| page.contains(k)), "{t}");
        }
    }

    #[test]
    fn config_checks() {
        assert!(CdnConfig::default().check().is_ok());
        let bad = |t: &str| {
            let c: CdnConfig = toml::from_str(t).unwrap();
            c.check().unwrap_err()
        };
        assert!(bad("key_prefix = 'a b'").contains("key_prefix"));
        assert!(bad("shared_max_age = 0").contains("shared_max_age"));
        assert!(bad("purge = 'webhook'").contains("needs"));
        let hook = |w: &str| format!("purge = 'webhook'\n[webhook]\n{w}");
        assert!(bad(&hook("url = 'http://cdn.example/purge'")).contains("https"));
        assert!(bad(&hook("url = 'https://u:p@cdn.example/'")).contains("user name"));
        assert!(bad(&hook("url = 'https://x.example/'\nmethod = 'GET'")).contains("method"));
        assert!(bad(&hook("url = 'https://x.example/'\ntoken_env = 'A-B'")).contains("token_env"));
        let ok: CdnConfig =
            toml::from_str(&hook("url = 'http://127.0.0.1:9/purge'\ntoken_env = 'T'")).unwrap();
        assert!(ok.check().is_ok());
        let ok: CdnConfig = toml::from_str(&hook("url = 'https://api.example/purge'")).unwrap();
        assert!(ok.check().is_ok());
        // A token in site.toml is refused, without its value in the error.
        for k in ["token", "api_token", "secret", "password"] {
            let err = bad(&hook(&format!(
                "url = 'https://api.example/'\n{k} = 's3cr3t-value'"
            )));
            assert!(err.contains(k) && !err.contains("s3cr3t"), "{err}");
        }
        assert!(bad(&hook("url = 'https://x.example/'\nmax_key = 3")).contains("unknown field"));
        assert!(is_loopback_authority("localhost:80"));
        assert!(is_loopback_authority("[::1]:8080"));
        assert!(!is_loopback_authority("127.0.0.1.example"));
        assert_eq!(
            on().shared_cache_control(),
            "max-age=60, stale-while-revalidate=60"
        );
    }

    #[test]
    fn markers_round_trip_and_replace() {
        let d = tempfile::tempdir().unwrap();
        let rel = Path::new("articles/hello/index.html");
        let c = on();
        let h = KeyHeaders::new(
            &c.page_keys(&["i:article:1", "s:site"]),
            c.shared_cache_control(),
        );
        write_marker(d.path(), rel, &h).unwrap();
        assert_eq!(read_marker(d.path(), rel), Some(h.clone()));
        let dir = d.path().join(".engine-keys/articles/hello/index.html");
        let entry = std::fs::read_dir(&dir).unwrap().next().unwrap().unwrap();
        assert_eq!(
            entry.file_name().to_str().unwrap(),
            "#hw:all i:article:1 s:site#max-age=60, stale-while-revalidate=60"
        );
        assert!(entry.path().join("hw:all,i:article:1,s:site").is_file());
        // Writing the same again changes nothing; new keys replace the old.
        write_marker(d.path(), rel, &h).unwrap();
        let h2 = KeyHeaders::new(&c.page_keys(&["c:x"]), c.shared_cache_control());
        write_marker(d.path(), rel, &h2).unwrap();
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        assert_eq!(read_marker(d.path(), rel), Some(h2));
        remove_marker(d.path(), rel).unwrap();
        remove_marker(d.path(), rel).unwrap();
        assert_eq!(read_marker(d.path(), rel), None);
    }
}
