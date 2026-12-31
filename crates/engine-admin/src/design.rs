//! `GET /admin/api/components` and `GET /admin/api/tokens`: the component
//! catalogue of this build and site, and the site's design tokens, as JSON
//! for signed-in admin users (the visual editor's data; also handy for
//! tools). Signed-out requests get 401, accounts without admin rights 403,
//! both as JSON, never a redirect.

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};

use crate::Admin;

/// What the endpoints serve, computed when the server starts and kept as
/// JSON text: as a tree of values the catalogue takes several times the
/// memory, for an answer few servers are ever asked for.
#[derive(Debug, Clone)]
pub struct Design {
    components: Bytes,
    tokens: Bytes,
}

impl Design {
    /// From `engine_core::components::Catalogue::to_json()` and
    /// `engine_core::ui::tokens_json()`.
    pub fn new(components: &serde_json::Value, tokens: &serde_json::Value) -> Self {
        let text =
            |v: &serde_json::Value| Bytes::from(v.to_string().into_boxed_str().into_boxed_bytes());
        Design {
            components: text(components),
            tokens: text(tokens),
        }
    }

    /// The catalogue's components, read back.
    pub(crate) fn components(&self) -> Vec<serde_json::Value> {
        #[derive(serde::Deserialize)]
        struct Catalogue {
            components: Vec<serde_json::Value>,
        }
        serde_json::from_slice::<Catalogue>(&self.components)
            .map(|c| c.components)
            .unwrap_or_default()
    }
}

fn json(status: StatusCode, body: impl IntoResponse) -> Response {
    let mut r = (status, body).into_response();
    let h = r.headers_mut();
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    r
}

fn error(status: StatusCode, code: &str, message: &str) -> Response {
    json(
        status,
        Json(
            serde_json::json!({"error": {"status": status.as_u16(), "code": code, "message": message}}),
        ),
    )
}

async fn serve(a: &Admin, headers: &HeaderMap, pick: fn(&Design) -> &Bytes) -> Response {
    // The one admin gate (session, admin access, TOTP enrolment).
    if let Err(r) = crate::blocksapi::gated(a, headers).await {
        return *r;
    }
    let Some(d) = a.design() else {
        return error(StatusCode::NOT_FOUND, "not_found", "Not available.");
    };
    let text = [(header::CONTENT_TYPE, "application/json")];
    json(StatusCode::OK, (text, pick(d).clone()))
}

async fn components(State(a): State<Admin>, headers: HeaderMap) -> Response {
    serve(&a, &headers, |d| &d.components).await
}

async fn tokens(State(a): State<Admin>, headers: HeaderMap) -> Response {
    serve(&a, &headers, |d| &d.tokens).await
}

pub(crate) fn routes(r: Router<Admin>) -> Router<Admin> {
    r.route("/admin/api/components", get(components))
        .route("/admin/api/tokens", get(tokens))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_catalogue_is_served_as_it_was_and_read_back() {
        let components = serde_json::json!({
            "engine": "1",
            "groups": [],
            "components": [{"name": "tabs", "editor": {"icon": "tabs"}, "label": "Tabs \u{e9}"}],
        });
        let tokens = serde_json::json!({"color": {"accent": "#123"}});
        let d = Design::new(&components, &tokens);
        // Byte for byte what axum's `Json` writes for the tree.
        assert_eq!(d.components, serde_json::to_vec(&components).unwrap());
        assert_eq!(d.tokens, serde_json::to_vec(&tokens).unwrap());
        assert_eq!(
            d.components(),
            *components["components"].as_array().unwrap()
        );
    }
}
