//! SCIM provisioning and roles from groups: the requests identity providers
//! send, what they may never do to privileged accounts and to accounts they
//! didn't make, and calls at the same time. Needs ENGINE_TEST_DATABASE_URL;
//! skipped otherwise.
#![cfg(all(feature = "roles", feature = "oidc"))]

use std::sync::Arc;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::Request;
use engine_auth::notify::MemoryNotifier;
use engine_auth::sso::{Claims, SignInOutcome, UnlinkOutcome};
use engine_auth::webauthn::softkey::SoftKey;
use engine_auth::{Auth, AuthConfig, AuthError, Proof, Session, Stage, User, UserChanges};
use engine_db::testing::{TestDb, query_i64};
use engine_lifecycle::Actor;
use serde_json::{Value as Json, json};
use tower::ServiceExt;

const ORIGIN: &str = "http://localhost:4400";
const CORP: &str = "https://corp.example";

struct Site {
    t: TestDb,
    auth: Auth,
    admin: Session,
    app: Router,
    token: String,
}

fn config(more: &str) -> AuthConfig {
    let t: toml::Table = toml::from_str(&format!(
        "default_roles = [\"member\"]\n[scim]\nenabled = true\n{more}\n\
         [[oidc]]\nname = \"corp\"\nlabel = \"Corp\"\nissuer = \"{CORP}\"\nclient_id = \"w\"\n\
         create_accounts = true\ngroups_claim = \"groups\"\n"
    ))
    .unwrap();
    let mut cfg = AuthConfig::from_site(Some(&t)).unwrap();
    let key = engine_auth::sitekey::SiteKey::from_text("scim test key, 0123456789abcdef0123456789")
        .unwrap();
    cfg.keyring = engine_lifecycle::keysource::Keyring::new(Some(&key), None)
        .unwrap()
        .map(Arc::new);
    cfg
}

/// A session of `u` that has just used a passkey.
async fn checked(auth: &Auth, u: &User) -> Session {
    let mut k = SoftKey::new();
    let opts = auth.passkey_creation_options(u).await.unwrap();
    auth.add_passkey(u, &k.create(&opts, ORIGIN), "", &Actor::system("test"))
        .await
        .unwrap();
    let by = engine_auth::SignedBy::Passkey;
    let token = auth
        .start_session(u.id, Stage::Full, by, None, "test")
        .await
        .unwrap();
    let s = auth.session(&token).await.unwrap().unwrap();
    let opts = auth.confirm_options(u.id).await.unwrap();
    let answer = k.get(&opts, ORIGIN);
    assert!(
        auth.recheck(&s, Proof::Passkey(&answer), None)
            .await
            .unwrap()
    );
    auth.session(&token).await.unwrap().unwrap()
}

async fn setup(name: &str, more: &str) -> Option<Site> {
    let mut t = TestDb::create(name).await?;
    t.migrate(&engine_lifecycle::migrations()).await.unwrap();
    t.migrate(&engine_auth::migrations()).await.unwrap();
    let pools = t.request_pools().await.unwrap();
    let auth = Auth::new(
        pools,
        config(more),
        "Test",
        ORIGIN,
        Arc::new(MemoryNotifier::default()),
    );
    let roles = ["super_admin".to_string()];
    let boss = auth
        .create_user(
            "boss@example.org",
            "Boss",
            None,
            &roles,
            &Actor::system("test"),
        )
        .await
        .unwrap();
    let admin = checked(&auth, &boss).await;
    let token = auth
        .create_scim_token(&admin, "Okta", &Actor::system("test"))
        .await
        .unwrap();
    let app = engine_auth::scim::web::router(auth.clone());
    Some(Site {
        t,
        auth,
        admin,
        app,
        token,
    })
}

async fn call(
    app: &Router,
    token: &str,
    method: &str,
    path: &str,
    body: Option<Json>,
) -> (u16, Json) {
    let r = Request::builder()
        .method(method)
        .uri(format!("/_engine/scim/v2{path}"))
        .header("authorization", format!("Bearer {token}"))
        .body(body.map_or(Body::empty(), |b| Body::from(b.to_string())))
        .unwrap();
    let r = app.clone().oneshot(r).await.unwrap();
    let status = r.status().as_u16();
    let b = to_bytes(r.into_body(), 4 << 20).await.unwrap();
    (status, serde_json::from_slice(&b).unwrap_or(Json::Null))
}

impl Site {
    async fn call(&self, method: &str, path: &str, body: Json) -> (u16, Json) {
        let body = (!body.is_null()).then_some(body);
        call(&self.app, &self.token, method, path, body).await
    }

    async fn get(&self, path: &str) -> (u16, Json) {
        self.call("GET", path, Json::Null).await
    }

    async fn ok(&self, method: &str, path: &str, body: Json) -> Json {
        let (status, v) = self.call(method, path, body).await;
        assert!(
            (200..300).contains(&status),
            "{method} {path}: {status} {v}"
        );
        v
    }

    async fn make(&self, address: &str, external_id: &str) -> String {
        let v = self
            .ok("POST", "/Users", person(address, external_id))
            .await;
        v["id"].as_str().unwrap().to_string()
    }

    async fn group(&self, name: &str, members: &[&String]) -> String {
        let members: Vec<Json> = members.iter().map(|m| json!({ "value": m })).collect();
        let body = json!({ "displayName": name, "members": members });
        let v = self.ok("POST", "/Groups", body).await;
        v["id"].as_str().unwrap().to_string()
    }

    async fn map(&self, source: &str, group: &str, role: &str, n: i32) -> Result<(), AuthError> {
        let by = Actor::system("test");
        self.auth
            .add_group_role(&self.admin, source, group, role, n, &by)
            .await
    }

    async fn user(&self, id: &str) -> User {
        let id = id.parse().unwrap();
        self.auth.user(id).await.unwrap().unwrap()
    }

    async fn role(&self, id: &str) -> String {
        self.user(id).await.roles.join("+")
    }

    async fn set_role(&self, id: &str, role: &str) {
        let u = self.user(id).await;
        let ch = UserChanges {
            roles: Some(vec![role.into()]),
            ..UserChanges::default()
        };
        self.auth
            .update_user(u.id, u.version, &ch, None, &Actor::system("test"))
            .await
            .unwrap();
    }

    async fn audited(&self, action: &str, note: &str) -> i64 {
        let q = format!(
            "SELECT count(*) FROM engine_audit WHERE action = '{action}' AND note LIKE '%{note}%'"
        );
        query_i64(self.auth.site(), &q).await.unwrap()
    }

    async fn refusals(&self) -> usize {
        let all = self.auth.alerts_after(0, 500).await.unwrap();
        all.iter()
            .filter(|a| a.kind == "provisioning_refused")
            .count()
    }
}

fn person(address: &str, external_id: &str) -> Json {
    json!({
        "schemas": ["urn:ietf:params:scim:schemas:core:2.0:User"],
        "userName": address, "externalId": external_id, "active": true,
        "name": { "givenName": "Ada", "familyName": "Lovelace" },
        "emails": [{ "value": address, "type": "work", "primary": true }],
    })
}

fn patch(ops: Json) -> Json {
    json!({ "schemas": ["urn:ietf:params:scim:api:messages:2.0:PatchOp"], "Operations": ops })
}

fn member(id: &str) -> Json {
    patch(json!([{ "op": "add", "path": "members", "value": [{ "value": id }] }]))
}

#[tokio::test(flavor = "multi_thread")]
async fn tokens() {
    let Some(s) = setup("scim_tokens", "bad_tokens_per_minute = 3").await else {
        return;
    };
    let by = Actor::system("test");
    // The secret is nowhere in the database.
    let q = format!(
        "SELECT count(*) FROM engine_scim_tokens t WHERE t::text LIKE '%{}%'",
        s.token
    );
    assert_eq!(query_i64(s.auth.db(), &q).await.unwrap(), 0);
    assert_eq!(s.get("/ServiceProviderConfig").await.0, 200);

    // A sign-in alone is not enough, nor a check without a passkey.
    let mut stale = s.admin.clone();
    stale.checked_with = None;
    assert!(s.auth.create_scim_token(&stale, "x", &by).await.is_err());
    stale.checked_with = Some("code".into());
    assert!(s.auth.create_scim_token(&stale, "x", &by).await.is_err());

    let second = s
        .auth
        .create_scim_token(&s.admin, "Next", &by)
        .await
        .unwrap();
    let id = s.auth.scim_tokens().await.unwrap()[0].id;
    s.auth.revoke_scim_token(id, &by).await.unwrap();
    assert_eq!(call(&s.app, &second, "GET", "/Users", None).await.0, 401);
    // The first one still works; bad ones run into their own limit.
    assert_eq!(s.get("/Users").await.0, 200);
    let api = format!("wr_{}", "a".repeat(43));
    assert_eq!(call(&s.app, &api, "GET", "/Users", None).await.0, 401);
    assert_eq!(call(&s.app, "", "GET", "/Users", None).await.0, 401);
    let (status, v) = call(&s.app, "", "GET", "/Users", None).await;
    assert_eq!((status, v["status"].as_str()), (429, Some("429")));
    assert_eq!(s.get("/Users").await.0, 200);
    s.t.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn as_okta_sends_it() {
    let Some(s) = setup("scim_okta", "").await else {
        return;
    };
    let find = "/Users?filter=userName%20eq%20%22ada%40example.org%22&startIndex=1&count=100";
    let (status, v) = s.get(find).await;
    assert_eq!((status, &v["totalResults"]), (200, &json!(0)));
    let v = s
        .ok("POST", "/Users", person("Ada@example.org", "00u1"))
        .await;
    let id = v["id"].as_str().unwrap().to_string();
    assert_eq!(v["userName"], "ada@example.org");
    assert_eq!(v["externalId"], "00u1");
    assert_eq!(v["displayName"], "Ada Lovelace");
    assert_eq!(v["active"], true);
    assert_eq!(s.role(&id).await, "member");
    assert_eq!(s.get(find).await.1["Resources"][0]["id"], id.as_str());
    let (status, v) = s
        .call("POST", "/Users", person("ada@example.org", "00u2"))
        .await;
    assert_eq!((status, &v["scimType"]), (409, &json!("uniqueness")));

    // The external id is sealed, and still found.
    let plain = "SELECT count(*) FROM engine_scim_users WHERE external_id NOT LIKE 'v2:%'";
    assert_eq!(query_i64(s.auth.db(), plain).await.unwrap(), 0);
    let by_external = s.get("/Users?filter=externalId%20eq%20%2200u1%22").await.1;
    assert_eq!(by_external["Resources"][0]["id"], id.as_str());

    // A whole profile with another name and address.
    let mut whole = s.get(&format!("/Users/{id}")).await.1;
    whole["userName"] = json!("countess@example.org");
    whole["displayName"] = json!("The Countess");
    let v = s.ok("PUT", &format!("/Users/{id}"), whole.clone()).await;
    assert_eq!(v["userName"], "countess@example.org");
    let version = s.user(&id).await.version;
    s.ok("PUT", &format!("/Users/{id}"), whole).await;
    assert_eq!(s.user(&id).await.version, version, "nothing new to write");

    // Deactivated: signed out at once.
    let by = engine_auth::SignedBy::Passkey;
    let uid = s.user(&id).await.id;
    let cookie = s
        .auth
        .start_session(uid, Stage::Full, by, None, "t")
        .await
        .unwrap();
    assert!(s.auth.session(&cookie).await.unwrap().is_some());
    let off = patch(json!([{ "op": "replace", "value": { "active": false } }]));
    let v = s.ok("PATCH", &format!("/Users/{id}"), off.clone()).await;
    assert_eq!(v["active"], false);
    assert!(s.auth.session(&cookie).await.unwrap().is_none());
    let on = patch(json!([{ "op": "replace", "value": { "active": true } }]));
    let v = s.ok("PATCH", &format!("/Users/{id}"), on.clone()).await;
    assert_eq!(v["active"], true);
    assert!(s.auth.session(&cookie).await.unwrap().is_none());

    // A block made on the site is not the client's to lift.
    let u = s.user(&id).await;
    let block = |active| UserChanges {
        active: Some(active),
        ..UserChanges::default()
    };
    s.auth
        .update_user(u.id, u.version, &block(false), None, &Actor::system("test"))
        .await
        .unwrap();
    let v = s.ok("PATCH", &format!("/Users/{id}"), on).await;
    assert_eq!(v["active"], false);
    let client = "SELECT count(*) FROM engine_audit WHERE actor = 'SCIM client Okta'";
    assert_eq!(query_i64(s.auth.site(), client).await.unwrap(), 4);
    s.t.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn as_entra_id_sends_it() {
    let Some(s) = setup("scim_entra", "").await else {
        return;
    };
    let id = s.make("ada@example.org", "obj-1").await;
    let change = patch(json!([
        { "op": "Replace", "path": "displayName", "value": "Ada L" },
        { "op": "Add", "path": "emails[type eq \"work\"].value", "value": "other@example.org" },
        { "op": "Replace", "path":
          "urn:ietf:params:scim:schemas:extension:enterprise:2.0:User:department", "value": "X" },
    ]));
    let v = s.ok("PATCH", &format!("/Users/{id}"), change).await;
    assert_eq!(v["displayName"], "Ada L");
    assert_eq!(v["emails"][0]["value"], "ada@example.org");
    s.map("scim", "Staff", "editor", 10).await.unwrap();
    let g = s.group("Staff", &[&id]).await;
    assert_eq!(s.role(&id).await, "editor");
    let off = patch(json!([{ "op": "Replace", "path": "active", "value": "False" }]));
    let v = s.ok("PATCH", &format!("/Users/{id}"), off).await;
    assert_eq!(v["active"], false);

    // Deleted: blocked here, gone for the client, and in no group.
    let path = format!("/Users/{id}");
    assert_eq!(s.call("DELETE", &path, Json::Null).await.0, 204);
    assert_eq!(s.get(&path).await.0, 404);
    assert_eq!(s.call("DELETE", &path, Json::Null).await.0, 404);
    assert_eq!(s.get("/Users").await.1["totalResults"], 0);
    assert!(!s.user(&id).await.active);
    assert_eq!(s.role(&id).await, "member");
    let v = s.get(&format!("/Groups/{g}")).await.1;
    assert_eq!(v["members"], json!([]));

    // Someone else with the address doesn't get the account; the same
    // person, by the client's own id, does.
    let (status, _) = s
        .call("POST", "/Users", person("ada@example.org", "obj-2"))
        .await;
    assert_eq!(status, 409);
    assert!(!s.user(&id).await.active);
    let again = s.make("ada.l@example.org", "obj-1").await;
    assert_eq!(again, id);
    let u = s.user(&id).await;
    assert!(u.active);
    assert_eq!(u.email, "ada.l@example.org");
    assert_eq!(s.role(&id).await, "member");
    s.t.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn accounts_of_others_are_out_of_reach() {
    let Some(s) = setup("scim_others", "").await else {
        return;
    };
    let roles = ["editor".to_string()];
    let own = s
        .auth
        .create_user(
            "eve@example.org",
            "Eve",
            None,
            &roles,
            &Actor::system("test"),
        )
        .await
        .unwrap();
    let find = s.get("/Users?filter=userName%20eq%20%22eve%40example.org%22");
    assert_eq!(find.await.1["totalResults"], 0);
    let (status, _) = s
        .call("POST", "/Users", person("eve@example.org", "1"))
        .await;
    assert_eq!(status, 409);
    let path = format!("/Users/{}", own.id);
    let off = patch(json!([{ "op": "replace", "path": "active", "value": false }]));
    assert_eq!(s.get(&path).await.0, 404);
    assert_eq!(s.call("PATCH", &path, off).await.0, 404);
    assert_eq!(s.call("DELETE", &path, Json::Null).await.0, 404);
    // Nor through a group with a role, nor by moving an address onto it.
    s.map("scim", "Staff", "contributor", 10).await.unwrap();
    let g = s.group("Staff", &[]).await;
    let add = member(&own.id.to_string());
    assert_eq!(s.call("PATCH", &format!("/Groups/{g}"), add).await.0, 400);
    let id = s.make("ada@example.org", "2").await;
    let to = patch(json!([{ "op": "replace", "path": "userName", "value": "eve@example.org" }]));
    assert_eq!(s.call("PATCH", &format!("/Users/{id}"), to).await.0, 409);
    let u = s.user(&own.id.to_string()).await;
    assert!(u.active && u.roles == roles && u.version == own.version);
    s.t.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn privileged_accounts_and_roles_are_refused() {
    let Some(s) = setup("scim_privileged", "").await else {
        return;
    };
    for role in ["super_admin", "admin", "developer"] {
        assert!(s.map("scim", "Admins", role, 10).await.is_err());
    }
    assert_eq!(s.audited("refuse", "for the group `Admins`").await, 3);
    assert_eq!(s.refusals().await, 3);

    s.map("scim", "Staff", "editor", 10).await.unwrap();
    for (n, role) in ["super_admin", "admin", "developer"].iter().enumerate() {
        let address = format!("{role}@example.org").replace('_', "-");
        let id = s.make(&address, role).await;
        s.set_role(&id, role).await;
        let before = s.user(&id).await.version;
        let path = format!("/Users/{id}");
        let seen = s.refusals().await;
        for body in [
            patch(json!([{ "op": "replace", "path": "active", "value": false }])),
            patch(json!([{ "op": "replace", "path": "userName", "value": "mine@example.org" }])),
            patch(json!([{ "op": "replace", "path": "externalId", "value": "mine" }])),
        ] {
            assert_eq!(s.call("PATCH", &path, body).await.0, 403);
        }
        assert_eq!(s.call("DELETE", &path, Json::Null).await.0, 403);
        assert_eq!(s.refusals().await, seen + 4);
        // The same again is no change, so nothing to refuse.
        let same = s.get(&path).await.1;
        assert_eq!(s.call("PUT", &path, same).await.0, 200);
        // In a group with a role: the group stands, the account's role too.
        let g = s.group(&format!("G{n}"), &[&id]).await;
        let rename = patch(json!([{ "op": "replace", "value": { "displayName": "Staff" } }]));
        s.ok("PATCH", &format!("/Groups/{g}"), rename).await;
        assert_eq!(s.refusals().await, seen + 5);
        s.ok("DELETE", &format!("/Groups/{g}"), Json::Null).await;
        assert_eq!(s.role(&id).await, *role);
        let u = s.user(&id).await;
        assert!(u.active && u.version == before);
    }
    s.t.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn groups_give_one_role_in_order() {
    let Some(s) = setup("scim_groups", "").await else {
        return;
    };
    let (a, b) = (
        s.make("a@example.org", "a").await,
        s.make("b@example.org", "b").await,
    );
    let staff = s.group("Staff", &[&a, &b]).await;
    let writers = s.group("Writers", &[&a]).await;
    assert_eq!(s.role(&a).await, "member");
    // A new line counts for those in the group already.
    s.map("scim", "Staff", "contributor", 20).await.unwrap();
    assert_eq!(s.role(&a).await, "contributor");
    s.map("scim", "Writers", "editor", 10).await.unwrap();
    assert_eq!(
        (s.role(&a).await, s.role(&b).await),
        ("editor".into(), "contributor".into())
    );
    assert!(
        s.map("scim", "Others", "editor", 10).await.is_err(),
        "taken"
    );
    assert!(s.map("oidc:nobody", "X", "editor", 30).await.is_err());

    // Renamed out of the mapping, and back in.
    let name = |n: &str| patch(json!([{ "op": "replace", "path": "displayName", "value": n }]));
    let path = format!("/Groups/{writers}");
    s.ok("PATCH", &path, name("Poets")).await;
    assert_eq!(s.role(&a).await, "contributor");
    s.ok("PATCH", &path, name("Writers")).await;
    assert_eq!(s.role(&a).await, "editor");
    assert_eq!(s.call("PATCH", &path, name("Staff")).await.0, 409);
    let out = patch(json!([{ "op": "remove", "path": format!("members[value eq \"{a}\"]") }]));
    let v = s.ok("PATCH", &path, out).await;
    assert_eq!(v["members"], json!([]));
    assert_eq!(s.role(&a).await, "contributor");
    // What the client shows of a user follows.
    let v = s.get(&format!("/Users/{a}")).await.1;
    assert_eq!(v["groups"][0]["display"], "Staff");

    // No group left: the default role, unless a person gave another since.
    s.set_role(&b, "editor").await;
    assert_eq!(
        s.call("DELETE", &format!("/Groups/{staff}"), Json::Null)
            .await
            .0,
        204
    );
    assert_eq!(
        (s.role(&a).await, s.role(&b).await),
        ("member".into(), "editor".into())
    );
    assert!(s.audited("update", "no group gives a role").await == 1);
    assert!(s.audited("update", "the group `Staff` of scim").await >= 3);

    // Without the line, without the role.
    s.ok(
        "PUT",
        &path,
        json!({ "displayName": "Writers", "members": [{ "value": a }] }),
    )
    .await;
    assert_eq!(s.role(&a).await, "editor");
    let line = s.auth.group_roles().await.unwrap()[0].id;
    let by = Actor::system("test");
    s.auth.delete_group_role(&s.admin, line, &by).await.unwrap();
    assert_eq!(s.role(&a).await, "member");
    s.t.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn lists_filters_and_limits() {
    let Some(s) = setup("scim_lists", "requests_per_minute = 40").await else {
        return;
    };
    for n in 0..5 {
        s.make(&format!("u{n}@example.org"), &format!("x{n}")).await;
    }
    let g = s.group("Staff", &[]).await;
    let v = s.get("/Users?startIndex=2&count=3").await.1;
    assert_eq!(
        (&v["totalResults"], &v["itemsPerPage"]),
        (&json!(5), &json!(3))
    );
    assert_eq!(v["Resources"][0]["userName"], "u1@example.org");
    assert_eq!(s.get("/Users?count=0").await.1["Resources"], json!([]));
    assert_eq!(s.get("/Users?startIndex=9").await.1["totalResults"], 5);
    let v = s.get("/Users?count=1&attributes=userName").await.1;
    let keys: Vec<&String> = v["Resources"][0].as_object().unwrap().keys().collect();
    assert_eq!(keys, ["id", "schemas", "userName"]);
    let v = s
        .get(&format!("/Groups/{g}?excludedAttributes=members"))
        .await
        .1;
    assert!(v.get("members").is_none());
    for bad in [
        "/Users?filter=userName%20sw%20%22u%22",
        "/Users?filter=active%20eq%20true",
        "/Users?filter=displayName%20eq%20%22Ada%22",
        "/Groups?filter=displayName%20eq%20%22Staff%22",
    ] {
        let (status, v) = s.get(bad).await;
        assert_eq!(
            (status, &v["scimType"]),
            (400, &json!("invalidFilter")),
            "{bad}"
        );
    }
    assert_eq!(s.get("/Users?sortBy=userName").await.0, 400);
    assert_eq!(s.get("/Users?count=many").await.0, 400);
    assert_eq!(s.get("/Users/01").await.0, 404);
    assert_eq!(s.get("/Bulk").await.0, 404);
    assert_eq!(s.call("DELETE", "/Users", Json::Null).await.0, 405);
    let long = json!({ "displayName": "x", "pad": "x".repeat(1 << 20) });
    assert_eq!(s.call("POST", "/Groups", long).await.0, 413);
    let (status, v) = s.call("POST", "/Users", person("no address", "z")).await;
    assert_eq!((status, &v["scimType"]), (400, &json!("invalidValue")));
    for what in ["/Schemas", "/ResourceTypes"] {
        let v = s.get(what).await.1;
        assert_eq!(v["totalResults"], 2);
        let id = v["Resources"][0]["id"].as_str().unwrap();
        assert_eq!(s.get(&format!("{what}/{id}")).await.0, 200);
    }
    let mut last = 200;
    for _ in 0..40 {
        last = s.get("/ServiceProviderConfig").await.0;
    }
    assert_eq!(last, 429);
    s.t.cleanup().await;
}

/// Calls at the same time: one account for one person, no lost change, and
/// the role that the groups say in the end, without a deadlock.
#[tokio::test(flavor = "multi_thread")]
async fn at_the_same_time() {
    let Some(s) = setup("scim_races", "").await else {
        return;
    };
    let s = Arc::new(s);
    let all = |calls: Vec<(&'static str, String, Json)>| {
        let s = s.clone();
        async move {
            let run: Vec<_> = calls
                .into_iter()
                .map(|(m, p, b)| {
                    let s = s.clone();
                    tokio::spawn(async move { s.call(m, &p, b).await.0 })
                })
                .collect();
            let mut out = Vec::new();
            for r in run {
                out.push(r.await.unwrap());
            }
            out.sort_unstable();
            out
        }
    };
    let post = |a: &str, x: &str| ("POST", "/Users".to_string(), person(a, x));
    let same = vec![post("a@example.org", "a"); 2];
    assert_eq!(all(same).await, [201, 409]);
    // Two addresses for one external id, too.
    let two = vec![post("b@example.org", "b"), post("c@example.org", "b")];
    assert_eq!(all(two).await, [201, 409]);
    let v = s.get("/Users").await.1;
    assert_eq!(v["totalResults"], 2);
    let ids: Vec<String> = (0..2)
        .map(|n| v["Resources"][n]["id"].as_str().unwrap().to_string())
        .collect();

    // Different parts of one account: all of them are kept.
    let path = format!("/Users/{}", ids[0]);
    let set = |p: &str, v: &str| {
        let op = patch(json!([{ "op": "replace", "path": p, "value": v }]));
        ("PATCH", path.clone(), op)
    };
    let three = vec![
        set("displayName", "New name"),
        set("externalId", "new"),
        set("userName", "new@example.org"),
    ];
    assert_eq!(all(three).await, [200, 200, 200]);
    let v = s.get(&path).await.1;
    assert_eq!(
        (&v["displayName"], &v["externalId"], &v["userName"]),
        (&json!("New name"), &json!("new"), &json!("new@example.org"))
    );

    // Two groups with the same people, in and out in either order.
    s.map("scim", "Writers", "editor", 10).await.unwrap();
    s.map("scim", "Staff", "contributor", 20).await.unwrap();
    let (w, st) = (s.group("Writers", &[]).await, s.group("Staff", &[]).await);
    let set = |g: &str, ids: Vec<&String>| {
        let ids: Vec<Json> = ids.iter().map(|i| json!({ "value": i })).collect();
        ("PUT", format!("/Groups/{g}"), json!({ "members": ids }))
    };
    for _ in 0..6 {
        let both = vec![
            set(&w, vec![&ids[0], &ids[1]]),
            set(&st, vec![&ids[1], &ids[0]]),
        ];
        assert_eq!(all(both).await, [200, 200]);
        assert_eq!(s.role(&ids[0]).await, "editor");
        assert_eq!(s.role(&ids[1]).await, "editor");
        let out = vec![set(&w, vec![]), set(&st, vec![&ids[0]])];
        assert_eq!(all(out).await, [200, 200]);
        assert_eq!(s.role(&ids[0]).await, "contributor");
        assert_eq!(s.role(&ids[1]).await, "member");
        s.ok("PUT", &format!("/Groups/{st}"), json!({ "members": [] }))
            .await;
    }

    // Made an administrator while the client blocks it: whichever comes
    // first, no administrator is blocked by the client.
    for n in 0..6 {
        let id = s.make(&format!("r{n}@example.org"), &format!("r{n}")).await;
        let off = patch(json!([{ "op": "replace", "path": "active", "value": false }]));
        let (s1, id1) = (s.clone(), id.clone());
        let give = tokio::spawn(async move {
            let u = s1.user(&id1).await;
            let ch = UserChanges {
                roles: Some(vec!["admin".into()]),
                ..UserChanges::default()
            };
            s1.auth
                .update_user(u.id, u.version, &ch, None, &Actor::system("test"))
                .await
                .is_ok()
        });
        let blocked = s.call("PATCH", &format!("/Users/{id}"), off).await.0;
        let given = give.await.unwrap();
        let u = s.user(&id).await;
        match (given, blocked) {
            // Blocked first; the role came after, by a person who could see it.
            (true, 200) => assert_eq!(u.roles, ["admin"]),
            (true, 403) => assert!(u.active),
            (false, 200) => assert_eq!(u.roles, ["member"]),
            other => panic!("{other:?}"),
        }
    }
    let s = Arc::into_inner(s).unwrap();
    s.t.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn groups_of_a_sign_in_provider() {
    let Some(s) = setup("scim_oidc_groups", "").await else {
        return;
    };
    let corp = s.auth.oidc_providers()[0].clone();
    let sign_in = |sub: &str, groups: Option<&[&str]>| {
        let claims = Claims {
            issuer: CORP.into(),
            subject: sub.into(),
            email: Some(format!("{sub}@example.org")),
            email_verified: true,
            name: None,
            groups: groups.map(|g| g.iter().map(|x| x.to_string()).collect()),
        };
        let (auth, corp) = (s.auth.clone(), corp.clone());
        async move {
            match auth.provider_sign_in((&corp).into(), &claims, None).await {
                Ok(SignInOutcome::Ok(u) | SignInOutcome::Created(u)) => u,
                other => panic!("{other:?}"),
            }
        }
    };
    s.map("oidc:corp", "writers", "editor", 10).await.unwrap();
    s.map("oidc:corp", "staff", "contributor", 20)
        .await
        .unwrap();
    // The same name at another source is another group.
    s.map("scim", "guests", "editor", 5).await.unwrap();
    let u = sign_in("ada", Some(&["staff", "writers", "guests", "x"])).await;
    assert_eq!(u.roles, ["editor"]);
    assert_eq!(
        sign_in("ada", Some(&["staff"])).await.roles,
        ["contributor"]
    );
    // Not said is not "none".
    assert_eq!(sign_in("ada", None).await.roles, ["contributor"]);
    assert_eq!(sign_in("ada", Some(&[])).await.roles, ["member"]);
    let by_corp = "SELECT count(*) FROM engine_audit WHERE actor = 'oidc:corp'";
    // The account made, then three changes of its role.
    assert_eq!(query_i64(s.auth.site(), by_corp).await.unwrap(), 4);

    // Unlinked: what the provider gave is gone.
    sign_in("ada", Some(&["writers"])).await;
    let by = Actor::system("test");
    s.auth.set_passwords(true, true, &by).await.unwrap();
    s.auth
        .set_password(
            u.id,
            "a password long enough 1",
            None,
            &Actor::system("test"),
        )
        .await
        .unwrap();
    let done = s.auth.provider_unlink(u.id, CORP).await.unwrap();
    assert_eq!(done, UnlinkOutcome::Unlinked);
    assert_eq!(s.role(&u.id.to_string()).await, "member");

    // A privileged account keeps its role; told once, not at every sign-in.
    let dev = sign_in("dev", Some(&[])).await;
    s.set_role(&dev.id.to_string(), "developer").await;
    for _ in 0..2 {
        let u = sign_in("dev", Some(&["writers"])).await;
        assert_eq!(u.roles, ["developer"]);
        assert_eq!(s.refusals().await, 1);
    }
    s.t.cleanup().await;
}
