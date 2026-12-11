//! The mail provider's webhooks, under `/_engine/mail/`:
//!
//! - `POST /_engine/mail/inbound/`: a received message,
//!   `{"envelope_from": "...", "recipients": ["..."], "raw": "<base64 of
//!   the RFC 5322 message>"}`.
//! - `POST /_engine/mail/events/`: delivery reports,
//!   `{"events": [{"type": "bounce" | "complaint" | ..., "address": "...",
//!   "permanent": true, "detail": "..."}]}`. Permanent bounces and
//!   complaints add the address to the suppression list; soft bounces and
//!   other types are ignored.
//!
//! Both are the generic signed shape: the header `Hammerwright-Signature:
//! t=<unix seconds>,v1=<hex HMAC-SHA256 of "<t>.<body>">` with the secret
//! in `ENGINE_MAIL_WEBHOOK_SECRET` (the scheme payments use,
//! [`engine_webhooks::signature`]), within five minutes of now. A provider
//! with its own format is adapted to this shape in front of the engine;
//! the fake provider in [`crate::testing`] signs it directly. Without the
//! secret, the routes are not mounted.

use std::sync::Arc;

use axum::Router;
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use base64::Engine as _;
use engine_jobs::Jobs;
use serde::Deserialize;
use serde_json::json;

use crate::config::InboundConfig;
use crate::inbound::{self, Delivery, Refused};
use crate::suppress::{self, Reason};

/// Environment variable holding the webhooks' signing secret.
pub const SECRET_ENV: &str = "ENGINE_MAIL_WEBHOOK_SECRET";
/// The signature header.
pub const SIGNATURE_HEADER: &str = "hammerwright-signature";
/// Seconds a signature's timestamp may be from now.
pub const TOLERANCE: i64 = 300;
/// The events body's cap.
const EVENTS_MAX: usize = 1024 * 1024;

#[derive(Clone)]
struct Ctx {
    jobs: Jobs,
    inbound: Arc<InboundConfig>,
    secret: Arc<str>,
}

/// The webhook routes, or `None` without a secret (from
/// [`SECRET_ENV`], or given in tests).
pub fn router(jobs: Jobs, inbound: InboundConfig, secret: Option<String>) -> Option<Router> {
    let secret = secret
        .or_else(|| std::env::var(SECRET_ENV).ok())
        .filter(|s| s.len() >= 16)?;
    // base64 grows the message by a third; the JSON around it is small.
    let inbound_limit = inbound.max_bytes / 3 * 4 + 64 * 1024;
    let ctx = Ctx {
        jobs,
        inbound: Arc::new(inbound),
        secret: secret.into(),
    };
    Some(
        Router::new()
            .route(
                "/_engine/mail/inbound/",
                post(receive).layer(DefaultBodyLimit::max(inbound_limit)),
            )
            .route(
                "/_engine/mail/events/",
                post(events).layer(DefaultBodyLimit::max(EVENTS_MAX)),
            )
            .with_state(ctx),
    )
}

fn answer(status: StatusCode, body: serde_json::Value) -> Response {
    (
        status,
        [(axum::http::header::CONTENT_TYPE, "application/json")],
        body.to_string(),
    )
        .into_response()
}

/// The refusal, when the signature does not verify.
fn unverified(ctx: &Ctx, h: &HeaderMap, body: &[u8]) -> Option<Response> {
    let sig = h.get(SIGNATURE_HEADER).and_then(|v| v.to_str().ok());
    let now = engine_db::Timestamp::now().unix();
    engine_webhooks::signature::verify(sig, body, &ctx.secret, now, TOLERANCE)
        .err()
        .map(|e| answer(StatusCode::UNAUTHORIZED, json!({ "error": e.to_string() })))
}

#[derive(Deserialize)]
struct InboundBody {
    #[serde(default)]
    envelope_from: String,
    recipients: Vec<String>,
    raw: String,
}

async fn receive(State(ctx): State<Ctx>, h: HeaderMap, body: Bytes) -> Response {
    if let Some(r) = unverified(&ctx, &h, &body) {
        return r;
    }
    let Ok(b) = serde_json::from_slice::<InboundBody>(&body) else {
        return answer(
            StatusCode::BAD_REQUEST,
            json!({ "error": "malformed body" }),
        );
    };
    if b.recipients.len() > 100 {
        return answer(
            StatusCode::BAD_REQUEST,
            json!({ "error": "too many recipients" }),
        );
    }
    let Ok(raw) = base64::engine::general_purpose::STANDARD.decode(b.raw.as_bytes()) else {
        return answer(
            StatusCode::BAD_REQUEST,
            json!({ "error": "raw is not base64" }),
        );
    };
    let d = Delivery {
        source: "webhook".into(),
        envelope_from: b.envelope_from,
        recipients: b.recipients,
        raw,
    };
    match inbound::receive(&ctx.jobs, &ctx.inbound, d).await {
        Ok(o) => answer(StatusCode::OK, json!(o)),
        Err(e) => match e.downcast_ref::<Refused>() {
            // Permanent: the provider should not retry.
            Some(Refused::TooLarge { .. }) => answer(
                StatusCode::PAYLOAD_TOO_LARGE,
                json!({ "error": e.to_string() }),
            ),
            Some(_) => answer(
                StatusCode::UNPROCESSABLE_ENTITY,
                json!({ "error": e.to_string() }),
            ),
            None => {
                eprintln!("mail: inbound message not stored: {e:#}");
                answer(
                    StatusCode::SERVICE_UNAVAILABLE,
                    json!({ "error": "not stored; retry later" }),
                )
            }
        },
    }
}

#[derive(Deserialize)]
struct EventsBody {
    events: Vec<Event>,
}

#[derive(Deserialize)]
struct Event {
    #[serde(rename = "type")]
    kind: String,
    address: String,
    #[serde(default)]
    permanent: bool,
    #[serde(default)]
    detail: String,
}

async fn events(State(ctx): State<Ctx>, h: HeaderMap, body: Bytes) -> Response {
    if let Some(r) = unverified(&ctx, &h, &body) {
        return r;
    }
    let Ok(b) = serde_json::from_slice::<EventsBody>(&body) else {
        return answer(
            StatusCode::BAD_REQUEST,
            json!({ "error": "malformed body" }),
        );
    };
    if b.events.len() > 1000 {
        return answer(
            StatusCode::BAD_REQUEST,
            json!({ "error": "too many events" }),
        );
    }
    let (mut suppressed, mut ignored) = (0u32, 0u32);
    for e in b.events {
        let reason = match e.kind.as_str() {
            "bounce" if e.permanent => Reason::Bounce,
            "complaint" => Reason::Complaint,
            _ => {
                ignored += 1;
                continue;
            }
        };
        match suppress::add(ctx.jobs.db(), &e.address, reason, &e.detail, "webhook").await {
            Ok(()) => suppressed += 1,
            Err(err) if err.downcast_ref::<sqlx::Error>().is_none() => ignored += 1,
            Err(err) => {
                eprintln!("mail: suppression not stored: {err:#}");
                return answer(
                    StatusCode::SERVICE_UNAVAILABLE,
                    json!({ "error": "not stored; retry later" }),
                );
            }
        }
    }
    answer(
        StatusCode::OK,
        json!({ "suppressed": suppressed, "ignored": ignored }),
    )
}
