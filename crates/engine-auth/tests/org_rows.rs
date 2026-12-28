//! Row-level security by organisation on a real database, as the request
//! role: a transaction without the organisation key, or with another
//! organisation's, sees none of an organisation's rows (never another's);
//! writes can't cross organisations; the key doesn't outlive its
//! transaction on a pooled connection; the owner is not filtered. Also
//! prints what the key costs a read (DECISIONS.md, "Row-level security by
//! organisation"). Needs ENGINE_TEST_DATABASE_URL; skipped otherwise.

#![cfg(feature = "organisations")]

use std::time::Instant;

use engine_auth::orgs::sql::MEMBER_ROLE;
use engine_db::sql::raw;
use engine_db::testing::TestDb;
use engine_db::{Db, Exec, Scope, query};

const TABLES: [&str; 3] = ["engine_org_members", "engine_org_invitations", "projects"];

/// Rows of `table` visible to `ex`, and how many of them belong to `org`.
async fn seen(ex: impl Exec, table: &str, org: i64) -> (i64, i64) {
    query(format!(
        "SELECT count(*), count(*) FILTER (WHERE org_id = {org}) FROM {table}"
    ))
    .fetch_one::<(i64, i64)>(ex)
    .await
    .unwrap()
}

async fn count_in(db: &Db, scope: Scope, table: &str, org: i64) -> (i64, i64) {
    let mut tx = db.begin_scoped(scope).await.unwrap();
    let n = seen(&mut tx, table, org).await;
    tx.commit().await.unwrap();
    n
}

#[tokio::test(flavor = "multi_thread")]
async fn rows_of_other_organisations_are_never_seen() {
    let Some(mut t) = TestDb::create("org_rows").await else {
        return;
    };
    t.migrate(&engine_auth::migrations()).await.unwrap();
    // A site's own organisation-owned table, made as its migration would:
    // in the site's database, wherever the organisations are.
    raw(
        &t.db,
        "CREATE TABLE projects (id bigserial PRIMARY KEY,
             org_id bigint NOT NULL, name text NOT NULL);
         SELECT engine_org_rows('projects');
         INSERT INTO projects (org_id, name) VALUES (1, 'a1'), (1, 'a2'), (2, 'b1');",
    )
    .await
    .unwrap();
    raw(
        t.users(),
        "INSERT INTO engine_users (email, name, password_hash, created_at, updated_at)
             VALUES ('a@example.org', '', '', now(), now()), ('b@example.org', '', '', now(), now());
         INSERT INTO engine_organisations (id, name, created_at, updated_at)
             VALUES (1, 'A', now(), now()), (2, 'B', now(), now());
         INSERT INTO engine_org_members (org_id, user_id, role, joined_at) VALUES
             (1, 1, 'owner', now()), (2, 2, 'owner', now()), (2, 1, 'member', now());
         INSERT INTO engine_org_invitations (token_hash, org_id, email, role, created_at, expires_at)
             VALUES (decode(repeat('aa', 32), 'hex'), 1, 'x@example.org', 'member', now(), now() + interval '1 day'),
                    (decode(repeat('bb', 32), 'hex'), 2, 'y@example.org', 'member', now(), now() + interval '1 day');",
    )
    .await
    .unwrap();
    let pools = t.request_pools().await.unwrap();
    let (site, app) = (pools.site.clone(), pools.users().clone());
    // Each table in its own database, under the same keys.
    let of = |table: &str| if table == "projects" { &site } else { &app };

    for table in TABLES {
        let app = of(table);
        let owner = if table == "projects" {
            &t.db
        } else {
            t.users()
        };
        // No key: nothing, with or without a transaction.
        assert_eq!(seen(app, table, 1).await, (0, 0), "{table} unkeyed");
        assert_eq!(count_in(app, Scope::default(), table, 1).await, (0, 0));
        // A wrong key: nothing.
        assert_eq!(count_in(app, Scope::org(3), table, 3).await, (0, 0));
        assert_eq!(count_in(app, Scope::org(-1), table, 1).await, (0, 0));
        // The right key: that organisation's rows, only.
        for org in [1, 2] {
            let (all, own) = count_in(app, Scope::org(org), table, org).await;
            assert!(all > 0 && all == own, "{table} keyed {org}: {all} {own}");
        }
        // The owner is not filtered.
        assert!(seen(owner, table, 1).await.0 > seen(owner, table, 1).await.1);
    }

    // An account's own memberships, everywhere; nothing else.
    let mut tx = app.begin_scoped(Scope::user(1)).await.unwrap();
    let mine: Vec<(i64, i64)> = query("SELECT org_id, user_id FROM engine_org_members ORDER BY 1")
        .fetch_all(&mut tx)
        .await
        .unwrap();
    assert_eq!(mine, vec![(1, 1), (2, 1)]);
    assert_eq!(seen(&mut tx, "engine_org_invitations", 1).await, (0, 0));
    drop(tx);
    assert_eq!(count_in(&site, Scope::user(1), "projects", 1).await, (0, 0));
    // A link's own invitation; nothing else.
    let mut tx = app.begin_scoped(Scope::token([0xbb; 32])).await.unwrap();
    assert_eq!(seen(&mut tx, "engine_org_invitations", 2).await, (1, 1));
    assert_eq!(seen(&mut tx, "engine_org_members", 2).await, (0, 0));
    drop(tx);

    // Writes can't cross: inserting or moving a row into another
    // organisation fails; updates and deletes don't reach its rows.
    let mut tx = site.begin_scoped(Scope::org(1)).await.unwrap();
    assert!(
        query("INSERT INTO projects (org_id, name) VALUES (2, 'sneak')")
            .execute(&mut tx)
            .await
            .is_err()
    );
    drop(tx);
    let mut tx = site.begin_scoped(Scope::org(1)).await.unwrap();
    assert!(
        query("UPDATE projects SET org_id = 2 WHERE org_id = 1")
            .execute(&mut tx)
            .await
            .is_err()
    );
    drop(tx);
    let mut tx = app.begin_scoped(Scope::org(1)).await.unwrap();
    for table in TABLES {
        let mut tx = of(table).begin_scoped(Scope::org(1)).await.unwrap();
        let sql = format!("DELETE FROM {table} WHERE org_id = 2");
        assert_eq!(query(sql).execute(&mut tx).await.unwrap(), 0, "{table}");
    }
    let sql = "UPDATE engine_org_members SET role = 'admin' WHERE org_id = 2";
    assert_eq!(query(sql).execute(&mut tx).await.unwrap(), 0);
    drop(tx);
    // A link holder may claim its invitation, not delete it.
    let mut tx = app.begin_scoped(Scope::token([0xbb; 32])).await.unwrap();
    let sql = "DELETE FROM engine_org_invitations";
    assert_eq!(query(sql).execute(&mut tx).await.unwrap(), 0);
    drop(tx);
    assert_eq!(seen(&t.db, "projects", 2).await, (3, 1));

    // The key ends with its transaction: a pooled connection used for
    // one organisation shows nothing to the next unkeyed query.
    for _ in 0..10 {
        let mut tx = site.begin_scoped(Scope::org(1)).await.unwrap();
        assert_eq!(seen(&mut tx, "projects", 1).await, (2, 2));
        tx.commit().await.unwrap();
        assert_eq!(seen(&site, "projects", 1).await, (0, 0));
        assert_eq!(
            count_in(&site, Scope::default(), "projects", 1).await,
            (0, 0)
        );
    }
    // Only the owner makes tables organisation-owned.
    assert!(
        raw(&app, "SELECT engine_org_rows('engine_users')")
            .await
            .is_err()
    );
    assert!(
        raw(&site, "SELECT engine_org_rows('projects')")
            .await
            .is_err()
    );

    // What the key costs one read: a statement alone; in a plain
    // transaction; in a keyed one (the `BEGIN; SET LOCAL` round trip, the
    // policy, the `COMMIT`).
    const N: u32 = 300;
    let read = || MEMBER_ROLE.bind(2).bind(1);
    let started = Instant::now();
    for _ in 0..N {
        let _: Option<String> = read().scalar_opt(&app).await.unwrap();
    }
    let alone = started.elapsed() / N;
    let started = Instant::now();
    for _ in 0..N {
        let mut tx = app.begin().await.unwrap();
        let _: Option<String> = read().scalar_opt(&mut tx).await.unwrap();
        tx.commit().await.unwrap();
    }
    let plain = started.elapsed() / N;
    let started = Instant::now();
    for _ in 0..N {
        let mut tx = app.begin_scoped(Scope::org(2)).await.unwrap();
        let role: Option<String> = read().scalar_opt(&mut tx).await.unwrap();
        assert_eq!(role.as_deref(), Some("member"));
        tx.commit().await.unwrap();
    }
    let keyed = started.elapsed() / N;
    eprintln!("org_rows: one read alone {alone:?}, in a transaction {plain:?}, keyed {keyed:?}");

    pools.close().await;
    t.cleanup().await;
}
