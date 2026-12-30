//! A role's second factor and session limits over HTTP
//! (`engine_auth::sessions`): set at `/admin/security/roles/{name}/`,
//! met at `/account/passkey-step/`, and the lists of sessions.
//!
//! Needs the `cms` features (`--all-features`) and ENGINE_TEST_DATABASE_URL.

#![cfg(all(feature = "admin", feature = "roles"))]

mod common;

use std::path::Path;

use common::*;
use engine_auth::webauthn::softkey::SoftKey;
use engine_db::testing::TestDb;

const PW: &str = "member password, long enough";

#[tokio::test(flavor = "multi_thread")]
async fn a_role_asks_for_a_second_factor() {
    let Some(t) = TestDb::create("session_rules").await else {
        return;
    };
    let url = t.url.clone();
    tokio::task::spawn_blocking(move || scenario(&url))
        .await
        .unwrap();
    t.cleanup().await;
}

/// Sign in with the password; where it leads.
fn password(b: &mut Browser, email: &str) -> Resp {
    let page = b.get("/account/login/");
    b.post(
        "/account/login/",
        &[
            ("_csrf", &hidden(&page.body, "_csrf")),
            ("email", email),
            ("password", PW),
            ("next", "/admin/"),
        ],
    )
}

/// Post a form of the page at `path`, with its CSRF token.
fn post(b: &mut Browser, path: &str, fields: &[(&str, &str)]) -> Resp {
    let csrf = hidden(&b.get(path).body, "_csrf");
    let mut all = vec![("_csrf", csrf.as_str())];
    all.extend_from_slice(fields);
    b.post(path, &all)
}

fn scenario(db: &str) {
    let dir = tempfile::tempdir().unwrap();
    let site = dir.path().join("site");
    copy_dir(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/cms-site"),
        &site,
    );
    let s = site.to_str().unwrap();
    let key = (
        "ENGINE_SECRET_KEY",
        "session-rules-test-key-0123456789abcdef",
    );
    engine_env(db, &["migrate", "--site", s], None, &[key]);
    engine_env(db, &["build", "--site", s], None, &[key]);
    engine_env(
        db,
        &["user", "passwords", "on", "--accept-risk", "--site", s],
        None,
        &[key],
    );
    let create = |email: &str, role: &str, stdin: Option<&str>| {
        let mut args = vec![
            "user", "create", "--site", s, "--email", email, "--role", role,
        ];
        if stdin.is_some() {
            args.push("--password-stdin");
        }
        engine_env(db, &args, stdin, &[key]);
    };
    create("boss@example.org", "super_admin", None);
    create("ed@example.org", "editor", Some(PW));
    create("ann@example.org", "editor", Some(PW));
    let (_server, port) = serve(db, &site, &dir.path().join("serve.log"), &[key]);

    let mut ed = Browser::new(port);
    assert_eq!(password(&mut ed, "ed@example.org").status, 303);
    assert_eq!(ed.get("/admin/").status, 200);

    // The rules need a fresh passkey check; the page says so first, and how
    // many accounts would have to enrol.
    let mut boss = Browser::new(port);
    assert_eq!(boss.sign_in("boss@example.org").status, 303);
    let rules = "/admin/security/roles/editor/";
    let page = boss.get(rules);
    assert_eq!(page.status, 200, "{}", page.body);
    assert!(page.body.contains("factor yet: 2 of 2."), "{}", page.body);
    assert!(page.body.contains("/account/recheck/?next="));
    let r = post(&mut boss, rules, &[("second_factor", "yes")]);
    assert!(r.location().starts_with("/account/recheck/"));
    let csrf = hidden(&boss.get("/account/recheck/").body, "_csrf");
    let credential = boss.confirm("boss@example.org", &csrf);
    let r = boss.post(
        "/account/recheck/",
        &[
            ("_csrf", &csrf),
            ("credential", &credential),
            ("next", rules),
        ],
    );
    assert_eq!(r.location(), rules);
    // A limit over the host's is refused, with what was typed kept.
    let r = post(
        &mut boss,
        rules,
        &[("second_factor", "yes"), ("idle_minutes", "9999")],
    );
    assert_eq!(r.status, 422, "{}", r.body);
    assert!(r.body.contains("must be 5 to 120") && r.body.contains("value=\"9999\""));
    let r = post(
        &mut boss,
        rules,
        &[("second_factor", "yes"), ("max_sessions", "2")],
    );
    assert_eq!(r.location(), "/admin/security/?notice=policy-saved");
    let page = boss.get("/admin/security/");
    assert!(
        page.body.contains("Second factor required."),
        "{}",
        page.body
    );

    // The editor's session is half signed in at its next request: every page
    // leads to the step, and nothing else opens.
    for path in ["/admin/", "/account/sessions/", "/account/passkeys/"] {
        let r = ed.get(path);
        assert_eq!(r.status, 303, "{path}");
        assert!(r.location().starts_with("/account/login/?next="), "{path}");
    }
    let login = ed.get("/admin/").location().to_string();
    let step = ed.get(&login).location().to_string();
    assert_eq!(step, "/account/passkey-step/?next=/admin/");
    let page = ed.get(&step);
    assert_eq!(page.status, 200, "{}", page.body);
    assert!(page.body.contains("data-passkey=\"register\""));
    assert!(page.body.contains("value=\"totp\""), "a password session");
    let csrf = hidden(&page.body, "_csrf");
    let opts = ed.post(
        "/account/passkey/options/",
        &[("_csrf", &csrf), ("purpose", "register")],
    );
    assert_eq!(opts.status, 200, "{}", opts.body);
    let opts: serde_json::Value = serde_json::from_str(&opts.body).unwrap();
    let credential = SoftKey::new().create(&opts, &format!("http://localhost:{port}"));
    let r = ed.post(
        "/account/passkey-step/",
        &[
            ("_csrf", &csrf),
            ("action", "add"),
            ("credential", &credential),
            ("next", "/admin/"),
        ],
    );
    assert_eq!(r.location(), "/admin/", "{}", r.body);
    assert_eq!(ed.get("/admin/").status, 200);

    // The next password sign-in proves that passkey: no enrolment any more.
    let mut other = Browser::new(port);
    let r = password(&mut other, "ed@example.org");
    assert_eq!(r.location(), step);
    let page = other.get(&step);
    assert!(page.body.contains("data-passkey=\"step\""), "{}", page.body);
    let csrf = hidden(&page.body, "_csrf");
    let r = other.post(
        "/account/passkey/options/",
        &[("_csrf", &csrf), ("purpose", "register")],
    );
    assert_eq!(r.status, 403, "{}", r.body);

    // TOTP instead: with the password, then a code at each sign-in.
    let mut ann = Browser::new(port);
    let r = password(&mut ann, "ann@example.org");
    assert_eq!(r.location(), step);
    let page = ann.get(&step);
    let secret = hidden(&page.body, "secret");
    let now = engine_auth::totp::current_step();
    let code = engine_auth::totp::code_at(&secret, now).unwrap();
    let csrf = hidden(&page.body, "_csrf");
    let add = |b: &mut Browser, code: &str| {
        b.post(
            "/account/passkey-step/",
            &[
                ("_csrf", &csrf),
                ("action", "totp"),
                ("secret", &secret),
                ("code", code),
                ("next", "/admin/"),
            ],
        )
    };
    assert_eq!(add(&mut ann, "12").status, 422);
    assert_eq!(add(&mut ann, &code).location(), "/admin/");
    assert_eq!(ann.get("/admin/").status, 200);
    let mut again = Browser::new(port);
    let r = password(&mut again, "ann@example.org");
    assert!(
        r.location().starts_with("/account/totp/"),
        "{}",
        r.location()
    );

    // The account's own list, and the administrator's.
    let page = ann.get("/account/sessions/");
    assert_eq!(page.status, 200, "{}", page.body);
    assert!(page.body.contains("This browser"), "{}", page.body);
    assert!(!page.body.contains("value=\"others\""), "only this one");
    let csrf = hidden(&ann.get("/account/profile/").body, "_csrf");
    let r = ann.post("/account/sessions/", &[("_csrf", &csrf), ("end", "others")]);
    assert_eq!(r.location(), "/account/sessions/?done=others");
    assert_eq!(ann.get("/admin/").status, 200);
    let id = account_id(db, key.1, "ann@example.org");
    let user = format!("/admin/users/{id}/");
    assert!(boss.get(&user).body.contains("End all sessions"));
    // The button's name is plain text: a `<time>` element would end the attribute.
    let page = boss.get(&user).body;
    let name = page.split("aria-label=\"End this session: ").nth(1);
    assert!(name.is_some_and(|n| !n.split('"').next().unwrap().contains('<')));
    let csrf = hidden(&boss.get(&user).body, "_csrf");
    let r = boss.post(
        &format!("{user}sessions/"),
        &[("_csrf", &csrf), ("end", "all")],
    );
    assert_eq!(r.status, 303, "{}", r.body);
    assert_eq!(ann.get("/admin/").status, 303);
}
