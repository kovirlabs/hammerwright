//! Forms made in the admin, submissions, spam events and engine keys.

use anyhow::Result;
use engine_db::{Db, Timestamp};
use serde::Serialize;
use serde_json::Value as Json;

use crate::consent::{self, Answer};

/// A stored submission.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Submission {
    pub id: i64,
    pub form: String,
    pub data: Json,
    pub user_id: Option<i64>,
    pub ip: Option<String>,
    pub created_at: String,
    /// `published`, `held` (in the moderation queue) or `rejected`.
    pub status: String,
}

/// A form made in the admin.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct StoredForm {
    pub name: String,
    pub definition: Json,
    pub version: i32,
    pub updated_at: String,
}

/// Saving an admin form failed.
#[derive(Debug, thiserror::Error)]
pub enum SaveError {
    #[error("a form named `{0}` already exists")]
    Exists(String),
    #[error("this form was changed by someone else (version {expected} edited, now {current})")]
    Conflict { expected: i32, current: i32 },
    #[error("no such form")]
    NotFound,
    /// The form or one of its submissions is under a legal hold.
    #[error("{0}")]
    Held(String),
    #[error(transparent)]
    Other(#[from] anyhow::Error),
}

impl From<sqlx::Error> for SaveError {
    fn from(e: sqlx::Error) -> Self {
        if let Some(why) = engine_lifecycle::holds::refusal(&e) {
            return SaveError::Held(why);
        }
        SaveError::Other(e.into())
    }
}

#[derive(Clone, Debug)]
pub struct FormStore {
    db: Db,
}

#[derive(sqlx::FromRow)]
struct FormRow {
    name: String,
    definition: sqlx::types::Json<Json>,
    consents: sqlx::types::Json<Json>,
    version: i32,
    updated_at: Timestamp,
}

impl From<FormRow> for StoredForm {
    fn from(r: FormRow) -> StoredForm {
        StoredForm {
            name: r.name,
            definition: consent::join(r.definition.0, &r.consents.0),
            version: r.version,
            updated_at: r.updated_at.iso(),
        }
    }
}

#[derive(sqlx::FromRow)]
struct SubmissionRow {
    id: i64,
    form: String,
    data: sqlx::types::Json<Json>,
    user_id: Option<i64>,
    ip: Option<String>,
    created_at: Timestamp,
    status: String,
}

impl From<SubmissionRow> for Submission {
    fn from(r: SubmissionRow) -> Submission {
        Submission {
            id: r.id,
            form: r.form,
            data: r.data.0,
            user_id: r.user_id,
            ip: r.ip,
            created_at: r.created_at.iso(),
            status: r.status,
        }
    }
}

impl FormStore {
    pub fn new(db: Db) -> Self {
        FormStore { db }
    }

    pub fn db(&self) -> &Db {
        &self.db
    }

    pub async fn admin_forms(&self) -> Result<Vec<StoredForm>> {
        let rows: Vec<FormRow> = sql::FORMS.q().fetch_all(&self.db).await?;
        Ok(rows.into_iter().map(Into::into).collect())
    }

    pub async fn admin_form(&self, name: &str) -> Result<Option<StoredForm>> {
        let row: Option<FormRow> = sql::FORM.bind(name).fetch_optional(&self.db).await?;
        Ok(row.map(Into::into))
    }

    pub async fn create_form(&self, name: &str, def: &Json) -> Result<(), SaveError> {
        let (def, consents) = consent::split(def);
        let n = sql::CREATE_FORM
            .bind(name)
            .bind(def)
            .bind(consents)
            .execute(&self.db)
            .await?;
        if n == 0 {
            return Err(SaveError::Exists(name.to_string()));
        }
        Ok(())
    }

    /// Optimistic locking: only if the stored version is `expected`.
    /// Returns the new version.
    pub async fn update_form(
        &self,
        name: &str,
        expected: i32,
        def: &Json,
    ) -> Result<i32, SaveError> {
        let (def, consents) = consent::split(def);
        let v: Option<i32> = sql::UPDATE_FORM
            .bind(name)
            .bind(expected)
            .bind(def)
            .bind(Timestamp::now())
            .bind(consents)
            .scalar_opt(&self.db)
            .await?;
        match v {
            Some(v) => Ok(v),
            None => match self.admin_form(name).await? {
                Some(f) => Err(SaveError::Conflict {
                    expected,
                    current: f.version,
                }),
                None => Err(SaveError::NotFound),
            },
        }
    }

    /// The definitions by name, for an environment's bundle.
    pub async fn definitions(&self) -> Result<std::collections::BTreeMap<String, Json>> {
        let forms = self.admin_forms().await?;
        Ok(forms.into_iter().map(|f| (f.name, f.definition)).collect())
    }

    /// Write a form from an environment's bundle over what is here.
    pub async fn put_form(tx: &mut engine_db::Tx, name: &str, def: &Json) -> Result<()> {
        let (def, consents) = consent::split(def);
        sql::PUT_FORM
            .bind(name)
            .bind(def)
            .bind(consents)
            .execute(tx)
            .await?;
        Ok(())
    }

    pub async fn delete_form(&self, name: &str, expected: i32) -> Result<(), SaveError> {
        let n = sql::DELETE_FORM
            .bind(name)
            .bind(expected)
            .execute(&self.db)
            .await?;
        if n == 0 {
            return match self.admin_form(name).await? {
                Some(f) => Err(SaveError::Conflict {
                    expected,
                    current: f.version,
                }),
                None => Err(SaveError::NotFound),
            };
        }
        Ok(())
    }

    /// Store a submission. `None` if `unique_key` was already stored for
    /// this form (e.g. an address already on the newsletter).
    pub async fn insert(
        &self,
        form: &str,
        data: &Json,
        unique_key: Option<&str>,
        user_id: Option<i64>,
        ip: Option<&str>,
        user_agent: &str,
    ) -> Result<Option<i64>> {
        insert_on(
            &self.db,
            None,
            form,
            data,
            unique_key,
            user_id,
            ip,
            user_agent,
            None,
            &[],
        )
        .await
    }

    /// [`FormStore::insert`] with the post's idempotency key, on `ex` (the
    /// pool, or a replay's transaction). `None` if the unique value or the
    /// key was already stored. `held`: the reason it waits in the
    /// moderation queue ([`hold_reason`]), if it does. `answers`: its
    /// consents, recorded in the same statement, and also when the unique
    /// value was there already (somebody who withdrew signs up again).
    #[allow(clippy::too_many_arguments)]
    pub async fn insert_keyed(
        ex: impl engine_db::Exec,
        key: &str,
        form: &str,
        data: &Json,
        unique_key: Option<&str>,
        user_id: Option<i64>,
        ip: Option<&str>,
        user_agent: &str,
        held: Option<&str>,
        answers: &[Answer],
    ) -> Result<Option<i64>> {
        insert_on(
            ex,
            Some(key),
            form,
            data,
            unique_key,
            user_id,
            ip,
            user_agent,
            held,
            answers,
        )
        .await
    }

    /// Held submissions, oldest first (the queue's order).
    pub async fn held(&self, limit: i64) -> Result<Vec<Submission>> {
        let rows: Vec<SubmissionRow> = sql::HELD.bind(limit).fetch_all(&self.db).await?;
        Ok(rows.into_iter().map(Into::into).collect())
    }

    pub async fn held_count(&self) -> Result<i64> {
        Ok(sql::HELD_COUNT.q().scalar(&self.db).await?)
    }

    /// Decide a held submission: `publish` or reject it. The submission
    /// if it was held (and is now decided), `None` if it was not.
    pub async fn decide(
        &self,
        id: i64,
        publish: bool,
        by: Option<i64>,
    ) -> Result<Option<Submission>> {
        let row: Option<SubmissionRow> = sql::DECIDE
            .bind(id)
            .bind(if publish { "published" } else { "rejected" })
            .bind(by)
            .bind(Timestamp::now())
            .fetch_optional(&self.db)
            .await?;
        Ok(row.map(Into::into))
    }

    /// Newest first.
    pub async fn submissions(
        &self,
        form: &str,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<Submission>> {
        let rows: Vec<SubmissionRow> = sql::SUBMISSIONS
            .bind(form)
            .bind(limit)
            .bind(offset)
            .fetch_all(&self.db)
            .await?;
        Ok(rows.into_iter().map(Into::into).collect())
    }

    /// A signed-in visitor's own submissions, newest first.
    pub async fn submissions_of_user(
        &self,
        user_id: i64,
        form: Option<&str>,
        limit: i64,
    ) -> Result<Vec<Submission>> {
        let rows: Vec<SubmissionRow> = sql::SUBMISSIONS_OF_USER
            .bind(user_id)
            .bind(form)
            .bind(limit)
            .fetch_all(&self.db)
            .await?;
        Ok(rows.into_iter().map(Into::into).collect())
    }

    pub async fn submission(&self, id: i64) -> Result<Option<Submission>> {
        let row: Option<SubmissionRow> = sql::SUBMISSION.bind(id).fetch_optional(&self.db).await?;
        Ok(row.map(Into::into))
    }

    /// Delete one submission; its files follow with the next cleanup
    /// ([`crate::retention`]). `false` if it was gone.
    pub async fn delete_submission(&self, id: i64) -> Result<bool, SaveError> {
        Ok(sql::DELETE_SUBMISSION.bind(id).execute(&self.db).await? == 1)
    }

    /// Submissions per form.
    pub async fn counts(&self) -> Result<Vec<(String, i64)>> {
        Ok(sql::COUNTS.q().fetch_all(&self.db).await?)
    }

    pub async fn record_event(
        &self,
        form: &str,
        kind: &str,
        key: &str,
        reason: Option<&str>,
    ) -> Result<()> {
        sql::INSERT_EVENT
            .bind(form)
            .bind(kind)
            .bind(key)
            .bind(reason)
            .bind(Timestamp::now())
            .execute(&self.db)
            .await?;
        Ok(())
    }

    /// Accepted submissions of `form` from `key` in the last `minutes`.
    pub async fn recent_accepted(&self, form: &str, key: &str, minutes: i32) -> Result<i64> {
        Ok(sql::RECENT_ACCEPTED
            .bind(form)
            .bind(key)
            .bind(Timestamp::now().minus_minutes(minutes.into()))
            .scalar(&self.db)
            .await?)
    }

    /// Spam refused per form in the last day.
    pub async fn spam_counts(&self) -> Result<Vec<(String, i64)>> {
        Ok(sql::SPAM_COUNTS
            .bind(Timestamp::now().minus_days(1))
            .fetch_all(&self.db)
            .await?)
    }

    /// Delete events older than two days (and replay claims older than
    /// 30: a spooled post is replayed within minutes of the database's
    /// return).
    pub async fn prune_events(&self) -> Result<u64> {
        let n = sql::PRUNE_EVENTS
            .bind(Timestamp::now().minus_days(2))
            .execute(&self.db)
            .await?;
        sql::PRUNE_REPLAYS
            .bind(Timestamp::now().minus_days(30))
            .execute(&self.db)
            .await?;
        Ok(n)
    }

    /// [`FormStore::recent_accepted`] on `ex` (a replay's transaction).
    pub async fn recent_accepted_on(
        ex: impl engine_db::Exec,
        form: &str,
        key: &str,
        minutes: i32,
    ) -> Result<i64> {
        Ok(sql::RECENT_ACCEPTED
            .bind(form)
            .bind(key)
            .bind(Timestamp::now().minus_minutes(minutes.into()))
            .scalar(ex)
            .await?)
    }

    /// [`FormStore::record_event`] on `ex` (a replay's transaction).
    pub async fn record_event_on(
        ex: impl engine_db::Exec,
        form: &str,
        kind: &str,
        key: &str,
        reason: Option<&str>,
    ) -> Result<()> {
        sql::INSERT_EVENT
            .bind(form)
            .bind(kind)
            .bind(key)
            .bind(reason)
            .bind(Timestamp::now())
            .execute(ex)
            .await?;
        Ok(())
    }

    /// Claim a spooled post's key in `tx`: `false` if it was replayed
    /// before.
    pub async fn claim_replay(tx: &mut engine_db::Tx, key: &str) -> Result<bool> {
        Ok(sql::CLAIM_REPLAY.bind(key).execute(tx).await? == 1)
    }

    /// The submission stored with `key`, if any.
    pub async fn submission_by_key(ex: impl engine_db::Exec, key: &str) -> Result<Option<i64>> {
        Ok(sql::SUBMISSION_BY_KEY.bind(key).scalar_opt(ex).await?)
    }

    /// A random key the engine keeps in the database, made on first use.
    pub async fn engine_key(&self, name: &str) -> Result<Vec<u8>> {
        // Read first: every `engine build` and `engine serve` opens the
        // forms, and a write here made each of them wait for a disk sync
        // (seconds on a disk slow to sync; DECISIONS.md, 2026-11-26).
        if let Some(k) = sql::KEY.bind(name).scalar_opt(&self.db).await? {
            return Ok(k);
        }
        let fresh = engine_core::web::secret::random_bytes(32);
        sql::INSERT_KEY
            .bind(name)
            .bind(fresh)
            .execute(&self.db)
            .await?;
        Ok(sql::KEY.bind(name).scalar(&self.db).await?)
    }
}

#[allow(clippy::too_many_arguments)]
async fn insert_on(
    ex: impl engine_db::Exec,
    key: Option<&str>,
    form: &str,
    data: &Json,
    unique_key: Option<&str>,
    user_id: Option<i64>,
    ip: Option<&str>,
    user_agent: &str,
    held: Option<&str>,
    answers: &[Answer],
) -> Result<Option<i64>> {
    let ua: String = user_agent.chars().take(300).collect();
    Ok(sql::INSERT_SUBMISSION
        .bind(form)
        .bind(data)
        .bind(unique_key)
        .bind(user_id)
        .bind(ip)
        .bind(ua)
        .bind(key)
        .bind(if held.is_some() { "held" } else { "published" })
        .bind(held)
        .bind(serde_json::to_value(answers)?)
        .scalar_opt(ex)
        .await?)
}

/// Whether a post to a form with `moderation` by `user_id` waits in the
/// queue, and why. Counts at most [`FIRST_POSTS`] rows.
pub async fn hold_reason(
    ex: impl engine_db::Exec,
    moderation: crate::def::Moderation,
    user_id: Option<i64>,
) -> Result<Option<&'static str>> {
    use crate::def::{FIRST_POSTS, Moderation};
    Ok(match (moderation, user_id) {
        (Moderation::All, _) => Some("form"),
        (Moderation::FirstPosts, Some(uid)) => {
            let n: i64 = sql::PUBLISHED_OF_USER
                .bind(uid)
                .bind(FIRST_POSTS)
                .scalar(ex)
                .await?;
            (n < FIRST_POSTS).then_some("first_posts")
        }
        _ => None,
    })
}

/// The `forms` feature's statements (see `engine_db::sql`).
pub mod sql {
    engine_db::statements! {
        FORMS = "SELECT name, definition, consents, version, updated_at FROM engine_forms ORDER BY name";
        FORM = "SELECT name, definition, consents, version, updated_at FROM engine_forms WHERE name = $1";
        CREATE_FORM = "INSERT INTO engine_forms (name, definition, consents) VALUES ($1, $2, $3)
            ON CONFLICT (name) DO NOTHING";
        PUT_FORM = "INSERT INTO engine_forms (name, definition, consents) VALUES ($1, $2, $3)
            ON CONFLICT (name) DO UPDATE SET definition = EXCLUDED.definition,
                consents = EXCLUDED.consents, version = engine_forms.version + 1,
                updated_at = now()";
        UPDATE_FORM = "UPDATE engine_forms SET definition = $3, version = version + 1, updated_at = $4,
                consents = $5
            WHERE name = $1 AND version = $2 RETURNING version";
        DELETE_FORM = "DELETE FROM engine_forms WHERE name = $1 AND version = $2";
        // With the post's consents ($10, a list of `consent::Answer`). If
        // its unique value is stored already, they go with that submission.
        INSERT_SUBMISSION = "WITH new AS (INSERT INTO engine_form_submissions
                (form, data, unique_key, user_id, ip, user_agent, idem_key, status, held_reason)
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)
            ON CONFLICT DO NOTHING
            RETURNING id),
            answers AS (INSERT INTO engine_consents
                (subject, purpose, state, wording, lang, form, submission_id, post_key, user_id, at)
            SELECT a.subject, a.purpose, CASE WHEN a.given THEN 'given' ELSE 'not_given' END,
                a.wording, a.lang, $1,
                coalesce((SELECT id FROM new), (SELECT id FROM engine_form_submissions
                    WHERE form = $1 AND unique_key = $3)),
                $7, $4, a.at
            FROM jsonb_to_recordset($10) AS a (subject text, purpose text, given boolean,
                wording text, lang text, at timestamptz)
            ON CONFLICT (post_key, purpose) DO NOTHING)
            SELECT id FROM new";
        SUBMISSION_BY_KEY = "SELECT id FROM engine_form_submissions WHERE idem_key = $1";
        CLAIM_REPLAY = "INSERT INTO engine_form_replays (key) VALUES ($1)
            ON CONFLICT (key) DO NOTHING";
        PRUNE_REPLAYS = "DELETE FROM engine_form_replays WHERE replayed_at < $1";
        SUBMISSIONS = "SELECT id, form, data, user_id, ip, created_at, status
            FROM engine_form_submissions WHERE form = $1
            ORDER BY id DESC LIMIT $2 OFFSET $3";
        SUBMISSIONS_OF_USER = "SELECT id, form, data, user_id, ip, created_at, status
            FROM engine_form_submissions
            WHERE user_id = $1 AND (CAST($2 AS TEXT) IS NULL OR form = $2)
            ORDER BY id DESC LIMIT $3";
        SUBMISSION = "SELECT id, form, data, user_id, ip, created_at, status
            FROM engine_form_submissions WHERE id = $1";
        HELD = "SELECT id, form, data, user_id, ip, created_at, status
            FROM engine_form_submissions WHERE status = 'held' ORDER BY id LIMIT $1";
        HELD_COUNT = "SELECT count(*) FROM engine_form_submissions WHERE status = 'held'";
        DECIDE = "UPDATE engine_form_submissions SET status = $2, decided_by = $3, decided_at = $4
            WHERE id = $1 AND status = 'held'
            RETURNING id, form, data, user_id, ip, created_at, status";
        PUBLISHED_OF_USER = "SELECT count(*) FROM (SELECT 1 FROM engine_form_submissions
            WHERE user_id = $1 AND status = 'published' LIMIT $2) AS p";
        DELETE_SUBMISSION = "DELETE FROM engine_form_submissions WHERE id = $1";
        HOLDABLE = "SELECT EXISTS (SELECT 1 FROM engine_form_submissions
                WHERE form = $1 AND ($2::bigint IS NULL OR id = $2))
            OR ($2::bigint IS NULL AND EXISTS (SELECT 1 FROM engine_forms WHERE name = $1))";
        COUNTS = "SELECT form, count(*) FROM engine_form_submissions GROUP BY form";
        INSERT_EVENT = "INSERT INTO engine_form_events (form, kind, key, reason, at)
            VALUES ($1, $2, $3, $4, $5)";
        RECENT_ACCEPTED = "SELECT count(*) FROM engine_form_events
            WHERE form = $1 AND key = $2 AND kind = 'accepted' AND at > $3";
        SPAM_COUNTS = "SELECT form, count(*) FROM engine_form_events
            WHERE kind = 'spam' AND at > $1 GROUP BY form";
        PRUNE_EVENTS = "DELETE FROM engine_form_events WHERE at < $1";
        INSERT_KEY = "INSERT INTO engine_keys (name, value) VALUES ($1, $2)
            ON CONFLICT (name) DO NOTHING";
        KEY = "SELECT value FROM engine_keys WHERE name = $1";
    }
}
