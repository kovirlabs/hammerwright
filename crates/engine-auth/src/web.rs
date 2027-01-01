//! HTTP side of accounts: cookies, CSRF, client addresses, the engine's own
//! HTML pages ([`Ui`]) and the routes under `/account/`:
//!
//! | Route | Does |
//! | --- | --- |
//! | `GET/POST /account/login/` | sign in (email + password) |
//! | `GET/POST /account/totp/` | second step when two-factor sign-in is on |
//! | `GET/POST /account/passkey-step/` | second step of a privileged account's provider sign-in |
//! | `POST /account/logout/` | sign out |
//! | `GET/POST /account/reset/` | ask for a password-reset link |
//! | `GET/POST /account/reset/confirm/?token=` | set a new password |
//! | `GET /_engine/ui/<file>` | bundled CSS/JS for these pages and the admin |
//!
//! CSRF: every form carries `_csrf`. Signed-in forms use the session's
//! token; signed-out forms (sign-in, reset) use a double-submit cookie.
//! Every POST is also refused when its `Origin` header names another host.

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::Router;
use axum::body::Bytes;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use engine_core::precompress::{Encoding, MIN_BYTES};
use engine_core::serve::accepted_encodings;
use include_dir::{Dir, include_dir};
use minijinja::{AutoEscape, Environment, Value, context};
use serde::Deserialize;

use crate::accounts::{LoginResult, Session, SignedBy, Stage};
use crate::{Auth, AuthError, Registered, secret};

#[path = "email_web.rs"]
mod email_web;
#[path = "passkey_web.rs"]
mod passkey_web;
#[path = "provider_web.rs"]
mod provider_web;
#[cfg(any(feature = "oidc", feature = "saml"))]
pub(crate) use provider_web::begin_provider_session;

/// Templates of the sign-in pages and the shared layout.
pub static TEMPLATES: Dir<'static> = include_dir!("$CARGO_MANIFEST_DIR/templates");

/// `s` (a stored time) in the request's language and zone, the zone
/// named; anything that is not a time is returned as it is.
fn local_time(s: &str) -> String {
    let r = engine_core::i18n::current_or_builtin();
    let Some(w) = engine_core::i18n::format::parse_when(s) else {
        return s.to_string();
    };
    let zone = r
        .time_zone
        .as_deref()
        .and_then(|z| engine_core::i18n::format::zone(z).ok())
        .unwrap_or_else(|| r.i18n.locales.time_zone().1.clone());
    let data = r.i18n.catalog(&r.tag).data;
    engine_core::i18n::format::datetime(data, &w, &zone, "medium", true)
}

/// URL prefix of engine UI assets.
pub const ASSETS: &str = "/_engine/ui/";

/// A file served under [`ASSETS`].
#[derive(Debug, Clone, Copy)]
pub struct UiAsset {
    pub name: &'static str,
    pub body: &'static [u8],
    pub content_type: &'static str,
}

/// A [`UiAsset`] with its Brotli and gzip copies. A copy is made once, when
/// a browser first asks for it, and kept: nothing is compressed per request,
/// and files nobody opens (the visual editor's) cost no memory.
struct Served {
    asset: UiAsset,
    copies: [tokio::sync::OnceCell<Option<Bytes>>; Encoding::ALL.len()],
}

impl Served {
    /// The smallest copy the request accepts; `None`: the file as it is.
    async fn copy(&self, headers: &HeaderMap) -> Option<(Encoding, Bytes)> {
        let body = self.asset.body;
        if body.len() < MIN_BYTES {
            return None;
        }
        for e in accepted_encodings(headers) {
            let i = Encoding::ALL.iter().position(|a| *a == e)?;
            // Off the request threads: the editor's script takes a while.
            let copy = self.copies[i]
                .get_or_init(|| async move {
                    tokio::task::spawn_blocking(move || Bytes::from(e.encode(body)))
                        .await
                        .ok()
                        .filter(|c| c.len() < body.len())
                })
                .await;
            if let Some(c) = copy {
                return Some((e, c.clone()));
            }
        }
        None
    }
}

/// The engine's own pages: a minijinja environment over embedded template
/// folders (later folders override earlier ones) plus the assets they use.
pub struct Ui {
    env: Environment<'static>,
    assets: Vec<Served>,
    site_name: String,
}

fn tagbrush() -> UiAsset {
    let a = *engine_core::ui::TAGBRUSH_CSS;
    UiAsset {
        name: a.path.rsplit('/').next().unwrap_or("tagbrush.css"),
        body: a.body,
        content_type: "text/css; charset=utf-8",
    }
}

include!(concat!(env!("OUT_DIR"), "/kit_asset.rs"));

/// The component kit (phone first, D005): `assets/kit.css`, with the
/// partials in `templates/engine/kit/`. Every engine page loads it after
/// TagBrush.
pub const KIT_CSS: UiAsset = UiAsset {
    name: KIT_CSS_NAME,
    body: include_bytes!("../assets/kit.css"),
    content_type: "text/css; charset=utf-8",
};

fn tagaction() -> UiAsset {
    let a = *engine_core::ui::TAGACTION_JS;
    UiAsset {
        name: a.path.rsplit('/').next().unwrap_or("tagaction.js"),
        body: a.body,
        content_type: "text/javascript; charset=utf-8",
    }
}

impl Ui {
    /// `extra`: more template folders (the admin's), searched first.
    pub fn new(site_name: &str, extra: &[&'static Dir<'static>], assets: &[UiAsset]) -> Self {
        let mut env = Environment::new();
        env.set_auto_escape_callback(|_| AutoEscape::Html);
        env.set_formatter(|out, state, value| {
            if value.is_none() || value.is_undefined() {
                return Ok(());
            }
            let err = |_| minijinja::Error::new(minijinja::ErrorKind::WriteFailure, "format");
            if !matches!(state.auto_escape(), AutoEscape::None) && !value.is_safe() {
                let s = value
                    .as_str()
                    .map(str::to_string)
                    .unwrap_or_else(|| value.to_string());
                engine_core::templates::escape_html(&s, out).map_err(err)
            } else {
                write!(out, "{value}").map_err(err)
            }
        });
        env.set_trim_blocks(true);
        env.set_lstrip_blocks(true);
        env.set_undefined_behavior(minijinja::UndefinedBehavior::Chainable);
        let dirs: Vec<&'static Dir<'static>> = extra.iter().copied().chain([&TEMPLATES]).collect();
        env.set_loader(move |name| {
            if engine_core::templates::validate_template_name(name).is_err() {
                return Ok(None);
            }
            Ok(dirs
                .iter()
                .find_map(|d| d.get_file(name))
                .and_then(|f| f.contents_utf8())
                .map(str::to_string))
        });
        // The engine's text in the request's language (DECISIONS.md,
        // "Internationalisation"): `t()`, the formatting filters, and the
        // page's `lang` and `dir`.
        engine_core::i18n::register(&mut env, engine_core::i18n::Source::Request);
        env.add_function("page_lang", || -> String {
            engine_core::i18n::current_or_builtin().tag.to_string()
        });
        env.add_function("page_dir", || -> &'static str {
            let r = engine_core::i18n::current_or_builtin();
            if engine_core::i18n::data::is_rtl(&r.tag) {
                "rtl"
            } else {
                "ltr"
            }
        });
        // A time in the reader's zone (their account's or browser's choice,
        // else the site's), in their language, with the zone named:
        // `Nov 30, 2026, 10:00 AM UTC`. Stored times are UTC.
        env.add_filter("date", |s: String| -> String { local_time(&s) });
        // The same time as a `<time>` element, kept as the server wrote it:
        // TagAction would otherwise rewrite it in the browser's language and
        // zone, whatever language the reader chose (DECISIONS.md,
        // "Engine times are formatted on the server").
        env.add_filter("time", |v: Value| -> Value {
            let Some(s) = v
                .as_str()
                .map(str::to_string)
                .or_else(|| (!v.is_none() && !v.is_undefined()).then(|| v.to_string()))
            else {
                return Value::from("");
            };
            let mut out = String::with_capacity(96);
            out.push_str("<time datetime=\"");
            let _ = engine_core::templates::escape_html(&s, &mut out);
            out.push_str("\" data-tagaction=\"off\">");
            let _ = engine_core::templates::escape_html(&local_time(&s), &mut out);
            out.push_str("</time>");
            Value::from_safe_string(out)
        });
        let mut all = vec![tagbrush(), tagaction(), KIT_CSS];
        all.extend_from_slice(assets);
        all.push(UiAsset {
            name: "passkey.mjs",
            body: passkey_web::SCRIPT.as_bytes(),
            content_type: "text/javascript; charset=utf-8",
        });
        let css = format!("{ASSETS}{}", all[0].name);
        let js = format!("{ASSETS}{}", all[1].name);
        let kit = format!("{ASSETS}{}", all[2].name);
        // Classic scripts every page loads; `.mjs` modules are loaded only
        // by the page that needs them (the visual editor).
        let extra_js: Vec<String> = all[3..]
            .iter()
            .filter(|a| a.content_type.starts_with("text/javascript") && !a.name.ends_with(".mjs"))
            .map(|a| format!("{ASSETS}{}", a.name))
            .collect();
        env.add_global(
            "ui",
            context! { css => css, kit => kit, js => js, extra_js => extra_js },
        );
        env.add_global("site_name", site_name.to_string());
        Ui {
            env,
            assets: all
                .into_iter()
                .map(|asset| Served {
                    asset,
                    copies: Default::default(),
                })
                .collect(),
            site_name: site_name.to_string(),
        }
    }

    pub fn site_name(&self) -> &str {
        &self.site_name
    }

    pub fn env(&self) -> &Environment<'static> {
        &self.env
    }

    /// Render a template.
    pub fn render(&self, name: &str, ctx: Value) -> Result<String, minijinja::Error> {
        self.env.get_template(name).and_then(|t| t.render(ctx))
    }

    /// A full page response with the engine UI's security headers. A
    /// template failure becomes a plain 500 (and is logged).
    /// A `503` says when to try again (`Retry-After: 30`), and so does a
    /// template whose functions found the database unavailable.
    pub fn page(&self, status: StatusCode, name: &str, ctx: Value) -> Response {
        match self.render(name, ctx) {
            Ok(html) => {
                let mut r = html_response(status, html);
                if status == StatusCode::SERVICE_UNAVAILABLE {
                    r.headers_mut()
                        .entry(axum::http::header::RETRY_AFTER)
                        .or_insert(axum::http::HeaderValue::from_static("30"));
                }
                r
            }
            Err(e) => {
                eprintln!("engine UI: rendering {name}: {e:#}");
                if engine_db::health::is_unavailable_err(&e) {
                    return engine_core::serve::unavailable(engine_core::serve::UNAVAILABLE_PAGE);
                }
                (StatusCode::INTERNAL_SERVER_ERROR, "Internal error\n").into_response()
            }
        }
    }

    /// The response for the UI asset `name` (`/_engine/ui/{name}`), for a
    /// router of its own (the control room's listener): compressed when the
    /// browser takes it (every asset is text).
    pub async fn asset_response(&self, name: &str, headers: &HeaderMap) -> Response {
        let Some(a) = self.assets.iter().find(|a| a.asset.name == name) else {
            return (StatusCode::NOT_FOUND, "Not found\n").into_response();
        };
        let (encoding, body) = match a.copy(headers).await {
            Some((e, copy)) => (Some(e), copy),
            None => (None, Bytes::from_static(a.asset.body)),
        };
        let mut r = (
            [
                (header::CONTENT_TYPE, a.asset.content_type),
                (header::CACHE_CONTROL, "public, max-age=31536000, immutable"),
                (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
                (header::VARY, "accept-encoding"),
            ],
            body,
        )
            .into_response();
        if let Some(e) = encoding {
            r.headers_mut().insert(
                header::CONTENT_ENCODING,
                HeaderValue::from_static(e.token()),
            );
        }
        r
    }
}

/// Headers on every engine page: no caching, no framing, a strict CSP
/// (scripts only from this origin, no inline scripts).
///
/// `Referrer-Policy: same-origin`, not `no-referrer`: under `no-referrer`
/// browsers send `Origin: null` with form posts, which the origin check
/// (rightly) refuses, so signing in from a real browser failed. With
/// `same-origin` no address (with its reset token) leaves the site.
pub fn secure_headers(h: &mut HeaderMap) {
    for (k, v) in [
        (header::CACHE_CONTROL, "no-store"),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (header::X_FRAME_OPTIONS, "DENY"),
        (header::REFERRER_POLICY, "same-origin"),
        (
            header::CONTENT_SECURITY_POLICY,
            "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; \
             img-src 'self' data:; form-action 'self'; frame-ancestors 'none'; base-uri 'none'; \
             object-src 'none'",
        ),
    ] {
        h.insert(k, HeaderValue::from_static(v));
    }
}

pub fn html_response(status: StatusCode, html: String) -> Response {
    let mut r = (status, html).into_response();
    r.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    secure_headers(r.headers_mut());
    r
}

/// 303 See Other to a site path.
pub fn see_other(to: &str) -> Response {
    let mut r = Redirect::to(to).into_response();
    *r.status_mut() = StatusCode::SEE_OTHER;
    secure_headers(r.headers_mut());
    r
}

pub use engine_core::web::{Client, FormData, cookie, same_origin, set_cookie, url_encode};

/// The cookie in which the admin's media page (`upload.mjs`) keeps the number
/// of an unfinished upload, so it can go on after a reload. A cookie, not
/// browser storage, because the server can clear it from any page and in
/// every tab: a shared phone keeps nothing after signing out (D005).
pub const UPLOAD_NOTE: &str = "hammerwright_upload";

impl Auth {
    /// The client's network for rate limits and sessions: the address the
    /// front door's trust rule resolved (`Trust::client`, never a value
    /// the client chose), IPv6 masked to its prefix (/64 by default), so
    /// hopping through one subscriber's addresses counts once.
    pub fn client_ip(&self, c: &Client) -> Option<String> {
        c.net()
    }

    /// The session named by the request's cookie, if valid.
    pub async fn session_from(&self, headers: &HeaderMap) -> Option<Session> {
        match self.try_session_from(headers).await {
            Ok(s) => s,
            Err(e) => {
                eprintln!("auth: reading session: {e:#}");
                None
            }
        }
    }

    /// [`Auth::session_from`], with the error when the session could not be
    /// read (the database is unavailable: the visitor may well be signed
    /// in, so a page that needs to know answers `503`, not "sign in").
    pub async fn try_session_from(&self, headers: &HeaderMap) -> anyhow::Result<Option<Session>> {
        let Some(token) = cookie(headers, self.config().session_cookie()) else {
            return Ok(None);
        };
        self.session(&token).await
    }

    /// [`Auth::signed_in`], with the error when the session could not be read.
    pub async fn try_signed_in(&self, headers: &HeaderMap) -> anyhow::Result<Option<Session>> {
        Ok(self
            .try_session_from(headers)
            .await?
            .filter(Session::is_full))
    }

    /// A signed-in (both factors) session, or `None`.
    pub async fn signed_in(&self, headers: &HeaderMap) -> Option<Session> {
        self.session_from(headers).await.filter(Session::is_full)
    }

    pub fn session_cookie(&self, token: &str) -> HeaderValue {
        let cfg = self.config();
        set_cookie(
            cfg.session_cookie(),
            token,
            u64::from(cfg.session_hours) * 3600,
            cfg.cookie_secure,
            "Lax",
        )
    }

    /// What signing out takes from the browser: the session, and the media
    /// page's note about an unfinished upload ([`UPLOAD_NOTE`]).
    pub fn clear_cookies(&self) -> [HeaderValue; 2] {
        let cfg = self.config();
        let secure = if cfg.cookie_secure { "; Secure" } else { "" };
        [
            set_cookie(cfg.session_cookie(), "", 0, cfg.cookie_secure, "Lax"),
            HeaderValue::from_str(&format!(
                "{UPLOAD_NOTE}=; Path=/admin/media/; SameSite=Strict; Max-Age=0{secure}"
            ))
            .expect("a constant cookie"),
        ]
    }
}

/// Response for a failed CSRF or origin check.
pub fn forbidden_csrf(ui: &Ui) -> Response {
    ui.page(
        StatusCode::FORBIDDEN,
        "engine/message.html",
        context! {
            title => "form-expired",
            message => "form-expired-text",
        },
    )
}

/// Check a signed-in form's CSRF token (and origin).
pub fn csrf_ok(session: &Session, headers: &HeaderMap, form: &FormData) -> bool {
    same_origin(headers)
        && form
            .get("_csrf")
            .or_else(|| headers.get("x-csrf-token").and_then(|v| v.to_str().ok()))
            .is_some_and(|t| secret::same(t, &session.csrf))
}

/// A site path to go to after signing in: only same-site paths.
pub fn safe_next(next: Option<&str>, default: &str) -> String {
    // The engine's one check of a path to return to, and never back into
    // the account pages.
    // The organisation pages (an invitation link followed signed out) are
    // the exception.
    engine_core::routes::safe_path(next)
        .filter(|n| {
            !n.starts_with("/account/")
                // The passkey suggestion only ever goes on to its own `next`.
                || n.starts_with("/account/passkey-prompt/")
                || (cfg!(feature = "organisations")
                    && (n.starts_with("/account/invitation/")
                        || n.starts_with("/account/organisations/")))
        })
        .unwrap_or_else(|| default.to_string())
}

/// State of the `/account/` routes.
#[derive(Clone)]
pub struct Web {
    pub auth: Auth,
    pub ui: Arc<Ui>,
    /// Where to go after signing in when no `next` is given.
    pub home: String,
    /// The page that lists the apps an account let in, when the site has it.
    pub apps_page: Option<&'static str>,
}

#[derive(Deserialize, Default)]
struct NextQuery {
    next: Option<String>,
    token: Option<String>,
    done: Option<String>,
}

/// The signed-out CSRF token: the cookie's, or a new one to set.
pub(crate) fn anon_csrf(web: &Web, headers: &HeaderMap) -> (String, Option<HeaderValue>) {
    web.auth.anon_csrf().token(headers)
}

pub(crate) fn anon_csrf_ok(web: &Web, headers: &HeaderMap, form: &FormData) -> bool {
    web.auth.anon_csrf().check(headers, form)
}

/// The account's language and time zone as the visitor's choice, set at
/// sign-in (a missing preference leaves the visitor's own choice alone).
pub(crate) async fn preference_cookies(web: &Web, user_id: i64) -> Vec<HeaderValue> {
    let secure = web.auth.config().cookie_secure;
    match web.auth.preferences(user_id).await {
        Ok((locale, tz)) => [
            (engine_core::i18n::LANG_COOKIE, locale),
            (engine_core::i18n::TZ_COOKIE, tz),
        ]
        .into_iter()
        .filter_map(|(name, v)| engine_core::i18n::set_cookie(name, v.as_deref()?, secure))
        .collect(),
        Err(_) => Vec::new(),
    }
}

/// After a full sign-in by `method`: the device cookie to set when this
/// browser is new to the account (its owner is alerted, [`crate::devices`]).
pub(crate) async fn device_cookie(
    auth: &Auth,
    user: &crate::User,
    method: &str,
    client: &Client,
    headers: &HeaderMap,
) -> Option<HeaderValue> {
    let secure = auth.config().cookie_secure;
    let name = crate::devices::device_cookie_name(secure);
    let have = engine_core::web::cookie(headers, name);
    let addr = client.addr.as_ref().map(|a| a.ip);
    auth.note_device(user, method, have.as_deref(), &client.user_agent, addr)
        .await
        .map(|t| {
            set_cookie(
                name,
                &t,
                crate::devices::DEVICE_DAYS * 86_400,
                secure,
                "Lax",
            )
        })
}

pub(crate) fn with_cookies(
    mut r: Response,
    cookies: impl IntoIterator<Item = HeaderValue>,
) -> Response {
    for c in cookies {
        r.headers_mut().append(header::SET_COOKIE, c);
    }
    r
}

/// The `/account/` routes and `/_engine/ui/` assets.
pub fn router(web: Web) -> Router {
    let r = Router::new()
        .route("/account/login/", get(login_page).post(login_post))
        .route("/account/totp/", get(totp_page).post(totp_post))
        .route("/account/logout/", post(logout))
        .route("/account/reset/", get(reset_page).post(reset_post))
        .route("/account/register/", get(register_page).post(register_post))
        .route("/account/verify/", get(verify_page))
        .route("/account/profile/", get(profile_page).post(profile_post))
        .route("/account/sessions/", get(sessions_page).post(sessions_post))
        .route("/account/privacy/", get(privacy_page).post(privacy_post))
        .route("/account/privacy/withdraw/", post(privacy_withdraw))
        .route("/account/privacy/{id}/download/", get(privacy_download))
        .route("/account/not-me/", get(not_me_page).post(not_me_post))
        .route("/account/notices/", get(notices_page).post(notices_post))
        .route(
            "/account/reset/confirm/",
            get(reset_confirm_page).post(reset_confirm_post),
        )
        .route(
            "/account/login",
            get(|| async { see_other("/account/login/") }),
        )
        .route("/_engine/ui/{file}", get(asset));
    let r = r
        .merge(passkey_web::routes())
        .merge(provider_web::routes())
        .merge(email_web::routes())
        .merge(crate::door::routes());
    #[cfg(feature = "organisations")]
    let r = r.merge(crate::orgs::web::routes());
    r.with_state(web)
}

async fn asset(
    State(web): State<Web>,
    axum::extract::Path(file): axum::extract::Path<String>,
    headers: HeaderMap,
) -> Response {
    web.ui.asset_response(&file, &headers).await
}

pub(crate) async fn login_form(
    web: &Web,
    headers: &HeaderMap,
    status: StatusCode,
    next: &str,
    email: &str,
    error: Option<&str>,
    notice: Option<&str>,
) -> Response {
    let (csrf, set) = anon_csrf(web, headers);
    let registration = web.auth.config().registration == crate::Registration::Open;
    let providers = sso_buttons(web.auth.config());
    let passwords = match web.auth.passwords_on().await {
        Ok(v) => v,
        Err(e) => return server_error(web, e),
    };
    let r = web.ui.page(
        status,
        "engine/login.html",
        context! { title => "sign-in", csrf, next, email, error, notice, registration, providers, passwords },
    );
    with_cookies(allow_sso_form_action(&web.auth, r), set)
}

async fn login_page(
    State(web): State<Web>,
    headers: HeaderMap,
    Query(q): Query<NextQuery>,
) -> Response {
    let next = safe_next(q.next.as_deref(), &web.home);
    match web.auth.session_from(&headers).await {
        Some(s) if s.is_full() => return see_other(&next),
        // Sent here by a page that needs a full session: on to the step
        // this half one owes. Opened by itself, the page signs in anew.
        Some(s) if q.next.is_some() => return see_other(&stage_url(s.stage, &next)),
        _ => {}
    }
    let notice = match q.done.as_deref() {
        Some("reset") => Some("notice-reset"),
        Some("logout") => Some("notice-logout"),
        Some("verified") => Some("notice-verified"),
        _ => None,
    };
    login_form(&web, &headers, StatusCode::OK, &next, "", None, notice).await
}

/// `/account/verify/?token=...`: the link from the welcome message.
async fn verify_page(State(web): State<Web>, Query(q): Query<NextQuery>) -> Response {
    match web
        .auth
        .verify_email(q.token.as_deref().unwrap_or(""))
        .await
    {
        Ok(Some(_)) => see_other("/account/login/?done=verified"),
        Ok(None) => web.ui.page(
            StatusCode::BAD_REQUEST,
            "engine/message.html",
            context! {
                title => "link-not-valid",
                message => "confirm-link-invalid",
            },
        ),
        Err(e) => server_error(&web, e),
    }
}

async fn login_post(
    State(web): State<Web>,
    client: Client,
    headers: HeaderMap,
    axum::Form(form): axum::Form<FormData>,
) -> Response {
    if !anon_csrf_ok(&web, &headers, &form) {
        return forbidden_csrf(&web.ui);
    }
    let explicit_next = form.get("next").filter(|n| !n.is_empty());
    let next = safe_next(explicit_next, &web.home);
    let email = form.get("email").unwrap_or("").trim().to_string();
    let password = form.get("password").unwrap_or("");
    let ip = web.auth.client_ip(&client);
    let result = match web.auth.login(&email, password, ip.as_deref()).await {
        Ok(r) => r,
        Err(e) => return server_error(&web, e),
    };
    match result {
        LoginResult::Ok(user) => {
            begin_session(
                &web,
                &client,
                &headers,
                "password",
                &user,
                explicit_next.is_none(),
                next,
            )
            .await
        }
        LoginResult::Invalid => {
            login_form(
                &web,
                &headers,
                StatusCode::UNAUTHORIZED,
                &next,
                &email,
                Some("login-invalid"),
                None,
            )
            .await
        }
        LoginResult::Limited => {
            let error = match web.auth.account_hold(&email).await {
                Ok(Some(r)) if r == crate::signin::reason::REVIEW => "login-held-review",
                Ok(Some(_)) => "login-held",
                Ok(None) => "login-limited",
                Err(e) => return server_error(&web, e),
            };
            login_form(
                &web,
                &headers,
                StatusCode::TOO_MANY_REQUESTS,
                &next,
                &email,
                Some(error),
                None,
            )
            .await
        }
        LoginResult::Unverified(user) => {
            if let Err(e) = web.auth.resend_verification(&user).await {
                return server_error(&web, e);
            }
            login_form(
                &web,
                &headers,
                StatusCode::FORBIDDEN,
                &next,
                &email,
                Some(
                    "Confirm your email address first: we sent you a link (check your spam \
                     folder too). Follow it, then sign in.",
                ),
                None,
            )
            .await
        }
    }
}

/// Where a session at `stage` goes on to reach `next`.
/// Where a session at `stage` goes on to `next`: its missing step first.
pub fn stage_url(stage: Stage, next: &str) -> String {
    match stage {
        Stage::Full => next.to_string(),
        Stage::Totp => format!("/account/totp/?next={}", url_encode(next)),
        Stage::Passkey => format!("/account/passkey-step/?next={}", url_encode(next)),
    }
}

/// Start the session a sign-in gives (`by`, and whether a TOTP code was
/// proved): its cookie and stage.
pub(crate) async fn open_session(
    web: &Web,
    client: &Client,
    user: &crate::User,
    by: SignedBy,
    totp: bool,
) -> anyhow::Result<(HeaderValue, Stage)> {
    let stage = web.auth.stage_after(user, by, totp).await?;
    let ip = web.auth.client_ip(client);
    let token = web
        .auth
        .start_session_with(
            user.id,
            stage,
            (by, totp),
            ip.as_deref(),
            &client.user_agent,
        )
        .await?;
    Ok((web.auth.session_cookie(&token), stage))
}

/// Start a session after a password or emailed sign-in (two-factor
/// accounts first owe their code) and go to `next`. `default_next`: the
/// visitor named no page, so members without admin rights land on the
/// site, not the admin.
pub(crate) async fn begin_session(
    web: &Web,
    client: &Client,
    headers: &HeaderMap,
    method: &str,
    user: &crate::User,
    default_next: bool,
    mut next: String,
) -> Response {
    if default_next
        && next.starts_with("/admin/")
        && !web.auth.access(user).await.is_ok_and(|a| a.can_use_admin())
    {
        next = "/".into();
    }
    let by = if method == "email" {
        SignedBy::Email
    } else {
        SignedBy::Password
    };
    let (cookie, stage) = match open_session(web, client, user, by, false).await {
        Ok(v) => v,
        Err(e) => return server_error(web, e),
    };
    // Signed in by password or emailed code without a passkey yet:
    // suggest one first, a page they may skip (D005, D009, D012).
    if user.passkeys == 0 && stage != Stage::Passkey {
        next = format!("/account/passkey-prompt/?next={}", url_encode(&next));
    }
    let to = stage_url(stage, &next);
    let mut cookies = vec![cookie];
    cookies.extend(preference_cookies(web, user.id).await);
    if stage == Stage::Full {
        cookies.extend(device_cookie(&web.auth, user, method, client, headers).await);
    }
    with_cookies(see_other(&to), cookies)
}

pub(crate) fn server_error(web: &Web, e: anyhow::Error) -> Response {
    eprintln!("auth: {e:#}");
    if engine_db::health::accounts_moving(&e) {
        return engine_core::serve::unavailable(engine_core::serve::ACCOUNTS_MOVING);
    }
    if engine_db::health::is_unavailable_any(&e) {
        return engine_core::serve::unavailable(
            "Signing in is not available right now. Please try again in a moment.\n",
        );
    }
    web.ui.page(
        StatusCode::INTERNAL_SERVER_ERROR,
        "engine/message.html",
        context! { title => "something-wrong", message => "server-error-text" },
    )
}

async fn totp_page(
    State(web): State<Web>,
    headers: HeaderMap,
    Query(q): Query<NextQuery>,
) -> Response {
    let next = safe_next(q.next.as_deref(), &web.home);
    match web.auth.session_from(&headers).await {
        Some(s) if s.stage == Stage::Totp => web.ui.page(
            StatusCode::OK,
            "engine/totp.html",
            context! { title => "totp-heading", csrf => s.csrf, next, error => () },
        ),
        Some(_) => see_other(&next),
        None => see_other("/account/login/"),
    }
}

async fn totp_post(
    State(web): State<Web>,
    client: Client,
    headers: HeaderMap,
    axum::Form(form): axum::Form<FormData>,
) -> Response {
    let next = safe_next(form.get("next"), &web.home);
    let Some(s) = web.auth.session_from(&headers).await else {
        return see_other("/account/login/");
    };
    if !csrf_ok(&s, &headers, &form) {
        return forbidden_csrf(&web.ui);
    }
    if s.stage != Stage::Totp {
        return see_other(&next);
    }
    let ip = web.auth.client_ip(&client);
    let code = form.get("code").unwrap_or("");
    let res = match web.auth.check_totp(&s, code, ip.as_deref()).await {
        Ok(r) => r,
        Err(e) => return server_error(&web, e),
    };
    let error = match res {
        LoginResult::Ok(user) => {
            // Replace the half session with a full one (new token).
            // The code alone may not be what the role asks for: after an
            // emailed code or a provider the passkey is still due.
            let _ = web.auth.end_session(&s).await;
            let (cookie, stage) = match open_session(&web, &client, &user, s.by, true).await {
                Ok(v) => v,
                Err(e) => return server_error(&web, e),
            };
            let mut cookies = vec![cookie];
            if stage == Stage::Full {
                cookies.extend(device_cookie(&web.auth, &user, "totp", &client, &headers).await);
            }
            return with_cookies(see_other(&stage_url(stage, &next)), cookies);
        }
        LoginResult::Invalid | LoginResult::Unverified(_) => "totp-wrong",
        LoginResult::Limited => "totp-limited",
    };
    let status = if matches!(res, LoginResult::Limited) {
        StatusCode::TOO_MANY_REQUESTS
    } else {
        StatusCode::UNAUTHORIZED
    };
    web.ui.page(
        status,
        "engine/totp.html",
        context! { title => "totp-heading", csrf => s.csrf, next, error },
    )
}

async fn logout(
    State(web): State<Web>,
    headers: HeaderMap,
    axum::Form(form): axum::Form<FormData>,
) -> Response {
    if let Some(s) = web.auth.session_from(&headers).await {
        if !csrf_ok(&s, &headers, &form) {
            return forbidden_csrf(&web.ui);
        }
        if let Err(e) = web.auth.end_session(&s).await {
            return server_error(&web, e);
        }
    }
    with_cookies(
        see_other("/account/login/?done=logout"),
        web.auth.clear_cookies(),
    )
}

// ----- "not me" and the notices -------------------------------------------------

/// The "not me" link's page: a button, so a mail scanner opening the link
/// changes nothing. Shows the same page for a dead link.
async fn not_me_page(
    State(web): State<Web>,
    headers: HeaderMap,
    Query(q): Query<NextQuery>,
) -> Response {
    let token = q.token.unwrap_or_default();
    let live = match web.auth.not_me_valid(&token).await {
        Ok(v) => v,
        Err(e) => return server_error(&web, e),
    };
    let (csrf, set) = anon_csrf(&web, &headers);
    let mut r = with_cookies(
        web.ui.page(
            if live {
                StatusCode::OK
            } else {
                StatusCode::NOT_FOUND
            },
            "engine/not_me.html",
            context! { title => "not-me-title", csrf, token, live, done => false },
        ),
        set,
    );
    // The token is in the address: keep it out of any Referer.
    r.headers_mut().insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    r
}

async fn not_me_post(
    State(web): State<Web>,
    headers: HeaderMap,
    axum::Form(form): axum::Form<FormData>,
) -> Response {
    if !anon_csrf_ok(&web, &headers, &form) {
        return forbidden_csrf(&web.ui);
    }
    let token = form.get("token").unwrap_or("");
    let done = match web.auth.not_me(token).await {
        Ok(v) => v,
        Err(e) => return server_error(&web, e),
    };
    // This browser's session ended too (it is one of the account's, or
    // another account's that has nothing to do with this): sign it out.
    with_cookies(
        web.ui.page(
            if done {
                StatusCode::OK
            } else {
                StatusCode::NOT_FOUND
            },
            "engine/not_me.html",
            context! { title => "not-me-title", live => done, done },
        ),
        done.then(|| web.auth.clear_cookies()).into_iter().flatten(),
    )
}

/// The in-admin channel: the account's notices and its preferences.
async fn notices_page(
    State(web): State<Web>,
    headers: HeaderMap,
    Query(q): Query<NextQuery>,
) -> Response {
    let Some(s) = web.auth.signed_in(&headers).await else {
        return see_other("/account/login/?next=/account/notices/");
    };
    let (notices, prefs) = match tokio::try_join!(
        web.auth.notices(s.user.id, 50),
        web.auth.notify_prefs(s.user.id)
    ) {
        Ok(v) => v,
        Err(e) => return server_error(&web, e),
    };
    if let Err(e) = web.auth.mark_notices_read(s.user.id).await {
        return server_error(&web, e);
    }
    let prefs: Vec<_> = prefs
        .into_iter()
        .map(|(c, p)| {
            context! {
                category => c.as_str(),
                email => p.email,
                admin => p.admin,
                email_optional => c.email_optional(),
            }
        })
        .collect();
    web.ui.page(
        StatusCode::OK,
        "engine/notices.html",
        context! {
            title => "notices-title",
            csrf => s.csrf,
            notices,
            prefs,
            saved => q.done.as_deref() == Some("saved"),
        },
    )
}

async fn notices_post(
    State(web): State<Web>,
    headers: HeaderMap,
    axum::Form(form): axum::Form<FormData>,
) -> Response {
    let Some(s) = web.auth.signed_in(&headers).await else {
        return see_other("/account/login/?next=/account/notices/");
    };
    if !csrf_ok(&s, &headers, &form) {
        return forbidden_csrf(&web.ui);
    }
    for c in crate::notify::Category::ALL {
        let on = |ch: &str| form.get(&format!("{}_{ch}", c.as_str())).is_some();
        let prefs = crate::notify::Prefs {
            email: on("email"),
            admin: on("admin"),
        };
        if let Err(e) = web.auth.set_notify_pref(s.user.id, c, prefs).await {
            return server_error(&web, e);
        }
    }
    see_other("/account/notices/?done=saved")
}

async fn reset_page(State(web): State<Web>, headers: HeaderMap) -> Response {
    if !matches!(web.auth.passwords_on().await, Ok(true)) {
        return not_found(&web);
    }
    let (csrf, set) = anon_csrf(&web, &headers);
    with_cookies(
        web.ui.page(
            StatusCode::OK,
            "engine/reset_request.html",
            context! { title => "reset-your-password", csrf, sent => false },
        ),
        set,
    )
}

async fn reset_post(
    State(web): State<Web>,
    client: Client,
    headers: HeaderMap,
    axum::Form(form): axum::Form<FormData>,
) -> Response {
    if !anon_csrf_ok(&web, &headers, &form) {
        return forbidden_csrf(&web.ui);
    }
    let email = form.get("email").unwrap_or("").trim();
    let ip = web.auth.client_ip(&client);
    if !email.is_empty()
        && let Err(e) = web.auth.request_reset(email, ip.as_deref()).await
    {
        return server_error(&web, e);
    }
    let (csrf, _) = anon_csrf(&web, &headers);
    web.ui.page(
        StatusCode::OK,
        "engine/reset_request.html",
        context! { title => "reset-your-password", csrf, sent => true },
    )
}

async fn reset_confirm_page(
    State(web): State<Web>,
    headers: HeaderMap,
    Query(q): Query<NextQuery>,
) -> Response {
    let token = q.token.unwrap_or_default();
    let user = match web.auth.reset_user(&token).await {
        Ok(u) => u,
        Err(e) => return server_error(&web, e),
    };
    if user.is_none() {
        return invalid_reset(&web);
    }
    let (csrf, set) = anon_csrf(&web, &headers);
    with_cookies(
        web.ui.page(
            StatusCode::OK,
            "engine/reset_confirm.html",
            context! { title => "mail-reset-button", csrf, token, errors => () },
        ),
        set,
    )
}

fn invalid_reset(web: &Web) -> Response {
    web.ui.page(
        StatusCode::BAD_REQUEST,
        "engine/message.html",
        context! {
            title => "link-not-valid",
            message => "reset-link-invalid",
            link => context! { url => "/account/reset/", label => "ask-new-link" },
        },
    )
}

async fn reset_confirm_post(
    State(web): State<Web>,
    headers: HeaderMap,
    axum::Form(form): axum::Form<FormData>,
) -> Response {
    if !anon_csrf_ok(&web, &headers, &form) {
        return forbidden_csrf(&web.ui);
    }
    let token = form.get("token").unwrap_or("").to_string();
    let password = form.get("password").unwrap_or("");
    if form.get("password_again") != Some(password) {
        let (csrf, _) = anon_csrf(&web, &headers);
        return web.ui.page(
            StatusCode::UNPROCESSABLE_ENTITY,
            "engine/reset_confirm.html",
            context! { title => "mail-reset-button", csrf, token,
            errors => BTreeMap::from([("password_again", "does not match")]) },
        );
    }
    match web.auth.reset_password(&token, password).await {
        Ok(_) => see_other("/account/login/?done=reset"),
        Err(AuthError::Invalid(errs)) if errs.iter().any(|(f, _)| f == "token") => {
            invalid_reset(&web)
        }
        Err(AuthError::Invalid(errs)) => {
            let (csrf, _) = anon_csrf(&web, &headers);
            let errors: BTreeMap<String, String> = errs.into_iter().collect();
            web.ui.page(
                StatusCode::UNPROCESSABLE_ENTITY,
                "engine/reset_confirm.html",
                context! { title => "mail-reset-button", csrf, token, errors },
            )
        }
        Err(e) => server_error(&web, e.into_anyhow()),
    }
}

fn registration_open(web: &Web) -> bool {
    web.auth.config().registration == crate::Registration::Open
}

pub(crate) fn not_found(web: &Web) -> Response {
    web.ui.page(
        StatusCode::NOT_FOUND,
        "engine/message.html",
        context! { title => "not-found", message => "no-such-page" },
    )
}

#[allow(clippy::too_many_arguments)]
async fn register_form(
    web: &Web,
    headers: &HeaderMap,
    status: StatusCode,
    next: &str,
    name: &str,
    email: &str,
    error: Option<&str>,
    errors: BTreeMap<String, String>,
) -> Response {
    let (csrf, set) = anon_csrf(web, headers);
    let passwords = match web.auth.passwords_on().await {
        Ok(v) => v,
        Err(e) => return server_error(web, e),
    };
    // Passkey first, then the sign-in providers, then (policy on) a
    // password: the page's order (D012).
    let providers = sso_buttons(web.auth.config());
    let verify = web.auth.config().verify_email;
    let r = web.ui.page(
        status,
        "engine/register.html",
        context! {
            title => "create-account", csrf, next, name, email, error, errors, passwords,
            providers, verify,
        },
    );
    with_cookies(allow_sso_form_action(&web.auth, r), set)
}

async fn register_page(
    State(web): State<Web>,
    headers: HeaderMap,
    Query(q): Query<NextQuery>,
) -> Response {
    if !registration_open(&web) {
        return not_found(&web);
    }
    let next = safe_next(q.next.as_deref(), "/");
    if web.auth.signed_in(&headers).await.is_some() {
        return see_other(&next);
    }
    register_form(
        &web,
        &headers,
        StatusCode::OK,
        &next,
        "",
        "",
        None,
        BTreeMap::new(),
    )
    .await
}

async fn register_post(
    State(web): State<Web>,
    client: Client,
    headers: HeaderMap,
    axum::Form(form): axum::Form<FormData>,
) -> Response {
    if !registration_open(&web) {
        return not_found(&web);
    }
    if !anon_csrf_ok(&web, &headers, &form) {
        return forbidden_csrf(&web.ui);
    }
    let next = safe_next(form.get("next"), "/");
    let name = form.get("name").unwrap_or("").trim().to_string();
    let email = form.get("email").unwrap_or("").trim().to_string();
    // Honeypot: people never see this field.
    if form.get("website").is_some_and(|w| !w.is_empty()) {
        eprintln!("auth: registration refused (honeypot filled)");
        return register_form(
            &web,
            &headers,
            StatusCode::UNPROCESSABLE_ENTITY,
            &next,
            &name,
            &email,
            Some("form-not-accepted"),
            BTreeMap::new(),
        )
        .await;
    }
    let ip = web.auth.client_ip(&client);
    // The passkey button comes first and is the form's default; the
    // password button names itself.
    let password =
        (form.get("method") == Some("password")).then(|| form.get("password").unwrap_or(""));
    let passkey = password.is_none();
    match web
        .auth
        .register(&email, &name, password, ip.as_deref())
        .await
    {
        Ok(Registered::Confirm(email)) => web.ui.page(
            StatusCode::OK,
            "engine/message.html",
            context! {
                title => "check-email",
                message => format!(
                    "We sent a link to {} to confirm the address. Follow it to finish \
                     creating your account.",
                    email
                ),
            },
        ),
        // No address to confirm: straight on to adding the passkey.
        Ok(Registered::Account(user)) if passkey => match web.auth.setup_path(user.id).await {
            Ok(path) => see_other(&path),
            Err(e) => server_error(&web, e),
        },
        Ok(Registered::Account(user)) => {
            let opened = open_session(&web, &client, &user, SignedBy::Password, false).await;
            let (cookie, stage) = match opened {
                Ok(v) => v,
                Err(e) => return server_error(&web, e),
            };
            // A password account: suggest a passkey (a prompt, not a block),
            // unless its role asks for a second factor.
            let to = match stage {
                Stage::Full => format!("/account/passkey-prompt/?next={}", url_encode(&next)),
                owed => stage_url(owed, &next),
            };
            let mut cookies = vec![cookie];
            cookies.extend(device_cookie(&web.auth, &user, "password", &client, &headers).await);
            with_cookies(see_other(&to), cookies)
        }
        Err(AuthError::Invalid(errs)) => {
            register_form(
                &web,
                &headers,
                StatusCode::UNPROCESSABLE_ENTITY,
                &next,
                &name,
                &email,
                None,
                errs.into_iter().collect(),
            )
            .await
        }
        Err(AuthError::Limited) => {
            register_form(
                &web,
                &headers,
                StatusCode::TOO_MANY_REQUESTS,
                &next,
                &name,
                &email,
                Some("register-limited"),
                BTreeMap::new(),
            )
            .await
        }
        Err(e) => server_error(&web, e.into_anyhow()),
    }
}

async fn profile_view(
    web: &Web,
    s: &Session,
    status: StatusCode,
    next: &str,
    notice: Option<&str>,
    errors: BTreeMap<String, String>,
) -> Response {
    // The change-password form and two-factor codes: only for accounts
    // that may use a password (the policy is on, the account is not
    // privileged; TOTP follows the same switch, D012). A fresh key is
    // offered until TOTP is turned on.
    let has_password = match web.auth.has_password(s.user.id).await {
        Ok(v) => v,
        Err(e) => return server_error(web, e),
    };
    let passwords = match web.auth.may_use_password(&s.user).await {
        Ok(v) => v && has_password,
        Err(e) => return server_error(web, e),
    };
    let (secret, uri, qr) = if !passwords || s.user.totp_enabled || !web.auth.totp_available() {
        (None, None, None)
    } else {
        let secret = crate::totp::new_secret();
        let uri = crate::totp::uri(&secret, web.auth.site_name(), &s.user.email);
        let qr = crate::totp::qr_svg(&uri).map(minijinja::Value::from_safe_string);
        (Some(secret), Some(uri), qr)
    };
    let sso = match sso_view(&web.auth, s.user.id).await {
        Ok(v) => v,
        Err(e) => return server_error(web, e),
    };
    let (locale, time_zone) = match web.auth.preferences(s.user.id).await {
        Ok(v) => v,
        Err(e) => return server_error(web, e.into()),
    };
    // The languages the engine's pages can be in: the engine's own and the
    // site's.
    let i18n = engine_core::i18n::current_or_builtin().i18n.clone();
    let languages: Vec<minijinja::Value> = i18n
        .available()
        .into_iter()
        .map(|tag| {
            let name = i18n.locales.get(&tag).map_or_else(
                || engine_core::i18n::data::find(&tag).map_or(tag.clone(), |d| d.name.to_string()),
                |l| l.name.clone(),
            );
            context! { tag, name }
        })
        .collect();
    let r = web.ui.page(
        status,
        "engine/profile.html",
        context! {
            title => engine_core::i18n::t("your-profile", &[]),
            languages, prefs => context! { locale, time_zone },
            csrf => s.csrf, account => s.user, next, notice, errors,
            totp_secret => secret, totp_uri => uri, totp_qr => qr,
            totp_available => web.auth.totp_available(), sso, has_password, passwords,
            apps_page => web.apps_page, exports_page => web.auth.export_queue().is_some() || web.auth.consents().is_some(),
        },
    );
    allow_sso_form_action(&web.auth, r)
}

/// The profile's single sign-on section: each configured provider with the
/// account's identity from it (if linked), then identities of providers no
/// longer configured.
async fn sso_view(auth: &Auth, user_id: i64) -> anyhow::Result<Vec<Value>> {
    let cfg = auth.config();
    if cfg.oidc.is_empty() && cfg.saml.is_empty() && cfg.saml_federation.is_empty() {
        return Ok(Vec::new());
    }
    // Either protocol's route unlinks any identity; this one exists.
    let unlink = if cfg.oidc.is_empty() {
        "/account/saml/unlink/"
    } else {
        "/account/oidc/unlink/"
    };
    let mut ids = auth.identities(user_id).await?;
    let oidc = cfg
        .oidc
        .iter()
        .map(|p| ("oidc", &p.name, &p.label, p.issuer.clone()));
    let saml = cfg
        .saml
        .iter()
        .map(|p| ("saml", &p.name, &p.label, p.identity_issuer()));
    let mut out = Vec::new();
    for (protocol, name, label, issuer) in oidc.chain(saml) {
        let linked = ids
            .iter()
            .position(|i| i.issuer == issuer)
            .map(|n| ids.remove(n));
        let link = format!("/account/{protocol}/{name}/link/");
        out.push(context! { label, issuer, linked, link, unlink, configured => true });
    }
    // A federation's: each linked one under its own name, and the way to
    // link another.
    #[cfg(feature = "saml")]
    {
        let issuers: Vec<String> = ids.iter().map(|i| i.issuer.clone()).collect();
        for (issuer, label) in auth.federated_names(&issuers).await? {
            if let Some(n) = ids.iter().position(|i| i.issuer == issuer) {
                let linked = ids.remove(n);
                out.push(context! { label, issuer, linked, unlink, configured => true });
            }
        }
        for f in &cfg.saml_federation {
            let link = format!("/account/saml/{}/link/", f.name);
            out.push(context! { label => f.label, link, unlink, configured => true });
        }
    }
    // What is left is of providers no longer configured.
    for i in ids {
        out.push(context! {
            label => i.provider, issuer => i.issuer, linked => i, unlink, configured => false
        });
    }
    Ok(out)
}

/// Engine pages with single sign-on buttons let their forms lead to the
/// providers' origins (`form-action`): the button posts here, and the
/// answer redirects to the provider, which browsers check against the
/// submitting page's policy.
fn allow_sso_form_action(auth: &Auth, r: Response) -> Response {
    let cfg = auth.config();
    let origins: Vec<String> = cfg
        .oidc
        .iter()
        .map(|p| p.issuer_origin())
        .chain(cfg.saml.iter().map(|p| crate::oidc::origin_of(&p.sso_url)))
        .collect();
    allow_form_action(r, &origins)
}

/// Let the page's forms lead to `origins` too.
pub fn allow_form_action(mut r: Response, origins: &[String]) -> Response {
    if origins.is_empty() {
        return r;
    }
    let Some(csp) = r
        .headers()
        .get(header::CONTENT_SECURITY_POLICY)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string)
    else {
        return r;
    };
    let csp = csp.replacen(
        "form-action 'self'",
        &format!("form-action 'self' {}", origins.join(" ")),
        1,
    );
    if let Ok(v) = HeaderValue::from_str(&csp) {
        r.headers_mut().insert(header::CONTENT_SECURITY_POLICY, v);
    }
    r
}

/// The sign-in providers of every protocol as template values: `name`,
/// `label` and `start`, where the button's form posts.
pub fn sso_buttons(cfg: &crate::AuthConfig) -> Vec<Value> {
    let button = |protocol: &str, name: &str, label: &str| {
        context! { name, label, start => format!("/account/{protocol}/{name}/start/") }
    };
    cfg.oidc
        .iter()
        .map(|p| button("oidc", &p.name, &p.label))
        .chain(cfg.saml.iter().map(|p| button("saml", &p.name, &p.label)))
        // Leads on to the page where one of its providers is chosen.
        .chain(
            cfg.saml_federation
                .iter()
                .map(|f| button("saml", &f.name, &f.label)),
        )
        .collect()
}

/// `GET /account/sessions/`: where the account is signed in.
async fn sessions_page(
    State(web): State<Web>,
    headers: HeaderMap,
    Query(q): Query<NextQuery>,
) -> Response {
    let Some(s) = web.auth.signed_in(&headers).await else {
        return see_other("/account/login/?next=/account/sessions/");
    };
    let sessions = match web.auth.sessions_of(&s.user, Some(&s)).await {
        Ok(v) => v,
        Err(e) => return server_error(&web, e),
    };
    let notice = match q.done.as_deref() {
        Some("ended") => Some("sessions-ended"),
        Some("others") => Some("sessions-others-ended"),
        _ => None,
    };
    web.ui.page(
        StatusCode::OK,
        "engine/sessions.html",
        context! { title => "sessions-title", csrf => s.csrf, sessions, notice },
    )
}

/// `POST /account/sessions/`: `end` = a session's id, or `others`.
async fn sessions_post(
    State(web): State<Web>,
    headers: HeaderMap,
    axum::Form(form): axum::Form<FormData>,
) -> Response {
    let Some(s) = web.auth.signed_in(&headers).await else {
        return see_other("/account/login/?next=/account/sessions/");
    };
    if !csrf_ok(&s, &headers, &form) {
        return forbidden_csrf(&web.ui);
    }
    let done = match form.get("end").unwrap_or("") {
        "others" => web.auth.end_other_sessions(&s).await.map(|()| "others"),
        id => web.auth.end_own_session(&s, id).await.map(|_| "ended"),
    };
    match done {
        Ok(done) => see_other(&format!("/account/sessions/?done={done}")),
        Err(e) => server_error(&web, e),
    }
}

const PRIVACY: &str = "/account/privacy/";

/// Signed in, on a site that has something on this page.
async fn for_privacy(web: &Web, headers: &HeaderMap) -> Result<crate::Session, Box<Response>> {
    let Some(s) = web.auth.signed_in(headers).await else {
        return Err(Box::new(see_other(&format!(
            "/account/login/?next={PRIVACY}"
        ))));
    };
    if web.auth.export_queue().is_none() && web.auth.consents().is_none() {
        return Err(Box::new(StatusCode::NOT_FOUND.into_response()));
    }
    Ok(s)
}

/// An address is shown its consents only once it is confirmed: anybody can
/// register with somebody else's.
fn own_address(s: &crate::Session) -> Option<String> {
    s.user.email_verified.then(|| s.user.email.clone())
}

/// [`for_privacy`] on a site that makes exports; `fresh`: and the
/// credential checked a few minutes ago at most.
async fn for_export(
    web: &Web,
    headers: &HeaderMap,
    fresh: bool,
) -> Result<crate::Session, Box<Response>> {
    let s = for_privacy(web, headers).await?;
    if web.auth.export_queue().is_none() {
        return Err(Box::new(StatusCode::NOT_FOUND.into_response()));
    }
    if fresh && !s.checked_within(crate::recheck::CHANGE_MINUTES) {
        return Err(Box::new(see_other(&format!(
            "/account/recheck/?next={PRIVACY}"
        ))));
    }
    Ok(s)
}

/// `GET /account/privacy/`: ask for a copy of your data and fetch it; see
/// and withdraw your consents.
async fn privacy_page(
    State(web): State<Web>,
    headers: HeaderMap,
    Query(q): Query<NextQuery>,
) -> Response {
    let s = match for_privacy(&web, &headers).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    let consents = match web.auth.consents() {
        Some(c) => match c.list(s.user.id, own_address(&s)).await {
            Ok(v) => v,
            Err(e) => return server_error(&web, e),
        },
        None => Vec::new(),
    };
    let exports = match web.auth.own_exports(s.user.id).await {
        Ok(v) => v,
        Err(e) => return server_error(&web, e),
    };
    let exports: Vec<_> = exports
        .iter()
        .map(|e| {
            context! {
                id => e.id, status => e.status, has_file => e.has_file,
                created_at => e.created_at.iso(), expires_at => e.expires_at.iso(),
            }
        })
        .collect();
    let notice = match q.done.as_deref() {
        Some("asked") => Some("privacy-asked"),
        Some("limit") => Some("privacy-limit"),
        Some("withdrawn") => Some("privacy-withdrawn"),
        _ => None,
    };
    web.ui.page(
        StatusCode::OK,
        "engine/privacy.html",
        context! { title => "privacy-title", csrf => s.csrf, exports, notice, consents,
        can_export => web.auth.export_queue().is_some() },
    )
}

/// `POST /account/privacy/`: make an export of the account's own data.
async fn privacy_post(
    State(web): State<Web>,
    headers: HeaderMap,
    axum::Form(form): axum::Form<FormData>,
) -> Response {
    let s = match for_export(&web, &headers, false).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    if !csrf_ok(&s, &headers, &form) {
        return forbidden_csrf(&web.ui);
    }
    if let Err(r) = for_export(&web, &headers, true).await {
        return *r;
    }
    let asked = async {
        use anyhow::Context;
        let who = web.auth.person(s.user.id).await?.context("no account")?;
        let actor = own_actor(&s);
        let id = web
            .auth
            .privacy_ask("export", &who, Some(s.user.id), true, &actor)
            .await?;
        if let (Some(id), Some(queue)) = (id, web.auth.export_queue()) {
            queue(id).await?;
        }
        anyhow::Ok(id)
    }
    .await;
    match asked {
        Ok(Some(_)) => see_other(&format!("{PRIVACY}?done=asked")),
        Ok(None) => see_other(&format!("{PRIVACY}?done=limit")),
        Err(e) => server_error(&web, e),
    }
}

/// `POST /account/privacy/withdraw/`: withdraw the consent to `purpose`.
/// As easy as giving it was: no second credential check.
async fn privacy_withdraw(
    State(web): State<Web>,
    headers: HeaderMap,
    axum::Form(form): axum::Form<FormData>,
) -> Response {
    let s = match for_privacy(&web, &headers).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    if !csrf_ok(&s, &headers, &form) {
        return forbidden_csrf(&web.ui);
    }
    let Some(c) = web.auth.consents() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let purpose = form.get("purpose").unwrap_or("").to_string();
    match c
        .withdraw(s.user.id, own_address(&s), purpose, own_actor(&s))
        .await
    {
        Ok(true) => see_other(&format!("{PRIVACY}?done=withdrawn")),
        Ok(false) => see_other(PRIVACY),
        Err(e) => server_error(&web, e),
    }
}

fn own_actor(s: &crate::Session) -> engine_lifecycle::Actor {
    crate::outbox::own_actor(&s.user)
}

/// `GET /account/privacy/<id>/download/`: an export the account asked for.
async fn privacy_download(
    State(web): State<Web>,
    headers: HeaderMap,
    axum::extract::Path(id): axum::extract::Path<i64>,
) -> Response {
    let s = match for_export(&web, &headers, true).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    let file = async {
        let own = web.auth.own_exports(s.user.id).await?;
        let Some(r) = own.iter().find(|r| r.id == id) else {
            return Ok(None);
        };
        let file = web.auth.privacy_file(id).await?;
        if file.is_some() {
            web.auth.privacy_downloaded(r, &own_actor(&s)).await?;
        }
        anyhow::Ok(file)
    };
    match file.await {
        Ok(Some(f)) => (
            [
                (header::CONTENT_TYPE, "application/zip"),
                (header::CACHE_CONTROL, "no-store"),
                (
                    header::CONTENT_DISPOSITION,
                    "attachment; filename=\"your-data.zip\"",
                ),
            ],
            f,
        )
            .into_response(),
        Ok(None) => StatusCode::NOT_FOUND.into_response(),
        Err(e) => server_error(&web, e),
    }
}

async fn profile_page(
    State(web): State<Web>,
    headers: HeaderMap,
    Query(q): Query<NextQuery>,
) -> Response {
    let Some(s) = web.auth.signed_in(&headers).await else {
        return see_other("/account/login/?next=/account/profile/");
    };
    let notice = match q.done.as_deref() {
        // Message ids (the template translates them).
        Some("name") => Some("notice-name"),
        Some("password") => Some("notice-password"),
        Some("totp-on") => Some("notice-totp-on"),
        Some("totp-off") => Some("notice-totp-off"),
        Some("oidc-linked") => Some("notice-oidc-linked"),
        Some("oidc-already") => Some("notice-oidc-already"),
        Some("oidc-unlinked") => Some("notice-oidc-unlinked"),
        Some("oidc-last") => Some("notice-oidc-last"),
        Some("preferences") => Some("notice-preferences"),
        _ => None,
    };
    let next = safe_next(q.next.as_deref(), "");
    profile_view(&web, &s, StatusCode::OK, &next, notice, BTreeMap::new()).await
}

async fn profile_post(
    State(web): State<Web>,
    headers: HeaderMap,
    axum::Form(form): axum::Form<FormData>,
) -> Response {
    let Some(s) = web.auth.signed_in(&headers).await else {
        return see_other("/account/login/?next=/account/profile/");
    };
    if !csrf_ok(&s, &headers, &form) {
        return forbidden_csrf(&web.ui);
    }
    let next = safe_next(form.get("next"), "");
    let back = |done: &str| {
        if next.is_empty() {
            see_other(&format!("/account/profile/?done={done}"))
        } else {
            let sep = if next.contains('?') { '&' } else { '?' };
            see_other(&format!("{next}{sep}done={done}"))
        }
    };
    let fail = |field: &str, msg: &str| BTreeMap::from([(field.to_string(), msg.to_string())]);
    match form.get("action") {
        Some("preferences") => {
            let i18n = engine_core::i18n::current_or_builtin().i18n.clone();
            let locale = form
                .get("locale")
                .filter(|l| !l.is_empty())
                .and_then(engine_core::i18n::normalize_tag)
                .filter(|t| i18n.available().contains(t));
            let tz = form.get("time_zone").unwrap_or("").trim().to_string();
            if !tz.is_empty() && !engine_core::i18n::format::valid_zone(&tz) {
                return profile_view(
                    &web,
                    &s,
                    StatusCode::UNPROCESSABLE_ENTITY,
                    &next,
                    None,
                    fail("time_zone", "unknown"),
                )
                .await;
            }
            if let Err(e) = web
                .auth
                .set_preferences(s.user.id, locale.as_deref(), Some(&tz))
                .await
            {
                return server_error(&web, e.into());
            }
            // The choice takes effect at once: the visitor's cookies too
            // (an empty choice clears them).
            let secure = web.auth.config().cookie_secure;
            let cookies = [
                (engine_core::i18n::LANG_COOKIE, locale.unwrap_or_default()),
                (engine_core::i18n::TZ_COOKIE, tz),
            ]
            .into_iter()
            .filter_map(|(n, v)| engine_core::i18n::set_cookie(n, &v, secure));
            with_cookies(back("preferences"), cookies)
        }
        Some("name") => {
            let changes = crate::UserChanges {
                name: Some(form.get("name").unwrap_or("").to_string()),
                ..Default::default()
            };
            match web
                .auth
                .update_user(
                    s.user.id,
                    s.user.version,
                    &changes,
                    Some(&s.access),
                    &own_actor(&s),
                )
                .await
            {
                Ok(_) => back("name"),
                Err(AuthError::Invalid(errs)) => {
                    profile_view(
                        &web,
                        &s,
                        StatusCode::UNPROCESSABLE_ENTITY,
                        &next,
                        None,
                        errs.into_iter().collect(),
                    )
                    .await
                }
                Err(AuthError::Conflict { .. }) => {
                    profile_view(
                        &web,
                        &s,
                        StatusCode::CONFLICT,
                        &next,
                        None,
                        fail(
                            "name",
                            "was changed elsewhere in the meantime; check it and save again",
                        ),
                    )
                    .await
                }
                Err(e) => server_error(&web, e.into_anyhow()),
            }
        }
        Some("password") => {
            match web
                .auth
                .check_password(s.user.id, form.get("current").unwrap_or(""))
                .await
            {
                Ok(true) => {}
                Ok(false) => {
                    return profile_view(
                        &web,
                        &s,
                        StatusCode::UNPROCESSABLE_ENTITY,
                        &next,
                        None,
                        fail("current", "is not right"),
                    )
                    .await;
                }
                Err(e) => return server_error(&web, e),
            }
            let new = form.get("password").unwrap_or("");
            if form.get("password_again") != Some(new) {
                return profile_view(
                    &web,
                    &s,
                    StatusCode::UNPROCESSABLE_ENTITY,
                    &next,
                    None,
                    fail("password_again", "does not match"),
                )
                .await;
            }
            match web
                .auth
                .set_password(s.user.id, new, Some(&s), &own_actor(&s))
                .await
            {
                Ok(()) => back("password"),
                Err(AuthError::Invalid(errs)) => {
                    profile_view(
                        &web,
                        &s,
                        StatusCode::UNPROCESSABLE_ENTITY,
                        &next,
                        None,
                        errs.into_iter().collect(),
                    )
                    .await
                }
                Err(e) => server_error(&web, e.into_anyhow()),
            }
        }
        Some("totp_on") => {
            if !matches!(web.auth.may_use_totp(&s.user).await, Ok(true)) {
                return profile_view(
                    &web,
                    &s,
                    StatusCode::FORBIDDEN,
                    &next,
                    None,
                    fail(
                        "code",
                        "cannot be used: two-factor codes are off on this site",
                    ),
                )
                .await;
            }
            let secret = form.get("secret").unwrap_or("");
            if crate::secret::base32_decode(secret).is_none_or(|k| k.len() < 16) {
                return profile_view(
                    &web,
                    &s,
                    StatusCode::BAD_REQUEST,
                    &next,
                    None,
                    fail(
                        "code",
                        "could not be checked: reload the page and try again",
                    ),
                )
                .await;
            }
            match web
                .auth
                .enable_totp_in(&s, secret, form.get("code").unwrap_or(""), &own_actor(&s))
                .await
            {
                Ok(true) => back("totp-on"),
                Ok(false) => {
                    profile_view(
                        &web,
                        &s,
                        StatusCode::UNPROCESSABLE_ENTITY,
                        &next,
                        None,
                        fail("code", "is not right; use the current code"),
                    )
                    .await
                }
                Err(e) => server_error(&web, e),
            }
        }
        Some("totp_off") => {
            match web
                .auth
                .check_password(s.user.id, form.get("current").unwrap_or(""))
                .await
            {
                Ok(true) => {}
                Ok(false) => {
                    return profile_view(
                        &web,
                        &s,
                        StatusCode::UNPROCESSABLE_ENTITY,
                        &next,
                        None,
                        fail("totp_current", "is not right"),
                    )
                    .await;
                }
                Err(e) => return server_error(&web, e),
            }
            match web.auth.disable_totp(s.user.id, &own_actor(&s)).await {
                Ok(()) => back("totp-off"),
                Err(e) => server_error(&web, e),
            }
        }
        _ => {
            profile_view(
                &web,
                &s,
                StatusCode::BAD_REQUEST,
                &next,
                None,
                BTreeMap::new(),
            )
            .await
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn next_paths_stay_on_site() {
        assert_eq!(safe_next(Some("/admin/x/"), "/"), "/admin/x/");
        for bad in [
            "//evil.example",
            "https://evil.example",
            "/\\evil",
            "/a b",
            "/\t/evil.example",
            "javascript:x",
            "/account/logout/",
        ] {
            assert_eq!(safe_next(Some(bad), "/home/"), "/home/", "{bad}");
        }
        assert_eq!(safe_next(None, "/admin/"), "/admin/");
        assert_eq!(safe_next(Some("/%09/evil"), "/"), "/%09/evil");
    }

    #[test]
    fn cookies_and_origin() {
        let mut h = HeaderMap::new();
        h.insert(
            header::COOKIE,
            HeaderValue::from_static("a=1; __Host-hammerwright_session=tok; b=2"),
        );
        assert_eq!(
            cookie(&h, "__Host-hammerwright_session").as_deref(),
            Some("tok")
        );
        assert_eq!(cookie(&h, "c"), None);
        let c = set_cookie("n", "v", 60, true, "Lax");
        let c = c.to_str().unwrap();
        for part in ["HttpOnly", "Secure", "SameSite=Lax", "Path=/", "Max-Age=60"] {
            assert!(c.contains(part), "{c}");
        }
        h.insert(header::HOST, HeaderValue::from_static("site.example"));
        assert!(same_origin(&h));
        h.insert(
            header::ORIGIN,
            HeaderValue::from_static("https://site.example"),
        );
        assert!(same_origin(&h));
        h.insert(
            header::ORIGIN,
            HeaderValue::from_static("https://evil.example"),
        );
        assert!(!same_origin(&h));
        h.insert(header::ORIGIN, HeaderValue::from_static("null"));
        assert!(!same_origin(&h));
    }

    #[test]
    fn engine_templates_render() {
        let ui = Ui::new("Site <x>", &[], &[]);
        let html = ui
            .render(
                "engine/login.html",
                context! { title => "sign-in", csrf => "t", next => "/admin/", email => "<b>", error => "bad" },
            )
            .unwrap();
        assert!(html.contains("Site &lt;x&gt;"), "{html}");
        assert!(html.contains("value=\"&lt;b&gt;\""), "{html}");
        assert!(html.contains("name=\"_csrf\" value=\"t\""), "{html}");
        assert!(
            html.contains(&format!(
                "/_engine/ui/{}",
                engine_core::ui::TAGBRUSH_CSS
                    .path
                    .rsplit('/')
                    .next()
                    .unwrap()
            )),
            "{html}"
        );
    }

    /// Every page loads these on a first visit, so a phone must get them
    /// compressed; the copy is the same file, and a client that takes no
    /// encoding gets the file itself.
    #[tokio::test]
    async fn ui_assets_are_sent_compressed() {
        let ui = Ui::new("Site", &[], &[]);
        let name = ui.assets[0].asset.name;
        let plain = ui.assets[0].asset.body;
        let get = async |accept: &str| {
            let mut h = HeaderMap::new();
            h.insert(header::ACCEPT_ENCODING, accept.parse().unwrap());
            let r = ui.asset_response(name, &h).await;
            assert_eq!(r.headers()[header::VARY], "accept-encoding");
            let e = r.headers().get(header::CONTENT_ENCODING).cloned();
            let body = axum::body::to_bytes(r.into_body(), usize::MAX).await;
            (e, body.unwrap())
        };
        for (accept, e) in [
            ("gzip, deflate, br, zstd", Encoding::Br),
            ("gzip", Encoding::Gzip),
        ] {
            for _ in 0..2 {
                let (encoding, body) = get(accept).await;
                assert_eq!(encoding.unwrap(), e.token());
                assert_eq!(body, e.encode(plain));
                assert!(body.len() * 4 < plain.len(), "{}", body.len());
            }
        }
        let (encoding, body) = get("identity").await;
        assert!(encoding.is_none());
        assert_eq!(body, plain);
        let r = ui.asset_response("no-such.css", &HeaderMap::new()).await;
        assert_eq!(r.status(), StatusCode::NOT_FOUND);
    }
}
