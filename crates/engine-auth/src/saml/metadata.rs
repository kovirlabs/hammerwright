//! Reading a federation's metadata: which identity providers there are, and
//! each one's address, keys and scopes.
//!
//! A federation publishes one signed document with every member
//! (`EntitiesDescriptor`, an aggregate), or answers for one member at a time
//! with a signed `EntityDescriptor` (MDQ). Either way the signature must be
//! that of the root element, by a certificate pinned in `site.toml`, and the
//! digest is taken of all of it as it is read: what is read and what is
//! signed can't be two things, wherever in the document something is put.
//! Nothing found is returned before the digest at the end has matched.

use std::collections::HashSet;
use std::io::BufRead;

use engine_db::Timestamp;
use ring::digest;

use super::cert::Key;
use super::response::SAMLP;
use super::signature::{DS, Signed, signature, verified};
use super::xml::{Doc, Node, Part, Sink, stream};

pub const MD: &str = "urn:oasis:names:tc:SAML:2.0:metadata";
const RPI: &str = "urn:oasis:names:tc:SAML:metadata:rpi";
const UI: &str = "urn:oasis:names:tc:SAML:metadata:ui";
const ATTR: &str = "urn:oasis:names:tc:SAML:metadata:attribute";
const SHIBMD: &str = "urn:mace:shibboleth:metadata:1.0";
const XML: &str = "http://www.w3.org/XML/1998/namespace";
const REDIRECT: &str = "urn:oasis:names:tc:SAML:2.0:bindings:HTTP-Redirect";
const HIDDEN: &str = "http://refeds.org/category/hide-from-discovery";

/// The most signing keys of one entity.
const MAX_KEYS: usize = 16;
/// The most entities kept of one federation (eduGAIN has about 6,000
/// identity providers).
const MAX_KEPT: usize = 20_000;
/// The most text the chooser searches for one entity.
const MAX_SEARCH: usize = 2_000;

/// Which entities a site takes.
#[derive(Debug, Clone, Copy)]
pub struct Wanted<'a> {
    pub entities: &'a [String],
    /// Registrars (`mdrpi:RegistrationInfo`) whose entities are all taken.
    pub authorities: &'a [String],
}

/// An identity provider of a federation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entity {
    pub entity_id: String,
    pub name: String,
    /// What the chooser looks in, in lower case.
    pub search: String,
    /// Not one its federation wants in choosers left out.
    pub listed: bool,
    pub sso_url: String,
    pub keys: Vec<Key>,
    pub scopes: Vec<String>,
    /// When what is known of it ends.
    pub until: Timestamp,
}

/// What a document holds for this site.
#[derive(Debug, Default)]
pub struct Found {
    pub entities: Vec<Entity>,
    /// Wanted entities that can't be used, and why.
    pub unusable: Vec<String>,
}

struct Reading<'a> {
    keys: &'a [Key],
    wanted: Wanted<'a>,
    now: Timestamp,
    /// Of an aggregate, once its signature was read.
    signed: Option<(Signed, digest::Context)>,
    /// A document of one entity is checked at once.
    whole: bool,
    seen: HashSet<String>,
    found: Found,
}

fn container(doc: &Doc, at: Node) -> bool {
    doc.is(at, MD, "EntitiesDescriptor")
}

/// When `at` stops holding by its own word.
fn valid_until(doc: &Doc, at: Node) -> Result<Option<Timestamp>, String> {
    match doc.attr(at, "validUntil") {
        None => Ok(None),
        Some(t) if t.contains('T') && t.ends_with('Z') => Timestamp::parse(t)
            .map(Some)
            .ok_or_else(|| "a validUntil is not a time".into()),
        Some(_) => Err("a validUntil is not a time in UTC".into()),
    }
}

impl Sink for Reading<'_> {
    fn container(&self, doc: &Doc, at: Node) -> bool {
        container(doc, at)
    }

    fn part(&mut self, doc: &Doc, at: Node) -> Result<Part, String> {
        let Some(parent) = doc.parent(at) else {
            if !doc.is(at, MD, "EntityDescriptor") {
                return Err("it is not SAML 2.0 metadata".into());
            }
            let e = verified(doc, at, "metadata", self.keys)?;
            self.whole = true;
            self.root(&e)?;
            self.entity(&e, Doc::ROOT)?;
            return Ok(Part::Content);
        };
        if self.signed.is_none() {
            // The schema has it first. So the rest can be digested as it
            // comes, and none of it is looked at for an unknown signer.
            if parent != Doc::ROOT || !doc.is(at, DS, "Signature") {
                return Err("the metadata is not signed".into());
            }
            let s = signature(doc, at, "metadata", self.keys)?;
            self.root(doc)?;
            let prefixes = s.prefixes.clone();
            let context = digest::Context::new(s.algorithm);
            self.signed = Some((s, context));
            return Ok(Part::Signature(prefixes));
        }
        if parent == Doc::ROOT && doc.is(at, DS, "Signature") {
            return Err("the metadata has more than one signature".into());
        }
        if doc.is(at, MD, "EntityDescriptor") {
            self.entity(doc, at)?;
        }
        Ok(Part::Content)
    }

    fn canonical(&mut self, bytes: &[u8]) {
        if let Some((_, context)) = &mut self.signed {
            context.update(bytes);
        }
    }
}

impl Reading<'_> {
    /// The root must say until when it holds: without that, an old copy
    /// could be passed off as today's for ever.
    fn root(&self, doc: &Doc) -> Result<(), String> {
        let end = valid_until(doc, Doc::ROOT)?
            .ok_or("the metadata does not say until when it holds (validUntil)")?;
        if end <= self.now {
            return Err(format!("the metadata expired at {}", end.iso()));
        }
        Ok(())
    }

    fn entity(&mut self, doc: &Doc, at: Node) -> Result<(), String> {
        let id = doc.attr(at, "entityID").unwrap_or("");
        let authority = doc
            .children(at, MD, "Extensions")
            .into_iter()
            .flat_map(|x| doc.children(x, RPI, "RegistrationInfo"))
            .find_map(|r| doc.attr(r, "registrationAuthority"));
        let named = self.wanted.entities.iter().any(|w| w == id);
        if !named && !authority.is_some_and(|a| self.wanted.authorities.iter().any(|w| w == a)) {
            return Ok(());
        }
        let roles: Vec<Node> = doc
            .children(at, MD, "IDPSSODescriptor")
            .into_iter()
            .filter(|r| {
                doc.attr(*r, "protocolSupportEnumeration")
                    .is_some_and(|p| p.split_ascii_whitespace().any(|p| p == SAMLP))
            })
            .collect();
        if roles.is_empty() && !named {
            // Most of a federation: services.
            return Ok(());
        }
        match read(doc, at, id, &roles, self.now) {
            Ok(e) => {
                if !self.seen.insert(id.to_string()) {
                    return Err("an entity is there twice".into());
                }
                if self.found.entities.len() >= MAX_KEPT {
                    return Err(format!("over {MAX_KEPT} identity providers are allowed"));
                }
                self.found.entities.push(e);
            }
            Err(e) => self.found.unusable.push(format!("{id}: {e}")),
        }
        Ok(())
    }
}

/// What the site needs of the entity `at`. An error leaves out this entity
/// only.
fn read(doc: &Doc, at: Node, id: &str, roles: &[Node], now: Timestamp) -> Result<Entity, String> {
    super::check_entity_id(id)?;
    if roles.is_empty() {
        return Err("it is no SAML 2.0 identity provider".into());
    }
    // The nearest end of it and everything around it.
    let mut until = None;
    let around = std::iter::successors(Some(at), |n| doc.parent(*n));
    for n in around.chain(roles.iter().copied()) {
        if let Some(t) = valid_until(doc, n)? {
            until = Some(until.map_or(t, |u: Timestamp| u.min(t)));
        }
    }
    let until = until.ok_or("no validUntil")?;
    if until <= now {
        return Err(format!("it expired at {}", until.iso()));
    }

    let sso_url = roles
        .iter()
        .flat_map(|r| doc.children(*r, MD, "SingleSignOnService"))
        .filter(|s| doc.attr(*s, "Binding") == Some(REDIRECT))
        .find_map(|s| {
            doc.attr(s, "Location")
                .filter(|l| super::check_sso_url(l).is_ok())
        })
        .ok_or("no https sign-on address for the HTTP-Redirect binding")?
        .to_string();

    // Every key it signs with now: one that is on its way in or out is as
    // good as the other.
    let mut keys: Vec<Key> = Vec::new();
    for k in roles
        .iter()
        .flat_map(|r| doc.children(*r, MD, "KeyDescriptor"))
        .filter(|k| doc.attr(*k, "use").is_none_or(|u| u == "signing"))
    {
        let mut of_this: Vec<Key> = doc
            .children(k, DS, "KeyInfo")
            .into_iter()
            .flat_map(|i| doc.children(i, DS, "X509Data"))
            .flat_map(|x| doc.children(x, DS, "X509Certificate"))
            .filter_map(|c| Key::from_certificate(&doc.value(c).ok()?).ok())
            .collect();
        of_this.dedup();
        // Certificates of different keys are a chain, and only one of them
        // is the entity's: nothing says which.
        if let [key] = &of_this[..]
            && !keys.contains(key)
        {
            keys.push(key.clone());
        }
    }
    if keys.is_empty() || keys.len() > MAX_KEYS {
        return Err(format!(
            "{} signing keys this site can use (1 to {MAX_KEYS} are accepted)",
            keys.len()
        ));
    }

    let extensions = |of: Node| doc.children(of, MD, "Extensions").into_iter();
    let mut scopes: Vec<String> = std::iter::once(at)
        .chain(roles.iter().copied())
        .flat_map(extensions)
        .flat_map(|x| doc.children(x, SHIBMD, "Scope"))
        // A pattern can match more than its author meant; federations are
        // giving them up.
        .filter(|s| !matches!(doc.attr(*s, "regexp"), Some("true" | "1")))
        .filter_map(|s| doc.value(s).ok())
        .map(|s| s.to_lowercase())
        .filter(|s| !s.is_empty() && !s.contains('@'))
        .collect();
    scopes.sort();
    scopes.dedup();

    let names: Vec<(bool, String)> = roles
        .iter()
        .copied()
        .flat_map(extensions)
        .flat_map(|x| doc.children(x, UI, "UIInfo"))
        .flat_map(|u| doc.children(u, UI, "DisplayName"))
        .chain(
            doc.children(at, MD, "Organization")
                .into_iter()
                .flat_map(|o| doc.children(o, MD, "OrganizationDisplayName")),
        )
        .filter_map(|n| {
            let text = doc.value(n).ok()?;
            let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
            let english = doc.attr_ns(n, XML, "lang") == Some("en");
            (!text.is_empty()).then_some((english, text))
        })
        .collect();
    let name = names
        .iter()
        .find(|(english, _)| *english)
        .or(names.first())
        .map_or(id, |(_, n)| n);
    let mut search = String::new();
    for word in names
        .iter()
        .map(|(_, n)| n.as_str())
        .chain(scopes.iter().map(String::as_str))
        .chain([id])
    {
        search.push_str(&word.to_lowercase());
        search.push('\n');
    }

    let hidden = extensions(at)
        .flat_map(|x| doc.children(x, ATTR, "EntityAttributes"))
        .flat_map(|x| doc.elements(x).collect::<Vec<_>>())
        .flat_map(|a| doc.elements(a).collect::<Vec<_>>())
        .any(|v| doc.value(v).is_ok_and(|v| v == HIDDEN));
    Ok(Entity {
        entity_id: id.into(),
        name: name.chars().take(200).collect(),
        search: search.chars().take(MAX_SEARCH).collect(),
        listed: !hidden,
        sso_url,
        keys,
        scopes,
        until,
    })
}

/// Read a whole document, signed by one of `keys`. Any error means that
/// nothing in it is to be used.
pub fn find(
    input: impl BufRead,
    keys: &[Key],
    wanted: Wanted,
    now: Timestamp,
) -> Result<Found, String> {
    let mut r = Reading {
        keys,
        wanted,
        now,
        signed: None,
        whole: false,
        seen: HashSet::new(),
        found: Found::default(),
    };
    stream(input, &mut r)?;
    match r.signed {
        Some((signed, context)) => signed.is(&context.finish(), "metadata")?,
        None if r.whole => {}
        None => return Err("the metadata is not signed".into()),
    }
    Ok(r.found)
}
