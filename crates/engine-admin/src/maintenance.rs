//! `/admin/maintenance/`: the Site maintenance page (D039), for the site's
//! administrators and super-admins only. Each action is queued as a
//! low-priority background job that the server's own process runs
//! (`engine-cli`'s `maintenance` module): never in the request.
//!
//! Every action goes through the same guards, in this order:
//! 1. role: administrators and super-admins (developers and content roles
//!    get the usual refusal);
//! 2. the host is not shedding load (503) and the site's disk is not past
//!    the watermark, a tenth above the storage floor (507);
//! 3. heavy actions: a confirmation page and a fresh credential check
//!    (`engine_auth::recheck::CHANGE_MINUTES`, the g2a window);
//! 4. one at a time and a cooldown per action
//!    (`engine_jobs::Jobs::enqueue_once`, 409 / 429);
//! 5. the job and its audit entry commit in one transaction.
//!
//! Levers stay in the control room (D010); this page only queues work that
//! is idempotent and scoped to this site.

use std::time::Duration;

use axum::extract::{Form, Path, Query, State};
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::Response;
use engine_auth::Session;
use engine_auth::web::{FormData, see_other};
use engine_jobs::{Enqueue, Jobs, Once};
use minijinja::context;
use serde::Deserialize;

use crate::Admin;

/// The job kinds (the server registers their handlers).
pub mod kind {
    pub const RERENDER_ALL: &str = "maintenance.rerender-all";
    pub const RERENDER_TAGS: &str = "maintenance.rerender-tags";
    pub const REPAIR: &str = "maintenance.repair";
    pub const REINDEX: &str = "maintenance.reindex";
    pub const CLEAR_CACHES: &str = "maintenance.clear-caches";
    pub const RETRY_DEAD: &str = "maintenance.retry-dead";
    pub const CDN_PURGE: &str = "maintenance.cdn-purge";
}

/// One action of the page.
#[derive(Debug, Clone, Copy)]
pub struct Action {
    /// Its URL segment and message key part.
    pub slug: &'static str,
    pub kind: &'static str,
    /// Least time between two runs (from when the last was queued).
    pub cooldown: Duration,
    /// Confirmation page and a fresh credential check.
    pub heavy: bool,
    /// Shown beside its label (decorative; the label says it).
    pub icon: &'static str,
}

const MIN: u64 = 60;

pub const ACTIONS: [Action; 7] = [
    Action {
        slug: "rerender-all",
        kind: kind::RERENDER_ALL,
        cooldown: Duration::from_secs(30 * MIN),
        heavy: true,
        icon: "↻",
    },
    Action {
        slug: "rerender-tags",
        kind: kind::RERENDER_TAGS,
        cooldown: Duration::from_secs(2 * MIN),
        heavy: false,
        icon: "#",
    },
    Action {
        slug: "repair",
        kind: kind::REPAIR,
        cooldown: Duration::from_secs(30 * MIN),
        heavy: true,
        icon: "✓",
    },
    Action {
        slug: "reindex",
        kind: kind::REINDEX,
        cooldown: Duration::from_secs(30 * MIN),
        heavy: true,
        icon: "⌕",
    },
    Action {
        slug: "clear-caches",
        kind: kind::CLEAR_CACHES,
        cooldown: Duration::from_secs(5 * MIN),
        heavy: false,
        icon: "✕",
    },
    Action {
        slug: "retry-dead",
        kind: kind::RETRY_DEAD,
        cooldown: Duration::from_secs(5 * MIN),
        heavy: true,
        icon: "⟳",
    },
    Action {
        slug: "cdn-purge",
        kind: kind::CDN_PURGE,
        cooldown: Duration::from_secs(2 * MIN),
        heavy: false,
        icon: "☁",
    },
];

/// The summary counts a maintenance job records ([`Jobs::once_summary`]),
/// in the order the page shows them (message `admin-maintenance-did-*`).
pub const COUNTS: [&str; 8] = [
    "checked", "repaired", "unknown", "rendered", "deleted", "indexed", "retried", "purged",
];

/// Whether dead jobs of `kind` may be retried from the page: not the
/// page's own (they would skip its guards).
pub fn retryable(kind: &str) -> bool {
    engine_jobs::valid_kind(kind) && !kind.starts_with("maintenance.")
}

/// At most this many tags per re-render or purge, each at most
/// [`MAX_TAG_LEN`] bytes.
const MAX_TAGS: usize = 20;
const MAX_TAG_LEN: usize = 200;

fn action(slug: &str) -> Option<&'static Action> {
    ACTIONS.iter().find(|a| a.slug == slug)
}

/// Why an action was refused (the message key's last part).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Refusal {
    Shedding,
    Storage,
    Busy,
    Cooling(u64),
    Tags,
}

impl Refusal {
    fn key(self) -> &'static str {
        match self {
            Refusal::Shedding => "shedding",
            Refusal::Storage => "storage",
            Refusal::Busy => "busy",
            Refusal::Cooling(_) => "cooling",
            Refusal::Tags => "tags",
        }
    }

    fn status(self) -> StatusCode {
        match self {
            Refusal::Shedding => StatusCode::SERVICE_UNAVAILABLE,
            Refusal::Storage => StatusCode::INSUFFICIENT_STORAGE,
            Refusal::Busy => StatusCode::CONFLICT,
            Refusal::Cooling(_) => StatusCode::TOO_MANY_REQUESTS,
            Refusal::Tags => StatusCode::UNPROCESSABLE_ENTITY,
        }
    }
}

/// The site's administrators and super-admins (D039).
fn allowed(a: &Admin, s: &Session) -> Result<(), Box<Response>> {
    if s.access.is_admin() {
        Ok(())
    } else {
        Err(Box::new(a.forbidden(s, "run site maintenance")))
    }
}

/// The host's state: refused while it sheds load, or past the watermark.
fn host_refusal(a: &Admin) -> Option<Refusal> {
    let shedding =
        engine_core::compartments::current().is_some_and(|sc| sc.registry.shed_level() > 0);
    if shedding {
        return Some(Refusal::Shedding);
    }
    let low = a
        .output()
        .and_then(engine_core::storage::room)
        .is_some_and(|r| r.past_watermark());
    low.then_some(Refusal::Storage)
}

#[derive(Deserialize)]
pub(crate) struct NoticeQ {
    notice: Option<String>,
}

#[derive(Deserialize)]
pub(crate) struct KindQ {
    kind: Option<String>,
}

/// The job kind of outbound webhook deliveries (named on the page).
fn engine_webhook_kind() -> &'static str {
    "engine.webhook"
}

/// The confirmation page's address (`?kind=` for a retry: kinds are
/// `[a-z0-9_.-]`, nothing to escape).
fn confirm_url(x: &Action, kind: Option<&str>) -> String {
    match kind {
        Some(k) => format!("/admin/maintenance/{}/?kind={k}", x.slug),
        None => format!("/admin/maintenance/{}/", x.slug),
    }
}

/// The retry's kind, from a query or form: `None` if missing or not one
/// the page may retry.
fn retry_kind(x: &Action, kind: Option<&str>) -> Option<Option<String>> {
    if x.kind != kind::RETRY_DEAD {
        return Some(None);
    }
    kind.filter(|k| retryable(k)).map(|k| Some(k.to_string()))
}

/// A heavy action's confirmation page; for a retry, with the number of
/// dead jobs it would queue again and their stamp.
async fn confirm_page(
    a: &Admin,
    s: &Session,
    jobs: &Jobs,
    x: &Action,
    kind: Option<&str>,
    changed: bool,
) -> Response {
    let retry = match kind {
        Some(k) => match jobs.dead_of_kind(k).await {
            Ok(d) => Some(context! {
                kind => k, webhook => k == engine_webhook_kind(), n => d.count, stamp => d.stamp,
            }),
            Err(e) => return a.error(s, e),
        },
        None => None,
    };
    a.page(
        if changed {
            StatusCode::CONFLICT
        } else {
            StatusCode::OK
        },
        "admin/maintenance_confirm.html",
        a.base(s, "Site maintenance"),
        context! { slug => x.slug, icon => x.icon, retry, changed },
    )
}

/// An action this server can't run (no CDN purger) is not offered.
fn offered(a: &Admin, x: &Action) -> bool {
    x.kind != kind::CDN_PURGE || a.cdn_purge()
}

async fn view(
    a: &Admin,
    s: &Session,
    jobs: &Jobs,
    refused: Option<(&Action, Refusal)>,
    notice: Option<String>,
    tags: &str,
) -> Response {
    let kinds: Vec<&str> = ACTIONS.iter().map(|x| x.kind).collect();
    let states = match jobs.once_states(&kinds).await {
        Ok(v) => v,
        Err(e) => return a.error(s, e),
    };
    let actions: Vec<_> = ACTIONS
        .iter()
        .map(|x| {
            let st = states.iter().find(|st| st.kind == x.kind);
            let last = st.map(|st| {
                context! {
                    at => st.queued_at.to_string(),
                    by => st.queued_by,
                    status => st.status.as_deref().unwrap_or("gone"),
                    error => st.last_error.as_deref().map(|e| e.chars().take(200).collect::<String>()),
                }
            });
            let ok = st.and_then(|st| Some((st.ok_at?, st.ok_summary.as_ref()?))).map(|(at, sum)| {
                let counts: Vec<_> = COUNTS
                    .iter()
                    .filter_map(|k| Some(context! { key => k, n => sum.get(*k)?.as_i64()? }))
                    .collect();
                context! { at => at.to_string(), counts }
            });
            context! { slug => x.slug, heavy => x.heavy, icon => x.icon, last, ok }
        })
        .collect();
    let dead: Vec<_> = match jobs.matching(engine_jobs::Bulk::Retry, None).await {
        Ok(m) => m
            .kinds
            .into_iter()
            .filter(|(k, _)| retryable(k))
            .map(|(k, n)| context! { webhook => k == engine_webhook_kind(), kind => k, n })
            .collect(),
        Err(e) => return a.error(s, e),
    };
    let (status, refusal) = match refused {
        Some((x, r)) => (
            r.status(),
            Some(context! {
                key => r.key(),
                action => x.slug,
                minutes => match r { Refusal::Cooling(secs) => secs.div_ceil(60), _ => 0 },
            }),
        ),
        None => (StatusCode::OK, None),
    };
    a.page(
        status,
        "admin/maintenance.html",
        a.base(s, "Site maintenance"),
        context! {
            actions, refusal, notice, tags, dead,
            cdn => a.cdn_purge(),
            paused => host_refusal(a).map(Refusal::key),
        },
    )
}

fn jobs_of(a: &Admin, s: &Session) -> Result<Jobs, Box<Response>> {
    a.jobs().cloned().ok_or_else(|| Box::new(a.not_found(s)))
}

/// `GET /admin/maintenance/`.
pub(crate) async fn page(
    State(a): State<Admin>,
    headers: HeaderMap,
    uri: Uri,
    Query(q): Query<NoticeQ>,
) -> Response {
    let s = match a.require(&headers, &uri).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    if let Err(r) = allowed(&a, &s) {
        return *r;
    }
    let jobs = match jobs_of(&a, &s) {
        Ok(j) => j,
        Err(r) => return *r,
    };
    view(&a, &s, &jobs, None, q.notice, "").await
}

/// `GET /admin/maintenance/{action}/`: a heavy action's confirmation page,
/// after a fresh credential check.
pub(crate) async fn confirm(
    State(a): State<Admin>,
    headers: HeaderMap,
    uri: Uri,
    Path(slug): Path<String>,
    Query(q): Query<KindQ>,
) -> Response {
    let s = match a.require(&headers, &uri).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    if let Err(r) = allowed(&a, &s) {
        return *r;
    }
    let Some(x) = action(&slug).filter(|x| offered(&a, x)) else {
        return a.not_found(&s);
    };
    if !x.heavy {
        return see_other("/admin/maintenance/");
    }
    let Some(kind) = retry_kind(x, q.kind.as_deref()) else {
        return a.not_found(&s);
    };
    if let Some(r) = Admin::change_recheck(&s, &confirm_url(x, kind.as_deref())) {
        return r;
    }
    let jobs = match jobs_of(&a, &s) {
        Ok(j) => j,
        Err(r) => return *r,
    };
    confirm_page(&a, &s, &jobs, x, kind.as_deref(), false).await
}

/// `POST /admin/maintenance/{action}/`: queue it (heavy ones with
/// `confirm=yes`, from the confirmation page).
pub(crate) async fn run(
    State(a): State<Admin>,
    headers: HeaderMap,
    uri: Uri,
    Path(slug): Path<String>,
    Form(form): Form<FormData>,
) -> Response {
    let s = match a.require_post(&headers, &uri, &form).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    if let Err(r) = allowed(&a, &s) {
        return *r;
    }
    let jobs = match jobs_of(&a, &s) {
        Ok(j) => j,
        Err(r) => return *r,
    };
    let Some(x) = action(&slug).filter(|x| offered(&a, x)) else {
        return a.not_found(&s);
    };
    let Some(retry) = retry_kind(x, form.get("kind")) else {
        return a.not_found(&s);
    };
    let tags_in = form.get("tags").unwrap_or("").to_string();
    if let Some(r) = host_refusal(&a) {
        return view(&a, &s, &jobs, Some((x, r)), None, &tags_in).await;
    }
    if x.heavy {
        let next = confirm_url(x, retry.as_deref());
        if let Some(r) = Admin::change_recheck(&s, &next) {
            return r;
        }
        if form.get("confirm") != Some("yes") {
            return see_other(&next);
        }
    }
    let mut payload = serde_json::Map::new();
    if x.kind == kind::RERENDER_TAGS || x.kind == kind::CDN_PURGE {
        match parse_tags(&tags_in) {
            Some(t) => {
                payload.insert("tags".into(), t.into());
            }
            None => return view(&a, &s, &jobs, Some((x, Refusal::Tags)), None, &tags_in).await,
        }
    }
    if let Some(k) = &retry {
        // The set confirmed is still the set (the Q20 pattern): else the
        // confirmation again, with the new count.
        let d = match jobs.dead_of_kind(k).await {
            Ok(d) => d,
            Err(e) => return a.error(&s, e),
        };
        if d.count == 0 || form.get("stamp") != Some(d.stamp.as_str()) {
            return confirm_page(&a, &s, &jobs, x, Some(k), true).await;
        }
        payload.insert("kind".into(), k.clone().into());
        payload.insert("newest".into(), d.newest.into());
        payload.insert("count".into(), d.count.into());
    }
    let actor = Admin::actor(&s, &headers);
    let queued = async {
        let mut tx = a.store().db().begin().await?;
        let once = Jobs::enqueue_once(
            &mut tx,
            x.kind,
            serde_json::Value::Object(payload.clone()),
            &Enqueue {
                max_attempts: 2,
                ..Enqueue::default()
            },
            x.cooldown,
            &s.user.email,
        )
        .await?;
        if let Once::Queued(id) = once {
            let mut changes = payload.clone();
            changes.insert("job_id".into(), id.into());
            if let Some(tags) = changes.get_mut("tags") {
                *tags = escaped(tags);
            }
            engine_content::lifecycle::audit::write_operator(
                &mut tx,
                &actor,
                "maintenance",
                "site",
                x.slug,
                changes,
                Some("Site maintenance page"),
            )
            .await?;
            tx.commit().await?;
        }
        anyhow::Ok(once)
    }
    .await;
    match queued {
        Ok(Once::Queued(_)) => see_other("/admin/maintenance/?notice=queued"),
        Ok(Once::Busy) => view(&a, &s, &jobs, Some((x, Refusal::Busy)), None, &tags_in).await,
        Ok(Once::Cooling(secs)) => {
            view(
                &a,
                &s,
                &jobs,
                Some((x, Refusal::Cooling(secs))),
                None,
                &tags_in,
            )
            .await
        }
        Err(e) => a.error(&s, e),
    }
}

/// The tags as the audit log keeps them: escaped (quotes, backslashes,
/// control and non-ASCII characters), as an item id may hold any of them.
fn escaped(tags: &serde_json::Value) -> serde_json::Value {
    tags.as_array()
        .map(|v| {
            v.iter()
                .filter_map(|t| t.as_str())
                .map(|t| t.escape_default().to_string())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default()
        .into()
}

/// Cache tags separated by spaces or commas: each a valid tag of at most
/// [`MAX_TAG_LEN`] bytes, 1 to [`MAX_TAGS`] of them, duplicates dropped.
/// Never the whole site: no tag names it (`hw:all` is not a cache tag).
fn parse_tags(input: &str) -> Option<Vec<String>> {
    let mut out: Vec<String> = Vec::new();
    for t in input
        .split([' ', ',', '\n', '\r', '\t'])
        .filter(|t| !t.is_empty())
    {
        if t.len() > MAX_TAG_LEN || t.chars().any(char::is_control) {
            return None;
        }
        let tag = t.parse::<engine_core::tags::CacheTag>().ok()?.to_string();
        if !out.contains(&tag) {
            out.push(tag);
        }
    }
    (!out.is_empty() && out.len() <= MAX_TAGS).then_some(out)
}

pub(crate) fn routes(r: axum::Router<Admin>) -> axum::Router<Admin> {
    r.route("/admin/maintenance/", axum::routing::get(page))
        .route(
            "/admin/maintenance/{action}/",
            axum::routing::get(confirm).post(run),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tags_are_checked() {
        assert_eq!(
            parse_tags("c:article, i:article:3 c:article"),
            Some(vec!["c:article".to_string(), "i:article:3".to_string()])
        );
        assert_eq!(parse_tags("  "), None);
        assert_eq!(parse_tags("not a tag"), None);
        let many = (0..=MAX_TAGS)
            .map(|i| format!("i:article:{i}"))
            .collect::<Vec<_>>();
        assert_eq!(parse_tags(&many.join(" ")), None);
        // Never the whole site, never a run-on tag.
        assert_eq!(parse_tags("hw:all"), None);
        assert_eq!(parse_tags("*"), None);
        assert_eq!(
            parse_tags(&format!("i:article:{}", "x".repeat(MAX_TAG_LEN))),
            None
        );
        assert_eq!(parse_tags("i:article:\u{7}"), None);
        assert_eq!(
            escaped(&serde_json::json!(["i:a:\"<x>\\é"])),
            serde_json::json!(["i:a:\\\"<x>\\\\\\u{e9}"])
        );
    }

    #[test]
    fn the_page_never_retries_its_own_jobs() {
        assert!(retryable("engine.webhook") && retryable("mail.send"));
        assert!(!retryable(kind::RETRY_DEAD) && !retryable(kind::REPAIR));
        assert!(!retryable("Bad kind"));
    }

    #[test]
    fn every_action_has_its_own_kind_and_a_cooldown() {
        for x in ACTIONS {
            assert!(engine_jobs::valid_kind(x.kind), "{}", x.kind);
            assert!(x.cooldown >= Duration::from_secs(60), "{}", x.slug);
            assert_eq!(ACTIONS.iter().filter(|y| y.kind == x.kind).count(), 1);
        }
        // Rendering everything again, the file check, the index rebuild and
        // retrying dead jobs are heavy (D039).
        for slug in ["rerender-all", "repair", "reindex", "retry-dead"] {
            assert!(action(slug).unwrap().heavy, "{slug}");
        }
    }
}
