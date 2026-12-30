//! Roles from groups (`roles` feature): one table from a group to one role,
//! for the groups an OpenID Connect or SAML provider names at sign-in and
//! those a SCIM client keeps ([`crate::scim`]).
//!
//! An account has one role (D039). Of the groups that match, whatever their
//! source, the one with the lowest priority number decides. While a group
//! matches, it decides over a role given by hand; when none does any more,
//! the account goes back to `[auth] default_roles`. An account no group ever
//! gave a role keeps the one it has.
//!
//! Nothing here gives super_admin, admin or developer, or touches an account
//! that holds one or may still choose one: that is refused, audited, and
//! raised as an operator alert. See DECISIONS.md, "SCIM and roles from groups".

pub mod sql;

use engine_db::Tx;
use engine_lifecycle::Actor;
use engine_lifecycle::audit::Queued;
use serde_json::{Map, Value as Json, json};

use crate::recheck::CHANGE_MINUTES;
use crate::{Auth, AuthError, Session};

/// The source of a SCIM client's groups.
pub const SCIM: &str = "scim";
/// The longest group name.
pub const MAX_NAME: usize = 255;
/// The most groups read from one sign-in.
const MAX_GROUPS: usize = 2000;

/// The source of the groups of the provider `name` (`oidc:corp`).
pub fn provider_source(protocol: &str, name: &str) -> String {
    format!("{protocol}:{name}")
}

/// Whether `s` can be a group's name.
pub fn valid_name(s: &str) -> bool {
    (1..=MAX_NAME).contains(&s.chars().count()) && !s.chars().any(char::is_control)
}

/// One line of the mapping.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow, serde::Serialize)]
pub struct GroupRole {
    pub id: i64,
    pub source: String,
    pub group_name: String,
    pub role: String,
    /// The lowest one that matches an account counts.
    pub priority: i32,
}

/// A role that was not given, because the account is a privileged one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Refused {
    pub user_id: i64,
    pub what: String,
}

#[derive(sqlx::FromRow)]
struct Due {
    id: i64,
    roles: Vec<String>,
    protected: bool,
    was: Option<String>,
    gives: Option<String>,
    group_name: Option<String>,
    source: Option<String>,
}

impl Due {
    /// The roles the account should have; `None` when no group has a say.
    fn wanted(&self, defaults: &[String]) -> Option<Vec<String>> {
        match (&self.gives, &self.was) {
            (Some(role), _) => Some(vec![role.clone()]),
            (None, Some(was)) if self.roles == [was.clone()] => Some(defaults.to_vec()),
            _ => None,
        }
    }

    fn changes(&self, defaults: &[String]) -> bool {
        self.wanted(defaults).is_some_and(|w| w != self.roles)
    }

    fn why(&self) -> String {
        match (&self.group_name, &self.source) {
            (Some(g), Some(s)) => format!("the group `{g}` of {s}"),
            _ => "no group gives a role any more".into(),
        }
    }
}

/// An audit row about account `user_id` or another object of accounts.
pub(crate) fn entry(
    by: &Actor,
    action: &str,
    kind: &str,
    id: i64,
    changes: Json,
    note: &str,
) -> Queued {
    let changes = match changes {
        Json::Object(m) => m,
        _ => Map::new(),
    };
    Queued::operator(by, action, kind, &id.to_string(), changes, Some(note))
}

/// Give the accounts `ids` the roles their groups say. The caller holds
/// [`sql::HOLD_MAPPING`] (or `CHANGE_MAPPING`) and the accounts' rows, and
/// raises the alerts of what was refused once it has committed.
pub(crate) async fn apply(
    tx: &mut Tx,
    ids: &[i64],
    by: &Actor,
    defaults: &[String],
) -> anyhow::Result<Vec<Refused>> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let rows: Vec<Due> = sql::DUE.bind(ids).fetch_all(&mut *tx).await?;
    let (mut clear, mut forget) = (Vec::new(), Vec::new());
    let (mut give, mut give_role) = (Vec::new(), Vec::new());
    let (mut mapped, mut mapped_role) = (Vec::new(), Vec::new());
    let (mut audit, mut refused) = (Vec::new(), Vec::new());
    for d in rows {
        let changes = d.changes(defaults);
        if d.protected {
            if changes {
                let what = format!("a change of its role by {}", d.why());
                let e = entry(by, "refuse", "user_roles", d.id, json!({}), &what);
                audit.push(serde_json::to_string(&e)?);
                refused.push(Refused {
                    user_id: d.id,
                    what,
                });
            }
            continue;
        }
        match &d.gives {
            Some(role) if d.was.as_ref() != Some(role) => {
                mapped.push(d.id);
                mapped_role.push(role.clone());
            }
            None if d.was.is_some() => forget.push(d.id),
            _ => {}
        }
        if !changes {
            continue;
        }
        let to = d.wanted(defaults).unwrap_or_default();
        let change = json!({ "roles": { "from": d.roles, "to": to } });
        let e = entry(by, "update", "user_roles", d.id, change, &d.why());
        audit.push(serde_json::to_string(&e)?);
        clear.push(d.id);
        for role in to {
            give.push(d.id);
            give_role.push(role);
        }
    }
    if !clear.is_empty() {
        sql::CLEAR_ROLES.bind(clear).execute(&mut *tx).await?;
        sql::GIVE_ROLES
            .bind(give)
            .bind(give_role)
            .execute(&mut *tx)
            .await?;
    }
    if !forget.is_empty() {
        sql::FORGET_MAPPED.bind(forget).execute(&mut *tx).await?;
    }
    if !mapped.is_empty() {
        sql::REMEMBER_MAPPED
            .bind(mapped)
            .bind(mapped_role)
            .execute(&mut *tx)
            .await?;
    }
    if !audit.is_empty() {
        sql::AUDIT_MANY.bind(audit).execute(&mut *tx).await?;
    }
    Ok(refused)
}

impl Auth {
    /// The mapping, in the order it counts.
    pub async fn group_roles(&self) -> anyhow::Result<Vec<GroupRole>> {
        Ok(sql::MAPPINGS.q().fetch_all(self.db()).await?)
    }

    /// The sources a mapping can name: this site's providers with groups,
    /// and SCIM when it is on.
    pub fn group_sources(&self) -> Vec<String> {
        let cfg = self.config();
        let oidc = cfg.oidc.iter().filter(|p| p.groups_claim.is_some());
        let saml = cfg.saml.iter().filter(|p| p.groups_attribute.is_some());
        oidc.map(|p| provider_source("oidc", &p.name))
            .chain(saml.map(|p| provider_source("saml", &p.name)))
            .chain(cfg.scim.enabled.then(|| SCIM.to_string()))
            .collect()
    }

    fn may_change_mapping(s: &Session) -> Result<(), AuthError> {
        if !s.access.is_admin() {
            return Err(AuthError::invalid("role", "needs an administrator"));
        }
        if !s.checked_within(CHANGE_MINUTES) {
            return Err(AuthError::invalid(
                "recheck",
                "needs a fresh check of your passkey or a recovery code",
            ));
        }
        Ok(())
    }

    /// Give `group` of `source` a role, after a fresh credential check. The
    /// group's present members get it at once.
    pub async fn add_group_role(
        &self,
        s: &Session,
        source: &str,
        group: &str,
        role: &str,
        priority: i32,
        actor: &Actor,
    ) -> Result<(), AuthError> {
        Self::may_change_mapping(s)?;
        let group = group.trim();
        if !self.group_sources().iter().any(|x| x == source) {
            return Err(AuthError::invalid("source", "is not one of this site's"));
        }
        if !valid_name(group) {
            return Err(AuthError::invalid("group", "must be 1 to 255 characters"));
        }
        if !(1..=10_000).contains(&priority) {
            return Err(AuthError::invalid("priority", "must be 1 to 10000"));
        }
        let Some(known) = self.role(role).await? else {
            return Err(AuthError::invalid("role", "does not exist"));
        };
        if known.is_admin || known.privilege.is_privileged() {
            let what = format!("the role `{role}` for the group `{group}`");
            self.refuse_provisioning(source, None, &what, actor).await?;
            return Err(AuthError::invalid(
                "role",
                "is a privileged one: a person gives it to an account, never a group",
            ));
        }
        let mut tx = self.db().begin().await?;
        sql::CHANGE_MAPPING.q().execute(&mut tx).await?;
        let id: Option<i64> = sql::INSERT_MAPPING
            .bind(source)
            .bind(group)
            .bind(role)
            .bind(priority)
            .scalar_opt(&mut tx)
            .await?;
        let Some(id) = id else {
            return Err(AuthError::invalid(
                "priority",
                "or the group is already in the list",
            ));
        };
        let line = json!({
            "source": source, "group": group, "role": role, "priority": priority,
        });
        self.mapping_changed(tx, "create", id, line, source, group, actor)
            .await
    }

    /// Take a line off the mapping, after a fresh credential check. Its
    /// members get what their other groups give.
    pub async fn delete_group_role(
        &self,
        s: &Session,
        id: i64,
        actor: &Actor,
    ) -> Result<(), AuthError> {
        Self::may_change_mapping(s)?;
        let mut tx = self.db().begin().await?;
        sql::CHANGE_MAPPING.q().execute(&mut tx).await?;
        let gone: Option<(String, String, String, i32)> =
            sql::DELETE_MAPPING.bind(id).fetch_optional(&mut tx).await?;
        let Some((source, group, role, priority)) = gone else {
            return Err(AuthError::NotFound);
        };
        let line = json!({
            "source": source, "group": group, "role": role, "priority": priority,
        });
        self.mapping_changed(tx, "delete", id, line, &source, &group, actor)
            .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn mapping_changed(
        &self,
        mut tx: Tx,
        action: &str,
        id: i64,
        line: Json,
        source: &str,
        group: &str,
        actor: &Actor,
    ) -> Result<(), AuthError> {
        let e = entry(actor, action, "group_role", id, line, "roles from groups");
        crate::outbox::audit(&mut tx, &e).await?;
        let members: Vec<i64> = sql::MEMBERS_NAMED
            .bind(source)
            .bind(group)
            .scalars(&mut tx)
            .await?;
        lock_accounts(&mut tx, &members).await?;
        let refused = apply(&mut tx, &members, actor, &self.config().default_roles).await?;
        tx.commit().await?;
        self.relay_now().await;
        self.alert_refused(source, &refused).await;
        Ok(())
    }

    /// A provider said at sign-in that `user_id` is in `groups`: keep those
    /// the mapping has, and give the role they say. Returns whether anything
    /// was written; mostly nothing has changed since the last time, and
    /// that is two or three reads.
    pub async fn sync_groups(
        &self,
        source: &str,
        user_id: i64,
        groups: &[String],
    ) -> anyhow::Result<bool> {
        let named: Vec<String> = groups
            .iter()
            .filter(|g| valid_name(g))
            .take(MAX_GROUPS)
            .cloned()
            .collect();
        let mapped: Vec<String> = sql::MAPPED_NAMES
            .bind(source)
            .bind(named.as_slice())
            .scalars(self.db())
            .await?;
        let kept: Vec<String> = sql::NAMES_OF
            .bind(user_id)
            .bind(source)
            .scalars(self.db())
            .await?;
        if mapped.is_empty() && kept.is_empty() {
            return Ok(false);
        }
        let defaults = &self.config().default_roles;
        if mapped == kept {
            let due: Option<Due> = sql::DUE
                .bind(&[user_id][..])
                .fetch_optional(self.db())
                .await?;
            // A privileged account was refused when the groups were new.
            if due.is_none_or(|d| d.protected || !d.changes(defaults)) {
                return Ok(false);
            }
        }
        let by = Actor::system(source);
        let mut tx = self.db().begin().await?;
        sql::HOLD_MAPPING.q().execute(&mut tx).await?;
        lock_accounts(&mut tx, &[user_id]).await?;
        sql::ADD_GROUPS
            .bind(source)
            .bind(mapped.as_slice())
            .execute(&mut tx)
            .await?;
        sql::LEAVE_OTHERS
            .bind(user_id)
            .bind(source)
            .bind(mapped.as_slice())
            .execute(&mut tx)
            .await?;
        sql::JOIN_NAMED
            .bind(user_id)
            .bind(source)
            .bind(mapped.as_slice())
            .execute(&mut tx)
            .await?;
        let refused = apply(&mut tx, &[user_id], &by, defaults).await?;
        tx.commit().await?;
        self.relay_now().await;
        self.alert_refused(source, &refused).await;
        Ok(true)
    }

    /// Audit and raise a request that touches a privileged role or account.
    /// Nothing else of it is done.
    pub(crate) async fn refuse_provisioning(
        &self,
        source: &str,
        user_id: Option<i64>,
        what: &str,
        by: &Actor,
    ) -> anyhow::Result<()> {
        let (kind, id) = match user_id {
            Some(id) => ("user", id),
            None => ("group_role", 0),
        };
        let mut tx = self.db().begin().await?;
        let e = entry(by, "refuse", kind, id, json!({ "source": source }), what);
        crate::outbox::audit(&mut tx, &e).await?;
        tx.commit().await?;
        self.relay_now().await;
        self.alert_provisioning(source, user_id, what).await;
        Ok(())
    }

    pub(crate) async fn alert_refused(&self, source: &str, refused: &[Refused]) {
        for r in refused {
            self.alert_provisioning(source, Some(r.user_id), &r.what)
                .await;
        }
    }

    async fn alert_provisioning(&self, source: &str, user_id: Option<i64>, what: &str) {
        let whose = match user_id {
            Some(id) => format!(" for the privileged account {id}"),
            None => String::new(),
        };
        self.raise_alert(crate::alerts::Raise {
            kind: crate::alerts::kind::PROVISIONING_REFUSED,
            severity: crate::alerts::Severity::Warning,
            subject: format!("Refused{whose} from {source}: {what}"),
            detail: json!({ "source": source, "what": what, "user_id": user_id }),
            key: format!("provisioning_refused:{source}:{}", user_id.unwrap_or(0)),
        })
        .await;
    }
}

/// Take the rows of the accounts `ids`, in the order of their ids; those
/// there are.
pub(crate) async fn lock_accounts(tx: &mut Tx, ids: &[i64]) -> anyhow::Result<Vec<i64>> {
    Ok(crate::sql::LOCK_ACCOUNTS
        .bind(ids)
        .scalars(&mut *tx)
        .await?)
}
