//! What a change to accounts owes the site's database (DECISIONS.md,
//! "Accounts in the users database").
//!
//! No transaction covers both databases, so the change leaves a row of
//! `engine_outbox` in its own: an audit entry ([`audit`]), or the notice
//! that an account or a role is gone (triggers, so any `DELETE` leaves
//! one). [`Auth::relay_outbox`] then does each in the site's database and
//! removes the row. A crash between the two leaves the row for the next
//! relay; one after the site's part repeats it harmlessly: an audit entry
//! carries the row's key, which the log takes once, and the clean-ups are
//! idempotent. So several nodes may relay at the same time too.
//!
//! It runs after each change that writes a row, when the server starts, and
//! in the hourly clean-up job. With one database it is the same path.

use anyhow::Context;
use engine_db::{Timestamp, Tx};
use engine_lifecycle::audit::Queued;
use engine_lifecycle::{Actor, ActorKind};
use serde_json::{Map, Value as Json};

use crate::{Auth, sql};

/// Rows read at a time.
const BATCH: i64 = 100;

/// Queue `entry` for the audit log, in the change's transaction.
pub async fn audit(tx: &mut Tx, entry: &Queued) -> anyhow::Result<()> {
    sql::INSERT_OUTBOX_AUDIT
        .bind(serde_json::to_value(entry)?)
        .execute(&mut *tx)
        .await?;
    Ok(())
}

/// The audit entry of a change to account `user_id`: its object is always
/// the account, so an erasure finds every row about the person. `changes`
/// never holds an address, a name or what somebody called a passkey or a
/// token (those are the person's), nor a secret, a code or a key.
pub fn account_entry(
    actor: &Actor,
    action: &str,
    user_id: i64,
    changes: Map<String, Json>,
    note: Option<&str>,
) -> Queued {
    Queued::operator(actor, action, "user", &user_id.to_string(), changes, note)
}

/// Whoever changes their own account on its pages (or with a link sent to
/// it), for the audit log.
pub(crate) fn own_actor(user: &crate::User) -> Actor {
    Actor::new(ActorKind::App, Some(user.email.clone()))
}

/// A row of `engine_outbox` as read.
type Row = (i64, String, Timestamp, String, Json);

impl Auth {
    /// Relay what changes to accounts left for the site's database, oldest
    /// first. Returns how many rows it relayed. One that fails is kept and
    /// doesn't hold up the others; the first error is returned at the end.
    pub async fn relay_outbox(&self) -> anyhow::Result<usize> {
        let (mut after, mut done, mut failed) = (0, 0, None);
        loop {
            let rows: Vec<Row> = sql::OUTBOX
                .bind(after)
                .bind(BATCH)
                .fetch_all(self.db())
                .await
                .context("reading the outbox")?;
            let Some(last) = rows.last() else { break };
            after = last.0;
            let mut relayed = Vec::with_capacity(rows.len());
            for (id, key, at, kind, body) in rows {
                match self.relay_one(&key, at, &kind, body).await {
                    Ok(()) => relayed.push(id),
                    Err(e) => {
                        let e = e.context(format!("relaying outbox row {id} ({kind})"));
                        failed.get_or_insert(e);
                    }
                }
            }
            // Only now: until here a crash leaves the rows for the next relay.
            if !relayed.is_empty() {
                done += relayed.len();
                sql::DELETE_OUTBOX
                    .bind(relayed.as_slice())
                    .execute(self.db())
                    .await
                    .context("clearing the outbox")?;
            }
        }
        match failed {
            Some(e) => Err(e),
            None => Ok(done),
        }
    }

    /// [`Auth::relay_outbox`] right after a change. The change stands
    /// whatever comes of it, so an error is only logged: the row waits.
    pub async fn relay_now(&self) {
        if let Err(e) = self.relay_outbox().await {
            eprintln!("auth: the site's database will get this later: {e:#}");
        }
    }

    async fn relay_one(
        &self,
        key: &str,
        at: Timestamp,
        kind: &str,
        body: Json,
    ) -> anyhow::Result<()> {
        match kind {
            "audit" => {
                let entry: Queued = serde_json::from_value(body)?;
                entry.write_once(self.site(), key, at).await?;
            }
            "user_gone" => {
                let id = body["id"].as_i64().context("no account id")?;
                engine_db::refs::user_gone(self.site(), id).await?;
            }
            #[cfg(feature = "roles")]
            "role_gone" => {
                // Not the grants of a role made since under the same name.
                sql::DELETE_ROLE_GRANTS
                    .bind(body["name"].as_str().context("no role name")?)
                    .bind(at)
                    .execute(self.site())
                    .await?;
            }
            other => anyhow::bail!("this version doesn't know `{other}`"),
        }
        Ok(())
    }
}
