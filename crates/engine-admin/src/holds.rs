//! Legal holds in the admin: `/admin/holds/`, for admins and super-admins
//! only (docs: "Retention and legal holds"). The page names forms,
//! submissions and items by type and number and shows nothing of what is in
//! them: a hold gives an admin no right to read or edit content (D039).
//! Lifting needs a credential check a few minutes old at most, like role
//! changes.
//!
//! Whoever sees a form or an item sees that it is held ([`beside`]); the
//! reason only admins see.

use axum::Form;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::Response;
use engine_auth::Session;
use engine_auth::web::FormData;
use engine_content::lifecycle::holds::{self, Hold, HoldError, Target};
use engine_core::flash::Flash;
use engine_core::i18n;
use minijinja::{Value, context};
use serde::{Deserialize, Serialize};

use crate::Admin;

const HERE: &str = "/admin/holds/";

/// The form that sets a hold, as typed (or filled in by a link from the
/// page of a form or an item).
#[derive(Deserialize, Serialize, Default)]
pub(crate) struct Draft {
    #[serde(default)]
    kind: String,
    #[serde(default, rename = "type")]
    ty: String,
    #[serde(default)]
    id: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    reason: String,
}

/// The holds on a form, submission or item, for its own page.
pub(crate) async fn beside(a: &Admin, s: &Session, target: Target) -> anyhow::Result<Value> {
    let on = holds::on(a.store().db(), &target).await?;
    let admin = s.access.is_admin();
    let (kind, ty, id) = match &target {
        Target::Form(f) => ("form", f, None),
        Target::Submission(f, id) => ("submission", f, Some(id)),
        Target::Item(t, id) => ("item", t, Some(id)),
    };
    let set_url = admin.then(|| match id {
        Some(id) => format!("{HERE}?kind={kind}&type={ty}&id={id}#set"),
        None => format!("{HERE}?kind={kind}&type={ty}#set"),
    });
    let rows: Vec<Value> = on
        .iter()
        .map(|h| {
            context! {
                name => h.name, set_at => h.set_at, set_by => h.set_by, kind => h.kind,
                reason => admin.then_some(h.reason.as_str()),
            }
        })
        .collect();
    Ok(context! { rows, set_url })
}

/// The page of what a hold names, for an admin whose roles open it.
fn link(s: &Session, h: &Hold) -> Option<String> {
    let ty = &h.target_type;
    match (h.kind.as_str(), h.target_id) {
        ("form", _) if s.access.can_manage_forms() => Some(format!("/admin/forms/{ty}/")),
        ("submission", Some(id)) if s.access.can_manage_forms() => {
            Some(format!("/admin/forms/{ty}/submissions/{id}/"))
        }
        ("item", Some(id)) if s.access.can(ty, engine_auth::Action::View) => {
            Some(format!("/admin/content/{ty}/{id}/"))
        }
        _ => None,
    }
}

async fn page(
    a: &Admin,
    s: &Session,
    status: StatusCode,
    draft: Draft,
    error: Option<String>,
) -> Response {
    let db = a.store().db();
    // One after the other: a request takes one connection of its share.
    let standing = match holds::standing(db).await {
        Ok(v) => v,
        Err(e) => return a.error(s, e),
    };
    let lifted = match holds::lifted(db, 50).await {
        Ok(v) => v,
        Err(e) => return a.error(s, e),
    };
    let rows = |v: Vec<Hold>| -> Vec<Value> {
        v.iter()
            .map(|h| context! { hold => h, href => link(s, h) })
            .collect()
    };
    let title = i18n::t("admin-holds-title", &[]);
    a.page(
        status,
        "admin/holds.html",
        a.base(s, &title),
        context! {
            standing => rows(standing), lifted => rows(lifted), draft, error,
            has_forms => cfg!(feature = "forms"),
        },
    )
}

fn only_admins(a: &Admin, s: &Session) -> Result<(), crate::Refusal> {
    // Admin and super-admin (D039): never a developer or an editor.
    if s.access.is_admin() {
        Ok(())
    } else {
        Err(Box::new(a.forbidden(s, "manage legal holds")))
    }
}

pub(crate) async fn list(
    State(a): State<Admin>,
    headers: HeaderMap,
    uri: Uri,
    Query(q): Query<Draft>,
) -> Response {
    let s = match a.require(&headers, &uri).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    if let Err(r) = only_admins(&a, &s) {
        return *r;
    }
    page(&a, &s, StatusCode::OK, q, None).await
}

pub(crate) async fn set(
    State(a): State<Admin>,
    headers: HeaderMap,
    uri: Uri,
    Form(form): Form<FormData>,
) -> Response {
    let s = match a.require_post(&headers, &uri, &form).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    if let Err(r) = only_admins(&a, &s) {
        return *r;
    }
    let g = |k: &str| form.get(k).unwrap_or("").trim().to_string();
    let d = Draft {
        kind: g("kind"),
        ty: g("type"),
        id: g("id"),
        name: g("name"),
        reason: g("reason"),
    };
    let actor = Admin::actor(&s, &headers);
    // A form has no number; the others need one.
    let id = if d.kind == "form" {
        None
    } else {
        d.id.trim_start_matches('#').parse::<i64>().ok()
    };
    let r = match Target::from_parts(&d.kind, &d.ty, id) {
        None => Err(HoldError::NoTarget),
        Some(Target::Item(ty, id)) => a.store().hold(&ty, id, &d.name, &d.reason, &actor).await,
        #[cfg(feature = "forms")]
        Some(Target::Form(_) | Target::Submission(..)) => match a.forms() {
            Some(f) => f.hold(&d.ty, id, &d.name, &d.reason, &actor).await,
            None => Err(HoldError::NoTarget),
        },
        #[cfg(not(feature = "forms"))]
        Some(_) => Err(HoldError::NoTarget),
    };
    let key = match r {
        Ok(_) => {
            return a.flash_to(HERE, Flash::success(i18n::t("admin-holds-set-done", &[])));
        }
        Err(HoldError::Other(e)) => return a.error(&s, e),
        Err(HoldError::Exists) => "admin-holds-exists",
        Err(HoldError::NoTarget) => "admin-holds-no-target",
        Err(HoldError::Invalid(_)) => "admin-holds-invalid",
    };
    let error = Some(i18n::t(key, &[]));
    page(&a, &s, StatusCode::UNPROCESSABLE_ENTITY, d, error).await
}

pub(crate) async fn lift(
    State(a): State<Admin>,
    headers: HeaderMap,
    uri: Uri,
    Path(id): Path<i64>,
    Form(form): Form<FormData>,
) -> Response {
    let s = match a.require_post(&headers, &uri, &form).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    if let Err(r) = only_admins(&a, &s) {
        return *r;
    }
    if let Some(r) = Admin::change_recheck(&s, HERE) {
        return r;
    }
    match holds::lift(a.store().db(), id, &Admin::actor(&s, &headers)).await {
        Ok(Some(_)) => a.flash_to(HERE, Flash::success(i18n::t("admin-holds-lift-done", &[]))),
        Ok(None) => a.not_found(&s),
        Err(e) => a.error(&s, e),
    }
}
