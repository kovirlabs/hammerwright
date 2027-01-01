//! Nobody gives themselves another role, and what happens to an account,
//! its credentials and its API tokens is in the audit log: one entry for
//! each change, with who made it, and no address, name or secret in it
//! (DECISIONS.md, "Nobody changes their own role, and account changes are
//! audited"). Through the admin, the account pages and the `engine` binary;
//! with ENGINE_TEST_USERS_DATABASE=1 the accounts are in a second database.
//! Needs ENGINE_TEST_DATABASE_URL; skipped otherwise.

#![cfg(all(feature = "testing", feature = "admin", feature = "roles"))]

use std::path::Path;

use engine_cli::engine_auth::webauthn::softkey::SoftKey;
use engine_cli::engine_auth::{Grants, totp};
use engine_cli::engine_db::testing::{query_i64, query_text, split};
use engine_cli::testing::{Client, PASSWORD, TestApp, TestResponse};
use engine_lifecycle::Actor;
use serde_json::{Value as Json, json};

fn copy(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        let name = e.file_name();
        if name == "public" || name == ".engine" {
            continue;
        }
        if e.file_type().unwrap().is_dir() {
            copy(&e.path(), &to.join(&name));
        } else {
            std::fs::copy(e.path(), to.join(&name)).unwrap();
        }
    }
}

async fn start(dir: &Path) -> Option<TestApp> {
    let site = dir.join("site");
    copy(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/cms-site"),
        &site,
    );
    // Two-factor secrets are only stored encrypted.
    let key = dir.join("site.key");
    std::fs::write(&key, "0123456789abcdef0123456789abcdef").unwrap();
    let toml = std::fs::read_to_string(site.join("site.toml")).unwrap();
    let auth = format!("[auth]\nsecret_key_file = '{}'\n", key.display());
    assert!(toml.contains("[auth]\n"));
    std::fs::write(site.join("site.toml"), toml.replacen("[auth]\n", &auth, 1)).unwrap();
    TestApp::new(&site).start().await
}

/// `fields` posted to `path` with the CSRF token of the page `from`.
async fn post(c: &Client, from: &str, path: &str, fields: &[(&str, &str)]) -> TestResponse {
    let page = c.get(from).await;
    page.assert_status(200);
    let form = page.form_with("_csrf");
    let csrf = form.get("_csrf").expect("a CSRF token").to_string();
    let mut all = vec![("_csrf", csrf.as_str())];
    all.extend_from_slice(fields);
    c.post(path).form(&all).no_redirects().send().await
}

async fn role(app: &TestApp, name: &str, grants: Json) {
    let g: Grants = serde_json::from_value(grants).unwrap();
    app.context()
        .auth()
        .create_role(name, name, &g, &Actor::console())
        .await
        .unwrap();
}

async fn roles_of(app: &TestApp, id: i64) -> Vec<String> {
    let u = app.context().auth().user(id).await.unwrap();
    u.unwrap().roles
}

#[tokio::test(flavor = "multi_thread")]
async fn nobody_gives_themselves_another_role() {
    let dir = tempfile::tempdir().unwrap();
    let Some(app) = start(dir.path()).await else {
        return;
    };
    // The site needs an administrator besides them.
    app.client().login_as(&["super_admin"]).await;
    role(&app, "people", json!({ "users": true })).await;
    role(&app, "more", json!({ "users": true, "taxonomy": true })).await;
    let c = app.client();
    let me = c.login_as(&["people"]).await;
    let own = format!("/admin/users/{}/", me.id);
    for other in ["more", "editor", ""] {
        let page = c.get(&own).await;
        let r = page.form_with("email").set("roles", other).submit().await;
        r.assert_status(422)
            .assert_contains("Nobody can change their own role");
        assert_eq!(roles_of(&app, me.id).await, ["people"], "to `{other}`");
    }
    // Their name and address still change, with the role as it is.
    let page = c.get(&own).await;
    page.form_with("email")
        .set("name", "Renamed")
        .set("email", "renamed@example.org")
        .submit()
        .await
        .assert_status(200);
    let u = app.context().auth().user(me.id).await.unwrap().unwrap();
    assert_eq!((&*u.name, &*u.email), ("Renamed", "renamed@example.org"));
    assert_eq!(u.roles, ["people"]);
    // Somebody else's role is theirs to give.
    let other = app.create_user("other@example.org", &["people"]).await;
    let page = c.get(&format!("/admin/users/{}/", other.id)).await;
    let form = page.form_with("email").set("roles", "editor");
    form.submit().await.assert_status(200);
    assert_eq!(roles_of(&app, other.id).await, ["editor"]);
}

/// What the log has gained since it was last asked.
struct Log<'a> {
    app: &'a TestApp,
    last: i64,
    /// Every entry seen, as text.
    all: String,
}

impl Log<'_> {
    /// The new entries: who (`kind name`), what was done to which account,
    /// and the changes. Each change is asserted right after it, so one that
    /// is missing, doubled or not relayed shows.
    async fn gained(&mut self) -> Vec<(String, String, i64, Json)> {
        let sql = format!(
            "SELECT coalesce(json_agg(json_build_array(actor_kind || ' ' || actor, action, \
             object_id::bigint, changes, id, note) ORDER BY id), '[]')::text FROM engine_audit \
             WHERE id > {} AND object_type = 'user'",
            self.last
        );
        let text = query_text(self.app.db(), &sql).await.unwrap();
        let rows: Vec<(String, String, i64, Json, i64, Option<String>)> =
            serde_json::from_str(&text).unwrap();
        self.last = query_i64(self.app.db(), "SELECT max(id) FROM engine_audit")
            .await
            .unwrap();
        for r in &rows {
            self.all.push_str(&format!("{} {:?}\n", r.3, r.5));
        }
        rows.into_iter().map(|r| (r.0, r.1, r.2, r.3)).collect()
    }

    async fn one(&mut self, who: &str, action: &str, id: i64, changes: Json) {
        let want = (who.to_string(), action.to_string(), id, changes);
        assert_eq!(self.gained().await, [want], "{action} by {who}");
    }
}

/// `engine ARGS --site SITE` on the app's databases: its standard output.
fn engine(site: &Path, db: &str, args: &[&str]) -> String {
    let mut c = std::process::Command::new(env!("CARGO_BIN_EXE_engine"));
    if split() {
        c.env("ENGINE_DATABASE_USERS_URL", format!("{db}_users"));
    }
    let out = c
        .args(args)
        .arg("--site")
        .arg(site)
        .env("ENGINE_DATABASE_URL", db)
        .env("USER", "operator")
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{args:?}: {err}");
    String::from_utf8(out.stdout).unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn each_change_of_an_account_is_in_the_log_once() {
    let dir = tempfile::tempdir().unwrap();
    let Some(app) = start(dir.path()).await else {
        return;
    };
    let auth = app.context().auth();
    app.passwords_on().await;
    let admin = app.client();
    let boss = format!("admin {}", admin.login_as(&["super_admin"]).await.email);
    let mut log = Log {
        app: &app,
        last: 0,
        all: String::new(),
    };
    log.gained().await;
    log.all.clear();

    // In the admin: made, renamed, moved, given a role, blocked.
    let new = [
        ("email", "zelda@example.org"),
        ("name", "Zelda Quint"),
        ("roles", "editor"),
        ("password", PASSWORD),
    ];
    post(&admin, "/admin/users/new/", "/admin/users/new/", &new)
        .await
        .assert_status(303);
    let u = auth.user_by_email("zelda@example.org").await.unwrap();
    let id = u.unwrap().id;
    let made = json!({ "active": true, "roles": ["editor"] });
    log.one(&boss, "create", id, made).await;
    let page = format!("/admin/users/{id}/");
    let save = async |field: &str, value: &str| {
        let form = admin.get(&page).await.form_with("email");
        form.set(field, value).submit().await.assert_status(200);
    };
    save("name", "Zelda Marten").await;
    log.one(&boss, "update", id, json!({ "name": "changed" }))
        .await;
    save("email", "marten@example.org").await;
    log.one(&boss, "update", id, json!({ "email": "changed" }))
        .await;
    save("name", "Zelda Marten").await;
    assert_eq!(log.gained().await, [], "nothing changed");
    save("roles", "").await;
    let roles = json!({ "roles": { "from": ["editor"], "to": [] } });
    log.one(&boss, "update", id, roles).await;
    for (from, to) in [(true, false), (false, true)] {
        let v = auth.user(id).await.unwrap().unwrap().version.to_string();
        let mut f = vec![("_version", &*v), ("email", "marten@example.org")];
        f.extend([("name", "Zelda Marten"), ("roles", "")]);
        f.extend(to.then_some(("active", "true")));
        post(&admin, &page, &page, &f).await.assert_status(303);
        let active = json!({ "active": { "from": from, "to": to } });
        log.one(&boss, "update", id, active).await;
    }

    // On their own pages: name, password, second factor, passkeys, codes.
    let me = "app marten@example.org";
    let own = app.client();
    own.login("marten@example.org", PASSWORD).await;
    assert_eq!(log.gained().await, [], "signing in is not in the log");
    let profile = "/account/profile/";
    let fields = [("action", "name"), ("name", "Zelda Quint")];
    post(&own, profile, profile, &fields).await;
    log.one(me, "update", id, json!({ "name": "changed" }))
        .await;
    let secret = totp::new_secret();
    let code = totp::code_at(&secret, totp::current_step()).unwrap();
    let fields = [("action", "totp_on"), ("secret", &*secret), ("code", &code)];
    post(&own, profile, profile, &fields).await;
    log.one(me, "totp_on", id, json!({})).await;
    let fields = [("action", "totp_off"), ("current", PASSWORD)];
    post(&own, profile, profile, &fields).await;
    log.one(me, "totp_off", id, json!({})).await;
    let pass = "another quite long password";
    let fields = [
        ("action", "password"),
        ("current", PASSWORD),
        ("password", pass),
        ("password_again", pass),
    ];
    post(&own, profile, profile, &fields).await;
    log.one(me, "set_password", id, json!({})).await;
    let keys = "/account/passkeys/";
    let user = auth.user(id).await.unwrap().unwrap();
    let opts = auth.passkey_creation_options(&user).await.unwrap();
    let origin = auth.relying_party().unwrap().origin;
    let answer = SoftKey::new().create(&opts, &origin);
    let fields = [
        ("action", "add"),
        ("credential", &*answer),
        ("name", "Zelda's phone"),
    ];
    post(&own, keys, keys, &fields).await.assert_status(303);
    let key = auth.passkeys(id).await.unwrap()[0].id;
    log.one(me, "add_passkey", id, json!({ "passkey": key }))
        .await;
    let codes = post(&own, keys, keys, &[("action", "codes")]).await;
    codes.assert_status(200);
    log.one(me, "new_recovery_codes", id, json!({})).await;
    let n = key.to_string();
    let fields = [("action", "remove"), ("id", &*n)];
    post(&own, keys, keys, &fields).await.assert_status(303);
    log.one(me, "remove_passkey", id, json!({ "passkey": key }))
        .await;
    let link = auth.reset_link(id).await.unwrap();
    let token = link.split_once("token=").unwrap().1;
    auth.reset_password(token, PASSWORD).await.unwrap();
    log.one(me, "reset_password", id, json!({})).await;

    // API tokens, the administrator's own.
    let boss_id = auth.user_by_email(&boss[6..]).await.unwrap().unwrap().id;
    let tokens = "/admin/api-tokens/";
    let fields = [("name", "Zelda's script"), ("scope", "read"), ("days", "9")];
    let shown = post(&admin, tokens, tokens, &fields).await;
    shown.assert_status(201);
    let of = "SELECT max(id) FROM engine_api_tokens";
    let t = query_i64(app.users_db(), of).await.unwrap();
    let made = json!({ "token": t, "scopes": ["read"], "days": 9 });
    log.one(&boss, "create_api_token", boss_id, made).await;
    for left in [1, 0] {
        post(&admin, tokens, &format!("{tokens}{t}/revoke/"), &[]).await;
        assert_eq!(log.gained().await.len(), left, "a token is revoked once");
    }

    // On the command line, and what the export for a SIEM has of it.
    let name = query_text(app.db(), "SELECT current_database()::text");
    let base = std::env::var("ENGINE_TEST_DATABASE_URL").unwrap();
    let db = engine_cli::engine_db::testing::with_database(&base, &name.await.unwrap());
    let site = dir.path().join("site");
    let run = |args: &[&str]| engine(&site, &db, args);
    let cli = "cli operator";
    let email = "cleo@example.org";
    run(&["user", "create", "--email", email, "--name", "Cleo Ash"]);
    let cleo = auth.user_by_email(email).await.unwrap().unwrap().id;
    let made = json!({ "active": true, "roles": [] });
    log.one(cli, "create", cleo, made).await;
    run(&["user", "set", "--email", email, "--role", "editor"]);
    let roles = json!({ "roles": { "from": [], "to": ["editor"] } });
    log.one(cli, "update", cleo, roles).await;
    run(&["user", "set", "--email", email, "--active", "false"]);
    let active = json!({ "active": { "from": true, "to": false } });
    log.one(cli, "update", cleo, active).await;
    run(&["user", "set", "--email", email, "--active", "true"]);
    log.gained().await;
    run(&["user", "totp-off", "--email", email]);
    assert_eq!(log.gained().await, [], "it was not on");
    let args = [
        "api", "token", "create", "--email", email, "--name", "Ash's",
    ];
    let printed = run(&args);
    let t = query_i64(app.users_db(), of).await.unwrap();
    let made = json!({ "token": t, "scopes": ["read"], "days": null });
    log.one(cli, "create_api_token", cleo, made).await;
    run(&["api", "token", "revoke", &t.to_string()]);
    log.one(cli, "revoke_api_token", cleo, json!({ "token": t }))
        .await;
    let out = run(&["audit", "export", "--type", "user", "--format", "json"]);
    let count = "SELECT count(*) FROM engine_audit WHERE object_type = 'user'";
    let count = query_i64(app.db(), count).await.unwrap();
    assert_eq!(out.lines().count() as i64, count);
    for action in [
        "create",
        "update",
        "totp_on",
        "totp_off",
        "set_password",
        "reset_password",
        "add_passkey",
        "remove_passkey",
        "new_recovery_codes",
        "create_api_token",
        "revoke_api_token",
    ] {
        assert!(out.contains(&format!("\"{action}\"")), "{action}");
    }

    // No entry has an address, a name or a secret in it, nor what somebody
    // called a passkey or a token.
    let api = shown.text();
    let api = &api[api.find("wr_").expect("the token, shown once")..][..20];
    for secret in [
        "example.org",
        "Zelda",
        "Cleo",
        "Ash",
        PASSWORD,
        pass,
        &secret,
        &code,
        token,
        api,
        printed.trim(),
    ] {
        assert!(!log.all.contains(secret), "{secret} in\n{}", log.all);
    }
    // Erasing her finds every entry about her.
    let about = format!("object_type = 'user' AND object_id = '{id}'");
    let sql = format!("SELECT count(*) FROM engine_audit WHERE {about}");
    let about = query_i64(app.db(), &sql).await.unwrap();
    let person = auth.person(id).await.unwrap().unwrap();
    let plan = auth.erasure_plan(&[engine_lifecycle::privacy_part::PART], &person);
    let plan = plan.await.unwrap();
    let line = plan.lines.iter().find(|l| l.what.contains("rows about"));
    assert_eq!(line.unwrap().rows, about);
}
