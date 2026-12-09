//! The webhook delivery log: `/admin/webhooks/`, administrators only. One
//! row per event and endpoint (`[[webhooks]]`): its status, attempts, the
//! last answer or error (never the URL: it may carry a secret in its query
//! string, and the endpoint's name says which it is).

use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::Response;
use minijinja::context;
use serde::Deserialize;

use crate::{Admin, PER_PAGE, Pager};

const STATUSES: [&str; 3] = ["pending", "delivered", "failed"];

#[derive(Deserialize)]
pub(crate) struct ListQ {
    endpoint: Option<String>,
    status: Option<String>,
    page: Option<i64>,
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
    // Admin and super-admin only (D039): never a developer.
    if !s.access.can_operate() {
        return a.forbidden(&s, "see webhook deliveries");
    }
    let endpoint = q.endpoint.as_deref().filter(|e| !e.is_empty());
    let status = q.status.as_deref().filter(|s| STATUSES.contains(s));
    let db = a.store().db();
    let total = match engine_webhooks::deliveries(db, endpoint, status, 1, 0).await {
        Ok((_, n)) => n,
        Err(e) => return a.error(&s, e),
    };
    let mut qs = Vec::new();
    if let Some(e) = endpoint {
        qs.push(format!(
            "endpoint={}",
            percent_encoding::utf8_percent_encode(e, percent_encoding::NON_ALPHANUMERIC)
        ));
    }
    if let Some(st) = status {
        qs.push(format!("status={st}"));
    }
    let base = qs.join("&");
    let pager = Pager::new(q.page.unwrap_or(1), total, |p| {
        if base.is_empty() {
            format!("/admin/webhooks/?page={p}")
        } else {
            format!("/admin/webhooks/?{base}&page={p}")
        }
    });
    let rows =
        match engine_webhooks::deliveries(db, endpoint, status, PER_PAGE, pager.offset()).await {
            Ok((rows, _)) => rows,
            Err(e) => return a.error(&s, e),
        };
    let rows: Vec<_> = rows
        .into_iter()
        .map(|d| {
            let error = d.last_error.as_deref().map(|e| {
                let s: String = e.chars().take(160).collect();
                if s.len() < e.len() {
                    format!("{s}…")
                } else {
                    s
                }
            });
            context! {
                id => d.id, endpoint => d.endpoint, event => d.event, event_id => d.event_id,
                status => d.status, attempts => d.attempts, last_status => d.last_status,
                last_error => error, created_at => d.created_at,
                last_attempt_at => d.last_attempt_at, delivered_at => d.delivered_at,
            }
        })
        .collect();
    a.page(
        StatusCode::OK,
        "admin/webhooks.html",
        a.base(&s, "Webhooks"),
        context! { rows, pager, statuses => STATUSES, status, endpoint },
    )
}
