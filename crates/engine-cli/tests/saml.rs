//! SAML sign-in end to end: two nodes of the real `engine` binary on one
//! throwaway database, and a pretend identity provider in this process
//! (`engine_auth::saml::testidp`). Covers the hand-over from the provider's
//! cross-site post to the browser that asked, answers used twice or in
//! another browser, sign-ins started at the provider, the refused takeover
//! of an account by its address, linking, unlinking, and the passkey a
//! privileged account still owes (D056). What a response must say is tested
//! in `engine-auth/src/saml/tests.rs`.
//!
//! Needs ENGINE_TEST_DATABASE_URL; skipped otherwise.

#![cfg(all(feature = "saml", feature = "roles"))]

mod common;

use std::path::{Path, PathBuf};

use common::*;
use engine_auth::saml::testidp::{Answer, TestIdp, posted, request_in};
use engine_db::testing::TestDb;

const IDP: &str = "https://idp.example.edu/idp";
const BOB_PW: &str = "bob's local password, long";
const SESSION: &str = "__Host-hammerwright_session";

#[tokio::test(flavor = "multi_thread")]
async fn sign_in_through_a_saml_provider() {
    let Some(t) = TestDb::create("saml_e2e").await else {
        return;
    };
    let url = t.url.clone();
    tokio::task::spawn_blocking(move || scenario(&url))
        .await
        .unwrap();
    t.cleanup().await;
}

fn site(dir: &Path, port: u16, certificate: &str) -> PathBuf {
    let site = dir.join("site");
    std::fs::create_dir_all(site.join("templates")).unwrap();
    std::fs::write(
        site.join("site.toml"),
        format!(
            "[site]\nname = \"SAML test\"\nbase_url = \"http://localhost:{port}\"\n\n\
             [[routes]]\npath = \"/\"\ntemplate = \"index.html\"\n\n\
             [[routes]]\npath = \"/signin/\"\ntemplate = \"signin.html\"\nmode = \"request\"\n\n\
             [auth]\ndefault_roles = [\"editor\"]\nmax_failures_per_address = 40\n\n\
             [[auth.saml]]\nname = \"campus\"\nlabel = \"Campus\"\nentity_id = \"{IDP}\"\n\
             sso_url = \"https://idp.example.edu/sso?tenant=1\"\n\
             certificates = [\"{certificate}\"]\ncreate_accounts = true\n"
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

/// Start a sign-in on the login page; the request's ID.
fn start(b: &mut Browser) -> String {
    let csrf = hidden(&b.get("/account/login/").body, "_csrf");
    let r = b.post(
        "/account/saml/campus/start/",
        &[("_csrf", &csrf), ("next", "/signin/")],
    );
    assert_eq!(r.status, 303, "{}", r.body);
    assert!(
        r.location()
            .starts_with("https://idp.example.edu/sso?tenant=1&SAMLRequest="),
        "{}",
        r.location()
    );
    request_in(r.location()).0
}

/// Post a provider's answer as its page does: from another origin, without
/// this site's cookies.
fn post_answer(port: u16, xml: &str) -> Resp {
    let body = format!(
        "SAMLResponse={}",
        engine_core::web::url_encode(&posted(xml))
    );
    let r = Browser::new(port).request(
        "POST",
        "/account/saml/acs/",
        Some(body),
        &[("Origin", "https://idp.example.edu")],
    );
    assert!(r.header("set-cookie").is_none(), "the answer set a cookie");
    r
}

fn scenario(db: &str) {
    let idp = TestIdp::new();
    let dir = tempfile::tempdir().unwrap();
    let port = free_port();
    let base = format!("http://localhost:{port}");
    let site = site(dir.path(), port, &idp.certificate());
    let s = site.to_str().unwrap();
    engine(db, &["migrate", "--site", s], None);
    engine(db, &["build", "--site", s], None);
    for (email, role, pw) in [
        ("admin@example.edu", "admin", "admin password, long enough"),
        ("bob@example.edu", "editor", BOB_PW),
    ] {
        let args = [
            "user",
            "create",
            "--site",
            s,
            "--email",
            email,
            "--role",
            role,
            "--password-stdin",
        ];
        engine(db, &args, Some(&format!("{pw}\n")));
    }
    passwords_on(db, &site);
    let (_one, _) = serve_on(port, db, &site, &dir.path().join("one.log"), &[]);
    // Another node of the same site, so with the same public address.
    let (_two, port2) = serve(
        db,
        &site,
        &dir.path().join("two.log"),
        &[("ENGINE_PUBLIC_URL", &base)],
    );
    let answer = |request: &str, subject: &str| Answer::new(IDP, &base, request, subject);

    // What the site says of itself.
    let mut a = Browser::new(port);
    let m = a.get("/account/saml/metadata/");
    assert_eq!(m.status, 200);
    assert_eq!(
        m.header("content-type"),
        Some("application/samlmetadata+xml")
    );
    for want in [
        format!("entityID=\"{base}/account/saml/metadata/\""),
        format!("Location=\"{base}/account/saml/acs/\""),
        "WantAssertionsSigned=\"true\"".into(),
        "nameid-format:persistent".into(),
    ] {
        assert!(m.body.contains(&want), "{want} in {}", m.body);
    }

    // The buttons, and the policy that lets their forms lead there.
    let page = a.get("/account/login/");
    assert!(page.body.contains("Sign in with Campus"), "{}", page.body);
    assert!(page.body.contains("action=\"/account/saml/campus/start/\""));
    let csp = page.header("content-security-policy").unwrap();
    assert!(
        csp.contains("form-action 'self' https://idp.example.edu;"),
        "{csp}"
    );
    let comp = a.get("/signin/");
    assert!(comp.body.contains("Sign in with Campus"), "{}", comp.body);

    // Starting needs the signed-out token.
    let r = a.post("/account/saml/campus/start/", &[("next", "/")]);
    assert_eq!(r.status, 403);
    assert_eq!(a.post("/account/saml/nope/start/", &[]).status, 404);

    // 1. Ada has no account: the provider makes one.
    let request = start(&mut a);
    let attempt = a
        .set_cookies
        .iter()
        .rfind(|c| c.starts_with("__Host-hammerwright_saml="))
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
    let ada = answer(&request, "ada");
    let xml = idp.answer(&ada);
    // The answer may come to another node.
    let r = post_answer(port2, &xml);
    assert_eq!(r.status, 303, "{}", r.body);
    let finish = r.location().to_string();
    assert!(
        finish.starts_with("/account/saml/finish/?ticket="),
        "{finish}"
    );
    // Who she is waits sealed.
    let plain = "SELECT count(*) FROM engine_saml_attempts \
                 WHERE position('ada@example.edu' in encode(answer, 'escape')) > 0 \
                 OR answer IS NULL";
    assert_eq!(sql(db, plain), 0);
    // The ticket is nothing without the cookie of the browser that asked:
    // not in a browser without one, nor in one with a sign-in of its own,
    // which goes on after it.
    let r = Browser::new(port).get(&finish);
    assert_eq!(r.status, 400, "{}", r.body);
    let mut victim = Browser::new(port);
    let own = start(&mut victim);
    let r = victim.get(&finish);
    assert_eq!(r.status, 400, "{}", r.body);
    assert!(r.body.contains("not started in this browser"), "{}", r.body);
    assert!(!victim.jar.contains_key(SESSION));
    let r = post_answer(port, &idp.answer(&answer(&own, "victor")));
    assert_eq!(victim.get(r.location()).status, 303);
    assert!(victim.jar.contains_key(SESSION));
    // Nor is the cookie anything without the ticket.
    let r = a.get("/account/saml/finish/");
    assert_eq!(r.status, 400);
    let r = a.get(&finish);
    assert_eq!((r.status, r.location()), (303, "/signin/"), "{}", r.body);
    let profile = a.get("/account/profile/");
    assert!(profile.body.contains("ada@example.edu"), "{}", profile.body);
    assert!(profile.body.contains("Unlink Campus"), "{}", profile.body);

    // 2. Used up: the ticket, the answer (on either node), the request.
    assert_eq!(a.get(&finish).status, 400);
    for p in [port, port2] {
        let r = post_answer(p, &xml);
        assert_eq!(r.status, 400, "{}", r.body);
    }
    let r = post_answer(port2, &idp.answer(&answer(&request, "ada")));
    assert_eq!(r.status, 400);
    assert!(r.body.contains("did not ask Campus"), "{}", r.body);
    let log = std::fs::read_to_string(dir.path().join("two.log")).unwrap();
    assert!(log.contains("its assertion was used before"), "{log}");
    // The same assertion in answer to a request in progress, had a provider
    // signed that.
    let mut again = answer(&start(&mut Browser::new(port)), "ada");
    again.assertion_id = ada.assertion_id.clone();
    assert_eq!(post_answer(port, &idp.answer(&again)).status, 400);

    // 3. Started at the provider: refused, and says why.
    let xml = idp.answer(&answer("_x", "ada"));
    let r = post_answer(port, &xml.replacen(" InResponseTo=\"_x\"", "", 1));
    assert_eq!(r.status, 400);
    assert!(r.body.contains("Sign-ins start on this site"), "{}", r.body);
    // An answer to a request this site never made.
    assert_eq!(post_answer(port, &xml).status, 400);
    // Nobody the site could know again.
    let mut b = Browser::new(port);
    let mut t = answer(&start(&mut b), "ada");
    t.format = t.format.replace("persistent", "transient");
    let r = post_answer(port, &idp.answer(&t));
    assert_eq!(r.status, 400);
    assert!(r.body.contains("lasting identifier"), "{}", r.body);
    // No answer at all, and one of a provider the site doesn't know.
    assert_eq!(post_answer(port, "x").status, 400);
    let r = post_answer(
        port,
        &idp.answer(&Answer::new("https://x", &base, "_x", "ada")),
    );
    assert!(r.body.contains("this site knows"), "{}", r.body);

    // 4. An identity with Bob's address is not Bob.
    let bob = |b: &mut Browser, link: bool| {
        let request = if link {
            let csrf = hidden(&b.get("/account/profile/").body, "_csrf");
            let r = b.post("/account/saml/campus/link/", &[("_csrf", &csrf)]);
            request_in(r.location()).0
        } else {
            start(b)
        };
        let r = post_answer(port, &idp.answer(&answer(&request, "bob")));
        assert_eq!(r.status, 303, "{}", r.body);
        b.get(r.location())
    };
    let r = bob(&mut b, false);
    assert_eq!(r.status, 409, "{}", r.body);
    assert!(r.body.contains("Link your account first"), "{}", r.body);
    assert!(!b.jar.contains_key(SESSION));
    // He links it on his profile, and it is.
    assert_eq!(b.login("bob@example.edu", BOB_PW).status, 303);
    let r = b.post("/account/saml/campus/link/", &[("_csrf", "wrong")]);
    assert_eq!(r.status, 403);
    let r = bob(&mut b, true);
    assert_eq!(
        r.location(),
        "/account/profile/?done=oidc-linked",
        "{}",
        r.body
    );
    let mut c = Browser::new(port);
    assert_eq!(bob(&mut c, false).status, 303);
    let profile = c.get("/account/profile/").body;
    assert!(profile.contains("bob@example.edu"), "{profile}");
    // Kept apart from OpenID Connect issuers.
    let kept = format!("SELECT count(*) FROM engine_oidc_identities WHERE issuer = 'saml:{IDP}'");
    assert_eq!(sql(db, &kept), 3);
    // He has a password, so he can unlink it.
    let csrf = hidden(&profile, "_csrf");
    let form = [("_csrf", csrf.as_str()), ("issuer", &format!("saml:{IDP}"))];
    let r = c.post("/account/saml/unlink/", &form);
    assert_eq!(r.location(), "/account/profile/?done=oidc-unlinked");
    assert_eq!(sql(db, &kept), 2);

    // 5. An administrator's identity still owes the passkey, and without
    // one there is no session (D056).
    let admin = account_id(db, SITE_KEY, "admin@example.edu");
    let moved = format!(
        "UPDATE engine_oidc_identities SET user_id = {admin} WHERE subject = 'ada' \
         RETURNING user_id"
    );
    sql(db, &moved);
    let mut d = Browser::new(port);
    let request = start(&mut d);
    let r = post_answer(port, &idp.answer(&answer(&request, "ada")));
    let r = d.get(r.location());
    assert_eq!(r.status, 403, "{}", r.body);
    assert!(r.body.contains("needs a passkey"), "{}", r.body);
    assert!(!d.jar.contains_key(SESSION));

    // Nor is there a way round it through the choice an account with
    // several old roles still has to make (D039).
    let two = format!(
        "INSERT INTO engine_user_roles (user_id, role) VALUES ({admin}, 'editor') \
         RETURNING user_id"
    );
    sql(db, &two);
    let mut d = Browser::new(port);
    let request = start(&mut d);
    let r = post_answer(port, &idp.answer(&answer(&request, "ada")));
    let r = d.get(r.location());
    let reached = d.reach_through_choice("admin");
    assert!(reached.is_empty(), "through the provider: {reached:?}");
    assert_eq!(r.status, 403, "{}", r.body);
    assert!(!d.jar.contains_key(SESSION));

    // 6. Failures count against the client's address, as passwords' do.
    let limited = (0..40).any(|_| post_answer(port, "x").status == 429);
    assert!(limited);
}
