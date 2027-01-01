//! The site as an OAuth 2.1 authorisation server (`oauth` feature), over
//! HTTP on the cms example: registering an app in the admin, the whole flow,
//! the consent page, renewing and revoking; and the attacks it has to stand:
//! apps that register themselves, from registering to being blocked;
//! a wrong verifier, codes and refresh tokens used twice (also at the same
//! moment), redirect tricks, raised scopes, blocked accounts, ended sessions
//! and tokens for another site. Skipped without ENGINE_TEST_DATABASE_URL.

#![cfg(all(feature = "testing", feature = "app", feature = "oauth"))]

use std::path::{Path, PathBuf};

use base64::Engine as _;
use engine_cli::engine_auth;
use engine_cli::testing::{Client, TestApp, TestResponse};
use engine_db::sql::query;
use serde_json::{Value as Json, json};
use sha2::Digest as _;

const ISS: &str = "https://cms.example.org";
const AUTHORIZE: &str = "/_engine/oauth/authorize";
const TOKEN: &str = "/_engine/oauth/token";
const REVOKE: &str = "/_engine/oauth/revoke";
const REGISTER: &str = "/_engine/oauth/register";
const CONNECTED: &str = "/account/apps/";
const BACK: &str = "https://app.example/cb";
const VERIFIER: &str = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
const BOSS: &str = "boss@example.org";
const ADA: &str = "ada@example.org";
const ROOT: &str = "root@example.org";

fn copy(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        let (p, name) = (e.path(), e.file_name());
        if name == "public" || name == ".engine" {
            continue;
        }
        if p.is_dir() {
            copy(&p, &to.join(name));
        } else {
            std::fs::copy(&p, to.join(name)).unwrap();
        }
    }
}

/// The cms example with `more` in its `site.toml`.
fn site(name: &str, more: &str) -> PathBuf {
    let from = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/cms-site");
    let dir = std::env::temp_dir().join(format!("hammerwright-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    copy(&from, &dir);
    let toml = dir.join("site.toml");
    let text = std::fs::read_to_string(&toml).unwrap();
    std::fs::write(&toml, format!("{text}\n{more}\n")).unwrap();
    dir
}

const ON: &str = "[api.oauth]\nenabled = true\nrequests_per_minute = 5000\nbad_requests_per_minute = 5000\nregistrations_per_hour = 5000\n\n[auth.scim]\nenabled = true";

fn csrf(page: &TestResponse) -> String {
    let form = page.form_with("_csrf");
    form.get("_csrf").expect("a CSRF token").to_string()
}

fn header(r: &TestResponse, name: &str) -> String {
    r.header(name).unwrap_or_default().to_string()
}

/// Answer the re-check page with the account's passkey.
async fn recheck(c: &Client, email: &str) {
    let token = csrf(&c.get("/account/recheck/").await);
    let options: Json = c
        .post("/account/passkey/options/")
        .form(&[("_csrf", &token), ("purpose", "confirm")])
        .await
        .json();
    let credential = c.passkey_answer(email, &options);
    let r = c
        .post("/account/recheck/")
        .form(&[("_csrf", &token), ("credential", &credential)])
        .no_redirects()
        .await;
    r.assert_status(303);
}

struct Fixture {
    app: TestApp,
    dir: PathBuf,
    boss: Client,
    ada: Client,
    ada_id: i64,
}

impl Fixture {
    async fn new(name: &str) -> Option<Fixture> {
        let dir = site(name, ON);
        let Some(app) = TestApp::new(&dir).start().await else {
            let _ = std::fs::remove_dir_all(&dir);
            return None;
        };
        app.create_user(BOSS, &["admin"]).await;
        let ada_id = app.create_user(ADA, &["editor"]).await.id;
        let (boss, ada) = (app.client(), app.client());
        boss.sign_in(BOSS).await;
        ada.sign_in(ADA).await;
        recheck(&boss, BOSS).await;
        Some(Fixture {
            app,
            dir,
            boss,
            ada,
            ada_id,
        })
    }

    /// Register an app in the admin: its client id and secret.
    async fn register(&self, kind: &str, uris: &str, scopes: &[&str]) -> (String, String) {
        let token = csrf(&self.boss.get("/admin/apps/").await);
        let mut form = vec![
            ("_csrf", token.as_str()),
            ("name", "Notes <b>app</b>"),
            ("redirect_uris", uris),
            ("kind", kind),
        ];
        form.extend(scopes.iter().map(|s| ("scope", *s)));
        let r = self.boss.post("/admin/apps/").form(&form).await;
        r.assert_status(201);
        let secret = r.text().split("value=\"wos_").nth(1).map(|s| &s[..43]);
        let id = r.text().split("app_").nth(1).expect("a client id");
        let id = id.split('<').next().unwrap();
        (
            format!("app_{id}"),
            secret.map(|s| format!("wos_{s}")).unwrap_or_default(),
        )
    }

    /// A super-admin with a passkey used just now.
    async fn root(&self) -> Client {
        self.app.create_user(ROOT, &["super_admin"]).await;
        let root = self.app.client();
        root.sign_in(ROOT).await;
        recheck(&root, ROOT).await;
        root
    }

    /// An app registers itself.
    async fn own(&self, what: &Json) -> TestResponse {
        self.app.client().post(REGISTER).json(what).await
    }

    /// The number of the app with this client id.
    async fn id_of(&self, app: &str) -> i64 {
        let q = format!("SELECT id FROM engine_oauth_apps WHERE client_id = '{app}'");
        query(q).scalar(self.app.users_db()).await.unwrap()
    }

    async fn count(&self, what: &str) -> i64 {
        let q = format!("SELECT count(*) FROM {what}");
        query(q).scalar(self.app.users_db()).await.unwrap()
    }

    /// Statements, one after the other.
    async fn sql(&self, text: &str) {
        for one in text.split(';') {
            query(one).execute(self.app.users_db()).await.unwrap();
        }
    }

    /// The code Ada's consent gives.
    async fn code(&self, app: &str, extra: &[(&str, &str)]) -> String {
        let r = allow(&self.ada, app, extra).await;
        let to = header(&r, "location");
        param(&to, "code").unwrap_or_else(|| panic!("no code in {to:?}: {}", r.text()))
    }

    async fn tokens(&self, app: &str, extra: &[(&str, &str)]) -> (String, String) {
        let code = self.code(app, extra).await;
        let r = self.exchange(app, &code, &[]).await;
        pair(&r)
    }

    /// The tokens another account's consent gives.
    async fn tokens_of(&self, c: &Client, app: &str) -> (String, String) {
        let to = header(&allow(c, app, &[]).await, "location");
        pair(&self.exchange(app, &param(&to, "code").unwrap(), &[]).await)
    }

    async fn exchange(&self, app: &str, code: &str, extra: &[(&str, &str)]) -> TestResponse {
        let base = [
            ("grant_type", "authorization_code"),
            ("client_id", app),
            ("code", code),
            ("code_verifier", VERIFIER),
        ];
        self.post(TOKEN, &with(&base, extra)).await
    }

    async fn refresh(&self, app: &str, token: &str, extra: &[(&str, &str)]) -> TestResponse {
        let base = [
            ("grant_type", "refresh_token"),
            ("client_id", app),
            ("refresh_token", token),
        ];
        self.post(TOKEN, &with(&base, extra)).await
    }

    /// As an app calls: no cookies.
    async fn post(&self, path: &str, form: &[(&str, &str)]) -> TestResponse {
        self.app.client().post(path).form(form).await
    }

    async fn api(&self, token: &str) -> u16 {
        self.with_token("/api/v1/", token).await.status().as_u16()
    }

    async fn with_token(&self, path: &str, token: &str) -> TestResponse {
        self.app
            .client()
            .get(path)
            .header("authorization", &format!("Bearer {token}"))
            .no_redirects()
            .await
    }

    fn done(self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Post one of the admin's one-button forms.
async fn press(c: &Client, page: &str, action: &str, extra: &[(&str, &str)]) -> TestResponse {
    let token = csrf(&c.get(page).await);
    let form = with(&[("_csrf", &token)], extra);
    c.post(action).form(&form).no_redirects().await
}

const SWITCH: &str = "/admin/security/apps/";

async fn switch(c: &Client, to: &str) -> TestResponse {
    press(c, "/admin/", SWITCH, &[("registration", to)]).await
}

/// `base` with `extra` in place of what it names again; an empty value
/// leaves a parameter out.
fn with<'a>(base: &[(&'a str, &'a str)], extra: &[(&'a str, &'a str)]) -> Vec<(&'a str, &'a str)> {
    let mut all: Vec<_> = base
        .iter()
        .filter(|(k, _)| !extra.iter().any(|(e, _)| e == k))
        .chain(extra)
        .copied()
        .collect();
    all.retain(|(_, v)| !v.is_empty());
    all
}

fn challenge() -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD
        .encode(sha2::Sha256::digest(VERIFIER.as_bytes()))
}

fn ask_url(app: &str, extra: &[(&str, &str)]) -> String {
    let c = challenge();
    let base = [
        ("response_type", "code"),
        ("client_id", app),
        ("redirect_uri", BACK),
        ("scope", "write"),
        ("state", "s t&1"),
        ("code_challenge", c.as_str()),
        ("code_challenge_method", "S256"),
    ];
    let q: Vec<String> = with(&base, extra)
        .iter()
        .map(|(k, v)| format!("{k}={}", engine_auth::web::url_encode(v)))
        .collect();
    format!("{AUTHORIZE}?{}", q.join("&"))
}

async fn ask(c: &Client, app: &str, extra: &[(&str, &str)]) -> TestResponse {
    c.get(&ask_url(app, extra)).no_redirects().await
}

async fn decide(page: &TestResponse, decision: &str) -> TestResponse {
    let form = page.form_with("client_id").set("decision", decision);
    form.request().no_redirects().await
}

async fn allow(c: &Client, app: &str, extra: &[(&str, &str)]) -> TestResponse {
    let page = ask(c, app, extra).await;
    page.assert_status(200);
    decide(&page, "allow").await
}

fn param(url: &str, name: &str) -> Option<String> {
    let q = url.split_once('?')?.1;
    q.split('&')
        .find_map(|p| p.strip_prefix(&format!("{name}=")))
        .map(engine_core::web::percent_decode)
}

fn pair(r: &TestResponse) -> (String, String) {
    r.assert_status(200);
    let j: Json = r.json();
    let of = |k: &str| j[k].as_str().unwrap().to_string();
    (of("access_token"), of("refresh_token"))
}

fn error(r: &TestResponse) -> (u16, String) {
    let j: Json = r.json();
    (
        r.status().as_u16(),
        j["error"].as_str().unwrap_or_default().to_string(),
    )
}

fn bad_grant() -> (u16, String) {
    (400, "invalid_grant".into())
}

#[tokio::test(flavor = "multi_thread")]
async fn the_whole_flow() {
    let Some(f) = Fixture::new("oauth-flow").await else {
        return;
    };
    let (app, secret) = f.register("public", BACK, &["write"]).await;
    assert_eq!(secret, "", "a public app has none");

    let meta = f
        .app
        .client()
        .get("/.well-known/oauth-authorization-server")
        .await;
    let meta: Json = meta.json();
    assert_eq!(meta["issuer"], ISS);
    assert_eq!(meta["token_endpoint"], format!("{ISS}{TOKEN}"));
    assert_eq!(meta["code_challenge_methods_supported"], json!(["S256"]));
    assert_eq!(meta["authorization_response_iss_parameter_supported"], true);

    // Signed out: sign in first, then back to the very same request.
    let r = ask(&f.app.client(), &app, &[]).await;
    r.assert_status(303);
    let to = header(&r, "location");
    assert_eq!(
        param(&to, "next").as_deref(),
        Some(ask_url(&app, &[]).as_str())
    );
    let fresh = f.app.client();
    let page = fresh.sign_in_at(&to, ADA).await;
    page.assert_contains("Give an app access");

    // The page: the name as text, where the answer goes, what it may do.
    let page = ask(&f.ada, &app, &[]).await;
    page.assert_contains("Notes &lt;b&gt;app&lt;/b&gt;");
    page.assert_contains("registered or approved this app");
    page.assert_not_contains("Nobody has checked it");
    page.assert_contains("app.example");
    page.assert_contains("Read, change, publish and delete all content");
    page.assert_header("x-frame-options", "DENY");
    page.assert_header("cache-control", "private, no-store, no-transform");
    let csp = header(&page, "content-security-policy");
    assert!(
        csp.contains("form-action 'self' https://app.example;"),
        "{csp}"
    );
    assert!(csp.contains("frame-ancestors 'none'"), "{csp}");

    // No is an answer too.
    let r = decide(&page, "deny").await;
    r.assert_status(303);
    let to = header(&r, "location");
    assert!(to.starts_with(&format!("{BACK}?")), "{to}");
    assert_eq!(param(&to, "error").as_deref(), Some("access_denied"));
    assert_eq!(param(&to, "state").as_deref(), Some("s t&1"));
    assert_eq!(param(&to, "iss").as_deref(), Some(ISS));

    // Yes: a code, exchanged for tokens that work on the API only.
    let r = allow(&f.ada, &app, &[]).await;
    r.assert_status(303);
    let to = header(&r, "location");
    assert_eq!(param(&to, "state").as_deref(), Some("s t&1"));
    assert_eq!(param(&to, "iss").as_deref(), Some(ISS));
    let r = f
        .exchange(&app, &param(&to, "code").unwrap(), &[("resource", ISS)])
        .await;
    r.assert_header("cache-control", "no-store");
    let j: Json = r.json();
    assert_eq!(j["token_type"], "Bearer");
    assert_eq!(j["expires_in"], 900);
    assert_eq!(j["scope"], "write");
    let (access, renew) = pair(&r);
    let me: Json = f.with_token("/api/v1/", &access).await.json();
    assert_eq!(me["account"]["id"], f.ada_id);
    let made = f
        .app
        .client()
        .post("/api/v1/content/article/")
        .header("authorization", &format!("Bearer {access}"))
        .json(&json!({ "fields": { "title": "From the app", "body": "Text." } }))
        .await;
    made.assert_status(201);
    f.boss
        .get("/admin/audit/")
        .await
        .assert_contains(&format!("{ADA} (app Notes"));
    for path in [
        "/admin/",
        "/admin/api-tokens/",
        "/account/profile/",
        "/account/sessions/",
    ] {
        let status = f.with_token(path, &access).await.status().as_u16();
        assert!([303, 401, 403].contains(&status), "{path}: {status}");
    }
    let scim = f.with_token("/_engine/scim/v2/Users", &access).await;
    scim.assert_status(401);
    // A refresh token is no access token.
    assert_eq!(f.api(&renew).await, 401);

    // Renewed: new ones, and less for the asking.
    let (second, renew) = pair(&f.refresh(&app, &renew, &[]).await);
    assert_eq!(f.api(&second).await, 200);
    let r = f.refresh(&app, &renew, &[("scope", "read:article")]).await;
    let j: Json = r.json();
    assert_eq!(j["scope"], "read:article");
    let (less, renew) = pair(&r);
    let one = f.with_token("/api/v1/", &less).await;
    let one: Json = one.json();
    assert_eq!(one["types"].as_array().unwrap().len(), 1, "{one}");
    // The next one is the whole consent's again.
    let r = f.refresh(&app, &renew, &[]).await;
    assert_eq!(r.json::<Json>()["scope"], "write");
    let (access, renew) = pair(&r);

    // An access token is revoked on its own, a refresh token with all.
    let revoke = [("client_id", app.as_str()), ("token", second.as_str())];
    f.post(REVOKE, &revoke).await.assert_status(200);
    assert_eq!((f.api(&second).await, f.api(&access).await), (401, 200));
    let revoke = [("client_id", app.as_str()), ("token", renew.as_str())];
    f.post(REVOKE, &revoke).await.assert_status(200);
    assert_eq!(f.api(&access).await, 401);
    assert_eq!(error(&f.refresh(&app, &renew, &[]).await), bad_grant());
    let unknown = [("client_id", app.as_str()), ("token", "x")];
    f.post(REVOKE, &unknown).await.assert_status(200);
    f.done();
}

#[tokio::test(flavor = "multi_thread")]
async fn redirect_tricks_and_bad_requests() {
    let Some(f) = Fixture::new("oauth-redirects").await else {
        return;
    };
    let (app, _) = f.register("public", BACK, &["read", "write:article"]).await;

    // Never anywhere but a registered address.
    for uri in [
        "https://evil.example/cb",
        "https://app.example/cb/",
        "https://app.example/cb?x=1",
        "https://app.example:444/cb",
        "https://app.example@evil.example/cb",
        "https://app.example.evil.example/cb",
        "http://app.example/cb",
        "//app.example/cb",
        "/admin/",
        "javascript:alert(1)",
    ] {
        for c in [&f.ada, &f.app.client()] {
            let r = ask(c, &app, &[("redirect_uri", uri)]).await;
            r.assert_status(400);
            assert_eq!(r.header("location"), None, "{uri}");
            assert_eq!(r.header("refresh"), None, "{uri}");
            assert!(!r.text().contains("evil.example"), "{uri}");
        }
    }
    for client in ["app_unknown", ""] {
        let r = ask(&f.ada, client, &[("client_id", client)]).await;
        r.assert_status(400);
        assert_eq!(r.header("location"), None);
    }
    let twice = format!(
        "{}&redirect_uri=https%3A//evil.example/",
        ask_url(&app, &[])
    );
    let r = f.ada.get(&twice).no_redirects().await;
    r.assert_status(400);
    // The one registered address may be left out.
    let r = ask(&f.ada, &app, &[("redirect_uri", ""), ("scope", "read")]).await;
    r.assert_status(200);

    // The app's own mistakes go back to it.
    let long = "x".repeat(2000);
    let cases: [(&[(&str, &str)], &str); 11] = [
        (&[("response_type", "token")], "unsupported_response_type"),
        (&[("response_type", "")], "invalid_request"),
        (&[("code_challenge", "")], "invalid_request"),
        (&[("code_challenge", "short")], "invalid_request"),
        (&[("code_challenge_method", "plain")], "invalid_request"),
        (&[("code_challenge_method", "")], "invalid_request"),
        (&[("scope", "write")], "invalid_scope"),
        (&[("scope", "admin")], "invalid_scope"),
        (&[("scope", "read:nothing")], "invalid_scope"),
        (
            &[("scope", "read"), ("resource", "https://other.example/")],
            "invalid_target",
        ),
        (&[("scope", "read"), ("state", &long)], "invalid_request"),
    ];
    for (extra, want) in cases {
        let r = ask(&f.ada, &app, extra).await;
        r.assert_status(303);
        let to = header(&r, "location");
        assert!(to.starts_with(&format!("{BACK}?")), "{to}");
        assert_eq!(param(&to, "error").as_deref(), Some(want), "{extra:?}");
        assert_eq!(param(&to, "iss").as_deref(), Some(ISS));
        // Signed out, nobody is sent on: a link.
        let r = ask(&f.app.client(), &app, extra).await;
        r.assert_status(400);
        assert_eq!(r.header("location"), None);
    }

    // The form is checked again, and only from this site with its token.
    let page = ask(&f.ada, &app, &[("scope", "read")]).await;
    let forged = page.form_with("client_id").set("decision", "allow");
    let r = forged.set("_csrf", "x").request().no_redirects().await;
    r.assert_status(403);
    let foreign = page.form_with("client_id").set("decision", "allow");
    let r = foreign.request().header("origin", "https://evil.example");
    r.no_redirects().await.assert_status(403);
    let moved = page
        .form_with("client_id")
        .set("decision", "allow")
        .set("redirect_uri", "https://evil.example/cb");
    let r = moved.request().no_redirects().await;
    r.assert_status(400);
    let more = page
        .form_with("client_id")
        .set("decision", "allow")
        .set("scope", "write");
    let to = header(&more.request().no_redirects().await, "location");
    assert_eq!(param(&to, "error").as_deref(), Some("invalid_scope"));

    // Loopback: any port, the same path; IPv6 by a page that moves on.
    let own = "http://127.0.0.1/cb\nhttp://[::1]/cb\ncom.example.app:/cb";
    let (native, _) = f.register("public", own, &["read"]).await;
    let at = |uri: &'static str| [("redirect_uri", uri), ("scope", "read")];
    let page = ask(&f.ada, &native, &at("http://127.0.0.1:51004/cb")).await;
    let csp = header(&page, "content-security-policy");
    assert!(
        csp.contains("form-action 'self' http://127.0.0.1:51004;"),
        "{csp}"
    );
    let to = header(&decide(&page, "allow").await, "location");
    assert!(to.starts_with("http://127.0.0.1:51004/cb?code="), "{to}");
    let r = ask(&f.ada, &native, &at("http://127.0.0.1:51004/other")).await;
    r.assert_status(400);
    let r = allow(&f.ada, &native, &at("http://[::1]:9/cb")).await;
    r.assert_status(200);
    assert!(header(&r, "refresh").starts_with("0; url=http://[::1]:9/cb?code="));
    let r = allow(&f.ada, &native, &at("com.example.app:/cb")).await;
    assert!(header(&r, "location").starts_with("com.example.app:/cb?code="));
    f.done();
}

#[tokio::test(flavor = "multi_thread")]
async fn stolen_codes_and_tokens() {
    let Some(f) = Fixture::new("oauth-stolen").await else {
        return;
    };
    let (app, _) = f.register("public", BACK, &["write"]).await;
    let (other, _) = f.register("public", BACK, &["write"]).await;

    // A code needs its verifier, app, address and site.
    let code = f.code(&app, &[]).await;
    let wrong = "a".repeat(43);
    for extra in [
        ("code_verifier", wrong.as_str()),
        ("client_id", other.as_str()),
        ("redirect_uri", "https://app.example/other"),
    ] {
        let r = f.exchange(&app, &code, &[extra]).await;
        assert_eq!(error(&r), bad_grant(), "{extra:?}");
    }
    let r = f.exchange(&app, &code, &[("code_verifier", "")]).await;
    assert_eq!(error(&r), (400, "invalid_request".into()));
    let elsewhere = [("resource", "https://other.example")];
    let r = f.exchange(&app, &code, &elsewhere).await;
    assert_eq!(error(&r), (400, "invalid_target".into()));

    // Used twice: refused, and what it gave ends. Not for a thief who lacks
    // the verifier.
    let (access, renew) = pair(&f.exchange(&app, &code, &[("redirect_uri", BACK)]).await);
    let thief = f.exchange(&app, &code, &[("code_verifier", &wrong)]).await;
    assert_eq!(error(&thief), bad_grant());
    assert_eq!(f.api(&access).await, 200);
    assert_eq!(error(&f.exchange(&app, &code, &[]).await), bad_grant());
    assert_eq!(f.api(&access).await, 401);
    assert_eq!(error(&f.refresh(&app, &renew, &[]).await), bad_grant());

    // Codes last a minute.
    let code = f.code(&app, &[]).await;
    f.sql("UPDATE engine_oauth_grants SET code_expires_at = now() - interval '1 second'")
        .await;
    assert_eq!(error(&f.exchange(&app, &code, &[]).await), bad_grant());

    // Two at the same moment: one gets tokens, and then they end.
    let code = f.code(&app, &[]).await;
    let (a, b) = tokio::join!(f.exchange(&app, &code, &[]), f.exchange(&app, &code, &[]));
    let won: Vec<_> = [&a, &b].into_iter().filter(|r| r.status() == 200).collect();
    assert_eq!(won.len(), 1);
    assert_eq!(f.api(&pair(won[0]).0).await, 401);

    // A refresh token works once; again, and its family ends.
    let (_, first) = f.tokens(&app, &[]).await;
    let r = f.refresh(&other, &first, &[]).await;
    assert_eq!(error(&r), bad_grant(), "another app's");
    let (access, second) = pair(&f.refresh(&app, &first, &[]).await);
    assert_eq!(f.api(&access).await, 200);
    assert_eq!(error(&f.refresh(&app, &first, &[]).await), bad_grant());
    assert_eq!(f.api(&access).await, 401);
    assert_eq!(error(&f.refresh(&app, &second, &[]).await), bad_grant());
    let (_, token) = f.tokens(&app, &[]).await;
    let (a, b) = tokio::join!(f.refresh(&app, &token, &[]), f.refresh(&app, &token, &[]));
    let won = [&a, &b].into_iter().filter(|r| r.status() == 200);
    assert_eq!(won.count(), 1);
    f.boss
        .get("/admin/audit/")
        .await
        .assert_contains("oauth_app");

    // Scopes only shrink: at renewal, and when the app's own do.
    let (access, renew) = f.tokens(&app, &[("scope", "read:article")]).await;
    let r = f.refresh(&app, &renew, &[("scope", "read")]).await;
    assert_eq!(error(&r), (400, "invalid_scope".into()));
    let types = |j: Json| j["types"].as_array().unwrap().len();
    assert_eq!(types(f.with_token("/api/v1/", &access).await.json()), 1);
    f.sql("UPDATE engine_oauth_apps SET scopes = '[\"read:page\"]'")
        .await;
    assert_eq!(types(f.with_token("/api/v1/", &access).await.json()), 0);
    f.sql("UPDATE engine_oauth_apps SET scopes = '[\"write\"]'")
        .await;

    // A token for another site, as in a copy of its database.
    let (access, renew) = f.tokens(&app, &[]).await;
    f.sql("UPDATE engine_oauth_grants SET resource = 'https://other.example'")
        .await;
    let r = f.with_token("/api/v1/", &access).await;
    r.assert_status(401);
    r.assert_header(
        "www-authenticate",
        "Bearer realm=\"api\", error=\"invalid_token\", \
             resource_metadata=\"https://cms.example.org/.well-known/oauth-protected-resource/api/v1/\"",
    );
    assert_eq!(error(&f.refresh(&app, &renew, &[]).await), bad_grant());
    f.done();
}

#[tokio::test(flavor = "multi_thread")]
async fn secrets_and_other_grants() {
    let Some(f) = Fixture::new("oauth-secrets").await else {
        return;
    };
    let (app, secret) = f.register("confidential", BACK, &["read"]).await;
    let (public, _) = f.register("public", BACK, &["read"]).await;
    let read = [("scope", "read")];
    let code = f.code(&app, &read).await;
    let client = || (401, "invalid_client".to_string());
    for s in ["", "wos_wrong"] {
        let r = f.exchange(&app, &code, &[("client_secret", s)]).await;
        assert_eq!(error(&r), client(), "{s:?}");
    }
    let r = f.exchange(&public, &code, &[("client_secret", "x")]).await;
    assert_eq!(error(&r), client(), "a public app has no secret");
    let form = [
        ("grant_type", "authorization_code"),
        ("code", code.as_str()),
        ("code_verifier", VERIFIER),
    ];
    let basic = |secret: &str| {
        let both = format!("{app}:{secret}");
        let v = base64::engine::general_purpose::STANDARD.encode(both);
        format!("Basic {v}")
    };
    let send = |auth: String, form: Vec<(&'static str, String)>| {
        let c = f.app.client();
        async move {
            let form: Vec<_> = form.iter().map(|(k, v)| (*k, v.as_str())).collect();
            let r = c.post(TOKEN).header("authorization", &auth).form(&form);
            r.await
        }
    };
    let owned: Vec<_> = form.iter().map(|(k, v)| (*k, v.to_string())).collect();
    let r = send(basic("wos_wrong"), owned.clone()).await;
    assert_eq!(error(&r), client());
    r.assert_header("www-authenticate", "Basic realm=\"oauth\"");
    let mut both = owned.clone();
    both.push(("client_secret", secret.clone()));
    let r = send(basic(&secret), both).await;
    assert_eq!(error(&r), (400, "invalid_request".into()));
    let (access, renew) = pair(&send(basic(&secret), owned).await);
    assert_eq!(f.api(&access).await, 200);
    assert_eq!(error(&f.refresh(&app, &renew, &[]).await), client());

    for (grant, want) in [
        ("password", "unsupported_grant_type"),
        ("client_credentials", "unsupported_grant_type"),
        ("", "invalid_request"),
    ] {
        let form = with(&[("client_id", &public)], &[("grant_type", grant)]);
        let r = f.post(TOKEN, &form).await;
        assert_eq!(error(&r), (400, want.into()), "{grant}");
    }
    let twice = [("client_id", public.as_str()), ("client_id", &public)];
    let r = f.post(TOKEN, &twice).await;
    assert_eq!(error(&r), (400, "invalid_request".into()));
    let r = f.app.client().post(TOKEN).json(&json!({})).await;
    assert_eq!(error(&r), (400, "invalid_request".into()));

    // Only stored as hashes.
    for table in [
        "engine_oauth_apps",
        "engine_oauth_grants",
        "engine_oauth_tokens",
    ] {
        let all = format!("SELECT coalesce(string_agg(t::text, ' '), '') FROM {table} t");
        let all: String = query(&all).scalar(f.app.users_db()).await.unwrap();
        for s in [&secret, &code, &access, &renew] {
            assert!(!all.contains(s.as_str()), "{table}");
        }
    }

    // The app's page: a new secret ends the old one, removing ends all.
    let list = f.boss.get("/admin/apps/").await;
    let id: i64 = query("SELECT id FROM engine_oauth_apps WHERE client_id = $1")
        .bind(app.as_str())
        .scalar(f.app.users_db())
        .await
        .unwrap();
    let here = format!("/admin/apps/{id}/");
    let token = csrf(&list);
    let form = [("_csrf", token.as_str())];
    let r = f.boss.post(&format!("{here}secret/")).form(&form).await;
    r.assert_status(200).assert_contains("wos_");
    let old = [("client_secret", secret.as_str())];
    assert_eq!(error(&f.refresh(&app, &renew, &old).await), client());
    assert_eq!(f.api(&access).await, 200);
    let r = f.boss.post(&format!("{here}delete/")).form(&form).await;
    r.assert_status(200);
    assert_eq!(f.api(&access).await, 401);

    // Not for editors, nor without a fresh passkey check, nor for bad input.
    f.ada.get("/admin/apps/").await.assert_status(403);
    let bad = [
        ("_csrf", token.as_str()),
        ("name", "x"),
        ("redirect_uris", "http://app.example/"),
        ("scope", "read"),
    ];
    f.boss
        .post("/admin/apps/")
        .form(&bad)
        .await
        .assert_status(422);
    f.sql("UPDATE engine_sessions SET checked_at = now() - interval '6 minutes'")
        .await;
    let r = f.boss.post("/admin/apps/").form(&bad).no_redirects().await;
    assert!(header(&r, "location").starts_with("/account/recheck/"));
    f.done();
}

#[tokio::test(flavor = "multi_thread")]
async fn accounts_and_their_sessions() {
    let Some(f) = Fixture::new("oauth-accounts").await else {
        return;
    };
    let (app, _) = f.register("public", BACK, &["write"]).await;

    // Rights are the account's own now, not when it said yes.
    let (access, _) = f.tokens(&app, &[]).await;
    let types = |j: Json| j["types"].as_array().unwrap().len();
    assert!(types(f.with_token("/api/v1/", &access).await.json()) > 0);
    f.sql(&format!(
        "DELETE FROM engine_user_roles WHERE user_id = {}",
        f.ada_id
    ))
    .await;
    assert_eq!(types(f.with_token("/api/v1/", &access).await.json()), 0);

    // Blocked: apps and API tokens end, and stay ended.
    let api = engine_api::TokenStore::new(f.app.users_db().clone());
    let read = [engine_api::Scope::parse("read").unwrap()];
    let hers = api
        .create(
            f.ada_id,
            "hers",
            &read,
            None,
            &engine_lifecycle::Actor::system("test"),
        )
        .await
        .unwrap();
    assert_eq!(f.api(&hers.secret).await, 200);
    let (access, renew) = f.tokens(&app, &[]).await;
    let code = f.code(&app, &[]).await;
    let auth = f.app.context().auth();
    let set = async |on: bool| {
        let v = auth.user(f.ada_id).await.unwrap().unwrap().version;
        let ch = engine_auth::UserChanges {
            active: Some(on),
            ..Default::default()
        };
        auth.update_user(
            f.ada_id,
            v,
            &ch,
            None,
            &engine_lifecycle::Actor::system("test"),
        )
        .await
        .unwrap();
    };
    set(false).await;
    for on in [false, true] {
        if on {
            set(true).await;
        }
        assert_eq!(f.api(&access).await, 401, "{on}");
        assert_eq!(f.api(&hers.secret).await, 401, "{on}");
        assert_eq!(error(&f.refresh(&app, &renew, &[]).await), bad_grant());
        assert_eq!(error(&f.exchange(&app, &code, &[]).await), bad_grant());
    }

    // An administrator ends her sessions, with or without one open: the apps
    // go too, the API tokens stay.
    let hers = api
        .create(
            f.ada_id,
            "hers",
            &read,
            None,
            &engine_lifecycle::Actor::system("test"),
        )
        .await
        .unwrap();
    let end = async || {
        let page = f.boss.get(&format!("/admin/users/{}/", f.ada_id)).await;
        let form = [("_csrf", &*csrf(&page)), ("end", "all")];
        let to = format!("/admin/users/{}/sessions/", f.ada_id);
        f.boss.post(&to).form(&form).await.assert_status(200);
    };
    for open in [true, false] {
        f.ada.sign_in(ADA).await;
        let (access, _) = f.tokens(&app, &[]).await;
        if !open {
            f.sql(&format!(
                "DELETE FROM engine_sessions WHERE user_id = {}",
                f.ada_id
            ))
            .await;
        }
        assert_eq!(f.api(&access).await, 200);
        end().await;
        assert_eq!(f.api(&access).await, 401, "{open}");
        assert_eq!(f.api(&hers.secret).await, 200);
    }

    // Half signed in: the passkey step, never the consent page.
    f.ada.sign_in(ADA).await;
    let page = ask(&f.ada, &app, &[]).await;
    f.sql("UPDATE engine_sessions SET stage = 'passkey' WHERE user_id <> 0")
        .await;
    let r = ask(&f.ada, &app, &[]).await;
    assert!(header(&r, "location").starts_with("/account/passkey-step/"));
    let r = decide(&page, "allow").await;
    assert!(header(&r, "location").starts_with(AUTHORIZE));
    f.sql("UPDATE engine_sessions SET stage = 'full'").await;

    // A privileged account: a passkey just now, on the page and on the form.
    let page = ask(&f.boss, &app, &[]).await;
    page.assert_status(200);
    f.sql("UPDATE engine_sessions SET checked_at = now() - interval '6 minutes'")
        .await;
    let r = ask(&f.boss, &app, &[]).await;
    assert!(header(&r, "location").starts_with("/account/recheck/?next="));
    let r = decide(&page, "allow").await;
    assert!(header(&r, "location").starts_with(AUTHORIZE));
    // A recovery code is no passkey.
    f.sql("UPDATE engine_sessions SET checked_at = now(), checked_with = 'code'")
        .await;
    let r = ask(&f.boss, &app, &[]).await;
    assert!(header(&r, "location").starts_with("/account/recheck/?next="));

    // The hourly cleanup removes what is over, and nothing that works.
    let (access, _) = f.tokens(&app, &[]).await;
    f.sql(
        "UPDATE engine_oauth_grants SET code_expires_at = now() - interval '1 hour'
         WHERE revoked_at IS NOT NULL",
    )
    .await;
    engine_api::oauth::prune(f.app.users_db()).await.unwrap();
    let left = "SELECT count(*) FROM engine_oauth_grants WHERE revoked_at IS NOT NULL";
    let left: i64 = query(left).scalar(f.app.users_db()).await.unwrap();
    assert_eq!(left, 0);
    assert_eq!(f.api(&access).await, 200);
    f.done();
}

#[tokio::test(flavor = "multi_thread")]
async fn off_by_default_and_rate_limited() {
    let dir = site("oauth-off", "");
    if let Some(app) = TestApp::new(&dir).start().await {
        for path in ["/.well-known/oauth-authorization-server", AUTHORIZE] {
            app.client().get(path).await.assert_status(404);
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
    let on = "[api.oauth]\nenabled = true\nrequests_per_minute = 6\nbad_requests_per_minute = 2\nregistrations_per_hour = 2";
    let dir = site("oauth-limits", on);
    if let Some(app) = TestApp::new(&dir).start().await {
        let form = [("grant_type", "refresh_token"), ("client_id", "app_x")];
        let mut seen = Vec::new();
        for _ in 0..8 {
            let r = app.client().post(TOKEN).form(&form).await;
            seen.push(r.status().as_u16());
        }
        // Two wrong ones are told so; the seventh isn't even looked at.
        assert_eq!(seen, [401, 401, 429, 429, 429, 429, 429, 429]);
        let ask = app.client().get(AUTHORIZE).await;
        ask.assert_status(400);
        // Registering has its own limit, per hour.
        let mut seen = Vec::new();
        for _ in 0..3 {
            let r = app.client().post(REGISTER).json(&json!({})).await;
            seen.push(r.status().as_u16());
        }
        assert_eq!(seen, [403, 403, 429]);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// A scripted client that knows only the API's address: from the `401` to the
/// metadata, registering, consent, the API, renewing and revoking.
#[tokio::test(flavor = "multi_thread")]
async fn an_app_that_registers_itself() {
    let Some(f) = Fixture::new("oauth-self").await else {
        return;
    };
    let app_name = "<img src=x> [Bank](https://bank.example)";
    let what = json!({ "client_name": app_name, "redirect_uris": [BACK],
        "scope": "read write", "token_endpoint_auth_method": "none",
        "grant_types": ["authorization_code", "refresh_token"], "response_types": ["code"],
        "logo_uri": "https://evil.example/logo.png", "client_uri": "https://evil.example/" });

    // Off until a super-admin with a fresh passkey turns it on.
    let meta = "/.well-known/oauth-authorization-server";
    let j: Json = f.app.client().get(meta).await.json();
    assert!(j.get("registration_endpoint").is_none());
    assert_eq!(error(&f.own(&what).await), (403, "access_denied".into()));
    switch(&f.boss, "on").await.assert_status(403);
    f.boss
        .get("/admin/security/")
        .await
        .assert_not_contains(SWITCH);
    let root = f.root().await;
    root.get("/admin/security/").await.assert_contains(SWITCH);
    f.sql("UPDATE engine_sessions SET checked_at = now() - interval '6 minutes'")
        .await;
    let r = switch(&root, "on").await;
    assert!(header(&r, "location").starts_with("/account/recheck/"));
    assert_eq!(error(&f.own(&what).await), (403, "access_denied".into()));
    recheck(&root, ROOT).await;
    recheck(&f.boss, BOSS).await;
    let r = switch(&root, "on").await;
    assert_eq!(
        header(&r, "location"),
        "/admin/security/?notice=registration-on"
    );
    let audit = root.get("/admin/audit/").await;
    audit.assert_contains("self_registration");

    // The 401 leads to the metadata, and that to where to register.
    let r = f.app.client().get("/api/v1/content/article/").await;
    r.assert_status(401);
    let www = header(&r, "www-authenticate");
    let at = www.split("resource_metadata=\"").nth(1).unwrap();
    let at = at.trim_end_matches('"').strip_prefix(ISS).unwrap();
    let res: Json = f.app.client().get(at).await.json();
    assert_eq!(res["resource"], format!("{ISS}/api/v1/"));
    assert_eq!(res["authorization_servers"], json!([ISS]));
    let r = f.with_token("/api/v1/", "wr_x").await;
    let www = header(&r, "www-authenticate");
    assert!(www.contains("invalid_token") && www.contains("resource_metadata="));
    let root_meta = "/.well-known/oauth-protected-resource";
    let whole: Json = f.app.client().get(root_meta).await.json();
    assert_eq!(whole["resource"], ISS);
    let j: Json = f.app.client().get(meta).await.json();
    assert_eq!(j["registration_endpoint"], format!("{ISS}{REGISTER}"));

    let r = f.own(&what).await;
    r.assert_status(201);
    r.assert_header("cache-control", "no-store");
    let j: Json = r.json();
    assert_eq!(j["token_endpoint_auth_method"], "none");
    assert_eq!(j["scope"], "read write");
    assert!(j.get("client_secret").is_none() && j.get("logo_uri").is_none());
    let app = j["client_id"].as_str().unwrap().to_string();

    // The consent page: not checked, the name as text, where the answer goes.
    let resource = format!("{ISS}/api/v1/");
    let to_api = [("resource", resource.as_str())];
    let page = ask(&f.ada, &app, &to_api).await;
    page.assert_status(200);
    page.assert_contains("Nobody has checked it");
    page.assert_contains("&lt;img src=x&gt;");
    page.assert_contains("<code dir=\"ltr\">app.example</code>");
    page.assert_not_contains("<img");
    page.assert_not_contains("href=\"https://bank.example");
    page.assert_not_contains("evil.example");

    // A mistake never sends a browser to an address nobody checked.
    let no_pkce = [("code_challenge", ""), ("code_challenge_method", "")];
    let r = ask(&f.ada, &app, &no_pkce).await;
    r.assert_status(400);
    r.assert_contains("error=invalid_request");
    let elsewhere = [("resource", "https://other.example/api/v1/")];
    let r = ask(&f.ada, &app, &elsewhere).await;
    r.assert_status(400);
    r.assert_contains("error=invalid_target");
    let changed = [("redirect_uri", "https://app.example/cb2")];
    let r = ask(&f.ada, &app, &changed).await;
    r.assert_status(400);
    r.assert_not_contains("cb2");

    // Allowed, exchanged, used, renewed; everything used twice is refused.
    let code = f.code(&app, &to_api).await;
    let r = f.exchange(&app, &code, &elsewhere).await;
    assert_eq!(error(&r), (400, "invalid_target".into()));
    let r = f.exchange(&app, &code, &changed).await;
    assert_eq!(error(&r), bad_grant());
    let r = f.exchange(&app, &code, &[("code_verifier", "")]).await;
    assert_eq!(error(&r), (400, "invalid_request".into()));
    let (access, renew) = pair(&f.exchange(&app, &code, &to_api).await);
    let all = f.with_token("/api/v1/content/article/", &access).await;
    all.assert_status(200);
    let r = f.refresh(&app, &renew, &elsewhere).await;
    assert_eq!(error(&r), (400, "invalid_target".into()));
    let (second, _) = pair(&f.refresh(&app, &renew, &to_api).await);
    assert_eq!(f.api(&second).await, 200);
    assert_eq!(error(&f.refresh(&app, &renew, &[]).await), bad_grant());
    assert_eq!(f.api(&second).await, 401, "a refresh token used twice");
    let code = f.code(&app, &[]).await;
    let (access, _) = pair(&f.exchange(&app, &code, &[]).await);
    assert_eq!(error(&f.exchange(&app, &code, &[]).await), bad_grant());
    assert_eq!(f.api(&access).await, 401, "a code used twice");
    let (access, renew) = f.tokens(&app, &[]).await;
    let revoke = [("client_id", app.as_str()), ("token", renew.as_str())];
    f.post(REVOKE, &revoke).await.assert_status(200);
    assert_eq!(f.api(&access).await, 401);
    // A token of this very database made for another address.
    let (access, _) = f.tokens(&app, &[]).await;
    f.sql("UPDATE engine_oauth_grants SET resource = 'https://other.example'")
        .await;
    assert_eq!(f.api(&access).await, 401, "made for another site");

    // Off again: no new ones, and those here stay.
    f.sql("UPDATE engine_sessions SET checked_at = now() - interval '6 minutes'")
        .await;
    let r = switch(&root, "off").await;
    assert_eq!(
        header(&r, "location"),
        "/admin/security/?notice=registration-off"
    );
    assert_eq!(error(&f.own(&what).await), (403, "access_denied".into()));
    let (access, _) = f.tokens(&app, &[]).await;
    assert_eq!(f.api(&access).await, 200);
    f.done();
}

#[tokio::test(flavor = "multi_thread")]
async fn approving_blocking_and_cleaning_up() {
    let Some(f) = Fixture::new("oauth-decide").await else {
        return;
    };
    f.sql("UPDATE engine_oauth_policy SET registration = true")
        .await;
    let what = json!({ "client_name": "Field notes", "redirect_uris": [BACK], "scope": "write" });
    let j: Json = f.own(&what).await.json();
    let app = j["client_id"].as_str().unwrap().to_string();
    let here = format!("/admin/apps/{}/", f.id_of(&app).await);
    let (approve, block) = (format!("{here}approve/"), format!("{here}block/"));
    let list = f.boss.get("/admin/apps/").await;
    list.assert_contains("Field notes");
    list.assert_contains("Not checked");

    // Approving takes a fresh passkey; the consent page then says so.
    f.sql("UPDATE engine_sessions SET checked_at = now() - interval '6 minutes'")
        .await;
    let r = press(&f.boss, "/admin/", &approve, &[]).await;
    assert!(header(&r, "location").starts_with("/account/recheck/"));
    let page = ask(&f.ada, &app, &[]).await;
    page.assert_contains("Nobody has checked it");
    recheck(&f.boss, BOSS).await;
    press(&f.boss, "/admin/", &approve, &[]).await;
    let page = ask(&f.ada, &app, &[]).await;
    page.assert_not_contains("Nobody has checked it");
    let r = press(&f.ada, "/admin/", &block, &[]).await;
    r.assert_status(403);

    // Blocking, without a fresh check: tokens, codes and new requests.
    let (access, renew) = f.tokens(&app, &[]).await;
    let code = f.code(&app, &[]).await;
    f.sql("UPDATE engine_sessions SET checked_at = now() - interval '6 minutes'")
        .await;
    press(&f.boss, "/admin/", &block, &[]).await;
    assert_eq!(f.api(&access).await, 401);
    let no_app = (401, "invalid_client".to_string());
    assert_eq!(error(&f.refresh(&app, &renew, &[]).await), no_app);
    assert_eq!(error(&f.exchange(&app, &code, &[]).await), no_app);
    let r = ask(&f.ada, &app, &[]).await;
    r.assert_status(400);
    r.assert_contains("blocked this app");
    decide(&page, "allow").await.assert_status(400);
    // Let back in, it starts from nothing.
    recheck(&f.boss, BOSS).await;
    press(&f.boss, "/admin/", &approve, &[]).await;
    assert_eq!(f.api(&access).await, 401);
    assert_eq!(error(&f.refresh(&app, &renew, &[]).await), bad_grant());
    let (access, _) = f.tokens(&app, &[]).await;
    assert_eq!(f.api(&access).await, 200);
    let log = f.boss.get("/admin/audit/").await;
    log.assert_contains("approve");
    log.assert_contains("block");
    press(&f.boss, "/admin/", &format!("{here}delete/"), &[]).await;
    assert_eq!(f.api(&access).await, 401);

    // At most 100 wait for their first use, also when many ask at once.
    let left = "engine_oauth_apps WHERE self_registered";
    f.sql(
        "INSERT INTO engine_oauth_apps (client_id, name, redirect_uris, scopes, self_registered)
         SELECT 'old_' || n, 'Old', '[]', '[]', true FROM generate_series(1, 98) n",
    )
    .await;
    let one = || async { f.own(&what).await.status().as_u16() };
    let (a, b, c, d) = tokio::join!(one(), one(), one(), one());
    let mut seen = [a, b, c, d];
    seen.sort_unstable();
    assert_eq!(seen, [201, 201, 503, 503]);

    // The cleanup: unused for a day, or with no access left for 180 days.
    // Approved, blocked and connected ones stay.
    f.sql(
        "UPDATE engine_oauth_apps SET created_at = now() - interval '25 hours';
         UPDATE engine_oauth_apps SET approved_at = now() WHERE client_id = 'old_1';
         UPDATE engine_oauth_apps SET blocked_at = now() WHERE client_id = 'old_2';
         UPDATE engine_oauth_apps SET consented_at = now() - interval '179 days'
            WHERE client_id = 'old_3';
         UPDATE engine_oauth_apps SET consented_at = now() - interval '181 days'
            WHERE client_id IN ('old_4', 'old_5');
         INSERT INTO engine_oauth_grants (app_id, user_id, scopes, resource, code_hash,
                code_expires_at, redirect_uri, challenge, created_at, expires_at)
            SELECT id, (SELECT min(id) FROM engine_users), '[]', '', 'x', now() + interval '1 hour',
                '', '', now(), now() + interval '1 hour'
            FROM engine_oauth_apps WHERE client_id = 'old_5'",
    )
    .await;
    f.own(&what).await.assert_status(201);
    engine_api::oauth::prune(f.app.users_db()).await.unwrap();
    let kept = format!("{left} AND client_id IN ('old_1', 'old_2', 'old_3', 'old_5')");
    assert_eq!((f.count(&kept).await, f.count(left).await), (4, 5));
    f.done();
}

#[tokio::test(flavor = "multi_thread")]
async fn connected_apps() {
    let Some(f) = Fixture::new("oauth-connected").await else {
        return;
    };
    let r = f.app.client().get(CONNECTED).no_redirects().await;
    assert_eq!(
        header(&r, "location"),
        "/account/login/?next=/account/apps/"
    );
    f.ada.get(CONNECTED).await.assert_contains("any apps");
    f.ada
        .get("/account/profile/")
        .await
        .assert_contains(CONNECTED);
    let (app, _) = f.register("public", BACK, &["write"]).await;
    let (other, _) = f.register("public", BACK, &["read"]).await;

    // Allowed twice is one entry; both ends together.
    let (first, _) = f.tokens(&app, &[("scope", "read:article")]).await;
    let (second, _) = f.tokens(&app, &[]).await;
    let (stays, _) = f.tokens(&other, &[("scope", "read")]).await;
    let (hers, _) = f.tokens_of(&f.boss, &app).await;
    let page = f.ada.get(CONNECTED).await;
    page.assert_count("input[name=app]", 2);
    page.assert_contains("Never");
    page.assert_contains("app.example");
    page.assert_contains("Read, change, publish and delete all content");
    assert_eq!(f.api(&second).await, 200);
    let id = f.id_of(&app).await.to_string();
    let r = f.ada.post(CONNECTED).form(&[("app", &id)]).await;
    r.assert_status(403);
    let r = press(&f.ada, CONNECTED, CONNECTED, &[("app", &id)]).await;
    r.assert_status(303);
    assert_eq!((f.api(&first).await, f.api(&second).await), (401, 401));
    assert_eq!((f.api(&stays).await, f.api(&hers).await), (200, 200));
    let page = f.ada.get(CONNECTED).await;
    page.assert_count("input[name=app]", 1);
    f.done();
}

/// A role's sections bind a token given before the account had that role.
#[tokio::test(flavor = "multi_thread")]
async fn limits_of_the_present_role() {
    use engine_content::store::{Actor, Changes, Status};
    let Some(f) = Fixture::new("oauth-limits-role").await else {
        return;
    };
    let (app, _) = f.register("public", BACK, &["write"]).await;
    let mut paths = Vec::new();
    for slug in ["news-one", "other-one"] {
        let mut ch = Changes::default()
            .set("title", slug)
            .set("body", "Text.")
            .status(Status::Draft);
        ch.slug = Some(slug.into());
        let store = f.app.store().unwrap();
        let i = store
            .create("article", &ch, &Actor::console())
            .await
            .unwrap();
        paths.push(format!("/api/v1/content/article/{}", i.id));
    }
    let (access, _) = f.tokens(&app, &[]).await;
    let seen = async || {
        let mut all = Vec::new();
        for p in &paths {
            all.push(f.with_token(p, &access).await.status().as_u16());
        }
        all
    };
    assert_eq!(seen().await, [200, 200]);
    let desk: engine_auth::Grants = serde_json::from_value(json!({ "types": { "article":
        { "view": true, "edit": true, "only": { "sections": ["path:/news-"] } } } }))
    .unwrap();
    let auth = f.app.context().auth();
    auth.create_role("news_desk", "News desk", &desk, &Actor::console())
        .await
        .unwrap();
    f.sql(&format!(
        "UPDATE engine_user_roles SET role = 'news_desk' WHERE user_id = {}",
        f.ada_id
    ))
    .await;
    assert_eq!(seen().await, [200, 404]);
    f.done();
}
