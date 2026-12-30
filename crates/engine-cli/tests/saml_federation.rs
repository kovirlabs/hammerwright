//! Sign-in through a federation end to end: the real `engine` binary, its
//! metadata job, and a pretend federation with two universities, from a file
//! in the site's folder. Covers the chooser, a provider's change of key, a
//! scope that isn't its own, one university answering for another, metadata
//! that ended, and the passkey a privileged account still owes (D056).
//! What metadata must say is tested in `engine-auth`.
//!
//! Needs ENGINE_TEST_DATABASE_URL; skipped otherwise.

#![cfg(all(feature = "saml", feature = "roles", feature = "jobs"))]

mod common;

use common::*;
use engine_auth::saml::PAIRWISE_ID;
use engine_auth::saml::testidp::{Answer, Member, TestIdp, aggregate, posted, request_in};
use engine_db::Timestamp;
use engine_db::testing::TestDb;

const SESSION: &str = "__Host-hammerwright_session";

#[tokio::test(flavor = "multi_thread")]
async fn sign_in_through_a_federation() {
    let Some(t) = TestDb::create("saml_fed_e2e").await else {
        return;
    };
    let url = t.url.clone();
    tokio::task::spawn_blocking(move || scenario(&url))
        .await
        .unwrap();
    t.cleanup().await;
}

/// Run `stmt` in its table's database; the first column of its first row.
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

fn scenario(db: &str) {
    let (fed, idp, next, other) = (
        TestIdp::new(),
        TestIdp::new(),
        TestIdp::new(),
        TestIdp::new(),
    );
    let dir = tempfile::tempdir().unwrap();
    let port = free_port();
    let base = format!("http://localhost:{port}");
    let mut a = Member::new("a.example", "University of A", &idp);
    let b = Member::new("b.example", "B College", &other);
    let site = dir.path().join("site");
    std::fs::create_dir_all(site.join("templates")).unwrap();
    std::fs::write(
        site.join("templates/index.html"),
        "<!doctype html><title>Home</title><p>Home page</p>",
    )
    .unwrap();
    std::fs::write(
        site.join("site.toml"),
        format!(
            "[site]\nname = \"Federation test\"\nbase_url = \"{base}\"\n\n\
             [[routes]]\npath = \"/\"\ntemplate = \"index.html\"\n\n\
             [auth]\ndefault_roles = [\"editor\"]\nmax_failures_per_address = 40\n\
             saml_certificates = [\"{}\", \"{}\"]\n\n\
             [[auth.saml_federation]]\nname = \"fed\"\nlabel = \"your university\"\n\
             metadata_file = \"fed.xml\"\nsigning_certificates = [\"{}\"]\n\
             registration_authorities = [\"https://federation.example\"]\ncreate_accounts = true\n",
            idp.certificate(),
            next.certificate(),
            fed.certificate(),
        ),
    )
    .unwrap();
    let publish = |a: &Member| {
        // More than the chooser shows at once.
        let more: String = (0..25)
            .map(|n| Member::new(&format!("z{n}.example"), &format!("Zed {n}"), &other).listed())
            .collect();
        let inner = a.listed() + &b.listed() + &more;
        let until = Timestamp::now().plus_minutes(60);
        let doc = fed.sign_metadata(&aggregate(&inner, until));
        std::fs::write(site.join("fed.xml"), doc).unwrap();
    };
    publish(&a);
    let s = site.to_str().unwrap();
    engine(db, &["migrate", "--site", s], None);
    engine(db, &["build", "--site", s], None);
    let args = [
        "user",
        "create",
        "--site",
        s,
        "--email",
        "admin@a.example",
        "--role",
        "admin",
        "--password-stdin",
    ];
    engine(db, &args, Some("admin password, long enough\n"));
    let log = dir.path().join("one.log");
    let (_server, _) = serve_on(port, db, &site, &log, &[]);
    let usable = "SELECT count(*) FROM engine_saml_entities WHERE expires_at > now()";
    wait_for("the first metadata", || sql(db, usable) == 27);

    // This site's own metadata: the next certificate beside the current one.
    let mut v = Browser::new(port);
    let m = v.get("/account/saml/metadata/").body;
    let (one, two) = (idp.certificate(), next.certificate());
    assert!(m.find(&one).unwrap() < m.find(&two).unwrap(), "{m}");
    assert!(m.contains("<saml:AttributeValue>pairwise-id<"), "{m}");
    assert!(!m.contains("NameIDFormat"), "{m}");

    // The button leads to the chooser, which is plain forms.
    let login = v.get("/account/login/").body;
    assert!(login.contains("Sign in with your university"), "{login}");
    let csrf = hidden(&login, "_csrf");
    let form = [("_csrf", csrf.as_str()), ("next", "/x/")];
    let r = v.post("/account/saml/fed/start/", &form);
    assert_eq!(r.location(), "/account/saml/fed/?next=/x/");
    let page = v.get(r.location());
    assert!(page.body.contains("B College"), "{}", page.body);
    assert!(page.body.contains("There are more"), "{}", page.body);
    assert_eq!(page.body.matches("name=\"entity\"").count(), 20);
    let page = v.get("/account/saml/fed/?q=OF+univ&next=/x/");
    assert_eq!(page.body.matches("name=\"entity\"").count(), 1);
    let csp = page.header("content-security-policy").unwrap();
    assert!(
        csp.contains("form-action 'self' https://idp.a.example;"),
        "{csp}"
    );
    let page = v.get("/account/saml/fed/?q=%22%3E%3Cb%3E").body;
    assert!(
        page.contains("None found") && !page.contains("<b>"),
        "{page}"
    );
    assert_eq!(v.get("/account/saml/nope/").status, 404);
    // Linking needs an account.
    let r = v.get("/account/saml/fed/?link=1");
    assert!(r.location().starts_with("/account/login/"));

    let start = |v: &mut Browser, m: &Member| {
        let page = v.get("/account/saml/fed/?next=/").body;
        let form = [
            ("_csrf", hidden(&page, "_csrf")),
            ("entity", m.entity_id.clone()),
        ];
        let form: Vec<(&str, &str)> = form.iter().map(|(k, v)| (*k, v.as_str())).collect();
        v.post("/account/saml/fed/start/", &form)
    };
    let answer = |v: &mut Browser, to: &Member, from: &Member, key: &TestIdp, id: &str| {
        let r = start(v, to);
        assert!(r.location().starts_with(&to.sso_url), "{}", r.location());
        let (request, xml) = request_in(r.location());
        assert!(!xml.contains("NameIDPolicy"), "{xml}");
        let mut a = Answer::new(&from.entity_id, &base, &request, "x");
        a.format = a.format.replace("persistent", "transient");
        a.email = id.into();
        a.attributes = vec![(PAIRWISE_ID.into(), id.into())];
        let body = engine_core::web::url_encode(&posted(&key.answer(&a)));
        Browser::new(port).request(
            "POST",
            "/account/saml/acs/",
            Some(format!("SAMLResponse={body}")),
            &[("Origin", "https://idp.a.example")],
        )
    };
    let logged = |what: &str| {
        let text = read(&log);
        assert!(text.contains(what), "{what} in {text}");
    };

    // Ada of A gets an account.
    let mut ada = Browser::new(port);
    let r = answer(&mut ada, &a, &a, &idp, "ada@a.example");
    assert_eq!(r.status, 303, "{}", r.body);
    assert_eq!(ada.get(r.location()).status, 303);
    let profile = ada.get("/account/profile/").body;
    assert!(profile.contains("Unlink University of A"), "{profile}");
    assert!(profile.contains("/account/saml/fed/link/"), "{profile}");
    let kept = "SELECT count(*) FROM engine_oidc_identities WHERE issuer = \
                'saml:https://idp.a.example/idp' AND subject LIKE 'pairwise-id:%' \
                AND subject NOT LIKE '%ada%'";
    assert_eq!(sql(db, kept), 1);

    // B can't speak of A's people, nor in A's place.
    let mut v = Browser::new(port);
    let r = answer(&mut v, &b, &b, &other, "ada@a.example");
    assert_eq!(r.status, 400, "{}", r.body);
    logged("not in a scope of the provider (b.example)");
    let r = answer(&mut v, &a, &b, &other, "ada@b.example");
    assert_eq!(r.status, 400, "{}", r.body);
    logged("its request is not in progress");
    let r = answer(&mut v, &a, &a, &other, "ada@a.example");
    assert_eq!(r.status, 400, "{}", r.body);
    logged("configured certificates");

    // A changes its key: the next one counts once the metadata has it.
    let r = answer(&mut v, &a, &a, &next, "ada@a.example");
    assert_eq!(r.status, 400, "{}", r.body);
    a.certificates.push(next.certificate());
    publish(&a);
    let due = "UPDATE engine_job_schedules SET next_run_at = now() \
               WHERE name = 'engine.saml_metadata.fed' RETURNING 1::bigint";
    assert_eq!(sql(db, due), 1);
    let both = "SELECT count(*) FROM engine_saml_entities WHERE cardinality(keys) = 2";
    wait_for("the next metadata", || sql(db, both) == 1);
    for key in [&idp, &next] {
        let mut v = Browser::new(port);
        let r = answer(&mut v, &a, &a, key, "ada@a.example");
        assert_eq!(r.status, 303, "{}", r.body);
        assert_eq!(v.get(r.location()).status, 303);
        assert!(v.jar.contains_key(SESSION));
    }

    // An administrator's identity owes the passkey (D056).
    let admin = account_id(db, SITE_KEY, "admin@a.example");
    let moved = format!("UPDATE engine_oidc_identities SET user_id = {admin} RETURNING user_id");
    sql(db, &moved);
    let mut v = Browser::new(port);
    let r = answer(&mut v, &a, &a, &next, "ada@a.example");
    let r = v.get(r.location());
    assert_eq!(r.status, 403, "{}", r.body);
    assert!(r.body.contains("needs a passkey"), "{}", r.body);
    assert!(!v.jar.contains_key(SESSION));

    // The metadata ends: no sign-in through it, and the log says what to do.
    let end = "WITH e AS (UPDATE engine_saml_entities SET expires_at = now() - interval \
               '1 minute' RETURNING 1) SELECT count(*) FROM e";
    assert_eq!(sql(db, end), 27);
    let mut v = Browser::new(port);
    let r = v.get("/account/saml/fed/");
    assert_eq!(r.status, 503, "{}", r.body);
    assert!(r.body.contains("does not work at the moment"), "{}", r.body);
    logged("saml: fed: sign-in refused: its metadata, last fetched");
}
