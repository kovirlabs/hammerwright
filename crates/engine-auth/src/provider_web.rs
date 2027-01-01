//! What follows a sign-in through a provider (a child of [`super`]): the
//! session [`Auth::provider_step`] allows, and `/account/passkey-step/`,
//! where a privileged account proves its passkey before it has one (D056),
//! and where an account whose role asks for a second factor proves its own
//! or adds its first ([`crate::sessions`]).

use axum::Router;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use minijinja::context;

use super::{
    Client, FormData, NextQuery, Web, csrf_ok, forbidden_csrf, passkey_web, safe_next, see_other,
    server_error, url_encode,
};
use crate::accounts::{LoginResult, SignedBy, Stage};
use crate::{AuthError, Proof, Session};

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
            SignedBy::Provider,
            ip.as_deref(),
            &client.user_agent,
        )
        .await
    {
        Ok(t) => t,
        Err(e) => return server_error(web, e),
    };
    let to = super::stage_url(stage, &next);
    let mut cookies = vec![auth.session_cookie(&token)];
    if stage == Stage::Full {
        cookies.extend(super::device_cookie(auth, user, "provider", client, headers).await);
    }
    super::with_cookies(see_other(&to), cookies)
}

async fn step_view(
    web: &Web,
    s: &Session,
    status: StatusCode,
    next: &str,
    error: Option<&str>,
) -> Response {
    let enrol = s.may_enrol();
    let totp = match web.auth.may_enrol_totp(s).await {
        Ok(true) => {
            let secret = crate::totp::new_secret();
            let uri = crate::totp::uri(&secret, web.auth.site_name(), &s.user.email);
            let qr = crate::totp::qr_svg(&uri).map(minijinja::Value::from_safe_string);
            Some(context! { secret, qr })
        }
        Ok(false) => None,
        Err(e) => return server_error(web, e),
    };
    let title = if enrol {
        "second-factor-title"
    } else {
        "passkey-step-title"
    };
    web.ui.page(
        status,
        "engine/passkey_step.html",
        context! {
            title, csrf => s.csrf, next, error, enrol, totp,
            privileged => s.access.signs_in_as_privileged(),
        },
    )
}

/// The half session that owes its passkey, or where to go instead.
async fn owing(web: &Web, headers: &HeaderMap, next: &str) -> Result<Session, Box<Response>> {
    match web.auth.try_session_from(headers).await {
        // Neither a passkey to prove nor leave to add one (the role stopped
        // asking since): sign in anew.
        Ok(Some(s)) if s.stage == Stage::Passkey && s.user.passkeys == 0 && !s.may_enrol() => {
            Err(Box::new(see_other("/account/login/")))
        }
        Ok(Some(s)) if s.stage == Stage::Passkey => Ok(s),
        Ok(Some(s)) if s.stage == Stage::Totp => {
            Err(Box::new(see_other(&super::stage_url(Stage::Totp, next))))
        }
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
        Ok(s) => step_view(&web, &s, StatusCode::OK, &next, None).await,
        Err(r) => *r,
    }
}

/// `POST /account/passkey-step/`: `credential` (a passkey answering a
/// `step` challenge) or `code` (a recovery code); or for the first second
/// factor, `action` = `add` (`credential` a new passkey, `name`) or `totp`
/// (`secret`, `code`). On success the half session ends and a full one
/// starts.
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
    if s.may_enrol() {
        return enrol_post(&web, &client, &headers, &form, &s, &next).await;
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
            return passkey_web::signed_in(
                &web,
                &client,
                &headers,
                (method, SignedBy::Passkey),
                &user,
                to,
            )
            .await;
        }
        Ok(LoginResult::Limited) => (StatusCode::TOO_MANY_REQUESTS, "login-limited"),
        Ok(LoginResult::Invalid | LoginResult::Unverified(_)) => {
            (StatusCode::UNAUTHORIZED, "recheck-invalid")
        }
        Err(e) => return server_error(&web, e),
    };
    step_view(&web, &s, status, &next, Some(error)).await
}

/// The first second factor of an account whose role asks for one.
async fn enrol_post(
    web: &Web,
    client: &Client,
    headers: &HeaderMap,
    form: &FormData,
    s: &Session,
    next: &str,
) -> Response {
    let get = |name| form.get(name).unwrap_or("");
    let refused = StatusCode::UNPROCESSABLE_ENTITY;
    match form.get("action") {
        Some("add") => {
            let added = web
                .auth
                .enrol_passkey(s, get("credential"), get("name"))
                .await;
            match added {
                Ok(_) => {}
                Err(AuthError::Other(e)) => return server_error(web, e),
                Err(_) => return step_view(web, s, refused, next, Some("passkey-failed")).await,
            }
            if let Err(e) = web.auth.end_session(s).await {
                return server_error(web, e);
            }
            let by = ("passkey", SignedBy::Added);
            passkey_web::signed_in(web, client, headers, by, &s.user, next).await
        }
        Some("totp") => {
            match web.auth.may_enrol_totp(s).await {
                Ok(true) => {}
                Ok(false) => return see_other(&super::stage_url(Stage::Passkey, next)),
                Err(e) => return server_error(web, e),
            }
            let secret = get("secret");
            if crate::secret::base32_decode(secret).is_none_or(|k| k.len() < 16) {
                return step_view(web, s, refused, next, Some("totp-wrong")).await;
            }
            match web
                .auth
                .enable_totp_in(s, secret, get("code"), &crate::outbox::own_actor(&s.user))
                .await
            {
                Ok(true) => {}
                Ok(false) => return step_view(web, s, refused, next, Some("totp-wrong")).await,
                Err(e) => return server_error(web, e),
            }
            let user = match web.auth.user(s.user.id).await {
                Ok(Some(u)) => u,
                Ok(None) => return see_other("/account/login/"),
                Err(e) => return server_error(web, e),
            };
            if let Err(e) = web.auth.end_session(s).await {
                return server_error(web, e);
            }
            match super::open_session(web, client, &user, s.by, true).await {
                Ok((cookie, stage)) => {
                    let mut cookies = vec![cookie];
                    cookies.extend(
                        super::device_cookie(&web.auth, &user, "totp", client, headers).await,
                    );
                    super::with_cookies(see_other(&super::stage_url(stage, next)), cookies)
                }
                Err(e) => server_error(web, e),
            }
        }
        _ => step_view(web, s, StatusCode::BAD_REQUEST, next, None).await,
    }
}
