//! The owner and request roles (`engine_db::roles`) on a real server: the
//! request role reads and writes rows and can't `CREATE`, `DROP`, `ALTER`
//! or `TRUNCATE`; tables the owner makes later are usable at once; and two
//! sites set up on one server can't reach each other's database (skipped
//! without ENGINE_TEST_DATABASE_URL).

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

/// `url` with another login.
fn as_login(url: &str, user: &str, password: &str) -> String {
    let (scheme, rest) = url.split_once("://").unwrap();
    let host = rest.rsplit_once('@').map(|(_, h)| h).unwrap_or(rest);
    format!("{scheme}://{user}:{password}@{host}")
}

struct Site {
    name: String,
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

#[tokio::test(flavor = "multi_thread")]
async fn the_request_role_has_rows_only_and_sites_are_apart() {
    let Ok(admin_url) = std::env::var(TEST_URL_ENV) else {
        eprintln!("skipping roles: set {TEST_URL_ENV}");
        return;
    };
    let admin = pool(&admin_url).await.unwrap();
    let tag = engine_db::testing::server_name("roles");
    let (a_name, b_name) = (format!("{tag}_a"), format!("{tag}_b"));
    for n in [&a_name, &b_name] {
        drop_site(&admin, n).await;
    }
    let a = make_site(&admin_url, &admin, &a_name).await;
    let b = make_site(&admin_url, &admin, &b_name).await;

    let result = async {
        // The owner migrates, then grants (what `engine migrate` does).
        let owner = pool(&a.owner_url).await?;
        raw(
            &owner,
            "CREATE TABLE notes (id bigserial PRIMARY KEY, body text)",
        )
        .await?;
        raw(&owner, "INSERT INTO notes (body) VALUES ('first')").await?;
        roles::grant(&owner, &roles::names(&a.name).1).await?;
        let o = roles::inspect(&owner).await?;
        assert!(!o.least_privilege(), "the owner owns tables: {o:?}");

        let app = pool(&a.app_url).await?;
        // Rows: read, write, sequences.
        let n: i64 = query("SELECT count(*) FROM notes").scalar(&app).await?;
        assert_eq!(n, 1);
        raw(&app, "INSERT INTO notes (body) VALUES ('second')").await?;
        raw(
            &app,
            "UPDATE notes SET body = 'changed' WHERE body = 'second'",
        )
        .await?;
        raw(&app, "DELETE FROM notes WHERE body = 'changed'").await?;
        raw(&app, "SELECT id FROM notes FOR UPDATE").await?;
        // No schema changes, of any kind.
        for ddl in [
            "CREATE TABLE evil (x int)",
            "CREATE INDEX evil_i ON notes (body)",
            "CREATE SCHEMA evil",
            "CREATE FUNCTION evil() RETURNS int LANGUAGE sql AS 'SELECT 1'",
            "DROP TABLE notes",
            "ALTER TABLE notes ADD COLUMN evil int",
            "ALTER TABLE notes DISABLE TRIGGER ALL",
            "TRUNCATE notes",
            "COPY notes TO PROGRAM 'true'",
            "CREATE ROLE evil",
            "CREATE DATABASE evil",
        ] {
            let e = raw(&app, ddl).await;
            assert!(e.is_err(), "the request role ran: {ddl}");
        }
        // A grant by the request role is a warning that grants nothing.
        raw(&app, "GRANT SELECT ON notes TO PUBLIC").await?;
        let leaked: bool = query("SELECT has_table_privilege('public', 'notes', 'SELECT')")
            .scalar(&app)
            .await?;
        assert!(!leaked, "the request role passed on its rights");
        let r = roles::inspect(&app).await?;
        assert!(r.least_privilege(), "{r:?}: {:?}", r.problems());
        assert!(r.problems().is_empty(), "{:?}", r.problems());

        // A table the owner makes later is usable at once (default
        // privileges), with its sequence.
        raw(&owner, "CREATE TABLE later (id serial PRIMARY KEY, v text)").await?;
        raw(&app, "INSERT INTO later (v) VALUES ('ok')").await?;

        // Site B's logins can't connect to site A's database, nor A's to B's.
        for (login, other) in [
            (&b.app_url, &a.name),
            (&b.owner_url, &a.name),
            (&a.app_url, &b.name),
        ] {
            let url = with_database(login, other);
            assert!(
                pool(&url).await.is_err(),
                "{other} took a login of the other site"
            );
        }
        // B's own request role works in B.
        let b_app = pool(&b.app_url).await?;
        let absent: bool = query("SELECT to_regclass('notes') IS NULL")
            .scalar(&b_app)
            .await?;
        assert!(absent, "site B sees no table of site A");
        for p in [owner, app, b_app] {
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
