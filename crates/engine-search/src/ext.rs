//! `search()` and the search components.

use std::collections::BTreeMap;
use std::sync::Arc;

use engine_core::builder::SiteExtension;
use include_dir::{Dir, include_dir};
use minijinja::value::{Kwargs, Value};
use minijinja::{Error, context};

use crate::{Request, Results, SearchIndex};

/// `search_box` and `search_results`.
pub static COMPONENTS: Dir<'static> = include_dir!("$CARGO_MANIFEST_DIR/site-templates");

/// Adds `search(q, type=none, limit=10, page=1, filters=none, exact=none)` (results
/// with escaped, highlighted snippets, and facets) and `search_path()` (where the search page is).
#[derive(Clone)]
pub struct SearchExtension {
    index: SearchIndex,
    rt: tokio::runtime::Handle,
}

impl SearchExtension {
    pub fn new(index: SearchIndex, rt: tokio::runtime::Handle) -> Self {
        SearchExtension { index, rt }
    }

    fn search(&self, state: &minijinja::State, q: Value, kwargs: Kwargs) -> Result<Value, Error> {
        // The page's language (a multilingual site's pages name one; a
        // site in one language has none to look for).
        let locale = self
            .index
            .locales()
            .and_then(|_| state.lookup("locale"))
            .and_then(|v| v.as_str().map(str::to_string));
        let ty: Option<String> = kwargs.get("type")?;
        let limit: Option<i64> = kwargs.get("limit")?;
        let page: Option<Value> = kwargs.get("page")?;
        let filters: Option<Value> = kwargs.get("filters")?;
        // From the address, as text: anything there means yes.
        let exact = kwargs
            .get::<Option<Value>>("exact")?
            .is_some_and(|v| v.is_true());
        kwargs.assert_all_used()?;
        let filters = self.filters(filters.as_ref());
        let q = q.as_str().map(str::to_string).unwrap_or_default();
        // `page` usually comes from the query string, as text.
        let page = page
            .and_then(|p| {
                i64::try_from(p.clone())
                    .ok()
                    .or_else(|| p.as_str()?.parse().ok())
            })
            .unwrap_or(1);
        // Its own compartment inside the page: a broken index makes the
        // search page "temporarily unavailable", not every page.
        let r: Results = engine_core::compartments::nested(
            engine_core::compartments::Compartment::Search,
            || {
                self.rt.block_on(self.index.find(&Request {
                    q: &q,
                    type_name: ty.as_deref(),
                    limit: limit.unwrap_or(10),
                    page,
                    locale: locale.as_deref(),
                    filters: &filters,
                    exact,
                }))
            },
        )
        .map_err(|e| engine_core::templates::fn_error_in("search()", e))?;
        let hits: Vec<Value> = r
            .hits
            .iter()
            .map(|h| {
                let mut m = BTreeMap::new();
                m.insert("type", Value::from(h.content_type.clone()));
                m.insert("id", Value::from(h.id));
                m.insert("title", Value::from(h.title.clone()));
                m.insert("url", Value::from(h.url.clone()));
                m.insert("published_at", Value::from(h.published_at.clone()));
                // Escaped by `highlight`, with <mark> around the matches.
                m.insert("snippet", Value::from_safe_string(h.snippet.clone()));
                m.insert("rank", Value::from(h.rank));
                Value::from(m)
            })
            .collect();
        // The links keep the query and the other facets' choices; they are
        // relative to the page, so its language stays too.
        let facets: Vec<Value> = r
            .facets
            .iter()
            .map(|f| {
                let values: Vec<Value> = f
                    .values
                    .iter()
                    .map(|v| {
                        context! {
                            value => v.value, label => Value::from_safe_string(breakable(&v.label)), count => v.count,
                            selected => v.selected,
                            href => address(&r, exact, Some((&f.name, Some(&v.value)))),
                        }
                    })
                    .collect();
                context! {
                    name => f.name, label => f.label, selected => f.selected, values => values,
                    clear_href => address(&r, exact, Some((&f.name, None))),
                }
            })
            .collect();
        let mut out = BTreeMap::new();
        out.insert("facets", Value::from(facets));
        out.insert("href", Value::from(address(&r, exact, None)));
        // For showing: escaped, and a long word can break on a phone.
        let shown = |s: &str| Value::from_safe_string(breakable(s));
        out.insert("query_label", shown(&r.query));
        if let Some(typed) = &r.typed {
            out.insert("typed_label", shown(typed));
            // Only the query changes: the filters chosen stay.
            let typed = Results {
                query: typed.clone(),
                ..r.clone()
            };
            out.insert("exact_href", Value::from(address(&typed, true, None)));
        }
        out.insert("typed", Value::from(r.typed));
        out.insert("query", Value::from(r.query));
        out.insert("hits", Value::from(hits));
        out.insert("total", Value::from(r.total));
        out.insert("page", Value::from(r.page));
        out.insert("pages", Value::from(r.pages));
        Ok(Value::from(out))
    }
}

impl SearchExtension {
    /// The arguments that name a facet (`filters=request.args`).
    fn filters(&self, args: Option<&Value>) -> Vec<(String, String)> {
        let Some(args) = args else {
            return Vec::new();
        };
        self.index
            .config()
            .facets
            .iter()
            .filter_map(|name| {
                let v = args.get_attr(name).ok()?;
                Some((name.clone(), v.as_str()?.to_string()))
            })
            .collect()
    }
}

fn encoded(s: &str) -> String {
    percent_encoding::utf8_percent_encode(s, percent_encoding::NON_ALPHANUMERIC).to_string()
}

/// Text, escaped, with places to break words too long for a phone's
/// width (a component carries no styles of its own).
fn breakable(s: &str) -> String {
    const RUN: usize = 20;
    let mut out = String::with_capacity(s.len());
    let mut run = 0;
    for c in s.chars() {
        if c.is_whitespace() {
            run = 0;
        } else if run == RUN {
            out.push_str("<wbr>");
            run = 1;
        } else {
            run += 1;
        }
        // Only escapes: the label has no highlight marks.
        out.push_str(&crate::highlight(c.encode_utf8(&mut [0; 4])));
    }
    out
}

/// `?q=...` with the chosen facet values, one of them changed or dropped.
fn address(r: &Results, exact: bool, change: Option<(&str, Option<&str>)>) -> String {
    let mut out = format!("?q={}", encoded(&r.query));
    if exact {
        out.push_str("&exact=1");
    }
    for f in &r.facets {
        let v = match change {
            Some((name, v)) if name == f.name => v,
            _ => f.selected.as_deref(),
        };
        if let Some(v) = v {
            out.push_str(&format!("&{}={}", f.name, encoded(v)));
        }
    }
    out
}

impl SiteExtension for SearchExtension {
    fn extend_env(&self, env: &mut minijinja::Environment<'static>) {
        let me = Arc::new(self.clone());
        env.add_function(
            "search",
            move |state: &minijinja::State, q: Value, kwargs: Kwargs| me.search(state, q, kwargs),
        );
        // The search page in the page's language (its prefix).
        let path = self.index.config().path.clone();
        let locales = self.index.locales();
        env.add_function("search_path", move |state: &minijinja::State| -> String {
            let Some(ls) = &locales else {
                return path.clone();
            };
            let l = state
                .lookup("locale")
                .and_then(|v| v.as_str().map(str::to_string))
                .and_then(|t| ls.get(&t).cloned());
            match l {
                Some(l) => ls.path(&l, &path),
                None => path.clone(),
            }
        });
    }

    fn template_dirs(&self) -> Vec<&'static Dir<'static>> {
        vec![&COMPONENTS]
    }
}

#[cfg(test)]
mod tests {
    use super::breakable;

    #[test]
    fn long_words_can_break_and_labels_are_escaped() {
        assert_eq!(breakable("Gates & <b>"), "Gates &amp; &lt;b&gt;");
        let long = "x".repeat(41);
        let x = "x".repeat(20);
        assert_eq!(breakable(&long), format!("{x}<wbr>{x}<wbr>x"));
        assert_eq!(breakable(&format!("{x} {x}")), format!("{x} {x}"));
    }
}
