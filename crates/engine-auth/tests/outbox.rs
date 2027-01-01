//! The outbox between the accounts' database and the site's: what a change
//! to accounts owes the site's database gets there exactly once, whatever
//! stops in between, and a deleted account is cleaned up after. In two
//! databases always, as the four logins of a real site.
//!
//! Needs ENGINE_TEST_DATABASE_URL (skipped otherwise).
#![cfg(feature = "roles")]

use std::sync::Arc;

use engine_auth::objects::{self, Who};
use engine_auth::{Auth, AuthConfig, LogNotifier};
use engine_db::testing::{SplitDb, exec_sql, query_i64, query_text};
use engine_db::{Db, Pools};
use engine_lifecycle::Actor;

const AUDITED: &str = "SELECT count(*) FROM engine_audit WHERE object_type = 'auth_policy'";
const WAITING: &str = "SELECT count(*) FROM engine_outbox";

async fn site(test: &str) -> Option<SplitDb> {
    let t = SplitDb::create(test).await?;
    let mut all = engine_lifecycle::migrations();
    all.extend(engine_auth::migrations());
    t.migrate(&all).await.unwrap();
    Some(t)
}

fn auth(pools: Pools) -> Auth {
    let cfg = AuthConfig::from_site(None).unwrap();
    Auth::new(
        pools,
        cfg,
        "Test",
        "https://example.org",
        Arc::new(LogNotifier),
    )
}

async fn count(db: &Db, sql: &str) -> i64 {
    query_i64(db, sql).await.unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_crash_between_the_databases_loses_and_repeats_nothing() {
    let Some(t) = site("outbox_crash").await else {
        return;
    };
    let (site, users) = (&t.pools.site, t.pools.users());
    let actor = Actor::cli(Some("tester".into()));

    // The site's database can't be reached after the change's commit: the
    // change stands and its audit row waits beside it.
    let gone = Db::connect(&t.config.site).await.unwrap();
    gone.close().await;
    let cut = auth(Pools::two(gone, users.clone()));
    cut.set_publish_recheck_minutes(60, &actor).await.unwrap();
    assert_eq!(count(users, WAITING).await, 1);
    assert_eq!(count(site, AUDITED).await, 0);
    assert!(cut.relay_outbox().await.is_err());
    assert_eq!(count(users, WAITING).await, 1);
    exec_sql(
        &t.owners.users().clone(),
        "CREATE TABLE kept AS SELECT * FROM engine_outbox",
    )
    .await
    .unwrap();
    let at = query_text(
        users,
        "SELECT (at AT TIME ZONE 'UTC')::text FROM engine_outbox",
    )
    .await
    .unwrap();

    // The next start relays it, as of when it happened.
    let whole = auth(t.pools.clone());
    assert_eq!(whole.relay_outbox().await.unwrap(), 1);
    assert_eq!(count(site, AUDITED).await, 1);
    assert_eq!(count(users, WAITING).await, 0);
    let logged = query_text(
        site,
        "SELECT (at AT TIME ZONE 'UTC')::text FROM engine_audit WHERE actor = 'tester'",
    )
    .await
    .unwrap();
    assert_eq!(logged, at);

    // Stopped after the site's part, before the row was removed: the same
    // row again adds nothing.
    let owner = t.owners.users();
    exec_sql(owner, "INSERT INTO engine_outbox SELECT * FROM kept")
        .await
        .unwrap();
    assert_eq!(whole.relay_outbox().await.unwrap(), 1);
    assert_eq!(count(site, AUDITED).await, 1);
    assert_eq!(count(users, WAITING).await, 0);

    // A change that rolls back owes nothing: too short is refused.
    assert!(whole.set_publish_recheck_minutes(1, &actor).await.is_err());
    assert_eq!(count(users, WAITING).await, 0);

    // Several nodes relaying at once: each row lands once.
    exec_sql(
        owner,
        "INSERT INTO engine_outbox (kind, body) SELECT 'audit', body FROM kept, generate_series(1, 150)",
    )
    .await
    .unwrap();
    let (a, b) = (auth(t.pools.clone()), auth(t.pools.clone()));
    let (x, y, z) = tokio::join!(whole.relay_outbox(), a.relay_outbox(), b.relay_outbox());
    for r in [x, y, z] {
        r.unwrap();
    }
    assert_eq!(count(site, AUDITED).await, 151);
    assert_eq!(count(users, WAITING).await, 0);

    // One the site's part refuses is kept, and holds up no other.
    exec_sql(
        owner,
        "INSERT INTO engine_outbox (kind, body) VALUES ('audit', '{}');
         INSERT INTO engine_outbox (kind, body) SELECT 'audit', body FROM kept",
    )
    .await
    .unwrap();
    assert!(whole.relay_outbox().await.is_err());
    assert_eq!(count(site, AUDITED).await, 152);
    assert_eq!(count(users, WAITING).await, 1);
    drop((cut, whole, a, b));
    t.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_deleted_account_or_role_is_cleaned_up_in_the_site() {
    let Some(t) = site("outbox_gone").await else {
        return;
    };
    let (site, users) = (&t.pools.site, t.pools.users());
    // A site's own table that names accounts, under row-level security the
    // request role can't see through.
    exec_sql(
        &t.owners.site,
        "CREATE TABLE notes (id bigserial PRIMARY KEY, author bigint, reader bigint);
         ALTER TABLE notes ENABLE ROW LEVEL SECURITY;
         SELECT engine_user_ref('notes', 'author', 'set null');
         SELECT engine_user_ref('notes', 'reader', 'delete');",
    )
    .await
    .unwrap();
    let auth = auth(t.pools.clone());
    let roles = ["editor".to_string()];
    let ann = auth
        .create_user(
            "ann@example.org",
            "Ann",
            None,
            &roles,
            &Actor::system("test"),
        )
        .await;
    let bob = auth
        .create_user("bob@example.org", "", None, &roles, &Actor::system("test"))
        .await;
    let (ann, bob) = (ann.unwrap().id, bob.unwrap().id);
    exec_sql(
        &t.owners.site,
        &format!("INSERT INTO notes (author, reader) VALUES ({ann}, {bob}), ({bob}, {ann}), ({bob}, {bob})"),
    )
    .await
    .unwrap();
    auth.create_role(
        "desk",
        "Desk",
        &engine_auth::Grants::default(),
        &engine_lifecycle::Actor::console(),
    )
    .await
    .unwrap();
    let view = (true, false, false, false);
    for who in [Who::User(ann), Who::User(bob), Who::Role("desk".into())] {
        objects::grant(&auth, "page", 1, &who, view, "t")
            .await
            .unwrap();
    }
    // Neither names what isn't there, which the foreign keys refused.
    for who in [Who::User(999), Who::Role("nobody".into())] {
        assert!(
            objects::grant(&auth, "page", 1, &who, view, "t")
                .await
                .is_err()
        );
    }
    let on = objects::grants_on(&auth, "page", 1).await.unwrap();
    let emails: Vec<_> = on.iter().map(|g| g.email.as_deref()).collect();
    assert_eq!(
        emails,
        [None, Some("ann@example.org"), Some("bob@example.org")]
    );
    let people = auth.people(vec![ann, bob, bob, 999]).await.unwrap();
    assert_eq!(people.name(Some(ann)), "Ann");
    assert_eq!(people.name(Some(bob)), "bob@example.org");

    // Deleted by any means: the notice is in the same transaction.
    exec_sql(users, &format!("DELETE FROM engine_users WHERE id = {ann}"))
        .await
        .unwrap();
    let people = auth.people(vec![ann]).await.unwrap();
    for id in [Some(ann), None] {
        assert_eq!(people.name(id), "deleted account");
    }
    auth.delete_role("desk", 1, &engine_lifecycle::Actor::console())
        .await
        .unwrap();
    assert_eq!(count(users, WAITING).await, 0);
    let left = objects::grants_on(&auth, "page", 1).await.unwrap();
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].user_id, Some(bob));
    let notes = "SELECT string_agg(coalesce(author::text, '-') || '/' || reader, ' ' ORDER BY id) FROM notes";
    assert_eq!(
        query_text(&t.owners.site, notes).await.unwrap(),
        format!("-/{bob} {bob}/{bob}")
    );
    // Again: nothing more. And the request role can't declare a column.
    engine_db::refs::user_gone(site, ann).await.unwrap();
    assert_eq!(count(&t.owners.site, "SELECT count(*) FROM notes").await, 2);
    assert!(
        exec_sql(site, "SELECT engine_user_ref('notes', 'id', 'delete')")
            .await
            .is_err()
    );
    drop(auth);
    t.cleanup().await;
}
