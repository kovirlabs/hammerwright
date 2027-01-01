//! Second factors and session limits per role, and the lists of sessions.
//!
//! A role carries a [`SessionPolicy`], set by an administrator
//! ([`Auth::set_session_policy`]). [`Auth::session`] applies it at every
//! request from the rows it reads anyway, so a tighter one counts at a
//! session's next request, on every node.
//!
//! **The second factor** is for content roles and members: a passkey, or a
//! password with a TOTP code while the site has passwords on. An emailed
//! code and what a provider says it checked don't answer it. A session
//! without one reads as half signed in ([`Stage::Totp`] or
//! [`Stage::Passkey`], the D056 state) and opens only the step it owes:
//! proving the factor the account has, or adding its first. Privileged
//! accounts keep their own, stricter rule.
//!
//! **The limits** only shorten `[auth] session_hours` and `idle_minutes`.

use engine_db::Timestamp;
use engine_lifecycle::userkeys;
use serde::Serialize;

use crate::accounts::{SignedBy, Stage, User};
use crate::outbox::own_actor;
use crate::{Access, Auth, AuthError, Passkey, Session, sql};

/// What a role asks of its accounts' sign-ins and sessions. `None` is the
/// host's own limit, or no limit on the number of sessions.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct SessionPolicy {
    pub second_factor: bool,
    pub session_minutes: Option<i32>,
    pub idle_minutes: Option<i32>,
    pub max_sessions: Option<i32>,
}

/// The shortest limits a role may set: long enough to sign in, prove a
/// credential and change the policy back.
pub const SESSION_MIN_MINUTES: i32 = 15;
pub const IDLE_MIN_MINUTES: i32 = 5;
/// The most `max_sessions` may be.
pub const MAX_SESSIONS: i32 = 50;

fn tighter(a: Option<i32>, b: Option<i32>) -> Option<i32> {
    match (a, b) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    }
}

impl SessionPolicy {
    /// The stricter of both in every respect.
    pub fn and(self, o: SessionPolicy) -> SessionPolicy {
        SessionPolicy {
            second_factor: self.second_factor || o.second_factor,
            session_minutes: tighter(self.session_minutes, o.session_minutes),
            idle_minutes: tighter(self.idle_minutes, o.idle_minutes),
            max_sessions: tighter(self.max_sessions, o.max_sessions),
        }
    }

    fn idle(&self, seen: i64, now: Timestamp) -> bool {
        self.idle_minutes
            .is_some_and(|m| seen <= now.minus_minutes(m.into()).unix())
    }

    /// Whether these limits end a session that is within the host's.
    /// `newer`: when the account's later sessions were last seen (Unix
    /// seconds); those that have gone idle don't count.
    pub(crate) fn ends(
        &self,
        created: Timestamp,
        seen: Timestamp,
        newer: &[i64],
        now: Timestamp,
    ) -> bool {
        self.session_minutes
            .is_some_and(|m| created.plus_minutes(m.into()).unix() <= now.unix())
            || self.idle(seen.unix(), now)
            || self.max_sessions.is_some_and(|max| {
                newer.iter().filter(|s| !self.idle(**s, now)).count() >= max.max(1) as usize
            })
    }
}

/// What a session has proved.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Proved {
    /// [`Session::proved`].
    pub proved: bool,
    pub by: SignedBy,
    pub totp: bool,
}

/// What a signed-in account still owes for its role's second factor.
pub(crate) fn stage_owed(user: &User, access: &Access, p: Proved, passwords_on: bool) -> Stage {
    if !access.policy.second_factor || access.signs_in_as_privileged() {
        return Stage::Full;
    }
    let codes = user.totp_enabled && passwords_on;
    let passkey = p.proved || matches!(p.by, SignedBy::Passkey | SignedBy::Added);
    let password = p.by == SignedBy::Password;
    if (passkey && user.passkeys > 0) || (password && p.totp && codes) {
        return Stage::Full;
    }
    // The code first: whoever has one proves it before adding a passkey.
    if codes && !p.totp && !passkey && (password || user.passkeys == 0) {
        return Stage::Totp;
    }
    Stage::Passkey
}

/// A session as its account or an administrator sees it.
#[derive(Debug, Clone, Serialize)]
pub struct SessionInfo {
    /// Names it in a form; not its token.
    pub id: String,
    pub created_at: String,
    pub last_seen_at: String,
    pub user_agent: String,
    pub ip: String,
    /// The one asking.
    pub current: bool,
}

fn session_id(hash: &[u8]) -> String {
    hash.iter().take(8).map(|b| format!("{b:02x}")).collect()
}

#[derive(sqlx::FromRow)]
struct InfoRow {
    token_hash: Vec<u8>,
    created_at: Timestamp,
    last_seen_at: Timestamp,
    ip: Option<String>,
    user_agent: Option<String>,
}

impl Session {
    /// Whether this half session is to add the account's first passkey (or
    /// TOTP): its role asks for a second factor and it has none. Never a
    /// privileged account, which adds its first with a setup link (D056).
    pub fn may_enrol(&self) -> bool {
        self.stage == Stage::Passkey
            && self.access.policy.second_factor
            && !self.access.signs_in_as_privileged()
            && self.user.passkeys == 0
    }
}

impl Auth {
    /// The stage of a session that begins now: a two-factor account's code
    /// while it applies (D012), then what its role's second factor asks.
    pub async fn stage_after(
        &self,
        user: &User,
        by: SignedBy,
        totp: bool,
    ) -> anyhow::Result<Stage> {
        let access = self.access(user).await?;
        let on = self.passwords_on().await?;
        // A provider's sign-in owes the code also while passwords are off.
        let codes = (on || by == SignedBy::Provider) && !access.signs_in_as_privileged();
        if user.totp_enabled && !totp && codes && by != SignedBy::Passkey {
            return Ok(Stage::Totp);
        }
        let proved = Proved {
            proved: by == SignedBy::Passkey,
            by,
            totp,
        };
        Ok(stage_owed(user, &access, proved, on))
    }

    /// Add the first passkey of the account whose half session `s` owes a
    /// second factor. The caller then ends `s` and starts a full session
    /// ([`SignedBy::Added`]).
    pub async fn enrol_passkey(
        &self,
        s: &Session,
        credential: &str,
        name: &str,
    ) -> Result<Passkey, AuthError> {
        if !s.may_enrol() {
            return Err(AuthError::NotFound);
        }
        self.add_passkey(&s.user, credential, name, &own_actor(&s.user))
            .await
    }

    /// Whether `s` may set up TOTP as its second factor instead: it began
    /// with the password, and the site allows both.
    pub async fn may_enrol_totp(&self, s: &Session) -> anyhow::Result<bool> {
        Ok(s.may_enrol()
            && s.by == SignedBy::Password
            && !s.user.totp_enabled
            && self.totp_available()
            && self.may_use_totp(&s.user).await?)
    }

    /// [`Self::enable_totp`] for the account of `s`, which has then proved
    /// a code.
    pub async fn enable_totp_in(
        &self,
        s: &Session,
        secret_b32: &str,
        code: &str,
        actor: &engine_lifecycle::Actor,
    ) -> anyhow::Result<bool> {
        let on = self.enable_totp(s.user.id, secret_b32, code, actor).await?;
        if on {
            sql::SESSION_TOTP
                .bind(s.token_hash.clone())
                .execute(self.db())
                .await?;
        }
        Ok(on)
    }

    /// The account's signed-in sessions, newest first. `current` marks the
    /// one asking.
    pub async fn sessions_of(
        &self,
        user: &User,
        current: Option<&Session>,
    ) -> anyhow::Result<Vec<SessionInfo>> {
        let policy = self.access(user).await?.policy;
        let now = Timestamp::now();
        let rows: Vec<InfoRow> = sql::SESSIONS_OF
            .bind(user.id)
            .bind(now)
            .bind(now.minus_minutes(i64::from(self.config().idle_minutes)))
            .fetch_all(self.db())
            .await?;
        let (mut newer, mut live) = (Vec::new(), Vec::new());
        for r in rows {
            let ended = policy.ends(r.created_at, r.last_seen_at, &newer, now);
            newer.push(r.last_seen_at.unix());
            if !ended {
                live.push(r);
            }
        }
        // One ask of the key source for all of them.
        let values: Vec<_> = live
            .iter()
            .flat_map(|r| {
                [
                    (userkeys::SESSION_IP, r.ip.as_deref().unwrap_or("")),
                    (
                        userkeys::SESSION_AGENT,
                        r.user_agent.as_deref().unwrap_or(""),
                    ),
                ]
            })
            .collect();
        let shown = match self.user_keys().open(user.id, &values).await {
            Ok(v) => v,
            Err(e) => {
                eprintln!(
                    "auth: the sessions of account {} don't open: {e:#}",
                    user.id
                );
                vec![String::new(); values.len()]
            }
        };
        Ok(live
            .iter()
            .zip(shown.chunks(2))
            .map(|(r, v)| SessionInfo {
                id: session_id(&r.token_hash),
                created_at: r.created_at.iso(),
                last_seen_at: r.last_seen_at.iso(),
                ip: v[0].clone(),
                user_agent: v[1].clone(),
                current: current.is_some_and(|s| s.token_hash == r.token_hash),
            })
            .collect())
    }

    /// End one of the account's own sessions, by [`SessionInfo::id`].
    pub async fn end_own_session(&self, s: &Session, id: &str) -> anyhow::Result<bool> {
        let n = sql::DELETE_SESSION_OF
            .bind(s.user.id)
            .bind(id)
            .execute(self.db())
            .await?;
        Ok(n > 0)
    }

    /// End every session of the account but this one.
    pub async fn end_other_sessions(&self, s: &Session) -> anyhow::Result<()> {
        sql::DELETE_OTHER_SESSIONS
            .bind(s.user.id)
            .bind(s.token_hash.clone())
            .execute(self.db())
            .await?;
        Ok(())
    }

    /// Whether `s` may see and end the sessions of `target`: with the users
    /// right, and only a super-admin those of a privileged account (one
    /// that may still choose such a role included).
    pub async fn may_end_sessions_of(&self, s: &Session, target: &User) -> anyhow::Result<bool> {
        if !s.is_full() || !s.access.can_manage_users() {
            return Ok(false);
        }
        // Not `Self::access`: an inactive account's rights are none.
        #[cfg(feature = "roles")]
        let theirs = crate::roles::role_access(self.db(), target.id).await?;
        #[cfg(not(feature = "roles"))]
        let theirs = self.access(target).await?;
        Ok(s.access.is_super_admin() || !theirs.signs_in_as_privileged())
    }

    /// End a session of another account, or all of them (`id` `None`),
    /// where [`Self::may_end_sessions_of`] allows it. Either way the apps the
    /// account let in lose their access: an app doesn't say which session
    /// let it in, and a session worth ending is not one to trust. Audited.
    pub async fn end_sessions_of(
        &self,
        s: &Session,
        target: &User,
        id: Option<&str>,
        actor: &engine_lifecycle::Actor,
    ) -> Result<u64, AuthError> {
        if !self.may_end_sessions_of(s, target).await? {
            return Err(AuthError::invalid("sessions", "are not yours to end"));
        }
        let mut tx = self.db().begin().await?;
        let n = match id {
            Some(id) => {
                sql::DELETE_SESSION_OF
                    .bind(target.id)
                    .bind(id)
                    .execute(&mut tx)
                    .await?
            }
            None => {
                sql::DELETE_SESSIONS_OF
                    .bind(target.id)
                    .execute(&mut tx)
                    .await?
            }
        };
        let apps = crate::tokens::revoke(&mut tx, target.id, crate::tokens::Held::Apps).await?;
        if n > 0 || apps > 0 {
            let mut change = serde_json::Map::new();
            change.insert("sessions".into(), serde_json::json!({ "ended": n }));
            if apps > 0 {
                change.insert("apps".into(), serde_json::json!({ "revoked": apps }));
            }
            let entry = engine_lifecycle::audit::Queued::operator(
                actor,
                "end_sessions",
                "user",
                &target.id.to_string(),
                change,
                None,
            );
            crate::outbox::audit(&mut tx, &entry).await?;
        }
        tx.commit().await?;
        self.relay_now().await;
        Ok(n)
    }
}

/// How many active accounts a role has, and how many of them have no second
/// factor yet.
#[cfg(feature = "roles")]
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Enrolment {
    pub accounts: i64,
    pub missing: i64,
}

#[cfg(feature = "roles")]
impl Auth {
    /// [`Enrolment`] by role. An account without a role counts as a member.
    pub async fn enrolment(&self) -> anyhow::Result<std::collections::HashMap<String, Enrolment>> {
        let rows: Vec<(String, i64, i64)> = sql::ENROLMENT
            .bind(self.passwords_on().await?)
            .fetch_all(self.db())
            .await?;
        Ok(rows
            .into_iter()
            .map(|(role, accounts, missing)| (role, Enrolment { accounts, missing }))
            .collect())
    }

    /// Set what a role asks of its accounts: administrators, after a passkey
    /// check within [`crate::recheck::CHANGE_MINUTES`]; a privileged role's
    /// only super-admins. The host's limits are the upper bounds. Audited
    /// with the old and new values.
    pub async fn set_session_policy(
        &self,
        s: &Session,
        role: &str,
        new: SessionPolicy,
        actor: &engine_lifecycle::Actor,
    ) -> Result<(), AuthError> {
        if !s.access.is_admin() {
            return Err(AuthError::invalid("role", "is not yours to change"));
        }
        if !s.passkey_checked() {
            return Err(AuthError::invalid(
                "credential",
                "confirm with one of your passkeys",
            ));
        }
        let cfg = self.config();
        let host = |v: u32| i32::try_from(v).unwrap_or(i32::MAX);
        let (life, idle) = (host(cfg.session_hours * 60), host(cfg.idle_minutes));
        let mut errs = Vec::new();
        let mut within = |field: &str, v: Option<i32>, min: i32, max: i32| {
            // A host limit below the shortest leaves only itself.
            let min = min.min(max);
            if v.is_some_and(|v| !(min..=max).contains(&v)) {
                errs.push((field.to_string(), format!("must be {min} to {max}")));
            }
        };
        within(
            "session_minutes",
            new.session_minutes,
            SESSION_MIN_MINUTES,
            life,
        );
        within("idle_minutes", new.idle_minutes, IDLE_MIN_MINUTES, idle);
        within("max_sessions", new.max_sessions, 1, MAX_SESSIONS);
        if !errs.is_empty() {
            return Err(AuthError::Invalid(errs));
        }
        let mut tx = self.db().begin().await?;
        type Row = (Option<String>, bool, Option<i32>, Option<i32>, Option<i32>);
        let row: Option<Row> = sql::LOCK_SESSION_POLICY
            .bind(role)
            .fetch_optional(&mut tx)
            .await?;
        let Some((privilege, second_factor, session_minutes, idle_minutes, max_sessions)) = row
        else {
            return Err(AuthError::NotFound);
        };
        if privilege.is_some() {
            if !s.access.is_super_admin() {
                return Err(AuthError::invalid("role", "is not yours to change"));
            }
            if new.second_factor {
                return Err(AuthError::invalid(
                    "second_factor",
                    "is not a setting here: this role always needs a passkey",
                ));
            }
        }
        let old = SessionPolicy {
            second_factor,
            session_minutes,
            idle_minutes,
            max_sessions,
        };
        if old == new {
            return Ok(());
        }
        sql::SET_SESSION_POLICY
            .bind(role)
            .bind(new.second_factor)
            .bind(new.session_minutes)
            .bind(new.idle_minutes)
            .bind(new.max_sessions)
            .execute(&mut tx)
            .await?;
        let map = |p: SessionPolicy| match serde_json::to_value(p) {
            Ok(serde_json::Value::Object(m)) => m,
            _ => serde_json::Map::new(),
        };
        let change = engine_lifecycle::audit::diff(Some(&map(old)), Some(&map(new)), &[]);
        let entry = engine_lifecycle::audit::Queued::operator(
            actor,
            "update",
            "session_policy",
            role,
            change,
            None,
        );
        crate::outbox::audit(&mut tx, &entry).await?;
        tx.commit().await?;
        self.relay_now().await;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limits_end_sessions() {
        let now = Timestamp::now();
        let ago = |m| now.minus_minutes(m);
        let p = SessionPolicy {
            session_minutes: Some(60),
            idle_minutes: Some(10),
            max_sessions: Some(2),
            ..Default::default()
        };
        assert!(!p.ends(ago(59), ago(9), &[], now));
        assert!(p.ends(ago(60), ago(0), &[], now));
        assert!(p.ends(ago(20), ago(10), &[], now));
        let (live, idle) = (ago(1).unix(), ago(11).unix());
        assert!(!p.ends(ago(20), ago(1), &[live, idle], now));
        assert!(p.ends(ago(20), ago(1), &[live, live], now));
        assert!(!SessionPolicy::default().ends(ago(9999), ago(9999), &[live; 60], now));
    }

    #[test]
    fn several_roles_ask_the_strictest() {
        let a = SessionPolicy {
            second_factor: true,
            session_minutes: Some(60),
            ..Default::default()
        };
        let b = SessionPolicy {
            session_minutes: Some(30),
            max_sessions: Some(3),
            ..Default::default()
        };
        let both = SessionPolicy {
            second_factor: true,
            session_minutes: Some(30),
            idle_minutes: None,
            max_sessions: Some(3),
        };
        assert_eq!((a.and(b), b.and(a)), (both, both));
    }
}
