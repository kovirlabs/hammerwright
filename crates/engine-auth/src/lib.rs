//! Hammerwright's `auth` feature: accounts, sessions and password resets; with
//! `roles`, roles and per-field access.
//!
//! * [`password`]: Argon2id hashing and the password policy;
//! * [`secret`]: random tokens, token hashing, constant-time comparison;
//! * [`totp`]: optional two-factor sign-in (RFC 6238);
//! * [`webauthn`]: passkey checks; `passkeys`: their storage, recovery
//!   codes and single-use setup links (passwordless sign-in);
//! * [`access`]: what a user may do ([`Access`]), always compiled;
//! * `roles` (feature `roles`): roles stored in the database;
//! * [`notify`]: how password-reset links reach people ([`AccountNotifier`];
//!   v0.3 logs them, the `mail` feature will send them);
//! * [`web`]: cookies, CSRF, the sign-in / sign-out / reset / TOTP pages and
//!   the small HTML layer the admin builds on.
//!
//! Sessions live in the database (`engine_sessions`); the cookie carries a
//! random 256-bit token whose SHA-256 is the row key. Cookies are `Secure`,
//! `HttpOnly`, `SameSite=Lax` and `__Host-` prefixed.
//!
//! `[auth]` in `site.toml` (all optional, see [`AuthConfig`]):
//!
//! ```toml
//! [auth]
//! session_hours = 12          # absolute session lifetime
//! idle_minutes = 120          # sign out after this long without a request
//! behind_proxy = false        # trust X-Forwarded-For (only behind Caddy/nginx)
//! public_url = "https://example.org"   # for links in messages
//! admin_passkeys = 1         # passkeys an administrator must have, plus a backup (0: no rule)
//! breached_passwords = "/var/lib/hammerwright/breached.bin"  # refuse listed passwords
//! cookie_secure = true        # false only for plain-http development off localhost
//! secret_key_file = "/run/secrets/hammerwright_key"   # or ENGINE_SECRET_KEY
//! registration = "closed"     # "open": anyone may create an account (needs `roles`)
//! default_roles = []          # the one role of accounts made by registration (D039)
//! verify_email = true         # registered accounts confirm their address before signing in
//!
//! [[auth.oidc]]               # single sign-on providers (`oidc` feature, see [`oidc`])
//! [[auth.saml]]               # SAML identity providers (`saml` feature, see [`saml`])
//! [[auth.saml_federation]]    # and federations of them
//! [auth.scim]                 # accounts kept by an identity provider (`roles`, see `scim`)
//! [auth.organisations]         # organisations and teams (`organisations` feature, see `orgs`)
//! ```

pub mod access;
mod accounts;
pub mod alerts;
pub mod breached;
pub mod devices;
pub mod door;
#[cfg(feature = "roles")]
pub mod groups;
pub mod keys;
pub mod notify;
#[cfg(feature = "roles")]
pub mod objects;
pub mod oidc;
#[cfg(feature = "organisations")]
pub mod orgs;
pub mod outbox;
mod passkeys;
pub mod password;
pub mod policy;
pub mod privacy;
pub mod privacy_part;
pub mod recheck;
#[cfg(feature = "roles")]
pub mod roles;
pub mod saml;
#[cfg(feature = "roles")]
pub mod scim;
pub mod sealing;
pub mod secret;
pub mod sessions;
pub mod signin;
pub mod site;
pub use engine_lifecycle::sitekey;
pub mod sql;
#[cfg(any(feature = "oidc", feature = "saml"))]
pub mod sso;
pub mod tokens;
pub mod totp;
pub mod web;
pub mod webauthn;

use std::future::Future;
use std::sync::Arc;

use engine_db::migrate::Target;
use engine_db::{Db, Migration, Pools};
use serde::Deserialize;
use tokio::sync::Semaphore;

pub use access::{Access, Action, FieldAccess, Grants, Privilege, TypeGrant};
pub use accounts::{
    LoginResult, People, Person, Registered, Session, SignedBy, Stage, User, UserChanges,
};
pub use notify::{AccountNotifier, LogNotifier, Message};
pub use passkeys::Passkey;
pub use recheck::Proof;
pub use sessions::{SessionInfo, SessionPolicy};

/// The `auth` (and `roles`) features' own schema: the users database,
/// except the grants on single content items, which the content lists read
/// (DECISIONS.md, "Accounts in the users database").
pub fn migrations() -> Vec<Migration> {
    macro_rules! m {
        ($id:literal, $file:literal) => {
            Migration::new($id, include_str!(concat!("../migrations/postgres/", $file)))
                .for_target(Target::Users)
        };
    }
    /// One in the site's database.
    #[cfg(feature = "roles")]
    macro_rules! site {
        ($id:literal, $file:literal) => {
            m!($id, $file).for_target(Target::Site)
        };
    }
    #[allow(unused_mut)]
    let mut v = vec![m!("auth/0001_accounts", "0001_accounts.sql")];
    #[cfg(feature = "roles")]
    v.push(m!("roles/0001_roles", "roles_0001_roles.sql"));
    v.push(m!("auth/0002_verification", "0002_verification.sql"));
    v.push(m!("auth/0003_preferences", "0003_preferences.sql"));
    v.push(m!("auth/0004_passkeys", "0004_passkeys.sql"));
    v.push(m!("auth/0005_signin", "0005_signin.sql"));
    v.push(m!("auth/0006_policy", "0006_policy.sql"));
    v.push(m!(
        "auth/0007_control_challenges",
        "0007_control_challenges.sql"
    ));
    v.push(m!("auth/0008_recovery_backup", "0008_recovery_backup.sql"));
    v.push(m!("auth/0009_recheck", "0009_recheck.sql"));
    v.push(m!("auth/0010_door", "0010_door.sql"));
    v.push(m!("auth/0011_notify", "0011_notify.sql"));
    v.push(m!("auth/0012_uniform_signin", "0012_uniform_signin.sql"));
    // Linked identities, SAML ones too.
    #[cfg(any(feature = "oidc", feature = "saml"))]
    v.push(m!("oidc/0001_identities", "oidc_0001_identities.sql"));
    #[cfg(feature = "roles")]
    v.push(site!("roles/0002_object_grants", "roles_0002_object_grants.sql").with_account_refs());
    #[cfg(feature = "organisations")]
    v.push(m!(
        "organisations/0001_organisations",
        "orgs_0001_organisations.sql"
    ));
    #[cfg(feature = "organisations")]
    v.push(m!(
        "organisations/0002_row_security",
        "orgs_0002_row_security.sql"
    ));
    #[cfg(feature = "roles")]
    v.push(m!("roles/0003_role_set", "roles_0003_role_set.sql"));
    #[cfg(feature = "roles")]
    v.push(m!("roles/0004_one_role", "roles_0004_one_role.sql"));
    #[cfg(feature = "roles")]
    v.push(m!("roles/0005_host_code", "roles_0005_host_code.sql"));
    // Organisations are federated data: records tables (D004, D036), after the
    // shared records schema (listed once by the runner however many
    // features bring it).
    #[cfg(feature = "organisations")]
    {
        v.extend(engine_db::records::migrations());
        v.push(m!("organisations/0003_records", "orgs_0003_records.sql"));
        v.push(site!(
            "organisations/0004_site_rows",
            "orgs_0004_site_rows.sql"
        ));
    }
    v.push(m!("auth/0013_outbox", "0013_outbox.sql"));
    v.push(m!("auth/0014_user_keys", "0014_user_keys.sql"));
    v.push(m!("auth/0015_sealed_accounts", "0015_sealed_accounts.sql"));
    v.push(m!("auth/0016_passkey_step", "0016_passkey_step.sql"));
    v.push(m!("auth/0017_session_method", "0017_session_method.sql"));
    #[cfg(feature = "saml")]
    v.push(m!("saml/0001_attempts", "saml_0001_attempts.sql"));
    #[cfg(feature = "saml")]
    v.push(m!("saml/0002_federations", "saml_0002_federations.sql"));
    #[cfg(feature = "organisations")]
    v.push(m!(
        "organisations/0005_sealed_invitations",
        "orgs_0005_sealed_invitations.sql"
    ));
    // What was asked for and erased is the site's, like its audit log.
    v.extend(engine_db::refs::migrations());
    v.push(m!("auth/0018_privacy", "0018_privacy.sql").for_target(Target::Site));
    #[cfg(feature = "organisations")]
    v.push(m!(
        "organisations/0006_person_rows",
        "orgs_0006_person_rows.sql"
    ));
    #[cfg(feature = "roles")]
    {
        v.push(m!("roles/0006_outbox", "roles_0006_outbox.sql"));
        v.push(site!("roles/0007_grant_refs", "roles_0007_grant_refs.sql"));
        v.push(m!("roles/0008_provisioning", "roles_0008_provisioning.sql"));
        v.push(m!(
            "roles/0009_session_policy",
            "roles_0009_session_policy.sql"
        ));
    }
    v
}

/// `[auth]` settings.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuthConfig {
    /// Absolute session lifetime.
    #[serde(default = "default_session_hours")]
    pub session_hours: u32,
    /// Idle timeout.
    #[serde(default = "default_idle_minutes")]
    pub idle_minutes: u32,
    /// Trust `X-Forwarded-For` from a proxy on this machine (127.0.0.0/8,
    /// ::1): the entry it added is the client's address for every rate
    /// limit (`Trust::client`). Only behind a proxy that sets it.
    #[serde(default)]
    pub behind_proxy: bool,
    /// Base URL for links in messages (password reset). Default: `[site]
    /// base_url`, else the address `engine serve` listens on.
    #[serde(default)]
    pub public_url: Option<String>,
    /// The admin's own origin (`https://admin.example.org`): the admin is
    /// served only there, the public origin refuses its paths, and every
    /// other name gets the black hole (`engine_core::door`). Unset: the
    /// admin shares the public origin. The host must be the passkey domain
    /// (the public URL's host) or a name under it.
    #[serde(default)]
    pub admin_url: Option<String>,
    /// With `admin_url`: the admin origin answers only devices enrolled
    /// through the black-hole door (a door cookie); everything else gets
    /// the same answer as an unknown host name. Needs the site key.
    #[serde(default = "yes")]
    pub door: bool,
    /// Retired (D012): privileged accounts never use TOTP, which follows
    /// the password policy. `false` is still accepted so older `site.toml`
    /// files load; `true` is a config error.
    #[serde(default)]
    pub require_totp_for_admins: bool,
    /// Set from the host file (`[auth] passwords = "forbid"`, see
    /// `engine_core::host`), never from `site.toml`: no password or TOTP
    /// on this site, whatever its own policy says (D012).
    #[serde(skip)]
    pub host_forbids_passwords: bool,
    /// Passkeys an account with administrator rights must have registered
    /// before it can use the admin, plus a confirmed backup (one passkey
    /// more, or a recovery code set confirmed by typing one code back), so
    /// losing one device never locks the site's administrators out
    /// (DECISIONS.md D008). One by default; 0 turns off both the rule and
    /// the backup step.
    #[serde(default = "default_admin_passkeys")]
    pub admin_passkeys: i64,
    /// `Secure` cookies (and the `__Host-` prefix). Browsers and curl treat
    /// `http://localhost` as secure, so leave this on; turn it off only for
    /// plain-http development on another host name.
    #[serde(default = "yes")]
    pub cookie_secure: bool,
    /// Failed sign-ins per account per 15 minutes before refusing more.
    #[serde(default = "default_account_attempts")]
    pub max_failures_per_account: i64,
    /// Failed sign-ins per client address per 15 minutes.
    #[serde(default = "default_ip_attempts")]
    pub max_failures_per_address: i64,
    /// A file holding the site key that encrypts TOTP secrets
    /// (`ENGINE_SECRET_KEY` wins). See [`sitekey`].
    #[serde(default)]
    pub secret_key_file: Option<String>,
    /// The site key before this one, while `engine keys rotate` hasn't
    /// finished (`ENGINE_SECRET_KEY_PREVIOUS` wins).
    #[serde(default)]
    pub previous_secret_key_file: Option<String>,
    /// An external key service wraps the accounts' data keys instead of
    /// the site key (`[auth.key_service]`, see [`keys`]).
    #[serde(default)]
    pub key_service: Option<engine_lifecycle::keysource::KeyServiceConfig>,
    /// `closed` (accounts are made by administrators) or `open` (visitors
    /// register at `/account/register/`).
    #[serde(default)]
    pub registration: Registration,
    /// Roles given to accounts made by registration.
    #[serde(default)]
    pub default_roles: Vec<String>,
    /// Accounts made by registration per client address per hour.
    #[serde(default = "default_registrations")]
    pub max_registrations_per_address: i64,
    /// Registered accounts must follow an emailed link before they can sign
    /// in. Accounts made by administrators or the CLI are trusted.
    #[serde(default = "yes")]
    pub verify_email: bool,
    /// A breached-password list made by `engine user breached-import`
    /// (see [`breached`]): new passwords on it are refused.
    #[serde(default)]
    pub breached_passwords: Option<String>,
    /// Single sign-on providers (`[[auth.oidc]]`, `oidc` feature).
    #[serde(default)]
    pub oidc: Vec<oidc::ProviderConfig>,
    /// SAML identity providers (`[[auth.saml]]`, `saml` feature).
    #[serde(default)]
    pub saml: Vec<saml::ProviderConfig>,
    /// SAML federations (`[[auth.saml_federation]]`, `saml` feature).
    #[serde(default)]
    pub saml_federation: Vec<saml::FederationConfig>,
    /// The certificates in this site's own SAML metadata: the current one,
    /// and the next beside it while it changes.
    #[serde(default)]
    pub saml_certificates: Vec<String>,
    /// Accounts and groups kept by an identity provider (`[auth.scim]`,
    /// `roles` feature).
    #[serde(default)]
    pub scim: ScimConfig,
    /// Organisations and teams (`[auth.organisations]`, `organisations`
    /// feature).
    #[cfg(feature = "organisations")]
    #[serde(default)]
    pub organisations: orgs::OrgConfig,
    /// The loaded site key (from the environment or `secret_key_file`).
    #[serde(skip)]
    pub site_key: Option<sitekey::SiteKey>,
    /// What wraps the accounts' data keys: `None` leaves their fields plain.
    #[serde(skip)]
    pub keyring: Option<Arc<engine_lifecycle::keysource::Keyring>>,
    /// The opened `breached_passwords` list.
    #[serde(skip)]
    pub breached: Option<Arc<breached::BreachedList>>,
}

/// `[auth.scim]`: SCIM 2.0 provisioning, off unless `enabled`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScimConfig {
    #[serde(default)]
    pub enabled: bool,
    /// Requests per token per minute.
    #[serde(default = "default_scim_requests")]
    pub requests_per_minute: u32,
    /// Requests with a missing or bad token per client address per minute.
    #[serde(default = "default_scim_bad_tokens")]
    pub bad_tokens_per_minute: u32,
}

fn default_scim_requests() -> u32 {
    600
}
fn default_scim_bad_tokens() -> u32 {
    30
}

impl Default for ScimConfig {
    fn default() -> Self {
        toml::from_str("").expect("defaults")
    }
}

/// Who may create accounts.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Registration {
    #[default]
    Closed,
    Open,
}

fn default_registrations() -> i64 {
    5
}

fn default_admin_passkeys() -> i64 {
    1
}
fn default_session_hours() -> u32 {
    12
}
fn default_idle_minutes() -> u32 {
    120
}
fn yes() -> bool {
    true
}
fn default_account_attempts() -> i64 {
    5
}
fn default_ip_attempts() -> i64 {
    30
}

impl Default for AuthConfig {
    fn default() -> Self {
        toml::from_str("").expect("defaults")
    }
}

impl AuthConfig {
    pub fn from_site(section: Option<&toml::Table>) -> anyhow::Result<Self> {
        let cfg: AuthConfig = match section {
            Some(t) => t
                .clone()
                .try_into()
                .map_err(|e| anyhow::anyhow!("[auth]: {e}"))?,
            None => AuthConfig::default(),
        };
        if cfg.session_hours == 0 || cfg.session_hours > 24 * 30 {
            anyhow::bail!("[auth] session_hours must be between 1 and 720");
        }
        if cfg.idle_minutes == 0 {
            anyhow::bail!("[auth] idle_minutes must be at least 1");
        }
        if let Some(u) = &cfg.public_url
            && !(u.starts_with("https://") || u.starts_with("http://"))
        {
            anyhow::bail!("[auth] public_url must start with https:// or http://");
        }
        let mut cfg = cfg;
        if cfg.registration == Registration::Open && !cfg!(feature = "roles") {
            anyhow::bail!(
                "[auth] registration = \"open\" needs the `roles` feature: without roles every \
                 account is an administrator"
            );
        }
        if !cfg.default_roles.is_empty() && !cfg!(feature = "roles") {
            anyhow::bail!("[auth] default_roles needs the `roles` feature");
        }
        if cfg
            .default_roles
            .iter()
            .any(|r| matches!(r.as_str(), "super_admin" | "admin" | "developer"))
        {
            anyhow::bail!("[auth] default_roles must not include a privileged role");
        }
        // One role per account (D039).
        if cfg.default_roles.len() > 1 {
            anyhow::bail!(
                "[auth] default_roles holds at most one role: each role needs its own account \
                 with its own email address and passkeys"
            );
        }
        let open = cfg.registration == Registration::Open;
        if cfg.scim.enabled && !cfg!(feature = "roles") {
            anyhow::bail!(
                "[auth.scim] needs the `roles` feature: without roles every account is an \
                 administrator"
            );
        }
        if cfg.scim.requests_per_minute == 0 || cfg.scim.bad_tokens_per_minute == 0 {
            anyhow::bail!("[auth.scim] limits must be at least 1");
        }
        oidc::check_providers(&mut cfg.oidc, open)?;
        saml::check_providers(&mut cfg.saml)?;
        saml::check_federations(&mut cfg.saml_federation, &cfg.saml)?;
        saml::check_own_certificates(&mut cfg.saml_certificates)?;
        #[cfg(feature = "organisations")]
        cfg.organisations.check()?;
        cfg.site_key = sitekey::SiteKey::load(
            cfg.secret_key_file.as_deref(),
            cfg.previous_secret_key_file.as_deref(),
        )?;
        cfg.keyring = engine_lifecycle::keysource::Keyring::new(
            cfg.site_key.as_ref(),
            cfg.key_service.as_ref(),
        )?
        .map(Arc::new);
        if let Some(u) = &cfg.admin_url {
            if engine_core::door::authority(u).is_none()
                || u.trim_end_matches('/').contains(['?', '#'])
            {
                anyhow::bail!("[auth] admin_url must be an origin: https://admin.example.org");
            }
            if cfg.door && cfg.site_key.is_none() {
                anyhow::bail!(
                    "[auth] admin_url with the black-hole door needs the site key \
                     (ENGINE_SECRET_KEY or [auth] secret_key_file), which keys the door's \
                     tokens; or set door = false"
                );
            }
        }
        if let Some(p) = &cfg.breached_passwords {
            let list = breached::BreachedList::open(std::path::Path::new(p))
                .map_err(|e| anyhow::anyhow!("[auth] breached_passwords: {e:#}"))?;
            cfg.breached = Some(Arc::new(list));
        }
        if cfg.require_totp_for_admins {
            anyhow::bail!(
                "[auth] require_totp_for_admins is retired: administrators sign in with a \
                 passkey only, and two-factor codes follow the site's password policy \
                 (DECISIONS.md D012); remove the line"
            );
        }
        cfg.host_forbids_passwords = engine_core::host::passwords_forbidden()?;
        Ok(cfg)
    }

    /// Name of the session cookie.
    pub fn session_cookie(&self) -> &'static str {
        if self.cookie_secure {
            "__Host-hammerwright_session"
        } else {
            "hammerwright_session"
        }
    }

    /// Name of the cookie behind CSRF tokens on signed-out forms.
    pub fn csrf_cookie(&self) -> &'static str {
        self.anon_csrf().cookie_name()
    }

    /// The signed-out CSRF token's cookie settings.
    pub fn anon_csrf(&self) -> engine_core::web::AnonCsrf {
        engine_core::web::AnonCsrf {
            secure: self.cookie_secure,
        }
    }
}

/// Errors from account changes.
#[derive(Debug, thiserror::Error)]
pub enum AuthError {
    /// Per-field messages, e.g. `("password", "must be at least 12 characters")`.
    #[error("{}", .0.iter().map(|(f, m)| format!("`{f}` {m}")).collect::<Vec<_>>().join("; "))]
    Invalid(Vec<(String, String)>),
    #[error("this account was changed by someone else (version {expected} edited, now {current})")]
    Conflict { expected: i32, current: i32 },
    #[error("no such account")]
    NotFound,
    /// Too many attempts from this client; nothing was done.
    #[error("too many attempts; try again later")]
    Limited,
    #[error(transparent)]
    Other(#[from] anyhow::Error),
}

impl From<sqlx::Error> for AuthError {
    fn from(e: sqlx::Error) -> Self {
        AuthError::Other(e.into())
    }
}

impl AuthError {
    /// As an `anyhow::Error`, keeping the cause of `Other` as it is (so the
    /// chain still says, e.g., that the database is unavailable).
    pub fn into_anyhow(self) -> anyhow::Error {
        match self {
            AuthError::Other(e) => e,
            e => anyhow::Error::new(e),
        }
    }

    pub fn invalid(field: &str, msg: impl Into<String>) -> Self {
        AuthError::Invalid(vec![(field.to_string(), msg.into())])
    }
}

/// Accounts and sessions of one site. Cheap to clone.
#[derive(Clone)]
pub struct Auth {
    inner: Arc<Inner>,
}

struct Inner {
    db: Db,
    site: Db,
    keys: engine_lifecycle::userkeys::UserKeys,
    cfg: AuthConfig,
    site_name: String,
    public_url: String,
    notifier: Arc<dyn AccountNotifier>,
    policy: policy::Cache,
    door: Option<Arc<engine_core::door::Door>>,
    later: Arc<Semaphore>,
    later_lanes: Arc<Semaphore>,
    exports: std::sync::OnceLock<privacy::Queue>,
    consents: std::sync::OnceLock<Arc<dyn privacy::OwnConsents>>,
}

/// Follow-up work ([`Auth::later`]) waiting or running at once. A full
/// queue makes the next request wait, whatever address it names.
const LATER_MAX: u32 = 256;
/// Follow-up work running at once: it must not take the request path's
/// database connections.
const LATER_LANES: usize = 2;
/// Follow-up work starts this long after it was asked for, always: the
/// answer is out by then and doesn't share a CPU with it.
const LATER_DELAY: std::time::Duration = std::time::Duration::from_millis(50);

impl Auth {
    /// `public_url`: where links in messages point (see
    /// [`AuthConfig::public_url`], which wins over this).
    pub fn new(
        pools: impl Into<Pools>,
        cfg: AuthConfig,
        site_name: &str,
        public_url: &str,
        notifier: Arc<dyn AccountNotifier>,
    ) -> Self {
        let pools: Pools = pools.into();
        let public_url = cfg
            .public_url
            .clone()
            .unwrap_or_else(|| public_url.to_string())
            .trim_end_matches('/')
            .to_string();
        // The door's key comes from the site key under its own label; with
        // `door = false` the admin origin is still separate, without proof.
        let door = cfg.admin_url.as_deref().and_then(|admin| {
            let key = cfg
                .site_key
                .as_ref()
                .map(|k| k.derive(b"hammerwright door v1"))
                .unwrap_or([0; 32]);
            engine_core::door::Door::new(&public_url, admin, key, cfg.cookie_secure, cfg.door)
        });
        let keys =
            engine_lifecycle::userkeys::UserKeys::new(pools.users().clone(), cfg.keyring.clone());
        Auth {
            inner: Arc::new(Inner {
                door,
                keys,
                db: pools.users().clone(),
                site: pools.site,
                cfg,
                site_name: site_name.to_string(),
                public_url,
                notifier,
                policy: policy::Cache::default(),
                later: Arc::new(Semaphore::new(LATER_MAX as usize)),
                later_lanes: Arc::new(Semaphore::new(LATER_LANES)),
                exports: std::sync::OnceLock::new(),
                consents: std::sync::OnceLock::new(),
            }),
        }
    }

    pub fn config(&self) -> &AuthConfig {
        &self.inner.cfg
    }

    /// The signed-out CSRF token's cookie settings.
    pub fn anon_csrf(&self) -> engine_core::web::AnonCsrf {
        self.inner.cfg.anon_csrf()
    }

    /// The database accounts are in: the users database, else the site's.
    pub fn db(&self) -> &Db {
        &self.inner.db
    }

    /// The site's own database: content, the audit log, the grants on
    /// single items. No join or transaction covers it and [`Auth::db`].
    pub fn site(&self) -> &Db {
        &self.inner.site
    }

    pub(crate) fn policy_cache(&self) -> &policy::Cache {
        &self.inner.policy
    }

    pub fn site_name(&self) -> &str {
        &self.inner.site_name
    }

    pub fn public_url(&self) -> &str {
        &self.inner.public_url
    }

    pub fn notifier(&self) -> &dyn AccountNotifier {
        self.inner.notifier.as_ref()
    }

    /// Run `work` after the answer. What depends on whether an address has
    /// an account (looking it up, storing its token, rendering and queuing
    /// its mail) goes here, so the answer takes the same time either way
    /// (DECISIONS.md, "Uniform refusals"). Keeps the request's language:
    /// the mail is written in it. A failure is logged; the visitor was
    /// answered already and can ask again.
    pub(crate) async fn later<F>(&self, what: &'static str, work: F)
    where
        F: Future<Output = anyhow::Result<()>> + Send + 'static,
    {
        // Taken before the answer, so `settle` sees all work begun so far.
        let Ok(slot) = self.inner.later.clone().acquire_owned().await else {
            return;
        };
        let lanes = self.inner.later_lanes.clone();
        let locale = engine_core::i18n::current();
        tokio::spawn(async move {
            let _slot = slot;
            tokio::time::sleep(LATER_DELAY).await;
            let _lane = lanes.acquire().await;
            let r = match locale {
                Some(l) => engine_core::i18n::scope(l, work).await,
                None => work.await,
            };
            if let Err(e) = r {
                eprintln!("auth: {what}: {e:#}");
            }
        });
    }

    /// Wait until the follow-up work of earlier requests (account mail) is
    /// done: before the engine stops, and in tests.
    pub async fn settle(&self) {
        let _all = self.inner.later.acquire_many(LATER_MAX).await;
    }
}

/// Normalise an email address for storage and lookup.
pub fn normalize_email(s: &str) -> String {
    s.trim().to_lowercase()
}

/// Check an email address's shape (not deliverability).
pub fn valid_email(s: &str) -> bool {
    let Some((local, domain)) = s.split_once('@') else {
        return false;
    };
    (3..=254).contains(&s.len())
        && !local.is_empty()
        && domain.contains('.')
        && !domain.starts_with('.')
        && !domain.ends_with('.')
        // `:` too: a plain address never looks like a sealed one (`v2:...`).
        && !s.chars().any(|c| {
            c.is_whitespace() || c.is_control() || matches!(c, '<' | '>' | '"' | ',' | ';' | ':')
        })
        && !domain.contains('@')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_defaults_and_cookie_names() {
        let c = AuthConfig::default();
        assert!(c.cookie_secure);
        assert_eq!(c.session_cookie(), "__Host-hammerwright_session");
        assert_eq!(c.session_hours, 12);
        let t: toml::Table = toml::from_str("cookie_secure = false\nidle_minutes = 5").unwrap();
        let c = AuthConfig::from_site(Some(&t)).unwrap();
        assert_eq!(c.session_cookie(), "hammerwright_session");
        let t: toml::Table = toml::from_str("sesion_hours = 1").unwrap();
        assert!(AuthConfig::from_site(Some(&t)).is_err());
    }

    /// `engine migrate lint` and `scripts/check-rolling.sh` read the files,
    /// not the list in [`migrations`], so a users migration says so in its
    /// file too (DECISIONS.md, "New users migrations say so in the file").
    #[test]
    fn users_migrations_say_so_in_the_file() {
        // Shipped before the rule, and a shipped file must not change. This
        // list never grows: a new migration gets the line instead.
        const BEFORE_THE_RULE: [&str; 20] = [
            "auth/0001_accounts",
            "auth/0002_verification",
            "auth/0003_preferences",
            "auth/0004_passkeys",
            "auth/0005_signin",
            "auth/0006_policy",
            "auth/0007_control_challenges",
            "auth/0008_recovery_backup",
            "auth/0009_recheck",
            "auth/0010_door",
            "auth/0011_notify",
            "auth/0012_uniform_signin",
            "roles/0001_roles",
            "roles/0003_role_set",
            "roles/0004_one_role",
            "roles/0005_host_code",
            "oidc/0001_identities",
            "organisations/0001_organisations",
            "organisations/0002_row_security",
            "organisations/0003_records",
        ];
        let marker = format!("{} users", engine_db::migrate::TARGET_MARKER);
        let missing: Vec<String> = migrations()
            .into_iter()
            .filter(|m| m.target == Target::Users)
            .filter(|m| !BEFORE_THE_RULE.contains(&m.id.as_str()))
            .filter(|m| !m.sql.lines().any(|l| l.trim() == marker))
            .map(|m| m.id)
            .collect();
        assert!(
            missing.is_empty(),
            "no line `{marker}` in the file of {missing:?}"
        );
    }

    /// One role per account (D039): registration gives at most one role,
    /// never a privileged one.
    #[cfg(feature = "roles")]
    #[test]
    fn default_roles_hold_one_content_role() {
        let ok: toml::Table = toml::from_str(r#"default_roles = ["member"]"#).unwrap();
        assert!(AuthConfig::from_site(Some(&ok)).is_ok());
        for bad in [
            r#"["member", "contributor"]"#,
            r#"["developer"]"#,
            r#"["super_admin"]"#,
        ] {
            let t: toml::Table = toml::from_str(&format!("default_roles = {bad}")).unwrap();
            assert!(AuthConfig::from_site(Some(&t)).is_err(), "{bad}");
        }
    }

    #[test]
    fn emails() {
        assert!(valid_email("ada@example.org"));
        for bad in [
            "",
            "ada",
            "@example.org",
            "ada@org",
            "a da@x.org",
            "a@b@c.org",
            "<a>@x.org",
            "v2:a@x.org",
        ] {
            assert!(!valid_email(bad), "{bad}");
        }
        assert_eq!(normalize_email("  Ada@Example.ORG "), "ada@example.org");
    }
}
