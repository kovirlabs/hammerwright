//! The moderation queue (`forms` feature): `/admin/moderation/`.
//!
//! Posts that wait for a person (a new account's first posts, every post
//! to a form with `moderation = "all"`) are published or rejected here;
//! publishing runs the effects they were held back from. With `media`,
//! visitors' uploads held in quarantine (unscanned, or the scan failed) are
//! listed too and released here: until then nobody can download them.
//! Who: anyone who reads submissions (the `forms` right).

use axum::Form;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::Response;
use axum::routing::{get, post};
use axum::{Router, extract::Query};
use engine_auth::web::{FormData, see_other};
use minijinja::context;
use serde::Deserialize;

use crate::{Admin, formsadmin};

/// The most items shown per list (the oldest first: the queue's order).
const SHOWN: i64 = 100;

#[derive(Deserialize, Default)]
pub(crate) struct Q {
    notice: Option<String>,
}

/// A short, plain preview of a post's fields.
fn preview(data: &serde_json::Value) -> String {
    let mut out = String::new();
    if let Some(m) = data.as_object() {
        for (k, v) in m {
            let v = match v {
                serde_json::Value::String(s) => s.clone(),
                serde_json::Value::Object(o) if o.contains_key("media_id") => "(file)".into(),
                other => other.to_string(),
            };
            out.push_str(&format!("{k}: {v}  "));
            if out.chars().count() > 300 {
                break;
            }
        }
    }
    let short: String = out.chars().take(300).collect();
    short.trim_end().to_string()
}

async fn queue(
    State(a): State<Admin>,
    headers: HeaderMap,
    uri: Uri,
    Query(q): Query<Q>,
) -> Response {
    let (s, forms) =
        match formsadmin::guard(&a, &headers, &uri, formsadmin::Need::Submissions).await {
            Ok(x) => x,
            Err(r) => return *r,
        };
    let Some(store) = forms.store() else {
        return a.not_found(&s);
    };
    let held = match store.held(SHOWN).await {
        Ok(h) => h,
        Err(e) => return a.error(&s, e),
    };
    let posts: Vec<minijinja::Value> = held
        .iter()
        .map(|p| {
            context! {
                id => p.id, form => p.form, at => p.created_at, user => p.user_id,
                preview => preview(&p.data),
            }
        })
        .collect();
    #[cfg(feature = "media")]
    let files = match a.media() {
        Some(m) => match m.quarantined(SHOWN).await {
            Ok(list) => list
                .into_iter()
                .map(|f| {
                    context! {
                        id => f.id, name => f.file_name(), original => f.original_name,
                        bytes => f.bytes, at => f.created_at,
                        reason => match f.quarantine {
                            Some(engine_media::Quarantine::ScanFailed) => "admin-moderation-held-scan-failed",
                            _ => "admin-moderation-held-unscanned",
                        },
                        note => f.scan_note,
                    }
                })
                .collect(),
            Err(e) => return a.error(&s, e),
        },
        None => Vec::new(),
    };
    #[cfg(not(feature = "media"))]
    let files: Vec<minijinja::Value> = Vec::new();
    #[cfg(feature = "media")]
    let has_media = a.media().is_some();
    #[cfg(not(feature = "media"))]
    let has_media = false;
    // Only known notices are shown (the query string is the visitor's).
    let notice = match q.notice.as_deref() {
        Some("published") => Some("admin-moderation-published"),
        Some("rejected") => Some("admin-moderation-rejected"),
        Some("released") => Some("admin-moderation-released"),
        Some("already-decided") => Some("admin-moderation-already-decided"),
        _ => None,
    };
    a.page(
        StatusCode::OK,
        "admin/moderation.html",
        a.base(&s, "Moderation"),
        context! { posts, files, has_media, notice },
    )
}

/// `action` = `publish` or `reject`.
async fn decide(
    State(a): State<Admin>,
    headers: HeaderMap,
    uri: Uri,
    Path(id): Path<i64>,
    Form(form): Form<FormData>,
) -> Response {
    let (s, forms) = match formsadmin::guard_post(
        &a,
        &headers,
        &uri,
        &form,
        formsadmin::Need::Submissions,
    )
    .await
    {
        Ok(x) => x,
        Err(r) => return *r,
    };
    let publish = match form.get("action") {
        Some("publish") => true,
        Some("reject") => false,
        _ => return a.not_found(&s),
    };
    match forms.decide_held(id, publish, Some(s.user.id)).await {
        Ok(true) if publish => see_other("/admin/moderation/?notice=published"),
        Ok(true) => see_other("/admin/moderation/?notice=rejected"),
        Ok(false) => see_other("/admin/moderation/?notice=already-decided"),
        Err(e) => a.error(&s, e),
    }
}

#[cfg(feature = "media")]
async fn release(
    State(a): State<Admin>,
    headers: HeaderMap,
    uri: Uri,
    Path(id): Path<i64>,
    Form(form): Form<FormData>,
) -> Response {
    let (s, _) = match formsadmin::guard_post(
        &a,
        &headers,
        &uri,
        &form,
        formsadmin::Need::Submissions,
    )
    .await
    {
        Ok(x) => x,
        Err(r) => return *r,
    };
    let Some(m) = a.media() else {
        return a.not_found(&s);
    };
    match m.release(id, Some(s.user.id)).await {
        Ok(true) => see_other("/admin/moderation/?notice=released"),
        Ok(false) => see_other("/admin/moderation/?notice=already-decided"),
        Err(e) => a.error(&s, e),
    }
}

pub(crate) fn routes(r: Router<Admin>) -> Router<Admin> {
    let r = r
        .route("/admin/moderation/", get(queue))
        .route("/admin/moderation/posts/{id}/", post(decide));
    #[cfg(feature = "media")]
    let r = r.route("/admin/moderation/files/{id}/release/", post(release));
    r
}

#[cfg(test)]
mod tests {
    #[test]
    fn previews_are_short_and_plain() {
        let p = super::preview(&serde_json::json!({
            "message": "x".repeat(500), "cv": {"media_id": 3}
        }));
        assert!(p.chars().count() <= 300);
        let p = super::preview(&serde_json::json!({"a": "hi", "cv": {"media_id": 3}}));
        assert_eq!(p, "a: hi  cv: (file)");
    }
}
