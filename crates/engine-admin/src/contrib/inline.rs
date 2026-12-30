//! Editing one simple field of an item from the list. Without JavaScript
//! the "Edit" link opens a one-field form and saving goes back to the list
//! with a flash message; with htmx the form replaces the cell, and saving
//! puts the new value back in the cell and the message in the page's
//! live region. The save goes through the content store with the version
//! the form was shown with, like the full form.

use axum::Form;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use engine_auth::web::FormData;
use engine_auth::{Action, FieldAccess};
use engine_content::store::{Changes, Key, SaveError};
use minijinja::context;
use serde::Deserialize;
use serde_json::Value as Json;

use crate::Admin;
use crate::content::title_of;
use engine_core::i18n::fluent::Arg;

#[derive(Deserialize, Default)]
pub(crate) struct BackQ {
    back: Option<String>,
}

fn is_htmx(headers: &HeaderMap) -> bool {
    headers.get("hx-request").is_some()
}

pub(crate) async fn form(
    State(a): State<Admin>,
    headers: HeaderMap,
    uri: Uri,
    Path((ty, id, field)): Path<(String, i64, String)>,
    Query(q): Query<BackQ>,
) -> Response {
    let s = match a.require(&headers, &uri).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    let Some(t) = a.store().registry().get(&ty).cloned() else {
        return a.not_found(&s);
    };
    let s = match super::narrow(&a, s, &t.name, id).await {
        Ok(s) => s,
        Err(b) => {
            let (s, e) = *b;
            return a.error(&s, e);
        }
    };
    if !s.access.can(&t.name, Action::View) {
        return a.not_found(&s);
    }
    let Some(fd) = t
        .field(&field)
        .filter(|f| super::inline_kind(f.kind))
        .cloned()
    else {
        return a.not_found(&s);
    };
    if !s.access.can(&t.name, Action::Edit)
        || s.access.field(&t.name, &field, Action::Edit) != FieldAccess::Write
    {
        return a.forbidden(&s, &format!("change `{field}` of {ty} items"));
    }
    let item = match a.store().working(&t.name, &Key::Id(id)).await {
        Ok(Some(w)) => w.draft().clone(),
        Ok(None) => return a.not_found(&s),
        Err(e) => return a.error(&s, e),
    };
    let back = super::back_to(q.back.as_deref(), &format!("/admin/content/{ty}/"));
    let value = crate::forms::display(fd.kind, item.fields.get(&field).unwrap_or(&Json::Null));
    let ctx = context! {
        ty => context! { name => t.name, label => t.label },
        item => context! { id => item.id, title => title_of(&t, &item), version => item.version },
        field => context! {
            name => fd.name, label => crate::forms::label_of(&fd), kind => fd.kind.as_str(),
            options => fd.options, value, required => fd.required,
        },
        action => format!("/admin/content/{ty}/{id}/field/{field}/"),
        back,
        csrf => s.csrf,
    };
    if is_htmx(&headers) {
        return a.ui().page(StatusCode::OK, "admin/inline_form.html", ctx);
    }
    a.page(
        StatusCode::OK,
        "admin/inline_page.html",
        a.base(&s, &format!("{}: {}", t.label, title_of(&t, &item))),
        ctx,
    )
}

pub(crate) async fn save(
    State(a): State<Admin>,
    headers: HeaderMap,
    uri: Uri,
    Path((ty, id, field)): Path<(String, i64, String)>,
    Form(form): Form<FormData>,
) -> Response {
    let s = match a.require_post(&headers, &uri, &form).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    let Some(t) = a.store().registry().get(&ty).cloned() else {
        return a.not_found(&s);
    };
    let s = match super::narrow(&a, s, &t.name, id).await {
        Ok(s) => s,
        Err(b) => {
            let (s, e) = *b;
            return a.error(&s, e);
        }
    };
    if !s.access.can(&t.name, Action::View) {
        return a.not_found(&s);
    }
    let Some(fd) = t
        .field(&field)
        .filter(|f| super::inline_kind(f.kind))
        .cloned()
    else {
        return a.not_found(&s);
    };
    if !s.access.can(&t.name, Action::Edit)
        || s.access.field(&t.name, &field, Action::Edit) != FieldAccess::Write
    {
        return a.forbidden(&s, &format!("change `{field}` of {ty} items"));
    }
    let back = super::back_to(form.get("back"), &format!("/admin/content/{ty}/"));
    let Some(version) = form.get("_version").and_then(|v| v.parse::<i32>().ok()) else {
        return a.message(
            &s,
            StatusCode::BAD_REQUEST,
            "Form incomplete",
            "The form did not say which version it edited.",
        );
    };
    // A checkbox that is not ticked sends nothing.
    let raw = match fd.kind {
        engine_content::types::FieldKind::Boolean => {
            if form.get("value").is_some_and(|v| !v.is_empty()) {
                "true".to_string()
            } else {
                "false".to_string()
            }
        }
        _ => form.get("value").unwrap_or("").to_string(),
    };
    let saved = a
        .store()
        .save(
            &t.name,
            id,
            version,
            &Changes {
                within: s.access.limit(&t.name).cloned(),
                ..Changes::default().set(&field, Json::String(raw))
            },
            &Admin::actor(&s, &headers),
        )
        .await;
    let label = crate::forms::label_of(&fd);
    match saved {
        Ok(done) => {
            let staged = done.is_staged();
            let item = done.into_item();
            let title = title_of(&t, &item);
            let msg = if staged {
                engine_core::i18n::t(
                    "admin-inline-staged",
                    &[
                        ("field", Arg::Str(label.clone())),
                        ("title", Arg::Str(title)),
                    ],
                )
            } else {
                format!("{label} of “{title}” saved.")
            };
            if is_htmx(&headers) {
                let value = super::cell_text(&fd, item.fields.get(&field).unwrap_or(&Json::Null));
                let mut r = a.ui().page(
                    StatusCode::OK,
                    "admin/inline_cell.html",
                    context! {
                        value, staged, message => msg,
                        label, title => title_of(&t, &item),
                        href => format!("/admin/content/{ty}/{id}/field/{field}/?back={}", engine_auth::web::url_encode(&back)),
                    },
                );
                r.headers_mut()
                    .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
                return r;
            }
            a.flash_to(&back, engine_core::flash::Flash::success(msg))
        }
        Err(e) => {
            let conflict = matches!(e, SaveError::Conflict { .. });
            let why = super::bulk::why(e);
            if is_htmx(&headers) {
                return (
                    if conflict {
                        StatusCode::CONFLICT
                    } else {
                        StatusCode::UNPROCESSABLE_ENTITY
                    },
                    [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
                    format!(
                        "<p role=\"alert\">{} <a href=\"{}\">Reload the list</a>.</p>",
                        html_escape(&format!("{label} was not saved. {why}")),
                        html_escape(&back)
                    ),
                )
                    .into_response();
            }
            a.flash_to(
                &back,
                engine_core::flash::Flash::error(format!("{label} was not saved. {why}")),
            )
        }
    }
}

fn html_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let _ = engine_core::templates::escape_html(s, &mut out);
    out
}
