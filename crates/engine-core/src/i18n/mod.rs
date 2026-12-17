//! Internationalisation (DECISIONS.md, "Internationalisation"): message
//! catalogues, locale-aware dates, numbers and currency, time zones, and
//! the site's languages and their URLs.
//!
//! * **Catalogues** are Fluent files ([`fluent`]): the engine's own text in
//!   `crates/engine-core/locales/<tag>.ftl` (built in; English complete),
//!   a site's in `locales/<tag>.ftl` or `locales/<tag>/*.ftl`. A site's
//!   message overrides the engine's of the same id. A catalogue is parsed
//!   the first time its language is used, so a language nobody asks for
//!   costs no memory.
//! * **Lookup** goes from the locale (`pt-BR`) to its language (`pt`), the
//!   site's default language, then English; a message found nowhere prints
//!   its id. `engine doctor` lists every message a language lacks.
//! * **A broken catalogue never stops serving:** an entry that does not
//!   parse is reported with its file and line and left out (its id then
//!   falls back like any missing message); a file that cannot be read is
//!   reported and skipped; a lookup that fails is caught, answered in the
//!   default language and counted.
//! * **Templates** get `t(id, **args)`, the filters `format_date`,
//!   `format_time`, `format_datetime`, `format_number`, `format_currency`
//!   and `format_percent`, and `locale_name(tag)`. Pages of a multilingual
//!   site also get `locale`, `lang`, `dir` and `translations` (the page in
//!   each language).
//! * **Languages and URLs** come from `[i18n]` in site.toml ([`Locales`]):
//!   each language has a path prefix (`/pl/`; none for the default unless
//!   `prefix_default`), or a domain of its own.

pub mod data;
pub mod fluent;
pub mod format;
pub mod plural;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};

use minijinja::value::{Kwargs, Value};
use minijinja::{Error, ErrorKind, State};
use serde::{Deserialize, Serialize};

use fluent::{Arg, Entry, Formatter, Resource};

/// The engine's own catalogues, built in: English (complete; the source),
/// and Spanish, French, Portuguese, Simplified Chinese, Swahili, Hindi,
/// Bengali and an Arabic sample, each a machine-drafted first pass that
/// needs review (owner, 2026-12-01; D034 for Swahili, Hindi and Bengali;
/// their files say so). Sorted by tag.
pub static ENGINE_CATALOGUES: &[(&str, &str)] = &[
    ("ar", include_str!("../../locales/ar.ftl")),
    ("bn", include_str!("../../locales/bn.ftl")),
    ("en", include_str!("../../locales/en.ftl")),
    ("es", include_str!("../../locales/es.ftl")),
    ("fr", include_str!("../../locales/fr.ftl")),
    ("hi", include_str!("../../locales/hi.ftl")),
    ("pt", include_str!("../../locales/pt.ftl")),
    ("sw", include_str!("../../locales/sw.ftl")),
    ("zh-Hans", include_str!("../../locales/zh-Hans.ftl")),
];

/// The engine's catalogues that are machine-drafted first passes, not yet
/// reviewed by a fluent speaker (English is the reviewed source).
pub const MACHINE_DRAFTED: &[&str] = &["ar", "bn", "es", "fr", "hi", "pt", "sw", "zh-Hans"];

/// The language of the engine's source text: every message exists in it.
pub const SOURCE: &str = "en";

/// The cookie that keeps a visitor's explicit choice of language.
pub const LANG_COOKIE: &str = "hammerwright_lang";
/// The cookie that keeps a visitor's time zone (set with the language
/// switcher or from the account at sign-in).
pub const TZ_COOKIE: &str = "hammerwright_tz";

/// `[i18n]` in site.toml.
#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct I18nConfig {
    /// The default language (default: `[site] language`).
    #[serde(default)]
    pub default: Option<String>,
    /// The site's languages, the default among them. Empty: one language.
    #[serde(default)]
    pub locales: Vec<String>,
    /// Put the default language under its prefix too (`/en/`); `/` then
    /// sends each visitor to their language.
    #[serde(default)]
    pub prefix_default: bool,
    /// The site's time zone (IANA name), for showing times: `UTC` unless
    /// set. Stored times are always UTC.
    #[serde(default)]
    pub time_zone: Option<String>,
    /// A language's URL prefix, when not its tag (`pt-BR = "br"`).
    #[serde(default)]
    pub prefixes: BTreeMap<String, String>,
    /// A language served on a domain of its own (`pl =
    /// "https://example.pl"`): its pages' addresses use that domain.
    #[serde(default)]
    pub domains: BTreeMap<String, String>,
    /// A language's name in switchers, when not the built-in one.
    #[serde(default)]
    pub names: BTreeMap<String, String>,
    /// Where a language looks when an item has no published translation
    /// in it (`de-CH = ["de"]`): an ordered chain, followed through the
    /// languages it names and always ending at the default language. A
    /// language not listed falls back to the default language.
    #[serde(default)]
    pub fallback: BTreeMap<String, Fallback>,
    /// Render the fallback's content under the requested language's
    /// address when a translatable item has no published translation in
    /// it (`true`), or answer `404` as before (`false`, the default).
    #[serde(default)]
    pub fallback_pages: bool,
}

/// One language's fallback: a language or an ordered list of them.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
#[serde(untagged)]
pub enum Fallback {
    One(String),
    Chain(Vec<String>),
}

impl Fallback {
    fn tags(&self) -> &[String] {
        match self {
            Fallback::One(t) => std::slice::from_ref(t),
            Fallback::Chain(v) => v,
        }
    }
}

/// `en`, `pt-BR`, `zh-Hant-TW`, normalised (language lower case, script
/// title case, region upper case); `None` if it is not a tag the engine
/// accepts (BCP 47 language, optional script, optional region).
pub fn normalize_tag(tag: &str) -> Option<String> {
    let mut parts = tag.trim().split(['-', '_']);
    let lang = parts.next()?;
    if !(2..=3).contains(&lang.len()) || !lang.bytes().all(|b| b.is_ascii_alphabetic()) {
        return None;
    }
    let mut out = lang.to_ascii_lowercase();
    let mut script = false;
    let mut region = false;
    for p in parts {
        if p.len() == 4 && !script && !region && p.bytes().all(|b| b.is_ascii_alphabetic()) {
            out.push('-');
            out.push_str(&p[..1].to_ascii_uppercase());
            out.push_str(&p[1..].to_ascii_lowercase());
            script = true;
        } else if !region
            && ((p.len() == 2 && p.bytes().all(|b| b.is_ascii_alphabetic()))
                || (p.len() == 3 && p.bytes().all(|b| b.is_ascii_digit())))
        {
            out.push('-');
            out.push_str(&p.to_ascii_uppercase());
            region = true;
        } else {
            return None;
        }
    }
    Some(out)
}

/// One of the site's languages.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Locale {
    pub tag: Arc<str>,
    /// Its URL prefix without the trailing slash (`/pl`), empty for the
    /// default language unless `prefix_default`.
    pub prefix: String,
    /// Its own domain (`https://example.pl`), if any.
    pub domain: Option<String>,
    pub name: String,
    pub rtl: bool,
}

impl Locale {
    pub fn dir(&self) -> &'static str {
        if self.rtl { "rtl" } else { "ltr" }
    }
}

/// The site's languages and how their URLs are made.
#[derive(Debug, Clone)]
pub struct Locales {
    /// Index of the default language in `list`.
    default: usize,
    list: Vec<Locale>,
    time_zone_name: String,
    time_zone: jiff::tz::TimeZone,
    /// Each language's fallback chain, by index into `list` (empty for
    /// the default language), ending at the default language.
    fallback: Vec<Arc<[Arc<str>]>>,
    fallback_pages: bool,
}

/// Each language's fallback chain: its own list followed through the
/// languages it names (depth first), the default language last. A
/// language met again on the way is a cycle and refused.
fn fallback_chains(
    tags: &[String],
    default: usize,
    given: &BTreeMap<String, Vec<String>>,
) -> Result<Vec<Vec<String>>, String> {
    fn walk(
        tag: &str,
        given: &BTreeMap<String, Vec<String>>,
        path: &mut Vec<String>,
        out: &mut Vec<String>,
    ) -> Result<(), String> {
        for next in given.get(tag).map(Vec::as_slice).unwrap_or_default() {
            if path.iter().any(|p| p == next) {
                path.push(next.clone());
                return Err(format!(
                    "[i18n] fallback: a cycle ({}); each chain must end at the default language",
                    path.join(" → ")
                ));
            }
            if out.contains(next) {
                continue;
            }
            out.push(next.clone());
            path.push(next.clone());
            walk(next, given, path, out)?;
            path.pop();
        }
        Ok(())
    }
    let mut chains = Vec::with_capacity(tags.len());
    for (i, tag) in tags.iter().enumerate() {
        if i == default {
            chains.push(Vec::new());
            continue;
        }
        let mut out = Vec::new();
        walk(tag, given, &mut vec![tag.clone()], &mut out)?;
        out.retain(|t| *t != tags[default]);
        out.push(tags[default].clone());
        chains.push(out);
    }
    Ok(chains)
}

fn valid_prefix(p: &str) -> bool {
    !p.is_empty()
        && p.len() <= 32
        && p.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
}

impl Locales {
    /// One language, `tag`, at the root.
    pub fn single(tag: &str) -> Self {
        let tag = normalize_tag(tag).unwrap_or_else(|| SOURCE.into());
        Locales {
            default: 0,
            list: vec![Locale {
                name: data::find(&tag).map_or_else(|| tag.clone(), |d| d.name.to_string()),
                rtl: data::is_rtl(&tag),
                tag: tag.into(),
                prefix: String::new(),
                domain: None,
            }],
            time_zone_name: "UTC".into(),
            time_zone: jiff::tz::TimeZone::UTC,
            fallback: vec![Arc::from(Vec::new())],
            fallback_pages: false,
        }
    }

    /// The languages of a site: `[i18n]`, or `[site] language` alone.
    pub fn from_config(language: &str, c: &I18nConfig) -> Result<Self, String> {
        let default_raw = c.default.clone().unwrap_or_else(|| language.to_string());
        let default = normalize_tag(&default_raw)
            .ok_or_else(|| format!("[i18n] default `{default_raw}` is not a language tag"))?;
        let mut tags = Vec::new();
        for t in &c.locales {
            let n = normalize_tag(t).ok_or_else(|| {
                format!("[i18n] locales: `{t}` is not a language tag like `en` or `pt-BR`")
            })?;
            if tags.contains(&n) {
                return Err(format!("[i18n] locales: `{n}` is listed twice"));
            }
            tags.push(n);
        }
        if tags.is_empty() {
            tags.push(default.clone());
        }
        let Some(default_index) = tags.iter().position(|t| *t == default) else {
            return Err(format!(
                "[i18n] the default language `{default}` must be one of `locales`"
            ));
        };
        let find_key = |m: &BTreeMap<String, String>, tag: &str| -> Option<String> {
            m.iter()
                .find(|(k, _)| normalize_tag(k).as_deref() == Some(tag))
                .map(|(_, v)| v.clone())
        };
        for (what, m) in [
            ("prefixes", &c.prefixes),
            ("domains", &c.domains),
            ("names", &c.names),
        ] {
            for k in m.keys() {
                if !normalize_tag(k).is_some_and(|n| tags.contains(&n)) {
                    return Err(format!(
                        "[i18n] {what}: `{k}` is not one of the site's languages"
                    ));
                }
            }
        }
        let mut list = Vec::new();
        let mut seen_prefixes = HashSet::new();
        for (i, tag) in tags.iter().enumerate() {
            let domain = match find_key(&c.domains, tag) {
                Some(d) => {
                    let d = d.trim_end_matches('/').to_string();
                    let host = d
                        .strip_prefix("https://")
                        .or_else(|| d.strip_prefix("http://"))
                        .unwrap_or("");
                    if host.is_empty()
                        || host.contains(['/', '?', '#', '@', ' '])
                        || !host.bytes().all(|b| b.is_ascii_graphic())
                    {
                        return Err(format!(
                            "[i18n] domains: `{d}` must be an address like `https://example.pl`"
                        ));
                    }
                    Some(d)
                }
                None => None,
            };
            let prefix = if i == default_index && !c.prefix_default {
                String::new()
            } else {
                let p = find_key(&c.prefixes, tag).unwrap_or_else(|| tag.to_ascii_lowercase());
                let p = p.trim_matches('/').to_string();
                if !valid_prefix(&p) {
                    return Err(format!(
                        "[i18n] prefixes: `{p}` must be lower-case letters, digits, `-` or `_`"
                    ));
                }
                if p == "_engine" || p == "admin" || p == "account" || p == "api" {
                    return Err(format!(
                        "[i18n] prefixes: `{p}` is one of the engine's own paths"
                    ));
                }
                format!("/{p}")
            };
            if !prefix.is_empty() && !seen_prefixes.insert(prefix.clone()) {
                return Err(format!("[i18n] two languages share the prefix `{prefix}/`"));
            }
            let name = find_key(&c.names, tag)
                .or_else(|| data::find(tag).map(|d| d.name.to_string()))
                .unwrap_or_else(|| tag.clone());
            list.push(Locale {
                tag: tag.as_str().into(),
                prefix,
                domain,
                name,
                rtl: data::is_rtl(tag),
            });
        }
        let tz_name = c
            .time_zone
            .clone()
            .unwrap_or_else(|| "UTC".into())
            .trim()
            .to_string();
        let time_zone = format::zone(&tz_name).map_err(|e| format!("[i18n] time_zone: {e}"))?;
        let mut given: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for (k, v) in &c.fallback {
            let Some(from) = normalize_tag(k).filter(|n| tags.contains(n)) else {
                return Err(format!(
                    "[i18n] fallback: `{k}` is not one of the site's languages"
                ));
            };
            if from == default {
                return Err(format!(
                    "[i18n] fallback: `{k}` is the default language, which falls back to nothing"
                ));
            }
            let mut chain = Vec::new();
            for t in v.tags() {
                let Some(n) = normalize_tag(t).filter(|n| tags.contains(n)) else {
                    return Err(format!(
                        "[i18n] fallback.{k}: `{t}` is not one of the site's languages"
                    ));
                };
                if n == from || chain.contains(&n) {
                    return Err(format!(
                        "[i18n] fallback.{k}: `{t}` is listed twice or is the language itself"
                    ));
                }
                chain.push(n);
            }
            given.insert(from, chain);
        }
        let fallback = fallback_chains(&tags, default_index, &given)?
            .into_iter()
            .map(|c| c.into_iter().map(Arc::<str>::from).collect())
            .collect();
        Ok(Locales {
            default: default_index,
            list,
            time_zone_name: tz_name,
            time_zone,
            fallback,
            fallback_pages: c.fallback_pages,
        })
    }

    /// The languages `tag` falls back to, in order, the default language
    /// last (empty for the default language or an unknown tag).
    pub fn fallback_chain(&self, tag: &str) -> &[Arc<str>] {
        self.list
            .iter()
            .position(|l| *l.tag == *tag)
            .map_or(&[], |i| &self.fallback[i])
    }

    /// Whether a translatable item missing in a language is shown in its
    /// fallback's content (`[i18n] fallback_pages`) rather than `404`.
    pub fn fallback_pages(&self) -> bool {
        self.fallback_pages && self.is_multilingual()
    }

    /// The language of a group's version that a page in `want` shows, given
    /// the languages the group is published in: `want` itself, else the
    /// first of its fallback chain. `None`: no page in `want`.
    pub fn shown_for<'a>(
        &'a self,
        want: &'a str,
        published: impl Fn(&str) -> bool,
    ) -> Option<&'a str> {
        if published(want) {
            return Some(want);
        }
        if !self.fallback_pages() {
            return None;
        }
        self.fallback_chain(want)
            .iter()
            .map(AsRef::as_ref)
            .find(|t| published(t))
    }

    /// More than one language.
    pub fn is_multilingual(&self) -> bool {
        self.list.len() > 1
    }

    pub fn default(&self) -> &Locale {
        &self.list[self.default]
    }

    pub fn list(&self) -> &[Locale] {
        &self.list
    }

    pub fn get(&self, tag: &str) -> Option<&Locale> {
        self.list
            .iter()
            .find(|l| l.tag.eq_ignore_ascii_case(tag))
            .or_else(|| {
                let n = normalize_tag(tag)?;
                self.list.iter().find(|l| *l.tag == *n)
            })
    }

    /// The site's time zone.
    pub fn time_zone(&self) -> (&str, &jiff::tz::TimeZone) {
        (&self.time_zone_name, &self.time_zone)
    }

    /// The language a path belongs to and the path without its prefix
    /// (`/pl/o-nas/` is Polish's `/o-nas/`). Paths under no prefix belong
    /// to the default language, or to none when it is prefixed too.
    pub fn split<'p>(&self, path: &'p str) -> (Option<&Locale>, &'p str) {
        for l in &self.list {
            if l.prefix.is_empty() {
                continue;
            }
            if let Some(rest) = path.strip_prefix(l.prefix.as_str())
                && (rest.is_empty() || rest.starts_with('/'))
            {
                return (Some(l), if rest.is_empty() { "/" } else { rest });
            }
        }
        let d = self.default();
        if d.prefix.is_empty() {
            (Some(d), path)
        } else {
            (None, path)
        }
    }

    /// The path of `rest` in language `l` (`/o-nas/` in Polish:
    /// `/pl/o-nas/`).
    pub fn path(&self, l: &Locale, rest: &str) -> String {
        if l.prefix.is_empty() {
            rest.to_string()
        } else {
            format!("{}{rest}", l.prefix)
        }
    }

    /// The public address of `path` (a path with its language's prefix):
    /// on the language's own domain without the prefix, else on the site's
    /// address.
    pub fn public_url(&self, base: &str, path: &str) -> String {
        if path.starts_with("http://") || path.starts_with("https://") {
            return path.to_string();
        }
        if let (Some(l), rest) = self.split(path)
            && let Some(d) = &l.domain
        {
            return format!("{d}{rest}");
        }
        format!("{}{path}", base.trim_end_matches('/'))
    }

    /// The language whose domain `host` is, for serving that domain's
    /// paths from its prefix.
    pub fn for_host(&self, host: &str) -> Option<&Locale> {
        let host = host.split(':').next().unwrap_or(host);
        self.list.iter().find(|l| {
            l.domain.as_deref().is_some_and(|d| {
                let h = d.split("://").nth(1).unwrap_or(d);
                h.split(':').next().unwrap_or(h).eq_ignore_ascii_case(host)
            })
        })
    }

    /// Whether any language has a domain of its own.
    pub fn has_domains(&self) -> bool {
        self.list.iter().any(|l| l.domain.is_some())
    }

    /// The best of the site's languages for an `Accept-Language` header:
    /// the highest-weighted range that one of them matches, exactly or by
    /// language (`de-AT` finds `de`, `pt` finds `pt-BR`).
    pub fn negotiate(&self, accept: &str) -> Option<&Locale> {
        let mut ranges: Vec<(f32, usize, String)> = Vec::new();
        for (n, part) in accept.split(',').take(32).enumerate() {
            let mut it = part.split(';');
            let range = it.next().unwrap_or("").trim();
            if range.is_empty() || range == "*" {
                continue;
            }
            let q = it
                .find_map(|p| p.trim().strip_prefix("q="))
                .and_then(|q| q.trim().parse::<f32>().ok())
                .unwrap_or(1.0);
            if q > 0.0 {
                ranges.push((q, n, range.to_ascii_lowercase()));
            }
        }
        ranges.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)));
        for (_, _, r) in &ranges {
            if let Some(l) = self.list.iter().find(|l| l.tag.to_ascii_lowercase() == *r) {
                return Some(l);
            }
            let lang = r.split('-').next().unwrap_or(r);
            if let Some(l) = self.list.iter().find(|l| {
                l.tag
                    .split('-')
                    .next()
                    .unwrap_or("")
                    .eq_ignore_ascii_case(lang)
            }) {
                return Some(l);
            }
        }
        None
    }
}

/// The language of a page being rendered and the page in every language
/// it exists in (for `hreflang` links and language switchers).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PageLocale {
    pub tag: Arc<str>,
    /// `(tag, path)` of each language's version, this one included.
    pub versions: Arc<[(Arc<str>, String)]>,
    /// The language of the content shown, when it is not `tag`: a
    /// fallback page (`[i18n] fallback_pages`), which names no versions.
    pub content: Option<Arc<str>>,
}

/// One language's own messages: the engine's for it with the site's over
/// them.
pub struct Loaded {
    pub tag: Arc<str>,
    plural: fn(&plural::Operands) -> plural::Category,
    res: Resource,
}

/// A language's catalogue: its own messages and, flat, where to look next.
pub struct Catalog {
    pub tag: Arc<str>,
    pub data: &'static data::LocaleData,
    own: Arc<Loaded>,
    fallbacks: Vec<Arc<Loaded>>,
}

impl Catalog {
    fn chain(&self) -> impl Iterator<Item = &Arc<Loaded>> {
        std::iter::once(&self.own).chain(self.fallbacks.iter())
    }

    /// The entry for `id` (`msg` or `msg.attr`) here or in a fallback, with
    /// the messages it was found in.
    fn find(&self, id: &str) -> Option<(&Loaded, &Entry)> {
        let msg = id.split_once('.').map_or(id, |(m, _)| m);
        self.chain()
            .find_map(|l| l.res.messages.get(msg).map(|e| (&**l, e)))
    }

    fn term(&self, id: &str) -> Option<&Entry> {
        self.chain().find_map(|l| l.res.terms.get(id))
    }

    /// Whether this language's own files (engine and site) have `id`.
    pub fn has_own(&self, id: &str) -> bool {
        self.own.res.messages.contains_key(id)
    }

    /// The ids this language's own files define.
    pub fn ids(&self) -> impl Iterator<Item = &str> {
        self.own.res.messages.keys().map(|k| &**k)
    }

    /// Format `id` with `args`; the id itself when no catalogue has it.
    pub fn format(&self, id: &str, args: &[(&str, Arg)]) -> String {
        let attr = id.split_once('.').map(|(_, a)| a);
        let Some((found, e)) = self.find(id) else {
            return id.to_string();
        };
        let pat = match attr {
            Some(a) => e.attrs.iter().find(|(n, _)| &**n == a).map(|(_, p)| p),
            None => e.value.as_ref(),
        };
        let Some(pat) = pat else {
            return id.to_string();
        };
        let data = self.data;
        let number = |n: f64| format::plain_number(data, n);
        let lookup = |term: bool, rid: &str| {
            if term {
                found.res.terms.get(rid).or_else(|| self.term(rid))
            } else {
                found
                    .res
                    .messages
                    .get(rid)
                    .or_else(|| self.find(rid).map(|(_, e)| e))
            }
        };
        let f = Formatter {
            args,
            number: &number,
            plural: &found.plural,
            lookup: &lookup,
        };
        let mut out = String::new();
        f.write(pat, &mut out, 0);
        out
    }

    /// The plain text of `id` when it has no placeables (no formatting).
    pub fn simple(&self, id: &str) -> Option<&Arc<str>> {
        if id.contains('.') {
            return None;
        }
        self.find(id).and_then(|(_, e)| e.simple())
    }
}

/// A site's catalogues and languages. Cheap to share (`Arc`).
pub struct I18n {
    pub locales: Arc<Locales>,
    site_dir: Option<PathBuf>,
    loaded: RwLock<HashMap<String, Arc<Loaded>>>,
    cats: RwLock<HashMap<String, Arc<Catalog>>>,
    /// The default language's catalogue, once read.
    default_cat: OnceLock<Arc<Catalog>>,
    /// The ids the site's own files define, in any language: the engine's
    /// messages of those ids are left out in every language, so a site
    /// that gives an id its own meaning never gets the engine's
    /// translation of another one.
    site_ids: OnceLock<HashSet<Box<str>>>,
    problems: Mutex<Vec<String>>,
    /// Lookups that failed and were answered in the default language.
    faults: AtomicU64,
    /// An injected fault (the fault suite; debug builds only).
    #[cfg(all(feature = "fault-injection", debug_assertions))]
    fault: std::sync::atomic::AtomicU8,
}

impl std::fmt::Debug for I18n {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("I18n")
            .field("locales", &self.locales)
            .finish_non_exhaustive()
    }
}

/// The catalogue files of a site for `tag`: `locales/<tag>.ftl` and
/// `locales/<tag>/*.ftl`, in name order.
fn site_files(site: &Path, tag: &str) -> Vec<PathBuf> {
    let dir = site.join("locales");
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return out;
    };
    let mut names: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    names.sort();
    for p in names {
        let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or("");
        if normalize_tag(stem).as_deref() != Some(tag) {
            continue;
        }
        if p.is_dir() {
            let mut inner: Vec<PathBuf> = std::fs::read_dir(&p)
                .into_iter()
                .flatten()
                .flatten()
                .map(|e| e.path())
                .filter(|f| f.extension().is_some_and(|x| x == "ftl"))
                .collect();
            inner.sort();
            out.extend(inner);
        } else if p.extension().is_some_and(|x| x == "ftl") {
            out.push(p);
        }
    }
    out
}

impl I18n {
    /// The catalogues of the site in `site_dir` with the languages
    /// `locales`. Nothing is read until a language is first used.
    pub fn new(locales: Locales, site_dir: Option<&Path>) -> Self {
        I18n {
            locales: Arc::new(locales),
            site_dir: site_dir.map(Path::to_path_buf),
            loaded: RwLock::new(HashMap::new()),
            cats: RwLock::new(HashMap::new()),
            default_cat: OnceLock::new(),
            site_ids: OnceLock::new(),
            problems: Mutex::new(Vec::new()),
            faults: AtomicU64::new(0),
            #[cfg(all(feature = "fault-injection", debug_assertions))]
            fault: std::sync::atomic::AtomicU8::new(0),
        }
    }

    /// The site's catalogues from its configuration; a configuration error
    /// leaves the site in its `[site] language` alone (and is reported).
    pub fn for_site(cfg: &crate::config::SiteConfig, site_dir: Option<&Path>) -> Self {
        match Locales::from_config(&cfg.site.language, &cfg.i18n) {
            Ok(l) => Self::new(l, site_dir),
            Err(e) => {
                let me = Self::new(Locales::single(&cfg.site.language), site_dir);
                me.report(e);
                me
            }
        }
    }

    /// The engine's catalogues alone, English by default: engine pages
    /// rendered outside any site's request.
    pub fn builtin() -> &'static Arc<I18n> {
        static B: OnceLock<Arc<I18n>> = OnceLock::new();
        B.get_or_init(|| Arc::new(I18n::new(Locales::single(SOURCE), None)))
    }

    /// Record a problem (shown by `engine doctor` and logged once).
    pub fn report(&self, problem: impl Into<String>) {
        let p = problem.into();
        let mut v = self.problems.lock().unwrap_or_else(|e| e.into_inner());
        if v.len() < 200 && !v.contains(&p) {
            eprintln!("warning: i18n: {p}");
            v.push(p);
        }
    }

    /// Problems found so far.
    pub fn problems(&self) -> Vec<String> {
        self.problems
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Lookups answered in the default language after a failure.
    pub fn faults(&self) -> u64 {
        self.faults.load(Ordering::Relaxed)
    }

    /// The tags whose catalogues the engine or the site provide.
    pub fn available(&self) -> Vec<String> {
        let mut v: Vec<String> = ENGINE_CATALOGUES
            .iter()
            .map(|(t, _)| t.to_string())
            .collect();
        for l in self.locales.list() {
            v.push(l.tag.to_string());
        }
        v.sort();
        v.dedup();
        v
    }

    /// The catalogue of `tag` (loaded the first time).
    pub fn catalog(&self, tag: &str) -> Arc<Catalog> {
        // The default language, asked for by every page of a site in one
        // language: no lock.
        if tag == &*self.locales.default().tag {
            return self
                .default_cat
                .get_or_init(|| self.catalog_locked(tag))
                .clone();
        }
        self.catalog_locked(tag)
    }

    fn catalog_locked(&self, tag: &str) -> Arc<Catalog> {
        if let Some(c) = self.cats.read().unwrap_or_else(|e| e.into_inner()).get(tag) {
            return c.clone();
        }
        let norm = normalize_tag(tag).unwrap_or_else(|| self.locales.default().tag.to_string());
        if norm != tag
            && let Some(c) = self
                .cats
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .get(&norm)
        {
            return c.clone();
        }
        let fallbacks = self.chain(&norm).iter().map(|t| self.loaded(t)).collect();
        let c = Arc::new(Catalog {
            tag: norm.as_str().into(),
            data: data::for_tag(&norm),
            own: self.loaded(&norm),
            fallbacks,
        });
        let mut w = self.cats.write().unwrap_or_else(|e| e.into_inner());
        // Kept under the name asked for too (`pl_PL`), so the next lookup
        // is one read.
        if norm != tag && tag.len() <= 16 && w.len() < 256 {
            w.insert(tag.to_string(), c.clone());
        }
        w.entry(norm).or_insert(c).clone()
    }

    /// The fallback order after `tag`: its language, the site's default,
    /// English.
    fn chain(&self, tag: &str) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        let lang = tag.split('-').next().unwrap_or(tag).to_string();
        for t in [
            lang,
            self.locales.default().tag.to_string(),
            SOURCE.to_string(),
        ] {
            if t != tag && !out.contains(&t) {
                out.push(t);
            }
        }
        out
    }

    /// One language's own messages (no fallbacks), read once.
    fn loaded(&self, tag: &str) -> Arc<Loaded> {
        if let Some(l) = self
            .loaded
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(tag)
        {
            return l.clone();
        }
        let l = Arc::new(self.load(tag));
        self.loaded
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .entry(tag.to_string())
            .or_insert(l)
            .clone()
    }

    /// Every id the site's catalogue files define (read once; problems
    /// are reported when each language is loaded).
    fn site_ids(&self) -> &HashSet<Box<str>> {
        self.site_ids.get_or_init(|| {
            let mut ids = HashSet::new();
            let Some(site) = &self.site_dir else {
                return ids;
            };
            let Ok(entries) = std::fs::read_dir(site.join("locales")) else {
                return ids;
            };
            let mut tags: Vec<String> = entries
                .flatten()
                .filter_map(|e| {
                    let p = e.path();
                    let stem = p.file_stem()?.to_str()?;
                    normalize_tag(stem)
                })
                .collect();
            tags.sort();
            tags.dedup();
            for tag in tags {
                for path in site_files(site, &tag) {
                    if let Ok(src) = std::fs::read_to_string(&path) {
                        let (r, _) = fluent::parse(&src);
                        ids.extend(r.messages.into_keys());
                    }
                }
            }
            ids
        })
    }

    fn load(&self, tag: &str) -> Loaded {
        let mut res = Resource::default();
        if let Some((_, src)) = ENGINE_CATALOGUES.iter().find(|(t, _)| *t == tag) {
            let (r, errs) = fluent::parse(src);
            for e in errs {
                self.report(format!("engine catalogue {tag}.ftl: {e}"));
            }
            res = r;
            let site = self.site_ids();
            if !site.is_empty() {
                res.messages.retain(|id, _| !site.contains(id));
            }
        }
        if let Some(site) = &self.site_dir {
            for path in site_files(site, tag) {
                let shown = path
                    .strip_prefix(site)
                    .unwrap_or(&path)
                    .display()
                    .to_string();
                let src = match std::fs::read_to_string(&path) {
                    Ok(s) => s,
                    Err(e) => {
                        self.report(format!("{shown}: {e} (skipped)"));
                        continue;
                    }
                };
                let (r, errs) = fluent::parse(&src);
                for e in errs {
                    self.report(format!("{shown}: {e} (that entry is left out)"));
                }
                res.messages.extend(r.messages);
                res.terms.extend(r.terms);
            }
        }
        res.messages.shrink_to_fit();
        res.terms.shrink_to_fit();
        #[cfg(all(feature = "fault-injection", debug_assertions))]
        if self.fault() == faults::BROKEN_CATALOG && tag != self.locales.default().tag.as_ref() {
            self.report(format!(
                "{tag}: the catalogue is broken (injected fault); its pages use {}",
                self.locales.default().tag
            ));
            res = Resource::default();
        }
        Loaded {
            tag: tag.into(),
            plural: plural::rules_for(tag),
            res,
        }
    }

    /// Forget what was read (the fault suite, after clearing a fault).
    /// (The default language's catalogue stays: faults never touch it.)
    pub fn reload(&self) {
        self.cats.write().unwrap_or_else(|e| e.into_inner()).clear();
        self.loaded
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }

    /// `t(id)` in `tag`: a lookup that fails (a panic in a broken
    /// catalogue) is answered in the default language and counted.
    pub fn translate(&self, tag: &str, id: &str, args: &[(&str, Arg)]) -> String {
        let attempt = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            #[cfg(all(feature = "fault-injection", debug_assertions))]
            if self.fault() == faults::PANIC && tag != self.locales.default().tag.as_ref() {
                panic!("injected fault: a translation panicked");
            }
            self.catalog(tag).format(id, args)
        }));
        match attempt {
            Ok(s) => s,
            Err(_) => {
                self.faults.fetch_add(1, Ordering::Relaxed);
                self.report(format!(
                    "a lookup of `{id}` in {tag} failed; answered in {}",
                    self.locales.default().tag
                ));
                let d = self.locales.default().tag.clone();
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    self.catalog(&d).format(id, args)
                }))
                .unwrap_or_else(|_| id.to_string())
            }
        }
    }

    /// The messages `tag` lacks: those of the default language (the
    /// engine's English plus the site's own default-language files) that
    /// neither the engine nor the site gives in `tag` or its language.
    pub fn missing(&self, tag: &str) -> Vec<String> {
        let reference = self.loaded(self.locales.default().tag.as_ref());
        let source = self.loaded(SOURCE);
        let own = self.loaded(tag);
        let lang = tag.split('-').next().unwrap_or(tag);
        let parent = (lang != tag).then(|| self.loaded(lang));
        let mut ids: Vec<String> = reference
            .res
            .messages
            .keys()
            .chain(source.res.messages.keys())
            .filter(|id| {
                !own.res.messages.contains_key(*id)
                    && !parent
                        .as_ref()
                        .is_some_and(|p| p.res.messages.contains_key(*id))
            })
            .map(|k| k.to_string())
            .collect();
        ids.sort();
        ids.dedup();
        ids
    }
}

/// Fault injection for the suite (`fault-injection`, debug builds only):
/// a broken catalogue, and lookups that panic, for one site's catalogues
/// ([`I18n::inject`]) and every language but the default.
#[cfg(all(feature = "fault-injection", debug_assertions))]
pub mod faults {
    pub const BROKEN_CATALOG: u8 = 1;
    pub const PANIC: u8 = 2;
}

#[cfg(all(feature = "fault-injection", debug_assertions))]
impl I18n {
    /// Set a fault (`faults::*`, 0 clears it); what was read is read
    /// again.
    pub fn inject(&self, f: u8) {
        self.fault.store(f, Ordering::Relaxed);
        self.reload();
    }

    fn fault(&self) -> u8 {
        self.fault.load(Ordering::Relaxed)
    }
}

/// The language and time zone of the engine page being answered, set for
/// the request by the engine's language layer.
#[derive(Debug, Clone)]
pub struct RequestLocale {
    pub i18n: Arc<I18n>,
    pub tag: Arc<str>,
    /// The visitor's or account's zone, when known.
    pub time_zone: Option<Arc<str>>,
}

tokio::task_local! {
    static REQUEST: Arc<RequestLocale>;
}

/// Run `f` with `r` as the request's language.
pub async fn scope<F: std::future::Future>(r: Arc<RequestLocale>, f: F) -> F::Output {
    REQUEST.scope(r, f).await
}

/// Run `f` (synchronous) with `r` as the language: mail rendered in a job.
pub fn sync_scope<R>(r: Arc<RequestLocale>, f: impl FnOnce() -> R) -> R {
    REQUEST.sync_scope(r, f)
}

/// The request's language, if a layer set one.
pub fn current() -> Option<Arc<RequestLocale>> {
    REQUEST.try_with(Clone::clone).ok()
}

/// The language and zone to use for an engine page with no `locale` in
/// its context: the request's, else the built-in English.
pub fn current_or_builtin() -> Arc<RequestLocale> {
    current().unwrap_or_else(|| {
        static B: OnceLock<Arc<RequestLocale>> = OnceLock::new();
        B.get_or_init(|| {
            Arc::new(RequestLocale {
                i18n: I18n::builtin().clone(),
                tag: SOURCE.into(),
                time_zone: None,
            })
        })
        .clone()
    })
}

/// `t(id, ...)` from a message id given in Rust: the request's language
/// (or English).
pub fn t(id: &str, args: &[(&str, Arg)]) -> String {
    let r = current_or_builtin();
    r.i18n.translate(&r.tag, id, args)
}

/// A cookie value naming a language (`pl`) or a zone (`Europe/Warsaw`):
/// short, printable, no separators that could start another attribute.
pub fn cookie_value_ok(v: &str) -> bool {
    !v.is_empty()
        && v.len() <= 64
        && v.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'/' | b'+'))
}

/// A `Set-Cookie` value keeping a visitor's choice for a year (`value`
/// checked with [`cookie_value_ok`]; an empty value clears it).
pub fn set_cookie(name: &str, value: &str, secure: bool) -> Option<axum::http::HeaderValue> {
    let (value, age) = if value.is_empty() {
        ("", 0)
    } else if cookie_value_ok(value) {
        (value, 31_536_000)
    } else {
        return None;
    };
    let secure = if secure { "; Secure" } else { "" };
    axum::http::HeaderValue::from_str(&format!(
        "{name}={value}; Path=/; Max-Age={age}; SameSite=Lax; HttpOnly{secure}"
    ))
    .ok()
}

/// The language and zone for the engine's own pages answering a request:
/// the visitor's explicit choice (the cookie the language switcher and
/// sign-in set) when the engine or the site has that language, else the
/// site's default; the zone cookie when it names a zone.
pub fn for_request(i18n: &Arc<I18n>, headers: &axum::http::HeaderMap) -> Arc<RequestLocale> {
    let tag = cookie(headers, LANG_COOKIE)
        .and_then(normalize_tag)
        .filter(|t| i18n.locales.get(t).is_some() || ENGINE_CATALOGUES.iter().any(|(e, _)| *e == t))
        .map(Arc::<str>::from)
        .unwrap_or_else(|| i18n.locales.default().tag.clone());
    let time_zone = cookie(headers, TZ_COOKIE)
        .filter(|z| format::valid_zone(z))
        .map(Arc::<str>::from);
    Arc::new(RequestLocale {
        i18n: i18n.clone(),
        tag,
        time_zone,
    })
}

/// The value of `key` in a query string (`set=pl&next=%2Fpl%2F`), decoded.
pub fn query_value(query: &str, key: &str) -> Option<String> {
    query.split('&').find_map(|kv| {
        let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
        (k == key).then(|| {
            percent_encoding::percent_decode_str(&v.replace('+', " "))
                .decode_utf8_lossy()
                .into_owned()
        })
    })
}

/// Read a cookie of the request.
pub fn cookie<'h>(headers: &'h axum::http::HeaderMap, name: &str) -> Option<&'h str> {
    headers
        .get_all(axum::http::header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .find_map(|c| {
            let (k, v) = c.trim().split_once('=')?;
            (k == name).then_some(v)
        })
        .filter(|v| cookie_value_ok(v))
}

/// Where templates find the catalogues: a site's (pages), or the
/// request's (the engine's own pages, mail).
#[derive(Clone)]
pub enum Source {
    Site(Arc<I18n>),
    Request,
}

impl Source {
    /// The catalogues, language and time zone for a render.
    fn resolve(&self, state: &State) -> (Arc<I18n>, Arc<str>, Option<Arc<str>>) {
        let (i, tag) = self.resolve_tag(state);
        let tz = match self {
            // A page of a site in one language has no zone of its own
            // unless the render gives one (a request page for a signed-in
            // visitor); see `resolve_tag` for why not to look otherwise.
            Source::Site(_) => in_ctx(state, "time_zone"),
            Source::Request => {
                in_ctx(state, "time_zone").or_else(|| current_or_builtin().time_zone.clone())
            }
        };
        (i, tag, tz)
    }

    /// The catalogues and language alone (what `t()` needs: no zone).
    fn resolve_tag(&self, state: &State) -> (Arc<I18n>, Arc<str>) {
        match self {
            // A site in one language: its pages have no `locale` to look
            // for (a lookup that finds nothing walks every scope of the
            // render, several times a page).
            Source::Site(i) if !i.locales.is_multilingual() => {
                (i.clone(), i.locales.default().tag.clone())
            }
            Source::Site(i) => {
                let tag =
                    in_ctx(state, "locale").unwrap_or_else(|| i.locales.default().tag.clone());
                (i.clone(), tag)
            }
            Source::Request => {
                let r = current_or_builtin();
                let tag = in_ctx(state, "locale").unwrap_or_else(|| r.tag.clone());
                (r.i18n.clone(), tag)
            }
        }
    }
}

/// A text value of the render's context.
fn in_ctx(state: &State, k: &str) -> Option<Arc<str>> {
    state
        .lookup(k)
        .filter(|v| !v.is_undefined() && !v.is_none())
        .and_then(|v| v.as_str().map(Arc::<str>::from))
}

fn mj_err(e: impl std::fmt::Display) -> Error {
    Error::new(ErrorKind::InvalidOperation, e.to_string())
}

fn arg_of(v: &Value) -> Arg {
    if let Ok(n) = f64::try_from(v.clone())
        && !v.is_kind_str()
    {
        return Arg::Num(n);
    }
    Arg::Str(match v.as_str() {
        Some(s) => s.to_string(),
        None if v.is_none() || v.is_undefined() => String::new(),
        None => v.to_string(),
    })
}

trait KindExt {
    fn is_kind_str(&self) -> bool;
}

impl KindExt for Value {
    fn is_kind_str(&self) -> bool {
        self.kind() == minijinja::value::ValueKind::String
    }
}

fn when_of(v: &Value) -> Option<format::When> {
    if let Some(s) = v.as_str() {
        return format::parse_when(s);
    }
    if let Ok(n) = i64::try_from(v.clone()) {
        return jiff::Timestamp::from_second(n).ok().map(format::When::At);
    }
    None
}

/// The zone a date filter uses: `tz=` given, the render's, the site's.
fn zone_for(i: &I18n, given: Option<String>, render: Option<Arc<str>>) -> jiff::tz::TimeZone {
    for name in given.as_deref().into_iter().chain(render.as_deref()) {
        if let Ok(z) = format::zone(name) {
            return z;
        }
    }
    i.locales.time_zone().1.clone()
}

/// Add `t`, the formatting filters and `locale_name` to `env`.
pub fn register(env: &mut minijinja::Environment<'static>, src: Source) {
    let s = src.clone();
    env.add_function(
        "t",
        move |state: &State, id: Value, kwargs: Kwargs| -> Result<Value, Error> {
            // Anything that is not text (a missing title, a number) prints
            // as it is; text that is not an id prints unchanged too.
            let Some(id) = id.as_str().map(str::to_string) else {
                return Ok(id);
            };
            let (i, mut tag) = s.resolve_tag(state);
            let mut args: Vec<(&str, Arg)> = Vec::new();
            // Arguments marked safe (markup the template made: `<code>`
            // around a value) are put in as they are; everything else is
            // escaped (see below).
            let mut safe: Vec<String> = Vec::new();
            let keys: Vec<&str> = kwargs.args().collect();
            for k in &keys {
                let v: Value = kwargs.get(k)?;
                if *k == "locale" {
                    if let Some(l) = v.as_str() {
                        tag = l.into();
                    }
                    continue;
                }
                if v.is_safe() && v.as_str().is_some() {
                    args.push((k, Arg::Str(format!("\u{e000}{}\u{e001}", safe.len()))));
                    safe.push(v.to_string());
                    continue;
                }
                args.push((k, arg_of(&v)));
            }
            kwargs.assert_all_used()?;
            if !safe.is_empty() {
                let text = i.translate(&tag, &id, &args);
                let mut out = String::with_capacity(text.len() + 32);
                crate::templates::escape_html(&text, &mut out).map_err(mj_err)?;
                for (n, html) in safe.iter().enumerate() {
                    out = out.replace(&format!("\u{e000}{n}\u{e001}"), html);
                }
                return Ok(Value::from_safe_string(out));
            }
            if args.is_empty()
                && let Ok(Some(s)) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    #[cfg(all(feature = "fault-injection", debug_assertions))]
                    if i.fault() == faults::PANIC && *tag != *i.locales.default().tag {
                        return None;
                    }
                    i.catalog(&tag).simple(&id).cloned()
                }))
            {
                return Ok(Value::from(s));
            }
            Ok(Value::from(i.translate(&tag, &id, &args)))
        },
    );
    // `tr`: the same, for templates that use `t` as a variable name.
    let t = env.globals().find(|(n, _)| *n == "t").map(|(_, v)| v);
    if let Some(t) = t {
        env.add_global("tr", t);
    }
    // The `date` filter of site pages: English as it always was, the
    // page's language otherwise (`long`, or `short`).
    if let Source::Site(_) = &src {
        let s = src.clone();
        env.add_filter(
            "date",
            move |state: &State, v: String, fmt: Option<String>| -> String {
                let short = fmt.as_deref() == Some("short");
                let (i, tag, tz) = s.resolve(state);
                if tag.starts_with("en") {
                    return crate::templates::format_date(&v, short);
                }
                match format::parse_when(&v) {
                    Some(w) => format::date(
                        i.catalog(&tag).data,
                        &w,
                        &zone_for(&i, None, tz),
                        if short { "medium" } else { "long" },
                    ),
                    None => v,
                }
            },
        );
    }
    let s = src.clone();
    env.add_filter(
        "format_number",
        move |state: &State, v: Value, kwargs: Kwargs| -> Result<String, Error> {
            let (i, tag, _) = s.resolve(state);
            let decimals: Option<usize> = kwargs.get("decimals")?;
            let min: Option<usize> = kwargs.get("min")?;
            kwargs.assert_all_used()?;
            let x = f64::try_from(v.clone())
                .ok()
                .or_else(|| v.as_str()?.trim().parse().ok())
                .ok_or_else(|| mj_err("format_number: not a number"))?;
            let d = i.catalog(&tag).data;
            Ok(match decimals {
                Some(n) => format::number(d, x, min.unwrap_or(n), n),
                None => format::number(d, x, min.unwrap_or(0), 3),
            })
        },
    );
    let s = src.clone();
    env.add_filter(
        "format_currency",
        move |state: &State, v: Value, code: String| -> Result<String, Error> {
            let (i, tag, _) = s.resolve(state);
            let x = f64::try_from(v.clone())
                .ok()
                .or_else(|| v.as_str()?.trim().parse().ok())
                .ok_or_else(|| mj_err("format_currency: not a number"))?;
            let code = code.trim().to_ascii_uppercase();
            if code.len() != 3 || !code.bytes().all(|b| b.is_ascii_uppercase()) {
                return Err(mj_err("format_currency: the currency is a code like `EUR`"));
            }
            Ok(format::currency(i.catalog(&tag).data, x, &code))
        },
    );
    let s = src.clone();
    env.add_filter(
        "format_percent",
        move |state: &State, v: Value, kwargs: Kwargs| -> Result<String, Error> {
            let (i, tag, _) = s.resolve(state);
            let decimals: Option<usize> = kwargs.get("decimals")?;
            kwargs.assert_all_used()?;
            let x = f64::try_from(v.clone()).map_err(|_| mj_err("format_percent: not a number"))?;
            Ok(format::percent(
                i.catalog(&tag).data,
                x,
                decimals.unwrap_or(0),
            ))
        },
    );
    for (name, kind) in [
        ("format_date", 0u8),
        ("format_time", 1),
        ("format_datetime", 2),
    ] {
        let s = src.clone();
        env.add_filter(
            name,
            move |state: &State, v: Value, kwargs: Kwargs| -> Result<Value, Error> {
                let (i, tag, render_tz) = s.resolve(state);
                let style: Option<String> = kwargs.get("style")?;
                let tz: Option<String> = kwargs.get("tz")?;
                let zone_label: Option<bool> = kwargs.get("zone")?;
                kwargs.assert_all_used()?;
                if v.is_none() || v.is_undefined() {
                    return Ok(Value::from(()));
                }
                // Something that is not a date prints as it is.
                let Some(when) = when_of(&v) else {
                    return Ok(v);
                };
                let z = zone_for(&i, tz, render_tz);
                let d = i.catalog(&tag).data;
                let style = style.unwrap_or_default();
                Ok(Value::from(match kind {
                    0 => format::date(d, &when, &z, &style),
                    1 => format::time(d, &when, &z, &style),
                    _ => format::datetime(d, &when, &z, &style, zone_label.unwrap_or(false)),
                }))
            },
        );
    }
    let s = src;
    env.add_function("locale_name", move |state: &State, tag: String| -> String {
        let (i, _, _) = s.resolve(state);
        if let Some(l) = i.locales.get(&tag) {
            return l.name.clone();
        }
        data::find(&tag).map_or(tag, |d| d.name.to_string())
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(toml_text: &str) -> I18nConfig {
        toml::from_str(toml_text).unwrap()
    }

    #[test]
    fn tags_are_normalised() {
        assert_eq!(normalize_tag("pt_br").as_deref(), Some("pt-BR"));
        assert_eq!(normalize_tag("ZH-hant-tw").as_deref(), Some("zh-Hant-TW"));
        assert_eq!(normalize_tag("es-419").as_deref(), Some("es-419"));
        assert!(normalize_tag("english").is_none());
        assert!(normalize_tag("en-").is_none());
        assert!(normalize_tag("../x").is_none());
    }

    #[test]
    fn fallback_chains_end_at_the_default_and_refuse_cycles() {
        let l = Locales::from_config(
            "en",
            &cfg("locales = ['en', 'de', 'de-CH', 'pl', 'cs']\n\
                  fallback_pages = true\n\
                  [fallback]\n'de-CH' = 'de'\ncs = ['pl']"),
        )
        .unwrap();
        let chain = |t: &str| -> Vec<String> {
            l.fallback_chain(t)
                .iter()
                .map(ToString::to_string)
                .collect()
        };
        assert_eq!(chain("de-CH"), ["de", "en"]);
        assert_eq!(chain("cs"), ["pl", "en"]);
        // Not listed: the default language.
        assert_eq!(chain("pl"), ["en"]);
        assert!(chain("en").is_empty());
        assert!(l.fallback_pages());
        // `de-CH` with only English published shows English; with German
        // published, German; with its own, itself.
        assert_eq!(l.shown_for("de-CH", |t| t == "en"), Some("en"));
        assert_eq!(l.shown_for("de-CH", |t| t != "de-CH"), Some("de"));
        assert_eq!(l.shown_for("de-CH", |_| true), Some("de-CH"));
        assert_eq!(l.shown_for("de-CH", |_| false), None);
        // Off (the default): only the language itself.
        let off = Locales::from_config("en", &cfg("locales = ['en', 'pl']")).unwrap();
        assert!(!off.fallback_pages());
        assert_eq!(off.shown_for("pl", |t| t == "en"), None);
        assert_eq!(off.fallback_chain("pl").len(), 1);

        for (bad, says) in [
            ("[fallback]\npl = 'cs'\ncs = 'pl'", "a cycle (pl → cs → pl)"),
            (
                "[fallback]\npl = ['de', 'cs']\ncs = ['de', 'pl']",
                "a cycle",
            ),
            (
                "[fallback]\npl = 'pl'",
                "listed twice or is the language itself",
            ),
            (
                "[fallback]\npl = 'it'",
                "`it` is not one of the site's languages",
            ),
            (
                "[fallback]\nit = 'pl'",
                "`it` is not one of the site's languages",
            ),
            ("[fallback]\nen = 'pl'", "the default language"),
        ] {
            let e = Locales::from_config(
                "en",
                &cfg(&format!("locales = ['en', 'pl', 'cs', 'de']\n{bad}")),
            )
            .unwrap_err();
            assert!(e.contains(says), "{bad}: {e}");
        }
    }

    #[test]
    fn prefixes_domains_and_splitting() {
        let l = Locales::from_config(
            "en",
            &cfg("locales = ['en', 'pl', 'ar']\n[domains]\nar = 'https://example.ae'"),
        )
        .unwrap();
        assert!(l.is_multilingual());
        assert_eq!(l.split("/pl/o-nas/").0.unwrap().tag.as_ref(), "pl");
        assert_eq!(l.split("/pl/o-nas/").1, "/o-nas/");
        assert_eq!(l.split("/pl").1, "/");
        assert_eq!(l.split("/plates/").0.unwrap().tag.as_ref(), "en");
        assert_eq!(l.split("/about/").1, "/about/");
        assert_eq!(l.path(l.get("pl").unwrap(), "/x/"), "/pl/x/");
        assert_eq!(
            l.public_url("https://example.com", "/ar/x/"),
            "https://example.ae/x/"
        );
        assert_eq!(
            l.public_url("https://example.com/", "/pl/x/"),
            "https://example.com/pl/x/"
        );
        assert_eq!(l.for_host("example.ae:443").unwrap().tag.as_ref(), "ar");
        assert!(l.get("AR").unwrap().rtl);

        let p = Locales::from_config(
            "en",
            &cfg("locales = ['en', 'pt-BR']\nprefix_default = true\n[prefixes]\npt-BR = 'br'"),
        )
        .unwrap();
        assert_eq!(p.split("/").0, None);
        assert_eq!(p.split("/en/x/").0.unwrap().tag.as_ref(), "en");
        assert_eq!(p.split("/br/x/").0.unwrap().tag.as_ref(), "pt-BR");

        for bad in [
            "locales = ['en', 'pl', 'pl']",
            "locales = ['pl']",
            "locales = ['en', 'xx-yy-zz']",
            "locales = ['en', 'pl']\n[prefixes]\npl = 'admin'",
            "locales = ['en', 'pl']\n[domains]\npl = 'example.pl'",
            "locales = ['en', 'pl']\ntime_zone = 'Mars/Base'",
            "locales = ['en']\n[names]\nde = 'Deutsch'",
        ] {
            assert!(Locales::from_config("en", &cfg(bad)).is_err(), "{bad}");
        }
    }

    #[test]
    fn accept_language_negotiation() {
        let l = Locales::from_config("en", &cfg("locales = ['en', 'pl', 'pt-BR']")).unwrap();
        let tag = |h: &str| l.negotiate(h).map(|x| x.tag.to_string());
        assert_eq!(tag("pl-PL,pl;q=0.9,en;q=0.8").as_deref(), Some("pl"));
        assert_eq!(tag("de-DE,de;q=0.9,en;q=0.5").as_deref(), Some("en"));
        assert_eq!(tag("pt;q=0.9, en;q=0.4").as_deref(), Some("pt-BR"));
        assert_eq!(tag("en;q=0.2, pl;q=0.8").as_deref(), Some("pl"));
        assert_eq!(tag("fr, *;q=0.1"), None);
        assert_eq!(tag(""), None);
    }

    #[test]
    fn the_engine_catalogues_parse_and_english_is_complete() {
        let i = I18n::new(
            Locales::from_config("en", &cfg("locales = ['en', 'es', 'ar']")).unwrap(),
            None,
        );
        for (tag, _) in ENGINE_CATALOGUES {
            let _ = i.catalog(tag);
        }
        assert!(i.problems().is_empty(), "{:?}", i.problems());
        // Every engine catalogue's ids exist in English.
        let en = i.catalog("en");
        for (tag, _) in ENGINE_CATALOGUES {
            for id in i.catalog(tag).ids() {
                assert!(en.has_own(id), "{tag}.ftl has `{id}`, which en.ftl lacks");
            }
        }
        assert!(i.missing("en").is_empty());
    }

    /// The fault suite's case (in `scripts/check-compartments.sh`): a
    /// broken catalogue and a lookup that panics are answered in the
    /// default language and reported, and the language is back when the
    /// fault is cleared.
    #[cfg(all(feature = "fault-injection", debug_assertions))]
    #[test]
    fn faults_fall_back_to_the_default_language_and_recover() {
        let i = I18n::new(
            Locales::from_config("en", &cfg("locales = ['en', 'es']")).unwrap(),
            None,
        );
        assert_eq!(i.translate("es", "sign-in", &[]), "Iniciar sesión");
        i.inject(faults::BROKEN_CATALOG);
        assert_eq!(i.translate("pl", "sign-in", &[]), "Sign in");
        assert!(
            i.problems().iter().any(|p| p.contains("broken")),
            "{:?}",
            i.problems()
        );
        i.inject(faults::PANIC);
        assert_eq!(i.translate("es", "sign-in", &[]), "Sign in");
        assert!(i.faults() >= 1);
        // A template's `t()` keeps rendering too.
        let mut env = minijinja::Environment::new();
        register(&mut env, Source::Site(std::sync::Arc::new(i)));
        let out = env
            .render_str("{{ t('sign-in', locale='es') }}|{{ t('sign-in') }}", ())
            .unwrap();
        assert_eq!(out, "Sign in|Sign in");
        // Cleared, the language is back.
        let i = I18n::new(
            Locales::from_config("en", &cfg("locales = ['en', 'es']")).unwrap(),
            None,
        );
        i.inject(faults::PANIC);
        i.inject(0);
        assert_eq!(i.translate("es", "sign-in", &[]), "Iniciar sesión");
    }

    #[test]
    fn simplified_chinese_falls_back_through_chinese_to_english_with_no_plurals() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("locales")).unwrap();
        // A site's message in `zh` (the language) is found for `zh-Hans`.
        std::fs::write(dir.path().join("locales/zh.ftl"), "site-only = 网站\n").unwrap();
        let i = I18n::new(
            Locales::from_config("en", &cfg("locales = ['en', 'zh-Hans']")).unwrap(),
            Some(dir.path()),
        );
        assert_eq!(i.chain("zh-Hans"), ["zh", "en"]);
        assert_eq!(i.translate("zh-Hans", "sign-in", &[]), "登录");
        assert_eq!(i.translate("zh-Hans", "site-only", &[]), "网站");
        // Not in the Chinese catalogue: English.
        assert_eq!(
            i.translate("zh-Hans", "admin-notice-form-saved", &[]),
            "Form saved."
        );
        // No plural forms: one and many read the same way.
        for n in [1.0, 2.0, 5.0] {
            assert_eq!(
                plural::rules_for("zh-Hans")(&plural::Operands::from_f64(n)),
                plural::Category::Other
            );
        }
        let n = |x: f64| [("count", Arg::Num(x)), ("query", Arg::Str("铁".into()))];
        assert_eq!(
            i.translate("zh-Hans", "search-results", &n(1.0)),
            "找到 1 条“铁”的结果"
        );
        assert_eq!(
            i.translate("zh-Hans", "search-results", &n(0.0)),
            "没有找到“铁”的结果"
        );
        // The catalogue itself has only default variants, never `one`.
        let (res, errs) = fluent::parse(
            ENGINE_CATALOGUES
                .iter()
                .find(|(t, _)| *t == "zh-Hans")
                .unwrap()
                .1,
        );
        assert!(errs.is_empty(), "{errs:?}");
        fn plural_keys(p: &[fluent::Seg], out: &mut Vec<String>) {
            for s in p {
                if let fluent::Seg::Select { variants, .. } = s {
                    for (k, v) in variants {
                        if let fluent::Key::Ident(k) = k {
                            out.push(k.to_string());
                        }
                        plural_keys(v, out);
                    }
                }
            }
        }
        for (id, e) in &res.messages {
            let mut keys = Vec::new();
            plural_keys(e.value.as_deref().unwrap_or_default(), &mut keys);
            for k in keys {
                assert!(
                    !["zero", "one", "two", "few", "many"].contains(&k.as_str()),
                    "{id}: {k}"
                );
            }
        }
        assert_eq!(data::for_tag("zh-Hans").date[1], "y年M月d日");
    }

    /// Polish is a test fixture (not a shipped language): four plural
    /// categories through a catalogue read like a site's.
    #[test]
    fn the_polish_fixture_exercises_four_plural_categories() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("locales")).unwrap();
        std::fs::write(
            dir.path().join("locales/pl.ftl"),
            include_str!("fixtures/pl.ftl"),
        )
        .unwrap();
        let i = I18n::new(
            Locales::from_config("en", &cfg("locales = ['en', 'pl']")).unwrap(),
            Some(dir.path()),
        );
        let q = |n: f64| {
            i.translate(
                "pl",
                "search-results",
                &[("count", Arg::Num(n)), ("query", Arg::Str("żelazo".into()))],
            )
        };
        assert_eq!(q(1.0), "1 wynik dla „żelazo”");
        assert_eq!(q(3.0), "3 wyniki dla „żelazo”");
        assert_eq!(q(5.0), "5 wyników dla „żelazo”");
        assert_eq!(q(22.0), "22 wyniki dla „żelazo”");
        assert_eq!(q(1.5), "1,5 wyniku dla „żelazo”");
        assert!(i.problems().is_empty(), "{:?}", i.problems());
        assert!(!ENGINE_CATALOGUES.iter().any(|(t, _)| *t == "pl"));
    }

    #[test]
    fn unknown_locales_and_missing_messages_fall_back_to_english() {
        // A site language with no catalogue, no formatting data and no
        // plural rules of its own (Yoruba), and a tag the site does not
        // have at all.
        let i = I18n::new(
            Locales::from_config("en", &cfg("locales = ['en', 'yo']")).unwrap(),
            None,
        );
        assert_eq!(i.translate("yo", "sign-in", &[]), "Sign in");
        assert_eq!(i.translate("zh-Hant", "sign-in", &[]), "Sign in");
        assert_eq!(i.translate("yo", "no-such-message", &[]), "no-such-message");
        let n = [("count", Arg::Num(1.0)), ("query", Arg::Str("x".into()))];
        assert_eq!(i.translate("yo", "search-results", &n), "1 result for “x”");
        assert_eq!(i.catalog("yo").data.tag, "en");
        assert!(i.missing("yo").contains(&"sign-in".to_string()));
    }

    /// Every English message is in each shipped catalogue, or listed as
    /// untranslated in `locales/untranslated.txt`. A new English message
    /// (or one dropped from a catalogue) fails this until the file is
    /// brought up to date (`HAMMERWRIGHT_BLESS=1`), so a gap is always
    /// reported, never silent; CI runs it with the other tests.
    #[test]
    fn every_english_message_is_translated_or_listed_as_untranslated() {
        let i = I18n::new(Locales::single("en"), None);
        let mut report = String::from(
            "# The engine's English messages each shipped catalogue lacks (shown in\n\
             # English). Kept by `cargo test -p engine-core --lib i18n` with\n\
             # HAMMERWRIGHT_BLESS=1; see docs \"Adding a language\".\n",
        );
        for (tag, _) in ENGINE_CATALOGUES {
            if *tag == SOURCE {
                continue;
            }
            let missing = i.missing(tag);
            report.push_str(&format!("\n[{tag}] {}\n", missing.len()));
            for m in &missing {
                report.push_str(m);
                report.push('\n');
            }
        }
        let path =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("locales/untranslated.txt");
        if std::env::var("HAMMERWRIGHT_BLESS").is_ok_and(|v| v == "1") {
            std::fs::write(&path, &report).unwrap();
        }
        let current = std::fs::read_to_string(&path).unwrap_or_default();
        assert!(
            current == report,
            "{} is out of date: the engine's catalogues and English differ from it. Translate \
             the new messages, or run this test with HAMMERWRIGHT_BLESS=1 to list them as \
             untranslated",
            path.display()
        );
    }

    #[test]
    fn markup_arguments_stay_markup_and_the_rest_is_escaped() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("locales")).unwrap();
        std::fs::write(
            dir.path().join("locales/en.ftl"),
            "order = Order { $id } for <{ $who }> & co.\n",
        )
        .unwrap();
        let i = I18n::new(Locales::single("en"), Some(dir.path()));
        let mut env = minijinja::Environment::new();
        env.set_auto_escape_callback(|_| minijinja::AutoEscape::Html);
        register(&mut env, Source::Site(Arc::new(i)));
        let out = env
            .render_named_str(
                "x.html",
                "{{ t('order', id=('<code>' ~ ('<a1>' | e) ~ '</code>') | safe, who='<b>') }}",
                (),
            )
            .unwrap();
        assert_eq!(
            out,
            "Order <code>&lt;a1&gt;</code> for &lt;&lt;b&gt;&gt; &amp; co."
        );
    }

    #[test]
    fn site_catalogues_override_and_fall_back() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("locales/pl")).unwrap();
        std::fs::write(
            dir.path().join("locales/en.ftl"),
            "greeting = Hello\nonly-en = Only English\ncount = { $n ->\n    [one] { $n } thing\n   *[other] { $n } things\n}\n",
        )
        .unwrap();
        std::fs::write(
            dir.path().join("locales/pl/site.ftl"),
            "greeting = Cześć\ncount = { $n ->\n    [one] { $n } rzecz\n    [few] { $n } rzeczy\n   *[many] { $n } rzeczy\n}\nbroken = { $x\n",
        )
        .unwrap();
        let i = I18n::new(
            Locales::from_config("en", &cfg("locales = ['en', 'pl']")).unwrap(),
            Some(dir.path()),
        );
        assert_eq!(i.translate("pl", "greeting", &[]), "Cześć");
        assert_eq!(i.translate("pl", "only-en", &[]), "Only English");
        assert_eq!(i.translate("pl", "nowhere", &[]), "nowhere");
        assert_eq!(
            i.translate("pl", "count", &[("n", Arg::Num(1234.0))]),
            "1234 rzeczy"
        );
        assert_eq!(
            i.translate("en", "count", &[("n", Arg::Num(1234.0))]),
            "1,234 things"
        );
        let p = i.problems();
        assert!(
            p.iter()
                .any(|x| x.contains("locales/pl/site.ftl") && x.contains("line 7")),
            "{p:?}"
        );
        let missing = i.missing("pl");
        assert!(missing.contains(&"only-en".to_string()));
        assert!(!missing.contains(&"greeting".to_string()));
    }
}
