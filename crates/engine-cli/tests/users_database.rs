//! A site with a users database of its own (`[database] users_url`), end to
//! end with four real logins: `engine migrate` runs each set as its
//! database's owner, `engine migrate --status`, `rollback`, `lint` and
//! `engine doctor` know both, the server's health detail lists both, and
//! readiness needs both.
//!
//! Needs the cms features (`--all-features`) and ENGINE_TEST_DATABASE_URL;
//! skipped otherwise.

#![cfg(all(feature = "publish", feature = "admin"))]

mod common;

use std::path::Path;

use common::*;
use engine_db::Db;
use engine_db::testing::{SplitDb, exec_sql, query_i64};

const PEOPLE: &str = "-- migrate:target users\n\
    CREATE TABLE fixture_people (id bigserial PRIMARY KEY, email text NOT NULL);\n\
    -- migrate:down\nDROP TABLE fixture_people;\n";

/// Until `f`, at most three of the server's looks at its databases
/// (`HEALTH_PROBE_EVERY`, 10 s: a change is seen by the next look, and a
/// look can fall just before it).
fn within(what: &str, mut f: impl FnMut() -> bool) {
    let start = std::time::Instant::now();
    while start.elapsed() < std::time::Duration::from_secs(30) {
        if f() {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    panic!("timed out waiting for {what}");
}

async fn has(db: &Db, table: &str) -> bool {
    query_i64(
        db,
        &format!("SELECT count(*) FROM pg_tables WHERE tablename = '{table}'"),
    )
    .await
    .unwrap()
        == 1
}

/// The tables of `db`.
async fn tables(db: &Db) -> Vec<String> {
    let rows: Vec<(String,)> = engine_db::query(
        "SELECT tablename::text FROM pg_tables WHERE schemaname = 'public' ORDER BY 1",
    )
    .fetch_all(db)
    .await
    .unwrap();
    rows.into_iter().map(|(t,)| t).collect()
}

/// A copy of the cms example with the fixture migration, and the two
/// databases it runs on.
struct Fixture {
    t: SplitDb,
    dir: tempfile::TempDir,
    site: std::path::PathBuf,
}

impl Fixture {
    async fn new(test: &str) -> Option<Fixture> {
        let t = SplitDb::create(test).await?;
        let dir = tempfile::tempdir().unwrap();
        let site = dir.path().join("site");
        copy_dir(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/cms-site"),
            &site,
        );
        std::fs::write(
            site.join("migrations/postgres/0099_fixture_people.sql"),
            PEOPLE,
        )
        .unwrap();
        Some(Fixture { t, dir, site })
    }

    fn users(&self) -> &engine_db::DbConfig {
        self.t.config.users.as_ref().unwrap()
    }

    /// An `engine` command with all four logins set, as `engine migrate`
    /// is run.
    fn run(&self, args: &[&str]) -> String {
        let owners = &self.t.owner_config;
        let mut all = args.to_vec();
        all.extend(["--site", self.site.to_str().unwrap()]);
        engine_env(
            &self.t.config.site.url,
            &all,
            None,
            &[
                ("ENGINE_DATABASE_USERS_URL", &self.users().url),
                ("ENGINE_DATABASE_OWNER_URL", &owners.site.url),
                (
                    "ENGINE_DATABASE_USERS_OWNER_URL",
                    &owners.users.as_ref().unwrap().url,
                ),
            ],
        )
    }

    /// The migrated site served as the two request logins (no owner's).
    fn serve(&self) -> (Server, Browser) {
        self.run(&["migrate"]);
        self.run(&["build"]);
        let (server, port) = serve(
            &self.t.config.site.url,
            &self.site,
            &self.dir.path().join("serve.log"),
            &[("ENGINE_DATABASE_USERS_URL", &self.users().url)],
        );
        (server, Browser::new(port))
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_commands_know_both_databases() {
    let Some(f) = Fixture::new("the_commands_know_both_databases").await else {
        return;
    };
    let t = &f.t;
    // Each set as its database's owner, and the rows granted in each.
    let out = f.run(&["migrate"]);
    assert!(out.contains("applied site/0099_fixture_people"), "{out}");
    let (site_db, users_db) = (&t.pools.site, t.pools.split().unwrap());
    assert!(has(site_db, "engine_audit").await);
    assert!(!has(site_db, "fixture_people").await);
    assert!(has(users_db, "fixture_people").await);
    // The accounts are in the users database, the log in the site's.
    assert!(has(users_db, "engine_users").await && !has(site_db, "engine_users").await);
    assert!(!has(users_db, "engine_audit").await);
    exec_sql(users_db, "INSERT INTO fixture_people (email) VALUES ('x')")
        .await
        .unwrap();
    let out = f.run(&["migrate", "--status"]);
    let line = out.lines().find(|l| l.contains("0099_")).unwrap();
    assert!(
        line.starts_with("applied") && line.contains("users"),
        "{line}"
    );

    // Undone and applied again in the users database, as one history.
    let out = f.run(&["migrate", "rollback"]);
    assert!(
        out.contains("rolled back site/0099_fixture_people"),
        "{out}"
    );
    assert!(!has(users_db, "fixture_people").await);
    f.run(&["migrate"]);

    // The doctor names both databases and both logins.
    let out = f.run(&["doctor"]);
    assert!(out.contains("two databases"), "{out}");
    let (first, second) = out.split_once("\nUsers database\n").expect("its own part");
    for (part, db, var) in [
        (first, &t.config.site, "ENGINE_DATABASE_OWNER_URL"),
        (second, f.users(), "ENGINE_DATABASE_USERS_OWNER_URL"),
    ] {
        let role = engine_db::roles::url_user(&db.url).unwrap();
        assert!(
            part.contains(&format!("request role {role}: rows only")),
            "{part}"
        );
        assert!(part.contains(&format!("migrations use {var}")), "{part}");
    }
    assert!(!out.contains("pw-"), "no password is printed: {out}");
    f.t.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn readiness_needs_both_databases() {
    let Some(f) = Fixture::new("readiness_needs_both_databases").await else {
        return;
    };
    let (server, mut b) = f.serve();
    assert_eq!(b.get("/_engine/ready").status, 200, "{}", server.log());
    // A contract step this binary doesn't know, in the users database only.
    let owner = f.t.owners.users();
    exec_sql(
        owner,
        "INSERT INTO engine_migrations (id, checksum, contract) VALUES ('auth/9999_x', 'x', true)",
    )
    .await
    .unwrap();
    within("readiness to see the users database ahead", || {
        let r = b.get("/_engine/ready");
        r.status == 503 && r.body.contains("ahead")
    });
    exec_sql(
        owner,
        "DELETE FROM engine_migrations WHERE id = 'auth/9999_x'",
    )
    .await
    .unwrap();
    within("readiness again", || b.get("/_engine/ready").status == 200);
    drop(server);
    f.t.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_health_detail_reports_both_databases() {
    let Some(f) = Fixture::new("the_health_detail_reports_both_databases").await else {
        return;
    };
    let (server, mut b) = f.serve();
    let r = b.get("/_engine/health");
    let h: serde_json::Value = serde_json::from_str(&r.body)
        .unwrap_or_else(|e| panic!("{e}: {} {}\n{}", r.status, r.body, server.log()));
    assert_eq!(h["status"], "ok", "{h}");
    assert_eq!(h["database"]["up"], true, "{h}");
    assert_eq!(h["users_database"]["up"], true, "{h}");

    // The users database alone unreachable (new connections; the ones there
    // are ended).
    let name = f.users().connect_options().unwrap();
    let name = name.get_database().unwrap();
    let mut admin =
        engine_db::DbConfig::new(std::env::var(engine_db::testing::TEST_URL_ENV).unwrap());
    admin.max_connections = 1;
    let admin = Db::connect(&admin).await.unwrap();
    let allow = |on: bool| format!("ALTER DATABASE \"{name}\" ALLOW_CONNECTIONS {on}");
    exec_sql(&admin, &allow(false)).await.unwrap();
    within("the health check to see the users database down", || {
        let r = b.get("/_engine/health?check");
        let h: serde_json::Value = serde_json::from_str(&r.body).unwrap();
        r.status == 503 && h["users_database"]["up"] == false && h["database"]["up"] == true
    });
    exec_sql(&admin, &allow(true)).await.unwrap();
    within("it to be back", || {
        b.get("/_engine/health?check").status == 200
    });
    admin.close().await;
    drop(server);
    f.t.cleanup().await;
}

#[test]
fn the_lint_knows_the_target() {
    let dir = tempfile::tempdir().unwrap();
    let lint = |name: &str, sql: &str| {
        let f = dir.path().join(name);
        std::fs::write(&f, sql).unwrap();
        let o = std::process::Command::new(env!("CARGO_BIN_EXE_engine"))
            .args(["migrate", "lint", f.to_str().unwrap()])
            .output()
            .unwrap();
        (
            o.status.success(),
            String::from_utf8_lossy(&o.stdout).to_string() + &String::from_utf8_lossy(&o.stderr),
        )
    };
    let (ok, out) = lint("0001_people.sql", PEOPLE);
    assert!(ok, "{out}");
    // `engine_audit` is made by a site migration embedded in the binary.
    let (ok, out) = lint(
        "0002_across.sql",
        "-- migrate:target users\n\
         CREATE TABLE stars (item bigint REFERENCES engine_audit(id));\n",
    );
    assert!(
        !ok && out.contains("names a table of the site's database"),
        "{out}"
    );
    let (ok, out) = lint("0003_typo.sql", "-- migrate:target user\nSELECT 1;\n");
    assert!(!ok && out.contains("takes site or users"), "{out}");
}

/// Every account table is in the users database only, and the site's login
/// reads none of them: not in its own database, not by opening the other.
/// The site works: an account signs in and what it does is in the site's
/// audit log.
#[tokio::test(flavor = "multi_thread")]
async fn the_site_login_reads_no_account_table() {
    let Some(f) = Fixture::new("the_site_login_reads_no_account_table").await else {
        return;
    };
    let (server, mut b) = f.serve();
    let (site_db, users_db) = (&f.t.pools.site, f.t.pools.split().unwrap());
    // What each has for itself: the runner's tables and the records' cell.
    const BOTH: [&str; 3] = [
        "engine_cell",
        "engine_migration_progress",
        "engine_migrations",
    ];
    let (of_site, of_users) = (tables(site_db).await, tables(users_db).await);
    let shared: Vec<_> = of_users.iter().filter(|t| of_site.contains(t)).collect();
    assert_eq!(shared, BOTH, "{of_users:?}");
    for t in [
        "engine_users",
        "engine_sessions",
        "engine_password_resets",
        "engine_email_verifications",
        "engine_email_signins",
        "engine_passkeys",
        "engine_recovery_codes",
        "engine_setup_links",
        "engine_auth_events",
        "engine_user_roles",
        "engine_role_requests",
        "engine_oidc_identities",
        "engine_saml_attempts",
        "engine_saml_assertions",
        "engine_saml_entities",
        "engine_groups",
        "engine_group_members",
        "engine_group_roles",
        "engine_mapped_roles",
        "engine_scim_users",
        "engine_scim_tokens",
        "engine_organisations",
        "engine_org_members",
        "engine_org_invitations",
        "engine_api_tokens",
        "engine_outbox",
        "engine_user_keys",
    ] {
        assert!(of_users.iter().any(|x| x == t), "{t}: {of_users:?}");
    }
    for t in of_users.iter().filter(|t| !BOTH.contains(&t.as_str())) {
        let read = query_i64(site_db, &format!("SELECT count(*) FROM {t}")).await;
        assert!(read.is_err(), "the site's login read {t}");
    }
    assert!(of_site.iter().any(|t| t == "engine_object_grants"));
    // The site's login at the users database.
    let app = engine_db::roles::url_user(&f.t.config.site.url).unwrap();
    let there = f.users().connect_options().unwrap();
    let mut other = engine_db::DbConfig::new(engine_db::testing::with_login(
        &f.users().url,
        &app,
        &format!("pw-{app}"),
    ));
    other.max_connections = 1;
    let refused = match Db::connect(&other).await {
        Ok(db) => query_i64(&db, "SELECT count(*) FROM engine_users")
            .await
            .is_err(),
        Err(_) => true,
    };
    assert!(refused, "{app} opened {:?}", there.get_database());
    // One cell in both.
    let cell = "SELECT id::text FROM engine_cell";
    assert_eq!(
        engine_db::testing::query_text(site_db, cell).await.unwrap(),
        engine_db::testing::query_text(users_db, cell)
            .await
            .unwrap()
    );

    // An account made by a command is there; a change to the sign-in rules
    // is audited in the site's database.
    f.run(&[
        "user",
        "create",
        "--email",
        "ann@example.org",
        "--role",
        "admin",
    ]);
    assert!(f.run(&["user", "list"]).contains("ann@example.org"));
    f.run(&["user", "passwords", "on", "--accept-risk"]);
    assert_eq!(
        query_i64(
            site_db,
            "SELECT count(*) FROM engine_audit WHERE object_type = 'auth_policy'"
        )
        .await
        .unwrap(),
        1
    );
    let waiting = query_i64(users_db, "SELECT count(*) FROM engine_outbox").await;
    assert_eq!(waiting.unwrap(), 0);
    assert_eq!(b.get("/_engine/ready").status, 200, "{}", server.log());
    drop(server);
    f.t.cleanup().await;
}

/// Only the users database is unreachable: published pages and pages
/// rendered per request serve, whoever signs in or is signed in gets a 503
/// that says to try again (never "wrong password", never signed out), the
/// JSON API too, and the node stays ready and recovers by itself.
#[tokio::test(flavor = "multi_thread")]
async fn without_the_users_database_pages_serve_and_sign_in_refuses() {
    let Some(f) = Fixture::new("without_the_users_database").await else {
        return;
    };
    f.run(&["migrate"]);
    f.run(&["content", "seed"]);
    let (server, mut b) = f.serve();
    for (email, role) in [("ed@example.org", "editor"), ("al@example.org", "editor")] {
        let create = ["user", "create", "--email", email, "--role", role];
        f.run(&create);
    }
    let id = query_i64(f.t.pools.users(), "SELECT max(id) FROM engine_users");
    let token = engine_api::TokenStore::new(f.t.pools.users().clone())
        .create(
            id.await.unwrap(),
            "outage",
            &[engine_api::tokens::Scope::parse("write").unwrap()],
            None,
            &engine_lifecycle::Actor::system("test"),
        )
        .await
        .unwrap()
        .secret;
    // `sign_in` makes its setup link with one database in the environment:
    // a session is enough here.
    let session = engine_auth::secret::token();
    engine_db::query(
        "INSERT INTO engine_sessions
             (token_hash, user_id, csrf_token, stage, proved, created_at, last_seen_at, expires_at)
         SELECT $1, min(id), 'x', 'full', true, now(), now(), now() + interval '1 day' FROM engine_users",
    )
    .bind(engine_auth::secret::hash_token(&session))
    .execute(f.t.pools.users())
    .await
    .unwrap();
    let cookie = format!("__Host-hammerwright_session={session}");
    let bearer = format!("Bearer {token}");
    let api = "/api/v1/content/article/?status=all";
    let mut signed = |path: &str, h: &str, v: &str| b.request("GET", path, None, &[(h, v)]);
    let r = signed("/admin/", "Cookie", &cookie);
    assert_eq!(r.status, 200, "to {}: {}", r.location(), server.log());
    assert_eq!(signed(api, "Authorization", &bearer).status, 200);

    let name = f.users().connect_options().unwrap();
    let name = name.get_database().unwrap().to_string();
    let mut admin =
        engine_db::DbConfig::new(std::env::var(engine_db::testing::TEST_URL_ENV).unwrap());
    admin.max_connections = 1;
    let admin = Db::connect(&admin).await.unwrap();
    let allow = |on: bool| format!("ALTER DATABASE \"{name}\" ALLOW_CONNECTIONS {on}");
    exec_sql(&admin, &allow(false)).await.unwrap();
    let end = format!(
        "SELECT count(pg_terminate_backend(pid)) FROM pg_stat_activity WHERE datname = '{name}'"
    );
    query_i64(&admin, &end).await.unwrap();

    for path in ["/", "/articles/", "/search/?q=iron"] {
        assert_eq!(signed(path, "Accept", "*/*").status, 200, "{path}");
        // Signed in or not: the page is the visitor's either way.
        assert_eq!(signed(path, "Cookie", &cookie).status, 200, "{path}");
    }
    let r = signed("/admin/", "Cookie", &cookie);
    assert_eq!(r.status, 503, "{}", r.body);
    assert!(r.header("retry-after").is_some());
    let r = signed(api, "Authorization", &bearer);
    assert_eq!(r.status, 503, "{}", r.body);
    let mut v = Browser::new(b.port);
    let page = v.get("/account/login/");
    assert!(matches!(page.status, 200 | 503), "{}", page.status);
    if page.status == 200 {
        let form = [
            ("_csrf", &*hidden(&page.body, "_csrf")),
            ("purpose", "login"),
        ];
        let r = v.post("/account/passkey/options/", &form);
        assert_eq!(r.status, 503, "{}", r.body);
        assert!(r.body.contains("Signing in is not available"), "{}", r.body);
    }
    assert_eq!(b.get("/_engine/alive").status, 200);

    exec_sql(&admin, &allow(true)).await.unwrap();
    within("signing in again", || {
        b.request("GET", "/admin/", None, &[("Cookie", &cookie)])
            .status
            == 200
    });
    admin.close().await;
    drop(server);
    f.t.cleanup().await;
}
