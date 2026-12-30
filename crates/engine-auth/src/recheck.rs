//! Fresh credential checks (g2a, R17).
//!
//! A session remembers when its account last proved a credential: at
//! sign-in, and again on `/account/recheck/` (a passkey, or one recovery
//! code, which is used up). Publishing needs a check within the site's
//! policy (default 4 hours, 15 minutes to 12 hours); role and security
//! changes need one within [`CHANGE_MINUTES`] whatever the policy says.

use engine_db::Timestamp;
use engine_lifecycle::audit::Queued;

use crate::passkeys::recovery_hash;
use crate::{Auth, AuthError, Session, sql};

/// How recent a check role and security changes need.
pub const CHANGE_MINUTES: i64 = 5;
/// The publish policy's default and bounds, in minutes.
pub const PUBLISH_DEFAULT_MINUTES: i64 = 240;
pub const PUBLISH_MIN_MINUTES: i64 = 15;
pub const PUBLISH_MAX_MINUTES: i64 = 720;

/// A credential offered for a check.
#[derive(Debug, Clone, Copy)]
pub enum Proof<'a> {
    /// A passkey assertion (JSON) answering a `confirm` challenge.
    Passkey(&'a str),
    /// One of the account's recovery codes (used up).
    Code(&'a str),
    /// A one-time code from the host shell ([`Auth::issue_host_code`]).
    /// Only [`Auth::confirm_role_change`] takes it, as the second
    /// credential; it proves nothing anywhere else.
    HostCode(&'a str),
}

impl Auth {
    /// Check `proof` against `user_id`'s own credentials. Returns what it
    /// was (`passkey:<id>` or `code`) when it checked out. Failures count
    /// against the client address, as at sign-in.
    pub async fn check_credential(
        &self,
        user_id: i64,
        proof: Proof<'_>,
        ip: Option<&str>,
    ) -> anyhow::Result<Option<String>> {
        match proof {
            Proof::Passkey(credential) => Ok(
                match self
                    .assertion(credential, ip, "confirm", Some(user_id))
                    .await?
                {
                    Ok((owner, key)) if owner == user_id => Some(format!("passkey:{key}")),
                    _ => None,
                },
            ),
            Proof::Code(code) => {
                if self.address_limited(ip).await? {
                    return Ok(None);
                }
                let used: Option<i64> = sql::USE_RECOVERY_CODE_OF
                    .bind(recovery_hash(code))
                    .bind(user_id)
                    .bind(Timestamp::now())
                    .scalar_opt(self.db())
                    .await?;
                if used.is_some() {
                    Ok(Some("code".into()))
                } else {
                    self.address_failure(ip).await?;
                    Ok(None)
                }
            }
            // Not an account's credential: refused wherever one is checked.
            Proof::HostCode(_) => {
                self.address_failure(ip).await?;
                Ok(None)
            }
        }
    }

    /// Re-check the session's account with `proof`; on success the session
    /// counts as freshly checked (with that credential), and as proved
    /// ([`Session::proved`]) if the credential is older than the session.
    pub async fn recheck(
        &self,
        s: &Session,
        proof: Proof<'_>,
        ip: Option<&str>,
    ) -> anyhow::Result<bool> {
        let Some(with) = self.check_credential(s.user.id, proof, ip).await? else {
            return Ok(false);
        };
        let code = match proof {
            Proof::Code(c) => Some(recovery_hash(c)),
            _ => None,
        };
        sql::RECHECK_SESSION
            .bind(s.token_hash.clone())
            .bind(Timestamp::now())
            .bind(with)
            .bind(code)
            .execute(self.db())
            .await?;
        Ok(true)
    }

    /// How long a credential check lasts for publishing (site policy).
    pub async fn publish_recheck_minutes(&self) -> anyhow::Result<i64> {
        let m: Option<i32> = sql::RECHECK_MINUTES.q().scalar_opt(self.db()).await?;
        Ok(m.map_or(PUBLISH_DEFAULT_MINUTES, i64::from))
    }

    /// Whether the session may publish without a re-check.
    pub async fn may_publish_now(&self, s: &Session) -> anyhow::Result<bool> {
        Ok(s.checked_within(self.publish_recheck_minutes().await?))
    }

    /// Set the publish re-check policy. A security change: the caller
    /// checks the session is fresh ([`CHANGE_MINUTES`]); audited.
    pub async fn set_publish_recheck_minutes(
        &self,
        minutes: i64,
        actor: &engine_lifecycle::Actor,
    ) -> Result<(), AuthError> {
        if !(PUBLISH_MIN_MINUTES..=PUBLISH_MAX_MINUTES).contains(&minutes) {
            return Err(AuthError::invalid(
                "recheck_minutes",
                "must be 15 minutes to 12 hours",
            ));
        }
        let before = self.publish_recheck_minutes().await?;
        let mut tx = self.db().begin().await?;
        sql::SET_RECHECK_MINUTES
            .bind(i32::try_from(minutes).unwrap_or(240))
            .bind(actor.name.as_deref())
            .bind(Timestamp::now())
            .execute(&mut tx)
            .await?;
        let mut change = serde_json::Map::new();
        change.insert(
            "recheck_minutes".into(),
            serde_json::json!({ "from": before, "to": minutes }),
        );
        let entry = Queued::operator(
            actor,
            "update",
            "auth_policy",
            "recheck_minutes",
            change,
            None,
        );
        crate::outbox::audit(&mut tx, &entry).await?;
        tx.commit().await?;
        self.relay_now().await;
        Ok(())
    }
}
