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
    assert_eq!(
        query_i64(users_db, "SELECT count(*) FROM engine_migrations")
            .await
            .unwrap(),
        1,
        "the users database has its own set only"
    );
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

    // The users database alone unreachable.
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
