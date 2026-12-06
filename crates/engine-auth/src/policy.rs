//! The site's password policy: passwords are off until an administrator
//! turns them on after acknowledging [`DISCLOSURE`]; every change is
//! audited; privileged accounts never sign in with a password.
//!
//! Sign-in pages read the setting often, so it is cached for
//! [`CACHE_SECONDS`] (a change made by another process, such as the CLI,
//! shows within that time).

use std::sync::atomic::{AtomicI64, Ordering};

use engine_db::Timestamp;
use serde_json::Map;

use crate::{Access, Auth, AuthError, User};

/// Seconds a process trusts its copy of the setting.
pub const CACHE_SECONDS: i64 = 10;

/// The disclosure's version, stored with the setting when passwords are
/// turned on. Change it when [`DISCLOSURE`]'s meaning changes.
pub const DISCLOSURE_VERSION: &str = "2026-12-04";

/// What an administrator acknowledges before turning passwords on. The
/// admin page shows its translated text (message `passwords-disclosure`);
/// the CLI prints this.
pub const DISCLOSURE: &str = "\
Passwords are weaker than passkeys and sign-in providers. People reuse \
them, they can be phished, and lists of stolen passwords are used to break \
into accounts on other sites. With passwords on, people who are not \
administrators may set one and sign in with it. Administrators still sign \
in only with a passkey or a recovery code. New passwords are checked \
against the breached-password list if one is configured. This change is \
recorded in the audit log with your name.";

/// The stored setting.
#[derive(Debug, Clone)]
pub struct PasswordPolicy {
    pub on: bool,
    pub disclosure: Option<String>,
    pub changed_by: Option<String>,
    pub changed_at: Option<Timestamp>,
}

/// `(until << 1) | on`, or -1: not loaded.
#[derive(Debug)]
pub(crate) struct Cache(AtomicI64);

impl Default for Cache {
    fn default() -> Self {
        Cache(AtomicI64::new(-1))
    }
}

/// Accounts that may never sign in with a password: those with
/// administrator rights (the privileged roles, until the role set grows a
/// super-admin and developer).
/// Super-admins, admins and developers: never a password (D012).
pub fn privileged(access: &Access) -> bool {
    access.is_privileged()
}

impl Auth {
    /// Whether passwords are on (cached, see [`CACHE_SECONDS`]).
    pub async fn passwords_on(&self) -> anyhow::Result<bool> {
        let now = Timestamp::now().unix();
        let c = self.policy_cache().0.load(Ordering::Relaxed);
        if c >= 0 && (c >> 1) > now {
            return Ok(c & 1 == 1);
        }
        let on = self.password_policy().await?.on;
        let v = ((now + CACHE_SECONDS) << 1) | i64::from(on);
        self.policy_cache().0.store(v, Ordering::Relaxed);
        Ok(on)
    }

    /// The stored setting, read now.
    pub async fn password_policy(&self) -> anyhow::Result<PasswordPolicy> {
        type Row = (bool, Option<String>, Option<String>, Option<Timestamp>);
        let row: Option<Row> = crate::sql::PASSWORD_POLICY
            .q()
            .fetch_optional(self.db())
            .await?;
        let (on, disclosure, changed_by, changed_at) = row.unwrap_or((false, None, None, None));
        Ok(PasswordPolicy {
            on,
            disclosure,
            changed_by,
            changed_at,
        })
    }

    /// Whether `user` may sign in with (or set) a password now.
    pub async fn may_use_password(&self, user: &User) -> anyhow::Result<bool> {
        Ok(self.passwords_on().await? && !privileged(&self.access(user).await?))
    }

    /// Turn passwords on or off. Turning them on needs `acknowledged`
    /// (the administrator read [`DISCLOSURE`]); the caller checks that
    /// `actor` may change security policy. Written to the audit log in the
    /// same transaction.
    pub async fn set_passwords(
        &self,
        on: bool,
        acknowledged: bool,
        actor: &engine_lifecycle::Actor,
    ) -> Result<(), AuthError> {
        if on && !acknowledged {
            return Err(AuthError::invalid(
                "acknowledge",
                "confirm that you have read the disclosure",
            ));
        }
        let before = self.password_policy().await?;
        let disclosure = on.then_some(DISCLOSURE_VERSION);
        let now = Timestamp::now();
        let mut tx = self.db().begin().await?;
        crate::sql::SET_PASSWORD_POLICY
            .bind(on)
            .bind(disclosure)
            .bind(actor.name.as_deref())
            .bind(now)
            .execute(&mut tx)
            .await?;
        let mut change = Map::new();
        change.insert(
            "passwords".into(),
            serde_json::json!({ "from": before.on, "to": on }),
        );
        let note = if on {
            format!("passwords turned on; disclosure {DISCLOSURE_VERSION} acknowledged")
        } else {
            "passwords turned off".to_string()
        };
        engine_lifecycle::audit::write_operator(
            &mut tx,
            actor,
            "update",
            "auth_policy",
            "passwords",
            change,
            Some(&note),
        )
        .await?;
        tx.commit().await?;
        self.policy_cache().0.store(-1, Ordering::Relaxed);
        Ok(())
    }
}
