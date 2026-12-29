//! A pretend identity provider for tests (feature `softkey`): its own key
//! and certificate, and responses signed with this module's own
//! canonicalisation. That one is checked against other software's in
//! `tests.rs`, so an error in it doesn't cancel itself out here.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use engine_db::Timestamp;
use ring::digest;
use ring::rand::SystemRandom;
use ring::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair as _};

use super::response::{PERSISTENT, SAML, SAMLP};
use super::signature::{DS, ENVELOPED, EXC_C14N};
use super::xml::{Doc, attr};

/// Where a signature goes in the XML given to [`TestIdp::sign`].
pub const SIGNATURE: &str = "{signature}";

pub struct TestIdp {
    key: EcdsaKeyPair,
}

/// What a response says; [`Answer::new`] is a good one.
#[derive(Debug, Clone)]
pub struct Answer {
    pub idp: String,
    pub sp: String,
    pub acs: String,
    pub request_id: String,
    pub assertion_id: String,
    pub format: String,
    pub subject: String,
    pub email: String,
    pub name: String,
    pub issued: Timestamp,
    pub ends: Timestamp,
}

impl Answer {
    /// `site`: the site's public URL.
    pub fn new(idp: &str, site: &str, request_id: &str, subject: &str) -> Answer {
        let now = Timestamp::now();
        Answer {
            idp: idp.into(),
            sp: format!("{site}/account/saml/metadata/"),
            acs: format!("{site}/account/saml/acs/"),
            request_id: request_id.into(),
            assertion_id: format!("_{}", crate::secret::token()),
            format: PERSISTENT.into(),
            subject: subject.into(),
            email: format!("{subject}@example.edu"),
            name: "Someone".into(),
            issued: now,
            ends: now.plus_minutes(5),
        }
    }

    /// The assertion, with [`SIGNATURE`] where its signature goes.
    pub fn assertion(&self) -> String {
        let (issued, ends) = (self.issued.iso(), self.ends.iso());
        format!(
            "<saml:Assertion xmlns:saml=\"{SAML}\" ID=\"{id}\" Version=\"2.0\" \
             IssueInstant=\"{issued}\"><saml:Issuer>{idp}</saml:Issuer>{SIGNATURE}\
             <saml:Subject><saml:NameID Format=\"{format}\">{subject}</saml:NameID>\
             <saml:SubjectConfirmation Method=\"urn:oasis:names:tc:SAML:2.0:cm:bearer\">\
             <saml:SubjectConfirmationData InResponseTo=\"{request}\" Recipient=\"{acs}\" \
             NotOnOrAfter=\"{ends}\"/></saml:SubjectConfirmation></saml:Subject>\
             <saml:Conditions NotBefore=\"{issued}\" NotOnOrAfter=\"{ends}\">\
             <saml:AudienceRestriction><saml:Audience>{sp}</saml:Audience>\
             </saml:AudienceRestriction></saml:Conditions>\
             <saml:AuthnStatement AuthnInstant=\"{issued}\"><saml:AuthnContext/>\
             </saml:AuthnStatement><saml:AttributeStatement>\
             <saml:Attribute Name=\"{mail}\"><saml:AttributeValue>{email}</saml:AttributeValue>\
             </saml:Attribute><saml:Attribute Name=\"{display}\"><saml:AttributeValue>{name}\
             </saml:AttributeValue></saml:Attribute></saml:AttributeStatement></saml:Assertion>",
            id = self.assertion_id,
            idp = self.idp,
            format = self.format,
            subject = self.subject,
            request = self.request_id,
            acs = self.acs,
            sp = self.sp,
            mail = super::mail(),
            display = super::display_name(),
            email = self.email,
            name = self.name,
        )
    }

    /// The response around `inner` (assertions).
    pub fn response(&self, inner: &str) -> String {
        format!(
            "<samlp:Response xmlns:samlp=\"{SAMLP}\" ID=\"_response\" Version=\"2.0\" \
             IssueInstant=\"{}\" Destination=\"{}\" InResponseTo=\"{}\">\
             <saml:Issuer xmlns:saml=\"{SAML}\">{}</saml:Issuer>\
             <samlp:Status><samlp:StatusCode \
             Value=\"urn:oasis:names:tc:SAML:2.0:status:Success\"/></samlp:Status>\
             {inner}</samlp:Response>",
            self.issued.iso(),
            attr(&self.acs),
            attr(&self.request_id),
            self.idp,
        )
    }
}

fn der(tag: u8, parts: &[&[u8]]) -> Vec<u8> {
    let body = parts.concat();
    let mut out = vec![tag];
    match body.len() {
        n if n < 0x80 => out.push(n as u8),
        n => out.extend([0x82, (n >> 8) as u8, n as u8]),
    }
    out.extend(body);
    out
}

impl Default for TestIdp {
    fn default() -> Self {
        Self::new()
    }
}

impl TestIdp {
    pub fn new() -> TestIdp {
        let rng = SystemRandom::new();
        let alg = &ECDSA_P256_SHA256_FIXED_SIGNING;
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(alg, &rng).unwrap();
        TestIdp {
            key: EcdsaKeyPair::from_pkcs8(alg, pkcs8.as_ref(), &rng).unwrap(),
        }
    }

    /// Its certificate, as metadata has it. Only the key in it is real.
    pub fn certificate(&self) -> String {
        const P256: &[u8] = b"\x06\x07\x2a\x86\x48\xce\x3d\x02\x01\
            \x06\x08\x2a\x86\x48\xce\x3d\x03\x01\x07";
        let empty = der(0x30, &[]);
        let point = der(0x03, &[&[0], self.key.public_key().as_ref()]);
        let info = der(0x30, &[&der(0x30, &[P256]), &point]);
        let serial = der(0x02, &[&[1]]);
        let tbs = der(0x30, &[&serial, &empty, &empty, &empty, &empty, &info]);
        STANDARD.encode(der(0x30, &[&tbs, &empty, &der(0x03, &[&[0]])]))
    }

    /// Sign the element with this ID in `xml`, which has [`SIGNATURE`]
    /// (once) where the signature goes, directly in that element.
    pub fn sign(&self, xml: &str, id: &str) -> String {
        let doc = Doc::parse(xml.replace(SIGNATURE, "").as_bytes()).unwrap();
        let canonical = doc.canonical(doc.with_id(id).unwrap(), None, &[]).unwrap();
        let digest = STANDARD.encode(digest::digest(&digest::SHA256, &canonical));
        let info = format!(
            "<ds:SignedInfo xmlns:ds=\"{DS}\">\
             <ds:CanonicalizationMethod Algorithm=\"{EXC_C14N}\"></ds:CanonicalizationMethod>\
             <ds:SignatureMethod \
             Algorithm=\"http://www.w3.org/2001/04/xmldsig-more#ecdsa-sha256\"></ds:SignatureMethod>\
             <ds:Reference URI=\"#{id}\"><ds:Transforms>\
             <ds:Transform Algorithm=\"{ENVELOPED}\"></ds:Transform>\
             <ds:Transform Algorithm=\"{EXC_C14N}\"></ds:Transform></ds:Transforms>\
             <ds:DigestMethod Algorithm=\"http://www.w3.org/2001/04/xmlenc#sha256\"></ds:DigestMethod>\
             <ds:DigestValue>{digest}</ds:DigestValue></ds:Reference></ds:SignedInfo>"
        );
        self.sign_info(xml, &info)
    }

    /// Put a signature over `info` (a `SignedInfo` in canonical form) where
    /// [`SIGNATURE`] is.
    pub fn sign_info(&self, xml: &str, info: &str) -> String {
        let sig = self
            .key
            .sign(&SystemRandom::new(), info.as_bytes())
            .unwrap();
        xml.replace(
            SIGNATURE,
            &format!(
                "<ds:Signature xmlns:ds=\"{DS}\">{info}<ds:SignatureValue>{}</ds:SignatureValue>\
                 </ds:Signature>",
                STANDARD.encode(sig)
            ),
        )
    }

    /// A response with its assertion signed.
    pub fn answer(&self, a: &Answer) -> String {
        self.sign(&a.response(&a.assertion()), &a.assertion_id)
    }
}

/// The ID and the text of the request in a redirect to the provider.
pub fn request_in(url: &str) -> (String, String) {
    use std::io::Read as _;
    let q = url.split_once("SAMLRequest=").expect("a SAMLRequest").1;
    let q = engine_core::web::percent_decode(q.split('&').next().unwrap());
    let mut xml = String::new();
    flate2::read::DeflateDecoder::new(&STANDARD.decode(q).unwrap()[..])
        .read_to_string(&mut xml)
        .unwrap();
    let doc = Doc::parse(xml.as_bytes()).unwrap();
    let id = doc.attr(Doc::ROOT, "ID").unwrap().to_string();
    (id, xml)
}

/// A response as the browser posts it.
pub fn posted(xml: &str) -> String {
    STANDARD.encode(xml)
}
