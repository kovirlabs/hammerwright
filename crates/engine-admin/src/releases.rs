//! Releases (spec v1.2, part of the `workflow` feature): a set of drafts
//! across items, previewed as a whole site and published together, now or
//! at a set time.
//!
//! * Editors build releases: adding an item takes its current draft
//!   (its version). An item is in at most one open release (a unique
//!   index). Editing a member afterwards marks the release "changed since
//!   approval" until the member is taken again.
//! * A member is cleared when its draft passed its approval workflow: the
//!   last step's approval marks the member approved instead of publishing
//!   it ([`approve_member`]). An item no workflow definition covers is
//!   cleared when someone who may publish its type adds it.
//! * Admins and super-admins schedule and publish (D039), after the
//!   publish re-check (D020); both are audited. Every member must be
//!   cleared first.
//! * Publishing writes every member in one transaction ([`publish`]): the
//!   versioned save of each, the release's state, the audit rows. If any
//!   member fails, nothing is published and the release is marked failed
//!   with the reason. The committed changes reach the publish listener
//!   together, so the leader rebuilds them in one batch (the publish
//!   leader lock).
//! * Scheduled releases are published by the built-in schedule
//!   [`DUE_KIND`] (every minute), which runs once across nodes; the
//!   release's row is claimed by the publishing transaction, so it is
//!   published once even if two nodes run it. A time missed while no node
//!   ran is published at the next start and logged.
//! * The whole-site preview (`/admin/releases/<id>/preview/…`) renders any
//!   page with the members' drafts shown as published, on the admin's
//!   origin only, behind the session, `no-store` and `noindex`; links
//!   between pages stay inside the preview. Nothing of it is written.
//!
//! Releases are cell-local workflow state, not federated site data (D040).

use axum::Form;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use engine_auth::web::{FormData, see_other};
use engine_auth::{Action, Session};
use engine_content::lifecycle::{Action as LAction, Event};
use engine_content::store::{Actor, Changes, Item, Key, SaveError, Status, Store};
use engine_core::i18n::fluent::Arg;
use minijinja::{Value, context};

use crate::Admin;

/// The job kind that publishes scheduled releases.
pub const DUE_KIND: &str = "engine.releases.due";
/// A scheduled release published later than this after its time was
/// missed (no node ran then): logged as such.
const LATE_SECONDS: i64 = 120;
/// Members per release.
const MAX_MEMBERS: usize = 500;
/// Release states in which members may change and which may be published.
const OPEN: &[&str] = &["draft", "failed"];

pub mod sql {
    engine_db::statements! {
        LIST = "SELECT r.id, r.name, r.state, r.publish_at, r.created_at,
                coalesce(nullif(u.name, ''), u.email) AS by, r.last_error,
                (SELECT count(*) FROM engine_release_items m WHERE m.release_id = r.id) AS members
            FROM engine_releases r LEFT JOIN engine_users u ON u.id = r.created_by
            ORDER BY (r.state IN ('draft', 'scheduled', 'failed')) DESC,
                coalesce(r.publish_at, r.created_at) DESC, r.id DESC
            LIMIT 200";
        GET = "SELECT r.id, r.name, r.state, r.publish_at, r.created_at,
                coalesce(nullif(u.name, ''), u.email) AS by, r.last_error, 0::bigint AS members
            FROM engine_releases r LEFT JOIN engine_users u ON u.id = r.created_by
            WHERE r.id = $1";
        CREATE = "INSERT INTO engine_releases (name, created_by) VALUES ($1, $2) RETURNING id";
        DELETE = "DELETE FROM engine_releases WHERE id = $1 AND state IN ('draft', 'failed')";
        MEMBERS = "SELECT id, item_type, item_id, draft_version, live_version, approved_version
            FROM engine_release_items WHERE release_id = $1 ORDER BY id";
        LIVE_VERSION = "SELECT max(version) FROM engine_revisions
            WHERE content_type = $1 AND item_id = $2 AND data->>'status' = 'published'";
        // The release's row is share-locked: a publish claiming it waits
        // for this, and this for it (then finds it published).
        ADD = "INSERT INTO engine_release_items
                (release_id, item_type, item_id, draft_version, live_version, approved_version, added_by)
            SELECT $1, $2, $3, $4, $5, $6, $7
            WHERE EXISTS (SELECT 1 FROM engine_releases
                WHERE id = $1 AND state IN ('draft', 'failed') FOR SHARE)
            ON CONFLICT (release_id, item_type, item_id) DO UPDATE
                SET draft_version = EXCLUDED.draft_version,
                    live_version = EXCLUDED.live_version,
                    approved_version = EXCLUDED.approved_version
            RETURNING id";
        REMOVE = "DELETE FROM engine_release_items WHERE id = $1 AND release_id = $2
            AND EXISTS (SELECT 1 FROM engine_releases
                WHERE id = $2 AND state IN ('draft', 'failed') FOR SHARE)";
        OPEN_RELEASE_OF = "SELECT r.id, r.name FROM engine_release_items m
            JOIN engine_releases r ON r.id = m.release_id
            WHERE m.item_type = $1 AND m.item_id = $2 AND m.open";
        APPROVE_MEMBER = "UPDATE engine_release_items SET draft_version = $3, approved_version = $3
            WHERE item_type = $1 AND item_id = $2 AND open
            AND EXISTS (SELECT 1 FROM engine_releases r WHERE r.id = release_id
                AND r.state IN ('draft', 'failed'))";
        IN_REVIEW = "SELECT w.item_type, w.item_id FROM engine_workflow w
            JOIN engine_release_items m ON m.item_type = w.item_type AND m.item_id = w.item_id
            WHERE m.release_id = $1";
        SCHEDULE = "UPDATE engine_releases
            SET state = 'scheduled', publish_at = $2, scheduled_by = $3, last_error = ''
            WHERE id = $1 AND state IN ('draft', 'failed')";
        UNSCHEDULE = "UPDATE engine_releases SET state = 'draft' WHERE id = $1 AND state = 'scheduled'";
        // In the publishing transaction: the row stays locked until it
        // commits, so a second publisher waits and then finds no row.
        CLAIM = "UPDATE engine_releases SET state = 'published', published_at = $2, last_error = ''
            WHERE id = $1 AND state = ANY($3) AND ($4 OR publish_at <= $2)
            RETURNING id";
        CLOSE = "UPDATE engine_release_items SET open = false WHERE release_id = $1";
        FAIL = "UPDATE engine_releases SET state = 'failed', last_error = left($2, 2000)
            WHERE id = $1 AND state = ANY($3)";
        DUE = "SELECT id, publish_at FROM engine_releases
            WHERE state = 'scheduled' AND publish_at <= $1 ORDER BY publish_at, id LIMIT 50";
        PARSE_TIME = "SELECT ($1::timestamp AT TIME ZONE 'UTC')";
        STAMP = "SELECT coalesce(max(id), 0) FROM engine_changes";
    }
}

#[derive(sqlx::FromRow)]
struct Rel {
    id: i64,
    name: String,
    state: String,
    publish_at: Option<engine_db::Timestamp>,
    created_at: engine_db::Timestamp,
    by: Option<String>,
    last_error: String,
    members: i64,
}

#[derive(sqlx::FromRow, Clone)]
struct Member {
    id: i64,
    item_type: String,
    item_id: i64,
    draft_version: i32,
    live_version: Option<i32>,
    approved_version: Option<i32>,
}

fn db(a: &Admin) -> &engine_db::Db {
    a.auth().db()
}

fn tr(id: &str) -> String {
    engine_core::i18n::t(id, &[])
}

fn say(a: &Admin, s: &Session, status: StatusCode, title: &str, message: &str) -> Response {
    a.message(s, status, &tr(title), &tr(message))
}

/// Who builds releases: anyone who may edit some content type.
fn builds(a: &Admin, s: &Session) -> bool {
    a.store()
        .registry()
        .types()
        .any(|t| s.access.can(&t.name, Action::Edit))
}

/// Who sees releases: builders, and admins (who schedule and publish).
fn sees(a: &Admin, s: &Session) -> bool {
    s.access.is_admin() || builds(a, s)
}

/// The release a workflow's last approval clears an item for, if it is a
/// member of an open release: its draft at `version` is marked approved
/// (and is the draft the release publishes) instead of being published.
/// `Ok(None)` when the item is in no open release.
pub(crate) async fn approve_member(
    db: &engine_db::Db,
    ty: &str,
    id: i64,
    version: i32,
) -> anyhow::Result<Option<String>> {
    let Some((_, name)) = sql::OPEN_RELEASE_OF
        .bind(ty)
        .bind(id)
        .fetch_optional::<(i64, String)>(db)
        .await?
    else {
        return Ok(None);
    };
    sql::APPROVE_MEMBER
        .bind(ty)
        .bind(id)
        .bind(version)
        .execute(db)
        .await?;
    Ok(Some(name))
}

/// Where a member stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Standing {
    /// Approved, unchanged since: ready to publish.
    Ready,
    /// Edited after it was added or approved.
    Changed,
    /// Waiting in its review.
    InReview,
    /// Not yet approved.
    Unapproved,
    /// Published (or deleted) by other means meanwhile.
    Gone,
}

impl Standing {
    fn key(self) -> &'static str {
        match self {
            Standing::Ready => "ready",
            Standing::Changed => "changed",
            Standing::InReview => "in-review",
            Standing::Unapproved => "unapproved",
            Standing::Gone => "gone",
        }
    }
}

fn standing(m: &Member, item: Option<&Item>, in_review: bool) -> Standing {
    match item {
        None => Standing::Gone,
        Some(i) if i.status == Status::Published => Standing::Gone,
        Some(i) if i.version != m.draft_version => Standing::Changed,
        Some(_) if in_review => Standing::InReview,
        Some(_) if m.approved_version != Some(m.draft_version) => Standing::Unapproved,
        Some(_) => Standing::Ready,
    }
}

async fn get(a: &Admin, id: i64) -> anyhow::Result<Option<Rel>> {
    Ok(sql::GET.bind(id).fetch_optional(db(a)).await?)
}

async fn members(db: &engine_db::Db, id: i64) -> anyhow::Result<Vec<Member>> {
    Ok(sql::MEMBERS.bind(id).fetch_all(db).await?)
}

/// Each member with its item (as stored now) and standing.
async fn standings(a: &Admin, id: i64) -> anyhow::Result<Vec<(Member, Option<Item>, Standing)>> {
    let ms = members(db(a), id).await?;
    let review: Vec<(String, i64)> = sql::IN_REVIEW.bind(id).fetch_all(db(a)).await?;
    let mut out = Vec::with_capacity(ms.len());
    for m in ms {
        let item = if a.store().registry().get(&m.item_type).is_some() {
            a.store()
                .get(&m.item_type, &Key::Id(m.item_id), None)
                .await?
        } else {
            None
        };
        let in_review = review
            .iter()
            .any(|(t, i)| *t == m.item_type && *i == m.item_id);
        let st = standing(&m, item.as_ref(), in_review);
        out.push((m, item, st));
    }
    Ok(out)
}

/// A release's audit row (schedule, unschedule, publish, failure).
async fn audit(ex: &mut engine_db::Tx, id: i64, action: LAction, actor: &Actor, note: String) {
    let ev = Event {
        id: engine_content::lifecycle::random_hex(8),
        source: "release",
        object_type: "release".into(),
        object_id: id.to_string(),
        action,
        actor: actor.clone(),
        before: None,
        after: None,
        note: Some(note),
        locale: None,
        group: None,
        sensitive: Vec::new(),
    };
    if let Err(e) = engine_content::lifecycle::audit::write(ex, &ev).await {
        eprintln!("releases: recording release #{id} in the audit log: {e:#}");
    }
}

async fn audit_alone(db: &engine_db::Db, id: i64, action: LAction, actor: &Actor, note: String) {
    match db.begin().await {
        Ok(mut tx) => {
            audit(&mut tx, id, action, actor, note).await;
            if let Err(e) = tx.commit().await {
                eprintln!("releases: recording release #{id} in the audit log: {e:#}");
            }
        }
        Err(e) => eprintln!("releases: recording release #{id} in the audit log: {e:#}"),
    }
}

/// What [`publish`] did.
#[derive(Debug, PartialEq, Eq)]
pub enum Published {
    /// Every member was published (how many).
    Done(usize),
    /// The release was not in a state to publish (another node published
    /// it, or it was unscheduled meanwhile): nothing was done.
    NotDue,
    /// Refused or failed: nothing was published; the release is marked
    /// failed with this reason.
    Failed(String),
}

/// Publish release `id`: every member's draft, in one transaction with the
/// release's state and audit rows. With `scheduled`, only a scheduled
/// release whose time has come (the due job); else a draft, failed or
/// scheduled one (publish now). If any member cannot be published, nothing
/// is, and the release is marked failed with the reason.
pub async fn publish(
    store: &Store,
    id: i64,
    actor: &Actor,
    scheduled: bool,
) -> anyhow::Result<Published> {
    let states: Vec<String> = if scheduled {
        vec!["scheduled".into()]
    } else {
        vec!["draft".into(), "failed".into(), "scheduled".into()]
    };
    let now = engine_db::Timestamp::now();
    let mut batch = match store.batch().await {
        Ok(b) => b,
        Err(e) => return Err(anyhow::anyhow!("{e}")),
    };
    let claimed: Option<i64> = sql::CLAIM
        .bind(id)
        .bind(now)
        .bind(states.clone())
        .bind(!scheduled)
        .scalar_opt(batch.tx()?)
        .await?;
    if claimed.is_none() {
        return Ok(Published::NotDue);
    }
    let result: Result<usize, String> = async {
        let ms: Vec<Member> = sql::MEMBERS
            .bind(id)
            .fetch_all(batch.tx().map_err(|e| e.to_string())?)
            .await
            .map_err(|e| e.to_string())?;
        if ms.is_empty() {
            return Err(tr("admin-rel-err-empty"));
        }
        for m in &ms {
            if m.approved_version != Some(m.draft_version) {
                return Err(engine_core::i18n::t(
                    "admin-rel-err-unapproved",
                    &[("item", Arg::Str(format!("{} #{}", m.item_type, m.item_id)))],
                ));
            }
            batch
                .update(
                    &m.item_type,
                    m.item_id,
                    m.draft_version,
                    &Changes::default().status(Status::Published),
                    actor,
                )
                .await
                .map_err(|e| match e {
                    SaveError::Conflict { .. } => engine_core::i18n::t(
                        "admin-rel-err-changed",
                        &[("item", Arg::Str(format!("{} #{}", m.item_type, m.item_id)))],
                    ),
                    e => format!("{} #{}: {e}", m.item_type, m.item_id),
                })?;
        }
        let tx = batch.tx().map_err(|e| e.to_string())?;
        sql::CLOSE
            .bind(id)
            .execute(&mut *tx)
            .await
            .map_err(|e| e.to_string())?;
        audit(
            tx,
            id,
            LAction::Publish,
            actor,
            format!("release published: {} item(s)", ms.len()),
        )
        .await;
        Ok(ms.len())
    }
    .await;
    match result {
        Ok(n) => match batch.commit().await {
            Ok(()) => Ok(Published::Done(n)),
            Err(e) => fail(store.db(), id, &states, actor, e.to_string()).await,
        },
        Err(why) => {
            // Dropping the batch rolls every member back.
            drop(batch);
            fail(store.db(), id, &states, actor, why).await
        }
    }
}

async fn fail(
    db: &engine_db::Db,
    id: i64,
    states: &[String],
    actor: &Actor,
    why: String,
) -> anyhow::Result<Published> {
    eprintln!("releases: release #{id} not published: {why}");
    sql::FAIL
        .bind(id)
        .bind(why.as_str())
        .bind(states.to_vec())
        .execute(db)
        .await?;
    audit_alone(
        db,
        id,
        LAction::Update,
        actor,
        format!("release failed: {why}"),
    )
    .await;
    Ok(Published::Failed(why))
}

/// Publish every scheduled release whose time has come (job
/// [`DUE_KIND`]). Returns how many were published.
pub async fn publish_due(store: &Store) -> anyhow::Result<usize> {
    let now = engine_db::Timestamp::now();
    let due: Vec<(i64, engine_db::Timestamp)> = sql::DUE.bind(now).fetch_all(store.db()).await?;
    let actor = Actor::job(DUE_KIND);
    let mut done = 0;
    for (id, at) in due {
        let late = now.unix() - at.unix();
        match publish(store, id, &actor, true).await? {
            Published::Done(n) => {
                done += 1;
                if late > LATE_SECONDS {
                    eprintln!(
                        "releases: release #{id} missed its time {} (no node was running); published {n} item(s) {late} s late",
                        at.iso()
                    );
                } else {
                    eprintln!("releases: release #{id} published: {n} item(s)");
                }
            }
            Published::NotDue => {}
            Published::Failed(_) => {}
        }
    }
    Ok(done)
}

fn state_label(state: &str) -> String {
    tr(&format!("admin-rel-state-{state}"))
}

fn card(r: &Rel) -> Value {
    context! {
        id => r.id, name => r.name, state => r.state, state_label => state_label(&r.state),
        publish_at => r.publish_at.as_ref().map(|t| t.iso()),
        created_at => r.created_at.iso(), by => r.by, members => r.members,
        error => r.last_error,
    }
}

/// `GET /admin/releases/`: open releases first, as cards.
pub(crate) async fn list(State(a): State<Admin>, headers: HeaderMap, uri: Uri) -> Response {
    let s = match a.require(&headers, &uri).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    if !sees(&a, &s) {
        return a.forbidden(&s, &tr("admin-rel-forbidden"));
    }
    let rows: Vec<Rel> = match sql::LIST.q().fetch_all(db(&a)).await {
        Ok(r) => r,
        Err(e) => return a.error(&s, e),
    };
    let releases: Vec<Value> = rows.iter().map(card).collect();
    a.page(
        StatusCode::OK,
        "admin/releases.html",
        a.base(&s, &tr("admin-releases")),
        context! { releases, can_build => builds(&a, &s) },
    )
}

/// `POST /admin/releases/`: a new release (builders).
pub(crate) async fn create(
    State(a): State<Admin>,
    headers: HeaderMap,
    uri: Uri,
    Form(form): Form<FormData>,
) -> Response {
    let s = match a.require_post(&headers, &uri, &form).await {
        Ok(v) => v,
        Err(r) => return *r,
    };
    if !builds(&a, &s) {
        return a.forbidden(&s, &tr("admin-rel-forbidden-build"));
    }
    let name = form.get("name").map(str::trim).unwrap_or_default();
    if name.is_empty() || name.chars().count() > 200 || name.chars().any(char::is_control) {
        return say(
            &a,
            &s,
            StatusCode::BAD_REQUEST,
            "admin-rel-name-bad",
            "admin-rel-name-bad-text",
        );
    }
    match sql::CREATE
        .bind(name)
        .bind(s.user.id)
        .scalar::<i64>(db(&a))
        .await
    {
        Ok(id) => see_other(&format!("/admin/releases/{id}/")),
        Err(e) => a.error(&s, e),
    }
}

/// `GET /admin/releases/<id>/`: its members as cards, adding items, the
/// preview link, scheduling and publishing.
pub(crate) async fn detail(
    State(a): State<Admin>,
    headers: HeaderMap,
    uri: Uri,
    Path(id): Path<i64>,
) -> Response {
    let s = match a.require(&headers, &uri).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    if !sees(&a, &s) {
        return a.forbidden(&s, &tr("admin-rel-forbidden"));
    }
    let r = match get(&a, id).await {
        Ok(Some(r)) => r,
        Ok(None) => return a.not_found(&s),
        Err(e) => return a.error(&s, e),
    };
    let rows = match standings(&a, id).await {
        Ok(v) => v,
        Err(e) => return a.error(&s, e),
    };
    let open = OPEN.contains(&r.state.as_str());
    let reg = a.store().registry();
    let mut changed = false;
    let mut ready = !rows.is_empty();
    let items: Vec<Value> = rows
        .iter()
        .map(|(m, item, st)| {
            changed |= *st == Standing::Changed;
            ready &= *st == Standing::Ready;
            let t = reg.get(&m.item_type);
            let title = match (t, item) {
                (Some(t), Some(i)) => crate::content::title_of(t, i),
                _ => format!("{} #{}", m.item_type, m.item_id),
            };
            context! {
                id => m.id, ty => m.item_type, item_id => m.item_id, title,
                type_label => t.map(|t| t.label.clone()).unwrap_or_else(|| m.item_type.clone()),
                draft_version => m.draft_version, live_version => m.live_version,
                standing => st.key(), standing_label => tr(&format!("admin-rel-standing-{}", st.key())),
                can_change => open && s.access.can(&m.item_type, Action::Edit),
            }
        })
        .collect();
    let types: Vec<Value> = reg
        .types()
        .filter(|t| s.access.can(&t.name, Action::Edit))
        .map(|t| context! { name => t.name, label => t.label })
        .collect();
    let rel = card(&r);
    let title = r.name.clone();
    a.page(
        StatusCode::OK,
        "admin/release.html",
        a.base(&s, &title),
        context! {
            release => rel, items, types, open, changed, ready,
            count => rows.len(),
            can_build => open && builds(&a, &s),
            can_publish => s.access.is_admin() && (open || r.state == "scheduled"),
            notice => uri.query().and_then(|q| q.strip_prefix("notice=")).map(|n| tr(&format!("admin-rel-notice-{n}"))),
        },
    )
}

/// Valid `datetime-local` text (`YYYY-MM-DDTHH:MM`, seconds optional).
fn datetime_ok(v: &str) -> bool {
    let b = v.as_bytes();
    (b.len() == 16 || b.len() == 19)
        && b.iter().enumerate().all(|(i, c)| match i {
            4 | 7 => *c == b'-',
            10 => *c == b'T',
            13 | 16 => *c == b':',
            _ => c.is_ascii_digit(),
        })
}

/// `POST /admin/releases/<id>/`: add, take again, remove, schedule,
/// unschedule, publish now, delete.
pub(crate) async fn act(
    State(a): State<Admin>,
    headers: HeaderMap,
    uri: Uri,
    Path(id): Path<i64>,
    Form(form): Form<FormData>,
) -> Response {
    let s = match a.require_post(&headers, &uri, &form).await {
        Ok(v) => v,
        Err(r) => return *r,
    };
    let here = format!("/admin/releases/{id}/");
    if !sees(&a, &s) {
        return a.forbidden(&s, &tr("admin-rel-forbidden"));
    }
    let r = match get(&a, id).await {
        Ok(Some(r)) => r,
        Ok(None) => return a.not_found(&s),
        Err(e) => return a.error(&s, e),
    };
    let action = form.get("action").unwrap_or_default().to_string();
    match action.as_str() {
        "add" | "retake" => add(&a, &s, &r, &form, &here).await,
        "remove" => {
            let Some(mid) = form.get("member").and_then(|v| v.parse::<i64>().ok()) else {
                return say(
                    &a,
                    &s,
                    StatusCode::BAD_REQUEST,
                    "admin-wf-form-incomplete",
                    "admin-wf-reload-and-retry",
                );
            };
            let ms = match members(db(&a), id).await {
                Ok(m) => m,
                Err(e) => return a.error(&s, e),
            };
            let Some(m) = ms.iter().find(|m| m.id == mid) else {
                return a.not_found(&s);
            };
            if !s.access.can(&m.item_type, Action::Edit) {
                return a.forbidden(&s, &tr("admin-rel-forbidden-build"));
            }
            match sql::REMOVE.bind(mid).bind(id).execute(db(&a)).await {
                Ok(1) => see_other(&format!("{here}?notice=removed")),
                Ok(_) => say(
                    &a,
                    &s,
                    StatusCode::CONFLICT,
                    "admin-rel-not-open",
                    "admin-rel-not-open-text",
                ),
                Err(e) => a.error(&s, e),
            }
        }
        "delete" => {
            if !(s.access.is_admin() || (builds(&a, &s) && r.members == 0)) {
                return a.forbidden(&s, &tr("admin-rel-forbidden-build"));
            }
            match sql::DELETE.bind(id).execute(db(&a)).await {
                Ok(1) => see_other("/admin/releases/"),
                Ok(_) => say(
                    &a,
                    &s,
                    StatusCode::CONFLICT,
                    "admin-rel-not-open",
                    "admin-rel-not-open-text",
                ),
                Err(e) => a.error(&s, e),
            }
        }
        "schedule" | "publish" | "unschedule" => {
            if !s.access.is_admin() {
                return a.forbidden(&s, &tr("admin-rel-forbidden-publish"));
            }
            if action != "unschedule"
                && let Some(resp) = a.publish_recheck(&s, &here).await
            {
                return resp;
            }
            let actor = Admin::actor(&s, &headers);
            if action == "unschedule" {
                return match sql::UNSCHEDULE.bind(id).execute(db(&a)).await {
                    Ok(1) => {
                        audit_alone(
                            db(&a),
                            id,
                            LAction::Update,
                            &actor,
                            "release unscheduled".into(),
                        )
                        .await;
                        see_other(&format!("{here}?notice=unscheduled"))
                    }
                    Ok(_) => say(
                        &a,
                        &s,
                        StatusCode::CONFLICT,
                        "admin-rel-not-scheduled",
                        "admin-rel-not-scheduled-text",
                    ),
                    Err(e) => a.error(&s, e),
                };
            }
            // Every member approved and unchanged, none in review.
            let rows = match standings(&a, id).await {
                Ok(v) => v,
                Err(e) => return a.error(&s, e),
            };
            if rows.is_empty() || rows.iter().any(|(_, _, st)| *st != Standing::Ready) {
                return say(
                    &a,
                    &s,
                    StatusCode::CONFLICT,
                    "admin-rel-not-ready",
                    "admin-rel-not-ready-text",
                );
            }
            if action == "publish" {
                return match publish(a.store(), id, &actor, false).await {
                    Ok(Published::Done(_)) => see_other(&format!("{here}?notice=published")),
                    Ok(Published::NotDue) => say(
                        &a,
                        &s,
                        StatusCode::CONFLICT,
                        "admin-rel-not-open",
                        "admin-rel-not-open-text",
                    ),
                    Ok(Published::Failed(_)) => see_other(&format!("{here}?notice=failed")),
                    Err(e) => a.error(&s, e),
                };
            }
            let at = form.get("publish_at").map(str::trim).unwrap_or_default();
            if !datetime_ok(at) {
                return say(
                    &a,
                    &s,
                    StatusCode::BAD_REQUEST,
                    "admin-rel-time-bad",
                    "admin-rel-time-bad-text",
                );
            }
            let when: engine_db::Timestamp = match sql::PARSE_TIME.bind(at).scalar(db(&a)).await {
                Ok(t) => t,
                Err(_) => {
                    return say(
                        &a,
                        &s,
                        StatusCode::BAD_REQUEST,
                        "admin-rel-time-bad",
                        "admin-rel-time-bad-text",
                    );
                }
            };
            match sql::SCHEDULE
                .bind(id)
                .bind(when)
                .bind(s.user.id)
                .execute(db(&a))
                .await
            {
                Ok(1) => {
                    audit_alone(
                        db(&a),
                        id,
                        LAction::Update,
                        &actor,
                        format!("release scheduled for {}", when.iso()),
                    )
                    .await;
                    see_other(&format!("{here}?notice=scheduled"))
                }
                Ok(_) => say(
                    &a,
                    &s,
                    StatusCode::CONFLICT,
                    "admin-rel-not-open",
                    "admin-rel-not-open-text",
                ),
                Err(e) => a.error(&s, e),
            }
        }
        _ => say(
            &a,
            &s,
            StatusCode::BAD_REQUEST,
            "admin-wf-form-incomplete",
            "admin-wf-reload-and-retry",
        ),
    }
}

/// Add an item (or take a member's current draft again).
async fn add(a: &Admin, s: &Session, r: &Rel, form: &FormData, here: &str) -> Response {
    let ty = form.get("type").unwrap_or_default().to_string();
    let key = form.get("item").map(str::trim).unwrap_or_default();
    let Some(t) = a.store().registry().get(&ty).cloned() else {
        return say(
            a,
            s,
            StatusCode::BAD_REQUEST,
            "admin-rel-item-unknown",
            "admin-rel-item-unknown-text",
        );
    };
    if !s.access.can(&ty, Action::Edit) {
        return a.forbidden(s, &tr("admin-rel-forbidden-build"));
    }
    if key.is_empty() {
        return say(
            a,
            s,
            StatusCode::BAD_REQUEST,
            "admin-rel-item-unknown",
            "admin-rel-item-unknown-text",
        );
    }
    let item = match a.store().get(&ty, &Key::parse(key), None).await {
        Ok(Some(i)) => i,
        Ok(None) => {
            return say(
                a,
                s,
                StatusCode::NOT_FOUND,
                "admin-rel-item-unknown",
                "admin-rel-item-unknown-text",
            );
        }
        Err(e) => return a.error(s, e),
    };
    if item.status == Status::Published {
        return say(
            a,
            s,
            StatusCode::CONFLICT,
            "admin-rel-item-published",
            "admin-rel-item-published-text",
        );
    }
    let current = match members(db(a), r.id).await {
        Ok(m) => m,
        Err(e) => return a.error(s, e),
    };
    let is_member = current
        .iter()
        .any(|m| m.item_type == ty && m.item_id == item.id);
    if !is_member && current.len() >= MAX_MEMBERS {
        return say(
            a,
            s,
            StatusCode::CONFLICT,
            "admin-rel-full",
            "admin-rel-full-text",
        );
    }
    // Cleared now when no workflow covers it and the adder may publish it;
    // else its review's last approval clears it.
    let defs = match crate::workflow::definitions(db(a)).await {
        Ok(d) => d,
        Err(e) => return a.error(s, e),
    };
    let covered = crate::workflow::definition_for(&defs, &t, &item).is_some();
    let approved = (!covered && s.access.can(&ty, Action::Publish)).then_some(item.version);
    let live: Option<i32> = match sql::LIVE_VERSION
        .bind(ty.as_str())
        .bind(item.id)
        .scalar_opt::<Option<i32>>(db(a))
        .await
    {
        Ok(v) => v.flatten(),
        Err(e) => return a.error(s, e),
    };
    let r2 = sql::ADD
        .bind(r.id)
        .bind(ty.as_str())
        .bind(item.id)
        .bind(item.version)
        .bind(live)
        .bind(approved)
        .bind(s.user.id)
        .scalar_opt::<i64>(db(a))
        .await;
    match r2 {
        Ok(Some(_)) => see_other(&format!("{here}?notice=added")),
        Ok(None) => say(
            a,
            s,
            StatusCode::CONFLICT,
            "admin-rel-not-open",
            "admin-rel-not-open-text",
        ),
        Err(sqlx::Error::Database(d)) if d.code().as_deref() == Some("23505") => say(
            a,
            s,
            StatusCode::CONFLICT,
            "admin-rel-item-elsewhere",
            "admin-rel-item-elsewhere-text",
        ),
        Err(e) => a.error(s, e),
    }
}

/// `GET /admin/releases/<id>/preview/<path>`: the site's page at `path`
/// with the release's drafts shown as published.
pub(crate) async fn preview(
    State(a): State<Admin>,
    headers: HeaderMap,
    uri: Uri,
    Path(params): Path<Vec<(String, String)>>,
) -> Response {
    let s = match a.require(&headers, &uri).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    if !sees(&a, &s) {
        return a.forbidden(&s, &tr("admin-rel-forbidden"));
    }
    let Some(id) = params
        .iter()
        .find(|(k, _)| k == "id")
        .and_then(|(_, v)| v.parse::<i64>().ok())
    else {
        return a.not_found(&s);
    };
    let path = params
        .iter()
        .find(|(k, _)| k == "path")
        .map(|(_, v)| format!("/{v}"))
        .unwrap_or_else(|| "/".into());
    let Some(p) = a.preview() else {
        return a.not_found(&s);
    };
    let r = match get(&a, id).await {
        Ok(Some(r)) => r,
        Ok(None) => return a.not_found(&s),
        Err(e) => return a.error(&s, e),
    };
    let rows = match standings(&a, id).await {
        Ok(v) => v,
        Err(e) => return a.error(&s, e),
    };
    // The drafts as stored now; a member published or deleted meanwhile
    // shows as it is.
    let drafts: Vec<Item> = rows
        .iter()
        .filter(|(_, _, st)| *st != Standing::Gone)
        .filter_map(|(_, i, _)| i.clone())
        .collect();
    let stamp: i64 = match sql::STAMP.q().scalar(db(&a)).await {
        Ok(v) => v,
        Err(e) => return a.error(&s, e),
    };
    let mut key = format!("{id}:{stamp}");
    for d in &drafts {
        key.push_str(&format!(":{}/{}@{}", d.content_type, d.id, d.version));
    }
    let base = format!("/admin/releases/{id}/preview/");
    match p.render_site(key, drafts, &path, &headers).await {
        Ok(Some(html)) => {
            let html = keep_inside(&html, &base, a.auth().public_url());
            let banner = format!(
                "<p role=\"status\" class=\"hw-release-preview\"><strong>{}</strong> {} <a href=\"/admin/releases/{id}/\">{}</a></p>",
                html_escape(&tr("admin-rel-preview")),
                html_escape(&engine_core::i18n::t(
                    "admin-rel-preview-text",
                    &[
                        ("name", Arg::Str(r.name.clone())),
                        ("count", Arg::Num(rows.len() as f64))
                    ],
                )),
                html_escape(&tr("admin-rel-back")),
            );
            let html = match html.find("<body") {
                Some(i) => match html[i..].find('>') {
                    Some(j) => format!("{}{banner}{}", &html[..i + j + 1], &html[i + j + 1..]),
                    None => html,
                },
                None => format!("{banner}{html}"),
            };
            let mut resp = (StatusCode::OK, html).into_response();
            let h = resp.headers_mut();
            h.insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("text/html; charset=utf-8"),
            );
            h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
            h.insert(
                "x-robots-tag",
                HeaderValue::from_static("noindex, nofollow"),
            );
            h.insert(
                header::X_CONTENT_TYPE_OPTIONS,
                HeaderValue::from_static("nosniff"),
            );
            h.insert(
                header::X_FRAME_OPTIONS,
                HeaderValue::from_static("SAMEORIGIN"),
            );
            resp
        }
        Ok(None) => say(
            &a,
            &s,
            StatusCode::NOT_FOUND,
            "admin-rel-preview-none",
            "admin-rel-preview-none-text",
        ),
        Err(e) => a.error(&s, e),
    }
}

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// Links to the site's pages (`href` to a path ending in `/`, on this
/// origin or the public URL) point into the preview under `base`; assets,
/// the admin, accounts and engine endpoints are left as they are.
pub(crate) fn keep_inside(html: &str, base: &str, public_url: &str) -> String {
    let public = public_url.trim_end_matches('/');
    let mut out = String::with_capacity(html.len() + 256);
    let mut rest = html;
    while let Some(i) = rest.find("href=\"") {
        let (head, tail) = rest.split_at(i + 6);
        out.push_str(head);
        let end = tail.find('"').unwrap_or(tail.len());
        let value = &tail[..end];
        let local = if !public.is_empty() && value.starts_with(public) {
            let v = &value[public.len()..];
            if v.is_empty() {
                Some("/")
            } else {
                Some(v).filter(|v| v.starts_with('/'))
            }
        } else {
            Some(value).filter(|v| v.starts_with('/') && !v.starts_with("//"))
        };
        match local {
            Some(p) if is_page(p) => {
                out.push_str(base);
                out.push_str(p.trim_start_matches('/'));
            }
            _ => out.push_str(value),
        }
        rest = &tail[end..];
    }
    out.push_str(rest);
    out
}

fn is_page(p: &str) -> bool {
    let path = p.split(['?', '#']).next().unwrap_or("");
    path.ends_with('/')
        && !["/admin/", "/account/", "/_engine/", "/api/"]
            .iter()
            .any(|x| path.starts_with(x))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_stay_inside_the_preview() {
        let base = "/admin/releases/7/preview/";
        let html = r#"<a href="/">Home</a><a href="/news/a/?x=1#t">A</a><link href="/assets/s.css"><a href="https://ex.org/about/">About</a><a href="https://other.org/x/">O</a><a href="/admin/">Admin</a><a href="//cdn/x/">C</a>"#;
        let out = keep_inside(html, base, "https://ex.org");
        assert!(
            out.contains(r#"href="/admin/releases/7/preview/""#),
            "{out}"
        );
        assert!(out.contains(r#"href="/admin/releases/7/preview/news/a/?x=1#t""#));
        assert!(out.contains(r#"href="/assets/s.css""#));
        assert!(out.contains(r#"href="/admin/releases/7/preview/about/""#));
        assert!(out.contains(r#"href="https://other.org/x/""#));
        assert!(out.contains(r#"href="/admin/""#));
        assert!(out.contains(r#"href="//cdn/x/""#));
    }

    #[test]
    fn datetime_local_values() {
        assert!(datetime_ok("2026-12-24T09:30"));
        assert!(datetime_ok("2026-12-24T09:30:15"));
        assert!(!datetime_ok("2026-12-24 09:30"));
        assert!(!datetime_ok("tomorrow"));
    }
}
