//! The archive in the admin (docs: "The admin", "The archive"): archiving
//! and restoring one item ([`act`]; many go through `contrib::bulk`), and
//! the read-only pages of the drafts a legal hold kept ([`kept`],
//! [`kept_one`]). Content roles only: archiving and restoring need the
//! publish right on the item, as taking a page off the site does.

use axum::Form;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::Response;
use engine_auth::web::FormData;
use engine_auth::{Action, Session};
use engine_content::store::{Item, Key, SaveError, shown_version};
use engine_content::types::TypeDef;
use engine_core::flash::Flash;
use engine_core::i18n;
use minijinja::{Value, context};

use crate::content::{edit_url, narrowed_pub, readable_fields, title_of};
use crate::{Admin, Refusal};

fn tr(id: &str) -> String {
    i18n::t(id, &[])
}

/// A refused save without the field it is about: here always the item's
/// state.
pub(crate) fn reasons(e: &engine_content::value::ValidationErrors) -> String {
    let all: Vec<&str> = e.0.iter().map(|(_, m)| m.as_str()).collect();
    all.join("; ")
}

/// The type and the session's rights on item `id`, if it may be seen.
async fn seen(a: &Admin, s: Session, ty: &str, id: i64) -> Result<(Session, TypeDef), Refusal> {
    let Some(t) = a.store().registry().get(ty).cloned() else {
        return Err(Box::new(a.not_found(&s)));
    };
    let s = narrowed_pub(a, s, &t, id).await?;
    Ok((s, t))
}

/// `POST /admin/content/<type>/<id>/archive/`: `_action` = `archive` or
/// `restore`, of the version the page showed.
pub(crate) async fn act(
    State(a): State<Admin>,
    headers: HeaderMap,
    uri: Uri,
    Path((ty, id)): Path<(String, i64)>,
    Form(form): Form<FormData>,
) -> Response {
    let s = match a.require_post(&headers, &uri, &form).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    let (s, t) = match seen(&a, s, &ty, id).await {
        Ok(v) => v,
        Err(r) => return *r,
    };
    if !s.access.can(&t.name, Action::Publish) {
        return a.forbidden(&s, &format!("archive {} items", t.name));
    }
    let restore = match form.get("_action") {
        Some("archive") => Some(false),
        Some("restore") => Some(true),
        _ => None,
    };
    let version = form.get("_version").and_then(|v| v.parse::<i32>().ok());
    let (Some(restore), Some(version)) = (restore, version) else {
        return a.message(
            &s,
            StatusCode::BAD_REQUEST,
            &tr("admin-wf-form-incomplete"),
            &tr("admin-wf-reload-and-retry"),
        );
    };
    let actor = Admin::actor(&s, &headers);
    let done = match restore {
        true => a.store().unarchive(&t.name, id, version, &actor).await,
        false => a.store().archive(&t.name, id, version, &actor).await,
    };
    match done {
        Ok(_) => a.flash_to(
            &edit_url(&ty, id),
            Flash::success(tr(match restore {
                true => "admin-archive-restored",
                false => "admin-archive-done",
            })),
        ),
        Err(SaveError::Conflict { .. }) => a.message(
            &s,
            StatusCode::CONFLICT,
            &tr("admin-staged-conflict"),
            &tr("admin-staged-conflict-text"),
        ),
        Err(SaveError::Invalid(e)) => a.message(
            &s,
            StatusCode::CONFLICT,
            &tr("admin-archive-refused"),
            &reasons(&e),
        ),
        Err(SaveError::NotFound { .. }) => a.not_found(&s),
        Err(e) => a.error(&s, e),
    }
}

/// The item and its kept drafts (or the one of `version`), for somebody
/// who may see the item.
async fn load(
    a: &Admin,
    headers: &HeaderMap,
    uri: &Uri,
    (ty, id): (&str, i64),
    version: Option<i32>,
) -> Result<
    (
        Session,
        TypeDef,
        Item,
        Vec<engine_content::store::HeldDraft>,
    ),
    Refusal,
> {
    let s = a.require(headers, uri).await?;
    let (s, t) = seen(a, s, ty, id).await?;
    let item = match a.store().get(&t.name, &Key::Id(id), None).await {
        Ok(Some(i)) => i,
        Ok(None) => return Err(Box::new(a.not_found(&s))),
        Err(e) => return Err(Box::new(a.error(&s, e))),
    };
    match a.store().held_draft_list(&item, version).await {
        Ok(d) if d.is_empty() && version.is_some() => Err(Box::new(a.not_found(&s))),
        Ok(d) => Ok((s, t, item, d)),
        Err(e) => Err(Box::new(a.error(&s, e))),
    }
}

/// `GET /admin/content/<type>/<id>/kept-drafts/`.
pub(crate) async fn kept(
    State(a): State<Admin>,
    headers: HeaderMap,
    uri: Uri,
    Path((ty, id)): Path<(String, i64)>,
) -> Response {
    let (s, t, item, drafts) = match load(&a, &headers, &uri, (&ty, id), None).await {
        Ok(v) => v,
        Err(r) => return *r,
    };
    let rows: Vec<Value> = drafts
        .iter()
        .map(|d| {
            context! {
                version => shown_version(d.draft.item.version), base => d.draft.base,
                author => d.draft.author, at => d.draft.updated_at, kept_at => d.kept_at,
                href => format!("/admin/content/{ty}/{id}/kept-drafts/{}/", d.draft.item.version),
            }
        })
        .collect();
    a.page(
        StatusCode::OK,
        "admin/kept_drafts.html",
        a.base(&s, &tr("admin-kept-title")),
        context! { back => edit_url(&ty, id), item_title => title_of(&t, &item), rows },
    )
}

/// `GET /admin/content/<type>/<id>/kept-drafts/<version>/`: one of them,
/// with the fields the user's roles show.
pub(crate) async fn kept_one(
    State(a): State<Admin>,
    headers: HeaderMap,
    uri: Uri,
    Path((ty, id, version)): Path<(String, i64, i32)>,
) -> Response {
    let (s, t, _, drafts) = match load(&a, &headers, &uri, (&ty, id), Some(version)).await {
        Ok(v) => v,
        Err(r) => return *r,
    };
    let d = &drafts[0];
    let title = i18n::t(
        "admin-kept-one",
        &[(
            "n",
            engine_core::i18n::fluent::Arg::Num(f64::from(shown_version(version))),
        )],
    );
    a.page(
        StatusCode::OK,
        "admin/kept_drafts.html",
        a.base(&s, &title),
        context! {
            back => format!("/admin/content/{ty}/{id}/kept-drafts/"),
            item_title => title_of(&t, &d.draft.item),
            one => context! {
                author => d.draft.author, at => d.draft.updated_at, kept_at => d.kept_at,
                base => d.draft.base, slug => d.draft.item.slug,
                fields => readable_fields(&t, &s.access, &d.draft.item),
            },
        },
    )
}
