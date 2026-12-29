//! The accounts' sealed fields, as the rest of this crate uses them, and
//! `engine keys` (DECISIONS.md, "Sealed account fields").
//!
//! These fields are only displayed (addresses and names: [`crate::sealing`]), so a key that can't be had
//! doesn't keep anyone out: a sign-in goes on, the field is stored empty
//! and the log says why. It is never stored plain.

use engine_lifecycle::audit::Queued;
use engine_lifecycle::userkeys::{Column, Rotated, UserKeys};
use engine_lifecycle::{Actor, credentials};
use serde_json::{Map, Value as Json, json};

use crate::{Auth, outbox, sql};

/// What [`Auth::rotate_keys`] did.
#[derive(Debug, Clone, Default)]
pub struct Rotation {
    pub keys: Rotated,
    /// Two-factor secrets sealed again with the site key.
    pub totp: u64,
    /// Credentials sealed again with the site key.
    pub credentials: u64,
}

impl Auth {
    /// The data keys and sealed fields of the accounts.
    pub fn user_keys(&self) -> &UserKeys {
        &self.inner.keys
    }

    /// Values of account `user_id` to store. All `None` when they couldn't
    /// be sealed (logged): store nothing for them. Empty ones are `None`.
    pub(crate) async fn to_store<const N: usize>(
        &self,
        user_id: i64,
        values: [(Column, &str); N],
    ) -> [Option<String>; N] {
        match self.user_keys().seal(user_id, &values).await {
            Ok(v) => {
                let mut v = v.into_iter();
                std::array::from_fn(|_| v.next().filter(|s| !s.is_empty()))
            }
            Err(e) => {
                let what: Vec<&str> = values.iter().map(|(c, _)| c.column).collect();
                eprintln!(
                    "auth: account {user_id}: {} not stored, because it can't be sealed: {e:#}",
                    what.join(" and ")
                );
                std::array::from_fn(|_| None)
            }
        }
    }

    /// A stored value of account `user_id` to display; empty when it doesn't
    /// open (logged).
    #[cfg_attr(not(any(feature = "oidc", feature = "saml")), allow(dead_code))]
    pub(crate) async fn to_show(&self, user_id: i64, column: Column, stored: String) -> String {
        match self.user_keys().open(user_id, &[(column, &stored)]).await {
            Ok(mut v) => v.pop().unwrap_or_default(),
            Err(e) => {
                eprintln!("auth: can't show {}: {e:#}", column.column);
                String::new()
            }
        }
    }

    /// Finish a change of the wrapping key: seal again what the previous
    /// site key sealed (two-factor secrets, credentials), then wrap every
    /// data key with the current key. Can be stopped anywhere and run
    /// again. The audit log gets an entry when it starts and one when it
    /// ends, with key ids and counts, never key material.
    pub async fn rotate_keys(
        &self,
        actor: &Actor,
        progress: impl FnMut(u64) -> anyhow::Result<()>,
    ) -> anyhow::Result<Rotation> {
        let before: Map<String, Json> = self
            .user_keys()
            .key_counts()
            .await?
            .into_iter()
            .map(|(id, n)| (id, json!(n)))
            .collect();
        self.audit_keys(actor, "rotate_start", json!({ "from": before }), "started")
            .await?;
        let done = self.rotate_all(progress).await;
        let (action, change, note) = match &done {
            Ok(r) => (
                "rotate",
                json!({ "to": { &r.keys.to: r.keys.rewrapped } }),
                format!(
                    "{} data key(s) wrapped with {}, {} failed; sealed again: {} two-factor \
                     secret(s), {} credential(s)",
                    r.keys.rewrapped,
                    r.keys.to,
                    r.keys.failed.len(),
                    r.totp,
                    r.credentials
                ),
            ),
            Err(e) => ("rotate_stopped", json!({}), format!("{e:#}")),
        };
        let logged = self.audit_keys(actor, action, change, &note).await;
        let done = done?;
        logged?;
        Ok(done)
    }

    async fn rotate_all(
        &self,
        progress: impl FnMut(u64) -> anyhow::Result<()>,
    ) -> anyhow::Result<Rotation> {
        let mut r = Rotation::default();
        if let Some(key) = self.config().site_key.as_ref().filter(|k| k.has_previous()) {
            let rows: Vec<(i64, String)> = sql::TOTP_SECRETS.q().fetch_all(self.db()).await?;
            for (id, stored) in rows {
                if !crate::sitekey::is_sealed(&stored) {
                    continue;
                }
                if let Some(new) = key.reseal(id, &stored)? {
                    r.totp += sql::SEAL_TOTP
                        .bind(id)
                        .bind(new)
                        .bind(stored)
                        .execute(self.db())
                        .await?;
                }
            }
            r.credentials = credentials::reseal(self.site(), key).await?;
        }
        r.keys = self.user_keys().rotate(progress).await?;
        Ok(r)
    }

    pub(crate) async fn audit_keys(
        &self,
        actor: &Actor,
        action: &str,
        change: Json,
        note: &str,
    ) -> anyhow::Result<()> {
        let changes = Map::from_iter([("data_keys".to_string(), change)]);
        let entry = Queued::operator(actor, action, "user_keys", "all", changes, Some(note));
        let mut tx = self.db().begin().await?;
        outbox::audit(&mut tx, &entry).await?;
        tx.commit().await?;
        self.relay_now().await;
        Ok(())
    }
}
