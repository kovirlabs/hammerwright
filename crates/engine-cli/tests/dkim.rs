//! `engine mail dkim-key` and signed mail through the real `engine`
//! binary: what the command refuses and prints, that the key stays
//! secret, the start-up warning without a key, and a message that
//! verifies as Mailpit received it.
//!
//! Needs ENGINE_TEST_DATABASE_URL, ENGINE_TEST_SMTP_URL and
//! ENGINE_TEST_MAILPIT_URL (scripts/test-postgres.sh); skipped otherwise.

#![cfg(all(feature = "forms", feature = "mail"))]

mod common;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use common::*;
use engine_db::testing::TestDb;
use engine_mail::testing::{Mailpit, verify_dkim};

#[tokio::test(flavor = "multi_thread")]
async fn dkim_key_import_and_signed_mail() {
    let Some(mail) = Mailpit::from_env("dkim_key_import_and_signed_mail") else {
        return;
    };
    let Some(t) = TestDb::create("dkim_key").await else {
        return;
    };
    let url = t.url.clone();
    tokio::task::spawn_blocking(move || scenario(&url, &mail))
        .await
        .unwrap();
    t.cleanup().await;
}

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../engine-mail/tests/fixtures/dkim")
        .join(name)
}

/// `engine mail dkim-key ..`, which must fail; its output.
fn refused(db: &str, site: &str, args: &[&str]) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_engine"))
        .args(["mail", "dkim-key", "--site", site])
        .args(args)
        .env("ENGINE_DATABASE_URL", db)
        .env("ENGINE_SECRET_KEY", SITE_KEY)
        .output()
        .unwrap();
    assert!(!out.status.success(), "{args:?}");
    String::from_utf8_lossy(&out.stderr).into_owned()
}

/// Ask for an emailed sign-in and return the message as received.
fn mailed(mail: &Mailpit, port: u16, to: &str, n: usize) -> Vec<u8> {
    let mut b = Browser::new(port);
    let page = b.get("/account/login/");
    let r = b.post(
        "/account/email/",
        &[("_csrf", &hidden(&page.body, "_csrf")), ("email", to)],
    );
    assert_eq!(r.status, 303, "{}", r.body);
    let got = mail.wait_for(to, n, Duration::from_secs(30)).unwrap();
    mail.raw_bytes(&got[0].id).unwrap()
}

fn scenario(db: &str, mail: &Mailpit) {
    let dir = tempfile::tempdir().unwrap();
    let site = dir.path().join("site");
    copy_dir(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/small-app"),
        &site,
    );
    let s = site.to_str().unwrap();
    let toml = std::fs::read_to_string(site.join("site.toml")).unwrap();
    let with_mail = |section: &str| {
        // The example's own [mail] section makes way for the test's.
        let mut t: toml::Table = toml.parse().unwrap();
        t.insert("mail".into(), toml::Value::Table(section.parse().unwrap()));
        std::fs::write(site.join("site.toml"), t.to_string()).unwrap();
    };
    with_mail("from = 'Site <noreply@example.test>'");
    engine(db, &["migrate", "--site", s], None);
    engine(db, &["build", "--site", s], None);
    let ann = Mailpit::address("dkim-ann");
    engine(
        db,
        &[
            "user",
            "create",
            "--site",
            s,
            "--email",
            &ann,
            "--name",
            "Ann",
            "--role",
            "editor",
            "--password-stdin",
        ],
        Some("a long enough password\n"),
    );
    let good = fixture("test-key-pkcs8.pem");
    let good = good.to_str().unwrap();

    // Without a selector, and the refusals of the key itself.
    assert!(refused(db, s, &[good]).contains("which selector?"));
    with_mail("from = 'Site <noreply@example.test>'\ndkim_selector = 'hw1'");
    for (file, want) in [
        ("rfc8463-rsa-1024.pem", "too small"),
        ("test-key-ec.pem", "not an RSA key"),
        ("test-key-public.pem", "public key"),
        ("missing.pem", "reading"),
    ] {
        let e = refused(db, s, &[fixture(file).to_str().unwrap()]);
        assert!(e.contains(want), "{file}: {e}");
    }
    assert!(refused(db, s, &["--selector", "a b", good]).contains("a selector here is"));
    // No file: the command to make a key.
    let help = engine(db, &["mail", "dkim-key", "--site", s], None);
    assert!(
        help.contains("openssl genpkey -algorithm RSA -pkeyopt rsa_keygen_bits:2048 -out dkim.pem"),
        "{help}"
    );

    // A selector without a key: mail goes out unsigned, loudly.
    let env = [("ENGINE_SMTP_URL", mail.smtp_url.as_str())];
    let log = dir.path().join("serve.log");
    let (server, port) = serve(db, &site, &log, &env);
    let raw = mailed(mail, port, &ann, 1);
    assert!(!String::from_utf8_lossy(&raw).contains("DKIM-Signature"));
    let text = server.log();
    assert!(
        text.contains("WARNING: outgoing mail is NOT DKIM-signed"),
        "{text}"
    );
    drop(server);

    // Import it: the record is printed, the key is not.
    let out = engine(db, &["mail", "dkim-key", "--site", s, good], None);
    let pem = std::fs::read_to_string(good).unwrap();
    let secret = pem.lines().nth(5).unwrap();
    assert!(out.contains("hw1._domainkey.example.test"), "{out}");
    assert!(!out.contains(secret) && !out.contains("BEGIN"), "{out}");
    let public: String = std::fs::read_to_string(fixture("test-key-public.pem"))
        .unwrap()
        .lines()
        .filter(|l| !l.starts_with("-----"))
        .collect();
    let record = format!("v=DKIM1; k=rsa; p={public}");
    assert!(out.contains(&record), "{out}");
    let names = engine(db, &["credentials", "show", "--site", s], None);
    assert!(names.contains("mail.dkim.hw1") && !names.contains(secret));
    // Again is no change; another key for the selector needs --replace;
    // the next selector's key waits beside it.
    engine(db, &["mail", "dkim-key", "--site", s, good], None);
    let set = |name: &str, v: &str| {
        engine(db, &["credentials", "set", "--site", s, name], Some(v));
    };
    set("mail.dkim.hw1", "damaged");
    assert!(refused(db, s, &[good]).contains("--replace"));
    let out = engine(
        db,
        &["mail", "dkim-key", "--site", s, "--selector", "hw2", good],
        None,
    );
    assert!(out.contains("dkim_selector = \"hw2\""), "{out}");

    // A key that cannot be used: the site runs, the mail waits.
    let (server, port) = serve(db, &site, &log, &env);
    assert_eq!(Browser::new(port).get("/account/login/").status, 200);
    let text = server.log();
    assert!(
        text.contains("WARNING: the DKIM key of selector hw1"),
        "{text}"
    );
    drop(server);

    engine(
        db,
        &["mail", "dkim-key", "--site", s, "--replace", good],
        None,
    );
    let (server, port) = serve(db, &site, &log, &env);
    let raw = mailed(mail, port, &ann, 2);
    verify_dkim(&raw, "hw1", &record)
        .unwrap_or_else(|e| panic!("{e}: {}", String::from_utf8_lossy(&raw)));
    let text = server.log();
    assert!(
        !text.contains("WARNING") && !text.contains(secret),
        "{text}"
    );
}
