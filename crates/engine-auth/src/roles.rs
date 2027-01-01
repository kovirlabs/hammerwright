//! Roles stored in the database (`roles` feature).
//!
//! The role set (R14): three privileged roles, `super_admin`, `admin` and
//! `developer`, administer the back end, never edit content and cannot be
//! edited or deleted; `editor`, `contributor`, `member` and roles made in
//! the admin carry content rights. A user's rights are the union of their
//! roles' [`Grants`]; an account holds privileged roles or content roles,
//! never both (separate accounts, separate email addresses).
//!
//! Changing an account's privileged roles needs a second administrator's
//! approval, or, when no other account could approve, two distinct
//! credentials of the one administrator, at least one a passkey (R15).

use std::collections::HashMap;

use anyhow::{Context, Result};
use engine_db::{Db, Exec, Timestamp, Tx};
use engine_lifecycle::audit::Queued;
use serde::Serialize;

use crate::sql;

use crate::access::{Access, Grants, Privilege};
use crate::passkeys::{new_code, recovery_hash};
use crate::recheck::{CHANGE_MINUTES, Proof};
use crate::{Auth, AuthError, Session, SessionPolicy, User};

/// How long a privileged role change waits for a second administrator.
pub const REQUEST_HOURS: i64 = 24;

/// How long a host-shell code for a role change is valid.
pub const HOST_CODE_MINUTES: i64 = 10;

/// A one-time code from the host shell and the change it confirms.
pub struct HostCode {
    pub code: String,
    /// The account's roles now.
    pub from: Vec<String>,
    /// The roles asked for.
    pub roles: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Role {
    pub name: String,
    pub label: String,
    pub is_admin: bool,
    pub privilege: Privilege,
    pub grants: Grants,
    pub version: i32,
    /// Accounts holding it.
    pub users: i64,
    /// What it asks of their sign-ins and sessions.
    pub policy: SessionPolicy,
}

/// Whether `s` is a valid role name: `[a-z][a-z0-9_]{0,39}`.
pub fn valid_role_name(s: &str) -> bool {
    let b = s.as_bytes();
    !b.is_empty()
        && b.len() <= 40
        && b[0].is_ascii_lowercase()
        && b.iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'_')
}

pub(crate) async fn user_roles(ex: impl Exec, user_id: i64) -> Result<Vec<String>> {
    Ok(sql::USER_ROLES.bind(user_id).scalars(ex).await?)
}

/// Give `user_id` these roles and no others. Returns them as
/// [`user_roles`] now would.
pub(crate) async fn set_user_roles(
    tx: &mut Tx,
    user_id: i64,
    roles: &[String],
) -> Result<Vec<String>, AuthError> {
    let mut names: Vec<String> = roles.to_vec();
    names.sort();
    names.dedup();
    sql::LOCK_ACCOUNTS
        .bind(&[user_id][..])
        .execute(&mut *tx)
        .await?;
    check_role_set(&mut *tx, &names).await?;
    sql::CLEAR_USER_ROLES
        .bind(user_id)
        .execute(&mut *tx)
        .await?;
    sql::INSERT_USER_ROLES
        .bind(user_id)
        .bind(names.as_slice())
        .execute(&mut *tx)
        .await?;
    Ok(names)
}

/// Refusal for a set of more than one role (D039).
pub const ONE_ROLE: &str =
    "each role needs its own account with its own email address and passkeys";

/// Check that every name is a role and that there is at most one (D039:
/// each role a person holds is its own account, every pair of roles
/// included); returns its privilege.
async fn check_role_set(ex: impl Exec, names: &[String]) -> Result<Privilege, AuthError> {
    let known: Vec<(String, Option<String>)> = sql::KNOWN_ROLES.bind(names).fetch_all(ex).await?;
    if let Some(bad) = names.iter().find(|n| !known.iter().any(|(k, _)| k == *n)) {
        return Err(AuthError::invalid(
            "roles",
            format!("there is no role `{bad}`"),
        ));
    }
    if known.len() > 1 {
        return Err(AuthError::invalid("roles", ONE_ROLE));
    }
    Ok(known
        .first()
        .map(|(_, p)| Privilege::parse(p.as_deref()))
        .unwrap_or_default())
}

/// How much a role can do, for keeping the lowest of an upgraded
/// account's roles until it chooses one (D039). Roles made in the admin
/// rank between member and contributor.
fn rank(name: &str, privilege: Privilege) -> u8 {
    match privilege {
        Privilege::SuperAdmin => 6,
        Privilege::Admin => 5,
        Privilege::Developer => 4,
        Privilege::None => match name {
            "editor" => 3,
            "contributor" => 2,
            "member" => 0,
            _ => 1,
        },
    }
}

/// The privileged roles among `roles`, sorted.
fn privileged_names(roles: &[String], privileged: &[String]) -> Vec<String> {
    let mut v: Vec<String> = roles
        .iter()
        .filter(|r| privileged.contains(r))
        .cloned()
        .collect();
    v.sort();
    v.dedup();
    v
}

pub(crate) async fn active_admin_count(ex: impl Exec) -> Result<i64> {
    Ok(sql::ACTIVE_ADMINS.q().scalar(ex).await?)
}

type JsonCol = sqlx::types::Json<serde_json::Value>;

/// [`SessionPolicy`] as stored on a role.
#[derive(sqlx::FromRow)]
struct PolicyCols {
    second_factor: bool,
    session_minutes: Option<i32>,
    idle_minutes: Option<i32>,
    max_sessions: Option<i32>,
}

impl From<PolicyCols> for SessionPolicy {
    fn from(c: PolicyCols) -> SessionPolicy {
        SessionPolicy {
            second_factor: c.second_factor,
            session_minutes: c.session_minutes,
            idle_minutes: c.idle_minutes,
            max_sessions: c.max_sessions,
        }
    }
}

#[derive(sqlx::FromRow)]
struct HeldRow {
    name: String,
    privilege: Option<String>,
    grants: JsonCol,
    choose: bool,
    held: bool,
    #[sqlx(flatten)]
    policy: PolicyCols,
}

#[derive(sqlx::FromRow)]
struct RoleRow {
    name: String,
    label: String,
    privilege: Option<String>,
    grants: JsonCol,
    version: i32,
    users: i64,
    #[sqlx(flatten)]
    policy: PolicyCols,
}

pub(crate) async fn access_for(auth: &Auth, user_id: i64) -> Result<Access> {
    let mut acc = role_access(auth.db(), user_id).await?;
    if !acc.is_privileged() {
        acc.objects = crate::objects::summary(auth.site(), user_id, &acc.roles).await?;
    }
    Ok(acc)
}

/// [`access_for`] without the grants on single items: one query, whatever
/// the account's roles are and whether or not it exists.
pub(crate) async fn role_access(db: &Db, user_id: i64) -> Result<Access> {
    let rows: Vec<HeldRow> = sql::ROLES_OF_USER.bind(user_id).fetch_all(db).await?;
    let choose = rows.iter().any(|r| r.choose);
    let mut policy = SessionPolicy::default();
    let mut parsed: Vec<(String, Privilege, Grants)> = rows
        .into_iter()
        .filter_map(|r| {
            policy = policy.and(r.policy.into());
            r.held.then_some((r.name, r.privilege, r.grants))
        })
        .map(|(name, privilege, grants)| {
            let g: Grants = serde_json::from_value(grants.0)
                .with_context(|| format!("role `{name}` has invalid grants"))?;
            Ok((name, Privilege::parse(privilege.as_deref()), g))
        })
        .collect::<Result<_>>()?;
    // An account from before one role per account (D039) holds several:
    // it chooses one of them, and until then has only the lowest's rights.
    let mut choices: Vec<String> = Vec::new();
    let mut choice_privilege = Privilege::None;
    if parsed.len() > 1 {
        parsed.sort_by_key(|(n, p, _)| std::cmp::Reverse(rank(n, *p)));
        choices = parsed.iter().map(|(n, _, _)| n.clone()).collect();
        choice_privilege = parsed.iter().map(|r| r.1).max().unwrap_or_default();
        parsed.drain(..parsed.len() - 1);
    } else if choose && parsed.iter().any(|r| r.1 == Privilege::Admin) {
        // The old all-powerful `admin` (R14). Any other single role with
        // the mark is what a deleted role left of several: nothing to choose.
        choices = UPGRADE_CHOICES.iter().map(|c| c.to_string()).collect();
        choice_privilege = Privilege::SuperAdmin;
    }
    let mut acc = Access::from_roles(parsed.iter().map(|(n, p, g)| (n.as_str(), *p, g)));
    acc.user_id = Some(user_id);
    acc.policy = policy;
    acc.role_choice_due = !choices.is_empty();
    acc.role_choices = choices;
    acc.choice_privilege = choice_privilege;
    Ok(acc)
}

impl Auth {
    /// Every role, admin roles first, then by name.
    pub async fn roles(&self) -> Result<Vec<Role>> {
        let rows: Vec<RoleRow> = sql::ROLES.q().fetch_all(self.db()).await?;
        rows.into_iter()
            .map(|r| {
                let privilege = Privilege::parse(r.privilege.as_deref());
                Ok(Role {
                    is_admin: privilege.is_admin(),
                    privilege,
                    grants: serde_json::from_value(r.grants.0)
                        .with_context(|| format!("role `{}` has invalid grants", r.name))?,
                    name: r.name,
                    label: r.label,
                    version: r.version,
                    users: r.users,
                    policy: r.policy.into(),
                })
            })
            .collect()
    }

    pub async fn role(&self, name: &str) -> Result<Option<Role>> {
        Ok(self.roles().await?.into_iter().find(|r| r.name == name))
    }

    pub async fn create_role(
        &self,
        name: &str,
        label: &str,
        grants: &Grants,
        actor: &engine_lifecycle::Actor,
    ) -> Result<Role, AuthError> {
        let label = label.trim();
        let mut errs = Vec::new();
        if !valid_role_name(name) {
            errs.push((
                "name".into(),
                "must be lowercase letters, digits and `_`, starting with a letter".into(),
            ));
        }
        if label.is_empty() || label.chars().count() > 100 {
            errs.push(("label".into(), "must be 1 to 100 characters".into()));
        }
        errs.extend(check_limits(grants));
        if !errs.is_empty() {
            return Err(AuthError::Invalid(errs));
        }
        let g = serde_json::to_value(grants).context("grants")?;
        let mut tx = self.db().begin().await?;
        let done = sql::INSERT_ROLE
            .bind(name)
            .bind(label)
            .bind(g.clone())
            .execute(&mut tx)
            .await?;
        if done == 0 {
            return Err(AuthError::invalid("name", "is already a role"));
        }
        let entry = role_entry(actor, "create", name, None, Some((label, &g)));
        crate::outbox::audit(&mut tx, &entry).await?;
        tx.commit().await?;
        self.relay_now().await;
        self.role(name).await?.ok_or(AuthError::NotFound)
    }

    /// Change a role read at `expected_version`. Administrator roles cannot
    /// be changed; nor can the rights and limits of a role by an account
    /// that holds it (`by`), unless it is a super-admin.
    pub async fn update_role(
        &self,
        name: &str,
        expected_version: i32,
        label: &str,
        grants: &Grants,
        by: &Access,
        actor: &engine_lifecycle::Actor,
    ) -> Result<Role, AuthError> {
        let label = label.trim();
        if label.is_empty() || label.chars().count() > 100 {
            return Err(AuthError::invalid("label", "must be 1 to 100 characters"));
        }
        let errs = check_limits(grants);
        if !errs.is_empty() {
            return Err(AuthError::Invalid(errs));
        }
        let g = serde_json::to_value(grants).context("grants")?;
        // What the audit row says it was: the update below only happens if
        // this is still the version being changed.
        let before = self
            .role(name)
            .await?
            .filter(|r| r.version == expected_version);
        let was = match &before {
            Some(b) => serde_json::to_value(&b.grants).context("grants")?,
            None => serde_json::Value::Null,
        };
        // `before` is the version the update below asks for, so the
        // comparison holds for what is replaced.
        if before.is_some() && was != g && !by.is_super_admin() && by.holds(name) {
            return Err(AuthError::invalid("own_role", OWN_ROLE));
        }
        let mut tx = self.db().begin().await?;
        let updated: Option<i32> = sql::UPDATE_ROLE
            .bind(name)
            .bind(expected_version)
            .bind(label)
            .bind(g.clone())
            .bind(Timestamp::now())
            .scalar_opt(&mut tx)
            .await?;
        let (Some(_), Some(before)) = (updated, before) else {
            drop(tx);
            return Err(self.role_problem(name, expected_version).await?);
        };
        let entry = role_entry(
            actor,
            "update",
            name,
            Some((&before.label, &was)),
            Some((label, &g)),
        );
        crate::outbox::audit(&mut tx, &entry).await?;
        tx.commit().await?;
        self.relay_now().await;
        self.role(name).await?.ok_or(AuthError::NotFound)
    }

    /// Delete a role read at `expected_version`. Administrator roles cannot
    /// be deleted.
    pub async fn delete_role(
        &self,
        name: &str,
        expected_version: i32,
        actor: &engine_lifecycle::Actor,
    ) -> Result<(), AuthError> {
        // What the audit row says it was, as in `update_role`.
        let before = self
            .role(name)
            .await?
            .filter(|r| r.version == expected_version);
        let mut tx = self.db().begin().await?;
        let done = sql::DELETE_ROLE
            .bind(name)
            .bind(expected_version)
            .execute(&mut tx)
            .await?;
        let (1, Some(before)) = (done, before) else {
            drop(tx);
            return Err(self.role_problem(name, expected_version).await?);
        };
        let was = serde_json::to_value(&before.grants).context("grants")?;
        let entry = role_entry(actor, "delete", name, Some((&before.label, &was)), None);
        crate::outbox::audit(&mut tx, &entry).await?;
        tx.commit().await?;
        self.relay_now().await;
        Ok(())
    }

    /// Of the accounts `ids`, those holding a role that does content work:
    /// not only admin, super-admin or developer (D052), with that role. One
    /// query.
    pub async fn content_users(&self, ids: &[i64]) -> Result<HashMap<i64, String>> {
        if ids.is_empty() {
            return Ok(HashMap::new());
        }
        let rows: Vec<(i64, String)> = sql::CONTENT_USERS.bind(ids).fetch_all(self.db()).await?;
        Ok(rows.into_iter().collect())
    }

    /// How many active accounts hold each role; a role nobody active holds is
    /// absent. One query.
    pub async fn active_by_role(&self) -> Result<HashMap<String, i64>> {
        let rows: Vec<(String, i64)> = sql::ACTIVE_BY_ROLE.q().fetch_all(self.db()).await?;
        Ok(rows.into_iter().collect())
    }

    async fn role_problem(&self, name: &str, expected: i32) -> Result<AuthError> {
        Ok(match self.role(name).await? {
            None => AuthError::NotFound,
            Some(r) if r.privilege.is_privileged() => {
                AuthError::invalid("name", "privileged roles cannot be changed")
            }
            Some(r) => AuthError::Conflict {
                expected,
                current: r.version,
            },
        })
    }
}

/// What a privileged role change needs next.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RoleChange {
    Applied,
    /// Waiting for a second administrator's approval.
    Waiting,
    /// No other account could approve: the requester confirms with a
    /// second credential, distinct from the one they re-checked with.
    SecondCredential,
}

/// A privileged role change waiting for approval or a second credential.
#[derive(Debug, Clone, Serialize)]
pub struct RoleRequest {
    pub user_id: i64,
    pub email: String,
    pub roles: Vec<String>,
    pub requested_by: String,
    pub created_at: Timestamp,
}

/// The roles an account may choose on upgrade (R14).
pub const UPGRADE_CHOICES: [&str; 4] = ["super_admin", "admin", "developer", "editor"];

/// Why [`Auth::update_role`] refused a change of one's own role: a message
/// of the catalogue.
pub const OWN_ROLE: &str = "role-you-hold-refused";

/// The audit row of a role made, changed or deleted: its label and rights
/// (with their limits), before and after, as far as they differ.
fn role_entry(
    actor: &engine_lifecycle::Actor,
    action: &str,
    name: &str,
    before: Option<(&str, &serde_json::Value)>,
    after: Option<(&str, &serde_json::Value)>,
) -> Queued {
    let mut change = serde_json::Map::new();
    let was = |v: Option<serde_json::Value>| v.unwrap_or_default();
    for (key, from, to) in [
        (
            "label",
            was(before.map(|b| b.0.into())),
            was(after.map(|a| a.0.into())),
        ),
        (
            "grants",
            was(before.map(|b| b.1.clone())),
            was(after.map(|a| a.1.clone())),
        ),
    ] {
        if from != to {
            change.insert(key.into(), serde_json::json!({ "from": from, "to": to }));
        }
    }
    Queued::operator(actor, action, "role", name, change, None)
}

/// The limits of a role must say something: no empty limit (it would limit
/// nothing), no section that covers nothing by a slip of the pen.
fn check_limits(g: &Grants) -> Vec<(String, String)> {
    let mut errs = Vec::new();
    for (ty, tg) in &g.types {
        let Some(only) = &tg.only else { continue };
        if only.is_empty() {
            errs.push((
                format!("only.{ty}"),
                "must name a section or language".into(),
            ));
        }
        if !only
            .sections
            .iter()
            .all(|s| engine_core::scope::valid_section(s))
        {
            errs.push((
                format!("only.{ty}"),
                "must have sections like path:/news- or term:sport, one on each line".into(),
            ));
        }
    }
    errs
}

fn refuse(msg: &str) -> AuthError {
    AuthError::invalid("roles", msg)
}

fn stale() -> AuthError {
    AuthError::invalid(
        "recheck",
        "needs a fresh check of your passkey or a recovery code",
    )
}

impl Auth {
    /// The privileged roles among `names` and the highest privilege.
    async fn privileges(&self, names: &[String]) -> Result<(Vec<String>, Privilege)> {
        let rows: Vec<(String, Option<String>)> =
            sql::KNOWN_ROLES.bind(names).fetch_all(self.db()).await?;
        let mut top = Privilege::None;
        let mut privileged = Vec::new();
        for (n, p) in rows {
            let p = Privilege::parse(p.as_deref());
            if p.is_privileged() {
                top = top.max(p);
                privileged.push(n);
            }
        }
        Ok((privileged_names(names, &privileged), top))
    }

    /// Whether setting `user_id`'s roles to `roles` adds or removes a
    /// privileged role (and so needs [`Self::request_role_change`]).
    pub async fn is_privileged_change(&self, user_id: i64, roles: &[String]) -> Result<bool> {
        let old = user_roles(self.db(), user_id).await?;
        let (a, _) = self.privileges(&old).await?;
        let (b, _) = self.privileges(roles).await?;
        Ok(a != b)
    }

    /// The privileges that may approve a change touching `needed`: super-
    /// admins for administrator roles, administrators for developers.
    fn approvers(needed: Privilege) -> Vec<String> {
        if needed >= Privilege::Admin {
            vec!["super_admin".into()]
        } else {
            vec!["super_admin".into(), "admin".into()]
        }
    }

    fn may_approve(access: &Access, needed: Privilege) -> bool {
        if needed >= Privilege::Admin {
            access.is_super_admin()
        } else {
            access.is_admin()
        }
    }

    /// Whether an active account other than the requester and the one
    /// changed could approve.
    async fn others_may_approve(
        &self,
        needed: Privilege,
        requester: i64,
        user_id: i64,
    ) -> Result<bool> {
        let others: i64 = sql::OTHER_AUTHORITIES
            .bind(Self::approvers(needed))
            .bind(requester)
            .bind(user_id)
            .scalar(self.db())
            .await?;
        Ok(others > 0)
    }

    /// What the change from `user_id`'s roles to `roles` needs, and
    /// whether an account with `access` may make it.
    async fn needed(
        &self,
        access: &Access,
        user_id: i64,
        roles: &[String],
    ) -> Result<Privilege, AuthError> {
        let old = user_roles(self.db(), user_id).await?;
        let (a, pa) = self.privileges(&old).await?;
        let (b, pb) = self.privileges(roles).await?;
        if a == b {
            return Err(refuse("does not change a privileged role"));
        }
        let needed = pa.max(pb);
        if !Self::may_approve(access, needed) {
            return Err(refuse(if needed >= Privilege::Admin {
                "administrator roles are given and taken by a super-administrator"
            } else {
                "developer roles are given and taken by an administrator"
            }));
        }
        Ok(needed)
    }

    /// Ask for a privileged role change of `user_id` (R15), after a fresh
    /// credential check. It is never applied at once: it waits for a
    /// second administrator ([`Self::approve_role_change`]), or, when no
    /// other active account could approve, for the requester's second
    /// credential ([`Self::confirm_role_change`]). A newer request for the
    /// same account replaces a waiting one.
    pub async fn request_role_change(
        &self,
        s: &Session,
        user_id: i64,
        roles: &[String],
    ) -> Result<RoleChange, AuthError> {
        if !s.checked_within(CHANGE_MINUTES) {
            return Err(stale());
        }
        let mut names = roles.to_vec();
        names.sort();
        names.dedup();
        check_role_set(self.db(), &names).await?;
        let needed = self.needed(&s.access, user_id, &names).await?;
        let now = Timestamp::now();
        sql::UPSERT_ROLE_REQUEST
            .bind(user_id)
            .bind(names.as_slice())
            .bind(s.user.id)
            .bind(now)
            .bind(now.plus_minutes(REQUEST_HOURS * 60))
            .execute(self.db())
            .await?;
        Ok(
            if self.others_may_approve(needed, s.user.id, user_id).await? {
                RoleChange::Waiting
            } else {
                RoleChange::SecondCredential
            },
        )
    }

    /// A one-time code (valid [`HOST_CODE_MINUTES`]) that confirms, as the
    /// second credential, the change of `user_id`'s roles `requester` has
    /// waiting. Refused unless it is `requester`'s own request and nobody
    /// else could approve it. A newer code replaces it. Audited, with a
    /// `break_glass` alert; only the hash is stored.
    pub async fn issue_host_code(
        &self,
        requester: &User,
        user_id: i64,
        actor: &engine_lifecycle::Actor,
    ) -> Result<HostCode, AuthError> {
        if !requester.active {
            return Err(refuse("the account is blocked"));
        }
        let (roles, by) = self.waiting(user_id).await?;
        if by != requester.id {
            return Err(refuse("this change was asked for by someone else"));
        }
        let access = self.access(requester).await?;
        let needed = self.needed(&access, user_id, &roles).await?;
        if self
            .others_may_approve(needed, requester.id, user_id)
            .await?
        {
            return Err(refuse("another administrator must approve this change"));
        }
        let code = new_code();
        let now = Timestamp::now();
        let mut tx = self.db().begin().await?;
        let from = user_roles(&mut tx, user_id).await?;
        let set = sql::SET_HOST_CODE
            .bind(user_id)
            .bind(requester.id)
            .bind(roles.as_slice())
            .bind(now)
            .bind(recovery_hash(&code))
            .bind(now.plus_minutes(HOST_CODE_MINUTES))
            .execute(&mut tx)
            .await?;
        if set == 0 {
            return Err(AuthError::NotFound);
        }
        let mut change = serde_json::Map::new();
        change.insert("requested_by".into(), requester.id.into());
        change.insert(
            "roles".into(),
            serde_json::json!({ "from": from, "to": roles }),
        );
        let entry = Queued::operator(
            actor,
            "create",
            "role_code",
            &user_id.to_string(),
            change,
            Some("one-time code for a role change made in the host shell"),
        );
        crate::outbox::audit(&mut tx, &entry).await?;
        tx.commit().await?;
        self.relay_now().await;
        self.host_code_alert("role_code_issued", "made", requester.id, user_id, &roles)
            .await;
        Ok(HostCode { code, from, roles })
    }

    async fn host_code_alert(
        &self,
        what: &str,
        did: &str,
        requester: i64,
        user_id: i64,
        roles: &[String],
    ) {
        self.raise_alert(crate::alerts::Raise {
            kind: crate::alerts::kind::BREAK_GLASS,
            severity: crate::alerts::Severity::Critical,
            subject: format!(
                "A host-shell code for account {requester} to change the roles of account \
                 {user_id} was {did}"
            ),
            detail: serde_json::json!({
                "what": what,
                "requested_by": requester,
                "user_id": user_id,
                "roles": roles,
            }),
            // Never folded into an earlier one.
            key: String::new(),
        })
        .await;
    }

    /// Apply a change with a host-shell code: the code is used up in the
    /// transaction that applies the roles and deletes the request, so of
    /// two parallel tries one finds it gone.
    async fn confirm_with_host_code(
        &self,
        requester: i64,
        user_id: i64,
        roles: &[String],
        code: &str,
        ip: Option<&str>,
        actor: &engine_lifecycle::Actor,
    ) -> Result<(), AuthError> {
        let refused = || AuthError::invalid("credential", "was not accepted");
        if self.address_limited(ip).await? {
            return Err(refused());
        }
        let mut tx = self.db().begin().await?;
        let used = sql::USE_HOST_CODE
            .bind(user_id)
            .bind(requester)
            .bind(roles)
            .bind(Timestamp::now())
            .bind(recovery_hash(code))
            .execute(&mut tx)
            .await?;
        if used == 0 {
            drop(tx);
            self.address_failure(ip).await?;
            return Err(refused());
        }
        Self::apply_roles_in(
            tx,
            user_id,
            roles,
            actor,
            "confirmed with a passkey and a host-shell code",
        )
        .await?;
        self.relay_now().await;
        self.host_code_alert("role_code_used", "used", requester, user_id, roles)
            .await;
        Ok(())
    }

    /// The single administrator's confirmation: `proof` must differ from
    /// the credential the session was re-checked with, and one of the two
    /// must be a passkey. A host-shell code ([`Self::issue_host_code`])
    /// counts only here, after a passkey.
    pub async fn confirm_role_change(
        &self,
        s: &Session,
        user_id: i64,
        proof: Proof<'_>,
        ip: Option<&str>,
        actor: &engine_lifecycle::Actor,
    ) -> Result<RoleChange, AuthError> {
        let Some(first) = s
            .checked_with
            .as_deref()
            .filter(|_| s.checked_within(CHANGE_MINUTES))
        else {
            return Err(stale());
        };
        let (roles, by) = self.waiting(user_id).await?;
        if by != s.user.id {
            return Err(refuse("this change was asked for by someone else"));
        }
        let needed = self.needed(&s.access, user_id, &roles).await?;
        if self.others_may_approve(needed, s.user.id, user_id).await? {
            return Err(refuse("another administrator must approve this change"));
        }
        if let Proof::HostCode(code) = proof {
            if !first.starts_with("passkey:") {
                return Err(AuthError::invalid(
                    "credential",
                    "from the host shell is accepted only after a passkey: check your passkey \
                     again first",
                ));
            }
            self.confirm_with_host_code(s.user.id, user_id, &roles, code, ip, actor)
                .await?;
            return Ok(RoleChange::Applied);
        }
        let Some(second) = self.check_credential(s.user.id, proof, ip).await? else {
            return Err(AuthError::invalid("credential", "was not accepted"));
        };
        if second == first || !(first.starts_with("passkey:") || second.starts_with("passkey:")) {
            return Err(AuthError::invalid(
                "credential",
                "must be a second, different credential (another passkey, or a recovery code \
                 after a passkey)",
            ));
        }
        self.apply_roles(user_id, &roles, actor, "confirmed with two credentials")
            .await?;
        Ok(RoleChange::Applied)
    }

    /// A second administrator approves a waiting change.
    pub async fn approve_role_change(
        &self,
        s: &Session,
        user_id: i64,
        shown: &[String],
        actor: &engine_lifecycle::Actor,
    ) -> Result<RoleChange, AuthError> {
        if !s.checked_within(CHANGE_MINUTES) {
            return Err(stale());
        }
        let (roles, by) = self.waiting(user_id).await?;
        // Only the change the approver was shown: the requester may have
        // replaced the request (one per account) since the page was read.
        let mut shown = shown.to_vec();
        shown.sort();
        shown.dedup();
        if shown != roles {
            return Err(AuthError::invalid(
                "roles",
                "changed since this page was shown; look at the request again",
            ));
        }
        if by == s.user.id || user_id == s.user.id {
            return Err(refuse(
                "a second administrator, other than the one who asked and the account changed, \
                 must approve",
            ));
        }
        self.needed(&s.access, user_id, &roles).await?;
        self.apply_roles(user_id, &roles, actor, "approved by a second administrator")
            .await?;
        Ok(RoleChange::Applied)
    }

    /// Withdraw (requester) or decline (an approver) a waiting change.
    pub async fn cancel_role_change(&self, s: &Session, user_id: i64) -> Result<(), AuthError> {
        let (roles, by) = self.waiting(user_id).await?;
        if by != s.user.id {
            self.needed(&s.access, user_id, &roles).await?;
        }
        sql::DELETE_ROLE_REQUEST
            .bind(user_id)
            .execute(self.db())
            .await?;
        Ok(())
    }

    /// Changes waiting for approval or a second credential.
    pub async fn role_requests(&self) -> Result<Vec<RoleRequest>> {
        type Row = (i64, Vec<String>, i64, Timestamp);
        let rows: Vec<Row> = sql::ROLE_REQUESTS
            .bind(Timestamp::now())
            .fetch_all(self.db())
            .await?;
        let people = self
            .people(rows.iter().flat_map(|r| [r.0, r.2]).collect())
            .await?;
        let email = |id| people.get(id).map(|p| p.email.clone()).unwrap_or_default();
        Ok(rows
            .into_iter()
            .map(|(user_id, roles, by, created_at)| RoleRequest {
                user_id,
                email: email(user_id),
                roles,
                requested_by: email(by),
                created_at,
            })
            .collect())
    }

    async fn waiting(&self, user_id: i64) -> Result<(Vec<String>, i64), AuthError> {
        let row: Option<(Vec<String>, i64)> = sql::ROLE_REQUEST
            .bind(user_id)
            .bind(Timestamp::now())
            .fetch_optional(self.db())
            .await?;
        row.ok_or(AuthError::NotFound)
    }

    /// Upgrade: an account that held the old all-powerful `admin` (R14),
    /// or several roles (D039), chooses its one role from
    /// [`Access::role_choices`] after a fresh check. It held at least
    /// these rights before, so this needs no second person. A privileged
    /// role needs a session that proved a credential from before it began
    /// ([`Session::proved`]). The choice is audited and the site's
    /// administrators are alerted.
    pub async fn choose_role(
        &self,
        s: &Session,
        role: &str,
        actor: &engine_lifecycle::Actor,
    ) -> Result<(), AuthError> {
        if !s.access.role_choice_due {
            return Err(refuse("there is no role to choose"));
        }
        if !s.checked_within(CHANGE_MINUTES) {
            return Err(stale());
        }
        if !s.access.role_choices.iter().any(|c| c == role) {
            return Err(refuse("is not one of the roles to choose from"));
        }
        // [`Auth::session`] gives no such session; this holds without it.
        if !s.proved
            && self
                .privileges(&[role.to_string()])
                .await?
                .1
                .is_privileged()
        {
            return Err(stale());
        }
        self.apply_roles(s.user.id, &[role.to_string()], actor, "chosen on upgrade")
            .await?;
        self.raise_alert(crate::alerts::Raise {
            kind: crate::alerts::kind::ROLE_CHOSEN,
            severity: crate::alerts::Severity::Info,
            subject: format!("Account {} chose its one role: {role}", s.user.id),
            detail: serde_json::json!({
                "user_id": s.user.id,
                "role": role,
                "from": s.access.role_choices,
            }),
            key: format!("role_chosen:{}", s.user.id),
        })
        .await;
        Ok(())
    }

    async fn apply_roles(
        &self,
        user_id: i64,
        roles: &[String],
        actor: &engine_lifecycle::Actor,
        note: &str,
    ) -> Result<(), AuthError> {
        let tx = self.db().begin().await?;
        Self::apply_roles_in(tx, user_id, roles, actor, note).await?;
        self.relay_now().await;
        Ok(())
    }

    /// [`Self::apply_roles`] in `tx`, which it commits. The caller relays
    /// the audit row ([`Auth::relay_now`]).
    async fn apply_roles_in(
        mut tx: Tx,
        user_id: i64,
        roles: &[String],
        actor: &engine_lifecycle::Actor,
        note: &str,
    ) -> Result<(), AuthError> {
        let before = user_roles(&mut tx, user_id).await?;
        let supers_before: i64 = sql::ACTIVE_SUPER_ADMINS.q().scalar(&mut tx).await?;
        set_user_roles(&mut tx, user_id, roles).await?;
        sql::DELETE_ROLE_REQUEST
            .bind(user_id)
            .execute(&mut tx)
            .await?;
        if active_admin_count(&mut tx).await? == 0 {
            return Err(refuse(
                "would leave the site without an active administrator",
            ));
        }
        let supers: i64 = sql::ACTIVE_SUPER_ADMINS.q().scalar(&mut tx).await?;
        if supers_before > 0 && supers == 0 {
            return Err(refuse("would leave the site without a super-administrator"));
        }
        let mut change = serde_json::Map::new();
        change.insert(
            "roles".into(),
            serde_json::json!({ "from": before, "to": roles }),
        );
        let entry = Queued::operator(
            actor,
            "update",
            "user_roles",
            &user_id.to_string(),
            change,
            Some(note),
        );
        crate::outbox::audit(&mut tx, &entry).await?;
        tx.commit().await?;
        Ok(())
    }
}
