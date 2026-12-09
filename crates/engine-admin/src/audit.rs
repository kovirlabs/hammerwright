//! The audit log screen: `/admin/audit/`, administrators only. Who did
//! what to which item or row, newest first, filtered by actor, kind of
//! actor, action, type, id, request and dates (a GET form, so a filtered
//! view is a link), with the fields each change touched (secrets show as
//! `[redacted]`: their change is recorded, not their value).

use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::Response;
use engine_content::lifecycle::audit::{self, Filter};
use engine_content::lifecycle::{Action, ActorKind};
use minijinja::context;
use serde::Deserialize;
use serde_json::Value as Json;

use crate::{Admin, PER_PAGE, Pager};

#[derive(Deserialize, Default)]
pub(crate) struct AuditQ {
    #[serde(flatten)]
    filter: Filter,
    page: Option<i64>,
}

/// A value of the change list, short enough for a table cell.
fn shown(v: Option<&Json>) -> String {
    let text = match v {
        None => return "—".into(),
        Some(Json::Null) => "(empty)".into(),
        Some(Json::String(s)) => s.clone(),
        Some(other) => other.to_string(),
    };
    let cut: String = text.chars().take(160).collect();
    if cut.len() < text.len() {
        format!("{cut}…")
    } else {
        cut
    }
}

fn query_string(f: &Filter) -> String {
    let mut parts = Vec::new();
    for (k, v) in [
        ("actor_kind", &f.actor_kind),
        ("actor", &f.actor),
        ("action", &f.action),
        ("object_type", &f.object_type),
        ("object_id", &f.object_id),
        ("request_id", &f.request_id),
        ("since", &f.since),
        ("until", &f.until),
        ("batch", &f.batch),
    ] {
        if let Some(v) = v.as_deref().filter(|v| !v.is_empty()) {
            parts.push(format!(
                "{k}={}",
                percent_encoding::utf8_percent_encode(v, percent_encoding::NON_ALPHANUMERIC)
            ));
        }
    }
    parts.join("&")
}

pub(crate) async fn list(
    State(a): State<Admin>,
    headers: HeaderMap,
    uri: Uri,
    Query(q): Query<AuditQ>,
) -> Response {
    let s = match a.require(&headers, &uri).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    if !s.access.is_admin() {
        return a.forbidden(&s, "read the audit log");
    }
    let db = a.store().db();
    let total = match audit::list(db, &q.filter, 1, 0).await {
        Ok((_, n)) => n,
        Err(e) if e.to_string().contains("is not a date") => {
            return a.message(&s, StatusCode::BAD_REQUEST, "Not a date", &e.to_string());
        }
        Err(e) => return a.error(&s, e),
    };
    let qs = query_string(&q.filter);
    let pager = Pager::new(q.page.unwrap_or(1), total, |p| {
        if qs.is_empty() {
            format!("/admin/audit/?page={p}")
        } else {
            format!("/admin/audit/?{qs}&page={p}")
        }
    });
    let rows = match audit::list(db, &q.filter, PER_PAGE, pager.offset()).await {
        Ok((rows, _)) => rows,
        Err(e) => return a.error(&s, e),
    };
    let reg = a.store().registry();
    let rows: Vec<_> = rows
        .into_iter()
        .map(|e| {
            let changes: Vec<_> = e
                .changes
                .as_object()
                .map(|m| {
                    m.iter()
                        .map(|(field, c)| {
                            context! {
                                field,
                                from => shown(c.get("from")),
                                to => shown(c.get("to")),
                            }
                        })
                        .collect()
                })
                .unwrap_or_default();
            // A link to the item while its type exists and it may exist.
            let href = (e.source == "content"
                && e.action != "delete"
                && reg.get(&e.object_type).is_some())
            .then(|| format!("/admin/content/{}/{}/", e.object_type, e.object_id));
            context! {
                id => e.id, at => e.at, actor_kind => e.actor_kind, actor => e.actor,
                request_id => e.request_id, action => e.action, source => e.source,
                object_type => e.object_type, object_id => e.object_id, note => e.note,
                batch => e.batch, changes, href,
            }
        })
        .collect();
    let f = &q.filter;
    a.page(
        StatusCode::OK,
        "admin/audit.html",
        a.base(&s, "Audit log"),
        context! {
            rows, pager,
            filtered => !qs.is_empty(),
            kinds => ActorKind::ALL.iter().map(|k| k.as_str()).collect::<Vec<_>>(),
            actions => Action::ALL.iter().map(|k| k.as_str()).collect::<Vec<_>>(),
            f => context! {
                actor_kind => f.actor_kind, actor => f.actor, action => f.action,
                object_type => f.object_type, object_id => f.object_id,
                request_id => f.request_id, since => f.since, until => f.until,
                batch => f.batch,
            },
        },
    )
}
