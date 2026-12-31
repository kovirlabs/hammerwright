//! Legal holds on content items: every path that deletes one, and every
//! version kept. Against the test database (ENGINE_TEST_DATABASE_URL;
//! skipped when unset).

use std::sync::Arc;

use engine_content::Registry;
use engine_content::lifecycle::holds::{self, Target};
use engine_content::schema::{self, SyncOptions};
use engine_content::store::{Actor, Changes, SaveError, Status, Store};
use engine_db::testing::TestDb;
use engine_db::{Db, Migration, migrate, query};

const NOTE: &str = "[[fields]]\nname = 'title'\ntype = 'text'\nrequired = true\n";

async fn hold(db: &Db, id: i64) -> i64 {
    let mut tx = db.begin().await.unwrap();
    let t = Target::Item("note".into(), id);
    let h = holds::set(&mut tx, &t, "Case", "a claim", &Actor::cli(None))
        .await
        .unwrap();
    tx.commit().await.unwrap();
    h.id
}

async fn n(db: &Db, sql: &str) -> i64 {
    query(sql).scalar(db).await.unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_held_item_is_edited_but_neither_it_nor_a_version_is_deleted() {
    let Some(t) = TestDb::create("content_legal_hold").await else {
        return;
    };
    let db = &t.db;
    let d = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(d.path().join("types")).unwrap();
    std::fs::write(d.path().join("site.toml"), "[site]\nname='T'\n").unwrap();
    std::fs::write(d.path().join("types/note.toml"), NOTE).unwrap();
    let reg = Registry::load(d.path()).unwrap();
    schema::sync(d.path(), &reg, SyncOptions::default()).unwrap();
    let mut all = engine_content::migrations();
    all.extend(migrate::site_migrations(d.path()).unwrap());
    migrate::apply(db, &all).await.unwrap();
    let store = Store::new(db.clone(), Arc::new(reg));
    let who = Actor::cli(None);
    let title = |s: &str| Changes::default().set("title", s);
    let note = store
        .create("note", &title("One").status(Status::Published), &who)
        .await
        .unwrap();
    let h = hold(db, note.id).await;

    // Edits work: two staged drafts, the second in the first one's place,
    // then published.
    let a = store
        .save("note", note.id, note.version, &title("Two"), &who)
        .await
        .unwrap();
    assert!(a.is_staged());
    let b = store
        .save("note", note.id, a.item().version, &title("Three"), &who)
        .await
        .unwrap();
    store
        .save(
            "note",
            note.id,
            b.item().version,
            &Changes::default().status(Status::Published),
            &who,
        )
        .await
        .unwrap();
    let kept: Vec<(String,)> = query(
        "SELECT fields ->> 'title' FROM engine_held_drafts WHERE item_type = 'note' ORDER BY version",
    )
    .fetch_all(db)
    .await
    .unwrap();
    assert_eq!(kept, [("Two".into(),), ("Three".into(),)]);

    // The admin (one item and bulk), the API, `engine content delete` and
    // the app's own code all call this one function.
    assert!(matches!(
        store.delete("note", note.id, None, &who).await,
        Err(SaveError::Held(_))
    ));
    for sql in [
        "DELETE FROM content_note",
        "UPDATE content_note SET deleted = true",
        "UPDATE content_note SET id = id + 100",
        "TRUNCATE content_note CASCADE",
        "DELETE FROM engine_revisions",
        "UPDATE engine_revisions SET data = '{}'",
        "TRUNCATE engine_revisions",
        "DELETE FROM engine_held_drafts",
    ] {
        let e = query(sql).execute(db).await.unwrap_err();
        assert!(holds::refusal(&e).is_some(), "{sql}: {e}");
    }
    // `engine types sync` after the type's file is gone drops its table,
    // and so may a hand-written migration.
    std::fs::remove_file(d.path().join("types/note.toml")).unwrap();
    let gone = Registry::load(d.path()).unwrap();
    let opts = SyncOptions {
        allow_drop: true,
        ..Default::default()
    };
    schema::sync(d.path(), &gone, opts).unwrap();
    let mut dropped = engine_content::migrations();
    dropped.extend(migrate::site_migrations(d.path()).unwrap());
    assert!(dropped.len() > all.len());
    let e = migrate::apply(db, &dropped).await.unwrap_err();
    assert!(holds::refusal_any(&e).is_some(), "{e:#}");
    let by_hand = Migration::new("site/9999_x", "DROP TABLE content_note CASCADE;");
    assert!(migrate::apply(db, &[by_hand]).await.is_err());
    assert_eq!(n(db, "SELECT count(*) FROM content_note").await, 1);

    // Lifted: it goes, and the kept drafts with it; its history stays.
    holds::lift(db, h, &who).await.unwrap().unwrap();
    store.delete("note", note.id, None, &who).await.unwrap();
    assert_eq!(n(db, "SELECT count(*) FROM engine_held_drafts").await, 0);
    assert!(n(db, "SELECT count(*) FROM engine_revisions").await > 1);
    migrate::apply(db, &dropped).await.unwrap();
}
