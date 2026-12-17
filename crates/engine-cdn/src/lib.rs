//! Purge by tag (`[cache.cdn] purge`; DECISIONS.md, "Surrogate keys and
//! purge by tag").
//!
//! After a publish batch, `engine serve` turns the batch's tags into purge
//! keys ([`engine_core::cdn::CdnConfig::purge_keys`]) and queues them with
//! [`enqueue`]: one job of kind [`KIND`] in the PostgreSQL job queue, which
//! later batches merge into while it waits ([`engine_jobs::Jobs::enqueue_merged`]).
//! Publishing never waits for the CDN: a queued insert is all it costs, and
//! a CDN that is down only makes the job retry with the queue's backoff.
//! The job's handler ([`register`]) sends the keys to a [`CdnPurger`] in
//! requests of at most [`CdnPurger::max_keys`] keys, at most one request per
//! [`CdnPurger::interval`] (the rate limit, for all jobs of the process).
//!
//! Purgers are provider-neutral: [`WebhookPurger`] sends `{"tags": [...]}`
//! to a URL of the site's choosing (a provider's API behind a small relay,
//! or the provider itself where its API takes that shape), and
//! [`RecordingPurger`] keeps the calls for tests. A provider adapter is one
//! more [`CdnPurger`]: a `purge` that makes the provider's request (its
//! URL, its body, a token from the environment) and `max_keys` set to the
//! provider's limit; [`from_config`] is where it is chosen. None ships:
//! this crate makes no call to any provider.

use std::collections::BTreeSet;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use engine_core::cdn::{CdnConfig, PurgeKind, WebhookConfig};
use engine_jobs::{Enqueue, Handlers, Jobs};
use serde_json::json;

/// The job kind of a purge.
pub const KIND: &str = "engine.cdn_purge";

/// Attempts of one purge job before it is `dead` (with the queue's
/// backoff, about a day of retries at the default settings).
const MAX_ATTEMPTS: i32 = 12;

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Purges a CDN's copies by surrogate key.
pub trait CdnPurger: Send + Sync {
    /// For messages (`webhook`).
    fn name(&self) -> &str;
    /// Keys per request at most.
    fn max_keys(&self) -> usize;
    /// Least time between two requests.
    fn interval(&self) -> Duration;
    /// Purge every copy that carries any of `keys` (at most
    /// [`Self::max_keys`]). An error fails the job's attempt; it is retried.
    fn purge<'a>(&'a self, keys: &'a [String]) -> BoxFuture<'a, Result<()>>;
}

/// The site's purger, from `[cache.cdn]` (`None`: `purge = "none"`).
pub fn from_config(cfg: &CdnConfig) -> Result<Option<Arc<dyn CdnPurger>>> {
    if !cfg.enabled {
        return Ok(None);
    }
    Ok(match cfg.purge {
        PurgeKind::None => None,
        PurgeKind::Webhook => {
            let w = cfg
                .webhook()
                .map_err(anyhow::Error::msg)?
                .context("[cache.cdn] purge = \"webhook\" needs [cache.cdn.webhook]")?;
            Some(Arc::new(WebhookPurger::new(&w)?))
        }
    })
}

/// How long a queued purge waits for more keys: the purger's interval
/// (`[cache.cdn.webhook] interval_ms`).
pub fn window(cfg: &CdnConfig) -> Duration {
    match cfg.webhook() {
        Ok(Some(w)) => Duration::from_millis(w.interval_ms),
        _ => Duration::ZERO,
    }
}

/// Queue a purge of `keys` (a no-op for none). The job runs after
/// [`window`], so the keys of the batches published meanwhile go in the
/// same requests.
pub async fn enqueue(jobs: &Jobs, cfg: &CdnConfig, keys: &[String]) -> Result<Option<i64>> {
    if keys.is_empty() {
        return Ok(None);
    }
    let all = format!("{}{}", cfg.key_prefix, engine_core::cdn::ALL);
    let id = jobs
        .enqueue_merged(
            KIND,
            "keys",
            keys,
            json!({ "all": all }),
            Enqueue {
                delay: window(cfg),
                max_attempts: MAX_ATTEMPTS,
            },
        )
        .await?;
    Ok(Some(id))
}

/// The site's purger and when this process last sent it a request: every
/// purge of the process (the publish job's and the Site maintenance
/// page's, D039) goes through one, so the purger's interval holds across
/// them. Cheap to clone.
#[derive(Clone)]
pub struct Purge {
    purger: Arc<dyn CdnPurger>,
    last: Arc<tokio::sync::Mutex<Option<Instant>>>,
}

impl Purge {
    pub fn new(purger: Arc<dyn CdnPurger>) -> Self {
        Purge {
            purger,
            last: Arc::default(),
        }
    }

    /// [`purge_in_batches`] with this process's pacing.
    pub async fn keys(&self, keys: Vec<String>, all: Option<&str>) -> Result<()> {
        purge_in_batches(&*self.purger, &self.last, keys, all).await
    }
}

/// Register the purge job's handler.
pub fn register(handlers: &mut Handlers, purge: Purge) {
    handlers.register(KIND, move |ctx| {
        let purge = purge.clone();
        async move {
            let keys: Vec<String> = serde_json::from_value(ctx.payload["keys"].clone())
                .context("a purge job's `keys`")?;
            let all = ctx.payload["all"].as_str().map(str::to_string);
            purge.keys(keys, all.as_deref()).await
        }
    });
}

/// Send `keys` in requests of at most `max_keys`, spaced by the purger's
/// interval (`last`: when the previous request of this process went out).
/// A set that names the whole site (`all`), or more keys than
/// [`engine_core::cdn::MAX_PURGE`], is one request for `all`.
pub async fn purge_in_batches(
    purger: &dyn CdnPurger,
    last: &tokio::sync::Mutex<Option<Instant>>,
    keys: Vec<String>,
    all: Option<&str>,
) -> Result<()> {
    let mut keys: Vec<String> = keys
        .into_iter()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    if let Some(all) = all
        && (keys.iter().any(|k| k == all) || keys.len() > engine_core::cdn::MAX_PURGE)
    {
        keys = vec![all.to_string()];
    }
    for chunk in keys.chunks(purger.max_keys().max(1)) {
        let mut last = last.lock().await;
        if let Some(t) = *last {
            let wait = purger.interval().saturating_sub(t.elapsed());
            if !wait.is_zero() {
                tokio::time::sleep(wait).await;
            }
        }
        let sent = purger.purge(chunk).await;
        *last = Some(Instant::now());
        sent.with_context(|| {
            format!(
                "purging {} key(s) at the CDN ({})",
                chunk.len(),
                purger.name()
            )
        })?;
    }
    Ok(())
}

/// `purge = "webhook"`: one HTTP request per batch of keys, body
/// `{"tags": ["c:article", ...]}` (`Content-Type: application/json`), the
/// token from the environment in the configured header. Any 2xx is
/// success; anything else (and a redirect: never followed) fails the
/// attempt. The token is only ever sent over HTTPS, or plain HTTP to this
/// machine.
pub struct WebhookPurger {
    client: reqwest::Client,
    url: reqwest::Url,
    method: reqwest::Method,
    header: Option<(reqwest::header::HeaderName, reqwest::header::HeaderValue)>,
    /// The token's variable when it was named but unset (each attempt
    /// fails, saying so).
    missing_token: Option<String>,
    max_keys: usize,
    interval: Duration,
}

impl WebhookPurger {
    pub fn new(w: &WebhookConfig) -> Result<Self> {
        let url = reqwest::Url::parse(&w.url).context("[cache.cdn.webhook] url")?;
        check_url(&url)?;
        let method = reqwest::Method::from_bytes(w.method.as_bytes())
            .context("[cache.cdn.webhook] method")?;
        let (mut header, mut missing_token) = (None, None);
        if let Some(var) = &w.token_env {
            match std::env::var(var) {
                Ok(t) if !t.is_empty() => {
                    let value = if w.scheme.is_empty() {
                        t
                    } else {
                        format!("{} {t}", w.scheme)
                    };
                    let mut v = reqwest::header::HeaderValue::from_str(&value).map_err(|_| {
                        anyhow::anyhow!("{var} holds characters a header cannot carry")
                    })?;
                    v.set_sensitive(true);
                    let name = reqwest::header::HeaderName::from_bytes(w.header.as_bytes())
                        .context("[cache.cdn.webhook] header")?;
                    header = Some((name, v));
                }
                _ => missing_token = Some(var.clone()),
            }
        }
        let client = outbound_client(Duration::from_secs(w.timeout_seconds))?;
        Ok(WebhookPurger {
            client,
            url,
            method,
            header,
            missing_token,
            max_keys: w.max_keys,
            interval: Duration::from_millis(w.interval_ms),
        })
    }
}

fn check_url(url: &reqwest::Url) -> Result<()> {
    check_outbound_url(url, "[cache.cdn.webhook]")
}

/// Where the engine may send a secret (a token, a signature): HTTPS
/// anywhere, plain HTTP only to this machine, no user info in the URL.
/// `section` names the setting in the error. Shared with the outbound
/// webhooks (`engine-webhooks`).
pub fn check_outbound_url(url: &reqwest::Url, section: &str) -> Result<()> {
    if !url.username().is_empty() || url.password().is_some() {
        bail!("{section} url must not contain a user name or password");
    }
    let host = url.host_str().unwrap_or("");
    let loopback = host.eq_ignore_ascii_case("localhost")
        || host
            .trim_start_matches('[')
            .trim_end_matches(']')
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback());
    match url.scheme() {
        "https" if !host.is_empty() => Ok(()),
        "http" if loopback => Ok(()),
        _ => {
            bail!("{section} url must use https:// (plain http:// only to this machine)")
        }
    }
}

/// The HTTP client for requests that carry a secret: redirects are never
/// followed (a redirect would take the secret elsewhere), a timeout.
pub fn outbound_client(timeout: Duration) -> Result<reqwest::Client> {
    Ok(reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(timeout)
        .user_agent(concat!("hammerwright/", env!("CARGO_PKG_VERSION")))
        .build()?)
}

/// The text of a failed request without its URL: some endpoints carry a
/// secret in the query string, and this text reaches job logs and pages.
pub fn request_error(e: reqwest::Error) -> String {
    e.without_url().to_string()
}

impl CdnPurger for WebhookPurger {
    fn name(&self) -> &str {
        "webhook"
    }

    fn max_keys(&self) -> usize {
        self.max_keys
    }

    fn interval(&self) -> Duration {
        self.interval
    }

    fn purge<'a>(&'a self, keys: &'a [String]) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            if let Some(var) = &self.missing_token {
                bail!("the environment variable {var} (token_env) is not set");
            }
            // Checked again right before sending (the last line of defence
            // for where the token goes).
            check_url(&self.url)?;
            let body = serde_json::to_vec(&json!({ "tags": keys }))?;
            let mut req = self
                .client
                .request(self.method.clone(), self.url.clone())
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .body(body);
            if let Some((name, value)) = &self.header {
                req = req.header(name.clone(), value.clone());
            }
            let resp = req.send().await.map_err(|e| {
                // Without the URL: some webhooks carry their secret in the
                // query string, and this error reaches the job log.
                anyhow::anyhow!("webhook request failed: {}", request_error(e))
            })?;
            let status = resp.status();
            if !status.is_success() {
                bail!("webhook answered {status}");
            }
            Ok(())
        })
    }
}

/// A purger that keeps every call (for tests): optionally failing the
/// first `fail` of them.
#[derive(Default)]
pub struct RecordingPurger {
    calls: Mutex<Vec<Vec<String>>>,
    fail: Mutex<usize>,
    max_keys: usize,
    interval: Duration,
}

impl RecordingPurger {
    pub fn new(max_keys: usize, interval: Duration) -> Self {
        RecordingPurger {
            max_keys,
            interval,
            ..Default::default()
        }
    }

    /// Fail the next `n` calls.
    pub fn fail_next(&self, n: usize) {
        *self.fail.lock().unwrap_or_else(|p| p.into_inner()) = n;
    }

    /// The keys of each successful call, in order.
    pub fn calls(&self) -> Vec<Vec<String>> {
        self.calls.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }
}

impl CdnPurger for RecordingPurger {
    fn name(&self) -> &str {
        "recording"
    }

    fn max_keys(&self) -> usize {
        self.max_keys.max(1)
    }

    fn interval(&self) -> Duration {
        self.interval
    }

    fn purge<'a>(&'a self, keys: &'a [String]) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            {
                let mut fail = self.fail.lock().unwrap_or_else(|p| p.into_inner());
                if *fail > 0 {
                    *fail -= 1;
                    bail!("the recording purger was told to fail");
                }
            }
            self.calls
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .push(keys.to_vec());
            Ok(())
        })
    }
}
