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
//! A federation's members come from its signed metadata instead:
//!
//! ```toml
//! [[auth.saml_federation]]
//! name = "incommon"
//! label = "your university"
//! mdq_url = "https://mdq.example.org"  # or metadata_url, or metadata_file
//! signing_certificates = ["..."]       # the federation's own, pinned
//! entities = ["https://idp.example.edu/idp/shibboleth"]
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
//! * [`metadata`]: the identity providers in a federation's metadata;
//! * [`feeds`]: fetching it as a background job, and the last good copy;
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
pub mod feeds;
#[cfg(feature = "saml")]
pub mod metadata;
#[cfg(all(test, feature = "saml"))]
mod metadata_tests;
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

/// The most allow list entries of one federation, and of its registrars.
const MAX_ALLOWED: usize = 500;

/// `samlSubjectID` attributes (SAML V2.0 Subject Identifier Attributes
/// Profile) and eduPerson's.
pub const PAIRWISE_ID: &str = "urn:oasis:names:tc:SAML:attribute:pairwise-id";
pub const SUBJECT_ID: &str = "urn:oasis:names:tc:SAML:attribute:subject-id";
pub const EPPN: &str = "urn:oid:1.3.6.1.4.1.5923.1.1.1.6";

/// Which of the identifiers a provider sends a person is known by. One, and
/// always the same: with a choice made at each sign-in, a provider that
/// starts to send another would make everyone a stranger.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub enum Subject {
    /// The persistent `NameID`.
    #[serde(rename = "name-id")]
    NameId,
    /// `pairwise-id`: another one for each site.
    #[serde(rename = "pairwise-id")]
    PairwiseId,
    /// `subject-id`: the same at every site.
    #[serde(rename = "subject-id")]
    SubjectId,
    /// `eduPersonPrincipalName`: a provider may give it to someone else
    /// later, so it is never the default.
    #[serde(rename = "eduPersonPrincipalName")]
    Eppn,
}

impl Subject {
    pub fn as_str(self) -> &'static str {
        match self {
            Subject::NameId => "name-id",
            Subject::PairwiseId => "pairwise-id",
            Subject::SubjectId => "subject-id",
            Subject::Eppn => "eduPersonPrincipalName",
        }
    }

    /// The `Name` of its attribute; the `NameID` is none.
    pub fn attribute(self) -> Option<&'static str> {
        match self {
            Subject::NameId => None,
            Subject::PairwiseId => Some(PAIRWISE_ID),
            Subject::SubjectId => Some(SUBJECT_ID),
            Subject::Eppn => Some(EPPN),
        }
    }
}

fn name_id() -> Subject {
    Subject::NameId
}

fn pairwise_id() -> Subject {
    Subject::PairwiseId
}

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
    /// The `Name` of the attribute with the person's groups, for the roles
    /// in `/admin/security/`. Unset: groups are not looked at.
    #[serde(default)]
    pub groups_attribute: Option<String>,
    /// The identifier people are known by.
    #[serde(default = "name_id")]
    pub subject: Subject,
    /// The scopes (`example.edu`) its scoped identifiers may have.
    #[serde(default)]
    pub scopes: Vec<String>,
    /// `certificates`, read by [`check_providers`].
    #[cfg(feature = "saml")]
    #[serde(skip)]
    pub keys: Vec<cert::Key>,
}

/// One `[[auth.saml_federation]]`: identity providers from its metadata.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FederationConfig {
    /// Short name, in URLs like a provider's.
    pub name: String,
    /// Shown on the button: "Sign in with <label>".
    pub label: String,
    /// Where the metadata is: one of a file, the address of the signed
    /// aggregate, and an MDQ service's address.
    #[serde(default)]
    pub metadata_file: Option<std::path::PathBuf>,
    #[serde(default)]
    pub metadata_url: Option<String>,
    #[serde(default)]
    pub mdq_url: Option<String>,
    /// The certificates the metadata is signed with, as the federation
    /// publishes them. More than one while it changes its key.
    pub signing_certificates: Vec<String>,
    /// The identity providers people may use, by entity id...
    #[serde(default)]
    pub entities: Vec<String>,
    /// ...and by who registered them (not with `mdq_url`, which can't list).
    #[serde(default)]
    pub registration_authorities: Vec<String>,
    /// How often the metadata is fetched.
    #[serde(default = "refresh_minutes")]
    pub refresh_minutes: u32,
    /// As a provider's, for people whose address is in a scope of theirs.
    #[serde(default)]
    pub create_accounts: bool,
    #[serde(default = "mail")]
    pub email_attribute: String,
    #[serde(default = "display_name")]
    pub name_attribute: String,
    #[serde(default = "pairwise_id")]
    pub subject: Subject,
    /// `signing_certificates`, read by [`check_federations`].
    #[cfg(feature = "saml")]
    #[serde(skip)]
    pub keys: Vec<cert::Key>,
}

fn refresh_minutes() -> u32 {
    360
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

/// An entity id goes into texts, addresses and a database key.
pub(crate) fn check_entity_id(id: &str) -> Result<(), String> {
    if id.is_empty() || id.len() > 1024 || id.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err("an entity id must be 1-1024 characters without spaces".into());
    }
    Ok(())
}

/// A sign-on address goes into a header, and gets a query.
pub(crate) fn check_sso_url(url: &str) -> Result<(), String> {
    crate::oidc::endpoint_host(url).map_err(|e| {
        format!(
            "must be an https:// URL (plain http:// only for this machine: localhost, \
             127.0.0.0/8, ::1): {e}"
        )
    })?;
    // `;` and `,` would end its place in a Content-Security-Policy.
    let origin = crate::oidc::origin_of(url);
    if !url.bytes().all(|b| b.is_ascii_graphic())
        || url.contains('#')
        || origin.contains([';', ',', '\'', '"'])
    {
        return Err("must be plain ASCII without a fragment".into());
    }
    Ok(())
}

fn check_attributes(at: &str, email: &str, name: &str) -> anyhow::Result<()> {
    for (key, v) in [("email_attribute", email), ("name_attribute", name)] {
        if v.is_empty() || v.len() > 255 || v.chars().any(char::is_control) {
            anyhow::bail!("{at}: {key} must be 1-255 characters");
        }
    }
    Ok(())
}

fn check_creates(at: &str, creates: bool) -> anyhow::Result<()> {
    if creates && !cfg!(feature = "roles") {
        anyhow::bail!(
            "{at}: create_accounts needs the `roles` feature: without roles every account is an \
             administrator"
        );
    }
    Ok(())
}

#[cfg(feature = "saml")]
fn read_keys(at: &str, certificates: &[String]) -> anyhow::Result<Vec<cert::Key>> {
    let mut keys = Vec::with_capacity(certificates.len());
    for (n, c) in certificates.iter().enumerate() {
        match cert::Key::from_certificate(c) {
            Ok(k) => keys.push(k),
            Err(e) => anyhow::bail!("{at}: certificate {}: {e}", n + 1),
        }
    }
    Ok(keys)
}

/// Check `[[auth.saml_federation]]` against the `[[auth.saml]]` providers
/// (checked before) and read the certificates.
pub fn check_federations(
    federations: &mut [FederationConfig],
    providers: &[ProviderConfig],
) -> anyhow::Result<()> {
    if !federations.is_empty() && !cfg!(feature = "saml") {
        anyhow::bail!(
            "[[auth.saml_federation]] needs the `saml` feature, which is not in this build \
             (rebuild with `--features saml`)"
        );
    }
    let mut names: std::collections::BTreeSet<String> =
        providers.iter().map(|p| p.name.clone()).collect();
    for f in federations.iter_mut() {
        let at = format!("[[auth.saml_federation]] `{}`", f.name);
        crate::oidc::check_naming(&at, &f.name, &f.label)?;
        if ["metadata", "acs", "finish", "unlink"].contains(&f.name.as_str()) {
            anyhow::bail!("{at}: this name is taken by one of the engine's own addresses");
        }
        if !names.insert(f.name.clone()) {
            anyhow::bail!("{at}: another federation or [[auth.saml]] provider has this name");
        }
        let urls = [("metadata_url", &f.metadata_url), ("mdq_url", &f.mdq_url)];
        let given = urls.iter().filter(|(_, u)| u.is_some()).count()
            + usize::from(f.metadata_file.is_some());
        if given != 1 {
            anyhow::bail!("{at}: give one of metadata_file, metadata_url and mdq_url");
        }
        for (key, url) in urls {
            if let Some(Err(e)) = url.as_deref().map(check_sso_url) {
                anyhow::bail!("{at}: {key} {e}");
            }
        }
        if f.mdq_url.as_deref().is_some_and(|u| u.contains('?')) {
            anyhow::bail!("{at}: mdq_url must not have a query");
        }
        if f.entities.is_empty() && f.registration_authorities.is_empty() {
            anyhow::bail!(
                "{at}: say whose people may sign in: entities, registration_authorities or both"
            );
        }
        if f.mdq_url.is_some() && !f.registration_authorities.is_empty() {
            anyhow::bail!(
                "{at}: an MDQ service answers for one entity at a time and can't list a \
                 registrar's: with mdq_url, list entities"
            );
        }
        for (key, list) in [
            ("entities", &f.entities),
            ("registration_authorities", &f.registration_authorities),
        ] {
            if list.len() > MAX_ALLOWED {
                anyhow::bail!("{at}: {key} holds at most {MAX_ALLOWED}");
            }
            for id in list {
                check_entity_id(id).map_err(|e| anyhow::anyhow!("{at}: {key}: {e}"))?;
            }
        }
        if !(15..=1440).contains(&f.refresh_minutes) {
            anyhow::bail!("{at}: refresh_minutes must be 15-1440");
        }
        check_attributes(&at, &f.email_attribute, &f.name_attribute)?;
        check_creates(&at, f.create_accounts)?;
        if f.signing_certificates.is_empty() || f.signing_certificates.len() > MAX_CERTIFICATES {
            anyhow::bail!(
                "{at}: signing_certificates must list 1-{MAX_CERTIFICATES} certificates the \
                 federation signs its metadata with"
            );
        }
        #[cfg(feature = "saml")]
        {
            f.keys = read_keys(&at, &f.signing_certificates)?;
        }
    }
    Ok(())
}

/// Check `[auth] saml_certificates`; each becomes its bare base64.
pub fn check_own_certificates(certificates: &mut [String]) -> anyhow::Result<()> {
    if certificates.len() > 4 {
        anyhow::bail!("[auth] saml_certificates holds at most 4");
    }
    #[cfg(feature = "saml")]
    read_keys("[auth] saml_certificates", certificates)?;
    for c in certificates {
        *c = c
            .lines()
            .filter(|l| !l.contains("-----"))
            .flat_map(str::split_whitespace)
            .collect();
    }
    Ok(())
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
        if let Err(e) = check_entity_id(id) {
            anyhow::bail!("{at}: entity_id: {e}");
        }
        if !entities.insert(id.clone()) {
            anyhow::bail!("{at}: two providers have the same entity_id");
        }
        if let Err(e) = check_sso_url(&p.sso_url) {
            anyhow::bail!("{at}: sso_url {e}");
        }
        check_attributes(&at, &p.email_attribute, &p.name_attribute)?;
        crate::oidc::check_groups(&at, "groups_attribute", p.groups_attribute.as_deref())?;
        for s in &mut p.scopes {
            *s = s.to_lowercase();
            if s.is_empty() || s.contains(|c: char| c == '@' || c.is_whitespace()) {
                anyhow::bail!("{at}: a scope is a domain, such as example.edu");
            }
        }
        if p.subject != Subject::NameId && p.scopes.is_empty() {
            anyhow::bail!(
                "{at}: with subject = \"{}\", scopes must list the domains the provider may use",
                p.subject.as_str()
            );
        }
        if p.certificates.is_empty() || p.certificates.len() > MAX_CERTIFICATES {
            anyhow::bail!(
                "{at}: certificates must list 1-{MAX_CERTIFICATES} signing certificates of the \
                 provider"
            );
        }
        #[cfg(feature = "saml")]
        {
            p.keys = read_keys(&at, &p.certificates)?;
        }
        check_creates(&at, p.create_accounts)?;
    }
    Ok(())
}

impl crate::Auth {
    /// The configured SAML providers (`[[auth.saml]]`).
    pub fn saml_providers(&self) -> &[ProviderConfig] {
        &self.config().saml
    }

    /// The configured federations (`[[auth.saml_federation]]`).
    pub fn saml_federations(&self) -> &[FederationConfig] {
        &self.config().saml_federation
    }
}
