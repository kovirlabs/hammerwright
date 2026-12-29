//! The single sign-on routes:
//!
//! | Route | Does |
//! | --- | --- |
//! | `POST /account/oidc/<name>/start/` | sign in with a provider (signed-out CSRF token) |
//! | `POST /account/oidc/<name>/link/` | link a provider to the signed-in account |
//! | `GET /account/oidc/<name>/callback/` | the provider sends the browser back here |
//! | `POST /account/oidc/unlink/` | unlink a provider (`issuer`) |
//!
//! Starting is a POST with a CSRF token, so another site cannot sign a
//! visitor in to an account of its choosing (login CSRF). The attempt is
//! bound to the browser by a random `__Host-` cookie (SameSite=Lax, so it
//! comes back with the provider's redirect) whose SHA-256 names a database
//! row holding the state, nonce and PKCE verifier; the row is deleted when
//! the browser returns, and expires after ten minutes.

use axum::Router;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::Response;
use axum::routing::{get, post};
use minijinja::context;
use serde::Deserialize;

use super::{Oidc, ProviderConfig, origin_of};
use crate::secret;
use crate::sso::{Purpose, STATE_MINUTES, web as pages};
use crate::web::{
    Client, FormData, Web, anon_csrf_ok, cookie, csrf_ok, forbidden_csrf, safe_next, see_other,
    server_error, set_cookie, with_cookies,
};

/// State of the routes.
#[derive(Clone)]
struct Sso {
    web: Web,
    oidc: Oidc,
}

/// The `/account/oidc/` routes for the providers of `oidc`.
pub fn router(web: Web, oidc: Oidc) -> Router {
    Router::new()
        .route("/account/oidc/{name}/start/", post(start))
        .route("/account/oidc/{name}/link/", post(link))
        .route("/account/oidc/{name}/callback/", get(callback))
        .route("/account/oidc/unlink/", post(unlink))
        .with_state(Sso { web, oidc })
}

impl Sso {
    fn cookie_name(&self) -> &'static str {
        if self.web.auth.config().cookie_secure {
            "__Host-hammerwright_oidc"
        } else {
            "hammerwright_oidc"
        }
    }

    fn cookie(&self, value: &str, max_age: u64) -> HeaderValue {
        // Lax: the provider's redirect back is a cross-site top-level GET.
        set_cookie(
            self.cookie_name(),
            value,
            max_age,
            self.web.auth.config().cookie_secure,
            "Lax",
        )
    }

    fn redirect_uri(&self, p: &ProviderConfig) -> String {
        format!(
            "{}/account/oidc/{}/callback/",
            self.web.auth.public_url(),
            p.name
        )
    }

    fn message(&self, status: StatusCode, title: &str, message: &str) -> Response {
        self.web.ui.page(
            status,
            "engine/message.html",
            context! { title, message, link => context! { url => "/account/login/", label => "Back to sign-in" } },
        )
    }
}

/// `POST /account/oidc/<name>/start/`
async fn start(
    State(s): State<Sso>,
    Path(name): Path<String>,
    client: Client,
    headers: HeaderMap,
    axum::Form(form): axum::Form<FormData>,
) -> Response {
    let Some(p) = s.oidc.provider(&name).cloned() else {
        return pages::not_found(&s.web);
    };
    if !anon_csrf_ok(&s.web, &headers, &form) {
        return forbidden_csrf(&s.web.ui);
    }
    let ip = s.web.auth.client_ip(&client);
    match s.web.auth.ip_limited(ip.as_deref()).await {
        Ok(true) => return pages::limited(&s.web),
        Ok(false) => {}
        Err(e) => return server_error(&s.web, e),
    }
    let next = safe_next(form.get("next").filter(|n| !n.is_empty()), &s.web.home);
    begin(&s, &p, Purpose::Login, None, &next).await
}

/// `POST /account/oidc/<name>/link/`
async fn link(
    State(s): State<Sso>,
    Path(name): Path<String>,
    headers: HeaderMap,
    axum::Form(form): axum::Form<FormData>,
) -> Response {
    let Some(p) = s.oidc.provider(&name).cloned() else {
        return pages::not_found(&s.web);
    };
    let Some(session) = s.web.auth.signed_in(&headers).await else {
        return see_other("/account/login/?next=/account/profile/");
    };
    if !csrf_ok(&session, &headers, &form) {
        return forbidden_csrf(&s.web.ui);
    }
    begin(
        &s,
        &p,
        Purpose::Link,
        Some(session.user.id),
        "/account/profile/",
    )
    .await
}

/// Store the attempt and send the browser to the provider.
async fn begin(
    s: &Sso,
    p: &ProviderConfig,
    purpose: Purpose,
    user_id: Option<i64>,
    next: &str,
) -> Response {
    let started = match s.web.auth.oidc_begin(&p.name, purpose, user_id, next).await {
        Ok(st) => st,
        Err(e) => return server_error(&s.web, e),
    };
    let url = match s
        .oidc
        .authorization_url(
            &p.name,
            &s.redirect_uri(p),
            &started.state,
            &started.nonce,
            &started.verifier,
        )
        .await
    {
        Ok(u) => u,
        Err(e) => {
            eprintln!("oidc: {}: {e}", p.name);
            return s.message(
                StatusCode::BAD_GATEWAY,
                "Sign-in not available",
                &format!(
                    "{} cannot be reached right now. Try again in a moment, or sign in with \
                     your password.",
                    p.label
                ),
            );
        }
    };
    let cookie = s.cookie(&started.cookie, (STATE_MINUTES * 60) as u64);
    // The engine's pages allow form submissions to lead to the issuer's
    // origin (see `form-action`); a provider whose sign-in page lives
    // elsewhere gets a link instead of a redirect the browser would block.
    let r = if origin_of(&url) == p.issuer_origin() {
        see_other(&url)
    } else {
        s.web.ui.page(
            StatusCode::OK,
            "engine/message.html",
            context! {
                title => format!("Sign in with {}", p.label),
                message => format!("Continue to {} to sign in.", p.label),
                link => context! { url, label => format!("Continue to {}", p.label) },
            },
        )
    };
    with_cookies(r, [cookie])
}

#[derive(Deserialize, Default)]
struct CallbackQuery {
    code: Option<String>,
    state: Option<String>,
    iss: Option<String>,
    error: Option<String>,
}

/// `GET /account/oidc/<name>/callback/`
async fn callback(
    State(s): State<Sso>,
    Path(name): Path<String>,
    Query(q): Query<CallbackQuery>,
    client: Client,
    headers: HeaderMap,
) -> Response {
    // The attempt cookie is spent whatever happens next.
    let clear = s.cookie("", 0);
    let r = finish(&s, &name, q, &client, &headers).await;
    with_cookies(r, [clear])
}

async fn finish(
    s: &Sso,
    name: &str,
    q: CallbackQuery,
    client: &Client,
    headers: &HeaderMap,
) -> Response {
    let Some(p) = s.oidc.provider(name).cloned() else {
        return pages::not_found(&s.web);
    };
    let auth = &s.web.auth;
    let ip = auth.client_ip(client);
    let ip = ip.as_deref();
    match auth.ip_limited(ip).await {
        Ok(true) => return pages::limited(&s.web),
        Ok(false) => {}
        Err(e) => return server_error(&s.web, e),
    }
    let refuse = |why: &str| {
        eprintln!("oidc: {}: sign-in refused: {why}", p.name);
        s.message(
            StatusCode::BAD_REQUEST,
            "Sign-in not completed",
            &format!(
                "This sign-in with {} has expired, was already used, or was not started in \
                 this browser. Start again from the sign-in page.",
                p.label
            ),
        )
    };
    let pending = match cookie(headers, s.cookie_name()) {
        Some(token) => match auth.oidc_claim(&token).await {
            Ok(p) => p,
            Err(e) => return server_error(&s.web, e),
        },
        None => None,
    };
    let Some(pending) = pending else {
        let _ = auth.provider_failure(ip).await;
        return refuse("no attempt in progress for this browser (cookie missing, expired or used)");
    };
    let state_ok = q
        .state
        .as_deref()
        .is_some_and(|st| secret::same(st, &pending.state));
    if pending.provider != p.name || !state_ok {
        let _ = auth.provider_failure(ip).await;
        return refuse("state does not match the attempt");
    }
    // RFC 9207: a provider that names itself must be the one we asked.
    if q.iss.as_deref().is_some_and(|iss| iss != p.issuer) {
        let _ = auth.provider_failure(ip).await;
        return refuse("the response names another issuer");
    }
    if let Some(err) = &q.error {
        let err: String = err
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
            .take(60)
            .collect();
        eprintln!("oidc: {}: the provider answered `{err}`", p.name);
        return s.message(
            StatusCode::BAD_REQUEST,
            "Sign-in not completed",
            &format!("{} did not sign you in ({err}).", p.label),
        );
    }
    let Some(code) = q
        .code
        .as_deref()
        .filter(|c| !c.is_empty() && c.len() <= 2048)
    else {
        let _ = auth.provider_failure(ip).await;
        return refuse("no code");
    };
    let claims = match s
        .oidc
        .exchange(
            &p.name,
            code,
            &s.redirect_uri(&p),
            &pending.verifier,
            &pending.nonce,
        )
        .await
    {
        Ok(c) => c,
        Err(e) => {
            eprintln!("oidc: {}: {e}", p.name);
            let _ = auth.provider_failure(ip).await;
            return s.message(
                StatusCode::BAD_GATEWAY,
                "Sign-in not completed",
                &format!(
                    "The answer from {} could not be verified. Start again from the sign-in \
                     page.",
                    p.label
                ),
            );
        }
    };
    match pending.purpose {
        Purpose::Login => {
            pages::sign_in(&s.web, (&p).into(), &claims, &pending.next, client, headers).await
        }
        Purpose::Link => {
            pages::link_done(&s.web, (&p).into(), &claims, pending.user_id, headers).await
        }
    }
}

/// `POST /account/oidc/unlink/` (`issuer`).
async fn unlink(
    State(s): State<Sso>,
    headers: HeaderMap,
    axum::Form(form): axum::Form<FormData>,
) -> Response {
    pages::unlink(&s.web, &headers, &form).await
}
