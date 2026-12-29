//! What follows a sign-in through a provider (a child of [`super`]): the
//! session [`Auth::provider_step`] allows, and `/account/passkey-step/`,
//! where a privileged account proves its passkey before it has one (D056).

use axum::Router;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use minijinja::context;

use super::{
    Client, FormData, NextQuery, Web, csrf_ok, forbidden_csrf, passkey_web, safe_next, see_other,
    server_error, url_encode,
};
use crate::accounts::{LoginResult, Stage};
use crate::{Proof, Session};

pub(super) fn routes() -> Router<Web> {
    Router::new().route(
        "/account/passkey-step/",
        axum::routing::get(step_page).post(step_post),
    )
}

/// Start what a provider's sign-in of `user` gives, whatever the provider's
/// protocol: a session, a half one that still owes its passkey or TOTP
/// code, or none. What the provider says about its own checks (`amr`,
/// `acr`) is not asked.
#[cfg(any(feature = "oidc", feature = "saml"))]
pub(crate) async fn begin_provider_session(
    web: &Web,
    client: &Client,
    headers: &HeaderMap,
    user: &crate::User,
    next: &str,
) -> Response {
    use crate::accounts::SignedBy;
    use crate::policy::ProviderStep;

    let auth = &web.auth;
    let stage = match auth.provider_step(user).await {
        Ok(ProviderStep::Session(stage)) => stage,
        Ok(ProviderStep::NoPasskey) => {
            return web.ui.page(
                StatusCode::FORBIDDEN,
                "engine/message.html",
                context! {
                    title => "passkey-step-none-title",
                    message => "passkey-step-none",
                    link => context! { url => "/account/login/", label => "back-to-sign-in" },
                },
            );
        }
        Err(e) => return server_error(web, e),
    };
    // Whatever session this browser had ends.
    if let Some(old) = auth.session_from(headers).await
        && let Err(e) = auth.end_session(&old).await
    {
        return server_error(web, e);
    }
    let mut next = next.to_string();
    if next.starts_with("/admin/") && !auth.access(user).await.is_ok_and(|a| a.can_use_admin()) {
        next = "/".into();
    }
    let ip = auth.client_ip(client);
    let token = match auth
        .start_session(
            user.id,
            stage,
            SignedBy::Other,
            ip.as_deref(),
            &client.user_agent,
        )
        .await
    {
        Ok(t) => t,
        Err(e) => return server_error(web, e),
    };
    let to = match stage {
        Stage::Full => next,
        Stage::Totp => format!("/account/totp/?next={}", url_encode(&next)),
        Stage::Passkey => step_url(&next),
    };
    let mut cookies = vec![auth.session_cookie(&token)];
    if stage == Stage::Full {
        cookies.extend(super::device_cookie(auth, user, "provider", client, headers).await);
    }
    super::with_cookies(see_other(&to), cookies)
}

#[cfg(any(feature = "oidc", feature = "saml"))]
fn step_url(next: &str) -> String {
    format!("/account/passkey-step/?next={}", url_encode(next))
}

fn step_view(
    web: &Web,
    s: &Session,
    status: StatusCode,
    next: &str,
    error: Option<&str>,
) -> Response {
    web.ui.page(
        status,
        "engine/passkey_step.html",
        context! { title => "passkey-step-title", csrf => s.csrf, next, error },
    )
}

/// The half session that owes its passkey, or where to go instead.
async fn owing(web: &Web, headers: &HeaderMap, next: &str) -> Result<Session, Box<Response>> {
    match web.auth.try_session_from(headers).await {
        Ok(Some(s)) if s.stage == Stage::Passkey => Ok(s),
        Ok(Some(s)) if s.is_full() => Err(Box::new(see_other(next))),
        Ok(_) => Err(Box::new(see_other(&format!(
            "/account/login/?next={}",
            url_encode(next)
        )))),
        Err(e) => Err(Box::new(server_error(web, e))),
    }
}

/// `GET /account/passkey-step/?next=`
async fn step_page(
    State(web): State<Web>,
    headers: HeaderMap,
    Query(q): Query<NextQuery>,
) -> Response {
    let next = safe_next(q.next.as_deref(), &web.home);
    match owing(&web, &headers, &next).await {
        Ok(s) => step_view(&web, &s, StatusCode::OK, &next, None),
        Err(r) => *r,
    }
}

/// `POST /account/passkey-step/`: `credential` (a passkey answering a
/// `step` challenge) or `code` (a recovery code); on success the half
/// session ends and a full one starts.
async fn step_post(
    State(web): State<Web>,
    client: Client,
    headers: HeaderMap,
    axum::Form(form): axum::Form<FormData>,
) -> Response {
    let next = safe_next(form.get("next"), &web.home);
    let s = match owing(&web, &headers, &next).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    if !csrf_ok(&s, &headers, &form) {
        return forbidden_csrf(&web.ui);
    }
    // After a recovery code, on to the passkeys page, as at sign-in.
    let (proof, method, to) = match form.get("credential").filter(|c| !c.is_empty()) {
        Some(c) => (Proof::Passkey(c), "passkey", next.as_str()),
        None => (
            Proof::Code(form.get("code").unwrap_or("")),
            "recovery",
            passkey_web::RECOVERED,
        ),
    };
    let ip = web.auth.client_ip(&client);
    let (status, error) = match web.auth.finish_passkey_step(&s, proof, ip.as_deref()).await {
        Ok(LoginResult::Ok(user)) => {
            if let Err(e) = web.auth.end_session(&s).await {
                return server_error(&web, e);
            }
            return passkey_web::signed_in(&web, &client, &headers, method, &user, to).await;
        }
        Ok(LoginResult::Limited) => (StatusCode::TOO_MANY_REQUESTS, "login-limited"),
        Ok(LoginResult::Invalid | LoginResult::Unverified(_)) => {
            (StatusCode::UNAUTHORIZED, "recheck-invalid")
        }
        Err(e) => return server_error(&web, e),
    };
    step_view(&web, &s, status, &next, Some(error))
}
