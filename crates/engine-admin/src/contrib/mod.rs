//! The contrib set in the admin (DECISIONS.md, "Contrib set and SEO"):
//! list filters kept in the URL, bulk actions, editing simple fields in
//! the list, CSV export and import of content types and app models, the
//! redirects manager and object-level permissions.
//!
//! Everything here saves through the content store or the model store, so
//! validation, hooks, the audit log and webhooks apply to every item; a
//! bulk action or an import shares one batch id across its items' audit
//! rows and events.

pub(crate) mod bulk;
mod exchange;
#[cfg(feature = "roles")]
mod grants;
mod inline;
mod models;
mod redirects;

use std::collections::{HashMap, HashSet};

use axum::Router;
use axum::routing::{get, post};
use engine_auth::access::ObjectActions;
use engine_auth::{Access, Action, FieldAccess, Session};
use engine_content::scope::covers_working;
use engine_content::store::{Archived, FieldFilter, Granted, Key, ListQuery, Status};
use engine_content::types::{FieldDef, FieldKind, TypeDef};
use minijinja::{Value, context};
use serde_json::Value as Json;

use crate::Admin;

pub(crate) fn routes(r: Router<Admin>) -> Router<Admin> {
    let r = r
        .route("/admin/content/{ty}/bulk/", post(bulk::run))
        .route("/admin/content/{ty}/export.csv", get(exchange::export))
        .route(
            "/admin/content/{ty}/import/",
            get(exchange::import_form).post(exchange::import),
        )
        .route(
            "/admin/content/{ty}/{id}/field/{field}/",
            get(inline::form).post(inline::save),
        )
        .route("/admin/redirects/", get(redirects::list))
        .route(
            "/admin/redirects/new/",
            get(redirects::new_form).post(redirects::create),
        )
        .route("/admin/redirects/export.csv", get(redirects::export))
        .route(
            "/admin/redirects/import/",
            get(redirects::import_form).post(redirects::import),
        )
        .route(
            "/admin/redirects/{id}/",
            get(redirects::edit_form).post(redirects::save),
        )
        .route("/admin/redirects/{id}/delete/", post(redirects::delete))
        .route("/admin/models/", get(models::list))
        .route("/admin/models/{name}/export.csv", get(models::export))
        .route(
            "/admin/models/{name}/import/",
            get(models::import_form).post(models::import),
        );
    #[cfg(feature = "roles")]
    let r = r
        .route(
            "/admin/content/{ty}/{id}/permissions/",
            get(grants::page).post(grants::add),
        )
        .route(
            "/admin/content/{ty}/{id}/permissions/{grant}/delete/",
            post(grants::remove),
        );
    r
}

/// A list's filters, as they are in its URL (`?q=&status=&author=&f.<field>=`
/// `&page=`), so a filtered list can be bookmarked, shared and reloaded.
#[derive(Debug, Clone, Default)]
pub(crate) struct ListFilters {
    pub search: Option<String>,
    pub status: Option<Status>,
    /// `status=archived`: the archive instead of the items outside it.
    pub archived: bool,
    pub author: Option<String>,
    /// `(field, value)` of `f.<field>=<value>`, for fields of the type.
    pub fields: Vec<(String, String)>,
    pub page: i64,
    /// One language's items (a translatable type).
    pub locale: Option<String>,
}

impl ListFilters {
    /// The filters of a list's query string. A field `access` may not see
    /// (on the type) is never a filter: trying values and watching which
    /// rows come back would read it.
    pub fn from_pairs(t: &TypeDef, pairs: &[(String, String)], access: &Access) -> ListFilters {
        let get = |k: &str| {
            pairs
                .iter()
                .rev()
                .find(|(n, _)| n == k)
                .map(|(_, v)| v.trim().to_string())
                .filter(|v| !v.is_empty())
        };
        let mut fields: Vec<(String, String)> = Vec::new();
        for (k, v) in pairs {
            if let Some(name) = k.strip_prefix("f.")
                && filterable(t, name)
                && may_see(t, access, name)
                && !v.trim().is_empty()
            {
                fields.retain(|(n, _)| n != name);
                fields.push((name.to_string(), v.trim().to_string()));
            }
        }
        ListFilters {
            search: get("q"),
            status: get("status").as_deref().and_then(Status::parse),
            archived: get("status").as_deref() == Some("archived"),
            author: get("author"),
            fields,
            page: get("page").and_then(|p| p.parse().ok()).unwrap_or(1),
            locale: get("locale")
                .filter(|_| t.translatable)
                .and_then(|l| engine_core::i18n::normalize_tag(&l)),
        }
    }

    pub fn is_filtered(&self) -> bool {
        self.search.is_some()
            || self.status.is_some()
            || self.archived
            || self.author.is_some()
            || !self.fields.is_empty()
            || self.locale.is_some()
    }

    /// The store query of these filters for `access` (only the items its
    /// object grants open, when its roles do not open the type).
    pub fn query(&self, t: &TypeDef, access: &Access) -> ListQuery {
        ListQuery {
            status: self.status,
            search: self.search.clone().filter(|_| {
                t.title_field
                    .as_deref()
                    .is_none_or(|f| may_see(t, access, f))
            }),
            author: self.author.clone(),
            filters: self
                .fields
                .iter()
                .filter(|(field, _)| may_see(t, access, field))
                .map(|(field, value)| FieldFilter {
                    field: field.clone(),
                    value: value.clone(),
                })
                .collect(),
            granted: granted(t, access, "view"),
            locale: self.locale.clone(),
            archived: match self.archived {
                true => Archived::Only,
                false => Archived::No,
            },
            ..Default::default()
        }
    }

    /// The filters as a query string (with `page` when given).
    pub fn query_string(&self, page: Option<i64>) -> String {
        let mut parts: Vec<String> = Vec::new();
        let enc = engine_auth::web::url_encode;
        if let Some(q) = &self.search {
            parts.push(format!("q={}", enc(q)));
        }
        if let Some(st) = self.status {
            parts.push(format!("status={}", st.as_str()));
        }
        if self.archived {
            parts.push("status=archived".into());
        }
        if let Some(a) = &self.author {
            parts.push(format!("author={}", enc(a)));
        }
        for (k, v) in &self.fields {
            parts.push(format!("f.{k}={}", enc(v)));
        }
        if let Some(l) = &self.locale {
            parts.push(format!("locale={}", enc(l)));
        }
        if let Some(p) = page {
            parts.push(format!("page={p}"));
        }
        parts.join("&")
    }
}

/// The filter of a list, when `access` does not open the whole type: the
/// role's limits and the object grants.
pub(crate) fn granted(t: &TypeDef, access: &Access, action: &'static str) -> Option<Granted> {
    let a = match action {
        "edit" => Action::Edit,
        "publish" => Action::Publish,
        "delete" => Action::Delete,
        _ => Action::View,
    };
    if access.can_all(&t.name, a) {
        return None;
    }
    Some(Granted {
        user_id: access.user_id.unwrap_or(0),
        roles: access.roles.clone(),
        action,
        within: access
            .limit(&t.name)
            .filter(|_| access.role_can(&t.name, a))
            .cloned(),
    })
}

/// The filter for the choices of a relation to `t`: a role limited in that
/// type is only offered items it may see. Other accounts see every choice.
pub(crate) fn limited_to(t: &TypeDef, access: &Access) -> Option<Granted> {
    access.limit(&t.name)?;
    granted(t, access, "view")
}

/// Whether `access` may see field `name` of the type (by its roles; an
/// object grant never opens a field the type's rights hide).
pub(crate) fn may_see(t: &TypeDef, access: &Access, name: &str) -> bool {
    access.field(&t.name, name, Action::View) != FieldAccess::None
}

/// Whether a list can filter by field `name`: a plain value, not blocks
/// or terms (terms have their own pages).
pub(crate) fn filterable(t: &TypeDef, name: &str) -> bool {
    t.field(name)
        .is_some_and(|f| f.kind.has_column() && !matches!(f.kind, FieldKind::Blocks))
}

/// Field kinds edited in place (in the list, and by a bulk "set"): one
/// value in one input.
pub(crate) fn inline_kind(k: FieldKind) -> bool {
    matches!(
        k,
        FieldKind::Text
            | FieldKind::Integer
            | FieldKind::Boolean
            | FieldKind::Select
            | FieldKind::Date
            | FieldKind::Url
    )
}

/// A value as a list cell shows it.
pub(crate) fn cell_text(f: &FieldDef, v: &Json) -> String {
    match (f.kind, v) {
        (FieldKind::Boolean, Json::Bool(true)) => "yes".into(),
        (FieldKind::Boolean, Json::Bool(false)) => "no".into(),
        _ => {
            let t = crate::forms::display(f.kind, v);
            if t.chars().count() > 80 {
                format!("{}…", t.chars().take(80).collect::<String>())
            } else {
                t
            }
        }
    }
}

/// The filter inputs of a list: fields with a short list of choices
/// (select, boolean, relation) and the type's list columns.
pub(crate) async fn filter_fields(
    a: &Admin,
    t: &TypeDef,
    access: &Access,
    f: &ListFilters,
) -> Vec<Value> {
    let mut out = Vec::new();
    for fd in &t.fields {
        let listed = t.admin_list.contains(&fd.name);
        let choice = matches!(
            fd.kind,
            FieldKind::Select | FieldKind::Boolean | FieldKind::Relation
        );
        if !(listed || choice) || !filterable(t, &fd.name) {
            continue;
        }
        if !may_see(t, access, &fd.name) {
            continue;
        }
        let current = f
            .fields
            .iter()
            .find(|(n, _)| n == &fd.name)
            .map(|(_, v)| v.clone())
            .unwrap_or_default();
        let options: Vec<(String, String)> = match fd.kind {
            FieldKind::Select => fd.options.iter().map(|o| (o.clone(), o.clone())).collect(),
            FieldKind::Boolean => {
                vec![("true".into(), "Yes".into()), ("false".into(), "No".into())]
            }
            FieldKind::Relation => {
                let to = fd.to.clone().unwrap_or_default();
                let Some(tt) = a.store().registry().get(&to).cloned() else {
                    continue;
                };
                a.store()
                    .list(
                        &to,
                        &ListQuery {
                            status: None,
                            limit: Some(200),
                            order: "title".into(),
                            granted: limited_to(&tt, access),
                            ..Default::default()
                        },
                    )
                    .await
                    .unwrap_or_default()
                    .iter()
                    .map(|i| (i.id.to_string(), crate::content::title_of(&tt, i)))
                    .collect()
            }
            _ => Vec::new(),
        };
        out.push(context! {
            name => fd.name,
            label => crate::forms::label_of(fd),
            kind => fd.kind.as_str(),
            value => current,
            options => options.into_iter().map(|(v, l)| context! { value => v, label => l }).collect::<Vec<_>>(),
        });
    }
    out
}

/// What the user's object grants give on each of `ids` (one query; empty
/// without `roles` or when its roles open the type).
pub(crate) async fn item_grants(
    a: &Admin,
    access: &Access,
    ty: &str,
    ids: &[i64],
) -> anyhow::Result<HashMap<i64, ObjectActions>> {
    #[cfg(feature = "roles")]
    {
        engine_auth::objects::actions_on(a.store().db(), access, ty, ids).await
    }
    #[cfg(not(feature = "roles"))]
    {
        let _ = (a, access, ty, ids);
        Ok(HashMap::new())
    }
}

/// An account's rights on some items of a type, read together
/// ([`rights_on`]).
pub(crate) struct Rights {
    ty: String,
    base: Access,
    grants: HashMap<i64, ObjectActions>,
    covered: HashSet<i64>,
}

impl Rights {
    /// The rights on item `id`, one of those asked for: its role's, if the
    /// role's limits cover it, and its object grants on it.
    pub(crate) fn on(&self, id: i64) -> Access {
        self.base.for_item(
            &self.ty,
            self.grants.get(&id).copied().unwrap_or_default(),
            |_| self.covered.contains(&id),
        )
    }

    pub(crate) fn can(&self, id: i64, a: Action) -> bool {
        self.on(id).can(&self.ty, a)
    }
}

/// [`narrow`] for many items: what `access` may do on each of `ids`, in a
/// fixed number of queries (none for a role without limits or grants).
pub(crate) async fn rights_on(
    a: &Admin,
    access: &Access,
    ty: &str,
    ids: &[i64],
) -> anyhow::Result<Rights> {
    Ok(Rights {
        ty: ty.to_string(),
        grants: item_grants(a, access, ty, ids).await?,
        covered: match access.limit(ty) {
            // A type the site no longer has covers nothing.
            Some(scope) if a.store().registry().get(ty).is_some() => {
                a.store().covered(ty, scope, ids).await?
            }
            _ => HashSet::new(),
        },
        base: access.clone(),
    })
}

/// [`Rights`] on items of several types ([`rights_by_type`]).
pub(crate) struct TypeRights(HashMap<String, Rights>);

impl TypeRights {
    /// Whether `a` is allowed on item `id` of `ty`, one of those asked for.
    pub(crate) fn can(&self, ty: &str, id: i64, a: Action) -> bool {
        self.0.get(ty).is_some_and(|r| r.can(id, a))
    }

    /// The rights on item `id` of `ty`, one of those asked for.
    #[cfg(feature = "workflow")]
    pub(crate) fn on(&self, ty: &str, id: i64) -> Access {
        self.0.get(ty).map_or_else(Access::default, |r| r.on(id))
    }
}

/// [`rights_on`] for items of several types: a fixed number of queries per
/// type.
pub(crate) async fn rights_by_type(
    a: &Admin,
    access: &Access,
    items: Vec<(&str, i64)>,
) -> anyhow::Result<TypeRights> {
    let mut by: HashMap<&str, Vec<i64>> = HashMap::new();
    for (ty, id) in items {
        by.entry(ty).or_default().push(id);
    }
    let mut out = HashMap::with_capacity(by.len());
    for (ty, ids) in by {
        out.insert(ty.to_string(), rights_on(a, access, ty, &ids).await?);
    }
    Ok(TypeRights(out))
}

/// The session with its rights on one item: its role's, if the role's
/// limits cover the item as it is live and as its staged draft would make
/// it, and its object grants on it. On an error, the session back with it.
pub(crate) async fn narrow(
    a: &Admin,
    mut s: Session,
    ty: &str,
    id: i64,
) -> Result<Session, Box<(Session, anyhow::Error)>> {
    let limited = s.access.limit(ty).is_some();
    if s.access.sees_all_content() || !(limited || s.access.objects.contains_key(ty)) {
        return Ok(s);
    }
    let found = async {
        let g = item_grants(a, &s.access, ty, &[id]).await?;
        // Only a limited role needs the item for this.
        let w = match limited {
            true => a.store().working(ty, &Key::Id(id)).await?,
            false => None,
        };
        anyhow::Ok((g.get(&id).copied().unwrap_or_default(), w))
    }
    .await;
    match found {
        Ok((g, w)) => {
            let t = a.store().registry().get(ty);
            s.access = s.access.for_item(ty, g, |scope| {
                t.zip(w.as_ref())
                    .is_some_and(|(t, w)| covers_working(scope, t, w))
            });
            Ok(s)
        }
        Err(e) => Err(Box::new((s, e))),
    }
}

/// An item was deleted: its object grants go too.
pub(crate) async fn forget_grants(a: &Admin, ty: &str, id: i64) {
    #[cfg(feature = "roles")]
    if let Err(e) = engine_auth::objects::forget_item(a.store().db(), ty, id).await {
        eprintln!("admin: removing the grants of {ty} #{id}: {e:#}");
    }
    #[cfg(not(feature = "roles"))]
    let _ = (a, ty, id);
}

/// A local admin path to go back to (`back`), or `fallback`: never
/// another site, never outside the admin.
pub(crate) fn back_to(back: Option<&str>, fallback: &str) -> String {
    match back {
        Some(b)
            if b.starts_with("/admin/")
                && !b.starts_with("//")
                && !b.contains(['\\', '\r', '\n'])
                && b.len() <= 2000 =>
        {
            b.to_string()
        }
        _ => fallback.to_string(),
    }
}

/// The text of an uploaded or pasted CSV: the `file` part if it has
/// bytes, else the `text` field; and whether it is a dry run.
pub(crate) struct Upload {
    pub text: String,
    pub dry_run: bool,
}

/// Read an import's multipart form (`file`, `text`, `dry_run`, `_csrf`),
/// refusing a file over the machine-sized limit.
pub(crate) async fn read_upload(mp: axum::extract::Multipart) -> (Result<Upload, String>, String) {
    let mut csrf = String::new();
    let r = read_upload_into(mp, &mut csrf).await;
    (r, csrf)
}

async fn read_upload_into(
    mut mp: axum::extract::Multipart,
    csrf_seen: &mut String,
) -> Result<Upload, String> {
    let limit = engine_content::csv::Limits::for_machine().max_bytes;
    let mut text = String::new();
    let mut file = Vec::new();
    let mut dry_run = false;
    loop {
        let field = match mp.next_field().await {
            Ok(Some(f)) => f,
            Ok(None) => break,
            Err(e) => return Err(format!("the upload could not be read: {e}")),
        };
        let name = field.name().unwrap_or("").to_string();
        match name.as_str() {
            "file" => {
                let mut f = field;
                loop {
                    match f.chunk().await {
                        Ok(Some(c)) => {
                            if file.len() + c.len() > limit {
                                return Err(format!(
                                    "the file is over {} KiB, the most this server takes per import",
                                    limit / 1024
                                ));
                            }
                            file.extend_from_slice(&c);
                        }
                        Ok(None) => break,
                        Err(e) => return Err(format!("the upload could not be read: {e}")),
                    }
                }
            }
            "text" | "dry_run" | "_csrf" => {
                let v = field
                    .text()
                    .await
                    .map_err(|e| format!("the form could not be read: {e}"))?;
                match name.as_str() {
                    "text" => text = v,
                    "dry_run" => dry_run = !v.is_empty() && v != "0",
                    _ => *csrf_seen = v,
                }
            }
            _ => {}
        }
    }
    if !file.is_empty() {
        text = String::from_utf8(file)
            .map_err(|_| "the file is not UTF-8 text (save it as CSV UTF-8)".to_string())?;
    }
    if text.len() > limit {
        return Err(format!(
            "the text is over {} KiB, the most this server takes per import",
            limit / 1024
        ));
    }
    if text.trim().is_empty() {
        return Err("choose a CSV file, or paste its text".into());
    }
    Ok(Upload { text, dry_run })
}

/// A CSV file download.
pub(crate) fn csv_response(name: &str, body: String) -> axum::response::Response {
    use axum::http::{HeaderValue, header};
    use axum::response::IntoResponse;
    let mut r = body.into_response();
    let h = r.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/csv; charset=utf-8"),
    );
    if let Ok(v) = HeaderValue::from_str(&format!("attachment; filename=\"{name}.csv\"")) {
        h.insert(header::CONTENT_DISPOSITION, v);
    }
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    r
}

/// A view for the result screens.
pub(crate) fn errors_text(errors: &[(String, String)]) -> String {
    errors
        .iter()
        .map(|(f, m)| {
            if f == "_" {
                m.clone()
            } else {
                format!("{f}: {m}")
            }
        })
        .collect::<Vec<_>>()
        .join("; ")
}
