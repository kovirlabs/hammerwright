//! Received mail: parsed, size-capped, checked and routed to a job.
//!
//! A message arrives from the provider's signed inbound webhook
//! ([`crate::web`]). For each recipient that a `[[mail.inbound.routes]]`
//! entry matches, the message is stored (`engine_mail_inbound`) and a job
//! of the route's kind is queued in the same transaction, carrying the
//! row's id; its handler reads the message with [`get`]. Mail to an
//! address no route matches is not stored (a catch-all domain cannot fill
//! the database). A provider's retry of a stored message (same recipient
//! and `Message-ID`) is stored once.
//!
//! Attachments go through the uploads' content checks
//! ([`engine_media::sniff`]): the type is decided from the bytes, never
//! from the name or the sender's type. Refused ones are listed on the
//! record with the reason and never handed to a handler
//! ([`InboundMessage::attachments`]).

use anyhow::{Context, Result};
use engine_db::{Db, Timestamp};
use engine_jobs::{Enqueue, Jobs};
use mail_parser::{MessageParser, MimeHeaders};
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};

use crate::config::InboundConfig;
use crate::sql;
use crate::suppress::clip;

/// One message as handed over by a provider (or the SMTP listener).
#[derive(Debug, Clone)]
pub struct Delivery {
    /// Where it came from (`webhook`).
    pub source: String,
    /// The envelope sender (may be empty: a bounce).
    pub envelope_from: String,
    /// The envelope recipients.
    pub recipients: Vec<String>,
    /// The message as received (RFC 5322).
    pub raw: Vec<u8>,
}

/// Why a message was refused as a whole.
#[derive(Debug, thiserror::Error)]
pub enum Refused {
    #[error("the message is larger than {max} bytes")]
    TooLarge { max: usize },
    #[error("the message is not a readable email")]
    Unreadable,
    #[error("the message has no recipients")]
    NoRecipients,
}

/// What became of a delivery.
#[derive(Debug, Default, Serialize, PartialEq)]
pub struct Outcome {
    /// Stored and queued: (recipient, record id, job id).
    pub routed: Vec<(String, i64, i64)>,
    /// Already stored (a provider's retry).
    pub duplicate: Vec<String>,
    /// No route matches.
    pub unrouted: Vec<String>,
}

/// An attachment's check, as kept on the record.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AttachmentCheck {
    pub name: String,
    pub size: usize,
    /// The type found in the bytes, when accepted.
    #[serde(default)]
    pub mime: Option<String>,
    /// Why it was refused, when it was.
    #[serde(default)]
    pub refused: Option<String>,
}

/// An accepted attachment, for a handler.
#[derive(Debug, Clone)]
pub struct Attachment {
    pub name: String,
    pub mime: &'static str,
    pub bytes: Vec<u8>,
}

/// The payload of a routed message's job.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct InboundJob {
    /// The record ([`get`]).
    pub inbound_id: i64,
    pub recipient: String,
    pub route: String,
}

/// A stored message.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct InboundMessage {
    pub id: i64,
    pub received_at: Timestamp,
    pub source: String,
    pub envelope_from: String,
    pub recipient: String,
    pub from_header: String,
    pub subject: String,
    pub message_id: String,
    pub size: i32,
    pub route: String,
    pub job_kind: String,
    pub job_id: Option<i64>,
    pub attachments: Json,
    pub raw: Vec<u8>,
}

impl InboundMessage {
    /// The plain-text body (the HTML part turned to text when there is
    /// no text part).
    pub fn text(&self) -> String {
        MessageParser::default()
            .parse(&self.raw)
            .and_then(|m| m.body_text(0).map(|t| t.into_owned()))
            .unwrap_or_default()
    }

    /// The attachments that passed the content checks.
    pub fn attachments(&self) -> Vec<Attachment> {
        let Some(m) = MessageParser::default().parse(&self.raw) else {
            return Vec::new();
        };
        m.attachments()
            .filter_map(|p| {
                let bytes = p.contents();
                let kind = engine_media::sniff::sniff(bytes).ok()?;
                Some(Attachment {
                    name: attachment_name(p.attachment_name()),
                    mime: kind.mime(),
                    bytes: bytes.to_vec(),
                })
            })
            .collect()
    }
}

fn attachment_name(n: Option<&str>) -> String {
    clip(n.unwrap_or("attachment").trim(), 200)
}

/// Each attachment's check.
pub fn check_attachments(m: &mail_parser::Message<'_>) -> Vec<AttachmentCheck> {
    m.attachments()
        .map(|p| {
            let bytes = p.contents();
            let (mime, refused) = match engine_media::sniff::sniff(bytes) {
                Ok(k) => (Some(k.mime().to_string()), None),
                Err(why) => (None, Some(why.to_string())),
            };
            AttachmentCheck {
                name: attachment_name(p.attachment_name()),
                size: bytes.len(),
                mime,
                refused,
            }
        })
        .collect()
}

/// Store and route `d`.
pub async fn receive(jobs: &Jobs, cfg: &InboundConfig, d: Delivery) -> Result<Outcome> {
    if d.raw.len() > cfg.max_bytes {
        return Err(Refused::TooLarge { max: cfg.max_bytes }.into());
    }
    // Not a permanent refusal: the sender tries again later.
    engine_core::storage::admit_data()?;
    let mut recipients: Vec<String> = d
        .recipients
        .iter()
        .map(|r| crate::suppress::normalise(r))
        .filter(|r| !r.is_empty() && r.len() <= 320)
        .collect();
    recipients.sort_unstable();
    recipients.dedup();
    if recipients.is_empty() {
        return Err(Refused::NoRecipients.into());
    }
    let m = MessageParser::default()
        .parse(&d.raw)
        .filter(|m| m.from().is_some())
        .ok_or(Refused::Unreadable)?;
    let from_header = m
        .from()
        .and_then(|a| a.first())
        .and_then(|a| a.address())
        .unwrap_or("")
        .to_string();
    let subject = clip(m.subject().unwrap_or(""), 1000);
    let message_id = clip(m.message_id().unwrap_or(""), 998);
    let attachments = serde_json::to_value(check_attachments(&m))?;
    let size = i32::try_from(d.raw.len()).context("message size")?;
    let mut out = Outcome::default();
    for rcpt in recipients {
        let Some(route) = cfg.routes.iter().find(|r| r.matches(&rcpt)) else {
            out.unrouted.push(rcpt);
            continue;
        };
        let mut tx = jobs.db().begin().await?;
        let id = sql::INSERT_INBOUND
            .bind(clip(&d.source, 64))
            .bind(clip(&d.envelope_from, 320))
            .bind(rcpt.as_str())
            .bind(clip(&from_header, 320))
            .bind(subject.as_str())
            .bind(message_id.as_str())
            .bind(size)
            .bind(route.address.as_str())
            .bind(route.job.as_str())
            .bind(attachments.clone())
            .bind(d.raw.clone())
            .scalar_opt::<i64>(&mut tx)
            .await?;
        let Some(id) = id else {
            out.duplicate.push(rcpt);
            continue;
        };
        let payload = serde_json::to_value(InboundJob {
            inbound_id: id,
            recipient: rcpt.clone(),
            route: route.address.clone(),
        })?;
        let job = Jobs::enqueue_in(&mut tx, &route.job, payload, &Enqueue::default()).await?;
        sql::SET_INBOUND_JOB
            .bind(id)
            .bind(job)
            .execute(&mut tx)
            .await?;
        tx.commit().await?;
        out.routed.push((rcpt, id, job));
    }
    Ok(out)
}

/// A stored message, for its handler.
pub async fn get(db: &Db, id: i64) -> Result<Option<InboundMessage>> {
    Ok(sql::GET_INBOUND.bind(id).fetch_optional(db).await?)
}

/// The JSON a stored message's record shows (no raw bytes).
pub fn summary(m: &InboundMessage) -> Json {
    json!({
        "id": m.id,
        "received_at": m.received_at.iso(),
        "recipient": m.recipient,
        "from": m.from_header,
        "subject": m.subject,
        "size": m.size,
        "job": m.job_kind,
        "job_id": m.job_id,
        "attachments": m.attachments,
    })
}
