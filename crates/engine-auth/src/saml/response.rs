//! What a provider's `Response` must say to sign someone in.
//!
//! The response around the assertion is not signed (or its signature is not
//! looked at), so what it says is only checked for contradictions and for a
//! better message. Everything a sign-in relies on is read from the
//! assertion [`super::signature::verified`] returns.

use engine_db::Timestamp;

use super::cert::Key;
use super::signature::{DS, verified};
use super::xml::{Doc, Node};
use super::{EPPN, PAIRWISE_ID, SUBJECT_ID, Subject};
use crate::sso::Claims;

pub const SAML: &str = "urn:oasis:names:tc:SAML:2.0:assertion";
pub const SAMLP: &str = "urn:oasis:names:tc:SAML:2.0:protocol";
pub const PERSISTENT: &str = "urn:oasis:names:tc:SAML:2.0:nameid-format:persistent";
const ENTITY: &str = "urn:oasis:names:tc:SAML:2.0:nameid-format:entity";
const BEARER: &str = "urn:oasis:names:tc:SAML:2.0:cm:bearer";
const SUCCESS: &str = "urn:oasis:names:tc:SAML:2.0:status:Success";

/// How far the provider's clock may be off.
pub const SKEW_SECONDS: i64 = 60;

/// Why a response was refused: what the visitor is told, and the detail for
/// the log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refused {
    pub why: Why,
    pub detail: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Why {
    /// It can't be trusted, or is not for this site, or not for now.
    Invalid,
    /// It answers no request of this site (sign-in started at the provider).
    NotAsked,
    /// The assertion, or the name in it, is encrypted.
    Encrypted,
    /// The person has no lasting identifier in it.
    NoPersistentId,
    /// The provider says it did not sign the person in.
    ProviderFailed,
}

impl From<String> for Refused {
    fn from(detail: String) -> Self {
        Refused {
            why: Why::Invalid,
            detail,
        }
    }
}

impl From<&str> for Refused {
    fn from(detail: &str) -> Self {
        detail.to_string().into()
    }
}

fn refuse(why: Why, detail: impl Into<String>) -> Refused {
    Refused {
        why,
        detail: detail.into(),
    }
}

/// What the response must say.
#[derive(Debug, Clone, Copy)]
pub struct Expect<'a> {
    /// The provider's entity id.
    pub idp: &'a str,
    pub keys: &'a [Key],
    /// Which of its identifiers the person is known by.
    pub subject: Subject,
    /// The scopes the provider may use, in lower case.
    pub scopes: &'a [String],
    /// Its addresses count only in those scopes: a federation's member
    /// vouches for its own people.
    pub scoped_email: bool,
    /// The site's entity id.
    pub sp: &'a str,
    /// Where the site takes responses.
    pub acs: &'a str,
    pub email_attribute: &'a str,
    pub name_attribute: &'a str,
    pub groups_attribute: Option<&'a str>,
    pub now: Timestamp,
    /// How long after its request an answer is taken.
    pub request_minutes: i64,
}

/// A response that holds. It still has to answer a request in progress,
/// once.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Verified {
    /// `issuer` is the provider's entity id.
    pub claims: Claims,
    /// The request it answers.
    pub request_id: String,
    pub assertion_id: String,
    /// When it stops holding, clock allowance included.
    pub until: Timestamp,
}

/// The `Issuer` a response claims, to choose the provider whose keys it is
/// checked with. Not to be trusted for anything else.
pub fn claimed_issuer(doc: &Doc) -> Option<String> {
    let at = |n| doc.child(n, SAML, "Issuer").ok();
    let issuer =
        at(Doc::ROOT).or_else(|| doc.child(Doc::ROOT, SAML, "Assertion").ok().and_then(at))?;
    doc.value(issuer).ok()
}

fn time(doc: &Doc, at: Node, name: &str) -> Result<Option<Timestamp>, Refused> {
    match doc.attr(at, name) {
        None => Ok(None),
        // SAML's times are in UTC, with the `Z`.
        Some(t) if t.contains('T') && t.ends_with('Z') => match Timestamp::parse(t) {
            Some(t) => Ok(Some(t)),
            None => Err(format!("{name} is not a time").into()),
        },
        Some(_) => Err(format!("{name} is not a time in UTC").into()),
    }
}

/// Check `NotBefore` and `NotOnOrAfter` of `at`; returns the latter.
fn window(doc: &Doc, at: Node, now: Timestamp) -> Result<Option<Timestamp>, Refused> {
    if time(doc, at, "NotBefore")?.is_some_and(|t| now.plus_seconds(SKEW_SECONDS) < t) {
        return Err("it does not hold yet (check both clocks)".into());
    }
    let end = time(doc, at, "NotOnOrAfter")?;
    if end.is_some_and(|t| t <= now.minus_seconds(SKEW_SECONDS)) {
        return Err("it has expired (check both clocks)".into());
    }
    Ok(end)
}

fn check_issuer(doc: &Doc, issuer: Node, e: &Expect) -> Result<(), Refused> {
    if doc.attr(issuer, "Format").is_some_and(|f| f != ENTITY) || doc.value(issuer)? != e.idp {
        return Err("it is from another issuer".into());
    }
    Ok(())
}

/// Check a whole response. Pure: whether its request is in progress, and
/// whether the assertion was used before, is the database's to say.
pub fn check(doc: &Doc, e: &Expect) -> Result<Verified, Refused> {
    let root = Doc::ROOT;
    if !doc.is(root, SAMLP, "Response") {
        return Err("it is not a SAML 2.0 response".into());
    }
    if doc.attr(root, "Version") != Some("2.0") {
        return Err("it is not SAML 2.0".into());
    }
    if doc.attr(root, "Destination").is_some_and(|d| d != e.acs) {
        return Err("it is addressed to another place (Destination)".into());
    }
    for issuer in doc.children(root, SAML, "Issuer") {
        check_issuer(doc, issuer, e)?;
    }
    let status = doc.child(root, SAMLP, "Status")?;
    let code = doc
        .attr(doc.child(status, SAMLP, "StatusCode")?, "Value")
        .unwrap_or("");
    if code != SUCCESS {
        // Its last part, letters only: it goes to the log.
        let code: String = code
            .rsplit(':')
            .next()
            .unwrap_or("")
            .chars()
            .filter(char::is_ascii_alphabetic)
            .take(40)
            .collect();
        return Err(refuse(
            Why::ProviderFailed,
            format!("the provider answered `{code}`"),
        ));
    }
    if ["EncryptedAssertion", "EncryptedID"]
        .iter()
        .any(|n| !doc.everywhere(SAML, n).is_empty())
    {
        return Err(refuse(
            Why::Encrypted,
            "it is encrypted: turn assertion encryption off for this site at the provider (the \
             connection is encrypted already)",
        ));
    }
    let request_id = doc
        .attr(root, "InResponseTo")
        .ok_or_else(|| refuse(Why::NotAsked, "it answers no request (no InResponseTo)"))?;
    let assertion = match doc.everywhere(SAML, "Assertion")[..] {
        [one] if doc.parent(one) == Some(root) => one,
        [] => return Err("there is no assertion".into()),
        _ => return Err("there must be one assertion, directly in the response".into()),
    };
    if doc.children(assertion, DS, "Signature").is_empty() {
        return Err(
            "the assertion is not signed (a signature on the response alone is not enough: set \
             the provider to sign assertions)"
                .into(),
        );
    }
    let a = verified(doc, assertion, "assertion", e.keys)?;
    from_assertion(&a, request_id, e)
}

/// The claims of a verified assertion (the root of `a`).
fn from_assertion(a: &Doc, request_id: &str, e: &Expect) -> Result<Verified, Refused> {
    let root = Doc::ROOT;
    if !a.is(root, SAML, "Assertion") || a.attr(root, "Version") != Some("2.0") {
        return Err("it is not a SAML 2.0 assertion".into());
    }
    check_issuer(a, a.child(root, SAML, "Issuer")?, e)?;
    let assertion_id = a.attr(root, "ID").unwrap_or("").to_string();
    if assertion_id.is_empty() || assertion_id.len() > 255 {
        return Err("the assertion's ID is not 1-255 characters".into());
    }
    // Made after the request, so not older than one may be.
    let issued = time(a, root, "IssueInstant")?.ok_or("there is no IssueInstant")?;
    let fresh_until = issued.plus_minutes(e.request_minutes);
    if e.now.plus_seconds(SKEW_SECONDS) < issued {
        return Err("it was made in the future (check both clocks)".into());
    }
    if fresh_until <= e.now.minus_seconds(SKEW_SECONDS) {
        return Err("it is too old (check both clocks)".into());
    }

    let conditions = a.child(root, SAML, "Conditions")?;
    let mut until = fresh_until;
    if let Some(end) = window(a, conditions, e.now)? {
        until = until.min(end);
    }
    let mut audiences = 0;
    for c in a.elements(conditions) {
        if a.is(c, SAML, "AudienceRestriction") {
            audiences += 1;
            let ours = a
                .children(c, SAML, "Audience")
                .into_iter()
                .any(|n| a.value(n).is_ok_and(|v| v == e.sp));
            if !ours {
                return Err("it is for another site (Audience)".into());
            }
        } else if !a.is(c, SAML, "OneTimeUse") && !a.is(c, SAML, "ProxyRestriction") {
            return Err("it has a condition that is not supported".into());
        }
    }
    if audiences == 0 {
        return Err("it does not say which site it is for (Audience)".into());
    }

    let subject = a.child(root, SAML, "Subject")?;
    let mut confirmed: Result<Timestamp, Refused> =
        Err("its subject has no bearer confirmation".into());
    for c in a.children(subject, SAML, "SubjectConfirmation") {
        if a.attr(c, "Method") == Some(BEARER) {
            confirmed = confirmation(a, c, request_id, e);
            if confirmed.is_ok() {
                break;
            }
        }
    }
    until = until.min(confirmed?);

    let statements = a.children(root, SAML, "AuthnStatement");
    if statements.is_empty() {
        return Err("it does not say that the person signed in (AuthnStatement)".into());
    }
    for s in statements {
        if time(a, s, "SessionNotOnOrAfter")?
            .is_some_and(|t| t <= e.now.minus_seconds(SKEW_SECONDS))
        {
            return Err("the person's session at the provider is over".into());
        }
    }

    let email = attribute(a, e.email_attribute)
        // An identifier used as an address is still a scoped one.
        .filter(|v| !SCOPED.contains(&e.email_attribute) || in_scope(v, e.scopes));
    Ok(Verified {
        claims: Claims {
            issuer: e.idp.to_string(),
            subject: match e.subject.attribute() {
                None => name_id(a, subject, e)?,
                Some(name) => scoped_id(a, name, e)?,
            },
            // Nothing in SAML says whether an address was checked;
            // `create_accounts` is where the site says it trusts them.
            email_verified: email
                .as_deref()
                .is_some_and(|m| !e.scoped_email || in_domain(m, e.scopes)),
            email,
            // An account's name holds 100 characters.
            name: attribute(a, e.name_attribute).map(|n| n.chars().take(100).collect()),
            // Without the attribute the person is in no group.
            groups: e.groups_attribute.map(|n| values(a, n)),
        },
        request_id: request_id.to_string(),
        assertion_id,
        until: until.plus_seconds(SKEW_SECONDS),
    })
}

/// Check one bearer confirmation; returns when it ends.
fn confirmation(a: &Doc, at: Node, request_id: &str, e: &Expect) -> Result<Timestamp, Refused> {
    let data = a.child(at, SAML, "SubjectConfirmationData")?;
    if a.attr(data, "Recipient") != Some(e.acs) {
        return Err("it is for another place (Recipient)".into());
    }
    match a.attr(data, "InResponseTo") {
        Some(r) if r == request_id => {}
        Some(_) => return Err("its two InResponseTo differ".into()),
        None => {
            return Err(refuse(
                Why::NotAsked,
                "the assertion answers no request (no InResponseTo)",
            ));
        }
    }
    window(a, data, e.now)?.ok_or_else(|| "its confirmation has no end (NotOnOrAfter)".into())
}

/// The person's lasting identifier: a persistent `NameID` in the provider's
/// own and this site's name.
fn name_id(a: &Doc, subject: Node, e: &Expect) -> Result<String, Refused> {
    let none = |detail: &str| refuse(Why::NoPersistentId, detail);
    let id = a.child(subject, SAML, "NameID").map_err(|d| none(&d))?;
    if a.attr(id, "Format") != Some(PERSISTENT) {
        return Err(none(
            "its NameID is not a persistent one (a transient one changes at every sign-in, and \
             an address can change hands): set the provider to send \
             urn:oasis:names:tc:SAML:2.0:nameid-format:persistent",
        ));
    }
    if a.attr(id, "NameQualifier").is_some_and(|q| q != e.idp)
        || a.attr(id, "SPNameQualifier").is_some_and(|q| q != e.sp)
    {
        return Err(none("its NameID is qualified for others"));
    }
    let value = a.value(id)?;
    if value.is_empty() || value.chars().count() > 255 || value.chars().any(char::is_control) {
        return Err(none("its NameID is not 1-255 characters"));
    }
    Ok(value)
}

/// Attributes whose values are `something@scope`.
const SCOPED: [&str; 3] = [PAIRWISE_ID, SUBJECT_ID, EPPN];

/// Whether what follows the one `@` of `v` is a scope of the provider.
fn in_scope(v: &str, scopes: &[String]) -> bool {
    v.split_once('@').is_some_and(|(id, scope)| {
        !id.is_empty() && scopes.iter().any(|s| s.eq_ignore_ascii_case(scope))
    })
}

/// Whether the address `v` is in a scope of the provider, or in a domain
/// below one.
fn in_domain(v: &str, scopes: &[String]) -> bool {
    let Some((_, domain)) = v.rsplit_once('@') else {
        return false;
    };
    let domain = domain.to_ascii_lowercase();
    scopes.iter().any(|s| {
        domain
            .strip_suffix(s.as_str())
            .is_some_and(|rest| rest.is_empty() || rest.ends_with('.'))
    })
}

/// The person's lasting identifier in the attribute `name`, which must be
/// in the provider's own scope. What is kept is its SHA-256: it is only
/// ever compared, and reads like an address.
fn scoped_id(a: &Doc, name: &str, e: &Expect) -> Result<String, Refused> {
    let none = |detail: String| refuse(Why::NoPersistentId, detail);
    let values: Vec<Node> = a
        .children(Doc::ROOT, SAML, "AttributeStatement")
        .into_iter()
        .flat_map(|s| a.children(s, SAML, "Attribute"))
        .filter(|n| a.attr(*n, "Name") == Some(name))
        .flat_map(|n| a.children(n, SAML, "AttributeValue"))
        .collect();
    let [value] = values[..] else {
        return Err(none(format!(
            "it has {} values of {name}, and one is needed: set the provider to send it",
            values.len()
        )));
    };
    let value = a.value(value)?;
    if value.len() > 255 || value.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(none(format!("its {name} is malformed")));
    }
    if !in_scope(&value, e.scopes) {
        return Err(format!(
            "its {name} is not in a scope of the provider ({})",
            match e.scopes {
                [] => "it has none".into(),
                some => some.join(", "),
            }
        )
        .into());
    }
    // These identifiers are the same whatever their letters' case.
    let text = format!("{name}\n{}", value.to_lowercase());
    let hash = ring::digest::digest(&ring::digest::SHA256, text.as_bytes());
    Ok(format!(
        "{}:{}",
        e.subject.as_str(),
        base64::Engine::encode(&base64::engine::general_purpose::URL_SAFE_NO_PAD, hash)
    ))
}

/// The first value of the attribute called `name`; none when it is missing,
/// empty or no plain text.
fn attribute(a: &Doc, name: &str) -> Option<String> {
    a.children(Doc::ROOT, SAML, "AttributeStatement")
        .into_iter()
        .flat_map(|s| a.children(s, SAML, "Attribute"))
        .find(|n| a.attr(*n, "Name") == Some(name))
        .and_then(|n| a.children(n, SAML, "AttributeValue").first().copied())
        .and_then(|v| a.value(v).ok())
        .filter(|v| !v.is_empty() && !v.chars().any(char::is_control))
}

/// Every value of the attributes called `name` that is plain text.
fn values(a: &Doc, name: &str) -> Vec<String> {
    a.children(Doc::ROOT, SAML, "AttributeStatement")
        .into_iter()
        .flat_map(|s| a.children(s, SAML, "Attribute"))
        .filter(|n| a.attr(*n, "Name") == Some(name))
        .flat_map(|n| a.children(n, SAML, "AttributeValue"))
        .filter_map(|v| a.value(v).ok())
        .collect()
}
