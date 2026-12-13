use super::*;
use crate::testing::{verify_dkim, verify_dkim_with};

const PKCS8: &str = include_str!("../../tests/fixtures/dkim/test-key-pkcs8.pem");
const PKCS1: &str = include_str!("../../tests/fixtures/dkim/test-key-pkcs1.pem");
const PUBLIC: &str = include_str!("../../tests/fixtures/dkim/test-key-public.pem");
const EC: &str = include_str!("../../tests/fixtures/dkim/test-key-ec.pem");
const RFC8463_KEY: &str = include_str!("../../tests/fixtures/dkim/rfc8463-rsa-1024.pem");
const RFC8463: &[u8] = include_bytes!("../../tests/fixtures/dkim/rfc8463-message.eml");
const RFC8463_RECORD: &str = "v=DKIM1; k=rsa; p=MIGfMA0GCSqGSIb3DQEBAQUAA4GNADCBiQKBgQDkHlOQoBTzWR\
    iGs5V6NpP3idY6Wk08a5qhdR6wy5bdOKb2jLQiY/J16JYi0Qvx/byYzCNb3W91y3FutAC\
    DfzwQ/BC/e/8uBsCR+yz1Lxj+PL6lHvqMKrM3rG4hstT5QjvHO9PzoxZyVYLzBfO2EeC3\
    Ip3G+2kryOTIKT+l/K4w3QIDAQAB";

fn signer() -> Signer {
    Signer::new(Key::from_pem(PKCS8).unwrap(), "Example.Test", "hw1").unwrap()
}

/// Sign `message`, check it and hand it back.
fn signed(message: &[u8]) -> Vec<u8> {
    let s = signer();
    let out = s.sign(message).unwrap();
    assert!(out.ends_with(message), "the message itself is unchanged");
    verify_dkim(&out, "hw1", &s.key.record())
        .unwrap_or_else(|e| panic!("{e}: {}", String::from_utf8_lossy(&out)));
    out
}

fn check(message: &[u8]) -> Result<()> {
    verify_dkim(message, "hw1", &signer().key.record())
}

fn replace(message: &[u8], from: &str, to: &str) -> Vec<u8> {
    let at = message
        .windows(from.len())
        .rposition(|w| w == from.as_bytes())
        .expect("there");
    [&message[..at], to.as_bytes(), &message[at + from.len()..]].concat()
}

fn relaxed_head(head: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    for f in fields(head).unwrap() {
        relaxed_field(&f, &mut out);
        out.extend_from_slice(b"\r\n");
    }
    out
}

/// RFC 6376, section 3.4.5, example 1.
#[test]
fn the_rfc_6376_example() {
    let m = b"A: X\r\nB : Y\t\r\n\tZ  \r\n\r\n C \r\nD \t E\r\n\r\n\r\n";
    let (head, body) = split(m);
    assert_eq!(relaxed_head(head), b"a:X\r\nb:Y Z\r\n");
    assert_eq!(relaxed_body(body), b" C\r\nD E\r\n");
}

#[test]
fn bodies() {
    for (body, want) in [
        (&b""[..], &b""[..]),
        (b"\r\n", b""),
        (b"\r\n\r\n \t\r\n", b""),
        (b"no line end", b"no line end\r\n"),
        (b"a\r\n\r\n\r\nb\r\n \r\n", b"a\r\n\r\n\r\nb\r\n"),
        (b"\r\n\r\na", b"\r\n\r\na\r\n"),
        (b"a \t \tb \t\r\n", b"a b\r\n"),
        // Only CRLF ends a line.
        (b"a\nb\rc\r\n", b"a\nb\rc\r\n"),
        (b"\xff\xc3\xa9  \x00\r\n", b"\xff\xc3\xa9 \x00\r\n"),
    ] {
        assert_eq!(relaxed_body(body), want, "{:?}", body.escape_ascii());
    }
    // RFC 6376, 3.4.4: the SHA-256 of an empty body.
    let h = ring::digest::digest(&ring::digest::SHA256, &relaxed_body(b"\r\n"));
    assert_eq!(
        B64.encode(h),
        "47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU="
    );
}

/// The published example of RFC 8463, appendix A: our canonical form is
/// the one its signature covers.
#[test]
fn the_rfc_8463_signature() {
    let alg = &ring::signature::RSA_PKCS1_1024_8192_SHA256_FOR_LEGACY_USE_ONLY;
    verify_dkim_with(RFC8463, "test", RFC8463_RECORD, alg).unwrap();

    let (head, body) = split(RFC8463);
    let bh = ring::digest::digest(&ring::digest::SHA256, &relaxed_body(body));
    assert_eq!(
        B64.encode(bh),
        "2jUSOH9NhtVGCQWNr9BrIAPreKQjO6Sn7XIkfJVOzv8="
    );
    let fs = fields(head).unwrap();
    let own = std::str::from_utf8(fs[1].value).unwrap();
    let (before, b) = own.split_once(" b=").unwrap();
    let names = [
        "from",
        "to",
        "subject",
        "date",
        "message-id",
        "from",
        "subject",
        "date",
    ];
    let data = signed_data(
        &fs,
        &names,
        format!("DKIM-Signature:{before} b=").as_bytes(),
    )
    .unwrap();
    let (_, p) = RFC8463_RECORD.split_once("p=").unwrap();
    // The 1024-bit SubjectPublicKeyInfo's header is 22 bytes.
    let spki = B64.decode(p).unwrap();
    let b: String = b.split_whitespace().collect();
    ring::signature::UnparsedPublicKey::new(alg, &spki[22..])
        .verify(&data, &B64.decode(b).unwrap())
        .unwrap();
    assert_eq!(super::spki(&spki[22..]), spki);
}

#[test]
fn signed_messages_verify() {
    let long = "x".repeat(5000);
    let head = "From: Site <noreply@example.test>\r\nTo: a@example.test\r\nSubject: Hi\r\n";
    for body in [
        "\r\nHello.\r\n".to_string(),
        "\r\nHello.\r\n\r\n\r\n".to_string(),
        "\r\nno line end".to_string(),
        "\r\n".to_string(),
        String::new(),
        format!("\r\n{long}  {long}\r\n.\r\n..\r\n"),
        "\r\nGrüße  aus\tKöln \r\n  für dich\r\n".to_string(),
    ] {
        signed(format!("{head}{body}").as_bytes());
    }
    // 8-bit bytes that are not UTF-8.
    signed(&[head.as_bytes(), b"\r\nGr\xfc\xdfe \xff\r\n"].concat());
    // Folded, oddly spaced and empty fields.
    signed(
        b"FROM :\tSite\r\n  <noreply@example.test>  \r\nSubject: =?utf-8?b?R3I=?=\r\n \
          =?utf-8?b?R3I=?=\r\nCc:\r\nContent-Type: multipart/alternative;\r\n\tboundary=\"b\"\r\n\r\nx",
    );
}

#[test]
fn the_signature_field() {
    let m = b"From: noreply@example.test\r\nTo: a@example.test\r\nX-Other: 1\r\n\
        List-Unsubscribe: <https://example.test/u>\r\nList-Unsubscribe-Post: List-Unsubscribe=One-Click\r\n\
        Message-ID: <1@example.test>\r\nDate: Thu, 10 Dec 2026 00:00:00 +0000\r\nSubject: Hi\r\n\r\nx\r\n";
    let out = signer().sign_at(m, 1_797_000_000).unwrap();
    check(&out).unwrap();
    let head = String::from_utf8(out[..out.len() - m.len()].to_vec()).unwrap();
    assert!(head.lines().all(|l| l.len() <= 78), "{head}");
    let flat: String = head.split_whitespace().collect();
    assert!(
        flat.starts_with(
            "DKIM-Signature:v=1;a=rsa-sha256;c=relaxed/relaxed;d=example.test;s=hw1;t=1797000000;\
             h=From:From:To:Subject:Date:Message-ID:List-Unsubscribe:List-Unsubscribe-Post;bh="
        ),
        "{flat}"
    );
    assert!(!flat.contains(";l="));
}

#[test]
fn changes_are_caught() {
    let out = signed(
        b"Received: x\r\nFrom: noreply@example.test\r\nTo: a@example.test\r\nTo: b@example.test\r\n\
          Subject: Pay 10 euros\r\n\r\nPay here.\r\n",
    );
    for (from, to) in [
        ("Pay here.", "Pay there."),
        ("Pay here.\r\n", "Pay here.\r\nAnd here.\r\n"),
        ("10 euros", "99 euros"),
        ("From: noreply@", "From: other@"),
        ("To: a@", "To: c@"),
        ("To: b@", "To: c@"),
        ("To: a@example.test\r\n", ""),
        // A second From, above or below the real one.
        ("From: ", "From: evil@example.test\r\nFrom: "),
        ("Subject: ", "From: evil@example.test\r\nSubject: "),
        // Another instance of a signed field, below the signed ones.
        ("Subject: ", "To: c@example.test\r\nSubject: "),
        // The signature's own tags.
        ("d=example.test", "d=other.test"),
    ] {
        assert!(
            check(&replace(&out, from, to)).is_err(),
            "{from:?} -> {to:?}"
        );
    }
    // What a relay may do: respace, refold, add its own fields.
    for (from, to) in [
        ("Pay 10 euros", "Pay 10\r\n\teuros "),
        ("Pay here.\r\n", "Pay  here. \r\n\r\n"),
        ("Received: x", "Received: y\r\nReceived: x"),
    ] {
        check(&replace(&out, from, to)).unwrap();
    }
    // A key that is not the published one.
    assert!(verify_dkim(&out, "hw2", &signer().key.record()).is_err());
}

#[test]
fn messages_that_cannot_be_signed() {
    let s = signer();
    assert!(s.sign(b"To: a@example.test\r\n\r\nx").is_err(), "no From");
    assert!(s.sign(b"From: a@example.test\r\nbroken\r\n\r\nx").is_err());
    let key = || Key::from_pem(PKCS8).unwrap();
    assert!(Signer::new(key(), "köln.test", "hw1").is_err());
    assert!(Signer::new(key(), "a.test; x=1", "hw1").is_err());
    assert!(Signer::new(key(), "a.test", "hw1\r\n").is_err());
    assert!(Signer::new(key(), "", "hw1").is_err());
}

#[test]
fn keys_in_both_formats_publish_what_openssl_writes() {
    let want: String = pem_block(PUBLIC).unwrap().1.split_whitespace().collect();
    for pem in [PKCS8, PKCS1, &PKCS8.replace('\n', "\r\n")] {
        let k = Key::from_pem(pem).unwrap();
        assert_eq!(k.record(), format!("v=DKIM1; k=rsa; p={want}"));
        // The stored form is the block alone, and reads back.
        assert!(k.expose_pem().starts_with("-----BEGIN "));
        assert!(!k.expose_pem().contains("TEST KEY"));
        let again = Key::from_pem(k.expose_pem()).unwrap();
        assert_eq!(again.record(), k.record());
        assert_eq!(again.expose_pem(), k.expose_pem());
    }
}

#[test]
fn refused_keys_say_why_and_quote_nothing() {
    let secret: String = pem_block(PKCS8).unwrap().1.split_whitespace().collect();
    let damaged = PKCS8.replacen(&secret[70..90], "!!!!!!!!!!!!!!!!!!!!", 1);
    // A changed private part: still well formed, but not a key pair.
    let mut der = B64.decode(&secret).unwrap();
    let at = der.len() - 40;
    der[at] ^= 1;
    let inconsistent = format!(
        "-----BEGIN PRIVATE KEY-----\n{}\n-----END PRIVATE KEY-----\n",
        B64.encode(der)
    );
    let encrypted = PKCS1.replace(
        "BEGIN RSA PRIVATE KEY-----\n",
        "BEGIN RSA PRIVATE KEY-----\nProc-Type: 4,ENCRYPTED\n\n",
    );
    for (pem, want) in [
        (RFC8463_KEY, "too small"),
        (EC, "not an RSA key"),
        (PUBLIC, "public key"),
        ("hello", "no PEM key"),
        (&PKCS8[..900], "cut short"),
        (&damaged, "damaged"),
        (&inconsistent, "cannot be used"),
        (&encrypted, "passphrase"),
        (&PKCS8.replace("PRIVATE", "ENCRYPTED PRIVATE"), "passphrase"),
        (
            &PKCS8.replace("PRIVATE KEY", "CERTIFICATE"),
            "not a private",
        ),
    ] {
        let e = format!("{:#} / {0:?}", Key::from_pem(pem).unwrap_err());
        assert!(e.contains(want), "{want}: {e}");
        assert!(
            !secret
                .as_bytes()
                .chunks(16)
                .any(|c| e.contains(std::str::from_utf8(c).unwrap())),
            "{e}"
        );
    }
    let shown = format!("{:?} {:?}", Key::from_pem(PKCS8).unwrap(), signer());
    assert_eq!(
        shown,
        "dkim::Key(***) Signer { domain: \"example.test\", selector: \"hw1\", .. }"
    );
}
