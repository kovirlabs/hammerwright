//! Sign-ins in progress at an OpenID Connect provider: what was sent to it,
//! kept until the browser comes back.

use engine_db::Timestamp;

use super::sql;
use crate::sso::{Purpose, STATE_MINUTES};
use crate::{Auth, secret};

/// A sign-in in progress, as stored.
#[derive(Debug, Clone)]
pub struct Pending {
    pub provider: String,
    pub state: String,
    pub nonce: String,
    pub verifier: String,
    pub purpose: Purpose,
    pub user_id: Option<i64>,
    pub next: String,
}

/// The values a new sign-in sends to the provider, and the cookie token
/// that finds them again.
#[derive(Debug, Clone)]
pub struct Started {
    pub cookie: String,
    pub state: String,
    pub nonce: String,
    pub verifier: String,
}

impl Auth {
    /// Store a new sign-in attempt. Returns the cookie token (only its
    /// SHA-256 is stored) and the state, nonce and PKCE verifier.
    pub async fn oidc_begin(
        &self,
        provider: &str,
        purpose: Purpose,
        user_id: Option<i64>,
        next: &str,
    ) -> anyhow::Result<Started> {
        let s = Started {
            cookie: secret::token(),
            state: secret::token(),
            nonce: secret::token(),
            verifier: secret::token(),
        };
        let now = Timestamp::now();
        sql::PRUNE_STATES.bind(now).execute(self.db()).await?;
        sql::INSERT_STATE
            .bind(secret::hash_token(&s.cookie))
            .bind(provider)
            .bind(&s.state)
            .bind(&s.nonce)
            .bind(&s.verifier)
            .bind(purpose.as_str())
            .bind(user_id)
            .bind(next)
            .bind(now)
            .bind(now.plus_minutes(STATE_MINUTES))
            .execute(self.db())
            .await?;
        Ok(s)
    }

    /// Take the attempt a cookie token names: it is deleted as it is read,
    /// so it works once, and only within [`STATE_MINUTES`].
    pub async fn oidc_claim(&self, cookie: &str) -> anyhow::Result<Option<Pending>> {
        if !secret::is_token(cookie) {
            return Ok(None);
        }
        type Row = (String, String, String, String, String, Option<i64>, String);
        let row: Option<Row> = sql::CLAIM_STATE
            .bind(secret::hash_token(cookie))
            .bind(Timestamp::now())
            .fetch_optional(self.db())
            .await?;
        Ok(row.map(
            |(provider, state, nonce, verifier, purpose, user_id, next)| Pending {
                provider,
                state,
                nonce,
                verifier,
                purpose: Purpose::from_stored(&purpose),
                user_id,
                next,
            },
        ))
    }
}
