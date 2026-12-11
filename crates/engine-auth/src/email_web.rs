//! The emailed sign-in's pages (see [`crate::signin`]): ask with an
//! address, then type the 6-digit code here or follow the link in this
//! browser.

use axum::Router;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use axum::routing::get;
use minijinja::context;
use serde::Deserialize;

use super::{
    Client, FormData, Web, anon_csrf, anon_csrf_ok, begin_session, cookie, forbidden_csrf,
    safe_next, see_other, server_error, set_cookie, url_encode, with_cookies,
};
use crate::accounts::LoginResult;
use crate::secret;
use crate::signin::{EMAIL_MINUTES, LinkResult};

pub(super) fn routes() -> Router<Web> {
    Router::new()
        .route("/account/email/", axum::routing::post(request_post))
        .route("/account/email/code/", get(code_page).post(code_post))
        .route("/account/email/link/", get(link_page))
}

/// The cookie binding an emailed sign-in to the browser that asked.
fn cookie_name(web: &Web) -> &'static str {
    if web.auth.config().cookie_secure {
        "__Host-hammerwright_email"
    } else {
        "hammerwright_email"
    }
}

fn browser_cookie(web: &Web, value: &str, seconds: u64) -> axum::http::HeaderValue {
    // Lax: following the link from a mail client is a top-level visit.
    set_cookie(
        cookie_name(web),
        value,
        seconds,
        web.auth.config().cookie_secure,
        "Lax",
    )
}

#[derive(Deserialize)]
struct NextQuery {
    next: Option<String>,
    token: Option<String>,
}

/// `POST /account/email/`: the same answer for every address.
async fn request_post(
    State(web): State<Web>,
    client: Client,
    headers: HeaderMap,
    axum::Form(form): axum::Form<FormData>,
) -> Response {
    if !anon_csrf_ok(&web, &headers, &form) {
        return forbidden_csrf(&web.ui);
    }
    let next = safe_next(form.get("next").filter(|n| !n.is_empty()), &web.home);
    let browser = secret::token();
    let ip = web.auth.client_ip(&client);
    if let Err(e) = web
        .auth
        .request_email_signin(form.get("email").unwrap_or(""), &browser, ip.as_deref())
        .await
    {
        return server_error(&web, e);
    }
    let c = browser_cookie(&web, &browser, EMAIL_MINUTES as u64 * 60);
    with_cookies(
        see_other(&format!("/account/email/code/?next={}", url_encode(&next))),
        [c],
    )
}

fn code_form(
    web: &Web,
    headers: &HeaderMap,
    status: StatusCode,
    next: &str,
    error: Option<&str>,
) -> Response {
    let (csrf, set) = anon_csrf(web, headers);
    let r = web.ui.page(
        status,
        "engine/email_code.html",
        context! { title => "email-code-title", csrf, next, error, minutes => EMAIL_MINUTES },
    );
    with_cookies(r, set)
}

/// `GET /account/email/code/`.
async fn code_page(
    State(web): State<Web>,
    headers: HeaderMap,
    Query(q): Query<NextQuery>,
) -> Response {
    let next = safe_next(q.next.as_deref(), &web.home);
    code_form(&web, &headers, StatusCode::OK, &next, None)
}

/// `POST /account/email/code/`.
async fn code_post(
    State(web): State<Web>,
    client: Client,
    headers: HeaderMap,
    axum::Form(form): axum::Form<FormData>,
) -> Response {
    if !anon_csrf_ok(&web, &headers, &form) {
        return forbidden_csrf(&web.ui);
    }
    let explicit = form.get("next").filter(|n| !n.is_empty());
    let next = safe_next(explicit, &web.home);
    let browser = cookie(&headers, cookie_name(&web)).unwrap_or_default();
    let ip = web.auth.client_ip(&client);
    let code = form.get("code").unwrap_or("");
    match web
        .auth
        .email_code_login(&browser, code, ip.as_deref())
        .await
    {
        Ok(r) => finish(&web, &client, &headers, r, explicit.is_none(), next).await,
        Err(e) => server_error(&web, e),
    }
}

/// `GET /account/email/link/?token=`: works only in the browser that
/// asked (a mail scanner or another device cannot use it up).
async fn link_page(
    State(web): State<Web>,
    client: Client,
    headers: HeaderMap,
    Query(q): Query<NextQuery>,
) -> Response {
    let browser = cookie(&headers, cookie_name(&web));
    let token = q.token.as_deref().unwrap_or("");
    let next = web.home.clone();
    match web.auth.email_link_login(browser.as_deref(), token).await {
        Ok(LinkResult::Ok(r)) => finish(&web, &client, &headers, r, true, next).await,
        Ok(LinkResult::OtherBrowser) => web.ui.page(
            StatusCode::BAD_REQUEST,
            "engine/message.html",
            context! { title => "email-other-browser-title", message => "email-other-browser" },
        ),
        Ok(LinkResult::Invalid) => web.ui.page(
            StatusCode::BAD_REQUEST,
            "engine/message.html",
            context! { title => "link-not-valid", message => "email-link-invalid" },
        ),
        Err(e) => server_error(&web, e),
    }
}

async fn finish(
    web: &Web,
    client: &Client,
    headers: &HeaderMap,
    r: LoginResult,
    default_next: bool,
    next: String,
) -> Response {
    let (status, error) = match r {
        LoginResult::Ok(user) => {
            let r = begin_session(web, client, headers, "email", &user, default_next, next).await;
            // The emailed sign-in is used up: forget the browser's cookie.
            return with_cookies(r, [browser_cookie(web, "", 0)]);
        }
        LoginResult::Limited => (StatusCode::TOO_MANY_REQUESTS, "email-code-limited"),
        LoginResult::Invalid | LoginResult::Unverified(_) => {
            (StatusCode::UNAUTHORIZED, "email-code-invalid")
        }
    };
    code_form(web, headers, status, &next, Some(error))
}
