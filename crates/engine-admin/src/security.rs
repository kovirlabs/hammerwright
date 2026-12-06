//! `/admin/security/`: the site's sign-in policy (administrators only).
//! Passwords are off by default; turning them on shows the disclosure,
//! which the administrator must acknowledge, and is written to the audit
//! log (see `engine_auth::policy`).

use std::collections::BTreeMap;

use axum::extract::{Form, Query, State};
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::Response;
use engine_auth::Session;
use engine_auth::web::FormData;
use minijinja::context;
use serde::Deserialize;

use crate::Admin;
use engine_auth::web::see_other;

#[derive(Deserialize)]
pub(crate) struct NoticeQ {
    notice: Option<String>,
}

/// The "super-admin" of the owner's policy: administrator rights until
/// the role set has its own.
fn allowed(a: &Admin, s: &Session) -> Result<(), Box<Response>> {
    if s.access.is_super_admin() {
        Ok(())
    } else {
        Err(Box::new(a.forbidden(s, "change the sign-in policy")))
    }
}

async fn view(
    a: &Admin,
    s: &Session,
    status: StatusCode,
    notice: Option<String>,
    errors: BTreeMap<String, String>,
) -> Response {
    let policy = match a.auth().password_policy().await {
        Ok(p) => p,
        Err(e) => return a.error(s, e),
    };
    let recheck_minutes = match a.auth().publish_recheck_minutes().await {
        Ok(m) => m,
        Err(e) => return a.error(s, e),
    };
    a.page(
        status,
        "admin/security.html",
        a.base(s, "Sign-in security"),
        context! {
            passwords => policy.on,
            changed_by => policy.changed_by,
            changed_at => policy.changed_at.map(|t| t.to_string()),
            breached => a.auth().config().breached.as_ref().map(|l| l.entries()),
            recheck_minutes, notice, errors,
        },
    )
}

pub(crate) async fn page(
    State(a): State<Admin>,
    headers: HeaderMap,
    uri: Uri,
    Query(q): Query<NoticeQ>,
) -> Response {
    let s = match a.require(&headers, &uri).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    if let Err(r) = allowed(&a, &s) {
        return *r;
    }
    view(&a, &s, StatusCode::OK, q.notice, BTreeMap::new()).await
}

/// `POST /admin/security/`: `passwords` = `on` (with `acknowledge`) or
/// `off`.
pub(crate) async fn save(
    State(a): State<Admin>,
    headers: HeaderMap,
    uri: Uri,
    Form(form): Form<FormData>,
) -> Response {
    let s = match a.require_post(&headers, &uri, &form).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    if let Err(r) = allowed(&a, &s) {
        return *r;
    }
    // A security change: always a fresh credential check (g2a).
    if let Some(r) = Admin::change_recheck(&s, "/admin/security/") {
        return r;
    }
    if let Some(m) = form.get("recheck_minutes") {
        let minutes = m.trim().parse::<i64>().unwrap_or(0);
        return match a
            .auth()
            .set_publish_recheck_minutes(minutes, &Admin::actor(&s, &headers))
            .await
        {
            Ok(()) => see_other("/admin/security/?notice=recheck-saved"),
            Err(engine_auth::AuthError::Invalid(errs)) => {
                view(
                    &a,
                    &s,
                    StatusCode::UNPROCESSABLE_ENTITY,
                    None,
                    errs.into_iter().collect(),
                )
                .await
            }
            Err(e) => a.error(&s, anyhow::anyhow!(e)),
        };
    }
    let on = form.get("passwords") == Some("on");
    let acknowledged = form.get("acknowledge") == Some("yes");
    match a
        .auth()
        .set_passwords(on, acknowledged, &Admin::actor(&s, &headers))
        .await
    {
        Ok(()) => see_other(&format!(
            "/admin/security/?notice={}",
            if on { "passwords-on" } else { "passwords-off" }
        )),
        Err(engine_auth::AuthError::Invalid(errs)) => {
            view(
                &a,
                &s,
                StatusCode::UNPROCESSABLE_ENTITY,
                None,
                errs.into_iter().collect(),
            )
            .await
        }
        Err(e) => a.error(&s, anyhow::anyhow!(e)),
    }
}
