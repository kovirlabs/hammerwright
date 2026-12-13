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

pub const ACTIONS: [Action; 5] = [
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
];

/// At most this many tags per re-render.
const MAX_TAGS: usize = 20;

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
            let last = states.iter().find(|st| st.kind == x.kind).map(|st| {
                context! {
                    at => st.queued_at.to_string(),
                    by => st.queued_by,
                    status => st.status.as_deref().unwrap_or("gone"),
                    error => st.last_error.as_deref().map(|e| e.chars().take(200).collect::<String>()),
                }
            });
            context! { slug => x.slug, heavy => x.heavy, icon => x.icon, last }
        })
        .collect();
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
            actions, refusal, notice, tags,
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
) -> Response {
    let s = match a.require(&headers, &uri).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    if let Err(r) = allowed(&a, &s) {
        return *r;
    }
    let Some(x) = action(&slug) else {
        return a.not_found(&s);
    };
    if !x.heavy {
        return see_other("/admin/maintenance/");
    }
    if let Some(r) = Admin::change_recheck(&s, &format!("/admin/maintenance/{}/", x.slug)) {
        return r;
    }
    a.page(
        StatusCode::OK,
        "admin/maintenance_confirm.html",
        a.base(&s, "Site maintenance"),
        context! { slug => x.slug, icon => x.icon },
    )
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
    let Some(x) = action(&slug) else {
        return a.not_found(&s);
    };
    let tags_in = form.get("tags").unwrap_or("").to_string();
    if let Some(r) = host_refusal(&a) {
        return view(&a, &s, &jobs, Some((x, r)), None, &tags_in).await;
    }
    if x.heavy {
        let next = format!("/admin/maintenance/{}/", x.slug);
        if let Some(r) = Admin::change_recheck(&s, &next) {
            return r;
        }
        if form.get("confirm") != Some("yes") {
            return see_other(&next);
        }
    }
    let mut payload = serde_json::Map::new();
    if x.kind == kind::RERENDER_TAGS {
        match parse_tags(&tags_in) {
            Some(t) => {
                payload.insert("tags".into(), t.into());
            }
            None => return view(&a, &s, &jobs, Some((x, Refusal::Tags)), None, &tags_in).await,
        }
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

/// Cache tags separated by spaces or commas: each a valid tag, 1 to
/// [`MAX_TAGS`] of them, duplicates dropped.
fn parse_tags(input: &str) -> Option<Vec<String>> {
    let mut out: Vec<String> = Vec::new();
    for t in input
        .split([' ', ',', '\n', '\r', '\t'])
        .filter(|t| !t.is_empty())
    {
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
    }

    #[test]
    fn every_action_has_its_own_kind_and_a_cooldown() {
        for x in ACTIONS {
            assert!(engine_jobs::valid_kind(x.kind), "{}", x.kind);
            assert!(x.cooldown >= Duration::from_secs(60), "{}", x.slug);
            assert_eq!(ACTIONS.iter().filter(|y| y.kind == x.kind).count(), 1);
        }
        // Rendering everything again, the file check and the index rebuild
        // are heavy (D039).
        for slug in ["rerender-all", "repair", "reindex"] {
            assert!(action(slug).unwrap().heavy, "{slug}");
        }
    }
}
