//! Single sign-on with SAML 2.0 identity providers (`saml` feature).
//!
//! ```toml
//! [[auth.saml]]
//! name = "campus"                      # [a-z][a-z0-9_]*, in URLs
//! label = "Campus account"             # "Sign in with Campus account"
//! entity_id = "https://idp.example.edu/idp/shibboleth"
//! sso_url = "https://idp.example.edu/idp/profile/SAML2/Redirect/SSO"
//! certificates = ["""
//! -----BEGIN CERTIFICATE-----
//! ...
//! -----END CERTIFICATE-----
//! """]                                 # two while the provider changes its key
//! create_accounts = false
//! email_attribute = "urn:oid:0.9.2342.19200300.100.1.3"     # mail, the default
//! name_attribute = "urn:oid:2.16.840.1.113730.3.1.241"      # displayName, the default
//! ```
//!
//! The site is a service provider that starts every sign-in itself: the
//! request goes out in a redirect, the answer comes back in a form post. The
//! settings are always compiled, so `[auth]` can refuse providers in a build
//! without the feature; the protocol is compiled with `saml` only:
//!
//! * [`xml`]: a small, strict XML tree and its canonical form;
//! * [`cert`], [`signature`]: whose signature counts, and what it covers;
//! * [`response`]: what the signed assertion must say;
//! * `attempts`: sign-ins in progress and used assertions, in the database;
//! * [`web`]: the routes, and how the answer finds the browser that asked.
//!
//! What an identity may do to accounts is [`crate::sso`]'s, the same as for
//! OpenID Connect. See DECISIONS.md, "SAML sign-in".

use serde::Deserialize;

#[cfg(feature = "saml")]
mod attempts;
#[cfg(feature = "saml")]
pub mod cert;
#[cfg(feature = "saml")]
pub mod response;
#[cfg(feature = "saml")]
pub mod signature;
#[cfg(feature = "saml")]
pub mod sql;
#[cfg(all(feature = "saml", any(test, feature = "softkey")))]
pub mod testidp;
#[cfg(all(test, feature = "saml"))]
mod tests;
#[cfg(feature = "saml")]
pub mod web;
#[cfg(feature = "saml")]
pub mod xml;

#[cfg(feature = "saml")]
pub use attempts::{Accepted, Pending, Started};
#[cfg(feature = "saml")]
pub use web::router;

/// The most certificates of one provider: each may be tried for a response.
const MAX_CERTIFICATES: usize = 8;

/// One `[[auth.saml]]` provider.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderConfig {
    /// Short name, in URLs (`/account/saml/<name>/...`).
    pub name: String,
    /// Shown on buttons: "Sign in with <label>".
    pub label: String,
    /// The identity provider's entity id, exactly as in its metadata.
    pub entity_id: String,
    /// Its single sign-on address for the HTTP-Redirect binding.
    pub sso_url: String,
    /// Its signing certificates: PEM, or the base64 its metadata has. More
    /// than one while it changes its key.
    pub certificates: Vec<String>,
    /// Make an account for an identity nobody has linked yet. Off unless
    /// set, whatever `[auth] registration` says: SAML has no word for "this
    /// address was checked", so this is where the site says it trusts the
    /// provider's addresses.
    #[serde(default)]
    pub create_accounts: bool,
    /// The `Name` of the attribute with the email address.
    #[serde(default = "mail")]
    pub email_attribute: String,
    /// The `Name` of the attribute with the display name.
    #[serde(default = "display_name")]
    pub name_attribute: String,
    /// `certificates`, read by [`check_providers`].
    #[cfg(feature = "saml")]
    #[serde(skip)]
    pub keys: Vec<cert::Key>,
}

fn mail() -> String {
    "urn:oid:0.9.2342.19200300.100.1.3".into()
}

fn display_name() -> String {
    "urn:oid:2.16.840.1.113730.3.1.241".into()
}

/// The issuer an identity of the provider `entity_id` is stored with. The
/// prefix keeps it apart from an OpenID Connect issuer of the same name,
/// whose subjects are other people's.
pub fn identity_issuer(entity_id: &str) -> String {
    format!("saml:{entity_id}")
}

impl ProviderConfig {
    pub fn identity_issuer(&self) -> String {
        identity_issuer(&self.entity_id)
    }
}

/// Check `[[auth.saml]]` and read the certificates.
pub fn check_providers(providers: &mut [ProviderConfig]) -> anyhow::Result<()> {
    if !providers.is_empty() && !cfg!(feature = "saml") {
        anyhow::bail!(
            "[[auth.saml]] needs the `saml` feature, which is not in this build (rebuild with \
             `--features saml`)"
        );
    }
    let mut names = std::collections::BTreeSet::new();
    let mut entities = std::collections::BTreeSet::new();
    for p in providers.iter_mut() {
        let at = format!("[[auth.saml]] `{}`", p.name);
        crate::oidc::check_naming(&at, &p.name, &p.label)?;
        if !names.insert(p.name.clone()) {
            anyhow::bail!("{at}: two providers have this name");
        }
        let id = &p.entity_id;
        if id.is_empty()
            || id.chars().count() > 1024
            || id.chars().any(|c| c.is_whitespace() || c.is_control())
        {
            anyhow::bail!("{at}: entity_id must be 1-1024 characters without spaces");
        }
        if !entities.insert(id.clone()) {
            anyhow::bail!("{at}: two providers have the same entity_id");
        }
        if let Err(e) = crate::oidc::endpoint_host(&p.sso_url) {
            anyhow::bail!(
                "{at}: sso_url must be an https:// URL (plain http:// only for this machine: \
                 localhost, 127.0.0.0/8, ::1): {e}"
            );
        }
        // It goes into a header, and gets a query.
        if !p.sso_url.bytes().all(|b| b.is_ascii_graphic()) || p.sso_url.contains('#') {
            anyhow::bail!("{at}: sso_url must be plain ASCII without a fragment");
        }
        for (key, v) in [
            ("email_attribute", &p.email_attribute),
            ("name_attribute", &p.name_attribute),
        ] {
            if v.is_empty() || v.len() > 255 || v.chars().any(char::is_control) {
                anyhow::bail!("{at}: {key} must be 1-255 characters");
            }
        }
        if p.certificates.is_empty() || p.certificates.len() > MAX_CERTIFICATES {
            anyhow::bail!(
                "{at}: certificates must list 1-{MAX_CERTIFICATES} signing certificates of the \
                 provider"
            );
        }
        #[cfg(feature = "saml")]
        {
            p.keys = Vec::with_capacity(p.certificates.len());
            for (n, c) in p.certificates.iter().enumerate() {
                match cert::Key::from_certificate(c) {
                    Ok(k) => p.keys.push(k),
                    Err(e) => anyhow::bail!("{at}: certificate {}: {e}", n + 1),
                }
            }
        }
        if p.create_accounts && !cfg!(feature = "roles") {
            anyhow::bail!(
                "{at}: create_accounts needs the `roles` feature: without roles every account is \
                 an administrator"
            );
        }
    }
    Ok(())
}

impl crate::Auth {
    /// The configured SAML providers (`[[auth.saml]]`).
    pub fn saml_providers(&self) -> &[ProviderConfig] {
        &self.config().saml
    }
}
