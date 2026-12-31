//! Retention of content (docs: "Retention and legal holds"): per type,
//! archive what nobody changed for a number of days and, if the rule says
//! so, delete it a number of days after it was archived. No rule, nothing
//! happens.
//!
//! [`Store::expire`] is the cleanup's part: each item is archived or
//! deleted by the same versioned save as by hand, in a transaction of its
//! own, so hooks, the audit log, redirects and the publish queue follow,
//! and an item somebody changes meanwhile is left alone.

use std::time::{Duration, Instant};

use anyhow::Result;
use engine_db::Timestamp;
use engine_lifecycle::{Action, Actor, Event};
use serde::Serialize;
use serde_json::{Map, Value as Json};

use crate::sql;
use crate::store::{SaveError, Store, archived_sql};
use crate::types::TypeDef;

/// Items read at a time.
pub const BATCH: i64 = 200;

/// Longest rule, in days.
pub const MAX_DAYS: i32 = 36_500;

/// The rule of a content type.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Rule {
    pub item_type: String,
    /// Archive an item this many days after its last change.
    pub archive_days: i32,
    /// Delete an archived item this many days after it was archived;
    /// `None`: never.
    pub delete_days: Option<i32>,
    pub set_by: Option<String>,
    pub set_at: String,
}

#[derive(sqlx::FromRow)]
struct RuleRow {
    item_type: String,
    archive_days: i32,
    delete_days: Option<i32>,
    set_by: Option<String>,
    set_at: Timestamp,
}

impl From<RuleRow> for Rule {
    fn from(r: RuleRow) -> Rule {
        Rule {
            item_type: r.item_type,
            archive_days: r.archive_days,
            delete_days: r.delete_days,
            set_by: r.set_by,
            set_at: r.set_at.iso(),
        }
    }
}

/// What a rule finds now.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct Due {
    pub archive: i64,
    pub delete: i64,
    /// Old enough to be deleted, but kept by a legal hold.
    pub held: i64,
}

/// A type's rule and what it would do.
#[derive(Debug, Clone, Serialize)]
pub struct Status {
    pub item_type: String,
    /// Items in the archive.
    pub archived: i64,
    pub rule: Option<Rule>,
    pub now: Due,
}

/// What a run did to one type.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Ran {
    pub item_type: String,
    pub archived: i64,
    /// The numbers of the deleted items.
    pub deleted: Vec<i64>,
    /// Items that were due and refused the change (a hook or a check).
    pub refused: i64,
}

/// Setting a rule failed.
#[derive(Debug, thiserror::Error)]
pub enum RuleError {
    #[error("a rule is 1 to {MAX_DAYS} days")]
    Days,
    #[error("`{0}` has a single item, which cannot be archived")]
    Singleton(String),
    /// The next cleanup would do more than was accepted.
    #[error("the next cleanup would archive {} and delete {} item(s): confirm it", .0.archive, .0.delete)]
    Confirm(Due),
    #[error(transparent)]
    Other(#[from] anyhow::Error),
}

impl From<sqlx::Error> for RuleError {
    fn from(e: sqlx::Error) -> Self {
        RuleError::Other(e.into())
    }
}

/// The items of `t` that a rule of `$2` days archives: unchanged for that
/// long, as is the draft staged over them, and not in an open release or
/// in review (asked last, of the old ones only).
fn archive_due(t: &TypeDef) -> String {
    format!(
        "FROM {table} c LEFT JOIN engine_staged_drafts s ON s.item_type = $1 AND s.item_id = c.id \
         WHERE c.updated_at < now() - make_interval(days => $2::int) \
           AND (s.item_id IS NULL OR s.updated_at < now() - make_interval(days => $2::int)) \
           AND {live} AND engine_archive_blocked($1, c.id) IS NULL",
        table = t.table(),
        live = archived_sql(t, "c", false),
    )
}

impl Store {
    pub async fn retention_rules(&self) -> Result<Vec<Rule>> {
        let rows: Vec<RuleRow> = sql::RETENTION_RULES.q().fetch_all(self.db()).await?;
        Ok(rows.into_iter().map(Into::into).collect())
    }

    /// What a rule finds in type `t` now.
    pub async fn retention_due(
        &self,
        t: &TypeDef,
        archive_days: i32,
        delete_days: Option<i32>,
    ) -> Result<Due> {
        let archive = engine_db::query(format!("SELECT count(*) {}", archive_due(t)))
            .bind(t.name.as_str())
            .bind(archive_days)
            .scalar(self.db())
            .await?;
        let (delete, held) = match delete_days {
            Some(d) => {
                let q = sql::RETENTION_DELETE_DUE.bind(t.name.as_str()).bind(d);
                q.fetch_one(self.db()).await?
            }
            None => (0, 0),
        };
        Ok(Due {
            archive,
            delete,
            held,
        })
    }

    /// Every type with a rule or something in the archive, by name.
    pub async fn retention_all(&self) -> Result<Vec<Status>> {
        let mut rules = self.retention_rules().await?;
        let mut out = Vec::new();
        for t in self.registry().types() {
            let i = rules.iter().position(|r| r.item_type == t.name);
            let rule = i.map(|i| rules.swap_remove(i));
            let q = sql::RETENTION_ARCHIVED.bind(t.name.as_str());
            let archived: i64 = q.scalar(self.db()).await?;
            if rule.is_none() && archived == 0 {
                continue;
            }
            let now = match &rule {
                Some(r) => self.retention_due(t, r.archive_days, r.delete_days).await?,
                None => Due::default(),
            };
            out.push(Status {
                item_type: t.name.clone(),
                archived,
                rule,
                now,
            });
        }
        Ok(out)
    }

    /// Set a type's rule (days to archive, days from there to delete), or
    /// with `None` remove it. A rule that does more than the one before is
    /// refused with [`RuleError::Confirm`] unless `accepted` (items to
    /// archive, items to delete) covers what the next cleanup would do.
    pub async fn set_retention(
        &self,
        type_name: &str,
        days: Option<(i32, Option<i32>)>,
        accepted: (i64, i64),
        actor: &Actor,
    ) -> Result<(), RuleError> {
        let t = self.registry().require(type_name)?;
        if t.singleton && days.is_some() {
            return Err(RuleError::Singleton(t.name.clone()));
        }
        let ok = |d: i32| (1..=MAX_DAYS).contains(&d);
        if days.is_some_and(|(a, d)| !ok(a) || d.is_some_and(|d| !ok(d))) {
            return Err(RuleError::Days);
        }
        let ty = t.name.as_str();
        if let Some((a, d)) = days {
            // Before the transaction: a request holds one connection. What
            // becomes due in between is a day's change at most.
            let old: Option<RuleRow> = sql::RETENTION_RULE
                .bind(ty)
                .fetch_optional(self.db())
                .await?;
            let sooner = old.is_none_or(|o| {
                a < o.archive_days || d.is_some_and(|d| o.delete_days.is_none_or(|x| d < x))
            });
            let due = self.retention_due(t, a, d).await?;
            if sooner && (due.archive > accepted.0 || due.delete > accepted.1) {
                return Err(RuleError::Confirm(due));
            }
        }
        let mut tx = self.db().begin().await?;
        sql::RETENTION_LOCK.bind(ty).execute(&mut tx).await?;
        let q = sql::RETENTION_RULE.bind(ty);
        let old: Option<RuleRow> = q.fetch_optional(&mut tx).await?;
        let was = old.map(|o| (o.archive_days, o.delete_days));
        if was == days {
            return Ok(());
        }
        match days {
            Some((a, d)) => {
                let q = sql::RETENTION_SET.bind(ty).bind(a).bind(d);
                q.bind(actor.author()).execute(&mut tx).await?;
            }
            None => {
                sql::RETENTION_CLEAR.bind(ty).execute(&mut tx).await?;
            }
        }
        let map = |r: Option<(i32, Option<i32>)>| {
            Map::from_iter([
                ("archive_days".to_string(), Json::from(r.map(|r| r.0))),
                ("delete_days".to_string(), Json::from(r.and_then(|r| r.1))),
            ])
        };
        let ev = Event {
            id: engine_lifecycle::random_hex(16),
            source: "content",
            object_type: "content_retention".into(),
            object_id: ty.into(),
            action: Action::Update,
            actor: actor.clone(),
            before: Some(map(was)),
            after: Some(map(days)),
            note: Some(match days {
                Some((a, Some(d))) => {
                    format!("items are archived after {a} days, and deleted {d} days later")
                }
                Some((a, None)) => format!("items are archived after {a} days"),
                None => "items are kept".into(),
            }),
            locale: None,
            group: None,
            sensitive: Vec::new(),
        };
        engine_lifecycle::audit::write(&mut tx, &ev).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Follow every rule: archive, then delete, for at most `within` (the
    /// next run goes on). An item that was changed meanwhile, or that a
    /// hold, hook or check keeps, is left, and never stops the others. The
    /// audit rows of a run on a type share a batch.
    pub async fn expire(&self, actor: &Actor, within: Duration) -> Result<Vec<Ran>> {
        let start = Instant::now();
        let mut out = Vec::new();
        for r in self.retention_rules().await? {
            // A type taken out of the site, or made a singleton, since.
            let Some(t) = self.registry().get(&r.item_type).filter(|t| !t.singleton) else {
                continue;
            };
            let who = actor.clone().with_batch(engine_lifecycle::new_batch());
            let mut ran = Ran {
                item_type: t.name.clone(),
                ..Default::default()
            };
            for delete in [false, true] {
                self.expire_type(t, delete, &who, (start, within), &mut ran)
                    .await?;
            }
            if ran.archived > 0 || ran.refused > 0 || !ran.deleted.is_empty() {
                out.push(ran);
            }
        }
        Ok(out)
    }

    async fn expire_type(
        &self,
        t: &TypeDef,
        delete: bool,
        actor: &Actor,
        (start, within): (Instant, Duration),
        ran: &mut Ran,
    ) -> Result<()> {
        let ty = t.name.as_str();
        // The version a save would name: the staged draft's over a
        // published item (`Working::draft`).
        let select = if delete {
            format!(
                "SELECT c.id, c.version FROM engine_archived_items a JOIN {} c ON c.id = a.item_id \
                 WHERE a.item_type = $1 AND a.archived_at < now() - make_interval(days => $2::int) \
                   AND NOT EXISTS (SELECT 1 FROM engine_legal_holds h WHERE h.lifted_at IS NULL \
                     AND h.kind = 'item' AND h.target_type = $1 AND h.target_id = c.id) \
                   AND c.id > $3 ORDER BY c.id LIMIT $4",
                t.table()
            )
        } else {
            format!(
                "SELECT c.id, CASE WHEN c.status = 'published' THEN COALESCE(s.version, c.version) \
                   ELSE c.version END {} AND c.id > $3 ORDER BY c.id LIMIT $4",
                archive_due(t)
            )
        };
        let mut last = 0i64;
        loop {
            // The rule as it is now: one taken back ends the run.
            let q = sql::RETENTION_RULE.bind(ty);
            let rule: Option<RuleRow> = q.fetch_optional(self.db()).await?;
            let days = rule.and_then(|r| match delete {
                true => r.delete_days,
                false => Some(r.archive_days),
            });
            let Some(days) = days else { return Ok(()) };
            let rows: Vec<(i64, i32)> = engine_db::query(select.clone())
                .bind(ty)
                .bind(days)
                .bind(last)
                .bind(BATCH)
                .fetch_all(self.db())
                .await?;
            let Some(&(end, _)) = rows.last() else {
                return Ok(());
            };
            last = end;
            for (id, version) in rows {
                if start.elapsed() >= within {
                    return Ok(());
                }
                let done = match delete {
                    true => self.delete(ty, id, Some(version), actor).await,
                    false => self.archive(ty, id, version, actor).await.map(|_| ()),
                };
                match done {
                    Ok(()) if delete => ran.deleted.push(id),
                    Ok(()) => ran.archived += 1,
                    // Changed, deleted or held meanwhile (by a person, or
                    // by another node's run).
                    Err(
                        SaveError::Conflict { .. }
                        | SaveError::NotFound { .. }
                        | SaveError::Held(_),
                    ) => {}
                    Err(SaveError::Other(e))
                        if engine_db::health::is_unavailable_any(&e)
                            || engine_core::storage::is_full(&e) =>
                    {
                        return Err(e);
                    }
                    Err(e) => {
                        ran.refused += 1;
                        eprintln!("retention: {ty} #{id} is left as it is: {e:#}");
                    }
                }
            }
        }
    }
}
