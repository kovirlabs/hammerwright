//! Sign-in throttles, holds and the emailed sign-in (passwordless sign-in,
//! part 2; passkeys are [`crate::passkeys`]).
//!
//! * **Throttles.** Failed sign-ins, emailed sign-ins, resets and
//!   registrations are counted per *target account* (`email:<address>`,
//!   known or not) and per *network* (the address `Trust::client`
//!   resolved, IPv6 by its /64), so attempts spread over many addresses
//!   still add up on the account they aim at.
//! * **Holds.** Going over a limit puts the target on hold for
//!   [`HOLD_MINUTES`] with a reason code ([`reason`]); a hold is a row, so
//!   each one is on record. An account's owner is told once per hold.
//! * **Step up, don't refuse.** A held account still signs in with a
//!   passkey, a provider (OIDC) or an emailed code (confirming by email);
//!   only the password and recovery codes wait. The third hold in a day is
//!   a hold for review ([`reason::REVIEW`], a day long), which also stops
//!   emailed codes, leaving the passkey and the provider.
//! * **Emailed sign-in.** A link and a 6-digit code, valid
//!   [`EMAIL_MINUTES`], single use, bound to the browser that asked (a
//!   cookie whose hash keys the row; the link works only in that browser,
//!   the code is typed there). The answer is the same whether or not the
//!   account exists.

use engine_db::Timestamp;
use serde_json::json;
use sha2::{Digest, Sha256};

use crate::accounts::{FAILURE, LoginResult, Stage, User, WINDOW_MINUTES};
use crate::{Auth, normalize_email, secret, sql};

/// How long a hold lasts.
pub const HOLD_MINUTES: i32 = WINDOW_MINUTES;
/// How long a hold for review lasts.
pub const REVIEW_HOURS: i64 = 24;
/// How long an emailed link and code work.
pub const EMAIL_MINUTES: i64 = 10;
/// Wrong codes before an emailed sign-in is void.
pub const CODE_TRIES: i32 = 5;
/// Emailed sign-ins per account per [`WINDOW_MINUTES`].
pub const EMAIL_PER_ACCOUNT: i64 = 3;
/// Emailed sign-ins asked from one network per [`WINDOW_MINUTES`].
pub const EMAIL_PER_NETWORK: i64 = 10;
/// Registrations aimed at one address per hour.
pub const REGISTER_PER_ACCOUNT: i64 = 3;

pub(crate) const EMAIL_REQUEST: &str = "email_signin";

/// Why a target is on hold (stored with every hold, shown to the owner).
pub mod reason {
    /// Failed sign-ins on one account, from anywhere.
    pub const ACCOUNT_FAILURES: &str = "account_failures";
    /// Failed sign-ins from one network.
    pub const NETWORK_FAILURES: &str = "network_failures";
    /// Emailed sign-ins, resets or registrations aimed at one account.
    pub const ACCOUNT_REQUESTS: &str = "account_requests";
    /// Emailed sign-ins, resets or registrations from one network.
    pub const NETWORK_REQUESTS: &str = "network_requests";
    /// The third hold on an account within a day: only a passkey or a
    /// provider signs in until it ends.
    pub const REVIEW: &str = "review";
}

/// Holds on an account in a day before one becomes a hold for review.
const REVIEW_AFTER: i64 = 3;

/// What events and holds are counted by. An account's is `email:` and the
/// keyed hash of its address (the address itself on a site without a key),
/// known or not.
#[derive(Debug, Clone)]
pub(crate) struct LimitKey {
    /// The one written first; the others are counted too: another index
    /// key's while it is changed, the plain address before the site moved.
    keys: Vec<String>,
    /// Whom a hold is told to.
    email: Option<String>,
}

impl LimitKey {
    pub(crate) fn new(key: String) -> LimitKey {
        LimitKey {
            keys: vec![key],
            email: None,
        }
    }

    pub(crate) fn written(&self) -> &str {
        &self.keys[0]
    }

    pub(crate) fn all(&self) -> &[String] {
        &self.keys
    }
}

/// The limit key of a network (`Auth::client_ip` already masks IPv6).
pub(crate) fn net_key(ip: &str) -> LimitKey {
    LimitKey::new(format!("ip:{ip}"))
}

/// A fresh, uniformly drawn 6-digit code.
fn six_digits() -> String {
    loop {
        let b = secret::random_bytes(4);
        let n = u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
        // Reject the top sliver so every code is equally likely.
        if n < u32::MAX - u32::MAX % 1_000_000 {
            return format!("{:06}", n % 1_000_000);
        }
    }
}

/// The stored hash of a code: bound to the browser's token.
fn code_hash(browser: &str, code: &str) -> Vec<u8> {
    let digits: String = code.chars().filter(char::is_ascii_digit).collect();
    let mut h = Sha256::new();
    h.update(browser.as_bytes());
    h.update(b":");
    h.update(digits.as_bytes());
    h.finalize().to_vec()
}

/// What following an emailed link did.
#[derive(Debug)]
pub enum LinkResult {
    Ok(LoginResult),
    /// The link is live but was opened in another browser: type the code
    /// where you asked.
    OtherBrowser,
    /// Unknown, used or expired.
    Invalid,
}

impl Auth {
    /// The limit key of an address, with an account or not.
    pub(crate) async fn account_key(&self, email: &str) -> anyhow::Result<LimitKey> {
        let email = normalize_email(email);
        let index = self.index().await?;
        let hex = |h: Vec<u8>| h.iter().map(|b| format!("{b:02x}")).collect::<String>();
        let mut keys: Vec<String> = index
            .hashes(&email)
            .into_iter()
            .map(|h| format!("email:{}", hex(h)))
            .collect();
        keys.extend(index.plain(&email).map(|e| format!("email:{e}")));
        Ok(LimitKey {
            keys,
            email: Some(email),
        })
    }

    /// The limit key stored with a pending emailed sign-in; the release
    /// before this one stored the address.
    async fn stored_key(&self, stored: String) -> anyhow::Result<LimitKey> {
        if stored.contains('@') {
            let address = stored.strip_prefix("email:").unwrap_or(&stored);
            return self.account_key(address).await;
        }
        Ok(LimitKey::new(stored))
    }

    /// Put `key` on hold for `reason`, unless it already is. A new hold on
    /// an account tells its owner; the third in a day is a hold for
    /// review. Returns the reason recorded (or the one already active).
    pub(crate) async fn hold(&self, key: &LimitKey, reason: &str) -> anyhow::Result<String> {
        let now = Timestamp::now();
        if let Some(r) = self.active_hold(key).await? {
            return Ok(r);
        }
        let account = key.email.as_deref();
        let mut reason = reason;
        let mut until = now.plus_minutes(HOLD_MINUTES.into());
        if account.is_some()
            && sql::RECENT_HOLDS
                .bind(key.all())
                .bind(now.minus_days(1))
                .scalar::<i64>(self.db())
                .await?
                + 1
                >= REVIEW_AFTER
        {
            reason = reason::REVIEW;
            until = now.plus_minutes(REVIEW_HOURS * 60);
        }
        let new: Option<i64> = sql::INSERT_HOLD
            .bind(key.written())
            .bind(reason)
            .bind(now)
            .bind(until)
            .bind(key.all())
            .scalar_opt(self.db())
            .await?;
        sql::PRUNE_HOLDS
            .bind(now.minus_days(2))
            .execute(self.db())
            .await?;
        eprintln!("auth: sign-in hold on {}: {reason}", key.written());
        if let (Some(_), Some(email)) = (new, account) {
            let (auth, email, reason) = (self.clone(), email.to_string(), reason.to_string());
            self.later("the sign-in hold notice", async move {
                auth.send_hold_notice(&email, &reason).await
            })
            .await;
        }
        Ok(reason.to_string())
    }

    /// Tell the owner of `email`, if it has an account, about a new hold.
    async fn send_hold_notice(&self, email: &str, reason: &str) -> anyhow::Result<()> {
        if let Some(user) = self.user_by_email(email).await?.filter(|u| u.active) {
            let minutes = if reason == reason::REVIEW {
                REVIEW_HOURS * 60
            } else {
                HOLD_MINUTES.into()
            };
            let msg = crate::notify::Message {
                to: user.email.clone(),
                to_name: user.name.clone(),
                template: "sign_in_hold".into(),
                data: json!({
                    "reason": reason,
                    "review": reason == reason::REVIEW,
                    "minutes": minutes,
                    "link": format!("{}/account/login/", self.public_url()),
                }),
            };
            self.notifier().send(msg).await?;
        }
        Ok(())
    }

    pub(crate) async fn active_hold(&self, key: &LimitKey) -> anyhow::Result<Option<String>> {
        Ok(sql::ACTIVE_HOLD
            .bind(key.all())
            .bind(Timestamp::now())
            .scalar_opt(self.db())
            .await?)
    }

    /// The reason `email`'s account is on hold, if it is.
    pub async fn account_hold(&self, email: &str) -> anyhow::Result<Option<String>> {
        self.active_hold(&self.account_key(email).await?).await
    }

    /// Whether `email` and the network `ip` are within `max_*` events of
    /// `kind` in the last `minutes`; over either puts it on hold (and
    /// returns false). Records this request when within.
    pub(crate) async fn admit(
        &self,
        kind: &str,
        email: Option<&str>,
        ip: Option<&str>,
        minutes: i32,
        (max_account, max_net): (i64, i64),
    ) -> anyhow::Result<bool> {
        let mut keys = Vec::with_capacity(2);
        if let Some(e) = email {
            let k = self.account_key(e).await?;
            if self.recent(kind, &k, minutes).await? >= max_account {
                self.hold(&k, reason::ACCOUNT_REQUESTS).await?;
                return Ok(false);
            }
            keys.push(k);
        }
        if let Some(ip) = ip {
            let k = net_key(ip);
            if self.recent(kind, &k, minutes).await? >= max_net {
                self.hold(&k, reason::NETWORK_REQUESTS).await?;
                return Ok(false);
            }
            keys.push(k);
        }
        self.record(kind, &keys).await?;
        Ok(true)
    }

    /// Whether `user` may not sign in by emailed code (DECISIONS.md D009):
    /// privileged accounts ([`crate::policy::privileged`]) never may, whatever `[auth] admin_passkeys` says, so
    /// a hijacked mailbox never reaches the admin; other accounts that can
    /// open the admin (editors, contributors) may until they register
    /// their first passkey.
    pub async fn email_code_refused(&self, user: &User) -> anyhow::Result<bool> {
        let access = self.access(user).await?;
        Ok(crate::policy::privileged(&access) || (access.can_use_admin() && user.passkeys > 0))
    }

    /// Email a sign-in link and code to `email`'s owner, bound to the
    /// browser holding `browser` (a fresh [`secret::token`] the caller
    /// sets as a cookie). Does the same work before the answer whether or
    /// not the account exists: it stores a sign-in nothing matches, and the
    /// follow-up arms it for an account. Over the limits it quietly sends
    /// nothing.
    /// Accounts [`Self::email_code_refused`] and accounts held for review
    /// get a message saying to use a passkey instead (DECISIONS.md D009).
    pub async fn request_email_signin(
        &self,
        email: &str,
        browser: &str,
        ip: Option<&str>,
    ) -> anyhow::Result<()> {
        let email = normalize_email(email);
        if !crate::valid_email(&email) {
            return Ok(());
        }
        let limits = (EMAIL_PER_ACCOUNT, EMAIL_PER_NETWORK);
        if !self
            .admit(EMAIL_REQUEST, Some(&email), ip, WINDOW_MINUTES, limits)
            .await?
        {
            return Ok(());
        }
        let key = self.account_key(&email).await?.written().to_string();
        let now = Timestamp::now();
        sql::PRUNE_EMAIL_SIGNINS
            .bind(now)
            .execute(self.db())
            .await?;
        sql::INSERT_EMAIL_SIGNIN
            .bind(secret::hash_token(browser))
            .bind(secret::random_bytes(32))
            .bind(secret::random_bytes(32))
            .bind(&key)
            .bind(now.plus_minutes(EMAIL_MINUTES))
            .execute(self.db())
            .await?;
        let (auth, browser) = (self.clone(), browser.to_string());
        self.later("the sign-in code", async move {
            auth.send_email_signin(&email, &key, &browser).await
        })
        .await;
        Ok(())
    }

    /// The follow-up of [`Self::request_email_signin`]: give the stored
    /// sign-in the account's link and code, and mail them. Nothing without
    /// an (active) account.
    async fn send_email_signin(&self, email: &str, key: &str, browser: &str) -> anyhow::Result<()> {
        let Some(user) = self.user_by_email(email).await?.filter(|u| u.active) else {
            return Ok(());
        };
        let passkey_only = self.account_hold(email).await?.as_deref() == Some(reason::REVIEW)
            || self.email_code_refused(&user).await?;
        let data = if passkey_only {
            json!({ "passkey_only": true, "link": format!("{}/account/login/", self.public_url()) })
        } else {
            let (link, code) = (secret::token(), six_digits());
            let armed = sql::ARM_EMAIL_SIGNIN
                .bind(secret::hash_token(browser))
                .bind(secret::hash_token(&link))
                .bind(code_hash(browser, &code))
                .bind(user.id)
                .bind(CODE_TRIES)
                .bind(key)
                .execute(self.db())
                .await?;
            // Voided by wrong codes before it was armed, or replaced by a
            // newer request for another address.
            if armed != 1 {
                return Ok(());
            }
            json!({
                "passkey_only": false,
                "code": code,
                "link": format!("{}/account/email/link/?token={link}", self.public_url()),
                "valid_minutes": EMAIL_MINUTES,
            })
        };
        let msg = crate::notify::Message {
            to: user.email.clone(),
            to_name: user.name.clone(),
            template: "sign_in_code".into(),
            data,
        };
        self.notifier().send(msg).await
    }

    /// Sign in with the code typed in the browser that asked. Wrong codes
    /// count as failed sign-ins of the address asked for (with an account
    /// or not) and the network; after
    /// [`CODE_TRIES`] the emailed sign-in is void. An account hold does
    /// not stop it (this is the step up), a network hold or a hold for
    /// review does.
    pub async fn email_code_login(
        &self,
        browser: &str,
        code: &str,
        ip: Option<&str>,
    ) -> anyhow::Result<LoginResult> {
        if !secret::is_token(browser) {
            return Ok(LoginResult::Invalid);
        }
        if let Some(ip) = ip
            && self.recent(FAILURE, &net_key(ip), WINDOW_MINUTES).await?
                >= self.config().max_failures_per_address
        {
            self.hold(&net_key(ip), reason::NETWORK_FAILURES).await?;
            return Ok(LoginResult::Limited);
        }
        let bh = secret::hash_token(browser);
        let row: Option<(String, Vec<u8>, i32)> = sql::TRY_EMAIL_CODE
            .bind(&bh)
            .bind(Timestamp::now())
            .bind(CODE_TRIES)
            .fetch_optional(self.db())
            .await?;
        // No try left (guesses racing past the limit each took one before
        // any was counted back): the code is not compared, the sign-in is void.
        let Some((account, stored, attempts)) = row else {
            sql::DROP_EMAIL_SIGNIN.bind(&bh).execute(self.db()).await?;
            return Ok(LoginResult::Invalid);
        };
        let given = code_hash(browser, code);
        let right = subtle::ConstantTimeEq::ct_eq(given.as_slice(), stored.as_slice()).into();
        let used: Option<i64> = if right {
            sql::USE_EMAIL_CODE
                .bind(&bh)
                .bind(&given)
                .scalar_opt(self.db())
                .await?
        } else {
            None
        };
        match used {
            Some(id) => self.emailed_user(id).await,
            None => {
                if attempts >= CODE_TRIES {
                    sql::DROP_EMAIL_SIGNIN.bind(&bh).execute(self.db()).await?;
                }
                let account = self.stored_key(account).await?;
                self.record_failure_of(account, ip).await?;
                Ok(LoginResult::Invalid)
            }
        }
    }

    /// Sign in with an emailed link, in the browser that asked for it.
    pub async fn email_link_login(
        &self,
        browser: Option<&str>,
        token: &str,
    ) -> anyhow::Result<LinkResult> {
        if !secret::is_token(token) {
            return Ok(LinkResult::Invalid);
        }
        let now = Timestamp::now();
        let lh = secret::hash_token(token);
        if let Some(b) = browser.filter(|b| secret::is_token(b)) {
            let id: Option<i64> = sql::USE_EMAIL_LINK
                .bind(&lh)
                .bind(secret::hash_token(b))
                .bind(now)
                .scalar_opt(self.db())
                .await?;
            if let Some(id) = id {
                return Ok(LinkResult::Ok(self.emailed_user(id).await?));
            }
        }
        let live: i64 = sql::EMAIL_LINK_EXISTS
            .bind(&lh)
            .bind(now)
            .scalar(self.db())
            .await?;
        Ok(if live > 0 {
            LinkResult::OtherBrowser
        } else {
            LinkResult::Invalid
        })
    }

    /// The account an emailed sign-in belongs to: following it confirms
    /// the address. A hold for review that began after the mail was sent
    /// still stops it, and so does a passkey registered or an admin role
    /// given since (D009).
    async fn emailed_user(&self, id: i64) -> anyhow::Result<LoginResult> {
        let Some(user) = self.user(id).await?.filter(|u| u.active) else {
            return Ok(LoginResult::Invalid);
        };
        if self.email_code_refused(&user).await? {
            return Ok(LoginResult::Invalid);
        }
        if self.account_hold(user.address()?).await?.as_deref() == Some(reason::REVIEW) {
            return Ok(LoginResult::Limited);
        }
        if !user.email_verified {
            self.mark_verified(user.id).await?;
            return Ok(LoginResult::Ok(self.user(id).await?.unwrap_or(user)));
        }
        Ok(LoginResult::Ok(user))
    }

    /// The session stage after a password or emailed sign-in: two-factor
    /// accounts still owe their code while the password policy is on and
    /// the account is not privileged (D012; a stored secret is otherwise
    /// kept but not asked for).
    pub async fn first_stage(&self, user: &crate::User) -> anyhow::Result<Stage> {
        Ok(if user.totp_enabled && self.may_use_totp(user).await? {
            Stage::Totp
        } else {
            Stage::Full
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_are_six_digits_and_bound_to_the_browser() {
        for _ in 0..200 {
            let c = six_digits();
            assert_eq!(c.len(), 6);
            assert!(c.chars().all(|ch| ch.is_ascii_digit()));
        }
        assert_eq!(code_hash("b", "123 456"), code_hash("b", "123456"));
        assert_ne!(code_hash("b", "123456"), code_hash("c", "123456"));
    }
}
