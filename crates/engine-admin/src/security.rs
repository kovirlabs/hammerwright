//! `/admin/security/`: the site's sign-in policy (the site's administrators
//! and super-admins; the publish re-check, super-admins only).
//! Passwords + TOTP are one switch, off by default (D012). Turning it on
//! takes, in one POST: the disclosure acknowledged, the confirmation phrase
//! typed (the site's domain) and a fresh passkey assertion (a new `confirm`
//! challenge, not the session's earlier check). Turning it off takes
//! nothing more. Both are written to the audit log in the same
//! transaction (see `engine_auth::policy`). When the host file forbids
//! passwords the switch is shown read-only and refused.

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

/// The site's administrators and super-admins (D012).
fn allowed(a: &Admin, s: &Session) -> Result<(), Box<Response>> {
    if s.access.is_admin() {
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
    let phrase = match a.auth().confirmation_phrase() {
        Ok(p) => p,
        Err(e) => return a.error(s, e),
    };
    a.page(
        status,
        "admin/security.html",
        a.base(s, "Sign-in security"),
        context! {
            passwords => policy.on,
            host_forbids => policy.host_forbids,
            phrase,
            super_admin => s.access.is_super_admin(),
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

/// `POST /admin/security/`: `passwords` = `on` (with `acknowledge`,
/// `phrase` and `credential`, a passkey's answer to a fresh `confirm`
/// challenge) or `off`; or `recheck_minutes` (super-admins).
pub(crate) async fn save(
    State(a): State<Admin>,
    headers: HeaderMap,
    uri: Uri,
    client: engine_auth::web::Client,
    Form(form): Form<FormData>,
) -> Response {
    let s = match a.require_post(&headers, &uri, &form).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    if let Err(r) = allowed(&a, &s) {
        return *r;
    }
    if let Some(m) = form.get("recheck_minutes") {
        if !s.access.is_super_admin() {
            return a.forbidden(&s, "change the publish re-check");
        }
        // A security change: always a fresh credential check (g2a).
        if let Some(r) = Admin::change_recheck(&s, "/admin/security/") {
            return r;
        }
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
    let actor = Admin::actor(&s, &headers);
    let res = if on {
        // The ceremony carries its own fresh passkey check (D012).
        let turn = engine_auth::policy::TurnOn {
            acknowledged: form.get("acknowledge") == Some("yes"),
            phrase: form.get("phrase").unwrap_or(""),
            credential: form.get("credential").unwrap_or(""),
        };
        let ip = a.auth().client_ip(&client);
        a.auth()
            .turn_passwords_on(&s, turn, ip.as_deref(), &actor)
            .await
    } else {
        // Off: the safer side, no ceremony.
        a.auth().set_passwords(false, false, &actor).await
    };
    match res {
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
