//! The jobs screen (`jobs` feature, Postgres sites): `/admin/jobs/`.
//!
//! Counts per status, the queue filtered by status with paging, a job's
//! details (attempts, last error, times) and, for dead or failed-and-waiting
//! jobs, *retry* (a fresh set of attempts) and *delete*, one at a time or in
//! bulk (select mode: the ticked jobs at once, or everything the filter
//! shows after a confirmation page). Payloads are not
//! shown: a queued email holds a whole message, reset links included.
//! Administrators only.

use crate::Refusal;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::Response;
use axum::routing::{get, post};
use axum::{Form, Router};
use engine_auth::Session;
use engine_auth::web::{FormData, see_other};
use minijinja::context;
use serde::Deserialize;

use crate::{Admin, PER_PAGE, Pager};
use engine_jobs::Bulk;

pub(crate) const STATUSES: [&str; 4] = ["queued", "running", "done", "dead"];

#[derive(Deserialize)]
pub(crate) struct ListQ {
    status: Option<String>,
    page: Option<i64>,
    notice: Option<String>,
    /// How many jobs a bulk action changed (with its notice).
    n: Option<u64>,
    /// Select mode: a checkbox on every job, and the bulk actions.
    select: Option<String>,
}

/// Admin and super-admin only (D039): never a developer.
fn allowed(a: &Admin, s: &Session) -> Result<(), Refusal> {
    if s.access.can_operate() {
        Ok(())
    } else {
        Err(Box::new(a.forbidden(s, "see the job queue")))
    }
}

async fn guard(a: &Admin, headers: &HeaderMap, uri: &Uri) -> Result<Session, Refusal> {
    let s = a.require(headers, uri).await?;
    allowed(a, &s)?;
    Ok(s)
}

pub(crate) async fn list(
    State(a): State<Admin>,
    headers: HeaderMap,
    uri: Uri,
    Query(q): Query<ListQ>,
) -> Response {
    let s = match guard(&a, &headers, &uri).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    let Some(jobs) = a.jobs() else {
        return a.not_found(&s);
    };
    // Failed jobs first: that is what people come here for.
    let status = q
        .status
        .as_deref()
        .filter(|s| STATUSES.contains(s) || *s == "all")
        .unwrap_or("dead");
    let filter = (status != "all").then_some(status);
    let counts = match jobs.counts().await {
        Ok(c) => c,
        Err(e) => return a.error(&s, e),
    };
    let count = |st: &str| {
        counts
            .iter()
            .find(|(k, _)| k == st)
            .map(|(_, n)| *n)
            .unwrap_or(0)
    };
    let total = match filter {
        Some(f) => count(f),
        None => counts.iter().map(|(_, n)| n).sum(),
    };
    let select = if q.select.is_some() { "&select=1" } else { "" };
    let pager = Pager::new(q.page.unwrap_or(1), total, |p| {
        format!("/admin/jobs/?status={status}&page={p}{select}")
    });
    let list = match jobs.page(filter, PER_PAGE, pager.offset()).await {
        Ok(l) => l,
        Err(e) => return a.error(&s, e),
    };
    let list: Vec<_> = list
        .into_iter()
        .map(|j| {
            let short = j.last_error.as_deref().map(|e| {
                let s: String = e.chars().take(120).collect();
                if s.len() < e.len() {
                    format!("{s}…")
                } else {
                    s
                }
            });
            context! {
                id => j.id, kind => j.kind, status => j.status, attempts => j.attempts,
                max_attempts => j.max_attempts, last_error => short,
            }
        })
        .collect();
    let tabs: Vec<_> = STATUSES
        .iter()
        .map(|st| context! { status => st, n => count(st) })
        .collect();
    a.page(
        StatusCode::OK,
        "admin/jobs.html",
        a.base(&s, "Jobs"),
        context! {
            jobs => list, tabs, status, pager, notice => q.notice, n => q.n,
            select => q.select.is_some(),
        },
    )
}

pub(crate) async fn item(
    State(a): State<Admin>,
    headers: HeaderMap,
    uri: Uri,
    Path(id): Path<i64>,
) -> Response {
    let s = match guard(&a, &headers, &uri).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    let Some(jobs) = a.jobs() else {
        return a.not_found(&s);
    };
    match jobs.job(id).await {
        Ok(Some(j)) => a.page(
            StatusCode::OK,
            "admin/job.html",
            a.base(&s, &format!("Job {id}")),
            context! { job => j },
        ),
        Ok(None) => a.not_found(&s),
        Err(e) => a.error(&s, e),
    }
}

pub(crate) async fn retry(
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
    let Some(jobs) = a.jobs() else {
        return a.not_found(&s);
    };
    match jobs.retry(id).await {
        Ok(true) => see_other("/admin/jobs/?status=queued&notice=job-retried"),
        Ok(false) => a.message(
            &s,
            StatusCode::CONFLICT,
            "Not retried",
            "Only dead jobs can be retried; this one is queued, running or done.",
        ),
        Err(e) => a.error(&s, e),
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
    if let Err(r) = allowed(&a, &s) {
        return *r;
    }
    let Some(jobs) = a.jobs() else {
        return a.not_found(&s);
    };
    match jobs.delete(id).await {
        Ok(true) => see_other("/admin/jobs/?notice=job-deleted"),
        Ok(false) => a.message(
            &s,
            StatusCode::CONFLICT,
            "Not deleted",
            "A running job cannot be deleted; wait until it finishes or fails.",
        ),
        Err(e) => a.error(&s, e),
    }
}

/// `POST /admin/jobs/bulk/`: retry or delete many jobs at once (select
/// mode on the list). The ticked jobs (`id`) change at once; everything
/// matching the status filter (`retry-all`/`delete-all`) only from a second
/// POST that carries the `confirm` stamp of the confirmation page the first
/// one shows. One statement either way, whatever the count.
pub(crate) async fn bulk(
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
    let Some(jobs) = a.jobs() else {
        return a.not_found(&s);
    };
    let status = form
        .get("status")
        .filter(|s| STATUSES.contains(s) || *s == "all");
    let action = form.get("action").unwrap_or("");
    let (Some(status), Some((verb, bulk))) = (
        status,
        match action.strip_suffix("-all").unwrap_or(action) {
            "retry" => Some(("retry", Bulk::Retry)),
            "delete" => Some(("delete", Bulk::Delete)),
            _ => None,
        },
    ) else {
        return a.message(
            &s,
            StatusCode::BAD_REQUEST,
            "Unknown action",
            "Choose retry or delete.",
        );
    };
    let notice = match bulk {
        Bulk::Retry => "jobs-retried",
        Bulk::Delete => "jobs-deleted",
    };
    let done = |n: u64| {
        see_other(&format!(
            "/admin/jobs/?status={status}&notice={notice}&n={n}"
        ))
    };
    if !action.ends_with("-all") {
        let ids: Vec<i64> = form
            .all("id")
            .iter()
            .filter_map(|v| v.parse().ok())
            .collect();
        if ids.is_empty() {
            return a.message(
                &s,
                StatusCode::BAD_REQUEST,
                "Nothing selected",
                "Tick the jobs to change, or choose everything matching the filter.",
            );
        }
        let n = match bulk {
            Bulk::Retry => jobs.retry_many(&ids).await,
            Bulk::Delete => jobs.delete_many(&ids).await,
        };
        return match n {
            Ok(n) => done(n),
            Err(e) => a.error(&s, e),
        };
    }
    let filter = (status != "all").then_some(status);
    // The second POST: act only on the jobs the administrator saw.
    let changed = match form.get("confirm") {
        Some(stamp) => match jobs.apply_matching(bulk, filter, stamp).await {
            Ok(Some(n)) => return done(n),
            Ok(None) => true,
            Err(e) => return a.error(&s, e),
        },
        None => false,
    };
    let m = match jobs.matching(bulk, filter).await {
        Ok(m) => m,
        Err(e) => return a.error(&s, e),
    };
    let kinds: Vec<_> = m
        .kinds
        .iter()
        .map(|(kind, n)| context! { kind, n })
        .collect();
    let title = match bulk {
        Bulk::Retry => "Retry every dead job?",
        Bulk::Delete => "Delete all but running?",
    };
    a.page(
        if changed {
            StatusCode::CONFLICT
        } else {
            StatusCode::OK
        },
        "admin/jobs-confirm.html",
        a.base(&s, title),
        context! {
            title, verb, action, status, changed, kinds,
            total => m.total, stamp => m.stamp,
        },
    )
}

pub(crate) fn routes(r: Router<Admin>) -> Router<Admin> {
    r.route("/admin/jobs/", get(list))
        .route("/admin/jobs/{id}/", get(item))
        .route("/admin/jobs/{id}/retry/", post(retry))
        .route("/admin/jobs/{id}/delete/", post(delete))
        .route("/admin/jobs/bulk/", post(bulk))
}
