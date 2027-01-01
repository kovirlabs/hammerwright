//! SCIM end to end on the real `engine` binary: off without its setting; the
//! token made on `/admin/security/` after a passkey check, shown once and
//! good for SCIM only; an account made, given a role by its group and
//! deactivated, with its sessions and API tokens. The rules themselves are
//! tested in `engine-auth/tests/scim.rs`.
//!
//! Needs ENGINE_TEST_DATABASE_URL; skipped otherwise.

#![cfg(feature = "app")]

mod common;

use std::path::{Path, PathBuf};

use common::*;
use engine_db::testing::TestDb;
use serde_json::{Value as Json, json};

const BOSS: &str = "boss@example.org";
const USERS: &str = "/_engine/scim/v2/Users";

#[tokio::test(flavor = "multi_thread")]
async fn provisioning_end_to_end() {
    let Some(t) = TestDb::create("scim_e2e").await else {
        return;
    };
    let url = t.url.clone();
    tokio::task::spawn_blocking(move || scenario(&url))
        .await
        .unwrap();
    t.cleanup().await;
}

/// The example site, with SCIM on or off.
fn site(dir: &Path, scim: bool) -> PathBuf {
    let site = dir.join("site");
    let example = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/small-app");
    copy_dir(&example, &site);
    let cfg = site.join("site.toml");
    let text = std::fs::read_to_string(&cfg).unwrap();
    std::fs::write(&cfg, format!("{text}\n[auth.scim]\nenabled = {scim}\n")).unwrap();
    site
}

fn json_of(r: &Resp) -> Json {
    serde_json::from_str(&r.body).unwrap_or_else(|e| panic!("{e}: {}", r.body))
}

/// Answer the re-check page with the account's passkey.
fn recheck(b: &mut Browser) {
    let page = b.get("/account/recheck/?next=/admin/security/");
    let csrf = hidden(&page.body, "_csrf");
    let credential = b.confirm(BOSS, &csrf);
    let form = [
        ("_csrf", csrf.as_str()),
        ("credential", &credential),
        ("next", "/admin/security/"),
    ];
    let r = b.post("/account/recheck/", &form);
    assert_eq!((r.status, r.location()), (303, "/admin/security/"));
}

fn api_token(db: &str, user: i64) -> String {
    let url = users_url(db);
    let run = async move {
        let mut c = engine_db::DbConfig::new(url);
        c.max_connections = 1;
        let d = engine_db::Db::connect(&c).await.unwrap();
        let read = [engine_api::Scope::parse("read").unwrap()];
        let t = engine_api::TokenStore::new(d.clone());
        let t = t
            .create(
                user,
                "hers",
                &read,
                None,
                &engine_lifecycle::Actor::system("test"),
            )
            .await
            .unwrap();
        d.close().await;
        t.secret
    };
    std::thread::spawn(|| tokio::runtime::Runtime::new().unwrap().block_on(run))
        .join()
        .unwrap()
}

fn scenario(db: &str) {
    let dir = tempfile::tempdir().unwrap();
    let site_dir = site(dir.path(), false);
    let s = site_dir.to_str().unwrap();
    engine(db, &["migrate", "--site", s], None);
    engine(db, &["build", "--site", s], None);
    let args = [
        "user", "create", "--site", s, "--email", BOSS, "--role", "admin",
    ];
    engine(db, &args, None);
    {
        let (_off, port) = serve(db, &site_dir, &dir.path().join("off.log"), &[]);
        let r = Browser::new(port).api("GET", USERS, "scim_x", None, &[]);
        assert_eq!(r.status, 404, "{}", r.body);
    }
    site(dir.path(), true);
    let (_on, port) = serve(db, &site_dir, &dir.path().join("on.log"), &[]);
    let mut c = Browser::new(port);
    assert_eq!(c.api("GET", USERS, "", None, &[]).status, 401);

    // The token: a passkey check first, then shown once.
    let mut b = Browser::new(port);
    assert_eq!(b.sign_in(BOSS).status, 303);
    let page = b.get("/admin/security/");
    assert!(page.body.contains("Provisioning (SCIM)"), "{}", page.body);
    let csrf = hidden(&page.body, "_csrf");
    let form = [("_csrf", csrf.as_str()), ("token_name", "Okta")];
    let r = b.post("/admin/security/scim/", &form);
    assert!(r.location().starts_with("/account/recheck/"), "{}", r.body);
    recheck(&mut b);
    let r = b.post("/admin/security/scim/", &form);
    assert_eq!(r.status, 201, "{}", r.body);
    let at = r.body.find("<code>scim_").expect("the secret") + "<code>".len();
    let token = r.body[at..at + 48].to_string();
    assert!(!b.get("/admin/security/").body.contains(&token));
    let map = |b: &mut Browser, role: &str| {
        let form = [
            ("_csrf", csrf.as_str()),
            ("source", "scim"),
            ("group", "Staff"),
            ("role", role),
            ("priority", "10"),
        ];
        b.post("/admin/security/groups/", &form)
    };
    assert_eq!(map(&mut b, "admin").status, 422);
    assert_eq!(map(&mut b, "editor").status, 303);
    assert!(b.get("/admin/security/").body.contains("<td>Staff</td>"));

    // Good for SCIM only.
    let api = "/api/v1/content/page/";
    assert_eq!(c.api("GET", api, &token, None, &[]).status, 401);
    let person = json!({
        "schemas": ["urn:ietf:params:scim:schemas:core:2.0:User"],
        "userName": "ada@example.org", "externalId": "00u1", "active": true,
    });
    let r = c.api("POST", USERS, &token, Some(&person.to_string()), &[]);
    assert_eq!(r.status, 201, "{}", r.body);
    assert_eq!(
        r.header("content-type"),
        Some("application/scim+json; charset=utf-8")
    );
    let id = json_of(&r)["id"].as_str().unwrap().to_string();
    let group = json!({ "displayName": "Staff", "members": [{ "value": id }] });
    let groups = "/_engine/scim/v2/Groups";
    let r = c.api("POST", groups, &token, Some(&group.to_string()), &[]);
    assert_eq!(r.status, 201, "{}", r.body);
    let page = b.get("/admin/audit/");
    assert!(page.body.contains("SCIM client Okta"), "{}", page.body);

    // Signed in, with an API token: both end with the account.
    let mut ada = Browser::new(port);
    assert_eq!(ada.sign_in("ada@example.org").status, 303);
    assert_eq!(
        ada.get("/admin/").status,
        200,
        "her group made her an editor"
    );
    let hers = api_token(db, id.parse().unwrap());
    let kinds = "/api/v1/";
    assert_eq!(c.api("GET", kinds, &hers, None, &[]).status, 200);
    let active = |c: &mut Browser, on: bool| {
        let ops = json!({
            "schemas": ["urn:ietf:params:scim:api:messages:2.0:PatchOp"],
            "Operations": [{ "op": "replace", "value": { "active": on } }],
        });
        let path = format!("{USERS}/{id}");
        let r = c.api("PATCH", &path, &token, Some(&ops.to_string()), &[]);
        assert_eq!(r.status, 200, "{}", r.body);
        assert_eq!(json_of(&r)["active"], on);
    };
    active(&mut c, false);
    assert_eq!(ada.get("/admin/").status, 303);
    assert_eq!(c.api("GET", kinds, &hers, None, &[]).status, 401);
    // Back at work, she signs in again and makes a new token.
    active(&mut c, true);
    assert_eq!(ada.get("/admin/").status, 303);
    assert_eq!(c.api("GET", kinds, &hers, None, &[]).status, 401);

    // Revoked on the page: over with the next request.
    let page = b.get("/admin/security/");
    let at = page.body.find("/admin/security/scim/").unwrap();
    let path = page.body[at..].split('"').next().unwrap().to_string();
    let r = b.post(&path, &[("_csrf", &csrf)]);
    assert_eq!(r.status, 303, "{path}: {}", r.body);
    assert_eq!(c.api("GET", USERS, &token, None, &[]).status, 401);
}
