//! Personal data in the admin (docs: "Privacy"): `/admin/privacy/`, for
//! admins and super-admins only. An export, or a check of what an erasure
//! would do, is asked for here and done by a background job
//! (`engine_auth::privacy`); an erasure is asked for from its check.
//!
//! Every step needs a credential check a few minutes old at most, and the
//! rules for changing an account ([`crate::people::guard_target`]) hold for
//! its data. An export shows an admin what a person sent in, which their
//! role alone doesn't: it is written to the audit log when asked for and
//! when downloaded.

use axum::Form;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use engine_auth::Session;
use engine_auth::privacy::{Exported, Person, Request};
use engine_auth::web::{FormData, see_other};
use engine_core::i18n;
use minijinja::{Value, context};
use serde::Deserialize;

use crate::bundle_zip::ZipWriter;
use crate::{Admin, Refusal};

const HERE: &str = "/admin/privacy/";
/// The job that does a request; its payload names the request only.
pub const KIND: &str = "privacy.run";

/// Queue the job of request `id`.
pub async fn enqueue(jobs: &engine_jobs::Jobs, id: i64) -> anyhow::Result<()> {
    jobs.enqueue(KIND, serde_json::json!({ "request": id }))
        .await?;
    Ok(())
}

fn html(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// The export's file: one JSON file per kind of data and `index.html`,
/// which says what each holds and what was left out.
pub fn zip(all: &[Exported]) -> anyhow::Result<Vec<u8>> {
    let mut z = ZipWriter::default();
    let (mut held, mut left) = (String::new(), String::new());
    for e in all {
        if e.file.is_empty() {
            left += &format!("<li>{}: {}. {}</li>\n", html(e.what), e.total, html(e.why));
            continue;
        }
        let shown = e.rows.len() as i64;
        let more = if e.total > shown {
            format!(" (the first {shown}; there are more, ask the site)")
        } else {
            String::new()
        };
        held += &format!(
            "<li><a href=\"{0}\">{1}</a>: {shown}{more}. {2}</li>\n",
            html(&e.file),
            html(e.what),
            html(e.why)
        );
        z.add(&e.file, &serde_json::to_vec_pretty(&e.rows)?)?;
    }
    if held.is_empty() {
        held = "<li>Nothing.</li>\n".into();
    }
    if left.is_empty() {
        left = "<li>Nothing.</li>\n".into();
    }
    let index = format!(
        "<!doctype html>\n<html lang=\"en\">\n<head><meta charset=\"utf-8\">\n\
         <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n\
         <title>Your data</title></head>\n<body>\n<h1>Your data</h1>\n\
         <p>Made on {}. Each file is a list in the JSON format, which any text editor opens.</p>\n\
         <h2>In this export</h2>\n<ul>\n{held}</ul>\n\
         <h2>Held, but not in this export</h2>\n<ul>\n{left}</ul>\n\
         <p>Files you sent with a form are named in the form's data; ask the site for a copy.</p>\n\
         </body>\n</html>\n",
        engine_db::Timestamp::now().iso()
    );
    z.add("index.html", index.as_bytes())?;
    z.finish()
}

fn tr(id: &str) -> String {
    i18n::t(id, &[])
}

/// An admin or super-admin (D039), on a site with a job queue.
async fn admin(a: &Admin, headers: &HeaderMap, uri: &Uri) -> Result<Session, Refusal> {
    let s = a.require(headers, uri).await?;
    allowed(a, &s)?;
    Ok(s)
}

fn allowed(a: &Admin, s: &Session) -> Result<(), Refusal> {
    if !s.access.is_admin() {
        return Err(Box::new(a.forbidden(s, "export or erase personal data")));
    }
    if a.jobs().is_none() {
        return Err(Box::new(a.not_found(s)));
    }
    Ok(())
}

/// [`crate::people::guard_target`] for the account a request is about, if
/// it is still there.
async fn guard(a: &Admin, s: &Session, account: Option<i64>) -> Result<(), Refusal> {
    let Some(id) = account else { return Ok(()) };
    match a.auth().user(id).await {
        Ok(Some(u)) => crate::people::guard_target(a, s, &u).await,
        Ok(None) => Ok(()),
        Err(e) => Err(Box::new(a.error(s, e))),
    }
}

/// Request `id`, if this admin may see it. A person's own export is not
/// theirs to see.
async fn load(a: &Admin, s: &Session, id: i64) -> Result<Request, Refusal> {
    let r = match a.auth().privacy_request(id).await {
        Ok(Some(r)) if !r.own => r,
        Ok(_) => return Err(Box::new(a.not_found(s))),
        Err(e) => return Err(Box::new(a.error(s, e))),
    };
    guard(a, s, r.account_id).await?;
    Ok(r)
}

fn row(r: &Request) -> Value {
    context! {
        id => r.id, kind => r.kind, status => r.status, account => r.account_id,
        created_at => r.created_at.iso(), expires_at => r.expires_at.iso(),
        has_file => r.has_file,
        waiting => matches!(r.status.as_str(), "queued" | "running"),
    }
}

#[derive(Deserialize, Default)]
pub(crate) struct ListQ {
    account: Option<i64>,
}

async fn page(
    a: &Admin,
    s: &Session,
    status: StatusCode,
    address: &str,
    error: Option<String>,
) -> Response {
    let all = match a.auth().privacy_requests().await {
        Ok(v) => v,
        Err(e) => return a.error(s, e),
    };
    let rows: Vec<Value> = all.iter().filter(|r| !r.own).map(row).collect();
    a.page(
        status,
        "admin/privacy.html",
        a.base(s, &tr("admin-privacy-title")),
        context! { rows, address, error },
    )
}

/// `GET /admin/privacy/`, with `?account=` from an account's page.
pub(crate) async fn list(
    State(a): State<Admin>,
    headers: HeaderMap,
    uri: Uri,
    Query(q): Query<ListQ>,
) -> Response {
    let s = match admin(&a, &headers, &uri).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    let address = match q.account {
        Some(id) => match a.auth().user(id).await {
            Ok(u) => u.map(|u| u.email).unwrap_or_default(),
            Err(e) => return a.error(&s, e),
        },
        None => String::new(),
    };
    page(&a, &s, StatusCode::OK, &address, None).await
}

/// Store the request and queue its job.
async fn ask(a: &Admin, s: &Session, headers: &HeaderMap, kind: &str, p: &Person) -> Response {
    let actor = Admin::actor(s, headers);
    let asked = a
        .auth()
        .privacy_ask(kind, p, Some(s.user.id), false, &actor)
        .await;
    let id = match asked {
        Ok(Some(id)) => id,
        Ok(None) => return a.not_found(s),
        Err(e) => return a.error(s, e),
    };
    let jobs = a.jobs().expect("`allowed` asked");
    match enqueue(jobs, id).await {
        Ok(()) => see_other(&format!("{HERE}{id}/")),
        Err(e) => a.error(s, e),
    }
}

/// `POST /admin/privacy/`: `email`, and `kind` = `export` or `check`.
pub(crate) async fn start(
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
    if let Some(r) = Admin::change_recheck(&s, HERE) {
        return r;
    }
    let address = form.get("email").unwrap_or("").trim();
    let kind = match form.get("kind") {
        Some("export") => "export",
        _ => "check",
    };
    if !engine_auth::valid_email(&engine_auth::normalize_email(address)) {
        let e = Some(tr("admin-privacy-bad-address"));
        return page(&a, &s, StatusCode::UNPROCESSABLE_ENTITY, address, e).await;
    }
    let person = match a.auth().person_by_address(address).await {
        Ok(p) => p,
        Err(e) => return a.error(&s, e),
    };
    if let Err(r) = guard(&a, &s, person.account).await {
        return *r;
    }
    ask(&a, &s, &headers, kind, &person).await
}

/// `GET /admin/privacy/<id>/`: how far it is, and what it found or did.
pub(crate) async fn show(
    State(a): State<Admin>,
    headers: HeaderMap,
    uri: Uri,
    Path(id): Path<i64>,
) -> Response {
    let s = match admin(&a, &headers, &uri).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    let r = match load(&a, &s, id).await {
        Ok(r) => r,
        Err(r) => return *r,
    };
    let report = r.report();
    let own = r.account_id == Some(s.user.id);
    let may_erase = r.kind == "check"
        && r.status == "done"
        && !own
        && report.as_ref().is_some_and(|p| p.stops.is_empty());
    a.page(
        StatusCode::OK,
        "admin/privacy_request.html",
        a.base(&s, &tr(&format!("admin-privacy-{}", r.kind))),
        context! { r => row(&r), report, may_erase, own },
    )
}

/// `POST /admin/privacy/<id>/erase/`: do what the check `id` showed.
pub(crate) async fn erase(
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
    let back = format!("{HERE}{id}/");
    if let Some(r) = Admin::change_recheck(&s, &back) {
        return r;
    }
    let r = match load(&a, &s, id).await {
        Ok(r) => r,
        Err(r) => return *r,
    };
    let clear = r.report().is_some_and(|p| p.stops.is_empty());
    if r.kind != "check" || r.status != "done" || !clear || r.account_id == Some(s.user.id) {
        return a.message(
            &s,
            StatusCode::CONFLICT,
            &tr("admin-privacy-refused"),
            &tr("admin-privacy-check-first"),
        );
    }
    if form.get("sure") != Some("yes") {
        return see_other(&back);
    }
    let person = match a.auth().privacy_person(&r).await {
        Ok(p) => p,
        Err(e) => return a.error(&s, e),
    };
    ask(&a, &s, &headers, "erase", &person).await
}

/// `GET /admin/privacy/<id>/download/`.
pub(crate) async fn download(
    State(a): State<Admin>,
    headers: HeaderMap,
    uri: Uri,
    Path(id): Path<i64>,
) -> Response {
    let s = match admin(&a, &headers, &uri).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    if let Some(r) = Admin::change_recheck(&s, &format!("{HERE}{id}/")) {
        return r;
    }
    let r = match load(&a, &s, id).await {
        Ok(r) => r,
        Err(r) => return *r,
    };
    let file = match a.auth().privacy_file(id).await {
        Ok(Some(f)) => f,
        Ok(None) => return a.not_found(&s),
        Err(e) => return a.error(&s, e),
    };
    let actor = Admin::actor(&s, &headers);
    if let Err(e) = a.auth().privacy_downloaded(&r, &actor).await {
        return a.error(&s, e);
    }
    (
        [
            (header::CONTENT_TYPE, "application/zip"),
            (header::CACHE_CONTROL, "no-store"),
            (
                header::CONTENT_DISPOSITION,
                "attachment; filename=\"personal-data.zip\"",
            ),
        ],
        file,
    )
        .into_response()
}
