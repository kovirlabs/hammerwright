//! The protocol without a database: canonicalisation against libxml2's
//! results, signatures made with OpenSSL (`fixtures/`, the keys thrown
//! away), and a table of hostile responses.

use engine_db::Timestamp;

use super::cert::Key;
use super::response::{Expect, Refused, Verified, Why, check};
use super::signature::{DS, ENVELOPED, EXC_C14N};
use super::testidp::{Answer, SIGNATURE, TestIdp};
use super::xml::Doc;
use super::{ProviderConfig, Subject, check_providers};

const IDP: &str = "https://idp.example.edu/idp";
const SITE: &str = "https://site.example.org";
const SP: &str = "https://site.example.org/account/saml/metadata/";
const ACS: &str = "https://site.example.org/account/saml/acs/";

fn judge(xml: &str, keys: &[Key], now: Timestamp) -> Result<Verified, Refused> {
    let doc = Doc::parse(xml.as_bytes()).map_err(Refused::from)?;
    check(
        &doc,
        &Expect {
            idp: IDP,
            keys,
            sp: SP,
            acs: ACS,
            email_attribute: "urn:oid:0.9.2342.19200300.100.1.3",
            groups_attribute: Some("urn:groups"),
            name_attribute: "urn:oid:2.16.840.1.113730.3.1.241",
            now,
            request_minutes: 10,
            subject: Subject::NameId,
            scopes: &[],
            scoped_email: false,
        },
    )
}

#[test]
fn canonical_form_is_libxml2s() {
    #[derive(serde::Deserialize)]
    struct Case {
        doc: String,
        local: String,
        prefixes: Vec<String>,
        canonical: String,
    }
    let cases: Vec<Case> = serde_json::from_str(include_str!("fixtures/c14n.json")).unwrap();
    assert!(cases.len() >= 7);
    for c in cases {
        let doc = Doc::parse(c.doc.as_bytes()).unwrap();
        let at = doc.by_local(&c.local).unwrap();
        let got = doc.canonical(at, None, &c.prefixes).unwrap();
        assert_eq!(String::from_utf8(got).unwrap(), c.canonical, "{}", c.doc);
        // Canonical text is its own canonical form.
        let again = Doc::parse(c.canonical.as_bytes()).unwrap();
        let again = again.canonical(Doc::ROOT, None, &c.prefixes).unwrap();
        assert_eq!(String::from_utf8(again).unwrap(), c.canonical);
    }
    // The default namespace in the prefix list (lxml, which made the file,
    // can't ask libxml2 for it): written though `b:x` doesn't use it, and
    // undone where it is undone.
    let doc = "<a xmlns=\"urn:a\" xmlns:b=\"urn:b\"><b:x><y xmlns=\"\"/></b:x></a>";
    let doc = Doc::parse(doc.as_bytes()).unwrap();
    let at = doc.by_local("x").unwrap();
    assert_eq!(
        String::from_utf8(doc.canonical(at, None, &[String::new()]).unwrap()).unwrap(),
        "<b:x xmlns=\"urn:a\" xmlns:b=\"urn:b\"><y xmlns=\"\"></y></b:x>"
    );
}

#[test]
fn other_softwares_signatures_hold() {
    let now = Timestamp::parse("2026-12-29T10:01:00Z").unwrap();
    let all = [
        (
            include_str!("fixtures/rsa.xml"),
            include_str!("fixtures/rsa.crt"),
        ),
        (
            include_str!("fixtures/p256.xml"),
            include_str!("fixtures/p256.crt"),
        ),
        (
            include_str!("fixtures/p384.xml"),
            include_str!("fixtures/p384.crt"),
        ),
    ];
    let keys: Vec<Key> = all
        .iter()
        .map(|(_, c)| Key::from_certificate(c).unwrap())
        .collect();
    for (n, (xml, _)) in all.iter().enumerate() {
        let v = judge(xml, &keys, now).unwrap();
        assert_eq!(v.claims.subject, "Ab&C/1+é=");
        assert_eq!(v.claims.email.as_deref(), Some("ada@example.edu"));
        assert_eq!(v.claims.name.as_deref(), Some("Ada Lovelace"));
        assert_eq!(v.request_id, "_req1");
        assert_eq!(v.assertion_id, "_as1");
        // Its window's end and the clock allowance.
        assert_eq!(v.until.iso(), "2026-12-29T10:06:00Z");
        // Without its own key among them, no.
        let mut others = keys.clone();
        others.remove(n);
        let e = judge(xml, &others, now).unwrap_err();
        assert!(e.detail.contains("configured certificates"), "{e:?}");
        // A changed letter anywhere it signs.
        for (from, to) in [
            ("Ab&amp;C", "Ab&amp;D"),
            ("ada@", "bob@"),
            (">Ada", "> Ada"),
        ] {
            let e = judge(&xml.replace(from, to), &keys, now).unwrap_err();
            assert!(e.detail.contains("changed after"), "{e:?}");
        }
    }
}

/// `xml` with `from` made `to`; it must be there.
fn with(xml: &str, from: &str, to: &str) -> String {
    assert!(xml.contains(from), "{from} in {xml}");
    xml.replace(from, to)
}

#[test]
fn groups_are_every_value_of_their_attribute() {
    let idp = TestIdp::new();
    let keys = [Key::from_certificate(&idp.certificate()).unwrap()];
    let mut a = Answer::new(IDP, SITE, "_req", "ada");
    let groups = |a: &Answer| {
        let v = judge(&idp.answer(a), &keys, Timestamp::now()).unwrap();
        v.claims.groups
    };
    assert_eq!(groups(&a), Some(vec![]));
    for (name, value) in [("urn:groups", "staff"), ("x", "y"), ("urn:groups", "b c")] {
        a.attributes.push((name.into(), value.into()));
    }
    assert_eq!(groups(&a), Some(vec!["staff".into(), "b c".into()]));
}

#[test]
fn hostile_responses_are_refused() {
    let idp = TestIdp::new();
    let keys = [Key::from_certificate(&idp.certificate()).unwrap()];
    let now = Timestamp::now();
    let a = Answer::new(IDP, SITE, "_req", "ada");
    let good = idp.answer(&a);
    let v = judge(&good, &keys, now).unwrap();
    assert_eq!(
        (v.claims.subject.as_str(), v.request_id.as_str()),
        ("ada", "_req")
    );

    let id = a.assertion_id.as_str();
    let plain = a.response(&a.assertion());
    // The signed assertion alone, and an unsigned one for somebody else.
    let start = good.find("<saml:Assertion").unwrap();
    let end = good.find("</samlp:Response>").unwrap();
    let signed = &good[start..end];
    let sig = &signed[signed.find("<ds:Signature").unwrap()
        ..signed.find("</ds:Signature>").unwrap() + "</ds:Signature>".len()];
    let evil = |id: &str, inside: &str| {
        let mut e = a.clone();
        e.subject = "mallory".into();
        e.assertion_id = id.into();
        e.assertion().replace(SIGNATURE, inside)
    };
    // One field of the assertion other than it should be, and signed so.
    let changed = |f: &dyn Fn(&mut Answer)| {
        let mut b = a.clone();
        f(&mut b);
        // What the response around it says stays right.
        idp.sign(&a.response(&b.assertion()), &b.assertion_id)
    };
    let edited = |from: &str, to: &str| idp.sign(&with(&plain, from, to), id);
    let info = |from: &str, to: &str| {
        let i = sig.find("<ds:SignedInfo").unwrap();
        let j = sig.find("</ds:SignedInfo>").unwrap() + "</ds:SignedInfo>".len();
        // In canonical form, as it was signed.
        let own = sig[i..j].to_string();
        idp.sign_info(&plain, &with(&own, from, to))
    };
    let minutes = |m: i64| now.plus_minutes(m);

    let table: Vec<(&str, String, Why, &str)> = vec![
        // ----- wrapping -----
        (
            "an unsigned assertion before the signed one",
            a.response(&format!("{}{signed}", evil("_evil", ""))),
            Why::Invalid,
            "one assertion",
        ),
        (
            "and after it",
            a.response(&format!("{signed}{}", evil("_evil", ""))),
            Why::Invalid,
            "one assertion",
        ),
        (
            "the signed one inside the signature of another",
            a.response(&evil(
                "_evil",
                &with(
                    sig,
                    "</ds:Signature>",
                    &format!("<ds:Object>{signed}</ds:Object></ds:Signature>"),
                ),
            )),
            Why::Invalid,
            "one assertion",
        ),
        (
            "the signed one in an extension of the response",
            a.response(&format!(
                "<samlp:Extensions>{signed}</samlp:Extensions>{}",
                evil("_evil", sig)
            )),
            Why::Invalid,
            "one assertion",
        ),
        (
            "the signed one inside the unsigned one",
            a.response(&evil("_evil", signed)),
            Why::Invalid,
            "one assertion",
        ),
        (
            "only a nested assertion",
            a.response(&format!("<samlp:Extensions>{signed}</samlp:Extensions>")),
            Why::Invalid,
            "directly in the response",
        ),
        (
            "the signature moved to another assertion",
            a.response(&evil("_evil", sig)),
            Why::Invalid,
            "of another element",
        ),
        (
            "the signature moved, with the ID",
            a.response(&evil(id, sig)),
            Why::Invalid,
            "changed after",
        ),
        (
            "the ID twice",
            with(&good, "ID=\"_response\"", &format!("ID=\"{id}\"")),
            Why::Invalid,
            "same ID",
        ),
        (
            "the ID twice, spelt otherwise",
            with(
                &good,
                "<samlp:Status>",
                &format!("<samlp:Status Id=\"{id}\">"),
            ),
            Why::Invalid,
            "same ID",
        ),
        (
            "two signatures",
            with(&good, "<ds:Signature ", &format!("{sig}<ds:Signature ")),
            Why::Invalid,
            "more than one signature",
        ),
        (
            "an object in the signature",
            with(&good, "</ds:Signature>", "<ds:Object/></ds:Signature>"),
            Why::Invalid,
            "unexpected",
        ),
        (
            "a second subject inside the signature",
            with(
                &good,
                "</ds:Signature>",
                "<saml:Subject><saml:NameID>mallory</saml:NameID></saml:Subject></ds:Signature>",
            ),
            Why::Invalid,
            "unexpected",
        ),
        // ----- the signature itself -----
        (
            "no signature",
            plain.replace(SIGNATURE, ""),
            Why::Invalid,
            "not signed",
        ),
        (
            "only the response signed",
            {
                let r = plain.replace(SIGNATURE, "");
                let r = r.replacen("<samlp:Status>", &format!("{SIGNATURE}<samlp:Status>"), 1);
                idp.sign(&r, "_response")
            },
            Why::Invalid,
            "not signed",
        ),
        (
            "another key",
            TestIdp::new().answer(&a),
            Why::Invalid,
            "configured certificates",
        ),
        (
            "SHA-1 signature",
            info("xmldsig-more#ecdsa-sha256", "xmldsig-more#ecdsa-sha1"),
            Why::Invalid,
            "SHA-1",
        ),
        (
            "RSA with SHA-1",
            info(
                "http://www.w3.org/2001/04/xmldsig-more#ecdsa-sha256",
                "http://www.w3.org/2000/09/xmldsig#rsa-sha1",
            ),
            Why::Invalid,
            "SHA-1",
        ),
        (
            "SHA-1 digest",
            info(
                "http://www.w3.org/2001/04/xmlenc#sha256",
                "http://www.w3.org/2000/09/xmldsig#sha1",
            ),
            Why::Invalid,
            "SHA-1",
        ),
        (
            "an HMAC with the public key",
            info(
                "http://www.w3.org/2001/04/xmldsig-more#ecdsa-sha256",
                "http://www.w3.org/2001/04/xmldsig-more#hmac-sha256",
            ),
            Why::Invalid,
            "not supported",
        ),
        (
            "the key taken for one of another kind",
            info("#ecdsa-sha256", "#rsa-sha256"),
            Why::Invalid,
            "configured certificates",
        ),
        (
            "inclusive canonicalisation",
            info(
                &format!("CanonicalizationMethod Algorithm=\"{EXC_C14N}\""),
                "CanonicalizationMethod Algorithm=\"http://www.w3.org/TR/2001/REC-xml-c14n-20010315\"",
            ),
            Why::Invalid,
            "only exclusive",
        ),
        (
            "a transform that picks what is signed",
            info(ENVELOPED, "http://www.w3.org/TR/1999/REC-xpath-19991116"),
            Why::Invalid,
            "transforms",
        ),
        (
            "a reference to the whole document",
            info(&format!("URI=\"#{id}\""), "URI=\"\""),
            Why::Invalid,
            "another element",
        ),
        (
            "a reference by XPointer",
            info(
                &format!("URI=\"#{id}\""),
                &format!("URI=\"#xpointer(id('{id}'))\""),
            ),
            Why::Invalid,
            "another element",
        ),
        (
            "two references",
            {
                let i = sig.find("<ds:Reference").unwrap();
                let j = sig.find("</ds:Reference>").unwrap() + "</ds:Reference>".len();
                info(
                    "</ds:SignedInfo>",
                    &format!("{}</ds:SignedInfo>", &sig[i..j]),
                )
            },
            Why::Invalid,
            "exactly one reference",
        ),
        (
            "a digest of something else",
            info("<ds:DigestValue>", "<ds:DigestValue>AAAA"),
            Why::Invalid,
            "changed after",
        ),
        // ----- the XML -----
        (
            "a comment inside the NameID",
            with(&good, ">ada<", ">ada<!-- -->.evil<"),
            Why::Invalid,
            "comments",
        ),
        (
            "CDATA inside the NameID",
            with(&good, ">ada<", "><![CDATA[ada]]><"),
            Why::Invalid,
            "CDATA",
        ),
        (
            "a processing instruction",
            with(&good, ">ada<", ">ada<?x y?><"),
            Why::Invalid,
            "processing",
        ),
        (
            "a DTD with an entity",
            format!("<!DOCTYPE r [<!ENTITY e \"x\">]>{good}"),
            Why::Invalid,
            "DTD",
        ),
        (
            "an entity",
            with(&good, ">ada<", ">&e;<"),
            Why::Invalid,
            "entities",
        ),
        (
            "another encoding",
            format!("<?xml version=\"1.0\" encoding=\"UTF-16\"?>{good}"),
            Why::Invalid,
            "UTF-8",
        ),
        (
            "something after the end",
            format!("{good}<x/>"),
            Why::Invalid,
            "more than one root",
        ),
        (
            "cut short",
            good[..good.len() - 5].to_string(),
            Why::Invalid,
            "",
        ),
        // ----- what it says -----
        (
            "another issuer",
            changed(&|b| b.idp = "https://other.example".into()),
            Why::Invalid,
            "another issuer",
        ),
        (
            "another audience",
            changed(&|b| b.sp = "https://other.example/sp".into()),
            Why::Invalid,
            "Audience",
        ),
        (
            "no audience",
            edited(
                &format!(
                    "<saml:AudienceRestriction><saml:Audience>{SP}</saml:Audience>\
                          </saml:AudienceRestriction>"
                ),
                "",
            ),
            Why::Invalid,
            "Audience",
        ),
        (
            "a second audience restriction without this site",
            edited(
                "</saml:Conditions>",
                "<saml:AudienceRestriction><saml:Audience>x</saml:Audience>\
                 </saml:AudienceRestriction></saml:Conditions>",
            ),
            Why::Invalid,
            "Audience",
        ),
        (
            "a condition nobody knows",
            edited("</saml:Conditions>", "<saml:Condition/></saml:Conditions>"),
            Why::Invalid,
            "not supported",
        ),
        (
            "another recipient",
            changed(&|b| b.acs = "https://other.example/acs".into()),
            Why::Invalid,
            "Recipient",
        ),
        (
            "another destination",
            with(
                &good,
                &format!("Destination=\"{ACS}\""),
                "Destination=\"https://other.example/\"",
            ),
            Why::Invalid,
            "Destination",
        ),
        (
            "another request in the assertion",
            changed(&|b| b.request_id = "_other".into()),
            Why::Invalid,
            "InResponseTo differ",
        ),
        (
            "another request in the response",
            good.replacen("InResponseTo=\"_req\"", "InResponseTo=\"_other\"", 1),
            Why::Invalid,
            "InResponseTo differ",
        ),
        (
            "started at the provider",
            good.replacen(" InResponseTo=\"_req\"", "", 1),
            Why::NotAsked,
            "InResponseTo",
        ),
        (
            "started at the provider, says the assertion",
            edited(" InResponseTo=\"_req\" Recipient", " Recipient"),
            Why::NotAsked,
            "InResponseTo",
        ),
        (
            "expired",
            changed(&|b| {
                b.issued = minutes(-8);
                b.ends = minutes(-2)
            }),
            Why::Invalid,
            "expired",
        ),
        (
            "not yet",
            changed(&|b| {
                b.issued = minutes(2);
                b.ends = minutes(5)
            }),
            Why::Invalid,
            "future",
        ),
        (
            "older than any request",
            changed(&|b| b.issued = minutes(-12)),
            Why::Invalid,
            "too old",
        ),
        (
            "no end",
            edited(&format!(" NotOnOrAfter=\"{}\"/>", a.ends.iso()), "/>"),
            Why::Invalid,
            "no end",
        ),
        (
            "no sign-in in it",
            edited(
                &format!(
                    "<saml:AuthnStatement AuthnInstant=\"{}\"><saml:AuthnContext/>\
                          </saml:AuthnStatement>",
                    a.issued.iso()
                ),
                "",
            ),
            Why::Invalid,
            "AuthnStatement",
        ),
        (
            "a holder-of-key confirmation",
            edited("cm:bearer", "cm:holder-of-key"),
            Why::Invalid,
            "bearer",
        ),
        (
            "a transient NameID",
            changed(&|b| b.format = b.format.replace("persistent", "transient")),
            Why::NoPersistentId,
            "persistent",
        ),
        (
            "an address as the NameID",
            changed(&|b| {
                b.format = "urn:oasis:names:tc:SAML:1.1:nameid-format:emailAddress".into()
            }),
            Why::NoPersistentId,
            "persistent",
        ),
        (
            "a NameID for another site",
            edited(
                "<saml:NameID ",
                "<saml:NameID SPNameQualifier=\"https://other.example\" ",
            ),
            Why::NoPersistentId,
            "qualified",
        ),
        (
            "an empty NameID",
            changed(&|b| b.subject = " ".into()),
            Why::NoPersistentId,
            "1-255",
        ),
        (
            "two NameIDs",
            edited(
                "</saml:NameID>",
                "</saml:NameID><saml:NameID>x</saml:NameID>",
            ),
            Why::NoPersistentId,
            "more than one",
        ),
        (
            "encrypted",
            a.response(&format!(
                "<saml:EncryptedAssertion xmlns:saml=\"{}\"/>",
                super::response::SAML
            )),
            Why::Encrypted,
            "encrypt",
        ),
        (
            "the provider said no",
            with(&good, "status:Success", "status:Responder"),
            Why::ProviderFailed,
            "`Responder`",
        ),
        (
            "a request instead",
            with(&good, "samlp:Response", "samlp:AuthnRequest"),
            Why::Invalid,
            "not a SAML 2.0 response",
        ),
    ];
    for (what, xml, why, detail) in &table {
        match judge(xml, &keys, now) {
            Ok(v) => panic!("{what}: taken: {v:?}"),
            Err(e) => assert!(
                e.why == *why && e.detail.contains(detail),
                "{what}: {e:?}, not {why:?} `{detail}`"
            ),
        }
    }
    // The helpers' own changes don't break a signature.
    assert!(judge(&info(DS, DS), &keys, now).is_ok());
    assert!(judge(&edited("<saml:Issuer>", "<saml:Issuer>"), &keys, now).is_ok());
    // Within the clock allowance (a minute), on both sides.
    assert!(judge(&changed(&|b| b.issued = now.plus_seconds(50)), &keys, now).is_ok());
    assert!(judge(&changed(&|b| b.ends = now.minus_seconds(50)), &keys, now).is_ok());
    // While the provider changes its key, either certificate will do.
    let next = TestIdp::new();
    let both = [
        keys[0].clone(),
        Key::from_certificate(&next.certificate()).unwrap(),
    ];
    assert!(judge(&good, &both, now).is_ok());
    assert!(judge(&next.answer(&a), &both, now).is_ok());
}

/// Broken input never panics, and no change that is taken changes what the
/// answer says.
#[test]
fn mangled_responses_never_panic_or_say_something_else() {
    let idp = TestIdp::new();
    let keys = [Key::from_certificate(&idp.certificate()).unwrap()];
    let now = Timestamp::now();
    let a = Answer::new(IDP, SITE, "_req", "ada");
    let good = idp.answer(&a);
    let want = judge(&good, &keys, now).unwrap();
    let bits: &[&[u8]] = &[
        b"<",
        b">",
        b"&",
        b"&#",
        b"&#x0;",
        b"&#x110000;",
        b"&lt;",
        b"\"",
        b"'",
        b"/",
        b"=",
        b":",
        b"<!--",
        b"-->",
        b"<![CDATA[",
        b"]]>",
        b"<?",
        b"?>",
        b"<!DOCTYPE",
        b"xmlns=\"\"",
        b" xmlns:saml=\"x\"",
        b"\0",
        b"\xff",
        b"\xc3",
        b"\r\n",
        b"<a>",
        b"</a>",
        b"<a/>",
        b"\xef\xbb\xbf",
    ];
    // xorshift, seeded: a failure repeats.
    let mut x = 0x9e37_79b9_7f4a_7c15_u64;
    let mut below = |n: usize| {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        (x % n.max(1) as u64) as usize
    };
    let mut parsed = 0;
    for _ in 0..20_000 {
        let mut b = good.as_bytes().to_vec();
        for _ in 0..=below(3) {
            let at = below(b.len());
            match below(6) {
                0 => b[at] = below(256) as u8,
                1 => b.truncate(at),
                2 => {
                    b.remove(at);
                }
                3 => {
                    let bit = bits[below(bits.len())];
                    b.splice(at..at, bit.iter().copied());
                }
                4 => {
                    let to = (at + below(200)).min(b.len());
                    b.drain(at..to);
                }
                _ => {
                    let to = (at + below(400)).min(b.len());
                    let copy = b[at..to].to_vec();
                    let at = below(b.len());
                    b.splice(at..at, copy);
                }
            }
            if b.is_empty() {
                break;
            }
        }
        if Doc::parse(&b).is_ok() {
            parsed += 1;
        }
        if let Ok(xml) = std::str::from_utf8(&b)
            && let Ok(v) = judge(xml, &keys, now)
        {
            assert_eq!(v, want, "{xml}");
        }
    }
    // The changes are small enough to reach past the parser.
    assert!(parsed > 1000, "{parsed}");
    // Certificates too.
    let der = {
        use base64::Engine as _;
        base64::engine::general_purpose::STANDARD
            .decode(idp.certificate())
            .unwrap()
    };
    for _ in 0..20_000 {
        use base64::Engine as _;
        let mut b = der.clone();
        let at = below(b.len());
        b[at] = below(256) as u8;
        b.truncate(b.len() - below(3));
        let _ = Key::from_certificate(&base64::engine::general_purpose::STANDARD.encode(b));
    }
}

#[test]
fn documents_have_limits() {
    let refused = |xml: String, why: &str| {
        let e = Doc::parse(xml.as_bytes()).unwrap_err();
        assert!(e.contains(why), "{e}, not {why}");
    };
    refused("<a>".repeat(33) + &"</a>".repeat(33), "deeply");
    assert!(Doc::parse(("<a>".repeat(32) + &"</a>".repeat(32)).as_bytes()).is_ok());
    refused(
        format!("<r>{}</r>", "<a/>".repeat(5000)),
        "too many elements",
    );
    let attrs: String = (0..65).map(|n| format!(" a{n}=\"\"")).collect();
    refused(format!("<r{attrs}/>"), "too many attributes");
    refused(format!("<r>{}</r>", " ".repeat(256 * 1024)), "over 256 KiB");
    refused("<r a=\"1\" a=\"2\"/>".into(), "malformed");
    refused(
        "<r xmlns:a=\"u\" xmlns:b=\"u\" a:x=\"\" b:x=\"\"/>".into(),
        "twice",
    );
    refused("<a:r/>".into(), "not declared");
    refused("<r xmlns:a=\"\"/>".into(), "namespace");
    refused("<r>&#0;</r>".into(), "character reference");
    refused("<r>&#+65;</r>".into(), "character reference");
    refused("".into(), "cut short");
    refused("x<r/>".into(), "outside");
    // A long namespace that every element would repeat.
    let doc = format!(
        "<r xmlns:n=\"{}\">{}</r>",
        "u".repeat(100_000),
        "<n:a/>".repeat(1000)
    );
    let doc = Doc::parse(doc.as_bytes()).unwrap();
    assert!(doc.canonical(Doc::ROOT, None, &[]).is_err());
}

#[test]
fn providers_are_checked() {
    let one = format!(
        "[[saml]]\nname = \"campus\"\nlabel = \"Campus\"\nentity_id = \"{IDP}\"\n\
         sso_url = \"https://idp.example.edu/sso\"\ncertificates = [\"{}\"]\n",
        TestIdp::new().certificate()
    );
    let read = |t: &str| {
        #[derive(serde::Deserialize)]
        struct W {
            saml: Vec<ProviderConfig>,
        }
        let mut v = toml::from_str::<W>(t).unwrap().saml;
        check_providers(&mut v).map(|()| v)
    };
    let v = read(&one).unwrap();
    assert!(!v[0].create_accounts);
    assert_eq!(v[0].keys.len(), 1);
    assert_eq!(v[0].identity_issuer(), format!("saml:{IDP}"));
    let pem = include_str!("fixtures/rsa.crt");
    assert!(
        read(&with(
            &one,
            "certificates = [",
            &format!("certificates = [\"\"\"{pem}\"\"\", ")
        ))
        .is_ok()
    );
    for (from, to, why) in [
        ("\"campus\"", "\"Campus\"", "name must be"),
        ("\"Campus\"", "\"\"", "label"),
        (IDP, "", "entity_id"),
        (IDP, "a b", "entity_id"),
        (
            "https://idp.example.edu/sso",
            "http://idp.example.edu/sso",
            "sso_url",
        ),
        (
            "https://idp.example.edu/sso",
            "https://u:p@idp.example.edu/sso",
            "sso_url",
        ),
        (
            "https://idp.example.edu/sso",
            "https://idp.example.edu/sso#x",
            "sso_url",
        ),
        (
            "certificates = [\"",
            "certificates = [\"AAAA",
            "certificate 1",
        ),
        (
            "certificates = [\"",
            "certificates = [\"-----BEGIN PRIVATE KEY-----",
            "certificate 1",
        ),
        (
            "certificates = [",
            "email_attribute = \"\"\ncertificates = [",
            "email_attribute",
        ),
    ] {
        let e = read(&with(&one, from, to)).unwrap_err().to_string();
        assert!(e.contains(why), "{to}: {e}");
    }
    let e = read(&format!("{one}{one}")).unwrap_err().to_string();
    assert!(e.contains("this name"), "{e}");
    let e = read(&format!("{one}{}", one.replace("\"campus\"", "\"two\"")));
    assert!(e.unwrap_err().to_string().contains("same entity_id"));
}

/// Identifiers and addresses count only in the provider's own scopes.
#[test]
fn scoped_identifiers_stay_in_their_scope() {
    use super::{EPPN, PAIRWISE_ID, SUBJECT_ID};
    let idp = TestIdp::new();
    let keys = [Key::from_certificate(&idp.certificate()).unwrap()];
    let scopes = ["a.example".to_string()];
    let ask = |subject, email_attribute, scopes: &[String], email: &str, more: &[(&str, &str)]| {
        let mut a = Answer::new(IDP, SITE, "_req", "ada");
        a.format = a.format.replace("persistent", "transient");
        a.email = email.into();
        let own = |(n, v): &(&str, &str)| (n.to_string(), v.to_string());
        a.attributes = more.iter().map(own).collect();
        let doc = Doc::parse(idp.answer(&a).as_bytes()).unwrap();
        let e = Expect {
            idp: IDP,
            keys: &keys,
            sp: SP,
            acs: ACS,
            email_attribute,
            groups_attribute: Some("urn:groups"),
            name_attribute: "urn:oid:2.16.840.1.113730.3.1.241",
            now: Timestamp::now(),
            request_minutes: 10,
            subject,
            scopes,
            scoped_email: true,
        };
        check(&doc, &e).map(|v| v.claims)
    };
    let mail = "urn:oid:0.9.2342.19200300.100.1.3";
    let mut seen = std::collections::BTreeSet::new();
    for (subject, name) in [
        (Subject::PairwiseId, PAIRWISE_ID),
        (Subject::SubjectId, SUBJECT_ID),
        (Subject::Eppn, EPPN),
    ] {
        let id = |v: &str| ask(subject, mail, &scopes, "ada@a.example", &[(name, v)]);
        let c = id("ada1@a.example").unwrap();
        // Compared whatever the case, and not kept readable.
        assert_eq!(c.subject, id("ADA1@A.example").unwrap().subject);
        assert_ne!(c.subject, id("ada2@a.example").unwrap().subject);
        assert!(c.subject.starts_with(subject.as_str()), "{}", c.subject);
        assert!(!c.subject.contains("ada1"), "{}", c.subject);
        // The same text in another attribute is another identity.
        assert!(seen.insert(c.subject));
        for bad in [
            "ada1@b.example",
            "ada1@x.a.example",
            "ada1@a.example@b.example",
            "ada1@b.example@a.example",
            "ada1",
            "@a.example",
        ] {
            let e = id(bad).unwrap_err();
            assert_eq!(e.why, Why::Invalid, "{bad}");
            assert!(e.detail.contains("not in a scope"), "{bad}: {e:?}");
        }
        let none = ask(subject, mail, &[], "x", &[(name, "ada1@a.example")]);
        assert!(none.unwrap_err().detail.contains("it has none"));
        // None, or a choice of them: nobody.
        let e = ask(subject, mail, &scopes, "x", &[]).unwrap_err();
        assert_eq!(e.why, Why::NoPersistentId);
        let two = [(name, "ada1@a.example"), (name, "bob1@a.example")];
        let e = ask(subject, mail, &scopes, "x", &two).unwrap_err();
        assert_eq!(e.why, Why::NoPersistentId);
    }
    // An address of somebody else's domain is shown, never taken as checked.
    let address = |v: &str| {
        let id = [(PAIRWISE_ID, "ada1@a.example")];
        let c = ask(Subject::PairwiseId, mail, &scopes, v, &id).unwrap();
        c.email_verified
    };
    assert!(address("ada@a.example") && address("ada@Mail.A.example"));
    assert!(!address("ada@b.example") && !address("ada@xa.example") && !address("a.example"));
    // An identifier used as the address keeps its rule.
    let id = [(PAIRWISE_ID, "ada1@a.example"), (EPPN, "ada@b.example")];
    let c = ask(Subject::PairwiseId, EPPN, &scopes, "x", &id).unwrap();
    assert_eq!((c.email, c.email_verified), (None, false));
}
