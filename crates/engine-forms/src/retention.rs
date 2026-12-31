//! How long submissions are kept (docs: "Retention and legal holds").
//!
//! The rule in force is a row of `engine_form_retention`; a form without one
//! keeps its submissions. A form file's `retention_days` only asks for a
//! rule: nothing is deleted until somebody who was shown how many
//! submissions would go confirms it ([`FormStore::set_rule`]). What only
//! keeps more (a longer rule, or none) needs no confirmation.
//!
//! [`FormStore::expire`] is the cleanup: small transactions, one node per
//! form at a time, held submissions left alone.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use anyhow::Result;
use engine_db::{Timestamp, Tx};
use engine_lifecycle::{Action, Actor, Event};
use serde::Serialize;
use serde_json::{Map, Value as Json};

use crate::FormStore;
use crate::def::FormDef;

/// Submissions deleted per transaction.
pub const BATCH: i64 = 500;

/// Longest rule, in days.
pub const MAX_DAYS: i32 = 36_500;

/// The rule in force on a form.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Rule {
    pub form: String,
    pub days: i32,
    /// `admin` or `file`.
    pub source: String,
    pub set_by: String,
    pub set_at: String,
}

#[derive(sqlx::FromRow)]
struct RuleRow {
    form: String,
    days: i32,
    source: String,
    set_by: String,
    set_at: Timestamp,
}

impl From<RuleRow> for Rule {
    fn from(r: RuleRow) -> Rule {
        Rule {
            form: r.form,
            days: r.days,
            source: r.source,
            set_by: r.set_by,
            set_at: r.set_at.iso(),
        }
    }
}

/// What a rule of some days finds now.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct Due {
    /// Old enough, and deleted by the next cleanup.
    pub due: i64,
    /// Old enough, but kept by a legal hold.
    pub held: i64,
}

/// A form's rule and what it would do, for the admin and the command line.
#[derive(Debug, Clone, Serialize)]
pub struct Status {
    pub form: String,
    pub submissions: i64,
    /// The rule in force. A file that asks for less keeping changes
    /// nothing until it is confirmed.
    pub rule: Option<Rule>,
    /// Days a form file asks for that nobody confirmed yet.
    pub waiting: Option<i32>,
    /// What the rule in force deletes next.
    pub now: Due,
    /// What the waiting rule would delete.
    pub then: Due,
}

impl Status {
    /// The days the next cleanup goes by: the rule in force, or what the
    /// form file (`file`) makes of it first where that keeps more
    /// ([`FormStore::expire`]).
    pub fn next_days(&self, file: Option<&FormDef>) -> Option<i32> {
        let r = self.rule.as_ref()?;
        follow(file, r).unwrap_or(Some(r.days))
    }
}

/// What a form file changes about the rule in force without being
/// confirmed: longer days, or (`Some(None)`) no rule any more.
fn follow(file: Option<&FormDef>, rule: &Rule) -> Option<Option<i32>> {
    match file?.retention_days.map(|d| d as i32) {
        Some(d) if d > rule.days => Some(Some(d)),
        None if rule.source == "file" => Some(None),
        _ => None,
    }
}

/// Setting a rule failed.
#[derive(Debug, thiserror::Error)]
pub enum RuleError {
    #[error("a rule is 1 to {MAX_DAYS} days")]
    Days,
    /// The rule deletes more than the one before: show `would_go` and ask.
    #[error("this rule would delete {would_go} submission(s): confirm it")]
    Confirm { would_go: i64 },
    #[error(transparent)]
    Other(#[from] anyhow::Error),
}

impl From<sqlx::Error> for RuleError {
    fn from(e: sqlx::Error) -> Self {
        RuleError::Other(e.into())
    }
}

/// What a run did (or, dry, would do) to one form.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Expired {
    pub form: String,
    pub days: i32,
    pub removed: i64,
}

/// Days a form file asks for beyond the rule in force.
fn waiting(file: Option<&FormDef>, rule: Option<&Rule>) -> Option<i32> {
    let want = file?.retention_days? as i32;
    rule.is_none_or(|r| r.days > want).then_some(want)
}

/// The audit row of a form's rule or a run: counts and days, never what
/// anybody wrote.
async fn audit(
    tx: &mut Tx,
    object: &str,
    form: &str,
    action: Action,
    actor: &Actor,
    (before, after): (Map<String, Json>, Map<String, Json>),
    note: String,
) -> Result<()> {
    let ev = Event {
        id: engine_lifecycle::random_hex(16),
        source: "forms",
        object_type: object.into(),
        object_id: form.into(),
        action,
        actor: actor.clone(),
        before: Some(before),
        after: Some(after),
        note: Some(note),
        locale: None,
        group: None,
        sensitive: Vec::new(),
    };
    engine_lifecycle::audit::write(tx, &ev).await
}

/// The one audit row of a run on a form.
async fn audit_removed(tx: &mut Tx, form: &str, n: i64, days: i32, actor: &Actor) -> Result<()> {
    let count = Map::from_iter([("submissions".to_string(), Json::from(n))]);
    let note = format!("retention: {n} submission(s) older than {days} days deleted");
    let object = "form_submissions";
    audit(
        tx,
        object,
        form,
        Action::Delete,
        actor,
        (count, Map::new()),
        note,
    )
    .await
}

fn days_map(days: Option<i32>) -> Map<String, Json> {
    Map::from_iter([("retention_days".to_string(), Json::from(days))])
}

impl FormStore {
    pub async fn rules(&self) -> Result<Vec<Rule>> {
        let rows: Vec<RuleRow> = sql::RULES.q().fetch_all(self.db()).await?;
        Ok(rows.into_iter().map(Into::into).collect())
    }

    /// What a rule of `days` finds on `form` now.
    pub async fn due(&self, form: &str, days: i32) -> Result<Due> {
        let (due, held) = sql::DUE.bind(form).bind(days).fetch_one(self.db()).await?;
        Ok(Due { due, held })
    }

    /// One form's rule, with its form file if it has one.
    pub async fn retention(&self, form: &str, file: Option<&FormDef>) -> Result<Status> {
        let rule: Option<RuleRow> = sql::RULE.bind(form).fetch_optional(self.db()).await?;
        let submissions = sql::COUNT.bind(form).scalar(self.db()).await?;
        self.status_of(form, file, rule.map(Into::into), submissions)
            .await
    }

    async fn status_of(
        &self,
        form: &str,
        file: Option<&FormDef>,
        rule: Option<Rule>,
        submissions: i64,
    ) -> Result<Status> {
        let waiting = waiting(file, rule.as_ref());
        let mut s = Status {
            form: form.into(),
            submissions,
            waiting,
            now: Due::default(),
            then: Due::default(),
            rule,
        };
        if let Some(r) = &s.rule {
            s.now = self.due(form, r.days).await?;
        }
        if let Some(d) = waiting {
            s.then = self.due(form, d).await?;
        }
        Ok(s)
    }

    /// Every form with submissions, a rule or one waiting, by name; also
    /// forms that are gone and left submissions.
    pub async fn retention_all(&self, files: &BTreeMap<String, FormDef>) -> Result<Vec<Status>> {
        let mut rules: BTreeMap<String, Rule> = self
            .rules()
            .await?
            .into_iter()
            .map(|r| (r.form.clone(), r))
            .collect();
        let counts: BTreeMap<String, i64> = self.counts().await?.into_iter().collect();
        let mut names: Vec<String> = rules.keys().chain(counts.keys()).cloned().collect();
        names.extend(
            files
                .iter()
                .filter(|(_, d)| d.retention_days.is_some())
                .map(|(n, _)| n.clone()),
        );
        names.sort();
        names.dedup();
        let mut out = Vec::new();
        for n in names {
            let rule = rules.remove(&n);
            let count = counts.get(&n).copied().unwrap_or(0);
            out.push(self.status_of(&n, files.get(&n), rule, count).await?);
        }
        Ok(out)
    }

    /// Set (or with `None` remove) a form's rule. One that deletes sooner
    /// than the rule before needs `confirmed`: the number of submissions
    /// the person was told would go. If there are more by now, they are
    /// asked again.
    pub async fn set_rule(
        &self,
        form: &str,
        days: Option<i32>,
        source: &str,
        confirmed: Option<i64>,
        actor: &Actor,
    ) -> Result<(), RuleError> {
        if days.is_some_and(|d| !(1..=MAX_DAYS).contains(&d)) {
            return Err(RuleError::Days);
        }
        let mut tx = self.db().begin().await?;
        // Two people setting the form's first rule: one after the other.
        sql::RULE_LOCK.bind(form).execute(&mut tx).await?;
        let old: Option<RuleRow> = sql::RULE_LOCKED.bind(form).fetch_optional(&mut tx).await?;
        let was = old.as_ref().map(|r| r.days);
        if let Some(d) = days
            && was.is_none_or(|w| d < w)
        {
            let (would_go, _): (i64, i64) = sql::DUE.bind(form).bind(d).fetch_one(&mut tx).await?;
            if confirmed.is_none_or(|c| would_go > c) {
                return Err(RuleError::Confirm { would_go });
            }
        }
        if days == was && old.is_none_or(|r| r.source == source) {
            return Ok(());
        }
        write_rule(&mut tx, form, was, days, source, actor).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Follow the form files where that only keeps more: a file that asks
    /// for longer than the rule in force, or no longer asks at all.
    async fn follow_files(&self, files: &BTreeMap<String, FormDef>, actor: &Actor) -> Result<()> {
        for r in self.rules().await? {
            let Some(to) = follow(files.get(&r.form), &r) else {
                continue;
            };
            match self.set_rule(&r.form, to, "file", None, actor).await {
                // Shortened by somebody meanwhile: the next run looks again.
                Ok(()) | Err(RuleError::Confirm { .. }) => {}
                Err(RuleError::Other(e)) => return Err(e),
                Err(e) => return Err(e.into()),
            }
        }
        Ok(())
    }

    /// Delete the submissions whose time is up, form by form, in batches of
    /// [`BATCH`]. A form another node is cleaning is left to it; a
    /// submission somebody is working on, to the next run. One audit row
    /// per form and run, written with the last batch. Stops after `within`
    /// (the next run goes on).
    pub async fn expire(
        &self,
        files: &BTreeMap<String, FormDef>,
        actor: &Actor,
        within: Duration,
    ) -> Result<Vec<Expired>> {
        self.follow_files(files, actor).await?;
        let start = Instant::now();
        let mut out = Vec::new();
        for r in self.rules().await? {
            loop {
                let late = start.elapsed() >= within;
                let (more, done) = self.expire_batch(&r.form, late, actor).await?;
                out.extend(done);
                if !more {
                    break;
                }
            }
        }
        Ok(out)
    }

    /// One batch: whether to go on, and the run's result with the last one.
    /// `last`: end the run after this batch even if more is due.
    async fn expire_batch(
        &self,
        form: &str,
        last: bool,
        actor: &Actor,
    ) -> Result<(bool, Option<Expired>)> {
        let mut tx = self.db().begin().await?;
        // The rule as it is now, locked: another node skips the form, and
        // whoever changes the rule waits for this batch at most.
        let Some((days, before)): Option<(i32, i64)> =
            sql::RULE_CLAIM.bind(form).fetch_optional(&mut tx).await?
        else {
            return Ok((false, None));
        };
        // No hold is set on the form or a submission of it until the end of
        // this transaction, so the batch below leaves out every held one.
        sql::HOLD_SHARE.bind(form).execute(&mut tx).await?;
        let n = sql::EXPIRE
            .bind(form)
            .bind(days)
            .bind(BATCH)
            .execute(&mut tx)
            .await? as i64;
        let more = n == BATCH && !last;
        let removed = before + n;
        let result = (!more && removed > 0).then(|| Expired {
            form: form.into(),
            days,
            removed,
        });
        if n > 0 || result.is_some() {
            sql::RULE_REMOVED
                .bind(form)
                .bind(if more { removed } else { 0 })
                .execute(&mut tx)
                .await?;
        }
        if result.is_some() {
            audit_removed(&mut tx, form, removed, days, actor).await?;
        }
        tx.commit().await?;
        Ok((more, result))
    }

    /// Delete the files of deleted submissions that nothing else uses: no
    /// other submission, no content item (live or staged), no table that
    /// refers to them by a foreign key. Files made public are the media
    /// library's by now and stay. Returns how many were deleted.
    #[cfg(feature = "media")]
    pub async fn sweep_files(&self, media: &engine_media::MediaStore) -> Result<u64> {
        use engine_media::MediaError;
        let (mut n, mut last) = (0, 0i64);
        loop {
            let rows: Vec<(i64, i64)> = sql::ORPHANS
                .bind(last)
                .bind(BATCH)
                .fetch_all(self.db())
                .await?;
            let Some(&(end, _)) = rows.last() else {
                return Ok(n);
            };
            if last == 0 {
                // The index of uses in content must be there to be asked.
                media.ensure_usage().await?;
            }
            last = end;
            for (link, id) in rows {
                match media.get(id).await? {
                    Some(m) if m.private => {
                        // In use: looked at again by the next run.
                        if !media.used_by(id).await?.is_empty() {
                            continue;
                        }
                        match media.delete(id, m.version).await {
                            Ok(()) => n += 1,
                            Err(MediaError::NotFound) => {}
                            // Changed just now, held, or the app's own
                            // table refers to it.
                            Err(MediaError::Conflict { .. } | MediaError::Held(_)) => continue,
                            Err(MediaError::Other(e)) if refers(&e) => continue,
                            Err(e) => return Err(e.into()),
                        }
                    }
                    _ => {}
                }
                sql::UNLINK.bind(link).execute(self.db()).await?;
            }
        }
    }
}

/// A foreign key refused the delete.
#[cfg(feature = "media")]
fn refers(e: &anyhow::Error) -> bool {
    e.chain().any(|c| {
        c.downcast_ref::<sqlx::Error>()
            .and_then(|e| e.as_database_error())
            .is_some_and(|d| d.is_foreign_key_violation())
    })
}

async fn write_rule(
    tx: &mut Tx,
    form: &str,
    was: Option<i32>,
    days: Option<i32>,
    source: &str,
    actor: &Actor,
) -> Result<()> {
    match days {
        Some(d) => {
            sql::RULE_SET
                .bind(form)
                .bind(d)
                .bind(source)
                .bind(actor.author())
                .execute(&mut *tx)
                .await?;
        }
        None => {
            let left: Option<i64> = sql::RULE_CLEAR.bind(form).scalar_opt(&mut *tx).await?;
            // Deleted by a run that died before it could say so.
            if let (Some(n @ 1..), Some(was)) = (left, was) {
                audit_removed(tx, form, n, was, actor).await?;
            }
        }
    }
    audit(
        tx,
        "form_retention",
        form,
        Action::Update,
        actor,
        (days_map(was), days_map(days)),
        match days {
            Some(d) => format!("submissions are deleted after {d} days"),
            None => "submissions are kept".into(),
        },
    )
    .await
}

/// Retention's statements (see `engine_db::sql`).
pub mod sql {
    engine_db::statements! {
        RULES = "SELECT form, days, source, set_by, set_at FROM engine_form_retention ORDER BY form";
        RULE = "SELECT form, days, source, set_by, set_at FROM engine_form_retention WHERE form = $1";
        RULE_LOCK = "SELECT pg_advisory_xact_lock(hashtextextended('engine_form_retention:' || $1, 0))";
        RULE_LOCKED = "SELECT form, days, source, set_by, set_at FROM engine_form_retention
            WHERE form = $1 FOR UPDATE";
        RULE_SET = "INSERT INTO engine_form_retention (form, days, source, set_by)
            VALUES ($1, $2, $3, $4)
            ON CONFLICT (form) DO UPDATE SET days = EXCLUDED.days, source = EXCLUDED.source,
                set_by = EXCLUDED.set_by, set_at = now()";
        RULE_CLEAR = "DELETE FROM engine_form_retention WHERE form = $1 RETURNING removed";
        RULE_CLAIM = "SELECT days, removed FROM engine_form_retention
            WHERE form = $1 FOR UPDATE SKIP LOCKED";
        RULE_REMOVED = "UPDATE engine_form_retention SET removed = $2 WHERE form = $1";
        COUNT = "SELECT count(*) FROM engine_form_submissions WHERE form = $1";
        DUE = "SELECT count(*) FILTER (WHERE NOT held), count(*) FILTER (WHERE held) FROM (
                SELECT EXISTS (SELECT 1 FROM engine_legal_holds h
                    WHERE h.lifted_at IS NULL AND h.target_type = s.form
                      AND (h.kind = 'form' OR (h.kind = 'submission' AND h.target_id = s.id))) AS held
                FROM engine_form_submissions s
                WHERE s.form = $1 AND s.created_at < now() - make_interval(days => $2::int)) d";
        HOLD_SHARE = "SELECT pg_advisory_xact_lock_shared(engine_legal_hold_key('form', $1, NULL))";
        EXPIRE = "DELETE FROM engine_form_submissions WHERE id = ANY (ARRAY(
                SELECT s.id FROM engine_form_submissions s
                WHERE s.form = $1 AND s.created_at < now() - make_interval(days => $2::int)
                  AND NOT EXISTS (SELECT 1 FROM engine_legal_holds h
                    WHERE h.lifted_at IS NULL AND h.target_type = s.form
                      AND (h.kind = 'form' OR (h.kind = 'submission' AND h.target_id = s.id)))
                ORDER BY s.created_at LIMIT $3 FOR UPDATE OF s SKIP LOCKED))";
        ORPHANS = "SELECT f.id, f.media_id FROM engine_form_files f
            WHERE f.submission_id IS NULL AND f.id > $1
              AND NOT EXISTS (SELECT 1 FROM engine_form_files o
                WHERE o.media_id = f.media_id AND o.submission_id IS NOT NULL)
            ORDER BY f.id LIMIT $2";
        UNLINK = "DELETE FROM engine_form_files WHERE id = $1";
    }
}
