//! New-device sign-in alerts and the "not me" link, through the real
//! `engine` binary and a real SMTP sink (Mailpit): an account's first
//! browser is learnt silently, a second one emails its owner (device,
//! network, time, no full address, no code), the same browser again does
//! not; the link's page changes nothing until its button is pressed (mail
//! scanners), then every session ends, nobody is signed in, the link is
//! used up and the recovery steps arrive.
//!
//! Needs the `app` features (`--all-features`), ENGINE_TEST_DATABASE_URL,
//! ENGINE_TEST_SMTP_URL and ENGINE_TEST_MAILPIT_URL (scripts/test-postgres.sh);
//! skipped otherwise.

#![cfg(all(feature = "forms", feature = "mail"))]

mod common;

use std::path::Path;
use std::time::Duration;

use common::*;
use engine_db::testing::TestDb;
use engine_mail::testing::Mailpit;

const PW: &str = "a long enough password";

#[tokio::test(flavor = "multi_thread")]
async fn new_device_alert_and_not_me_through_mailpit() {
    let Some(mail) = Mailpit::from_env("new_device_alert_and_not_me_through_mailpit") else {
        return;
    };
    let Some(t) = TestDb::create("new_device").await else {
        return;
    };
    let url = t.url.clone();
    tokio::task::spawn_blocking(move || scenario(&url, &mail))
        .await
        .unwrap();
    t.cleanup().await;
}

/// Messages to `to` whose subject contains `subject`, waiting for `n`.
fn mails(mail: &Mailpit, to: &str, subject: &str, n: usize) -> Vec<engine_mail::testing::Received> {
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    loop {
        let mut got = mail.wait_for(to, 0, Duration::from_secs(1)).unwrap();
        got.retain(|m| m.subject.contains(subject));
        if got.len() >= n || std::time::Instant::now() > deadline {
            return got;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

fn signed_in(b: &mut Browser) -> bool {
    b.get("/account/profile/").status == 200
}

fn scenario(db: &str, mail: &Mailpit) {
    let ann = Mailpit::address("ann");
    let dir = tempfile::tempdir().unwrap();
    let site = dir.path().join("site");
    copy_dir(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/small-app"),
        &site,
    );
    let s = site.to_str().unwrap();
    engine(db, &["migrate", "--site", s], None);
    engine(db, &["build", "--site", s], None);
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
        Some(&format!("{PW}\n")),
    );
    passwords_on(db, &site);
    let (server, port) = serve(
        db,
        &site,
        &dir.path().join("serve.log"),
        &[("ENGINE_SMTP_URL", &mail.smtp_url)],
    );

    // The first browser: learnt, no alert.
    let mut first = Browser::new(port);
    assert_eq!(first.login(&ann, PW).status, 303, "{}", server.log());
    assert!(signed_in(&mut first));
    // A second browser: the owner is told.
    let mut second = Browser::new(port);
    assert_eq!(second.login(&ann, PW).status, 303);
    assert!(signed_in(&mut second));
    let alerts = mails(mail, &ann, "New sign-in", 1);
    assert_eq!(alerts.len(), 1, "one alert, for the second browser only");
    let m = &alerts[0];
    assert!(m.text.contains("network 127.0.0.0/24"), "{}", m.text);
    assert!(!m.text.contains("127.0.0.1"), "never the full address");
    assert!(m.text.contains("a password"), "{}", m.text);
    assert!(m.text.contains("UTC"), "{}", m.text);
    let link = m
        .text
        .split_whitespace()
        .find(|w| w.contains("/account/not-me/?token="))
        .unwrap_or_else(|| panic!("no link in {}", m.text));
    let path = link[link.find("/account/").unwrap()..].to_string();

    // A mail scanner opens the link: a page with a button, nothing ends.
    let mut scanner = Browser::new(port);
    let page = scanner.get(&path);
    assert_eq!(page.status, 200, "{}", page.body);
    assert!(page.body.contains("action=\"/account/not-me/\""));
    assert!(signed_in(&mut first) && signed_in(&mut second));

    // Pressing it: every session ends, the presser is not signed in.
    let token = hidden(&page.body, "token");
    let done = scanner.post(
        "/account/not-me/",
        &[("_csrf", &hidden(&page.body, "_csrf")), ("token", &token)],
    );
    assert_eq!(done.status, 200, "{}", done.body);
    assert!(!signed_in(&mut first), "the first browser is signed out");
    assert!(!signed_in(&mut second), "the second browser is signed out");
    assert!(!signed_in(&mut scanner), "the link signs nobody in");

    // Used up: a second press and the page show the dead link.
    let again = scanner.get(&path);
    assert_eq!(again.status, 404);
    let again = scanner.post(
        "/account/not-me/",
        &[("_csrf", &hidden(&page.body, "_csrf")), ("token", &token)],
    );
    assert_eq!(again.status, 404);

    // The recovery steps arrive, without a code.
    let steps = mails(mail, &ann, "signed out everywhere", 1);
    assert_eq!(steps.len(), 1, "{}", server.log());
    assert!(
        steps[0]
            .text
            .contains("/account/login/?next=/account/passkeys/")
    );

    // Devices were forgotten: the next sign-in is learnt, then alerts again.
    let mut third = Browser::new(port);
    assert_eq!(third.login(&ann, PW).status, 303);
    let mut fourth = Browser::new(port);
    fourth.login(&ann, PW);
    assert_eq!(mails(mail, &ann, "New sign-in", 2).len(), 2);
}
