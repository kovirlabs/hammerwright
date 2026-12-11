//! Each compartment's share of the pool (`engine_db::share`): a compartment
//! whose work is stuck holding connections holds its share and no more;
//! the others still get theirs at once, and its own next query fails
//! after the share wait, counted as its failure (skipped without
//! ENGINE_TEST_DATABASE_URL).

use std::time::{Duration, Instant};

use engine_core::compartments::{BreakerConfig, Compartment, Registry, within};
use engine_db::testing::TestDb;

#[tokio::test(flavor = "multi_thread")]
async fn a_stuck_compartment_holds_its_share_and_no_more() {
    let Some(t) = TestDb::create("db_shares").await else {
        return;
    };
    let db = t.db.clone();
    let pool = db.max_connections();
    let reg = Registry::new(pool, 64, 4);
    reg.set_config(BreakerConfig {
        min_failures: 100,
        share_wait: Duration::from_millis(200),
        ..BreakerConfig::default()
    });
    for c in Compartment::ALL {
        reg.enable(c);
    }
    let share = Compartment::Forms.pool_share(pool) as usize;
    assert!(share < pool as usize, "a share is less than the pool");
    // Forms' work is stuck: each of its share's connections sleeps.
    let mut stuck = Vec::new();
    for _ in 0..share {
        let (db, reg) = (db.clone(), reg.clone());
        stuck.push(tokio::spawn(within(Compartment::Forms, reg, async move {
            engine_db::query("SELECT pg_sleep(3)")
                .execute(&db)
                .await
                .map(|_| ())
        })));
    }
    for _ in 0..100 {
        if db.share_available(Compartment::Forms) == 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(db.share_available(Compartment::Forms), 0);
    // Pages still answers at once.
    let t0 = Instant::now();
    let n: i32 = within(Compartment::Pages, reg.clone(), async {
        engine_db::query("SELECT 1").scalar(&db).await
    })
    .await
    .unwrap();
    assert_eq!(n, 1);
    assert!(t0.elapsed() < Duration::from_secs(1), "{:?}", t0.elapsed());
    // Work outside any compartment too.
    let n: i32 = engine_db::query("SELECT 2").scalar(&db).await.unwrap();
    assert_eq!(n, 2);
    // Forms' next query fails after the share wait, as its failure.
    let t0 = Instant::now();
    let r = within(Compartment::Forms, reg.clone(), async {
        engine_db::query("SELECT 3").scalar::<i32>(&db).await
    })
    .await;
    assert!(matches!(r, Err(sqlx::Error::PoolTimedOut)), "{r:?}");
    assert!(t0.elapsed() >= Duration::from_millis(190));
    let forms = reg
        .snapshot()
        .into_iter()
        .find(|s| s.name == "forms")
        .unwrap();
    assert_eq!(forms.failures, 1);
    assert!(
        forms.reason.as_deref().unwrap_or("").contains("share"),
        "{forms:?}"
    );
    for s in stuck {
        s.await.unwrap().unwrap();
    }
    // One piece of work holding its share takes a second connection at
    // once without waiting for itself (a transaction and a query beside
    // it).
    let t0 = Instant::now();
    let n: i32 = within(Compartment::Forms, reg.clone(), async {
        let mut tx = db.begin().await.unwrap();
        let a: i32 = engine_db::query("SELECT 4").scalar(&mut tx).await.unwrap();
        let b: i32 = engine_db::query("SELECT 5").scalar(&db).await.unwrap();
        tx.commit().await.unwrap();
        a + b
    })
    .await;
    assert_eq!(n, 9);
    assert!(
        t0.elapsed() < Duration::from_millis(190),
        "{:?}",
        t0.elapsed()
    );
    // Given back with the connections.
    assert_eq!(db.share_available(Compartment::Forms), share);
    t.cleanup().await;
}
