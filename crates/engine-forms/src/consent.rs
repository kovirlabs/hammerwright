//! Consent records (spec v1.3, "Privacy tooling"; docs: "Forms").
//!
//! A checkbox field with `consent = "<purpose>"` is a question about that
//! purpose. Every post of the form stores the answer with the words beside
//! the box, the page's language and the time it was sent, in the same
//! statement as the submission. The stamp a form carries holds a digest of
//! those words ([`digest`]): a post whose words have changed since the page
//! was shown is shown again, so a record never has words the person didn't
//! see.
//!
//! Records are only added. The newest one of a subject (the address given
//! in the form, else the account) and purpose holds; a withdrawal is one
//! more. An answer in a post that waits for a moderator, or was rejected,
//! doesn't count.

use anyhow::Result;
use engine_core::web::secret;
use engine_db::{Db, Timestamp};
use engine_lifecycle::{Actor, audit};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value as Json};
use sha2::{Digest, Sha256};

use crate::def::{FormDef, Kind};

/// What a record says.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Given,
    NotGiven,
    Withdrawn,
}

impl State {
    pub const ALL: [State; 3] = [State::Given, State::NotGiven, State::Withdrawn];

    pub fn as_str(self) -> &'static str {
        match self {
            State::Given => "given",
            State::NotGiven => "not_given",
            State::Withdrawn => "withdrawn",
        }
    }

    pub fn parse(s: &str) -> Option<State> {
        State::ALL.into_iter().find(|x| x.as_str() == s)
    }
}

/// One answer, as it goes into the database or waits in the spool.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Answer {
    pub purpose: String,
    pub given: bool,
    pub wording: String,
    pub lang: String,
    pub subject: String,
    /// When the person sent it.
    #[serde(serialize_with = "exact")]
    pub at: Timestamp,
}

/// With the fraction, which [`Timestamp`]'s own form leaves out: the newest
/// record holds, and a second is long enough to withdraw and sign up again.
fn exact<S: serde::Serializer>(t: &Timestamp, s: S) -> Result<S::Ok, S::Error> {
    s.serialize_str(&t.0.to_rfc3339())
}

/// A stored record.
#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct Record {
    pub id: i64,
    pub subject: String,
    pub purpose: String,
    pub state: String,
    pub wording: Option<String>,
    pub lang: Option<String>,
    pub form: String,
    pub submission_id: Option<i64>,
    pub user_id: Option<i64>,
    pub recorded_by: Option<String>,
    at: Timestamp,
}

impl Record {
    pub fn at(&self) -> String {
        self.at.iso()
    }

    /// The address, for a subject known by one.
    pub fn address(&self) -> Option<&str> {
        Some(self.subject.as_str()).filter(|s| s.contains('@'))
    }
}

/// Whose consent is asked for.
#[derive(Debug, Clone, Copy)]
pub enum Who<'a> {
    /// The person with this address. Ask this way before writing to one.
    Address(&'a str),
    /// The person who last answered while signed in to this account.
    Account(i64),
}

/// A digest of the words of `def`'s consents; `None` if it has none.
pub fn digest(def: &FormDef) -> Option<String> {
    let mut h = Sha256::new();
    let mut any = false;
    for f in &def.fields {
        if let Some(p) = &f.consent {
            any = true;
            for part in [f.name.as_str(), p, &f.label()] {
                h.update((part.len() as u64).to_be_bytes());
                h.update(part.as_bytes());
            }
        }
    }
    any.then(|| {
        h.finalize()
            .iter()
            .take(8)
            .map(|b| format!("{b:02x}"))
            .collect()
    })
}

/// The answers in a validated post of `def`, sent now. The subject is the
/// address in the form's email field (the receipt's or the unique one, if
/// it has several), else the account's.
pub fn answers(
    def: &FormDef,
    data: &Json,
    lang: &str,
    account: Option<(i64, &str)>,
    key: &str,
) -> Vec<Answer> {
    if def.fields.iter().all(|f| f.consent.is_none()) {
        return Vec::new();
    }
    let email = |name: &str| {
        let f = def.field(name).filter(|f| f.kind == Kind::Email)?;
        data.get(&f.name)?.as_str().map(address)
    };
    let named = [
        def.receipt.as_ref().map(|r| r.to_field.as_str()),
        def.unique.as_deref(),
    ];
    let subject = named
        .into_iter()
        .flatten()
        .chain(def.fields.iter().map(|f| f.name.as_str()))
        .filter_map(email)
        .chain(account.map(|(_, a)| address(a)))
        .find(|a| a.contains('@'))
        .unwrap_or_else(|| match account {
            Some((id, _)) => format!("user:{id}"),
            None => format!("post:{key}"),
        });
    let at = Timestamp::now();
    def.fields
        .iter()
        .filter_map(|f| {
            Some(Answer {
                purpose: f.consent.clone()?,
                given: data.get(&f.name).and_then(Json::as_bool) == Some(true),
                wording: f.label(),
                lang: lang.to_string(),
                subject: subject.clone(),
                at,
            })
        })
        .collect()
}

fn address(a: &str) -> String {
    a.trim().to_lowercase()
}

/// Take the consents out of an admin form's definition, for their own
/// column: a node of an older version refuses a definition with a key it
/// doesn't know.
pub fn split(def: &Json) -> (Json, Json) {
    let mut def = def.clone();
    let mut out = Map::new();
    for f in def["fields"].as_array_mut().into_iter().flatten() {
        if let Some(f) = f.as_object_mut()
            && let Some(p) = f.remove("consent")
            && let Some(name) = f.get("name").and_then(Json::as_str)
        {
            out.insert(name.to_string(), p);
        }
    }
    (def, Json::Object(out))
}

/// Undo [`split`].
pub fn join(mut def: Json, consents: &Json) -> Json {
    for f in def["fields"].as_array_mut().into_iter().flatten() {
        let Some(f) = f.as_object_mut() else { continue };
        let purpose = f
            .get("name")
            .and_then(Json::as_str)
            .and_then(|n| consents.get(n))
            .cloned();
        if let Some(p) = purpose {
            f.insert("consent".into(), p);
        }
    }
    def
}

/// The records of a site. For an app: `cx.consents()`.
#[derive(Debug, Clone)]
pub struct Consents {
    db: Db,
}

impl Consents {
    pub fn new(db: Db) -> Consents {
        Consents { db }
    }

    /// Whether `who` consents to `purpose` now. Nobody asked: `false`.
    pub async fn given(&self, purpose: &str, who: Who<'_>) -> Result<bool> {
        let state: Option<String> = match who {
            Who::Address(a) => {
                sql::NOW
                    .bind(purpose)
                    .bind(address(a))
                    .scalar_opt(&self.db)
                    .await?
            }
            Who::Account(id) => {
                sql::NOW_OF_ACCOUNT
                    .bind(purpose)
                    .bind(id)
                    .scalar_opt(&self.db)
                    .await?
            }
        };
        Ok(state.as_deref() == Some(State::Given.as_str()))
    }

    /// What holds now, one record per subject and purpose, newest first.
    /// `before`: only records below this number.
    pub async fn list(
        &self,
        purpose: Option<&str>,
        state: Option<State>,
        before: Option<i64>,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<Record>> {
        Ok(sql::LIST
            .bind(purpose)
            .bind(state.map(State::as_str))
            .bind(before)
            .bind(limit)
            .bind(offset)
            .fetch_all(&self.db)
            .await?)
    }

    pub async fn count(&self, purpose: Option<&str>, state: Option<State>) -> Result<i64> {
        Ok(sql::COUNT
            .bind(purpose)
            .bind(state.map(State::as_str))
            .scalar(&self.db)
            .await?)
    }

    /// The purposes there are records of.
    pub async fn purposes(&self) -> Result<Vec<String>> {
        Ok(sql::PURPOSES.q().scalars(&self.db).await?)
    }

    pub async fn get(&self, id: i64) -> Result<Option<Record>> {
        Ok(sql::GET.bind(id).fetch_optional(&self.db).await?)
    }

    /// Everything recorded about a record's subject and purpose that
    /// counts, what holds now first.
    pub async fn history(&self, r: &Record) -> Result<Vec<Record>> {
        Ok(sql::HISTORY
            .bind(r.purpose.as_str())
            .bind(r.subject.as_str())
            .fetch_all(&self.db)
            .await?)
    }

    /// What holds now for the person with this account and, if it is
    /// known to be theirs, this address.
    pub async fn of_person(&self, account: i64, address: Option<&str>) -> Result<Vec<Record>> {
        Ok(sql::OF_PERSON
            .bind(account)
            .bind(address.map(self::address))
            .fetch_all(&self.db)
            .await?)
    }

    /// Record that the subject of record `id` withdrew, as `actor` was
    /// told. `false`: there is no consent to withdraw.
    pub async fn withdraw(&self, id: i64, actor: &Actor) -> Result<bool> {
        let Some(r) = self.get(id).await? else {
            return Ok(false);
        };
        let by = actor.name.as_deref().unwrap_or(actor.kind.as_str());
        self.add_withdrawals(vec![r], by, actor).await
    }

    /// Record that a person withdrew `purpose` themselves, for every
    /// address they gave it with.
    pub async fn withdraw_own(
        &self,
        account: i64,
        address: Option<&str>,
        purpose: &str,
        actor: &Actor,
    ) -> Result<bool> {
        let mut mine = self.of_person(account, address).await?;
        mine.retain(|r| r.purpose == purpose);
        for r in &mut mine {
            r.user_id = Some(account);
        }
        self.add_withdrawals(mine, "self", actor).await
    }

    async fn add_withdrawals(&self, of: Vec<Record>, by: &str, actor: &Actor) -> Result<bool> {
        let mut tx = self.db.begin().await?;
        let mut any = false;
        for r in of {
            let id: Option<i64> = sql::WITHDRAW
                .bind(r.purpose.as_str())
                .bind(r.subject.as_str())
                .bind(r.user_id)
                .bind(by)
                .bind(Timestamp::now())
                .scalar_opt(&mut tx)
                .await?;
            let Some(id) = id else { continue };
            any = true;
            // The record's number only: the audit log outlives an erasure.
            let mut changes = Map::new();
            changes.insert("purpose".into(), r.purpose.into());
            audit::write_operator(
                &mut tx,
                actor,
                "consent.withdraw",
                "consent",
                &id.to_string(),
                changes,
                None,
            )
            .await?;
        }
        tx.commit().await?;
        Ok(any)
    }
}

/// Whether a stamp's digest is the one of the words shown now.
pub(crate) fn same_words(def: &FormDef, stamped: Option<&str>) -> bool {
    match (digest(def), stamped) {
        (None, _) => true,
        (Some(now), Some(then)) => secret::same(&now, then),
        (Some(_), None) => false,
    }
}

/// The records' statements (see `engine_db::sql`). A record counts unless
/// its post waits for a moderator or was rejected.
pub mod sql {
    engine_db::statements! {
        NOW = "SELECT c.state FROM engine_consents c
            LEFT JOIN engine_form_submissions s ON s.id = c.submission_id
            WHERE c.purpose = $1 AND c.subject = $2 AND (s.id IS NULL OR s.status = 'published')
            ORDER BY c.at DESC, c.id DESC LIMIT 1";
        // By the subject of the account's newest record: what was recorded
        // for the address without the account counts too.
        NOW_OF_ACCOUNT = "SELECT c.state FROM engine_consents c
            LEFT JOIN engine_form_submissions s ON s.id = c.submission_id
            WHERE c.purpose = $1 AND (s.id IS NULL OR s.status = 'published')
              AND c.subject = (SELECT o.subject FROM engine_consents o
                LEFT JOIN engine_form_submissions p ON p.id = o.submission_id
                WHERE o.user_id = $2 AND o.purpose = $1 AND (p.id IS NULL OR p.status = 'published')
                ORDER BY o.at DESC, o.id DESC LIMIT 1)
            ORDER BY c.at DESC, c.id DESC LIMIT 1";
        LIST = "SELECT c.id, c.subject, c.purpose, c.state, c.wording, c.lang, c.form,
                c.submission_id, c.user_id, c.recorded_by, c.at
            FROM engine_consents c
            LEFT JOIN engine_form_submissions s ON s.id = c.submission_id
            WHERE (CAST($1 AS TEXT) IS NULL OR c.purpose = $1)
              AND (CAST($2 AS TEXT) IS NULL OR c.state = $2)
              AND (CAST($3 AS BIGINT) IS NULL OR c.id < $3)
              AND (s.id IS NULL OR s.status = 'published')
              AND NOT EXISTS (SELECT 1 FROM engine_consents n
                LEFT JOIN engine_form_submissions m ON m.id = n.submission_id
                WHERE n.subject = c.subject AND n.purpose = c.purpose AND (n.at, n.id) > (c.at, c.id)
                  AND (m.id IS NULL OR m.status = 'published'))
            ORDER BY c.id DESC LIMIT $4 OFFSET $5";
        COUNT = "SELECT count(*) FROM engine_consents c
            LEFT JOIN engine_form_submissions s ON s.id = c.submission_id
            WHERE (CAST($1 AS TEXT) IS NULL OR c.purpose = $1)
              AND (CAST($2 AS TEXT) IS NULL OR c.state = $2)
              AND (s.id IS NULL OR s.status = 'published')
              AND NOT EXISTS (SELECT 1 FROM engine_consents n
                LEFT JOIN engine_form_submissions m ON m.id = n.submission_id
                WHERE n.subject = c.subject AND n.purpose = c.purpose AND (n.at, n.id) > (c.at, c.id)
                  AND (m.id IS NULL OR m.status = 'published'))";
        // One index seek per purpose, however many records there are.
        PURPOSES = "WITH RECURSIVE p AS (
                (SELECT purpose FROM engine_consents ORDER BY purpose LIMIT 1)
                UNION ALL
                SELECT (SELECT c.purpose FROM engine_consents c WHERE c.purpose > p.purpose
                    ORDER BY c.purpose LIMIT 1) FROM p WHERE p.purpose IS NOT NULL)
            SELECT purpose FROM p WHERE purpose IS NOT NULL";
        GET = "SELECT id, subject, purpose, state, wording, lang, form, submission_id, user_id,
                recorded_by, at
            FROM engine_consents WHERE id = $1";
        HISTORY = "SELECT c.id, c.subject, c.purpose, c.state, c.wording, c.lang, c.form,
                c.submission_id, c.user_id, c.recorded_by, c.at
            FROM engine_consents c
            LEFT JOIN engine_form_submissions s ON s.id = c.submission_id
            WHERE c.purpose = $1 AND c.subject = $2 AND (s.id IS NULL OR s.status = 'published')
            ORDER BY c.at DESC, c.id DESC LIMIT 200";
        // An address somebody typed once isn't theirs: what its owner
        // answered since is not shown to them.
        OF_PERSON = "SELECT * FROM (SELECT DISTINCT ON (c.purpose, c.subject)
                c.id, c.subject, c.purpose, c.state, c.wording, c.lang, c.form,
                c.submission_id, c.user_id, c.recorded_by, c.at
            FROM engine_consents c
            LEFT JOIN engine_form_submissions s ON s.id = c.submission_id
            WHERE c.subject IN (SELECT subject FROM engine_consents WHERE user_id = $1
                                UNION SELECT $2)
              AND (s.id IS NULL OR s.status = 'published')
            ORDER BY c.purpose, c.subject, c.at DESC, c.id DESC) r
            WHERE r.user_id = $1 OR r.subject = $2 ORDER BY r.purpose, r.subject";
        // Copies the consent in force, if there is one.
        WITHDRAW = "INSERT INTO engine_consents
                (subject, purpose, state, form, submission_id, user_id, recorded_by, at)
            SELECT c.subject, c.purpose, 'withdrawn', c.form, c.submission_id,
                coalesce($3, c.user_id), $4, $5
            FROM (SELECT c.* FROM engine_consents c
                LEFT JOIN engine_form_submissions s ON s.id = c.submission_id
                WHERE c.purpose = $1 AND c.subject = $2
                  AND (s.id IS NULL OR s.status = 'published')
                ORDER BY c.at DESC, c.id DESC LIMIT 1) c
            WHERE c.state = 'given'
            RETURNING id";
    }
}
