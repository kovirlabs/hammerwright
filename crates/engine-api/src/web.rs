//! The `/api/v1/` routes.

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::Router;
use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use engine_auth::{Access, Action, Auth, FieldAccess, User};
#[cfg(feature = "roles")]
use engine_content::scope;
use engine_content::store::{Changes, Item, Key, ListQuery, SaveError, Status};
use engine_content::types::TypeDef;
use engine_content::{ContentSite, Store};
use engine_core::web::Client;
use serde::Deserialize;
use serde_json::{Map, Value as Json, json};

use crate::ApiConfig;
use crate::limit::Limiter;
use crate::tokens::{self, Token, TokenStore};

/// An error answer: `{"error": {"status", "code", "message", ...}}`.
#[derive(Debug)]
pub struct ApiError {
    pub status: StatusCode,
    pub code: &'static str,
    pub message: String,
    pub extra: Map<String, Json>,
    pub retry_after: Option<u64>,
    /// A token was sent and is no good (RFC 6750's `invalid_token`).
    pub invalid_token: bool,
    /// Where a `401` says how to get a token (RFC 9728), with `oauth` on.
    pub resource_metadata: Option<String>,
}

impl ApiError {
    pub fn new(status: StatusCode, code: &'static str, message: impl Into<String>) -> Self {
        ApiError {
            status,
            code,
            message: message.into(),
            extra: Map::new(),
            retry_after: None,
            invalid_token: false,
            resource_metadata: None,
        }
    }

    fn with(mut self, k: &str, v: Json) -> Self {
        self.extra.insert(k.into(), v);
        self
    }

    /// A failure: `503` with `Retry-After` if its cause is that the
    /// database is unavailable (by the error's chain), `507` if the
    /// disk is full, else `500`.
    fn internal(e: impl Into<anyhow::Error>) -> Self {
        let e = e.into();
        eprintln!("api: {e:#}");
        if engine_db::health::is_unavailable_any(&e) {
            let mut r = if engine_db::health::accounts_moving(&e) {
                ApiError::new(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "maintenance",
                    "Account changes are paused while this site's accounts are moved; try again \
                     shortly.",
                )
            } else {
                ApiError::new(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "unavailable",
                    "The database is unavailable; try again shortly.",
                )
            };
            r.retry_after = Some(30);
            return r;
        }
        if engine_core::storage::is_full(&e) {
            return ApiError::new(
                StatusCode::INSUFFICIENT_STORAGE,
                "storage_full",
                "The server is out of storage space for new data; nothing was saved.",
            );
        }
        ApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal",
            "The server could not finish this request.",
        )
    }

    /// A list query that failed: the query's own validation message (an
    /// unknown field or order) is the client's to see, `400`; a failure
    /// while running it (anything from the database) is [`Self::internal`].
    fn query(e: anyhow::Error) -> Self {
        if e.chain().any(|c| c.is::<sqlx::Error>()) || engine_db::health::is_unavailable_any(&e) {
            return Self::internal(e);
        }
        ApiError::new(StatusCode::BAD_REQUEST, "bad_query", format!("{e:#}"))
    }

    fn not_found() -> Self {
        ApiError::new(StatusCode::NOT_FOUND, "not_found", "No such item.")
    }

    fn forbidden(what: &str) -> Self {
        ApiError::new(
            StatusCode::FORBIDDEN,
            "forbidden",
            format!("This token or its account may not {what}."),
        )
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let mut body = Map::new();
        body.insert("status".into(), json!(self.status.as_u16()));
        body.insert("code".into(), json!(self.code));
        body.insert("message".into(), json!(self.message));
        body.extend(self.extra);
        let mut r = json_response(self.status, &json!({ "error": body }));
        if self.status == StatusCode::UNAUTHORIZED {
            let mut v = String::from("Bearer realm=\"api\"");
            if self.invalid_token {
                v.push_str(", error=\"invalid_token\"");
            }
            if let Some(at) = self.resource_metadata {
                v.push_str(&format!(", resource_metadata=\"{at}\""));
            }
            if let Ok(v) = HeaderValue::from_str(&v) {
                r.headers_mut().insert(header::WWW_AUTHENTICATE, v);
            }
        }
        if let Some(s) = self.retry_after
            && let Ok(v) = HeaderValue::from_str(&s.to_string())
        {
            r.headers_mut().insert(header::RETRY_AFTER, v);
        }
        r
    }
}

pub(crate) fn json_response(status: StatusCode, v: &Json) -> Response {
    let mut r = (
        status,
        serde_json::to_string(v).unwrap_or_else(|_| "{}".into()),
    )
        .into_response();
    let h = r.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json; charset=utf-8"),
    );
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    r
}

type ApiResult = Result<Response, ApiError>;

struct Inner {
    tokens: TokenStore,
    auth: Auth,
    store: Store,
    site: ContentSite,
    cfg: ApiConfig,
    per_token: Limiter,
    bad: Limiter,
    #[cfg(feature = "oauth")]
    oauth: Option<crate::oauth::OAuth>,
}

#[derive(Clone)]
pub struct Api {
    inner: Arc<Inner>,
}

impl Api {
    pub fn new(auth: Auth, store: Store, site: ContentSite, cfg: ApiConfig) -> Self {
        let tokens = TokenStore::new(auth.db().clone());
        Api {
            inner: Arc::new(Inner {
                tokens,
                auth,
                store,
                site,
                per_token: Limiter::per_minute(cfg.requests_per_minute),
                bad: Limiter::per_minute(cfg.bad_tokens_per_minute),
                cfg,
                #[cfg(feature = "oauth")]
                oauth: None,
            }),
        }
    }

    /// Take apps' access tokens too (before the router is made).
    #[cfg(feature = "oauth")]
    pub fn with_oauth(mut self, o: crate::oauth::OAuth) -> Self {
        Arc::get_mut(&mut self.inner)
            .expect("not shared before the router")
            .oauth = Some(o);
        self
    }

    pub fn tokens(&self) -> &TokenStore {
        &self.inner.tokens
    }
}

/// Who is calling.
struct Caller {
    token: Token,
    /// What the token is, for the audit log.
    kind: &'static str,
    user: User,
    access: Access,
}

impl Caller {
    fn can(&self, ty: &str, a: Action) -> bool {
        tokens::can(&self.access, &self.token, ty, a)
    }

    /// The token and the account's role allow `a` on the type, or on the
    /// part of it the role is limited to.
    fn role_can(&self, ty: &str, a: Action) -> bool {
        self.token.allows(ty, a) && self.access.role_can(ty, a)
    }

    /// The token allows `a` on the type and the account may do it on some
    /// item (a role, or an object grant on at least one).
    fn can_some(&self, ty: &str, a: Action) -> bool {
        self.token.allows(ty, a) && self.access.can_some(ty, a)
    }

    /// The caller's rights on one item: the account's object grants on it
    /// added (one query; none when the roles allow the whole type).
    ///
    /// A limited role's rights count when its limits cover the item: the
    /// live version to read it, and with `draft` (to read the draft or
    /// change anything) also the draft staged over it (one more query, for
    /// limited roles only).
    async fn for_item(
        self,
        api: &Api,
        t: &TypeDef,
        item: &Item,
        draft: bool,
    ) -> Result<Caller, ApiError> {
        #[cfg(feature = "roles")]
        {
            let ty = t.name.as_str();
            let covered = match self.access.limit(ty) {
                Some(scope) if draft => api
                    .inner
                    .store
                    .working(ty, &Key::Id(item.id))
                    .await
                    .map_err(ApiError::internal)?
                    .is_some_and(|w| scope::covers_working(scope, t, &w)),
                Some(scope) => scope::covers(scope, t, item),
                None if self.access.objects.contains_key(ty) => true,
                None => return Ok(self),
            };
            let g = engine_auth::objects::actions_on_one(
                api.inner.store.db(),
                &self.access,
                ty,
                item.id,
            )
            .await
            .map_err(ApiError::internal)?;
            let mut c = self;
            c.access = c.access.for_item(ty, g, |_| covered);
            Ok(c)
        }
        #[cfg(not(feature = "roles"))]
        {
            let _ = (api, t, item, draft);
            Ok(self)
        }
    }

    /// Refuse `a` on the item this caller was narrowed to
    /// ([`Self::for_item`]): not found if it may not even see it.
    fn check_item(&self, ty: &str, a: Action) -> Result<(), ApiError> {
        if !self.can(ty, Action::View) {
            return Err(ApiError::not_found());
        }
        if !self.can(ty, a) {
            return Err(ApiError::forbidden(&format!(
                "{} this `{ty}` item",
                a.as_str()
            )));
        }
        Ok(())
    }

    /// The token in the audit log: an app by its name.
    fn label(&self) -> String {
        match self.kind {
            APP => self.token.name.clone(),
            _ => format!("{}…", self.token.prefix),
        }
    }

    /// Who a change is made by (the audit log's actor, the revision's
    /// author), with the request's id.
    fn actor(&self, headers: &HeaderMap) -> engine_content::store::Actor {
        engine_content::store::Actor::api(
            format!("{} ({} {})", self.user.email, self.kind, self.label()),
            engine_content::lifecycle::request_id(
                headers.get("x-request-id").and_then(|v| v.to_str().ok()),
            ),
        )
    }
}

const API_TOKEN: &str = "API token";
/// An app's access token (`oauth` feature).
const APP: &str = "app";

/// The live token with this secret, and its kind.
async fn verified(i: &Inner, secret: &str) -> anyhow::Result<Option<(Token, &'static str)>> {
    #[cfg(feature = "oauth")]
    if crate::oauth::looks_like_access_token(secret) {
        return Ok(match &i.oauth {
            Some(o) => o.verify(secret).await?.map(|t| (t, APP)),
            None => None,
        });
    }
    Ok(i.tokens.verify(secret).await?.map(|t| (t, API_TOKEN)))
}

async fn caller(api: &Api, headers: &HeaderMap, client: &Client) -> Result<Caller, ApiError> {
    let i = &api.inner;
    let ip = client.net().unwrap_or_else(|| "unknown".into());
    let secret = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(str::trim);
    let bad = |msg: &str| -> ApiError {
        match i.bad.hit(&format!("ip:{ip}")) {
            Err(wait) => {
                let mut e = ApiError::new(
                    StatusCode::TOO_MANY_REQUESTS,
                    "rate_limited",
                    "Too many requests without a valid token. Wait and try again.",
                );
                e.retry_after = Some(wait);
                e
            }
            Ok(()) => {
                let mut e = ApiError::new(StatusCode::UNAUTHORIZED, "unauthorized", msg);
                e.invalid_token = secret.is_some();
                #[cfg(feature = "oauth")]
                if let Some(o) = &i.oauth {
                    let path = crate::oauth::web::API_RESOURCE;
                    e.resource_metadata = Some(format!("{}{path}", o.issuer()));
                }
                e
            }
        }
    };
    let Some(secret) = secret else {
        return Err(bad(
            "Send an API token: `Authorization: Bearer wr_...` (made in the admin).",
        ));
    };
    let (token, kind) = match verified(i, secret).await {
        Ok(Some(t)) => t,
        Ok(None) => return Err(bad("The token is not valid: unknown, revoked or expired.")),
        Err(e) => return Err(ApiError::internal(e)),
    };
    if let Err(wait) = i.per_token.hit(&format!("{kind}:{}", token.id)) {
        let mut e = ApiError::new(
            StatusCode::TOO_MANY_REQUESTS,
            "rate_limited",
            format!(
                "This token made more than {} requests in a minute.",
                i.cfg.requests_per_minute
            ),
        );
        e.retry_after = Some(wait);
        return Err(e);
    }
    let user = match i.auth.user(token.user_id).await {
        Ok(Some(u)) if u.active => u,
        Ok(_) => return Err(bad("The token's account is blocked.")),
        Err(e) => return Err(ApiError::internal(e)),
    };
    let access = i.auth.access(&user).await.map_err(ApiError::internal)?;
    Ok(Caller {
        token,
        kind,
        user,
        access,
    })
}

fn type_of<'a>(api: &'a Api, c: &Caller, ty: &str, a: Action) -> Result<&'a TypeDef, ApiError> {
    let Some(t) = api.inner.store.registry().get(ty) else {
        return Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "unknown_type",
            format!("There is no content type `{ty}`."),
        ));
    };
    // A type the caller may not even view does not exist for them. Object
    // grants count: an item the account was given opens its type, and
    // each item is checked again on its own.
    if !c.can_some(&t.name, Action::View) {
        return Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "unknown_type",
            format!("There is no content type `{ty}`."),
        ));
    }
    // No object grant gives `create`; a limited role may create, and the
    // save checks that the new item is inside its limits.
    if !c.can_some(&t.name, a) {
        let what = match a {
            Action::Create => "create",
            Action::Edit => "change",
            Action::Delete => "delete",
            Action::Publish => "publish",
            Action::View => "read",
        };
        return Err(ApiError::forbidden(&format!("{what} `{}` items", t.name)));
    }
    Ok(t)
}

/// An item as JSON, without the fields the caller may not read.
fn item_json(api: &Api, c: &Caller, t: &TypeDef, item: &Item) -> Json {
    let mut fields = Map::new();
    for (name, v) in item.input_fields(t) {
        if c.access.field(&t.name, &name, Action::View) != FieldAccess::None {
            fields.insert(name, v);
        }
    }
    json!({
        "type": t.name,
        "id": item.id,
        "slug": item.slug,
        "status": item.status.as_str(),
        "version": item.version,
        "created_at": item.created_at,
        "updated_at": item.updated_at,
        "published_at": item.published_at,
        "url": api.inner.site.item_path(item),
        "fields": fields,
    })
}

fn with_etag(mut r: Response, version: i32) -> Response {
    if let Ok(v) = HeaderValue::from_str(&format!("\"{version}\"")) {
        r.headers_mut().insert(header::ETAG, v);
    }
    r
}

// ----- routes -------------------------------------------------------------------

async fn index(State(api): State<Api>, headers: HeaderMap, client: Client) -> ApiResult {
    let c = caller(&api, &headers, &client).await?;
    let types: Vec<Json> = api
        .inner
        .store
        .registry()
        .types()
        .filter(|t| c.can_some(&t.name, Action::View))
        .map(|t| {
            json!({
                "name": t.name, "label": t.label, "singleton": t.singleton,
                "url": format!("/api/v1/content/{}/", t.name),
                "can": {
                    "create": c.role_can(&t.name, Action::Create),
                    "edit": c.role_can(&t.name, Action::Edit),
                    "delete": c.role_can(&t.name, Action::Delete),
                    "publish": c.role_can(&t.name, Action::Publish),
                },
            })
        })
        .collect();
    Ok(json_response(
        StatusCode::OK,
        &json!({
            "account": { "id": c.user.id, "email": c.user.email },
            "token": { "name": c.token.name, "scopes": c.token.scopes, "expires_at": c.token.expires_at },
            "types": types,
        }),
    ))
}

#[derive(Deserialize)]
struct ListQ {
    page: Option<i64>,
    per_page: Option<i64>,
    status: Option<String>,
    order: Option<String>,
    term: Option<String>,
    q: Option<String>,
}

async fn list(
    State(api): State<Api>,
    headers: HeaderMap,
    client: Client,
    Path(ty): Path<String>,
    q: Result<Query<ListQ>, axum::extract::rejection::QueryRejection>,
) -> ApiResult {
    let c = caller(&api, &headers, &client).await?;
    let t = type_of(&api, &c, &ty, Action::View)?.clone();
    let Query(q) =
        q.map_err(|e| ApiError::new(StatusCode::BAD_REQUEST, "bad_query", e.body_text()))?;
    let per_page = q.per_page.unwrap_or(20);
    if !(1..=100).contains(&per_page) {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "bad_query",
            "per_page must be between 1 and 100",
        ));
    }
    let status = match q.status.as_deref().unwrap_or("published") {
        "published" => Some(Status::Published),
        "draft" => Some(Status::Draft),
        "all" => None,
        _ => {
            return Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                "bad_query",
                "status is published, draft or all",
            ));
        }
    };
    // Sorting, searching or filtering by a field the caller may not read
    // would leak it (try values, watch the order or the rows): refused.
    let hidden = |f: &str| c.access.field(&t.name, f, Action::View) == FieldAccess::None;
    if let Some(o) = q.order.as_deref() {
        let name = o.strip_prefix('-').unwrap_or(o);
        let field = if name == "title" {
            t.title_field.as_deref()
        } else {
            t.field(name).map(|f| f.name.as_str())
        };
        if field.is_some_and(hidden) {
            return Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                "bad_query",
                format!("cannot order by `{name}`: this account may not read it"),
            ));
        }
    }
    if q.q.as_deref().is_some_and(|x| !x.trim().is_empty())
        && t.title_field.as_deref().is_some_and(hidden)
    {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "bad_query",
            "cannot search titles: this account may not read them",
        ));
    }
    if q.term.is_some()
        && t.fields
            .iter()
            .filter(|f| f.kind == engine_content::types::FieldKind::Terms)
            .any(|f| hidden(&f.name))
    {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "bad_query",
            "cannot filter by term: this account may not read the terms",
        ));
    }
    let mut lq = ListQuery {
        status,
        limit: Some(per_page),
        offset: 0,
        order: q.order.clone().unwrap_or_else(|| "newest".into()),
        term: q.term.clone(),
        search: q.q.clone(),
        ..Default::default()
    };
    // Only the items the role's limits cover and those object grants
    // open, when the roles do not open the whole type (filtered in SQL).
    if c.access.needs_item_filter(&t.name) {
        lq.granted = Some(engine_content::store::Granted {
            user_id: c.access.user_id.unwrap_or(0),
            roles: c.access.roles.clone(),
            action: "view",
            within: c
                .access
                .limit(&t.name)
                .filter(|_| c.access.role_can(&t.name, Action::View))
                .cloned(),
        });
    }
    let store = &api.inner.store;
    let total = store.count(&t.name, &lq).await.map_err(ApiError::query)?;
    let pages = ((total + per_page - 1) / per_page).max(1);
    let page = q.page.unwrap_or(1).clamp(1, pages);
    lq.offset = (page - 1) * per_page;
    let items = store.list(&t.name, &lq).await.map_err(ApiError::internal)?;
    let url = |p: i64| {
        let mut s = format!("/api/v1/content/{}/?page={p}&per_page={per_page}", t.name);
        if let Some(st) = &q.status {
            s.push_str(&format!("&status={st}"));
        }
        s
    };
    let next = (page < pages).then(|| url(page + 1));
    let prev = (page > 1).then(|| url(page - 1));
    let data: Vec<Json> = items.iter().map(|i| item_json(&api, &c, &t, i)).collect();
    let mut r = json_response(
        StatusCode::OK,
        &json!({
            "data": data, "page": page, "per_page": per_page, "total": total, "pages": pages,
            "next": next, "prev": prev,
        }),
    );
    let mut links = Vec::new();
    if let Some(n) = &next {
        links.push(format!("<{n}>; rel=\"next\""));
    }
    if let Some(p) = &prev {
        links.push(format!("<{p}>; rel=\"prev\""));
    }
    if !links.is_empty()
        && let Ok(v) = HeaderValue::from_str(&links.join(", "))
    {
        r.headers_mut().insert(header::LINK, v);
    }
    Ok(r)
}

async fn find(api: &Api, t: &TypeDef, key: &str) -> Result<Item, ApiError> {
    api.inner
        .store
        .get(&t.name, &Key::parse(key), None)
        .await
        .map_err(ApiError::internal)?
        .ok_or_else(ApiError::not_found)
}

async fn get_one(
    State(api): State<Api>,
    headers: HeaderMap,
    client: Client,
    Path((ty, key)): Path<(String, String)>,
    Query(q): Query<DraftQ>,
) -> ApiResult {
    let c = caller(&api, &headers, &client).await?;
    let t = type_of(&api, &c, &ty, Action::View)?.clone();
    let item = find(&api, &t, &key).await?;
    let c = c.for_item(&api, &t, &item, q.draft).await?;
    c.check_item(&t.name, Action::View)?;
    if q.draft {
        // Work in progress: for those who may change the item.
        c.check_item(&t.name, Action::Edit)?;
        let w = api
            .inner
            .store
            .working(&t.name, &Key::Id(item.id))
            .await
            .map_err(ApiError::internal)?
            .ok_or_else(ApiError::not_found)?;
        let d = w.draft();
        return Ok(with_etag(
            json_response(
                StatusCode::OK,
                &draft_json(&api, &c, &t, d, w.is_staged().then_some(&w.live)),
            ),
            d.version,
        ));
    }
    Ok(with_etag(
        json_response(StatusCode::OK, &item_json(&api, &c, &t, &item)),
        item.version,
    ))
}

/// `?draft=true` on an item: the draft a change is based on.
#[derive(Deserialize)]
struct DraftQ {
    #[serde(default)]
    draft: bool,
}

/// [`item_json`] of a draft or item as an editor sees it: `staged` says
/// whether it waits over the live page, whose address `url` then is.
fn draft_json(api: &Api, c: &Caller, t: &TypeDef, item: &Item, live: Option<&Item>) -> Json {
    let staged = live.is_some();
    let mut j = item_json(api, c, t, item);
    if let Some(l) = live {
        j["url"] = json!(api.inner.site.item_path(l));
    }
    j["staged"] = json!(staged);
    j
}

/// A write's body: `{"fields": {...}, "slug": ..., "status": ..., "version": ...}`.
struct Body {
    fields: Map<String, Json>,
    slug: Option<String>,
    status: Option<Status>,
    version: Option<i32>,
    /// A new item's language and translation group (translatable types).
    locale: Option<String>,
    group: Option<i64>,
}

fn parse_body(bytes: &[u8]) -> Result<Body, ApiError> {
    let bad = |m: String| ApiError::new(StatusCode::BAD_REQUEST, "bad_json", m);
    let v: Json =
        serde_json::from_slice(bytes).map_err(|e| bad(format!("The body is not JSON: {e}")))?;
    let Json::Object(mut m) = v else {
        return Err(bad("The body must be a JSON object".into()));
    };
    let fields = match m.remove("fields") {
        None => Map::new(),
        Some(Json::Object(f)) => f,
        Some(_) => return Err(bad("`fields` must be an object".into())),
    };
    let slug = match m.remove("slug") {
        None | Some(Json::Null) => None,
        Some(Json::String(s)) => Some(s),
        Some(_) => return Err(bad("`slug` must be text".into())),
    };
    let status = match m.remove("status") {
        None | Some(Json::Null) => None,
        Some(Json::String(s)) => {
            Some(Status::parse(&s).ok_or_else(|| bad("`status` is draft or published".into()))?)
        }
        Some(_) => return Err(bad("`status` is draft or published".into())),
    };
    let version = match m.remove("version") {
        None | Some(Json::Null) => None,
        Some(v) => Some(
            v.as_i64()
                .and_then(|n| i32::try_from(n).ok())
                .ok_or_else(|| bad("`version` must be a number".into()))?,
        ),
    };
    let locale = match m.remove("locale") {
        None | Some(Json::Null) => None,
        Some(Json::String(s)) => Some(s),
        Some(_) => return Err(bad("`locale` must be a language tag".into())),
    };
    let group = match m.remove("group") {
        None | Some(Json::Null) => None,
        Some(v) => Some(
            v.as_i64()
                .ok_or_else(|| bad("`group` must be a number".into()))?,
        ),
    };
    if let Some(k) = m.keys().next() {
        return Err(bad(format!(
            "unknown key `{k}`: the body has `fields`, `slug`, `status`, `version`, `locale` \
             and `group`"
        )));
    }
    Ok(Body {
        fields,
        slug,
        status,
        version,
        locale,
        group,
    })
}

/// The version a change is based on: `If-Match: "3"` (or `3`), else the
/// body's `version`.
fn expected_version(headers: &HeaderMap, body: Option<i32>) -> Result<i32, ApiError> {
    if let Some(v) = headers.get(header::IF_MATCH) {
        let s = v.to_str().unwrap_or("").trim().trim_start_matches("W/");
        return s.trim_matches('"').parse::<i32>().map_err(|_| {
            ApiError::new(
                StatusCode::BAD_REQUEST,
                "bad_version",
                "If-Match must be the item's version, e.g. \"3\" (its ETag)",
            )
        });
    }
    body.ok_or_else(|| {
        ApiError::new(
            StatusCode::PRECONDITION_REQUIRED,
            "version_required",
            "Say which version you changed: send `If-Match: \"<version>\"` (the ETag of the item) \
             or `\"version\"` in the body. This keeps two writers from overwriting each other.",
        )
    })
}

/// Refuse fields the caller may not write; build the changes.
fn changes(c: &Caller, t: &TypeDef, b: Body, a: Action) -> Result<Changes, ApiError> {
    let blocked: Vec<String> = b
        .fields
        .keys()
        .filter(|k| t.field(k).is_some())
        .filter(|k| c.access.field(&t.name, k, a) != FieldAccess::Write)
        .cloned()
        .collect();
    if !blocked.is_empty() {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "field_forbidden",
            format!(
                "This account may not write: {}. Nothing was saved.",
                blocked.join(", ")
            ),
        )
        .with("fields", json!(blocked)));
    }
    if b.status.is_some() && !c.can(&t.name, Action::Publish) {
        return Err(ApiError::forbidden(&format!(
            "publish or unpublish `{}` items",
            t.name
        )));
    }
    Ok(Changes {
        fields: b.fields.into_iter().collect(),
        slug: b.slug,
        status: b.status,
        locale: b.locale,
        group: b.group,
        source_version: None,
        rebase: None,
        within: c.access.limit(&t.name).cloned(),
    })
}

fn save_error(e: SaveError) -> ApiError {
    match e {
        SaveError::Invalid(errs) => {
            // `fields`: the first message per field; `errors`: every one,
            // in order (a field can break several rules).
            let mut fields = Map::new();
            let mut list = Vec::new();
            for (k, v) in errs.0 {
                list.push(json!({ "field": k, "message": v }));
                fields.entry(k).or_insert(json!(v));
            }
            ApiError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "invalid",
                "Some values were not accepted. Nothing was saved.",
            )
            .with("fields", Json::Object(fields))
            .with("errors", Json::Array(list))
        }
        SaveError::Conflict {
            expected, current, ..
        } => ApiError::new(
            StatusCode::CONFLICT,
            "conflict",
            format!(
                "The item was changed by someone else: you sent version {expected}, it is now at \
                 version {current}. Read it again (with ?draft=true: a draft may be staged over it) and \
                 apply your change to the new version."
            ),
        )
        .with("current_version", json!(current)),
        SaveError::NotFound { .. } => ApiError::not_found(),
        // Not which hold, nor why: that is the admins' to know.
        SaveError::Held(_) => ApiError::new(
            StatusCode::LOCKED,
            "legal_hold",
            "The item is under a legal hold: it can be changed, but not deleted.",
        ),
        SaveError::Other(e) => ApiError::internal(e),
    }
}

async fn create(
    State(api): State<Api>,
    headers: HeaderMap,
    client: Client,
    Path(ty): Path<String>,
    body: Bytes,
) -> ApiResult {
    let mut c = caller(&api, &headers, &client).await?;
    let t = type_of(&api, &c, &ty, Action::Create)?.clone();
    c.access = c.access.for_new(&t.name);
    let b = parse_body(&body)?;
    let ch = changes(&c, &t, b, Action::Create)?;
    let item = api
        .inner
        .store
        .create(&t.name, &ch, &c.actor(&headers))
        .await
        .map_err(save_error)?;
    let mut r = with_etag(
        json_response(StatusCode::CREATED, &item_json(&api, &c, &t, &item)),
        item.version,
    );
    if let Ok(v) = HeaderValue::from_str(&format!("/api/v1/content/{}/{}", t.name, item.id)) {
        r.headers_mut().insert(header::LOCATION, v);
    }
    Ok(r)
}

async fn update(
    State(api): State<Api>,
    headers: HeaderMap,
    client: Client,
    Path((ty, key)): Path<(String, String)>,
    body: Bytes,
) -> ApiResult {
    let c = caller(&api, &headers, &client).await?;
    let t = type_of(&api, &c, &ty, Action::Edit)?.clone();
    let b = parse_body(&body)?;
    let expected = expected_version(&headers, b.version)?;
    let item = find(&api, &t, &key).await?;
    let c = c.for_item(&api, &t, &item, true).await?;
    c.check_item(&t.name, Action::Edit)?;
    let ch = changes(&c, &t, b, Action::Edit)?;
    let saved = api
        .inner
        .store
        .save(&t.name, item.id, expected, &ch, &c.actor(&headers))
        .await
        .map_err(save_error)?;
    // Over a live page the change waits (`staged`) unless the body asked to
    // publish it (`"status": "published"`, checked above).
    let live = saved.is_staged().then_some(&item);
    let item = saved.item();
    Ok(with_etag(
        json_response(StatusCode::OK, &draft_json(&api, &c, &t, item, live)),
        item.version,
    ))
}

#[derive(Deserialize)]
struct VersionQ {
    version: Option<i32>,
}

async fn delete(
    State(api): State<Api>,
    headers: HeaderMap,
    client: Client,
    Path((ty, key)): Path<(String, String)>,
    Query(q): Query<VersionQ>,
) -> ApiResult {
    let c = caller(&api, &headers, &client).await?;
    let t = type_of(&api, &c, &ty, Action::Delete)?.clone();
    let expected = expected_version(&headers, q.version)?;
    let item = find(&api, &t, &key).await?;
    let c = c.for_item(&api, &t, &item, true).await?;
    c.check_item(&t.name, Action::Delete)?;
    api.inner
        .store
        .delete(&t.name, item.id, Some(expected), &c.actor(&headers))
        .await
        .map_err(save_error)?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

async fn fallback() -> Response {
    ApiError::new(StatusCode::NOT_FOUND, "not_found", "No such API endpoint.").into_response()
}

/// The routes, under `/api/v1/`: those of [`crate::openapi::ENDPOINTS`]
/// (the OpenAPI document is made from the same table).
pub fn router(api: Api) -> Router {
    use crate::openapi::Op;
    use axum::routing::MethodRouter;
    crate::openapi::routes(|op, m| {
        let r: MethodRouter<Api> = MethodRouter::new();
        match op {
            Op::Index => r.on(m, index),
            Op::OpenApi => r.on(m, openapi),
            Op::List => r.on(m, list),
            Op::Create => r.on(m, create),
            Op::Get => r.on(m, get_one),
            Op::Update => r.on(m, update),
            Op::Delete => r.on(m, delete),
        }
    })
    .route("/api/v1", get(|| async { redirect("/api/v1/") }))
    // Unknown API paths answer in JSON too (not the site's 404 page).
    .route("/api/{*rest}", axum::routing::any(fallback))
    .with_state(api)
}

/// `GET /api/v1/openapi.json`: the same for every caller, made once.
async fn openapi() -> Response {
    static DOC: std::sync::OnceLock<Bytes> = std::sync::OnceLock::new();
    let body = DOC.get_or_init(|| {
        Bytes::from(serde_json::to_vec(&crate::openapi::document()).expect("JSON"))
    });
    let mut r = (StatusCode::OK, body.clone()).into_response();
    let h = r.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    h.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("public, max-age=3600"),
    );
    r
}

fn redirect(to: &'static str) -> Response {
    let mut r = StatusCode::PERMANENT_REDIRECT.into_response();
    r.headers_mut()
        .insert(header::LOCATION, HeaderValue::from_static(to));
    r
}

/// Map of `type name → label` the caller may read (for docs pages).
pub fn readable_types(store: &Store, access: &Access) -> BTreeMap<String, String> {
    store
        .registry()
        .types()
        .filter(|t| access.role_can(&t.name, Action::View))
        .map(|t| (t.name.clone(), t.label.clone()))
        .collect()
}

#[cfg(test)]
mod error_tests {
    use super::*;

    #[test]
    fn invalid_saves_answer_every_field_error() {
        let mut errs = engine_content::value::ValidationErrors::default();
        errs.push("code", "must match the pattern [A-Z]{2}");
        errs.push("code", "is already used by another event");
        errs.push("ends_on", "must be after `starts_on`");
        let e = save_error(SaveError::Invalid(errs));
        assert_eq!(e.status, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(e.code, "invalid");
        assert_eq!(
            e.extra["fields"],
            json!({
                "code": "must match the pattern [A-Z]{2}",
                "ends_on": "must be after `starts_on`",
            })
        );
        assert_eq!(e.extra["errors"].as_array().unwrap().len(), 3);
        assert_eq!(
            e.extra["errors"][1],
            json!({ "field": "code", "message": "is already used by another event" })
        );
    }

    #[test]
    fn a_database_failure_in_a_query_is_not_quoted() {
        let db = anyhow::Error::from(sqlx::Error::Protocol(
            "column \"secret\" does not exist".into(),
        ))
        .context("counting items");
        let e = ApiError::query(db);
        assert_eq!(e.status, StatusCode::INTERNAL_SERVER_ERROR);
        assert!(!e.message.contains("secret"), "{}", e.message);
        let v = ApiError::query(anyhow::anyhow!("unknown order `sideways`"));
        assert_eq!(v.status, StatusCode::BAD_REQUEST);
        assert!(v.message.contains("sideways"));
    }
}
