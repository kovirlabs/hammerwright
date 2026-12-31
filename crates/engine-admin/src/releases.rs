//! Releases (spec v1.2, part of the `workflow` feature): a set of drafts
//! across items, previewed as a whole site and published together, now or
//! at a set time.
//!
//! * Editors build releases: adding an item takes its current draft
//!   (its version): its row, or the draft staged over a published item
//!   (D053). An item is in at most one open release (a unique
//!   index). Editing a member afterwards marks the release "changed since
//!   approval" until the member is taken again.
//! * A member is cleared when its draft passed its approval workflow: the
//!   last step's approval marks the member approved instead of publishing
//!   it ([`approve_member`]). An item no workflow definition covers is
//!   cleared when someone who may publish its type adds it.
//! * Admins and super-admins schedule and publish (D039), after the
//!   publish re-check (D020); both are audited. Every member must be
//!   cleared first.
//! * A role limited to sections or languages adds, takes again, removes and
//!   copies only items its limits cover, and is shown the others by number.
//!   It never publishes, schedules or rolls back a release: that writes
//!   every member, and is the admins', whose roles have no limits.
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

use std::collections::HashMap;

use axum::Form;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use engine_auth::web::{FormData, see_other};
use engine_auth::{Access, Action, Session};
use engine_content::lifecycle::{Action as LAction, Event};
use engine_content::scope::covers_working;
use engine_content::store::{Actor, Changes, Item, Key, SaveError, Status, Store, Working, holds};
use engine_core::i18n::fluent::Arg;
use minijinja::{Value, context};

use crate::Admin;
use crate::contrib::TypeRights;
use crate::preview::Preview;
use crate::quality;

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
                r.created_by, r.last_error,
                r.unpublish_at, r.embargo_until, r.ended_at, r.copied_from,
                (SELECT count(*) FROM engine_release_items m WHERE m.release_id = r.id) AS members
            FROM engine_releases r
            ORDER BY (r.state IN ('draft', 'scheduled', 'failed')) DESC,
                coalesce(r.publish_at, r.created_at) DESC, r.id DESC
            LIMIT 200";
        GET = "SELECT r.id, r.name, r.state, r.publish_at, r.created_at,
                r.created_by, r.last_error,
                r.unpublish_at, r.embargo_until, r.ended_at, r.copied_from, 0::bigint AS members
            FROM engine_releases r
            WHERE r.id = $1";
        CREATE = "INSERT INTO engine_releases (name, created_by) VALUES ($1, $2) RETURNING id";
        DELETE = "DELETE FROM engine_releases WHERE id = $1 AND state IN ('draft', 'failed')";
        MEMBERS = "SELECT id, item_type, item_id, draft_version, live_version, approved_version,
                published_version, staged
            FROM engine_release_items WHERE release_id = $1 ORDER BY id";
        // What a draft row replaces: the last version that was live. (A
        // staged draft replaces the live version it is based on.)
        LIVE_VERSION = "SELECT max(version) FROM engine_revisions
            WHERE content_type = $1 AND item_id = $2 AND data->>'status' = 'published'";
        // The release's row is share-locked: a publish claiming it waits
        // for this, and this for it (then finds it published).
        ADD = "INSERT INTO engine_release_items
                (release_id, item_type, item_id, draft_version, live_version, approved_version,
                 added_by, staged)
            SELECT $1, $2, $3, $4, $5, $6, $7, $8
            WHERE EXISTS (SELECT 1 FROM engine_releases
                WHERE id = $1 AND state IN ('draft', 'failed') FOR SHARE)
            ON CONFLICT (release_id, item_type, item_id) DO UPDATE
                SET draft_version = EXCLUDED.draft_version,
                    live_version = EXCLUDED.live_version,
                    approved_version = EXCLUDED.approved_version,
                    staged = EXCLUDED.staged
            RETURNING id";
        REMOVE = "DELETE FROM engine_release_items WHERE id = $1 AND release_id = $2
            AND EXISTS (SELECT 1 FROM engine_releases
                WHERE id = $2 AND state IN ('draft', 'failed') FOR SHARE)";
        OPEN_RELEASE_OF = "SELECT r.id, r.name FROM engine_release_items m
            JOIN engine_releases r ON r.id = m.release_id
            WHERE m.item_type = $1 AND m.item_id = $2 AND m.open";
        APPROVE_MEMBER = "UPDATE engine_release_items SET draft_version = $3, approved_version = $3,
                live_version = $4, staged = $5
            WHERE item_type = $1 AND item_id = $2 AND open
            AND EXISTS (SELECT 1 FROM engine_releases r WHERE r.id = release_id
                AND r.state IN ('draft', 'failed'))";
        IN_REVIEW = "SELECT w.item_type, w.item_id FROM engine_workflow w
            JOIN engine_release_items m ON m.item_type = w.item_type AND m.item_id = w.item_id
                AND m.staged = w.staged
            WHERE m.release_id = $1";
        SCHEDULE = "UPDATE engine_releases
            SET state = 'scheduled', publish_at = $2, scheduled_by = $3, last_error = ''
            WHERE id = $1 AND state IN ('draft', 'failed')";
        UNSCHEDULE = "UPDATE engine_releases SET state = 'draft' WHERE id = $1 AND state = 'scheduled'";
        // In the publishing transaction: the row stays locked until it
        // commits, so a second publisher waits and then finds no row.
        CLAIM = "UPDATE engine_releases SET state = 'published', published_at = $2, last_error = ''
            WHERE id = $1 AND state = ANY($3) AND ($4 OR publish_at <= $2)
            AND (embargo_until IS NULL OR embargo_until <= now())
            RETURNING id";
        PUBLISHED_VERSION = "UPDATE engine_release_items SET published_version = $2 WHERE id = $1";
        // An embargoed release holds each member (content/0005_holds), so
        // no other path publishes one early either.
        HOLD_MEMBERS = "INSERT INTO engine_publish_holds (item_type, item_id, source, until)
            SELECT item_type, item_id, $2, $3 FROM engine_release_items WHERE release_id = $1
            ON CONFLICT (item_type, item_id, source) DO UPDATE SET until = EXCLUDED.until";
        HOLD_MEMBER = "INSERT INTO engine_publish_holds (item_type, item_id, source, until)
            SELECT $2, $3, $4, r.embargo_until FROM engine_releases r
            WHERE r.id = $1 AND r.embargo_until > now()
            ON CONFLICT (item_type, item_id, source) DO UPDATE SET until = EXCLUDED.until";
        SET_EMBARGO = "UPDATE engine_releases SET embargo_until = $2::timestamptz
            WHERE id = $1 AND state IN ('draft', 'failed', 'scheduled')
            AND ($2::timestamptz IS NULL OR state <> 'scheduled' OR publish_at >= $2)";
        SET_UNPUBLISH = "UPDATE engine_releases SET unpublish_at = $2::timestamptz
            WHERE id = $1 AND state IN ('draft', 'failed', 'scheduled', 'published')
            AND ($2::timestamptz IS NULL OR $2 > coalesce(published_at, publish_at, '-infinity'))";
        ROLLBACK_CLAIM = "UPDATE engine_releases
            SET state = 'rolled_back', ended_at = now(), unpublish_at = NULL
            WHERE id = $1 AND state = 'published' RETURNING id";
        UNPUBLISH_DUE = "SELECT id FROM engine_releases
            WHERE state = 'published' AND unpublish_at <= now() ORDER BY unpublish_at, id LIMIT 50";
        UNPUBLISH_CLAIM = "UPDATE engine_releases
            SET state = 'unpublished', ended_at = now(), unpublish_at = NULL, last_error = ''
            WHERE id = $1 AND state = 'published' AND unpublish_at <= now() RETURNING id";
        UNPUBLISH_FAIL = "UPDATE engine_releases SET unpublish_at = NULL, last_error = left($2, 2000)
            WHERE id = $1 AND state = 'published'";
        COPY = "INSERT INTO engine_releases (name, created_by, copied_from)
            VALUES (left($1, 200), $2, $3) RETURNING id";
        // Scheduled unpublish of single items: the row is claimed (deleted)
        // in the unpublishing transaction, so once across nodes.
        ITEM_UNPUBLISH_DUE = "SELECT item_type, item_id FROM engine_item_unpublish
            WHERE unpublish_at <= now() ORDER BY unpublish_at LIMIT 100";
        ITEM_UNPUBLISH_CLAIM = "DELETE FROM engine_item_unpublish
            WHERE item_type = $1 AND item_id = $2 AND unpublish_at <= now() RETURNING unpublish_at";
        ITEM_UNPUBLISH_SET = "INSERT INTO engine_item_unpublish (item_type, item_id, unpublish_at, set_by)
            VALUES ($1, $2, $3, $4)
            ON CONFLICT (item_type, item_id) DO UPDATE
                SET unpublish_at = EXCLUDED.unpublish_at, set_by = EXCLUDED.set_by";
        ITEM_UNPUBLISH_CLEAR = "DELETE FROM engine_item_unpublish WHERE item_type = $1 AND item_id = $2";
        ITEM_UNPUBLISH_OF = "SELECT unpublish_at FROM engine_item_unpublish
            WHERE item_type = $1 AND item_id = $2";
        CLOSE = "UPDATE engine_release_items SET open = false WHERE release_id = $1";
        FAIL = "UPDATE engine_releases SET state = 'failed', last_error = left($2, 2000)
            WHERE id = $1 AND state = ANY($3)";
        DUE = "SELECT id, publish_at FROM engine_releases
            WHERE state = 'scheduled' AND publish_at <= $1 ORDER BY publish_at, id LIMIT 50";
        PARSE_TIME = "SELECT ($1::timestamp AT TIME ZONE 'UTC')";
        EMBARGOED = "SELECT coalesce(embargo_until > now(), false) FROM engine_releases WHERE id = $1";
        STAMP = "SELECT coalesce(max(id), 0) FROM engine_changes";
        // Who to tell when a due release is held: who made and who
        // scheduled it.
        OWNERS = "SELECT DISTINCT u FROM engine_releases r,
                unnest(ARRAY[r.created_by, r.scheduled_by]) AS u
            WHERE r.id = $1 AND u IS NOT NULL";
        NAME = "SELECT name FROM engine_releases WHERE id = $1";
    }
}

#[derive(sqlx::FromRow)]
struct Rel {
    id: i64,
    name: String,
    state: String,
    publish_at: Option<engine_db::Timestamp>,
    created_at: engine_db::Timestamp,
    created_by: Option<i64>,
    last_error: String,
    unpublish_at: Option<engine_db::Timestamp>,
    embargo_until: Option<engine_db::Timestamp>,
    ended_at: Option<engine_db::Timestamp>,
    copied_from: Option<i64>,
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
    published_version: Option<i32>,
    /// `draft_version` is a staged draft's, not the item's own row's.
    staged: bool,
}

fn db(a: &Admin) -> &engine_db::Db {
    a.store().db()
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
        .any(|t| s.access.role_can(&t.name, Action::Edit))
}

/// Who sees releases: builders, and admins (who schedule and publish).
fn sees(a: &Admin, s: &Session) -> bool {
    s.access.is_admin() || builds(a, s)
}

/// Who sees a member's draft (its title, its page in the preview, what the
/// checks found): who may view the item, and admins, who publish releases.
fn sees_member(s: &Session, rights: &TypeRights, ty: &str, id: i64) -> bool {
    s.access.is_admin() || rights.can(ty, id, Action::View)
}

/// The account's rights on a release's members.
async fn member_rights(a: &Admin, s: &Session, ms: Vec<&Member>) -> anyhow::Result<TypeRights> {
    let of = ms
        .iter()
        .map(|m| (m.item_type.as_str(), m.item_id))
        .collect();
    crate::contrib::rights_by_type(a, &s.access, of).await
}

/// The published version `w`'s draft replaces, if it ever had one.
async fn live_version(ex: impl engine_db::Exec, w: &Working) -> Result<Option<i32>, sqlx::Error> {
    if let Some(s) = w.staged.as_ref().filter(|_| w.is_staged()) {
        return Ok(Some(s.base));
    }
    Ok(sql::LIVE_VERSION
        .bind(w.live.content_type.as_str())
        .bind(w.live.id)
        .scalar_opt::<Option<i32>>(ex)
        .await?
        .flatten())
}

/// The release a workflow's last approval clears an item for, if it is a
/// member of an open release: its draft (as in `w`) is marked approved
/// (and is the draft the release publishes) instead of being published.
/// `Ok(None)` when the item is in no open release.
pub(crate) async fn approve_member(
    db: &engine_db::Db,
    w: &Working,
) -> anyhow::Result<Option<String>> {
    let (ty, id) = (w.live.content_type.as_str(), w.live.id);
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
        .bind(w.draft().version)
        .bind(live_version(db, w).await?)
        .bind(w.is_staged())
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
    /// The live page was edited after its staged draft was made from it.
    Moved,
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
            Standing::Moved => "moved",
            Standing::Gone => "gone",
        }
    }
}

fn standing(m: &Member, item: Option<&Working>, in_review: bool) -> Standing {
    match item {
        None => Standing::Gone,
        Some(w) if w.draft().status == Status::Published => Standing::Gone,
        Some(w) if w.is_staged() && w.moved() => Standing::Moved,
        Some(w) if w.is_staged() != m.staged || w.draft().version != m.draft_version => {
            Standing::Changed
        }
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

/// The members' items as stored now, by type and id: a fixed number of
/// queries per type.
async fn workings(store: &Store, ms: &[Member]) -> anyhow::Result<HashMap<(String, i64), Working>> {
    let mut by: HashMap<&str, Vec<i64>> = HashMap::new();
    for m in ms {
        by.entry(&m.item_type).or_default().push(m.item_id);
    }
    let mut out = HashMap::with_capacity(ms.len());
    for (ty, ids) in by {
        if store.registry().get(ty).is_none() {
            continue;
        }
        for w in store.workings(ty, &ids).await? {
            out.insert((ty.to_string(), w.live.id), w);
        }
    }
    Ok(out)
}

/// Each member with its item (as stored now) and standing.
async fn standings(a: &Admin, id: i64) -> anyhow::Result<Vec<(Member, Option<Working>, Standing)>> {
    let ms = members(db(a), id).await?;
    let review: Vec<(String, i64)> = sql::IN_REVIEW.bind(id).fetch_all(db(a)).await?;
    let mut items = workings(a.store(), &ms).await?;
    let mut out = Vec::with_capacity(ms.len());
    for m in ms {
        let item = items.remove(&(m.item_type.clone(), m.item_id));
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
    checker: Option<&dyn Preview>,
    id: i64,
    actor: &Actor,
    scheduled: bool,
) -> anyhow::Result<Published> {
    let states: Vec<String> = if scheduled {
        vec!["scheduled".into()]
    } else {
        vec!["draft".into(), "failed".into(), "scheduled".into()]
    };
    // Quality checks (spec v1.2) of every member's page on the release's
    // whole site, before anything is claimed: a block refuses it. Without
    // a renderer a due release is left for a server's worker.
    let Some(p) = checker else {
        if scheduled {
            return Ok(Published::NotDue);
        }
        return fail(
            store.db(),
            id,
            &states,
            actor,
            tr("admin-q-err-unavailable-text"),
        )
        .await;
    };
    let (key, drafts) = site_drafts(store, id).await?;
    // What the checks see: a member approved at another version while they
    // ran is not published unchecked.
    let seen: Vec<(String, i64, i32)> = drafts
        .iter()
        .map(|d| (d.content_type.clone(), d.id, d.version))
        .collect();
    let defs = crate::workflow::definitions(store.db()).await?;
    let checked = quality::check(p, store.registry(), &defs, Some(key), drafts, None).await?;
    if quality::blocks(&checked) {
        let list: String = quality::summary(&checked, true)
            .chars()
            .take(1800)
            .collect();
        let why = engine_core::i18n::t("admin-q-release-blocked", &[("list", Arg::Str(list))]);
        return fail(store.db(), id, &states, actor, why).await;
    }
    let warned: String = quality::summary(&checked, false)
        .chars()
        .take(1000)
        .collect();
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
            if !seen
                .iter()
                .any(|(t, i, v)| *t == m.item_type && *i == m.item_id && *v == m.draft_version)
            {
                return Err(engine_core::i18n::t(
                    "admin-rel-err-changed",
                    &[("item", Arg::Str(format!("{} #{}", m.item_type, m.item_id)))],
                ));
            }
            let saved = if m.staged {
                batch
                    .publish_staged(&m.item_type, m.item_id, m.draft_version, actor)
                    .await
            } else {
                batch
                    .update(
                        &m.item_type,
                        m.item_id,
                        m.draft_version,
                        &Changes::default().status(Status::Published),
                        actor,
                    )
                    .await
            };
            let done = saved.map_err(|e| match e {
                SaveError::Conflict { .. } => engine_core::i18n::t(
                    "admin-rel-err-changed",
                    &[("item", Arg::Str(format!("{} #{}", m.item_type, m.item_id)))],
                ),
                e => format!("{} #{}: {e}", m.item_type, m.item_id),
            })?;
            sql::PUBLISHED_VERSION
                .bind(m.id)
                .bind(done.version)
                .execute(batch.tx().map_err(|e| e.to_string())?)
                .await
                .map_err(|e| e.to_string())?;
        }
        let tx = batch.tx().map_err(|e| e.to_string())?;
        sql::CLOSE
            .bind(id)
            .execute(&mut *tx)
            .await
            .map_err(|e| e.to_string())?;
        holds::clear_source(tx, &holds::release(id))
            .await
            .map_err(|e| e.to_string())?;
        audit(
            tx,
            id,
            LAction::Publish,
            actor,
            if warned.is_empty() {
                format!("release published: {} item(s)", ms.len())
            } else {
                format!(
                    "release published: {} item(s); quality warnings: {warned}",
                    ms.len()
                )
            },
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
pub async fn publish_due(
    store: &Store,
    auth: Option<&engine_auth::Auth>,
    checker: Option<&dyn Preview>,
) -> anyhow::Result<usize> {
    let now = engine_db::Timestamp::now();
    let due: Vec<(i64, engine_db::Timestamp)> = sql::DUE.bind(now).fetch_all(store.db()).await?;
    let actor = Actor::job(DUE_KIND);
    let mut done = 0;
    for (id, at) in due {
        let late = now.unix() - at.unix();
        if checker.is_none() {
            eprintln!(
                "releases: release #{id} is due; left for a server's worker (quality checks render its pages)"
            );
        }
        match publish(store, checker, id, &actor, true).await? {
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
            // Held (marked failed, so not retried every minute): its
            // owners are told why.
            Published::Failed(why) => {
                if let Some(auth) = auth {
                    tell_owners(auth, store.registry(), id, &why).await;
                }
            }
        }
    }
    Ok(done)
}

/// The open release `item` is a member of, if any.
pub(crate) async fn open_release_of(
    db: &engine_db::Db,
    ty: &str,
    id: i64,
) -> anyhow::Result<Option<i64>> {
    Ok(sql::OPEN_RELEASE_OF
        .bind(ty)
        .bind(id)
        .fetch_optional::<(i64, String)>(db)
        .await?
        .map(|(r, _)| r))
}

/// Tell a held release's owners why it was not published
/// (`release_held`).
async fn tell_owners(auth: &engine_auth::Auth, reg: &engine_content::Registry, id: i64, why: &str) {
    let r = async {
        let owners: Vec<(i64,)> = sql::OWNERS.bind(id).fetch_all(auth.site()).await?;
        let name: Option<String> = sql::NAME.bind(id).scalar_opt(auth.site()).await?;
        let url = format!("{}/admin/releases/{id}/", auth.public_url());
        for (uid,) in owners {
            let Some(u) = auth.user(uid).await? else {
                continue;
            };
            // The reason names members, perhaps outside the owner's limits.
            let why = match reads_all(reg, &auth.access(&u).await?) {
                true => why.to_string(),
                false => tr("admin-rel-error-hidden"),
            };
            let msg = engine_auth::notify::Message {
                to: u.email.clone(),
                to_name: u.name.clone(),
                template: "release_held".into(),
                data: serde_json::json!({
                    "release_name": name.clone().unwrap_or_default(),
                    "reason": why, "release_url": url,
                }),
            };
            if let Err(e) = auth.notifier().send(msg).await {
                eprintln!("releases: notifying {}: {e:#}", u.email);
            }
        }
        anyhow::Ok(())
    }
    .await;
    if let Err(e) = r {
        eprintln!("releases: telling release #{id}'s owners it was held: {e:#}");
    }
}

/// The members' drafts as stored now, and the key naming that state of
/// the release and the site (the whole-site preview's, so a check and a
/// preview of the same state share one snapshot).
pub(crate) async fn site_drafts(store: &Store, id: i64) -> anyhow::Result<(String, Vec<Item>)> {
    let ms = members(store.db(), id).await?;
    let mut items = workings(store, &ms).await?;
    let drafts: Vec<Item> = ms
        .iter()
        .filter_map(|m| items.remove(&(m.item_type.clone(), m.item_id)))
        .map(|w| w.draft().clone())
        .collect();
    let stamp: i64 = sql::STAMP.q().scalar(store.db()).await?;
    Ok((site_key(id, stamp, &drafts), drafts))
}

fn site_key(id: i64, stamp: i64, drafts: &[Item]) -> String {
    let mut key = format!("{id}:{stamp}");
    for d in drafts {
        key.push_str(&format!(":{}/{}@{}", d.content_type, d.id, d.version));
    }
    key
}

/// What [`rollback`] did.
#[derive(Debug, PartialEq, Eq)]
pub enum RolledBack {
    /// Every member was brought back (how many items were written).
    Done(usize),
    /// The release is not published (never, or already rolled back or
    /// unpublished): nothing was done.
    NotPublished,
    /// These members were edited (or deleted) since the release published
    /// them; nothing was done. Rolling back with `confirmed` takes them
    /// back too (their later versions stay in their history).
    Edited(Vec<(String, i64)>),
    /// Failed: nothing was rolled back (the reason).
    Failed(String),
}

/// Roll published release `id` back in one transaction: each member gets
/// its previous live revision back, published (`live_version`); members
/// new in the release go back to draft. The members' changes reach the
/// publish leader together (one rebuild). Members edited since the
/// publish are refused unless `confirmed`. The release becomes
/// `rolled_back` (it cannot be published again; it can be copied).
pub async fn rollback(
    store: &Store,
    id: i64,
    actor: &Actor,
    confirmed: bool,
) -> anyhow::Result<RolledBack> {
    let mut batch = store.batch().await.map_err(|e| anyhow::anyhow!("{e}"))?;
    let claimed: Option<i64> = sql::ROLLBACK_CLAIM.bind(id).scalar_opt(batch.tx()?).await?;
    if claimed.is_none() {
        return Ok(RolledBack::NotPublished);
    }
    let result: Result<Result<usize, Vec<(String, i64)>>, String> = async {
        let ms: Vec<Member> = sql::MEMBERS
            .bind(id)
            .fetch_all(batch.tx().map_err(|e| e.to_string())?)
            .await
            .map_err(|e| e.to_string())?;
        // Every member's row, locked, before anything is written.
        let mut now = Vec::with_capacity(ms.len());
        let mut edited = Vec::new();
        for m in &ms {
            let item = if store.registry().get(&m.item_type).is_some() {
                batch
                    .get(&m.item_type, m.item_id)
                    .await
                    .map_err(|e| e.to_string())?
            } else {
                None
            };
            let published = m.published_version.unwrap_or(m.draft_version + 1);
            if item.as_ref().is_none_or(|i| i.version != published) {
                edited.push((m.item_type.clone(), m.item_id));
            }
            now.push(item);
        }
        if !edited.is_empty() && !confirmed {
            return Ok(Err(edited));
        }
        let mut n = 0;
        for (m, item) in ms.iter().zip(now) {
            // Deleted since: nothing to bring back.
            let Some(item) = item else { continue };
            let saved = match m.live_version {
                Some(v) => {
                    batch
                        .restore(
                            &m.item_type,
                            m.item_id,
                            v,
                            item.version,
                            Status::Published,
                            format!("release #{id} rolled back: version {v} live again"),
                            actor,
                        )
                        .await
                }
                None if item.status == Status::Draft => continue,
                None => {
                    batch
                        .update(
                            &m.item_type,
                            m.item_id,
                            item.version,
                            &Changes::default().status(Status::Draft),
                            actor,
                        )
                        .await
                }
            };
            saved.map_err(|e| format!("{} #{}: {e}", m.item_type, m.item_id))?;
            n += 1;
        }
        let note = if edited.is_empty() {
            format!("release rolled back: {n} item(s)")
        } else {
            format!(
                "release rolled back: {n} item(s), {} edited since publishing (confirmed)",
                edited.len()
            )
        };
        audit(
            batch.tx().map_err(|e| e.to_string())?,
            id,
            LAction::Update,
            actor,
            note,
        )
        .await;
        Ok(Ok(n))
    }
    .await;
    match result {
        Ok(Ok(n)) => match batch.commit().await {
            Ok(()) => Ok(RolledBack::Done(n)),
            Err(e) => Ok(RolledBack::Failed(e.to_string())),
        },
        Ok(Err(edited)) => Ok(RolledBack::Edited(edited)),
        Err(why) => {
            eprintln!("releases: release #{id} not rolled back: {why}");
            Ok(RolledBack::Failed(why))
        }
    }
}

/// Take published release `id` down at its `unpublish_at` (the due job):
/// every member still published becomes a draft, in one transaction. The
/// release becomes `unpublished`. `Ok(None)` when it is not due (another
/// node did it, or the time was moved). A failure keeps everything
/// published and clears the time, with the reason.
pub async fn unpublish(store: &Store, id: i64, actor: &Actor) -> anyhow::Result<Option<usize>> {
    let mut batch = store.batch().await.map_err(|e| anyhow::anyhow!("{e}"))?;
    let claimed: Option<i64> = sql::UNPUBLISH_CLAIM
        .bind(id)
        .scalar_opt(batch.tx()?)
        .await?;
    if claimed.is_none() {
        return Ok(None);
    }
    let result: Result<usize, String> = async {
        let ms: Vec<Member> = sql::MEMBERS
            .bind(id)
            .fetch_all(batch.tx().map_err(|e| e.to_string())?)
            .await
            .map_err(|e| e.to_string())?;
        let mut n = 0;
        for m in &ms {
            if store.registry().get(&m.item_type).is_none() {
                continue;
            }
            let item = batch
                .get(&m.item_type, m.item_id)
                .await
                .map_err(|e| e.to_string())?;
            let Some(item) = item.filter(|i| i.status == Status::Published) else {
                continue;
            };
            batch
                .update(
                    &m.item_type,
                    m.item_id,
                    item.version,
                    &Changes::default().status(Status::Draft),
                    actor,
                )
                .await
                .map_err(|e| format!("{} #{}: {e}", m.item_type, m.item_id))?;
            n += 1;
        }
        audit(
            batch.tx().map_err(|e| e.to_string())?,
            id,
            LAction::Unpublish,
            actor,
            format!("release unpublished: {n} item(s)"),
        )
        .await;
        Ok(n)
    }
    .await;
    let why = match result {
        Ok(n) => match batch.commit().await {
            Ok(()) => return Ok(Some(n)),
            Err(e) => e.to_string(),
        },
        Err(why) => {
            drop(batch);
            why
        }
    };
    eprintln!("releases: release #{id} not unpublished: {why}");
    sql::UNPUBLISH_FAIL
        .bind(id)
        .bind(why.as_str())
        .execute(store.db())
        .await?;
    audit_alone(
        store.db(),
        id,
        LAction::Update,
        actor,
        format!("release unpublish failed: {why}"),
    )
    .await;
    Ok(None)
}

/// Make one item a draft at its scheduled `unpublish_at` (the due job).
/// The schedule's row is claimed in the same transaction, so once across
/// nodes. `true` when it was published and now is not.
async fn unpublish_item(store: &Store, ty: &str, id: i64, actor: &Actor) -> anyhow::Result<bool> {
    let mut batch = store.batch().await.map_err(|e| anyhow::anyhow!("{e}"))?;
    let claimed: Option<engine_db::Timestamp> = sql::ITEM_UNPUBLISH_CLAIM
        .bind(ty)
        .bind(id)
        .scalar_opt(batch.tx()?)
        .await?;
    if claimed.is_none() {
        return Ok(false);
    }
    let item = if store.registry().get(ty).is_some() {
        batch
            .get(ty, id)
            .await
            .map_err(|e| anyhow::anyhow!("{e}"))?
    } else {
        None
    };
    let mut done = false;
    if let Some(item) = item.filter(|i| i.status == Status::Published) {
        if let Err(e) = batch
            .update(
                ty,
                id,
                item.version,
                &Changes::default().status(Status::Draft),
                actor,
            )
            .await
        {
            // The schedule is dropped all the same, so it is not retried
            // every minute; the log says why.
            eprintln!("releases: {ty} #{id} not unpublished at its time: {e}");
            drop(batch);
            sql::ITEM_UNPUBLISH_CLEAR
                .bind(ty)
                .bind(id)
                .execute(store.db())
                .await?;
            return Ok(false);
        }
        done = true;
    }
    batch.commit().await.map_err(|e| anyhow::anyhow!("{e}"))?;
    Ok(done)
}

/// The due job ([`DUE_KIND`], every minute, once across nodes): publish
/// scheduled releases whose time has come, then unpublish the releases
/// and items whose `unpublish_at` has come.
pub async fn run_due(
    store: &Store,
    auth: Option<&engine_auth::Auth>,
    checker: Option<&dyn Preview>,
) -> anyhow::Result<()> {
    publish_due(store, auth, checker).await?;
    let actor = Actor::job(DUE_KIND);
    let due: Vec<(i64,)> = sql::UNPUBLISH_DUE.q().fetch_all(store.db()).await?;
    for (id,) in due {
        if let Some(n) = unpublish(store, id, &actor).await? {
            eprintln!("releases: release #{id} unpublished: {n} item(s)");
        }
    }
    let items: Vec<(String, i64)> = sql::ITEM_UNPUBLISH_DUE.q().fetch_all(store.db()).await?;
    for (ty, id) in items {
        if unpublish_item(store, &ty, id, &actor).await? {
            eprintln!("releases: {ty} #{id} unpublished at its time");
        }
    }
    Ok(())
}

fn state_label(state: &str) -> String {
    tr(&format!("admin-rel-state-{state}"))
}

/// `reads`: whether the account may read why it failed, which names members
/// (their titles, what the checks found).
fn card(r: &Rel, people: &engine_auth::People, reads: bool) -> Value {
    context! {
        id => r.id, name => r.name, state => r.state, state_label => state_label(&r.state),
        publish_at => r.publish_at.as_ref().map(|t| t.iso()),
        created_at => r.created_at.iso(), by => people.name(r.created_by), members => r.members,
        error => match reads || r.last_error.is_empty() {
            true => r.last_error.clone(),
            false => tr("admin-rel-error-hidden"),
        },
        unpublish_at => r.unpublish_at.as_ref().map(|t| t.iso()),
        embargo_until => r.embargo_until.as_ref().map(|t| t.iso()),
        ended_at => r.ended_at.as_ref().map(|t| t.iso()),
        copied_from => r.copied_from,
    }
}

/// Whether the account sees every item a release may hold, without looking
/// at the members.
fn reads_all(reg: &engine_content::Registry, acc: &Access) -> bool {
    acc.is_admin() || reg.types().all(|t| acc.can_all(&t.name, Action::View))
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
    let people = match a
        .auth()
        .people(rows.iter().filter_map(|r| r.created_by).collect())
        .await
    {
        Ok(p) => p,
        Err(e) => return a.error(&s, e),
    };
    let reads = reads_all(a.store().registry(), &s.access);
    let releases: Vec<Value> = rows.iter().map(|r| card(r, &people, reads)).collect();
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
    let rights = match member_rights(&a, &s, rows.iter().map(|(m, ..)| m).collect()).await {
        Ok(r) => r,
        Err(e) => return a.error(&s, e),
    };
    let sees_all = rows
        .iter()
        .all(|(m, ..)| sees_member(&s, &rights, &m.item_type, m.item_id));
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
                (Some(t), Some(w)) if sees_member(&s, &rights, &m.item_type, m.item_id) => {
                    crate::content::title_of(t, w.draft())
                }
                _ => format!("{} #{}", m.item_type, m.item_id),
            };
            context! {
                id => m.id, ty => m.item_type, item_id => m.item_id, title,
                type_label => t.map(|t| t.label.clone()).unwrap_or_else(|| m.item_type.clone()),
                draft_version => m.draft_version,
                draft_shown => engine_content::store::shown_version(m.draft_version), live_version => m.live_version,
                staged => m.staged,
                standing => st.key(), standing_label => tr(&format!("admin-rel-standing-{}", st.key())),
                can_change => open && rights.can(&m.item_type, m.item_id, Action::Edit),
            }
        })
        .collect();
    let types: Vec<Value> = reg
        .types()
        .filter(|t| s.access.role_can(&t.name, Action::Edit))
        .map(|t| context! { name => t.name, label => t.label })
        .collect();
    let query: Vec<(&str, &str)> = uri
        .query()
        .unwrap_or_default()
        .split('&')
        .filter_map(|p| p.split_once('='))
        .collect();
    // The quality checks on the release's whole site, on request (a link,
    // and after a failed publish): every member's page is rendered.
    let quality = match (query.iter().any(|(k, _)| *k == "checks"), a.preview()) {
        (true, Some(p)) => {
            let r = async {
                let (key, drafts) = site_drafts(a.store(), id).await?;
                let defs = crate::workflow::definitions(db(&a)).await?;
                quality::check(&**p, reg, &defs, Some(key), drafts, None).await
            }
            .await;
            match r {
                Ok(mut list) => {
                    list.retain(|c| sees_member(&s, &rights, &c.item_type, c.item_id));
                    Some(quality::panel(&list))
                }
                Err(e) => return a.error(&s, e),
            }
        }
        _ => None,
    };
    let notice = query.iter().find(|(k, _)| *k == "notice").map(|(_, n)| *n);
    let people = match a.auth().people(r.created_by.into_iter().collect()).await {
        Ok(p) => p,
        Err(e) => return a.error(&s, e),
    };
    let rel = card(&r, &people, sees_all);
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
            can_rollback => s.access.is_admin() && r.state == "published",
            can_copy => builds(&a, &s) && matches!(r.state.as_str(), "rolled_back" | "unpublished"),
            can_unpublish_at => s.access.is_admin() && (open || r.state == "scheduled" || r.state == "published"),
            can_embargo => s.access.is_admin() && (open || r.state == "scheduled"),
            notice => notice.map(|n| tr(&format!("admin-rel-notice-{n}"))),
            quality,
            checks_url => format!("/admin/releases/{id}/?checks=1#q-title"),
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
            let rights = match member_rights(&a, &s, vec![m]).await {
                Ok(r) => r,
                Err(e) => return a.error(&s, e),
            };
            if !rights.can(&m.item_type, m.item_id, Action::Edit) {
                return a.forbidden(&s, &tr("admin-rel-forbidden-build"));
            }
            match sql::REMOVE.bind(mid).bind(id).execute(db(&a)).await {
                Ok(1) => {
                    let lifted: anyhow::Result<()> = async {
                        let mut tx = db(&a).begin().await?;
                        holds::set(&mut tx, &m.item_type, m.item_id, &holds::release(id), None)
                            .await?;
                        tx.commit().await?;
                        Ok(())
                    }
                    .await;
                    match lifted {
                        Ok(()) => see_other(&format!("{here}?notice=removed")),
                        Err(e) => a.error(&s, e),
                    }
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
        "delete" => {
            if !(s.access.is_admin() || (builds(&a, &s) && r.members == 0)) {
                return a.forbidden(&s, &tr("admin-rel-forbidden-build"));
            }
            let deleted: anyhow::Result<u64> = async {
                let mut tx = db(&a).begin().await?;
                let n = sql::DELETE.bind(id).execute(&mut tx).await?;
                holds::clear_source(&mut tx, &holds::release(id)).await?;
                tx.commit().await?;
                Ok(n)
            }
            .await;
            match deleted {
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
            let embargoed: bool = match sql::EMBARGOED.bind(id).scalar(db(&a)).await {
                Ok(v) => v,
                Err(e) => return a.error(&s, e),
            };
            if action == "publish" && embargoed {
                return say(
                    &a,
                    &s,
                    StatusCode::CONFLICT,
                    "admin-rel-embargoed",
                    "admin-rel-embargoed-text",
                );
            }
            if action == "publish" {
                let checker = a.preview().map(|p| &**p);
                return match publish(a.store(), checker, id, &actor, false).await {
                    Ok(Published::Done(_)) => see_other(&format!("{here}?notice=published")),
                    Ok(Published::NotDue) => say(
                        &a,
                        &s,
                        StatusCode::CONFLICT,
                        "admin-rel-not-open",
                        "admin-rel-not-open-text",
                    ),
                    Ok(Published::Failed(_)) => {
                        see_other(&format!("{here}?notice=failed&checks=1#q-title"))
                    }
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
            if r.embargo_until
                .as_ref()
                .is_some_and(|e| when.unix() < e.unix())
            {
                return say(
                    &a,
                    &s,
                    StatusCode::CONFLICT,
                    "admin-rel-embargoed",
                    "admin-rel-before-embargo-text",
                );
            }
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
        "rollback" => {
            if !s.access.is_admin() {
                return a.forbidden(&s, &tr("admin-rel-forbidden-publish"));
            }
            if let Some(resp) = a.publish_recheck(&s, &here).await {
                return resp;
            }
            let actor = Admin::actor(&s, &headers);
            let confirmed = form.get("confirm") == Some("yes");
            match rollback(a.store(), id, &actor, confirmed).await {
                Ok(RolledBack::Done(_)) => see_other(&format!("{here}?notice=rolled-back")),
                Ok(RolledBack::NotPublished) => say(
                    &a,
                    &s,
                    StatusCode::CONFLICT,
                    "admin-rel-not-published",
                    "admin-rel-not-published-text",
                ),
                Ok(RolledBack::Edited(list)) => confirm_rollback(&a, &s, &r, list).await,
                Ok(RolledBack::Failed(why)) => a.message(
                    &s,
                    StatusCode::CONFLICT,
                    &tr("admin-rel-rollback-failed"),
                    &why,
                ),
                Err(e) => a.error(&s, e),
            }
        }
        "copy" => {
            if !builds(&a, &s) {
                return a.forbidden(&s, &tr("admin-rel-forbidden-build"));
            }
            if !matches!(r.state.as_str(), "rolled_back" | "unpublished") {
                return say(
                    &a,
                    &s,
                    StatusCode::CONFLICT,
                    "admin-rel-not-ended",
                    "admin-rel-not-ended-text",
                );
            }
            copy(&a, &s, &headers, &r).await
        }
        "embargo" | "unpublish_at" => {
            if !s.access.is_admin() {
                return a.forbidden(&s, &tr("admin-rel-forbidden-publish"));
            }
            if let Some(resp) = a.publish_recheck(&s, &here).await {
                return resp;
            }
            let when = match form_time(&a, &s, form.get(action.as_str())).await {
                Ok(w) => w,
                Err(resp) => return *resp,
            };
            let actor = Admin::actor(&s, &headers);
            let done = if action == "embargo" {
                set_embargo(&a, id, when).await
            } else {
                sql::SET_UNPUBLISH
                    .bind(id)
                    .bind(when)
                    .execute(db(&a))
                    .await
                    .map_err(anyhow::Error::from)
            };
            match done {
                Ok(1) => {
                    let what = if action == "embargo" {
                        "embargo"
                    } else {
                        "unpublish time"
                    };
                    let note = match &when {
                        Some(t) => format!("release {what} set to {}", t.iso()),
                        None => format!("release {what} lifted"),
                    };
                    audit_alone(db(&a), id, LAction::Update, &actor, note).await;
                    let n = if action == "embargo" {
                        "embargo"
                    } else {
                        "unpublish-at"
                    };
                    see_other(&format!("{here}?notice={n}"))
                }
                Ok(_) => say(
                    &a,
                    &s,
                    StatusCode::CONFLICT,
                    "admin-rel-time-conflict",
                    "admin-rel-time-conflict-text",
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

/// Make `w`'s current draft a member of open release `rel` (or take it
/// again), held by the release's embargo if it has one. It is cleared now
/// when no workflow covers it and `acc` (the rights on it) may publish it; else its review's
/// last approval clears it. `None` when the release is not open.
async fn place(
    tx: &mut engine_db::Tx,
    s: &Session,
    acc: &Access,
    rel: i64,
    t: &engine_content::types::TypeDef,
    defs: &[crate::workflow::Def],
    w: &Working,
) -> Result<Option<i64>, sqlx::Error> {
    let item = w.draft();
    let covered = crate::workflow::definition_for(defs, t, item).is_some();
    let approved = (!covered && acc.can(&t.name, Action::Publish)).then_some(item.version);
    let live = live_version(&mut *tx, w).await?;
    let added = sql::ADD
        .bind(rel)
        .bind(t.name.as_str())
        .bind(item.id)
        .bind(item.version)
        .bind(live)
        .bind(approved)
        .bind(s.user.id)
        .bind(w.is_staged())
        .scalar_opt::<i64>(&mut *tx)
        .await?;
    if added.is_some() {
        sql::HOLD_MEMBER
            .bind(rel)
            .bind(t.name.as_str())
            .bind(item.id)
            .bind(holds::release(rel))
            .execute(&mut *tx)
            .await?;
    }
    Ok(added)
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
    if !s.access.can_some(&ty, Action::Edit) {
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
    let w = match a.store().working(&ty, &Key::parse(key)).await {
        Ok(Some(w)) => w,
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
    let item = w.draft();
    let rights = match crate::contrib::rights_on(a, &s.access, &ty, &[item.id]).await {
        Ok(r) => r,
        Err(e) => return a.error(s, e),
    };
    // An item the account may not see is as one that does not exist.
    if !rights.can(item.id, Action::View) {
        return say(
            a,
            s,
            StatusCode::NOT_FOUND,
            "admin-rel-item-unknown",
            "admin-rel-item-unknown-text",
        );
    }
    let acc = rights.on(item.id);
    if !acc.can(&ty, Action::Edit) {
        return a.forbidden(s, &tr("admin-rel-forbidden-build"));
    }
    match a.store().archived(&ty, &[item.id]).await {
        Ok(m) if m.is_empty() => {}
        Ok(_) => {
            return say(
                a,
                s,
                StatusCode::CONFLICT,
                "admin-archive-is-title",
                "admin-archive-is-help",
            );
        }
        Err(e) => return a.error(s, e),
    }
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
    let defs = match crate::workflow::definitions(db(a)).await {
        Ok(d) => d,
        Err(e) => return a.error(s, e),
    };
    let r2 = async {
        let mut tx = db(a).begin().await?;
        let added = place(&mut tx, s, &acc, r.id, &t, &defs, &w).await?;
        tx.commit().await?;
        Ok(added)
    }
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

/// A form's UTC time (`datetime-local`); empty is `None` (lift it).
async fn form_time(
    a: &Admin,
    s: &Session,
    v: Option<&str>,
) -> Result<Option<engine_db::Timestamp>, Box<Response>> {
    let v = v.map(str::trim).unwrap_or_default();
    if v.is_empty() {
        return Ok(None);
    }
    let bad = || {
        Box::new(say(
            a,
            s,
            StatusCode::BAD_REQUEST,
            "admin-rel-time-bad",
            "admin-rel-time-bad-text",
        ))
    };
    if !datetime_ok(v) {
        return Err(bad());
    }
    match sql::PARSE_TIME.bind(v).scalar(db(a)).await {
        Ok(t) => Ok(Some(t)),
        Err(_) => Err(bad()),
    }
}

/// Set (or lift) release `id`'s embargo and hold its members until then,
/// in one transaction. `Ok(0)` when it cannot be set (published, or
/// scheduled before that time).
async fn set_embargo(
    a: &Admin,
    id: i64,
    when: Option<engine_db::Timestamp>,
) -> anyhow::Result<u64> {
    let mut tx = db(a).begin().await?;
    let n = sql::SET_EMBARGO
        .bind(id)
        .bind(when)
        .execute(&mut tx)
        .await?;
    if n == 1 {
        let source = holds::release(id);
        holds::clear_source(&mut tx, &source).await?;
        if let Some(when) = when {
            sql::HOLD_MEMBERS
                .bind(id)
                .bind(source.as_str())
                .bind(when)
                .execute(&mut tx)
                .await?;
        }
    }
    tx.commit().await?;
    Ok(n)
}

/// The page that lists the members edited since the release published
/// them, to confirm rolling them back too.
async fn confirm_rollback(a: &Admin, s: &Session, r: &Rel, list: Vec<(String, i64)>) -> Response {
    let reg = a.store().registry();
    let mut items = Vec::with_capacity(list.len());
    for (ty, item_id) in list {
        let t = reg.get(&ty);
        let item = match t {
            Some(_) => a
                .store()
                .get(&ty, &Key::Id(item_id), None)
                .await
                .ok()
                .flatten(),
            None => None,
        };
        let title = match (t, &item) {
            (Some(t), Some(i)) => crate::content::title_of(t, i),
            _ => format!("{ty} #{item_id}"),
        };
        items.push(context! {
            ty, item_id, title, gone => item.is_none(),
            version => item.as_ref().map(|i| i.version),
        });
    }
    let people = match a.auth().people(r.created_by.into_iter().collect()).await {
        Ok(p) => p,
        Err(e) => return a.error(s, e),
    };
    let title = tr("admin-rel-rollback-confirm");
    a.page(
        StatusCode::CONFLICT,
        "admin/release_rollback.html",
        a.base(s, &title),
        context! { release => card(r, &people, true), items },
    )
}

/// Copy an ended (rolled-back or unpublished) release into a new draft
/// release: the same items, each at its current draft, cleared as adding
/// it would clear it. A page the rolled-back release had replaced is live
/// again with no draft beside it: what the release published there is
/// staged over it once more (a newer staged draft is used instead). Other
/// items published meanwhile are left out.
async fn copy(a: &Admin, s: &Session, headers: &HeaderMap, r: &Rel) -> Response {
    let ms = match members(db(a), r.id).await {
        Ok(m) => m,
        Err(e) => return a.error(s, e),
    };
    let defs = match crate::workflow::definitions(db(a)).await {
        Ok(d) => d,
        Err(e) => return a.error(s, e),
    };
    let name = engine_core::i18n::t("admin-rel-copy-name", &[("name", Arg::Str(r.name.clone()))]);
    let actor = Admin::actor(s, headers);
    let grants = match member_rights(a, s, ms.iter().collect()).await {
        Ok(r) => r,
        Err(e) => return a.error(s, e),
    };
    // `None`: refused, nothing was copied.
    let result: anyhow::Result<Option<i64>> = async {
        let mut batch = a.store().batch().await?;
        let new: i64 = sql::COPY
            .bind(name.as_str())
            .bind(s.user.id)
            .bind(r.id)
            .scalar(batch.tx()?)
            .await?;
        for m in &ms {
            let Some(t) = a.store().registry().get(&m.item_type) else {
                continue;
            };
            if !grants.can(&m.item_type, m.item_id, Action::Edit) {
                continue;
            }
            let mut w = match batch.working(&m.item_type, m.item_id).await {
                Ok(w) => w,
                Err(SaveError::NotFound { .. }) => continue,
                Err(e) => return Err(e.into()),
            };
            let mark = engine_content::sql::ARCHIVED
                .bind(m.item_type.as_str())
                .bind(vec![m.item_id]);
            let mark: Option<(i64, engine_db::Timestamp, Option<String>)> =
                mark.fetch_optional(batch.tx()?).await?;
            if mark.is_some() {
                continue;
            }
            if w.draft().status == Status::Published {
                let (Some(v), Some(_), "rolled_back") =
                    (m.published_version, m.live_version, r.state.as_str())
                else {
                    continue;
                };
                let base = w.live.version;
                let staged = batch
                    .stage_revision(&m.item_type, m.item_id, v, base, &actor)
                    .await?;
                w.staged = Some(staged);
                // What the release published may be outside a role's
                // limits, though the item as it is now is not.
                if let Some(scope) = s.access.limit(&t.name)
                    && !covers_working(scope, t, &w)
                {
                    return Ok(None);
                }
            }
            let acc = grants.on(&m.item_type, m.item_id);
            place(batch.tx()?, s, &acc, new, t, &defs, &w).await?;
        }
        batch.commit().await?;
        Ok(Some(new))
    }
    .await;
    match result {
        Ok(Some(new)) => see_other(&format!("/admin/releases/{new}/?notice=copied")),
        Ok(None) => a.forbidden(s, &tr("admin-rel-forbidden-build")),
        Err(e) => match e.downcast_ref::<sqlx::Error>() {
            Some(sqlx::Error::Database(d)) if d.code().as_deref() == Some("23505") => say(
                a,
                s,
                StatusCode::CONFLICT,
                "admin-rel-item-elsewhere",
                "admin-rel-item-elsewhere-text",
            ),
            _ => a.error(s, e),
        },
    }
}

/// `GET /admin/schedule/<type>/<id>/`: an item's embargo and scheduled
/// unpublish (who may publish its type).
pub(crate) async fn item_schedule(
    State(a): State<Admin>,
    headers: HeaderMap,
    uri: Uri,
    Path((ty, id)): Path<(String, i64)>,
) -> Response {
    let s = match a.require(&headers, &uri).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    let Some(t) = a.store().registry().get(&ty).cloned() else {
        return a.not_found(&s);
    };
    let s = match crate::content::narrowed_pub(&a, s, &t, id).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    if !s.access.can(&ty, Action::Publish) {
        return a.forbidden(&s, &tr("admin-sched-forbidden"));
    }
    let item = match a.store().working(&ty, &Key::Id(id)).await {
        Ok(Some(w)) => w.draft().clone(),
        Ok(None) => return a.not_found(&s),
        Err(e) => return a.error(&s, e),
    };
    let embargo = match holds::of(db(&a), &ty, id, holds::ITEM).await {
        Ok(v) => v,
        Err(e) => return a.error(&s, e),
    };
    let unpublish: Option<engine_db::Timestamp> = match sql::ITEM_UNPUBLISH_OF
        .bind(ty.as_str())
        .bind(id)
        .scalar_opt(db(&a))
        .await
    {
        Ok(v) => v,
        Err(e) => return a.error(&s, e),
    };
    let title = crate::content::title_of(&t, &item);
    a.page(
        StatusCode::OK,
        "admin/item_schedule.html",
        a.base(&s, &tr("admin-sched")),
        context! {
            ty, id, title, published => item.status == Status::Published,
            embargo_until => embargo.as_ref().map(|t| t.iso()),
            unpublish_at => unpublish.as_ref().map(|t| t.iso()),
            notice => uri.query().and_then(|q| q.strip_prefix("notice=")).map(|n| tr(&format!("admin-sched-notice-{n}"))),
        },
    )
}

/// `POST /admin/schedule/<type>/<id>/`: set or lift the item's embargo and
/// its unpublish time (after the publish re-check, D020; audited).
pub(crate) async fn item_schedule_set(
    State(a): State<Admin>,
    headers: HeaderMap,
    uri: Uri,
    Path((ty, id)): Path<(String, i64)>,
    Form(form): Form<FormData>,
) -> Response {
    let s = match a.require_post(&headers, &uri, &form).await {
        Ok(v) => v,
        Err(r) => return *r,
    };
    let here = format!("/admin/schedule/{ty}/{id}/");
    let Some(t) = a.store().registry().get(&ty) else {
        return a.not_found(&s);
    };
    let s = match crate::content::narrowed_pub(&a, s, t, id).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    if !s.access.can(&ty, Action::Publish) {
        return a.forbidden(&s, &tr("admin-sched-forbidden"));
    }
    if let Some(resp) = a.publish_recheck(&s, &here).await {
        return resp;
    }
    let item = match a.store().working(&ty, &Key::Id(id)).await {
        Ok(Some(w)) => w.draft().clone(),
        Ok(None) => return a.not_found(&s),
        Err(e) => return a.error(&s, e),
    };
    let embargo = match form_time(&a, &s, form.get("embargo_until")).await {
        Ok(w) => w,
        Err(resp) => return *resp,
    };
    let unpublish = match form_time(&a, &s, form.get("unpublish_at")).await {
        Ok(w) => w,
        Err(resp) => return *resp,
    };
    if embargo.is_some() && item.status == Status::Published {
        return say(
            &a,
            &s,
            StatusCode::CONFLICT,
            "admin-sched-live",
            "admin-sched-live-text",
        );
    }
    if let (Some(e), Some(u)) = (&embargo, &unpublish)
        && u.unix() <= e.unix()
    {
        return say(
            &a,
            &s,
            StatusCode::BAD_REQUEST,
            "admin-rel-time-conflict",
            "admin-rel-time-conflict-text",
        );
    }
    let actor = Admin::actor(&s, &headers);
    let result: anyhow::Result<()> = async {
        let mut tx = db(&a).begin().await?;
        holds::set(&mut tx, &ty, id, holds::ITEM, embargo).await?;
        match unpublish {
            Some(u) => {
                sql::ITEM_UNPUBLISH_SET
                    .bind(ty.as_str())
                    .bind(id)
                    .bind(u)
                    .bind(s.user.id)
                    .execute(&mut tx)
                    .await?
            }
            None => {
                sql::ITEM_UNPUBLISH_CLEAR
                    .bind(ty.as_str())
                    .bind(id)
                    .execute(&mut tx)
                    .await?
            }
        };
        let note = format!(
            "embargo {}; unpublish {}",
            embargo.as_ref().map_or("none".into(), |t| t.iso()),
            unpublish.as_ref().map_or("none".into(), |t| t.iso()),
        );
        let ev = Event {
            id: engine_content::lifecycle::random_hex(8),
            source: "schedule",
            object_type: ty.clone(),
            object_id: id.to_string(),
            action: LAction::Update,
            actor: actor.clone(),
            before: None,
            after: None,
            note: Some(note),
            locale: None,
            group: None,
            sensitive: Vec::new(),
        };
        engine_content::lifecycle::audit::write(&mut tx, &ev).await?;
        tx.commit().await?;
        Ok(())
    }
    .await;
    match result {
        Ok(()) => see_other(&format!("{here}?notice=saved")),
        Err(e) => a.error(&s, e),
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
    // Every page may show any member (a list, a menu), so all or nothing.
    let rights = match member_rights(&a, &s, rows.iter().map(|(m, ..)| m).collect()).await {
        Ok(r) => r,
        Err(e) => return a.error(&s, e),
    };
    let sees = |m: &Member| sees_member(&s, &rights, &m.item_type, m.item_id);
    if rows.iter().any(|(m, ..)| !sees(m)) {
        return a.forbidden(&s, &tr("admin-rel-forbidden"));
    }
    // The drafts as stored now; a member published or deleted meanwhile
    // shows as it is.
    let drafts: Vec<Item> = rows
        .iter()
        .filter(|(_, _, st)| *st != Standing::Gone)
        .filter_map(|(_, w, _)| w.as_ref().map(|w| w.draft().clone()))
        .collect();
    let stamp: i64 = match sql::STAMP.q().scalar(db(&a)).await {
        Ok(v) => v,
        Err(e) => return a.error(&s, e),
    };
    let key = site_key(id, stamp, &drafts);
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

/// Text for HTML put together by hand (the preview banners).
pub(crate) fn html_escape(s: &str) -> String {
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
