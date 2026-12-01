//! SEO and sharing (DECISIONS.md, "Contrib set and SEO"): what a page
//! tells search engines and link previews, and the feeds.
//!
//! Template functions (the built-in layout prints them through
//! `seo.html`; a site's own layout can `{% include "seo.html" %}`):
//!
//! * `canonical_url(page)`: the page's one address, absolute (a page or
//!   item with a `canonical` value, a field of type `url`, names another);
//! * `social_card(page, title=, subtitle=, template=)`: the URL of the
//!   page's social card ([`crate::cards`]), drawn at publish; `none` when
//!   `[seo] cards` is off and no `[seo] image` is set;
//! * `jsonld(page)`: structured data as a `<script
//!   type="application/ld+json">` element. Core gives the home page a
//!   `WebSite`; the `content` feature replaces it for items whose type
//!   file declares `[jsonld]`;
//! * `alternates(page)`: the page in each language it exists in, for
//!   `hreflang` links, with `x-default` (the default language's version,
//!   or `/` when every language has a prefix): [`alternates`]. Empty on a
//!   site with one language;
//! * `feeds()`: the site's feeds, for `<link rel="alternate">`;
//! * `feed_entries(feed)`: a feed route's entries ([`crate::config::FeedConfig`]);
//! * filters `rfc3339` and `rfc822`: dates for Atom and RSS.

use std::sync::Arc;

use minijinja::value::{Kwargs, Value};
use minijinja::{Error, ErrorKind, State};
use serde::{Deserialize, Serialize};

use crate::config::{FeedFormat, SiteConfig};

/// `[seo]` in site.toml.
#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct SeoConfig {
    /// Draw a social card for every published page that asks for one
    /// (the built-in layout does). Off by default: each card is a PNG of
    /// about 30 KB, drawn once per change of its page's title.
    #[serde(default)]
    pub cards: bool,
    /// Card colours (`#rrggbb`); the built-in card template uses them.
    #[serde(default)]
    pub card_background: Option<String>,
    #[serde(default)]
    pub card_foreground: Option<String>,
    #[serde(default)]
    pub card_accent: Option<String>,
    /// The image of pages without a card (a path under the site, or an
    /// https URL).
    #[serde(default)]
    pub image: Option<String>,
    /// The site's account for `twitter:site` (`@example`).
    #[serde(default)]
    pub twitter: Option<String>,
}

impl SeoConfig {
    pub fn validate(&self) -> Result<(), String> {
        for (k, v) in [
            ("card_background", &self.card_background),
            ("card_foreground", &self.card_foreground),
            ("card_accent", &self.card_accent),
        ] {
            if let Some(v) = v {
                crate::cards::Rgb::parse(v).map_err(|e| format!("[seo] {k}: {e}"))?;
            }
        }
        if let Some(t) = &self.twitter
            && (!t.starts_with('@')
                || t.len() > 16
                || !t[1..]
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_'))
        {
            return Err("[seo] twitter must be an account name like `@example`".into());
        }
        Ok(())
    }
}

/// A page in another language: what `hreflang` links name.
#[derive(Debug, Clone, Serialize)]
pub struct Alternate {
    /// A BCP 47 language tag (`en`, `de-CH`), or `x-default`.
    pub lang: String,
    /// The page's path in that language.
    pub url: String,
}

/// The `hreflang` links of a page whose versions (language, path) are
/// `versions`: one per language, absolute (on a language's own domain when
/// it has one), and `x-default`. None for a page in one language only.
pub fn alternates(
    site: &SiteConfig,
    locales: &crate::i18n::Locales,
    versions: &[(String, String)],
) -> Vec<Alternate> {
    if versions.len() < 2 {
        return Vec::new();
    }
    let base = &site.site.base_url;
    let mut out: Vec<Alternate> = versions
        .iter()
        .map(|(lang, path)| Alternate {
            lang: lang.clone(),
            url: locales.public_url(base, path),
        })
        .collect();
    let d = locales.default();
    let default_path = versions
        .iter()
        .find(|(l, _)| **l == *d.tag)
        .map(|(_, p)| p.clone());
    let x = match default_path {
        // Every language prefixed: the root chooses for the visitor.
        Some(p) if !d.prefix.is_empty() && locales.split(&p).1 == "/" => Some("/".to_string()),
        Some(p) => Some(p),
        None => None,
    };
    if let Some(p) = x {
        out.push(Alternate {
            lang: "x-default".into(),
            url: locales.public_url(base, &p),
        });
    }
    out
}

fn err(e: impl std::fmt::Display) -> Error {
    Error::new(ErrorKind::InvalidOperation, e.to_string())
}

fn attr_str(v: &Value, key: &str) -> Option<String> {
    v.get_attr(key)
        .ok()
        .filter(|x| !x.is_undefined() && !x.is_none())
        .map(|x| match x.as_str() {
            Some(s) => s.to_string(),
            None => x.to_string(),
        })
        .filter(|s| !s.trim().is_empty())
}

/// `path` made absolute with the site's address (unchanged when it is
/// absolute already or the site has none).
pub fn absolute(base: &str, path: &str) -> String {
    if path.starts_with("http://") || path.starts_with("https://") {
        path.to_string()
    } else {
        format!("{}{path}", base.trim_end_matches('/'))
    }
}

/// `value` as a `<script type="application/ld+json">` element, safe to
/// print: `<`, `>` and `&` are written as `\u003c`... so no text in it can
/// close the element.
pub fn script(value: &serde_json::Value) -> Value {
    let json = serde_json::to_string(value).unwrap_or_else(|_| "{}".into());
    let json = json
        .replace('<', "\\u003c")
        .replace('>', "\\u003e")
        .replace('&', "\\u0026");
    Value::from_safe_string(format!(
        "<script type=\"application/ld+json\">{json}</script>"
    ))
}

/// The home page's structured data: the site as a `WebSite`.
pub fn website(cfg: &SiteConfig) -> serde_json::Value {
    let mut m = serde_json::Map::new();
    m.insert("@context".into(), "https://schema.org".into());
    m.insert("@type".into(), "WebSite".into());
    m.insert("name".into(), cfg.site.name.clone().into());
    if !cfg.site.base_url.is_empty() {
        m.insert("url".into(), absolute(&cfg.site.base_url, "/").into());
    }
    if let Some(d) = &cfg.site.description {
        m.insert("description".into(), d.clone().into());
    }
    serde_json::Value::Object(m)
}

/// `2026-11-20` or `2026-11-20T10:00:00Z` as RFC 3339 (a date alone is
/// midnight UTC); anything else unchanged.
pub fn rfc3339(s: &str) -> String {
    let s = s.trim();
    if s.len() == 10 && s.as_bytes()[4] == b'-' && s.as_bytes()[7] == b'-' {
        format!("{s}T00:00:00Z")
    } else {
        s.to_string()
    }
}

/// An RFC 3339 time (UTC, `Z`) as RFC 822 for RSS: `Mon, 30 Nov 2026
/// 10:00:00 +0000`. Anything it cannot read is returned unchanged.
pub fn rfc822(s: &str) -> String {
    let t = rfc3339(s);
    let b = t.as_bytes();
    let num = |a: usize, z: usize| t.get(a..z).and_then(|x| x.parse::<i64>().ok());
    let (Some(y), Some(m), Some(d)) = (num(0, 4), num(5, 7), num(8, 10)) else {
        return s.to_string();
    };
    if b.len() < 19 || !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return s.to_string();
    }
    let time = &t[11..19];
    // Days since 1970-01-01 (Howard Hinnant's algorithm), for the weekday.
    let (yy, mm) = if m <= 2 { (y - 1, m + 9) } else { (y, m - 3) };
    let era = yy.div_euclid(400);
    let yoe = yy - era * 400;
    let doy = (153 * mm + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    const DAYS: [&str; 7] = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"];
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    format!(
        "{}, {d:02} {} {y:04} {time} +0000",
        DAYS[days.rem_euclid(7) as usize],
        MONTHS[(m - 1) as usize]
    )
}

/// The canonical URL of `page` (see the module): on its language's own
/// domain when it has one.
fn canonical(base: &str, locales: &crate::i18n::Locales, page: &Value) -> Option<String> {
    if let Some(c) = attr_str(page, "canonical")
        && (c.starts_with("https://") || c.starts_with("http://") || c.starts_with('/'))
        && !c.starts_with("//")
    {
        return Some(locales.public_url(base, &c));
    }
    attr_str(page, "url").map(|u| locales.public_url(base, &u))
}

/// Register the functions and filters of this module on `env` (before the
/// extensions, which may replace `jsonld`).
pub fn register(
    env: &mut minijinja::Environment<'static>,
    cfg: &SiteConfig,
    locales: &Arc<crate::i18n::Locales>,
) {
    let cfg = Arc::new(cfg.clone());
    env.add_filter("rfc3339", |s: String| rfc3339(&s));
    env.add_filter("rfc822", |s: String| rfc822(&s));

    let c = cfg.clone();
    let l = locales.clone();
    env.add_function("canonical_url", move |page: Value| -> Value {
        canonical(&c.site.base_url, &l, &page)
            .map(Value::from)
            .unwrap_or(Value::from(()))
    });

    let c = cfg.clone();
    env.add_function("seo_twitter", move || -> Value {
        c.seo
            .twitter
            .clone()
            .map(Value::from)
            .unwrap_or(Value::from(()))
    });

    // The page's versions are the render's `translations` (a multilingual
    // site's pages only): nothing to read on a site with one language.
    let c = cfg.clone();
    let l = locales.clone();
    env.add_function("alternates", move |state: &State, _page: Value| -> Value {
        if !l.is_multilingual() {
            return Value::from(Vec::<Value>::new());
        }
        let Some(list) = state.lookup("translations").filter(|v| !v.is_undefined()) else {
            return Value::from(Vec::<Value>::new());
        };
        let versions: Vec<(String, String)> = list
            .try_iter()
            .into_iter()
            .flatten()
            .filter_map(|v| Some((attr_str(&v, "locale")?, attr_str(&v, "url")?)))
            .collect();
        Value::from_serialize(alternates(&c, &l, &versions))
    });

    // Built once: the site's settings do not change while it runs.
    let home = script(&website(&cfg));
    env.add_function("jsonld", move |page: Value| -> Value {
        if attr_str(&page, "url").as_deref() == Some("/") {
            home.clone()
        } else {
            Value::from_safe_string(String::new())
        }
    });

    let c = cfg.clone();
    env.add_function(
        "social_card",
        move |state: &State, page: Value, kwargs: Kwargs| -> Result<Value, Error> {
            social_card(state, &c, &page, kwargs)
        },
    );

    // The feeds of the page's language (a multilingual site has one of
    // each feed per language, at its prefix), built once.
    let feeds_in = |l: Option<&crate::i18n::Locale>| -> Value {
        Value::from(
            cfg.routes
                .iter()
                .filter_map(|r| {
                    let f = r.feed.as_ref()?;
                    let path = match l {
                        Some(l) => crate::routes::localised_path(r, locales, l),
                        None => r.path.clone(),
                    };
                    Some(minijinja::context! {
                        url => locales.public_url(&cfg.site.base_url, &path),
                        title => r.title.clone().unwrap_or_else(|| cfg.site.name.clone()),
                        mime => f.format.mime(),
                    })
                })
                .collect::<Vec<_>>(),
        )
    };
    let by_locale: std::collections::HashMap<String, Value> = if locales.is_multilingual() {
        locales
            .list()
            .iter()
            .map(|l| (l.tag.to_string(), feeds_in(Some(l))))
            .collect()
    } else {
        Default::default()
    };
    let default_feeds = if locales.is_multilingual() {
        feeds_in(Some(locales.default()))
    } else {
        feeds_in(None)
    };
    env.add_function("feeds", move |state: &State| -> Value {
        if !by_locale.is_empty()
            && let Some(l) = state.lookup("locale")
            && let Some(f) = l.as_str().and_then(|t| by_locale.get(t))
        {
            return f.clone();
        }
        default_feeds.clone()
    });

    let c = cfg;
    env.add_function(
        "feed_entries",
        move |state: &State, feed: Value| -> Result<Value, Error> {
            feed_entries(state, &c, &feed)
        },
    );
}

fn social_card(
    state: &State,
    cfg: &SiteConfig,
    page: &Value,
    kwargs: Kwargs,
) -> Result<Value, Error> {
    let title: Option<String> = kwargs.get("title")?;
    let subtitle: Option<String> = kwargs.get("subtitle")?;
    let template: Option<String> = kwargs.get("template")?;
    kwargs.assert_all_used()?;
    let fallback = || {
        cfg.seo
            .image
            .as_ref()
            .map(|i| Value::from(absolute(&cfg.site.base_url, i)))
            .unwrap_or(Value::from(()))
    };
    if !cfg.seo.cards || !crate::cards::available() {
        return Ok(fallback());
    }
    let Some(url) = attr_str(page, "url") else {
        return Ok(fallback());
    };
    let Some((card_url, rel)) = crate::cards::location(&url) else {
        return Ok(fallback());
    };
    let name = template.unwrap_or_else(|| "default".into());
    if name.is_empty()
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(err(format!("social_card: bad template name `{name}`")));
    }
    let card = Value::from(absolute(&cfg.site.base_url, &card_url));
    // A page rendered per request records no card (it was drawn when the
    // page was published): its address is all it needs. Parsing the card
    // template and rendering its strings on every request cost a page
    // rendered per request a quarter of its speed (DECISIONS.md, "Contrib
    // set and SEO", the speed note).
    if !crate::cards::collecting() {
        return Ok(card);
    }
    let tmpl = state.env().get_template(&format!("cards/{name}.toml"))?;
    let parsed = crate::cards::Template::parse(tmpl.source())
        .map_err(|e| err(format!("cards/{name}.toml: {e}")))?;
    let title = title
        .or_else(|| attr_str(page, "title"))
        .unwrap_or_else(|| cfg.site.name.clone());
    let colour = |v: &Option<String>, d: &str| v.clone().unwrap_or_else(|| d.to_string());
    let ctx = minijinja::context! {
        page => page.clone(),
        site => state.lookup("site").unwrap_or_default(),
        title => title,
        subtitle => subtitle.unwrap_or_else(|| cfg.site.name.clone()),
        background => colour(&cfg.seo.card_background, "#1d2433"),
        foreground => colour(&cfg.seo.card_foreground, "#ffffff"),
        accent => colour(&cfg.seo.card_accent, "#e8a33d"),
    };
    let spec = parsed
        .resolve(|s| {
            if s.contains("{{") || s.contains("{%") {
                state
                    .env()
                    .render_str(s, ctx.clone())
                    .map_err(|e| e.to_string())
            } else {
                Ok(s.to_string())
            }
        })
        .map_err(|e| err(format!("cards/{name}.toml: {e}")))?;
    let hash = spec.hash();
    crate::cards::record(crate::cards::Request { rel, spec, hash });
    Ok(card)
}

/// One entry of a feed, from an item (`list_items`) or a named query's
/// row: `title`, `url`, `updated_at`/`updated`, `published_at`/`date`,
/// the summary and content fields the feed names (or `summary`,
/// `description`, `content`, `body`).
fn entry(cfg: &SiteConfig, feed: &Value, e: &Value) -> Option<Value> {
    let url = attr_str(e, "url")?;
    let pick = |names: &[&str]| names.iter().find_map(|n| attr_str(e, n));
    let field = |key: &str, defaults: &[&str]| match attr_str(feed, key) {
        Some(f) => attr_str(e, &f),
        None => pick(defaults),
    };
    let published = pick(&["published_at", "published", "date"]).map(|d| rfc3339(&d));
    let updated = pick(&["updated_at", "updated"])
        .map(|d| rfc3339(&d))
        .or_else(|| published.clone());
    Some(minijinja::context! {
        title => attr_str(e, "title").unwrap_or_else(|| url.clone()),
        url => absolute(&cfg.site.base_url, &url),
        id => absolute(&cfg.site.base_url, &url),
        updated => updated.clone().unwrap_or_else(|| "1970-01-01T00:00:00Z".into()),
        published => published,
        // Plain strings: printed escaped, so the HTML of a Markdown field
        // arrives as text the reader shows as HTML (`type="html"`).
        summary => field("summary", &["summary", "description"]),
        content => field("content", &["content", "body"]),
    })
}

fn feed_entries(state: &State, cfg: &SiteConfig, feed: &Value) -> Result<Value, Error> {
    let limit = feed
        .get_attr("limit")
        .ok()
        .and_then(|v| v.as_usize())
        .unwrap_or(20);
    let raw = if let Some(ty) = attr_str(feed, "type") {
        let f = state
            .lookup("list_items")
            .filter(|v| !v.is_undefined())
            .ok_or_else(|| {
                err("feed_entries: a feed of a content type needs the `content` feature")
            })?;
        let mut kw: Vec<(&str, Value)> = vec![
            ("limit", Value::from(limit)),
            ("order", Value::from("newest")),
        ];
        if let Some(t) = attr_str(feed, "term") {
            kw.push(("term", Value::from(t)));
        }
        f.call(
            state,
            &[Value::from(ty), Value::from(Kwargs::from_iter(kw))],
        )?
    } else if let Some(q) = attr_str(feed, "query") {
        let f = state
            .lookup("query")
            .filter(|v| !v.is_undefined())
            .ok_or_else(|| err("feed_entries: a feed of a named query needs an app crate"))?;
        f.call(state, &[Value::from(q)])?
    } else {
        return Err(err("feed_entries: the feed has neither `type` nor `query`"));
    };
    let mut entries = Vec::new();
    if let Ok(it) = raw.try_iter() {
        for e in it.take(limit) {
            if let Some(x) = entry(cfg, feed, &e) {
                entries.push(x);
            }
        }
    }
    let updated = entries
        .iter()
        .filter_map(|e| attr_str(e, "updated"))
        .max()
        .unwrap_or_else(|| "1970-01-01T00:00:00Z".into());
    Ok(minijinja::context! { entries => entries, updated => updated })
}

impl FeedFormat {
    /// The feed's media type, for `<link rel="alternate">`.
    pub fn mime(self) -> &'static str {
        match self {
            FeedFormat::Atom => "application/atom+xml",
            FeedFormat::Rss => "application/rss+xml",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_for_feeds() {
        assert_eq!(rfc3339("2026-11-20"), "2026-11-20T00:00:00Z");
        assert_eq!(rfc3339("2026-11-20T10:00:00Z"), "2026-11-20T10:00:00Z");
        assert_eq!(
            rfc822("2026-11-30T10:05:00Z"),
            "Mon, 30 Nov 2026 10:05:00 +0000"
        );
        assert_eq!(rfc822("1970-01-01"), "Thu, 01 Jan 1970 00:00:00 +0000");
        assert_eq!(
            rfc822("2024-02-29T00:00:00Z"),
            "Thu, 29 Feb 2024 00:00:00 +0000"
        );
        assert_eq!(rfc822("soon"), "soon");
    }

    #[test]
    fn json_ld_cannot_close_its_script() {
        let v = script(&serde_json::json!({ "name": "</script><script>alert(1)" }));
        let s = v.to_string();
        assert!(!s[..s.len() - 9].contains("</script>"), "{s}");
        assert!(s.contains("\\u003c/script\\u003e"));
    }

    #[test]
    fn seo_config_is_checked() {
        let bad = SeoConfig {
            card_accent: Some("orange".into()),
            ..Default::default()
        };
        assert!(bad.validate().is_err());
        let bad = SeoConfig {
            twitter: Some("example".into()),
            ..Default::default()
        };
        assert!(bad.validate().is_err());
    }
}
