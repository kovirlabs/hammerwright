//! Hammerwright's `mail` feature: email through SMTP, written as minijinja
//! templates and delivered by the job queue (`jobs`).
//!
//! [`Mailer::send`] renders a message when it is asked for (so template
//! errors show up at once, in the request that caused them) and queues a
//! `mail.send` job holding the rendered text. A worker hands the job to the
//! SMTP server; a failure is retried with backoff and, after `max_attempts`,
//! the job is `dead` (`engine jobs list --status dead`). On success the
//! job's payload is cleared, so links in messages (password resets) do not
//! stay in the database.
//!
//! Templates are `templates/mail/<name>.txt` (required: blocks `subject` and
//! `body`) and optionally `templates/mail/<name>.html` (the HTML part). A
//! site's file wins over the built-in one with the same name. Templates get
//! the message's data plus `site_name` and `site_url`.
//!
//! `[mail]` in `site.toml`:
//!
//! ```toml
//! [mail]
//! from = "Example <noreply@example.org>"
//! reply_to = "office@example.org"        # optional
//! smtp_url = "smtp://127.0.0.1:1025"     # better: ENGINE_SMTP_URL
//! max_attempts = 8
//! timeout_seconds = 20
//! ```
//!
//! Also: received mail routed to jobs ([`inbound`], `[mail.inbound]`), the
//! provider's signed webhooks ([`web`]), the suppression list every
//! delivery checks first ([`suppress`]) and the deliverability checks of
//! `engine doctor` ([`dns`]).
//!
//! Outgoing mail is signed with the site's own DKIM key when `[mail]
//! dkim_selector` is set and a key is stored ([`dkim`]).
//!
//! SMTP URLs: `smtp://host:25` (no TLS, local relays and test sinks only),
//! `smtp://user:password@host:587?tls=required` (STARTTLS),
//! `smtps://user:password@host:465` (TLS). `ENGINE_SMTP_URL` overrides
//! `smtp_url`, so credentials stay out of the site folder.

pub mod capture;
mod config;
pub mod dkim;
pub mod dns;
pub mod inbound;
#[cfg(feature = "auth")]
mod notifier;
pub mod privacy_part;
pub mod sql;
pub mod suppress;
mod templates;
pub mod testing;
pub mod web;

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use engine_db::Migration;
use engine_jobs::{Enqueue, Handlers, JobContext, Jobs};
use lettre::address::Envelope;
use lettre::message::{Mailbox, MultiPart, SinglePart, header::ContentType};
use lettre::{AsyncSmtpTransport, AsyncTransport, Message, Tokio1Executor};
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;

pub use capture::{Capture, Captured};
pub use config::{InboundConfig, MailConfig, Route, SMTP_URL_ENV, redact_url};
#[cfg(feature = "auth")]
pub use notifier::MailNotifier;
pub use templates::{MailTemplates, Rendered};

/// The `mail` feature's schema: the suppression list and received mail.
pub fn migrations() -> Vec<Migration> {
    vec![Migration::new(
        "mail/0001_mail",
        include_str!("../migrations/postgres/0001_mail.sql"),
    )]
}

/// The job kind that sends one message.
pub const SEND_JOB: &str = "mail.send";

/// What a `mail.send` job carries.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Outgoing {
    pub to: String,
    #[serde(default)]
    pub to_name: String,
    pub subject: String,
    pub text: String,
    #[serde(default)]
    pub html: Option<String>,
    /// Template name, for logs.
    #[serde(default)]
    pub template: String,
}

/// Sends a site's email. Cheap to clone.
#[derive(Clone)]
pub struct Mailer {
    inner: Arc<Inner>,
}

struct Inner {
    jobs: Jobs,
    cfg: MailConfig,
    templates: MailTemplates,
    site_name: String,
    public_url: String,
    /// The SMTP URL, checked at start; the transport (a connection pool,
    /// which needs the async runtime) is made on first use.
    smtp_url: Option<String>,
    transport: std::sync::OnceLock<AsyncSmtpTransport<Tokio1Executor>>,
    from: Option<Mailbox>,
    reply_to: Option<Mailbox>,
    /// `engine dev`: messages are kept here instead of sent.
    capture: std::sync::OnceLock<Capture>,
    /// What `dkim_selector` came to ([`Mailer::set_signing`]).
    signing: std::sync::OnceLock<Signing>,
}

/// How a mailer with `[mail] dkim_selector` signs its messages.
#[derive(Debug)]
pub enum Signing {
    /// With the site's key.
    Key(Box<dkim::Signer>),
    /// Not at all: the site has no key for the selector (its relay may
    /// sign). Whoever sets this has said so to the operator.
    NoKey,
    /// The site has a key that cannot be used (why): its mail waits in
    /// the queue instead of going out unsigned.
    Broken(String),
}

impl Mailer {
    /// `site_dir` holds the site's `templates/mail/` overrides.
    /// `public_url` is the site's address for links (no trailing slash).
    pub fn new(
        jobs: Jobs,
        cfg: MailConfig,
        site_dir: &Path,
        site_name: &str,
        public_url: &str,
    ) -> Result<Self> {
        if let Some(url) = &cfg.smtp_url {
            AsyncSmtpTransport::<Tokio1Executor>::from_url(url)
                .with_context(|| format!("[mail] SMTP URL {}", redact_url(url)))?;
        }
        let smtp_url = cfg.smtp_url.clone();
        let from = cfg
            .from
            .as_deref()
            .map(|f| f.parse::<Mailbox>())
            .transpose()
            .context("[mail] from is not an email address (`Name <address>` or `address`)")?;
        let reply_to = cfg
            .reply_to
            .as_deref()
            .map(|f| f.parse::<Mailbox>())
            .transpose()
            .context("[mail] reply_to is not an email address")?;
        let tdir = site_dir.join("templates");
        let templates = MailTemplates::new(tdir.is_dir().then_some(tdir));
        Ok(Mailer {
            inner: Arc::new(Inner {
                jobs,
                cfg,
                templates,
                site_name: site_name.to_string(),
                public_url: public_url.trim_end_matches('/').to_string(),
                smtp_url,
                transport: std::sync::OnceLock::new(),
                from,
                reply_to,
                capture: std::sync::OnceLock::new(),
                signing: std::sync::OnceLock::new(),
            }),
        })
    }

    /// Whether an SMTP server is configured (otherwise messages are queued
    /// and fail until one is).
    pub fn configured(&self) -> bool {
        self.inner.capture.get().is_some()
            || (self.inner.smtp_url.is_some() && self.inner.from.is_some())
    }

    /// Keep every message this mailer delivers in `capture` instead of
    /// sending it (`engine dev` only; the queue and the templates work as
    /// usual, nothing reaches an SMTP server). Set once; later calls are
    /// ignored.
    #[doc(hidden)]
    pub fn capture_into(&self, capture: Capture) {
        let _ = self.inner.capture.set(capture);
    }

    /// The capture, under `engine dev`.
    pub fn captured(&self) -> Option<&Capture> {
        self.inner.capture.get()
    }

    /// What was found for `[mail] dkim_selector` (the key is in the site's
    /// credentials, which this crate does not read). Until it is said, a
    /// mailer with a selector delivers nothing. Set once; later calls are
    /// ignored.
    pub fn set_signing(&self, signing: Signing) {
        let _ = self.inner.signing.set(signing);
    }

    /// The domain of `[mail] from`, which signs (`d=`).
    pub fn from_domain(&self) -> Option<&str> {
        self.inner.from.as_ref().map(|m| m.email.domain())
    }

    /// The queue messages go through.
    pub fn jobs(&self) -> &Jobs {
        &self.inner.jobs
    }

    pub fn config(&self) -> &MailConfig {
        &self.inner.cfg
    }

    pub fn templates(&self) -> &MailTemplates {
        &self.inner.templates
    }

    /// Render `template` with `data` and queue it for `to`. Returns the job
    /// id.
    pub async fn send(&self, to: &str, to_name: &str, template: &str, data: Json) -> Result<i64> {
        let msg = self.render(to, to_name, template, data)?;
        self.inner
            .jobs
            .enqueue_with(
                SEND_JOB,
                serde_json::to_value(&msg)?,
                Enqueue {
                    max_attempts: self.inner.cfg.max_attempts,
                    ..Default::default()
                },
            )
            .await
    }

    /// [`Mailer::send`] inside the caller's transaction: the message is
    /// queued only if it commits (a replayed form post and its receipt).
    pub async fn send_in(
        &self,
        tx: &mut engine_db::Tx,
        to: &str,
        to_name: &str,
        template: &str,
        data: Json,
    ) -> Result<i64> {
        let msg = self.render(to, to_name, template, data)?;
        Jobs::enqueue_in(
            tx,
            SEND_JOB,
            serde_json::to_value(&msg)?,
            &Enqueue {
                max_attempts: self.inner.cfg.max_attempts,
                ..Default::default()
            },
        )
        .await
    }

    /// Render a message without sending it.
    pub fn render(&self, to: &str, to_name: &str, template: &str, data: Json) -> Result<Outgoing> {
        to.parse::<lettre::Address>()
            .with_context(|| format!("`{to}` is not an email address"))?;
        let mut ctx = match data {
            Json::Object(m) => m,
            Json::Null => Default::default(),
            other => anyhow::bail!("mail data must be an object, not {other}"),
        };
        ctx.entry("site_name")
            .or_insert_with(|| Json::String(self.inner.site_name.clone()));
        ctx.entry("site_url")
            .or_insert_with(|| Json::String(self.inner.public_url.clone()));
        ctx.entry("to_name")
            .or_insert_with(|| Json::String(to_name.to_string()));
        let r = self
            .inner
            .templates
            .render(template, minijinja::Value::from_serialize(&ctx))?;
        Ok(Outgoing {
            to: to.to_string(),
            to_name: to_name.to_string(),
            subject: r.subject,
            text: r.text,
            html: r.html,
            template: template.to_string(),
        })
    }

    /// Add the `mail.send` handler.
    pub fn register(&self, handlers: &mut Handlers) {
        let me = self.clone();
        handlers.register(SEND_JOB, move |ctx: JobContext| {
            let me = me.clone();
            async move { me.deliver(&ctx).await }
        });
    }

    async fn deliver(&self, ctx: &JobContext) -> Result<()> {
        let out: Outgoing =
            serde_json::from_value(ctx.payload.clone()).context("bad mail.send payload")?;
        // The suppression list first: a hard bounce or a complaint means
        // this address is never mailed again (until an admin clears it).
        if let Some(reason) = suppress::check(self.inner.jobs.db(), &out.to).await? {
            println!(
                "Mail not sent: {} is on the suppression list ({reason}); \"{}\" dropped",
                out.to, out.subject
            );
            ctx.scrub_payload_on_success();
            return Ok(());
        }
        if let Some(c) = self.inner.capture.get() {
            let fallback: Mailbox = "Hammerwright dev <dev@localhost>".parse()?;
            let from = self.inner.from.clone().unwrap_or(fallback);
            let (_, raw) = self.wire(&out, &from)?;
            let headers = capture::headers_of(&raw);
            let at = headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("date"))
                .map(|(_, v)| v.clone())
                .unwrap_or_default();
            let id = c.push(Captured {
                id: 0,
                at,
                template: out.template.clone(),
                subject: out.subject.clone(),
                from: from.to_string(),
                to: if out.to_name.trim().is_empty() {
                    out.to.clone()
                } else {
                    format!("{} <{}>", out.to_name, out.to)
                },
                reply_to: self.inner.reply_to.as_ref().map(ToString::to_string),
                headers,
                text: out.text.clone(),
                html: out.html.clone(),
            });
            println!(
                "Mail captured (not sent): \"{}\" to {} (/_engine/dev/mail/{id})",
                out.subject, out.to
            );
            ctx.scrub_payload_on_success();
            return Ok(());
        }
        let (Some(url), Some(from)) = (&self.inner.smtp_url, &self.inner.from) else {
            anyhow::bail!(
                "no SMTP server configured: set {SMTP_URL_ENV} (or [mail] smtp_url) and [mail] from"
            );
        };
        let timeout = self.inner.cfg.timeout_seconds;
        let transport = match self.inner.transport.get() {
            Some(t) => t,
            None => {
                let t = AsyncSmtpTransport::<Tokio1Executor>::from_url(url)
                    .with_context(|| format!("SMTP URL {}", redact_url(url)))?
                    .timeout(Some(Duration::from_secs_f64(timeout)))
                    .build();
                let _ = self.inner.transport.set(t);
                self.inner.transport.get().expect("just set")
            }
        };
        let (envelope, raw) = self.wire(&out, from)?;
        transport
            .send_raw(&envelope, &raw)
            .await
            .map_err(|e| anyhow::anyhow!("SMTP: {e}"))?;
        // The body may hold a live link; don't keep it once delivered.
        ctx.scrub_payload_on_success();
        Ok(())
    }

    /// The envelope and the very bytes that go to the relay: formatted,
    /// then signed, then left alone.
    fn wire(&self, out: &Outgoing, from: &Mailbox) -> Result<(Envelope, Vec<u8>)> {
        let msg = self.message(out, from)?;
        let raw = msg.formatted();
        let raw = match (&self.inner.cfg.dkim_selector, self.inner.signing.get()) {
            (None, _) | (Some(_), Some(Signing::NoKey)) => raw,
            (Some(_), Some(Signing::Key(s))) => s.sign(&raw).context("DKIM")?,
            (Some(_), Some(Signing::Broken(why))) => {
                anyhow::bail!("not sent: the site's DKIM key cannot be used: {why}")
            }
            (Some(_), None) => anyhow::bail!(
                "not sent: [mail] dkim_selector is set, but this mailer was not told the key \
                 (Mailer::set_signing)"
            ),
        };
        Ok((msg.envelope().clone(), raw))
    }

    /// The message before it is signed.
    fn message(&self, out: &Outgoing, from: &Mailbox) -> Result<Message> {
        let to_addr: lettre::Address = out.to.parse().context("bad recipient")?;
        let to = Mailbox::new(
            (!out.to_name.trim().is_empty()).then(|| out.to_name.clone()),
            to_addr,
        );
        let mut b = Message::builder()
            .from(from.clone())
            .to(to)
            .subject(out.subject.clone());
        if let Some(r) = &self.inner.reply_to {
            b = b.reply_to(r.clone());
        }
        let text = SinglePart::builder()
            .header(ContentType::TEXT_PLAIN)
            .body(out.text.clone());
        Ok(match &out.html {
            Some(html) => b.multipart(
                MultiPart::alternative().singlepart(text).singlepart(
                    SinglePart::builder()
                        .header(ContentType::TEXT_HTML)
                        .body(html.clone()),
                ),
            )?,
            None => b.singlepart(text)?,
        })
    }
}
