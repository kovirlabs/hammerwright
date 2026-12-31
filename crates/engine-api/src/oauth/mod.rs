//! Hammerwright's `oauth` feature: the site as an OAuth 2.1 authorisation
//! server (draft-ietf-oauth-v2-1-18, RFCs 7636, 7009, 8414, 8707, 9207 and
//! 9700), so other apps can use the JSON API for an account without its
//! credentials.
//!
//! * **Off** unless `[api.oauth] enabled = true`.
//! * **Apps** are registered by an administrator (`/admin/apps/`): public or
//!   confidential, with exact redirect URIs ([`uri`]) and the most they may
//!   ask for.
//! * **Apps may register themselves** (RFC 7591, [`register`]) once a
//!   super-admin turns that on. They are public apps, and marked as not
//!   checked until an administrator approves them.
//! * **One flow:** the authorisation code with PKCE S256. A consent is one
//!   row, a *grant*; its code and tokens hang on it, so revoking the row ends
//!   them all. Every step locks a row in the users database, so it holds
//!   across nodes.
//! * **Tokens** are random, stored as their SHA-256 and bound to this site.
//!   Access tokens last minutes; a refresh token works once, and using it
//!   again revokes the grant.
//! * **Rights** are the account's own at each request, cut down by the
//!   token's scopes and by what the app may still ask for. Only the JSON API
//!   reads these tokens.

pub mod register;
pub mod sql;
pub mod uri;
pub mod web;

use std::sync::Arc;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use engine_auth::outbox::audit;
use engine_auth::{Auth, AuthError, Session};
use engine_db::{Db, Timestamp};
use engine_lifecycle::audit::Queued;
use engine_lifecycle::{Actor, ActorKind};
use include_dir::{Dir, include_dir};
use serde::Deserialize;
use serde_json::{Map, Value as Json, json};
use sha2::{Digest, Sha256};
use sqlx::types::Json as Column;

use crate::tokens::{Scope, Token};

/// The consent page and the admin's pages about apps.
pub static TEMPLATES: Dir<'static> = include_dir!("$CARGO_MANIFEST_DIR/templates");

/// How long a code works.
const CODE_SECONDS: i64 = 60;
/// How long a consent lasts at most, however often its tokens are renewed.
const GRANT_DAYS: i64 = 180;
/// Registered apps and redirect URIs per app.
const MAX_APPS: i64 = 200;
const MAX_URIS: usize = 10;

const ACCESS: &str = "woa_";
const REFRESH: &str = "wor_";
const CODE: &str = "woc_";
const SECRET: &str = "wos_";

fn d_access() -> u32 {
    15
}
fn d_refresh() -> u32 {
    30
}
fn d_registrations() -> u32 {
    10
}
fn d_requests() -> u32 {
    120
}
fn d_bad() -> u32 {
    30
}

/// `[api.oauth]`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OAuthConfig {
    #[serde(default)]
    pub enabled: bool,
    /// How long an access token works, 1 to 60 minutes.
    #[serde(default = "d_access")]
    pub access_minutes: u32,
    /// How long an unused refresh token works, 1 to 90 days.
    #[serde(default = "d_refresh")]
    pub refresh_days: u32,
    /// Requests per client address per minute, for each endpoint.
    #[serde(default = "d_requests")]
    pub requests_per_minute: u32,
    /// Requests with a wrong code, token or app secret per client address
    /// per minute.
    #[serde(default = "d_bad")]
    pub bad_requests_per_minute: u32,
    /// Apps that register themselves, per client address per hour (while
    /// that is on, at `/admin/security/`).
    #[serde(default = "d_registrations")]
    pub registrations_per_hour: u32,
}

impl Default for OAuthConfig {
    fn default() -> Self {
        toml::from_str("").expect("defaults")
    }
}

impl OAuthConfig {
    pub(crate) fn check(&self) -> anyhow::Result<()> {
        if !(1..=60).contains(&self.access_minutes) {
            anyhow::bail!("[api.oauth] access_minutes must be 1 to 60");
        }
        if !(1..=90).contains(&self.refresh_days) {
            anyhow::bail!("[api.oauth] refresh_days must be 1 to 90");
        }
        if self.requests_per_minute == 0
            || self.bad_requests_per_minute == 0
            || self.registrations_per_hour == 0
        {
            anyhow::bail!("[api.oauth] limits must be at least 1");
        }
        Ok(())
    }
}

/// A registered app (its secret's hash stays here).
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct App {
    pub id: i64,
    pub client_id: String,
    pub name: String,
    secret_hash: Option<Vec<u8>>,
    redirect_uris: Column<Vec<String>>,
    scopes: Column<Vec<Scope>>,
    created_at: Timestamp,
    self_registered: bool,
    approved_at: Option<Timestamp>,
    blocked_at: Option<Timestamp>,
    consented_at: Option<Timestamp>,
}

impl App {
    pub fn self_registered(&self) -> bool {
        self.self_registered
    }
    pub fn blocked(&self) -> bool {
        self.blocked_at.is_some()
    }
    /// It registered itself and no administrator has approved it.
    pub fn unverified(&self) -> bool {
        self.self_registered && self.approved_at.is_none()
    }
    /// When an account last allowed it.
    pub fn consented_at(&self) -> Option<String> {
        self.consented_at.map(|t| t.iso())
    }
    pub fn confidential(&self) -> bool {
        self.secret_hash.is_some()
    }
    pub fn redirect_uris(&self) -> &[String] {
        &self.redirect_uris.0
    }
    pub fn scopes(&self) -> &[Scope] {
        &self.scopes.0
    }
    pub fn created_at(&self) -> String {
        self.created_at.iso()
    }
    fn may_ask(&self, s: &Scope) -> bool {
        self.scopes.0.iter().any(|a| a.includes(s))
    }
    /// Whether `secret` is what this app has to send: its secret, or none.
    fn proves(&self, secret: Option<&str>) -> bool {
        match (&self.secret_hash, secret) {
            (Some(h), Some(s)) => *h == hash(s),
            (None, None) => true,
            _ => false,
        }
    }
}

/// What an administrator says about an app.
#[derive(Debug, Clone, Default)]
pub struct AppInput {
    pub name: String,
    /// Counts when the app is made; it can't change after.
    pub confidential: bool,
    pub redirect_uris: Vec<String>,
    pub scopes: Vec<Scope>,
}

/// A checked authorisation request.
#[derive(Debug, Clone)]
pub struct Request {
    pub app: App,
    pub redirect_uri: String,
    pub scopes: Vec<Scope>,
    pub state: Option<String>,
    challenge: String,
}

/// New tokens, shown to the app once.
#[derive(Debug)]
pub struct Issued {
    pub access: String,
    pub refresh: String,
    pub expires_in: i64,
    pub scopes: Vec<Scope>,
}

/// Why the token endpoint gives nothing.
#[derive(Debug)]
pub enum Refused {
    /// An `error` code of the draft and what to tell the app's developer.
    Error(&'static str, &'static str),
    Failed(anyhow::Error),
}

impl From<sqlx::Error> for Refused {
    fn from(e: sqlx::Error) -> Self {
        Refused::Failed(e.into())
    }
}
impl From<anyhow::Error> for Refused {
    fn from(e: anyhow::Error) -> Self {
        Refused::Failed(e)
    }
}

const BAD_CODE: Refused = Refused::Error(
    "invalid_grant",
    "The code is wrong, used, expired or made for another request",
);
const BAD_REFRESH: Refused = Refused::Error(
    "invalid_grant",
    "The refresh token is wrong, used, expired or revoked",
);
pub(crate) const BAD_TARGET: Refused = Refused::Error(
    "invalid_target",
    "This server gives tokens for its own site only",
);

#[derive(sqlx::FromRow)]
struct CodeRow {
    id: i64,
    app_id: i64,
    user_id: i64,
    scopes: Column<Vec<Scope>>,
    resource: String,
    redirect_uri: String,
    challenge: String,
    code_expires_at: Timestamp,
    code_used_at: Option<Timestamp>,
    expires_at: Timestamp,
    revoked_at: Option<Timestamp>,
    active: bool,
}

#[derive(sqlx::FromRow)]
struct RefreshRow {
    token_id: i64,
    token_expires_at: Timestamp,
    ended_at: Option<Timestamp>,
    id: i64,
    app_id: i64,
    user_id: i64,
    scopes: Column<Vec<Scope>>,
    resource: String,
    expires_at: Timestamp,
    revoked_at: Option<Timestamp>,
    active: bool,
}

#[derive(sqlx::FromRow)]
struct LiveRow {
    grant_id: i64,
    user_id: i64,
    name: String,
    scopes: Column<Vec<Scope>>,
    allowed: Column<Vec<Scope>>,
    created_at: Timestamp,
    expires_at: Timestamp,
    last_used_at: Option<Timestamp>,
}

fn hash(secret: &str) -> Vec<u8> {
    Sha256::digest(secret.as_bytes()).to_vec()
}

fn random(prefix: &str) -> String {
    let raw = engine_core::web::secret::random_bytes(32);
    format!("{prefix}{}", URL_SAFE_NO_PAD.encode(raw))
}

fn new_client_id() -> String {
    let raw = engine_core::web::secret::random_bytes(16);
    format!("app_{}", URL_SAFE_NO_PAD.encode(raw))
}

fn shaped(prefix: &str, s: &str) -> bool {
    s.strip_prefix(prefix).is_some_and(|r| {
        r.len() == 43
            && r.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    })
}

/// Whether `s` has the shape of an access token (a cheap check first).
pub fn looks_like_access_token(s: &str) -> bool {
    shaped(ACCESS, s)
}

/// The PKCE S256 check (RFC 7636 section 4.6).
fn verifies(verifier: &str, challenge: &str) -> bool {
    let shape = (43..=128).contains(&verifier.len())
        && verifier
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-._~".contains(&b));
    shape && engine_core::web::secret::same(&URL_SAFE_NO_PAD.encode(hash(verifier)), challenge)
}

/// The issuer identifier: the site's public origin. `https`, except on this
/// machine (development).
fn issuer(public_url: &str) -> anyhow::Result<String> {
    let url = public_url.trim_end_matches('/');
    let (scheme, authority) = url.split_once("://").unwrap_or(("", url));
    let host = match authority.strip_prefix('[') {
        Some(v6) => v6.split(']').next().unwrap_or(""),
        None => authority.split(':').next().unwrap_or(""),
    };
    let local = scheme == "http" && engine_auth::oidc::is_loopback(host);
    if authority.is_empty() || authority.contains(['/', '?', '#', '@']) {
        anyhow::bail!("[api.oauth] needs a public address without a path, not `{public_url}`");
    }
    if scheme != "https" && !local {
        anyhow::bail!("[api.oauth] needs an https:// public address, not `{public_url}`");
    }
    Ok(url.to_string())
}

fn change(v: Json) -> Map<String, Json> {
    match v {
        Json::Object(m) => m,
        _ => Map::new(),
    }
}

/// A name people are shown and must not trust: no control characters, and
/// none that turn or hide the text around it.
fn name_ok(name: &str) -> bool {
    let hidden = |c: char| {
        c.is_control()
            || matches!(c, '\u{ad}' | '\u{61c}' | '\u{180e}' | '\u{feff}'
                | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}')
    };
    (1..=100).contains(&name.chars().count()) && !name.chars().any(hidden)
}

/// The apps, grants and tokens of one site. Cheap to clone.
#[derive(Clone)]
pub struct OAuth {
    inner: Arc<Inner>,
}

struct Inner {
    auth: Auth,
    cfg: OAuthConfig,
    issuer: String,
}

impl OAuth {
    pub fn new(auth: Auth, cfg: OAuthConfig) -> anyhow::Result<Self> {
        cfg.check()?;
        let issuer = issuer(auth.public_url())?;
        Ok(OAuth {
            inner: Arc::new(Inner { auth, cfg, issuer }),
        })
    }

    pub fn issuer(&self) -> &str {
        &self.inner.issuer
    }
    pub fn config(&self) -> &OAuthConfig {
        &self.inner.cfg
    }
    pub(crate) fn auth(&self) -> &Auth {
        &self.inner.auth
    }
    fn db(&self) -> &Db {
        self.inner.auth.db()
    }

    /// Whether `resource` (RFC 8707) names this site or its JSON API: both
    /// stand for the one audience there is, the site.
    pub fn is_ours(&self, resource: &str) -> bool {
        resource
            .strip_prefix(self.issuer())
            .is_some_and(|r| matches!(r, "" | "/" | "/api/v1" | "/api/v1/"))
    }

    // ----- apps ----------------------------------------------------------------

    pub async fn apps(&self) -> anyhow::Result<Vec<App>> {
        Ok(sql::APPS.bind(MAX_APPS).fetch_all(self.db()).await?)
    }

    pub async fn app(&self, id: i64) -> anyhow::Result<Option<App>> {
        Ok(sql::APP.bind(id).fetch_optional(self.db()).await?)
    }

    pub async fn app_by_client_id(&self, id: &str) -> anyhow::Result<Option<App>> {
        if id.len() > 100 {
            return Ok(None);
        }
        Ok(sql::APP_BY_CLIENT
            .bind(id)
            .fetch_optional(self.db())
            .await?)
    }

    fn may_manage(s: &Session) -> Result<(), AuthError> {
        if !s.access.is_admin() {
            return Err(AuthError::invalid("name", "oauth-admins-only"));
        }
        if !s.passkey_checked() {
            return Err(AuthError::invalid("recheck", "recheck-intro"));
        }
        Ok(())
    }

    /// `errors` are message keys, by field.
    fn check_input(input: &AppInput) -> Result<AppInput, AuthError> {
        let mut errs: Vec<(String, String)> = Vec::new();
        let name = input.name.trim().to_string();
        if !name_ok(&name) {
            errs.push(("name".into(), "oauth-name-invalid".into()));
        }
        let mut uris: Vec<String> = Vec::new();
        for u in input.redirect_uris.iter().map(|u| u.trim()) {
            if u.is_empty() || uris.iter().any(|x| x == u) {
                continue;
            }
            match uri::check(u) {
                Ok(()) => uris.push(u.into()),
                Err(key) => {
                    errs.push(("redirect_uris".into(), key.into()));
                    break;
                }
            }
        }
        if errs.iter().all(|(f, _)| f != "redirect_uris") && !(1..=MAX_URIS).contains(&uris.len()) {
            errs.push(("redirect_uris".into(), "oauth-uri-count".into()));
        }
        if input.scopes.is_empty() {
            errs.push(("scopes".into(), "oauth-scopes-missing".into()));
        }
        if !errs.is_empty() {
            return Err(AuthError::Invalid(errs));
        }
        Ok(AppInput {
            name,
            confidential: input.confidential,
            redirect_uris: uris,
            scopes: input.scopes.clone(),
        })
    }

    async fn audited(
        &self,
        mut tx: engine_db::Tx,
        actor: &Actor,
        action: &str,
        app: &str,
        what: Json,
    ) -> anyhow::Result<()> {
        let e = Queued::operator(actor, action, "oauth_app", app, change(what), None);
        audit(&mut tx, &e).await?;
        tx.commit().await?;
        self.auth().relay_now().await;
        Ok(())
    }

    /// Register an app. Returns its id and, for a confidential one, its
    /// secret, which is not stored.
    pub async fn create_app(
        &self,
        s: &Session,
        input: &AppInput,
        actor: &Actor,
    ) -> Result<(i64, Option<String>), AuthError> {
        Self::may_manage(s)?;
        let i = Self::check_input(input)?;
        if self.apps().await?.len() as i64 >= MAX_APPS {
            return Err(AuthError::invalid("name", "oauth-too-many-apps"));
        }
        let client_id = new_client_id();
        let secret = i.confidential.then(|| random(SECRET));
        let mut tx = self.db().begin().await?;
        let id: i64 = sql::INSERT_APP
            .bind(client_id.as_str())
            .bind(i.name.as_str())
            .bind(secret.as_deref().map(hash))
            .bind(json!(i.redirect_uris))
            .bind(json!(i.scopes))
            .bind(Timestamp::now())
            .scalar(&mut tx)
            .await?;
        let what = json!({ "name": i.name, "client_id": client_id, "confidential": i.confidential,
            "redirect_uris": i.redirect_uris, "scopes": i.scopes });
        self.audited(tx, actor, "create", &id.to_string(), what)
            .await?;
        Ok((id, secret))
    }

    /// Change an app. What it may no longer ask for ends in the tokens it
    /// has, with the next request.
    pub async fn update_app(
        &self,
        s: &Session,
        app: &App,
        input: &AppInput,
        actor: &Actor,
    ) -> Result<(), AuthError> {
        Self::may_manage(s)?;
        let i = Self::check_input(input)?;
        let mut tx = self.db().begin().await?;
        let n = sql::UPDATE_APP
            .bind(app.id)
            .bind(i.name.as_str())
            .bind(json!(i.redirect_uris))
            .bind(json!(i.scopes))
            .execute(&mut tx)
            .await?;
        if n == 0 {
            return Err(AuthError::NotFound);
        }
        let what = json!({
            "name": { "from": app.name, "to": i.name },
            "redirect_uris": { "from": app.redirect_uris(), "to": i.redirect_uris },
            "scopes": { "from": app.scopes(), "to": i.scopes },
        });
        self.audited(tx, actor, "update", &app.id.to_string(), what)
            .await?;
        Ok(())
    }

    /// A new secret for a confidential app; the old one stops working.
    pub async fn new_secret(
        &self,
        s: &Session,
        app: &App,
        actor: &Actor,
    ) -> Result<String, AuthError> {
        Self::may_manage(s)?;
        let secret = random(SECRET);
        let mut tx = self.db().begin().await?;
        let n = sql::SET_SECRET
            .bind(app.id)
            .bind(hash(&secret))
            .execute(&mut tx)
            .await?;
        if n == 0 {
            return Err(AuthError::NotFound);
        }
        let what = json!({ "name": app.name, "secret": "changed" });
        self.audited(tx, actor, "update", &app.id.to_string(), what)
            .await?;
        Ok(secret)
    }

    /// Remove an app, with every access given to it. The safer side: no
    /// fresh check.
    pub async fn delete_app(&self, s: &Session, id: i64, actor: &Actor) -> Result<(), AuthError> {
        if !s.access.is_admin() {
            return Err(AuthError::invalid("name", "oauth-admins-only"));
        }
        let mut tx = self.db().begin().await?;
        let name: Option<String> = sql::DELETE_APP.bind(id).scalar_opt(&mut tx).await?;
        let name = name.ok_or(AuthError::NotFound)?;
        self.audited(
            tx,
            actor,
            "delete",
            &id.to_string(),
            json!({ "name": name }),
        )
        .await?;
        Ok(())
    }

    // ----- the flow --------------------------------------------------------------

    /// Whether this session may consent now: fully signed in, and for a
    /// privileged account with a passkey (not a recovery code) just used.
    pub fn may_consent(s: &Session) -> bool {
        s.is_full() && (!engine_auth::policy::privileged(&s.access) || s.passkey_checked())
    }

    /// The account said yes: a code for the app. `None` when the session has
    /// ended, or the app was blocked or removed, meanwhile.
    pub async fn consent(
        &self,
        s: &Session,
        r: &Request,
        actor: &Actor,
    ) -> anyhow::Result<Option<String>> {
        if !Self::may_consent(s) {
            return Ok(None);
        }
        let code = random(CODE);
        let now = Timestamp::now();
        let mut tx = self.db().begin().await?;
        let app = sql::CONSENTED
            .bind(r.app.id)
            .bind(now)
            .execute(&mut tx)
            .await?;
        if app == 0 {
            return Ok(None);
        }
        let grant: Option<i64> = sql::INSERT_GRANT
            .bind(s.row_key())
            .bind(r.app.id)
            .bind(json!(r.scopes))
            .bind(self.issuer())
            .bind(hash(&code))
            .bind(now.plus_seconds(CODE_SECONDS))
            .bind(r.redirect_uri.as_str())
            .bind(r.challenge.as_str())
            .bind(now)
            .bind(now.plus_seconds(GRANT_DAYS * 86_400))
            .scalar_opt(&mut tx)
            .await?;
        if grant.is_none() {
            return Ok(None);
        }
        let what = json!({ "name": r.app.name, "user": s.user.id, "scopes": r.scopes });
        self.audited(tx, actor, "authorize", &r.app.id.to_string(), what)
            .await?;
        Ok(Some(code))
    }

    async fn issue(
        &self,
        tx: &mut engine_db::Tx,
        grant: i64,
        ends: Timestamp,
        access_scopes: Vec<Scope>,
        granted: &[Scope],
    ) -> Result<Issued, sqlx::Error> {
        let now = Timestamp::now();
        let cfg = self.config();
        let until = |seconds: i64| now.plus_seconds(seconds).min(ends);
        let access_ends = until(i64::from(cfg.access_minutes) * 60);
        let refresh_ends = until(i64::from(cfg.refresh_days) * 86_400);
        let (access, refresh) = (random(ACCESS), random(REFRESH));
        for (kind, token, scopes, ends) in [
            ("access", &access, json!(access_scopes), access_ends),
            ("refresh", &refresh, json!(granted), refresh_ends),
        ] {
            sql::INSERT_TOKEN
                .bind(grant)
                .bind(kind)
                .bind(hash(token))
                .bind(scopes)
                .bind(now)
                .bind(ends)
                .execute(&mut *tx)
                .await?;
        }
        Ok(Issued {
            access,
            refresh,
            expires_in: access_ends.unix() - now.unix(),
            scopes: access_scopes,
        })
    }

    /// A used code or refresh token came back: someone else has a copy, so
    /// everything made from the consent ends.
    async fn reused(
        &self,
        mut tx: engine_db::Tx,
        app: &App,
        grant: i64,
        user: i64,
        what: &str,
    ) -> anyhow::Result<()> {
        let n = sql::REVOKE_GRANT
            .bind(grant)
            .bind(Timestamp::now())
            .execute(&mut tx)
            .await?;
        if n > 0 {
            let actor = Actor::new(ActorKind::System, Some(format!("app {}", app.name)));
            let what = json!({ "name": app.name, "user": user, "used_again": what });
            self.audited(tx, &actor, "revoke", &app.id.to_string(), what)
                .await?;
        }
        Ok(())
    }

    /// The code grant. `app` has proved who it is. A code used again ends its
    /// tokens only when the rest of the request is right (draft 7.5.3): a
    /// stolen code without its verifier must not end the real app's access.
    pub async fn exchange(
        &self,
        app: &App,
        code: &str,
        verifier: &str,
        redirect_uri: Option<&str>,
    ) -> Result<Issued, Refused> {
        if !shaped(CODE, code) {
            return Err(BAD_CODE);
        }
        let mut tx = self.db().begin().await?;
        let row: Option<CodeRow> = sql::BY_CODE
            .bind(hash(code))
            .fetch_optional(&mut tx)
            .await?;
        let now = Timestamp::now();
        let g = row
            .filter(|g| {
                g.app_id == app.id
                    && g.resource == self.issuer()
                    && redirect_uri.is_none_or(|u| u == g.redirect_uri)
                    && verifies(verifier, &g.challenge)
            })
            .ok_or(BAD_CODE)?;
        if g.code_used_at.is_some() {
            self.reused(tx, app, g.id, g.user_id, "code").await?;
            return Err(BAD_CODE);
        }
        if g.revoked_at.is_some() || !g.active || g.code_expires_at <= now || g.expires_at <= now {
            return Err(BAD_CODE);
        }
        sql::USE_CODE.bind(g.id).bind(now).execute(&mut tx).await?;
        let granted = g.scopes.0;
        let i = self
            .issue(&mut tx, g.id, g.expires_at, granted.clone(), &granted)
            .await?;
        tx.commit().await?;
        Ok(i)
    }

    /// The refresh grant: the token given is used up, whatever `scopes` the
    /// new access token is cut down to.
    pub async fn refresh(
        &self,
        app: &App,
        token: &str,
        scopes: Option<Vec<Scope>>,
    ) -> Result<Issued, Refused> {
        if !shaped(REFRESH, token) {
            return Err(BAD_REFRESH);
        }
        let mut tx = self.db().begin().await?;
        let row: Option<RefreshRow> = sql::BY_REFRESH
            .bind(hash(token))
            .fetch_optional(&mut tx)
            .await?;
        let now = Timestamp::now();
        let g = row
            .filter(|g| g.app_id == app.id && g.resource == self.issuer())
            .ok_or(BAD_REFRESH)?;
        if g.ended_at.is_some() {
            self.reused(tx, app, g.id, g.user_id, "refresh token")
                .await?;
            return Err(BAD_REFRESH);
        }
        if g.revoked_at.is_some() || !g.active || g.token_expires_at <= now || g.expires_at <= now {
            return Err(BAD_REFRESH);
        }
        let granted = g.scopes.0;
        let access = scopes.unwrap_or_else(|| granted.clone());
        if !access.iter().all(|s| granted.iter().any(|a| a.includes(s))) {
            return Err(Refused::Error(
                "invalid_scope",
                "The scope is more than the account allowed",
            ));
        }
        sql::END_TOKEN
            .bind(g.token_id)
            .bind(now)
            .execute(&mut tx)
            .await?;
        let i = self
            .issue(&mut tx, g.id, g.expires_at, access, &granted)
            .await?;
        tx.commit().await?;
        Ok(i)
    }

    /// RFC 7009. A refresh token ends the whole grant, an access token itself.
    /// An unknown token is fine: it doesn't work, which is what was asked.
    pub async fn revoke(&self, app: &App, token: &str) -> Result<(), Refused> {
        if !shaped(ACCESS, token) && !shaped(REFRESH, token) {
            return Ok(());
        }
        let found: Option<(i64, String, i64, i64)> = sql::ANY_TOKEN
            .bind(hash(token))
            .fetch_optional(self.db())
            .await?;
        let Some((id, kind, grant, owner)) = found else {
            return Ok(());
        };
        if owner != app.id {
            return Err(Refused::Error(
                "invalid_grant",
                "The token was given to another app",
            ));
        }
        let (statement, row) = match kind.as_str() {
            "refresh" => (&sql::REVOKE_GRANT, grant),
            _ => (&sql::END_TOKEN, id),
        };
        statement
            .bind(row)
            .bind(Timestamp::now())
            .execute(self.db())
            .await?;
        Ok(())
    }

    // ----- use --------------------------------------------------------------------

    /// The access token with this secret, if it works here and now, as the
    /// JSON API's kind of token. Its `id` is the grant's: renewing a token
    /// doesn't start a new rate limit.
    pub async fn verify(&self, secret: &str) -> anyhow::Result<Option<Token>> {
        if !looks_like_access_token(secret) {
            return Ok(None);
        }
        let now = Timestamp::now();
        let row: Option<LiveRow> = sql::LIVE
            .bind(hash(secret))
            .bind(now)
            .bind(self.issuer())
            .fetch_optional(self.db())
            .await?;
        let Some(r) = row else {
            return Ok(None);
        };
        if r.last_used_at.is_none_or(|t| t < now.minus_seconds(60)) {
            let touched = sql::TOUCH
                .bind(r.grant_id)
                .bind(now)
                .bind(now.minus_seconds(60))
                .execute(self.db())
                .await;
            engine_db::health::unless_moving(touched)?;
        }
        let mut scopes = r.scopes.0;
        scopes.retain(|s| r.allowed.0.iter().any(|a| a.includes(s)));
        Ok(Some(Token {
            id: r.grant_id,
            user_id: r.user_id,
            name: r.name,
            prefix: secret.chars().take(10).collect(),
            scopes,
            created_at: r.created_at.iso(),
            expires_at: Some(r.expires_at.iso()),
            last_used_at: r.last_used_at.map(|t| t.iso()),
            revoked_at: None,
        }))
    }
}

/// Revoke every access given to an app (the control room's "revoke all").
/// Returns how many. Works whether or not the site has `[api.oauth]` on.
pub async fn revoke_all(users: &Db) -> anyhow::Result<u64> {
    Ok(sql::REVOKE_ALL
        .bind(Timestamp::now())
        .execute(users)
        .await?)
}

/// Remove what has expired (the hourly cleanup). A used refresh token stays
/// until it would have expired, so its reuse is noticed until then.
pub async fn prune(users: &Db) -> anyhow::Result<u64> {
    let now = Timestamp::now();
    let n = sql::PRUNE_TOKENS.bind(now).execute(users).await?;
    let n = n + sql::PRUNE_GRANTS.bind(now).execute(users).await?;
    Ok(n + register::prune(users, now).await?)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// RFC 7636, appendix B.
    #[test]
    fn pkce_example() {
        let verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
        let challenge = "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM";
        assert!(verifies(verifier, challenge));
        assert!(!verifies(challenge, challenge));
        assert!(!verifies("short", challenge));
        assert!(!verifies(&"a".repeat(129), challenge));
    }

    #[test]
    fn issuers() {
        for ok in [
            "https://example.org",
            "http://127.0.0.1:8000",
            "http://localhost:1",
        ] {
            assert_eq!(issuer(ok).unwrap(), ok);
        }
        for bad in ["http://example.org", "https://example.org/blog", "", "x"] {
            assert!(issuer(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn names_that_mislead_are_refused() {
        assert!(name_ok("Notes for phones"));
        for bad in ["", "a\u{202e}b", "a\u{200b}b", "a\nb"] {
            assert!(!name_ok(bad), "{bad:?}");
        }
    }
}
