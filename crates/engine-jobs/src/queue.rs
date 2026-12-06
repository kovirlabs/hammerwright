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
        Ok(self.retry_many(&Pick::Ids(vec![id])).await? == 1)
    }

    /// Delete a job that is not running (dead or done ones, or a queued one
    /// that should not run). `false` if it is running or gone.
    pub async fn delete(&self, id: i64) -> Result<bool> {
        Ok(self.delete_many(&Pick::Ids(vec![id])).await? == 1)
    }

    /// [`Jobs::retry`] for many jobs in one statement: the dead ones among
    /// `pick`. Returns how many were queued again.
    pub async fn retry_many(&self, pick: &Pick) -> Result<u64> {
        let (ids, by_filter, status) = pick.binds();
        Ok(sql::RETRY
            .bind(ids)
            .bind(by_filter)
            .bind(status)
            .execute(&self.db)
            .await?)
    }

    /// [`Jobs::delete`] for many jobs in one statement: the ones among
    /// `pick` that are not running. Returns how many were deleted.
    pub async fn delete_many(&self, pick: &Pick) -> Result<u64> {
        let (ids, by_filter, status) = pick.binds();
        Ok(sql::DELETE
            .bind(ids)
            .bind(by_filter)
            .bind(status)
            .execute(&self.db)
            .await?)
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

/// Which jobs a bulk action ([`Jobs::retry_many`], [`Jobs::delete_many`])
/// applies to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Pick {
    /// These jobs.
    Ids(Vec<i64>),
    /// Every job with this status (`None`: every job), as the admin's
    /// filter shows them at the moment the statement runs.
    Status(Option<String>),
}

impl Pick {
    /// `id = ANY($1)` unless `$2` (by filter), and `$3` the status filter.
    fn binds(&self) -> (&[i64], bool, Option<&str>) {
        match self {
            Pick::Ids(ids) => (ids.as_slice(), false, None),
            Pick::Status(s) => (&[], true, s.as_deref()),
        }
    }
}
