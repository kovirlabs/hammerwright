//! Organisations and teams (`organisations` feature): accounts belong to
//! organisations with a role in each, people are invited by email, and the
//! owner hands the organisation over to another member.
//!
//! * Every organisation has exactly one `owner`. `admin`s manage members
//!   and invitations; the other roles are the site's own
//!   ([`OrgConfig::roles`], default `member`) and mean what the site's code
//!   makes of them ([`Auth::org_role`]).
//! * Only the owner makes or unmakes admins, and only the owner offers a
//!   hand-over. The member it is offered to accepts it (or declines) on
//!   the organisation's page; the old owner becomes an admin.
//! * An invitation is a single-use link (only its SHA-256 is stored) to
//!   one address, valid [`OrgConfig::invitation_days`]. Following it signed
//!   in with that address (or creating the account there, which the link
//!   verifies) joins the organisation.
//! * Organisation roles are separate from the site's roles (`roles`
//!   feature): they give no rights in the admin. Accounts made from an
//!   invitation get `[auth] default_roles`, as registration does.
//!
//! `[auth.organisations]` in `site.toml` ([`OrgConfig`]):
//!
//! ```toml
//! [auth.organisations]
//! creation = "anyone"          # or "staff": only site administrators make organisations
//! roles = ["member"]           # the site's roles besides owner and admin; the first is the default
//! invitation_days = 7
//! max_invitations_per_hour = 20   # per organisation
//! max_per_account = 10         # organisations one account may create
//! ```

pub mod sql;
pub mod web;

use anyhow::Context;
use engine_db::{Scope, Timestamp, Tx};
use engine_lifecycle::addressindex::Index;
use serde::{Deserialize, Serialize};

use crate::{Auth, AuthError, User, normalize_email, secret, valid_email};

/// The role that owns an organisation (exactly one per organisation).
pub const OWNER: &str = "owner";
/// The role that manages members and invitations.
pub const ADMIN: &str = "admin";
/// How long a hand-over offer stands.
pub const HANDOVER_DAYS: i64 = 7;
const INVITE_EVENT: &str = "org_invite";

/// `[auth.organisations]` settings.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OrgConfig {
    /// Who may create an organisation.
    #[serde(default)]
    pub creation: Creation,
    /// The site's roles besides `owner` and `admin`; the first is the
    /// default for invitations.
    #[serde(default = "default_roles")]
    pub roles: Vec<String>,
    /// How long an invitation link works.
    #[serde(default = "default_invitation_days")]
    pub invitation_days: u32,
    /// Invitations one organisation may send per hour.
    #[serde(default = "default_invitations_per_hour")]
    pub max_invitations_per_hour: i64,
    /// Organisations one account may create.
    #[serde(default = "default_per_account")]
    pub max_per_account: i64,
}

/// Who may create organisations.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Creation {
    /// Any signed-in account.
    #[default]
    Anyone,
    /// Site administrators only.
    Staff,
}

fn default_roles() -> Vec<String> {
    vec!["member".into()]
}
fn default_invitation_days() -> u32 {
    7
}
fn default_invitations_per_hour() -> i64 {
    20
}
fn default_per_account() -> i64 {
    10
}

impl Default for OrgConfig {
    fn default() -> Self {
        toml::from_str("").expect("defaults")
    }
}

/// Whether `s` has a role name's shape (as the database checks it).
pub fn valid_role_name(s: &str) -> bool {
    let mut c = s.chars();
    c.next().is_some_and(|f| f.is_ascii_lowercase())
        && s.len() <= 32
        && c.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
}

impl OrgConfig {
    /// Check the settings (called from [`crate::AuthConfig::from_site`]).
    pub fn check(&self) -> anyhow::Result<()> {
        if self.roles.is_empty() {
            anyhow::bail!("[auth.organisations] roles needs at least one role (e.g. \"member\")");
        }
        for (i, r) in self.roles.iter().enumerate() {
            if !valid_role_name(r) {
                anyhow::bail!(
                    "[auth.organisations] roles: `{r}` is not a role name (lower-case letters, \
                     digits, `_` and `-`, starting with a letter, up to 32)"
                );
            }
            if r == OWNER || r == ADMIN {
                anyhow::bail!(
                    "[auth.organisations] roles: `{r}` is the engine's own; list only the site's \
                     roles"
                );
            }
            if self.roles[..i].contains(r) {
                anyhow::bail!("[auth.organisations] roles: `{r}` is listed twice");
            }
        }
        if !(1..=90).contains(&self.invitation_days) {
            anyhow::bail!("[auth.organisations] invitation_days must be between 1 and 90");
        }
        if self.max_invitations_per_hour < 1 || self.max_per_account < 1 {
            anyhow::bail!(
                "[auth.organisations] max_invitations_per_hour and max_per_account must be at \
                 least 1"
            );
        }
        Ok(())
    }

    /// Every role an organisation member may have, the engine's first.
    pub fn all_roles(&self) -> Vec<&str> {
        [OWNER, ADMIN]
            .into_iter()
            .chain(self.roles.iter().map(String::as_str))
            .collect()
    }

    /// The role invitations offer unless told otherwise.
    pub fn default_role(&self) -> &str {
        self.roles.first().map_or("member", String::as_str)
    }

    fn known(&self, role: &str) -> bool {
        role == OWNER || role == ADMIN || self.roles.iter().any(|r| r == role)
    }
}

/// Whether `role` manages members and invitations.
pub fn manages(role: &str) -> bool {
    role == OWNER || role == ADMIN
}

/// One organisation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Organisation {
    pub id: i64,
    pub name: String,
    /// The member a hand-over is offered to (while the offer stands).
    pub handover_to: Option<i64>,
    pub created_at: String,
}

/// An organisation with the role of the account it was looked up for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Membership {
    pub organisation: Organisation,
    pub role: String,
}

/// A member of an organisation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Member {
    pub user_id: i64,
    pub email: String,
    pub name: String,
    pub role: String,
    #[serde(skip)]
    pub joined_at: Timestamp,
}

/// An invitation not accepted yet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Invitation {
    pub id: i64,
    pub email: String,
    pub role: String,
    pub created_at: String,
    pub expires_at: String,
    pub expired: bool,
}

/// What an invitation link offers (for the page that accepts it).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Offer {
    pub org_id: i64,
    pub org_name: String,
    pub email: String,
    pub role: String,
}

/// Who a subscription belongs to: the hook `payments` keys subscriptions
/// by (a person's own plan, or the organisation's). See
/// [`Auth::may_manage_subscription`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", content = "id", rename_all = "lowercase")]
pub enum Subscriber {
    Person(i64),
    Organisation(i64),
}

#[derive(sqlx::FromRow)]
struct OrgRow {
    id: i64,
    name: String,
    handover_to: Option<i64>,
    handover_until: Option<Timestamp>,
    created_at: Timestamp,
}

impl OrgRow {
    fn into_org(self, now: Timestamp) -> Organisation {
        let open = self.handover_until.is_some_and(|u| u > now);
        Organisation {
            id: self.id,
            name: self.name,
            handover_to: self.handover_to.filter(|_| open),
            created_at: self.created_at.iso(),
        }
    }
}

#[derive(sqlx::FromRow)]
struct OrgRoleRow {
    id: i64,
    name: String,
    handover_to: Option<i64>,
    handover_until: Option<Timestamp>,
    created_at: Timestamp,
    role: String,
}

#[derive(sqlx::FromRow)]
struct InvitationRow {
    id: i64,
    #[sqlx(flatten)]
    address: Invited,
    role: String,
    created_at: Timestamp,
    expires_at: Timestamp,
}

/// Invitations moved in one transaction.
const INVITATION_BATCH: i64 = 200;

#[derive(sqlx::FromRow)]
struct StoredInvitation {
    id: i64,
    #[sqlx(flatten)]
    address: Invited,
}

#[derive(sqlx::FromRow)]
struct OfferRow {
    org_id: i64,
    name: String,
    #[sqlx(flatten)]
    address: Invited,
    role: String,
}

/// An invitation's address as stored: there may be no account, so it is
/// sealed by the index key, bound to the link's hash.
#[derive(Debug, sqlx::FromRow)]
struct Invited {
    token_hash: Vec<u8>,
    email: Option<String>,
    email_sealed: Option<String>,
    index_key: Option<i64>,
}

/// An invitation's address in the form to store.
struct SealedAddress {
    sealed: Option<String>,
    hash: Option<Vec<u8>>,
    key: Option<i64>,
}

fn invitation_of(token_hash: &[u8]) -> String {
    let hex: String = token_hash.iter().map(|b| format!("{b:02x}")).collect();
    format!("engine_org_invitations.email:{hex}")
}

impl Invited {
    fn open(&self, index: &Index) -> anyhow::Result<String> {
        if let Some(e) = &self.email {
            return Ok(e.clone());
        }
        let (Some(s), Some(k)) = (&self.email_sealed, self.index_key) else {
            anyhow::bail!("an invitation has no address");
        };
        index
            .key(k)
            .context("no key for an invitation's address")?
            .open(&invitation_of(&self.token_hash), s)
    }
}

fn seal_address(index: &Index, token_hash: &[u8], email: &str) -> anyhow::Result<SealedAddress> {
    let Some(k) = index.keys.first() else {
        return Ok(SealedAddress {
            sealed: None,
            hash: None,
            key: None,
        });
    };
    Ok(SealedAddress {
        sealed: Some(k.seal(&invitation_of(token_hash), email)?),
        hash: Some(k.hash(email)),
        key: Some(k.id),
    })
}

/// The key of a transaction that reads or claims the invitation whose link
/// hashes to `hash`.
fn link_scope(hash: &[u8]) -> Scope {
    match <[u8; 32]>::try_from(hash) {
        Ok(h) => Scope::token(h),
        // Not a SHA-256: no key, so no invitation matches.
        Err(_) => Scope::default(),
    }
}

fn forbidden() -> AuthError {
    AuthError::invalid("organisation", "is not yours to change")
}

fn check_org_name(name: &str) -> Result<String, AuthError> {
    let name = name.trim();
    let n = name.chars().count();
    if n == 0 {
        return Err(AuthError::invalid("name", "is required"));
    }
    if n > 100 || name.chars().any(char::is_control) {
        return Err(AuthError::invalid(
            "name",
            "must be at most 100 characters, without control characters",
        ));
    }
    Ok(name.to_string())
}

impl Auth {
    /// The `[auth.organisations]` settings.
    pub fn org_config(&self) -> &OrgConfig {
        &self.config().organisations
    }

    /// Whether `user` may create organisations at all (the creation rule;
    /// the per-account limit is checked when creating).
    pub fn may_create_organisation(&self, user: &User) -> bool {
        user.active
            && match self.org_config().creation {
                Creation::Anyone => true,
                Creation::Staff => user.roles.iter().any(|r| r == ADMIN),
            }
    }

    /// Create an organisation owned by `owner`.
    pub async fn create_organisation(
        &self,
        owner: &User,
        name: &str,
    ) -> Result<Organisation, AuthError> {
        if !self.may_create_organisation(owner) {
            return Err(AuthError::invalid(
                "name",
                "only site administrators may create organisations here",
            ));
        }
        let name = check_org_name(name)?;
        let made: i64 = sql::ORGS_CREATED_BY
            .bind(owner.id)
            .scalar(self.db())
            .await?;
        if made >= self.org_config().max_per_account {
            return Err(AuthError::invalid(
                "name",
                format!(
                    "can't be added: an account may create at most {} organisations",
                    self.org_config().max_per_account
                ),
            ));
        }
        let now = Timestamp::now();
        let mut tx = self.db().begin().await?;
        let id: i64 = sql::INSERT_ORG
            .bind(name)
            .bind(owner.id)
            .bind(now)
            .scalar(&mut tx)
            .await?;
        tx.set_org(id).await?;
        sql::INSERT_MEMBER
            .bind(id)
            .bind(owner.id)
            .bind(OWNER)
            .bind(now)
            .execute(&mut tx)
            .await?;
        tx.commit().await?;
        self.organisation(id).await?.ok_or(AuthError::NotFound)
    }

    pub async fn organisation(&self, id: i64) -> anyhow::Result<Option<Organisation>> {
        let row: Option<OrgRow> = sql::ORG.bind(id).fetch_optional(self.db()).await?;
        Ok(row.map(|r| r.into_org(Timestamp::now())))
    }

    /// Rename an organisation (its owner or an admin).
    pub async fn rename_organisation(
        &self,
        org_id: i64,
        by: &User,
        name: &str,
    ) -> Result<(), AuthError> {
        self.manager_role(org_id, by).await?;
        let name = check_org_name(name)?;
        sql::RENAME_ORG
            .bind(org_id)
            .bind(name)
            .bind(Timestamp::now())
            .execute(self.db())
            .await?;
        Ok(())
    }

    /// The organisations `user_id` belongs to, by name.
    pub async fn organisations_of(&self, user_id: i64) -> anyhow::Result<Vec<Membership>> {
        let mut tx = self.db().begin_scoped(Scope::user(user_id)).await?;
        let rows: Vec<OrgRoleRow> = sql::ORGS_OF.bind(user_id).fetch_all(&mut tx).await?;
        tx.commit().await?;
        let now = Timestamp::now();
        Ok(rows
            .into_iter()
            .map(|r| Membership {
                role: r.role,
                organisation: OrgRow {
                    id: r.id,
                    name: r.name,
                    handover_to: r.handover_to,
                    handover_until: r.handover_until,
                    created_at: r.created_at,
                }
                .into_org(now),
            })
            .collect())
    }

    /// `user_id`'s role in `org_id`, or `None` for a non-member: the check
    /// a site's own handlers make.
    pub async fn org_role(&self, org_id: i64, user_id: i64) -> anyhow::Result<Option<String>> {
        let mut tx = self.org_tx(org_id).await?;
        let role = sql::MEMBER_ROLE
            .bind(org_id)
            .bind(user_id)
            .scalar_opt(&mut tx)
            .await?;
        tx.commit().await?;
        Ok(role)
    }

    /// The members of `org_id`: the owner, the admins, then by address
    /// (sorted here: addresses are stored sealed).
    pub async fn members(&self, org_id: i64) -> anyhow::Result<Vec<Member>> {
        let mut tx = self.org_tx(org_id).await?;
        let rows: Vec<(i64, String, Timestamp)> =
            sql::MEMBERS.bind(org_id).fetch_all(&mut tx).await?;
        tx.commit().await?;
        let people = self.people(rows.iter().map(|r| r.0).collect()).await?;
        let mut members: Vec<Member> = rows
            .into_iter()
            .filter_map(|(user_id, role, joined_at)| {
                let p = people.get(user_id)?;
                Some(Member {
                    user_id,
                    email: p.email.clone(),
                    name: p.name.clone(),
                    role,
                    joined_at,
                })
            })
            .collect();
        members.sort_by(|a, b| {
            let of = |m: &Member| (m.role != OWNER, m.role != ADMIN);
            of(a).cmp(&of(b)).then_with(|| a.email.cmp(&b.email))
        });
        Ok(members)
    }

    /// A transaction keyed to `org_id` for row-level security
    /// ([`engine_db::scope`]): it sees and writes that organisation's rows
    /// only. In the accounts' database, for the engine's own reads; a site's
    /// handlers have [`Auth::in_organisation`].
    async fn org_tx(&self, org_id: i64) -> Result<Tx, sqlx::Error> {
        self.db().begin_scoped(Scope::org(org_id)).await
    }

    /// For a site's handlers: a transaction keyed to `org_id` (its
    /// organisation-owned tables, made with `engine_org_rows`, show that
    /// organisation's rows only) and `user`'s role there; refused unless
    /// `user` is an active member. The transaction is on the site's own
    /// database, where those tables are; the membership is read just before
    /// it, in the accounts'. Commit it after the writes.
    pub async fn in_organisation(
        &self,
        org_id: i64,
        user: &User,
    ) -> Result<(Tx, String), AuthError> {
        if !user.active {
            return Err(forbidden());
        }
        // Its connection is back in the pool before the next is taken.
        let role = self.org_role(org_id, user.id).await?;
        let role = role.ok_or_else(forbidden)?;
        let tx = self.site().begin_scoped(Scope::org(org_id)).await?;
        Ok((tx, role))
    }

    /// `by`'s role when it manages `org_id`, else an error.
    async fn manager_role(&self, org_id: i64, by: &User) -> Result<String, AuthError> {
        match self.org_role(org_id, by.id).await? {
            Some(r) if manages(&r) && by.active => Ok(r),
            _ => Err(forbidden()),
        }
    }

    /// Who may manage a subscription: a person their own; an
    /// organisation's its owner and its admins (spec "Organisations and
    /// teams"; members never).
    pub async fn may_manage_subscription(
        &self,
        user: &User,
        subscriber: Subscriber,
    ) -> anyhow::Result<bool> {
        Ok(user.active
            && match subscriber {
                Subscriber::Person(id) => id == user.id,
                Subscriber::Organisation(org) => self
                    .org_role(org, user.id)
                    .await?
                    .as_deref()
                    .is_some_and(manages),
            })
    }

    // ----- invitations -------------------------------------------------------

    /// Invite `email` to `org_id` with `role` (the default role when
    /// `None`) and send the `org_invitation` message. Inviting an address
    /// again replaces its open invitation. Only the owner invites admins.
    pub async fn invite(
        &self,
        org_id: i64,
        by: &User,
        email: &str,
        role: Option<&str>,
    ) -> Result<Invitation, AuthError> {
        let by_role = self.manager_role(org_id, by).await?;
        let cfg = self.org_config();
        let role = role.filter(|r| !r.is_empty()).unwrap_or(cfg.default_role());
        if role == OWNER || !cfg.known(role) {
            return Err(AuthError::invalid(
                "role",
                "is not a role invitations can give",
            ));
        }
        if role == ADMIN && by_role != OWNER {
            return Err(AuthError::invalid(
                "role",
                "admin is given only by the owner",
            ));
        }
        let email = normalize_email(email);
        if !valid_email(&email) {
            return Err(AuthError::invalid("email", "is not a valid email address"));
        }
        // Asked with and without an account.
        let account = self.id_by_email(&email).await?;
        let account = account.unwrap_or(crate::accounts::NO_USER);
        if self.org_role(org_id, account).await?.is_some() {
            return Err(AuthError::invalid(
                "email",
                "already belongs to this organisation",
            ));
        }
        let key = crate::signin::LimitKey::new(format!("org:{org_id}"));
        if self.recent(INVITE_EVENT, &key, 60).await? >= cfg.max_invitations_per_hour {
            return Err(AuthError::Limited);
        }
        self.record(INVITE_EVENT, &[key]).await?;
        let org = self
            .organisation(org_id)
            .await?
            .ok_or(AuthError::NotFound)?;
        let token = secret::token();
        let now = Timestamp::now();
        let days = i64::from(cfg.invitation_days);
        let expires = now.plus_minutes(days * 24 * 60);
        let hash = secret::hash_token(&token);
        let mut index = self.index().await?;
        let mut tx = self.org_tx(org_id).await?;
        while !self.user_keys().hold_index(&mut tx, &index).await? {
            drop(tx);
            self.user_keys().forget_index();
            index = self.index().await?;
            tx = self.org_tx(org_id).await?;
        }
        let address = seal_address(&index, &hash, &email)?;
        sql::PRUNE_INVITATIONS
            .bind(org_id)
            .bind(now.minus_days(30))
            .execute(&mut tx)
            .await?;
        sql::DROP_OPEN_INVITATION
            .bind(org_id)
            .bind(index.hashes(&email))
            .bind(index.plain(&email))
            .execute(&mut tx)
            .await?;
        let id: i64 = sql::INSERT_INVITATION
            .bind(&hash)
            .bind(org_id)
            .bind(index.plain(&email))
            .bind(role)
            .bind(by.id)
            .bind(now)
            .bind(expires)
            .bind(address.sealed)
            .bind(address.hash)
            .bind(address.key)
            .scalar(&mut tx)
            .await?;
        tx.commit().await?;
        let link = format!("{}/account/invitation/?token={token}", self.public_url());
        let msg = crate::notify::Message {
            to: email.clone(),
            to_name: String::new(),
            template: "org_invitation".into(),
            data: serde_json::json!({
                "link": link,
                "organisation": org.name,
                "inviter": by.display_name(),
                "role": role,
                "valid_days": days,
            }),
        };
        if let Err(e) = self.notifier().send(msg).await {
            eprintln!("auth: could not send the invitation: {e:#}");
        }
        Ok(Invitation {
            id,
            email,
            role: role.to_string(),
            created_at: now.iso(),
            expires_at: expires.iso(),
            expired: false,
        })
    }

    /// `org_id`'s invitations not accepted yet, newest first (expired ones
    /// too, marked, until they are pruned).
    pub async fn invitations(&self, org_id: i64) -> anyhow::Result<Vec<Invitation>> {
        let mut tx = self.org_tx(org_id).await?;
        let rows: Vec<InvitationRow> = sql::OPEN_INVITATIONS
            .bind(org_id)
            .fetch_all(&mut tx)
            .await?;
        tx.commit().await?;
        let now = Timestamp::now();
        let index = self.index().await?;
        rows.into_iter()
            .map(|r| {
                Ok(Invitation {
                    id: r.id,
                    email: r.address.open(&index)?,
                    role: r.role,
                    created_at: r.created_at.iso(),
                    expires_at: r.expires_at.iso(),
                    expired: r.expires_at <= now,
                })
            })
            .collect()
    }

    /// Withdraw an invitation (its link stops working).
    pub async fn revoke_invitation(
        &self,
        org_id: i64,
        by: &User,
        invitation_id: i64,
    ) -> Result<bool, AuthError> {
        self.manager_role(org_id, by).await?;
        let mut tx = self.org_tx(org_id).await?;
        let n = sql::DELETE_INVITATION
            .bind(org_id)
            .bind(invitation_id)
            .execute(&mut tx)
            .await?;
        tx.commit().await?;
        Ok(n > 0)
    }

    /// What the invitation link `token` offers, while it is open.
    pub async fn invitation_offer(&self, token: &str) -> anyhow::Result<Option<Offer>> {
        if !secret::is_token(token) {
            return Ok(None);
        }
        let hash = secret::hash_token(token);
        let mut tx = self.db().begin_scoped(link_scope(&hash)).await?;
        let row: Option<OfferRow> = sql::INVITATION_BY_TOKEN
            .bind(&hash)
            .bind(Timestamp::now())
            .fetch_optional(&mut tx)
            .await?;
        tx.commit().await?;
        let Some(r) = row else { return Ok(None) };
        let email = r.address.open(&*self.index().await?)?;
        Ok(Some(Offer {
            org_id: r.org_id,
            org_name: r.name,
            email,
            role: r.role,
        }))
    }

    /// Accept the invitation `token` as `user`, whose address must be the
    /// invited one. The link proves the address, so it is marked verified.
    /// Returns the organisation joined.
    pub async fn accept_invitation(
        &self,
        token: &str,
        user: &User,
    ) -> Result<Organisation, AuthError> {
        let gone = || AuthError::invalid("token", "is unknown, used or expired");
        if !secret::is_token(token) || !user.active {
            return Err(gone());
        }
        let now = Timestamp::now();
        let hash = secret::hash_token(token);
        let index = self.index().await?;
        let mut tx = self.db().begin_scoped(link_scope(&hash)).await?;
        let claimed: Option<(i64, String)> = sql::CLAIM_INVITATION
            .bind(&hash)
            .bind(now)
            .bind(user.id)
            .bind(index.hashes(&user.email))
            .bind(index.plain(&user.email))
            .fetch_optional(&mut tx)
            .await?;
        let Some((org_id, role)) = claimed else {
            return Err(gone());
        };
        tx.set_org(org_id).await?;
        sql::INSERT_MEMBER
            .bind(org_id)
            .bind(user.id)
            .bind(role)
            .bind(now)
            .execute(&mut tx)
            .await?;
        tx.commit().await?;
        if !user.email_verified {
            self.mark_verified(user.id).await?;
        }
        self.organisation(org_id).await?.ok_or(AuthError::NotFound)
    }

    /// Create the invited address's account (name and password from the
    /// invitation page) and accept the invitation with it, as one step.
    /// Works with registration closed: the link is the permission.
    pub async fn accept_invitation_new(
        &self,
        token: &str,
        name: &str,
        password: &str,
    ) -> Result<(User, Organisation), AuthError> {
        let offer = self
            .invitation_offer(token)
            .await?
            .ok_or_else(|| AuthError::invalid("token", "is unknown, used or expired"))?;
        let roles = self.config().default_roles.clone();
        let by = engine_lifecycle::Actor::system("invitation");
        let user = self
            .create_account(&offer.email, name, Some(password), &roles, true, &by)
            .await?;
        let org = self.accept_invitation(token, &user).await?;
        Ok((user, org))
    }

    // ----- moving (crate::sealing) ---------------------------------------------

    /// Seal `org_id`'s invitations under the current index key; `clear`
    /// also empties their plain addresses.
    pub(crate) async fn seal_invitations_of(
        &self,
        index: &Index,
        org_id: i64,
        clear: bool,
    ) -> anyhow::Result<()> {
        loop {
            let mut tx = self.org_tx(org_id).await?;
            let rows: Vec<StoredInvitation> = sql::INVITATIONS_TO_SEAL
                .bind(org_id)
                .bind(index.keys.first().map(|k| k.id))
                .bind(clear)
                .bind(INVITATION_BATCH)
                .fetch_all(&mut tx)
                .await?;
            for r in &rows {
                let email = r.address.open(index)?;
                let a = seal_address(index, &r.address.token_hash, &email)?;
                sql::STORE_INVITATION
                    .bind(r.id)
                    .bind(r.address.email.as_deref().filter(|_| !clear))
                    .bind(a.sealed)
                    .bind(a.hash)
                    .bind(a.key)
                    .execute(&mut tx)
                    .await?;
            }
            tx.commit().await?;
            if rows.is_empty() {
                return Ok(());
            }
        }
    }

    /// Store `org_id`'s invitations' addresses plain again.
    pub(crate) async fn unseal_invitations_of(
        &self,
        index: &Index,
        org_id: i64,
    ) -> anyhow::Result<()> {
        loop {
            let mut tx = self.org_tx(org_id).await?;
            let rows: Vec<StoredInvitation> = sql::SEALED_INVITATIONS
                .bind(org_id)
                .bind(INVITATION_BATCH)
                .fetch_all(&mut tx)
                .await?;
            for r in &rows {
                sql::STORE_INVITATION
                    .bind(r.id)
                    .bind(r.address.open(index)?)
                    .bind(None::<String>)
                    .bind(None::<Vec<u8>>)
                    .bind(None::<i64>)
                    .execute(&mut tx)
                    .await?;
            }
            tx.commit().await?;
            if rows.is_empty() {
                return Ok(());
            }
        }
    }

    // ----- members -----------------------------------------------------------

    /// Give a member another role. Nobody changes the owner's role (that is
    /// a hand-over); only the owner makes or unmakes admins.
    pub async fn set_org_role(
        &self,
        org_id: i64,
        by: &User,
        user_id: i64,
        role: &str,
    ) -> Result<(), AuthError> {
        let by_role = self.manager_role(org_id, by).await?;
        if role == OWNER || !self.org_config().known(role) {
            return Err(AuthError::invalid(
                "role",
                "is not a role members can be given",
            ));
        }
        let current = self
            .org_role(org_id, user_id)
            .await?
            .ok_or(AuthError::NotFound)?;
        if current == OWNER {
            return Err(AuthError::invalid(
                "role",
                "of the owner changes only by a hand-over",
            ));
        }
        if (role == ADMIN || current == ADMIN) && by_role != OWNER {
            return Err(AuthError::invalid(
                "role",
                "admin is given or taken only by the owner",
            ));
        }
        let mut tx = self.org_tx(org_id).await?;
        sql::SET_MEMBER_ROLE
            .bind(org_id)
            .bind(user_id)
            .bind(role)
            .execute(&mut tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Remove a member (`by` itself: leaving). The owner can't be removed
    /// and can't leave (hand the organisation over first); only the owner
    /// removes admins.
    pub async fn remove_member(
        &self,
        org_id: i64,
        by: &User,
        user_id: i64,
    ) -> Result<(), AuthError> {
        let current = self
            .org_role(org_id, user_id)
            .await?
            .ok_or(AuthError::NotFound)?;
        if current == OWNER {
            return Err(AuthError::invalid(
                "member",
                "is the owner: hand the organisation over first",
            ));
        }
        if by.id != user_id {
            let by_role = self.manager_role(org_id, by).await?;
            if current == ADMIN && by_role != OWNER {
                return Err(AuthError::invalid(
                    "member",
                    "is an admin: only the owner removes admins",
                ));
            }
        }
        let mut tx = self.org_tx(org_id).await?;
        sql::DELETE_MEMBER
            .bind(org_id)
            .bind(user_id)
            .execute(&mut tx)
            .await?;
        // An offer to someone who left lapses.
        let org: Option<OrgRow> = sql::LOCK_ORG.bind(org_id).fetch_optional(&mut tx).await?;
        if org.is_some_and(|o| o.handover_to == Some(user_id)) {
            sql::SET_HANDOVER
                .bind(org_id)
                .bind(None::<i64>)
                .bind(None::<Timestamp>)
                .bind(Timestamp::now())
                .execute(&mut tx)
                .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    // ----- hand-over ---------------------------------------------------------

    /// The owner offers the organisation to member `to` (valid
    /// [`HANDOVER_DAYS`]) and the `org_handover` message tells them. A new
    /// offer replaces an earlier one.
    pub async fn offer_handover(&self, org_id: i64, by: &User, to: i64) -> Result<(), AuthError> {
        if self.manager_role(org_id, by).await? != OWNER {
            return Err(AuthError::invalid(
                "member",
                "only the owner hands the organisation over",
            ));
        }
        if to == by.id || self.org_role(org_id, to).await?.is_none() {
            return Err(AuthError::invalid(
                "member",
                "must be another member of the organisation",
            ));
        }
        let target = self.user(to).await?.ok_or(AuthError::NotFound)?;
        if !target.active {
            return Err(AuthError::invalid("member", "has a deactivated account"));
        }
        let now = Timestamp::now();
        sql::SET_HANDOVER
            .bind(org_id)
            .bind(to)
            .bind(now.plus_minutes(HANDOVER_DAYS * 24 * 60))
            .bind(now)
            .execute(self.db())
            .await?;
        let org = self
            .organisation(org_id)
            .await?
            .ok_or(AuthError::NotFound)?;
        let msg = crate::notify::Message {
            to: target.email.clone(),
            to_name: target.name.clone(),
            template: "org_handover".into(),
            data: serde_json::json!({
                "link": format!("{}/account/organisations/{org_id}/", self.public_url()),
                "organisation": org.name,
                "owner": by.display_name(),
                "valid_days": HANDOVER_DAYS,
            }),
        };
        if let Err(e) = self.notifier().send(msg).await {
            eprintln!("auth: could not send the hand-over message: {e:#}");
        }
        Ok(())
    }

    /// Withdraw (the owner) or decline (the member offered it) a hand-over.
    pub async fn cancel_handover(&self, org_id: i64, by: &User) -> Result<(), AuthError> {
        let org = self
            .organisation(org_id)
            .await?
            .ok_or(AuthError::NotFound)?;
        let owner = self.org_role(org_id, by.id).await?.as_deref() == Some(OWNER);
        if !owner && org.handover_to != Some(by.id) {
            return Err(forbidden());
        }
        sql::SET_HANDOVER
            .bind(org_id)
            .bind(None::<i64>)
            .bind(None::<Timestamp>)
            .bind(Timestamp::now())
            .execute(self.db())
            .await?;
        Ok(())
    }

    /// The member offered the organisation takes it: they become its
    /// owner and the owner becomes an admin, in one transaction.
    pub async fn accept_handover(&self, org_id: i64, by: &User) -> Result<(), AuthError> {
        if !by.active {
            return Err(forbidden());
        }
        let now = Timestamp::now();
        let mut tx = self.org_tx(org_id).await?;
        let org: OrgRow = sql::LOCK_ORG
            .bind(org_id)
            .fetch_optional(&mut tx)
            .await?
            .ok_or(AuthError::NotFound)?;
        let open = org.handover_until.is_some_and(|u| u > now);
        if org.handover_to != Some(by.id) || !open {
            return Err(AuthError::invalid(
                "organisation",
                "has no hand-over offered to you (it may have expired)",
            ));
        }
        let members: Vec<(i64, String, Timestamp)> =
            sql::MEMBERS.bind(org_id).fetch_all(&mut tx).await?;
        let old = members
            .iter()
            .find(|m| m.1 == OWNER)
            .map(|m| m.0)
            .context("an organisation without an owner")?;
        if !members.iter().any(|m| m.0 == by.id) {
            return Err(forbidden());
        }
        // The old owner first: one owner at a time (a unique index).
        for (user, role) in [(old, ADMIN), (by.id, OWNER)] {
            sql::SET_MEMBER_ROLE
                .bind(org_id)
                .bind(user)
                .bind(role)
                .execute(&mut tx)
                .await?;
        }
        sql::SET_HANDOVER
            .bind(org_id)
            .bind(None::<i64>)
            .bind(None::<Timestamp>)
            .bind(now)
            .execute(&mut tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_defaults_and_checks() {
        let c = OrgConfig::default();
        c.check().unwrap();
        assert_eq!(c.default_role(), "member");
        assert_eq!(c.all_roles(), ["owner", "admin", "member"]);
        assert_eq!(c.creation, Creation::Anyone);
        for bad in [
            "roles = []",
            "roles = [\"owner\"]",
            "roles = [\"Admin X\"]",
            "roles = [\"a\", \"a\"]",
            "invitation_days = 0",
            "max_per_account = 0",
        ] {
            let c: OrgConfig = toml::from_str(bad).unwrap();
            assert!(c.check().is_err(), "{bad}");
        }
        assert!(toml::from_str::<OrgConfig>("rolez = []").is_err());
        let c: OrgConfig =
            toml::from_str("creation = \"staff\"\nroles = [\"viewer\", \"billing\"]").unwrap();
        c.check().unwrap();
        assert_eq!(c.default_role(), "viewer");
        assert!(c.known("billing") && c.known("admin") && !c.known("member"));
    }

    #[test]
    fn role_names_and_subscribers() {
        assert!(valid_role_name("member") && valid_role_name("a-b_2"));
        assert!(!valid_role_name("") && !valid_role_name("2a") && !valid_role_name("A"));
        assert!(manages("owner") && manages("admin") && !manages("member"));
        let s = serde_json::to_string(&Subscriber::Organisation(4)).unwrap();
        assert_eq!(s, r#"{"kind":"organisation","id":4}"#);
    }
}
