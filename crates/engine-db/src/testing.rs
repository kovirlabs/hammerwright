//! Throwaway databases for tests.
//!
//! Tests that need a database call [`TestDb::create`]. When
//! `ENGINE_TEST_DATABASE_URL` is unset it returns `None` and the test should
//! return early (it is skipped, not failed), so `cargo test` stays green on a
//! machine without a database. Each call creates a fresh database next to
//! the one in the URL (a `postgres://` URL); [`TestDb::cleanup`] drops it.
//!
//! ```sh
//! scripts/test-postgres.sh
//! ```
//!
//! # Sharing one server
//!
//! Databases and roles are server-wide, so two test runs on one host (two
//! checkouts, or a factory job next to a developer's run) share their
//! names' space. Every name a test makes on the server therefore starts
//! with [`server_name`]'s `wrought_test_<pid>_`: the process id of the test
//! binary, unique on the host while it runs. Request roles are
//! `<database>_app`; tests that make whole sites (`crates/engine-db/tests`)
//! name them `wrought_test_<pid>_<what>`, so their `_owner` and `_app` roles
//! carry the pid too.
//!
//! A crashed run leaves its databases and roles behind. The first
//! [`TestDb::create`] of each test binary drops the `wrought_test_<pid>_*`
//! databases and roles whose `<pid>` no longer runs on this host (Linux:
//! `/proc/<pid>`), and leaves every other name alone: a run that is still
//! going keeps its own. Runs sharing a server must share a process-id
//! namespace (one host, not containers with their own) for this to hold.
//!
//! # Connection budget
//!
//! `cargo test` runs one test binary at a time, its tests on one thread
//! per CPU. At most [`MAX_CONCURRENT`] test databases exist at a time per
//! test binary (each holds a permit until it is cleaned up or dropped). A
//! database costs at most [`POOL_SIZE`] connections for the test's pool,
//! [`POOL_SIZE`] more for a request-role pool, and an `engine` child
//! process the test starts (`ENGINE_DATABASE_MAX_CONNECTIONS` 3 or 4 in
//! `crates/engine-cli/tests/common`, plus a short-lived admin connection):
//! about 6 × (3 + 3 + 4 + 1) = 66 per run, under 70 with the sweep's one
//! connection. Two runs at once need about 140, three about 210, so the
//! test server's `max_connections` of 300 (`deploy/compose.postgres.yml`,
//! less 3 reserved for superusers) holds three full runs with room for
//! `scripts/check-*` alongside. A stock server's 100 holds one run.
//! Override the cap with `ENGINE_TEST_DB_CONCURRENCY` (lower it when the
//! server is shared with more runs, or smaller).

use std::sync::atomic::{AtomicU32, Ordering};

use tokio::sync::{Semaphore, SemaphorePermit};

use anyhow::Result;

use crate::{Db, DbConfig};

pub const TEST_URL_ENV: &str = "ENGINE_TEST_DATABASE_URL";

/// Default cap on concurrent test databases per process.
pub const MAX_CONCURRENT: usize = 6;

/// Connections per test pool.
pub const POOL_SIZE: u32 = 3;

static PERMITS: Semaphore = Semaphore::const_new(0);
static INIT: std::sync::Once = std::sync::Once::new();

fn permits() -> &'static Semaphore {
    INIT.call_once(|| {
        let n = std::env::var("ENGINE_TEST_DB_CONCURRENCY")
            .ok()
            .and_then(|v| v.parse::<usize>().ok())
            .filter(|n| *n > 0)
            .unwrap_or(MAX_CONCURRENT);
        PERMITS.add_permits(n);
    });
    &PERMITS
}

/// Set (to anything but `0`), every [`TestDb`] has a users database beside
/// it, so the same tests run against either kind of site.
pub const SPLIT_ENV: &str = "ENGINE_TEST_USERS_DATABASE";

/// Whether [`SPLIT_ENV`] asks for two databases.
pub fn split() -> bool {
    std::env::var(SPLIT_ENV).is_ok_and(|v| !v.is_empty() && v != "0")
}

pub struct TestDb {
    pub url: String,
    pub db: Db,
    /// The users database's URL and pool, under [`SPLIT_ENV`].
    pub users: Option<(String, Db)>,
    admin_url: String,
    name: String,
    /// The request role [`TestDb::request_role`] made, dropped with the
    /// database.
    app_role: Option<String>,
    _permit: SemaphorePermit<'static>,
}

/// `url` with its database name replaced.
pub fn with_database(url: &str, name: &str) -> String {
    let (scheme, rest) = url.split_once("://").unwrap_or(("postgres", url));
    let (before_query, query) = match rest.split_once('?') {
        Some((a, q)) => (a, Some(q)),
        None => (rest, None),
    };
    let host = before_query.split('/').next().unwrap_or(before_query);
    let mut out = format!("{scheme}://{host}/{name}");
    if let Some(q) = query {
        out.push('?');
        out.push_str(q);
    }
    out
}

impl TestDb {
    /// A fresh, empty database, or `None` (after printing why) when no test
    /// database is configured.
    pub async fn create(test: &str) -> Option<TestDb> {
        let Ok(admin_url) = std::env::var(TEST_URL_ENV) else {
            eprintln!("skipping {test}: set {TEST_URL_ENV} to run tests that need PostgreSQL");
            return None;
        };
        let permit = permits().acquire().await.expect("test database semaphore");
        static N: AtomicU32 = AtomicU32::new(0);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.subsec_nanos())
            .unwrap_or(0);
        let name = server_name(&format!("{}_{nanos}", N.fetch_add(1, Ordering::SeqCst)));
        let admin = Db::connect(&small(admin_url.clone(), 1))
            .await
            .unwrap_or_else(|e| panic!("{TEST_URL_ENV} is set but unusable: {e:#}"));
        SWEPT.get_or_init(|| sweep_stale(&admin)).await;
        exec(&admin, &format!("CREATE DATABASE {name}"))
            .await
            .expect("creating test database");
        let url = with_database(&admin_url, &name);
        let db = Db::connect(&small(url.clone(), POOL_SIZE))
            .await
            .expect("connecting to test database");
        let users = if split() {
            let name = crate::roles::users_database(&name);
            exec(&admin, &format!("CREATE DATABASE {name}"))
                .await
                .expect("creating the test users database");
            let url = with_database(&admin_url, &name);
            let mut cfg = small(url.clone(), POOL_SIZE);
            cfg.target = crate::migrate::Target::Users;
            let db = Db::connect(&cfg)
                .await
                .expect("connecting to the test users database");
            Some((url, db))
        } else {
            None
        };
        admin.close().await;
        Some(TestDb {
            url,
            db,
            users,
            admin_url,
            name,
            app_role: None,
            _permit: permit,
        })
    }

    /// Both pools, as the engine holds them.
    pub fn pools(&self) -> crate::Pools {
        match &self.users {
            Some((_, users)) => crate::Pools::two(self.db.clone(), users.clone()),
            None => crate::Pools::one(self.db.clone()),
        }
    }

    /// The pool accounts are in.
    pub fn users(&self) -> &Db {
        self.users.as_ref().map_or(&self.db, |(_, db)| db)
    }

    /// Apply each migration in its database.
    pub async fn migrate(&self, all: &[crate::Migration]) -> Result<Vec<String>> {
        self.pools().apply(all).await
    }

    /// Pools connected as a request role of the databases, like a site's
    /// `<site>_app` (`crate::roles`): rows only, `NOSUPERUSER
    /// NOBYPASSRLS`, so row-level security filters it (the test URL's login
    /// usually is a superuser, which it never filters). Grants cover the
    /// tables there now and those `self.db` makes later.
    pub async fn request_pools(&mut self) -> Result<crate::Pools> {
        let role = format!("{}_app", self.name);
        let password = format!("pw-{}", self.name);
        let admin = Db::connect(&small(self.admin_url.clone(), 1)).await?;
        exec(
            &admin,
            &format!(
                "CREATE ROLE {role} LOGIN PASSWORD '{password}' NOSUPERUSER NOCREATEDB \
                 NOCREATEROLE NOBYPASSRLS"
            ),
        )
        .await?;
        admin.close().await;
        self.app_role = Some(role.clone());
        for db in self.pools().each() {
            for st in crate::roles::grant_statements(&role)? {
                exec(db, &st).await?;
            }
        }
        let connect = async |url: &str| {
            let url = with_login(url, &role, &password);
            Db::connect(&small(url, POOL_SIZE)).await
        };
        let site = connect(&self.url).await?;
        Ok(match &self.users {
            Some((url, _)) => crate::Pools::two(site, connect(url).await?),
            None => crate::Pools::one(site),
        })
    }

    /// The site's pool of [`TestDb::request_pools`].
    pub async fn request_role(&mut self) -> Result<Db> {
        Ok(self.request_pools().await?.site)
    }

    /// Drop the database.
    pub async fn cleanup(self) {
        self.pools().close().await;
        if let Ok(admin) = Db::connect(&small(self.admin_url.clone(), 1)).await {
            for name in [self.name.clone(), crate::roles::users_database(&self.name)] {
                let _ = exec(
                    &admin,
                    &format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)"),
                )
                .await;
            }
            if let Some(r) = &self.app_role {
                let _ = exec(&admin, &format!("DROP ROLE IF EXISTS {r}")).await;
            }
            admin.close().await;
        }
    }
}

impl TestDb {
    /// [`TestDb::cleanup`] from a `Drop` (no `.await` there): the pool is
    /// let go and the database dropped `WITH (FORCE)` over one short
    /// connection of its own, on a thread with its own runtime, so it works
    /// whatever runtime (if any) the caller is on. Waits until it is done.
    pub fn cleanup_blocking(self) {
        let TestDb {
            db,
            users,
            admin_url,
            name,
            app_role,
            _permit,
            ..
        } = self;
        drop((db, users));
        let _ = std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .ok()?;
            rt.block_on(async {
                let admin = Db::connect(&small(admin_url, 1)).await.ok()?;
                for name in [name.clone(), crate::roles::users_database(&name)] {
                    let _ = exec(
                        &admin,
                        &format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)"),
                    )
                    .await;
                }
                if let Some(r) = app_role {
                    let _ = exec(&admin, &format!("DROP ROLE IF EXISTS {r}")).await;
                }
                admin.close().await;
                Some(())
            })
        })
        .join();
        drop(_permit);
    }
}

/// Two databases set up like a production site's (`crate::roles::setup`):
/// the site's and its users database, each with its owner and its request
/// role, and pools opened as those real logins.
///
/// It takes one permit of the connection budget: two pools of 1 as the
/// owners and two of [`POOL_SIZE`] as the request roles.
pub struct SplitDb {
    /// The request roles' logins, as the engine would be configured.
    pub config: crate::Databases,
    /// The owners' logins, for migrations.
    pub owner_config: crate::Databases,
    /// Pools of the request roles.
    pub pools: crate::Pools,
    /// Pools of the owners.
    pub owners: crate::Pools,
    admin_url: String,
    /// Databases, then roles, to drop.
    databases: Vec<String>,
    roles: Vec<String>,
    _permit: SemaphorePermit<'static>,
}

impl SplitDb {
    /// Two fresh, empty databases, or `None` (after printing why) when no
    /// test database is configured.
    pub async fn create(test: &str) -> Option<SplitDb> {
        let Ok(admin_url) = std::env::var(TEST_URL_ENV) else {
            eprintln!("skipping {test}: set {TEST_URL_ENV} to run tests that need PostgreSQL");
            return None;
        };
        let permit = permits().acquire().await.expect("test database semaphore");
        static N: AtomicU32 = AtomicU32::new(0);
        let name = server_name(&format!("split{}", N.fetch_add(1, Ordering::SeqCst)));
        let admin = Db::connect(&small(admin_url.clone(), 1))
            .await
            .unwrap_or_else(|e| panic!("{TEST_URL_ENV} is set but unusable: {e:#}"));
        SWEPT.get_or_init(|| sweep_stale(&admin)).await;
        let both = crate::roles::setup(&name).expect("a usable name");
        let mut urls = Vec::new();
        for s in &both {
            for st in &s.cluster {
                exec(&admin, st).await.expect("making the test databases");
            }
            let url = with_database(&admin_url, &s.database);
            let inside = Db::connect(&small(url.clone(), 1))
                .await
                .expect("connecting to the new database");
            for st in &s.in_database {
                exec(&inside, st).await.expect("setting up the schema");
            }
            inside.close().await;
            for role in [&s.owner, &s.app] {
                exec(
                    &admin,
                    &format!("ALTER ROLE \"{role}\" PASSWORD 'pw-{role}'"),
                )
                .await
                .expect("setting a test password");
            }
            urls.push((
                with_login(&url, &s.owner, &format!("pw-{}", s.owner)),
                with_login(&url, &s.app, &format!("pw-{}", s.app)),
            ));
        }
        admin.close().await;
        let config = |site: &str, users: &str, n: u32| {
            let mut u = small(users.to_string(), n);
            u.target = crate::migrate::Target::Users;
            crate::Databases {
                site: small(site.to_string(), n),
                users: Some(u),
            }
        };
        let owner_config = config(&urls[0].0, &urls[1].0, 1);
        let config = config(&urls[0].1, &urls[1].1, POOL_SIZE);
        Some(SplitDb {
            pools: crate::Pools::connect(&config)
                .await
                .expect("connecting as the request roles"),
            owners: crate::Pools::connect(&owner_config)
                .await
                .expect("connecting as the owners"),
            config,
            owner_config,
            admin_url,
            databases: both.iter().map(|s| s.database.clone()).collect(),
            roles: both
                .iter()
                .flat_map(|s| [s.app.clone(), s.owner.clone()])
                .collect(),
            _permit: permit,
        })
    }

    /// What `engine migrate` does: apply each set as its database's owner,
    /// then give each request role its rows. Returns the ids applied.
    pub async fn migrate(&self, all: &[crate::Migration]) -> Result<Vec<String>> {
        let ran = self.owners.apply(all).await?;
        for (owner, app) in self.owners.each().zip(self.config.each()) {
            let role = crate::roles::url_user(&app.url).expect("a login in the URL");
            crate::roles::grant(owner, &role).await?;
        }
        Ok(ran)
    }

    /// Drop both databases and their four roles.
    pub async fn cleanup(self) {
        self.pools.close().await;
        self.owners.close().await;
        if let Ok(admin) = Db::connect(&small(self.admin_url.clone(), 1)).await {
            for d in &self.databases {
                let _ = exec(
                    &admin,
                    &format!("DROP DATABASE IF EXISTS \"{d}\" WITH (FORCE)"),
                )
                .await;
            }
            for r in &self.roles {
                let _ = exec(&admin, &format!("DROP ROLE IF EXISTS \"{r}\"")).await;
            }
            admin.close().await;
        }
    }
}

/// `url` with another login.
pub fn with_login(url: &str, user: &str, password: &str) -> String {
    let (scheme, rest) = url.split_once("://").unwrap_or(("postgres", url));
    let host = rest.rsplit_once('@').map(|(_, h)| h).unwrap_or(rest);
    format!("{scheme}://{user}:{password}@{host}")
}

/// Prefix of every database and role tests make on the server.
pub const PREFIX: &str = "wrought_test_";

/// A server-wide name (database or role) for this test process:
/// `wrought_test_<pid>_<what>`, `what` a lowercase identifier. Another run
/// on the same server never makes the same name, and [`TestDb::create`]'s
/// sweep drops it once this process is gone.
pub fn server_name(what: &str) -> String {
    format!("{PREFIX}{}_{what}", std::process::id())
}

/// The process id in a [`server_name`], if the name is one.
fn owner_pid(name: &str) -> Option<u32> {
    let rest = name.strip_prefix(PREFIX)?;
    let (pid, _) = rest.split_once('_')?;
    if pid.is_empty() || !pid.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    pid.parse().ok()
}

/// Whether the process that made `name` is gone from this host. `false`
/// when it can't be told (not Linux, or not a [`server_name`]): the name
/// is then kept.
fn abandoned(name: &str) -> bool {
    if !cfg!(target_os = "linux") {
        return false;
    }
    match owner_pid(name) {
        Some(pid) => !std::path::Path::new(&format!("/proc/{pid}")).exists(),
        None => false,
    }
}

static SWEPT: tokio::sync::OnceCell<()> = tokio::sync::OnceCell::const_new();

/// Drop the test databases, then the test roles, of processes that are
/// gone (crashed or killed runs). Errors are ignored: another binary may
/// be sweeping the same names at the same moment.
async fn sweep_stale(admin: &Db) {
    // Databases first: a role can't be dropped while a database it owns
    // (a site's `_owner`) or is granted on is there.
    for (list, drop) in [
        (
            "SELECT datname::text FROM pg_database WHERE datname LIKE 'wrought\\_test\\_%'",
            "DROP DATABASE IF EXISTS \"{}\" WITH (FORCE)",
        ),
        (
            "SELECT rolname::text FROM pg_roles WHERE rolname LIKE 'wrought\\_test\\_%'",
            "DROP ROLE IF EXISTS \"{}\"",
        ),
    ] {
        let names = crate::query(list)
            .scalars::<String>(admin)
            .await
            .unwrap_or_default();
        for name in names.iter().filter(|n| abandoned(n)) {
            let _ = exec(admin, &drop.replace("{}", name)).await;
        }
    }
}

/// Run SQL (tests that set up data by hand).
pub async fn exec_sql(db: &Db, sql: &str) -> Result<()> {
    exec(db, sql).await
}

/// The first column of the first row, as a number.
pub async fn query_i64(db: &Db, sql: &str) -> Result<i64> {
    Ok(crate::query(sql).scalar(db).await?)
}

/// The first column of the first row, as text.
pub async fn query_text(db: &Db, sql: &str) -> Result<String> {
    Ok(crate::query(sql).scalar(db).await?)
}

fn small(url: String, max: u32) -> DbConfig {
    let mut c = DbConfig::new(url);
    c.max_connections = max;
    c
}

async fn exec(db: &Db, sql: &str) -> Result<()> {
    crate::sql::raw(db, sql).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_names_carry_the_pid_and_others_are_kept() {
        let me = std::process::id();
        assert_eq!(owner_pid(&server_name("roles_a")), Some(me));
        assert_eq!(owner_pid(&format!("{PREFIX}{me}_0_1_app")), Some(me));
        // Not this scheme: never swept.
        assert_eq!(owner_pid("wrought_test_roles_12_a"), None);
        assert_eq!(owner_pid("wrought_test__1"), None);
        assert_eq!(owner_pid("hammerwright_check_x_12"), None);
        assert!(!abandoned(&server_name("x")));
        assert!(!abandoned("wrought_test_roles_12_a"));
        if cfg!(target_os = "linux") {
            // Above the kernel's pid limit (4194304): never a live process.
            assert!(abandoned("wrought_test_4294967295_x"));
        }
    }

    #[test]
    fn replaces_database_name() {
        assert_eq!(
            with_database("postgres://u:p@h:1/main?sslmode=disable", "t1"),
            "postgres://u:p@h:1/t1?sslmode=disable"
        );
        assert_eq!(with_database("postgres://h", "t"), "postgres://h/t");
    }

    #[tokio::test]
    async fn migrations_apply_once_and_detect_edits() {
        let Some(t) = TestDb::create("migrations_apply_once_and_detect_edits").await else {
            return;
        };
        let m1 = crate::Migration::new(
            "site/0001_a",
            "CREATE TABLE a (x int); INSERT INTO a VALUES (1);",
        );
        let m2 = crate::Migration::new("site/0002_b", "CREATE TABLE b (y int)");
        let ran = crate::migrate::apply(&t.db, std::slice::from_ref(&m1))
            .await
            .unwrap();
        assert_eq!(ran, ["site/0001_a"]);
        let pending = crate::migrate::pending(&t.db, &[m1.clone(), m2.clone()])
            .await
            .unwrap();
        assert_eq!(pending, ["site/0002_b"]);
        let ran = crate::migrate::apply(&t.db, &[m1.clone(), m2.clone()])
            .await
            .unwrap();
        assert_eq!(ran, ["site/0002_b"]);
        assert!(
            crate::migrate::apply(&t.db, &[m1.clone(), m2.clone()])
                .await
                .unwrap()
                .is_empty()
        );
        let edited = crate::Migration::new("site/0001_a", "CREATE TABLE a (x bigint)");
        let err = crate::migrate::apply(&t.db, &[edited]).await.unwrap_err();
        assert!(err.to_string().contains("changed after"), "{err}");
        // A failing migration rolls back and is not recorded.
        let bad = crate::Migration::new("site/0003_bad", "CREATE TABLE c (z int); SELECT nope;");
        assert!(
            crate::migrate::apply(&t.db, std::slice::from_ref(&bad))
                .await
                .is_err()
        );
        assert_eq!(
            crate::migrate::pending(&t.db, &[bad]).await.unwrap(),
            ["site/0003_bad"]
        );
        t.cleanup().await;
    }

    #[tokio::test]
    async fn data_migrations_batches_and_rollback() {
        use crate::migrate::{self, Migration, Step};
        let Some(t) = TestDb::create("data_migrations_batches_and_rollback").await else {
            return;
        };
        let schema = Migration::new(
            "site/0001_things",
            "CREATE TABLE things (id bigint PRIMARY KEY, n int NOT NULL DEFAULT 0);
             INSERT INTO things (id) SELECT g FROM generate_series(1, 250) g;
             -- migrate:down
             DROP TABLE things;",
        );
        let batched = Migration::new(
            "site/0002_count",
            "-- migrate:batch table=things key=id size=100
             UPDATE things SET n = n + 1 WHERE id > $1 AND id <= $2
             -- migrate:down
             UPDATE things SET n = n - 1;",
        );
        let rust = Migration::rust(
            "app/0003_double",
            std::sync::Arc::new(|cx: migrate::DataContext| {
                Box::pin(async move {
                    // Batches inside a Rust migration (which holds the
                    // runner's lock in its own transaction).
                    let rows = cx
                        .batches("things", "id", 60, |b| async move {
                            crate::query("UPDATE things SET n = n * 2 WHERE id > $1 AND id <= $2")
                                .bind(b.from)
                                .bind(b.to)
                                .execute(&mut *b.tx().await)
                                .await?;
                            Ok(())
                        })
                        .await?;
                    assert_eq!(rows, 250);
                    Ok(())
                })
            }),
        );
        let engine = Migration::new("content/0009_x", "CREATE TABLE x (y int)");
        let all = vec![
            engine.clone(),
            schema.clone(),
            batched.clone(),
            rust.clone(),
        ];
        let ran = migrate::apply_with(&t.db, &all, true).await.unwrap();
        assert_eq!(ran.len(), 4);
        let sum: i64 = crate::query("SELECT sum(n)::bigint FROM things")
            .scalar(&t.db)
            .await
            .unwrap();
        assert_eq!(sum, 500, "each row once by the batches, then doubled");
        let st = migrate::status(&t.db, &all).await.unwrap();
        assert!(st.iter().all(|s| s.applied && s.progress.is_none()));
        assert_eq!(st[2].kind, migrate::Kind::Data);
        assert!(st[2].batched && st[2].reversible);
        assert!(!st[3].reversible);
        // The Rust one has no down step: refused, nothing changed.
        let err = migrate::rollback_with(&t.db, &all, None, true)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("app/0003_double"), "{err}");
        assert!(migrate::pending(&t.db, &all).await.unwrap().is_empty());
        // With a down step, rollback undoes it and it is pending again.
        let rust = rust.with_down(Step::Rust(std::sync::Arc::new(
            |cx: migrate::DataContext| {
                Box::pin(async move {
                    crate::query("UPDATE things SET n = n / 2")
                        .execute(&mut *cx.tx().await)
                        .await?;
                    Ok(())
                })
            },
        )));
        let all = vec![engine.clone(), schema.clone(), batched.clone(), rust];
        let undone = migrate::rollback_with(&t.db, &all, Some("0001_things"), true)
            .await
            .unwrap();
        assert_eq!(undone, ["app/0003_double", "site/0002_count"]);
        let sum: i64 = crate::query("SELECT sum(n)::bigint FROM things")
            .scalar(&t.db)
            .await
            .unwrap();
        assert_eq!(sum, 0);
        assert_eq!(
            migrate::pending(&t.db, &all).await.unwrap(),
            ["site/0002_count", "app/0003_double"]
        );
        // The engine's own never roll back.
        let engine2 = Migration::new("content/0010_y", "CREATE TABLE y (z int)");
        migrate::apply_with(&t.db, std::slice::from_ref(&engine2), true)
            .await
            .unwrap();
        let err = migrate::rollback_with(&t.db, &all, None, true)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("never rolled back"), "{err}");
        let err = migrate::rollback_with(&t.db, &all, Some("0042_nope"), true)
            .await
            .unwrap_err();
        assert!(
            err.to_string().contains("not an applied migration"),
            "{err}"
        );
        // Applied again: the batches start from the beginning.
        migrate::apply_with(&t.db, &all, true).await.unwrap();
        let sum: i64 = crate::query("SELECT sum(n)::bigint FROM things")
            .scalar(&t.db)
            .await
            .unwrap();
        assert_eq!(sum, 500);
        t.cleanup().await;
    }

    #[tokio::test]
    async fn an_interrupted_batched_migration_resumes() {
        use crate::migrate::{self, Migration};
        let Some(t) = TestDb::create("an_interrupted_batched_migration_resumes").await else {
            return;
        };
        let schema = Migration::new(
            "site/0001_rows",
            "CREATE TABLE rows_t (id bigint PRIMARY KEY, n int NOT NULL DEFAULT 0);
             INSERT INTO rows_t (id) SELECT g FROM generate_series(1, 30) g;",
        );
        // Fails on the batch that reaches id 25: the batches before it stay.
        let failing = Migration::new(
            "site/0002_bump",
            "-- migrate:batch table=rows_t key=id size=10
             UPDATE rows_t SET n = n + 1 / (CASE WHEN $2 >= 25 AND
                 (SELECT count(*) FROM pg_tables WHERE tablename = 'allow') = 0
                 THEN 0 ELSE 1 END) WHERE id > $1 AND id <= $2",
        );
        let all = vec![schema, failing];
        assert!(migrate::apply_with(&t.db, &all, true).await.is_err());
        let st = migrate::status(&t.db, &all).await.unwrap();
        assert_eq!(st[1].progress, Some(20));
        assert!(!st[1].applied);
        crate::query("CREATE TABLE allow (x int)")
            .execute(&t.db)
            .await
            .unwrap();
        migrate::apply_with(&t.db, &all, true).await.unwrap();
        let ns: Vec<i32> = crate::query("SELECT n FROM rows_t ORDER BY id")
            .scalars(&t.db)
            .await
            .unwrap();
        assert!(ns.iter().all(|n| *n == 1), "every row exactly once: {ns:?}");
        t.cleanup().await;
    }
}
