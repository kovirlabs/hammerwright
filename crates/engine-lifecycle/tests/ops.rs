//! Credentials and feature flags against PostgreSQL
//! (ENGINE_TEST_DATABASE_URL; skipped when unset).

use std::collections::BTreeMap;

use engine_db::migrate;
use engine_db::testing::{TestDb, exec_sql, query_i64, query_text};
use engine_lifecycle::credentials::{self, Credentials};
use engine_lifecycle::flags::{self, Flags};
use engine_lifecycle::sitekey::SiteKey;
use engine_lifecycle::{Actor, ActorKind};

fn key() -> SiteKey {
    SiteKey::from_text("0123456789abcdef0123456789abcdef-ops-test").unwrap()
}

#[tokio::test]
async fn credentials_are_sealed_at_rest_and_replaced_as_a_whole() {
    let Some(t) = TestDb::create("lifecycle_credentials").await else {
        return;
    };
    migrate::apply(&t.db, &engine_lifecycle::migrations())
        .await
        .unwrap();
    let k = key();
    assert!(Credentials::load(&t.db, None).await.unwrap().is_empty());

    let mut want = BTreeMap::from([
        ("smtp.password".to_string(), "hunter2".to_string()),
        ("stripe.key".to_string(), "sk_test_1".to_string()),
    ]);
    let ch = credentials::replace_all(&t.db, &k, &want).await.unwrap();
    assert_eq!(ch.added, ["smtp.password", "stripe.key"]);
    // Nothing readable in the table.
    let raw = query_text(
        &t.db,
        "SELECT string_agg(sealed, ' ') FROM engine_credentials",
    )
    .await
    .unwrap();
    assert!(
        !raw.contains("hunter2") && !raw.contains("sk_test"),
        "{raw}"
    );

    let all = Credentials::load(&t.db, Some(&k)).await.unwrap();
    assert_eq!(all.get("stripe.key").unwrap().expose(), "sk_test_1");
    // Without the key: refused, saying what to set.
    let e = Credentials::load(&t.db, None)
        .await
        .unwrap_err()
        .to_string();
    assert!(e.contains("ENGINE_SECRET_KEY"), "{e}");
    // With another key: refused.
    let other = SiteKey::from_text("another key that is long enough!!!!").unwrap();
    assert!(Credentials::load(&t.db, Some(&other)).await.is_err());

    // Unchanged, changed, removed.
    want.remove("smtp.password");
    want.insert("stripe.key".into(), "sk_test_2".into());
    let ch = credentials::replace_all(&t.db, &k, &want).await.unwrap();
    assert!(ch.added.is_empty());
    assert_eq!(ch.changed, ["stripe.key"]);
    assert_eq!(ch.removed, ["smtp.password"]);
    assert!(
        credentials::replace_all(&t.db, &k, &want)
            .await
            .unwrap()
            .is_empty()
    );
    // A sealed value copied onto another name does not open.
    exec_sql(
        &t.db,
        "INSERT INTO engine_credentials (name, sealed)
         SELECT 'copied', sealed FROM engine_credentials WHERE name = 'stripe.key'",
    )
    .await
    .unwrap();
    let e = format!(
        "{:#}",
        Credentials::load(&t.db, Some(&k)).await.unwrap_err()
    );
    assert!(e.contains("credential copied"), "{e}");
    // Bad names are refused before anything is written.
    let bad = BTreeMap::from([("Bad Name".to_string(), "x".to_string())]);
    assert!(credentials::replace_all(&t.db, &k, &bad).await.is_err());
    assert_eq!(
        query_i64(&t.db, "SELECT count(*) FROM engine_credentials")
            .await
            .unwrap(),
        2
    );
    t.cleanup().await;
}

#[tokio::test]
async fn flags_are_cached_and_every_change_is_audited() {
    let Some(t) = TestDb::create("lifecycle_flags").await else {
        return;
    };
    migrate::apply(&t.db, &engine_lifecycle::migrations())
        .await
        .unwrap();
    let f = Flags::load(&t.db).await.unwrap();
    assert!(!f.is_on("beta"));
    let op = Actor::new(ActorKind::Operator, Some("ops@example.org".into()))
        .with_request("req-1".into());
    f.set(&t.db, &op, "beta", true).await.unwrap();
    assert!(f.is_on("beta"), "the same process sees it at once");

    // Another process's change: seen after a reload.
    let other = Flags::load(&t.db).await.unwrap();
    flags::set(&t.db, &Actor::cli(Some("cli".into())), "beta", false)
        .await
        .unwrap();
    assert!(other.is_on("beta"));
    other.reload(&t.db).await.unwrap();
    assert!(!other.is_on("beta"));

    assert!(flags::delete(&t.db, &op, "beta").await.unwrap());
    assert!(!flags::delete(&t.db, &op, "beta").await.unwrap());
    assert!(flags::set(&t.db, &op, "Not OK", true).await.is_err());

    let audit = query_text(
        &t.db,
        "SELECT string_agg(action || ':' || coalesce(actor, '') || ':' || coalesce(request_id, '')
                || ':' || changes::text, ' | ' ORDER BY id)
         FROM engine_audit WHERE object_type = 'flag' AND object_id = 'beta'",
    )
    .await
    .unwrap();
    assert_eq!(
        audit,
        "flag.on:ops@example.org:req-1:{\"created\": true, \"enabled\": true} | \
         flag.off:cli::{\"enabled\": false} | flag.delete:ops@example.org:req-1:{}"
    );
    t.cleanup().await;
}
