//! D012 over HTTP: sign-up leads with a passkey (and the sign-in
//! providers), a password only while the policy is on; turning the policy
//! on takes the disclosure, the typed phrase and a fresh passkey
//! assertion in one request, off takes nothing; TOTP follows the switch;
//! the host file can forbid passwords for every site.
//!
//! Needs the `cms` features (`--all-features`) and ENGINE_TEST_DATABASE_URL.

#![cfg(all(feature = "admin", feature = "roles"))]

mod common;

use std::path::Path;

use common::*;
use engine_db::testing::TestDb;

const MEMBER_PW: &str = "member password, long enough";

#[tokio::test(flavor = "multi_thread")]
async fn signup_order_switch_ceremony_and_host_forbid() {
    let Some(t) = TestDb::create("signup_policy").await else {
        return;
    };
    let url = t.url.clone();
    tokio::task::spawn_blocking(move || scenario(&url))
        .await
        .unwrap();
    t.cleanup().await;
}

fn scenario(db: &str) {
    let dir = tempfile::tempdir().unwrap();
    let site = dir.path().join("site");
    copy_dir(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/small-app"),
        &site,
    );
    let cfg = site.join("site.toml");
    let text = std::fs::read_to_string(&cfg)
        .unwrap()
        .replace("verify_email = true", "verify_email = false");
    std::fs::write(&cfg, text).unwrap();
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
            "boss@example.org",
            "--name",
            "Boss",
        ],
        None,
    );
    let (server, port) = serve(db, &site, &dir.path().join("serve.log"), &[]);

    // --- Off (the default): a passkey sign-up only, straight on to the
    // passkey step.
    let mut v = Browser::new(port);
    let page = v.get("/account/register/");
    assert_eq!(page.status, 200, "{}", page.body);
    assert!(
        page.body.contains("Create account with a passkey"),
        "{}",
        page.body
    );
    assert!(!page.body.contains("name=\"password\""), "{}", page.body);
    let r = v.post(
        "/account/register/",
        &[
            ("_csrf", &hidden(&page.body, "_csrf")),
            ("name", "Pat"),
            ("email", "pat@example.org"),
            ("website", ""),
        ],
    );
    assert_eq!(r.status, 303, "{}", r.body);
    assert!(
        r.location().starts_with("/account/setup/?token="),
        "{}",
        r.location()
    );
    assert_eq!(v.get(r.location()).status, 200);
    // A password sign-up is refused while off.
    let page = Browser::new(port).get("/account/register/");
    let r = Browser::new(port).post(
        "/account/register/",
        &[
            ("_csrf", &hidden(&page.body, "_csrf")),
            ("email", "sly@example.org"),
            ("method", "password"),
            ("password", MEMBER_PW),
        ],
    );
    assert_ne!(r.status, 303, "{}", r.body);

    // --- The switch: phrase and a fresh passkey assertion, in one POST.
    let mut boss = Browser::new(port);
    assert_eq!(boss.sign_in("boss@example.org").status, 303);
    let page = boss.get("/admin/security/");
    assert_eq!(page.status, 200, "{}", page.body);
    assert!(
        page.body.contains("data-passkey=\"confirm\""),
        "{}",
        page.body
    );
    assert!(
        page.body.contains("Type localhost to confirm"),
        "{}",
        page.body
    );
    let csrf = hidden(&page.body, "_csrf");
    let turn_on = |b: &mut Browser, phrase: &str, credential: &str| {
        b.post(
            "/admin/security/",
            &[
                ("_csrf", &csrf),
                ("passwords", "on"),
                ("acknowledge", "yes"),
                ("phrase", phrase),
                ("credential", credential),
            ],
        )
    };
    // The session alone (no assertion) is not enough.
    let r = turn_on(&mut boss, "localhost", "");
    assert_eq!(r.status, 422, "{}", r.body);
    // A missing phrase is refused.
    let cred = boss.confirm("boss@example.org", &csrf);
    let r = turn_on(&mut boss, "", &cred);
    assert_eq!(r.status, 422, "{}", r.body);
    assert!(r.body.contains("type localhost to confirm"), "{}", r.body);
    let r = turn_on(&mut boss, "localhost", &cred);
    assert_eq!(r.status, 303, "{}", r.body);
    assert_eq!(r.location(), "/admin/security/?notice=passwords-on");
    // A stale assertion (its challenge used) does not count again.
    let r = boss.post(
        "/admin/security/",
        &[("_csrf", &csrf), ("passwords", "off")],
    );
    assert_eq!(r.status, 303, "off needs no ceremony: {}", r.body);
    let r = turn_on(&mut boss, "localhost", &cred);
    assert_eq!(r.status, 422, "{}", r.body);
    let cred = boss.confirm("boss@example.org", &csrf);
    assert_eq!(turn_on(&mut boss, "localhost", &cred).status, 303);

    // --- On: passkey first, the password second; a password sign-up gets
    // the passkey prompt; TOTP is offered.
    let mut m = Browser::new(port);
    let page = m.get("/account/register/");
    let passkey_at = page.body.find("Create account with a passkey").unwrap();
    let password_at = page
        .body
        .find("name=\"password\"")
        .expect("password offered");
    assert!(passkey_at < password_at, "passkey first");
    let r = m.post(
        "/account/register/",
        &[
            ("_csrf", &hidden(&page.body, "_csrf")),
            ("name", "Mo"),
            ("email", "mo@example.org"),
            ("method", "password"),
            ("password", MEMBER_PW),
            ("website", ""),
        ],
    );
    assert_eq!(r.status, 303, "{}", r.body);
    assert!(
        r.location().starts_with("/account/passkey-prompt/"),
        "{}",
        r.location()
    );
    let prof = m.get("/account/profile/");
    assert!(
        prof.body.contains("name=\"secret\""),
        "TOTP offered: {}",
        prof.body
    );

    // --- Off again: no TOTP enrolment anywhere.
    let r = boss.post(
        "/admin/security/",
        &[("_csrf", &csrf), ("passwords", "off")],
    );
    assert_eq!(r.status, 303, "{}", r.body);
    let prof = m.get("/account/profile/");
    assert_eq!(prof.status, 200, "{}", prof.body);
    assert!(!prof.body.contains("name=\"secret\""), "{}", prof.body);
    assert!(!prof.body.contains("totp-heading"), "{}", prof.body);
    let r = m.post(
        "/account/profile/",
        &[
            ("_csrf", &hidden(&prof.body, "_csrf")),
            ("action", "totp_on"),
            ("secret", "JBSWY3DPEHPK3PXPJBSWY3DPEHPK3PXP"),
            ("code", "123456"),
        ],
    );
    assert_eq!(r.status, 403, "{}", r.body);
    drop(server);

    // --- The host forbids: the switch is read-only and refused.
    let host = dir.path().join("host.toml");
    std::fs::write(&host, "[auth]\npasswords = \"forbid\"\n").unwrap();
    let (server, port) = serve(
        db,
        &site,
        &dir.path().join("serve2.log"),
        &[("ENGINE_HOST_CONFIG", host.to_str().unwrap())],
    );
    let mut boss = Browser::new(port);
    assert_eq!(boss.sign_in("boss@example.org").status, 303);
    let page = boss.get("/admin/security/");
    assert!(
        page.body.contains("This host forbids passwords"),
        "{}",
        page.body
    );
    assert!(!page.body.contains("name=\"phrase\""), "{}", page.body);
    let csrf = hidden(&page.body, "_csrf");
    let cred = boss.confirm("boss@example.org", &csrf);
    let r = boss.post(
        "/admin/security/",
        &[
            ("_csrf", &csrf),
            ("passwords", "on"),
            ("acknowledge", "yes"),
            ("phrase", "localhost"),
            ("credential", &cred),
        ],
    );
    assert_eq!(r.status, 422, "{}", r.body);
    assert!(r.body.contains("This host forbids passwords"), "{}", r.body);
    let page = Browser::new(port).get("/account/register/");
    assert!(!page.body.contains("name=\"password\""), "{}", page.body);
    drop(server);
}
