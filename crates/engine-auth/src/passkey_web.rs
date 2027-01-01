//! The passkey pages (a child of [`super`]): the options endpoint the
//! page's script calls, sign-in with a passkey or a recovery code, the
//! account's passkeys and recovery codes, and setup links.
//!
//! Every form is a plain POST form; `passkey.mjs` only asks for options,
//! runs the browser's passkey dialog and puts the answer in the form's
//! hidden `credential` field before submitting it.

use axum::Router;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use minijinja::context;
use serde::Deserialize;

use super::{
    Client, FormData, Web, anon_csrf, anon_csrf_ok, csrf_ok, forbidden_csrf, login_form,
    preference_cookies, safe_next, see_other, server_error, url_encode, with_cookies,
};
use crate::AuthError;
use crate::accounts::{LoginResult, SignedBy, Stage, User};
use crate::outbox::own_actor;

/// The script, served as `/_engine/ui/passkey.mjs` (loaded only by the
/// pages that use it).
pub(crate) const SCRIPT: &str = include_str!("../ui/passkey.mjs");

/// Where a sign-in with a recovery code lands: to register a new passkey.
pub(super) const RECOVERED: &str = "/account/passkeys/?done=recovered";

pub(super) fn routes() -> Router<Web> {
    Router::new()
        .route("/account/passkey/options/", post(options_post))
        .route("/account/passkey/login/", post(login_post))
        .route(
            "/account/passkeys/",
            axum::routing::get(passkeys_page).post(passkeys_post),
        )
        .route(
            "/account/setup/",
            axum::routing::get(setup_page).post(setup_post),
        )
        .route(
            "/account/backup/",
            axum::routing::get(backup_page).post(backup_post),
        )
        .route("/account/passkey-prompt/", axum::routing::get(prompt_page))
        .route(
            "/account/recheck/",
            axum::routing::get(recheck_page).post(recheck_post),
        )
        .route(
            "/account/recover/",
            axum::routing::get(recover_page).post(recover_post),
        )
}

fn json(status: StatusCode, v: serde_json::Value) -> Response {
    (
        status,
        [
            (header::CONTENT_TYPE, "application/json"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        v.to_string(),
    )
        .into_response()
}

fn refused() -> Response {
    json(
        StatusCode::FORBIDDEN,
        serde_json::json!({ "error": "refused" }),
    )
}

/// `POST /account/passkey/options/`: a fresh challenge for `purpose`
/// (`login`, `register` for the signed-in account, `step` for one that
/// still owes its passkey, or `setup` with a
/// setup link's `token`).
async fn options_post(
    State(web): State<Web>,
    headers: HeaderMap,
    axum::Form(form): axum::Form<FormData>,
) -> Response {
    let opts = match form.get("purpose") {
        Some("login") if anon_csrf_ok(&web, &headers, &form) => {
            web.auth.passkey_request_options().await
        }
        Some("register") => match web.auth.signed_in(&headers).await {
            Some(s) if csrf_ok(&s, &headers, &form) => {
                web.auth.passkey_creation_options(&s.user).await
            }
            // The first one, in a half session that owes a second factor.
            None => match web.auth.session_from(&headers).await {
                Some(s) if s.may_enrol() && csrf_ok(&s, &headers, &form) => {
                    web.auth.passkey_creation_options(&s.user).await
                }
                _ => return refused(),
            },
            _ => return refused(),
        },
        // A fresh check of the signed-in account (`/account/recheck/`, a
        // role change's second credential).
        Some("confirm") => match web.auth.signed_in(&headers).await {
            Some(s) if csrf_ok(&s, &headers, &form) => web.auth.confirm_options(s.user.id).await,
            _ => return refused(),
        },
        // The passkey a sign-in still owes: only its half session.
        Some("step") => match web.auth.session_from(&headers).await {
            Some(s) if s.stage == Stage::Passkey && csrf_ok(&s, &headers, &form) => {
                web.auth.passkey_step_options(&s).await
            }
            _ => return refused(),
        },
        Some("setup") if anon_csrf_ok(&web, &headers, &form) => {
            match web.auth.setup_user(form.get("token").unwrap_or("")).await {
                Ok(Some(u)) => web.auth.passkey_creation_options(&u).await,
                Ok(None) => return refused(),
                Err(e) => Err(e),
            }
        }
        _ => return refused(),
    };
    match opts {
        Ok(v) => json(StatusCode::OK, v),
        // The page's script shows the body to the visitor.
        Err(e) if engine_db::health::is_unavailable_any(&e) => crate::web::server_error(&web, e),
        Err(e) => {
            eprintln!("auth: passkey options: {e:#}");
            json(
                StatusCode::INTERNAL_SERVER_ERROR,
                serde_json::json!({ "error": "unavailable" }),
            )
        }
    }
}

/// Start a full session for `user`, begun `by`, and go to `to`.
pub(super) async fn signed_in(
    web: &Web,
    client: &Client,
    headers: &HeaderMap,
    (method, by): (&str, SignedBy),
    user: &User,
    to: &str,
) -> Response {
    let ip = web.auth.client_ip(client);
    match web
        .auth
        .start_session(user.id, Stage::Full, by, ip.as_deref(), &client.user_agent)
        .await
    {
        Ok(token) => {
            let mut cookies = vec![web.auth.session_cookie(&token)];
            cookies.extend(preference_cookies(web, user.id).await);
            cookies
                .extend(crate::web::device_cookie(&web.auth, user, method, client, headers).await);
            with_cookies(see_other(to), cookies)
        }
        Err(e) => server_error(web, e),
    }
}

/// The outcome of a passkey or recovery-code sign-in.
async fn finish_login(
    web: &Web,
    client: &Client,
    headers: &HeaderMap,
    result: anyhow::Result<LoginResult>,
    next: &str,
    email: &str,
) -> Response {
    let (status, error) = match result {
        Ok(LoginResult::Ok(user)) => {
            return signed_in(
                web,
                client,
                headers,
                ("passkey", SignedBy::Passkey),
                &user,
                next,
            )
            .await;
        }
        Ok(LoginResult::Invalid) => (StatusCode::UNAUTHORIZED, "passkey-invalid"),
        Ok(LoginResult::Limited) => (StatusCode::TOO_MANY_REQUESTS, "login-limited"),
        Ok(LoginResult::Unverified(user)) => {
            if let Err(e) = web.auth.resend_verification(&user).await {
                return server_error(web, e);
            }
            (StatusCode::FORBIDDEN, "passkey-unverified")
        }
        Err(e) => return server_error(web, e),
    };
    login_form(web, headers, status, next, email, Some(error), None).await
}

/// `POST /account/passkey/login/`.
async fn login_post(
    State(web): State<Web>,
    client: Client,
    headers: HeaderMap,
    axum::Form(form): axum::Form<FormData>,
) -> Response {
    if !anon_csrf_ok(&web, &headers, &form) {
        return forbidden_csrf(&web.ui);
    }
    let next = safe_next(form.get("next").filter(|n| !n.is_empty()), &web.home);
    let ip = web.auth.client_ip(&client);
    let result = web
        .auth
        .passkey_login(form.get("credential").unwrap_or(""), ip.as_deref())
        .await;
    finish_login(&web, &client, &headers, result, &next, "").await
}

// ----- the account's passkeys ---------------------------------------------------------

#[derive(Deserialize)]
struct Done {
    done: Option<String>,
}

async fn passkeys_view(
    web: &Web,
    s: &crate::Session,
    status: StatusCode,
    notice: Option<&str>,
    error: Option<String>,
) -> Response {
    let (keys, left) = match (
        web.auth.passkeys(s.user.id).await,
        web.auth.recovery_codes_left(s.user.id).await,
    ) {
        (Ok(k), Ok(l)) => (k, l),
        (Err(e), _) | (_, Err(e)) => return server_error(web, e),
    };
    let required = web.auth.passkeys_required(s.access.is_admin());
    let missing = (required - keys.len() as i64).max(0);
    let backup_due = web.auth.backup_step_due(&s.user, s.access.is_admin());
    web.ui.page(
        status,
        "engine/passkeys.html",
        context! {
            title => "passkeys", csrf => s.csrf, passkeys => keys, required, missing,
            backup_due, codes_left => left, notice, error,
        },
    )
}

/// `GET /account/passkeys/`.
async fn passkeys_page(
    State(web): State<Web>,
    headers: HeaderMap,
    Query(q): Query<Done>,
) -> Response {
    let Some(s) = web.auth.signed_in(&headers).await else {
        return see_other("/account/login/?next=/account/passkeys/");
    };
    let notice = match q.done.as_deref() {
        Some("added") => Some("notice-passkey-added"),
        Some("removed") => Some("notice-passkey-removed"),
        Some("recovered") => Some("notice-recovered"),
        Some("backup") => Some("notice-backup-done"),
        _ => None,
    };
    passkeys_view(&web, &s, StatusCode::OK, notice, None).await
}

fn invalid_text(e: &AuthError) -> Option<String> {
    match e {
        AuthError::Invalid(errs) => errs.first().map(|(_, m)| m.clone()),
        _ => None,
    }
}

/// `POST /account/passkeys/`: `action` = `add` (with `credential`, `name`),
/// `remove` (with `id`) or `codes` (new recovery codes, shown once).
async fn passkeys_post(
    State(web): State<Web>,
    headers: HeaderMap,
    axum::Form(form): axum::Form<FormData>,
) -> Response {
    let Some(s) = web.auth.signed_in(&headers).await else {
        return see_other("/account/login/?next=/account/passkeys/");
    };
    if !csrf_ok(&s, &headers, &form) {
        return forbidden_csrf(&web.ui);
    }
    if let Some(r) = credential_recheck(&s, form.get("action"), "/account/passkeys/") {
        return r;
    }
    let r = match form.get("action") {
        Some("add") => {
            let added = web
                .auth
                .add_passkey(
                    &s.user,
                    form.get("credential").unwrap_or(""),
                    form.get("name").unwrap_or(""),
                    &own_actor(&s.user),
                )
                .await;
            let next = form.get("next").filter(|n| !n.is_empty());
            match added {
                // The first passkey leads to the backup step (D008).
                Ok(_) if s.user.passkeys == 0 && web.auth.backup_step_on() => {
                    let next = safe_next(next, "/account/passkeys/?done=added");
                    return see_other(&format!("/account/backup/?next={}", url_encode(&next)));
                }
                Ok(_) if next.is_some() => return see_other(&safe_next(next, &web.home)),
                r => r.map(|_| "added"),
            }
        }
        Some("remove") => {
            let id = form.get("id").and_then(|v| v.parse().ok()).unwrap_or(0);
            web.auth
                .remove_passkey(&s.user, s.access.is_admin(), id, &own_actor(&s.user))
                .await
                .map(|()| "removed")
        }
        Some("codes") => {
            return codes_page(&web, &s, "/account/passkeys/?done=backup").await;
        }
        _ => return (StatusCode::BAD_REQUEST, "Unknown action\n").into_response(),
    };
    match r {
        Ok(done) => see_other(&format!("/account/passkeys/?done={done}")),
        Err(AuthError::NotFound) => {
            passkeys_view(&web, &s, StatusCode::NOT_FOUND, None, None).await
        }
        Err(e) => match invalid_text(&e) {
            Some(msg) => passkeys_view(&web, &s, StatusCode::BAD_REQUEST, None, Some(msg)).await,
            None => server_error(&web, e.into_anyhow()),
        },
    }
}

/// An account's own credentials (another passkey, removing one, a new
/// recovery code set) change only after a credential check within
/// [`crate::recheck::CHANGE_MINUTES`], like role and security changes: a
/// session left open must not let its taker add their own passkey and
/// codes. The first passkey of an account without one needs no check
/// (its sign-in is the only check it has). `Some` is the way to the
/// re-check, back to `next`.
fn credential_recheck(s: &crate::Session, action: Option<&str>, next: &str) -> Option<Response> {
    let changes = matches!(action, Some("add" | "remove" | "codes"));
    let first = action == Some("add") && s.user.passkeys == 0;
    (changes && !first && !s.checked_within(crate::recheck::CHANGE_MINUTES)).then(|| {
        see_other(&format!(
            "/account/recheck/?next={}",
            engine_core::web::url_encode(next)
        ))
    })
}

/// A new recovery code set, shown once, with the form that confirms it
/// by one code typed back (D008); `next` follows the confirmation.
async fn codes_page(web: &Web, s: &crate::Session, next: &str) -> Response {
    let codes = match web
        .auth
        .new_recovery_codes(s.user.id, &own_actor(&s.user))
        .await
    {
        Ok(c) => c,
        Err(e) => return server_error(web, e),
    };
    confirm_view(web, s, StatusCode::OK, codes, next, None).await
}

/// `old`: an older set keeps signing in until this one is confirmed.
async fn confirm_view(
    web: &Web,
    s: &crate::Session,
    status: StatusCode,
    codes: Vec<String>,
    next: &str,
    error: Option<&str>,
) -> Response {
    let old = match web.auth.recovery_codes_pending(s.user.id).await {
        Ok(p) => p,
        Err(e) => return server_error(web, e),
    };
    web.ui.page(
        status,
        "engine/recovery_codes.html",
        context! { title => "recovery-codes", csrf => s.csrf, codes, old, next, error },
    )
}

// ----- the backup step (D008) and the passkey prompt ------------------------------

#[derive(Deserialize)]
struct NextQuery {
    next: Option<String>,
}

/// Where the backup step goes when done: `next` (the admin page the gate
/// stopped), else the passkeys page.
fn backup_next(next: Option<&str>) -> String {
    safe_next(
        next.filter(|n| !n.is_empty()),
        "/account/passkeys/?done=backup",
    )
}

/// `GET /account/backup/?next=`: after the first passkey, choose a backup:
/// a second passkey or hardware key, or recovery codes confirmed by one
/// typed back. Administrators cannot use the admin until it is done.
async fn backup_page(
    State(web): State<Web>,
    headers: HeaderMap,
    Query(q): Query<NextQuery>,
) -> Response {
    let Some(s) = web.auth.signed_in(&headers).await else {
        return see_other("/account/login/?next=/account/passkeys/");
    };
    backup_view(
        &web,
        &s,
        StatusCode::OK,
        &backup_next(q.next.as_deref()),
        None,
    )
    .await
}

async fn backup_view(
    web: &Web,
    s: &crate::Session,
    status: StatusCode,
    next: &str,
    error: Option<String>,
) -> Response {
    let pending = match web.auth.recovery_codes_pending(s.user.id).await {
        Ok(p) => p,
        Err(e) => return server_error(web, e),
    };
    let due = web.auth.backup_step_due(&s.user, s.access.is_admin());
    web.ui.page(
        status,
        "engine/backup.html",
        context! { title => "backup-title", csrf => s.csrf, due, pending, next, error },
    )
}

/// `POST /account/backup/`: `action` = `add` (a second passkey, with
/// `credential` and `name`), `codes` (a new set, shown once with the
/// confirm form) or `confirm` (with `code`, which stays usable).
async fn backup_post(
    State(web): State<Web>,
    headers: HeaderMap,
    axum::Form(form): axum::Form<FormData>,
) -> Response {
    let Some(s) = web.auth.signed_in(&headers).await else {
        return see_other("/account/login/?next=/account/passkeys/");
    };
    if !csrf_ok(&s, &headers, &form) {
        return forbidden_csrf(&web.ui);
    }
    let next = backup_next(form.get("next"));
    if let Some(r) = credential_recheck(&s, form.get("action"), &next) {
        return r;
    }
    match form.get("action") {
        Some("add") => {
            let added = web
                .auth
                .add_passkey(
                    &s.user,
                    form.get("credential").unwrap_or(""),
                    form.get("name").unwrap_or(""),
                    &own_actor(&s.user),
                )
                .await;
            match added {
                Ok(_) => see_other(&next),
                Err(e) => match invalid_text(&e) {
                    Some(msg) => {
                        backup_view(&web, &s, StatusCode::BAD_REQUEST, &next, Some(msg)).await
                    }
                    None => server_error(&web, e.into_anyhow()),
                },
            }
        }
        Some("codes") => codes_page(&web, &s, &next).await,
        Some("confirm") => {
            let code = form.get("code").unwrap_or("");
            match web.auth.confirm_recovery_code(s.user.id, code).await {
                Ok(true) => see_other(&next),
                Ok(false) => {
                    confirm_view(
                        &web,
                        &s,
                        StatusCode::BAD_REQUEST,
                        Vec::new(),
                        &next,
                        Some("backup-confirm-invalid"),
                    )
                    .await
                }
                Err(e) => server_error(&web, e),
            }
        }
        _ => (StatusCode::BAD_REQUEST, "Unknown action\n").into_response(),
    }
}

/// `GET /account/passkey-prompt/?next=`: after a sign-in by emailed code,
/// a gentle suggestion to add a passkey; "Not now" goes
/// on to `next` (D009). Accounts with a passkey go straight on.
async fn prompt_page(
    State(web): State<Web>,
    headers: HeaderMap,
    Query(q): Query<NextQuery>,
) -> Response {
    let next = safe_next(q.next.as_deref(), &web.home);
    let Some(s) = web.auth.signed_in(&headers).await else {
        return see_other(&next);
    };
    if s.user.passkeys > 0 {
        return see_other(&next);
    }
    web.ui.page(
        StatusCode::OK,
        "engine/passkey_prompt.html",
        context! { title => "passkey-prompt-title", csrf => s.csrf, next },
    )
}

// ----- setup links ------------------------------------------------------------------

#[derive(Deserialize)]
struct TokenQuery {
    token: Option<String>,
}

fn setup_invalid(web: &Web) -> Response {
    web.ui.page(
        StatusCode::NOT_FOUND,
        "engine/message.html",
        context! { title => "setup-link", message => "setup-link-invalid" },
    )
}

fn setup_form(
    web: &Web,
    headers: &HeaderMap,
    status: StatusCode,
    user: &User,
    token: &str,
    error: Option<String>,
) -> Response {
    let (csrf, set) = anon_csrf(web, headers);
    let r = web.ui.page(
        status,
        "engine/setup.html",
        context! { title => "setup-link", csrf, token, email => user.email, error },
    );
    with_cookies(r, set)
}

/// `GET /account/setup/?token=...`: the link `engine user create` prints.
async fn setup_page(
    State(web): State<Web>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
) -> Response {
    let token = q.token.unwrap_or_default();
    match web.auth.setup_user(&token).await {
        Ok(Some(u)) => setup_form(&web, &headers, StatusCode::OK, &u, &token, None),
        Ok(None) => setup_invalid(&web),
        Err(e) => server_error(&web, e),
    }
}

/// `POST /account/setup/`: enrol the passkey, sign in, and go on to the
/// backup step.
async fn setup_post(
    State(web): State<Web>,
    client: Client,
    headers: HeaderMap,
    axum::Form(form): axum::Form<FormData>,
) -> Response {
    if !anon_csrf_ok(&web, &headers, &form) {
        return forbidden_csrf(&web.ui);
    }
    let token = form.get("token").unwrap_or("");
    let result = web
        .auth
        .finish_setup(
            token,
            form.get("credential").unwrap_or(""),
            form.get("name").unwrap_or(""),
        )
        .await;
    let user = match result {
        Ok((user, _)) => user,
        Err(AuthError::NotFound) => return setup_invalid(&web),
        Err(e) => {
            let Some(msg) = invalid_text(&e) else {
                return server_error(&web, e.into_anyhow());
            };
            return match web.auth.setup_user(token).await {
                Ok(Some(u)) => setup_form(
                    &web,
                    &headers,
                    StatusCode::BAD_REQUEST,
                    &u,
                    token,
                    Some(msg),
                ),
                Ok(None) => setup_invalid(&web),
                Err(e) => server_error(&web, e),
            };
        }
    };
    // The signed-in session's first page: the backup step (D008), or with
    // the rule off the passkeys page, where recovery codes are made.
    let page = if web.auth.backup_step_on() {
        see_other("/account/backup/")
    } else {
        see_other("/account/passkeys/")
    };
    let ip = web.auth.client_ip(&client);
    match web
        .auth
        .start_session(
            user.id,
            Stage::Full,
            SignedBy::Passkey,
            ip.as_deref(),
            &client.user_agent,
        )
        .await
    {
        Ok(t) => {
            let mut cookies = vec![web.auth.session_cookie(&t)];
            cookies.extend(
                crate::web::device_cookie(&web.auth, &user, "passkey", &client, &headers).await,
            );
            with_cookies(page, cookies)
        }
        Err(e) => server_error(&web, e),
    }
}

// ----- recovery codes -------------------------------------------------------------------

fn recover_form(
    web: &Web,
    headers: &HeaderMap,
    status: StatusCode,
    email: &str,
    error: Option<&str>,
) -> Response {
    let (csrf, set) = anon_csrf(web, headers);
    let r = web.ui.page(
        status,
        "engine/recover.html",
        context! { title => "recovery-sign-in", csrf, email, error },
    );
    with_cookies(r, set)
}

async fn recover_page(State(web): State<Web>, headers: HeaderMap) -> Response {
    recover_form(&web, &headers, StatusCode::OK, "", None)
}

/// `POST /account/recover/`: sign in with the address and one recovery
/// code, then land on the passkeys page to register a new one.
async fn recover_post(
    State(web): State<Web>,
    client: Client,
    headers: HeaderMap,
    axum::Form(form): axum::Form<FormData>,
) -> Response {
    if !anon_csrf_ok(&web, &headers, &form) {
        return forbidden_csrf(&web.ui);
    }
    let email = form.get("email").unwrap_or("").trim().to_string();
    let ip = web.auth.client_ip(&client);
    let (status, error) = match web
        .auth
        .recovery_login(&email, form.get("code").unwrap_or(""), ip.as_deref())
        .await
    {
        Ok(LoginResult::Ok(user)) => {
            return signed_in(
                &web,
                &client,
                &headers,
                ("recovery", SignedBy::Passkey),
                &user,
                RECOVERED,
            )
            .await;
        }
        Ok(LoginResult::Limited) => (StatusCode::TOO_MANY_REQUESTS, "login-limited"),
        Ok(LoginResult::Unverified(_)) | Ok(LoginResult::Invalid) => {
            (StatusCode::UNAUTHORIZED, "recovery-invalid")
        }
        Err(e) => return server_error(&web, e),
    };
    recover_form(&web, &headers, status, &email, Some(error))
}

// ----- fresh credential checks (g2a) --------------------------------------------------

/// `GET /account/recheck/?next=`: prove a credential again (a passkey, or
/// one recovery code) before publishing or a role or security change.
async fn recheck_page(
    State(web): State<Web>,
    headers: HeaderMap,
    Query(q): Query<NextQuery>,
) -> Response {
    let Some(s) = web.auth.signed_in(&headers).await else {
        return see_other("/account/login/");
    };
    let next = safe_next(q.next.as_deref(), &web.home);
    // Reached from the admin's boosted (htmx) forms: the passkey script
    // loads only on a full page, so navigate for real.
    if headers.contains_key("hx-request") {
        let mut r = StatusCode::OK.into_response();
        let to = format!(
            "/account/recheck/?next={}",
            engine_core::web::url_encode(&next)
        );
        if let Ok(v) = header::HeaderValue::from_str(&to) {
            r.headers_mut().insert("hx-redirect", v);
        }
        return r;
    }
    recheck_view(&web, &s, StatusCode::OK, &next, None).await
}

async fn recheck_view(
    web: &Web,
    s: &crate::Session,
    status: StatusCode,
    next: &str,
    error: Option<&str>,
) -> Response {
    let codes = match web.auth.recovery_codes_left(s.user.id).await {
        Ok(n) => n > 0,
        Err(e) => return server_error(web, e),
    };
    web.ui.page(
        status,
        "engine/recheck.html",
        context! {
            title => "recheck-title", csrf => s.csrf, next, error,
            passkeys => s.user.passkeys > 0, codes,
        },
    )
}

/// `POST /account/recheck/`: `credential` (a passkey answering a
/// `confirm` challenge) or `code`; on success, on to `next`.
async fn recheck_post(
    State(web): State<Web>,
    client: Client,
    headers: HeaderMap,
    axum::Form(form): axum::Form<FormData>,
) -> Response {
    let Some(s) = web.auth.signed_in(&headers).await else {
        return see_other("/account/login/");
    };
    if !csrf_ok(&s, &headers, &form) {
        return forbidden_csrf(&web.ui);
    }
    let next = safe_next(form.get("next"), &web.home);
    let ip = web.auth.client_ip(&client);
    let proof = match (
        form.get("credential").filter(|c| !c.is_empty()),
        form.get("code"),
    ) {
        (Some(c), _) => crate::Proof::Passkey(c),
        (None, Some(code)) => crate::Proof::Code(code),
        (None, None) => return (StatusCode::BAD_REQUEST, "Nothing to check\n").into_response(),
    };
    match web.auth.recheck(&s, proof, ip.as_deref()).await {
        Ok(true) => see_other(&next),
        Ok(false) => {
            recheck_view(
                &web,
                &s,
                StatusCode::BAD_REQUEST,
                &next,
                Some("recheck-invalid"),
            )
            .await
        }
        Err(e) => server_error(&web, e),
    }
}
