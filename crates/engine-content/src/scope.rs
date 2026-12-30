//! Whether an item is in a section or a [`Scope`]: the one place that
//! reads `path:<prefix>` and `term:<name>`, for workflow definitions and
//! for roles limited to part of a type. [`covers`] decides for an item in
//! hand and [`condition`] for a list, in SQL; they must agree (tested
//! together in `engine-cli`'s `scoped_roles`).

pub use engine_core::scope::{Scope, valid_section};
use serde_json::Value as Json;

use crate::store::{Item, Working};
use crate::types::{FieldKind, TypeDef};
use crate::value::ValidationErrors;

enum Section<'a> {
    /// The start of the slug, without its leading `/`.
    Path(&'a str),
    Term(&'a str),
}

fn parse(section: &str) -> Option<Section<'_>> {
    if let Some(p) = section.strip_prefix("path:") {
        return Some(Section::Path(p.trim().trim_start_matches('/')));
    }
    section
        .strip_prefix("term:")
        .map(|t| Section::Term(t.trim()))
}

/// Whether a section covers `item`: `path:<prefix>`, the start of its
/// slug; `term:<name>`, one of its terms by slug or name. Anything else
/// covers nothing.
pub fn in_section(section: &str, t: &TypeDef, item: &Item) -> bool {
    match parse(section) {
        Some(Section::Path(p)) => item.slug.trim_start_matches('/').starts_with(p),
        Some(Section::Term(term)) => {
            let is = |v: &Json| v.as_str().is_some_and(|s| s.eq_ignore_ascii_case(term));
            t.fields
                .iter()
                .filter(|f| matches!(f.kind, FieldKind::Terms))
                .filter_map(|f| item.fields.get(&f.name).and_then(|v| v.as_array()))
                .flatten()
                .any(|v| is(v) || ["slug", "name"].iter().any(|k| v.get(*k).is_some_and(is)))
        }
        None => false,
    }
}

/// Whether `scope` covers `item`. An item without a language (its type is
/// not translatable) is outside every language limit.
pub fn covers(scope: &Scope, t: &TypeDef, item: &Item) -> bool {
    (scope.sections.is_empty() || scope.sections.iter().any(|s| in_section(s, t, item)))
        && (scope.locales.is_empty()
            || (t.translatable
                && item
                    .locale
                    .as_ref()
                    .is_some_and(|l| scope.locales.contains(l))))
}

/// Whether `scope` covers the item both as it is live and as the draft
/// staged over it would make it (D053).
pub fn covers_working(scope: &Scope, t: &TypeDef, w: &Working) -> bool {
    covers(scope, t, &w.live) && w.staged.as_ref().is_none_or(|s| covers(scope, t, &s.item))
}

/// Whether `scope` could cover some item of `t` that is in `section` (`''`:
/// any item): for warnings only. Two paths are compared; a term says nothing
/// about another term or a path, so those may meet.
pub fn may_meet(scope: &Scope, t: &TypeDef, section: &str) -> bool {
    let meets = |s: &String| match (parse(s), parse(section)) {
        (Some(Section::Path(a)), Some(Section::Path(b))) => a.starts_with(b) || b.starts_with(a),
        (Some(Section::Term(_)), _) => t.fields.iter().any(|f| f.kind == FieldKind::Terms),
        (s, _) => s.is_some(),
    };
    (scope.sections.is_empty() || scope.sections.iter().any(meets))
        && (scope.locales.is_empty() || t.translatable)
}

/// [`covers`] as an SQL condition on the type's table; `param` binds a
/// text and gives its placeholder.
pub(crate) fn condition(
    scope: &Scope,
    t: &TypeDef,
    mut param: impl FnMut(String) -> String,
) -> String {
    let mut all = Vec::new();
    if !scope.sections.is_empty() {
        let mut any = Vec::new();
        for s in &scope.sections {
            match parse(s) {
                Some(Section::Path(p)) => {
                    let p = param(p.to_string());
                    any.push(format!("starts_with(ltrim(slug, '/'), {p})"));
                }
                Some(Section::Term(term)) => {
                    // `COLLATE "C"`: only ASCII letters change case, as in
                    // `eq_ignore_ascii_case`.
                    let term = param(term.to_ascii_lowercase());
                    for v in t
                        .fields
                        .iter()
                        .filter(|f| matches!(f.kind, FieldKind::Terms))
                        .filter_map(|f| f.vocabulary.clone())
                    {
                        let (ty, v) = (param(t.name.clone()), param(v));
                        any.push(format!(
                            "id IN (SELECT it.item_id FROM engine_item_terms it \
                             JOIN engine_terms tt ON tt.id = it.term_id \
                             WHERE it.content_type = {ty} AND tt.vocabulary = {v} \
                             AND {term}::text IN (lower(tt.slug COLLATE \"C\"), \
                             lower(tt.name COLLATE \"C\")))"
                        ));
                    }
                }
                None => {}
            }
        }
        all.push(match any.is_empty() {
            true => "FALSE".to_string(),
            false => format!("({})", any.join(" OR ")),
        });
    }
    if !scope.locales.is_empty() {
        all.push(match t.translatable {
            true => {
                let l: Vec<String> = scope.locales.iter().map(|l| param(l.clone())).collect();
                format!("locale IN ({})", l.join(", "))
            }
            false => "FALSE".to_string(),
        });
    }
    match all.is_empty() {
        true => "TRUE".to_string(),
        false => all.join(" AND "),
    }
}

/// Refuse a save that would take an item across the edge of the writer's
/// `scope`: `before` and `after` say whether it was, and would be, covered
/// (a new item counts as covered before). The error names the field that
/// decides.
pub(crate) fn hold(
    scope: &Scope,
    t: &TypeDef,
    before: bool,
    after: bool,
    item: &Item,
) -> Result<(), ValidationErrors> {
    if before == after {
        return Ok(());
    }
    let out = |locales: bool| {
        let part = match locales {
            true => Scope {
                locales: scope.locales.clone(),
                ..Default::default()
            },
            false => Scope {
                sections: scope.sections.clone(),
                ..Default::default()
            },
        };
        !covers(&part, t, item)
    };
    let mut e = ValidationErrors::default();
    if before && out(true) {
        e.push("locale", "is a language outside your role's");
    }
    if (before && out(false)) || !before {
        let by_path = scope.sections.iter().any(|s| s.starts_with("path:"));
        let field = t
            .fields
            .iter()
            .find(|f| matches!(f.kind, FieldKind::Terms))
            .filter(|_| !by_path)
            .map_or("slug", |f| f.name.as_str());
        e.push(
            field,
            match before {
                true => "puts the item outside your role's sections",
                false => "would move the item into your role's sections",
            },
        );
    }
    Err(e)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scopes_that_can_meet_a_section() {
        let t: TypeDef = {
            let dir = tempfile::tempdir().unwrap();
            std::fs::create_dir(dir.path().join("types")).unwrap();
            std::fs::write(
                dir.path().join("types/post.toml"),
                "label = \"Post\"\n[[fields]]\nname = \"title\"\ntype = \"text\"\n",
            )
            .unwrap();
            let reg = crate::Registry::load(dir.path()).unwrap();
            reg.get("post").unwrap().clone()
        };
        let of = |s: &str| Scope {
            sections: vec![s.into()],
            ..Default::default()
        };
        assert!(may_meet(&of("path:news-"), &t, ""));
        assert!(may_meet(&of("path:news-"), &t, "path:news-uk-"));
        assert!(may_meet(&of("path:news-uk-"), &t, "path:news-"));
        assert!(!may_meet(&of("path:news-"), &t, "path:blog-"));
        // The type has no terms, and no languages.
        assert!(!may_meet(&of("term:News"), &t, ""));
        let pl = Scope {
            locales: vec!["pl".into()],
            ..Default::default()
        };
        assert!(!may_meet(&pl, &t, ""));
    }
}
