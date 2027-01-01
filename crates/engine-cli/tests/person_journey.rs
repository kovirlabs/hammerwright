//! One person across the features of v0.1.3, on the real `engine` binary
//! with two databases: provisioned by SCIM, signed in through SAML, editing
//! inside their section, an app connected, a form sent with a consent;
//! exported; an erasure that a legal hold stops short; and, once the holds
//! are lifted, erased. Then every table of both databases is searched for
//! their name and address. Only the tables `docs/content/docs/privacy.md`
//! names ("What stays, and why") may have them.
//!
//! Needs ENGINE_TEST_DATABASE_URL; skipped otherwise.

#![cfg(all(
    feature = "app",
    feature = "saml",
    feature = "oauth",
    feature = "roles"
))]

mod common;

use std::path::{Path, PathBuf};

use base64::Engine as _;
use common::*;
use engine_auth::saml::testidp::{Answer, TestIdp, posted, request_in};
use engine_db::testing::{SPLIT_ENV, TestDb};
use serde_json::{Value as Json, json};
use sha2::Digest as _;

const IDP: &str = "https://idp.example.edu/idp";
const ADA: &str = "ada.quillfeather@example.org";
/// Words nothing else on the site uses, so a search finds only the person.
const MARKS: [&str; 2] = ["quillfeather", "Adaline"];
const BOSS: &str = "boss@example.org";
const BACK: &str = "https://app.example/cb";
const VERIFIER: &str = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
/// privacy.md, "What stays, and why": the audit log and the operators'
/// alerts, both removed by age.
const STAYS: [&str; 2] = ["engine_audit", "engine_alerts"];

#[test]
fn from_provisioning_to_erasure() {
    // Two databases, whatever the run's own setting: the promise is about
    // both. SAFETY: this binary has one test, and no thread runs yet that
    // reads the environment.
    unsafe { std::env::set_var(SPLIT_ENV, "1") };
    tokio::runtime::Runtime::new().unwrap().block_on(async {
        let Some(t) = TestDb::create("person_journey").await else {
            return;
        };
        let url = t.url.clone();
        tokio::task::spawn_blocking(move || scenario(&url))
            .await
            .unwrap();
        t.cleanup().await;
    });
}

fn site(dir: &Path, certificate: &str) -> PathBuf {
    let site = dir.join("site");
    let example = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/cms-site");
    copy_dir(&example, &site);
    let cfg = site.join("site.toml");
    let text = std::fs::read_to_string(&cfg).unwrap();
    assert!(text.contains("\n[auth]\n"));
    let text = text.replacen("\n[auth]\n", "\n[auth]\ndefault_roles = [\"member\"]\n", 1);
    std::fs::write(
        &cfg,
        format!(
            "{text}\n[auth.scim]\nenabled = true\n\n[api.oauth]\nenabled = true\n\n\
             [[auth.saml]]\nname = \"campus\"\nlabel = \"Campus\"\nentity_id = \"{IDP}\"\n\
             sso_url = \"https://idp.example.edu/sso\"\ncertificates = [\"{certificate}\"]\n\n\
             [[routes]]\npath = \"/news/\"\ntemplate = \"news.html\"\nmode = \"request\"\n\
             title = \"News\"\n"
        ),
    )
    .unwrap();
    std::fs::create_dir_all(site.join("forms")).unwrap();
    std::fs::write(
        site.join("forms/news.toml"),
        "title = \"News\"\nmoderation = \"none\"\n[spam]\nmin_seconds = 0\n\
         [[fields]]\nname = \"name\"\n\
         [[fields]]\nname = \"email\"\ntype = \"email\"\nrequired = true\n\
         [[fields]]\nname = \"ok\"\ntype = \"checkbox\"\nlabel = \"Send me news.\"\n\
         consent = \"news\"\n",
    )
    .unwrap();
    std::fs::write(
        site.join("templates/news.html"),
        "{% extends \"base.html\" %}{% block main %}<h1>{{ page.title }}</h1>\
         {{ component(\"form\", name=\"news\") }}{% endblock %}",
    )
    .unwrap();
    site
}

/// Run `f` on a connection to the database at `url`.
fn on<T: Send + 'static>(
    url: String,
    f: impl AsyncFnOnce(&engine_db::Db) -> T + Send + 'static,
) -> T {
    std::thread::spawn(|| {
        tokio::runtime::Runtime::new().unwrap().block_on(async {
            let mut c = engine_db::DbConfig::new(url);
            c.max_connections = 1;
            let d = engine_db::Db::connect(&c).await.unwrap();
            let r = f(&d).await;
            d.close().await;
            r
        })
    })
    .join()
    .unwrap()
}

fn int(db: &str, sql: &str) -> i64 {
    let s = sql.to_string();
    on(url_of(db, sql), async move |d| {
        engine_db::testing::query_i64(d, &s).await.unwrap()
    })
}

/// The tables of the database at `url` with one of [`MARKS`] in any column,
/// also as the bytes of a `bytea`, which PostgreSQL shows in hex.
fn tables_with_her(url: &str) -> Vec<String> {
    on(url.to_string(), async |d| {
        let all = "SELECT coalesce(string_agg(c.oid::regclass::text, ','), '') FROM pg_class c
             JOIN pg_namespace n ON n.oid = c.relnamespace
             WHERE c.relkind IN ('r', 'm') AND n.nspname NOT IN ('pg_catalog', 'information_schema')
               AND n.nspname NOT LIKE 'pg_toast%'";
        let all = engine_db::testing::query_text(d, all).await.unwrap();
        let mut found = Vec::new();
        assert!(all.split(',').count() > 20, "only {all}");
        for t in all.split(',') {
            let hit: Vec<String> = MARKS
                .iter()
                .flat_map(|m| {
                    let (low, hex) = (m.to_lowercase(), |s: &str| {
                        s.bytes().map(|b| format!("{b:02x}")).collect::<String>()
                    });
                    [low.clone(), hex(m), hex(&low)]
                })
                .map(|m| format!("lower(x::text) LIKE '%{m}%'"))
                .collect();
            let q = format!("SELECT count(*) FROM {t} x WHERE {}", hit.join(" OR "));
            if engine_db::testing::query_i64(d, &q).await.unwrap() > 0 {
                found.push(t.to_string());
            }
        }
        found
    })
}

/// Every table that has her, but for those the docs name.
fn left(db: &str) -> Vec<String> {
    [db.to_string(), users_url(db)]
        .iter()
        .flat_map(|u| tables_with_her(u))
        .filter(|t| !STAYS.contains(&t.as_str()))
        .collect()
}

fn csrf(b: &mut Browser, page: &str) -> String {
    let r = b.get(page);
    assert_eq!(r.status, 200, "{page}: {}", r.body);
    hidden(&r.body, "_csrf")
}

/// Use the administrator's passkey again, for what needs a fresh check.
fn recheck(b: &mut Browser) {
    let token = csrf(b, "/account/recheck/");
    let credential = b.confirm(BOSS, &token);
    let form = [("_csrf", token.as_str()), ("credential", &credential)];
    assert_eq!(b.post("/account/recheck/", &form).status, 303);
}

/// Campus says who it is: the answer to the request `b` was sent with.
fn campus(b: &mut Browser, port: u16, idp: &TestIdp, start: &str, page: &str) -> Resp {
    let token = csrf(b, page);
    let r = b.post(start, &[("_csrf", &token), ("next", "/admin/")]);
    assert_eq!(r.status, 303, "{}", r.body);
    let request = request_in(r.location()).0;
    let base = format!("http://localhost:{port}");
    let mut a = Answer::new(IDP, &base, &request, "campus-77");
    a.email = ADA.into();
    a.name = "Adaline Quillfeather".into();
    let body = format!("SAMLResponse={}", url_encode(&posted(&idp.answer(&a))));
    let origin = [("Origin", "https://idp.example.edu")];
    let r = Browser::new(port).request("POST", "/account/saml/acs/", Some(body), &origin);
    assert_eq!(r.status, 303, "{}", r.body);
    b.get(r.location())
}

/// Ask for an export, a check; the request's page once its job is done.
fn privacy(b: &mut Browser, server: &Server, kind: &str) -> (String, String) {
    let token = csrf(b, "/admin/privacy/");
    let form = [("_csrf", token.as_str()), ("email", ADA), ("kind", kind)];
    let r = b.post("/admin/privacy/", &form);
    assert_eq!(r.status, 303, "{}\n{}", r.body, server.log());
    let at = r.location().to_string();
    let body = done(b, server, &at);
    (at, body)
}

fn done(b: &mut Browser, server: &Server, at: &str) -> String {
    let mut body = String::new();
    wait_for("the privacy job", || {
        body = b.get(at).body;
        assert!(
            !body.contains("<strong>Failed</strong>"),
            "{}",
            server.log()
        );
        body.contains("<strong>Done</strong>")
    });
    body
}

fn erase(b: &mut Browser, server: &Server) -> String {
    let (at, body) = privacy(b, server, "check");
    assert!(body.contains("Erase now"), "{body}");
    let token = hidden(&body, "_csrf");
    let form = [("_csrf", token.as_str()), ("sure", "yes")];
    let r = b.post(&format!("{at}erase/"), &form);
    assert_eq!(r.status, 303, "{}", r.body);
    done(b, server, r.location())
}

fn scenario(db: &str) {
    let idp = TestIdp::new();
    let dir = tempfile::tempdir().unwrap();
    let site = site(dir.path(), &idp.certificate());
    let s = site.to_str().unwrap();
    engine(db, &["migrate", "--site", s], None);
    let article = |slug: &str| {
        let args = ["content", "create", "--site", s, "article", "--slug", slug];
        let set = ["--set", "title=A title", "--set", "body=Text"];
        engine(db, &[&args[..], &set].concat(), None);
        int(
            db,
            &format!("SELECT id FROM content_article WHERE slug = '{slug}'"),
        )
    };
    let (mine, other) = (article("news-one"), article("sport-one"));
    engine(db, &["build", "--site", s], None);
    let boss = [
        "user", "create", "--site", s, "--email", BOSS, "--role", "admin",
    ];
    engine(db, &boss, None);
    // A role limited to the news section, which its group gives.
    int(
        db,
        "INSERT INTO engine_roles (name, label, grants) VALUES ('news_desk', 'News desk',
           '{\"types\": {\"article\": {\"view\": true, \"edit\": true,
             \"only\": {\"sections\": [\"path:/news-\"]}}}}') RETURNING 1::bigint",
    );
    let (server, port) = serve(db, &site, &dir.path().join("serve.log"), &[]);
    let mut b = Browser::new(port);
    assert_eq!(b.sign_in(BOSS).status, 303);
    recheck(&mut b);

    // 1. Provisioned by SCIM, with the role of her group.
    let token = csrf(&mut b, "/admin/security/");
    let form = [("_csrf", token.as_str()), ("token_name", "Okta")];
    let r = b.post("/admin/security/scim/", &form);
    assert_eq!(r.status, 201, "{}", r.body);
    let at = r.body.find("<code>scim_").expect("the secret") + "<code>".len();
    let scim = r.body[at..at + 48].to_string();
    let form = [
        ("_csrf", token.as_str()),
        ("source", "scim"),
        ("group", "Desk"),
        ("role", "news_desk"),
        ("priority", "10"),
    ];
    assert_eq!(b.post("/admin/security/groups/", &form).status, 303);
    let mut c = Browser::new(port);
    let person = json!({
        "schemas": ["urn:ietf:params:scim:schemas:core:2.0:User"],
        "userName": ADA, "externalId": "00u77", "active": true,
        "displayName": "Adaline Quillfeather",
    });
    let users = "/_engine/scim/v2/Users";
    let r = c.api("POST", users, &scim, Some(&person.to_string()), &[]);
    assert_eq!(r.status, 201, "{}", r.body);
    let user: Json = serde_json::from_str(&r.body).unwrap();
    let group = json!({ "displayName": "Desk", "members": [{ "value": user["id"] }] });
    let groups = "/_engine/scim/v2/Groups";
    let r = c.api("POST", groups, &scim, Some(&group.to_string()), &[]);
    assert_eq!(r.status, 201, "{}", r.body);

    // 2. An address alone links nobody: she signs in once, links Campus on
    // her profile, and from then on signs in through it.
    let mut first = Browser::new(port);
    let login = "/account/login/";
    let start = "/account/saml/campus/start/";
    assert_eq!(campus(&mut first, port, &idp, start, login).status, 403);
    assert_eq!(first.sign_in(ADA).status, 303);
    let link = "/account/saml/campus/link/";
    let r = campus(&mut first, port, &idp, link, "/account/profile/");
    assert_eq!(r.location(), "/account/profile/?done=oidc-linked");
    let mut ada = Browser::new(port);
    let r = campus(&mut ada, port, &idp, start, login);
    assert_eq!((r.status, r.location()), (303, "/admin/"), "{}", r.body);

    // 3. She edits inside her section, and nowhere else.
    let edit = format!("/admin/content/article/{mine}/");
    let page = ada.get(&edit);
    assert_eq!(page.status, 200, "{}", page.body);
    let form = [
        ("_csrf", &*hidden(&page.body, "_csrf")),
        ("_version", &*hidden(&page.body, "_version")),
        ("title", "Edited at the desk"),
        ("body", "Second text."),
    ];
    let r = ada.post(&edit, &form);
    assert_eq!(r.status, 303, "{}", r.body);
    let outside = format!("/admin/content/article/{other}/");
    assert_eq!(ada.get(&outside).status, 404);
    assert_eq!(ada.post(&outside, &form).status, 404);

    // 4. She connects an app, which has her limits.
    let token = csrf(&mut b, "/admin/apps/");
    let form = [
        ("_csrf", token.as_str()),
        ("name", "Notes"),
        ("redirect_uris", BACK),
        ("kind", "public"),
        ("scope", "write"),
    ];
    let r = b.post("/admin/apps/", &form);
    assert_eq!(r.status, 201, "{}", r.body);
    let id = r.body.split("app_").nth(1).expect("a client id");
    let app = format!("app_{}", id.split('<').next().unwrap());
    let challenge = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .encode(sha2::Sha256::digest(VERIFIER.as_bytes()));
    let ask = format!(
        "/_engine/oauth/authorize?response_type=code&client_id={app}&redirect_uri={}\
         &scope=write&state=1&code_challenge={challenge}&code_challenge_method=S256",
        url_encode(BACK)
    );
    let page = ada.get(&ask);
    assert_eq!(page.status, 200, "{}", page.body);
    let form: Vec<(String, String)> = page.body[page.body.find("<form method=\"post\"").unwrap()..]
        .split("<input type=\"hidden\" name=\"")
        .skip(1)
        .map(|i| {
            let (name, rest) = i.split_once("\" value=\"").unwrap();
            let value = rest.split('"').next().unwrap();
            // The values are addresses and words: these two are all they have.
            let value = value.replace("&#x2f;", "/").replace("&amp;", "&");
            (name.to_string(), value)
        })
        .collect();
    let mut form: Vec<(&str, &str)> = form.iter().map(|(k, v)| (&**k, &**v)).collect();
    form.push(("decision", "allow"));
    let r = ada.post("/_engine/oauth/authorize", &form);
    let code = r
        .location()
        .split("code=")
        .nth(1)
        .unwrap_or_else(|| panic!("no code: {} {} {}", r.status, r.location(), r.body));
    let form = [
        ("grant_type", "authorization_code"),
        ("client_id", &*app),
        ("code", code.split('&').next().unwrap()),
        ("code_verifier", VERIFIER),
    ];
    let r = c.post("/_engine/oauth/token", &form);
    assert_eq!(r.status, 200, "{}", r.body);
    let pair: Json = serde_json::from_str(&r.body).unwrap();
    let access = pair["access_token"].as_str().unwrap().to_string();
    let api = |c: &mut Browser, id: i64| {
        c.api(
            "GET",
            &format!("/api/v1/content/article/{id}"),
            &access,
            None,
            &[],
        )
        .status
    };
    assert_eq!((api(&mut c, mine), api(&mut c, other)), (200, 404));

    // 5. She sends the form, with a consent.
    let page = ada.get("/news/").body;
    let form = [
        ("_csrf", &*hidden(&page, "_csrf")),
        ("_t", &*hidden(&page, "_t")),
        ("_page", "/news/"),
        ("name", "Adaline Quillfeather"),
        ("email", ADA),
        ("ok", "yes"),
    ];
    let r = ada.post("/_engine/forms/news/", &form);
    assert_eq!(r.status, 303, "{}", r.body);
    let sub = int(db, "SELECT max(id) FROM engine_form_submissions");
    let consents = "SELECT count(*) FROM engine_consents WHERE state = 'given'";
    assert_eq!(int(db, consents), 1);

    // 6. Exported: all of it is there.
    let (at, _) = privacy(&mut b, &server, "export");
    let zip = b.get(&format!("{at}download/"));
    assert_eq!(zip.status, 200);
    for file in ["users.json", "form-submissions.json", "consents.json"] {
        assert!(zip.body.contains(file), "no {file} in the export");
    }

    // 7. Two holds: what she sent, and the article she edited. The erasure
    // takes the account and leaves both, with her address.
    let (sub, item) = (sub.to_string(), mine.to_string());
    let token = csrf(&mut b, "/admin/holds/");
    for (kind, ty, id, name) in [
        ("submission", "news", &sub, "Case 1"),
        ("item", "article", &item, "Case 2"),
    ] {
        let form = [
            ("_csrf", token.as_str()),
            ("kind", kind),
            ("type", ty),
            ("id", id),
            ("name", name),
            ("reason", "a dispute"),
        ];
        let r = b.post("/admin/holds/", &form);
        assert_eq!(r.status, 303, "{}", r.body);
    }
    let body = erase(&mut b, &server);
    assert!(body.contains("legal hold"), "{body}");
    let held = left(db);
    for t in ["engine_form_submissions", "engine_revisions"] {
        assert!(held.iter().any(|h| h == t), "{t} was held: {held:?}");
    }
    // She is signed out everywhere, her app's token is over, and Campus
    // brings nobody back.
    assert_eq!(ada.get("/admin/").status, 303);
    assert_eq!(api(&mut c, mine), 401);
    let mut again = Browser::new(port);
    let r = campus(&mut again, port, &idp, start, login);
    assert!(r.status >= 400, "{} {}", r.status, r.location());

    // 8. The holds end, and she is erased.
    recheck(&mut b);
    for hold in [1, 2] {
        let r = b.post(&format!("/admin/holds/{hold}/lift/"), &[("_csrf", &token)]);
        assert_eq!((r.status, r.location()), (303, "/admin/holds/"));
    }
    erase(&mut b, &server);
    assert_eq!(left(db), [""; 0], "still have her name or address");
    // The search does find her where the docs say she stays.
    assert!(tables_with_her(db).contains(&"engine_audit".to_string()));
    assert!(!server.log().contains("panicked"), "{}", server.log());
}
