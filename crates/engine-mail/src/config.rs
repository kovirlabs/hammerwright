//! `[mail]` in `site.toml`.

use anyhow::{Result, bail};
use serde::Deserialize;

/// Environment variable that overrides `[mail] smtp_url`.
pub const SMTP_URL_ENV: &str = "ENGINE_SMTP_URL";

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MailConfig {
    /// Sender, `Name <address>` or `address`.
    #[serde(default)]
    pub from: Option<String>,
    #[serde(default)]
    pub reply_to: Option<String>,
    /// SMTP server; `ENGINE_SMTP_URL` wins.
    #[serde(default)]
    pub smtp_url: Option<String>,
    /// Delivery attempts before a message's job is dead.
    #[serde(default = "d_attempts")]
    pub max_attempts: i32,
    #[serde(default = "d_timeout")]
    pub timeout_seconds: f64,
    /// DKIM selector: the key published at `<selector>._domainkey.<domain
    /// of from>`, which `engine doctor` checks. With a private key stored
    /// for it (`engine mail dkim-key`), every message is signed
    /// ([`crate::dkim`]); without one, mail goes out unsigned and
    /// start-up and `engine doctor` say so.
    #[serde(default)]
    pub dkim_selector: Option<String>,
    /// Received mail (`[mail.inbound]`).
    #[serde(default)]
    pub inbound: InboundConfig,
}

/// `[mail.inbound]`: where received mail goes.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InboundConfig {
    /// Largest message accepted, in bytes (attachments included).
    #[serde(default = "d_max_bytes")]
    pub max_bytes: usize,
    /// First match wins; mail matching none is stored unrouted.
    #[serde(default)]
    pub routes: Vec<Route>,
}

impl Default for InboundConfig {
    fn default() -> Self {
        InboundConfig {
            max_bytes: d_max_bytes(),
            routes: Vec::new(),
        }
    }
}

/// `[[mail.inbound.routes]]`: mail to `address` becomes a `job` job.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Route {
    /// An address, or a pattern with one `*` (`*@example.org`,
    /// `reply+*@example.org`); case does not matter.
    pub address: String,
    /// The job kind its handler is registered under (`Handlers::register`).
    pub job: String,
}

impl Route {
    /// Whether `recipient` matches.
    pub fn matches(&self, recipient: &str) -> bool {
        let r = recipient.trim().to_ascii_lowercase();
        let p = self.address.trim().to_ascii_lowercase();
        match p.split_once('*') {
            None => r == p,
            Some((pre, post)) => {
                r.len() >= pre.len() + post.len() && r.starts_with(pre) && r.ends_with(post)
            }
        }
    }
}

fn d_max_bytes() -> usize {
    10 * 1024 * 1024
}

fn d_attempts() -> i32 {
    8
}
fn d_timeout() -> f64 {
    20.0
}

impl std::fmt::Debug for MailConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MailConfig")
            .field("from", &self.from)
            .field("reply_to", &self.reply_to)
            .field("smtp_url", &self.smtp_url.as_deref().map(redact_url))
            .field("max_attempts", &self.max_attempts)
            .field("dkim_selector", &self.dkim_selector)
            .field("inbound", &self.inbound)
            .finish()
    }
}

impl Default for MailConfig {
    fn default() -> Self {
        toml::from_str("").expect("defaults")
    }
}

impl MailConfig {
    pub fn from_site(section: Option<&toml::Table>) -> Result<Self> {
        Self::from_parts(section, std::env::var(SMTP_URL_ENV).ok())
    }

    fn from_parts(section: Option<&toml::Table>, env_url: Option<String>) -> Result<Self> {
        let mut cfg: MailConfig = match section {
            Some(t) => t
                .clone()
                .try_into()
                .map_err(|e| anyhow::anyhow!("[mail]: {e}"))?,
            None => MailConfig::default(),
        };
        if let Some(u) = env_url.filter(|u| !u.trim().is_empty()) {
            cfg.smtp_url = Some(u);
        }
        if let Some(u) = &cfg.smtp_url
            && !(u.starts_with("smtp://") || u.starts_with("smtps://"))
        {
            bail!(
                "SMTP URL {} must start with smtp:// or smtps://",
                redact_url(u)
            );
        }
        if !(1..=100).contains(&cfg.max_attempts) {
            bail!("[mail] max_attempts must be between 1 and 100");
        }
        if !(cfg.timeout_seconds.is_finite() && cfg.timeout_seconds > 0.0) {
            bail!("[mail] timeout_seconds must be positive");
        }
        if let Some(sel) = &cfg.dkim_selector {
            if sel.is_empty()
                || sel.len() > 63
                || !sel
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.')
            {
                bail!("[mail] dkim_selector is a DNS label: a-z, 0-9, `-` and `.`");
            }
            if cfg.from.is_none() {
                bail!("[mail] from is required with dkim_selector (its domain signs)");
            }
        }
        if !(1024..=50 * 1024 * 1024).contains(&cfg.inbound.max_bytes) {
            bail!("[mail.inbound] max_bytes must be between 1 KiB and 50 MiB");
        }
        if cfg.inbound.routes.len() > 200 {
            bail!("[mail.inbound] at most 200 routes");
        }
        for r in &cfg.inbound.routes {
            if r.address.matches('*').count() > 1 || !r.address.contains('@') {
                bail!(
                    "[mail.inbound] route address {:?}: an address, or a pattern with one `*`",
                    r.address
                );
            }
            if r.job.trim().is_empty() || r.job == crate::SEND_JOB {
                bail!(
                    "[mail.inbound] route {:?} needs a job kind of its own",
                    r.address
                );
            }
        }
        if cfg.smtp_url.is_some() && cfg.from.is_none() {
            bail!("[mail] from is required when an SMTP server is configured");
        }
        Ok(cfg)
    }
}

/// The URL with any password replaced by `***`.
pub fn redact_url(url: &str) -> String {
    engine_db::config::redact(url)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn routes_match_addresses_and_patterns() {
        let t: toml::Table = toml::from_str(
            "[inbound]\nroutes = [{ address = 'Support@Example.org', job = 'support' }, \
             { address = 'reply+*@example.org', job = 'reply' }]",
        )
        .unwrap();
        let c = MailConfig::from_parts(Some(&t), None).unwrap();
        let r = &c.inbound.routes;
        assert!(r[0].matches("support@example.ORG"));
        assert!(!r[0].matches("support@example.org.evil"));
        assert!(r[1].matches("reply+42@example.org"));
        assert!(!r[1].matches("reply@example.org"));
        for bad in [
            "[inbound]\nroutes = [{ address = '*@*.org', job = 'x' }]",
            "[inbound]\nroutes = [{ address = 'a@b.org', job = 'mail.send' }]",
            "[inbound]\nmax_bytes = 10",
            "dkim_selector = 'bad selector'\nfrom = 'a@b.org'",
            "dkim_selector = 'hw1'",
        ] {
            let t: toml::Table = toml::from_str(bad).unwrap();
            assert!(MailConfig::from_parts(Some(&t), None).is_err(), "{bad}");
        }
    }

    #[test]
    fn env_wins_and_passwords_hide() {
        let t: toml::Table =
            toml::from_str("from = 'a@example.org'\nsmtp_url = 'smtp://h:25'").unwrap();
        let c = MailConfig::from_parts(Some(&t), Some("smtps://u:secret@mx:465".into())).unwrap();
        assert_eq!(c.smtp_url.as_deref(), Some("smtps://u:secret@mx:465"));
        assert!(!format!("{c:?}").contains("secret"));
        let t: toml::Table = toml::from_str("smtp_url = 'smtp://h:25'").unwrap();
        assert!(
            MailConfig::from_parts(Some(&t), None).is_err(),
            "from needed"
        );
        let t: toml::Table = toml::from_str("from = 'a@x.org'\nsmtp_url = 'http://h'").unwrap();
        assert!(MailConfig::from_parts(Some(&t), None).is_err());
        assert!(
            MailConfig::from_parts(None, None)
                .unwrap()
                .smtp_url
                .is_none()
        );
    }
}
