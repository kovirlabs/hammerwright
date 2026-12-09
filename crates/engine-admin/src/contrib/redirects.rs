//! The redirects manager's screens (administrators): a searchable list,
//! add, change and delete (each with its version), CSV import with a dry
//! run, and export. Every change is checked by
//! `engine_content::redirects` (no loop, no outside address but http(s),
//! never an engine path), audited, and written into the published output,
//! where the file server answers it from memory.

use std::collections::BTreeMap;

use axum::Form;
use axum::extract::{Multipart, Path, Query, State};
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::Response;
use engine_auth::web::FormData;
use engine_content::redirects::{Error, Input, Redirects, Row};
use minijinja::{Value, context};
use serde::Deserialize;

use crate::{Admin, PER_PAGE, Pager};

fn store(a: &Admin) -> Redirects {
    Redirects::new(a.store().db().clone())
}

/// Write the file at once (this process serves it), as well as through
/// the publisher's change feed.
async fn written(a: &Admin) {
    if let Some(dir) = a.output()
        && let Err(e) = store(a).write_file(dir).await
    {
        eprintln!("admin: writing the redirect file: {e:#}");
    }
}

/// Admin and super-admin only (D039): never a developer.
fn admin_only(a: &Admin, s: &engine_auth::Session) -> Result<(), Box<Response>> {
    if s.access.can_operate() {
        Ok(())
    } else {
        Err(Box::new(a.forbidden(s, "manage redirects")))
    }
}

#[derive(Deserialize, Default)]
pub(crate) struct ListQ {
    q: Option<String>,
    page: Option<i64>,
}

fn row_view(r: &Row) -> Value {
    context! {
        id => r.id, from => r.from, to => r.to, status => r.status, note => r.note,
        auto => r.auto, version => r.version, updated_at => r.updated_at,
        edit => format!("/admin/redirects/{}/", r.id),
    }
}

pub(crate) async fn list(
    State(a): State<Admin>,
    headers: HeaderMap,
    uri: Uri,
    Query(q): Query<ListQ>,
) -> Response {
    let s = match a.require(&headers, &uri).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    if let Err(r) = admin_only(&a, &s) {
        return *r;
    }
    let search = q.q.clone().filter(|x| !x.trim().is_empty());
    let (_, total) = match store(&a).list(search.as_deref(), 1, 0).await {
        Ok(x) => x,
        Err(e) => return a.error(&s, e),
    };
    let href = |p: i64| match &search {
        Some(x) => format!(
            "/admin/redirects/?q={}&page={p}",
            engine_auth::web::url_encode(x)
        ),
        None => format!("/admin/redirects/?page={p}"),
    };
    let pager = Pager::new(q.page.unwrap_or(1), total, href);
    let (rows, _) = match store(&a)
        .list(search.as_deref(), PER_PAGE, pager.offset())
        .await
    {
        Ok(x) => x,
        Err(e) => return a.error(&s, e),
    };
    let rows: Vec<Value> = rows.iter().map(row_view).collect();
    a.page(
        StatusCode::OK,
        "admin/redirects.html",
        a.base(&s, "Redirects"),
        context! { rows, pager, q => search.unwrap_or_default() },
    )
}

fn form_page(
    a: &Admin,
    s: &engine_auth::Session,
    status: StatusCode,
    row: Option<&Row>,
    input: &Input,
    errors: &BTreeMap<String, String>,
) -> Response {
    let title = match row {
        Some(r) => format!("Redirect from {}", r.from),
        None => "New redirect".to_string(),
    };
    a.page(
        status,
        "admin/redirect.html",
        a.base(s, &title),
        context! {
            row => row.map(row_view),
            input => context! { from => input.from, to => input.to, status => input.status, note => input.note },
            errors => errors.clone(),
            action => match row {
                Some(r) => format!("/admin/redirects/{}/", r.id),
                None => "/admin/redirects/new/".to_string(),
            },
        },
    )
}

fn input_of(form: &FormData) -> Input {
    Input {
        from: form.get("from").unwrap_or("").to_string(),
        to: form.get("to").unwrap_or("").to_string(),
        status: form.get("status").unwrap_or("301").to_string(),
        note: form.get("note").unwrap_or("").to_string(),
    }
}

fn error_map(e: &engine_content::lifecycle::FieldErrors) -> BTreeMap<String, String> {
    let mut m = BTreeMap::new();
    for (f, msg) in &e.0 {
        m.entry(f.clone()).or_insert_with(|| msg.clone());
    }
    m
}

pub(crate) async fn new_form(State(a): State<Admin>, headers: HeaderMap, uri: Uri) -> Response {
    let s = match a.require(&headers, &uri).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    if let Err(r) = admin_only(&a, &s) {
        return *r;
    }
    let input = Input {
        status: "301".into(),
        ..Default::default()
    };
    form_page(&a, &s, StatusCode::OK, None, &input, &BTreeMap::new())
}

pub(crate) async fn create(
    State(a): State<Admin>,
    headers: HeaderMap,
    uri: Uri,
    Form(form): Form<FormData>,
) -> Response {
    let s = match a.require_post(&headers, &uri, &form).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    if let Err(r) = admin_only(&a, &s) {
        return *r;
    }
    let input = input_of(&form);
    match store(&a)
        .save(None, None, &input, &Admin::actor(&s, &headers))
        .await
    {
        Ok(r) => {
            written(&a).await;
            a.flash_to(
                "/admin/redirects/",
                engine_core::flash::Flash::success(format!("Redirect from {} added.", r.from)),
            )
        }
        Err(Error::Invalid(e)) => form_page(
            &a,
            &s,
            StatusCode::UNPROCESSABLE_ENTITY,
            None,
            &input,
            &error_map(&e),
        ),
        Err(e) => a.error(&s, anyhow::anyhow!("{e}")),
    }
}

pub(crate) async fn edit_form(
    State(a): State<Admin>,
    headers: HeaderMap,
    uri: Uri,
    Path(id): Path<i64>,
) -> Response {
    let s = match a.require(&headers, &uri).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    if let Err(r) = admin_only(&a, &s) {
        return *r;
    }
    let row = match store(&a).get(id).await {
        Ok(Some(r)) => r,
        Ok(None) => return a.not_found(&s),
        Err(e) => return a.error(&s, e),
    };
    let input = Input {
        from: row.from.clone(),
        to: row.to.clone(),
        status: row.status.to_string(),
        note: row.note.clone(),
    };
    form_page(&a, &s, StatusCode::OK, Some(&row), &input, &BTreeMap::new())
}

pub(crate) async fn save(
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
    if let Err(r) = admin_only(&a, &s) {
        return *r;
    }
    let row = match store(&a).get(id).await {
        Ok(Some(r)) => r,
        Ok(None) => return a.not_found(&s),
        Err(e) => return a.error(&s, e),
    };
    let version = form.get("_version").and_then(|v| v.parse().ok());
    let input = input_of(&form);
    match store(&a)
        .save(Some(id), version, &input, &Admin::actor(&s, &headers))
        .await
    {
        Ok(r) => {
            written(&a).await;
            a.flash_to(
                "/admin/redirects/",
                engine_core::flash::Flash::success(format!("Redirect from {} saved.", r.from)),
            )
        }
        Err(Error::Invalid(e)) => form_page(
            &a,
            &s,
            StatusCode::UNPROCESSABLE_ENTITY,
            Some(&row),
            &input,
            &error_map(&e),
        ),
        Err(Error::Conflict { current }) => a.message(
            &s,
            StatusCode::CONFLICT,
            "Not saved",
            &format!(
                "Someone changed this redirect (now version {current}) after you opened it, so \
                 your change was not saved. Open it again."
            ),
        ),
        Err(Error::NotFound) => a.not_found(&s),
        Err(e) => a.error(&s, anyhow::anyhow!("{e}")),
    }
}

pub(crate) async fn delete(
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
    if let Err(r) = admin_only(&a, &s) {
        return *r;
    }
    let version = form
        .get("_version")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    match store(&a)
        .delete(id, version, &Admin::actor(&s, &headers))
        .await
    {
        Ok(()) | Err(Error::NotFound) => {
            written(&a).await;
            a.flash_to(
                "/admin/redirects/",
                engine_core::flash::Flash::success("Redirect deleted."),
            )
        }
        Err(Error::Conflict { current }) => a.message(
            &s,
            StatusCode::CONFLICT,
            "Not deleted",
            &format!(
                "Someone changed this redirect (now version {current}) after you opened it, so \
                 it was not deleted. Open it again."
            ),
        ),
        Err(e) => a.error(&s, anyhow::anyhow!("{e}")),
    }
}

pub(crate) async fn export(State(a): State<Admin>, headers: HeaderMap, uri: Uri) -> Response {
    let s = match a.require(&headers, &uri).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    if let Err(r) = admin_only(&a, &s) {
        return *r;
    }
    match store(&a).all().await {
        Ok(rows) => super::csv_response("redirects", engine_content::redirects::to_csv(&rows)),
        Err(e) => a.error(&s, e),
    }
}

fn import_page(
    a: &Admin,
    s: &engine_auth::Session,
    status: StatusCode,
    error: Option<String>,
) -> Response {
    let limits = engine_content::csv::Limits::for_machine();
    a.page(
        status,
        "admin/import.html",
        a.base(s, "Import redirects"),
        context! {
            what => "redirects", action => "/admin/redirects/import/", back => "/admin/redirects/",
            columns => engine_content::redirects::CSV_COLUMNS,
            max_kib => limits.max_bytes / 1024, max_rows => limits.max_rows,
            error, dry_run => true,
        },
    )
}

pub(crate) async fn import_form(State(a): State<Admin>, headers: HeaderMap, uri: Uri) -> Response {
    let s = match a.require(&headers, &uri).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    if let Err(r) = admin_only(&a, &s) {
        return *r;
    }
    import_page(&a, &s, StatusCode::OK, None)
}

pub(crate) async fn import(
    State(a): State<Admin>,
    headers: HeaderMap,
    uri: Uri,
    mp: Multipart,
) -> Response {
    let s = match a.require(&headers, &uri).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    let (up, token) = super::read_upload(mp).await;
    if !engine_auth::web::csrf_ok(&s, &headers, &FormData(vec![("_csrf".into(), token)])) {
        return engine_auth::web::forbidden_csrf(a.ui());
    }
    if let Err(r) = admin_only(&a, &s) {
        return *r;
    }
    let up = match up {
        Ok(u) => u,
        Err(e) => return import_page(&a, &s, StatusCode::UNPROCESSABLE_ENTITY, Some(e)),
    };
    let rows = match engine_content::redirects::from_csv(&up.text) {
        Ok(r) => r,
        Err(e) => return import_page(&a, &s, StatusCode::UNPROCESSABLE_ENTITY, Some(e)),
    };
    let batch = engine_content::lifecycle::new_batch();
    let actor = Admin::actor(&s, &headers).with_batch(batch.clone());
    let results = match store(&a).import(&rows, up.dry_run, &actor).await {
        Ok(r) => r,
        Err(e) => return a.error(&s, e),
    };
    if !up.dry_run {
        written(&a).await;
    }
    let failed = results.iter().filter(|r| r.outcome == "failed").count();
    let summary = if up.dry_run {
        format!(
            "Dry run: {} row(s) checked, {} would be saved, {failed} with errors. Nothing was saved.",
            results.len(),
            results.len() - failed
        )
    } else {
        format!("{} row(s) saved, {failed} failed.", results.len() - failed)
    };
    let results: Vec<Value> = results
        .iter()
        .map(|r| {
            context! {
                line => r.line, label => r.from, outcome => r.outcome,
                why => super::errors_text(&r.errors),
            }
        })
        .collect();
    a.page(
        if failed > 0 {
            StatusCode::UNPROCESSABLE_ENTITY
        } else {
            StatusCode::OK
        },
        "admin/import_result.html",
        a.base(&s, "Import redirects"),
        context! {
            what => "redirects", summary, results, dry_run => up.dry_run,
            batch => (!up.dry_run).then_some(batch.clone()),
            audit => format!("/admin/audit/?batch={batch}"),
            again => "/admin/redirects/import/", back => "/admin/redirects/",
        },
    )
}
