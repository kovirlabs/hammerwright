//! What signing in through a provider has in common, whatever the protocol
//! ([`crate::oidc`], [`crate::saml`]): the account rules, and what the
//! visitor sees of them.

mod accounts;
pub mod sql;
pub(crate) mod web;

use serde::{Deserialize, Serialize};

pub use accounts::{LinkOutcome, SignInOutcome, UnlinkOutcome};

/// How long a sign-in at the provider may take.
pub const STATE_MINUTES: i64 = 10;

/// Why a sign-in was started.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Purpose {
    /// Sign in (or make an account).
    Login,
    /// Add the provider to the signed-in account `user_id`.
    Link,
}

impl Purpose {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Purpose::Login => "login",
            Purpose::Link => "link",
        }
    }

    /// From the stored text.
    pub(crate) fn from_stored(s: &str) -> Purpose {
        if s == "link" {
            Purpose::Link
        } else {
            Purpose::Login
        }
    }
}

/// What a provider said about a person, checked by its protocol.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Claims {
    /// With `subject`, the identity. A SAML provider's has a prefix of its
    /// own ([`crate::saml::identity_issuer`]).
    pub issuer: String,
    pub subject: String,
    pub email: Option<String>,
    /// The provider vouches for the address.
    pub email_verified: bool,
    pub name: Option<String>,
    /// The person's groups at the provider; `None` when its settings name no
    /// claim or attribute for them, or it said it left them out.
    #[serde(default)]
    pub groups: Option<Vec<String>>,
}

/// What the account rules need to know of a provider's settings.
#[derive(Debug, Clone, Copy)]
pub struct Provider<'a> {
    /// `oidc` or `saml`; with `name`, the source of its groups.
    pub protocol: &'static str,
    pub name: &'a str,
    pub label: &'a str,
    pub creates_accounts: bool,
}

impl<'a> From<&'a crate::oidc::ProviderConfig> for Provider<'a> {
    fn from(p: &'a crate::oidc::ProviderConfig) -> Self {
        Provider {
            protocol: "oidc",
            name: &p.name,
            label: &p.label,
            creates_accounts: p.creates_accounts(),
        }
    }
}

impl<'a> From<&'a crate::saml::ProviderConfig> for Provider<'a> {
    fn from(p: &'a crate::saml::ProviderConfig) -> Self {
        Provider {
            protocol: "saml",
            name: &p.name,
            label: &p.label,
            creates_accounts: p.create_accounts,
        }
    }
}

impl<'a> From<&'a crate::saml::FederationConfig> for Provider<'a> {
    fn from(f: &'a crate::saml::FederationConfig) -> Self {
        Provider {
            protocol: "saml",
            name: &f.name,
            label: &f.label,
            creates_accounts: f.create_accounts,
        }
    }
}

impl crate::Auth {
    /// The issuers of the providers configured one by one, as identities have them.
    pub(crate) fn configured_issuers(&self) -> Vec<String> {
        let cfg = self.config();
        cfg.oidc
            .iter()
            .map(|p| p.issuer.clone())
            .chain(cfg.saml.iter().map(|p| p.identity_issuer()))
            .collect()
    }
}
