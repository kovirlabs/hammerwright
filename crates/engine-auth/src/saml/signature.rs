//! The one signature a sign-in rests on: the assertion's own. A federation's
//! signature of its metadata is checked by the same code ([`signature`]).
//!
//! Signature wrapping (a valid signature over one element, and a reader that
//! looks at another) is answered twice. The document may hold one assertion,
//! directly in the response, with one signature directly in it that names
//! that assertion's ID, and no ID twice. And [`verified`] does not return a
//! place in the document: it returns the bytes the signature's digest was
//! taken of, parsed again, so nothing unsigned is there to be read.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use ring::digest;

use super::cert::{Algorithm, Key};
use super::xml::{Doc, Node};

pub const DS: &str = "http://www.w3.org/2000/09/xmldsig#";
pub const EXC_C14N: &str = "http://www.w3.org/2001/10/xml-exc-c14n#";
pub const ENVELOPED: &str = "http://www.w3.org/2000/09/xmldsig#enveloped-signature";
/// Prefixes an `InclusiveNamespaces` list may name.
const MAX_PREFIXES: usize = 32;

fn algorithm(uri: &str) -> Result<Algorithm, String> {
    Ok(match uri {
        "http://www.w3.org/2001/04/xmldsig-more#rsa-sha256" => Algorithm::RsaSha256,
        "http://www.w3.org/2001/04/xmldsig-more#rsa-sha384" => Algorithm::RsaSha384,
        "http://www.w3.org/2001/04/xmldsig-more#rsa-sha512" => Algorithm::RsaSha512,
        "http://www.w3.org/2001/04/xmldsig-more#ecdsa-sha256" => Algorithm::EcdsaSha256,
        "http://www.w3.org/2001/04/xmldsig-more#ecdsa-sha384" => Algorithm::EcdsaSha384,
        u if u.ends_with("sha1") => {
            return Err(
                "it is signed with SHA-1; the provider must use SHA-256 or stronger".into(),
            );
        }
        _ => return Err("its signature algorithm is not supported".into()),
    })
}

fn digest_algorithm(uri: &str) -> Result<&'static digest::Algorithm, String> {
    Ok(match uri {
        "http://www.w3.org/2001/04/xmlenc#sha256" => &digest::SHA256,
        "http://www.w3.org/2001/04/xmldsig-more#sha384" => &digest::SHA384,
        "http://www.w3.org/2001/04/xmlenc#sha512" => &digest::SHA512,
        u if u.ends_with("sha1") => {
            return Err("its digest is SHA-1; the provider must use SHA-256 or stronger".into());
        }
        _ => return Err("its digest algorithm is not supported".into()),
    })
}

fn uri_of(doc: &Doc, at: Node) -> &str {
    doc.attr(at, "Algorithm").unwrap_or("")
}

/// The prefix list of an exclusive canonicalisation, which may hold nothing
/// else.
fn prefixes(doc: &Doc, method: Node) -> Result<Vec<String>, String> {
    let inside: Vec<Node> = doc.elements(method).collect();
    let [list] = inside[..] else {
        return match inside.len() {
            0 => Ok(Vec::new()),
            _ => Err("its canonicalisation has parameters that are not supported".into()),
        };
    };
    if !doc.is(list, EXC_C14N, "InclusiveNamespaces") {
        return Err("its canonicalisation has parameters that are not supported".into());
    }
    let v: Vec<String> = doc
        .attr(list, "PrefixList")
        .unwrap_or("")
        .split_ascii_whitespace()
        .map(|p| if p == "#default" { "" } else { p }.to_string())
        .collect();
    if v.len() > MAX_PREFIXES {
        return Err("its canonicalisation names too many prefixes".into());
    }
    Ok(v)
}

fn base64_of(doc: &Doc, at: Node) -> Result<Vec<u8>, String> {
    let text = doc.value(at)?;
    STANDARD
        .decode(text.split_ascii_whitespace().collect::<String>())
        .map_err(|_| "a signature value is not base64".into())
}

/// What a signature that holds says of the element it is in: the digest of
/// its canonical form.
pub struct Signed {
    /// The `InclusiveNamespaces` prefixes of that form.
    pub prefixes: Vec<String>,
    pub algorithm: &'static digest::Algorithm,
    value: Vec<u8>,
}

impl Signed {
    /// Whether `digest` is that of `what`.
    pub fn is(&self, digest: &digest::Digest, what: &str) -> Result<(), String> {
        if digest.as_ref() != self.value {
            return Err(format!("the {what} was changed after it was signed"));
        }
        Ok(())
    }
}

/// Check the signature of `at`, an element called `what` in errors, and
/// return the element as it was signed, a document of its own.
pub fn verified(doc: &Doc, at: Node, what: &str, keys: &[Key]) -> Result<Doc, String> {
    if !doc.ids_are_unique() {
        return Err("two elements have the same ID".into());
    }
    let sig = match doc.children(at, DS, "Signature")[..] {
        [one] => one,
        [] => return Err(format!("the {what} is not signed")),
        _ => return Err(format!("the {what} has more than one signature")),
    };
    let signed = signature(doc, sig, what, keys)?;
    let bytes = doc.canonical(at, Some(sig), &signed.prefixes)?;
    signed.is(&digest::digest(signed.algorithm, &bytes), what)?;
    Doc::parse(&bytes)
}

/// Check that `sig` is a signature by one of `keys` of the element it is
/// directly in. The digest of that element is the caller's to compare.
pub fn signature(doc: &Doc, sig: Node, what: &str, keys: &[Key]) -> Result<Signed, String> {
    let id = doc
        .parent(sig)
        .and_then(|p| doc.attr(p, "ID"))
        .filter(|i| !i.is_empty())
        .ok_or_else(|| format!("the {what} has no ID"))?;
    let known = ["SignedInfo", "SignatureValue", "KeyInfo"];
    if doc
        .elements(sig)
        .any(|n| !known.iter().any(|k| doc.is(n, DS, k)))
    {
        return Err("the signature holds something unexpected".into());
    }
    // `KeyInfo` is not read: the keys are the configured ones.
    let info = doc.child(sig, DS, "SignedInfo")?;
    let parts: Vec<Node> = doc.elements(info).collect();
    let [c14n, method, reference] = parts[..] else {
        return Err("the signature must have exactly one reference".into());
    };
    if !doc.is(c14n, DS, "CanonicalizationMethod")
        || !doc.is(method, DS, "SignatureMethod")
        || !doc.is(reference, DS, "Reference")
    {
        return Err("the signature is malformed".into());
    }
    let only_exclusive = "only exclusive canonicalisation without comments is supported";
    if uri_of(doc, c14n) != EXC_C14N {
        return Err(only_exclusive.into());
    }
    let algorithm = algorithm(uri_of(doc, method))?;

    // What the reference says must be: this element, without its
    // signature, in canonical form.
    if doc
        .attr(reference, "URI")
        .and_then(|u| u.strip_prefix('#'))
        .is_none_or(|u| u != id)
    {
        return Err(format!(
            "the signature is of another element than the {what} it is in"
        ));
    }
    let parts: Vec<Node> = doc.elements(reference).collect();
    let [transforms, digest_method, digest_value] = parts[..] else {
        return Err("the signature's reference is malformed".into());
    };
    if !doc.is(transforms, DS, "Transforms")
        || !doc.is(digest_method, DS, "DigestMethod")
        || !doc.is(digest_value, DS, "DigestValue")
    {
        return Err("the signature's reference is malformed".into());
    }
    let steps: Vec<Node> = doc.elements(transforms).collect();
    let [enveloped, canonical] = steps[..] else {
        return Err("the signature's transforms are not the two SAML allows".into());
    };
    if !doc.is(enveloped, DS, "Transform")
        || !doc.is(canonical, DS, "Transform")
        || uri_of(doc, enveloped) != ENVELOPED
        || doc.elements(enveloped).next().is_some()
    {
        return Err("the signature's transforms are not the two SAML allows".into());
    }
    if uri_of(doc, canonical) != EXC_C14N {
        return Err(only_exclusive.into());
    }
    let digest = digest_algorithm(uri_of(doc, digest_method))?;
    let value = base64_of(doc, digest_value)?;

    // The signature first: only a provider's own document is worth
    // canonicalising whole.
    let signed = doc.canonical(info, None, &prefixes(doc, c14n)?)?;
    let made = base64_of(doc, doc.child(sig, DS, "SignatureValue")?)?;
    if !keys.iter().any(|k| k.verifies(algorithm, &signed, &made)) {
        return Err("its signature is not one of the configured certificates'".into());
    }
    Ok(Signed {
        prefixes: prefixes(doc, canonical)?,
        algorithm: digest,
        value,
    })
}
