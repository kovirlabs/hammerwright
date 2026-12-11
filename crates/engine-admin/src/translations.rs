//! Translations in the admin (DECISIONS.md, "Internationalisation"): each
//! translation is its own item, linked to the others by its translation
//! group.
//!
//! * The edit page of a translatable item lists its translations, one per
//!   site language, with their status, whether each is out of date (the
//!   default language's item changed since the translation was last
//!   marked up to date), and a button to make a missing one.
//! * `/admin/content/<type>/<id>/translations/` shows the translations
//!   side by side, field by field.
//! * Making a translation copies the source's values into a draft in the
//!   new language (`Store::create_translation`), which the translator
//!   then edits; saving with "up to date" ticked records the source's
//!   version.
//!
//! Every translation is saved, validated, hooked, audited and sent to
//! webhooks as its own item, and object grants apply to each.

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::Response;
use engine_auth::{Action, FieldAccess, Session};
use engine_content::store::{Item, Key, Status};
use engine_content::types::{FieldKind, TypeDef};
use engine_core::web::FormData;
use minijinja::{Value, context};
use serde_json::Value as Json;

use crate::Admin;
use crate::content::{edit_url, title_of};

/// One language's entry of an item's translations.
struct Entry {
    tag: String,
    name: String,
    id: Option<i64>,
    status: Option<Status>,
    source_version: Option<i32>,
    current: bool,
}

/// The default language's version of the group, if it exists.
fn source_version(item: &Item, default: &str) -> Option<i32> {
    if item.locale.as_deref() == Some(default) {
        return Some(item.version);
    }
    item.translations
        .iter()
        .find(|t| t.locale == default)
        .map(|t| t.version)
}

/// Whether a translation is behind its source: it was last marked up to
/// date with an older version of the default language's item (or never).
fn out_of_date(locale: &str, default: &str, own: Option<i32>, source: Option<i32>) -> bool {
    locale != default && source.is_some_and(|s| own.is_none_or(|o| o < s))
}

fn entries(a: &Admin, item: &Item) -> Vec<Entry> {
    let locales = a.store().registry().locales();
    locales
        .list()
        .iter()
        .map(|l| {
            let tag = l.tag.to_string();
            if item.locale.as_deref() == Some(tag.as_str()) {
                return Entry {
                    tag,
                    name: l.name.clone(),
                    id: Some(item.id),
                    status: Some(item.status),
                    source_version: item.source_version,
                    current: true,
                };
            }
            // A translation read with the item has no `source_version`;
            // the side-by-side page reads each one in full.
            let tr = item.translations.iter().find(|t| t.locale == tag);
            Entry {
                tag,
                name: l.name.clone(),
                id: tr.map(|t| t.id),
                status: tr.map(|t| t.status),
                source_version: None,
                current: false,
            }
        })
        .collect()
}

/// The edit page's translations panel (`None` for a type that is not
/// translatable).
pub(crate) fn panel(a: &Admin, s: &Session, t: &TypeDef, item: &Item) -> Option<Value> {
    if !t.translatable {
        return None;
    }
    let default = t.default_locale.clone();
    let source = source_version(item, &default);
    let langs: Vec<Value> = entries(a, item)
        .into_iter()
        .map(|e| {
            context! {
                tag => e.tag,
                name => e.name,
                id => e.id,
                url => e.id.map(|id| edit_url(&t.name, id)),
                status => e.status.map(|s| s.as_str()),
                current => e.current,
                source => e.tag == default,
                // Only the item open here is read with its own mark.
                out_of_date => e.current && out_of_date(&e.tag, &default, e.source_version, source),
            }
        })
        .collect();
    let this_is_source = item.locale.as_deref() == Some(default.as_str());
    Some(context! {
        list => langs,
        can_create => s.access.can(&t.name, Action::Create),
        create_url => format!("/admin/content/{}/{}/translate/", t.name, item.id),
        compare_url => format!("/admin/content/{}/{}/translations/", t.name, item.id),
        // A translation can be marked up to date with the source's current
        // version.
        up_to_date => (!this_is_source).then_some(source).flatten(),
        is_up_to_date => !out_of_date(
            item.locale.as_deref().unwrap_or(""),
            &default,
            item.source_version,
            source,
        ),
    })
}

/// `POST /admin/content/<type>/<id>/translate/` (`locale`): make the
/// translation and open it.
pub(crate) async fn create(
    State(a): State<Admin>,
    headers: HeaderMap,
    uri: Uri,
    Path((ty, id)): Path<(String, i64)>,
    axum::Form(form): axum::Form<FormData>,
) -> Response {
    let s = match a.require_post(&headers, &uri, &form).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    let Some(t) = a.store().registry().get(&ty).cloned() else {
        return a.not_found(&s);
    };
    if !t.translatable {
        return a.not_found(&s);
    }
    if !s.access.can(&t.name, Action::Create) {
        return a.forbidden(&s, &format!("create {} items", t.name));
    }
    // The source must be one the user may see (its object grants too).
    let s = match crate::content::narrowed_pub(&a, s, &t, id).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    let locale = form.get("locale").unwrap_or("").to_string();
    match a
        .store()
        .create_translation(&t.name, id, &locale, &Admin::actor(&s, &headers))
        .await
    {
        Ok(item) => a.flash_to(
            &edit_url(&t.name, item.id),
            engine_core::flash::Flash::success("admin-translation-created"),
        ),
        Err(engine_content::store::SaveError::Invalid(e)) => a.message(
            &s,
            StatusCode::UNPROCESSABLE_ENTITY,
            "admin-translation-not-created",
            &e.0.iter()
                .map(|(f, m)| format!("{f} {m}"))
                .collect::<Vec<_>>()
                .join("; "),
        ),
        Err(engine_content::store::SaveError::NotFound { .. }) => a.not_found(&s),
        Err(e) => a.error(&s, e),
    }
}

/// A field's value as plain text for the side-by-side page.
fn shown(v: Option<&Json>) -> String {
    let s = match v {
        None | Some(Json::Null) => String::new(),
        Some(Json::String(s)) => s.clone(),
        Some(Json::Array(a)) => a
            .iter()
            .map(|x| match x {
                Json::String(s) => s.clone(),
                o => o
                    .get("name")
                    .and_then(Json::as_str)
                    .map(str::to_string)
                    .unwrap_or_else(|| o.to_string()),
            })
            .collect::<Vec<_>>()
            .join(", "),
        Some(o) => o.to_string(),
    };
    let mut out: String = s.chars().take(600).collect();
    if s.chars().count() > 600 {
        out.push('…');
    }
    out
}

/// `GET /admin/content/<type>/<id>/translations/`: every translation of
/// the item side by side, field by field, with its status and whether it
/// is out of date. Fields the user may not read are left out.
pub(crate) async fn compare(
    State(a): State<Admin>,
    headers: HeaderMap,
    uri: Uri,
    Path((ty, id)): Path<(String, i64)>,
) -> Response {
    let s = match a.require(&headers, &uri).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    let Some(t) = a.store().registry().get(&ty).cloned() else {
        return a.not_found(&s);
    };
    if !t.translatable || !s.access.can(&t.name, Action::View) {
        return a.not_found(&s);
    }
    let s = match crate::content::narrowed_pub(&a, s, &t, id).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    let item = match a.store().get(&t.name, &Key::Id(id), None).await {
        Ok(Some(i)) => i,
        Ok(None) => return a.not_found(&s),
        Err(e) => return a.error(&s, e),
    };
    let default = t.default_locale.clone();
    // Each translation in full (one query each; a handful of languages).
    let mut items: Vec<(String, String, Option<Item>)> = Vec::new();
    for e in entries(&a, &item) {
        let full = match e.id {
            Some(i) if i == item.id => Some(item.clone()),
            Some(i) => match a.store().get(&t.name, &Key::Id(i), None).await {
                Ok(x) => x,
                Err(err) => return a.error(&s, err),
            },
            None => None,
        };
        items.push((e.tag, e.name, full));
    }
    let source = source_version(&item, &default);
    let columns: Vec<Value> = items
        .iter()
        .map(|(tag, name, it)| {
            context! {
                tag, name,
                dir => if engine_core::i18n::data::is_rtl(tag) { "rtl" } else { "ltr" },
                exists => it.is_some(),
                url => it.as_ref().map(|i| edit_url(&t.name, i.id)),
                status => it.as_ref().map(|i| i.status.as_str()),
                version => it.as_ref().map(|i| i.version),
                updated_at => it.as_ref().map(|i| i.updated_at.clone()),
                source => *tag == default,
                out_of_date => it.as_ref().is_some_and(|i| out_of_date(tag, &default, i.source_version, source)),
            }
        })
        .collect();
    let rows: Vec<Value> = t
        .fields
        .iter()
        .filter(|f| f.kind != FieldKind::Blocks)
        .filter(|f| s.access.field(&t.name, &f.name, Action::View) != FieldAccess::None)
        .map(|f| {
            let cells: Vec<Value> = items
                .iter()
                .map(|(tag, _, it)| {
                    context! {
                        tag,
                        dir => if engine_core::i18n::data::is_rtl(tag) { "rtl" } else { "ltr" },
                        text => it.as_ref().map(|i| shown(i.fields.get(&f.name))),
                    }
                })
                .collect();
            context! { label => f.label.clone().unwrap_or_else(|| f.name.clone()), cells }
        })
        .collect();
    let title = title_of(&t, &item);
    a.page(
        StatusCode::OK,
        "admin/translations.html",
        a.base(&s, &title),
        context! {
            ty => context! { name => t.name, label => t.label },
            item => context! { id => item.id, title => title, url => edit_url(&t.name, item.id) },
            columns, rows,
        },
    )
}
