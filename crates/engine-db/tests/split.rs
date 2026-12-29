//! A site with a users database of its own (`[database] users_url`), as its
//! real logins on a real server: each request role and each owner is
//! refused by the other database; a migration runs only in its target's
//! database; and one database takes both sets as before (skipped without
//! ENGINE_TEST_DATABASE_URL).

use engine_db::migrate::{self, Target};
use engine_db::sql::{query, raw};
use engine_db::testing::{SplitDb, TestDb, with_database};
use engine_db::{Db, DbConfig, Migration, Pools, roles};

fn fixture() -> Vec<Migration> {
    let m = |id: &str, sql: &str| Migration::parse(id.into(), sql).unwrap();
    vec![
        m(
            "site/0001_posts",
            "CREATE TABLE posts (id bigserial PRIMARY KEY, title text);\n\
             -- migrate:down\nDROP TABLE posts;\n",
        ),
        m(
            "site/0002_people",
            "-- migrate:target users\n\
             CREATE TABLE people (id bigserial PRIMARY KEY, email text);\n\
             -- migrate:down\nDROP TABLE people;\n",
        ),
        m(
            "site/0003_tags",
            "CREATE TABLE tags (name text PRIMARY KEY);\n-- migrate:down\nDROP TABLE tags;\n",
        ),
    ]
}

async fn has(db: &Db, table: &str) -> bool {
    query("SELECT to_regclass($1) IS NOT NULL")
        .bind(table)
        .scalar(db)
        .await
        .unwrap()
}

/// The SQLSTATE a login attempt ends with (`None`: it got in).
async fn refused(url: &str) -> Option<String> {
    let mut c = DbConfig::new(url);
    c.max_connections = 1;
    match Db::connect(&c).await {
        Ok(db) => {
            db.close().await;
            None
        }
        Err(e) => Some(
            e.chain()
                .find_map(|e| e.downcast_ref::<sqlx::Error>())
                .and_then(|e| e.as_database_error())
                .and_then(|d| d.code())
                .map(|c| c.into_owned())
                .unwrap_or_else(|| format!("{e:#}")),
        ),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn each_login_is_refused_by_the_other_database() {
    let Some(t) = SplitDb::create("each_login_is_refused_by_the_other_database").await else {
        return;
    };
    let name = |c: &DbConfig| {
        c.connect_options()
            .unwrap()
            .get_database()
            .unwrap()
            .to_string()
    };
    for cfg in [&t.config, &t.owner_config] {
        let users = cfg.users.as_ref().unwrap();
        for (login, other) in [(&cfg.site, users), (users, &cfg.site)] {
            assert_eq!(refused(&login.url).await, None, "its own database");
            // 42501: insufficient privilege (no CONNECT), not a bad
            // password or a missing database.
            assert_eq!(
                refused(&with_database(&login.url, &name(other)))
                    .await
                    .as_deref(),
                Some("42501"),
                "{} got into {}",
                login.redacted_url(),
                name(other)
            );
        }
    }
    t.migrate(&fixture()).await.unwrap();
    for db in t.pools.each() {
        let r = roles::inspect(db).await.unwrap();
        assert!(r.problems().is_empty(), "{:?}", r.problems());
    }
    t.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_users_migration_lands_only_in_the_users_database() {
    let Some(t) = SplitDb::create("a_users_migration_lands_only_in_the_users_database").await
    else {
        return;
    };
    let all = fixture();
    assert_eq!(t.pools.pending(&all).await.unwrap().len(), 3);
    let ran = t.migrate(&all).await.unwrap();
    assert_eq!(
        ran,
        ["site/0001_posts", "site/0003_tags", "site/0002_people"]
    );
    let (site, users) = (&t.pools.site, t.pools.split().unwrap());
    for (table, in_site) in [("posts", true), ("tags", true), ("people", false)] {
        assert_eq!(has(site, table).await, in_site, "{table} in the site's");
        assert_eq!(has(users, table).await, !in_site, "{table} in the users'");
    }
    // The request roles may use their rows, sequences included.
    raw(users, "INSERT INTO people (email) VALUES ('a@example.com')")
        .await
        .unwrap();
    raw(site, "INSERT INTO posts (title) VALUES ('Hello')")
        .await
        .unwrap();
    // The history is each database's own; together nothing is pending.
    assert!(t.pools.pending(&all).await.unwrap().is_empty());
    assert!(t.pools.ahead(&all).await.unwrap().is_empty());
    assert!(t.migrate(&all).await.unwrap().is_empty());
    let st = t.pools.status(&all).await.unwrap();
    assert!(st.iter().all(|s| s.applied));
    let people = st.iter().find(|s| s.id == "site/0002_people").unwrap();
    assert_eq!(people.target, Target::Users);

    // A contract step only the users database has counts as ahead.
    let later = Migration::parse(
        "site/0004_contract".into(),
        "-- migrate:target users\n-- migrate:contract\nALTER TABLE people DROP COLUMN email;\n\
         -- migrate:down\nALTER TABLE people ADD COLUMN email text;\n",
    )
    .unwrap();
    let mut next = all.clone();
    next.push(later);
    assert_eq!(t.migrate(&next).await.unwrap(), ["site/0004_contract"]);
    assert_eq!(t.pools.ahead(&all).await.unwrap(), ["site/0004_contract"]);
    assert!(t.pools.ahead(&next).await.unwrap().is_empty());

    // One history to roll back: newest first across both. Applied order
    // was posts, tags, people, contract.
    let undone = t.owners.rollback(&next, None, true).await.unwrap();
    assert_eq!(undone, ["site/0004_contract"]);
    let undone = t
        .owners
        .rollback(&all, Some("0001_posts"), true)
        .await
        .unwrap();
    assert_eq!(undone, ["site/0002_people", "site/0003_tags"]);
    assert!(!has(users, "people").await && !has(site, "tags").await);
    assert!(has(site, "posts").await);

    // A step that can't be undone in one database stops both.
    let mut fixed = all.clone();
    fixed[0].down = None;
    t.migrate(&fixed).await.unwrap();
    // Newest: posts, then people, then tags.
    raw(
        &t.owners.site,
        "UPDATE engine_migrations SET applied_at = clock_timestamp() WHERE id = 'site/0001_posts'",
    )
    .await
    .unwrap();
    let e = t
        .owners
        .rollback(&fixed, Some("0003_tags"), true)
        .await
        .unwrap_err()
        .to_string();
    assert!(e.contains("Nothing was changed"), "{e}");
    assert!(has(users, "people").await);
    t.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn one_database_takes_both_sets_in_the_listed_order() {
    let Some(t) = TestDb::create("one_database_takes_both_sets").await else {
        return;
    };
    let all = fixture();
    let pools = Pools::one(t.db.clone());
    let ran = pools.apply(&all).await.unwrap();
    assert_eq!(
        ran,
        ["site/0001_posts", "site/0002_people", "site/0003_tags"]
    );
    assert!(has(&t.db, "people").await && has(&t.db, "posts").await);
    // The same history the one-database runner reads.
    assert!(migrate::pending(&t.db, &all).await.unwrap().is_empty());
    let undone = pools.rollback(&all, None, true).await.unwrap();
    assert_eq!(undone, ["site/0003_tags"]);
    let undone = pools
        .rollback(&all, Some("0001_posts"), true)
        .await
        .unwrap();
    assert_eq!(undone, ["site/0002_people"]);
    assert_eq!(
        pools.pending(&all).await.unwrap(),
        ["site/0002_people", "site/0003_tags"]
    );
    t.cleanup().await;
}

/// Like the shipped migrations that reference accounts: keys in a CREATE
/// TABLE and one added later, to all three account tables.
const ACCOUNT_KEYS: &str = "CREATE TABLE notes (id bigserial PRIMARY KEY,
        author bigint REFERENCES engine_users (id) ON DELETE SET NULL,
        role text REFERENCES engine_roles (name) ON DELETE CASCADE ON UPDATE CASCADE,
        parent bigint REFERENCES notes (id),
        org bigint);
    ALTER TABLE notes ADD CONSTRAINT notes_org_fk
        FOREIGN KEY (org) REFERENCES engine_organisations (id) ON DELETE RESTRICT;";

fn marked(sql: &str) -> Vec<Migration> {
    vec![Migration::new("x/0001_notes", sql).with_account_refs()]
}

/// The foreign keys of `notes`, by the table they point at.
async fn notes_keys(db: &Db) -> Vec<String> {
    let rows: Vec<(String,)> = query(
        "SELECT confrelid::regclass::text FROM pg_constraint
         WHERE contype = 'f' AND conrelid = to_regclass('notes') ORDER BY 1",
    )
    .fetch_all(db)
    .await
    .unwrap();
    rows.into_iter().map(|(t,)| t).collect()
}

async fn history(db: &Db) -> Vec<(String, String)> {
    query("SELECT id, checksum FROM engine_migrations ORDER BY id")
        .fetch_all(db)
        .await
        .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_marked_migration_runs_unchanged_and_leaves_no_stand_in() {
    let Some(t) = SplitDb::create("a_marked_migration_runs_unchanged").await else {
        return;
    };
    let all = marked(ACCOUNT_KEYS);
    assert_eq!(t.migrate(&all).await.unwrap(), ["x/0001_notes"]);
    let site = &t.owners.site;
    for (table, _) in migrate::ACCOUNT_TABLES {
        assert!(!has(site, table).await, "{table} is left");
    }
    assert_eq!(notes_keys(site).await, ["notes"], "only its own key");
    let natural = Migration::new("x/0001_notes", ACCOUNT_KEYS).checksum;
    assert_eq!(history(site).await, [("x/0001_notes".to_string(), natural)]);
    assert!(t.migrate(&all).await.unwrap().is_empty());
    // Unmarked, the same SQL fails: only the marker brings the stand-ins.
    let plain = Migration::new("x/0002_plain", &*ACCOUNT_KEYS.replace("notes", "plain"));
    let e = format!("{:#}", t.migrate(&[plain]).await.unwrap_err());
    assert!(e.contains("engine_users"), "{e}");
    t.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_marked_migration_leaves_nothing_and_runs_again() {
    let Some(t) = SplitDb::create("a_failed_marked_migration_leaves_nothing").await else {
        return;
    };
    let site = &t.owners.site;
    for (bad, why) in [
        ("SELECT 1 / 0;", "division by zero"),
        // Something else that depends on a stand-in: no CASCADE.
        (
            "CREATE VIEW authors AS SELECT id FROM engine_users;",
            "depend",
        ),
    ] {
        let e = t
            .migrate(&marked(&format!("{ACCOUNT_KEYS}\n{bad}")))
            .await
            .unwrap_err();
        assert!(format!("{e:#}").contains(why), "{e:#}");
        for table in ["engine_users", "engine_roles", "engine_organisations"] {
            assert!(!has(site, table).await, "{table} is left");
        }
        assert!(!has(site, "notes").await && !has(site, "authors").await);
        assert!(history(site).await.is_empty());
    }
    let ran = t.migrate(&marked(ACCOUNT_KEYS)).await.unwrap();
    assert_eq!(ran, ["x/0001_notes"]);
    assert_eq!(notes_keys(site).await, ["notes"]);
    t.cleanup().await;
}

/// A site split after it had accounts keeps its old tables for a while.
#[tokio::test(flavor = "multi_thread")]
async fn an_account_table_already_there_survives_a_marked_migration() {
    let Some(t) = SplitDb::create("an_account_table_already_there_survives").await else {
        return;
    };
    let site = &t.owners.site;
    raw(
        site,
        "CREATE TABLE engine_users (id bigint PRIMARY KEY, email text NOT NULL);
         INSERT INTO engine_users VALUES (7, 'ann@example.com');
         CREATE TABLE old_refs (u bigint CONSTRAINT old_key REFERENCES engine_users (id));",
    )
    .await
    .unwrap();
    let oid = "SELECT to_regclass('engine_users')::oid::bigint";
    let before: i64 = query(oid).scalar(site).await.unwrap();
    t.migrate(&marked(ACCOUNT_KEYS)).await.unwrap();
    let after: i64 = query(oid).scalar(site).await.unwrap();
    assert_eq!(before, after, "the same table");
    let rows: Vec<(i64, String)> = query("SELECT id, email FROM engine_users")
        .fetch_all(site)
        .await
        .unwrap();
    assert_eq!(rows, [(7, "ann@example.com".to_string())]);
    let kept: bool = query("SELECT EXISTS (SELECT FROM pg_constraint WHERE conname = 'old_key')")
        .scalar(site)
        .await
        .unwrap();
    assert!(kept, "a key to it that was there");
    // Only the missing two had stand-ins; the shipped key to the real
    // table is as shipped (a *_user_refs migration drops it).
    assert!(!has(site, "engine_roles").await && !has(site, "engine_organisations").await);
    assert_eq!(notes_keys(site).await, ["engine_users", "notes"]);
    t.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn one_database_without_accounts_still_fails_a_marked_migration() {
    let Some(t) = TestDb::create("one_database_without_accounts").await else {
        return;
    };
    // `t.db` alone, whatever ENGINE_TEST_USERS_DATABASE says.
    let e = Pools::one(t.db.clone())
        .apply(&marked(ACCOUNT_KEYS))
        .await
        .unwrap_err();
    assert!(format!("{e:#}").contains("engine_users"), "{e:#}");
    assert!(!has(&t.db, "notes").await);
    assert!(history(&t.db).await.is_empty());
    t.cleanup().await;
}
