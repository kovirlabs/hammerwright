//! What a verified provider identity may do to accounts, whatever the
//! provider's protocol: sign in, make an account, be linked or unlinked. The rules that keep accounts from being
//! taken over live here, apart from HTTP, so they are tested directly.

use engine_db::Timestamp;
use engine_lifecycle::userkeys;

use super::{Claims, Provider, sql};
use crate::accounts::{FAILURE, REGISTER, WINDOW_MINUTES};
use crate::oidc::Identity;
use crate::{Auth, AuthError, User, normalize_email, password, valid_email};

/// Outcome of signing in with a verified identity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SignInOutcome {
    /// The identity is linked to this account.
    Ok(User),
    /// A new account was made for the identity.
    Created(User),
    /// The linked account is blocked.
    Blocked,
    /// Too many failures from this address or for this account.
    Limited,
    /// Nobody linked this identity and the provider does not make accounts.
    NotLinked,
    /// Nobody linked this identity, and an account already uses its email
    /// address. It is not signed in: its owner must link the provider.
    EmailInUse,
    /// A new account needs a verified email address from the provider.
    NoVerifiedEmail,
    /// The account's own address is not confirmed yet (`verify_email`).
    Unverified(User),
}

/// Outcome of linking an identity to a signed-in account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkOutcome {
    Linked,
    /// Already linked to this account.
    AlreadyLinked,
    /// Linked to another account.
    OtherAccount,
    /// This account already has another identity from this issuer.
    IssuerInUse,
}

/// Outcome of unlinking.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UnlinkOutcome {
    Unlinked,
    NotLinked,
    /// The account would have no password and no provider left.
    LastWay,
}

#[derive(sqlx::FromRow)]
struct IdentityRow {
    provider: String,
    issuer: String,
    subject: String,
    email: String,
    created_at: Timestamp,
    last_used_at: Option<Timestamp>,
}

/// The provider's address for the person; empty when it gave none.
fn claims_email(claims: &Claims) -> &str {
    claims.email.as_deref().unwrap_or_default()
}

impl Auth {
    // ----- rate limits ----------------------------------------------------------------

    /// Whether sign-ins from `ip` are refused for now (failed password and
    /// provider sign-ins count alike).
    pub(crate) async fn ip_limited(&self, ip: Option<&str>) -> anyhow::Result<bool> {
        let Some(ip) = ip else { return Ok(false) };
        Ok(self
            .recent(FAILURE, &crate::signin::net_key(ip), WINDOW_MINUTES)
            .await?
            >= self.config().max_failures_per_address)
    }

    /// Count a failed provider sign-in against the client's address.
    pub(crate) async fn provider_failure(&self, ip: Option<&str>) -> anyhow::Result<()> {
        match ip {
            Some(ip) => self.record(FAILURE, &[crate::signin::net_key(ip)]).await,
            None => Ok(()),
        }
    }

    // ----- identities -------------------------------------------------------------------

    pub(crate) async fn provider_identities(&self, user_id: i64) -> anyhow::Result<Vec<Identity>> {
        let rows: Vec<IdentityRow> = sql::IDENTITIES_OF
            .bind(user_id)
            .fetch_all(self.db())
            .await?;
        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            out.push(Identity {
                provider: r.provider,
                issuer: r.issuer,
                subject: r.subject,
                email: self
                    .to_show(user_id, userkeys::PROVIDER_EMAIL, r.email)
                    .await,
                created_at: r.created_at.iso(),
                last_used_at: r.last_used_at.map(|t| t.iso()),
            });
        }
        Ok(out)
    }

    async fn identity_user(&self, claims: &Claims) -> anyhow::Result<Option<i64>> {
        Ok(sql::IDENTITY_USER
            .bind(&claims.issuer)
            .bind(&claims.subject)
            .scalar_opt(self.db())
            .await?)
    }

    /// Sign in with a verified identity. Never finds an account by email
    /// address: an identity nobody linked either gets a new account (when
    /// the provider allows it and its address is verified and unused) or
    /// nothing.
    pub async fn provider_sign_in(
        &self,
        provider: Provider<'_>,
        claims: &Claims,
        ip: Option<&str>,
    ) -> anyhow::Result<SignInOutcome> {
        if self.ip_limited(ip).await? {
            return Ok(SignInOutcome::Limited);
        }
        if let Some(id) = self.identity_user(claims).await? {
            let user = self
                .user(id)
                .await?
                .ok_or_else(|| anyhow::anyhow!("account {id} vanished"))?;
            if !user.active {
                self.provider_failure(ip).await?;
                return Ok(SignInOutcome::Blocked);
            }
            // An account on hold still signs in here: the provider is a
            // step up (see `crate::signin`), like a passkey.
            let [email] = self
                .to_store(id, [(userkeys::PROVIDER_EMAIL, claims_email(claims))])
                .await;
            sql::TOUCH_IDENTITY
                .bind(&claims.issuer)
                .bind(&claims.subject)
                .bind(Timestamp::now())
                .bind(email)
                .execute(self.db())
                .await?;
            if !user.email_verified && self.config().verify_email {
                return Ok(SignInOutcome::Unverified(user));
            }
            let user = self.with_provider_groups(user, provider, claims).await?;
            return Ok(SignInOutcome::Ok(user));
        }
        if !provider.creates_accounts {
            self.provider_failure(ip).await?;
            return Ok(SignInOutcome::NotLinked);
        }
        let email = match &claims.email {
            Some(e) if claims.email_verified && valid_email(&normalize_email(e)) => {
                normalize_email(e)
            }
            _ => {
                self.provider_failure(ip).await?;
                return Ok(SignInOutcome::NoVerifiedEmail);
            }
        };
        // The takeover rule: an existing account is never entered through
        // an identity it has not linked, whatever address the provider
        // vouches for.
        if self.user_by_email(&email).await?.is_some() {
            self.provider_failure(ip).await?;
            return Ok(SignInOutcome::EmailInUse);
        }
        let limits = (
            crate::signin::REGISTER_PER_ACCOUNT,
            self.config().max_registrations_per_address,
        );
        if !self.admit(REGISTER, Some(&email), ip, 60, limits).await? {
            return Ok(SignInOutcome::Limited);
        }
        let roles = self.config().default_roles.clone();
        let name = claims.name.clone().unwrap_or_default();
        let by = format!("{}:{}", provider.protocol, provider.name);
        let by = engine_lifecycle::Actor::system(&by);
        // No password: the account signs in through the provider (or sets
        // one with a reset link sent to its verified address).
        let user = match self
            .create_account(&email, &name, None, &roles, true, &by)
            .await
        {
            Ok(u) => u,
            // Made by someone else in the meantime: same rule as above.
            Err(AuthError::Invalid(e)) if e.iter().any(|(f, _)| f == "email") => {
                return Ok(SignInOutcome::EmailInUse);
            }
            Err(e) => return Err(e.into_anyhow()),
        };
        let [stored] = self
            .to_store(user.id, [(userkeys::PROVIDER_EMAIL, email.as_str())])
            .await;
        let inserted: Option<i64> = sql::INSERT_IDENTITY
            .bind(user.id)
            .bind(provider.name)
            .bind(&claims.issuer)
            .bind(&claims.subject)
            .bind(stored.unwrap_or_default())
            .bind(Timestamp::now())
            .scalar_opt(self.db())
            .await?;
        if inserted.is_none() {
            // The same identity made an account in a parallel request;
            // drop ours and use that one.
            sql::DELETE_USER.bind(user.id).execute(self.db()).await?;
            self.relay_now().await;
            return Box::pin(self.provider_sign_in(provider, claims, ip)).await;
        }
        let msg = crate::notify::Message {
            to: user.email.clone(),
            to_name: user.name.clone(),
            template: "welcome".into(),
            data: serde_json::json!({ "provider": provider.label }),
        };
        if let Err(e) = self.notifier().send(msg).await {
            eprintln!("auth: could not send the welcome message: {e:#}");
        }
        let user = self.with_provider_groups(user, provider, claims).await?;
        Ok(SignInOutcome::Created(user))
    }

    /// Before the session starts: the role the person's groups at the
    /// provider give ([`crate::groups`]).
    async fn with_provider_groups(
        &self,
        user: User,
        provider: Provider<'_>,
        claims: &Claims,
    ) -> anyhow::Result<User> {
        #[cfg(feature = "roles")]
        if let Some(groups) = &claims.groups {
            let source = crate::groups::provider_source(provider.protocol, provider.name);
            if self.sync_groups(&source, user.id, groups).await? {
                let id = user.id;
                return self
                    .user(id)
                    .await?
                    .ok_or_else(|| anyhow::anyhow!("account {id} vanished"));
            }
        }
        #[cfg(not(feature = "roles"))]
        let _ = (provider.protocol, claims);
        Ok(user)
    }

    /// Link a verified identity to the signed-in account `user_id`.
    pub async fn provider_link(
        &self,
        user_id: i64,
        provider: Provider<'_>,
        claims: &Claims,
    ) -> anyhow::Result<LinkOutcome> {
        match self.identity_user(claims).await? {
            Some(id) if id == user_id => return Ok(LinkOutcome::AlreadyLinked),
            Some(_) => return Ok(LinkOutcome::OtherAccount),
            None => {}
        }
        let has: i64 = sql::ISSUER_LINKED
            .bind(user_id)
            .bind(&claims.issuer)
            .scalar(self.db())
            .await?;
        if has > 0 {
            return Ok(LinkOutcome::IssuerInUse);
        }
        let [stored] = self
            .to_store(user_id, [(userkeys::PROVIDER_EMAIL, claims_email(claims))])
            .await;
        let inserted: Option<i64> = sql::INSERT_IDENTITY
            .bind(user_id)
            .bind(provider.name)
            .bind(&claims.issuer)
            .bind(&claims.subject)
            .bind(stored.unwrap_or_default())
            .bind(Timestamp::now())
            .scalar_opt(self.db())
            .await?;
        Ok(match inserted {
            Some(_) => LinkOutcome::Linked,
            None => match self.identity_user(claims).await? {
                Some(id) if id == user_id => LinkOutcome::AlreadyLinked,
                Some(_) => LinkOutcome::OtherAccount,
                None => LinkOutcome::IssuerInUse,
            },
        })
    }

    /// Unlink the account's identity from `issuer`, unless that leaves the
    /// account without a password and without a configured provider.
    pub async fn provider_unlink(
        &self,
        user_id: i64,
        issuer: &str,
    ) -> anyhow::Result<UnlinkOutcome> {
        let configured = self.configured_issuers();
        let mut tx = self.db().begin().await?;
        sql::LOCK_USER.bind(user_id).execute(&mut tx).await?;
        let rows: Vec<IdentityRow> = sql::IDENTITIES_OF.bind(user_id).fetch_all(&mut tx).await?;
        let Some(linked) = rows.iter().find(|r| r.issuer == issuer) else {
            return Ok(UnlinkOutcome::NotLinked);
        };
        #[cfg(feature = "roles")]
        let source = {
            let saml = issuer.starts_with("saml:");
            crate::groups::provider_source(if saml { "saml" } else { "oidc" }, &linked.provider)
        };
        #[cfg(not(feature = "roles"))]
        let _ = linked;
        let hash: String = crate::sql::PASSWORD_HASH
            .bind(user_id)
            .scalar_opt(&mut tx)
            .await?
            .unwrap_or_default();
        #[allow(unused_mut)]
        let mut others = rows
            .iter()
            .filter(|r| r.issuer != issuer && configured.contains(&r.issuer))
            .count();
        #[cfg(feature = "saml")]
        if others == 0 {
            let rest = rows.iter().map(|r| r.issuer.clone());
            let rest = rest.filter(|i| i != issuer).collect();
            others = self.usable_federated(rest, &mut tx).await?;
        }
        if !password::is_usable(&hash) && others == 0 {
            return Ok(UnlinkOutcome::LastWay);
        }
        sql::DELETE_IDENTITY
            .bind(user_id)
            .bind(issuer)
            .execute(&mut tx)
            .await?;
        tx.commit().await?;
        // What its groups gave goes with it.
        #[cfg(feature = "roles")]
        self.sync_groups(&source, user_id, &[]).await?;
        Ok(UnlinkOutcome::Unlinked)
    }
}
