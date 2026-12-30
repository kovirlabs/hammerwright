//! The OpenAPI document of the JSON API, served at
//! `GET /api/v1/openapi.json`.
//!
//! One table, [`ENDPOINTS`], is both the router ([`crate::web::router`]
//! builds its routes from it through [`routes`]) and the document
//! ([`document`]): a route can't exist without its entry, and an entry
//! can't exist without its route. The document is generic over content
//! types (`{ty}` is a path parameter), so it is the same for every site
//! and every caller and names none of the site's types; `GET /api/v1/`
//! lists the types a token may read.

use std::collections::BTreeMap;

use axum::http::Method;
use axum::routing::{MethodFilter, MethodRouter};
use serde_json::{Value as Json, json};

/// What an endpoint does: each one is one handler in [`crate::web`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Op {
    Index,
    OpenApi,
    List,
    Create,
    Get,
    Update,
    Delete,
}

/// One method on one path.
pub struct Endpoint {
    pub op: Op,
    pub method: Method,
    /// In the router's and OpenAPI's shared syntax (`{name}`).
    pub path: &'static str,
    pub id: &'static str,
    pub summary: &'static str,
    /// Needs `Authorization: Bearer wr_...`.
    pub token: bool,
    /// Status codes it answers besides the errors every endpoint shares,
    /// with the schema of the body (`None`: no body).
    pub answers: &'static [(u16, &'static str, Option<&'static str>)],
}

const LIST: &str = "/api/v1/content/{ty}/";
const ITEM: &str = "/api/v1/content/{ty}/{key}";

/// Every endpoint of the API, in document order.
pub const ENDPOINTS: &[Endpoint] = &[
    Endpoint {
        op: Op::Index,
        method: Method::GET,
        path: "/api/v1/",
        id: "index",
        summary: "The token's account and scopes, and the content types it may read.",
        token: true,
        answers: &[(200, "The caller and its types.", Some("Index"))],
    },
    Endpoint {
        op: Op::OpenApi,
        method: Method::GET,
        path: "/api/v1/openapi.json",
        id: "openapi",
        summary: "This document.",
        token: false,
        answers: &[(200, "The OpenAPI document.", None)],
    },
    Endpoint {
        op: Op::List,
        method: Method::GET,
        path: LIST,
        id: "listItems",
        summary: "A page of items of one type (`Link` header: next and prev).",
        token: true,
        answers: &[(200, "A page of items.", Some("Page"))],
    },
    Endpoint {
        op: Op::Create,
        method: Method::POST,
        path: LIST,
        id: "createItem",
        summary: "Create an item.",
        token: true,
        answers: &[
            (201, "The new item.", Some("Item")),
            (422, "Invalid fields: every error, by field.", Some("Error")),
        ],
    },
    Endpoint {
        op: Op::Get,
        method: Method::GET,
        path: ITEM,
        id: "getItem",
        summary: "One item, by id or slug (`ETag`: its version).",
        token: true,
        answers: &[(200, "The item.", Some("Item"))],
    },
    Endpoint {
        op: Op::Update,
        method: Method::PATCH,
        path: ITEM,
        id: "updateItem",
        summary: "Change the given fields. Name the version it is based on \
                  (`If-Match: \"3\"` or `\"version\": 3`). A change to a published \
                  item is staged as a draft (`\"staged\": true`); \
                  `\"status\": \"published\"` publishes it.",
        token: true,
        answers: &[
            (200, "The saved item.", Some("Item")),
            (
                409,
                "Changed since that version: the current one.",
                Some("Error"),
            ),
            (422, "Invalid fields: every error, by field.", Some("Error")),
            (428, "No version named.", Some("Error")),
        ],
    },
    Endpoint {
        op: Op::Delete,
        method: Method::DELETE,
        path: ITEM,
        id: "deleteItem",
        summary: "Delete an item. Name the version it is based on.",
        token: true,
        answers: &[
            (204, "Deleted.", None),
            (
                409,
                "Changed since that version: the current one.",
                Some("Error"),
            ),
            (423, "Under a legal hold: not deleted.", Some("Error")),
            (428, "No version named.", Some("Error")),
        ],
    },
];

/// The router of [`ENDPOINTS`], with `handler` giving each one's handler
/// (the API's own in [`crate::web::router`], stubs in the tests).
pub fn routes<S: Clone + Send + Sync + 'static>(
    handler: impl Fn(Op, MethodFilter) -> MethodRouter<S>,
) -> axum::Router<S> {
    let mut by_path: Vec<(&str, MethodRouter<S>)> = Vec::new();
    for e in ENDPOINTS {
        let filter = MethodFilter::try_from(e.method.clone()).expect("a routable method");
        let m = handler(e.op, filter);
        match by_path.iter_mut().find(|(p, _)| *p == e.path) {
            Some((_, have)) => *have = std::mem::take(have).merge(m),
            None => by_path.push((e.path, m)),
        }
    }
    by_path
        .into_iter()
        .fold(axum::Router::new(), |r, (p, m)| r.route(p, m))
}

/// The OpenAPI 3.1 document.
pub fn document() -> Json {
    let mut paths: BTreeMap<&str, serde_json::Map<String, Json>> = BTreeMap::new();
    for e in ENDPOINTS {
        let mut params = Vec::new();
        if e.path.contains("{ty}") {
            params.push(json!({
                "name": "ty", "in": "path", "required": true,
                "description": "A content type's name (`GET /api/v1/` lists them).",
                "schema": { "type": "string", "pattern": "^[a-z][a-z0-9_]{0,39}$" },
            }));
        }
        if e.path.contains("{key}") {
            params.push(json!({
                "name": "key", "in": "path", "required": true,
                "description": "The item's id or slug.",
                "schema": { "type": "string" },
            }));
        }
        if e.op == Op::List {
            for (name, ty, about) in [
                ("page", "integer", "Page number, from 1."),
                ("per_page", "integer", "Items per page, up to 100."),
                ("status", "string", "Only items with this status."),
                ("order", "string", "Sort order, e.g. `-published_at`."),
                ("term", "string", "Only items with this taxonomy term."),
                ("q", "string", "Full-text search."),
            ] {
                params.push(json!({
                    "name": name, "in": "query", "required": false,
                    "description": about, "schema": { "type": ty },
                }));
            }
        }
        if e.op == Op::Get {
            params.push(json!({
                "name": "draft", "in": "query", "required": false,
                "description": "The draft a change is based on: the one staged over a \
                                published item, if any (needs the right to edit).",
                "schema": { "type": "boolean" },
            }));
        }
        if matches!(e.op, Op::Update | Op::Delete) {
            params.push(json!({
                "name": "If-Match", "in": "header", "required": false,
                "description": "The version the change is based on, e.g. `\"3\"` \
                                (or `version` in the body).",
                "schema": { "type": "string" },
            }));
        }
        let mut responses = serde_json::Map::new();
        for (code, about, schema) in e.answers {
            let mut r = json!({ "description": about });
            if let Some(s) = schema {
                r["content"] = json!({ "application/json": {
                    "schema": { "$ref": format!("#/components/schemas/{s}") } } });
            } else if e.op == Op::OpenApi {
                r["content"] = json!({ "application/json": { "schema": { "type": "object" } } });
            }
            responses.insert(code.to_string(), r);
        }
        if e.token {
            for code in ["401", "403", "404", "429"] {
                responses.insert(
                    code.into(),
                    json!({ "$ref": format!("#/components/responses/E{code}") }),
                );
            }
        }
        let mut op = json!({
            "operationId": e.id,
            "summary": e.summary,
            "responses": responses,
        });
        if !params.is_empty() {
            op["parameters"] = Json::Array(params);
        }
        if matches!(e.op, Op::Create | Op::Update) {
            op["requestBody"] = json!({
                "required": true,
                "content": { "application/json": {
                    "schema": { "$ref": "#/components/schemas/Changes" } } },
            });
        }
        if !e.token {
            op["security"] = json!([]);
        }
        paths
            .entry(e.path)
            .or_default()
            .insert(e.method.as_str().to_ascii_lowercase(), op);
    }
    let error = |about: &str| {
        json!({ "description": about, "content": { "application/json": {
            "schema": { "$ref": "#/components/schemas/Error" } } } })
    };
    json!({
        "openapi": "3.1.0",
        "info": {
            "title": "Hammerwright content API",
            "version": "1",
            "description": "Content of the site's types. Fields the token's account \
                            may not read are left out; writing one it may not write is a \
                            403 naming it. Cookies are not accepted.",
        },
        "servers": [{ "url": "/" }],
        "security": [{ "token": [] }],
        "paths": paths,
        "components": {
            "securitySchemes": {
                "token": {
                    "type": "http", "scheme": "bearer",
                    "description": "An API token (`wr_...`), made in the admin or with \
                                    `engine api token`. Scopes: `read`, `write`, \
                                    `read:<type>`, `write:<type>`.",
                },
            },
            "responses": {
                "E401": error("No token, or a bad, expired or revoked one."),
                "E403": error("The token's account or scopes do not allow it."),
                "E404": error("No such type or item."),
                "E429": error("Too many requests (`Retry-After` says when to try again)."),
            },
            "schemas": {
                "Error": {
                    "type": "object", "required": ["error"],
                    "properties": { "error": {
                        "type": "object", "required": ["status", "code", "message"],
                        "properties": {
                            "status": { "type": "integer" },
                            "code": { "type": "string" },
                            "message": { "type": "string" },
                            "fields": { "type": "object",
                                        "additionalProperties": { "type": "string" } },
                            "errors": { "type": "array", "items": {
                                "type": "object",
                                "properties": { "field": { "type": "string" },
                                                "message": { "type": "string" } } } },
                        },
                        "additionalProperties": true,
                    } },
                },
                "Item": {
                    "type": "object",
                    "required": ["type", "id", "status", "version", "fields"],
                    "properties": {
                        "type": { "type": "string" },
                        "id": { "type": "integer" },
                        "slug": { "type": ["string", "null"] },
                        "status": { "type": "string" },
                        "version": { "type": "integer" },
                        "staged": { "type": "boolean",
                                    "description": "A draft over a published item, whose live \
                                                    version is unchanged (updates and \
                                                    `?draft=true` only)." },
                        "created_at": { "type": ["string", "null"] },
                        "updated_at": { "type": ["string", "null"] },
                        "published_at": { "type": ["string", "null"] },
                        "url": { "type": ["string", "null"] },
                        "fields": { "type": "object", "additionalProperties": true },
                    },
                },
                "Page": {
                    "type": "object",
                    "required": ["data", "page", "per_page", "total", "pages"],
                    "properties": {
                        "data": { "type": "array",
                                  "items": { "$ref": "#/components/schemas/Item" } },
                        "page": { "type": "integer" },
                        "per_page": { "type": "integer" },
                        "total": { "type": "integer" },
                        "pages": { "type": "integer" },
                        "next": { "type": ["string", "null"] },
                        "prev": { "type": ["string", "null"] },
                    },
                },
                "Changes": {
                    "type": "object",
                    "additionalProperties": false,
                    "properties": {
                        "slug": { "type": ["string", "null"] },
                        "status": { "enum": ["draft", "published", null] },
                        "locale": { "type": ["string", "null"],
                                    "description": "A new item's language (translatable types)." },
                        "group": { "type": ["integer", "null"],
                                   "description": "A new item's translation group." },
                        "version": { "type": ["integer", "null"],
                                     "description": "The version a change is based on." },
                        "fields": { "type": "object", "additionalProperties": true },
                    },
                },
                "Index": {
                    "type": "object",
                    "properties": {
                        "account": { "type": "object" },
                        "token": { "type": "object" },
                        "types": { "type": "array", "items": { "type": "object" } },
                    },
                },
            },
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use tower::ServiceExt as _;

    /// The router [`routes`] builds, each handler answering its op's name.
    fn stub() -> axum::Router {
        routes(|op, m| MethodRouter::new().on(m, move || async move { format!("{op:?}") }))
    }

    fn concrete(path: &str) -> String {
        path.replace("{ty}", "article").replace("{key}", "7")
    }

    async fn call(r: &axum::Router, method: &Method, path: &str) -> (StatusCode, String) {
        let req = Request::builder()
            .method(method.clone())
            .uri(path)
            .body(Body::empty())
            .unwrap();
        let res = r.clone().oneshot(req).await.unwrap();
        let status = res.status();
        let body = axum::body::to_bytes(res.into_body(), 1 << 16)
            .await
            .unwrap();
        (status, String::from_utf8_lossy(&body).into_owned())
    }

    #[tokio::test]
    async fn every_documented_operation_is_routed_and_nothing_else() {
        let r = stub();
        let doc = document();
        let all = [
            Method::GET,
            Method::POST,
            Method::PUT,
            Method::PATCH,
            Method::DELETE,
        ];
        let mut documented = 0;
        for (path, ops) in doc["paths"].as_object().unwrap() {
            for m in &all {
                let key = m.as_str().to_ascii_lowercase();
                let (status, body) = call(&r, m, &concrete(path)).await;
                match ops.get(&key) {
                    Some(op) => {
                        documented += 1;
                        assert_eq!(status, StatusCode::OK, "{m} {path}");
                        let e = ENDPOINTS
                            .iter()
                            .find(|e| e.id == op["operationId"])
                            .unwrap();
                        assert_eq!(body, format!("{:?}", e.op), "{m} {path}");
                    }
                    None => assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED, "{m} {path}"),
                }
            }
        }
        assert_eq!(documented, ENDPOINTS.len());
    }

    #[test]
    fn the_document_is_complete_and_consistent() {
        let doc = document();
        assert_eq!(doc["openapi"], "3.1.0");
        let text = doc.to_string();
        // Every reference resolves.
        for part in text.split("\"$ref\":\"#/").skip(1) {
            let ptr = part.split('"').next().unwrap();
            assert!(
                doc.pointer(&format!("/{ptr}")).is_some(),
                "dangling $ref {ptr}"
            );
        }
        let mut ids = std::collections::HashSet::new();
        for (path, ops) in doc["paths"].as_object().unwrap() {
            for (_, op) in ops.as_object().unwrap() {
                assert!(ids.insert(op["operationId"].as_str().unwrap().to_string()));
                // Each `{param}` in the path is declared, and only those.
                let declared: Vec<&str> = op["parameters"]
                    .as_array()
                    .map(|ps| {
                        ps.iter()
                            .filter(|p| p["in"] == "path")
                            .map(|p| p["name"].as_str().unwrap())
                            .collect()
                    })
                    .unwrap_or_default();
                let in_path: Vec<&str> = path
                    .split('{')
                    .skip(1)
                    .map(|s| s.split('}').next().unwrap())
                    .collect();
                assert_eq!(declared, in_path, "{path}");
            }
        }
        // Generic over types: no site's content is named.
        assert!(!text.contains("article"));
    }
}
