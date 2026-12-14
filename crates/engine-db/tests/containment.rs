//! Cross-site containment in PostgreSQL (roadmap item 11; DECISIONS.md,
//! "Cross-site containment: the gate for many sites in one process"): two
//! sites on one server, set up as `engine migrate roles` prints, each with a
//! table under row-level security like the organisation tables. Site A's
//! request role, the login an SQL injection in A would hold, tries every way
//! it has to B's rows and gets none:
//!
//! - opening B's database (`CONNECT` is revoked from `PUBLIC`);
//! - becoming B's roles or a superuser (`SET ROLE`, `SET SESSION
//!   AUTHORIZATION`, granting itself a role, `ALTER ROLE ... BYPASSRLS`);
//! - reaching across from its own database (`dblink`, `postgres_fdw`,
//!   reading server files, large-object import, `COPY ... FROM PROGRAM`);
//! - reading B's statements in `pg_stat_activity`;
//! - and, inside its own database, slipping out of row-level security
//!   (`row_security = off`, disabling or dropping the policy, `FORCE`).
//!
//! Skipped without ENGINE_TEST_DATABASE_URL, like the rest of the suite;
//! host.yml's test-postgres job always has it.

use engine_db::roles;
use engine_db::sql::{query, raw};
use engine_db::testing::{TEST_URL_ENV, with_database};
use engine_db::{Db, DbConfig};

async fn pool(url: &str) -> anyhow::Result<Db> {
    Db::connect(&DbConfig {
        url: url.to_string(),
        max_connections: 1,
        ..DbConfig::new(url)
    })
    .await
}

fn as_login(url: &str, user: &str, password: &str) -> String {
    let (scheme, rest) = url.split_once("://").unwrap();
    let host = rest.rsplit_once('@').map(|(_, h)| h).unwrap_or(rest);
    format!("{scheme}://{user}:{password}@{host}")
}

struct Site {
    name: String,
    owner: String,
    app: String,
    owner_url: String,
    app_url: String,
}

async fn make_site(admin_url: &str, admin: &Db, name: &str) -> Site {
    let (owner, app) = roles::names(name);
    let s = roles::setup(name, &owner, &app).unwrap();
    for st in &s.cluster {
        raw(admin, st).await.unwrap();
    }
    for r in [&owner, &app] {
        raw(admin, &format!("ALTER ROLE \"{r}\" PASSWORD 'pw-{r}'"))
            .await
            .unwrap();
    }
    let inside = pool(&with_database(admin_url, name)).await.unwrap();
    for st in &s.in_database {
        raw(&inside, st).await.unwrap();
    }
    inside.close().await;
    let url = with_database(admin_url, name);
    Site {
        name: name.to_string(),
        owner_url: as_login(&url, &owner, &format!("pw-{owner}")),
        app_url: as_login(&url, &app, &format!("pw-{app}")),
        owner,
        app,
    }
}

async fn drop_site(admin: &Db, name: &str) {
    let (owner, app) = roles::names(name);
    let _ = raw(
        admin,
        &format!("DROP DATABASE IF EXISTS \"{name}\" WITH (FORCE)"),
    )
    .await;
    for r in [app, owner] {
        let _ = raw(admin, &format!("DROP ROLE IF EXISTS \"{r}\"")).await;
    }
}

/// The owner's migration: a table of organisation rows under row-level
/// security keyed like the engine's (`hammerwright.org_id`), one row for
/// organisation 1 and one for 2, then the grants `engine migrate` makes.
async fn migrate(site: &Site, marker: &str) -> anyhow::Result<()> {
    let owner = pool(&site.owner_url).await?;
    for st in [
        "CREATE TABLE notes (id bigserial PRIMARY KEY, org_id bigint NOT NULL, body text NOT NULL)",
        "ALTER TABLE notes ENABLE ROW LEVEL SECURITY",
        "CREATE POLICY notes_org ON notes USING \
         (org_id = nullif(current_setting('hammerwright.org_id', true), '')::bigint)",
    ] {
        raw(&owner, st).await?;
    }
    raw(
        &owner,
        &format!(
            "INSERT INTO notes (org_id, body) VALUES (1, '{marker} one'), (2, '{marker} two')"
        ),
    )
    .await?;
    roles::grant(&owner, &site.app).await?;
    owner.close().await;
    Ok(())
}

/// `sql` fails for `db`'s login.
async fn refused(db: &Db, sql: &str) {
    assert!(
        raw(db, sql).await.is_err(),
        "the request role was allowed: {sql}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_sites_request_role_reads_nothing_of_another() {
    let Ok(admin_url) = std::env::var(TEST_URL_ENV) else {
        eprintln!("skipping containment: set {TEST_URL_ENV}");
        return;
    };
    let admin = pool(&admin_url).await.unwrap();
    let tag = engine_db::testing::server_name("contain");
    let (a_name, b_name) = (format!("{tag}_a"), format!("{tag}_b"));
    for n in [&a_name, &b_name] {
        drop_site(&admin, n).await;
    }
    let a = make_site(&admin_url, &admin, &a_name).await;
    let b = make_site(&admin_url, &admin, &b_name).await;

    let result = async {
        migrate(&a, "site-a").await?;
        migrate(&b, "site-b-secret").await?;

        // B's request role is busy in B: its last statement names a marker.
        let b_app = pool(&b.app_url).await?;
        let seen: i64 = query(
            "SELECT count(*) FROM notes \
             WHERE body LIKE 'site-b-secret%' AND 'pg-stat-marker-b' <> ''",
        )
        .scalar(&b_app)
        .await?;
        assert_eq!(
            seen, 0,
            "B's own role, unkeyed, sees no organisation's rows"
        );

        // 1. B's database is closed to A's logins (and to B's from A's).
        for login in [&a.app_url, &a.owner_url] {
            assert!(
                pool(&with_database(login, &b.name)).await.is_err(),
                "a login of A opened B's database"
            );
        }

        let app = pool(&a.app_url).await?;
        // 2. No becoming another role.
        for r in [&b.app, &b.owner, &a.owner, &"postgres".to_string()] {
            refused(&app, &format!("SET ROLE \"{r}\"")).await;
            refused(&app, &format!("SET SESSION AUTHORIZATION \"{r}\"")).await;
            refused(&app, &format!("GRANT \"{r}\" TO \"{}\"", a.app)).await;
        }
        refused(&app, &format!("ALTER ROLE \"{}\" BYPASSRLS", a.app)).await;
        refused(&app, &format!("ALTER ROLE \"{}\" SUPERUSER", a.app)).await;
        // 3. No reaching across from A's database.
        for st in [
            "CREATE EXTENSION IF NOT EXISTS dblink",
            "CREATE EXTENSION IF NOT EXISTS postgres_fdw",
            "SELECT pg_read_file('PG_VERSION')",
            "SELECT pg_ls_dir('base')",
            "SELECT lo_import('/etc/hostname')",
            "CREATE TEMP TABLE t (x text); COPY t FROM PROGRAM 'id'",
            "COPY notes FROM '/etc/hostname'",
        ] {
            refused(&app, st).await;
        }
        // 4. B's statements are hidden from A's role.
        let visible: i64 = query(format!(
            "SELECT count(*) FROM pg_stat_activity \
             WHERE usename = '{}' AND query LIKE '%pg-stat-marker-b%'",
            b.app
        ))
        .scalar(&app)
        .await?;
        assert_eq!(visible, 0, "A's role read B's statement text");
        let hidden: i64 = query(format!(
            "SELECT count(*) FROM pg_stat_activity \
             WHERE usename = '{}' AND query = '<insufficient privilege>'",
            b.app
        ))
        .scalar(&app)
        .await?;
        assert!(hidden >= 1, "B's session should be listed, its text hidden");

        // 5. Inside A's own database, row-level security holds: no key, no
        // rows; the key, its organisation's only; no switching it off.
        let n: i64 = query("SELECT count(*) FROM notes").scalar(&app).await?;
        assert_eq!(n, 0, "rows without the organisation key");
        let mut tx = app.begin().await?;
        tx.set_org(1).await?;
        let body: String = query("SELECT string_agg(body, ',') FROM notes")
            .scalar(&mut tx)
            .await?;
        assert_eq!(body, "site-a one");
        tx.commit().await?;
        // `row_security = off` makes a filtered query fail, not see more.
        let off = raw(&app, "SET row_security = off; SELECT * FROM notes").await;
        assert!(off.is_err(), "row_security = off let the role read");
        raw(&app, "RESET row_security").await?;
        for st in [
            "ALTER TABLE notes DISABLE ROW LEVEL SECURITY",
            "ALTER TABLE notes NO FORCE ROW LEVEL SECURITY",
            "DROP POLICY notes_org ON notes",
            "CREATE POLICY open ON notes USING (true)",
            "ALTER POLICY notes_org ON notes USING (true)",
            "ALTER TABLE notes OWNER TO CURRENT_USER",
            "CREATE FUNCTION peek() RETURNS SETOF notes LANGUAGE sql SECURITY DEFINER \
             AS 'SELECT * FROM notes'",
        ] {
            refused(&app, st).await;
        }
        let n: i64 = query("SELECT count(*) FROM notes").scalar(&app).await?;
        assert_eq!(n, 0, "still nothing without the key");

        for p in [app, b_app] {
            p.close().await;
        }
        anyhow::Ok(())
    }
    .await;

    for n in [&a_name, &b_name] {
        drop_site(&admin, n).await;
    }
    admin.close().await;
    result.unwrap();
}
