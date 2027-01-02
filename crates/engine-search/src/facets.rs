//! Facets (`[search] facets`): the vocabularies and choice fields visitors
//! can filter the results by. The index keeps each document's values as
//! `name:value`; a filter from the address counts only when its name is a
//! configured facet, and its value travels as a bound parameter.

use anyhow::{Result, bail};
use engine_content::Registry;
use engine_content::store::Item;
use engine_content::types::{FieldKind, TypeDef};
use serde::Serialize;

/// Facets of one site.
pub const MAX_FACETS: usize = 8;
/// Values listed per facet, those with the most results first (a chosen
/// one is always listed).
pub const MAX_VALUES: i64 = 30;
/// Characters of a filter's value; a longer one is no value of any facet.
pub const MAX_VALUE_CHARS: usize = 200;
/// The search page's own arguments.
const RESERVED: &[&str] = &["q", "page", "exact"];
/// Between a document's values on their way to PostgreSQL.
const SEP: char = '\u{1f}';

/// One configured facet.
#[derive(Debug, Clone)]
pub struct FacetDef {
    pub name: String,
    pub label: String,
    /// A choice field's options; `None`: a vocabulary's terms.
    pub options: Option<Vec<String>>,
}

/// A facet of a page of results.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Facet {
    pub name: String,
    pub label: String,
    /// The value the results are filtered by.
    pub selected: Option<String>,
    pub values: Vec<FacetValue>,
}

/// A value and the results it has for the query with the other facets'
/// filters: what choosing it shows.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct FacetValue {
    pub value: String,
    pub label: String,
    pub count: i64,
    pub selected: bool,
}

/// Find the configured facets in the site's types.
pub fn resolve(names: &[String], reg: &Registry, exclude: &[String]) -> Result<Vec<FacetDef>> {
    if names.len() > MAX_FACETS {
        bail!(
            "[search] facets: {} named, at most {MAX_FACETS}",
            names.len()
        );
    }
    let mut out: Vec<FacetDef> = Vec::new();
    for name in names {
        if RESERVED.contains(&name.as_str()) {
            bail!("[search] facets: `{name}` is an argument of the search page itself");
        }
        if out.iter().any(|f| f.name == *name) {
            bail!("[search] facets: `{name}` is named twice");
        }
        let fields = || {
            reg.types()
                .filter(|t| !t.singleton && !exclude.contains(&t.name))
                .flat_map(|t| &t.fields)
        };
        let terms =
            fields().find(|f| f.kind == FieldKind::Terms && f.vocabulary.as_deref() == Some(name));
        let choices: Vec<_> = fields()
            .filter(|f| f.kind == FieldKind::Select && f.name == *name)
            .collect();
        let (field, options) = match (terms, choices.first()) {
            (Some(_), Some(_)) => bail!(
                "[search] facets: `{name}` is both a vocabulary and a choice field; rename one"
            ),
            (Some(f), None) => {
                if f.sensitive {
                    bail!("[search] facets: `{name}` is a sensitive field");
                }
                (f, None)
            }
            (None, Some(f)) => {
                if choices.iter().any(|f| f.sensitive) {
                    bail!("[search] facets: `{name}` is a sensitive field");
                }
                let mut options: Vec<String> = Vec::new();
                for o in choices.iter().flat_map(|f| &f.options) {
                    if !options.contains(o) {
                        options.push(o.clone());
                    }
                }
                (*f, Some(options))
            }
            (None, None) => bail!(
                "[search] facets: `{name}` is neither a vocabulary nor a choice (select) field \
                 of a type in the index"
            ),
        };
        out.push(FacetDef {
            name: name.clone(),
            label: field.label.clone().unwrap_or_else(|| {
                let words = name.replace('_', " ");
                let mut c = words.chars();
                c.next()
                    .map(|f| f.to_uppercase().chain(c).collect())
                    .unwrap_or_default()
            }),
            options,
        });
    }
    Ok(out)
}

/// An item's values, as the index statements take them: `name:value`
/// joined by [`SEP`], empty for none.
pub fn of_item(defs: &[FacetDef], t: &TypeDef, item: &Item) -> String {
    let mut out: Vec<String> = Vec::new();
    for d in defs {
        for f in &t.fields {
            let v = item.fields.get(&f.name);
            match (&d.options, f.kind) {
                (None, FieldKind::Terms) if f.vocabulary.as_deref() == Some(&*d.name) => {
                    for term in v.and_then(|v| v.as_array()).into_iter().flatten() {
                        if let Some(s) = term.get("slug").and_then(|s| s.as_str()) {
                            out.push(format!("{}:{s}", d.name));
                        }
                    }
                }
                (Some(_), FieldKind::Select) if f.name == d.name => {
                    if let Some(s) = v.and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
                        out.push(format!("{}:{}", d.name, s.replace(SEP, " ")));
                    }
                }
                _ => {}
            }
        }
    }
    out.sort();
    out.dedup();
    out.join(&SEP.to_string())
}

/// The filters of an address that are the site's: `name:value` of choice
/// fields (the value is one of the options) and of vocabularies (whether
/// any published document has the term is for the statement to see). One
/// value per facet, the first; everything else is ignored.
pub fn filters(defs: &[FacetDef], asked: &[(String, String)]) -> (Vec<String>, Vec<String>) {
    let (mut choices, mut terms) = (Vec::new(), Vec::new());
    for d in defs {
        let Some((_, v)) = asked.iter().find(|(n, _)| *n == d.name) else {
            continue;
        };
        if v.is_empty() || v.chars().count() > MAX_VALUE_CHARS || v.chars().any(char::is_control) {
            continue;
        }
        let token = format!("{}:{v}", d.name);
        match &d.options {
            Some(o) if o.contains(v) => choices.push(token),
            Some(_) => {}
            None => terms.push(token),
        }
    }
    (choices, terms)
}

/// The facets of a page of results, from the statement's
/// `[name, value, label, count, chosen]` rows. A facet without values has
/// nothing to choose and is left out.
pub fn of_results(defs: &[FacetDef], rows: Vec<(String, String, String, i64, bool)>) -> Vec<Facet> {
    let mut out: Vec<Facet> = defs
        .iter()
        .map(|d| Facet {
            name: d.name.clone(),
            label: d.label.clone(),
            selected: None,
            values: Vec::new(),
        })
        .collect();
    for (name, value, label, count, selected) in rows {
        let Some(f) = out.iter_mut().find(|f| f.name == name) else {
            continue;
        };
        if selected {
            f.selected = Some(value.clone());
        }
        f.values.push(FacetValue {
            value,
            label,
            count,
            selected,
        });
    }
    // Choices in the order of the field's options, as in its menu.
    for (f, d) in out.iter_mut().zip(defs) {
        if let Some(o) = &d.options {
            f.values
                .sort_by_key(|v| o.iter().position(|x| *x == v.value));
        }
    }
    out.retain(|f| !f.values.is_empty());
    out
}
