//! The `workflow` feature: draft → review → published, preview, comments
//! and notifications, with configurable multi-step approvals (spec v1.2).
//!
//! * An editor who may edit but not publish a type submits a draft for
//!   review (with a note).
//! * With no definition for the item (`/admin/workflows/`), it is the one
//!   step of v0.3: everyone who may publish the type is notified (by email
//!   with the `mail` feature, else in the server log), and one of them
//!   approves it (it is published, version-checked like any save) or sends
//!   it back with a note.
//! * With a definition (per content type, optionally per section: a term
//!   or a path prefix), the item goes through its ordered steps. Each step
//!   names a role that does content work (editor or a role made in the
//!   admin; privileged roles hold no content rights, D039) or one user, a
//!   quorum (how many different people must approve) and how long it may
//!   take. The people of the step are
//!   notified when it starts; anyone of them, or an admin, can reassign it
//!   to one person. The last step's approval publishes through the normal
//!   versioned save and keeps the publish re-check (D020). Sending back
//!   ends the review at any step.
//! * Due-soon and overdue notices come from the `engine.workflow.due` job
//!   ([`due_notices`]), which runs once across nodes.
//! * Threaded comments on the item (length-checked, in the history and the
//!   audit log).
//! * `/admin/review/` lists what is assigned to the signed-in user, to
//!   their team (a role they hold) and what is overdue, as cards.
//!
//! An item under review is still a draft: in its content table, or staged
//! over its live version (D053), which keeps serving. The
//! `engine_workflow` row marks it, and `engine_workflow_log` keeps the
//! history. All of it is cell-local state, not federated site data (D040).

use crate::Refusal;
use std::collections::HashMap;

use axum::Form;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use engine_auth::notify::Message;
use engine_auth::web::{FormData, see_other};
use engine_auth::{Access, Action, Auth, People, Session};
use engine_content::scope::{covers_working, in_section};
use engine_content::store::{Changes, Item, Key, SaveError, Status, Store, Working};
use engine_content::types::TypeDef;
use minijinja::{Value, context};

use crate::Admin;

pub use crate::preview::{BoxFuture, Preview};

fn db(a: &Admin) -> &engine_db::Db {
    a.store().db()
}

/// The job kind of the due-soon and overdue notices.
pub const DUE_KIND: &str = "engine.workflow.due";
/// How long before a step is due its people get the due-soon notice.
pub const DUE_SOON_SECONDS: i64 = 24 * 3600;
/// The longest comment, in characters.
pub const MAX_COMMENT: usize = 4000;
/// Comments shown per item (the oldest first).
const MAX_COMMENTS: i64 = 500;
/// The `workflow` feature's statements (see `engine_db::sql`).
pub mod sql {
    engine_db::statements! {
        WAITING = "SELECT w.submitted_by, w.submitted_at, w.note, w.def_id, w.step, w.assignee,
                w.due_at, w.staged, w.version
            FROM engine_workflow w
            WHERE w.item_type = $1 AND w.item_id = $2";
        LOG = "INSERT INTO engine_workflow_log (item_type, item_id, action, user_id, note, at)
            VALUES ($1, $2, $3, $4, $5, $6)";
        CLEAR = "DELETE FROM engine_workflow WHERE item_type = $1 AND item_id = $2";
        CLEAR_APPROVALS = "DELETE FROM engine_workflow_approval WHERE item_type = $1 AND item_id = $2";
        HISTORY = "SELECT l.action, l.user_id, l.note, l.at
            FROM engine_workflow_log l
            WHERE l.item_type = $1 AND l.item_id = $2 ORDER BY l.id DESC LIMIT 20";
        SUBMIT = "INSERT INTO engine_workflow (item_type, item_id, submitted_by, note, submitted_at,
                def_id, step, assignee, due_at, title, due_soon_sent, overdue_sent,
                staged, version)
            VALUES ($1, $2, $3, $4, $5::timestamptz, $6, $7, $8,
                $5::timestamptz + make_interval(hours => $9::int), $10, false, false, $11, $12)
            ON CONFLICT (item_type, item_id) DO UPDATE
            SET submitted_by = excluded.submitted_by, note = excluded.note,
                submitted_at = excluded.submitted_at, def_id = excluded.def_id,
                step = excluded.step, assignee = excluded.assignee, due_at = excluded.due_at,
                title = excluded.title, due_soon_sent = false, overdue_sent = false,
                staged = excluded.staged, version = excluded.version";
        // The draft was edited since the review's approvals were given.
        RESTART = "UPDATE engine_workflow SET step = 1, version = $3, assignee = $4,
                due_at = $5::timestamptz + make_interval(hours => $6::int), title = $7,
                due_soon_sent = false, overdue_sent = false
            WHERE item_type = $1 AND item_id = $2 AND def_id IS NOT NULL
                AND version IS DISTINCT FROM $3";
        ADVANCE = "UPDATE engine_workflow SET step = $4, assignee = $5,
                due_at = $6::timestamptz + make_interval(hours => $7::int), title = $8,
                due_soon_sent = false, overdue_sent = false
            WHERE item_type = $1 AND item_id = $2 AND step = $3 AND version = $9";
        REASSIGN = "UPDATE engine_workflow SET assignee = $4
            WHERE item_type = $1 AND item_id = $2 AND step = $3";
        // Of the version the approver saw: none is recorded once the
        // review stands on another (the row is locked against RESTART).
        APPROVE = "INSERT INTO engine_workflow_approval (item_type, item_id, step, user_id, at)
            SELECT $1, $2, $3, $4, $5
            WHERE EXISTS (SELECT 1 FROM engine_workflow
                WHERE item_type = $1 AND item_id = $2 AND version = $6 FOR SHARE)
            ON CONFLICT DO NOTHING";
        APPROVALS = "SELECT count(*) FROM engine_workflow_approval
            WHERE item_type = $1 AND item_id = $2 AND step = $3";
        APPROVED_BY = "SELECT user_id FROM engine_workflow_approval
            WHERE item_type = $1 AND item_id = $2 AND step = $3";
        QUEUE = "SELECT w.item_type, w.item_id, w.submitted_by, w.submitted_at, w.note,
                w.def_id, w.step, w.assignee, w.due_at, w.staged, w.version
            FROM engine_workflow w
            ORDER BY w.due_at NULLS LAST, w.submitted_at";
        DEFS = "SELECT id, item_type, section, name, quality FROM engine_workflow_def
            ORDER BY item_type, section, id";
        STEPS = "SELECT def_id, position, name, role, user_id, quorum, due_hours
            FROM engine_workflow_step ORDER BY def_id, position";
        COMMENTS = "SELECT c.id, c.parent_id, c.user_id, c.body, c.at
            FROM engine_workflow_comment c
            WHERE c.item_type = $1 AND c.item_id = $2 ORDER BY c.id LIMIT $3";
        COMMENT_PARENT = "SELECT 1 FROM engine_workflow_comment
            WHERE id = $1 AND item_type = $2 AND item_id = $3";
        COMMENT = "INSERT INTO engine_workflow_comment (item_type, item_id, parent_id, user_id, body, at)
            VALUES ($1, $2, $3, $4, $5, $6) RETURNING id";
        DUE_SOON = "UPDATE engine_workflow SET due_soon_sent = true
            WHERE due_at IS NOT NULL AND due_at > $1 AND due_at <= $2
                AND NOT due_soon_sent AND NOT overdue_sent
            RETURNING item_type, item_id, def_id, step, assignee, submitted_by, title, due_at";
        OVERDUE = "UPDATE engine_workflow SET overdue_sent = true, due_soon_sent = true
            WHERE due_at IS NOT NULL AND due_at <= $1 AND NOT overdue_sent
            RETURNING item_type, item_id, def_id, step, assignee, submitted_by, title, due_at";
    }
}

/// One step of a definition.
#[derive(Clone, Debug, sqlx::FromRow)]
pub struct Step {
    pub def_id: i64,
    pub position: i32,
    pub name: String,
    pub role: Option<String>,
    pub user_id: Option<i64>,
    pub quorum: i32,
    pub due_hours: i32,
    /// The named user holds no content role (an admin, super-admin or
    /// developer account, D052): the step has no people of its own and
    /// waits for a new user, like one whose user was deleted. Set by
    /// [`fit_definitions`] only.
    #[sqlx(skip)]
    pub unfit: bool,
}

/// A workflow definition: a content type, an optional section and its
/// ordered steps.
#[derive(Clone, Debug)]
pub struct Def {
    pub id: i64,
    pub item_type: String,
    pub section: String,
    pub name: String,
    /// Each quality check's severity where not the default
    /// (`engine_content::quality::Rules`).
    pub quality: String,
    pub steps: Vec<Step>,
}

/// Every definition with its steps (a handful of rows), as stored: for the
/// quality rules. Who may act on a step needs [`fit_definitions`].
pub async fn definitions(db: &engine_db::Db) -> anyhow::Result<Vec<Def>> {
    let defs: Vec<(i64, String, String, String, String)> = sql::DEFS.q().fetch_all(db).await?;
    let steps: Vec<Step> = sql::STEPS.q().fetch_all(db).await?;
    Ok(defs
        .into_iter()
        .map(|(id, item_type, section, name, quality)| Def {
            id,
            item_type,
            section,
            name,
            quality,
            steps: steps.iter().filter(|s| s.def_id == id).cloned().collect(),
        })
        .collect())
}

/// [`definitions`], with each step whose user holds no content role marked
/// [`Step::unfit`] (D052). Accounts are looked up in one query.
pub async fn fit_definitions(auth: &Auth) -> anyhow::Result<Vec<Def>> {
    #[allow(unused_mut)]
    let mut defs = definitions(auth.site()).await?;
    #[cfg(feature = "roles")]
    {
        let named: Vec<i64> = named_users(&defs).collect();
        let fit = auth.content_users(&named).await?;
        for st in defs.iter_mut().flat_map(|d| &mut d.steps) {
            st.unfit = st.user_id.is_some_and(|u| !fit.contains_key(&u));
        }
    }
    Ok(defs)
}

/// The accounts steps name.
pub(crate) fn named_users(defs: &[Def]) -> impl Iterator<Item = i64> + '_ {
    defs.iter()
        .flat_map(|d| d.steps.iter().filter_map(|st| st.user_id))
}

impl Step {
    /// Whether `user` (with `acc`) is one of the step's people: the named
    /// user, or a holder of the role (by name). A step whose named user was
    /// deleted, or holds no content role, has no people of its own (see
    /// [`may_act`]).
    pub fn admits(&self, user: i64, acc: &Access) -> bool {
        match (&self.role, self.user_id) {
            (_, Some(u)) => !self.unfit && u == user,
            (Some(r), None) => acc.roles.iter().any(|x| x == r),
            (None, None) => false,
        }
    }
}

/// The definition for `item`: one for its section over one for the whole
/// type. `None`: the one-step workflow.
pub fn definition_for<'d>(defs: &'d [Def], t: &TypeDef, item: &Item) -> Option<&'d Def> {
    defs.iter()
        .filter(|d| d.item_type == t.name && !d.steps.is_empty())
        .filter(|d| d.section.is_empty() || in_section(&d.section, t, item))
        .max_by_key(|d| !d.section.is_empty())
}

#[derive(sqlx::FromRow)]
struct Row {
    submitted_by: Option<i64>,
    submitted_at: engine_db::Timestamp,
    note: String,
    def_id: Option<i64>,
    step: Option<i32>,
    assignee: Option<i64>,
    due_at: Option<engine_db::Timestamp>,
    /// The review is about a draft staged over the live version (D053),
    /// not about the item's own row.
    staged: bool,
    /// The draft's version the review (and every approval in it) is about.
    version: Option<i32>,
}

#[derive(sqlx::FromRow)]
struct QueueRow {
    item_type: String,
    item_id: i64,
    #[sqlx(flatten)]
    w: Row,
}

/// Where a stepped review stands: its definition, the current step (1-based,
/// clamped to the steps there are now) and whether it is the last.
struct At<'d> {
    def: &'d Def,
    step: &'d Step,
    n: i32,
    last: bool,
}

fn at<'d>(defs: &'d [Def], w: &Row) -> Option<At<'d>> {
    let def = defs.iter().find(|d| Some(d.id) == w.def_id)?;
    let len = i32::try_from(def.steps.len()).ok().filter(|l| *l > 0)?;
    let n = w.step.unwrap_or(1).clamp(1, len);
    Some(At {
        def,
        step: &def.steps[(n - 1) as usize],
        n,
        last: n == len,
    })
}

/// The review `item`'s draft is in, if any. One of a draft it no longer
/// has (published or discarded by other means) is over.
async fn waiting(a: &Admin, ty: &str, item: &Working) -> anyhow::Result<Option<Row>> {
    let row: Option<Row> = sql::WAITING
        .bind(ty)
        .bind(item.live.id)
        .fetch_optional(db(a))
        .await?;
    Ok(row.filter(|r| under_review(r, item)))
}

fn under_review(r: &Row, item: &Working) -> bool {
    item.draft().status == Status::Draft && r.staged == item.is_staged()
}

/// `w` as it stands for `item`'s draft: a review with steps whose draft was
/// edited since starts at its first step again, without the approvals the
/// earlier version was given, and that step's people are told.
async fn settled(
    a: &Admin,
    defs: &[Def],
    ty: &str,
    item: &Working,
    w: Row,
) -> anyhow::Result<Option<Row>> {
    let draft = item.draft();
    let Some(def) = at(defs, &w).map(|at| at.def) else {
        return Ok(Some(w));
    };
    if w.version == Some(draft.version) {
        return Ok(Some(w));
    }
    let Some(t) = a.store().registry().get(ty) else {
        return Ok(Some(w));
    };
    let title = crate::content::title_of(t, draft);
    let first = &def.steps[0];
    let now = engine_db::Timestamp::now();
    let mut tx = db(a).begin().await?;
    let n = sql::RESTART
        .bind(ty)
        .bind(item.live.id)
        .bind(draft.version)
        .bind(first.user_id)
        .bind(now)
        .bind(first.due_hours)
        .bind(title.as_str())
        .execute(&mut tx)
        .await?;
    if n == 1 {
        sql::CLEAR_APPROVALS
            .bind(ty)
            .bind(item.live.id)
            .execute(&mut tx)
            .await?;
    }
    tx.commit().await?;
    // Once, by whoever noticed first; not when it is at the first step
    // still, whose people have it already.
    if n == 1 && w.step.unwrap_or(1) > 1 {
        let at = At {
            def,
            step: first,
            n: 1,
            last: def.steps.len() == 1,
        };
        let due = now.plus_seconds(i64::from(first.due_hours) * 3600);
        let (to, by) = (first.user_id, w.submitted_by);
        announce(a.auth(), t, item, &title, &at, to, by, &due).await;
    }
    waiting(a, ty, item).await
}

/// An item's draft was saved: its review, if it is in one, starts again
/// ([`settled`]). A save by another way (API, command line, an import) is
/// noticed when the review is next opened, listed or decided.
pub(crate) async fn edited(a: &Admin, ty: &str, id: i64) -> anyhow::Result<()> {
    let Some(item) = a.store().working(ty, &Key::Id(id)).await? else {
        return Ok(());
    };
    if let Some(w) = waiting(a, ty, &item).await? {
        settled(a, &fit_definitions(a.auth()).await?, ty, &item, w).await?;
    }
    Ok(())
}

/// End an item's review without a decision (its draft was published or
/// discarded by other means).
pub(crate) async fn end_review(a: &Admin, ty: &str, id: i64) -> anyhow::Result<()> {
    sql::CLEAR.bind(ty).bind(id).execute(db(a)).await?;
    sql::CLEAR_APPROVALS
        .bind(ty)
        .bind(id)
        .execute(db(a))
        .await?;
    Ok(())
}

async fn log(
    a: &Admin,
    ty: &str,
    id: i64,
    action: &str,
    user: i64,
    note: &str,
) -> anyhow::Result<()> {
    sql::LOG
        .bind(ty)
        .bind(id)
        .bind(action)
        .bind(user)
        .bind(note)
        .bind(engine_db::Timestamp::now())
        .execute(db(a))
        .await?;
    Ok(())
}

fn tr(id: &str) -> String {
    engine_core::i18n::t(id, &[])
}

/// A message page whose title and text are catalogue keys.
fn say(a: &Admin, s: &Session, status: StatusCode, title: &str, message: &str) -> Response {
    a.message(s, status, &tr(title), &tr(message))
}

/// A UTC time for notices: `2026-12-19 14:00 UTC`.
fn when(ts: &engine_db::Timestamp) -> String {
    ts.0.format("%Y-%m-%d %H:%M UTC").to_string()
}

/// `acc`'s rights on the item `w` of type `t`: its role's, if the role's
/// limits cover the item (as it is live and as its draft would make it), and
/// its object grants on it.
async fn on_item(auth: &Auth, acc: Access, t: &TypeDef, w: &Working) -> anyhow::Result<Access> {
    #[cfg(feature = "roles")]
    let g = engine_auth::objects::actions_on_one(auth.site(), &acc, &t.name, w.live.id).await?;
    #[cfg(not(feature = "roles"))]
    let g = {
        let _ = auth;
        engine_auth::access::ObjectActions::default()
    };
    Ok(acc.for_item(&t.name, g, |scope| covers_working(scope, t, w)))
}

/// Whether `acc`, the rights on one item ([`on_item`]), may act on step `st`
/// of that `ty` item: one of its people, with view rights, and publish
/// rights at the last step.
/// A step left with no people (its named user was deleted, or holds no
/// content role, D052) falls to those who may publish the type.
fn may_act(acc: &Access, user: i64, ty: &str, st: &Step, last: bool) -> bool {
    let orphan = (st.role.is_none() && st.user_id.is_none()) || st.unfit;
    (st.admits(user, acc) || (orphan && acc.can(ty, Action::Publish)))
        && acc.can(ty, Action::View)
        && (!last || acc.can(ty, Action::Publish))
}

/// The people to notify for a step of the item `w`: its assignee, if it has
/// one who may act on it, else everyone who may, except `except`.
async fn step_people(
    auth: &Auth,
    t: &TypeDef,
    w: &Working,
    st: &Step,
    last: bool,
    assignee: Option<i64>,
    except: Option<i64>,
) -> anyhow::Result<Vec<engine_auth::User>> {
    if let Some(id) = assignee
        && let Some(u) = auth.user(id).await?.filter(|u| u.active)
    {
        let acc = on_item(auth, auth.access(&u).await?, t, w).await?;
        if may_act(&acc, id, &t.name, st, last) {
            return Ok(vec![u]);
        }
    }
    people_who(auth, t, w, except, |acc, id| {
        may_act(acc, id, &t.name, st, last)
    })
    .await
}

/// The active accounts whose rights on the item `w` `fits`, except
/// `except`; read a page at a time, so a site's many members are never in
/// memory at once.
async fn people_who(
    auth: &Auth,
    t: &TypeDef,
    w: &Working,
    except: Option<i64>,
    fits: impl Fn(&engine_auth::Access, i64) -> bool,
) -> anyhow::Result<Vec<engine_auth::User>> {
    const PAGE: i64 = 200;
    let (mut out, mut after) = (Vec::new(), 0);
    loop {
        let page = auth.users_after(after, PAGE).await?;
        let Some(end) = page.last() else {
            return Ok(out);
        };
        after = end.id;
        for u in page {
            if !u.active || Some(u.id) == except {
                continue;
            }
            let acc = on_item(auth, auth.access(&u).await?, t, w).await?;
            if fits(&acc, u.id) {
                out.push(u);
            }
        }
    }
}

async fn notify(auth: &Auth, to: &engine_auth::User, template: &str, data: serde_json::Value) {
    let msg = Message {
        to: to.email.clone(),
        to_name: to.name.clone(),
        template: template.into(),
        data,
    };
    if let Err(e) = auth.notifier().send(msg).await {
        eprintln!("workflow: notifying {}: {e:#}", to.email);
    }
}

/// Tell a step's people it is theirs (`workflow_assigned`).
#[allow(clippy::too_many_arguments)]
async fn announce(
    auth: &Auth,
    t: &TypeDef,
    w: &Working,
    title: &str,
    at: &At<'_>,
    assignee: Option<i64>,
    except: Option<i64>,
    due: &engine_db::Timestamp,
) {
    match step_people(auth, t, w, at.step, at.last, assignee, except).await {
        Ok(list) => {
            let (ty, id) = (&t.name, w.live.id);
            let url = format!("{}/admin/content/{ty}/{id}/", auth.public_url());
            for u in list {
                notify(
                    auth,
                    &u,
                    "workflow_assigned",
                    serde_json::json!({
                        "item_title": title, "type_label": t.label,
                        "step_name": at.step.name, "workflow_name": at.def.name,
                        "due": when(due), "review_url": url,
                    }),
                )
                .await;
            }
        }
        Err(e) => eprintln!("workflow: finding a step's people: {e:#}"),
    }
}

/// Everyone (else) who may publish the item `w` (the one-step workflow).
async fn reviewers(
    auth: &Auth,
    t: &TypeDef,
    w: &Working,
    except: i64,
) -> anyhow::Result<Vec<engine_auth::User>> {
    people_who(auth, t, w, Some(except), |acc, _| {
        acc.can(&t.name, Action::Publish)
    })
    .await
}

/// The comments of an item as a tree (replies under what they answer).
async fn comments(a: &Admin, ty: &str, id: i64) -> anyhow::Result<Vec<Value>> {
    type C = (i64, Option<i64>, Option<i64>, String, engine_db::Timestamp);
    let rows: Vec<C> = sql::COMMENTS
        .bind(ty)
        .bind(id)
        .bind(MAX_COMMENTS)
        .fetch_all(db(a))
        .await?;
    let people = a
        .auth()
        .people(rows.iter().filter_map(|r| r.2).collect())
        .await?;
    fn tree(rows: &[C], people: &People, parent: Option<i64>, depth: u8) -> Vec<Value> {
        rows.iter()
            .filter(|r| r.1 == parent || (depth == 0 && r.1.is_some_and(|p| !rows.iter().any(|x| x.0 == p))))
            .map(|(cid, _, by, body, at)| {
                let by = people.name(*by);
                context! {
                    id => cid, by, body, at => at.iso(),
                    replies => if depth < 8 { tree(rows, people, Some(*cid), depth + 1) } else { Vec::new() },
                }
            })
            .collect()
    }
    Ok(tree(&rows, &people, None, 0))
}

/// The workflow box of the edit page.
pub(crate) async fn item_state(
    a: &Admin,
    s: &Session,
    ty: &str,
    working: &Working,
) -> anyhow::Result<Value> {
    let item = working.draft();
    let published = item.status == Status::Published;
    let w: Option<Row> = sql::WAITING
        .bind(ty)
        .bind(item.id)
        .fetch_optional(db(a))
        .await?;
    if w.as_ref().is_some_and(|w| !under_review(w, working)) {
        // Its draft was published or discarded by other means meanwhile:
        // the review is over.
        end_review(a, ty, item.id).await?;
    }
    let defs = fit_definitions(a.auth()).await?;
    let w = match w.filter(|w| under_review(w, working)) {
        Some(w) => settled(a, &defs, ty, working, w).await?,
        None => None,
    };
    let t = a.store().registry().get(ty).cloned();
    let can_publish = s.access.can(ty, Action::Publish);
    let can_edit = s.access.can(ty, Action::Edit);
    let me = s.user.id;
    let now = engine_db::Timestamp::now();
    let rows: Vec<(String, Option<i64>, String, engine_db::Timestamp)> =
        sql::HISTORY.bind(ty).bind(item.id).fetch_all(db(a)).await?;
    let shown = w.iter().flat_map(|w| [w.submitted_by, w.assignee]);
    let people = a
        .auth()
        .people(rows.iter().map(|r| r.1).chain(shown).flatten().collect())
        .await?;
    let history = rows
        .into_iter()
        .map(|(action, by, note, at)| context! { action, by => people.name(by), note, at => at.iso() })
        .collect::<Vec<_>>();
    let stepped = w.as_ref().and_then(|w| at(&defs, w));
    // The steps an item would go through, before it is sent.
    let planned = t
        .as_ref()
        .and_then(|t| definition_for(&defs, t, item))
        .filter(|_| w.is_none() && !published);
    let steps_of = |d: &Def, current: Option<i32>, approvals: i64| {
        d.steps
            .iter()
            .map(|st| {
                context! {
                    name => st.name, role => st.role, quorum => st.quorum,
                    named => st.user_id.is_some(),
                    current => current == Some(st.position),
                    done => current.is_some_and(|c| st.position < c),
                    approvals => if current == Some(st.position) { approvals } else { 0 },
                }
            })
            .collect::<Vec<_>>()
    };
    let (
        steps,
        workflow_name,
        can_review,
        last,
        quorum_left,
        mine_approved,
        can_reassign,
        candidates,
    ) = match &stepped {
        Some(at) => {
            let approved: Vec<(i64,)> = sql::APPROVED_BY
                .bind(ty)
                .bind(item.id)
                .bind(at.n)
                .fetch_all(db(a))
                .await?;
            let approved: Vec<i64> = approved.into_iter().map(|(u,)| u).collect();
            let n = approved.len() as i64;
            let mine = approved.contains(&me);
            let submitter = w.as_ref().and_then(|w| w.submitted_by) == Some(me);
            let acts = may_act(&s.access, me, ty, at.step, at.last) && !submitter;
            let can_reassign = acts || (s.access.is_admin() && s.access.can(ty, Action::View));
            let mut candidates = Vec::new();
            if let Some(t) = t.as_ref().filter(|_| can_reassign)
                && (at.step.user_id.is_none() || at.step.unfit)
            {
                for u in step_people(
                    a.auth(),
                    t,
                    working,
                    at.step,
                    at.last,
                    None,
                    w.as_ref().and_then(|w| w.submitted_by),
                )
                .await?
                {
                    let current = w.as_ref().and_then(|w| w.assignee) == Some(u.id);
                    candidates.push(context! { id => u.id, name => u.display_name(), current });
                }
            }
            (
                steps_of(at.def, Some(at.n), n),
                Some(at.def.name.clone()),
                acts && !mine,
                at.last,
                (i64::from(at.step.quorum) - n).max(0),
                mine,
                can_reassign && !candidates.is_empty(),
                candidates,
            )
        }
        None => (
            planned.map(|d| steps_of(d, None, 0)).unwrap_or_default(),
            planned.map(|d| d.name.clone()),
            w.is_some() && can_publish,
            true,
            0,
            false,
            false,
            Vec::new(),
        ),
    };
    // The quality checks' results for whoever makes the publishing
    // decision: the last step's reviewers (one render of the page).
    let quality = if can_review && last {
        crate::quality::for_item(a, &defs, item)
            .await?
            .map(|list| crate::quality::panel(&list))
    } else {
        None
    };
    Ok(context! {
        state => if published { "published" } else if w.is_some() { "review" } else { "draft" },
        by => w.as_ref().map(|w| people.name(w.submitted_by)),
        at => w.as_ref().map(|w| w.submitted_at.iso()),
        note => w.as_ref().map(|w| w.note.clone()),
        assignee => w.as_ref().and_then(|w| w.assignee).map(|u| people.name(Some(u))),
        due => w.as_ref().and_then(|w| w.due_at.as_ref()).filter(|_| stepped.is_some()).map(|d| d.iso()),
        overdue => w.as_ref().and_then(|w| w.due_at.as_ref()).filter(|_| stepped.is_some()).is_some_and(|d| d.unix() <= now.unix()),
        workflow_name, steps,
        step_name => stepped.as_ref().map(|at| at.step.name.clone()),
        last, quorum_left, mine_approved,
        can_submit => !published && w.is_none() && can_edit && (!can_publish || planned.is_some()),
        can_review,
        can_withdraw => w.as_ref().is_some_and(|w| w.submitted_by == Some(me)),
        can_reassign, candidates,
        can_comment => can_edit || can_publish,
        comments => comments(a, ty, item.id).await?,
        max_comment => MAX_COMMENT,
        version => item.version,
        staged => working.is_staged(),
        preview_url => format!("/admin/content/{ty}/{}/preview/", item.id),
        quality => quality,
        history => history,
    })
}

async fn load(a: &Admin, s: &Session, ty: &str, id: i64) -> Result<Working, Refusal> {
    if a.store().registry().get(ty).is_none() || !s.access.can(ty, Action::View) {
        return Err(Box::new(a.not_found(s)));
    }
    match a.store().working(ty, &Key::Id(id)).await {
        Ok(Some(w)) => Ok(w),
        Ok(None) => Err(Box::new(a.not_found(s))),
        Err(e) => Err(Box::new(a.error(s, e))),
    }
}

/// `GET /admin/content/<type>/<id>/preview/`: the item, draft or not, in
/// the site's own page template; its staged draft, if it has one.
pub(crate) async fn preview(
    State(a): State<Admin>,
    headers: HeaderMap,
    uri: Uri,
    Path((ty, id)): Path<(String, i64)>,
) -> Response {
    let s = match a.require(&headers, &uri).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    let Some(t) = a.store().registry().get(&ty) else {
        return a.not_found(&s);
    };
    let s = match crate::content::narrowed_pub(&a, s, t, id).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    let working = match load(&a, &s, &ty, id).await {
        Ok(w) => w,
        Err(r) => return *r,
    };
    let item = working.draft();
    let Some(p) = a.preview() else {
        return a.not_found(&s);
    };
    match p.render(item, &headers, false).await {
        Ok(Some(html)) => {
            let esc = crate::releases::html_escape;
            let version = engine_core::i18n::fluent::Arg::Num(f64::from(item.version));
            let text = if item.status == Status::Published {
                engine_core::i18n::t("admin-preview-published-text", &[("version", version)])
            } else if working.is_staged() {
                let live = engine_core::i18n::fluent::Arg::Num(f64::from(working.live.version));
                engine_core::i18n::t("admin-preview-staged-text", &[("live", live)])
            } else {
                engine_core::i18n::t(
                    "admin-preview-draft-text",
                    &[
                        ("version", version),
                        (
                            "status",
                            engine_core::i18n::fluent::Arg::Str(item.status.as_str().into()),
                        ),
                    ],
                )
            };
            let banner = format!(
                "<p role=\"status\"><strong>{}</strong> {} <a href=\"/admin/content/{ty}/{id}/\">{}</a></p>",
                esc(&tr("admin-preview-banner")),
                esc(&text),
                esc(&tr("admin-preview-back")),
            );
            let html = match html.find("<body") {
                Some(i) => match html[i..].find('>') {
                    Some(j) => format!("{}{banner}{}", &html[..i + j + 1], &html[i + j + 1..]),
                    None => html,
                },
                None => format!("{banner}{html}"),
            };
            let mut r = (StatusCode::OK, html).into_response();
            let h = r.headers_mut();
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
            r
        }
        Ok(None) => a.message(
            &s,
            StatusCode::NOT_FOUND,
            &tr("admin-preview-none"),
            &tr("admin-preview-none-text"),
        ),
        Err(e) => a.error(&s, e),
    }
}

/// Clean a note or comment: trimmed, no control characters but newlines.
fn clean(v: Option<&str>) -> String {
    v.unwrap_or("")
        .trim()
        .chars()
        .filter(|c| !c.is_control() || *c == '\n')
        .collect()
}

/// `POST /admin/content/<type>/<id>/review/` with `action` = `submit`,
/// `approve`, `reject`, `withdraw`, `reassign` or `comment`.
pub(crate) async fn review(
    State(a): State<Admin>,
    headers: HeaderMap,
    uri: Uri,
    Path((ty, id)): Path<(String, i64)>,
    Form(form): Form<FormData>,
) -> Response {
    let s = match a.require_post(&headers, &uri, &form).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    let Some(t) = a.store().registry().get(&ty).cloned() else {
        return a.not_found(&s);
    };
    // Every action below is on this one item, with the rights on it.
    let s = match crate::content::narrowed_pub(&a, s, &t, id).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    let working = match load(&a, &s, &ty, id).await {
        Ok(w) => w,
        Err(r) => return *r,
    };
    let item = working.draft();
    let title = crate::content::title_of(&t, item);
    let note: String = clean(form.get("note")).chars().take(2000).collect();
    let base = a.auth().public_url().to_string();
    let edit_url = format!("{base}/admin/content/{ty}/{id}/");
    let here = format!("/admin/content/{ty}/{id}/");
    let (w, defs) = match tokio::try_join!(waiting(&a, &ty, &working), fit_definitions(a.auth())) {
        Ok(v) => v,
        Err(e) => return a.error(&s, e),
    };
    let w = match w {
        Some(w) => match settled(&a, &defs, &ty, &working, w).await {
            Ok(w) => w,
            Err(e) => return a.error(&s, e),
        },
        None => None,
    };
    let me = s.user.display_name().to_string();
    let now = engine_db::Timestamp::now();
    let auth = a.auth();
    match form.get("action") {
        Some("submit") => {
            if !s.access.can(&ty, Action::Edit) {
                return a.forbidden(&s, &format!("edit {} items", ty));
            }
            if item.status == Status::Published {
                return say(
                    &a,
                    &s,
                    StatusCode::CONFLICT,
                    "admin-wf-already-published",
                    "admin-wf-already-published-text",
                );
            }
            match a.store().archived(&ty, &[id]).await {
                Ok(m) if m.is_empty() => {}
                Ok(_) => {
                    return say(
                        &a,
                        &s,
                        StatusCode::CONFLICT,
                        "admin-archive-is-title",
                        "admin-archive-is-help",
                    );
                }
                Err(e) => return a.error(&s, e),
            }
            let def = definition_for(&defs, &t, item);
            let first = def.map(|d| &d.steps[0]);
            let r = sql::SUBMIT
                .bind(ty.as_str())
                .bind(id)
                .bind(s.user.id)
                .bind(note.as_str())
                .bind(now)
                .bind(def.map(|d| d.id))
                .bind(first.map(|_| 1i32))
                .bind(first.and_then(|st| st.user_id))
                .bind(first.map(|st| st.due_hours))
                .bind(title.as_str())
                .bind(working.is_staged())
                .bind(item.version)
                .execute(db(&a))
                .await;
            if let Err(e) = r {
                return a.error(&s, e);
            }
            let _ = sql::CLEAR_APPROVALS
                .bind(ty.as_str())
                .bind(id)
                .execute(db(&a))
                .await;
            let _ = log(&a, &ty, id, "submit", s.user.id, &note).await;
            match def {
                Some(d) => {
                    let at = At {
                        def: d,
                        step: &d.steps[0],
                        n: 1,
                        last: d.steps.len() == 1,
                    };
                    let due = now.plus_seconds(i64::from(at.step.due_hours) * 3600);
                    announce(
                        auth,
                        &t,
                        &working,
                        &title,
                        &at,
                        at.step.user_id,
                        Some(s.user.id),
                        &due,
                    )
                    .await;
                }
                None => match reviewers(auth, &t, &working, s.user.id).await {
                    Ok(list) => {
                        for u in list {
                            notify(
                                auth,
                                &u,
                                "workflow_review",
                                serde_json::json!({
                                    "item_title": title, "type_label": t.label, "submitted_by": me,
                                    "note": note, "review_url": edit_url,
                                    "preview_url": format!("{edit_url}preview/"),
                                }),
                            )
                            .await;
                        }
                    }
                    Err(e) => eprintln!("workflow: finding reviewers: {e:#}"),
                },
            }
            see_other(&format!("{here}?notice=submitted"))
        }
        Some(action @ ("approve" | "reject")) => {
            let mut released = false;
            let Some(w) = w else {
                return say(
                    &a,
                    &s,
                    StatusCode::CONFLICT,
                    "admin-wf-not-in-review",
                    "admin-wf-not-in-review-text",
                );
            };
            let stepped = at(&defs, &w);
            let last = stepped.as_ref().is_none_or(|at| at.last);
            // An approval is of the version its page showed.
            if action == "approve" && stepped.is_some() {
                let seen = form.get("_version").and_then(|v| v.parse::<i32>().ok());
                if seen.is_some_and(|v| v != item.version) {
                    return say(
                        &a,
                        &s,
                        StatusCode::CONFLICT,
                        "admin-wf-changed-meanwhile",
                        "admin-wf-changed-meanwhile-text",
                    );
                }
                if seen.is_none() {
                    return say(
                        &a,
                        &s,
                        StatusCode::BAD_REQUEST,
                        "admin-wf-form-incomplete",
                        "admin-wf-reload-and-retry",
                    );
                }
            }
            match &stepped {
                Some(at) => {
                    if !may_act(&s.access, s.user.id, &ty, at.step, at.last) {
                        return a.forbidden(&s, &tr("admin-wf-forbidden-step"));
                    }
                    if w.submitted_by == Some(s.user.id) {
                        return a.forbidden(&s, &tr("admin-wf-forbidden-own"));
                    }
                }
                None => {
                    if !s.access.can(&ty, Action::Publish) {
                        return a.forbidden(&s, &format!("publish {} items", ty));
                    }
                }
            }
            if action == "approve"
                && last
                && let Some(r) = a.publish_recheck(&s, &here).await
            {
                return r;
            }
            // Quality checks before publish (spec v1.2): an approval at
            // the last step checks the page. A block refuses it and nobody
            // waives it; warnings need the approver's reason (the last step
            // requires the right to publish), kept in the audit log.
            let mut overridden: Option<(String, String)> = None;
            if action == "approve" && last {
                let list = match crate::quality::for_item(&a, &defs, item).await {
                    Ok(Some(l)) => l,
                    Ok(None) => {
                        return say(
                            &a,
                            &s,
                            StatusCode::SERVICE_UNAVAILABLE,
                            "admin-q-err-unavailable",
                            "admin-q-err-unavailable-text",
                        );
                    }
                    Err(e) => return a.error(&s, e),
                };
                if crate::quality::blocks(&list) {
                    return see_other(&format!("{here}?notice=quality-blocked#q-title"));
                }
                if crate::quality::warns(&list) {
                    let reason: String = clean(form.get("quality_reason"))
                        .chars()
                        .take(2000)
                        .collect();
                    if reason.is_empty() {
                        return see_other(&format!("{here}?notice=quality-reason#q-title"));
                    }
                    overridden = Some((reason, crate::quality::summary(&list, false)));
                }
            }
            if action == "approve"
                && let Some(at) = &stepped
            {
                let r = sql::APPROVE
                    .bind(ty.as_str())
                    .bind(id)
                    .bind(at.n)
                    .bind(s.user.id)
                    .bind(now)
                    .bind(item.version)
                    .execute(db(&a))
                    .await;
                let count: Result<(i64,), _> = match r {
                    Ok(_) => {
                        sql::APPROVALS
                            .bind(ty.as_str())
                            .bind(id)
                            .bind(at.n)
                            .fetch_one(db(&a))
                            .await
                    }
                    Err(e) => Err(e),
                };
                let count = match count {
                    Ok((c,)) => c,
                    Err(e) => return a.error(&s, e),
                };
                if count < i64::from(at.step.quorum) {
                    let _ = log(&a, &ty, id, "approve-step", s.user.id, &note).await;
                    return see_other(&format!("{here}?notice=step-approved"));
                }
                if !at.last {
                    let next = &at.def.steps[at.n as usize];
                    let moved = sql::ADVANCE
                        .bind(ty.as_str())
                        .bind(id)
                        .bind(at.n)
                        .bind(at.n + 1)
                        .bind(next.user_id)
                        .bind(now)
                        .bind(next.due_hours)
                        .bind(title.as_str())
                        .bind(item.version)
                        .execute(db(&a))
                        .await;
                    match moved {
                        Ok(1) => {
                            let _ = sql::CLEAR_APPROVALS
                                .bind(ty.as_str())
                                .bind(id)
                                .execute(db(&a))
                                .await;
                            let _ = log(&a, &ty, id, "approve-step", s.user.id, &note).await;
                            let nat = At {
                                def: at.def,
                                step: next,
                                n: at.n + 1,
                                last: at.n + 2 > at.def.steps.len() as i32,
                            };
                            let due = now.plus_seconds(i64::from(next.due_hours) * 3600);
                            announce(
                                auth,
                                &t,
                                &working,
                                &title,
                                &nat,
                                next.user_id,
                                w.submitted_by,
                                &due,
                            )
                            .await;
                        }
                        // Someone else's approval moved it on meanwhile.
                        Ok(_) => {}
                        Err(e) => return a.error(&s, e),
                    }
                    return see_other(&format!("{here}?notice=advanced"));
                }
            }
            if action == "approve" {
                let Some(version) = form.get("_version").and_then(|v| v.parse::<i32>().ok()) else {
                    return say(
                        &a,
                        &s,
                        StatusCode::BAD_REQUEST,
                        "admin-wf-form-incomplete",
                        "admin-wf-reload-and-retry",
                    );
                };
                // A member of an open release is cleared for it (its
                // draft at this version), not published: the release
                // publishes it with the others.
                let for_release = if item.version == version {
                    match crate::releases::approve_member(db(&a), &working).await {
                        Ok(r) => r.is_some(),
                        Err(e) => return a.error(&s, e),
                    }
                } else {
                    false
                };
                let published = if for_release {
                    Ok(item.clone())
                } else if working.is_staged() {
                    a.store()
                        .publish_staged(&ty, id, version, &Admin::actor(&s, &headers))
                        .await
                } else {
                    a.store()
                        .update(
                            &ty,
                            id,
                            version,
                            &Changes {
                                within: s.access.limit(&ty).cloned(),
                                ..Changes::default().status(Status::Published)
                            },
                            &Admin::actor(&s, &headers),
                        )
                        .await
                };
                if for_release {
                    released = true;
                }
                match published {
                    Ok(_) => {}
                    Err(SaveError::Conflict { .. }) => {
                        return say(
                            &a,
                            &s,
                            StatusCode::CONFLICT,
                            "admin-wf-changed-meanwhile",
                            "admin-wf-changed-meanwhile-text",
                        );
                    }
                    // Refused by the store (an embargo): the review stays
                    // open, to be approved again once it has ended.
                    Err(SaveError::Invalid(e)) => {
                        return a.message(
                            &s,
                            StatusCode::CONFLICT,
                            &engine_core::i18n::t("admin-rel-embargoed", &[]),
                            &e.to_string(),
                        );
                    }
                    Err(e) => return a.error(&s, e),
                }
                if let Some((reason, list)) = &overridden {
                    let mut after = serde_json::Map::new();
                    after.insert("quality_warnings".into(), list.clone().into());
                    after.insert("reason".into(), reason.clone().into());
                    audit_event(
                        &a,
                        &s,
                        &headers,
                        &ty,
                        id,
                        after,
                        "quality warnings overridden",
                    )
                    .await;
                }
            }
            if let Err(e) = sql::CLEAR.bind(ty.as_str()).bind(id).execute(db(&a)).await {
                return a.error(&s, e);
            }
            let _ = sql::CLEAR_APPROVALS
                .bind(ty.as_str())
                .bind(id)
                .execute(db(&a))
                .await;
            let _ = log(&a, &ty, id, action, s.user.id, &note).await;
            if let Some(uid) = w.submitted_by
                && uid != s.user.id
                && let Ok(Some(u)) = auth.user(uid).await
            {
                notify(
                    auth,
                    &u,
                    "workflow_decision",
                    serde_json::json!({
                        "item_title": title, "type_label": t.label, "decided_by": me,
                        "approved": action == "approve", "note": note, "edit_url": edit_url,
                        "step_name": stepped.as_ref().map(|at| at.step.name.clone()),
                    }),
                )
                .await;
            }
            let notice = if released {
                "approved-for-release"
            } else if action == "approve" {
                "approved"
            } else {
                "returned"
            };
            see_other(&format!("{here}?notice={notice}"))
        }
        Some("reassign") => {
            let Some(w) = w else {
                return say(
                    &a,
                    &s,
                    StatusCode::CONFLICT,
                    "admin-wf-not-in-review",
                    "admin-wf-not-in-review-text",
                );
            };
            let Some(at) = at(&defs, &w) else {
                return say(
                    &a,
                    &s,
                    StatusCode::CONFLICT,
                    "admin-wf-no-steps",
                    "admin-wf-no-steps-text",
                );
            };
            let allowed = (may_act(&s.access, s.user.id, &ty, at.step, at.last)
                && w.submitted_by != Some(s.user.id))
                || s.access.is_admin();
            if !allowed {
                return a.forbidden(&s, &tr("admin-wf-forbidden-step"));
            }
            let target = form.get("assignee").and_then(|v| v.parse::<i64>().ok());
            let user = match target {
                Some(uid) => auth.user(uid).await.ok().flatten().filter(|u| u.active),
                None => None,
            };
            let Some(user) = user else {
                return say(
                    &a,
                    &s,
                    StatusCode::BAD_REQUEST,
                    "admin-wf-form-incomplete",
                    "admin-wf-reload-and-retry",
                );
            };
            let acc = async { on_item(auth, auth.access(&user).await?, &t, &working).await };
            let ok = match acc.await {
                Ok(acc) => {
                    may_act(&acc, user.id, &ty, at.step, at.last) && w.submitted_by != Some(user.id)
                }
                Err(e) => return a.error(&s, e),
            };
            if !ok {
                return say(
                    &a,
                    &s,
                    StatusCode::BAD_REQUEST,
                    "admin-wf-not-eligible",
                    "admin-wf-not-eligible-text",
                );
            }
            if let Err(e) = sql::REASSIGN
                .bind(ty.as_str())
                .bind(id)
                .bind(at.n)
                .bind(user.id)
                .execute(db(&a))
                .await
            {
                return a.error(&s, e);
            }
            let _ = log(&a, &ty, id, "reassign", s.user.id, user.display_name()).await;
            let due = w.due_at.unwrap_or(now);
            announce(auth, &t, &working, &title, &at, Some(user.id), None, &due).await;
            see_other(&format!("{here}?notice=reassigned"))
        }
        Some("comment") => {
            if !(s.access.can(&ty, Action::Edit) || s.access.can(&ty, Action::Publish)) {
                return a.forbidden(&s, &format!("edit {} items", ty));
            }
            let body = clean(form.get("body"));
            if body.is_empty() || body.chars().count() > MAX_COMMENT {
                return say(
                    &a,
                    &s,
                    StatusCode::BAD_REQUEST,
                    "admin-wf-comment-length",
                    "admin-wf-comment-length-text",
                );
            }
            let parent = form
                .get("parent")
                .filter(|v| !v.is_empty())
                .map(|v| v.parse::<i64>());
            let parent = match parent {
                None => None,
                Some(Ok(p)) => match sql::COMMENT_PARENT
                    .bind(p)
                    .bind(ty.as_str())
                    .bind(id)
                    .fetch_optional::<(i32,)>(db(&a))
                    .await
                {
                    Ok(Some((_,))) => Some(p),
                    Ok(None) => return a.not_found(&s),
                    Err(e) => return a.error(&s, e),
                },
                Some(Err(_)) => return a.not_found(&s),
            };
            let (cid,): (i64,) = match sql::COMMENT
                .bind(ty.as_str())
                .bind(id)
                .bind(parent)
                .bind(s.user.id)
                .bind(body.as_str())
                .bind(now)
                .fetch_one(db(&a))
                .await
            {
                Ok(c) => c,
                Err(e) => return a.error(&s, e),
            };
            let short: String = body.chars().take(200).collect();
            let _ = log(&a, &ty, id, "comment", s.user.id, &short).await;
            audit_comment(&a, &s, &headers, &ty, id, cid, parent).await;
            see_other(&format!("{here}?notice=commented#c{cid}"))
        }
        Some("withdraw") => {
            if w.is_none_or(|w| w.submitted_by != Some(s.user.id)) {
                return a.forbidden(&s, "withdraw someone else's request");
            }
            let _ = sql::CLEAR.bind(ty.as_str()).bind(id).execute(db(&a)).await;
            let _ = sql::CLEAR_APPROVALS
                .bind(ty.as_str())
                .bind(id)
                .execute(db(&a))
                .await;
            let _ = log(&a, &ty, id, "withdraw", s.user.id, "").await;
            see_other(&format!("{here}?notice=withdrawn"))
        }
        _ => say(
            &a,
            &s,
            StatusCode::BAD_REQUEST,
            "admin-wf-unknown-action",
            "admin-wf-reload-and-retry",
        ),
    }
}

/// A comment in the audit log (who, on what; the text stays in the
/// workflow's own table).
async fn audit_comment(
    a: &Admin,
    s: &Session,
    headers: &HeaderMap,
    ty: &str,
    id: i64,
    comment: i64,
    parent: Option<i64>,
) {
    let mut after = serde_json::Map::new();
    after.insert("workflow_comment".into(), comment.into());
    if let Some(p) = parent {
        after.insert("in_reply_to".into(), p.into());
    }
    audit_event(a, s, headers, ty, id, after, "comment").await;
}

/// A workflow event on an item in the audit log (`source = workflow`).
async fn audit_event(
    a: &Admin,
    s: &Session,
    headers: &HeaderMap,
    ty: &str,
    id: i64,
    after: serde_json::Map<String, serde_json::Value>,
    note: &str,
) {
    use engine_content::lifecycle::{Action as LAction, Event};
    let ev = Event {
        id: engine_content::lifecycle::random_hex(8),
        source: "workflow",
        object_type: ty.to_string(),
        object_id: id.to_string(),
        action: LAction::Update,
        actor: Admin::actor(s, headers),
        before: None,
        after: Some(after),
        note: Some(note.into()),
        locale: None,
        group: None,
        sensitive: Vec::new(),
    };
    let r = async {
        let mut tx = db(a).begin().await?;
        engine_content::lifecycle::audit::write(&mut tx, &ev).await?;
        tx.commit().await?;
        anyhow::Ok(())
    }
    .await;
    if let Err(e) = r {
        eprintln!("workflow: recording a {note} in the audit log: {e:#}");
    }
}

/// `GET /admin/review/`: what is assigned to the signed-in user, to their
/// team, what is overdue, and their own requests, as cards.
pub(crate) async fn queue(State(a): State<Admin>, headers: HeaderMap, uri: Uri) -> Response {
    let s = match a.require(&headers, &uri).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    let (rows, defs) = match tokio::try_join!(
        async { Ok::<Vec<QueueRow>, anyhow::Error>(sql::QUEUE.q().fetch_all(db(&a)).await?) },
        fit_definitions(a.auth())
    ) {
        Ok(v) => v,
        Err(e) => return a.error(&s, e),
    };
    // A review that starts again below is its first step's user's.
    let shown = rows.iter().flat_map(|r| [r.w.submitted_by, r.w.assignee]);
    let people = match a
        .auth()
        .people(shown.flatten().chain(named_users(&defs)).collect())
        .await
    {
        Ok(p) => p,
        Err(e) => return a.error(&s, e),
    };
    // The items and the rights on them, read together: a fixed number of
    // queries per type.
    let mut by: HashMap<&str, Vec<i64>> = HashMap::new();
    for r in &rows {
        if a.store().registry().get(&r.item_type).is_some()
            && s.access.can_some(&r.item_type, Action::View)
        {
            by.entry(&r.item_type).or_default().push(r.item_id);
        }
    }
    let of = by
        .iter()
        .flat_map(|(ty, ids)| ids.iter().map(|id| (*ty, *id)))
        .collect();
    let rights = match crate::contrib::rights_by_type(&a, &s.access, of).await {
        Ok(r) => r,
        Err(e) => return a.error(&s, e),
    };
    let mut items: HashMap<(String, i64), Working> = HashMap::new();
    for (ty, mut ids) in by {
        ids.retain(|id| rights.can(ty, *id, Action::View));
        match a.store().workings(ty, &ids).await {
            Ok(ws) => items.extend(ws.into_iter().map(|w| ((ty.to_string(), w.live.id), w))),
            Err(e) => return a.error(&s, e),
        }
    }
    let me = s.user.id;
    let now = engine_db::Timestamp::now().unix();
    let (mut assigned, mut team, mut overdue, mut sent) =
        (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    for mut r in rows {
        let Some(t) = a.store().registry().get(&r.item_type).cloned() else {
            continue;
        };
        let mine = r.w.submitted_by == Some(me);
        // Not found: gone, or not the account's to see.
        let Some(working) = items.remove(&(t.name.clone(), r.item_id)) else {
            continue;
        };
        let acc = rights.on(&t.name, r.item_id);
        let whose = |w: &Row| match at(&defs, w) {
            Some(at) => {
                let acts = !mine && may_act(&acc, me, &t.name, at.step, at.last);
                let to_me = acts
                    && (w.assignee == Some(me)
                        || (w.assignee.is_none() && !at.step.unfit && at.step.user_id == Some(me)));
                (to_me, acts && !to_me)
            }
            None => (false, !mine && acc.can(&t.name, Action::Publish)),
        };
        let (to_me, of_team) = whose(&r.w);
        if !(to_me || of_team || mine) {
            continue;
        }
        if !under_review(&r.w, &working) {
            continue;
        }
        // Edited since: at its first step again, perhaps someone else's.
        r.w = match settled(&a, &defs, &t.name, &working, r.w).await {
            Ok(Some(w)) => w,
            Ok(None) => continue,
            Err(e) => return a.error(&s, e),
        };
        let (to_me, of_team) = whose(&r.w);
        if !(to_me || of_team || mine) {
            continue;
        }
        let stepped = at(&defs, &r.w);
        let item = working.draft();
        let late = stepped.is_some() && r.w.due_at.as_ref().is_some_and(|d| d.unix() <= now);
        let card = context! {
            ty => t.name, type_label => t.label, id => item.id,
            title => crate::content::title_of(&t, item),
            staged => working.is_staged(),
            by => people.name(r.w.submitted_by), at => r.w.submitted_at.iso(), note => r.w.note, mine,
            step => stepped.as_ref().map(|at| at.step.name.clone()),
            step_n => stepped.as_ref().map(|at| at.n),
            steps => stepped.as_ref().map(|at| at.def.steps.len()),
            assignee => r.w.assignee.map(|u| people.name(Some(u))),
            due => r.w.due_at.as_ref().filter(|_| stepped.is_some()).map(|d| d.iso()),
            overdue => late,
        };
        if late && (to_me || of_team) {
            overdue.push(card.clone());
        }
        if to_me {
            assigned.push(card);
        } else if of_team {
            team.push(card);
        } else {
            sent.push(card);
        }
    }
    a.page(
        StatusCode::OK,
        "admin/review.html",
        a.base(&s, &tr("admin-waiting-for-review")),
        context! { assigned, team, overdue, sent },
    )
}

/// The due-soon and overdue notices (job `engine.workflow.due`, every 15
/// minutes). Each notice goes out once per step: the flags are set by the
/// same statement that picks the rows, so two nodes running it at once
/// never both send one. Returns how many items were due soon and overdue.
/// An item that is gone, or that a person's role does not cover, brings them
/// no notice.
pub async fn due_notices(store: &Store, auth: &Auth) -> anyhow::Result<(usize, usize)> {
    type Due = (
        String,
        i64,
        Option<i64>,
        Option<i32>,
        Option<i64>,
        Option<i64>,
        String,
        engine_db::Timestamp,
    );
    let now = engine_db::Timestamp::now();
    let db = auth.site();
    let soon: Vec<Due> = sql::DUE_SOON
        .bind(now)
        .bind(now.plus_seconds(DUE_SOON_SECONDS))
        .fetch_all(db)
        .await?;
    let late: Vec<Due> = sql::OVERDUE.bind(now).fetch_all(db).await?;
    if soon.is_empty() && late.is_empty() {
        return Ok((0, 0));
    }
    let defs = fit_definitions(auth).await?;
    let mut by: HashMap<&str, Vec<i64>> = HashMap::new();
    for (ty, id, ..) in soon.iter().chain(&late) {
        if store.registry().get(ty).is_some() {
            by.entry(ty).or_default().push(*id);
        }
    }
    let mut items: HashMap<(&str, i64), Working> = HashMap::new();
    for (ty, ids) in by {
        let ws = store.workings(ty, &ids).await?;
        items.extend(ws.into_iter().map(|w| ((ty, w.live.id), w)));
    }
    for (overdue, list) in [(false, &soon), (true, &late)] {
        for (ty, id, def_id, step, assignee, submitter, title, due) in list {
            let w = Row {
                submitted_by: *submitter,
                submitted_at: now,
                note: String::new(),
                def_id: *def_id,
                step: *step,
                assignee: *assignee,
                due_at: Some(*due),
                staged: false,
                version: None,
            };
            let Some(at) = at(&defs, &w) else { continue };
            let (Some(t), Some(item)) = (store.registry().get(ty), items.get(&(ty.as_str(), *id)))
            else {
                continue;
            };
            let to = step_people(auth, t, item, at.step, at.last, *assignee, *submitter);
            let people = match to.await {
                Ok(p) => p,
                Err(e) => {
                    eprintln!("workflow: finding a step's people: {e:#}");
                    continue;
                }
            };
            let url = format!("{}/admin/content/{ty}/{id}/", auth.public_url());
            for u in people {
                notify(
                    auth,
                    &u,
                    "workflow_due",
                    serde_json::json!({
                        "item_title": if title.is_empty() { format!("{ty} {id}") } else { title.clone() },
                        "step_name": at.step.name, "workflow_name": at.def.name,
                        "due": when(due), "overdue": overdue, "review_url": url,
                    }),
                )
                .await;
            }
        }
    }
    Ok((soon.len(), late.len()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use engine_auth::{Grants, Privilege};

    fn step(user_id: i64, unfit: bool) -> Step {
        Step {
            def_id: 1,
            position: 1,
            name: "Sign-off".into(),
            role: None,
            user_id: Some(user_id),
            quorum: 1,
            due_hours: 24,
            unfit,
        }
    }

    /// D052: a step naming an account without a content role does not
    /// stall; it falls to those who may publish, never to the admin.
    #[test]
    fn a_step_naming_an_admin_falls_to_publishers() {
        let g: Grants = serde_json::from_str(
            r#"{"types": {"*": {"view": true, "edit": true, "publish": true}}}"#,
        )
        .unwrap();
        let none = Grants::default();
        let editor = Access::from_roles([("editor", Privilege::None, &g)]);
        let admin = Access::from_roles([("admin", Privilege::Admin, &none)]);
        let named = step(7, false);
        assert!(may_act(&editor, 7, "article", &named, true));
        assert!(!may_act(&editor, 8, "article", &named, true));
        let stuck = step(7, true);
        assert!(!stuck.admits(7, &admin));
        assert!(!may_act(&admin, 7, "article", &stuck, true));
        assert!(may_act(&editor, 8, "article", &stuck, true));
    }
}
