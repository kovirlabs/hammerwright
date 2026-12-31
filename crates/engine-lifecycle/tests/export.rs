//! The audit log's export against PostgreSQL: the read horizon with
//! transactions held open, and what retention does with entries not yet
//! sent (ENGINE_TEST_DATABASE_URL; skipped when unset).

use std::time::Duration;

use engine_db::testing::{TestDb, exec_sql, query_i64, query_text};
use engine_db::{Db, migrate};
use engine_lifecycle::audit::{self, AuditConfig, Filter};
use engine_lifecycle::export::{self, Format, Gap, Settled};

async fn db(name: &str) -> Option<TestDb> {
    let t = TestDb::create(name).await?;
    migrate::apply(&t.db, &engine_lifecycle::migrations())
        .await
        .unwrap();
    Some(t)
}

const INSERT: &str =
    "INSERT INTO engine_audit (actor_kind, action, source, object_type, object_id, at)
     VALUES ('app', 'update', 'model', 'thing', 'x', now() - make_interval(days => $1::int))";

async fn add(db: &Db, n: usize, days_ago: i64) {
    for _ in 0..n {
        engine_db::query(INSERT)
            .bind(days_ago)
            .execute(db)
            .await
            .unwrap();
    }
}

async fn ids(db: &Db, after: i64, upto: i64) -> Vec<i64> {
    export::read(db, &Filter::default(), after, upto, 1000)
        .await
        .unwrap()
        .iter()
        .map(|e| e.id)
        .collect()
}

/// The plain `id > last` would lose entry 3: 4 and 5 are there before it.
#[tokio::test(flavor = "multi_thread")]
async fn an_entry_that_commits_late_is_never_skipped() {
    let Some(t) = db("audit_export_horizon").await else {
        return;
    };
    assert_eq!(
        export::settle(&t.db, 0, Duration::ZERO).await.unwrap(),
        Settled { upto: 0, open: 0 },
        "an empty log"
    );
    add(&t.db, 2, 0).await;
    let mut late = t.db.begin().await.unwrap();
    engine_db::query(INSERT)
        .bind(0i64)
        .execute(&mut late)
        .await
        .unwrap();
    add(&t.db, 2, 0).await;
    assert_eq!(
        query_text(
            &t.db,
            "SELECT string_agg(id::text, ',' ORDER BY id) FROM engine_audit"
        )
        .await
        .unwrap(),
        "1,2,4,5"
    );

    // Held open: nothing from 3 on, however often it is asked.
    for after in [0, 2] {
        let s = export::settle(&t.db, after, Duration::from_millis(120))
            .await
            .unwrap();
        assert_eq!(s, Settled { upto: 2, open: 1 }, "after {after}");
    }
    assert_eq!(ids(&t.db, 0, 2).await, [1, 2]);

    // A reader, and a writer of other tables, hold nothing up; a writer
    // that began later is not waited for.
    let before = query_text(&t.db, "SELECT clock_timestamp()::text")
        .await
        .unwrap();
    let waiting = {
        let db = t.db.clone();
        tokio::spawn(async move {
            export::settle(&db, 2, Duration::from_secs(60))
                .await
                .unwrap()
        })
    };
    // Once it has read which transactions are open (its last id is 5).
    let began = "SELECT count(*) FROM pg_stat_activity WHERE datname = current_database()
        AND pid <> pg_backend_pid() AND state = 'idle'
        AND query LIKE '%pg_locks%' AND query_start > $1::text::timestamptz";
    while engine_db::query(began)
        .bind(before.as_str())
        .scalar::<i64>(&t.db)
        .await
        .unwrap()
        == 0
    {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let mut later = t.db.begin().await.unwrap();
    engine_db::query(INSERT)
        .bind(0i64)
        .execute(&mut later)
        .await
        .unwrap();
    late.commit().await.unwrap();
    let s = waiting.await.unwrap();
    assert_eq!(s, Settled { upto: 5, open: 0 });
    assert_eq!(ids(&t.db, 2, s.upto).await, [3, 4, 5]);

    // Rolled back: its id never comes, and is passed once that is sure.
    drop(later);
    add(&t.db, 1, 0).await;
    let s = export::settle(&t.db, 5, Duration::from_secs(60))
        .await
        .unwrap();
    assert_eq!(s, Settled { upto: 7, open: 0 });
    assert_eq!(ids(&t.db, 5, s.upto).await, [7]);
    t.cleanup().await;
}

/// Writers on several connections, some slow to commit, while a reader
/// follows: it gets every entry once, in order.
#[tokio::test(flavor = "multi_thread")]
async fn a_follower_gets_every_entry_once() {
    let Some(t) = db("audit_export_follow").await else {
        return;
    };
    let writers: Vec<_> = (0..4u64)
        .map(|w| {
            let db = t.db.clone();
            tokio::spawn(async move {
                for i in 0..25u64 {
                    let mut tx = db.begin().await.unwrap();
                    engine_db::query(INSERT)
                        .bind(0i64)
                        .execute(&mut tx)
                        .await
                        .unwrap();
                    tokio::time::sleep(Duration::from_millis((w * 7 + i * 3) % 20)).await;
                    if i % 10 == 9 {
                        drop(tx);
                    } else {
                        tx.commit().await.unwrap();
                    }
                }
            })
        })
        .collect();
    let mut got: Vec<i64> = Vec::new();
    let mut cursor = 0;
    loop {
        let done = writers.iter().all(|w| w.is_finished());
        let s = export::settle(&t.db, cursor, Duration::from_millis(10))
            .await
            .unwrap();
        got.extend(ids(&t.db, cursor, s.upto).await);
        cursor = s.upto;
        if done && s.open == 0 {
            break;
        }
    }
    for w in writers {
        w.await.unwrap();
    }
    let all: Vec<i64> = engine_db::query("SELECT id FROM engine_audit ORDER BY id")
        .scalars(&t.db)
        .await
        .unwrap();
    assert_eq!(all.len(), 4 * 23);
    assert_eq!(got, all);
    t.cleanup().await;
}

fn cfg(hold_days: u32) -> AuditConfig {
    let t: toml::Table = toml::from_str(&format!(
        "retention_days = 10\n[export]\nurl = 'https://siem.example/'\nsecret_env = 'X'\n\
         hold_days = {hold_days}"
    ))
    .unwrap();
    AuditConfig::from_site(Some(&t)).unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn retention_holds_unsent_entries_then_records_the_gap() {
    let Some(t) = db("audit_export_retention").await else {
        return;
    };
    // 1-3 past retention and the hold, 4-5 past retention, 6 recent.
    add(&t.db, 3, 50).await;
    add(&t.db, 2, 20).await;
    add(&t.db, 1, 0).await;

    // The collector has confirmed entry 1: it goes, the others are held.
    let lease = Duration::from_secs(60);
    assert_eq!(
        export::claim(&t.db, "a", lease).await.unwrap(),
        Some((0, 0))
    );
    assert!(export::claim(&t.db, "b", lease).await.unwrap().is_none());
    assert!(!export::confirm(&t.db, "b", 0, 5, lease).await.unwrap());
    assert!(export::confirm(&t.db, "a", 0, 1, lease).await.unwrap());
    let p = audit::prune(&t.db, &cfg(3000)).await.unwrap();
    assert_eq!((p.removed, p.gap), (1, None));
    assert!(p.warning().is_none());
    assert_eq!(ids(&t.db, 0, 100).await, [2, 3, 4, 5, 6]);

    // Past the hold: gone, loudly, with the gap on record.
    let p = audit::prune(&t.db, &cfg(30)).await.unwrap();
    let gap = Gap {
        from: 2,
        to: 3,
        entries: 2,
    };
    assert_eq!((p.removed, p.gap), (2, Some(gap)));
    assert!(p.warning().unwrap().contains("ids 2 to 3"));
    let left = export::read(&t.db, &Filter::default(), 0, 100, 100)
        .await
        .unwrap();
    assert_eq!(left.iter().map(|e| e.id).collect::<Vec<_>>(), [4, 5, 6, 7]);
    let line = left[3].line(Format::Json, "s");
    assert!(
        line.contains(r#""action":"export_gap","source":"engine""#),
        "{line}"
    );
    assert!(
        line.contains(r#"{"entries":2,"from_id":2,"to_id":3}"#),
        "{line}"
    );
    let s = export::status(&t.db).await.unwrap();
    assert_eq!((s.cursor, s.waiting, s.gap_entries), (1, 4, 2));
    assert_eq!((s.gap_from, s.gap_to), (Some(2), Some(3)));
    assert!(s.lag_s.unwrap() >= 20 * 86_400);

    // Again: nothing more to lose, no second entry.
    let p = audit::prune(&t.db, &cfg(30)).await.unwrap();
    assert_eq!((p.removed, p.gap), (0, None));

    // Without a push, retention is what it was.
    let plain = AuditConfig {
        retention_days: 10,
        ..Default::default()
    };
    assert_eq!(audit::prune(&t.db, &plain).await.unwrap().removed, 2);
    assert_eq!(
        query_i64(&t.db, "SELECT count(*) FROM engine_audit")
            .await
            .unwrap(),
        2
    );

    // A failure keeps the cursor and holds the next try back.
    export::failed(&t.db, "a", "answered 500", Duration::from_secs(600))
        .await
        .unwrap();
    assert!(export::claim(&t.db, "b", lease).await.unwrap().is_none());
    let s = export::status(&t.db).await.unwrap();
    assert_eq!((s.cursor, s.failures), (1, 1));
    assert_eq!(s.last_error.as_deref(), Some("answered 500"));
    exec_sql(&t.db, "UPDATE engine_audit_export SET retry_at = now()")
        .await
        .unwrap();
    assert_eq!(
        export::claim(&t.db, "b", lease).await.unwrap(),
        Some((1, 1))
    );
    t.cleanup().await;
}
