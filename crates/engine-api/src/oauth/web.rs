//! The `oauth` feature's addresses: `/_engine/oauth/authorize` (people),
//! `/_engine/oauth/token` and `/_engine/oauth/revoke` (apps), and the
//! metadata at `/.well-known/oauth-authorization-server` (RFC 8414).
//!
//! No CORS headers, as in the rest of the API: apps that run in another
//! site's page can't use these.

use std::sync::Arc;

use axum::extract::rejection::FormRejection;
use axum::extract::{DefaultBodyLimit, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Form, Router};
use base64::Engine as _;
use engine_auth::Session;
use engine_auth::web::{
    Client, FormData, Ui, allow_form_action, csrf_ok, forbidden_csrf, same_origin, see_other,
    stage_url, url_encode,
};
use engine_content::Store;
use engine_core::limit::Limiter;
use engine_lifecycle::Actor;
use minijinja::{Value, context};
use serde_json::json;

use super::{App, BAD_TARGET, Issued, OAuth, Refused, Request, uri};
use crate::tokens::Scope;

pub const AUTHORIZE: &str = "/_engine/oauth/authorize";
pub const TOKEN: &str = "/_engine/oauth/token";
pub const REVOKE: &str = "/_engine/oauth/revoke";
pub const METADATA: &str = "/.well-known/oauth-authorization-server";

/// What an authorisation request may say. Others are ignored, as the draft
/// asks (3.1).
const ASKED: [&str; 8] = [
    "response_type",
    "client_id",
    "redirect_uri",
    "scope",
    "state",
    "code_challenge",
    "code_challenge_method",
    "resource",
];
/// The longest path sign-in brings people back to (`safe_path`).
const MAX_PATH: usize = 2000;

struct Inner {
    oauth: OAuth,
    ui: Arc<Ui>,
    store: Store,
    requests: Limiter,
    bad: Limiter,
}

#[derive(Clone)]
pub struct Web {
    inner: Arc<Inner>,
}

impl Web {
    /// `store`: whose types the scopes name.
    pub fn new(oauth: OAuth, ui: Arc<Ui>, store: Store) -> Self {
        let cfg = oauth.config();
        let requests = Limiter::per_minute(cfg.requests_per_minute);
        let bad = Limiter::per_minute(cfg.bad_requests_per_minute);
        Web {
            inner: Arc::new(Inner {
                oauth,
                ui,
                store,
                requests,
                bad,
            }),
        }
    }
}

/// Where people consent.
pub fn people(web: Web) -> Router {
    Router::new()
        .route(AUTHORIZE, get(ask).post(answer))
        .layer(DefaultBodyLimit::max(16 * 1024))
        .with_state(web)
}

/// What apps call.
pub fn apps(web: Web) -> Router {
    Router::new()
        .route(TOKEN, post(token))
        .route(REVOKE, post(revoke))
        .route(METADATA, get(metadata))
        .layer(DefaultBodyLimit::max(16 * 1024))
        .with_state(web)
}

fn net(client: &Client) -> String {
    client.net().unwrap_or_else(|| "unknown".into())
}

/// A scope in words: a message and the type it is about.
pub fn in_words(s: &Scope, store: &Store) -> Value {
    let label = s.type_name.as_ref().map(|t| {
        store
            .registry()
            .types()
            .find(|d| d.name == *t)
            .map_or_else(|| t.clone(), |d| d.label.clone())
    });
    let key = match (s.write, &label) {
        (false, None) => "oauth-scope-read",
        (true, None) => "oauth-scope-write",
        (false, Some(_)) => "oauth-scope-read-type",
        (true, Some(_)) => "oauth-scope-write-type",
    };
    context! { key, label, value => s.to_string() }
}

/// The scopes of a request, or `None` for one that is not a scope here.
fn scopes_of(list: &str, store: &Store) -> Option<Vec<Scope>> {
    let mut out: Vec<Scope> = Vec::new();
    for word in list.split(' ').filter(|w| !w.is_empty()) {
        let s = Scope::parse(word)?;
        let known = s
            .type_name
            .as_ref()
            .is_none_or(|t| store.registry().types().any(|d| d.name == *t));
        if !known {
            return None;
        }
        if !out.contains(&s) {
            out.push(s);
        }
    }
    (!out.is_empty()).then_some(out)
}

// ----- people -----------------------------------------------------------------------

/// Why a request can't be put to the account.
enum Unfit {
    /// The app or the address is not known: say so here, and never go there.
    Here(&'static str),
    /// The app's own mistake: the answer that tells it so.
    Back(String),
    Failed(anyhow::Error),
}

/// The app's address with an answer, always naming who answers (RFC 9207).
fn reply(web: &Web, to: &str, state: Option<&str>, params: &[(&str, &str)]) -> String {
    let mut all = params.to_vec();
    all.extend(state.map(|s| ("state", s)));
    all.push(("iss", web.inner.oauth.issuer()));
    uri::with_params(to, &all)
}

/// The one value of a parameter; empty counts as absent, two are an error.
fn one<'a>(q: &'a FormData, name: &str) -> Result<Option<&'a str>, ()> {
    let mut v = q.all(name).into_iter().filter(|v| !v.is_empty());
    match (v.next(), v.next()) {
        (_, Some(_)) => Err(()),
        (v, None) => Ok(v),
    }
}

/// This request's address, with only what [`ASKED`] names.
fn address_of(q: &FormData) -> String {
    let mut to = AUTHORIZE.to_string();
    let mut sep = '?';
    for (k, v) in &q.0 {
        if ASKED.contains(&k.as_str()) && !v.is_empty() {
            to.push_str(&format!("{sep}{k}={}", url_encode(v)));
            sep = '&';
        }
    }
    to
}

async fn check(web: &Web, q: &FormData) -> Result<Request, Unfit> {
    let i = &web.inner;
    let Ok(Some(id)) = one(q, "client_id") else {
        return Err(Unfit::Here("oauth-unknown-app"));
    };
    let app = match i.oauth.app_by_client_id(id).await {
        Ok(Some(a)) => a,
        Ok(None) => return Err(Unfit::Here("oauth-unknown-app")),
        Err(e) => return Err(Unfit::Failed(e)),
    };
    let to = match (one(q, "redirect_uri"), app.redirect_uris()) {
        (Ok(Some(u)), known) if known.iter().any(|k| uri::matches(k, u)) => u.to_string(),
        (Ok(None), [only]) => only.clone(),
        _ => return Err(Unfit::Here("oauth-wrong-address")),
    };
    // From here on the address is the app's own.
    let state = one(q, "state");
    let back = |error: &str, why: &str| {
        let params = [("error", error), ("error_description", why)];
        Unfit::Back(reply(web, &to, state.unwrap_or(None), &params))
    };
    // `resource` alone may be repeated (RFC 8707).
    if ASKED.iter().any(|k| *k != "resource" && one(q, k).is_err()) {
        return Err(back("invalid_request", "A parameter is given twice"));
    }
    let get = |name| one(q, name).unwrap_or(None);
    match get("response_type") {
        Some("code") => {}
        None => return Err(back("invalid_request", "response_type is missing")),
        Some(_) => {
            return Err(back(
                "unsupported_response_type",
                "Only response_type=code is supported",
            ));
        }
    }
    let challenge = match (get("code_challenge"), get("code_challenge_method")) {
        // The base64url of a SHA-256.
        (Some(c), Some("S256"))
            if c.len() == 43
                && c.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') =>
        {
            c.to_string()
        }
        _ => {
            return Err(back(
                "invalid_request",
                "PKCE is required: code_challenge with code_challenge_method=S256",
            ));
        }
    };
    if !q
        .all("resource")
        .iter()
        .all(|r| r.is_empty() || i.oauth.is_ours(r))
    {
        return Err(back(
            "invalid_target",
            "This server gives tokens for its own site only",
        ));
    }
    let scopes = match get("scope") {
        None => app.scopes().to_vec(),
        Some(list) => scopes_of(list, &i.store)
            .filter(|l| l.iter().all(|s| app.may_ask(s)))
            .ok_or_else(|| {
                back(
                    "invalid_scope",
                    "The scope is unknown or more than this app may ask for",
                )
            })?,
    };
    if address_of(q).len() > MAX_PATH {
        return Err(back("invalid_request", "The request is too long"));
    }
    Ok(Request {
        redirect_uri: to.clone(),
        state: get("state").map(str::to_string),
        app,
        scopes,
        challenge,
    })
}

fn message(web: &Web, status: StatusCode, text: &str, link: Option<(&str, &str)>) -> Response {
    let link = link.map(|(url, label)| context! { url, label });
    web.inner.ui.page(
        status,
        "engine/message.html",
        context! { title => "oauth-title", message => text, link },
    )
}

fn failed(web: &Web, e: anyhow::Error) -> Response {
    eprintln!("oauth: {e:#}");
    let down = engine_db::health::is_unavailable_any(&e);
    let status = match down {
        true => StatusCode::SERVICE_UNAVAILABLE,
        false => StatusCode::INTERNAL_SERVER_ERROR,
    };
    message(web, status, "oauth-failed", None)
}

/// On to the app. A policy can't name `[::1]` (see [`uri::form_source`]), so
/// there a page moves on by itself.
fn go(web: &Web, to: &str) -> Response {
    if uri::form_source(to).is_some() {
        return see_other(to);
    }
    let mut r = message(web, StatusCode::OK, "oauth-going", Some((to, "oauth-go")));
    if let Ok(v) = HeaderValue::from_str(&format!("0; url={to}")) {
        r.headers_mut().insert(header::REFRESH, v);
    }
    r
}

fn limited(web: &Web, client: &Client) -> Option<Response> {
    let wait = web
        .inner
        .requests
        .hit(&format!("ask:{}", net(client)))
        .err()?;
    let mut r = message(web, StatusCode::TOO_MANY_REQUESTS, "oauth-limited", None);
    r.headers_mut().insert(header::RETRY_AFTER, wait.into());
    Some(r)
}

/// `GET /_engine/oauth/authorize`: the consent page, or the way there
/// (sign-in, a passkey check).
async fn ask(
    State(web): State<Web>,
    client: Client,
    headers: HeaderMap,
    Query(q): Query<FormData>,
) -> Response {
    if let Some(r) = limited(&web, &client) {
        return r;
    }
    let auth = web.inner.oauth.auth();
    let session = match auth.try_session_from(&headers).await {
        Ok(s) => s,
        Err(e) => return failed(&web, e),
    };
    let r = match check(&web, &q).await {
        Ok(r) => r,
        Err(Unfit::Here(key)) => return message(&web, StatusCode::BAD_REQUEST, key, None),
        Err(Unfit::Failed(e)) => return failed(&web, e),
        // Nobody is sent on before signing in (draft 7.13.2), and signing in
        // for a request that can't work helps nobody: a link, by choice.
        Err(Unfit::Back(to)) => {
            return match session {
                Some(s) if s.is_full() => go(&web, &to),
                _ => {
                    let link = Some((to.as_str(), "oauth-back"));
                    message(&web, StatusCode::BAD_REQUEST, "oauth-bad-request", link)
                }
            };
        }
    };
    let here = address_of(&q);
    let next = url_encode(&here);
    match session {
        None => see_other(&format!("/account/login/?next={next}")),
        Some(s) if !s.is_full() => see_other(&stage_url(s.stage, &here)),
        Some(s) if !OAuth::may_consent(&s) => see_other(&format!("/account/recheck/?next={next}")),
        Some(s) => consent_page(&web, &s, &r, &q),
    }
}

fn consent_page(web: &Web, s: &Session, r: &Request, q: &FormData) -> Response {
    let fields: Vec<_> =
        q.0.iter()
            .filter(|(k, v)| ASKED.contains(&k.as_str()) && !v.is_empty())
            .map(|(k, v)| context! { name => k, value => v })
            .collect();
    let scopes: Vec<_> = r
        .scopes
        .iter()
        .map(|x| in_words(x, &web.inner.store))
        .collect();
    let mut page = web.inner.ui.page(
        StatusCode::OK,
        "engine/oauth_consent.html",
        context! {
            title => "oauth-title", csrf => s.csrf, action => AUTHORIZE, fields, scopes,
            app => r.app.name, host => uri::shown(&r.redirect_uri), account => s.user.email,
        },
    );
    // The CSRF token stands next to what the request said: never compressed,
    // or the length would give the token away (BREACH).
    page.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(engine_core::serve::PRIVATE),
    );
    // The form's answer leads to this one address, which browsers check
    // against the policy of the page that held the form.
    let to: Vec<String> = uri::form_source(&r.redirect_uri).into_iter().collect();
    allow_form_action(page, &to)
}

/// `POST /_engine/oauth/authorize`: the request again, checked again, and
/// `decision` (`allow`; anything else is no).
async fn answer(
    State(web): State<Web>,
    client: Client,
    headers: HeaderMap,
    form: Result<Form<FormData>, FormRejection>,
) -> Response {
    if let Some(r) = limited(&web, &client) {
        return r;
    }
    let Ok(Form(form)) = form else {
        return message(&web, StatusCode::BAD_REQUEST, "oauth-bad-request", None);
    };
    if !same_origin(&headers) {
        return forbidden_csrf(&web.inner.ui);
    }
    let auth = web.inner.oauth.auth();
    let here = address_of(&form);
    let s = match auth.try_session_from(&headers).await {
        Ok(Some(s)) if s.is_full() => s,
        Ok(_) if here.len() <= MAX_PATH => return see_other(&here),
        Ok(_) => return message(&web, StatusCode::BAD_REQUEST, "oauth-bad-request", None),
        Err(e) => return failed(&web, e),
    };
    if !csrf_ok(&s, &headers, &form) {
        return forbidden_csrf(&web.inner.ui);
    }
    let r = match check(&web, &form).await {
        Ok(r) => r,
        Err(Unfit::Here(key)) => return message(&web, StatusCode::BAD_REQUEST, key, None),
        Err(Unfit::Failed(e)) => return failed(&web, e),
        Err(Unfit::Back(to)) => return go(&web, &to),
    };
    let state = r.state.as_deref();
    if form.get("decision") != Some("allow") {
        let params = [
            ("error", "access_denied"),
            ("error_description", "The account said no"),
        ];
        return go(&web, &reply(&web, &r.redirect_uri, state, &params));
    }
    // The passkey check may have aged out while the page was open.
    if !OAuth::may_consent(&s) {
        return see_other(&here);
    }
    let id = engine_content::lifecycle::request_id(
        headers.get("x-request-id").and_then(|v| v.to_str().ok()),
    );
    let actor = Actor::admin(&s.user.email, id);
    match web.inner.oauth.consent(&s, &r, &actor).await {
        Ok(Some(code)) => go(
            &web,
            &reply(&web, &r.redirect_uri, state, &[("code", &code)]),
        ),
        // The session ended meanwhile.
        Ok(None) => see_other(&here),
        Err(e) => failed(&web, e),
    }
}

// ----- apps -------------------------------------------------------------------------

fn json_answer(status: StatusCode, body: &serde_json::Value) -> Response {
    let mut r = crate::web::json_response(status, body);
    r.headers_mut()
        .insert(header::PRAGMA, HeaderValue::from_static("no-cache"));
    r
}

/// An error answer (draft 3.2.4). `basic`: the app used the `Authorization`
/// header, which is then answered in kind.
fn refuse(web: &Web, client: &Client, why: Refused, basic: bool) -> Response {
    let (error, text) = match why {
        Refused::Error(e, t) => (e, t),
        Refused::Failed(e) => {
            eprintln!("oauth: {e:#}");
            let down = engine_db::health::is_unavailable_any(&e);
            let (status, error) = match down {
                true => (StatusCode::SERVICE_UNAVAILABLE, "temporarily_unavailable"),
                false => (StatusCode::INTERNAL_SERVER_ERROR, "server_error"),
            };
            let mut r = json_answer(status, &json!({ "error": error }));
            if down {
                r.headers_mut().insert(header::RETRY_AFTER, 30.into());
            }
            return r;
        }
    };
    if matches!(error, "invalid_client" | "invalid_grant")
        && let Err(wait) = web.inner.bad.hit(&net(client))
    {
        return too_many(wait);
    }
    let status = match error {
        "invalid_client" => StatusCode::UNAUTHORIZED,
        _ => StatusCode::BAD_REQUEST,
    };
    let body = json!({ "error": error, "error_description": text });
    let mut r = json_answer(status, &body);
    if error == "invalid_client" && basic {
        r.headers_mut().insert(
            header::WWW_AUTHENTICATE,
            HeaderValue::from_static("Basic realm=\"oauth\""),
        );
    }
    r
}

fn too_many(wait: u64) -> Response {
    let body = json!({
        "error": "temporarily_unavailable",
        "error_description": "Too many requests; wait and try again",
    });
    let mut r = json_answer(StatusCode::TOO_MANY_REQUESTS, &body);
    r.headers_mut().insert(header::RETRY_AFTER, wait.into());
    r
}

const TWICE: Refused = Refused::Error("invalid_request", "A parameter is given twice");
const NOT_A_FORM: Refused = Refused::Error(
    "invalid_request",
    "Send application/x-www-form-urlencoded, at most 16 KB",
);
const BAD_CLIENT: Refused = Refused::Error("invalid_client", "The app or its secret is wrong");

/// The `Authorization: Basic` id and secret, each form-encoded (2.4.1).
fn basic(headers: &HeaderMap) -> Option<(String, String)> {
    let v = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let (scheme, v) = v.split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("basic") {
        return None;
    }
    let raw = base64::engine::general_purpose::STANDARD
        .decode(v.trim())
        .ok()?;
    let text = String::from_utf8(raw).ok()?;
    let (id, secret) = text.split_once(':')?;
    let plain = |s: &str| engine_core::web::percent_decode(&s.replace('+', " "));
    Some((plain(id), plain(secret)))
}

/// Which app asks, proved by its secret if it has one.
async fn which_app(web: &Web, headers: &HeaderMap, form: &FormData) -> Result<App, Refused> {
    let (id, secret) = match (one(form, "client_id"), one(form, "client_secret")) {
        (Ok(i), Ok(s)) => (i, s),
        _ => return Err(TWICE),
    };
    let (id, secret) = if headers.contains_key(header::AUTHORIZATION) {
        let (i, s) = basic(headers).ok_or(BAD_CLIENT)?;
        if secret.is_some() || id.is_some_and(|x| x != i) {
            return Err(Refused::Error(
                "invalid_request",
                "Name the app and its secret in one way only",
            ));
        }
        (i, Some(s))
    } else {
        let id = id.ok_or(Refused::Error("invalid_client", "client_id is missing"))?;
        (id.to_string(), secret.map(str::to_string))
    };
    web.inner
        .oauth
        .app_by_client_id(&id)
        .await?
        .filter(|a| a.proves(secret.as_deref()))
        .ok_or(BAD_CLIENT)
}

async fn grant(web: &Web, headers: &HeaderMap, form: &FormData) -> Result<Issued, Refused> {
    let o = &web.inner.oauth;
    let app = which_app(web, headers, form).await?;
    let get = |name| one(form, name).map_err(|()| TWICE);
    if !form
        .all("resource")
        .iter()
        .all(|r| r.is_empty() || o.is_ours(r))
    {
        return Err(BAD_TARGET);
    }
    match get("grant_type")? {
        Some("authorization_code") => {
            let (Some(code), Some(verifier)) = (get("code")?, get("code_verifier")?) else {
                return Err(Refused::Error(
                    "invalid_request",
                    "code and code_verifier are required",
                ));
            };
            // Gone from OAuth 2.1; apps written for 2.0 still send it, and
            // then it has to be right (10.2).
            o.exchange(&app, code, verifier, get("redirect_uri")?).await
        }
        Some("refresh_token") => {
            let token = get("refresh_token")?.ok_or(Refused::Error(
                "invalid_request",
                "refresh_token is missing",
            ))?;
            let scopes = match get("scope")? {
                None => None,
                Some(list) => {
                    let bad = Refused::Error("invalid_scope", "The scope is unknown");
                    Some(scopes_of(list, &web.inner.store).ok_or(bad)?)
                }
            };
            o.refresh(&app, token, scopes).await
        }
        Some(_) => Err(Refused::Error(
            "unsupported_grant_type",
            "Only authorization_code and refresh_token are supported",
        )),
        None => Err(Refused::Error("invalid_request", "grant_type is missing")),
    }
}

/// `POST /_engine/oauth/token`.
async fn token(
    State(web): State<Web>,
    client: Client,
    headers: HeaderMap,
    form: Result<Form<FormData>, FormRejection>,
) -> Response {
    if let Err(wait) = web.inner.requests.hit(&format!("token:{}", net(&client))) {
        return too_many(wait);
    }
    let done = match form {
        Ok(Form(form)) => grant(&web, &headers, &form).await,
        Err(_) => Err(NOT_A_FORM),
    };
    match done {
        Ok(i) => {
            let scope: Vec<String> = i.scopes.iter().map(ToString::to_string).collect();
            let body = json!({
                "access_token": i.access, "token_type": "Bearer", "expires_in": i.expires_in,
                "refresh_token": i.refresh, "scope": scope.join(" "),
            });
            json_answer(StatusCode::OK, &body)
        }
        Err(e) => refuse(
            &web,
            &client,
            e,
            headers.contains_key(header::AUTHORIZATION),
        ),
    }
}

/// `POST /_engine/oauth/revoke` (RFC 7009).
async fn revoke(
    State(web): State<Web>,
    client: Client,
    headers: HeaderMap,
    form: Result<Form<FormData>, FormRejection>,
) -> Response {
    if let Err(wait) = web.inner.requests.hit(&format!("revoke:{}", net(&client))) {
        return too_many(wait);
    }
    let done = async {
        let Form(form) = form.map_err(|_| NOT_A_FORM)?;
        let app = which_app(&web, &headers, &form).await?;
        let token = one(&form, "token").map_err(|()| TWICE)?;
        let token = token.ok_or(Refused::Error("invalid_request", "token is missing"))?;
        web.inner.oauth.revoke(&app, token).await
    };
    match done.await {
        Ok(()) => json_answer(StatusCode::OK, &json!({})),
        Err(e) => refuse(
            &web,
            &client,
            e,
            headers.contains_key(header::AUTHORIZATION),
        ),
    }
}

/// `GET /.well-known/oauth-authorization-server`. The same for everyone, so
/// it names no content types.
async fn metadata(State(web): State<Web>) -> Response {
    let iss = web.inner.oauth.issuer();
    let at = |path: &str| format!("{iss}{path}");
    let methods = ["none", "client_secret_basic", "client_secret_post"];
    let body = json!({
        "issuer": iss,
        "authorization_endpoint": at(AUTHORIZE),
        "token_endpoint": at(TOKEN),
        "revocation_endpoint": at(REVOKE),
        "scopes_supported": ["read", "write"],
        "response_types_supported": ["code"],
        "response_modes_supported": ["query"],
        "grant_types_supported": ["authorization_code", "refresh_token"],
        "token_endpoint_auth_methods_supported": methods,
        "revocation_endpoint_auth_methods_supported": methods,
        "code_challenge_methods_supported": ["S256"],
        "authorization_response_iss_parameter_supported": true,
    });
    let mut r = crate::web::json_response(StatusCode::OK, &body);
    r.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("public, max-age=300"),
    );
    r.into_response()
}
