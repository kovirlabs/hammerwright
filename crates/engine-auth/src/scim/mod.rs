//! SCIM 2.0 provisioning (RFC 7643, RFC 7644; `roles` feature,
//! `[auth.scim] enabled = true`): an identity provider makes, changes and
//! blocks accounts, and keeps groups that give roles ([`crate::groups`]).
//!
//! * [`request`]: what a client says, read;
//! * [`web`]: the routes, tokens and limits.
//!
//! A client sees and changes only the accounts it made. One that was there
//! before is never handed to it for having the same address: making it is
//! refused, as a provider's sign-in is ([`crate::sso`]). An account that holds
//! a privileged role is not changed or blocked, whoever made it; the request
//! is refused, audited and raised as an alert. See DECISIONS.md, "SCIM and
//! roles from groups".

pub mod request;
pub mod sql;
pub mod web;

use std::collections::{BTreeSet, HashMap};

use base64::Engine as _;
use engine_db::Timestamp;
use engine_lifecycle::Actor;
use engine_lifecycle::keysource::Wrapped;
use engine_lifecycle::userkeys::{SCIM_EXTERNAL_ID, SealedRow};
use serde::Serialize;
use serde_json::{Map, Value as Json, json};

use crate::groups::{self, SCIM, entry, lock_accounts};
use crate::recheck::CHANGE_MINUTES;
use crate::{Auth, AuthError, Session, User, UserChanges, normalize_email, valid_email};
use request::{GroupOp, UserInput};

/// The most resources on one page.
pub const MAX_PAGE: i64 = 100;
/// The most members of one group.
pub const MAX_MEMBERS: usize = 10_000;
/// The most tokens that work at the same time: one for each client, and the
/// next beside it while it changes.
const MAX_TOKENS: i64 = 10;
/// How often a change is tried again on what another one just wrote.
const MAX_TRIES: usize = 8;

/// A refusal, as SCIM words it.
#[derive(Debug)]
pub struct ScimError {
    pub status: u16,
    /// RFC 7644's `scimType`.
    pub kind: Option<&'static str>,
    pub detail: String,
    pub retry_after: Option<u64>,
}

impl ScimError {
    fn new(status: u16, kind: Option<&'static str>, detail: impl Into<String>) -> Self {
        ScimError {
            status,
            kind,
            detail: detail.into(),
            retry_after: None,
        }
    }

    pub(crate) fn bad(kind: &'static str, detail: impl Into<String>) -> Self {
        Self::new(400, Some(kind), detail)
    }

    fn taken(detail: &str) -> Self {
        Self::new(409, Some("uniqueness"), detail)
    }

    fn not_found() -> Self {
        Self::new(404, None, "There is no such resource.")
    }

    fn later(status: u16, detail: &str, seconds: u64) -> Self {
        ScimError {
            retry_after: Some(seconds),
            ..Self::new(status, None, detail)
        }
    }
}

impl From<anyhow::Error> for ScimError {
    fn from(e: anyhow::Error) -> Self {
        eprintln!("scim: {e:#}");
        if engine_db::health::is_unavailable_any(&e) {
            return Self::later(503, "The database is unavailable; try again shortly.", 30);
        }
        Self::new(500, None, "The server could not finish this request.")
    }
}

impl From<sqlx::Error> for ScimError {
    fn from(e: sqlx::Error) -> Self {
        anyhow::Error::from(e).into()
    }
}

impl From<AuthError> for ScimError {
    fn from(e: AuthError) -> Self {
        match e {
            // Only a taken address says so; the others are about its shape.
            AuthError::Invalid(v) if v.iter().any(|(_, m)| m.starts_with("is already")) => {
                Self::taken("Another account has this userName.")
            }
            AuthError::Invalid(_) => Self::bad("invalidValue", e.to_string()),
            AuthError::NotFound => Self::not_found(),
            e => e.into_anyhow().into(),
        }
    }
}

type Result<T, E = ScimError> = std::result::Result<T, E>;

/// An account as its client sees it.
#[derive(Debug, Clone)]
pub struct ScimUser {
    pub user: User,
    /// Empty: none.
    pub external_id: String,
    /// Its groups: id and name.
    pub groups: Vec<(i64, String)>,
    /// Blocked by the client.
    blocked: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct ScimGroup {
    pub id: i64,
    pub name: String,
    pub external_id: Option<String>,
}

/// A token, without its secret.
#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct ScimToken {
    pub id: i64,
    pub name: String,
    /// Its first characters, to tell tokens apart.
    pub prefix: String,
    pub created_at: Timestamp,
    pub last_used_at: Option<Timestamp>,
    pub revoked_at: Option<Timestamp>,
}

const PREFIX: &str = "scim_";

fn looks_like_token(s: &str) -> bool {
    s.strip_prefix(PREFIX).is_some_and(|r| {
        r.len() == 43
            && r.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    })
}

fn sha256(s: &str) -> Vec<u8> {
    ring::digest::digest(&ring::digest::SHA256, s.as_bytes())
        .as_ref()
        .to_vec()
}

fn external_hash(s: &str) -> Option<Vec<u8>> {
    (!s.is_empty()).then(|| sha256(s))
}

fn is_unique(e: &sqlx::Error) -> bool {
    e.as_database_error()
        .is_some_and(|d| d.is_unique_violation())
}

/// What becomes of the account besides what the client says about it.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Fate {
    Stay,
    /// DELETE: blocked, and gone for the client.
    Delete,
    /// Made again by the client that deleted it.
    Restore,
}

impl Auth {
    // ----- tokens ---------------------------------------------------------------

    /// Make a token; returns its secret, which is not stored. Only for an
    /// administrator who has just used a passkey.
    pub async fn create_scim_token(
        &self,
        s: &Session,
        name: &str,
        actor: &Actor,
    ) -> Result<String, AuthError> {
        if !s.access.is_admin() {
            return Err(AuthError::invalid("name", "needs an administrator"));
        }
        let with_passkey = s
            .checked_with
            .as_deref()
            .is_some_and(|w| w.starts_with("passkey:"));
        if !with_passkey || !s.checked_within(CHANGE_MINUTES) {
            return Err(AuthError::invalid(
                "recheck",
                "needs a fresh check of your passkey",
            ));
        }
        if !self.config().scim.enabled {
            return Err(AuthError::invalid("name", "SCIM is not turned on"));
        }
        let name = name.trim();
        if name.is_empty() || name.chars().count() > 100 || name.chars().any(char::is_control) {
            return Err(AuthError::invalid("name", "must be 1 to 100 characters"));
        }
        let live: i64 = sql::LIVE_TOKENS.q().scalar(self.db()).await?;
        if live >= MAX_TOKENS {
            return Err(AuthError::invalid(
                "name",
                "there are 10 tokens already; revoke one first",
            ));
        }
        let raw = crate::secret::random_bytes(32);
        let secret = format!(
            "{PREFIX}{}",
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(raw)
        );
        let mut tx = self.db().begin().await?;
        let id: i64 = sql::INSERT_TOKEN
            .bind(name)
            .bind(sha256(&secret))
            .bind(&secret[..PREFIX.len() + 6])
            .bind(s.user.id)
            .bind(Timestamp::now())
            .scalar(&mut tx)
            .await?;
        let e = entry(
            actor,
            "create",
            "scim_token",
            id,
            json!({ "name": name }),
            "",
        );
        crate::outbox::audit(&mut tx, &e).await?;
        tx.commit().await?;
        self.relay_now().await;
        Ok(secret)
    }

    /// The tokens that work first, then the revoked ones, newest first.
    pub async fn scim_tokens(&self) -> anyhow::Result<Vec<ScimToken>> {
        Ok(sql::TOKENS.q().fetch_all(self.db()).await?)
    }

    /// Revoke a token; it ends with the next request.
    pub async fn revoke_scim_token(&self, id: i64, actor: &Actor) -> Result<(), AuthError> {
        let mut tx = self.db().begin().await?;
        let name: Option<String> = sql::REVOKE_TOKEN
            .bind(id)
            .bind(Timestamp::now())
            .scalar_opt(&mut tx)
            .await?;
        let name = name.ok_or(AuthError::NotFound)?;
        let e = entry(
            actor,
            "revoke",
            "scim_token",
            id,
            json!({ "name": name }),
            "",
        );
        crate::outbox::audit(&mut tx, &e).await?;
        tx.commit().await?;
        self.relay_now().await;
        Ok(())
    }

    /// Revoke every token (the control room's "revoke all").
    pub async fn revoke_every_scim_token(&self) -> anyhow::Result<u64> {
        Ok(sql::REVOKE_TOKENS
            .bind(Timestamp::now())
            .execute(self.db())
            .await?)
    }

    /// The live token with this secret: its id and name.
    pub(crate) async fn scim_token(&self, secret: &str) -> anyhow::Result<Option<(i64, String)>> {
        if !looks_like_token(secret) {
            return Ok(None);
        }
        let found: Option<(i64, String)> = sql::TOKEN
            .bind(sha256(secret))
            .fetch_optional(self.db())
            .await?;
        if let Some((id, _)) = &found {
            let now = Timestamp::now();
            let touched = sql::TOUCH_TOKEN
                .bind(*id)
                .bind(now)
                .bind(now.minus_minutes(1))
                .execute(self.db())
                .await;
            engine_db::health::unless_moving(touched)?;
        }
        Ok(found)
    }

    // ----- accounts -------------------------------------------------------------

    /// The client's accounts among `ids`, by id, with one question to the
    /// key source for each kind of value.
    async fn scim_users_of(&self, ids: &[i64]) -> Result<Vec<ScimUser>> {
        type Row = (i64, String, bool, Option<String>, Option<String>);
        let rows: Vec<Row> = sql::USERS.bind(ids).fetch_all(self.db()).await?;
        if rows.is_empty() {
            return Ok(Vec::new());
        }
        let ids: Vec<i64> = rows.iter().map(|r| r.0).collect();
        let blocked: HashMap<i64, bool> = rows.iter().map(|r| (r.0, r.2)).collect();
        let sealed = rows
            .into_iter()
            .map(|(user_id, external_id, _, key_id, wrapped)| SealedRow {
                user_id,
                key: key_id
                    .zip(wrapped)
                    .map(|(key_id, wrapped)| Wrapped { key_id, wrapped }),
                values: [(SCIM_EXTERNAL_ID, external_id)],
            })
            .collect();
        let opened = self.user_keys().open_rows(sealed).await;
        let mut external = HashMap::new();
        for (id, r) in ids.iter().zip(opened) {
            let [x] = r?;
            external.insert(*id, x);
        }
        let mut groups: HashMap<i64, Vec<(i64, String)>> = HashMap::new();
        let of: Vec<(i64, i64, String)> = sql::GROUPS_OF
            .bind(ids.as_slice())
            .fetch_all(self.db())
            .await?;
        for (user, id, name) in of {
            groups.entry(user).or_default().push((id, name));
        }
        let mut out = Vec::with_capacity(ids.len());
        for user in self.users_of(&ids).await? {
            // An address that can't be opened now is an error, not a name.
            user.address()?;
            out.push(ScimUser {
                external_id: external.remove(&user.id).unwrap_or_default(),
                groups: groups.remove(&user.id).unwrap_or_default(),
                blocked: blocked.get(&user.id).copied().unwrap_or_default(),
                user,
            });
        }
        Ok(out)
    }

    pub async fn scim_user(&self, id: i64) -> Result<ScimUser> {
        self.scim_users_of(&[id])
            .await?
            .pop()
            .ok_or_else(ScimError::not_found)
    }

    /// `limit` accounts after the first `skip`, by id, and how many there are.
    pub async fn scim_users(&self, skip: i64, limit: i64) -> Result<(Vec<ScimUser>, i64)> {
        let total: i64 = sql::USER_COUNT.q().scalar(self.db()).await?;
        if limit == 0 || skip >= total {
            return Ok((Vec::new(), total));
        }
        let ids: Vec<i64> = sql::USER_PAGE
            .bind(skip)
            .bind(limit)
            .scalars(self.db())
            .await?;
        Ok((self.scim_users_of(&ids).await?, total))
    }

    /// The one account a filter finds. One that isn't the client's is not
    /// found, so that no client takes it for its own.
    pub async fn find_scim_user(&self, attribute: &str, value: &str) -> Result<Option<ScimUser>> {
        let id = match attribute {
            "id" => request::id(value),
            "username" => self.id_by_email(value).await?,
            "externalid" => self.scim_by_external_id(value).await?.map(|(id, _)| id),
            _ => {
                return Err(ScimError::bad(
                    "invalidFilter",
                    "users are found by `userName`, `externalId` or `id`",
                ));
            }
        };
        match id {
            Some(id) => Ok(self.scim_users_of(&[id]).await?.pop()),
            None => Ok(None),
        }
    }

    /// The account with this external id, and whether it is deleted.
    async fn scim_by_external_id(&self, external_id: &str) -> Result<Option<(i64, bool)>> {
        let Some(hash) = external_hash(external_id) else {
            return Ok(None);
        };
        Ok(sql::BY_EXTERNAL_ID
            .bind(hash)
            .fetch_optional(self.db())
            .await?)
    }

    pub async fn create_scim_user(&self, by: &Actor, input: &UserInput) -> Result<ScimUser> {
        let Some(address) = input.user_name.as_deref().filter(|u| !u.is_empty()) else {
            return Err(ScimError::bad("invalidValue", "`userName` is required"));
        };
        check_address(address)?;
        let external_id = input.external_id.as_deref().unwrap_or("");
        match self.scim_by_external_id(external_id).await? {
            Some((_, false)) => return Err(taken_external_id()),
            // The same person, by the client's own lasting id.
            Some((id, true)) => {
                self.leave_scim_groups(by, id).await?;
                return self.change_scim_user(by, id, input, Fate::Restore).await;
            }
            None => {}
        }
        let name = input.name().unwrap_or_default();
        let roles = &self.config().default_roles;
        let new = self.check_account(address, &name, None, roles).await?;
        let Some((mut tx, id, stored)) = self.begin_account(new, roles, true, external_id).await?
        else {
            return Err(ScimError::taken(
                "Another account has this userName. If it isn't one of this client's, its owner \
                 keeps it: SCIM never takes over an account by its address.",
            ));
        };
        let blocked = input.active == Some(false);
        let made = sql::INSERT_USER
            .bind(id)
            .bind(stored)
            .bind(external_hash(external_id))
            .bind(blocked)
            .execute(&mut tx)
            .await?;
        if made == 0 {
            return Err(taken_external_id());
        }
        if blocked {
            sql::BLOCK_NEW.bind(id).execute(&mut tx).await?;
        }
        let change = json!({ "source": SCIM, "active": !blocked, "roles": roles });
        crate::outbox::audit(&mut tx, &entry(by, "create", "user", id, change, "SCIM")).await?;
        tx.commit().await?;
        self.relay_now().await;
        self.scim_user(id).await
    }

    /// Change an account to what a PUT or PATCH says. What is so already is
    /// not written, so a client that sends everything again changes nothing.
    pub async fn update_scim_user(
        &self,
        by: &Actor,
        id: i64,
        input: &UserInput,
    ) -> Result<ScimUser> {
        self.change_scim_user(by, id, input, Fate::Stay).await
    }

    /// Block the account and forget it for the client. Its data stays:
    /// erasing a person is not a provider's to do.
    pub async fn delete_scim_user(&self, by: &Actor, id: i64) -> Result<()> {
        self.change_scim_user(by, id, &UserInput::block(), Fate::Delete)
            .await?;
        self.leave_scim_groups(by, id).await
    }

    async fn change_scim_user(
        &self,
        by: &Actor,
        id: i64,
        input: &UserInput,
        fate: Fate,
    ) -> Result<ScimUser> {
        for _ in 0..MAX_TRIES {
            match self.try_scim_change(by, id, input, fate).await {
                Ok(true) if fate != Fate::Delete => return self.scim_user(id).await,
                Ok(true) => {
                    let user = self.user(id).await?.ok_or_else(ScimError::not_found)?;
                    return Ok(ScimUser {
                        user,
                        external_id: String::new(),
                        groups: Vec::new(),
                        blocked: true,
                    });
                }
                // Someone else changed it in between: look again.
                Ok(false) => {}
                Err(e) => return Err(e),
            }
        }
        Err(ScimError::later(
            503,
            "This account is being changed by others; try again.",
            1,
        ))
    }

    /// One try; `false` when another change came first.
    async fn try_scim_change(
        &self,
        by: &Actor,
        id: i64,
        input: &UserInput,
        fate: Fate,
    ) -> Result<bool> {
        let now = match fate {
            Fate::Restore => {
                let user = self.user(id).await?.ok_or_else(ScimError::not_found)?;
                user.address()?;
                ScimUser {
                    user,
                    // Its hash found it.
                    external_id: input.external_id.clone().unwrap_or_default(),
                    groups: Vec::new(),
                    blocked: true,
                }
            }
            _ => self.scim_user(id).await?,
        };
        let u = &now.user;
        let mut change = Map::new();
        let email = match &input.user_name {
            Some(e) => {
                check_address(e)?;
                Some(normalize_email(e)).filter(|e| *e != u.email)
            }
            None => None,
        };
        // The audit log is plain text: that it changed, not from what to what.
        if email.is_some() {
            change.insert("address".into(), json!("changed"));
        }
        let name = input.name().map(|n| n.trim().to_string());
        let name = name.filter(|n| *n != u.name);
        if name.is_some() {
            change.insert("name".into(), json!("changed"));
        }
        let external_id = input.external_id.clone();
        let external_id = external_id.filter(|x| *x != now.external_id);
        if external_id.is_some() {
            change.insert("external_id".into(), json!("changed"));
        }
        let wanted = match fate {
            // Made again: at work unless it says otherwise.
            Fate::Restore => Some(input.active.unwrap_or(true)),
            _ => input.active,
        };
        let active = match wanted {
            // Only a block of the client's own is the client's to lift.
            Some(true) if !u.active && now.blocked => Some(true),
            Some(false) if u.active => Some(false),
            _ => None,
        };
        if let Some(a) = active {
            change.insert("active".into(), json!({ "from": u.active, "to": a }));
        }
        if change.is_empty() && fate == Fate::Stay {
            return Ok(true);
        }

        let stored = match external_id.as_deref() {
            None | Some("") => String::new(),
            Some(x) => self
                .user_keys()
                .seal(id, &[(SCIM_EXTERNAL_ID, x)])
                .await?
                .pop()
                .unwrap_or_default(),
        };
        let ch = UserChanges {
            email,
            name,
            active,
            roles: None,
        };
        let mut tx = match self.begin_update(id, u.version, &ch).await {
            Ok(tx) => tx,
            Err(AuthError::Conflict { .. }) => return Ok(false),
            Err(e) => return Err(e.into()),
        };
        // Asked with the account's row held, which whoever gives a role
        // takes too.
        let protected: bool = groups::sql::PROTECTED.bind(id).scalar(&mut tx).await?;
        if protected {
            drop(tx);
            let what = match fate {
                Fate::Delete => "deleting the account".to_string(),
                Fate::Restore => "making the account again".to_string(),
                Fate::Stay => {
                    let fields: Vec<&str> = change.keys().map(String::as_str).collect();
                    format!("a change of its {}", fields.join(", "))
                }
            };
            self.refuse_provisioning(SCIM, Some(id), &what, by).await?;
            return Err(ScimError::new(
                403,
                None,
                "This account holds a privileged role: it is changed on the site only. The \
                 site's administrators have been told.",
            ));
        }
        let set = sql::SET_USER
            .bind(id)
            .bind(external_id.is_some())
            .bind(stored)
            .bind(external_id.as_deref().and_then(external_hash))
            .bind(active.map(|a| !a))
            .bind((fate == Fate::Delete).then(Timestamp::now))
            .bind(fate == Fate::Restore)
            .execute(&mut tx)
            .await
            .map_err(|e| match is_unique(&e) {
                true => taken_external_id(),
                false => e.into(),
            })?;
        if set == 0 {
            // Deleted, or made again, by another request.
            return Ok(false);
        }
        if active == Some(false) {
            let there: bool = sql::HAS_API_TOKENS.q().scalar(&mut tx).await?;
            if there {
                sql::REVOKE_API_TOKENS
                    .bind(id)
                    .bind(Timestamp::now())
                    .execute(&mut tx)
                    .await?;
            }
        }
        change.insert("source".into(), json!(SCIM));
        let (action, note) = match fate {
            Fate::Stay => ("update", "SCIM"),
            Fate::Delete => (
                "deactivate",
                "deleted by the SCIM client: blocked, not erased",
            ),
            Fate::Restore => ("update", "made again by the SCIM client"),
        };
        let e = entry(by, action, "user", id, Json::Object(change), note);
        crate::outbox::audit(&mut tx, &e).await?;
        tx.commit().await?;
        self.relay_now().await;
        Ok(true)
    }

    /// Take the account out of the client's groups, and with them the role
    /// they gave.
    async fn leave_scim_groups(&self, by: &Actor, id: i64) -> Result<()> {
        let mut tx = self.db().begin().await?;
        groups::sql::HOLD_MAPPING.q().execute(&mut tx).await?;
        lock_accounts(&mut tx, &[id]).await?;
        groups::sql::LEAVE_OTHERS
            .bind(id)
            .bind(SCIM)
            .bind(Vec::<String>::new())
            .execute(&mut tx)
            .await?;
        let defaults = &self.config().default_roles;
        let refused = groups::apply(&mut tx, &[id], by, defaults).await?;
        tx.commit().await?;
        self.relay_now().await;
        self.alert_refused(SCIM, &refused).await;
        Ok(())
    }

    // ----- groups ---------------------------------------------------------------

    pub async fn scim_group(&self, id: i64) -> Result<ScimGroup> {
        let g: Option<ScimGroup> = sql::GROUP.bind(id).fetch_optional(self.db()).await?;
        g.ok_or_else(ScimError::not_found)
    }

    pub async fn scim_groups(&self, skip: i64, limit: i64) -> Result<(Vec<ScimGroup>, i64)> {
        let total: i64 = sql::GROUP_COUNT.q().scalar(self.db()).await?;
        if limit == 0 || skip >= total {
            return Ok((Vec::new(), total));
        }
        let page = sql::GROUP_PAGE
            .bind(skip)
            .bind(limit)
            .fetch_all(self.db())
            .await?;
        Ok((page, total))
    }

    pub async fn find_scim_group(&self, attribute: &str, value: &str) -> Result<Option<ScimGroup>> {
        match attribute {
            "id" => match request::id(value) {
                Some(id) => Ok(sql::GROUP.bind(id).fetch_optional(self.db()).await?),
                None => Ok(None),
            },
            "externalid" => Ok(sql::GROUP_BY_EXTERNAL_ID
                .bind(value)
                .fetch_optional(self.db())
                .await?),
            _ => Err(ScimError::bad(
                "invalidFilter",
                "groups are found by `externalId` or `id`",
            )),
        }
    }

    pub async fn scim_members(&self, group: i64) -> Result<Vec<i64>> {
        Ok(sql::MEMBERS.bind(group).scalars(self.db()).await?)
    }

    pub async fn create_scim_group(&self, by: &Actor, ops: &[GroupOp]) -> Result<ScimGroup> {
        let (mut name, mut external_id) = (None, None);
        for op in ops {
            match op {
                GroupOp::Name(n) => name = Some(n.clone()),
                GroupOp::ExternalId(x) => external_id = x.clone(),
                _ => {}
            }
        }
        let Some(name) = name else {
            return Err(ScimError::bad("invalidValue", "`displayName` is required"));
        };
        let mut tx = self.db().begin().await?;
        groups::sql::HOLD_MAPPING.q().execute(&mut tx).await?;
        let id: Option<i64> = sql::INSERT_GROUP
            .bind(name.as_str())
            .bind(external_id.as_deref())
            .scalar_opt(&mut tx)
            .await?;
        let Some(id) = id else {
            return Err(taken_group());
        };
        let e = entry(
            by,
            "create",
            "scim_group",
            id,
            json!({ "source": SCIM, "name": name }),
            "SCIM",
        );
        crate::outbox::audit(&mut tx, &e).await?;
        let g = ScimGroup {
            id,
            name,
            external_id,
        };
        self.finish_group(tx, by, g, ops).await
    }

    pub async fn update_scim_group(
        &self,
        by: &Actor,
        id: i64,
        ops: &[GroupOp],
    ) -> Result<ScimGroup> {
        let mut tx = self.db().begin().await?;
        groups::sql::HOLD_MAPPING.q().execute(&mut tx).await?;
        // Changes of one group come one after the other.
        let g: Option<ScimGroup> = sql::LOCK_GROUP.bind(id).fetch_optional(&mut tx).await?;
        let g = g.ok_or_else(ScimError::not_found)?;
        self.finish_group(tx, by, g, ops).await
    }

    /// Do `ops` to the group `g`, which `tx` holds, and commit.
    async fn finish_group(
        &self,
        mut tx: engine_db::Tx,
        by: &Actor,
        g: ScimGroup,
        ops: &[GroupOp],
    ) -> Result<ScimGroup> {
        let before: Vec<i64> = sql::MEMBERS.bind(g.id).scalars(&mut tx).await?;
        let before: BTreeSet<i64> = before.into_iter().collect();
        let (mut after, mut new) = (before.clone(), g.clone());
        for op in ops {
            match op {
                GroupOp::Name(n) => new.name = n.clone(),
                GroupOp::ExternalId(x) => new.external_id = x.clone(),
                GroupOp::Add(ids) => after.extend(ids),
                GroupOp::Remove(ids) => ids.iter().for_each(|id| {
                    after.remove(id);
                }),
                GroupOp::Members(ids) => after = ids.iter().copied().collect(),
            }
        }
        if after.len() > MAX_MEMBERS {
            return Err(ScimError::bad(
                "tooMany",
                format!("a group has at most {MAX_MEMBERS} members"),
            ));
        }
        let joined: Vec<i64> = after.difference(&before).copied().collect();
        let left: Vec<i64> = before.difference(&after).copied().collect();
        // Another name can be in the mapping with another role.
        let touched: Vec<i64> = if new.name == g.name {
            before.symmetric_difference(&after).copied().collect()
        } else {
            before.union(&after).copied().collect()
        };
        lock_accounts(&mut tx, &touched).await?;
        if !joined.is_empty() {
            let known: Vec<i64> = sql::KNOWN.bind(joined.as_slice()).scalars(&mut tx).await?;
            let known: BTreeSet<i64> = known.into_iter().collect();
            if let Some(no) = joined.iter().find(|id| !known.contains(id)) {
                return Err(ScimError::bad(
                    "invalidValue",
                    format!("there is no user `{no}`"),
                ));
            }
            sql::JOIN_GROUP
                .bind(g.id)
                .bind(joined.as_slice())
                .execute(&mut tx)
                .await?;
        }
        if !left.is_empty() {
            sql::LEAVE_GROUP
                .bind(g.id)
                .bind(left.as_slice())
                .execute(&mut tx)
                .await?;
        }
        if new != g {
            let taken: bool = sql::GROUP_TAKEN
                .bind(g.id)
                .bind(new.name.as_str())
                .bind(new.external_id.as_deref())
                .scalar(&mut tx)
                .await?;
            if taken {
                return Err(taken_group());
            }
            sql::SET_GROUP
                .bind(g.id)
                .bind(new.name.as_str())
                .bind(new.external_id.as_deref())
                .execute(&mut tx)
                .await
                .map_err(|e| match is_unique(&e) {
                    true => taken_group(),
                    false => e.into(),
                })?;
        }
        if new != g || !joined.is_empty() || !left.is_empty() {
            let mut change = json!({
                "source": SCIM, "joined": some_of(&joined), "left": some_of(&left),
            });
            if new.name != g.name {
                change["name"] = json!({ "from": g.name, "to": new.name });
            }
            let e = entry(by, "update", "scim_group", g.id, change, "SCIM");
            crate::outbox::audit(&mut tx, &e).await?;
        }
        let defaults = &self.config().default_roles;
        let refused = groups::apply(&mut tx, &touched, by, defaults).await?;
        tx.commit().await?;
        self.relay_now().await;
        self.alert_refused(SCIM, &refused).await;
        Ok(new)
    }

    pub async fn delete_scim_group(&self, by: &Actor, id: i64) -> Result<()> {
        let mut tx = self.db().begin().await?;
        groups::sql::HOLD_MAPPING.q().execute(&mut tx).await?;
        let g: Option<ScimGroup> = sql::LOCK_GROUP.bind(id).fetch_optional(&mut tx).await?;
        let g = g.ok_or_else(ScimError::not_found)?;
        let members: Vec<i64> = sql::MEMBERS.bind(id).scalars(&mut tx).await?;
        lock_accounts(&mut tx, &members).await?;
        sql::DELETE_GROUP.bind(id).execute(&mut tx).await?;
        let change = json!({ "source": SCIM, "name": g.name, "left": some_of(&members) });
        let e = entry(by, "delete", "scim_group", id, change, "SCIM");
        crate::outbox::audit(&mut tx, &e).await?;
        let defaults = &self.config().default_roles;
        let refused = groups::apply(&mut tx, &members, by, defaults).await?;
        tx.commit().await?;
        self.relay_now().await;
        self.alert_refused(SCIM, &refused).await;
        Ok(())
    }
}

/// Members for an audit row: how many, and the first of them. Each change of
/// a role has a row of its own.
fn some_of(ids: &[i64]) -> Json {
    json!({ "count": ids.len(), "first": &ids[..ids.len().min(50)] })
}

fn check_address(s: &str) -> Result<()> {
    if valid_email(&normalize_email(s)) {
        return Ok(());
    }
    Err(ScimError::bad(
        "invalidValue",
        "`userName` must be the person's email address: it is the account's address",
    ))
}

fn taken_external_id() -> ScimError {
    ScimError::taken("Another user has this externalId.")
}

fn taken_group() -> ScimError {
    ScimError::taken("Another group has this displayName or externalId.")
}
