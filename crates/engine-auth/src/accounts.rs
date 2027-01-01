//! Accounts, sign-in, sessions, password resets and rate limits.

use anyhow::Context;
use engine_db::{Timestamp, Tx};
use engine_lifecycle::audit::Queued;
use engine_lifecycle::{Actor, userkeys};
use serde::Serialize;
use serde_json::{Map, Value as Json, json};

use crate::sql;

use crate::access::Access;
use crate::outbox::{self, account_entry, own_actor};
use crate::sealing::StoredPerson;
use crate::signin::LimitKey;
use crate::{Auth, AuthError, normalize_email, password, secret, totp, valid_email};

/// An account.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct User {
    pub id: i64,
    pub email: String,
    pub name: String,
    pub active: bool,
    pub totp_enabled: bool,
    pub version: i32,
    pub created_at: String,
    pub last_login_at: Option<String>,
    /// Whether the owner proved the address (registrations); accounts made
    /// by administrators or the CLI count as verified.
    pub email_verified: bool,
    /// Registered passkeys.
    pub passkeys: i64,
    /// Unused recovery codes of a set the owner confirmed by typing one
    /// back (the backup of DECISIONS.md D008).
    pub backup_codes: i64,
    /// Role names (always empty without the `roles` feature).
    pub roles: Vec<String>,
}

/// Who an account is to others: what lists and histories show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Person {
    pub name: String,
    pub email: String,
}

impl Person {
    /// The name, else the email address.
    pub fn display_name(&self) -> &str {
        if self.name.trim().is_empty() {
            &self.email
        } else {
            &self.name
        }
    }
}

/// The accounts behind the ids in a list of rows ([`Auth::people`]).
#[derive(Debug, Clone, Default)]
pub struct People(std::collections::HashMap<i64, Person>);

impl People {
    pub fn get(&self, id: i64) -> Option<&Person> {
        self.0.get(&id)
    }

    /// The name to show for a row an account wrote. "deleted account" when
    /// it is gone, whether the row still has the id or was cleaned up.
    pub fn name(&self, id: Option<i64>) -> String {
        match id.and_then(|id| self.0.get(&id)) {
            Some(p) => p.display_name().to_string(),
            None => engine_core::i18n::t("account-deleted-person", &[]),
        }
    }
}

impl User {
    /// Name to show: the name, else the email address.
    pub fn display_name(&self) -> &str {
        if self.name.trim().is_empty() {
            &self.email
        } else {
            &self.name
        }
    }

    /// The address, for what must not go wrong when it can't be read now
    /// (the key service is away): limits, holds, messages.
    pub fn address(&self) -> anyhow::Result<&str> {
        anyhow::ensure!(
            crate::sealing::is_address(&self.email),
            "the address of account {} can't be read now",
            self.id
        );
        Ok(&self.email)
    }
}

/// How far a session got.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    /// Signed in.
    Full,
    /// Password checked; the TOTP code is still due.
    Totp,
    /// The account still owes its passkey: a privileged one signed in by a
    /// provider ([`crate::policy::ProviderStep`]), or one whose role asks
    /// for a second factor, which may have none yet
    /// ([`Session::may_enrol`]).
    Passkey,
}

/// What a session was started with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignedBy {
    /// A passkey, or what stands in for one: a recovery code or a setup
    /// link.
    Passkey,
    /// The account's first passkey, added in the half session that owed one
    /// for its role's second factor. This and the ones below never carry a
    /// privileged role, also when the account is given one later.
    Added,
    Password,
    /// An emailed code or link.
    Email,
    Provider,
    /// Not recorded: a session from before it was.
    Other,
}

impl SignedBy {
    fn as_str(self) -> Option<&'static str> {
        match self {
            SignedBy::Passkey => Some("passkey"),
            SignedBy::Added => Some("added"),
            SignedBy::Password => Some("password"),
            SignedBy::Email => Some("email"),
            SignedBy::Provider => Some("provider"),
            SignedBy::Other => None,
        }
    }

    fn parse(s: Option<&str>) -> Self {
        match s {
            Some("passkey") => SignedBy::Passkey,
            Some("added") => SignedBy::Added,
            Some("password") => SignedBy::Password,
            Some("email") => SignedBy::Email,
            Some("provider") => SignedBy::Provider,
            _ => SignedBy::Other,
        }
    }
}

impl Stage {
    fn as_str(self) -> &'static str {
        match self {
            Stage::Full => "full",
            Stage::Totp => "totp",
            Stage::Passkey => "passkey",
        }
    }

    /// `None` for a stage this release doesn't know: not signed in.
    fn parse(s: &str) -> Option<Self> {
        match s {
            "full" => Some(Stage::Full),
            "totp" => Some(Stage::Totp),
            "passkey" => Some(Stage::Passkey),
            _ => None,
        }
    }
}

/// A valid session with its user.
#[derive(Debug, Clone)]
pub struct Session {
    pub(crate) token_hash: Vec<u8>,
    pub user: User,
    /// Token every form of this session must carry.
    pub csrf: String,
    pub stage: Stage,
    pub access: Access,
    /// When the account last proved a credential in this session (sign-in
    /// or a re-check), and which one (`passkey:<id>`, `code`; `None` for
    /// the sign-in itself).
    pub checked_at: Timestamp,
    pub checked_with: Option<String>,
    /// Whether it began with a passkey, recovery code or setup link, or
    /// was re-checked with a passkey or code the account had before it
    /// began. One added in the session proves no more than its sign-in.
    pub proved: bool,
    /// How it began, and whether a TOTP code was proved in it.
    pub by: SignedBy,
    pub totp: bool,
}

impl Session {
    /// The key of its row (`engine_sessions.token_hash`, never the cookie's
    /// token), for a statement that must hold the session while it runs.
    pub fn row_key(&self) -> &[u8] {
        &self.token_hash
    }

    /// Whether a passkey (not a recovery code) was checked within
    /// [`crate::recheck::CHANGE_MINUTES`].
    pub fn passkey_checked(&self) -> bool {
        self.checked_within(crate::recheck::CHANGE_MINUTES)
            && self
                .checked_with
                .as_deref()
                .is_some_and(|w| w.starts_with("passkey:"))
    }

    pub fn is_full(&self) -> bool {
        self.stage == Stage::Full
    }

    /// Whether a credential was proved in the last `minutes`. Never in a
    /// half-signed-in session.
    pub fn checked_within(&self, minutes: i64) -> bool {
        self.is_full() && self.checked_at > Timestamp::now().minus_minutes(minutes)
    }
}

/// Outcome of a password check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoginResult {
    Ok(User),
    /// Wrong email or password (deliberately not saying which).
    Invalid,
    /// Too many failures recently; nothing was checked.
    Limited,
    /// The password is right, but the account has not confirmed its email
    /// address yet (`[auth] verify_email`).
    Unverified(User),
}

/// What [`Auth::register`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Registered {
    /// The account is made and usable.
    Account(User),
    /// A message went to this address, whether or not it had an account.
    Confirm(String),
}

/// A new account's checked fields.
pub(crate) struct NewAccount {
    email: String,
    name: String,
    /// The password's hash, or an unusable one.
    hash: String,
}

/// An account id no account has (ids start at 1).
pub(crate) const NO_USER: i64 = 0;

/// Changes to an account; `None` leaves a value alone.
#[derive(Debug, Clone, Default)]
pub struct UserChanges {
    pub email: Option<String>,
    pub name: Option<String>,
    pub active: Option<bool>,
    /// Replace the account's roles (`roles` feature).
    pub roles: Option<Vec<String>>,
}

/// A new password found on the breached-password list.
pub const BREACHED: &str =
    "appears in a list of passwords exposed in data breaches; choose another";
/// Passwords are off, or the account is privileged.
pub const PASSWORDS_REFUSED: &str = "cannot be used: this account signs in without a password";

pub(crate) const FAILURE: &str = "login_failure";
const RESET: &str = "reset_request";
pub(crate) const REGISTER: &str = "register";
/// Window of the rate limits.
pub(crate) const WINDOW_MINUTES: i32 = 15;
pub(crate) const RESET_MINUTES: u32 = 60;

#[derive(sqlx::FromRow)]
struct SessionRow {
    user_id: i64,
    csrf_token: String,
    stage: String,
    stale: bool,
    checked_at: Timestamp,
    checked_with: Option<String>,
    proved: bool,
    method: Option<String>,
    totp: bool,
    created_at: Timestamp,
    last_seen_at: Timestamp,
    /// The site has passwords on (the host may still forbid them).
    passwords: bool,
    /// When the account's newer sessions were last seen (Unix seconds).
    newer: Vec<i64>,
}

#[derive(sqlx::FromRow)]
struct UserRow {
    #[sqlx(flatten)]
    person: StoredPerson,
    active: bool,
    totp_secret: Option<String>,
    version: i32,
    created_at: Timestamp,
    last_login_at: Option<Timestamp>,
    email_verified_at: Option<Timestamp>,
    passkeys: i64,
    backup_codes: i64,
}

impl UserRow {
    fn into_user(self, person: Person, roles: Vec<String>) -> User {
        User {
            id: self.person.id,
            email: person.email,
            name: person.name,
            active: self.active,
            totp_enabled: self.totp_secret.is_some(),
            version: self.version,
            created_at: self.created_at.iso(),
            last_login_at: self.last_login_at.map(|t| t.iso()),
            email_verified: self.email_verified_at.is_some(),
            passkeys: self.passkeys,
            backup_codes: self.backup_codes,
            roles,
        }
    }
}

fn check_name(name: &str, errs: &mut Vec<(String, String)>) {
    if name.chars().count() > 100 {
        errs.push(("name".into(), "is longer than 100 characters".into()));
    }
    if name.chars().any(char::is_control) {
        errs.push(("name".into(), "must not contain control characters".into()));
    }
    if userkeys::is_sealed(name) {
        errs.push(("name".into(), "must not start with \"v2:\"".into()));
    }
}

impl Auth {
    // ----- accounts ---------------------------------------------------------

    async fn roles_of(&self, user_id: i64) -> anyhow::Result<Vec<String>> {
        #[cfg(feature = "roles")]
        {
            crate::roles::user_roles(self.db(), user_id).await
        }
        #[cfg(not(feature = "roles"))]
        {
            let _ = user_id;
            Ok(Vec::new())
        }
    }

    async fn user_row(&self, id: i64) -> anyhow::Result<Option<UserRow>> {
        Ok(sql::USER_BY_ID.bind(id).fetch_optional(self.db()).await?)
    }

    pub async fn user(&self, id: i64) -> anyhow::Result<Option<User>> {
        match self.user_row(id).await? {
            Some(r) => {
                let roles = self.roles_of(r.person.id).await?;
                let person = self.open_people(vec![r.person.clone()]).await.pop();
                Ok(Some(
                    r.into_user(person.context("one row, one person")?, roles),
                ))
            }
            None => Ok(None),
        }
    }

    pub async fn user_by_email(&self, email: &str) -> anyhow::Result<Option<User>> {
        match self.id_by_email(email).await? {
            Some(id) => self.user(id).await,
            None => Ok(None),
        }
    }

    /// A page of accounts in the order they were made: up to `limit` after
    /// the account `after` (0: from the first). Addresses are stored
    /// sealed, so there is no order by address; to find one account use
    /// [`Self::user_by_email`].
    pub async fn users_after(&self, after: i64, limit: i64) -> anyhow::Result<Vec<User>> {
        let rows: Vec<UserRow> = sql::USERS_AFTER
            .bind(after)
            .bind(limit)
            .fetch_all(self.db())
            .await?;
        self.fill(rows).await
    }

    /// The accounts `ids`, by id.
    #[cfg(feature = "roles")]
    pub(crate) async fn users_of(&self, ids: &[i64]) -> anyhow::Result<Vec<User>> {
        let rows: Vec<UserRow> = sql::USERS_OF.bind(ids).fetch_all(self.db()).await?;
        self.fill(rows).await
    }

    async fn fill(&self, rows: Vec<UserRow>) -> anyhow::Result<Vec<User>> {
        let mut roles = self
            .roles_of_all(rows.iter().map(|r| r.person.id).collect())
            .await?;
        let people = self
            .open_people(rows.iter().map(|r| r.person.clone()).collect())
            .await;
        Ok(rows
            .into_iter()
            .zip(people)
            .map(|(r, p)| {
                let roles = roles.remove(&r.person.id).unwrap_or_default();
                r.into_user(p, roles)
            })
            .collect())
    }

    async fn roles_of_all(
        &self,
        ids: Vec<i64>,
    ) -> anyhow::Result<std::collections::HashMap<i64, Vec<String>>> {
        let mut out = std::collections::HashMap::<i64, Vec<String>>::new();
        #[cfg(feature = "roles")]
        {
            let rows: Vec<(i64, String)> =
                sql::ROLES_OF_USERS.bind(ids).fetch_all(self.db()).await?;
            for (id, role) in rows {
                out.entry(id).or_default().push(role);
            }
        }
        #[cfg(not(feature = "roles"))]
        let _ = (ids, &mut out);
        Ok(out)
    }

    /// Who the accounts `ids` are, in one query: for rows of the site's
    /// database, which has the ids only. Repeats and ids of deleted
    /// accounts are fine.
    pub async fn people(&self, mut ids: Vec<i64>) -> anyhow::Result<People> {
        ids.sort_unstable();
        ids.dedup();
        if ids.is_empty() {
            return Ok(People::default());
        }
        let rows: Vec<StoredPerson> = sql::PEOPLE
            .bind(ids.as_slice())
            .fetch_all(self.db())
            .await?;
        let ids: Vec<i64> = rows.iter().map(|r| r.id).collect();
        Ok(People(
            ids.into_iter().zip(self.open_people(rows).await).collect(),
        ))
    }

    pub async fn user_count(&self) -> anyhow::Result<i64> {
        Ok(sql::USER_COUNT.q().scalar(self.db()).await?)
    }

    /// Active accounts with administrator rights.
    pub async fn admin_count(&self) -> anyhow::Result<i64> {
        #[cfg(feature = "roles")]
        {
            crate::roles::active_admin_count(self.db()).await
        }
        #[cfg(not(feature = "roles"))]
        {
            Ok(sql::ACTIVE_COUNT.q().scalar(self.db()).await?)
        }
    }

    /// Create an account. Without a password it gets an unusable one, and
    /// its owner sets one through a reset link. Audited.
    pub async fn create_user(
        &self,
        email: &str,
        name: &str,
        password: Option<&str>,
        roles: &[String],
        actor: &Actor,
    ) -> Result<User, AuthError> {
        self.create_account(email, name, password, roles, true, actor)
            .await
    }

    /// [`Self::create_user`], with the address unverified unless
    /// `verified`.
    pub(crate) async fn create_account(
        &self,
        email: &str,
        name: &str,
        password: Option<&str>,
        roles: &[String],
        verified: bool,
        actor: &Actor,
    ) -> Result<User, AuthError> {
        let new = self.check_account(email, name, password, roles).await?;
        self.insert_account(new, roles, verified, actor)
            .await?
            .ok_or_else(|| AuthError::invalid("email", "is already used by another account"))
    }

    /// Check a new account's fields and hash its password. Never looks at
    /// the accounts there are: the result says nothing about the address.
    pub(crate) async fn check_account(
        &self,
        email: &str,
        name: &str,
        password: Option<&str>,
        roles: &[String],
    ) -> Result<NewAccount, AuthError> {
        let email = normalize_email(email);
        let name = name.trim().to_string();
        let mut errs = Vec::new();
        if !valid_email(&email) {
            errs.push(("email".into(), "is not a valid email address".into()));
        }
        check_name(&name, &mut errs);
        if let Some(p) = password
            && let Some(m) = self.password_problem(p, &email).await?
        {
            errs.push(("password".into(), m));
        }
        #[cfg(not(feature = "roles"))]
        if !roles.is_empty() {
            errs.push((
                "roles".into(),
                "need the `roles` feature, which is not in this build".into(),
            ));
        }
        if !errs.is_empty() {
            return Err(AuthError::Invalid(errs));
        }
        let hash = match password {
            Some(p) => {
                let p = p.to_string();
                tokio::task::spawn_blocking(move || password::hash(&p))
                    .await
                    .context("hashing")??
            }
            None => password::unusable_hash(),
        };
        #[cfg(feature = "roles")]
        let _ = roles;
        Ok(NewAccount { email, name, hash })
    }

    /// Store a checked account; `None` when the address is taken.
    async fn insert_account(
        &self,
        new: NewAccount,
        roles: &[String],
        verified: bool,
        actor: &Actor,
    ) -> Result<Option<User>, AuthError> {
        let Some((mut tx, id, _)) = self.begin_account(new, roles, verified, "").await? else {
            return Ok(None);
        };
        let mut what = Map::new();
        what.insert("active".into(), json!(true));
        what.insert("roles".into(), json!(roles));
        outbox::audit(&mut tx, &account_entry(actor, "create", id, what, None)).await?;
        tx.commit().await?;
        self.relay_now().await;
        Ok(Some(self.user(id).await?.ok_or(AuthError::NotFound)?))
    }

    /// [`Self::insert_account`] up to the commit, for a caller with more to
    /// write in the same transaction: the transaction, the new id, and
    /// `external_id` (its id at a SCIM client) as it is to be stored.
    pub(crate) async fn begin_account(
        &self,
        new: NewAccount,
        roles: &[String],
        verified: bool,
        external_id: &str,
    ) -> Result<Option<(Tx, i64, String)>, AuthError> {
        // The id first: the sealed values are bound to it.
        let id: i64 = sql::NEXT_USER_ID.q().scalar(self.db()).await?;
        let values = [
            (userkeys::USER_EMAIL, new.email.as_str()),
            (userkeys::USER_NAME, new.name.as_str()),
            (userkeys::SCIM_EXTERNAL_ID, external_id),
        ];
        let sealed = self.user_keys().seal_new(id, values).await?;
        // Before the transaction: it holds one connection, never two.
        let mut index = self.index().await?;
        let mut tx = self.db().begin().await?;
        self.seal_from_the_start(&mut tx, &index).await?;
        while !self.user_keys().hold_index(&mut tx, &index).await? {
            drop(tx);
            self.user_keys().forget_index();
            index = self.index().await?;
            tx = self.db().begin().await?;
        }
        let (email_s, name_s, external, key) = match sealed {
            Some(s) => {
                let [e, n, x] = s.values;
                (Some(e), Some(n), x, Some(s.key))
            }
            None => (None, None, external_id.to_string(), None),
        };
        let made: Option<i64> = sql::INSERT_USER
            .bind(id)
            .bind(index.plain(&new.email))
            .bind(index.plain(&new.name).unwrap_or_default())
            .bind(email_s)
            .bind(name_s)
            .bind(new.hash)
            .bind(verified.then(Timestamp::now))
            .scalar_opt(&mut tx)
            .await?;
        if made.is_none() {
            return Ok(None);
        }
        if let Some(k) = key {
            sql::INSERT_USER_KEY
                .bind(id)
                .bind(k.key_id)
                .bind(k.wrapped)
                .bind(Timestamp::now())
                .execute(&mut tx)
                .await?;
        }
        if !self.store_index(&mut tx, &index, id, &new.email).await? {
            return Ok(None);
        }
        #[cfg(feature = "roles")]
        crate::roles::set_user_roles(&mut tx, id, roles).await?;
        #[cfg(not(feature = "roles"))]
        let _ = roles;
        Ok(Some((tx, id, external)))
    }

    /// Registration (`[auth] registration = "open"`): create an account with
    /// the configured default roles and send the `welcome` message. Limited
    /// per client address (`max_registrations_per_address` per hour).
    ///
    /// With `verify_email` the answer is [`Registered::Confirm`] whether or
    /// not the address is taken, and the account is made after it; the
    /// owner of a taken address gets the `already_registered` message.
    /// Without, the visitor is signed in at once, so a taken address can
    /// only be refused.
    pub async fn register(
        &self,
        email: &str,
        name: &str,
        password: Option<&str>,
        ip: Option<&str>,
    ) -> Result<Registered, AuthError> {
        if self.config().registration != crate::Registration::Open {
            return Err(AuthError::invalid("email", "registration is closed"));
        }
        // Counted per target address too: sign-ups aimed at one address
        // from many networks still add up.
        let limits = (
            crate::signin::REGISTER_PER_ACCOUNT,
            self.config().max_registrations_per_address,
        );
        if !self.admit(REGISTER, Some(email), ip, 60, limits).await? {
            return Err(AuthError::Limited);
        }
        let roles = self.config().default_roles.clone();
        // `None`: a passkey sign-up (D012, always offered first): the
        // account gets no password and adds its passkey through a setup
        // link, which the welcome message carries when the address must be
        // confirmed (opening it confirms the address). A password only
        // while the policy is on.
        if let Some(p) = password {
            if !self.passwords_on().await? {
                return Err(AuthError::invalid(
                    "password",
                    "cannot be used on this site",
                ));
            }
            if p.is_empty() {
                return Err(AuthError::invalid("password", "is required"));
            }
        }
        if self.config().verify_email {
            let new = self.check_account(email, name, password, &roles).await?;
            let email = new.email.clone();
            let (auth, with_password) = (self.clone(), password.is_some());
            self.later("a registration", async move {
                auth.finish_registration(new, &roles, with_password).await
            })
            .await;
            return Ok(Registered::Confirm(email));
        }
        let user = self
            .create_account(email, name, password, &roles, true, &registration())
            .await?;
        if let Err(e) = self.send_welcome(&user, None).await {
            eprintln!("auth: could not send the welcome message: {e:#}");
        }
        Ok(Registered::Account(user))
    }

    /// The follow-up of [`Self::register`] with `verify_email`: make the
    /// account and mail its confirmation link, or tell the owner of a
    /// taken address that they have an account.
    async fn finish_registration(
        &self,
        new: NewAccount,
        roles: &[String],
        with_password: bool,
    ) -> anyhow::Result<()> {
        let email = new.email.clone();
        let made = self
            .insert_account(new, roles, false, &registration())
            .await
            .map_err(AuthError::into_anyhow)?;
        if let Some(user) = made {
            return self.send_welcome(&user, Some(with_password)).await;
        }
        let Some(user) = self.user_by_email(&email).await?.filter(|u| u.active) else {
            return Ok(());
        };
        let link = format!("{}/account/login/", self.public_url());
        let msg = crate::notify::Message {
            to: user.email,
            to_name: user.name,
            template: "already_registered".into(),
            data: serde_json::json!({ "link": link }),
        };
        self.notifier().send(msg).await
    }

    /// The `welcome` message; `confirm` (has a password?) adds the link
    /// that confirms the address.
    async fn send_welcome(&self, user: &User, confirm: Option<bool>) -> anyhow::Result<()> {
        let data = if let Some(with_password) = confirm {
            let (link, hours) = if with_password {
                (self.verification_link(user.id).await?, VERIFY_HOURS)
            } else {
                (
                    self.setup_link(user.id).await?,
                    crate::passkeys::SETUP_MINUTES / 60,
                )
            };
            serde_json::json!({ "verify_link": link, "valid_hours": hours })
        } else {
            serde_json::json!({})
        };
        let msg = crate::notify::Message {
            to: user.email.clone(),
            to_name: user.name.clone(),
            template: "welcome".into(),
            data,
        };
        self.notifier().send(msg).await
    }

    /// An account's language and time zone (`None`: the site's).
    pub async fn preferences(
        &self,
        user_id: i64,
    ) -> Result<(Option<String>, Option<String>), AuthError> {
        #[derive(sqlx::FromRow)]
        struct Prefs {
            locale: Option<String>,
            time_zone: Option<String>,
        }
        let p: Option<Prefs> = sql::PREFERENCES
            .bind(user_id)
            .fetch_optional(self.db())
            .await?;
        Ok(p.map_or((None, None), |p| (p.locale, p.time_zone)))
    }

    /// Keep an account's language and time zone (checked by the caller:
    /// a language tag, an IANA zone; empty clears).
    pub async fn set_preferences(
        &self,
        user_id: i64,
        locale: Option<&str>,
        time_zone: Option<&str>,
    ) -> Result<(), AuthError> {
        sql::SET_PREFERENCES
            .bind(user_id)
            .bind(locale.filter(|s| !s.is_empty()))
            .bind(time_zone.filter(|s| !s.is_empty()))
            .execute(self.db())
            .await?;
        Ok(())
    }

    /// Change an account the caller read at `expected_version`. Refuses to
    /// leave the site without an active administrator, and to let an account
    /// change its own roles: `by` is the one acting (`None`: the host's
    /// shell). Audited, when something changed.
    pub async fn update_user(
        &self,
        id: i64,
        expected_version: i32,
        ch: &UserChanges,
        by: Option<&Access>,
        actor: &Actor,
    ) -> Result<User, AuthError> {
        let (mut tx, changed) = self.begin_update(id, expected_version, ch).await?;
        // Giving oneself another ordinary role needs somebody else; a
        // privileged one has its request (`request_role_change`).
        if changed.contains_key("roles") && by.is_some_and(|a| a.user_id == Some(id)) {
            return Err(AuthError::invalid("own_role", OWN_ROLE_CHANGE));
        }
        // A block made here is not a SCIM client's to lift.
        #[cfg(feature = "roles")]
        if ch.active == Some(true) {
            crate::scim::sql::FORGET_BLOCK
                .bind(id)
                .execute(&mut tx)
                .await?;
        }
        // Checked inside the transaction, after the change.
        let admins: i64 = {
            #[cfg(feature = "roles")]
            {
                crate::roles::active_admin_count(&mut tx).await?
            }
            #[cfg(not(feature = "roles"))]
            {
                sql::ACTIVE_COUNT.q().scalar(&mut tx).await?
            }
        };
        if admins == 0 {
            return Err(AuthError::invalid(
                "roles",
                "would leave the site without an active administrator",
            ));
        }
        if !changed.is_empty() {
            let e = account_entry(actor, "update", id, changed, None);
            outbox::audit(&mut tx, &e).await?;
        }
        tx.commit().await?;
        self.relay_now().await;
        self.user(id).await?.ok_or(AuthError::NotFound)
    }

    /// The change of [`Self::update_user`] in a transaction that still has
    /// to be checked, audited and committed. It holds the account's row.
    /// Also what really changed, as an audit entry says it.
    pub(crate) async fn begin_update(
        &self,
        id: i64,
        expected_version: i32,
        ch: &UserChanges,
    ) -> Result<(Tx, Map<String, Json>), AuthError> {
        let mut errs = Vec::new();
        let email = ch.email.as_deref().map(normalize_email);
        if let Some(e) = &email
            && !valid_email(e)
        {
            errs.push(("email".into(), "is not a valid email address".into()));
        }
        let name = ch.name.as_deref().map(|n| n.trim().to_string());
        if let Some(n) = &name {
            check_name(n, &mut errs);
        }
        #[cfg(not(feature = "roles"))]
        if ch.roles.is_some() {
            errs.push((
                "roles".into(),
                "need the `roles` feature, which is not in this build".into(),
            ));
        }
        if !errs.is_empty() {
            return Err(AuthError::Invalid(errs));
        }
        let taken = || AuthError::invalid("email", "is already used by another account");
        // The address and the name are sealed together, so a change of one
        // needs the other as it is; `expected_version` says it still is.
        let mut changed = Map::new();
        let person = if email.is_some() || name.is_some() {
            let now = self.user(id).await?.ok_or(AuthError::NotFound)?;
            let e = match email {
                Some(e) => e,
                None => now.address()?.to_string(),
            };
            if name.is_none() {
                now.address()?;
            }
            let n = name.unwrap_or_else(|| now.name.clone());
            // Sealed fields: that they changed, not from what to what.
            if e != now.email {
                changed.insert("email".into(), json!("changed"));
            }
            if n != now.name {
                changed.insert("name".into(), json!("changed"));
            }
            (e != now.email || n != now.name).then_some((e, n))
        } else {
            None
        };
        let mut sealed = [None, None];
        if let Some((e, n)) = &person {
            if self.id_by_email(e).await?.is_some_and(|other| other != id) {
                return Err(taken());
            }
            if self.user_keys().ring().is_some() {
                let values = [
                    (userkeys::USER_EMAIL, e.as_str()),
                    (userkeys::USER_NAME, n.as_str()),
                ];
                let mut v = self.user_keys().seal(id, &values).await?.into_iter();
                sealed = [v.next(), v.next()];
            }
        }
        let mut index = self.index().await?;
        let mut tx = self.db().begin().await?;
        while person.is_some() && !self.user_keys().hold_index(&mut tx, &index).await? {
            drop(tx);
            self.user_keys().forget_index();
            index = self.index().await?;
            tx = self.db().begin().await?;
        }
        let was_active: Option<bool> = sql::UPDATE_USER
            .bind(id)
            .bind(expected_version)
            .bind(ch.active)
            .bind(Timestamp::now())
            .scalar_opt(&mut tx)
            .await?;
        let Some(was_active) = was_active else {
            let current: Option<i32> = sql::USER_VERSION.bind(id).scalar_opt(&mut tx).await?;
            return Err(match current {
                Some(current) => AuthError::Conflict {
                    expected: expected_version,
                    current,
                },
                None => AuthError::NotFound,
            });
        };
        if let Some(a) = ch.active.filter(|a| *a != was_active) {
            changed.insert("active".into(), json!({ "from": was_active, "to": a }));
        }
        // After the account's row is locked, so its index rows change in turn.
        if let Some((e, n)) = &person {
            let [email_s, name_s] = sealed;
            sql::SET_PERSON
                .bind(id)
                .bind(index.plain(e))
                .bind(index.plain(n).unwrap_or_default())
                .bind(email_s)
                .bind(name_s)
                .execute(&mut tx)
                .await
                .map_err(|e| {
                    let unique = e
                        .as_database_error()
                        .is_some_and(|d| d.is_unique_violation());
                    if unique { taken() } else { e.into() }
                })?;
            sql::DELETE_USER_INDEX.bind(id).execute(&mut tx).await?;
            if !self.store_index(&mut tx, &index, id, e).await? {
                return Err(taken());
            }
        }
        #[cfg(feature = "roles")]
        if let Some(roles) = &ch.roles {
            let before = crate::roles::user_roles(&mut tx, id).await?;
            let after = crate::roles::set_user_roles(&mut tx, id, roles).await?;
            if before != after {
                changed.insert("roles".into(), json!({ "from": before, "to": after }));
            }
        }
        if ch.active == Some(false) {
            sql::DELETE_SESSIONS_OF.bind(id).execute(&mut tx).await?;
            crate::tokens::revoke(&mut tx, id, crate::tokens::Held::Everything).await?;
        }
        Ok((tx, changed))
    }

    /// Why `password` is refused as a new password for `email`, if it is:
    /// the length rules, then the breached-password list (read on this
    /// machine; nothing leaves it).
    pub async fn password_problem(
        &self,
        password: &str,
        email: &str,
    ) -> anyhow::Result<Option<String>> {
        if let Some(m) = password::check_policy(password, email) {
            return Ok(Some(m));
        }
        let Some(list) = self.config().breached.clone() else {
            return Ok(None);
        };
        let p = password.to_string();
        let found = tokio::task::spawn_blocking(move || list.contains(&p))
            .await?
            .context("reading the breached-password list")?;
        Ok(found.then(|| BREACHED.to_string()))
    }

    /// Set a new password (policy checked) and sign the account out
    /// everywhere except `keep_session`. Audited.
    pub async fn set_password(
        &self,
        id: i64,
        new_password: &str,
        keep_session: Option<&Session>,
        actor: &Actor,
    ) -> Result<(), AuthError> {
        let e = account_entry(actor, "set_password", id, Map::new(), None);
        self.store_password(id, new_password, keep_session, &e)
            .await
    }

    /// [`Self::set_password`], with the audit entry that says how.
    async fn store_password(
        &self,
        id: i64,
        new_password: &str,
        keep_session: Option<&Session>,
        entry: &Queued,
    ) -> Result<(), AuthError> {
        let user = self.user(id).await?.ok_or(AuthError::NotFound)?;
        if !self.may_use_password(&user).await? {
            return Err(AuthError::invalid("password", PASSWORDS_REFUSED));
        }
        if let Some(m) = self.password_problem(new_password, user.address()?).await? {
            return Err(AuthError::invalid("password", m));
        }
        let p = new_password.to_string();
        let hash = tokio::task::spawn_blocking(move || password::hash(&p))
            .await
            .context("hashing")??;
        let keep = keep_session
            .map(|s| s.token_hash.clone())
            .unwrap_or_default();
        let now = Timestamp::now();
        let mut tx = self.db().begin().await?;
        sql::SET_PASSWORD
            .bind(id)
            .bind(hash)
            .bind(now)
            .execute(&mut tx)
            .await?;
        sql::DELETE_OTHER_SESSIONS
            .bind(id)
            .bind(keep)
            .execute(&mut tx)
            .await?;
        sql::VOID_RESETS.bind(id).bind(now).execute(&mut tx).await?;
        outbox::audit(&mut tx, entry).await?;
        tx.commit().await?;
        self.relay_now().await;
        Ok(())
    }

    /// Check a password without signing in (re-authentication).
    pub async fn check_password(&self, id: i64, given: &str) -> anyhow::Result<bool> {
        let stored: String = sql::PASSWORD_HASH
            .bind(id)
            .scalar_opt(self.db())
            .await?
            .unwrap_or_default();
        let given = given.to_string();
        Ok(tokio::task::spawn_blocking(move || password::verify(&given, &stored)).await?)
    }

    /// Whether the account has a password it can sign in with (accounts
    /// made through a sign-in provider, or by an administrator without a
    /// password, have none until a reset link sets one).
    pub async fn has_password(&self, id: i64) -> anyhow::Result<bool> {
        let stored: String = sql::PASSWORD_HASH
            .bind(id)
            .scalar_opt(self.db())
            .await?
            .unwrap_or_default();
        Ok(password::is_usable(&stored))
    }

    pub async fn access(&self, user: &User) -> anyhow::Result<Access> {
        if !user.active {
            return Ok(Access::none());
        }
        #[cfg(feature = "roles")]
        {
            crate::roles::access_for(self, user.id).await
        }
        #[cfg(not(feature = "roles"))]
        {
            Ok(Access::full())
        }
    }

    // ----- rate limits -------------------------------------------------------

    pub(crate) async fn recent(
        &self,
        kind: &str,
        key: &LimitKey,
        minutes: i32,
    ) -> anyhow::Result<i64> {
        Ok(sql::RECENT_EVENTS
            .bind(kind)
            .bind(key.all())
            .bind(Timestamp::now().minus_minutes(minutes.into()))
            .scalar(self.db())
            .await?)
    }

    pub(crate) async fn record(&self, kind: &str, keys: &[LimitKey]) -> anyhow::Result<()> {
        let now = Timestamp::now();
        for k in keys {
            sql::INSERT_EVENT
                .bind(kind)
                .bind(k.written())
                .bind(now)
                .execute(self.db())
                .await?;
        }
        // Keep the table small.
        sql::PRUNE_EVENTS
            .bind(now.minus_days(1))
            .execute(self.db())
            .await?;
        Ok(())
    }

    /// Whether password-like sign-in (password, recovery code) for
    /// `email` from `ip` is refused now: the account or the network is on
    /// hold, or goes over its limit now (which puts it on hold, see
    /// [`crate::signin`]). A held account can still step up: passkey,
    /// provider or emailed code.
    pub async fn login_limited(&self, email: &str, ip: Option<&str>) -> anyhow::Result<bool> {
        use crate::signin::{net_key, reason};
        let cfg = self.config();
        let account = self.account_key(email).await?;
        // Holds for too many requests (codes, resets) only drop requests:
        // otherwise anyone could stop an owner's password by asking.
        if self
            .active_hold(&account)
            .await?
            .is_some_and(|r| r != reason::ACCOUNT_REQUESTS)
        {
            return Ok(true);
        }
        if self.recent(FAILURE, &account, WINDOW_MINUTES).await? >= cfg.max_failures_per_account {
            self.hold(&account, reason::ACCOUNT_FAILURES).await?;
            return Ok(true);
        }
        if let Some(ip) = ip
            && self.recent(FAILURE, &net_key(ip), WINDOW_MINUTES).await?
                >= cfg.max_failures_per_address
        {
            self.hold(&net_key(ip), reason::NETWORK_FAILURES).await?;
            return Ok(true);
        }
        Ok(false)
    }

    pub(crate) async fn record_failure(&self, email: &str, ip: Option<&str>) -> anyhow::Result<()> {
        let key = self.account_key(email).await?;
        self.record_failure_of(key, ip).await
    }

    pub(crate) async fn record_failure_of(
        &self,
        account: LimitKey,
        ip: Option<&str>,
    ) -> anyhow::Result<()> {
        let mut keys = vec![account];
        if let Some(ip) = ip {
            keys.push(crate::signin::net_key(ip));
        }
        self.record(FAILURE, &keys).await
    }

    // ----- sign-in -----------------------------------------------------------

    /// Check an email and password. Failures (and checks of unknown or
    /// disabled accounts) count towards the rate limits and take the same
    /// time as a real check.
    pub async fn login(
        &self,
        email: &str,
        given: &str,
        ip: Option<&str>,
    ) -> anyhow::Result<LoginResult> {
        let email = normalize_email(email);
        // Off for everyone: nothing to check, nothing counted.
        if !self.passwords_on().await? {
            return Ok(LoginResult::Invalid);
        }
        if self.login_limited(&email, ip).await? {
            return Ok(LoginResult::Limited);
        }
        let id = self.id_by_email(&email).await?.unwrap_or(NO_USER);
        // Read with and without an account.
        let row: Option<(String, bool)> = sql::LOGIN_ROW.bind(id).fetch_optional(self.db()).await?;
        let (id, stored, active) = match row {
            Some((hash, active)) => (id, Some(hash), active),
            None => (NO_USER, None, false),
        };
        // Privileged accounts never sign in with a password; the answer is
        // the same as a wrong one, and counted and timed like it: read for
        // every address, before the password is checked.
        #[cfg(feature = "roles")]
        let access = crate::roles::role_access(self.db(), id).await?;
        #[cfg(not(feature = "roles"))]
        let access = Access::full();
        let privileged = crate::policy::privileged(&access);
        let given = given.to_string();
        let ok = tokio::task::spawn_blocking(move || {
            password::verify_account(&given, stored.as_deref())
        })
        .await?;
        match id {
            id if ok && active && !privileged => {
                sql::CLEAR_EVENTS
                    .bind(FAILURE)
                    .bind(self.account_key(&email).await?.all())
                    .execute(self.db())
                    .await?;
                let user = self.user(id).await?.context("user vanished")?;
                if !user.email_verified && self.config().verify_email {
                    return Ok(LoginResult::Unverified(user));
                }
                Ok(LoginResult::Ok(user))
            }
            _ => {
                self.record_failure(&email, ip).await?;
                Ok(LoginResult::Invalid)
            }
        }
    }

    /// Check the TOTP code of a half-signed-in session. Wrong codes count as
    /// failed sign-ins.
    pub async fn check_totp(
        &self,
        session: &Session,
        code: &str,
        ip: Option<&str>,
    ) -> anyhow::Result<LoginResult> {
        self.verify_totp(&session.user, code, ip).await
    }

    /// Check a TOTP code of `user` (sign-in's second step, and the
    /// control room's re-check before a dangerous lever). Wrong codes count
    /// as failed sign-ins; each code is accepted once.
    pub async fn verify_totp(
        &self,
        user: &User,
        code: &str,
        ip: Option<&str>,
    ) -> anyhow::Result<LoginResult> {
        if self.login_limited(user.address()?, ip).await? {
            return Ok(LoginResult::Limited);
        }
        let (totp_secret, totp_last_step): (Option<String>, Option<i64>) =
            sql::TOTP_ROW.bind(user.id).fetch_one(self.db()).await?;
        let plain = match totp_secret.as_deref() {
            Some(stored) => Some(self.totp_plain(user.id, stored)?),
            None => None,
        };
        let step = plain
            .as_deref()
            .and_then(|s| totp::verify(s, code, totp::current_step(), totp_last_step));
        let Some(step) = step else {
            self.record_failure(user.address()?, ip).await?;
            return Ok(LoginResult::Invalid);
        };
        // Accept each step once, even under concurrent requests.
        let claimed = sql::CLAIM_TOTP_STEP
            .bind(user.id)
            .bind(step as i64)
            .execute(self.db())
            .await?;
        if claimed != 1 {
            self.record_failure(user.address()?, ip).await?;
            return Ok(LoginResult::Invalid);
        }
        Ok(LoginResult::Ok(user.clone()))
    }

    /// Whether two-factor sign-in can be turned on: TOTP secrets are only
    /// stored encrypted, which needs the site key.
    pub fn totp_available(&self) -> bool {
        self.config().site_key.is_some()
    }

    /// A stored TOTP secret in plain base32.
    fn totp_plain(&self, user_id: i64, stored: &str) -> anyhow::Result<String> {
        if !crate::sitekey::is_sealed(stored) {
            // Stored before v0.4; encrypted by `encrypt_legacy_totp`.
            return Ok(stored.to_string());
        }
        match &self.config().site_key {
            Some(k) => k.open(user_id, stored),
            None => anyhow::bail!(
                "two-factor secrets are encrypted but no site key is set: set {} or [auth] \
                 secret_key_file",
                crate::sitekey::KEY_ENV
            ),
        }
    }

    /// Turn on two-factor sign-in with `secret` once `code` proves the
    /// authenticator has it. The secret is stored encrypted with the site
    /// key; without one this fails with a message saying how to set it.
    pub async fn enable_totp(
        &self,
        user_id: i64,
        secret_b32: &str,
        code: &str,
        actor: &Actor,
    ) -> anyhow::Result<bool> {
        // TOTP follows the password policy and is never for privileged
        // accounts (D012); the pages hide the form, this is the backstop.
        let Some(user) = self.user(user_id).await? else {
            return Ok(false);
        };
        if !self.may_use_totp(&user).await? {
            anyhow::bail!(
                "two-factor codes are off on this site (they follow the password policy)"
            );
        }
        let Some(key) = &self.config().site_key else {
            anyhow::bail!(
                "two-factor sign-in needs a site key to encrypt its secrets: set {} (32+ random \
                 characters) or [auth] secret_key_file, and restart",
                crate::sitekey::KEY_ENV
            );
        };
        let Some(step) = totp::verify(secret_b32, code, totp::current_step(), None) else {
            return Ok(false);
        };
        let sealed = key.seal(user_id, secret_b32)?;
        let mut tx = self.db().begin().await?;
        sql::ENABLE_TOTP
            .bind(user_id)
            .bind(sealed)
            .bind(step as i64)
            .bind(Timestamp::now())
            .execute(&mut tx)
            .await?;
        let e = account_entry(actor, "totp_on", user_id, Map::new(), None);
        outbox::audit(&mut tx, &e).await?;
        tx.commit().await?;
        self.relay_now().await;
        Ok(true)
    }

    /// At start: check that two-factor secrets can be read, and encrypt
    /// any stored in plain text by earlier versions. Fails with a clear
    /// message when accounts use two-factor sign-in but no key is set.
    /// Returns how many secrets it encrypted.
    pub async fn check_totp_storage(&self) -> anyhow::Result<usize> {
        let rows: Vec<(i64, String)> = sql::TOTP_SECRETS.q().fetch_all(self.db()).await?;
        if rows.is_empty() {
            return Ok(0);
        }
        let Some(key) = &self.config().site_key else {
            anyhow::bail!(
                "{} account(s) use two-factor sign-in, but no site key is set to protect their \
                 secrets: set {} (32+ random characters, e.g. `openssl rand -base64 48`) or \
                 [auth] secret_key_file",
                rows.len(),
                crate::sitekey::KEY_ENV
            );
        };
        let mut n = 0;
        for (id, secret) in rows {
            if crate::sitekey::is_sealed(&secret) {
                key.open(id, &secret)?;
                continue;
            }
            let sealed = key.seal(id, &secret)?;
            sql::SEAL_TOTP
                .bind(id)
                .bind(sealed)
                .bind(secret)
                .execute(self.db())
                .await?;
            n += 1;
        }
        Ok(n)
    }

    /// Turn two-factor sign-in off. Audited, if it was on.
    pub async fn disable_totp(&self, user_id: i64, actor: &Actor) -> anyhow::Result<()> {
        let mut tx = self.db().begin().await?;
        let off = sql::DISABLE_TOTP
            .bind(user_id)
            .bind(Timestamp::now())
            .execute(&mut tx)
            .await?;
        if off == 0 {
            return Ok(());
        }
        let e = account_entry(actor, "totp_off", user_id, Map::new(), None);
        outbox::audit(&mut tx, &e).await?;
        tx.commit().await?;
        self.relay_now().await;
        Ok(())
    }

    // ----- sessions ----------------------------------------------------------

    /// [`Self::start_session_with`] without a TOTP code.
    pub async fn start_session(
        &self,
        user_id: i64,
        stage: Stage,
        by: SignedBy,
        ip: Option<&str>,
        user_agent: &str,
    ) -> anyhow::Result<String> {
        self.start_session_with(user_id, stage, (by, false), ip, user_agent)
            .await
    }

    /// Start a session; returns the cookie token. Sign-in always starts a
    /// new session (no fixation). `by`: how it began, and whether a TOTP
    /// code was proved. Ends the account's oldest sessions over its role's
    /// limit.
    pub async fn start_session_with(
        &self,
        user_id: i64,
        stage: Stage,
        (by, totp): (SignedBy, bool),
        ip: Option<&str>,
        user_agent: &str,
    ) -> anyhow::Result<String> {
        let token = secret::token();
        let ua: String = user_agent.chars().take(300).collect();
        // A half-signed-in session lives 10 minutes.
        let minutes = if stage == Stage::Full {
            i64::from(self.config().session_hours) * 60
        } else {
            10
        };
        let shown = [
            (userkeys::SESSION_IP, ip.unwrap_or_default()),
            (userkeys::SESSION_AGENT, ua.as_str()),
        ];
        let [ip, ua] = self.to_store(user_id, shown).await;
        let now = Timestamp::now();
        sql::INSERT_SESSION
            .bind(secret::hash_token(&token))
            .bind(user_id)
            .bind(secret::token())
            .bind(stage.as_str())
            .bind(now)
            .bind(now.plus_minutes(minutes))
            .bind(ip)
            .bind(ua)
            .bind(by == SignedBy::Passkey)
            .bind(by.as_str())
            .bind(totp)
            .execute(self.db())
            .await?;
        if stage == Stage::Full {
            // `session` refuses the ones over the limit too, so a sign-in on
            // another node at this moment changes nothing.
            #[cfg(feature = "roles")]
            {
                let policy = crate::roles::role_access(self.db(), user_id).await?.policy;
                if let Some(max) = policy.max_sessions {
                    let idle = self.config().idle_minutes;
                    let idle = policy.idle_minutes.map_or(idle, |m| idle.min(m as u32));
                    sql::TRIM_SESSIONS
                        .bind(user_id)
                        .bind(now)
                        .bind(now.minus_minutes(idle.into()))
                        .bind(i64::from(max))
                        .execute(self.db())
                        .await?;
                }
            }
            sql::TOUCH_LOGIN
                .bind(user_id)
                .bind(now)
                .execute(self.db())
                .await?;
        }
        // Expired sessions are useless; drop them now and then.
        sql::PRUNE_SESSIONS.bind(now).execute(self.db()).await?;
        Ok(token)
    }

    /// The session for a cookie token, if it is valid (not expired, not
    /// idle too long, account active). Refreshes its last-seen time. A
    /// session of a privileged account ([`crate::policy::privileged`]) that
    /// began without a passkey is not valid: the role was given after it
    /// began (D056). The account's role may end it sooner or ask for a
    /// second factor it hasn't proved: then it is half signed in
    /// ([`crate::sessions`]).
    pub async fn session(&self, token: &str) -> anyhow::Result<Option<Session>> {
        if !secret::is_token(token) {
            return Ok(None);
        }
        let hash = secret::hash_token(token);
        let now = Timestamp::now();
        let row: Option<SessionRow> = sql::SESSION
            .bind(hash.clone())
            .bind(now)
            .bind(now.minus_minutes(i64::from(self.config().idle_minutes)))
            .bind(now.minus_minutes(1))
            .fetch_optional(self.db())
            .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        let Some(mut stage) = Stage::parse(&row.stage) else {
            return Ok(None);
        };
        let Some(user) = self.user(row.user_id).await? else {
            return Ok(None);
        };
        let access = self.access(&user).await?;
        let (proved, by) = (row.proved, SignedBy::parse(row.method.as_deref()));
        if stage == Stage::Full {
            let policy = access.policy;
            if (!proved && crate::policy::privileged(&access))
                || policy.ends(row.created_at, row.last_seen_at, &row.newer, now)
            {
                return Ok(None);
            }
            let has = crate::sessions::Proved {
                proved,
                by,
                totp: row.totp,
            };
            let on = row.passwords && !self.config().host_forbids_passwords;
            stage = crate::sessions::stage_owed(&user, &access, has, on);
        }
        if row.stale {
            let touched = sql::TOUCH_SESSION
                .bind(hash.clone())
                .bind(now)
                .execute(self.db())
                .await;
            engine_db::health::unless_moving(touched)?;
        }
        Ok(Some(Session {
            token_hash: hash,
            user,
            csrf: row.csrf_token,
            stage,
            access,
            checked_at: row.checked_at,
            checked_with: row.checked_with,
            proved,
            by,
            totp: row.totp,
        }))
    }

    pub async fn end_session(&self, session: &Session) -> anyhow::Result<()> {
        sql::DELETE_SESSION
            .bind(session.token_hash.clone())
            .execute(self.db())
            .await?;
        Ok(())
    }

    /// Sign an account out everywhere, and the apps it let in with it.
    pub async fn end_all_sessions(&self, user_id: i64) -> anyhow::Result<()> {
        let mut tx = self.db().begin().await?;
        sql::DELETE_SESSIONS_OF
            .bind(user_id)
            .execute(&mut tx)
            .await?;
        crate::tokens::revoke(&mut tx, user_id, crate::tokens::Held::Apps).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Sign every account out everywhere (the control room's "revoke
    /// all" lever). Returns how many sessions ended.
    pub async fn end_every_session(&self) -> anyhow::Result<u64> {
        Ok(sql::DELETE_ALL_SESSIONS.q().execute(self.db()).await?)
    }

    // ----- password reset ----------------------------------------------------

    /// Make a single-use reset link for an account (CLI, admin, and
    /// [`Self::request_reset`]).
    pub async fn reset_link(&self, user_id: i64) -> anyhow::Result<String> {
        let token = secret::token();
        let now = Timestamp::now();
        sql::INSERT_RESET
            .bind(secret::hash_token(&token))
            .bind(user_id)
            .bind(now)
            .bind(now.plus_minutes(RESET_MINUTES.into()))
            .execute(self.db())
            .await?;
        Ok(format!(
            "{}/account/reset/confirm/?token={token}",
            self.public_url()
        ))
    }

    /// Send a reset link to `email`'s owner, if the account exists and is
    /// active. Answers the same either way (no account enumeration), and
    /// quietly drops requests over the limits (3 per account and 10 per
    /// address per hour). The account is looked up after the answer.
    pub async fn request_reset(&self, email: &str, ip: Option<&str>) -> anyhow::Result<()> {
        let email = normalize_email(email);
        if !self.admit(RESET, Some(&email), ip, 60, (3, 10)).await? {
            return Ok(());
        }
        let auth = self.clone();
        self.later("the password reset message", async move {
            auth.send_reset(&email).await
        })
        .await;
        Ok(())
    }

    /// The follow-up of [`Self::request_reset`]: nothing without an
    /// (active) account.
    async fn send_reset(&self, email: &str) -> anyhow::Result<()> {
        let Some(user) = self.user_by_email(email).await?.filter(|u| u.active) else {
            return Ok(());
        };
        // No mail for accounts that may not use a password (the page
        // answers the same either way).
        if !self.may_use_password(&user).await? {
            return Ok(());
        }
        let link = self.reset_link(user.id).await?;
        let msg = crate::notify::Message {
            to: user.email.clone(),
            to_name: user.name.clone(),
            template: "password_reset".into(),
            data: serde_json::json!({ "link": link, "valid_minutes": RESET_MINUTES }),
        };
        self.notifier().send(msg).await
    }

    /// The account a reset token belongs to, if it is unused and unexpired.
    pub async fn reset_user(&self, token: &str) -> anyhow::Result<Option<User>> {
        if !secret::is_token(token) {
            return Ok(None);
        }
        let id: Option<i64> = sql::RESET_USER
            .bind(secret::hash_token(token))
            .bind(Timestamp::now())
            .scalar_opt(self.db())
            .await?;
        match id {
            Some(id) => self.user(id).await,
            None => Ok(None),
        }
    }

    /// Set a new password with a reset token. The token is used up, other
    /// tokens of the account are voided, and every session ends.
    pub async fn reset_password(&self, token: &str, new_password: &str) -> Result<User, AuthError> {
        let user = self
            .reset_user(token)
            .await?
            .ok_or_else(|| AuthError::invalid("token", "is invalid, used or expired"))?;
        if !self.may_use_password(&user).await? {
            return Err(AuthError::invalid("password", PASSWORDS_REFUSED));
        }
        if let Some(m) = self.password_problem(new_password, user.address()?).await? {
            return Err(AuthError::invalid("password", m));
        }
        // Claim the token first, so it works once even under races.
        let claimed = sql::CLAIM_RESET
            .bind(secret::hash_token(token))
            .bind(Timestamp::now())
            .execute(self.db())
            .await?;
        if claimed != 1 {
            return Err(AuthError::invalid("token", "is invalid, used or expired"));
        }
        let e = account_entry(
            &own_actor(&user),
            "reset_password",
            user.id,
            Map::new(),
            Some("with a reset link"),
        );
        self.store_password(user.id, new_password, None, &e).await?;
        sql::CLEAR_EVENTS
            .bind(FAILURE)
            .bind(self.account_key(user.address()?).await?.all())
            .execute(self.db())
            .await?;
        // Following an emailed link proves the address too.
        self.mark_verified(user.id).await?;
        Ok(user)
    }

    // ----- email verification ------------------------------------------------

    /// Make a single-use link that proves `user_id` owns its address
    /// (valid [`VERIFY_HOURS`]).
    pub async fn verification_link(&self, user_id: i64) -> anyhow::Result<String> {
        let token = secret::token();
        let now = Timestamp::now();
        sql::INSERT_VERIFICATION
            .bind(secret::hash_token(&token))
            .bind(user_id)
            .bind(now)
            .bind(now.plus_minutes(VERIFY_HOURS * 60))
            .execute(self.db())
            .await?;
        Ok(format!(
            "{}/account/verify/?token={token}",
            self.public_url()
        ))
    }

    /// Send a new verification link to an unverified account (at most 3 an
    /// hour per account; extra requests are dropped silently).
    pub async fn resend_verification(&self, user: &User) -> anyhow::Result<()> {
        if user.email_verified {
            return Ok(());
        }
        let recent: i64 = sql::RECENT_VERIFICATIONS
            .bind(user.id)
            .bind(Timestamp::now().minus_minutes(60))
            .scalar(self.db())
            .await?;
        if recent >= 3 {
            return Ok(());
        }
        let link = self.verification_link(user.id).await?;
        let msg = crate::notify::Message {
            to: user.email.clone(),
            to_name: user.name.clone(),
            template: "verify_email".into(),
            data: serde_json::json!({ "link": link, "valid_hours": VERIFY_HOURS }),
        };
        if let Err(e) = self.notifier().send(msg).await {
            eprintln!("auth: could not send the verification message: {e:#}");
        }
        Ok(())
    }

    /// Use a verification token. Returns the account it verified, or
    /// `None` when the token is unknown, used or expired.
    pub async fn verify_email(&self, token: &str) -> anyhow::Result<Option<User>> {
        if !secret::is_token(token) {
            return Ok(None);
        }
        let id: Option<i64> = sql::CLAIM_VERIFICATION
            .bind(secret::hash_token(token))
            .bind(Timestamp::now())
            .scalar_opt(self.db())
            .await?;
        let Some(id) = id else {
            return Ok(None);
        };
        self.mark_verified(id).await?;
        self.user(id).await
    }

    /// Mark an address as verified (also used by administrators).
    pub async fn mark_verified(&self, user_id: i64) -> anyhow::Result<()> {
        sql::MARK_VERIFIED
            .bind(user_id)
            .bind(Timestamp::now())
            .execute(self.db())
            .await?;
        Ok(())
    }
}

/// Who makes an account when somebody signs up.
fn registration() -> Actor {
    Actor::system("registration")
}

/// Why [`Auth::update_user`] refused a change of one's own roles: a message
/// of the catalogue.
pub const OWN_ROLE_CHANGE: &str = "account-own-role-refused";

/// How long an email verification link works.
pub const VERIFY_HOURS: i64 = 48;
