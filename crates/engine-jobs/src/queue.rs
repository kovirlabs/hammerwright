//! Putting jobs in the queue and looking at it.

use std::time::Duration;

use anyhow::{Result, bail};
use engine_db::{Db, Exec, Timestamp, Tx};

use crate::sql;
use serde::Serialize;
use serde_json::Value as Json;

/// The job queue of one site. Cheap to clone.
#[derive(Clone, Debug)]
pub struct Jobs {
    db: Db,
}

/// Options for [`Jobs::enqueue_with`].
#[derive(Debug, Clone)]
pub struct Enqueue {
    /// Run no earlier than this from now.
    pub delay: Duration,
    /// Attempts before the job is `dead` (1..=100).
    pub max_attempts: i32,
}

impl Default for Enqueue {
    fn default() -> Self {
        Enqueue {
            delay: Duration::ZERO,
            max_attempts: 5,
        }
    }
}

/// A job as stored.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct JobInfo {
    pub id: i64,
    pub kind: String,
    pub status: String,
    pub attempts: i32,
    pub max_attempts: i32,
    pub run_at: String,
    pub locked_by: Option<String>,
    pub last_error: Option<String>,
    pub created_at: String,
    pub finished_at: Option<String>,
    pub payload: Json,
}

#[derive(sqlx::FromRow)]
struct JobRow {
    id: i64,
    kind: String,
    status: String,
    attempts: i32,
    max_attempts: i32,
    run_at: Timestamp,
    locked_by: Option<String>,
    last_error: Option<String>,
    created_at: Timestamp,
    finished_at: Option<Timestamp>,
    payload: sqlx::types::Json<Json>,
}

impl From<JobRow> for JobInfo {
    fn from(r: JobRow) -> JobInfo {
        JobInfo {
            id: r.id,
            kind: r.kind,
            status: r.status,
            attempts: r.attempts,
            max_attempts: r.max_attempts,
            run_at: r.run_at.iso(),
            locked_by: r.locked_by,
            last_error: r.last_error,
            created_at: r.created_at.iso(),
            finished_at: r.finished_at.map(|t| t.iso()),
            payload: r.payload.0,
        }
    }
}

fn check(kind: &str, opts: &Enqueue) -> Result<()> {
    if !crate::valid_kind(kind) {
        bail!("invalid job kind `{kind}`");
    }
    if !(1..=100).contains(&opts.max_attempts) {
        bail!("max_attempts must be between 1 and 100");
    }
    Ok(())
}

impl Jobs {
    pub fn new(db: Db) -> Self {
        Jobs { db }
    }

    pub fn db(&self) -> &Db {
        &self.db
    }

    /// Queue a job to run as soon as a worker is free. Returns its id.
    pub async fn enqueue(&self, kind: &str, payload: Json) -> Result<i64> {
        self.enqueue_with(kind, payload, Enqueue::default()).await
    }

    pub async fn enqueue_with(&self, kind: &str, payload: Json, opts: Enqueue) -> Result<i64> {
        enqueue_on(&self.db, kind, payload, &opts).await
    }

    /// Queue a job inside the caller's transaction, so it exists only if
    /// the transaction commits (e.g. a receipt for a stored submission).
    pub async fn enqueue_in(tx: &mut Tx, kind: &str, payload: Json, opts: &Enqueue) -> Result<i64> {
        enqueue_on(tx, kind, payload, opts).await
    }

    /// Add `items` to the array `field` of a queued `kind` job that has not
    /// run yet (duplicates dropped), or queue a new one with `payload` plus
    /// `field: items` if there is none. A burst of callers thereby makes one
    /// job, which runs `opts.delay` after the first of them: batching for
    /// jobs that take a set of things (CDN purges). A job already running
    /// or waiting for a retry is left alone. Returns the job's id.
    pub async fn enqueue_merged(
        &self,
        kind: &str,
        field: &str,
        items: &[String],
        payload: Json,
        opts: Enqueue,
    ) -> Result<i64> {
        check(kind, &opts)?;
        let list = Json::from(items.to_vec());
        let mut tx = self.db.begin().await?;
        let merged: Option<i64> = sql::MERGE_QUEUED
            .bind(kind)
            .bind(field)
            .bind(list.clone())
            .scalar_opt(&mut tx)
            .await?;
        let id = match merged {
            Some(id) => id,
            None => {
                let mut payload = match payload {
                    Json::Object(m) => m,
                    _ => bail!("enqueue_merged: the payload must be an object"),
                };
                payload.insert(field.to_string(), list);
                enqueue_on(&mut tx, kind, Json::Object(payload), &opts).await?
            }
        };
        tx.commit().await?;
        Ok(id)
    }

    pub async fn job(&self, id: i64) -> Result<Option<JobInfo>> {
        let row: Option<JobRow> = sql::JOB.bind(id).fetch_optional(&self.db).await?;
        Ok(row.map(Into::into))
    }

    /// Newest first; `status` filters (`queued`, `running`, `done`, `dead`).
    pub async fn list(&self, status: Option<&str>, limit: i64) -> Result<Vec<JobInfo>> {
        self.page(status, limit, 0).await
    }

    /// Like [`Jobs::list`], skipping the newest `offset`.
    pub async fn page(
        &self,
        status: Option<&str>,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<JobInfo>> {
        let rows: Vec<JobRow> = sql::LIST
            .bind(status)
            .bind(limit)
            .bind(offset)
            .fetch_all(&self.db)
            .await?;
        Ok(rows.into_iter().map(Into::into).collect())
    }

    /// Number of jobs per status.
    pub async fn counts(&self) -> Result<Vec<(String, i64)>> {
        Ok(sql::COUNTS.q().fetch_all(&self.db).await?)
    }

    /// Queue a dead job again with a fresh set of attempts. `false` if it
    /// is not dead.
    pub async fn retry(&self, id: i64) -> Result<bool> {
        Ok(self.retry_many(&[id]).await? == 1)
    }

    /// Delete a job that is not running (dead or done ones, or a queued one
    /// that should not run). `false` if it is running or gone.
    pub async fn delete(&self, id: i64) -> Result<bool> {
        Ok(self.delete_many(&[id]).await? == 1)
    }

    /// [`Jobs::retry`] for many jobs in one statement: the dead ones among
    /// `ids`. Returns how many were queued again.
    pub async fn retry_many(&self, ids: &[i64]) -> Result<u64> {
        Ok(sql::RETRY.bind(ids).execute(&self.db).await?)
    }

    /// One kind's dead jobs: how many, a stamp of exactly that set (as
    /// [`Matching::stamp`]) and the newest one's id.
    pub async fn dead_of_kind(&self, kind: &str) -> Result<DeadKind> {
        let (count, stamp, newest): (i64, String, i64) =
            sql::DEAD_KIND.bind(kind).fetch_one(&self.db).await?;
        Ok(DeadKind {
            count,
            stamp,
            newest,
        })
    }

    /// The ids of `kind`'s dead jobs up to `newest` (for
    /// [`Jobs::retry_many`]).
    pub async fn dead_ids(&self, kind: &str, newest: i64) -> Result<Vec<i64>> {
        let rows: Vec<(i64,)> = sql::DEAD_IDS
            .bind(kind)
            .bind(newest)
            .fetch_all(&self.db)
            .await?;
        Ok(rows.into_iter().map(|(id,)| id).collect())
    }

    /// [`Jobs::delete`] for many jobs in one statement: the ones among
    /// `ids` that are not running. Returns how many were deleted.
    pub async fn delete_many(&self, ids: &[i64]) -> Result<u64> {
        Ok(sql::DELETE.bind(ids).execute(&self.db).await?)
    }

    /// The jobs `bulk` would change among those with `status` (`None`:
    /// every job): how many of each kind, and a [`Matching::stamp`] to
    /// confirm them with [`Jobs::apply_matching`]. Changes nothing.
    pub async fn matching(&self, bulk: Bulk, status: Option<&str>) -> Result<Matching> {
        let st = match bulk {
            Bulk::Retry => &sql::MATCH_RETRY,
            Bulk::Delete => &sql::MATCH_DELETE,
        };
        let rows: Vec<(Option<String>, i64, String)> = st.bind(status).fetch_all(&self.db).await?;
        let mut m = Matching {
            total: 0,
            kinds: Vec::new(),
            stamp: String::new(),
        };
        for (kind, n, stamp) in rows {
            match kind {
                Some(k) => m.kinds.push((k, n)),
                None => (m.total, m.stamp) = (n, stamp),
            }
        }
        Ok(m)
    }

    /// Apply `bulk` to every job with `status` (`None`: every job), in one
    /// statement, if they are still exactly the jobs `stamp` (from
    /// [`Jobs::matching`]) was taken of: `Some(changed)`, or `None` (nothing
    /// changed) when a job has joined, left or changed status since.
    pub async fn apply_matching(
        &self,
        bulk: Bulk,
        status: Option<&str>,
        stamp: &str,
    ) -> Result<Option<u64>> {
        let st = match bulk {
            Bulk::Retry => &sql::APPLY_RETRY,
            Bulk::Delete => &sql::APPLY_DELETE,
        };
        let (ok, n): (bool, i64) = st.bind(status).bind(stamp).fetch_one(&self.db).await?;
        Ok(ok.then_some(n as u64))
    }

    /// Delete finished jobs: `done` older than `done_after`, `dead` older
    /// than `dead_after`. Returns how many.
    pub async fn prune(&self, done_after: Duration, dead_after: Duration) -> Result<u64> {
        Ok(sql::PRUNE
            .bind(done_after.as_secs_f64())
            .bind(dead_after.as_secs_f64())
            .execute(&self.db)
            .await?)
    }
}

async fn enqueue_on(ex: impl Exec, kind: &str, payload: Json, opts: &Enqueue) -> Result<i64> {
    check(kind, opts)?;
    Ok(sql::ENQUEUE
        .bind(kind)
        .bind(payload)
        .bind(opts.max_attempts)
        .bind(opts.delay.as_secs_f64())
        .scalar(ex)
        .await?)
}

/// One kind's dead jobs ([`Jobs::dead_of_kind`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeadKind {
    pub count: i64,
    /// Names exactly this set (empty when there are none). Not a secret.
    pub stamp: String,
    /// The newest one's id (0 when there are none).
    pub newest: i64,
}

/// What [`Jobs::enqueue_once`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Once {
    /// Queued: the new job's id.
    Queued(i64),
    /// The last one is still queued or running: nothing was queued.
    Busy,
    /// The last one was queued less than the cooldown ago: nothing was
    /// queued; this many seconds are left.
    Cooling(u64),
}

/// The last job [`Jobs::enqueue_once`] queued for a kind.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct OnceState {
    pub kind: String,
    pub job_id: i64,
    pub queued_at: Timestamp,
    pub queued_by: Option<String>,
    /// `None` once the cleanup removed the finished job.
    pub status: Option<String>,
    pub last_error: Option<String>,
    pub finished_at: Option<Timestamp>,
    /// When the kind's last successful run finished, and its counts
    /// ([`Jobs::once_summary`]).
    pub ok_at: Option<Timestamp>,
    pub ok_summary: Option<Json>,
}

impl Jobs {
    /// Queue a `kind` job in the caller's transaction (so the caller's
    /// audit entry commits with it) unless one is still queued or running,
    /// or the last was queued less than `cooldown` ago. The kind's row is
    /// locked until the transaction ends: two requests at once queue one
    /// job. `by` is who asked (shown with the last run).
    pub async fn enqueue_once(
        tx: &mut Tx,
        kind: &str,
        payload: Json,
        opts: &Enqueue,
        cooldown: Duration,
        by: &str,
    ) -> Result<Once> {
        check(kind, opts)?;
        sql::ONCE_ENSURE.bind(kind).execute(&mut *tx).await?;
        let (status, age): (Option<String>, f64) =
            sql::ONCE_LOCK.bind(kind).fetch_one(&mut *tx).await?;
        if matches!(status.as_deref(), Some("queued" | "running")) {
            return Ok(Once::Busy);
        }
        let left = cooldown.as_secs_f64() - age;
        if left > 0.0 {
            return Ok(Once::Cooling(left.ceil() as u64));
        }
        let id = enqueue_on(&mut *tx, kind, payload, opts).await?;
        sql::ONCE_SET
            .bind(kind)
            .bind(id)
            .bind(by)
            .execute(&mut *tx)
            .await?;
        Ok(Once::Queued(id))
    }

    /// Record the counts of a successful run of a `kind` queued with
    /// [`Self::enqueue_once`] (its handler calls this as it finishes).
    pub async fn once_summary(&self, kind: &str, summary: Json) -> Result<()> {
        sql::ONCE_SUMMARY
            .bind(kind)
            .bind(summary)
            .execute(&self.db)
            .await?;
        Ok(())
    }

    /// The last job [`Self::enqueue_once`] queued for each of `kinds` that
    /// has one.
    pub async fn once_states(&self, kinds: &[&str]) -> Result<Vec<OnceState>> {
        let kinds: Vec<String> = kinds.iter().map(|k| k.to_string()).collect();
        type Row = (
            String,
            i64,
            Timestamp,
            Option<String>,
            Option<String>,
            Option<String>,
            Option<Timestamp>,
            Option<Timestamp>,
            Option<Json>,
        );
        let rows: Vec<Row> = sql::ONCE_STATES.bind(kinds).fetch_all(&self.db).await?;
        Ok(rows
            .into_iter()
            .map(
                |(
                    kind,
                    job_id,
                    queued_at,
                    queued_by,
                    status,
                    last_error,
                    finished_at,
                    ok_at,
                    ok_summary,
                )| OnceState {
                    kind,
                    job_id,
                    queued_at,
                    queued_by,
                    status,
                    last_error,
                    finished_at,
                    ok_at,
                    ok_summary,
                },
            )
            .collect())
    }
}

/// A bulk action on everything matching a filter ([`Jobs::matching`],
/// [`Jobs::apply_matching`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Bulk {
    /// Queue the dead jobs again ([`Jobs::retry_many`]).
    Retry,
    /// Delete every job that is not running ([`Jobs::delete_many`]).
    Delete,
}

/// The jobs a [`Bulk`] action would change, before it does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Matching {
    /// How many in all.
    pub total: i64,
    /// How many of each kind, by kind.
    pub kinds: Vec<(String, i64)>,
    /// Names exactly this set of jobs (a digest of their ids; empty when
    /// there are none). Not a secret.
    pub stamp: String,
}
