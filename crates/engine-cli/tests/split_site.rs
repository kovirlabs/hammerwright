//! Moving an existing site's accounts to a users database (`engine db`;
//! DECISIONS.md, "Moving a site's accounts"), with four real logins: who
//! was signed in stays signed in, a passkey and an API token still work,
//! account changes pause on every node and published pages don't, a kill in
//! each phase leaves a site that works and a command that can run again,
//! and the way back.
//!
//! Needs the cms features with fault injection (`--all-features`) and
//! ENGINE_TEST_DATABASE_URL; skipped otherwise.

#![cfg(all(
    feature = "publish",
    feature = "admin",
    feature = "api",
    feature = "fault-injection"
))]

mod common;

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

use common::*;
use engine_db::testing::{SplitDb, exec_sql, query_i64, query_text};

const ANN: &str = "ann@example.org";
const CONTENT: &str = "/api/v1/content/article/?status=all";

struct Fixture {
    t: SplitDb,
    dir: tempfile::TempDir,
    site: PathBuf,
    token: String,
}

impl Fixture {
    /// The cms example on one database, migrated and built, with an editor
    /// and their API token.
    async fn new(test: &str) -> Option<Fixture> {
        if engine_db::testing::split() {
            eprintln!("skipping {test}: it makes its own two databases");
            return None;
        }
        let t = SplitDb::create(test).await?;
        let dir = tempfile::tempdir().unwrap();
        let site = dir.path().join("site");
        copy_dir(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/cms-site"),
            &site,
        );
        let mut f = Fixture {
            t,
            dir,
            site,
            token: String::new(),
        };
        f.one(&["migrate"]);
        f.one(&["build"]);
        f.one(&["user", "create", "--email", ANN, "--role", "editor"]);
        let id = query_i64(&f.t.pools.site, "SELECT id FROM engine_users").await;
        f.token = engine_api::TokenStore::new(f.t.pools.site.clone())
            .create(
                id.unwrap(),
                "split",
                &[engine_api::tokens::Scope::parse("write").unwrap()],
                None,
            )
            .await
            .unwrap()
            .secret;
        Some(f)
    }

    fn url(&self) -> &str {
        &self.t.config.site.url
    }

    fn owner(&self) -> (&'static str, &str) {
        ("ENGINE_DATABASE_OWNER_URL", &self.t.owner_config.site.url)
    }

    fn users(&self) -> [(&'static str, &str); 2] {
        [
            (
                "ENGINE_DATABASE_USERS_URL",
                &self.t.config.users.as_ref().unwrap().url,
            ),
            (
                "ENGINE_DATABASE_USERS_OWNER_URL",
                &self.t.owner_config.users.as_ref().unwrap().url,
            ),
        ]
    }

    fn args<'a>(&'a self, args: &[&'a str]) -> Vec<&'a str> {
        let mut all = args.to_vec();
        all.extend(["--site", self.site.to_str().unwrap()]);
        all
    }

    /// `engine` on the site's own database only.
    fn one(&self, args: &[&str]) -> String {
        engine_env(self.url(), &self.args(args), None, &[self.owner()])
    }

    /// `engine` with both databases set.
    fn two(&self, args: &[&str]) -> String {
        let [a, b] = self.users();
        engine_env(self.url(), &self.args(args), None, &[self.owner(), a, b])
    }

    /// The output of a command that must fail.
    fn refused(&self, args: &[&str], both: bool) -> String {
        let mut c = Command::new(ENGINE);
        c.args(self.args(args))
            .env("ENGINE_DATABASE_URL", self.url())
            .env("ENGINE_SECRET_KEY", SITE_KEY)
            .envs([self.owner()]);
        if both {
            c.envs(self.users());
        }
        let out = c.output().unwrap();
        assert!(!out.status.success(), "engine {args:?} did not fail");
        String::from_utf8_lossy(&out.stderr).into_owned()
    }

    fn serve(&self, name: &str, both: bool) -> (Server, u16) {
        let log = self.dir.path().join(format!("{name}.log"));
        let env = if both {
            self.users()[..1].to_vec()
        } else {
            vec![]
        };
        serve(self.url(), &self.site, &log, &env)
    }

    /// `engine db split` stopped in `phase`, still running.
    fn paused_at(&self, phase: &str) -> Paused {
        let mut child = Command::new(ENGINE)
            .args(self.args(&["db", "split"]))
            .env("ENGINE_DATABASE_URL", self.url())
            .env("ENGINE_DATABASE_MAX_CONNECTIONS", "3")
            .env("ENGINE_SECRET_KEY", SITE_KEY)
            .env("ENGINE_TEST_SPLIT_PAUSE", phase)
            .envs([self.owner()])
            .envs(self.users())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let out = child.stdout.take().unwrap();
        let paused = Paused(child);
        let mut seen = String::new();
        for line in BufReader::new(out).lines() {
            let line = line.unwrap();
            if line == format!("paused at {phase}") {
                return paused;
            }
            seen.push_str(&line);
            seen.push('\n');
        }
        panic!("engine db split ended before {phase}:\n{seen}");
    }

    fn token_works(&self, port: u16) -> Resp {
        let bearer = format!("Bearer {}", self.token);
        Browser::new(port).request("GET", CONTENT, None, &[("Authorization", &bearer)])
    }
}

/// A command stopped in one phase; killed (SIGKILL) when dropped.
struct Paused(Child);

impl Drop for Paused {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Wait until account writes are taken again after a killed command: the
/// server ends its transaction when it finds the connection closed.
async fn released(site_db: &engine_db::Db) {
    let start = std::time::Instant::now();
    let write = "UPDATE engine_sessions SET last_seen_at = last_seen_at";
    while let Err(e) = exec_sql(site_db, write).await {
        assert!(e.to_string().contains("being moved"), "{e:#}");
        assert!(start.elapsed().as_secs() < 30, "still held");
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
}

async fn count(db: &engine_db::Db, table: &str) -> i64 {
    query_i64(db, &format!("SELECT count(*) FROM {table}"))
        .await
        .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_signed_in_user_a_passkey_and_a_token_survive_the_split() {
    let Some(f) = Fixture::new("a_signed_in_user_survives").await else {
        return;
    };
    let (site_db, users_db) = (&f.t.pools.site, f.t.pools.split().unwrap());
    let (old_node, old) = f.serve("old", false);
    let mut ann = Browser::new(old);
    assert_eq!(ann.sign_in(ANN).status, 303, "{}", old_node.log());
    assert_eq!(ann.get("/admin/").status, 200);
    assert_eq!(f.token_works(old).status, 200);
    // Ids already handed out and given up are not handed out again.
    exec_sql(
        site_db,
        "SELECT nextval('engine_users_id_seq') FROM generate_series(1, 40)",
    )
    .await
    .unwrap();
    let handle = "SELECT string_agg(encode(passkey_handle, 'hex'), ',') FROM engine_users";
    let before = query_text(site_db, handle).await.unwrap();

    let out = f.one(&["doctor"]);
    assert!(out.contains("`engine db split`"), "{out}");
    // Two databases configured, accounts not moved: refused, not empty.
    let out = f.refused(&["user", "list"], true);
    assert!(out.contains("engine db split"), "{out}");
    // The dry run counts, and changes nothing.
    let out = f.two(&["db", "split", "--dry-run"]);
    assert!(
        out.contains("engine_users") && out.contains("nothing was changed"),
        "{out}"
    );
    let made = "SELECT count(*) FROM pg_tables WHERE schemaname = 'public'";
    assert_eq!(query_i64(users_db, made).await.unwrap(), 0);

    let out = f.two(&["db", "split"]);
    assert!(
        out.contains("The accounts are in the users database."),
        "{out}"
    );
    assert_eq!(count(users_db, "engine_users").await, 1);
    assert_eq!(query_text(users_db, handle).await.unwrap(), before);
    // The old tables are closed to the site's login, by either name.
    for t in ["engine_users", "engine_accounts_before_split.engine_users"] {
        let read = query_i64(site_db, &format!("SELECT count(*) FROM {t}")).await;
        assert!(read.is_err(), "the site's login read {t}");
    }
    // A node not restarted yet says so; what is published goes on.
    let r = ann.get("/admin/");
    assert_eq!(r.status, 503, "{}", r.body);
    assert_eq!(f.token_works(old).status, 503);
    assert_eq!(Browser::new(old).get("/").status, 200);
    let out = f.two(&["doctor"]);
    assert!(out.contains("engine db drop-old-accounts"), "{out}");
    let out = f.refused(&["migrate"], false);
    assert!(out.contains("ENGINE_DATABASE_USERS_URL"), "{out}");
    // It can't start again without the new setting.
    let out = f.refused(&["serve", "--port", &free_port().to_string()], false);
    assert!(out.contains("ENGINE_DATABASE_USERS_URL"), "{out}");
    drop(old_node);

    let (node, port) = f.serve("new", true);
    ann.port = port;
    assert_eq!(
        ann.get("/admin/").status,
        200,
        "still signed in: {}",
        node.log()
    );
    assert_eq!(f.token_works(port).status, 200, "{}", node.log());
    let (r, _) = Browser::new(port).sign_in_with_key_of(old, ANN);
    assert_eq!(r.status, 303, "the passkey: {} {}", r.body, node.log());
    f.two(&[
        "user",
        "create",
        "--email",
        "bo@example.org",
        "--role",
        "editor",
    ]);
    let id = query_i64(
        users_db,
        "SELECT id FROM engine_users WHERE email = 'bo@example.org'",
    );
    assert!(id.await.unwrap() > 41);

    // Again: nothing to do, and nothing lost.
    let out = f.two(&["db", "split"]);
    assert!(out.contains("moved already"), "{out}");
    assert_eq!(count(users_db, "engine_users").await, 2);

    // The way back, which loses Bo, and forward again.
    let out = f.refused(&["db", "unsplit"], true);
    assert!(out.contains("loses every account change"), "{out}");
    drop(node);
    f.one(&["db", "unsplit", "--yes"]);
    f.one(&["migrate"]);
    let out = f.one(&["user", "list"]);
    assert!(
        out.contains(ANN) && !out.contains("bo@example.org"),
        "{out}"
    );
    let (node, port) = f.serve("back", false);
    ann.port = port;
    assert_eq!(ann.get("/admin/").status, 200, "{}", node.log());
    drop(node);
    let out = f.refused(&["db", "split"], true);
    assert!(out.contains("--replace"), "{out}");
    f.two(&["db", "split", "--replace"]);
    assert_eq!(count(users_db, "engine_users").await, 1);

    let out = f.refused(&["db", "drop-old-accounts"], true);
    assert!(out.contains("--yes"), "{out}");
    f.two(&["db", "drop-old-accounts", "--yes"]);
    let out = f.refused(&["db", "unsplit", "--yes"], true);
    assert!(out.contains("no old account tables"), "{out}");
    assert!(f.two(&["user", "list"]).contains(ANN));
    // Migrations know the site as any other with two databases.
    assert!(f.two(&["migrate"]).contains("up to date"));
    f.t.cleanup().await;
}

/// While the accounts are copied, no node changes one: sign-in answers 503
/// and says why, who is signed in goes on, and published pages serve.
#[tokio::test(flavor = "multi_thread")]
async fn account_changes_pause_on_every_node_during_the_copy() {
    let Some(f) = Fixture::new("account_changes_pause").await else {
        return;
    };
    let site_db = &f.t.pools.site;
    let (a, port_a) = f.serve("a", false);
    let (_b, port_b) = f.serve("b", false);
    let mut ann = Browser::new(port_a);
    assert_eq!(ann.sign_in(ANN).status, 303, "{}", a.log());
    let sessions = count(site_db, "engine_sessions").await;

    let paused = f.paused_at("copying");
    // Old enough that reading it notes when it was last seen.
    let mut tx = f.t.owners.site.begin().await.unwrap();
    engine_db::query("SET LOCAL lock_timeout = '1s'")
        .execute(&mut tx)
        .await
        .unwrap();
    let e = engine_db::query("UPDATE engine_sessions SET last_seen_at = now() - interval '5 min'")
        .execute(&mut tx)
        .await
        .unwrap_err();
    assert!(e.to_string().contains("being moved"), "{e}");
    drop(tx);
    for port in [port_a, port_b] {
        assert_eq!(Browser::new(port).get("/").status, 200);
        let mut b = Browser::new(port);
        let page = b.get("/account/login/");
        assert_eq!(page.status, 200, "{}", page.body);
        let r = b.post(
            "/account/passkey/options/",
            &[
                ("_csrf", &hidden(&page.body, "_csrf")),
                ("purpose", "login"),
            ],
        );
        assert_eq!(r.status, 503, "{}", r.body);
        assert!(r.body.contains("accounts are moved"), "{}", r.body);
        assert!(r.header("retry-after").is_some());
        ann.port = port;
        assert_eq!(ann.get("/admin/").status, 200);
        assert_eq!(f.token_works(port).status, 200);
    }
    assert_eq!(count(site_db, "engine_sessions").await, sessions);
    // The command dies: signing in works again, with nothing to clean up.
    drop(paused);
    // (as soon as the server notices that its client is gone).
    released(site_db).await;
    ann.jar.clear();
    ann.port = port_a;
    assert_eq!(ann.sign_in(ANN).status, 303, "{}", a.log());
    f.t.cleanup().await;
}

/// A session last seen over a minute ago is noted as seen on the next
/// request; that write is refused during the copy and must not sign out.
#[tokio::test(flavor = "multi_thread")]
async fn an_old_session_is_read_during_the_copy() {
    let Some(f) = Fixture::new("an_old_session_is_read").await else {
        return;
    };
    let (a, port) = f.serve("a", false);
    let mut ann = Browser::new(port);
    assert_eq!(ann.sign_in(ANN).status, 303, "{}", a.log());
    exec_sql(
        &f.t.pools.site,
        "UPDATE engine_sessions SET last_seen_at = now() - interval '5 minutes'",
    )
    .await
    .unwrap();
    let _paused = f.paused_at("held");
    assert_eq!(ann.get("/admin/").status, 200, "{}", a.log());
    drop(_paused);
    f.t.cleanup().await;
}

/// Killed in each phase, the site works as before (or is switched, after
/// the switch's commit), and running the command again finishes the move
/// with every change made in between.
#[tokio::test(flavor = "multi_thread")]
async fn a_kill_in_each_phase_loses_nothing() {
    let Some(f) = Fixture::new("a_kill_in_each_phase").await else {
        return;
    };
    let (site_db, users_db) = (&f.t.pools.site, f.t.pools.split().unwrap());
    let phases = ["preparing", "held", "copying", "verifying", "switching"];
    for (i, phase) in phases.iter().enumerate() {
        drop(f.paused_at(phase));
        // The server ends the dead command's transaction when it notices.
        let email = format!("after-{phase}@example.org");
        let insert =
            format!("INSERT INTO engine_users (email, password_hash) VALUES ('{email}', 'none')");
        let start = std::time::Instant::now();
        while let Err(e) = exec_sql(site_db, &insert).await {
            assert!(e.to_string().contains("being moved"), "{phase}: {e:#}");
            assert!(start.elapsed().as_secs() < 30, "{phase}: still held");
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert_eq!(count(site_db, "engine_users").await, i as i64 + 2);
    }
    drop(f.paused_at("switched"));
    assert!(
        query_i64(site_db, "SELECT count(*) FROM engine_users")
            .await
            .is_err()
    );
    let everyone = phases.len() as i64 + 1;
    assert_eq!(count(users_db, "engine_users").await, everyone);
    let out = f.two(&["db", "split"]);
    assert!(out.contains("moved already"), "{out}");
    let marks = "SELECT count(*) FROM pg_tables WHERE tablename = 'engine_accounts_copy'";
    assert_eq!(query_i64(users_db, marks).await.unwrap(), 0);
    assert_eq!(count(users_db, "engine_users").await, everyone);
    f.t.cleanup().await;
}

/// What can't be moved as it is stops the command before it changes
/// anything.
#[tokio::test(flavor = "multi_thread")]
async fn a_foreign_key_across_and_a_column_of_the_sites_own_are_refused() {
    let Some(f) = Fixture::new("a_foreign_key_across").await else {
        return;
    };
    let owner = &f.t.owners.site;
    exec_sql(
        owner,
        "CREATE TABLE notes (author bigint REFERENCES engine_users(id))",
    )
    .await
    .unwrap();
    let out = f.refused(&["db", "split"], true);
    assert!(out.contains("notes -> engine_users"), "{out}");
    exec_sql(owner, "DROP TABLE notes").await.unwrap();
    exec_sql(owner, "ALTER TABLE engine_users ADD COLUMN shoe_size int")
        .await
        .unwrap();
    let out = f.refused(&["db", "split"], true);
    assert!(out.contains("shoe_size"), "{out}");
    assert_eq!(count(&f.t.pools.site, "engine_users").await, 1);
    f.t.cleanup().await;
}
