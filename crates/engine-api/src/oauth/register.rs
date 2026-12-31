//! Apps that register themselves (RFC 7591), what administrators decide
//! about them, and the list each account has of its own apps.
//!
//! Anyone can call registration while it is on, so what it stores is small,
//! capped and short-lived: an app nobody allowed is gone after a day.

use engine_auth::{AuthError, Session};
use engine_db::{Db, Timestamp};
use engine_lifecycle::{Actor, ActorKind};
use serde::Deserialize;
use serde_json::json;
use sqlx::types::Json as Column;

use super::{App, GRANT_DAYS, MAX_APPS, MAX_URIS, OAuth, Refused, name_ok, sql, uri};
use crate::tokens::Scope;

/// Self-registered apps that wait for their first consent, at most.
pub const MAX_UNUSED: i64 = 100;
/// How long one waits before the cleanup removes it.
const UNUSED_HOURS: i64 = 24;
const MAX_SCOPES: usize = 20;

/// What an app says about itself. Anything else (a logo, links, a software
/// statement) is ignored, as RFC 7591 asks, and never shown to anyone.
#[derive(Debug, Default, Deserialize)]
pub struct Asked {
    #[serde(default)]
    client_name: Option<String>,
    #[serde(default)]
    redirect_uris: Vec<String>,
    #[serde(default)]
    token_endpoint_auth_method: Option<String>,
    #[serde(default)]
    grant_types: Option<Vec<String>>,
    #[serde(default)]
    response_types: Option<Vec<String>>,
    #[serde(default)]
    scope: Option<String>,
}

struct Checked {
    name: String,
    redirect_uris: Vec<String>,
    scopes: Vec<Scope>,
}

fn check(a: &Asked) -> Result<Checked, Refused> {
    let bad = |why| Err(Refused::Error("invalid_client_metadata", why));
    let mut uris: Vec<String> = Vec::new();
    for u in &a.redirect_uris {
        if !uri::check_self(u) {
            return Err(Refused::Error(
                "invalid_redirect_uri",
                "Use https://, or http:// with 127.0.0.1, [::1] or localhost",
            ));
        }
        if !uris.contains(u) {
            uris.push(u.clone());
        }
    }
    if !(1..=MAX_URIS).contains(&uris.len()) {
        return Err(Refused::Error(
            "invalid_redirect_uri",
            "Give 1 to 10 redirect_uris",
        ));
    }
    if a.token_endpoint_auth_method
        .as_deref()
        .is_some_and(|m| m != "none")
    {
        return bad("Only public apps register here: token_endpoint_auth_method is none");
    }
    if a.grant_types.as_ref().is_some_and(|g| {
        !g.iter().any(|x| x == "authorization_code")
            || g.iter()
                .any(|x| x != "authorization_code" && x != "refresh_token")
    }) {
        return bad("grant_types are authorization_code and refresh_token");
    }
    if a.response_types
        .as_ref()
        .is_some_and(|r| r.iter().any(|x| x != "code") || r.is_empty())
    {
        return bad("The only response type is code");
    }
    let name = match a.client_name.as_deref().map(str::trim) {
        None | Some("") => uri::shown(&uris[0]).chars().take(100).collect(),
        Some(n) if name_ok(n) => n.to_string(),
        Some(_) => return bad("client_name is 1 to 100 characters, without hidden ones"),
    };
    // Whether a named type exists isn't said here: anyone may ask.
    let mut scopes: Vec<Scope> = Vec::new();
    for word in a.scope.as_deref().unwrap_or("read").split_whitespace() {
        match Scope::parse(word) {
            Some(s) if scopes.contains(&s) => {}
            Some(s) => scopes.push(s),
            None => return bad("scope is read, write, read:<type> or write:<type>"),
        }
    }
    if !(1..=MAX_SCOPES).contains(&scopes.len()) {
        return bad("Give 1 to 20 scopes");
    }
    Ok(Checked {
        name,
        redirect_uris: uris,
        scopes,
    })
}

/// One app an account let in, with all its grants together.
#[derive(Debug)]
pub struct Connected {
    pub app_id: i64,
    pub name: String,
    pub unverified: bool,
    pub scopes: Vec<Scope>,
    pub redirect_uris: Vec<String>,
    /// The first of its grants still in use.
    pub since: String,
    pub last_used: Option<String>,
}

#[derive(sqlx::FromRow)]
struct ConnectedRow {
    app_id: i64,
    name: String,
    allowed: Column<Vec<Scope>>,
    unverified: bool,
    scopes: Column<Vec<Scope>>,
    redirect_uri: String,
    created_at: Timestamp,
    last_used_at: Option<Timestamp>,
}

impl OAuth {
    /// Whether apps may register themselves now.
    pub async fn registration(&self) -> anyhow::Result<bool> {
        Ok(sql::REGISTRATION.q().scalar(self.db()).await?)
    }

    /// Turn that on (a super-admin, with a passkey just used) or off.
    pub async fn set_registration(
        &self,
        s: &Session,
        on: bool,
        actor: &Actor,
    ) -> Result<(), AuthError> {
        if !s.access.is_super_admin() {
            return Err(AuthError::invalid(
                "registration",
                "oauth-super-admins-only",
            ));
        }
        if on && !s.passkey_checked() {
            return Err(AuthError::invalid("recheck", "recheck-intro"));
        }
        let mut tx = self.db().begin().await?;
        let n = sql::SET_REGISTRATION
            .bind(on)
            .bind(s.user.email.as_str())
            .bind(Timestamp::now())
            .execute(&mut tx)
            .await?;
        if n > 0 {
            let what = json!({ "self_registration": { "from": !on, "to": on } });
            self.audited(tx, actor, "update", "registration", what)
                .await?;
        }
        Ok(())
    }

    /// An app registers itself. The switch's row is locked, so the cap holds
    /// for calls at the same moment.
    pub async fn register(&self, asked: &Asked) -> Result<App, Refused> {
        // Off is the first answer, whatever was sent.
        const OFF: Refused = Refused::Error(
            "access_denied",
            "Apps can't register themselves here; ask an administrator of the site",
        );
        if !self.registration().await? {
            return Err(OFF);
        }
        let c = check(asked)?;
        let mut tx = self.db().begin().await?;
        let on: bool = sql::LOCK_REGISTRATION.q().scalar(&mut tx).await?;
        if !on {
            return Err(OFF);
        }
        let unused: i64 = sql::COUNT_UNUSED.q().scalar(&mut tx).await?;
        if unused >= MAX_UNUSED {
            return Err(Refused::Error(
                "temporarily_unavailable",
                "Too many registered apps wait for their first use; try again later",
            ));
        }
        let client_id = super::new_client_id();
        let id: i64 = sql::REGISTER_APP
            .bind(client_id.as_str())
            .bind(c.name.as_str())
            .bind(json!(c.redirect_uris))
            .bind(json!(c.scopes))
            .bind(Timestamp::now())
            .scalar(&mut tx)
            .await?;
        let app: App = sql::APP.bind(id).fetch_one(&mut tx).await?;
        let actor = Actor::new(ActorKind::System, Some("app registration".into()));
        let what = json!({ "name": c.name, "client_id": client_id, "self_registered": true,
            "redirect_uris": c.redirect_uris, "scopes": c.scopes });
        self.audited(tx, &actor, "create", &id.to_string(), what)
            .await?;
        Ok(app)
    }

    /// The apps that registered themselves: unchecked ones first, 200 at most.
    pub async fn self_registered(&self) -> anyhow::Result<Vec<App>> {
        Ok(sql::SELF_APPS.bind(MAX_APPS).fetch_all(self.db()).await?)
    }

    /// An administrator vouches for an app, or lets a blocked one back in.
    pub async fn approve_app(
        &self,
        s: &Session,
        app: &App,
        actor: &Actor,
    ) -> Result<(), AuthError> {
        Self::may_manage(s)?;
        let mut tx = self.db().begin().await?;
        let n = sql::APPROVE_APP
            .bind(app.id)
            .bind(Timestamp::now())
            .execute(&mut tx)
            .await?;
        if n > 0 {
            let what = json!({ "name": app.name, "client_id": app.client_id });
            self.audited(tx, actor, "approve", &app.id.to_string(), what)
                .await?;
        }
        Ok(())
    }

    /// Stop an app: its tokens end now, and it can ask nobody. The safer
    /// side: no fresh check.
    pub async fn block_app(&self, s: &Session, app: &App, actor: &Actor) -> Result<(), AuthError> {
        if !s.access.is_admin() {
            return Err(AuthError::invalid("name", "oauth-admins-only"));
        }
        let now = Timestamp::now();
        let mut tx = self.db().begin().await?;
        let n = sql::BLOCK_APP
            .bind(app.id)
            .bind(now)
            .execute(&mut tx)
            .await?;
        if n > 0 {
            let ended = sql::REVOKE_OF_APP
                .bind(app.id)
                .bind(now)
                .execute(&mut tx)
                .await?;
            let what = json!({ "name": app.name, "client_id": app.client_id, "ended": ended });
            self.audited(tx, actor, "block", &app.id.to_string(), what)
                .await?;
        }
        Ok(())
    }

    /// The apps that can act for an account now.
    pub async fn connected(&self, user_id: i64) -> anyhow::Result<Vec<Connected>> {
        let rows: Vec<ConnectedRow> = sql::CONNECTED
            .bind(user_id)
            .bind(Timestamp::now())
            .fetch_all(self.db())
            .await?;
        let mut out: Vec<Connected> = Vec::new();
        for r in rows {
            // Newest first, so `since` ends at the oldest.
            let since = r.created_at.iso();
            if out.last().is_none_or(|a| a.app_id != r.app_id) {
                out.push(Connected {
                    app_id: r.app_id,
                    name: r.name,
                    unverified: r.unverified,
                    scopes: Vec::new(),
                    redirect_uris: Vec::new(),
                    since: String::new(),
                    last_used: None,
                });
            }
            let a = out.last_mut().expect("just pushed");
            a.since = since;
            a.last_used = a.last_used.take().max(r.last_used_at.map(|t| t.iso()));
            if !a.redirect_uris.contains(&r.redirect_uri) {
                a.redirect_uris.push(r.redirect_uri);
            }
            for s in r.scopes.0 {
                if r.allowed.0.iter().any(|x| x.includes(&s)) && !a.scopes.contains(&s) {
                    a.scopes.push(s);
                }
            }
        }
        Ok(out)
    }

    /// An account ends everything it gave to an app.
    pub async fn disconnect(&self, user_id: i64, app: i64, actor: &Actor) -> anyhow::Result<()> {
        let Some(app) = self.app(app).await? else {
            return Ok(());
        };
        let mut tx = self.db().begin().await?;
        let n = sql::DISCONNECT
            .bind(user_id)
            .bind(app.id)
            .bind(Timestamp::now())
            .execute(&mut tx)
            .await?;
        if n > 0 {
            let what = json!({ "name": app.name, "user": user_id, "ended": n });
            self.audited(tx, actor, "revoke", &app.id.to_string(), what)
                .await?;
        }
        Ok(())
    }
}

/// Remove self-registered apps nobody uses: a day after registering without a
/// consent, or once the longest consent since the last one is over. (Not as
/// soon as the last grant ends: apps keep their client id and come back.)
pub(super) async fn prune(users: &Db, now: Timestamp) -> anyhow::Result<u64> {
    Ok(sql::PRUNE_APPS
        .bind(now.minus_seconds(UNUSED_HOURS * 3600))
        .bind(now.minus_seconds(GRANT_DAYS * 86_400))
        .execute(users)
        .await?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asked(j: serde_json::Value) -> Result<Checked, &'static str> {
        check(&serde_json::from_value(j).unwrap()).map_err(|e| match e {
            Refused::Error(code, _) => code,
            Refused::Failed(_) => unreachable!(),
        })
    }

    #[test]
    fn what_an_app_may_say() {
        let c = asked(json!({ "redirect_uris": ["https://app.example/cb"],
            "logo_uri": "https://evil.example/x.png" }))
        .unwrap();
        assert_eq!(c.name, "app.example");
        assert_eq!(c.scopes, [Scope::parse("read").unwrap()]);
        for (bad, code) in [
            (json!({}), "invalid_redirect_uri"),
            (
                json!({ "redirect_uris": ["com.example.app:/cb"] }),
                "invalid_redirect_uri",
            ),
            (
                json!({ "redirect_uris": ["http://app.example/cb"] }),
                "invalid_redirect_uri",
            ),
        ] {
            assert_eq!(asked(bad).err(), Some(code));
        }
        for (k, v) in [
            ("client_name", json!("a\u{202e}b")),
            ("client_name", json!("x".repeat(101))),
            ("token_endpoint_auth_method", json!("client_secret_basic")),
            ("grant_types", json!(["client_credentials"])),
            ("grant_types", json!(["refresh_token"])),
            ("response_types", json!(["token"])),
            ("scope", json!("admin")),
            ("scope", json!("")),
        ] {
            let mut j = json!({ "redirect_uris": ["http://127.0.0.1/cb"] });
            j[k] = v.clone();
            assert_eq!(asked(j).err(), Some("invalid_client_metadata"), "{k}: {v}");
        }
    }
}
