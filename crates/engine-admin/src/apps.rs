//! Apps that may ask accounts for access (`oauth` feature): `/admin/apps/`.
//!
//! Administrators only, with a passkey used in the last few minutes to
//! register or change one. A secret is shown once, on the page that answers
//! the form (never stored, never in a redirect URL). The rules and the audit
//! rows are in `engine_api::oauth`. Apps that registered themselves are listed
//! apart, to approve or block; the switch for it is on `/admin/security/`.

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::Response;
use axum::routing::{get, post};
use axum::{Form, Router};
use engine_api::Scope;
use engine_api::oauth::{App, AppInput, OAuth, web};
use engine_auth::web::{FormData, see_other};
use engine_auth::{AuthError, Session};
use minijinja::{Value, context};

use crate::Admin;

const HERE: &str = "/admin/apps/";

fn words(scopes: &[Scope]) -> Vec<String> {
    scopes.iter().map(ToString::to_string).collect()
}

fn values(i: &AppInput) -> Value {
    context! {
        name => i.name, confidential => i.confidential,
        redirect_uris => i.redirect_uris.join("\n"), scopes => words(&i.scopes),
    }
}

fn shown(a: &App) -> Value {
    context! {
        id => a.id, name => a.name, client_id => a.client_id, confidential => a.confidential(),
        created_at => a.created_at(), self_registered => a.self_registered(),
        blocked => a.blocked(), unverified => a.unverified(), consented_at => a.consented_at(),
        scopes => words(a.scopes()).join(", "),
    }
}

/// Every scope an app may be allowed: all types, and each on its own.
fn choices(a: &Admin) -> Vec<Value> {
    let mut all = Vec::new();
    for name in std::iter::once(None).chain(a.store().registry().types().map(|t| Some(&t.name))) {
        for write in [false, true] {
            let s = Scope {
                write,
                type_name: name.cloned(),
            };
            all.push(web::in_words(&s, a.store()));
        }
    }
    all
}

fn input(form: &FormData) -> AppInput {
    let get = |name| form.get(name).unwrap_or("");
    AppInput {
        name: get("name").into(),
        confidential: get("kind") == "confidential",
        redirect_uris: get("redirect_uris").lines().map(str::to_string).collect(),
        scopes: form
            .all("scope")
            .into_iter()
            .filter_map(Scope::parse)
            .collect(),
    }
}

async fn list_page(
    a: &Admin,
    s: &Session,
    status: StatusCode,
    given: &AppInput,
    errors: Vec<String>,
) -> Response {
    let Some(o) = a.oauth() else {
        return a.not_found(s);
    };
    let apps: Vec<_> = match o.apps().await {
        Ok(l) => l.iter().map(shown).collect(),
        Err(e) => return a.error(s, e),
    };
    let own: Vec<_> = match o.self_registered().await {
        Ok(l) => l.iter().map(shown).collect(),
        Err(e) => return a.error(s, e),
    };
    let metadata = format!("{}{}", o.issuer(), web::METADATA);
    a.page(
        status,
        "admin/apps.html",
        a.base(s, "oauth-apps"),
        context! { apps, own, metadata, errors, values => values(given), scopes => choices(a) },
    )
}

fn app_page(
    a: &Admin,
    s: &Session,
    status: StatusCode,
    app: &App,
    given: Option<&AppInput>,
    errors: Vec<String>,
    secret: Option<String>,
) -> Response {
    let now = AppInput {
        name: app.name.clone(),
        confidential: app.confidential(),
        redirect_uris: app.redirect_uris().to_vec(),
        scopes: app.scopes().to_vec(),
    };
    a.page(
        status,
        "admin/app.html",
        a.base(s, "oauth-apps"),
        context! {
            app => shown(app), secret, errors,
            values => values(given.unwrap_or(&now)), scopes => choices(a),
        },
    )
}

/// The session (an administrator's) and the registry.
fn allowed<'a>(a: &'a Admin, s: &Session) -> Result<&'a OAuth, Box<Response>> {
    if !s.access.is_admin() {
        return Err(Box::new(a.forbidden(s, "manage apps")));
    }
    a.oauth().ok_or_else(|| Box::new(a.not_found(s)))
}

async fn found(a: &Admin, s: &Session, id: i64) -> Result<App, Box<Response>> {
    match allowed(a, s)?.app(id).await {
        Ok(Some(app)) => Ok(app),
        Ok(None) => Err(Box::new(a.not_found(s))),
        Err(e) => Err(Box::new(a.error(s, e))),
    }
}

/// The messages of a refused form, or the answer to anything else.
fn refused(a: &Admin, s: &Session, e: AuthError) -> Result<Vec<String>, Box<Response>> {
    match e {
        AuthError::Invalid(errs) => Ok(errs.into_iter().map(|(_, key)| key).collect()),
        AuthError::NotFound => Err(Box::new(a.not_found(s))),
        e => Err(Box::new(a.error(s, e.into_anyhow()))),
    }
}

async fn list(State(a): State<Admin>, headers: HeaderMap, uri: Uri) -> Response {
    let s = match a.require(&headers, &uri).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    if let Err(r) = allowed(&a, &s) {
        return *r;
    }
    list_page(&a, &s, StatusCode::OK, &AppInput::default(), Vec::new()).await
}

async fn create(
    State(a): State<Admin>,
    headers: HeaderMap,
    uri: Uri,
    Form(form): Form<FormData>,
) -> Response {
    let s = match a.require_post(&headers, &uri, &form).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    let o = match allowed(&a, &s) {
        Ok(o) => o,
        Err(r) => return *r,
    };
    if !s.passkey_checked() {
        return Admin::recheck_redirect(HERE);
    }
    let given = input(&form);
    let (id, secret) = match o.create_app(&s, &given, &Admin::actor(&s, &headers)).await {
        Ok(made) => made,
        Err(e) => {
            return match refused(&a, &s, e) {
                Ok(errs) => list_page(&a, &s, StatusCode::UNPROCESSABLE_ENTITY, &given, errs).await,
                Err(r) => *r,
            };
        }
    };
    match found(&a, &s, id).await {
        Ok(app) => app_page(&a, &s, StatusCode::CREATED, &app, None, Vec::new(), secret),
        Err(r) => *r,
    }
}

async fn show(
    State(a): State<Admin>,
    headers: HeaderMap,
    uri: Uri,
    Path(id): Path<i64>,
) -> Response {
    let s = match a.require(&headers, &uri).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    match found(&a, &s, id).await {
        Ok(app) => app_page(&a, &s, StatusCode::OK, &app, None, Vec::new(), None),
        Err(r) => *r,
    }
}

async fn update(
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
    let (o, app) = match (allowed(&a, &s), found(&a, &s, id).await) {
        (Ok(o), Ok(app)) => (o, app),
        (Err(r), _) | (_, Err(r)) => return *r,
    };
    let here = format!("{HERE}{id}/");
    if !s.passkey_checked() {
        return Admin::recheck_redirect(&here);
    }
    let given = input(&form);
    let actor = Admin::actor(&s, &headers);
    match o.update_app(&s, &app, &given, &actor).await {
        Ok(()) => see_other(&here),
        Err(e) => match refused(&a, &s, e) {
            Ok(errs) => {
                let status = StatusCode::UNPROCESSABLE_ENTITY;
                app_page(&a, &s, status, &app, Some(&given), errs, None)
            }
            Err(r) => *r,
        },
    }
}

async fn secret(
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
    let (o, app) = match (allowed(&a, &s), found(&a, &s, id).await) {
        (Ok(o), Ok(app)) => (o, app),
        (Err(r), _) | (_, Err(r)) => return *r,
    };
    if !s.passkey_checked() {
        return Admin::recheck_redirect(&format!("{HERE}{id}/"));
    }
    match o.new_secret(&s, &app, &Admin::actor(&s, &headers)).await {
        Ok(new) => app_page(&a, &s, StatusCode::OK, &app, None, Vec::new(), Some(new)),
        Err(AuthError::NotFound) => a.not_found(&s),
        Err(e) => a.error(&s, e.into_anyhow()),
    }
}

/// What an administrator decides about an app: `approve` takes a passkey
/// used just now, `block` (the safer side) doesn't.
async fn decide(
    a: Admin,
    headers: HeaderMap,
    uri: Uri,
    id: i64,
    form: FormData,
    approve: bool,
) -> Response {
    let s = match a.require_post(&headers, &uri, &form).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    let (o, app) = match (allowed(&a, &s), found(&a, &s, id).await) {
        (Ok(o), Ok(app)) => (o, app),
        (Err(r), _) | (_, Err(r)) => return *r,
    };
    let here = format!("{HERE}{id}/");
    if approve && !s.passkey_checked() {
        return Admin::recheck_redirect(&here);
    }
    let actor = Admin::actor(&s, &headers);
    let done = match approve {
        true => o.approve_app(&s, &app, &actor).await,
        false => o.block_app(&s, &app, &actor).await,
    };
    match done {
        Ok(()) => see_other(&here),
        Err(e) => a.error(&s, e.into_anyhow()),
    }
}

async fn approve(
    State(a): State<Admin>,
    headers: HeaderMap,
    uri: Uri,
    Path(id): Path<i64>,
    Form(form): Form<FormData>,
) -> Response {
    decide(a, headers, uri, id, form, true).await
}

async fn block(
    State(a): State<Admin>,
    headers: HeaderMap,
    uri: Uri,
    Path(id): Path<i64>,
    Form(form): Form<FormData>,
) -> Response {
    decide(a, headers, uri, id, form, false).await
}

/// `POST /admin/security/apps/`: `registration` = `on` (after a fresh
/// passkey check) or anything else for off. Super-admins only.
async fn registration(
    State(a): State<Admin>,
    headers: HeaderMap,
    uri: Uri,
    Form(form): Form<FormData>,
) -> Response {
    let s = match a.require_post(&headers, &uri, &form).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    if !s.access.is_super_admin() {
        return a.forbidden(&s, "let apps register themselves");
    }
    let Some(o) = a.oauth() else {
        return a.not_found(&s);
    };
    let on = form.get("registration") == Some("on");
    if on && !s.passkey_checked() {
        return Admin::recheck_redirect("/admin/security/");
    }
    let actor = Admin::actor(&s, &headers);
    match o.set_registration(&s, on, &actor).await {
        Ok(()) if on => see_other("/admin/security/?notice=registration-on"),
        Ok(()) => see_other("/admin/security/?notice=registration-off"),
        Err(e) => a.error(&s, e.into_anyhow()),
    }
}

async fn delete(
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
    let o = match allowed(&a, &s) {
        Ok(o) => o,
        Err(r) => return *r,
    };
    match o.delete_app(&s, id, &Admin::actor(&s, &headers)).await {
        Ok(()) => see_other(HERE),
        Err(AuthError::NotFound) => a.not_found(&s),
        Err(e) => a.error(&s, e.into_anyhow()),
    }
}

pub(crate) fn routes(r: Router<Admin>) -> Router<Admin> {
    r.route("/admin/apps/", get(list).post(create))
        .route("/admin/apps/{id}/", get(show).post(update))
        .route("/admin/apps/{id}/secret/", post(secret))
        .route("/admin/apps/{id}/approve/", post(approve))
        .route("/admin/apps/{id}/block/", post(block))
        .route("/admin/apps/{id}/delete/", post(delete))
        .route("/admin/security/apps/", post(registration))
}
