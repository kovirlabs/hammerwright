//! `/.well-known/security.txt` (RFC 9116) for every site.
//!
//! The build writes it into the output, so the engine and any plain web
//! server or CDN serving the output answer it. A site's own
//! `static/.well-known/security.txt` wins: the build leaves it alone.
//!
//! `[security]` in `site.toml` (all optional):
//!
//! ```toml
//! [security]
//! contact = ["mailto:security@example.org", "https://example.org/security/"]
//! policy = "https://example.org/security-policy/"
//! languages = ["en", "es"]
//! ```
//!
//! Without a `contact`, the file names the engine's own private reporting
//! address (GitHub private vulnerability reporting), so a finding in the
//! engine still reaches someone; `engine doctor` reminds the operator to
//! add theirs. `Expires` is midnight UTC of the build day plus
//! [`EXPIRES_DAYS`]: every publish renews it, and builds on the same day
//! write the same bytes.

use serde::{Deserialize, Serialize};

/// Where the engine's own vulnerabilities are reported (see SECURITY.md).
pub const ENGINE_CONTACT: &str =
    "https://github.com/kovirlabs/hammerwright/security/advisories/new";

/// How long a built file stays valid (RFC 9116 asks for less than a year).
pub const EXPIRES_DAYS: i64 = 180;

/// The path of the file in the output.
pub const PATH: &str = ".well-known/security.txt";

/// `[security]`.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// `mailto:`, `https:` or `tel:` addresses, most preferred first.
    #[serde(default)]
    pub contact: Vec<String>,
    /// The site's disclosure policy page.
    #[serde(default)]
    pub policy: Option<String>,
    /// Languages reports may be written in.
    #[serde(default)]
    pub languages: Vec<String>,
}

impl Config {
    /// Problems with the section, for `engine check`/`doctor`.
    pub fn problems(&self) -> Vec<String> {
        let mut out = Vec::new();
        for c in &self.contact {
            if !(c.starts_with("mailto:") || c.starts_with("https://") || c.starts_with("tel:")) {
                out.push(format!(
                    "[security] contact `{c}` must start with mailto:, https:// or tel:"
                ));
            }
        }
        if let Some(p) = &self.policy
            && !p.starts_with("https://")
        {
            out.push(format!(
                "[security] policy `{p}` must be an https:// address"
            ));
        }
        out
    }
}

/// Strip anything that could start a new field (a line break).
fn one_line(s: &str) -> String {
    s.chars().filter(|c| !c.is_control()).collect()
}

/// The file's text for a site at `base_url` built at `now`.
pub fn render(cfg: &Config, base_url: &str, now: jiff::Timestamp) -> String {
    let mut out = String::new();
    let contacts: Vec<&str> = if cfg.contact.is_empty() {
        out.push_str(
            "# This site runs Hammerwright. Its operator has not named a security\n\
             # contact yet; problems in the engine itself go to the address below.\n",
        );
        vec![ENGINE_CONTACT]
    } else {
        cfg.contact.iter().map(String::as_str).collect()
    };
    for c in contacts {
        out.push_str(&format!("Contact: {}\n", one_line(c)));
    }
    // Whole days (midnight UTC): two builds on the same day write the same
    // bytes, so a rebuild changes nothing and caches keep their validators.
    let day = now.as_second() - now.as_second().rem_euclid(86_400);
    let expires = jiff::Timestamp::from_second(day + EXPIRES_DAYS * 86_400).unwrap_or(now);
    out.push_str(&format!(
        "Expires: {}\n",
        expires.strftime("%Y-%m-%dT%H:%M:%SZ")
    ));
    if let Some(p) = &cfg.policy {
        out.push_str(&format!("Policy: {}\n", one_line(p)));
    }
    if !cfg.languages.is_empty() {
        let langs: Vec<String> = cfg.languages.iter().map(|l| one_line(l)).collect();
        out.push_str(&format!("Preferred-Languages: {}\n", langs.join(", ")));
    }
    let base = base_url.trim_end_matches('/');
    if base.starts_with("https://") {
        out.push_str(&format!("Canonical: {}/{PATH}\n", one_line(base)));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at() -> jiff::Timestamp {
        "2026-12-06T12:00:00Z".parse().unwrap()
    }

    #[test]
    fn default_names_the_engine_contact_and_expires() {
        let t = render(&Config::default(), "https://example.org/", at());
        assert!(t.contains(&format!("Contact: {ENGINE_CONTACT}\n")), "{t}");
        assert!(t.contains("Expires: 2027-06-04T00:00:00Z\n"), "{t}");
        assert!(t.contains("Canonical: https://example.org/.well-known/security.txt\n"));
    }

    #[test]
    fn site_contacts_replace_the_default_and_cannot_inject_fields() {
        let cfg = Config {
            contact: vec!["mailto:sec@example.org\nContact: https://evil".into()],
            policy: Some("https://example.org/policy/".into()),
            languages: vec!["en".into(), "pl".into()],
        };
        let t = render(&cfg, "http://localhost:3000", at());
        assert!(!t.contains(ENGINE_CONTACT));
        assert_eq!(
            t.matches("Contact:").count(),
            2,
            "one line, no new field: {t}"
        );
        assert!(t.starts_with("Contact: mailto:sec@example.orgContact: https://evil\n"));
        assert!(t.contains("Policy: https://example.org/policy/\n"));
        assert!(t.contains("Preferred-Languages: en, pl\n"));
        assert!(!t.contains("Canonical:"), "only for https sites");
    }

    #[test]
    fn problems_are_named() {
        let cfg = Config {
            contact: vec!["security@example.org".into()],
            policy: Some("http://x".into()),
            languages: vec![],
        };
        assert_eq!(cfg.problems().len(), 2);
    }
}
