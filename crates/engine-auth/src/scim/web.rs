//! The SCIM routes under [`BASE`]: JSON in and out, a bearer token of their
//! own, no cookies. Bodies, pages and rates are bounded.

use std::collections::HashMap;
use std::sync::Arc;

use axum::Router;
use axum::body::Bytes;
use axum::extract::rejection::BytesRejection;
use axum::extract::{DefaultBodyLimit, Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use engine_core::limit::Limiter;
use engine_lifecycle::Actor;
use serde_json::{Value as Json, json};

use super::request::{self, GROUP, USER, UserInput};
use super::{MAX_PAGE, ScimError, ScimGroup, ScimUser};
use crate::Auth;
use crate::web::Client;

/// Where a client is pointed, under the site's address.
pub const BASE: &str = "/_engine/scim/v2";
/// The longest request body: a group of [`super::MAX_MEMBERS`] fits.
pub const MAX_BODY: usize = 1024 * 1024;

const LIST: &str = "urn:ietf:params:scim:api:messages:2.0:ListResponse";
const ERROR: &str = "urn:ietf:params:scim:api:messages:2.0:Error";

type Answer = Result<Response, ScimError>;

struct Inner {
    auth: Auth,
    per_token: Limiter,
    bad: Limiter,
}

#[derive(Clone)]
struct Scim(Arc<Inner>);

impl IntoResponse for ScimError {
    fn into_response(self) -> Response {
        let mut body = json!({
            "schemas": [ERROR], "status": self.status.to_string(), "detail": self.detail,
        });
        if let Some(k) = self.kind {
            body["scimType"] = json!(k);
        }
        let status = StatusCode::from_u16(self.status).unwrap_or(StatusCode::BAD_REQUEST);
        let mut r = answer(status, &body);
        if status == StatusCode::UNAUTHORIZED {
            r.headers_mut().insert(
                header::WWW_AUTHENTICATE,
                HeaderValue::from_static("Bearer realm=\"scim\""),
            );
        }
        if let Some(s) = self.retry_after {
            r.headers_mut().insert(header::RETRY_AFTER, s.into());
        }
        r
    }
}

fn answer(status: StatusCode, v: &Json) -> Response {
    let headers = [
        (header::CONTENT_TYPE, "application/scim+json; charset=utf-8"),
        (header::CACHE_CONTROL, "no-store"),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
    ];
    (status, headers, v.to_string()).into_response()
}

/// Who is asking, as the audit log names them.
async fn caller(s: &Scim, headers: &HeaderMap, client: &Client) -> Result<Actor, ScimError> {
    let secret = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split_once(' '))
        .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("bearer"))
        .map(|(_, t)| t.trim())
        .unwrap_or("");
    let limited = |wait| ScimError::later(429, "Too many requests; wait and try again.", wait);
    let Some((id, name)) = s.0.auth.scim_token(secret).await? else {
        let ip = client.net().unwrap_or_else(|| "unknown".into());
        s.0.bad.hit(&ip).map_err(limited)?;
        return Err(ScimError::new(
            401,
            None,
            "A valid SCIM token is needed: `Authorization: Bearer scim_...`.",
        ));
    };
    s.0.per_token.hit(&id.to_string()).map_err(limited)?;
    let request = headers.get("x-request-id").and_then(|v| v.to_str().ok());
    Ok(Actor::api(
        format!("SCIM client {name}"),
        engine_lifecycle::request_id(request),
    ))
}

fn body(b: Result<Bytes, BytesRejection>) -> Result<Json, ScimError> {
    let b = b.map_err(|e| {
        let status = e.status().as_u16();
        ScimError::new(status, None, "The request body is too long or broke off.")
    })?;
    serde_json::from_slice(&b).map_err(|_| ScimError::bad("invalidSyntax", "the body is not JSON"))
}

type Params = Query<HashMap<String, String>>;

/// A parameter of the query, whatever the case of its name.
fn param<'a>(q: &'a Params, name: &str) -> Option<&'a str> {
    q.iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

/// Leave out what `attributes` or `excludedAttributes` says, by top-level
/// name. `id` and `schemas` are always there.
fn project(mut v: Json, q: &Params) -> Json {
    let names = |s: &str| -> Vec<String> {
        s.split(',')
            .map(|n| {
                n.trim()
                    .split('.')
                    .next()
                    .unwrap_or("")
                    .to_ascii_lowercase()
            })
            .collect()
    };
    let only = param(q, "attributes").filter(|a| !a.is_empty()).map(names);
    let without = param(q, "excludedAttributes")
        .map(names)
        .unwrap_or_default();
    if let Some(m) = v.as_object_mut() {
        m.retain(|k, _| {
            let k = k.to_ascii_lowercase();
            k == "id"
                || k == "schemas"
                || (only.as_ref().is_none_or(|o| o.contains(&k)) && !without.contains(&k))
        });
    }
    v
}

fn wants(q: &Params, name: &str) -> bool {
    project(json!({ name: true }), q).get(name).is_some()
}

fn location(auth: &Auth, kind: &str, id: impl std::fmt::Display) -> String {
    format!("{}{BASE}/{kind}/{id}", auth.public_url())
}

fn user_json(auth: &Auth, u: &ScimUser) -> Json {
    let a = &u.user;
    let id = a.id.to_string();
    let groups: Vec<Json> = u
        .groups
        .iter()
        .map(|(g, name)| {
            json!({
                "value": g.to_string(), "display": name, "$ref": location(auth, "Groups", g),
            })
        })
        .collect();
    let mut v = json!({
        "schemas": [USER], "id": id, "userName": a.email,
        "displayName": a.name, "name": { "formatted": a.name },
        "emails": [{ "value": a.email, "type": "work", "primary": true }],
        "active": a.active, "groups": groups,
        "meta": { "resourceType": "User", "location": location(auth, "Users", &id) },
    });
    if !u.external_id.is_empty() {
        v["externalId"] = json!(u.external_id);
    }
    v
}

async fn group_json(auth: &Auth, g: &ScimGroup, q: &Params) -> Result<Json, ScimError> {
    let id = g.id.to_string();
    let mut v = json!({
        "schemas": [GROUP], "id": id, "displayName": g.name,
        "meta": { "resourceType": "Group", "location": location(auth, "Groups", &id) },
    });
    if let Some(x) = &g.external_id {
        v["externalId"] = json!(x);
    }
    // Not read when the client doesn't want them: there can be thousands.
    if wants(q, "members") {
        let members: Vec<Json> = auth
            .scim_members(g.id)
            .await?
            .into_iter()
            .map(|m| json!({ "value": m.to_string(), "type": "User" }))
            .collect();
        v["members"] = json!(members);
    }
    Ok(project(v, q))
}

/// How many resources to pass over, and how many to show.
fn page(q: &Params) -> Result<(i64, i64), ScimError> {
    if param(q, "sortBy").is_some() || param(q, "sortOrder").is_some() {
        return Err(ScimError::bad("invalidValue", "sorting is not supported"));
    }
    let number = |name: &str, default: i64| match param(q, name) {
        None => Ok(default),
        Some(v) => v
            .parse::<i64>()
            .map_err(|_| ScimError::bad("invalidValue", format!("`{name}` must be a number"))),
    };
    let start = number("startIndex", 1)?.max(1);
    let count = number("count", MAX_PAGE)?.clamp(0, MAX_PAGE);
    Ok((start - 1, count))
}

fn list(resources: Vec<Json>, total: i64, skip: i64) -> Response {
    answer(
        StatusCode::OK,
        &json!({
            "schemas": [LIST], "totalResults": total, "startIndex": skip + 1,
            "itemsPerPage": resources.len(), "Resources": resources,
        }),
    )
}

fn id_of(s: &str) -> Result<i64, ScimError> {
    request::id(s).ok_or_else(ScimError::not_found)
}

fn created(v: &Json) -> Response {
    let mut r = answer(StatusCode::CREATED, v);
    if let Some(l) = v["meta"]["location"].as_str()
        && let Ok(l) = HeaderValue::from_str(l)
    {
        r.headers_mut().insert(header::LOCATION, l);
    }
    r
}

// ----- users ------------------------------------------------------------------

async fn users(State(s): State<Scim>, client: Client, h: HeaderMap, q: Params) -> Answer {
    caller(&s, &h, &client).await?;
    let auth = &s.0.auth;
    let (skip, count) = page(&q)?;
    let (found, total) = match param(&q, "filter") {
        Some(f) => {
            let (attribute, value) = request::filter(f)?;
            let one = auth.find_scim_user(&attribute, &value).await?;
            let total = i64::from(one.is_some());
            let show = one.filter(|_| skip == 0 && count > 0);
            (show.into_iter().collect(), total)
        }
        None => auth.scim_users(skip, count).await?,
    };
    let found = found.iter().map(|u| project(user_json(auth, u), &q));
    Ok(list(found.collect(), total, skip))
}

async fn new_user(
    State(s): State<Scim>,
    client: Client,
    h: HeaderMap,
    q: Params,
    b: Result<Bytes, BytesRejection>,
) -> Answer {
    let by = caller(&s, &h, &client).await?;
    let input = UserInput::resource(&body(b)?)?;
    let u = s.0.auth.create_scim_user(&by, &input).await?;
    let whole = user_json(&s.0.auth, &u);
    let mut r = created(&whole);
    *r.body_mut() = project(whole, &q).to_string().into();
    Ok(r)
}

async fn user(
    State(s): State<Scim>,
    client: Client,
    h: HeaderMap,
    Path(id): Path<String>,
    q: Params,
) -> Answer {
    caller(&s, &h, &client).await?;
    let u = s.0.auth.scim_user(id_of(&id)?).await?;
    Ok(answer(
        StatusCode::OK,
        &project(user_json(&s.0.auth, &u), &q),
    ))
}

async fn change_user(
    s: Scim,
    by: Actor,
    id: &str,
    q: Params,
    input: Result<UserInput, ScimError>,
) -> Answer {
    let id = id_of(id)?;
    let u = s.0.auth.update_scim_user(&by, id, &input?).await?;
    Ok(answer(
        StatusCode::OK,
        &project(user_json(&s.0.auth, &u), &q),
    ))
}

async fn put_user(
    State(s): State<Scim>,
    client: Client,
    h: HeaderMap,
    Path(id): Path<String>,
    q: Params,
    b: Result<Bytes, BytesRejection>,
) -> Answer {
    let by = caller(&s, &h, &client).await?;
    let input = UserInput::resource(&body(b)?);
    change_user(s, by, &id, q, input).await
}

async fn patch_user(
    State(s): State<Scim>,
    client: Client,
    h: HeaderMap,
    Path(id): Path<String>,
    q: Params,
    b: Result<Bytes, BytesRejection>,
) -> Answer {
    let by = caller(&s, &h, &client).await?;
    let input = UserInput::patch(&body(b)?);
    change_user(s, by, &id, q, input).await
}

async fn delete_user(
    State(s): State<Scim>,
    client: Client,
    h: HeaderMap,
    Path(id): Path<String>,
) -> Answer {
    let by = caller(&s, &h, &client).await?;
    s.0.auth.delete_scim_user(&by, id_of(&id)?).await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

// ----- groups -----------------------------------------------------------------

async fn groups(State(s): State<Scim>, client: Client, h: HeaderMap, q: Params) -> Answer {
    caller(&s, &h, &client).await?;
    let auth = &s.0.auth;
    let (skip, count) = page(&q)?;
    let (found, total) = match param(&q, "filter") {
        Some(f) => {
            let (attribute, value) = request::filter(f)?;
            let one = auth.find_scim_group(&attribute, &value).await?;
            let total = i64::from(one.is_some());
            let show = one.filter(|_| skip == 0 && count > 0);
            (show.into_iter().collect(), total)
        }
        None => auth.scim_groups(skip, count).await?,
    };
    // A page of whole groups could be a hundred times ten thousand members:
    // a list has them only for the one group a filter finds.
    let mut q = q;
    if param(&q, "filter").is_none() {
        q.0.retain(|k, _| !k.eq_ignore_ascii_case("excludedAttributes"));
        q.0.insert("excludedAttributes".into(), "members".into());
    }
    let mut out = Vec::with_capacity(found.len());
    for g in &found {
        out.push(group_json(auth, g, &q).await?);
    }
    Ok(list(out, total, skip))
}

async fn new_group(
    State(s): State<Scim>,
    client: Client,
    h: HeaderMap,
    q: Params,
    b: Result<Bytes, BytesRejection>,
) -> Answer {
    let by = caller(&s, &h, &client).await?;
    let ops = request::group(&body(b)?)?;
    let g = s.0.auth.create_scim_group(&by, &ops).await?;
    let mut r = created(&json!({
        "meta": { "location": location(&s.0.auth, "Groups", g.id) },
    }));
    *r.body_mut() = group_json(&s.0.auth, &g, &q).await?.to_string().into();
    Ok(r)
}

async fn group(
    State(s): State<Scim>,
    client: Client,
    h: HeaderMap,
    Path(id): Path<String>,
    q: Params,
) -> Answer {
    caller(&s, &h, &client).await?;
    let g = s.0.auth.scim_group(id_of(&id)?).await?;
    Ok(answer(
        StatusCode::OK,
        &group_json(&s.0.auth, &g, &q).await?,
    ))
}

async fn put_group(
    State(s): State<Scim>,
    client: Client,
    h: HeaderMap,
    Path(id): Path<String>,
    q: Params,
    b: Result<Bytes, BytesRejection>,
) -> Answer {
    let by = caller(&s, &h, &client).await?;
    let ops = request::group(&body(b)?)?;
    let g = s.0.auth.update_scim_group(&by, id_of(&id)?, &ops).await?;
    Ok(answer(
        StatusCode::OK,
        &group_json(&s.0.auth, &g, &q).await?,
    ))
}

async fn patch_group(
    State(s): State<Scim>,
    client: Client,
    h: HeaderMap,
    Path(id): Path<String>,
    q: Params,
    b: Result<Bytes, BytesRejection>,
) -> Answer {
    let by = caller(&s, &h, &client).await?;
    let ops = request::group_patch(&body(b)?)?;
    let g = s.0.auth.update_scim_group(&by, id_of(&id)?, &ops).await?;
    Ok(answer(
        StatusCode::OK,
        &group_json(&s.0.auth, &g, &q).await?,
    ))
}

async fn delete_group(
    State(s): State<Scim>,
    client: Client,
    h: HeaderMap,
    Path(id): Path<String>,
) -> Answer {
    let by = caller(&s, &h, &client).await?;
    s.0.auth.delete_scim_group(&by, id_of(&id)?).await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

// ----- what this server can do --------------------------------------------------

fn provider_config(auth: &Auth) -> Json {
    let no = json!({ "supported": false });
    json!({
        "schemas": ["urn:ietf:params:scim:schemas:core:2.0:ServiceProviderConfig"],
        "patch": { "supported": true },
        "bulk": { "supported": false, "maxOperations": 0, "maxPayloadSize": 0 },
        "filter": { "supported": true, "maxResults": MAX_PAGE },
        "changePassword": no, "sort": no, "etag": no,
        "authenticationSchemes": [{
            "type": "oauthbearertoken", "name": "Bearer token", "primary": true,
            "description": "A SCIM token made in the site's admin, under Sign-in security.",
        }],
        "meta": {
            "resourceType": "ServiceProviderConfig",
            "location": format!("{}{BASE}/ServiceProviderConfig", auth.public_url()),
        },
    })
}

fn resource_types(auth: &Auth) -> Vec<Json> {
    [("User", "Users", USER), ("Group", "Groups", GROUP)]
        .map(|(name, path, schema)| {
            json!({
                "schemas": ["urn:ietf:params:scim:schemas:core:2.0:ResourceType"],
                "id": name, "name": name, "endpoint": format!("/{path}"), "schema": schema,
                "meta": {
                    "resourceType": "ResourceType",
                    "location": location(auth, "ResourceTypes", name),
                },
            })
        })
        .into()
}

fn schemas(auth: &Auth) -> Vec<Json> {
    let a = |name: &str, kind: &str, mutability: &str, required: bool, uniqueness: &str| {
        json!({
            "name": name, "type": kind, "multiValued": false, "required": required,
            "caseExact": false, "mutability": mutability, "returned": "default",
            "uniqueness": uniqueness,
        })
    };
    let rw = |name: &str, kind: &str| a(name, kind, "readWrite", false, "none");
    let complex = |name: &str, many: bool, mutability: &str, parts: Vec<Json>| {
        let mut v = a(name, "complex", mutability, false, "none");
        v["multiValued"] = json!(many);
        v["subAttributes"] = json!(parts);
        v
    };
    let ro = |name: &str, kind: &str| a(name, kind, "readOnly", false, "none");
    let user = vec![
        a("userName", "string", "readWrite", true, "server"),
        rw("displayName", "string"),
        complex(
            "name",
            false,
            "readWrite",
            vec![
                rw("formatted", "string"),
                a("givenName", "string", "writeOnly", false, "none"),
                a("familyName", "string", "writeOnly", false, "none"),
            ],
        ),
        complex(
            "emails",
            true,
            "readOnly",
            vec![
                ro("value", "string"),
                ro("type", "string"),
                ro("primary", "boolean"),
            ],
        ),
        rw("active", "boolean"),
        complex(
            "groups",
            true,
            "readOnly",
            vec![ro("value", "string"), ro("display", "string")],
        ),
    ];
    let group = vec![
        a("displayName", "string", "readWrite", true, "server"),
        complex(
            "members",
            true,
            "readWrite",
            vec![
                a("value", "string", "immutable", false, "none"),
                a("type", "string", "immutable", false, "none"),
            ],
        ),
    ];
    [(USER, "User", user), (GROUP, "Group", group)]
        .map(|(id, name, attributes)| {
            json!({
                "schemas": ["urn:ietf:params:scim:schemas:core:2.0:Schema"],
                "id": id, "name": name, "attributes": attributes,
                "meta": { "resourceType": "Schema", "location": location(auth, "Schemas", id) },
            })
        })
        .into()
}

async fn about(
    State(s): State<Scim>,
    client: Client,
    h: HeaderMap,
    Path(what): Path<String>,
) -> Answer {
    caller(&s, &h, &client).await?;
    let auth = &s.0.auth;
    let all = match what.as_str() {
        "ServiceProviderConfig" => return Ok(answer(StatusCode::OK, &provider_config(auth))),
        "ResourceTypes" => resource_types(auth),
        "Schemas" => schemas(auth),
        _ => return Err(ScimError::not_found()),
    };
    let total = all.len() as i64;
    Ok(list(all, total, 0))
}

async fn about_one(
    State(s): State<Scim>,
    client: Client,
    h: HeaderMap,
    Path((what, id)): Path<(String, String)>,
) -> Answer {
    caller(&s, &h, &client).await?;
    let all = match what.as_str() {
        "ResourceTypes" => resource_types(&s.0.auth),
        "Schemas" => schemas(&s.0.auth),
        _ => Vec::new(),
    };
    let one = all.into_iter().find(|v| v["id"] == id.as_str());
    let one = one.ok_or_else(ScimError::not_found)?;
    Ok(answer(StatusCode::OK, &one))
}

async fn wrong_method() -> ScimError {
    ScimError::new(405, None, "This resource doesn't take this method.")
}

/// The routes. Mounted only with `[auth.scim] enabled = true`.
pub fn router(auth: Auth) -> Router {
    let cfg = &auth.config().scim;
    let s = Scim(Arc::new(Inner {
        per_token: Limiter::per_minute(cfg.requests_per_minute),
        bad: Limiter::per_minute(cfg.bad_tokens_per_minute),
        auth,
    }));
    let user_list = get(users).post(new_user).fallback(wrong_method);
    let group_list = get(groups).post(new_group).fallback(wrong_method);
    let one_user = get(user)
        .put(put_user)
        .patch(patch_user)
        .delete(delete_user)
        .fallback(wrong_method);
    let one_group = get(group)
        .put(put_group)
        .patch(patch_group)
        .delete(delete_group)
        .fallback(wrong_method);
    Router::new()
        .route(&format!("{BASE}/Users"), user_list.clone())
        .route(&format!("{BASE}/Users/"), user_list)
        .route(&format!("{BASE}/Users/{{id}}"), one_user)
        .route(&format!("{BASE}/Groups"), group_list.clone())
        .route(&format!("{BASE}/Groups/"), group_list)
        .route(&format!("{BASE}/Groups/{{id}}"), one_group)
        .route(
            &format!("{BASE}/{{what}}"),
            get(about).fallback(wrong_method),
        )
        .route(
            &format!("{BASE}/{{what}}/{{id}}"),
            get(about_one).fallback(wrong_method),
        )
        .layer(DefaultBodyLimit::max(MAX_BODY))
        .with_state(s)
}
