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

#[cfg(feature = "roles")]
use axum::extract::Path;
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
    // A new SCIM token's secret, shown this once.
    secret: Option<String>,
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
    #[cfg(feature = "roles")]
    let provisioning = match provisioning(a).await {
        Ok(p) => p,
        Err(e) => return a.error(s, e),
    };
    #[cfg(not(feature = "roles"))]
    let provisioning = context! {};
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
            recheck_minutes, notice, errors, secret, provisioning,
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
    view(&a, &s, StatusCode::OK, q.notice, BTreeMap::new(), None).await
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
                    None,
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
                None,
            )
            .await
        }
        Err(e) => a.error(&s, anyhow::anyhow!(e)),
    }
}

/// What the page shows of SCIM and of the roles groups give.
#[cfg(feature = "roles")]
async fn provisioning(a: &Admin) -> anyhow::Result<minijinja::Value> {
    let auth = a.auth();
    let sources = auth.group_sources();
    let scim = auth.config().scim.enabled;
    let tokens = if scim {
        auth.scim_tokens().await?
    } else {
        Vec::new()
    };
    let tokens: Vec<_> = tokens
        .into_iter()
        .map(|t| {
            context! {
                id => t.id, name => t.name, prefix => t.prefix,
                created_at => t.created_at.iso(),
                last_used_at => t.last_used_at.map(|x| x.iso()),
                revoked_at => t.revoked_at.map(|x| x.iso()),
            }
        })
        .collect();
    let mapping = auth.group_roles().await?;
    // Only roles a group may give.
    let roles: Vec<_> = auth
        .roles()
        .await?
        .into_iter()
        .filter(|r| !r.is_admin && !r.privilege.is_privileged())
        .map(|r| context! { name => r.name, label => r.label })
        .collect();
    let next = mapping.iter().map(|m| m.priority).max().unwrap_or(0) + 10;
    Ok(context! {
        scim, tokens, sources, mapping, roles, next,
        address => format!("{}{}", auth.public_url(), engine_auth::scim::web::BASE),
    })
}

/// The answer to one of the forms below.
#[cfg(feature = "roles")]
async fn answer(
    a: &Admin,
    s: &Session,
    done: Result<(), engine_auth::AuthError>,
    notice: &str,
) -> Response {
    match done {
        Ok(()) => see_other(&format!("/admin/security/?notice={notice}")),
        Err(engine_auth::AuthError::Invalid(errs)) => {
            let errs = errs.into_iter().collect();
            view(a, s, StatusCode::UNPROCESSABLE_ENTITY, None, errs, None).await
        }
        Err(engine_auth::AuthError::NotFound) => a.not_found(s),
        Err(e) => a.error(s, anyhow::anyhow!(e)),
    }
}

/// `POST /admin/security/scim/`: make a token (`token_name`), after a fresh
/// passkey check. Its secret is on the page that answers, never in a URL.
#[cfg(feature = "roles")]
pub(crate) async fn new_token(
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
    let passkey = s.checked_with.as_deref();
    if !passkey.is_some_and(|w| w.starts_with("passkey:")) {
        return Admin::recheck_redirect("/admin/security/");
    }
    if let Some(r) = Admin::change_recheck(&s, "/admin/security/") {
        return r;
    }
    let name = form.get("token_name").unwrap_or("");
    let actor = Admin::actor(&s, &headers);
    match a.auth().create_scim_token(&s, name, &actor).await {
        Ok(secret) => {
            let errs = BTreeMap::new();
            view(&a, &s, StatusCode::CREATED, None, errs, Some(secret)).await
        }
        Err(e) => answer(&a, &s, Err(e), "").await,
    }
}

/// `POST /admin/security/scim/{id}/revoke/`: the safer side, no re-check.
#[cfg(feature = "roles")]
pub(crate) async fn revoke_token(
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
    if let Err(r) = allowed(&a, &s) {
        return *r;
    }
    let actor = Admin::actor(&s, &headers);
    let done = a.auth().revoke_scim_token(id, &actor).await;
    answer(&a, &s, done, "scim-revoked").await
}

/// `POST /admin/security/groups/`: give a group (`source`, `group`) a role
/// (`role`) at a place in the order (`priority`), after a fresh check.
#[cfg(feature = "roles")]
pub(crate) async fn add_group(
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
    if let Some(r) = Admin::change_recheck(&s, "/admin/security/") {
        return r;
    }
    let get = |name| form.get(name).unwrap_or("");
    let priority = get("priority").trim().parse().unwrap_or(0);
    let actor = Admin::actor(&s, &headers);
    let done = a
        .auth()
        .add_group_role(
            &s,
            get("source"),
            get("group"),
            get("role"),
            priority,
            &actor,
        )
        .await;
    answer(&a, &s, done, "groups-saved").await
}

/// `POST /admin/security/groups/{id}/delete/`, after a fresh check.
#[cfg(feature = "roles")]
pub(crate) async fn delete_group(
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
    if let Err(r) = allowed(&a, &s) {
        return *r;
    }
    if let Some(r) = Admin::change_recheck(&s, "/admin/security/") {
        return r;
    }
    let actor = Admin::actor(&s, &headers);
    let done = a.auth().delete_group_role(&s, id, &actor).await;
    answer(&a, &s, done, "groups-saved").await
}
