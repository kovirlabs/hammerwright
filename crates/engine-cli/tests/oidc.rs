//! Single sign-on end to end: the real `engine` binary against a throwaway
//! database and a real OpenID Connect provider (Dex,
//! deploy/compose.oidc.yml), driven over HTTP through the provider's own
//! login form. Covers a new account made through the provider, the refused
//! takeover of an existing account with the same email address, linking
//! from the profile page and signing in again, the state bound to the
//! browser (replay, another browser, a changed state), unlinking rules,
//! blocked accounts and a public (PKCE-only) client; and the passkey a
//! privileged account still owes after its provider (D056).
//!
//! Needs `--all-features`, ENGINE_TEST_DATABASE_URL and
//! ENGINE_TEST_OIDC_ISSUER (`http://127.0.0.1:59110/dex`); skipped
//! otherwise. The engine listens on one of the redirect URIs' ports
//! registered at the provider (31111-31119, so several runs can overlap):
//! the first one free. They lie
//! below the kernel's ephemeral port range on purpose: a fixed port inside
//! it (59111 once) can be taken at any moment as the local port of some
//! outgoing connection, which made this test fail now and then with
//! "Address already in use" (see DECISIONS.md, v0.7).

#![cfg(all(feature = "oidc", feature = "roles"))]

mod common;

use std::path::{Path, PathBuf};

use common::*;
use engine_db::testing::TestDb;

const BOB_PW: &str = "bob's local password, long";
const DEX_PW: &str = "password";
const SECRET: &str = "wrought-test-secret";

#[tokio::test(flavor = "multi_thread")]
async fn sign_in_link_and_takeover_through_a_real_provider() {
    let Ok(issuer) = std::env::var("ENGINE_TEST_OIDC_ISSUER") else {
        eprintln!("skipping: set ENGINE_TEST_OIDC_ISSUER (deploy/compose.oidc.yml) to run");
        return;
    };
    let Some(t) = TestDb::create("oidc_e2e").await else {
        return;
    };
    let claim = fixed_port(&[
        31111, 31112, 31113, 31114, 31115, 31116, 31117, 31118, 31119,
    ]);
    let url = t.url.clone();
    let port = claim.port;
    tokio::task::spawn_blocking(move || scenario(&url, &issuer, port))
        .await
        .unwrap();
    drop(claim);
    t.cleanup().await;
}

fn site(dir: &Path, port: u16, providers: &str) -> PathBuf {
    let site = dir.join("site");
    std::fs::create_dir_all(site.join("templates")).unwrap();
    std::fs::write(
        site.join("site.toml"),
        format!(
            "[site]\nname = \"SSO test\"\nbase_url = \"http://localhost:{port}\"\n\n\
             [[routes]]\npath = \"/\"\ntemplate = \"index.html\"\n\n\
             [[routes]]\npath = \"/signin/\"\ntemplate = \"signin.html\"\nmode = \"request\"\n\n\
             [auth]\ndefault_roles = [\"editor\"]\n\n{providers}"
        ),
    )
    .unwrap();
    std::fs::write(
        site.join("templates/index.html"),
        "<!doctype html><title>Home</title><p>Home page</p>",
    )
    .unwrap();
    std::fs::write(
        site.join("templates/signin.html"),
        "<!doctype html><title>Sign in</title>{{ component(\"login_form\") }}",
    )
    .unwrap();
    site
}

fn providers(issuer: &str) -> String {
    format!(
        "[[auth.oidc]]\nname = \"dex\"\nlabel = \"Dex\"\nissuer = \"{issuer}\"\n\
         client_id = \"wrought-test\"\ncreate_accounts = true\n"
    )
}

/// The port of the provider at `issuer`.
fn provider_port(issuer: &str) -> u16 {
    issuer
        .split("://")
        .nth(1)
        .and_then(|r| r.split('/').next())
        .and_then(|h| h.rsplit(':').next())
        .and_then(|p| p.parse().ok())
        .expect("issuer with a port")
}

/// `/path?query` of an absolute URL.
fn path_of(url: &str) -> String {
    let rest = url.split_once("://").map(|(_, r)| r).unwrap_or(url);
    match rest.find('/') {
        Some(i) => rest[i..].to_string(),
        None => "/".into(),
    }
}

/// Follow the engine's redirect through Dex's login form; returns the URL
/// Dex sends the browser back to (the engine's callback with code and
/// state), without calling it.
fn dex_login(dex_port: u16, to_provider: &Resp, email: &str) -> String {
    assert_eq!(to_provider.status, 303, "{}", to_provider.body);
    let loc = to_provider.location().to_string();
    assert!(loc.contains("/dex/auth?"), "{loc}");
    for want in [
        "code_challenge_method=S256",
        "code_challenge=",
        "nonce=",
        "state=",
        "response_type=code",
        "scope=openid+email+profile",
    ] {
        assert!(loc.contains(want), "{want} in {loc}");
    }
    let mut dex = Browser::new(dex_port);
    let r = dex.get(&path_of(&loc));
    assert_eq!(r.status, 302, "{}", r.body);
    let r = dex.get(&path_of(r.location()));
    assert_eq!(r.status, 302, "{}", r.body);
    let form = path_of(r.location());
    let page = dex.get(&form);
    assert!(page.body.contains("name=\"password\""), "{}", page.body);
    let r = dex.post(&form, &[("login", email), ("password", DEX_PW)]);
    assert_eq!(r.status, 303, "dex login for {email}: {}", r.body);
    let back = r.location().to_string();
    assert!(back.contains("/callback/?code="), "{back}");
    back
}

/// Start a sign-in from the engine's login page.
fn start(b: &mut Browser, provider: &str) -> Resp {
    let page = b.get("/account/login/");
    let csrf = hidden(&page.body, "_csrf");
    b.post(
        &format!("/account/oidc/{provider}/start/"),
        &[("_csrf", &csrf), ("next", "/")],
    )
}

fn signed_in_as(b: &mut Browser, email: &str) -> String {
    let p = b.get("/account/profile/");
    assert_eq!(p.status, 200, "not signed in: {}", p.location());
    assert!(p.body.contains(email), "{}", p.body);
    p.body
}

fn no_session(b: &Browser) -> bool {
    !b.jar.contains_key("__Host-hammerwright_session")
}

fn scenario(db: &str, issuer: &str, port: u16) {
    let dex_port = provider_port(issuer);
    let dir = tempfile::tempdir().unwrap();
    let site = site(dir.path(), port, &providers(issuer));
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
            "admin@example.org",
            "--password-stdin",
        ],
        Some("admin password, long enough\n"),
    );
    engine(
        db,
        &[
            "user",
            "create",
            "--site",
            s,
            "--email",
            "bob@example.org",
            "--name",
            "Bob",
            "--role",
            "editor",
            "--password-stdin",
        ],
        Some(&format!("{BOB_PW}\n")),
    );
    let log = dir.path().join("serve.log");
    // Without its client secret the server refuses to start.
    let out = std::process::Command::new(ENGINE)
        .args(["serve", "--site", s, "--port", &port.to_string()])
        .env("ENGINE_DATABASE_URL", db)
        .envs(users_env(db))
        .env("ENGINE_SECRET_KEY", SITE_KEY)
        .env_remove("ENGINE_OIDC_DEX_CLIENT_SECRET")
        .output()
        .unwrap();
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("ENGINE_OIDC_DEX_CLIENT_SECRET"), "{err}");

    passwords_on(db, &site);
    let server = serve_on(
        port,
        db,
        &site,
        &log,
        &[("ENGINE_OIDC_DEX_CLIENT_SECRET", SECRET)],
    );
    let (server, _) = server;

    // The login page and the login_form component offer the provider; the
    // engine page lets its forms lead to the provider's origin.
    let mut a = Browser::new(port);
    let page = a.get("/account/login/");
    assert!(page.body.contains("Sign in with Dex"), "{}", page.body);
    assert!(page.body.contains("action=\"/account/oidc/dex/start/\""));
    let csp = page.header("content-security-policy").unwrap().to_string();
    let dex_origin = format!("http://127.0.0.1:{dex_port}");
    assert!(
        csp.contains(&format!("form-action 'self' {dex_origin}")),
        "{csp}"
    );
    let comp = a.get("/signin/");
    assert!(comp.body.contains("Sign in with Dex"), "{}", comp.body);

    // Login CSRF: starting needs the signed-out token; GET is not a route.
    let r = a.post("/account/oidc/dex/start/", &[("next", "/")]);
    assert_eq!(r.status, 403);
    let r = a.post("/account/oidc/dex/start/", &[("_csrf", "x"), ("next", "/")]);
    assert_eq!(r.status, 403);
    assert_ne!(a.get("/account/oidc/dex/start/").status, 303);
    assert_eq!(a.post("/account/oidc/nope/start/", &[]).status, 404);

    // 1. Alice has no account: the provider makes one (editor, not admin).
    let r = start(&mut a, "dex");
    let attempt = a
        .set_cookies
        .iter()
        .rfind(|c| c.starts_with("__Host-hammerwright_oidc="))
        .unwrap()
        .clone();
    for part in [
        "HttpOnly",
        "Secure",
        "SameSite=Lax",
        "Path=/",
        "Max-Age=600",
    ] {
        assert!(attempt.contains(part), "{attempt}");
    }
    let back = dex_login(dex_port, &r, "alice@example.org");
    let done = a.get(&path_of(&back));
    assert_eq!(done.status, 303, "{}", done.body);
    assert_eq!(done.location(), "/");
    assert!(!no_session(&a));
    let profile = signed_in_as(&mut a, "alice@example.org");
    assert!(profile.contains("Unlink Dex"), "{profile}");
    // Replaying the provider's answer does nothing: the attempt is used.
    let mut replay = Browser::new(port);
    let r = replay.get(&path_of(&back));
    assert_eq!(r.status, 400, "{}", r.body);
    assert!(no_session(&replay));
    let r = a.get(&path_of(&back));
    assert_eq!(r.status, 400, "{}", r.body);

    // 2. Bob has a local account. His provider identity has the same email
    // address, but it is not linked: no session, no link.
    let mut b = Browser::new(port);
    let r = start(&mut b, "dex");
    let back = dex_login(dex_port, &r, "bob@example.org");
    let r = b.get(&path_of(&back));
    assert_eq!(r.status, 409, "{}", r.body);
    assert!(r.body.contains("Link your account first"), "{}", r.body);
    assert!(no_session(&b));
    assert_eq!(b.get("/account/profile/").status, 303);

    // 3. Bob signs in with his password and links Dex on his profile.
    let r = b.login("bob@example.org", BOB_PW);
    assert_eq!(r.status, 303, "{}", r.body);
    let profile = signed_in_as(&mut b, "bob@example.org");
    assert!(profile.contains("Link Dex"), "{profile}");
    let csrf = hidden(&profile, "_csrf");
    // Linking needs the session's token.
    assert_eq!(
        b.post("/account/oidc/dex/link/", &[("_csrf", "wrong")])
            .status,
        403
    );
    let r = b.post("/account/oidc/dex/link/", &[("_csrf", &csrf)]);
    let back = dex_login(dex_port, &r, "bob@example.org");
    let r = b.get(&path_of(&back));
    assert_eq!(r.status, 303, "{}", r.body);
    assert_eq!(r.location(), "/account/profile/?done=oidc-linked");
    let profile = signed_in_as(&mut b, "bob@example.org");
    assert!(profile.contains("Unlink Dex"), "{profile}");
    // Alice's identity cannot be linked to Bob's account.
    let r = b.post("/account/oidc/dex/link/", &[("_csrf", &csrf)]);
    let back = dex_login(dex_port, &r, "alice@example.org");
    let r = b.get(&path_of(&back));
    assert_eq!(r.status, 409, "{}", r.body);

    // 4. Signed out, Bob signs in with Dex.
    let r = b.post("/account/logout/", &[("_csrf", &csrf)]);
    assert_eq!(r.status, 303);
    let mut c = Browser::new(port);
    let r = start(&mut c, "dex");
    let back = dex_login(dex_port, &r, "bob@example.org");
    let r = c.get(&path_of(&back));
    assert_eq!(r.status, 303, "{}", r.body);
    signed_in_as(&mut c, "bob@example.org");

    // 5. The attempt is bound to the browser that started it, and to its
    // state value.
    let mut d = Browser::new(port);
    let r = start(&mut d, "dex");
    let back = dex_login(dex_port, &r, "carol@example.org");
    let mut e = Browser::new(port);
    assert_eq!(e.get(&path_of(&back)).status, 400);
    assert!(no_session(&e));
    let (before, state) = back.split_once("&state=").unwrap();
    let tampered = format!("{before}&state={}x", state);
    let mut d2 = Browser::new(port);
    d2.jar = d.jar.clone();
    assert_eq!(d2.get(&path_of(&tampered)).status, 400);
    // The real browser cannot use it either now: one try per attempt.
    assert_eq!(d.get(&path_of(&back)).status, 400);
    let r = start(&mut d, "dex");
    let back = dex_login(dex_port, &r, "carol@example.org");
    assert_eq!(d.get(&path_of(&back)).status, 303);
    signed_in_as(&mut d, "carol@example.org");

    // 6. Unlinking: Alice has no password, so Dex stays; Bob can unlink.
    let profile = a.get("/account/profile/").body;
    let csrf_a = hidden(&profile, "_csrf");
    let r = a.post(
        "/account/oidc/unlink/",
        &[("_csrf", &csrf_a), ("issuer", issuer)],
    );
    assert_eq!(r.location(), "/account/profile/?done=oidc-last");
    assert!(signed_in_as(&mut a, "alice@example.org").contains("Unlink Dex"));
    let profile = c.get("/account/profile/").body;
    let csrf_c = hidden(&profile, "_csrf");
    let r = c.post(
        "/account/oidc/unlink/",
        &[("_csrf", &csrf_c), ("issuer", issuer)],
    );
    assert_eq!(r.location(), "/account/profile/?done=oidc-unlinked");
    assert!(signed_in_as(&mut c, "bob@example.org").contains("Link Dex"));

    // 7. A blocked account cannot sign in through the provider.
    engine(
        db,
        &[
            "user",
            "set",
            "--site",
            s,
            "--email",
            "carol@example.org",
            "--active",
            "false",
        ],
        None,
    );
    let mut f = Browser::new(port);
    let r = start(&mut f, "dex");
    let back = dex_login(dex_port, &r, "carol@example.org");
    let r = f.get(&path_of(&back));
    assert_eq!(r.status, 403, "{}", r.body);
    assert!(no_session(&f));
    let log_text = server.log();
    assert!(!log_text.contains(SECRET), "the client secret is logged");
    drop(server);

    // 8. A public client (PKCE only, no secret) of the same provider: the
    // identity is the same (issuer, subject), so Alice is recognised.
    std::fs::write(
        site.join("site.toml"),
        std::fs::read_to_string(site.join("site.toml")).unwrap().replace(
            &providers(issuer),
            &format!(
                "[[auth.oidc]]\nname = \"dexpub\"\nlabel = \"Dex public\"\nissuer = \"{issuer}\"\n\
                 client_id = \"wrought-public\"\npublic = true\n"
            ),
        ),
    )
    .unwrap();
    let (server, _) = serve_on(port, db, &site, &dir.path().join("serve2.log"), &[]);
    let mut g = Browser::new(port);
    let r = start(&mut g, "dexpub");
    let back = dex_login(dex_port, &r, "alice@example.org");
    let r = g.get(&path_of(&back));
    assert_eq!(r.status, 303, "{}", r.body);
    signed_in_as(&mut g, "alice@example.org");
    drop(server);
}

/// Run `stmt` in the accounts' database; the first column of its first row.
fn sql(db: &str, stmt: &str) -> i64 {
    let (url, stmt) = (url_of(db, stmt), stmt.to_string());
    let run = async move {
        let mut c = engine_db::DbConfig::new(url);
        c.max_connections = 1;
        let d = engine_db::Db::connect(&c).await.unwrap();
        let n = engine_db::testing::query_i64(&d, &stmt).await.unwrap();
        d.close().await;
        n
    };
    std::thread::spawn(|| tokio::runtime::Runtime::new().unwrap().block_on(run))
        .join()
        .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn privileged_accounts_also_need_their_passkey() {
    let Ok(issuer) = std::env::var("ENGINE_TEST_OIDC_ISSUER") else {
        eprintln!("skipping: set ENGINE_TEST_OIDC_ISSUER (deploy/compose.oidc.yml) to run");
        return;
    };
    let Some(t) = TestDb::create("oidc_step").await else {
        return;
    };
    let claim = fixed_port(&[
        31111, 31112, 31113, 31114, 31115, 31116, 31117, 31118, 31119,
    ]);
    let (url, port) = (t.url.clone(), claim.port);
    tokio::task::spawn_blocking(move || passkey_step(&url, &issuer, port))
        .await
        .unwrap();
    drop(claim);
    t.cleanup().await;
}

const STEP: &str = "/account/passkey-step/";
const SESSION: &str = "__Host-hammerwright_session";

/// Sign alice's provider identity in, on the way to `/admin/`.
fn through_provider(port: u16, dex_port: u16) -> (Browser, Resp) {
    let mut b = Browser::new(port);
    let csrf = hidden(&b.get("/account/login/").body, "_csrf");
    let r = b.post(
        "/account/oidc/dex/start/",
        &[("_csrf", &csrf), ("next", "/admin/")],
    );
    let back = dex_login(dex_port, &r, "alice@example.org");
    let r = b.get(&path_of(&back));
    (b, r)
}

fn passkey_step(db: &str, issuer: &str, port: u16) {
    let dex_port = provider_port(issuer);
    let dir = tempfile::tempdir().unwrap();
    // `admin_passkeys = 0` turns the admin's own passkey rule off, not this one.
    let providers = format!("admin_passkeys = 0\n\n{}", providers(issuer));
    let site = site(dir.path(), port, &providers);
    // The admin is there only with a content type.
    std::fs::create_dir_all(site.join("types")).unwrap();
    std::fs::write(
        site.join("types/note.toml"),
        "label = \"Note\"\n\n[[fields]]\nname = \"title\"\ntype = \"text\"\n",
    )
    .unwrap();
    let s = site.to_str().unwrap();
    engine(db, &["types", "sync", "--site", s], None);
    engine(db, &["migrate", "--site", s], None);
    engine(db, &["build", "--site", s], None);
    let roles = ["super_admin", "admin", "developer"];
    let email = |role: &str| format!("{}@example.org", role.replace('_', "-"));
    for role in roles {
        let args = [
            "user",
            "create",
            "--site",
            s,
            "--email",
            &email(role),
            "--role",
            role,
        ];
        engine(db, &args, None);
    }
    let env = [("ENGINE_OIDC_DEX_CLIENT_SECRET", SECRET)];
    let (server, _) = serve_on(port, db, &site, &dir.path().join("serve.log"), &env);

    // An editor's provider sign-in is one step, and counts as fresh.
    let (mut alice, r) = through_provider(port, dex_port);
    assert_eq!((r.status, r.location()), (303, "/admin/"), "{}", r.body);
    assert_eq!(alice.get("/admin/").status, 200);
    let page = alice.get("/account/passkeys/");
    assert_eq!(page.status, 200);
    let r = alice.get(STEP);
    assert_eq!((r.status, r.location()), (303, "/admin/"));

    // Given a privileged role, that session doesn't carry it.
    let alice_id = sql(db, "SELECT user_id FROM engine_oidc_identities");
    let to_role = |role: &str| {
        sql(
            db,
            &format!(
                "UPDATE engine_user_roles SET role = '{role}' WHERE user_id = {alice_id} \
                 RETURNING user_id"
            ),
        );
    };
    for role in roles {
        to_role(role);
        for path in ["/admin/", "/account/profile/", "/account/passkeys/"] {
            let r = alice.get(path);
            assert_eq!(r.status, 303, "{role} {path}");
            assert!(r.location().starts_with("/account/login/"), "{role} {path}");
        }
        // Without a passkey the provider gives no session at all, so no way
        // to add one.
        let (mut b, r) = through_provider(port, dex_port);
        assert_eq!(r.status, 403, "{role}: {}", r.body);
        assert!(r.body.contains("setup link"), "{}", r.body);
        assert!(no_session(&b), "{role}");
        assert_eq!(b.get("/account/passkeys/").status, 303);
    }
    to_role("editor");
    assert_eq!(alice.get("/admin/").status, 200);

    for role in roles {
        Browser::new(port).sign_in(&email(role));
    }
    for (i, role) in roles.into_iter().enumerate() {
        let me = email(role);
        let id = account_id(db, SITE_KEY, &me);
        sql(
            db,
            &format!("UPDATE engine_oidc_identities SET user_id = {id} RETURNING user_id"),
        );
        let devices = format!("SELECT count(*) FROM engine_known_devices WHERE user_id = {id}");
        let before = sql(db, &devices);

        let (mut b, r) = through_provider(port, dex_port);
        assert_eq!(r.status, 303, "{role}: {}", r.body);
        assert_eq!(r.location(), format!("{STEP}?next=/admin/"));
        let half = b.jar[SESSION].clone();
        let step = r.location().to_string();
        let page = b.get(&step);
        assert_eq!(page.status, 200, "{}", page.body);
        assert_eq!(hidden(&page.body, "next"), "/admin/");
        let csrf = hidden(&page.body, "_csrf");
        assert_eq!(sql(db, &devices), before, "no device noted yet");

        // The half session opens nothing else.
        for path in [
            "/admin/",
            "/admin/users/",
            "/account/profile/",
            "/account/passkeys/",
            "/account/backup/",
            "/account/recheck/",
            "/account/notices/",
        ] {
            let r = b.get(path);
            assert_eq!(r.status, 303, "{role} {path}");
            assert!(r.location().starts_with("/account/login/"), "{role} {path}");
        }
        for (path, action) in [
            ("/account/passkeys/", "add"),
            ("/account/passkeys/", "codes"),
            ("/account/backup/", "codes"),
            ("/account/recheck/", ""),
            ("/account/profile/", ""),
            ("/account/oidc/dex/link/", ""),
            ("/account/oidc/unlink/", ""),
        ] {
            let r = b.post(path, &[("_csrf", &csrf), ("action", action), ("code", "x")]);
            assert_eq!(r.status, 303, "{role} {path}");
            assert!(r.location().starts_with("/account/login/"), "{role} {path}");
        }
        for purpose in ["register", "confirm"] {
            let form = [("_csrf", csrf.as_str()), ("purpose", purpose)];
            assert_eq!(b.post("/account/passkey/options/", &form).status, 403);
        }
        for path in ["/admin/api/components", "/admin/api/items/note/1/"] {
            assert_eq!(b.get(path).status, 401, "{role} {path}");
        }
        let r = b.post(STEP, &[("_csrf", "wrong"), ("code", "x")]);
        assert_eq!(r.status, 403);

        // Another account's passkey, though it answers this very challenge.
        let other = email(roles[(i + 1) % roles.len()]);
        let answer = b.answer(&other, &csrf, "step");
        let r = b.post(STEP, &[("_csrf", &csrf), ("credential", &answer)]);
        assert_eq!(r.status, 401, "{role}: {}", r.body);
        assert_eq!(b.get("/admin/").status, 303);

        // Its own: a new full session, on to `next`; the half one is gone.
        let answer = b.answer(&me, &csrf, "step");
        let form = [
            ("_csrf", csrf.as_str()),
            ("credential", answer.as_str()),
            ("next", "/admin/"),
        ];
        let r = b.post(STEP, &form);
        assert_eq!((r.status, r.location()), (303, "/admin/"), "{}", r.body);
        assert_ne!(b.jar[SESSION], half);
        assert_eq!(b.get("/admin/").status, 200, "{role}");
        assert_eq!(sql(db, &devices), before + 1);
        let mut old = Browser::new(port);
        old.jar.insert(SESSION.into(), half);
        let r = old.post(STEP, &form);
        assert!(r.location().starts_with("/account/login/"), "{r:?}");

        // A recovery code of the same account instead; a wrong one is not.
        let code = format!("ABCDEFGHIJKLMN{i}P");
        let store = |code: &str, user: i64| {
            sql(
                db,
                &format!(
                    "INSERT INTO engine_recovery_codes (code_hash, user_id, created_at, pending) \
                     VALUES (sha256('{code}'), {user}, now(), false) RETURNING user_id"
                ),
            );
        };
        store(&code, id);
        let theirs = format!("ZZZZEFGHIJKLMN{i}P");
        store(&theirs, account_id(db, SITE_KEY, &other));
        let (mut b, _) = through_provider(port, dex_port);
        let csrf = hidden(&b.get(STEP).body, "_csrf");
        for bad in ["nonsense", &theirs] {
            let r = b.post(STEP, &[("_csrf", &csrf), ("code", bad)]);
            assert_eq!(r.status, 401, "{role}: {}", r.body);
        }
        let r = b.post(STEP, &[("_csrf", &csrf), ("code", &code)]);
        assert_eq!(r.location(), "/account/passkeys/?done=recovered");
        assert_eq!(b.get("/admin/").status, 200, "{role}");

        // Left alone, the half session ends after ten minutes.
        let (mut b, _) = through_provider(port, dex_port);
        assert_eq!(b.get(STEP).status, 200);
        let left = "SELECT extract(epoch FROM max(expires_at) - now())::bigint \
                    FROM engine_sessions WHERE stage = 'passkey'";
        assert!((1..=600).contains(&sql(db, left)));
        sql(
            db,
            "UPDATE engine_sessions SET expires_at = now() WHERE stage = 'passkey' \
             RETURNING user_id",
        );
        assert!(b.get(STEP).location().starts_with("/account/login/"));
        // Failed tries count per address: start the next role afresh.
        sql(
            db,
            "WITH d AS (DELETE FROM engine_auth_events RETURNING 1) SELECT count(*) FROM d",
        );
    }

    // An account from before one role per account that has yet to choose
    // counts as holding the privileged role it may choose (D039, D056).
    let me = "undecided@example.org";
    let args = [
        "user", "create", "--site", s, "--email", me, "--role", "editor",
    ];
    engine(db, &args, None);
    let id = account_id(db, SITE_KEY, me);
    let second = |role: &str| {
        sql(
            db,
            &format!(
                "INSERT INTO engine_user_roles (user_id, role) VALUES ({id}, '{role}') \
                 RETURNING user_id"
            ),
        );
    };
    sql(
        db,
        &format!("UPDATE engine_oidc_identities SET user_id = {id} RETURNING user_id"),
    );
    second("super_admin");
    let (mut b, r) = through_provider(port, dex_port);
    let reached = b.reach_through_choice("super_admin");
    assert!(reached.is_empty(), "through the provider: {reached:?}");
    assert_eq!(r.status, 403, "{}", r.body);
    assert!(r.body.contains("setup link"), "{}", r.body);
    assert!(no_session(&b));
    // The setup link from the command line lets it in, to choose.
    let mut b = Browser::new(port);
    assert_eq!(b.sign_in(me).status, 303);
    assert_eq!(b.get("/admin/").location(), "/admin/role-choice/");
    // With that passkey the provider's sign-in owes it.
    let (mut half, r) = through_provider(port, dex_port);
    assert_eq!(r.location(), format!("{STEP}?next=/admin/"), "{}", r.body);
    assert_eq!(half.get("/admin/role-choice/").status, 303);
    let csrf = hidden(&b.get("/admin/role-choice/").body, "_csrf");
    let r = b.post(
        "/admin/role-choice/",
        &[("_csrf", &csrf), ("role", "super_admin")],
    );
    assert_eq!((r.status, r.location()), (303, "/admin/"), "{}", r.body);
    let roles = format!("SELECT count(*) FROM engine_user_roles WHERE user_id = {id}");
    assert_eq!(sql(db, &roles), 1);
    // Only unprivileged roles to choose from: one step, as before.
    let one = format!(
        "UPDATE engine_user_roles SET role = 'editor' WHERE user_id = {id} RETURNING user_id"
    );
    sql(db, &one);
    second("contributor");
    let (mut b, r) = through_provider(port, dex_port);
    assert_eq!((r.status, r.location()), (303, "/admin/"), "{}", r.body);
    let csrf = hidden(&b.get("/admin/role-choice/").body, "_csrf");
    let r = b.post(
        "/admin/role-choice/",
        &[("_csrf", &csrf), ("role", "editor")],
    );
    assert_eq!((r.status, r.location()), (303, "/admin/"), "{}", r.body);
    drop(server);
}
