//! The site's password policy (D012): passwords and TOTP are one switch,
//! off by default. An administrator turns it on after acknowledging
//! [`DISCLOSURE`], typing the confirmation phrase and answering a fresh
//! passkey challenge ([`Auth::turn_passwords_on`]); turning it off needs
//! nothing more. Every change is audited. Privileged accounts never sign in
//! with a password or TOTP, and the host file can forbid both for every
//! site (`[auth] passwords = "forbid"`): a site is never looser than its
//! host.
//!
//! Sign-in pages read the setting often, so it is cached for
//! [`CACHE_SECONDS`] (a change made by another process, such as the CLI,
//! shows within that time).

use engine_lifecycle::audit::Queued;
use std::sync::atomic::{AtomicI64, Ordering};

use engine_db::Timestamp;
use serde_json::Map;

use crate::recheck::Proof;
use crate::{Access, Auth, AuthError, Session, Stage, User};

/// Seconds a process trusts its copy of the setting.
pub const CACHE_SECONDS: i64 = 10;

/// The disclosure's version, stored with the setting when passwords are
/// turned on. Change it when [`DISCLOSURE`]'s meaning changes.
pub const DISCLOSURE_VERSION: &str = "2026-12-06";

/// What an administrator acknowledges before turning passwords on. The
/// admin page shows its translated text (message `passwords-disclosure`);
/// the CLI prints this.
pub const DISCLOSURE: &str = "\
Passwords are weaker than passkeys and sign-in providers. People reuse \
them, they can be phished, and lists of stolen passwords are used to break \
into accounts on other sites. With passwords on, people who are not \
administrators may set one and sign in with it, and may add a two-factor \
code (TOTP). Administrators and developers still sign in only with a \
passkey or a recovery code. A password reused on another site is only as \
safe as that site. New passwords are checked \
against the breached-password list if one is configured. This change is \
recorded in the audit log with your name.";

/// The stored setting.
#[derive(Debug, Clone)]
pub struct PasswordPolicy {
    pub on: bool,
    pub disclosure: Option<String>,
    pub changed_by: Option<String>,
    pub changed_at: Option<Timestamp>,
    /// The host file forbids passwords: `on` is then always false and the
    /// site's switch is shown read-only.
    pub host_forbids: bool,
}

/// What turning passwords on from the admin needs, in one request.
#[derive(Debug, Clone, Copy)]
pub struct TurnOn<'a> {
    /// The administrator ticked "I have read the disclosure".
    pub acknowledged: bool,
    /// What they typed into the confirmation box
    /// ([`Auth::confirmation_phrase`]).
    pub phrase: &'a str,
    /// Their passkey's answer to a fresh `confirm` challenge (JSON).
    pub credential: &'a str,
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

/// What a sign-in through a provider gives an account.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderStep {
    /// A session at this stage.
    Session(Stage),
    /// No session: the account is privileged and has no passkey. A setup
    /// link adds its first one, never a provider's sign-in.
    NoPasskey,
}

impl Auth {
    /// The one rule for every provider protocol (D056): a privileged
    /// account also proves its passkey, whatever `[auth] admin_passkeys`
    /// says and whatever the provider says it checked.
    pub async fn provider_step(&self, user: &User) -> anyhow::Result<ProviderStep> {
        Ok(if privileged(&self.access(user).await?) {
            if user.passkeys == 0 {
                ProviderStep::NoPasskey
            } else {
                ProviderStep::Session(Stage::Passkey)
            }
        } else if user.totp_enabled {
            ProviderStep::Session(Stage::Totp)
        } else {
            ProviderStep::Session(Stage::Full)
        })
    }

    /// Whether passwords are on (cached, see [`CACHE_SECONDS`]).
    pub async fn passwords_on(&self) -> anyhow::Result<bool> {
        let now = Timestamp::now().unix();
        let c = self.policy_cache().0.load(Ordering::Relaxed);
        if c >= 0 && (c >> 1) > now {
            return Ok(c & 1 == 1);
        }
        if self.config().host_forbids_passwords {
            return Ok(false);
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
        let host_forbids = self.config().host_forbids_passwords;
        Ok(PasswordPolicy {
            on: on && !host_forbids,
            host_forbids,
            disclosure,
            changed_by,
            changed_at,
        })
    }

    /// Whether `user` may sign in with (or set) a password now.
    pub async fn may_use_password(&self, user: &User) -> anyhow::Result<bool> {
        Ok(self.passwords_on().await? && !privileged(&self.access(user).await?))
    }

    /// Whether `user` may enrol in or sign in with TOTP now: it follows
    /// the password policy (D012). Stored secrets of others are kept but
    /// not asked for.
    pub async fn may_use_totp(&self, user: &User) -> anyhow::Result<bool> {
        self.may_use_password(user).await
    }

    /// The phrase an administrator types to turn passwords on: the site's
    /// domain (its passkey domain).
    pub fn confirmation_phrase(&self) -> anyhow::Result<String> {
        Ok(self.relying_party()?.id)
    }

    /// Turn passwords + TOTP on from the admin (D012): the disclosure
    /// acknowledged, the confirmation phrase typed, and a fresh passkey
    /// assertion from the session's own account (a new `confirm`
    /// challenge; the session's age does not count). The caller checks
    /// that the session may change security policy. Audited.
    pub async fn turn_passwords_on(
        &self,
        s: &Session,
        turn: TurnOn<'_>,
        ip: Option<&str>,
        actor: &engine_lifecycle::Actor,
    ) -> Result<(), AuthError> {
        self.refuse_if_host_forbids()?;
        let mut errs = Vec::new();
        if !turn.acknowledged {
            errs.push((
                "acknowledge".to_string(),
                "confirm that you have read the disclosure".to_string(),
            ));
        }
        let phrase = self.confirmation_phrase()?;
        if !turn.phrase.trim().eq_ignore_ascii_case(&phrase) {
            errs.push(("phrase".to_string(), format!("type {phrase} to confirm")));
        }
        if !errs.is_empty() {
            return Err(AuthError::Invalid(errs));
        }
        let checked = match turn.credential {
            "" => None,
            c => {
                self.check_credential(s.user.id, Proof::Passkey(c), ip)
                    .await?
            }
        };
        if checked.is_none() {
            return Err(AuthError::invalid(
                "credential",
                "confirm with one of your passkeys",
            ));
        }
        self.set_passwords(true, true, actor).await
    }

    fn refuse_if_host_forbids(&self) -> Result<(), AuthError> {
        if self.config().host_forbids_passwords {
            return Err(AuthError::invalid(
                "passwords",
                "the host forbids passwords for every site",
            ));
        }
        Ok(())
    }

    /// Turn passwords on or off. Turning them on needs `acknowledged`
    /// (the administrator read [`DISCLOSURE`]) and a host that allows
    /// them; the admin goes through [`Self::turn_passwords_on`], the host
    /// shell (`engine user passwords`) comes here directly. Written to the
    /// audit log in the same transaction.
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
        if on {
            self.refuse_if_host_forbids()?;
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
        let entry = Queued::operator(
            actor,
            "update",
            "auth_policy",
            "passwords",
            change,
            Some(&note),
        );
        crate::outbox::audit(&mut tx, &entry).await?;
        tx.commit().await?;
        self.relay_now().await;
        self.policy_cache().0.store(-1, Ordering::Relaxed);
        if on && !before.on {
            let by = actor.name.clone().unwrap_or_else(|| "unknown".into());
            self.raise_alert(crate::alerts::Raise {
                kind: crate::alerts::kind::PASSWORDS_ON,
                severity: crate::alerts::Severity::Warning,
                subject: format!("Passwords were turned on for this site by {by}"),
                detail: serde_json::json!({ "by": by, "disclosure": DISCLOSURE_VERSION }),
                key: String::new(),
            })
            .await;
        }
        Ok(())
    }
}
