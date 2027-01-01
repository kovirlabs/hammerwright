//! Export and erasure of what is held about one person (spec v1.3,
//! "Privacy tooling"; docs: "Privacy"). What there is and what becomes of
//! it is in the crates' registers ([`engine_db::privacy`]); this runs them
//! over both databases.
//!
//! An erasure goes in steps, each its own transaction (none covers both
//! databases), and every step can be repeated: the list of erased people
//! first, then the account is blocked, then the rows, and the account last,
//! since the rest is found by it. One that stopped half way is run again
//! from the start and finishes. Deleting the account deletes its data key
//! and leaves the notice (`engine_outbox`) that makes the site's database
//! run every `engine_user_ref`.

use std::collections::HashSet;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use anyhow::{Context, Result, bail, ensure};
use engine_db::privacy::{Erase, Part, Personal};
use engine_db::scope::Scope;
use engine_db::sql::query;
use engine_db::{Db, Timestamp, Tx};
use engine_lifecycle::addressindex::Index;
use engine_lifecycle::audit::Queued;
use engine_lifecycle::{Actor, userkeys};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value as Json, json};

use crate::{Auth, normalize_email};

/// An export can be downloaded for this long, then it is deleted; a check
/// is shown for as long.
pub const KEEP_HOURS: i64 = 24;
/// What an erasure did is shown for this long.
const KEEP_ERASURE_DAYS: i64 = 30;
/// Exports a person may ask for in [`KEEP_HOURS`].
const OWN_EXPORTS: i64 = 3;
/// Rows of one table in an export; the report says when there were more.
const MAX_ROWS: i64 = 50_000;

pub type BoxFuture<T> = Pin<Box<dyn Future<Output = T> + Send>>;
/// Queues the job that does the request (the server sets it: this crate
/// has no job queue).
pub type Queue = Arc<dyn Fn(i64) -> BoxFuture<Result<()>> + Send + Sync>;
/// Keeps an entry of the list of erased people outside the database.
pub type Keep = Arc<dyn Fn(Erased) -> BoxFuture<Result<()>> + Send + Sync>;

/// A consent of a signed-in person, for their page.
#[derive(Debug, Clone, Serialize)]
pub struct OwnConsent {
    pub purpose: String,
    /// The address it was given with, if there is one.
    pub address: Option<String>,
    /// `given`, `not_given` or `withdrawn`.
    pub state: String,
    pub wording: Option<String>,
    pub lang: Option<String>,
    pub at: String,
}

/// Where the consent records are (the `forms` feature; the server sets it:
/// this crate has no forms). `address`: only one confirmed to be theirs.
pub trait OwnConsents: Send + Sync {
    fn list(&self, account: i64, address: Option<String>) -> BoxFuture<Result<Vec<OwnConsent>>>;
    /// Record that they withdrew; `false`: nothing to withdraw.
    fn withdraw(
        &self,
        account: i64,
        address: Option<String>,
        purpose: String,
        actor: Actor,
    ) -> BoxFuture<Result<bool>>;
}

pub mod sql {
    engine_db::statements! {
        INSERT = "INSERT INTO engine_privacy_requests
            (kind, account_id, address, sealed_with, asked_by, own, expires_at)
            VALUES ($1, $2, $3, $4, $5, $6, $7) RETURNING id";
        GET = "SELECT id, kind, status, account_id, address, sealed_with, asked_by, own, report,
                file IS NOT NULL AS has_file, created_at, finished_at, expires_at
            FROM engine_privacy_requests WHERE id = $1 AND expires_at > $2";
        LIST = "SELECT id, kind, status, account_id, address, sealed_with, asked_by, own, report,
                file IS NOT NULL AS has_file, created_at, finished_at, expires_at
            FROM engine_privacy_requests WHERE expires_at > $1 ORDER BY id DESC LIMIT 100";
        OWN = "SELECT id, kind, status, account_id, address, sealed_with, asked_by, own, report,
                file IS NOT NULL AS has_file, created_at, finished_at, expires_at
            FROM engine_privacy_requests
            WHERE account_id = $1 AND own AND expires_at > $2 ORDER BY id DESC";
        // Serialises one person's asking, so the limit holds.
        LOCK_OWN = "SELECT pg_advisory_xact_lock(hashtextextended('engine_privacy_own', $1))";
        COUNT_OWN = "SELECT count(*) FROM engine_privacy_requests
            WHERE account_id = $1 AND own AND expires_at > $2";
        START = "UPDATE engine_privacy_requests SET status = 'running'
            WHERE id = $1 AND status IN ('queued', 'running', 'failed') AND expires_at > $2";
        PLAN = "UPDATE engine_privacy_requests SET report = $2 WHERE id = $1 AND report IS NULL";
        FINISH = "UPDATE engine_privacy_requests
            SET status = $2, report = $3, file = $4, file_sealed_with = $5, finished_at = $6,
                address = CASE WHEN kind = 'erase' AND $2 = 'done' THEN NULL ELSE address END
            WHERE id = $1";
        FAIL = "UPDATE engine_privacy_requests SET status = 'failed' WHERE id = $1";
        FILE = "SELECT file, file_sealed_with FROM engine_privacy_requests
            WHERE id = $1 AND file IS NOT NULL AND expires_at > $2";
        PRUNE = "DELETE FROM engine_privacy_requests WHERE expires_at <= $1";
        LIST_ERASED = "SELECT key, account_id, hashes, erased_at FROM engine_erased
            ORDER BY erased_at, key";
        ADD_ERASED = "INSERT INTO engine_erased (key, account_id, hashes, erased_at)
            VALUES ($1, $2, $3, $4) ON CONFLICT (key) DO NOTHING";
        SET_PERSON = "SELECT set_config('hammerwright.person', $1, true)";
        BLOCK = "UPDATE engine_users SET active = false, version = version + 1, updated_at = $2
            WHERE id = $1 AND active";
        // Every deletion waits for the one before it: two can't each find
        // the other's administrator still there.
        LOCK_USERS = "SELECT pg_advisory_xact_lock(hashtextextended('engine_privacy_erase', 0))";
        DELETE_ACCOUNT = "DELETE FROM engine_users WHERE id = $1";
        CREATED = "SELECT created_at FROM engine_users WHERE id = $1";
        BY_HASH = "SELECT user_id FROM engine_user_index WHERE hash = ANY($1) LIMIT 1";
    }
}

/// This module's own tables.
pub(crate) const PART: Part = Part {
    personal: &[
        Personal {
            table: "engine_privacy_requests",
            what: "Exports and checks made for this person",
            find: "t.account_id = $1 AND t.kind <> 'erase'",
            export: "t.kind, t.own, t.created_at",
            erase: Erase::Delete,
            ..Personal::SITE
        },
        Personal {
            table: "engine_privacy_requests",
            what: "Exports and erasures this person asked for others",
            find: "t.asked_by = $1 AND t.account_id IS DISTINCT FROM $1",
            erase: Erase::UnlinkWithAccount,
            why: "Not in the export: they are about others.",
            ..Personal::SITE
        },
        Personal {
            table: "engine_erased",
            what: "The list of erased people",
            find: "t.account_id = $1",
            erase: Erase::Keep,
            why: "Kept: the account's number and a keyed hash of the address, never the address. \
                  With them the erasure is done again after a backup is restored.",
            ..Personal::SITE
        },
    ],
    none: &[],
};

/// Whom a request is about.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Person {
    pub account: Option<i64>,
    /// In lower case.
    pub addresses: Vec<String>,
    /// Only what was there at this time (an erasure applied again).
    pub before: Option<Timestamp>,
}

/// One line of a report.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Line {
    pub table: String,
    pub what: String,
    /// `delete`, `unlink` or `keep`.
    pub action: String,
    /// Rows this happens to.
    pub rows: i64,
    /// Rows a legal hold keeps as they are.
    #[serde(default)]
    pub held: i64,
    pub why: String,
}

/// What an erasure would do, or did.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Report {
    pub lines: Vec<Line>,
    /// Why it can't be done now.
    #[serde(default)]
    pub stops: Vec<String>,
    /// Tables of the databases no register knows (an app's own).
    #[serde(default)]
    pub unregistered: Vec<String>,
}

/// An entry of the list of erased people.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Erased {
    pub key: String,
    pub account_id: Option<i64>,
    pub hashes: Vec<KeyedHash>,
    pub erased_at: Timestamp,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct KeyedHash {
    /// The index key's fingerprint.
    pub key: String,
    pub hash: String,
}

/// A request as stored.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Request {
    pub id: i64,
    pub kind: String,
    pub status: String,
    pub account_id: Option<i64>,
    address: Option<String>,
    sealed_with: Option<i64>,
    pub asked_by: Option<i64>,
    pub own: bool,
    report: Option<Json>,
    pub has_file: bool,
    pub created_at: Timestamp,
    pub finished_at: Option<Timestamp>,
    pub expires_at: Timestamp,
}

impl Request {
    pub fn report(&self) -> Option<Report> {
        serde_json::from_value(self.report.clone()?).ok()
    }
}

/// What applying the list of erased people again did.
#[derive(Debug, Default)]
pub struct Reapplied {
    /// Accounts and addresses that were back, and erased again.
    pub erased: usize,
    /// Entries whose address can't be looked for: their key isn't here.
    pub unknown_key: usize,
    /// Entries that could not be done, and why.
    pub failed: Vec<String>,
}

/// The table part of a statement about `person`'s rows of `p`.
fn matching(p: &Personal) -> String {
    let mut s = format!("{} t WHERE ({})", p.table, p.find);
    if !p.at.is_empty() {
        s += &format!(" AND ($4::timestamptz IS NULL OR t.{} < $4)", p.at);
    }
    s
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex(s: &str) -> Option<Vec<u8>> {
    if !s.is_ascii() || !s.len().is_multiple_of(2) {
        return None;
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok())
        .collect()
}

fn address_of(id: i64) -> String {
    format!("engine_privacy_requests.address:{id}")
}

fn file_of(id: i64) -> String {
    format!("engine_privacy_requests.file:{id}")
}

impl Auth {
    fn of(&self, p: &Personal) -> &Db {
        if p.users { self.db() } else { self.site() }
    }

    /// A transaction that sees `person`'s rows under row security too.
    async fn as_person(&self, db: &Db, person: &Person, index: &Index) -> Result<Tx> {
        let mut tx = match person.account {
            Some(id) => db.begin_scoped(Scope::user(id)).await?,
            None => db.begin().await?,
        };
        let mut keys = person.addresses.clone();
        for a in &person.addresses {
            keys.extend(index.hashes(a).iter().map(|h| hex(h)));
        }
        sql::SET_PERSON
            .bind(keys.join("\n"))
            .execute(&mut tx)
            .await?;
        Ok(tx)
    }

    /// The tables that are there: a feature's migrations may be pending.
    async fn there(&self, p: &Personal) -> Result<bool> {
        Ok(query("SELECT to_regclass('public.' || $1) IS NOT NULL")
            .bind(p.table)
            .scalar(self.of(p))
            .await?)
    }

    /// Run `text` with the person's `$1` to `$4` bound.
    fn about<'a>(text: String, person: &Person, index: &Index) -> engine_db::sql::Query<'a> {
        let hashes: Vec<Vec<u8>> = person
            .addresses
            .iter()
            .flat_map(|a| index.hashes(a))
            .collect();
        query(text)
            .bind(person.account)
            .bind(person.addresses.clone())
            .bind(hashes)
            .bind(person.before)
    }

    /// The person with the account `id`.
    pub async fn person(&self, id: i64) -> Result<Option<Person>> {
        let Some(u) = self.user(id).await? else {
            return Ok(None);
        };
        Ok(Some(Person {
            account: Some(id),
            addresses: vec![normalize_email(u.address()?)],
            before: None,
        }))
    }

    /// The person with this address, with an account or not.
    pub async fn person_by_address(&self, address: &str) -> Result<Person> {
        let address = normalize_email(address);
        ensure!(crate::valid_email(&address), "not a valid email address");
        let account = self.user_by_email(&address).await?.map(|u| u.id);
        Ok(Person {
            account,
            addresses: vec![address],
            before: None,
        })
    }

    /// Why the account can't be deleted, asked in the deleting transaction
    /// too: its row is gone there.
    async fn last_admin(&self, tx: &mut Tx, id: i64) -> Result<Option<&'static str>> {
        #[cfg(feature = "roles")]
        {
            let count = "SELECT count(*) FROM engine_users u JOIN engine_user_roles r
                ON r.user_id = u.id WHERE r.role = 'super_admin' AND u.id";
            let is: i64 = query(format!("{count} = $1"))
                .bind(id)
                .scalar(&mut *tx)
                .await?;
            let others: i64 = query(format!("{count} <> $1 AND u.active"))
                .bind(id)
                .scalar(&mut *tx)
                .await?;
            if is > 0 && others == 0 {
                return Ok(Some(
                    "This is the site's last super-administrator: give somebody else the role first.",
                ));
            }
            // An older site may have administrators only.
            if crate::roles::active_admin_count(&mut *tx).await? > 0 {
                let left: i64 = query(
                    "SELECT count(*) FROM engine_users u JOIN engine_user_roles r ON r.user_id = u.id
                     JOIN engine_roles g ON g.name = r.role
                     WHERE u.active AND g.is_admin AND u.id <> $1",
                )
                .bind(id)
                .scalar(&mut *tx)
                .await?;
                if left == 0 {
                    return Ok(Some(
                        "This is the site's last administrator: give somebody else the role first.",
                    ));
                }
            }
        }
        #[cfg(not(feature = "roles"))]
        {
            let left: i64 = query("SELECT count(*) FROM engine_users WHERE active AND id <> $1")
                .bind(id)
                .scalar(&mut *tx)
                .await?;
            if left == 0 {
                return Ok(Some("This is the site's last account."));
            }
        }
        Ok(None)
    }

    /// Organisations that would be left without an owner.
    #[cfg(feature = "organisations")]
    async fn ownerless(&self, id: i64) -> Result<bool> {
        let mut tx = self.db().begin_scoped(Scope::user(id)).await?;
        let owned: Vec<i64> =
            query("SELECT org_id FROM engine_org_members WHERE user_id = $1 AND role = 'owner'")
                .bind(id)
                .scalars(&mut tx)
                .await?;
        for org in owned {
            tx.set_org(org).await?;
            let (owners, others): (i64, i64) = query(
                "SELECT count(*) FILTER (WHERE role = 'owner'), count(*) FROM engine_org_members
                 WHERE org_id = $1 AND user_id <> $2",
            )
            .bind(org)
            .bind(id)
            .fetch_one(&mut tx)
            .await?;
            if owners == 0 && others > 0 {
                return Ok(true);
            }
        }
        Ok(false)
    }

    async fn count(&self, p: &Personal, person: &Person, index: &Index) -> Result<(i64, i64)> {
        let held = if p.held.is_empty() { "false" } else { p.held };
        let text = format!(
            "SELECT count(*) FILTER (WHERE NOT k), count(*) FILTER (WHERE k)
             FROM (SELECT {held} AS k FROM {}) r",
            matching(p)
        );
        let mut tx = self.as_person(self.of(p), person, index).await?;
        Self::about(text, person, index)
            .fetch_one(&mut tx)
            .await
            .with_context(|| format!("counting {} ({})", p.table, p.what))
    }

    /// What erasing `person` would do. Changes nothing.
    pub async fn erasure_plan(&self, parts: &[Part], person: &Person) -> Result<Report> {
        let index = self.index().await?;
        let mut r = Report::default();
        for p in parts.iter().flat_map(|p| p.personal) {
            if !self.there(p).await? {
                continue;
            }
            let (rows, held) = self.count(p, person, &index).await?;
            if rows + held > 0 {
                r.lines.push(Line {
                    table: p.table.into(),
                    what: p.what.into(),
                    action: p.erase.word().into(),
                    rows,
                    held,
                    why: p.why.into(),
                });
            }
            if let Some((find, first)) = p.stop {
                let text = format!("SELECT count(*) FROM {} t WHERE {find}", p.table);
                let mut tx = self.as_person(self.of(p), person, &index).await?;
                let n: i64 = Self::about(text, person, &index).scalar(&mut tx).await?;
                if n > 0 {
                    r.stops.push(first.into());
                }
            }
        }
        if let Some(id) = person.account {
            let mut tx = self.db().begin().await?;
            if let Some(why) = self.last_admin(&mut tx, id).await? {
                r.stops.push(why.into());
            }
            drop(tx);
            #[cfg(feature = "organisations")]
            if self.ownerless(id).await? {
                r.stops.push(
                    "An organisation would be left without an owner: hand it over first.".into(),
                );
            }
        }
        r.unregistered = self.unregistered(parts).await?;
        Ok(r)
    }

    /// Tables of either database that no register knows.
    pub async fn unregistered(&self, parts: &[Part]) -> Result<Vec<String>> {
        let mut all = engine_db::privacy::unregistered(self.site(), parts).await?;
        all.extend(engine_db::privacy::unregistered(self.db(), parts).await?);
        all.sort();
        all.dedup();
        Ok(all)
    }

    /// What is held about `person`, as (file name, what it is, rows), and
    /// the notes on what is left out.
    pub async fn personal_export(&self, parts: &[Part], person: &Person) -> Result<Vec<Exported>> {
        let index = self.index().await?;
        let mut out: Vec<Exported> = Vec::new();
        for p in parts.iter().flat_map(|p| p.personal) {
            if !self.there(p).await? {
                continue;
            }
            if p.export.is_empty() {
                let (rows, held) = self.count(p, person, &index).await?;
                if rows + held > 0 {
                    out.push(Exported::new(p, String::new(), Vec::new(), rows + held));
                }
                continue;
            }
            let text = format!(
                "SELECT to_jsonb(r) FROM (SELECT {} FROM {} LIMIT {}) r",
                p.export,
                matching(p),
                MAX_ROWS + 1
            );
            let mut tx = self.as_person(self.of(p), person, &index).await?;
            let mut rows: Vec<Json> = Self::about(text, person, &index)
                .scalars(&mut tx)
                .await
                .with_context(|| format!("exporting {} ({})", p.table, p.what))?;
            drop(tx);
            if rows.is_empty() {
                continue;
            }
            let total = rows.len() as i64;
            rows.truncate(MAX_ROWS as usize);
            if let Some(id) = person.account.filter(|_| p.users) {
                self.open_sealed(p.table, id, &mut rows).await?;
            }
            let short = p.table.trim_start_matches("engine_").replace('_', "-");
            let taken = |n: &str| out.iter().any(|e| e.file == n);
            let mut file = format!("{short}.json");
            let mut i = 2;
            while taken(&file) {
                file = format!("{short}-{i}.json");
                i += 1;
            }
            out.push(Exported::new(p, file, rows, total));
        }
        Ok(out)
    }

    /// Open what is sealed with the account's data key, in place; and the
    /// account's own address and name, which are stored apart.
    async fn open_sealed(&self, table: &str, id: i64, rows: &mut [Json]) -> Result<()> {
        if table == "engine_users" {
            let u = self.user(id).await?.context("the account is gone")?;
            for r in rows.iter_mut().filter_map(Json::as_object_mut) {
                r.insert("email".into(), u.address()?.into());
                r.insert("name".into(), u.name.as_str().into());
            }
            return Ok(());
        }
        for c in userkeys::COLUMNS.iter().filter(|c| c.table == table) {
            for r in rows.iter_mut().filter_map(Json::as_object_mut) {
                let Some(v) = r.get(c.column).and_then(Json::as_str) else {
                    continue;
                };
                let open = self.user_keys().open(id, &[(*c, v)]).await?;
                r.insert(c.column.into(), open.into_iter().next().into());
            }
        }
        Ok(())
    }

    /// The entry of the list of erased people for `person`, new.
    async fn erased_entry(&self, person: &Person, key: String) -> Result<Erased> {
        let index = self.index().await?;
        let hashes = person
            .addresses
            .iter()
            .flat_map(|a| {
                index.keys.iter().map(|k| KeyedHash {
                    key: k.fingerprint(),
                    hash: hex(&k.hash(a)),
                })
            })
            .collect();
        Ok(Erased {
            key,
            account_id: person.account,
            hashes,
            erased_at: Timestamp::now(),
        })
    }

    async fn add_erased(&self, e: &Erased) -> Result<()> {
        sql::ADD_ERASED
            .bind(e.key.as_str())
            .bind(e.account_id)
            .bind(serde_json::to_value(&e.hashes)?)
            .bind(e.erased_at)
            .execute(self.site())
            .await?;
        Ok(())
    }

    /// The list of erased people.
    pub async fn erased(&self) -> Result<Vec<Erased>> {
        let rows: Vec<(String, Option<i64>, Json, Timestamp)> =
            sql::LIST_ERASED.q().fetch_all(self.site()).await?;
        rows.into_iter()
            .map(|(key, account_id, hashes, erased_at)| {
                Ok(Erased {
                    key,
                    account_id,
                    hashes: serde_json::from_value(hashes)?,
                    erased_at,
                })
            })
            .collect()
    }

    /// Erase `person`, whatever stops the plan names (the caller asked).
    /// Harmless to repeat, also after it stopped half way.
    /// `plan` is what was found before the first run.
    async fn erase(
        &self,
        parts: &[Part],
        person: &Person,
        plan: &Report,
        actor: &Actor,
    ) -> Result<()> {
        let mut counts = Map::new();
        for p in parts.iter().flat_map(|p| p.personal) {
            let found = plan
                .lines
                .iter()
                .find(|l| l.table == p.table && l.what == p.what && l.rows > 0);
            if let Some(l) = found.filter(|_| !p.audit_count.is_empty()) {
                counts.insert(p.audit_count.into(), l.rows.into());
            }
        }
        // No new rows while the old ones go.
        if let Some(id) = person.account {
            let mut tx = self.db().begin().await?;
            sql::LOCK_USERS.q().execute(&mut tx).await?;
            if let Some(why) = self.last_admin(&mut tx, id).await? {
                bail!("{why}");
            }
            sql::BLOCK
                .bind(id)
                .bind(Timestamp::now())
                .execute(&mut tx)
                .await?;
            crate::sql::DELETE_SESSIONS_OF
                .bind(id)
                .execute(&mut tx)
                .await?;
            crate::tokens::revoke(&mut tx, id, crate::tokens::Held::Everything).await?;
            tx.commit().await?;
        }
        let index = self.index().await?;
        for p in parts.iter().flat_map(|p| p.personal) {
            let start = match p.erase {
                Erase::Delete => format!("DELETE FROM {} t", p.table),
                Erase::Unlink(set) => format!("UPDATE {} t SET {set}", p.table),
                _ => continue,
            };
            if !self.there(p).await? {
                continue;
            }
            // `matching` starts with the table's name.
            let whole = matching(p);
            let (_, cond) = whole.split_once(" WHERE ").expect("it has a WHERE");
            let mut text = format!("{start} WHERE {cond}");
            if !p.held.is_empty() {
                text += &format!(" AND NOT {}", p.held);
            }
            let mut tx = self.as_person(self.of(p), person, &index).await?;
            Self::about(text, person, &index)
                .execute(&mut tx)
                .await
                .with_context(|| format!("erasing {} ({})", p.table, p.what))?;
            tx.commit().await?;
        }
        let Some(id) = person.account else {
            engine_lifecycle::audit::record_operator(
                self.site(),
                actor,
                "privacy.erase",
                "person",
                "",
                counts,
                Some("erased what was held about an address without an account"),
                None,
            )
            .await?;
            return Ok(());
        };
        let mut tx = self.db().begin().await?;
        sql::LOCK_USERS.q().execute(&mut tx).await?;
        if let Some(why) = self.last_admin(&mut tx, id).await? {
            bail!("{why}");
        }
        if sql::DELETE_ACCOUNT.bind(id).execute(&mut tx).await? > 0 {
            // The number only: no address.
            let entry = Queued::operator(
                actor,
                "privacy.erase",
                "user",
                &id.to_string(),
                counts,
                Some("erased the account and what was held about its owner"),
            );
            crate::outbox::audit(&mut tx, &entry).await?;
        }
        tx.commit().await?;
        // The site's part. If it fails the notice waits for the next relay.
        self.relay_outbox().await?;
        Ok(())
    }

    /// Whether somebody can ask for an export here, and how it is queued.
    pub fn set_export_queue(&self, q: Queue) {
        let _ = self.inner.exports.set(q);
    }

    /// Lets people see and withdraw their consents on their account page.
    pub fn set_consents(&self, c: Arc<dyn OwnConsents>) {
        let _ = self.inner.consents.set(c);
    }

    pub(crate) fn consents(&self) -> Option<&Arc<dyn OwnConsents>> {
        self.inner.consents.get()
    }

    pub(crate) fn export_queue(&self) -> Option<&Queue> {
        self.inner.exports.get()
    }

    /// Store a request; the caller queues the job. `None`: the person
    /// asked for their own data too often.
    pub async fn privacy_ask(
        &self,
        kind: &str,
        person: &Person,
        asked_by: Option<i64>,
        own: bool,
        actor: &Actor,
    ) -> Result<Option<i64>> {
        let now = Timestamp::now();
        let expires = match kind {
            "erase" => now.plus_minutes(KEEP_ERASURE_DAYS * 24 * 60),
            _ => now.plus_minutes(KEEP_HOURS * 60),
        };
        let mut tx = self.site().begin().await?;
        if own {
            sql::LOCK_OWN.bind(person.account).execute(&mut tx).await?;
            let n: i64 = sql::COUNT_OWN
                .bind(person.account)
                .bind(now)
                .scalar(&mut tx)
                .await?;
            if n >= OWN_EXPORTS {
                return Ok(None);
            }
        }
        let id: i64 = sql::INSERT
            .bind(kind)
            .bind(person.account)
            .bind(None::<String>)
            .bind(None::<i64>)
            .bind(asked_by)
            .bind(own)
            .bind(expires)
            .scalar(&mut tx)
            .await?;
        // An address without an account, and that of an account about to
        // go: a second run has nowhere else to find it.
        let address = person.addresses.first();
        if let Some(a) = address.filter(|_| person.account.is_none() || kind == "erase") {
            let index = self.index().await?;
            let (stored, with) = match index.keys.first() {
                Some(k) => (k.seal(&address_of(id), a)?, Some(k.id)),
                None => (a.clone(), None),
            };
            query(
                "UPDATE engine_privacy_requests SET address = $2, sealed_with = $3 WHERE id = $1",
            )
            .bind(id)
            .bind(stored)
            .bind(with)
            .execute(&mut tx)
            .await?;
        }
        engine_lifecycle::audit::write_operator(
            &mut tx,
            actor,
            &format!("privacy.ask-{kind}"),
            if person.account.is_some() {
                "user"
            } else {
                "person"
            },
            &person.account.map(|i| i.to_string()).unwrap_or_default(),
            Map::new(),
            None,
        )
        .await?;
        tx.commit().await?;
        Ok(Some(id))
    }

    /// Whom a stored request is about.
    pub async fn privacy_person(&self, r: &Request) -> Result<Person> {
        let addresses = match (&r.address, r.sealed_with) {
            (Some(a), None) => vec![a.clone()],
            (Some(a), Some(k)) => {
                let index = self.index().await?;
                let key = index.key(k).context("the address's key is gone")?;
                vec![key.open(&address_of(r.id), a)?]
            }
            (None, _) => match r.account_id {
                Some(id) => return self.person(id).await?.context("the account is gone"),
                None => bail!("the request names nobody"),
            },
        };
        Ok(Person {
            account: r.account_id,
            addresses,
            before: None,
        })
    }

    pub async fn privacy_request(&self, id: i64) -> Result<Option<Request>> {
        Ok(sql::GET
            .bind(id)
            .bind(Timestamp::now())
            .fetch_optional(self.site())
            .await?)
    }

    /// The requests still kept, newest first.
    pub async fn privacy_requests(&self) -> Result<Vec<Request>> {
        Ok(sql::LIST
            .bind(Timestamp::now())
            .fetch_all(self.site())
            .await?)
    }

    /// The exports the account asked for itself.
    pub async fn own_exports(&self, id: i64) -> Result<Vec<Request>> {
        Ok(sql::OWN
            .bind(id)
            .bind(Timestamp::now())
            .fetch_all(self.site())
            .await?)
    }

    /// The export's zip, while it is kept.
    pub async fn privacy_file(&self, id: i64) -> Result<Option<Vec<u8>>> {
        let row: Option<(Vec<u8>, Option<i64>)> = sql::FILE
            .bind(id)
            .bind(Timestamp::now())
            .fetch_optional(self.site())
            .await?;
        let Some((file, with)) = row else {
            return Ok(None);
        };
        let Some(k) = with else {
            return Ok(Some(file));
        };
        let index = self.index().await?;
        let key = index.key(k).context("the export's key is gone")?;
        key.open_file(&file_of(id), &file).map(Some)
    }

    /// Delete exports, checks and reports whose time is up.
    pub async fn privacy_prune(&self) -> Result<u64> {
        Ok(sql::PRUNE
            .bind(Timestamp::now())
            .execute(self.site())
            .await?)
    }

    async fn finish(
        &self,
        id: i64,
        status: &str,
        report: Option<&Report>,
        file: Option<Vec<u8>>,
    ) -> Result<()> {
        let index = self.index().await?;
        let (file, with) = match (file, index.keys.first()) {
            (Some(f), Some(k)) => (Some(k.seal_file(&file_of(id), &f)?), Some(k.id)),
            (f, _) => (f, None),
        };
        sql::FINISH
            .bind(id)
            .bind(status)
            .bind(report.map(serde_json::to_value).transpose()?)
            .bind(file)
            .bind(with)
            .bind(Timestamp::now())
            .execute(self.site())
            .await?;
        Ok(())
    }

    /// Do request `id` (the job). `zip` makes the export's file, `keep`
    /// writes the entry of an erasure outside the database. Run again
    /// after a failure, an erasure goes on where it stopped.
    pub async fn privacy_run(
        &self,
        id: i64,
        parts: &[Part],
        zip: impl Fn(&[Exported]) -> Result<Vec<u8>>,
        keep: Option<&Keep>,
    ) -> Result<()> {
        let Some(r) = self.privacy_request(id).await? else {
            return Ok(());
        };
        let started = sql::START
            .bind(id)
            .bind(Timestamp::now())
            .execute(self.site())
            .await?;
        if started == 0 {
            return Ok(());
        }
        let done = self.privacy_do(&r, parts, zip, keep).await;
        if done.is_err() {
            sql::FAIL.bind(id).execute(self.site()).await?;
        }
        done
    }

    async fn privacy_do(
        &self,
        r: &Request,
        parts: &[Part],
        zip: impl Fn(&[Exported]) -> Result<Vec<u8>>,
        keep: Option<&Keep>,
    ) -> Result<()> {
        let person = self.privacy_person(r).await?;
        match r.kind.as_str() {
            "export" => {
                let file = zip(&self.personal_export(parts, &person).await?)?;
                self.finish(r.id, "done", None, Some(file)).await
            }
            "check" => {
                let plan = self.erasure_plan(parts, &person).await?;
                self.finish(r.id, "done", Some(&plan), None).await
            }
            "erase" => {
                let actor = Actor::job("privacy.erase");
                match self
                    .erase_person(parts, &person, r.report(), Some(r.id), &actor, keep)
                    .await?
                {
                    Ok(report) => self.finish(r.id, "done", Some(&report), None).await,
                    Err(plan) => self.finish(r.id, "refused", Some(&plan), None).await,
                }
            }
            other => bail!("this version doesn't know `{other}`"),
        }
    }

    /// Erase `person`: `Err` with the plan if something stops it. `before`
    /// is the plan of a run that didn't finish; `request` keeps this one's.
    /// The report counts what the plan found and what is still there.
    pub async fn erase_person(
        &self,
        parts: &[Part],
        person: &Person,
        before: Option<Report>,
        request: Option<i64>,
        actor: &Actor,
        keep: Option<&Keep>,
    ) -> Result<std::result::Result<Report, Report>> {
        let plan = match before {
            // It was let through then; the account may be gone by now.
            Some(p) => p,
            None => {
                let plan = self.erasure_plan(parts, person).await?;
                if !plan.stops.is_empty() {
                    return Ok(Err(plan));
                }
                if let Some(id) = request {
                    sql::PLAN
                        .bind(id)
                        .bind(serde_json::to_value(&plan)?)
                        .execute(self.site())
                        .await?;
                }
                plan
            }
        };
        // Listed before anything goes: a restore must find it even if the
        // rest is never reached. The same key for every run of a request.
        let key = match request {
            Some(id) => {
                let created: Timestamp =
                    query("SELECT created_at FROM engine_privacy_requests WHERE id = $1")
                        .bind(id)
                        .scalar(self.site())
                        .await?;
                use sha2::Digest;
                let h = sha2::Sha256::digest(format!("{id}:{}", created.iso()));
                hex(&h[..16])
            }
            None => engine_lifecycle::random_hex(16),
        };
        let entry = self.erased_entry(person, key).await?;
        self.add_erased(&entry).await?;
        if let Some(keep) = keep {
            keep(entry)
                .await
                .context("writing the erasure beside the backups; nothing was erased")?;
        }
        self.erase(parts, person, &plan, actor).await?;
        let mut report = plan;
        let left = self.erasure_plan(parts, person).await?;
        for l in &mut report.lines {
            let now = left
                .lines
                .iter()
                .find(|n| n.table == l.table && n.what == l.what);
            l.held = now.map_or(0, |n| n.held);
        }
        // What came in between, or wasn't reached, is said and not hidden.
        for n in left
            .lines
            .iter()
            .filter(|n| n.action != "keep" && n.rows > 0)
        {
            report
                .stops
                .push(format!("{}: {} row(s) are still there", n.what, n.rows));
        }
        Ok(Ok(report))
    }

    /// Erase again everybody on the list who is back after a restore.
    /// Only what is older than the erasure: numbers and addresses may
    /// belong to somebody new since.
    pub async fn reapply_erasures(
        &self,
        parts: &[Part],
        list: &[Erased],
        actor: &Actor,
    ) -> Result<Reapplied> {
        let mut out = Reapplied::default();
        let index = self.index().await?;
        let mut by_hash = std::collections::HashMap::new();
        let have: HashSet<String> = index.keys.iter().map(|k| k.fingerprint()).collect();
        for e in list {
            self.add_erased(e).await?;
            for h in &e.hashes {
                by_hash
                    .entry((h.key.clone(), h.hash.clone()))
                    .and_modify(|t: &mut Timestamp| *t = (*t).max(e.erased_at))
                    .or_insert(e.erased_at);
            }
        }
        let mut people: Vec<Person> = Vec::new();
        for e in list {
            if e.account_id.is_none() && !e.hashes.iter().any(|h| have.contains(&h.key)) {
                out.unknown_key += 1;
            }
            let mut ids: Vec<i64> = e.account_id.into_iter().collect();
            let hashes: Vec<Vec<u8>> = e.hashes.iter().filter_map(|h| unhex(&h.hash)).collect();
            let same: Option<i64> = sql::BY_HASH.bind(hashes).scalar_opt(self.db()).await?;
            ids.extend(same.filter(|i| Some(*i) != e.account_id));
            for id in ids {
                let created: Option<Timestamp> =
                    sql::CREATED.bind(id).scalar_opt(self.db()).await?;
                match created {
                    Some(at) if at < e.erased_at => {
                        let mut p = self.person(id).await?.context("the account is gone")?;
                        p.before = Some(e.erased_at);
                        people.push(p);
                    }
                    // Somebody else's number or address by now.
                    Some(_) => {}
                    // Gone in the accounts' database, maybe not in the site's.
                    None => engine_db::refs::user_gone(self.site(), id).await?,
                }
            }
        }
        // Addresses without an account: each one stored is hashed and
        // looked up, since the list doesn't have them.
        let mut seen: HashSet<String> = HashSet::new();
        for p in parts.iter().flat_map(|p| p.personal) {
            if p.addresses.is_empty() || by_hash.is_empty() || !self.there(p).await? {
                continue;
            }
            let found: Vec<Option<String>> = query(format!(
                "SELECT DISTINCT {} FROM {} t",
                p.addresses, p.table
            ))
            .scalars(self.of(p))
            .await?;
            seen.extend(
                found
                    .into_iter()
                    .flatten()
                    .map(|a| normalize_email(&a))
                    .filter(|a| a.contains('@')),
            );
        }
        for a in seen {
            let at = index
                .keys
                .iter()
                .filter_map(|k| by_hash.get(&(k.fingerprint(), hex(&k.hash(&a)))))
                .max();
            if let Some(at) = at
                && !people.iter().any(|p| p.addresses.contains(&a))
            {
                people.push(Person {
                    account: None,
                    addresses: vec![a],
                    before: Some(*at),
                });
            }
        }
        for p in people {
            let left = self.erasure_plan(parts, &p).await?;
            if !left.lines.iter().any(|l| l.action != "keep" && l.rows > 0) {
                continue;
            }
            match self.erase(parts, &p, &left, actor).await {
                Ok(()) => out.erased += 1,
                Err(e) => out.failed.push(match p.account {
                    Some(id) => format!("account {id}: {e:#}"),
                    None => format!("an address without an account: {e:#}"),
                }),
            }
        }
        Ok(out)
    }

    /// Note in the audit log that an export was downloaded.
    pub async fn privacy_downloaded(&self, r: &Request, actor: &Actor) -> Result<()> {
        engine_lifecycle::audit::record_operator(
            self.site(),
            actor,
            "privacy.download",
            if r.account_id.is_some() {
                "user"
            } else {
                "person"
            },
            &r.account_id.map(|i| i.to_string()).unwrap_or_default(),
            Map::from_iter([("request".to_string(), json!(r.id))]),
            None,
            None,
        )
        .await
    }
}

/// One table's part of an export.
#[derive(Debug, Clone)]
pub struct Exported {
    /// Its file; empty: nothing of it is in the export ([`Exported::why`]).
    pub file: String,
    pub what: &'static str,
    pub why: &'static str,
    pub rows: Vec<Json>,
    /// Rows there are.
    pub total: i64,
}

impl Exported {
    fn new(p: &Personal, file: String, rows: Vec<Json>, total: i64) -> Exported {
        Exported {
            file,
            what: p.what,
            why: p.why,
            rows,
            total,
        }
    }
}
