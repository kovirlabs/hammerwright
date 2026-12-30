//! Federation metadata without a network or a database: what is taken from
//! it, and a table of documents that must be refused.

use engine_db::Timestamp;

use super::cert::Key;
use super::metadata::{Entity, Found, Wanted, find};
use super::testidp::{Member, SIGNATURE, TestIdp, aggregate};
use super::xml::{Doc, Node, Part, Sink, stream};
use super::{FederationConfig, check_federations, check_providers};

const FED: &str = "https://federation.example";

fn key(of: &TestIdp) -> Key {
    Key::from_certificate(&of.certificate()).unwrap()
}

fn look(xml: &str, keys: &[Key], ids: &[&str], by: &[&str]) -> Result<Found, String> {
    let own = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    let (entities, authorities) = (own(ids), own(by));
    let wanted = Wanted {
        entities: &entities,
        authorities: &authorities,
    };
    find(xml.as_bytes(), keys, wanted, Timestamp::now())
}

fn ids(f: &Found) -> Vec<&str> {
    f.entities.iter().map(|e| e.entity_id.as_str()).collect()
}

/// Every byte of a document's canonical form as it is streamed.
struct Whole(Vec<u8>, Vec<String>);

impl Sink for Whole {
    fn container(&self, doc: &Doc, at: Node) -> bool {
        doc.is(at, "urn:c", "c")
    }
    fn part(&mut self, doc: &Doc, at: Node) -> Result<Part, String> {
        Ok(match doc.is(at, "urn:c", "sig") {
            true => Part::Signature(self.1.clone()),
            false => Part::Content,
        })
    }
    fn canonical(&mut self, bytes: &[u8]) {
        self.0.extend(bytes);
    }
}

#[test]
fn a_stream_has_the_canonical_form_of_the_whole() {
    let doc = "<?xml version=\"1.0\"?><p:c xmlns:p=\"urn:c\" xmlns=\"urn:d\" xmlns:u=\"urn:u\" \
               b=\"1\" a=\"&quot;&#9;\"> one\r\n<p:sig><x/></p:sig> two &amp; <e u:y=\"1\" x=\"2\"/>\
               <p:c xmlns:u=\"urn:v\"><u:e><u:e xmlns=\"\"><f/></u:e></u:e> three <p:c/></p:c>\
               <p:c xmlns=\"\"><f/>t</p:c><e xmlns:u=\"urn:w\"><u:g/></e>&gt;</p:c>";
    for prefixes in [vec![], vec!["u"], vec!["", "u"], vec!["p", "none"]] {
        let prefixes: Vec<String> = prefixes.into_iter().map(str::to_string).collect();
        let whole = Doc::parse(doc.as_bytes()).unwrap();
        let sig = whole.by_local("sig");
        let want = whole.canonical(Doc::ROOT, sig, &prefixes).unwrap();
        let mut got = Whole(Vec::new(), prefixes);
        stream(doc.as_bytes(), &mut got).unwrap();
        assert_eq!(
            String::from_utf8(got.0).unwrap(),
            String::from_utf8(want).unwrap()
        );
    }
}

/// Made with lxml (libxml2) and OpenSSL, the keys thrown away: comments, a
/// group in the group, prefixes to include.
#[test]
fn other_softwares_metadata_holds() {
    let xml = include_str!("fixtures/federation.xml");
    let keys = [Key::from_certificate(include_str!("fixtures/federation.crt")).unwrap()];
    let now = Timestamp::parse("2026-12-30T10:00:00Z").unwrap();
    let authorities = ["https://fed.example".to_string()];
    let wanted = Wanted {
        entities: &[],
        authorities: &authorities,
    };
    let f = find(xml.as_bytes(), &keys, wanted, now).unwrap();
    let [e] = &f.entities[..] else {
        panic!("{f:?}");
    };
    assert_eq!(e.entity_id, "https://idp.example.edu/idp");
    // A comment does not cut a text short.
    assert_eq!(e.name, "Example University é");
    assert!(e.search.contains("universidad & ejemplo"), "{}", e.search);
    assert_eq!(e.sso_url, "https://idp.example.edu/sso?a=1&b=2");
    assert_eq!(e.scopes, ["example.edu"]);
    assert_eq!(e.keys.len(), 2);
    assert_eq!(e.until.iso(), "2027-01-14T10:00:00Z");
    for (from, to) in [
        ("idp.example.edu/sso", "idp.example.net/sso"),
        ("text &gt; more", "text &gt; less"),
        (" tail", " tale"),
        ("urn:unused", "urn:unusex"),
        ("2027-01-14", "2027-02-14"),
    ] {
        assert!(xml.contains(from), "{from}");
        let e = find(xml.replacen(from, to, 1).as_bytes(), &keys, wanted, now).unwrap_err();
        assert!(e.contains("changed after"), "{from}: {e}");
    }
    let late = Timestamp::parse("2027-01-14T10:00:00Z").unwrap();
    let e = find(xml.as_bytes(), &keys, wanted, late).unwrap_err();
    assert!(e.contains("expired"), "{e}");
}

#[test]
fn only_allowed_identity_providers_are_taken() {
    let (fed, idp, next) = (TestIdp::new(), TestIdp::new(), TestIdp::new());
    let until = Timestamp::now().plus_minutes(60);
    let mut a = Member::new("a.example", "University A", &idp);
    // Both keys while it changes them.
    a.certificates.push(next.certificate());
    let b = Member::new("b.example", "University B", &idp);
    let mut other = Member::new("c.example", "University C", &idp);
    other.authority = "https://elsewhere.example".into();
    let all = [&a, &b, &other].map(Member::listed).concat();
    let doc = fed.sign_metadata(&aggregate(&all, until));
    let keys = [key(&fed)];

    let f = look(&doc, &keys, &[&a.entity_id], &[]).unwrap();
    assert_eq!(
        f.entities,
        [Entity {
            entity_id: a.entity_id.clone(),
            name: "University A".into(),
            search: "university a\na.example\nhttps://idp.a.example/idp\n".into(),
            listed: true,
            sso_url: a.sso_url.clone(),
            keys: vec![key(&idp), key(&next)],
            scopes: vec!["a.example".into()],
            until: Timestamp::parse(&until.iso()).unwrap(),
        }]
    );
    let f = look(&doc, &keys, &[], &[FED]).unwrap();
    assert_eq!(ids(&f), [&a.entity_id, &b.entity_id]);
    let f = look(&doc, &keys, &[&other.entity_id], &[FED]).unwrap();
    assert_eq!(f.entities.len(), 3);
    assert!(look(&doc, &keys, &["x"], &[]).unwrap().entities.is_empty());
    // The federation changes its own key too.
    look(&doc, &[key(&idp), key(&fed)], &[], &[FED]).unwrap();

    // One that can't be used is left out alone, and named if it was asked for.
    let one = |change: &dyn Fn(&str) -> String| {
        let inner = change(&a.listed()) + &b.listed();
        let doc = fed.sign_metadata(&aggregate(&inner, until));
        let f = look(&doc, &keys, &[&a.entity_id, &b.entity_id], &[]).unwrap();
        assert!(ids(&f).contains(&b.entity_id.as_str()));
        (f.entities.len() == 2, f)
    };
    let swap = |from: &'static str, to: &'static str| {
        move |s: &str| {
            assert!(s.contains(from), "{from}");
            s.replace(from, to)
        }
    };
    for (from, to, why) in [
        (
            "https://idp.a.example/sso",
            "http://idp.a.example/sso",
            "sign-on",
        ),
        ("https://idp.a.example/sso", "https://x;y/sso", "sign-on"),
        ("HTTP-Redirect", "HTTP-POST", "sign-on"),
        ("use=\"signing\"", "use=\"encryption\"", "signing keys"),
        ("X509Certificate>", "KeyName>", "signing keys"),
        ("SAML:2.0:protocol", "SAML:1.1:protocol", "no SAML 2.0"),
        (
            "<md:IDPSSODescriptor",
            "<md:IDPSSODescriptor validUntil=\"2026-01-01T00:00:00Z\"",
            "expired",
        ),
    ] {
        let (both, f) = one(&swap(from, to));
        assert!(!both, "{to}");
        assert!(f.unusable[0].contains(why), "{to}: {:?}", f.unusable);
    }
    // A chain of certificates doesn't make its issuer's key count.
    let chain = |s: &str| {
        let end = "</ds:X509Certificate></ds:X509Data>";
        let more = format!(
            "</ds:X509Certificate><ds:X509Certificate>{}{end}",
            fed.certificate()
        );
        s.replacen(end, &more, 1)
    };
    let (both, f) = one(&chain);
    assert!(both);
    assert_eq!(f.entities[0].keys, [key(&next)]);
    // Patterns are no scopes.
    let (_, f) = one(&swap("regexp=\"false\"", "regexp=\"true\""));
    assert!(f.entities[0].scopes.is_empty());
    // An entity's own end counts when it is nearer.
    let soon = Timestamp::now().plus_minutes(5).iso();
    let (_, f) = one(&|s| s.replacen(" entityID", &format!(" validUntil=\"{soon}\" entityID"), 1));
    assert_eq!(f.entities[0].until.iso(), soon);
    let hide = "<md:Extensions><at:EntityAttributes \
                xmlns:at=\"urn:oasis:names:tc:SAML:metadata:attribute\"><s:Attribute \
                xmlns:s=\"urn:oasis:names:tc:SAML:2.0:assertion\"><s:AttributeValue>\
                http://refeds.org/category/hide-from-discovery</s:AttributeValue></s:Attribute>\
                </at:EntityAttributes>";
    let (_, f) = one(&|s| s.replacen("<md:Extensions>", hide, 1));
    assert!(!f.entities[0].listed);
}

#[test]
fn hostile_metadata_is_refused() {
    let (fed, idp, evil) = (TestIdp::new(), TestIdp::new(), TestIdp::new());
    let until = Timestamp::now().plus_minutes(60);
    let a = Member::new("a.example", "University A", &idp);
    let mut fake = a.clone();
    fake.certificates = vec![evil.certificate()];
    let keys = [key(&fed)];
    let plain = aggregate(&a.listed(), until);
    let good = fed.sign_metadata(&plain);
    let check = |xml: &str| look(xml, &keys, &[&a.entity_id], &[]);
    assert_eq!(check(&good).unwrap().entities.len(), 1);
    let sig_at = good.find("<ds:Signature ").unwrap();
    let sig_end = good.find("</ds:Signature>").unwrap() + "</ds:Signature>".len();
    let sig = &good[sig_at..sig_end];
    let bare = plain.replace(SIGNATURE, "");
    let open = &plain[..plain.find(SIGNATURE).unwrap()];
    let close = "</md:EntitiesDescriptor>";
    let evil_open = open.replace("_federation", "_evil");
    let past = Timestamp::now().minus_minutes(1);

    let cases: Vec<(&str, String, &str)> = vec![
        ("unsigned", bare.clone(), "not signed"),
        ("empty", format!("{open}{close}"), "not signed"),
        (
            "by another",
            evil.sign_metadata(&plain),
            "configured certificates",
        ),
        (
            "expired",
            fed.sign_metadata(&aggregate(&a.listed(), past)),
            "expired",
        ),
        (
            "without an end",
            fed.sign_metadata(&plain.replace("validUntil", "validuntil")),
            "validUntil",
        ),
        (
            "its end moved",
            good.replace(&until.iso(), &until.plus_minutes(60).iso()),
            "changed after",
        ),
        (
            "another key",
            good.replace(&idp.certificate(), &evil.certificate()),
            "changed after",
        ),
        (
            "an entity more",
            good.replace(close, &format!("{}{close}", fake.listed())),
            // Whichever is seen first.
            "",
        ),
        (
            "an entity less",
            format!("{open}{sig}{close}"),
            "changed after",
        ),
        (
            "text more",
            good.replace(close, &format!(" {close}")),
            "changed after",
        ),
        (
            "the signature last",
            bare.replace(close, &format!("{sig}{close}")),
            "not signed",
        ),
        (
            "signed twice",
            good.replace(close, &format!("{sig}{close}")),
            "more than one signature",
        ),
        // Wrapping: the signed document somewhere in an unsigned one.
        (
            "the signed one inside",
            format!("{evil_open}{}{good}{close}", fake.listed()),
            "not signed",
        ),
        (
            "the signed one inside, first",
            format!("{evil_open}{good}{}{close}", fake.listed()),
            "not signed",
        ),
        (
            "its signature taken out",
            format!("{evil_open}{sig}{}{bare}{close}", fake.listed()),
            "another element",
        ),
        (
            "its signature and ID taken",
            format!("{open}{sig}{}{bare}{close}", fake.listed()),
            "",
        ),
        (
            "the signed one in the signature",
            format!(
                "{open}{}{}{close}",
                sig.replace(
                    "</ds:Signature>",
                    &format!("<ds:Object>{bare}</ds:Object></ds:Signature>")
                ),
                fake.listed()
            ),
            "something unexpected",
        ),
        (
            "an entity there twice",
            fed.sign_metadata(&aggregate(&(fake.listed() + &a.listed()), until)),
            "twice",
        ),
        (
            "two documents",
            format!("{good}{good}"),
            "more than one root",
        ),
        ("a DTD", format!("<!DOCTYPE x>{good}"), "DTD"),
        ("no metadata", "<x/>".into(), "not SAML 2.0 metadata"),
        ("nothing", String::new(), "cut short"),
    ];
    for (what, xml, why) in &cases {
        let e = check(xml).expect_err(what);
        assert!(e.contains(why), "{what}: {e}");
    }
    // Comments don't change what was signed, nor what is read.
    let e = check(&good.replace("University A", "Univer<!-- x -->sity A")).unwrap();
    assert_eq!(e.entities[0].name, "University A");
    // Cut anywhere, it is nothing.
    for n in (0..good.len()).step_by(7) {
        assert!(check(&good[..n]).is_err(), "{n}");
    }

    // One entity at a time.
    let one = a.answer(&fed, until);
    assert_eq!(check(&one).unwrap().entities[0].keys, [key(&idp)]);
    for (xml, why) in [
        (a.descriptor("").replace(SIGNATURE, ""), "not signed"),
        (a.answer(&evil, until), "configured certificates"),
        (a.answer(&fed, past), "expired"),
        (
            one.replace("idp.a.example/sso", "x.example/sso"),
            "changed after",
        ),
        // Its signature is not the group's.
        (format!("{open}{one}{close}"), "not signed"),
    ] {
        let e = check(&xml).unwrap_err();
        assert!(e.contains(why), "{why}: {e}");
    }
}

#[test]
fn parts_have_limits() {
    let fed = TestIdp::new();
    let keys = [key(&fed)];
    let until = Timestamp::now().plus_minutes(60);
    let good = fed.sign_metadata(&aggregate("", until));
    let close = "</md:EntitiesDescriptor>";
    let refused = |inner: String| {
        let xml = good.replace(close, &format!("{inner}{close}"));
        look(&xml, &keys, &[], &[FED]).unwrap_err()
    };
    let mb = "x".repeat(1024 * 1024);
    for part in [
        format!("<x>{mb}{mb}</x>"),
        format!("<x a=\"{mb}{mb}\"/>"),
        format!("<!--{mb}{mb}-->"),
        format!("{mb}{mb}"),
    ] {
        let e = refused(part);
        assert!(e.contains("one part of the document"), "{e}");
    }
    assert!(refused("<x>".repeat(40)).contains("deeply"));
    assert!(refused(format!("<x>{}</x>", "<y/>".repeat(40_000))).contains("too many elements"));
    // Many parts are no large part: 8 MiB in all.
    let e = refused(format!("<x>{}</x>", &mb[..65536]).repeat(128));
    assert!(e.contains("changed after"), "{e}");
}

#[test]
fn federations_are_checked() {
    let cert = TestIdp::new().certificate();
    let check = |more: &str, provider: &str| {
        #[derive(serde::Deserialize)]
        struct W {
            f: Vec<FederationConfig>,
            #[serde(default)]
            p: Vec<super::ProviderConfig>,
        }
        let mut w: W = toml::from_str(&format!(
            "[[f]]\nname = \"fed\"\nlabel = \"Fed\"\nsigning_certificates = [\"{cert}\"]\n{more}\n\
             {provider}"
        ))
        .map_err(|e| e.to_string())?;
        check_providers(&mut w.p).map_err(|e| e.to_string())?;
        check_federations(&mut w.f, &w.p).map_err(|e| e.to_string())
    };
    let url = "metadata_url = \"https://fed.example/all.xml\"";
    let ids = "entities = [\"https://idp.a.example/idp\"]";
    let by = "registration_authorities = [\"https://fed.example\"]";
    check(&format!("{url}\n{ids}\n{by}"), "").unwrap();
    check(&format!("mdq_url = \"https://mdq.example/\"\n{ids}"), "").unwrap();
    check(&format!("metadata_file = \"fed.xml\"\n{by}"), "").unwrap();
    let same = format!(
        "[[p]]\nname = \"fed\"\nlabel = \"P\"\nentity_id = \"x\"\nsso_url = \"https://x.example/\"\n\
         certificates = [\"{cert}\"]"
    );
    for (more, provider, why) in [
        (url.to_string(), "", "whose people"),
        (ids.to_string(), "", "one of metadata_file"),
        (
            format!("{url}\nmetadata_file = \"x\"\n{ids}"),
            "",
            "one of metadata_file",
        ),
        (
            format!("mdq_url = \"https://mdq.example/\"\n{ids}\n{by}"),
            "",
            "can't list",
        ),
        (
            format!("metadata_url = \"http://fed.example/\"\n{ids}"),
            "",
            "https://",
        ),
        (
            format!("{url}\n{ids}\nrefresh_minutes = 1"),
            "",
            "refresh_minutes",
        ),
        (format!("{url}\n{ids}\nsubject = \"mail\""), "", "mail"),
        (format!("{url}\n{ids}"), &same, "has this name"),
    ] {
        let e = check(&more, provider).unwrap_err();
        assert!(e.contains(why), "{why}: {e}");
    }
    // A scoped identifier needs scopes to check it with.
    let scoped = same.replace("name = \"fed\"", "name = \"p\"\nsubject = \"pairwise-id\"");
    let e = check(&format!("{url}\n{ids}"), &scoped).unwrap_err();
    assert!(e.contains("scopes must list"), "{e}");
}
