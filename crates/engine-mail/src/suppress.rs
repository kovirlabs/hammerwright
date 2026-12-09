//! The per-site suppression list: addresses the engine no longer mails.
//!
//! The mail provider's bounce and complaint webhooks add to it
//! ([`crate::web`]), administrators view and clear it, and every delivery
//! looks the recipient up first ([`crate::Mailer`]): a suppressed message
//! is not sent and its job ends without retrying.

use anyhow::Result;
use engine_db::{Db, Timestamp};
use serde::Serialize;

use crate::sql;

/// Why an address is suppressed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Reason {
    /// A permanent (hard) bounce: the address does not exist.
    Bounce,
    /// The recipient marked a message as spam.
    Complaint,
    /// An administrator added it.
    Manual,
}

impl Reason {
    pub fn as_str(self) -> &'static str {
        match self {
            Reason::Bounce => "bounce",
            Reason::Complaint => "complaint",
            Reason::Manual => "manual",
        }
    }
}

/// One entry, as listed to administrators.
#[derive(Debug, Clone, sqlx::FromRow, Serialize)]
pub struct Entry {
    pub address: String,
    pub reason: String,
    pub detail: String,
    /// Where the report came from (the provider's name, or `admin`).
    pub source: String,
    /// Reports received for it.
    pub hits: i32,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

/// The form an address is stored and looked up in.
pub fn normalise(address: &str) -> String {
    address.trim().to_ascii_lowercase()
}

/// The reason `address` is suppressed, if it is.
pub async fn check(db: &Db, address: &str) -> Result<Option<String>> {
    Ok(sql::SUPPRESSED
        .bind(normalise(address))
        .scalar_opt::<String>(db)
        .await?)
}

/// Suppress `address` (a repeat report counts a hit; a complaint stays a
/// complaint).
pub async fn add(db: &Db, address: &str, reason: Reason, detail: &str, source: &str) -> Result<()> {
    let address = normalise(address);
    if address.is_empty() || address.len() > 320 || !address.contains('@') {
        anyhow::bail!("not an email address");
    }
    sql::SUPPRESS
        .bind(address)
        .bind(reason.as_str())
        .bind(clip(detail, 1000))
        .bind(clip(source, 64))
        .execute(db)
        .await?;
    Ok(())
}

/// Clear `address`; whether it was listed.
pub async fn remove(db: &Db, address: &str) -> Result<bool> {
    Ok(sql::UNSUPPRESS.bind(normalise(address)).execute(db).await? > 0)
}

/// A page of entries, newest first, and the total.
pub async fn list(db: &Db, limit: i64, offset: i64) -> Result<(Vec<Entry>, i64)> {
    let rows = sql::LIST_SUPPRESSIONS
        .bind(limit.clamp(1, 500))
        .bind(offset.max(0))
        .fetch_all::<Entry>(db)
        .await?;
    let total = sql::COUNT_SUPPRESSIONS.q().scalar::<i64>(db).await?;
    Ok((rows, total))
}

/// `s` cut to at most `max` bytes at a character boundary.
pub(crate) fn clip(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].to_string()
}
