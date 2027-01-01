//! Passkeys, recovery codes and single-use setup links: passwordless
//! sign-in, part 1 (see [`crate::webauthn`] for the checks themselves).
//!
//! * Enrolment and sign-in are two steps. The page asks for options
//!   ([`Auth::passkey_creation_options`], [`Auth::passkey_request_options`]),
//!   which carry a fresh challenge stored (as its SHA-256) for five
//!   minutes; the answer consumes it, so each challenge works once.
//! * Sign-in uses discoverable credentials: the passkey names the account,
//!   nobody types an address.
//! * Recovery codes: ten single-use 80-bit codes, shown once.
//! * Setup links: what `engine user create` prints instead of asking for a
//!   password. Following one (once, within an hour) enrols a passkey and
//!   signs in.

use engine_db::Timestamp;
use engine_lifecycle::Actor;
use serde::Serialize;
use serde_json::{Map, Value, json};

use crate::accounts::{FAILURE, LoginResult, Session, Stage, User, WINDOW_MINUTES};
use crate::outbox::{self, account_entry, own_actor};
use crate::webauthn::{self, ClientData, Credential, NewCredential, RelyingParty};
use crate::{Auth, AuthError, Proof, secret, sql};

const CHALLENGE_MINUTES: i64 = 5;
/// How long a setup link works.
pub const SETUP_MINUTES: i64 = 60;
const RECOVERY_CODES: usize = 10;
const NAME_CHARS: usize = 60;

/// A registered passkey, as its owner sees it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Passkey {
    pub id: i64,
    pub name: String,
    /// Synced (phone, password manager) rather than bound to one device.
    pub synced: bool,
    pub created_at: String,
    pub last_used_at: Option<String>,
}

#[derive(sqlx::FromRow)]
struct PasskeyRow {
    id: i64,
    name: String,
    backup_eligible: bool,
    created_at: Timestamp,
    last_used_at: Option<Timestamp>,
}

/// Key id, account, COSE key, counter, the account's user handle.
type LoginKeyRow = (i64, i64, Vec<u8>, i64, Vec<u8>);

/// A checked passkey assertion: the signing account's id, or the refusal
/// (`Invalid` or `Limited`).
/// The signing account's id and the passkey's id.
type Assertion = Result<(i64, i64), LoginResult>;

fn bad(msg: &str) -> AuthError {
    AuthError::invalid("passkey", msg)
}

const REFUSED: &str = "The passkey was not accepted. Please try again.";

impl Auth {
    /// The site as a WebAuthn relying party (from its public URL).
    pub fn relying_party(&self) -> anyhow::Result<RelyingParty> {
        let rp = RelyingParty::from_url(self.public_url())
            .ok_or_else(|| anyhow::anyhow!("passkeys: no host in the public URL"))?;
        match &self.config().admin_url {
            Some(a) => rp.with_admin(a).ok_or_else(|| {
                anyhow::anyhow!(
                    "[auth] admin_url: the admin's host must be the public URL's host or a \
                     name under it (the passkey domain)"
                )
            }),
            None => Ok(rp),
        }
    }

    /// Passkeys `user` must have registered under `[auth] admin_passkeys`
    /// (0 when the rule does not apply to them).
    pub fn passkeys_required(&self, is_admin: bool) -> i64 {
        if is_admin {
            self.config().admin_passkeys.max(0)
        } else {
            0
        }
    }

    /// Whether `user` has the backup of DECISIONS.md D008: a passkey more
    /// than [`Self::passkeys_required`], or unused codes of a recovery code
    /// set they confirmed by typing one back. Always true when the rule
    /// does not apply to them (`[auth] admin_passkeys = 0`, not an
    /// administrator).
    pub fn backup_confirmed(&self, user: &User, is_admin: bool) -> bool {
        let required = self.passkeys_required(is_admin);
        required == 0 || user.passkeys > required || user.backup_codes > 0
    }

    /// Whether `user` owes the backup step now: the passkeys the rule asks
    /// for are there, the backup is not. The admin stays locked until done.
    pub fn backup_step_due(&self, user: &User, is_admin: bool) -> bool {
        let required = self.passkeys_required(is_admin);
        required > 0 && user.passkeys >= required && !self.backup_confirmed(user, is_admin)
    }

    /// Whether the backup step is offered at all (`[auth] admin_passkeys`
    /// above 0): after a first passkey, everyone is shown it; only
    /// administrators must finish it.
    pub fn backup_step_on(&self) -> bool {
        self.config().admin_passkeys > 0
    }

    async fn new_challenge(&self, purpose: &str, user_id: Option<i64>) -> anyhow::Result<String> {
        let challenge = secret::random_bytes(32);
        let now = Timestamp::now();
        sql::PRUNE_CHALLENGES.bind(now).execute(self.db()).await?;
        sql::INSERT_CHALLENGE
            .bind(secret::hash_token(&webauthn::b64(&challenge)))
            .bind(purpose)
            .bind(user_id)
            .bind(now.plus_minutes(CHALLENGE_MINUTES))
            .execute(self.db())
            .await?;
        Ok(webauthn::b64(&challenge))
    }

    /// Consume the challenge the browser answered; false when it is
    /// unknown, used, expired, or for another purpose or account.
    async fn take_challenge(
        &self,
        client: &ClientData,
        purpose: &str,
        user_id: Option<i64>,
    ) -> anyhow::Result<bool> {
        let n = sql::TAKE_CHALLENGE
            .bind(secret::hash_token(&webauthn::b64(&client.challenge)))
            .bind(purpose)
            .bind(user_id)
            .bind(Timestamp::now())
            .execute(self.db())
            .await?;
        Ok(n == 1)
    }

    // ----- enrolment ------------------------------------------------------------

    /// `navigator.credentials.create` options for adding a passkey to `user`.
    pub async fn passkey_creation_options(&self, user: &User) -> anyhow::Result<Value> {
        let rp = self.relying_party()?;
        let challenge = self.new_challenge("register", Some(user.id)).await?;
        let (handle,): (Vec<u8>,) = sql::PASSKEY_HANDLE
            .bind(user.id)
            .fetch_one(self.db())
            .await?;
        let existing: Vec<(Vec<u8>,)> = sql::CREDENTIAL_IDS
            .bind(user.id)
            .fetch_all(self.db())
            .await?;
        Ok(json!({ "publicKey": {
            "rp": { "id": rp.id, "name": self.site_name() },
            "user": {
                "id": webauthn::b64(&handle),
                "name": user.email,
                "displayName": user.display_name(),
            },
            "challenge": challenge,
            "pubKeyCredParams": webauthn::ALGORITHMS
                .iter()
                .map(|a| json!({ "type": "public-key", "alg": a }))
                .collect::<Vec<_>>(),
            "timeout": CHALLENGE_MINUTES * 60_000,
            "attestation": "none",
            "authenticatorSelection": {
                "residentKey": "required",
                "requireResidentKey": true,
                "userVerification": "required",
            },
            "excludeCredentials": existing
                .iter()
                .map(|(id,)| json!({ "type": "public-key", "id": webauthn::b64(id) }))
                .collect::<Vec<_>>(),
        }}))
    }

    /// Check the browser's answer to [`Self::passkey_creation_options`].
    async fn verify_new_passkey(
        &self,
        user: &User,
        credential: &str,
    ) -> Result<NewCredential, AuthError> {
        let cred = Credential::parse(credential).map_err(|_| bad(REFUSED))?;
        let client =
            ClientData::parse(&cred.response.client_data_json).map_err(|_| bad(REFUSED))?;
        if !self
            .take_challenge(&client, "register", Some(user.id))
            .await?
        {
            return Err(bad("The passkey request expired. Please try again."));
        }
        let rp = self.relying_party()?;
        webauthn::verify_registration(&rp, &client, &cred).map_err(|e| {
            eprintln!("auth: passkey enrolment refused: {e}");
            bad(REFUSED)
        })
    }

    async fn store_passkey(
        &self,
        user: &User,
        cred: NewCredential,
        name: &str,
        actor: &Actor,
    ) -> Result<Passkey, AuthError> {
        let mut name: String = name.trim().chars().take(NAME_CHARS).collect();
        if name.is_empty() {
            name = format!("Passkey {}", user.passkeys + 1);
        }
        let now = Timestamp::now();
        let mut tx = self.db().begin().await?;
        let id: Option<(i64,)> = sql::INSERT_PASSKEY
            .bind(user.id)
            .bind(&cred.id)
            .bind(&cred.public_key)
            .bind(i32::try_from(cred.alg).unwrap_or_default())
            .bind(i64::from(cred.sign_count))
            .bind(cred.backup_eligible)
            .bind(&cred.aaguid[..])
            .bind(&name)
            .bind(now)
            .fetch_optional(&mut tx)
            .await?;
        let Some((id,)) = id else {
            return Err(bad("This passkey is already registered."));
        };
        let e = account_entry(actor, "add_passkey", user.id, passkey(id), None);
        outbox::audit(&mut tx, &e).await?;
        tx.commit().await?;
        self.relay_now().await;
        Ok(Passkey {
            id,
            name,
            synced: cred.backup_eligible,
            created_at: now.iso(),
            last_used_at: None,
        })
    }

    /// Register the passkey `credential` (the page's JSON answer to
    /// [`Self::passkey_creation_options`]) for `user`. Audited.
    pub async fn add_passkey(
        &self,
        user: &User,
        credential: &str,
        name: &str,
        actor: &Actor,
    ) -> Result<Passkey, AuthError> {
        let cred = self.verify_new_passkey(user, credential).await?;
        let key = self.store_passkey(user, cred, name, actor).await?;
        self.security_alert_logged(
            user,
            "passkey_added",
            serde_json::json!({ "name": key.name }),
        )
        .await;
        Ok(key)
    }

    /// `user`'s passkeys, oldest first.
    pub async fn passkeys(&self, user_id: i64) -> anyhow::Result<Vec<Passkey>> {
        let rows: Vec<PasskeyRow> = sql::PASSKEYS.bind(user_id).fetch_all(self.db()).await?;
        Ok(rows
            .into_iter()
            .map(|r| Passkey {
                id: r.id,
                name: r.name,
                synced: r.backup_eligible,
                created_at: r.created_at.iso(),
                last_used_at: r.last_used_at.map(|t| t.iso()),
            })
            .collect())
    }

    /// Remove one of `user`'s passkeys. Refused when it would leave fewer
    /// than `[auth] admin_passkeys` (administrators) or none at all for an
    /// account without a password: add the replacement first. Audited.
    pub async fn remove_passkey(
        &self,
        user: &User,
        is_admin: bool,
        passkey_id: i64,
        actor: &Actor,
    ) -> Result<(), AuthError> {
        let floor = if self.has_password(user.id).await? {
            0
        } else {
            1
        };
        // An administrator whose backup is the extra passkey keeps it
        // until a confirmed recovery code set takes its place (D008).
        let required = self.passkeys_required(is_admin);
        let backup = i64::from(required > 0 && user.backup_codes == 0);
        let keep = (required + backup).max(floor);
        let mut tx = self.db().begin().await?;
        let n = sql::DELETE_PASSKEY
            .bind(passkey_id)
            .bind(user.id)
            .bind(keep)
            .execute(&mut tx)
            .await?;
        if n == 1 {
            let e = account_entry(actor, "remove_passkey", user.id, passkey(passkey_id), None);
            outbox::audit(&mut tx, &e).await?;
            tx.commit().await?;
            self.relay_now().await;
            self.security_alert_logged(user, "passkey_removed", serde_json::json!({}))
                .await;
            return Ok(());
        }
        drop(tx);
        if self
            .passkeys(user.id)
            .await?
            .iter()
            .any(|p| p.id == passkey_id)
        {
            return Err(bad(&format!(
                "Add another passkey (or confirm a set of recovery codes) before removing \
                 this one: this account needs at least {keep}."
            )));
        }
        Err(AuthError::NotFound)
    }

    // ----- sign-in ----------------------------------------------------------------

    /// `navigator.credentials.get` options for signing in.
    pub async fn passkey_request_options(&self) -> anyhow::Result<Value> {
        self.request_options("login", None).await
    }

    /// Options for re-checking a signed-in operator before a lever: a
    /// fresh challenge bound to `user_id`, offering that account's
    /// passkeys; [`Self::confirm_passkey`] takes the answer.
    pub async fn confirm_options(&self, user_id: i64) -> anyhow::Result<Value> {
        self.request_options("confirm", Some(user_id)).await
    }

    async fn request_options(&self, purpose: &str, user_id: Option<i64>) -> anyhow::Result<Value> {
        let rp = self.relying_party()?;
        let challenge = self.new_challenge(purpose, user_id).await?;
        let allow: Vec<Value> = match user_id {
            Some(id) => sql::CREDENTIAL_IDS
                .bind(id)
                .fetch_all(self.db())
                .await?
                .into_iter()
                .map(|(c,): (Vec<u8>,)| json!({ "type": "public-key", "id": webauthn::b64(&c) }))
                .collect(),
            None => Vec::new(),
        };
        Ok(json!({ "publicKey": {
            "challenge": challenge,
            "rpId": rp.id,
            "timeout": CHALLENGE_MINUTES * 60_000,
            "userVerification": "required",
            "allowCredentials": allow,
        }}))
    }

    pub(crate) async fn address_limited(&self, ip: Option<&str>) -> anyhow::Result<bool> {
        Ok(match ip {
            Some(ip) => {
                self.recent(FAILURE, &crate::signin::net_key(ip), WINDOW_MINUTES)
                    .await?
                    >= self.config().max_failures_per_address
            }
            None => false,
        })
    }

    pub(crate) async fn address_failure(&self, ip: Option<&str>) -> anyhow::Result<LoginResult> {
        if let Some(ip) = ip {
            self.record(FAILURE, &[crate::signin::net_key(ip)]).await?;
        }
        Ok(LoginResult::Invalid)
    }

    /// Sign in with a passkey (the page's JSON answer to
    /// [`Self::passkey_request_options`]). Failures count towards the
    /// client address's limit (there is no account to count them against).
    pub async fn passkey_login(
        &self,
        credential: &str,
        ip: Option<&str>,
    ) -> anyhow::Result<LoginResult> {
        match self.assertion(credential, ip, "login", None).await? {
            Ok((id, _)) => self.signed_in_user(id).await,
            Err(refused) => Ok(refused),
        }
    }

    /// Options for the passkey a half-signed-in account still owes: a
    /// `step` challenge bound to it, answered only at
    /// [`Self::finish_passkey_step`].
    pub async fn passkey_step_options(&self, s: &Session) -> anyhow::Result<Value> {
        self.request_options("step", Some(s.user.id)).await
    }

    /// Check what the half session `s` still owes: a passkey of its own
    /// account, or one of its recovery codes, with sign-in's limits. The
    /// caller then ends `s` and starts a full session.
    pub async fn finish_passkey_step(
        &self,
        s: &Session,
        proof: Proof<'_>,
        ip: Option<&str>,
    ) -> anyhow::Result<LoginResult> {
        if s.stage != Stage::Passkey {
            return Ok(LoginResult::Invalid);
        }
        match proof {
            Proof::Passkey(credential) => {
                match self
                    .assertion(credential, ip, "step", Some(s.user.id))
                    .await?
                {
                    Ok((id, _)) => self.signed_in_user(id).await,
                    Err(refused) => Ok(refused),
                }
            }
            Proof::Code(code) => {
                self.recovery_login_of(s.user.address()?, s.user.id, code, ip)
                    .await
            }
            Proof::HostCode(_) => self.address_failure(ip).await,
        }
    }

    /// A fresh passkey assertion from `user_id`'s own account, answering
    /// [`Self::confirm_options`]: the control room's re-check before a
    /// lever. `Ok(user)` only when the passkey belongs to that account.
    pub async fn confirm_passkey(
        &self,
        user_id: i64,
        credential: &str,
        ip: Option<&str>,
    ) -> anyhow::Result<LoginResult> {
        match self
            .assertion(credential, ip, "confirm", Some(user_id))
            .await?
        {
            Ok((id, _)) if id == user_id => self.signed_in_user(id).await,
            Ok(_) => Ok(LoginResult::Invalid),
            Err(refused) => Ok(refused),
        }
    }

    /// Check a passkey assertion answering a challenge of `purpose`
    /// (bound to `user_id` when given, and then only that account's
    /// passkeys count). `Ok` carries the signing account's id.
    pub(crate) async fn assertion(
        &self,
        credential: &str,
        ip: Option<&str>,
        purpose: &str,
        user_id: Option<i64>,
    ) -> anyhow::Result<Assertion> {
        if self.address_limited(ip).await? {
            return Ok(Err(LoginResult::Limited));
        }
        let (Ok(cred), rp) = (Credential::parse(credential), self.relying_party()?) else {
            return self.address_failure(ip).await.map(Err);
        };
        let (Ok(client), Ok(cred_id)) = (
            ClientData::parse(&cred.response.client_data_json),
            cred.raw_id(),
        ) else {
            return self.address_failure(ip).await.map(Err);
        };
        if !self.take_challenge(&client, purpose, user_id).await? {
            return self.address_failure(ip).await.map(Err);
        }
        let row: Option<LoginKeyRow> = sql::PASSKEY_FOR_LOGIN
            .bind(&cred_id)
            .fetch_optional(self.db())
            .await?;
        // A passkey that is not on file, or not this account's, is checked
        // against a key nobody holds and then refused: the same work as a
        // wrong signature.
        let on_file = row.is_some();
        let (key_id, owner, public_key, count, handle) =
            row.unwrap_or_else(|| (0, 0, webauthn::dummy_public_key().to_vec(), 0, Vec::new()));
        let right_account = user_id.is_none_or(|u| u == owner);
        let right_handle = cred
            .response
            .user_handle
            .as_deref()
            .filter(|h| !h.is_empty())
            .is_none_or(|h| webauthn::unb64(h).is_some_and(|h| h == handle));
        let stored = u32::try_from(count).unwrap_or(u32::MAX);
        let new_count = match webauthn::verify_assertion(&rp, &client, &cred, &public_key, stored) {
            Ok(c) => c,
            Err(e) => {
                eprintln!("auth: passkey sign-in refused: {e}");
                return self.address_failure(ip).await.map(Err);
            }
        };
        if !(on_file && right_account && right_handle) {
            return self.address_failure(ip).await.map(Err);
        }
        // Compare-and-set: two sign-ins racing with one counter value
        // cannot both pass.
        let n = sql::USE_PASSKEY
            .bind(key_id)
            .bind(count)
            .bind(i64::from(new_count))
            .bind(Timestamp::now())
            .execute(self.db())
            .await?;
        if n != 1 {
            return self.address_failure(ip).await.map(Err);
        }
        Ok(Ok((owner, key_id)))
    }

    /// The outcome for an account whose credential checked out.
    async fn signed_in_user(&self, user_id: i64) -> anyhow::Result<LoginResult> {
        Ok(match self.user(user_id).await? {
            Some(u) if !u.active => LoginResult::Invalid,
            Some(u) if !u.email_verified && self.config().verify_email => {
                LoginResult::Unverified(u)
            }
            Some(u) => LoginResult::Ok(u),
            None => LoginResult::Invalid,
        })
    }

    // ----- recovery codes -------------------------------------------------------------

    /// Ten new recovery codes for `user_id` (shown once; only their
    /// SHA-256 is kept). While unused codes of an older set are left, the
    /// new set waits beside it and the old one keeps signing in, until
    /// [`Self::confirm_recovery_code`] takes one of the new codes: so a
    /// new set never leaves an administrator without a backup (D008).
    /// A newer unconfirmed set replaces a waiting one. Audited.
    pub async fn new_recovery_codes(
        &self,
        user_id: i64,
        actor: &Actor,
    ) -> anyhow::Result<Vec<String>> {
        let codes: Vec<String> = (0..RECOVERY_CODES).map(|_| new_code()).collect();
        let now = Timestamp::now();
        let mut tx = self.db().begin().await?;
        sql::DELETE_PENDING_CODES
            .bind(user_id)
            .execute(&mut tx)
            .await?;
        let (live,): (i64,) = sql::RECOVERY_CODES_LEFT
            .bind(user_id)
            .fetch_one(&mut tx)
            .await?;
        if live == 0 {
            // Only used-up codes: the new set is live at once.
            sql::DELETE_LIVE_CODES
                .bind(user_id)
                .execute(&mut tx)
                .await?;
        }
        for c in &codes {
            sql::INSERT_RECOVERY_CODE
                .bind(recovery_hash(c))
                .bind(user_id)
                .bind(now)
                .bind(live > 0)
                .execute(&mut tx)
                .await?;
        }
        let e = account_entry(actor, "new_recovery_codes", user_id, Map::new(), None);
        outbox::audit(&mut tx, &e).await?;
        tx.commit().await?;
        self.relay_now().await;
        if let Some(user) = self.user(user_id).await? {
            self.security_alert_logged(&user, "recovery_codes_new", serde_json::json!({}))
                .await;
        }
        Ok(codes)
    }

    /// Whether `user_id` has a new recovery code set waiting to be
    /// confirmed (the old one still signs in).
    pub async fn recovery_codes_pending(&self, user_id: i64) -> anyhow::Result<bool> {
        let (n,): (i64,) = sql::PENDING_CODES
            .bind(user_id)
            .fetch_one(self.db())
            .await?;
        Ok(n > 0)
    }

    /// Confirm `user_id`'s newest recovery code set by one of its codes
    /// typed back; the code is not used up. A waiting set then replaces
    /// the old one. False when the code is not one of the newest set's
    /// unused codes.
    pub async fn confirm_recovery_code(&self, user_id: i64, code: &str) -> anyhow::Result<bool> {
        let mut tx = self.db().begin().await?;
        let (waiting,): (i64,) = sql::PENDING_CODES.bind(user_id).fetch_one(&mut tx).await?;
        let found: Option<(bool,)> = sql::MATCH_RECOVERY_CODE
            .bind(recovery_hash(code))
            .bind(user_id)
            .fetch_optional(&mut tx)
            .await?;
        match found {
            Some((true,)) => {
                sql::DELETE_LIVE_CODES
                    .bind(user_id)
                    .execute(&mut tx)
                    .await?;
                sql::PROMOTE_PENDING_CODES
                    .bind(user_id)
                    .execute(&mut tx)
                    .await?;
            }
            Some((false,)) if waiting == 0 => {}
            _ => return Ok(false),
        }
        sql::CONFIRM_RECOVERY_CODES
            .bind(user_id)
            .bind(Timestamp::now())
            .execute(&mut tx)
            .await?;
        tx.commit().await?;
        Ok(true)
    }

    /// Unused recovery codes `user_id` has left.
    pub async fn recovery_codes_left(&self, user_id: i64) -> anyhow::Result<i64> {
        let (n,): (i64,) = sql::RECOVERY_CODES_LEFT
            .bind(user_id)
            .fetch_one(self.db())
            .await?;
        Ok(n)
    }

    /// Sign in with an address and one recovery code (for a lost passkey);
    /// the code is used up. Counts towards the sign-in limits like a
    /// password.
    pub async fn recovery_login(
        &self,
        email: &str,
        code: &str,
        ip: Option<&str>,
    ) -> anyhow::Result<LoginResult> {
        let email = crate::normalize_email(email);
        if self.login_limited(&email, ip).await? {
            return Ok(LoginResult::Limited);
        }
        // Tried with and without an account.
        let account = self
            .id_by_email(&email)
            .await?
            .unwrap_or(crate::accounts::NO_USER);
        self.use_recovery_code(&email, account, code, ip).await
    }

    /// [`Self::recovery_login`] for a known account.
    async fn recovery_login_of(
        &self,
        email: &str,
        account: i64,
        code: &str,
        ip: Option<&str>,
    ) -> anyhow::Result<LoginResult> {
        if self.login_limited(email, ip).await? {
            return Ok(LoginResult::Limited);
        }
        self.use_recovery_code(email, account, code, ip).await
    }

    async fn use_recovery_code(
        &self,
        email: &str,
        account: i64,
        code: &str,
        ip: Option<&str>,
    ) -> anyhow::Result<LoginResult> {
        let id: Option<(i64,)> = sql::USE_RECOVERY_CODE_OF
            .bind(recovery_hash(code))
            .bind(account)
            .bind(Timestamp::now())
            .fetch_optional(self.db())
            .await?;
        match id {
            Some((id,)) => self.signed_in_user(id).await,
            None => {
                self.record_failure(email, ip).await?;
                Ok(LoginResult::Invalid)
            }
        }
    }

    // ----- setup links ----------------------------------------------------------------

    /// A single-use link (valid [`SETUP_MINUTES`]) that enrols a passkey for
    /// `user_id` and signs in: how the first administrator gets in, with no
    /// password ever typed.
    pub async fn setup_link(&self, user_id: i64) -> anyhow::Result<String> {
        let path = self.setup_path(user_id).await?;
        // With the door, the link first enrols this device, then goes on
        // to the setup page on the admin origin.
        if self.door_needs_proof() {
            return self
                .door_link(&path, crate::door::Via::SetupLink, None)
                .await;
        }
        Ok(format!("{}{path}", self.admin_base()))
    }

    /// [`Self::setup_link`] without the site's address: where a passkey
    /// sign-up goes on when the address needs no confirming.
    pub async fn setup_path(&self, user_id: i64) -> anyhow::Result<String> {
        let token = secret::token();
        let now = Timestamp::now();
        sql::INSERT_SETUP_LINK
            .bind(secret::hash_token(&token))
            .bind(user_id)
            .bind(now)
            .bind(now.plus_minutes(SETUP_MINUTES))
            .execute(self.db())
            .await?;
        Ok(format!("/account/setup/?token={token}"))
    }

    /// The account of a valid, unused setup link.
    pub async fn setup_user(&self, token: &str) -> anyhow::Result<Option<User>> {
        if !secret::is_token(token) {
            return Ok(None);
        }
        let id: Option<(i64,)> = sql::SETUP_USER
            .bind(secret::hash_token(token))
            .bind(Timestamp::now())
            .fetch_optional(self.db())
            .await?;
        match id {
            Some((id,)) => self.user(id).await,
            None => Ok(None),
        }
    }

    /// Finish a setup link: register the passkey, use the link up and
    /// confirm the address (the link reached its owner). The caller then
    /// starts a session.
    pub async fn finish_setup(
        &self,
        token: &str,
        credential: &str,
        name: &str,
    ) -> Result<(User, Passkey), AuthError> {
        let Some(user) = self.setup_user(token).await? else {
            return Err(AuthError::NotFound);
        };
        let cred = self.verify_new_passkey(&user, credential).await?;
        let claimed = sql::USE_SETUP_LINK
            .bind(secret::hash_token(token))
            .bind(Timestamp::now())
            .execute(self.db())
            .await?;
        if claimed != 1 {
            return Err(AuthError::NotFound);
        }
        let key = self
            .store_passkey(&user, cred, name, &own_actor(&user))
            .await?;
        if !user.email_verified {
            self.mark_verified(user.id).await?;
        }
        let user = self.user(user.id).await?.ok_or(AuthError::NotFound)?;
        Ok((user, key))
    }
}

/// What an audit entry says of a passkey: its id. Its name is the owner's.
fn passkey(id: i64) -> Map<String, Value> {
    Map::from_iter([("passkey".to_string(), id.into())])
}

/// A code people type: 80 random bits as `ABCD-EFGH-IJKL-MNOP`.
pub(crate) fn new_code() -> String {
    let b32 = secret::base32_encode(&secret::random_bytes(10));
    format!(
        "{}-{}-{}-{}",
        &b32[..4],
        &b32[4..8],
        &b32[8..12],
        &b32[12..16]
    )
}

/// Recovery codes are compared without case, spaces or dashes.
pub(crate) fn recovery_hash(code: &str) -> Vec<u8> {
    let norm: String = code
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_uppercase())
        .collect();
    secret::hash_token(&norm)
}

#[cfg(test)]
mod tests {
    #[test]
    fn recovery_codes_compare_loosely() {
        assert_eq!(
            super::recovery_hash("abcd-efgh-2345-6723"),
            super::recovery_hash(" ABCD EFGH 2345 6723 ")
        );
    }
}
