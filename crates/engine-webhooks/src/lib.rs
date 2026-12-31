//! Outbound webhooks (`[[webhooks]]` in site.toml): the site's content and
//! model events, signed and sent to endpoints the site names.
//!
//! A save hands its [`Event`] to the lifecycle's sinks inside its
//! transaction ([`sink`]); for each endpoint whose `events` match, the sink
//! writes a delivery row (the exact body, made once) and queues a job of
//! kind [`KIND`] in the PostgreSQL queue, in that same transaction: a save
//! that rolls back sends nothing, a committed one is never lost, and the
//! save never waits for the network. The job ([`register`]) signs the body
//! with the endpoint's secret (from the environment) and a fresh
//! timestamp, POSTs it, and records the attempt on the delivery row (the
//! admin's delivery log); a failure is retried with the queue's backoff.
//!
//! The request: `POST`, `Content-Type: application/json`, and
//!
//! - `Hammerwright-Signature: t=<unix seconds>,v1=<hex HMAC-SHA256 of "<t>.<body>">`
//!   ([`signature`], the scheme Stripe uses; a receiver accepts it within
//!   [`TOLERANCE_SECONDS`] of its clock and refuses older ones: the replay
//!   window);
//! - `Hammerwright-Event: content.article.publish`;
//! - `Hammerwright-Delivery: <delivery id>`, the same on every retry, and
//!   the body's `id` (the event's), for receivers that drop duplicates.
//!
//! Like the CDN purge webhook (whose checks this reuses): HTTPS only (plain
//! HTTP to this machine), no redirects followed, errors and `engine doctor`
//! never show the URL's query string, and a secret pasted into site.toml is
//! refused by name.

pub mod privacy_part;
pub mod signature;
pub mod sql;

use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use engine_db::{Db, Migration, Timestamp};
use engine_jobs::{Enqueue, Handlers, Jobs};
use engine_lifecycle::{Event, SinkFn};
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};

/// The job kind of a delivery.
pub const KIND: &str = "engine.webhook";
/// The receiver's replay window: a signature whose timestamp is further
/// than this from its clock is refused.
pub const TOLERANCE_SECONDS: i64 = 300;
pub const SIGNATURE_HEADER: &str = "Hammerwright-Signature";
pub const EVENT_HEADER: &str = "Hammerwright-Event";
pub const DELIVERY_HEADER: &str = "Hammerwright-Delivery";

pub fn migrations() -> Vec<Migration> {
    vec![Migration::new(
        "webhooks/0001_deliveries",
        include_str!("../migrations/0001_deliveries.sql"),
    )]
}

/// One `[[webhooks]]` table.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EndpointConfig {
    /// Names the endpoint in the delivery log: `[a-z0-9_-]`, at most 40.
    pub name: String,
    pub url: String,
    /// Which events: `content.article.publish`, `content.*` (a final `*`
    /// is the rest), `*.*.delete` (another `*` is one part), `*` (all).
    #[serde(default = "all_events")]
    pub events: Vec<String>,
    /// The environment variable holding the signing secret.
    pub secret_env: String,
    #[serde(default = "default_timeout")]
    pub timeout_seconds: u64,
    /// Attempts before a delivery is given up (with the queue's backoff,
    /// 12 is about a day).
    #[serde(default = "default_attempts")]
    pub max_attempts: i32,
}

fn all_events() -> Vec<String> {
    vec!["*".into()]
}
fn default_timeout() -> u64 {
    10
}
fn default_attempts() -> i32 {
    12
}

/// An endpoint, checked.
#[derive(Debug, Clone)]
pub struct Endpoint {
    pub name: String,
    pub url: reqwest::Url,
    pub events: Vec<String>,
    pub secret_env: String,
    pub timeout: Duration,
    pub max_attempts: i32,
}

impl Endpoint {
    pub fn wants(&self, event: &str) -> bool {
        self.events.iter().any(|p| matches(p, event))
    }
}

/// The site's endpoints and the client that sends to them.
pub struct Webhooks {
    pub endpoints: Vec<Endpoint>,
    client: reqwest::Client,
}

/// Whether `pattern` covers `event` (see [`EndpointConfig::events`]).
pub fn matches(pattern: &str, event: &str) -> bool {
    let p: Vec<&str> = pattern.split('.').collect();
    let e: Vec<&str> = event.split('.').collect();
    for (i, part) in p.iter().enumerate() {
        if *part == "*" && i == p.len() - 1 {
            return e.len() > i;
        }
        match e.get(i) {
            Some(x) if *part == "*" || part == x => {}
            _ => return false,
        }
    }
    p.len() == e.len()
}

fn valid_pattern(p: &str) -> bool {
    !p.is_empty()
        && p.split('.').count() <= 3
        && p.split('.').all(|part| {
            part == "*"
                || (!part.is_empty()
                    && part
                        .bytes()
                        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_'))
        })
}

impl Webhooks {
    /// The endpoints of `[[webhooks]]` (`None` when there are none).
    pub fn from_config(tables: &[toml::Table]) -> Result<Option<Arc<Webhooks>>> {
        if tables.is_empty() {
            return Ok(None);
        }
        let mut endpoints: Vec<Endpoint> = Vec::new();
        for (i, t) in tables.iter().enumerate() {
            let at = format!("[[webhooks]] #{}", i + 1);
            engine_core::config::refuse_secret_settings(
                &at,
                t,
                &["secret_env"],
                "put the signing secret in an environment variable and name it with secret_env",
            )
            .map_err(anyhow::Error::msg)?;
            let c: EndpointConfig = t
                .clone()
                .try_into()
                .map_err(|e| anyhow::anyhow!("{at}: {e}"))?;
            let at = format!("[[webhooks]] `{}`", c.name);
            if c.name.is_empty()
                || c.name.len() > 40
                || !c
                    .name
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
            {
                bail!("{at}: name is 1 to 40 of a-z, 0-9, `_` and `-`");
            }
            if endpoints.iter().any(|e| e.name == c.name) {
                bail!("{at}: two endpoints have this name");
            }
            let url = reqwest::Url::parse(&c.url).map_err(|e| anyhow::anyhow!("{at} url: {e}"))?;
            engine_cdn::check_outbound_url(&url, &at)?;
            if c.events.is_empty() {
                bail!("{at}: events is empty (\"*\" for all)");
            }
            if let Some(p) = c.events.iter().find(|p| !valid_pattern(p)) {
                bail!(
                    "{at}: event pattern `{p}`: like content.article.publish, content.*, \
                     model.*.create or *"
                );
            }
            if !(1..=60).contains(&c.timeout_seconds) {
                bail!("{at}: timeout_seconds is 1 to 60");
            }
            if !(1..=50).contains(&c.max_attempts) {
                bail!("{at}: max_attempts is 1 to 50");
            }
            if c.secret_env.is_empty() {
                bail!("{at}: secret_env names the variable with the signing secret");
            }
            endpoints.push(Endpoint {
                name: c.name,
                url,
                events: c.events,
                secret_env: c.secret_env,
                timeout: Duration::from_secs(c.timeout_seconds),
                max_attempts: c.max_attempts,
            });
        }
        let longest = endpoints
            .iter()
            .map(|e| e.timeout)
            .max()
            .unwrap_or_default();
        Ok(Some(Arc::new(Webhooks {
            endpoints,
            client: engine_cdn::outbound_client(longest)?,
        })))
    }

    fn endpoint(&self, name: &str) -> Option<&Endpoint> {
        self.endpoints.iter().find(|e| e.name == name)
    }
}

/// The body of an event's delivery.
pub fn body(ev: &Event) -> Json {
    let mut object = json!({ "source": ev.source, "type": ev.object_type, "id": ev.object_id });
    // A translatable item's language and translation group.
    if let Some(l) = &ev.locale {
        object["locale"] = json!(l);
    }
    if let Some(g) = &ev.group {
        object["group"] = json!(g);
    }
    json!({
        "id": ev.id,
        "event": ev.name(),
        "occurred_at": Timestamp::now().iso(),
        "object": object,
        "action": ev.action,
        "actor": { "kind": ev.actor.kind, "name": ev.actor.name, "request_id": ev.actor.request_id },
        "data": ev.data(),
        "changes": ev.changes(),
    })
}

/// The lifecycle sink: a delivery row and its job per matching endpoint,
/// in the save's transaction.
pub fn sink(hooks: Arc<Webhooks>) -> SinkFn {
    Arc::new(move |tx, ev| {
        let hooks = hooks.clone();
        Box::pin(async move {
            let name = ev.name();
            let wanted: Vec<&Endpoint> =
                hooks.endpoints.iter().filter(|e| e.wants(&name)).collect();
            if wanted.is_empty() {
                return Ok(());
            }
            let text = serde_json::to_string(&body(ev))?;
            // An embargoed item's events are written now and sent when the
            // embargo ends (spec v1.2): nothing of it leaves before then.
            let mut delay = Duration::ZERO;
            if ev.source == "content"
                && let Ok(item_id) = ev.object_id.parse::<i64>()
            {
                let held: Option<i64> = sql::HELD_FOR
                    .bind(ev.object_type.as_str())
                    .bind(item_id)
                    .scalar(&mut *tx)
                    .await?;
                if let Some(secs) = held {
                    delay = Duration::from_secs(secs.max(1) as u64);
                }
            }
            for e in wanted {
                let id: i64 = sql::INSERT_DELIVERY
                    .bind(e.name.as_str())
                    .bind(name.as_str())
                    .bind(ev.id.as_str())
                    .bind(text.as_str())
                    .scalar(&mut *tx)
                    .await?;
                Jobs::enqueue_in(
                    tx,
                    KIND,
                    json!({ "delivery": id }),
                    &Enqueue {
                        delay,
                        max_attempts: e.max_attempts,
                    },
                )
                .await?;
            }
            Ok(())
        })
    })
}

/// The delivery job's handler.
pub fn register(handlers: &mut Handlers, hooks: Arc<Webhooks>, db: Db) {
    handlers.register(KIND, move |cx| {
        let (hooks, db) = (hooks.clone(), db.clone());
        async move {
            deliver(
                &hooks,
                &db,
                cx.payload["delivery"].as_i64(),
                cx.attempt,
                cx.max_attempts,
            )
            .await
        }
    });
}

#[derive(sqlx::FromRow)]
struct Pending {
    endpoint: String,
    event: String,
    body: String,
    status: String,
}

async fn deliver(hooks: &Webhooks, db: &Db, id: Option<i64>, attempt: i32, max: i32) -> Result<()> {
    let id = id.context("a webhook job without a delivery id")?;
    let Some(d): Option<Pending> = sql::DELIVERY.bind(id).fetch_optional(db).await? else {
        // Pruned meanwhile.
        return Ok(());
    };
    if d.status != "pending" {
        return Ok(());
    }
    let last = attempt >= max;
    let Some(e) = hooks.endpoint(&d.endpoint) else {
        record(
            db,
            id,
            None,
            Some("the endpoint is no longer in site.toml"),
            true,
        )
        .await?;
        return Ok(());
    };
    let outcome = send(hooks, e, id, &d).await;
    match outcome {
        Ok(status) => {
            sql::DELIVERED
                .bind(id)
                .bind(status as i32)
                .execute(db)
                .await?;
            Ok(())
        }
        Err((status, msg)) => {
            record(db, id, status, Some(&msg), last).await?;
            bail!("webhook `{}`: {msg}", e.name)
        }
    }
}

async fn record(
    db: &Db,
    id: i64,
    status: Option<u16>,
    error: Option<&str>,
    give_up: bool,
) -> Result<()> {
    sql::ATTEMPT_FAILED
        .bind(id)
        .bind(status.map(|s| s as i32))
        .bind(error)
        .bind(give_up)
        .execute(db)
        .await?;
    Ok(())
}

/// One attempt: the status code of a 2xx, or (status, why) of a failure.
async fn send(
    hooks: &Webhooks,
    e: &Endpoint,
    id: i64,
    d: &Pending,
) -> Result<u16, (Option<u16>, String)> {
    let secret = match std::env::var(&e.secret_env) {
        Ok(s) if !s.is_empty() => s,
        _ => {
            return Err((
                None,
                format!(
                    "the environment variable {} (secret_env) is not set",
                    e.secret_env
                ),
            ));
        }
    };
    post_signed(
        &hooks.client,
        &Signed {
            url: &e.url,
            section: "[[webhooks]]",
            timeout: e.timeout,
            secret: &secret,
            content_type: "application/json",
            event: &d.event,
            delivery: &id.to_string(),
        },
        d.body.clone(),
    )
    .await
}

/// One signed request ([`post_signed`]).
pub struct Signed<'a> {
    pub url: &'a reqwest::Url,
    /// The section of site.toml that named the URL, for errors.
    pub section: &'a str,
    pub timeout: Duration,
    pub secret: &'a str,
    pub content_type: &'a str,
    /// The [`EVENT_HEADER`] and [`DELIVERY_HEADER`].
    pub event: &'a str,
    pub delivery: &'a str,
}

/// POST `body`, signed with a fresh timestamp: the status code of a 2xx,
/// or (status, why) of a failure (a redirect is one). `client` is
/// `engine_cdn::outbound_client`'s, which follows no redirects. Shared by
/// the webhooks and the audit log's export.
pub async fn post_signed(
    client: &reqwest::Client,
    r: &Signed<'_>,
    body: String,
) -> Result<u16, (Option<u16>, String)> {
    // Checked again right before sending: where the signature goes.
    engine_cdn::check_outbound_url(r.url, r.section).map_err(|x| (None, x.to_string()))?;
    let now = engine_db::sleep::unix_now();
    let sig = signature::header(r.secret, now, body.as_bytes());
    let resp = client
        .post(r.url.clone())
        .timeout(r.timeout)
        .header(reqwest::header::CONTENT_TYPE, r.content_type)
        .header(SIGNATURE_HEADER, sig)
        .header(EVENT_HEADER, r.event)
        .header(DELIVERY_HEADER, r.delivery)
        .body(body)
        .send()
        .await
        .map_err(|x| {
            (
                None,
                format!("request failed: {}", engine_cdn::request_error(x)),
            )
        })?;
    let status = resp.status();
    if status.is_success() {
        Ok(status.as_u16())
    } else {
        let redirect = if status.is_redirection() {
            " (redirects are not followed)"
        } else {
            ""
        };
        Err((
            Some(status.as_u16()),
            format!("answered {status}{redirect}"),
        ))
    }
}

/// A checked URL and the client for it: an endpoint outside `[[webhooks]]`
/// ([`post_signed`]).
pub struct Outbound {
    pub url: reqwest::Url,
    pub client: reqwest::Client,
    pub timeout: Duration,
}

impl Outbound {
    /// HTTPS only (plain HTTP to this machine), no redirects.
    pub fn new(url: &str, section: &str, timeout: Duration) -> Result<Outbound> {
        let url = reqwest::Url::parse(url).map_err(|e| anyhow::anyhow!("{section} url: {e}"))?;
        engine_cdn::check_outbound_url(&url, section)?;
        Ok(Outbound {
            url,
            client: engine_cdn::outbound_client(timeout)?,
            timeout,
        })
    }
}

/// A row of the delivery log.
#[derive(Debug, Clone, Serialize)]
pub struct Delivery {
    pub id: i64,
    pub endpoint: String,
    pub event: String,
    pub event_id: String,
    pub status: String,
    pub attempts: i32,
    pub last_status: Option<i32>,
    pub last_error: Option<String>,
    pub created_at: String,
    pub last_attempt_at: Option<String>,
    pub delivered_at: Option<String>,
}

#[derive(sqlx::FromRow)]
struct DeliveryRow {
    id: i64,
    endpoint: String,
    event: String,
    event_id: String,
    status: String,
    attempts: i32,
    last_status: Option<i32>,
    last_error: Option<String>,
    created_at: Timestamp,
    last_attempt_at: Option<Timestamp>,
    delivered_at: Option<Timestamp>,
}

/// The newest deliveries (of an endpoint, with a status), and how many
/// match.
pub async fn deliveries(
    db: &Db,
    endpoint: Option<&str>,
    status: Option<&str>,
    limit: i64,
    offset: i64,
) -> Result<(Vec<Delivery>, i64)> {
    let total: i64 = sql::COUNT_DELIVERIES
        .bind(endpoint)
        .bind(status)
        .scalar(db)
        .await?;
    let rows: Vec<DeliveryRow> = sql::DELIVERIES
        .bind(endpoint)
        .bind(status)
        .bind(limit.clamp(1, 500))
        .bind(offset.max(0))
        .fetch_all(db)
        .await?;
    Ok((
        rows.into_iter()
            .map(|r| Delivery {
                id: r.id,
                endpoint: r.endpoint,
                event: r.event,
                event_id: r.event_id,
                status: r.status,
                attempts: r.attempts,
                last_status: r.last_status,
                last_error: r.last_error,
                created_at: r.created_at.iso(),
                last_attempt_at: r.last_attempt_at.map(|t| t.iso()),
                delivered_at: r.delivered_at.map(|t| t.iso()),
            })
            .collect(),
        total,
    ))
}

/// Open the failed deliveries of the dead delivery jobs `job_ids` again,
/// before those jobs are retried (`Jobs::retry_many`): a delivery that
/// gave up is otherwise skipped by its job. Returns how many.
pub async fn reopen(db: &Db, job_ids: &[i64]) -> Result<u64> {
    Ok(sql::REOPEN.bind(job_ids).execute(db).await?)
}

/// Remove deliveries older than `days` (the hourly cleanup job: 30).
pub async fn prune(db: &Db, days: i32) -> Result<u64> {
    Ok(sql::PRUNE.bind(days).execute(db).await?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn event_patterns() {
        assert!(matches("*", "content.article.publish"));
        assert!(matches("content.*", "content.article.publish"));
        assert!(matches("content.article.*", "content.article.update"));
        assert!(matches("*.*.delete", "model.signup.delete"));
        assert!(matches(
            "content.article.publish",
            "content.article.publish"
        ));
        assert!(!matches(
            "content.article.publish",
            "content.article.update"
        ));
        assert!(!matches("model.*", "content.article.update"));
        assert!(!matches("*.*.delete", "content.article.update"));
        assert!(!matches("content.article", "content.article.update"));
        for p in ["content.*", "*", "model.sign_up.create", "*.*.delete"] {
            assert!(valid_pattern(p), "{p}");
        }
        for p in ["", "Content", "a.b.c.d", "content..x", "content.art-icle"] {
            assert!(!valid_pattern(p), "{p}");
        }
    }

    fn table(s: &str) -> Vec<toml::Table> {
        let t: toml::Table = toml::from_str(s).unwrap();
        t["webhooks"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_table().unwrap().clone())
            .collect()
    }

    #[test]
    fn config_is_checked_and_secrets_refused() {
        let ok = Webhooks::from_config(&table(
            "[[webhooks]]\nname = 'crm'\nurl = 'https://hooks.example/in?k=1'\n\
             events = ['content.*']\nsecret_env = 'CRM_SECRET'",
        ))
        .unwrap()
        .unwrap();
        assert_eq!(ok.endpoints[0].max_attempts, 12);
        assert!(Webhooks::from_config(&[]).unwrap().is_none());
        let err = |s: &str| {
            Webhooks::from_config(&table(s))
                .err()
                .map(|e| format!("{e:#}"))
                .unwrap_or_default()
        };
        let e = err(
            "[[webhooks]]\nname = 'a'\nurl = 'https://x.example/'\nsecret_env = 'X'\n\
             secret = 'hunter2'",
        );
        assert!(
            e.contains("secrets never go in site.toml") && !e.contains("hunter2"),
            "{e}"
        );
        assert!(
            err("[[webhooks]]\nname = 'a'\nurl = 'http://x.example/'\nsecret_env = 'X'")
                .contains("https://")
        );
        assert!(
            err("[[webhooks]]\nname = 'a'\nurl = 'http://127.0.0.1:9/'\nsecret_env = 'X'")
                .is_empty()
        );
        assert!(
            err("[[webhooks]]\nname = 'A b'\nurl = 'https://x.example/'\nsecret_env = 'X'")
                .contains("name")
        );
        assert!(
            err(
                "[[webhooks]]\nname = 'a'\nurl = 'https://x.example/'\nsecret_env = 'X'\n\
                 events = ['Content']"
            )
            .contains("pattern")
        );
        assert!(
            err(
                "[[webhooks]]\nname = 'a'\nurl = 'https://x.example/'\nsecret_env = 'X'\n\
                 [[webhooks]]\nname = 'a'\nurl = 'https://y.example/'\nsecret_env = 'Y'"
            )
            .contains("two endpoints")
        );
    }
}
