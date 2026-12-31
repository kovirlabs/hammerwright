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
//! * `/admin/translations/` (the translation workflow, spec v1.2): per
//!   site language, how many of the default language's items of each
//!   translatable type are missing, drafts, out of date or up to date, and
//!   a list filtered by language, type and state linking to each item's
//!   translations. Two statements per type, whatever the number of items.
//!   Content roles only (D039): a type is listed to those who view it,
//!   and a role limited to part of it sees that part.
//!
//! Every translation is saved, validated, hooked, audited and sent to
//! webhooks as its own item, and object grants apply to each.

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::Response;
use engine_auth::{Access, Action, FieldAccess, Session};
use engine_content::store::{Changes, Item, Key, ListQuery, Status, TranslationState, out_of_date};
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
pub(crate) async fn panel(
    a: &Admin,
    s: &Session,
    t: &TypeDef,
    item: &Item,
) -> anyhow::Result<Option<Value>> {
    if !t.translatable {
        return Ok(None);
    }
    let default = t.default_locale.clone();
    let source = source_version(item, &default);
    let entries = entries(a, item);
    let ids: Vec<i64> = entries.iter().filter_map(|e| e.id).collect();
    let rights = crate::contrib::rights_on(a, &s.access, &t.name, &ids).await?;
    let langs: Vec<Value> = entries
        .into_iter()
        // A translation the account may not see is not named at all.
        .filter(|e| e.current || e.id.is_none_or(|id| rights.can(id, Action::View)))
        .map(|e| {
            context! {
                tag => e.tag,
                name => e.name,
                id => e.id,
                url => e.id.map(|id| edit_url(&t.name, id)),
                status => e.status.map(|s| s.as_str()),
                current => e.current,
                can_create => makes(&s.access, &t.name, &e.tag),
                source => e.tag == default,
                // Only the item open here is read with its own mark.
                out_of_date => e.current && out_of_date(&e.tag, &default, e.source_version, source),
            }
        })
        .collect();
    let this_is_source = item.locale.as_deref() == Some(default.as_str());
    Ok(Some(context! {
        list => langs,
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
    }))
}

/// Whether to offer making a translation into `locale`: a limited role's
/// languages must have it. The save checks the item itself.
fn makes(access: &Access, ty: &str, locale: &str) -> bool {
    access.role_can(ty, Action::Create)
        && access
            .limit(ty)
            .is_none_or(|l| l.locales.is_empty() || l.locales.iter().any(|x| x == locale))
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
    let locale = form.get("locale").unwrap_or("").to_string();
    if !s.access.role_can(&t.name, Action::Create) {
        return a.forbidden(&s, &format!("create {} items", t.name));
    }
    // The source must be one the user may see (its object grants too).
    let s = match crate::content::narrowed_pub(&a, s, &t, id).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    let over = Changes {
        within: s.access.limit(&t.name).cloned(),
        ..Default::default()
    };
    let actor = Admin::actor(&s, &headers);
    let made = async {
        let mut b = a.store().batch().await?;
        let item = b
            .create_translation(&t.name, id, &locale, over, true, &actor)
            .await?;
        b.commit().await?;
        Ok(item)
    };
    match made.await {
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
    if !t.translatable {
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
    // Each translation in full, those the account may see.
    let entries = entries(&a, &item);
    let ids: Vec<i64> = entries.iter().filter_map(|e| e.id).collect();
    let q = ListQuery {
        status: None,
        ids: Some(ids.clone()),
        archived: engine_content::store::Archived::Any,
        ..Default::default()
    };
    let (rights, mut full) = match tokio::try_join!(
        crate::contrib::rights_on(&a, &s.access, &t.name, &ids),
        a.store().list(&t.name, &q)
    ) {
        Ok(x) => x,
        Err(e) => return a.error(&s, e),
    };
    let items: Vec<(String, String, Option<Item>)> = entries
        .into_iter()
        .filter(|e| e.current || e.id.is_none_or(|i| rights.can(i, Action::View)))
        .map(|e| {
            let at = full.iter().position(|i| Some(i.id) == e.id);
            (e.tag, e.name, at.map(|at| full.swap_remove(at)))
        })
        .collect();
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

/// One type's counts: (language, state, items).
type Counts = Vec<(String, TranslationState, i64)>;

/// Rows of the list per page.
const PER_PAGE: i64 = 50;

fn state_label(st: TranslationState) -> &'static str {
    match st {
        TranslationState::Missing => "admin-tr-state-missing",
        TranslationState::Draft => "admin-tr-state-draft",
        TranslationState::OutOfDate => "admin-tr-state-out-of-date",
        TranslationState::UpToDate => "admin-tr-state-up-to-date",
    }
}

/// `GET /admin/translations/?lang=&type=&state=&page=`: the translation
/// status of the site (see the module).
pub(crate) async fn status(
    State(a): State<Admin>,
    headers: HeaderMap,
    uri: Uri,
    Query(q): Query<Vec<(String, String)>>,
) -> Response {
    let s = match a.require(&headers, &uri).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    let arg = |k: &str| {
        q.iter()
            .find(|(n, v)| n == k && !v.is_empty())
            .map(|(_, v)| v.as_str())
    };
    let reg = a.store().registry();
    let locales = reg.locales();
    let types: Vec<TypeDef> = reg
        .types()
        .filter(|t| t.translatable && s.access.role_can(&t.name, Action::View))
        .cloned()
        .collect();
    if !locales.is_multilingual() || types.is_empty() {
        return a.forbidden(&s, &engine_core::i18n::t("admin-tr-forbidden", &[]));
    }
    let default = locales.default().tag.to_string();
    let langs: Vec<(String, String)> = locales
        .list()
        .iter()
        .filter(|l| *l.tag != *default)
        .map(|l| (l.tag.to_string(), l.name.clone()))
        .collect();
    let tags: Vec<String> = langs.iter().map(|(t, _)| t.clone()).collect();

    // The counts: one statement per type, every language at once.
    let mut counts: Vec<(String, Counts)> = Vec::new();
    for t in &types {
        match a
            .store()
            .translation_counts(&t.name, &tags, s.access.limit(&t.name))
            .await
        {
            Ok(c) => counts.push((t.name.clone(), c)),
            Err(e) => return a.error(&s, e),
        }
    }
    let filter_url = |lang: &str, ty: &str, st: Option<TranslationState>| {
        let mut u = format!("/admin/translations/?lang={lang}&type={ty}");
        if let Some(st) = st {
            u.push_str("&state=");
            u.push_str(st.as_str());
        }
        u.push_str("#tr-list");
        u
    };
    let cards: Vec<Value> = langs
        .iter()
        .map(|(tag, name)| {
            let rows: Vec<Value> = types
                .iter()
                .zip(&counts)
                .map(|(t, (_, c))| {
                    let states: Vec<Value> = TranslationState::ALL
                        .iter()
                        .map(|st| {
                            let n: i64 = c
                                .iter()
                                .filter(|(l, x, _)| l == tag && x == st)
                                .map(|(_, _, n)| n)
                                .sum();
                            context! {
                                state => st.as_str(),
                                label => state_label(*st),
                                n,
                                url => filter_url(tag, &t.name, Some(*st)),
                            }
                        })
                        .collect();
                    context! { name => t.name, label => t.label, states }
                })
                .collect();
            context! {
                tag, name,
                dir => if engine_core::i18n::data::is_rtl(tag) { "rtl" } else { "ltr" },
                types => rows,
            }
        })
        .collect();

    // The list: one type, one language or all, one state or all.
    let ty = arg("type")
        .and_then(|n| types.iter().find(|t| t.name == n))
        .unwrap_or(&types[0]);
    let lang = arg("lang").filter(|l| tags.iter().any(|t| t == l));
    let state = arg("state").and_then(TranslationState::parse);
    let page: i64 = arg("page")
        .and_then(|p| p.parse().ok())
        .filter(|p| (1..=10_000).contains(p))
        .unwrap_or(1);
    let wanted: Vec<String> = match lang {
        Some(l) => vec![l.to_string()],
        None => tags.clone(),
    };
    let mut rows = match a
        .store()
        .translation_rows(
            &ty.name,
            &wanted,
            state,
            s.access.limit(&ty.name),
            PER_PAGE + 1,
            (page - 1) * PER_PAGE,
        )
        .await
    {
        Ok(r) => r,
        Err(e) => return a.error(&s, e),
    };
    let more = rows.len() as i64 > PER_PAGE;
    rows.truncate(PER_PAGE as usize);
    let name_of = |tag: &str| {
        langs
            .iter()
            .find(|(t, _)| t == tag)
            .map_or_else(|| tag.to_string(), |(_, n)| n.clone())
    };
    let ids: Vec<i64> = rows.iter().filter_map(|r| r.translation).collect();
    let staged = match a.store().staged_versions(&ty.name, &ids).await {
        Ok(x) => x,
        Err(e) => return a.error(&s, e),
    };
    let list: Vec<Value> = rows
        .iter()
        .map(|r| {
            context! {
                // The state is the live version's; this, what waits over it.
                staged => r.state != TranslationState::Draft
                    && r.translation.is_some_and(|id| staged.contains_key(&id)),
                title => r.title.clone().filter(|x| !x.trim().is_empty()).unwrap_or_else(|| r.slug.clone()),
                lang => r.locale,
                lang_name => name_of(&r.locale),
                state => r.state.as_str(),
                state_label => state_label(r.state),
                url => format!("/admin/content/{}/{}/translations/", ty.name, r.id),
                edit_url => r.translation.map(|id| edit_url(&ty.name, id)),
            }
        })
        .collect();
    let page_url = |n: i64| {
        let mut u = format!("/admin/translations/?type={}", ty.name);
        if let Some(l) = lang {
            u.push_str(&format!("&lang={l}"));
        }
        if let Some(st) = state {
            u.push_str(&format!("&state={}", st.as_str()));
        }
        u.push_str(&format!("&page={n}#tr-list"));
        u
    };
    let releases = crate::translation_files::releases(&a).await;
    let can_import = crate::translation_files::may_import(&a, &s);
    a.page(
        StatusCode::OK,
        "admin/translation_status.html",
        a.base(&s, &engine_core::i18n::t("admin-translations", &[])),
        context! {
            default_name => locales.default().name.clone(),
            cards,
            filter => context! {
                lang => lang,
                ty => ty.name,
                state => state.map(|x| x.as_str()),
                langs => langs.iter().map(|(t, n)| context! { tag => t, name => n }).collect::<Vec<_>>(),
                types => types.iter().map(|t| context! { name => t.name, label => t.label }).collect::<Vec<_>>(),
                states => TranslationState::ALL.iter().map(|x| context! { state => x.as_str(), label => state_label(*x) }).collect::<Vec<_>>(),
            },
            list,
            page,
            releases,
            can_import,
            prev_url => (page > 1).then(|| page_url(page - 1)),
            next_url => more.then(|| page_url(page + 1)),
        },
    )
}
