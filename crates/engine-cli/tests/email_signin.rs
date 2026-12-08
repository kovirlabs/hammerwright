//! The emailed sign-in (link and 6-digit code) and sign-in holds through
//! the real `engine` binary and a real SMTP sink (Mailpit): the code works
//! once in the browser that asked, the link refuses other browsers, an
//! unknown address gets the same answer, and failed passwords put the
//! account on hold, tell its owner and leave the emailed code working.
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
use engine_mail::testing::{Mailpit, Received};

const PW: &str = "a long enough password";

#[tokio::test(flavor = "multi_thread")]
async fn emailed_code_and_link_and_holds_through_mailpit() {
    let Some(mail) = Mailpit::from_env("emailed_code_and_link_and_holds_through_mailpit") else {
        return;
    };
    let Some(t) = TestDb::create("email_signin").await else {
        return;
    };
    let url = t.url.clone();
    tokio::task::spawn_blocking(move || scenario(&url, &mail))
        .await
        .unwrap();
    t.cleanup().await;
}

/// The 6-digit code and the link's path in a sign-in message.
fn code_and_link(m: &Received) -> (String, String) {
    let code = m
        .text
        .lines()
        .map(str::trim)
        .find(|l| l.len() == 6 && l.chars().all(|c| c.is_ascii_digit()))
        .unwrap_or_else(|| panic!("no code in {}", m.text))
        .to_string();
    let link = m
        .text
        .split_whitespace()
        .find(|w| w.contains("/account/email/link/?token="))
        .unwrap_or_else(|| panic!("no link in {}", m.text));
    let path = link[link.find("/account/").unwrap()..].to_string();
    (code, path)
}

/// Ask for an emailed sign-in from a fresh browser.
fn ask(port: u16, email: &str) -> (Browser, Resp) {
    let mut b = Browser::new(port);
    let page = b.get("/account/login/");
    assert_eq!(page.status, 200, "{}", page.body);
    let r = b.post(
        "/account/email/",
        &[("_csrf", &hidden(&page.body, "_csrf")), ("email", email)],
    );
    (b, r)
}

/// The sign-in messages to `to`, once there are `n` (other mail, such as
/// hold notices and new-device alerts, is left out).
fn sign_in_codes(mail: &Mailpit, to: &str, n: usize) -> Vec<Received> {
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    loop {
        let mut got = mail.wait_for(to, n, Duration::from_secs(30)).unwrap();
        got.retain(|m| m.text.contains("/account/email/link/"));
        if got.len() >= n || std::time::Instant::now() > deadline {
            return got;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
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
    let s = site.to_str().unwrap();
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
            // An editor without a passkey may sign in by emailed code;
            // administrators never may (D009).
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

    // The sign-in page leads with the passkey, then the emailed code, then
    // the password.
    let page = Browser::new(port).get("/account/login/");
    let at = |s: &str| page.body.find(s).unwrap_or_else(|| panic!("{s}"));
    assert!(at("/account/passkey/login/") < at("action=\"/account/email/\""));
    assert!(at("action=\"/account/email/\"") < at("action=\"/account/login/\""));

    // A known and an unknown address get the same answer.
    let (mut a, r) = ask(port, &ann);
    let (_, unknown) = ask(port, &Mailpit::address("nobody"));
    assert_eq!(r.status, 303, "{}", server.log());
    assert_eq!(
        (r.status, r.location()),
        (unknown.status, unknown.location())
    );
    assert!(r.location().starts_with("/account/email/code/"));
    let page = a.get(r.location());
    assert!(page.body.contains("autocomplete=\"one-time-code\""));
    let got = sign_in_codes(mail, &ann, 1);
    assert_eq!(got.len(), 1);
    let (code, link) = code_and_link(&got[0]);

    // The link in another browser (another device, a mail scanner) does
    // nothing but point at the code.
    let other = Browser::new(port).get(&link);
    assert_eq!(other.status, 400);
    assert!(other.body.contains("6-digit code"), "{}", other.body);
    // A wrong code, then the right one, once.
    let csrf = hidden(&page.body, "_csrf");
    let wrong = if code == "000000" { "111111" } else { "000000" };
    let r = a.post("/account/email/code/", &[("_csrf", &csrf), ("code", wrong)]);
    assert_eq!(r.status, 401);
    let r = a.post("/account/email/code/", &[("_csrf", &csrf), ("code", &code)]);
    assert_eq!(r.status, 303, "{}", r.body);
    assert_eq!(a.get("/account/profile/").status, 200);
    let mut again = Browser::new(port);
    again.jar = a.jar.clone();
    again.jar.retain(|k, _| !k.contains("session"));
    let r = again.post("/account/email/code/", &[("_csrf", &csrf), ("code", &code)]);
    assert_eq!(r.status, 401, "single use");

    // The link, in the browser that asked.
    let (mut b, _) = ask(port, &ann);
    let got = sign_in_codes(mail, &ann, 2);
    let newest = got
        .iter()
        .map(code_and_link)
        .find(|(_, l)| *l != link)
        .unwrap();
    let r = b.get(&newest.1);
    assert_eq!(r.status, 303, "{}", r.body);
    assert_eq!(b.get("/account/profile/").status, 200);
    assert_eq!(Browser::new(port).get(&newest.1).status, 400, "used up");

    // Failed passwords hold the account with a reason code and tell the
    // owner; the password waits, the emailed code still works. The wrong
    // code above already counted as one failure on the account.
    let mut p = Browser::new(port);
    for _ in 0..4 {
        assert_eq!(p.login(&ann, "wrong password here").status, 401);
    }
    let r = p.login(&ann, PW);
    assert_eq!(r.status, 429, "{}", r.body);
    assert!(r.body.contains("emailed code"), "step up: {}", r.body);
    // The hold notice, among sign-in codes and new-device alerts.
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    let all = loop {
        let all = mail.wait_for(&ann, 3, Duration::from_secs(30)).unwrap();
        if all.iter().any(|m| m.text.contains("account_failures"))
            || std::time::Instant::now() > deadline
        {
            break all;
        }
        std::thread::sleep(Duration::from_millis(200));
    };
    let hold = all
        .iter()
        .find(|m| m.text.contains("account_failures"))
        .unwrap_or_else(|| {
            panic!(
                "no hold notice: {:?}",
                all.iter().map(|m| &m.subject).collect::<Vec<_>>()
            )
        });
    assert!(
        hold.subject.contains("Sign-in attempts"),
        "{}",
        hold.subject
    );
    let (mut c, _) = ask(port, &ann);
    let got = sign_in_codes(mail, &ann, 3);
    let (_, l3) = got
        .iter()
        .map(code_and_link)
        .find(|(_, l)| *l != link && *l != newest.1)
        .unwrap();
    assert_eq!(c.get(&l3).status, 303, "the emailed code is a step up");
    drop(server);
}
