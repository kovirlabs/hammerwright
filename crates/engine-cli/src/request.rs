//! `request` mode in `engine serve`.
//!
//! A GET is rendered for that one request, never written to disk, when:
//!
//! * its route has `mode = "request"` (and `requires = "auth"` routes send
//!   signed-out visitors to the sign-in page), or
//! * the visitor is signed in, or the URL has a query string, and the route
//!   is not `always_static` (the spec's rule: a session cookie or a query
//!   string means `request` mode unless the route opts out).
//!
//! Templates then also get `user` (`id`, `name`, `full_name`, `email`,
//! `roles`, `admin`, `csrf`; or nothing), `csrf` (the visitor's form token:
//! the session's, or for signed-out visitors a double-submit cookie's, set
//! on the response when new) and `request` (`path`, `query`, `args`).
//! Everything else is served from the published files.
//!
//! A signed-out visitor's page reads from a read replica when one is set
//! up and caught up (`[database] replica_urls`; `engine_db::failover`):
//! until its first write, then on the primary. Signed-in pages, sessions
//! and forms always use the primary.
//!
//! Pages are rendered in full on every request; parts marked with
//! `fragment()` come from the fragment cache (see
//! `engine_core::fragments`). Responses say how many fragments were reused:
//! `X-Hammerwright-Fragments: hits=2 misses=0`.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use engine_core::builder::Renderer;
use engine_core::compartments::{self, Compartment, Outcome, Registry};
use engine_core::config::RenderMode;
use engine_core::fragments::{self, RenderStats};
use engine_core::routes::normalize_path;
use engine_core::serve::{PageRequest, RequestHandler};
use engine_core::web::{AnonCsrf, parse_query, url_encode};
use minijinja::{Value, context};

use crate::server::CurrentRenderer;

/// A signed-in visitor (feature `auth`).
#[cfg(feature = "auth")]
pub type Session = engine_auth::Session;
#[cfg(not(feature = "auth"))]
pub type Session = std::convert::Infallible;

/// Everything `request` renders need. Cheap to clone.
#[derive(Clone)]
pub struct RequestMode {
    pub current: CurrentRenderer,
    pub csrf: AnonCsrf,
    /// The site's database: a page's queries share one connection
    /// ([`engine_db::Db::pinned`]).
    pub db: engine_db::Db,
    /// Renders running at once: as many as the pages' share of the
    /// database pool (each render holds a connection), so requests beyond
    /// that wait
    /// here, without a thread or memory of their own, instead of each
    /// taking a blocking thread to wait for a connection.
    pub renders: Arc<tokio::sync::Semaphore>,
    /// The published files: while the database is unavailable, a page
    /// that has a published copy is served from it instead of a `503`.
    pub published: std::path::PathBuf,
    #[cfg(feature = "auth")]
    pub auth: Option<engine_auth::Auth>,
    /// The server's compartments: renders run in `pages` (DECISIONS.md,
    /// "Compartments: the core").
    pub compartments: Arc<Registry>,
}

/// Why a render failed, kept on its `500` for the compartment's breaker
/// (an extension: never sent).
#[derive(Clone, Debug)]
struct FailureNote(String);

/// One rendered page.
pub struct Rendered {
    pub html: String,
    pub stats: RenderStats,
    pub set_cookie: Option<HeaderValue>,
    pub personal: bool,
    /// Strong ETag, for pages that are the same for every visitor (signed
    /// out, no form token): cacheable with revalidation.
    pub etag: Option<Arc<str>>,
    /// Surrogate keys and the shared caches' lifetime (`[cache.cdn]`), for
    /// pages with an ETag only.
    pub keys: Option<engine_core::cdn::KeyHeaders>,
    /// Clears the flash message this page showed.
    pub clear_flash: Option<HeaderValue>,
}

/// The CDN headers of a shared page that recorded `tags`, when
/// `[cache.cdn]` is on.
fn cdn_keys(
    r: &Renderer,
    tags: &[engine_core::tags::CacheTag],
) -> Option<engine_core::cdn::KeyHeaders> {
    let cdn = &r.config().cache.cdn;
    if !cdn.enabled {
        return None;
    }
    let tags: Vec<String> = tags.iter().map(ToString::to_string).collect();
    Some(engine_core::cdn::KeyHeaders::new(
        &cdn.page_keys(&tags),
        cdn.shared_cache_control(),
    ))
}

/// Whether `path` could be a `request`-mode route (cheap; no database).
fn maybe_request_route(r: &Renderer, path: &str) -> bool {
    let cfg = r.config();
    if cfg.render.default == RenderMode::Request {
        return true;
    }
    let normal = normalize_path(path);
    // A multilingual site's request routes are at each language's prefix
    // (or translated path); a site with one language compares as before.
    let locales = &r.i18n().locales;
    let multi = locales.is_multilingual();
    cfg.routes.iter().any(|rc| {
        cfg.route_mode(rc) == RenderMode::Request
            && match rc.wildcard_prefix() {
                Some(prefix) => path.starts_with(prefix),
                None if multi => locales
                    .list()
                    .iter()
                    .any(|l| engine_core::routes::localised_path(rc, locales, l) == normal),
                None => normalize_path(&rc.path) == normal,
            }
    }) || r
        .content()
        .pages
        .iter()
        .any(|p| p.mode == Some(RenderMode::Request) && p.url == normal)
}

fn query_args(q: &str) -> BTreeMap<String, String> {
    parse_query(q).into_iter().collect()
}

impl RequestMode {
    /// The signed-in visitor, if any.
    pub async fn session(&self, headers: &HeaderMap) -> Option<Session> {
        #[cfg(feature = "auth")]
        if let Some(a) = &self.auth {
            return a.signed_in(headers).await;
        }
        let _ = headers;
        None
    }

    /// What templates see as `user`.
    #[allow(unused_variables)]
    pub fn user_value(session: Option<&Session>) -> Option<Value> {
        #[cfg(feature = "auth")]
        {
            session.map(|s| {
                context! {
                    id => s.user.id, name => s.user.display_name(), full_name => s.user.name,
                    email => s.user.email, roles => s.access.roles,
                    admin => s.access.can_use_admin(),
                    // For forms on personal pages (e.g. sign out); these
                    // pages are never written to disk, and fragments never
                    // see the token.
                    csrf => s.csrf,
                }
            })
        }
        #[cfg(not(feature = "auth"))]
        {
            None
        }
    }

    #[allow(unused_variables)]
    fn session_csrf(session: Option<&Session>) -> Option<String> {
        #[cfg(feature = "auth")]
        {
            session.map(|s| s.csrf.clone())
        }
        #[cfg(not(feature = "auth"))]
        {
            None
        }
    }

    pub fn handler(self) -> RequestHandler {
        Arc::new(move |req: PageRequest| {
            let me = self.clone();
            Box::pin(async move {
                if req.method != Method::GET && req.method != Method::HEAD {
                    return None;
                }
                if req.path.starts_with("/_engine/") {
                    return None;
                }
                let session = me.session(&req.headers).await;
                let r = (me.current)();
                if session.is_none() && req.query.is_none() && !maybe_request_route(&r, &req.path) {
                    return None;
                }
                me.in_compartment(r, req, session).await
            })
        })
    }

    /// [`RequestMode::serve`] in the `pages` compartment: refused while it
    /// is degraded, off or shed (the published copy, if the page has one,
    /// else "temporarily unavailable"), ended at its deadline, its outcome
    /// counted.
    async fn in_compartment(
        &self,
        r: Arc<Renderer>,
        req: PageRequest,
        session: Option<Session>,
    ) -> Option<Response> {
        const C: Compartment = Compartment::Pages;
        let reg = self.compartments.clone();
        let ticket = match reg.admit(C) {
            Ok(t) => t,
            Err(refused) => {
                return unavailable_answer(&self.published, &req.path)
                    .map(|_| compartments::refused_response(&refused, false));
            }
        };
        let path = req.path.clone();
        let deadline = reg.deadline(C);
        let ran = tokio::time::timeout(
            deadline,
            compartments::within(C, reg.clone(), self.serve(r, req, session)),
        )
        .await;
        let Ok(resp) = ran else {
            ticket.finish(Outcome::Failure(format!(
                "timed out after {:.1} s",
                deadline.as_secs_f64()
            )));
            return unavailable_answer(&self.published, &path)
                .map(|_| compartments::unavailable_response(C, Duration::from_secs(5), false));
        };
        #[allow(unused_mut)]
        let mut resp = resp;
        #[cfg(all(feature = "fault-injection", debug_assertions))]
        if matches!(
            reg.fault(C),
            Some(compartments::Fault::DbError) | Some(compartments::Fault::ExhaustPool)
        ) && resp.as_ref().is_some_and(|r| !r.status().is_server_error())
        {
            // A page that made no query: the fault reaches it at its
            // boundary, as the error it would have hit.
            resp = Some(failed(
                &path,
                None,
                anyhow::anyhow!("an injected database fault"),
            ));
        }
        let outcome = match &resp {
            None => Outcome::Neutral,
            Some(r)
                if matches!(
                    r.status(),
                    StatusCode::SERVICE_UNAVAILABLE | StatusCode::INSUFFICIENT_STORAGE
                ) =>
            {
                Outcome::Neutral
            }
            Some(r) if r.status().is_server_error() => Outcome::Failure(
                r.extensions()
                    .get::<FailureNote>()
                    .map(|n| n.0.clone())
                    .unwrap_or_else(|| format!("answered {}", r.status().as_u16())),
            ),
            Some(_) => Outcome::Success,
        };
        ticket.finish(outcome);
        resp
    }

    /// Resolve and render one request. `None`: not a page (serve files).
    ///
    /// Resolving (which reads the page's item) and rendering run in one
    /// blocking task, on one database connection.
    async fn serve(
        &self,
        r: Arc<Renderer>,
        req: PageRequest,
        session: Option<Session>,
    ) -> Option<Response> {
        enum Outcome {
            NotPage,
            Login,
            Page(
                anyhow::Result<(String, Vec<engine_core::tags::CacheTag>, RenderStats)>,
                bool,
            ),
        }
        // A flash message after a form action (engine_core::flash): shown
        // once, and the page that shows it is the visitor's own.
        let flash = engine_core::flash::read(&req.headers);
        let personal = session.is_some() || flash.is_some();
        // A signed-out visitor revalidating a page whose ETag is known and
        // whose data has not changed since: 304, no render, no database.
        let key = match &req.query {
            Some(q) => format!("{}?{q}", req.path),
            None => req.path.clone(),
        };
        let fragments = r.fragments().cloned();
        if !personal
            && let Some(c) = &fragments
            && let Some(page) = c.page(&key)
            && engine_core::serve::none_match(&req.headers, &page.etag)
        {
            return Some(not_modified(&page.etag, cdn_keys(&r, &page.tags).as_ref()));
        }
        let epoch = fragments.as_ref().map(|c| c.epoch());
        let (csrf, new_cookie) = self.visitor_csrf(session.as_ref(), &req.headers);
        let ctx = Self::context(
            session.as_ref(),
            &csrf,
            &req.path,
            req.query.as_deref(),
            flash_value(flash.as_ref()),
        );
        let signed_in = session.is_some();
        let has_query = req.query.is_some();
        let path = req.path.clone();
        let db = self.db.clone();
        let rr = r.clone();
        let waited = std::time::Instant::now();
        let Ok(_permit) = self.renders.acquire().await else {
            return Some(failed(
                &req.path,
                xrid(&req.headers),
                anyhow::anyhow!("shutting down"),
            ));
        };
        note_wait(waited);
        #[cfg(all(feature = "fault-injection", debug_assertions))]
        let fault = (
            self.compartments.fault(Compartment::Pages),
            self.compartments.deadline(Compartment::Pages) * 2,
        );
        let outcome = tokio::task::spawn_blocking(engine_core::dev::carry(move || {
            #[cfg(all(feature = "fault-injection", debug_assertions))]
            match fault {
                (Some(compartments::Fault::Panic), _) => panic!("injected panic in pages"),
                (Some(compartments::Fault::Timeout), wait) => std::thread::sleep(wait),
                _ => {}
            }
            // A signed-out visitor's page reads from a caught-up replica,
            // when there is one (engine_db::failover).
            db.pinned_read(!signed_in, || {
                let route = match r.resolve_path(&path) {
                    Ok(Some(route)) => route,
                    Ok(None) => return Outcome::NotPage,
                    Err(e) => return Outcome::Page(Err(e), false),
                };
                let rc = r.route_config(&route);
                // A feed is the same file for everyone: never rendered per
                // request (that would also answer it as HTML).
                let always_static = rc.is_some_and(|c| c.always_static || c.feed.is_some());
                let needs_user = rc.is_some_and(|c| c.requires_auth());
                let per_request = route.mode == RenderMode::Request
                    || (!always_static && (signed_in || has_query));
                if !per_request {
                    return Outcome::NotPage;
                }
                if needs_user && !signed_in {
                    return Outcome::Login;
                }
                let (html, stats) = fragments::track(|| r.render_with(&route, &ctx));
                Outcome::Page(html.map(|(h, tags)| (h, tags, stats)), needs_user)
            })
        }))
        .await;
        match outcome {
            Ok(Outcome::NotPage) => None,
            Ok(Outcome::Login) => {
                let next = match &req.query {
                    Some(q) => format!("{}?{q}", req.path),
                    None => req.path.clone(),
                };
                Some(redirect(&format!(
                    "/account/login/?next={}",
                    url_encode(&next)
                )))
            }
            Ok(Outcome::Page(Ok((html, tags, stats)), needs_user)) => {
                let set_cookie = Self::cookie_if_used(new_cookie, &csrf, &html);
                let etag = shared_etag(personal || needs_user, &csrf, &html);
                let keys = etag.as_ref().and_then(|_| cdn_keys(&rr, &tags));
                // A replica's render may predate the last eviction.
                if let (Some(etag), Some(c), Some(epoch), false) =
                    (&etag, &fragments, epoch, stats.replica)
                {
                    c.remember_page(key, etag.clone(), tags, epoch);
                }
                if let Some(etag) = &etag
                    && engine_core::serve::none_match(&req.headers, etag)
                {
                    return Some(not_modified(etag, keys.as_ref()));
                }
                Some(page_response(
                    StatusCode::OK,
                    Rendered {
                        html,
                        stats,
                        set_cookie,
                        personal,
                        etag,
                        keys,
                        clear_flash: flash
                            .as_ref()
                            .map(|(_, secure)| engine_core::flash::clear_cookie(*secure)),
                    },
                    needs_user,
                ))
            }
            // A compartment inside the page (search) refused: the page is
            // "temporarily unavailable" for it (its published copy, if any).
            Ok(Outcome::Page(Err(e), _)) if compartments::unavailable_in(e.as_ref()).is_some() => {
                let u = compartments::unavailable_in(e.as_ref()).expect("just found");
                unavailable_answer(&self.published, &req.path).map(|_| {
                    compartments::unavailable_response(u.compartment, u.retry_after, false)
                })
            }
            // By the error's chain: the health flag alone is not enough,
            // the database can be back by the time the render has failed.
            Ok(Outcome::Page(Err(e), _)) if unavailable_cause(&e, self.db.health().is_down()) => {
                engine_core::log::request_error(
                    xrid(&req.headers),
                    &format!("request render {}: {e:#}", req.path),
                );
                self.unavailable(&req.path)
            }
            Ok(Outcome::Page(Err(e), _)) => Some(failed(&req.path, xrid(&req.headers), e)),
            Err(e) => Some(failed(
                &req.path,
                xrid(&req.headers),
                anyhow::anyhow!("{e}"),
            )),
        }
    }

    /// The answer while the database is unavailable: `None` (serve the
    /// published copy) if there is one, else `503` with `Retry-After`.
    fn unavailable(&self, path: &str) -> Option<Response> {
        unavailable_answer(&self.published, path)
    }

    /// The visitor's form token: the session's, or a signed-out visitor's
    /// double-submit cookie (with the cookie to set when it is new).
    fn visitor_csrf(
        &self,
        session: Option<&Session>,
        headers: &HeaderMap,
    ) -> (String, Option<HeaderValue>) {
        match Self::session_csrf(session) {
            Some(t) => (t, None),
            None => self.csrf.token(headers),
        }
    }

    /// A new visitor's token cookie, set only if the page carries the token
    /// (a form): a page without one gets no cookie, so it stays the same
    /// for every visitor.
    fn cookie_if_used(cookie: Option<HeaderValue>, csrf: &str, html: &str) -> Option<HeaderValue> {
        cookie.filter(|_| html.contains(csrf))
    }

    /// The context of a request render: `user`, `csrf`, `request`, plus
    /// `extra`.
    pub fn context(
        session: Option<&Session>,
        csrf: &str,
        path: &str,
        query: Option<&str>,
        extra: Value,
    ) -> Value {
        merge(
            context! {
                user => Self::user_value(session),
                csrf => csrf,
                request => context! {
                    path => path,
                    query => query,
                    args => query.map(query_args).unwrap_or_default(),
                },
            },
            extra,
        )
    }

    /// Render `route` for this visitor with `extra` merged into the
    /// context (e.g. `form_state`).
    #[cfg(feature = "forms")]
    #[allow(clippy::too_many_arguments)]
    async fn render_route(
        &self,
        r: Arc<Renderer>,
        route: engine_core::routes::Route,
        path: &str,
        query: Option<&str>,
        headers: &HeaderMap,
        session: Option<Session>,
        extra: Value,
    ) -> anyhow::Result<Rendered> {
        let (csrf, new_cookie) = self.visitor_csrf(session.as_ref(), headers);
        let personal = session.is_some();
        let flash = engine_core::flash::read(headers);
        let extra = merge(flash_value(flash.as_ref()), extra);
        let ctx = Self::context(session.as_ref(), &csrf, path, query, extra);
        let db = self.db.clone();
        let waited = std::time::Instant::now();
        let _permit = self.renders.acquire().await?;
        note_wait(waited);
        let result = tokio::task::spawn_blocking(engine_core::dev::carry(move || {
            db.pinned_read(!personal, || {
                fragments::track(|| r.render_with(&route, &ctx))
            })
        }))
        .await?;
        let ((html, _tags), stats) = (result.0?, result.1);
        let set_cookie = Self::cookie_if_used(new_cookie, &csrf, &html);
        // Re-rendered with a form's state (errors, values): never cached.
        Ok(Rendered {
            html,
            stats,
            set_cookie,
            personal,
            etag: None,
            keys: None,
            clear_flash: flash
                .as_ref()
                .map(|(_, secure)| engine_core::flash::clear_cookie(*secure)),
        })
    }

    /// Render the page at `path` per request for this visitor, with
    /// `extra` in the context (forms showing errors). `None` if no route
    /// is there.
    #[cfg(feature = "forms")]
    pub async fn render_path(
        &self,
        path: &str,
        headers: &HeaderMap,
        extra: Value,
    ) -> Option<anyhow::Result<Rendered>> {
        let r = (self.current)();
        let rr = r.clone();
        let p = path.to_string();
        let route =
            match tokio::task::spawn_blocking(engine_core::dev::carry(move || rr.resolve_path(&p)))
                .await
            {
                Ok(Ok(Some(route))) => route,
                Ok(Ok(None)) => return None,
                Ok(Err(e)) => return Some(Err(e)),
                Err(e) => return Some(Err(anyhow::anyhow!("{e}"))),
            };
        if r.route_config(&route).is_some_and(|c| c.requires_auth())
            && self.session(headers).await.is_none()
        {
            return None;
        }
        let session = self.session(headers).await;
        Some(
            self.render_route(r, route, path, None, headers, session, extra)
                .await,
        )
    }
}

fn merge(base: Value, extra: Value) -> Value {
    if extra.is_undefined() || extra.is_none() {
        return base;
    }
    let mut m = engine_core::templates::value_map(&base);
    m.extend(engine_core::templates::value_map(&extra));
    Value::from(m)
}

fn redirect(to: &str) -> Response {
    let mut r = axum::response::Redirect::to(to).into_response();
    *r.status_mut() = StatusCode::SEE_OTHER;
    r.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    r
}

/// The ETag of a page that is the same for every visitor: signed out and
/// without the visitor's form token. `None` for anything personal.
fn shared_etag(personal: bool, csrf: &str, html: &str) -> Option<Arc<str>> {
    if personal || (!csrf.is_empty() && html.contains(csrf)) {
        return None;
    }
    Some(format!("\"r{}\"", etag_hash(html.as_bytes())).into())
}

/// 128 bits of BLAKE2b of `body`, in lower-case hex (32 characters). The
/// page is hashed on every request rendered for a signed-out visitor, so
/// the hash's cost is paid per byte of every such page: BLAKE2b is a
/// cryptographic hash like the SHA-256 it replaces, at about a third of
/// its instructions on CPUs without SHA extensions (DECISIONS.md,
/// "Contrib set and SEO", the speed note).
fn etag_hash(body: &[u8]) -> String {
    use blake2::Digest as _;
    use std::fmt::Write as _;
    let d = blake2::Blake2b::<blake2::digest::consts::U16>::digest(body);
    let mut s = String::with_capacity(32);
    for b in d {
        let _ = write!(s, "{b:02x}");
    }
    s
}

/// `304 Not Modified` for a page whose ETag the browser already has.
fn not_modified(etag: &str, keys: Option<&engine_core::cdn::KeyHeaders>) -> Response {
    let mut resp = StatusCode::NOT_MODIFIED.into_response();
    let h = resp.headers_mut();
    if let Ok(v) = HeaderValue::from_str(etag) {
        h.insert(header::ETAG, v);
    }
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    h.insert(header::VARY, HeaderValue::from_static("Cookie"));
    if let Some(k) = keys {
        k.apply(h);
    }
    resp
}

/// A rendered page as a response. Pages the same for every visitor are
/// `no-cache` with an ETag (kept, revalidated on every use; a CDN may keep
/// them too, as `Vary: Cookie` separates signed-in visitors); personal
/// pages and pages with a visitor's form token are `private, no-store, no-transform`.
pub fn page_response(status: StatusCode, p: Rendered, needs_user: bool) -> Response {
    let mut resp = (status, p.html).into_response();
    let h = resp.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    let shared = status == StatusCode::OK && !p.personal && !needs_user && p.etag.is_some();
    h.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(if shared {
            "no-cache"
        } else {
            engine_core::serve::PRIVATE
        }),
    );
    if shared
        && let Some(v) = p
            .etag
            .as_deref()
            .and_then(|t| HeaderValue::from_str(t).ok())
    {
        h.insert(header::ETAG, v);
    }
    // Surrogate keys only on what every visitor gets (`[cache.cdn]`).
    if shared && let Some(k) = &p.keys {
        k.apply(h);
    }
    h.insert(header::VARY, HeaderValue::from_static("Cookie"));
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    h.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("strict-origin-when-cross-origin"),
    );
    if let Ok(v) =
        HeaderValue::from_str(&format!("hits={} misses={}", p.stats.hits, p.stats.misses))
    {
        h.insert("x-hammerwright-fragments", v);
    }
    if let Some(c) = p.set_cookie {
        h.append(header::SET_COOKIE, c);
    }
    if let Some(c) = p.clear_flash {
        h.append(header::SET_COOKIE, c);
    }
    resp
}

/// `flash` for a page's context (nothing when there is none).
fn flash_value(f: Option<&(engine_core::flash::Flash, bool)>) -> Value {
    match f {
        Some((f, _)) => context! { flash => Value::from_serialize(f) },
        None => Value::UNDEFINED,
    }
}

/// Whether a failed render failed because the database is unavailable:
/// by the error's chain (a template function keeps the query's error), or
/// the database is known to be down. The flag alone is not enough: it can
/// say "up" again by the time the render has failed.
fn unavailable_cause(e: &anyhow::Error, down: bool) -> bool {
    engine_db::health::is_unavailable_any(e) || down
}

/// `None` (serve the published copy of `path`) if `published` has one, else
/// `503` with `Retry-After`.
fn unavailable_answer(published: &std::path::Path, path: &str) -> Option<Response> {
    let rel = path.trim_start_matches('/');
    let has_copy = !rel.split('/').any(|c| c == "..")
        && (published.join(rel).join("index.html").is_file()
            || (!rel.is_empty() && published.join(rel).is_file()));
    if has_copy {
        return None;
    }
    Some(engine_core::serve::unavailable(
        engine_core::serve::UNAVAILABLE_PAGE,
    ))
}

/// Record how long a render waited for its slot, for the shedding monitor
/// (the compartment it runs in: pages, or forms re-rendering a page).
fn note_wait(since: std::time::Instant) {
    if let Some(s) = compartments::current() {
        s.registry.note_wait(since.elapsed());
    }
}

/// The request's `x-request-id` header, for its log lines.
fn xrid(h: &axum::http::HeaderMap) -> Option<&str> {
    h.get("x-request-id").and_then(|v| v.to_str().ok())
}

fn failed(path: &str, rid: Option<&str>, e: anyhow::Error) -> Response {
    engine_core::log::request_error(rid, &format!("request render {path}: {e:#}"));
    let note = FailureNote(format!("{e:#}"));
    let mut r = (
        StatusCode::INTERNAL_SERVER_ERROR,
        [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
        "This page could not be rendered.\n",
    )
        .into_response();
    r.extensions_mut().insert(note);
    // For `engine dev`'s error page only (never sent; nothing kept under
    // `engine serve`).
    engine_core::dev::attach_error(&mut r, e);
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The outage test's intermittent 500: a page whose template function
    /// (`list_items`) found the database unavailable, decided after the
    /// health flag already said "up" again. Forced: the function fails with
    /// the unavailable error while nothing is down.
    #[test]
    fn template_function_unavailable_is_503_or_the_published_copy() {
        let mut env = minijinja::Environment::new();
        env.add_function(
            "list_items",
            |_: String| -> Result<Value, minijinja::Error> {
                Err(engine_core::templates::fn_error(
                    engine_db::health::unavailable(),
                ))
            },
        );
        env.add_template(
            "home.html",
            "<ul>{% for u in list_items(\"update\") %}<li>{{ u }}</li>{% endfor %}</ul>",
        )
        .unwrap();
        let e = env
            .get_template("home.html")
            .and_then(|t| t.render(()))
            .map_err(engine_core::templates::render_error)
            .map_err(|e| e.context("rendering / with home.html"))
            .unwrap_err();
        assert!(unavailable_cause(&e, false), "{e:#}");
        let msg = format!("{e:#}");
        assert!(
            msg.contains("home.html") && msg.contains("the database is unavailable"),
            "{msg}"
        );
        // Not every error is "unavailable".
        let other = anyhow::anyhow!("no such template");
        assert!(!unavailable_cause(&other, false));

        let dir = tempfile::tempdir().unwrap();
        let r = unavailable_answer(dir.path(), "/latest/").expect("no copy: 503");
        assert_eq!(r.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(r.headers()[header::RETRY_AFTER], "30");
        assert_eq!(r.headers()[header::CACHE_CONTROL], "no-store");
        std::fs::write(dir.path().join("index.html"), "home").unwrap();
        assert!(
            unavailable_answer(dir.path(), "/").is_none(),
            "published copy"
        );
        assert!(unavailable_answer(dir.path(), "/../etc/").is_some());
    }

    #[test]
    fn query_args_decode() {
        let a = query_args("page=2&q=a+b%21&flag&=x");
        assert_eq!(a["page"], "2");
        assert_eq!(a["q"], "a b!");
        assert_eq!(a["flag"], "");
        assert_eq!(a.len(), 3);
    }
}
