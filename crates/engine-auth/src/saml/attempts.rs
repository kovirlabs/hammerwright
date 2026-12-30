//! Sign-ins in progress at a SAML provider, and the assertions used.

use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce};
use engine_db::Timestamp;
use hmac::{Hmac, Mac};
use sha2::Sha256;

use super::response::Verified;
use super::sql;
use crate::sso::{Claims, Purpose, STATE_MINUTES};
use crate::{Auth, secret};

/// A new sign-in: the token for the browser's cookie and the request's ID.
#[derive(Debug, Clone)]
pub struct Started {
    pub cookie: String,
    pub request_id: String,
}

/// What became of a verified answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Accepted {
    /// It waits for the browser that has this ticket and the cookie.
    Ticket(String),
    /// Its assertion was used before.
    Replayed,
    /// No such request is in progress (expired, answered, never made).
    NotAsked,
}

/// A sign-in the browser came back for.
#[derive(Debug, Clone)]
pub struct Pending {
    pub provider: String,
    pub purpose: Purpose,
    pub user_id: Option<i64>,
    pub next: String,
    pub claims: Claims,
}

/// The cipher for one answer. The ticket is random and used once, so its key
/// is too, and the nonce can be fixed.
fn cipher(ticket: &str) -> ChaCha20Poly1305 {
    let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(ticket.as_bytes())
        .expect("HMAC takes any key length");
    mac.update(b"hammerwright saml answer v1");
    ChaCha20Poly1305::new(Key::from_slice(&mac.finalize().into_bytes()))
}

impl Auth {
    /// Store a new sign-in.
    pub async fn saml_begin(
        &self,
        provider: &str,
        entity_id: &str,
        purpose: Purpose,
        user_id: Option<i64>,
        next: &str,
    ) -> anyhow::Result<Started> {
        let s = Started {
            cookie: secret::token(),
            // An XML ID can't start with a digit.
            request_id: format!("_{}", secret::token()),
        };
        let now = Timestamp::now();
        sql::PRUNE_ATTEMPTS.bind(now).execute(self.db()).await?;
        sql::INSERT_ATTEMPT
            .bind(secret::hash_token(&s.cookie))
            .bind(&s.request_id)
            .bind(provider)
            .bind(purpose.as_str())
            .bind(user_id)
            .bind(next)
            .bind(now)
            .bind(now.plus_minutes(STATE_MINUTES))
            .bind(entity_id)
            .execute(self.db())
            .await?;
        Ok(s)
    }

    /// The `provider` the request with this ID went to, if it is in progress.
    pub async fn saml_asked(&self, request_id: &str) -> anyhow::Result<Option<String>> {
        Ok(sql::ASKED.bind(request_id).scalar_opt(self.db()).await?)
    }

    /// Take a verified answer of the entity `entity_id` of `provider`: once for its assertion, and
    /// once for its request.
    pub async fn saml_answer(
        &self,
        provider: &str,
        entity_id: &str,
        v: &Verified,
    ) -> anyhow::Result<Accepted> {
        let ticket = secret::token();
        let answer = cipher(&ticket)
            .encrypt(
                &Nonce::default(),
                Payload {
                    msg: &serde_json::to_vec(&v.claims)?,
                    aad: v.request_id.as_bytes(),
                },
            )
            .map_err(|_| anyhow::anyhow!("sealing a sign-in"))?;
        let now = Timestamp::now();
        let mut tx = self.db().begin().await?;
        sql::PRUNE_ASSERTIONS.bind(now).execute(&mut tx).await?;
        let new: Option<i64> = sql::USE_ASSERTION
            .bind(&v.claims.issuer)
            .bind(&v.assertion_id)
            .bind(v.until)
            .scalar_opt(&mut tx)
            .await?;
        if new.is_none() {
            return Ok(Accepted::Replayed);
        }
        let taken: Option<i64> = sql::ANSWER_ATTEMPT
            .bind(&v.request_id)
            .bind(provider)
            .bind(now)
            .bind(secret::hash_token(&ticket))
            .bind(answer)
            .bind(entity_id)
            .scalar_opt(&mut tx)
            .await?;
        // The assertion is used up either way.
        tx.commit().await?;
        Ok(match taken {
            Some(_) => Accepted::Ticket(ticket),
            None => Accepted::NotAsked,
        })
    }

    /// The answered sign-in of the browser with this cookie and ticket: it is
    /// deleted as it is read.
    pub async fn saml_claim(&self, cookie: &str, ticket: &str) -> anyhow::Result<Option<Pending>> {
        if !secret::is_token(cookie) || !secret::is_token(ticket) {
            return Ok(None);
        }
        type Row = (String, String, String, Option<i64>, String, Vec<u8>);
        let row: Option<Row> = sql::CLAIM_ATTEMPT
            .bind(secret::hash_token(cookie))
            .bind(secret::hash_token(ticket))
            .bind(Timestamp::now())
            .fetch_optional(self.db())
            .await?;
        let Some((request_id, provider, purpose, user_id, next, answer)) = row else {
            return Ok(None);
        };
        let claims = cipher(ticket)
            .decrypt(
                &Nonce::default(),
                Payload {
                    msg: &answer,
                    aad: request_id.as_bytes(),
                },
            )
            .map_err(|_| anyhow::anyhow!("opening a sign-in"))?;
        Ok(Some(Pending {
            provider,
            purpose: Purpose::from_stored(&purpose),
            user_id,
            next,
            claims: serde_json::from_slice(&claims)?,
        }))
    }
}
