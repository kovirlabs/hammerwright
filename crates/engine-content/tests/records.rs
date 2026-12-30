//! Federation-ready records (D004) against the test database
//! (ENGINE_TEST_DATABASE_URL; skipped when unset): the backfill of existing
//! rows, the stamp on writes, the hybrid logical clock, the catch-up of
//! content tables made by older generated migrations, and the rollback.

use engine_db::migrate;
use engine_db::records::{self, Hlc};
use engine_db::testing::{TestDb, exec_sql, query_i64, query_text};

/// A content type's table as a site's migration generated it before
/// records existed.
const OLD_TYPE: &str = "CREATE TABLE content_post (
    id bigserial PRIMARY KEY,
    slug text NOT NULL UNIQUE,
    status text NOT NULL DEFAULT 'draft' CHECK (status IN ('draft', 'published')),
    version integer NOT NULL DEFAULT 1,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    published_at timestamptz,
    title text
);
CREATE TRIGGER content_post_changes
    AFTER INSERT OR UPDATE OR DELETE ON content_post
    FOR EACH ROW EXECUTE FUNCTION engine_record_change('post');";

#[tokio::test]
async fn backfill_stamp_clock_and_rollback() {
    let Some(t) = TestDb::create("records_backfill").await else {
        return;
    };
    let db = &t.db;
    let all = engine_content::migrations();
    // As it was then: later migrations build on this one.
    let before: Vec<_> = all
        .iter()
        .take_while(|m| m.id != "content/0004_records")
        .cloned()
        .collect();
    migrate::apply(db, &before).await.unwrap();

    // Rows from before records: a term, a redirect and two posts.
    exec_sql(db, OLD_TYPE).await.unwrap();
    exec_sql(
        db,
        "INSERT INTO engine_terms (vocabulary, slug, name, created_at, updated_at)
             VALUES ('topics', 'rust', 'Rust', '2026-01-02T03:04:05.678Z', '2026-02-03T04:05:06.789Z');
         INSERT INTO engine_redirects (from_path, to_url, status) VALUES ('/old/', '/new/', 301);
         INSERT INTO content_post (slug, status, title, created_at, updated_at)
             VALUES ('a', 'published', 'A', '2026-03-01T00:00:00Z', '2026-03-02T00:00:00Z'),
                    ('b', 'draft', 'B', '2026-03-03T00:00:00Z', '2026-03-03T00:00:00Z');",
    )
    .await
    .unwrap();
    let changes_before = query_i64(db, "SELECT count(*) FROM engine_changes")
        .await
        .unwrap();

    // The upgrade backfills them.
    migrate::apply(db, &all).await.unwrap();
    let cell = records::cell(db).await.unwrap();
    assert_eq!(cell.owner, None);
    for table in ["engine_terms", "engine_redirects", "content_post"] {
        let missing = query_i64(
            db,
            &format!(
                "SELECT count(*) FROM {table} WHERE record_id IS NULL OR hlc IS NULL
                     OR origin_cell <> '{}' OR deleted",
                cell.id
            ),
        )
        .await
        .unwrap();
        assert_eq!(missing, 0, "{table}");
    }
    // The ids are UUIDv7 carrying the creation time; the clock the last
    // change's.
    let v = query_text(
        db,
        "SELECT record_id::text FROM engine_terms WHERE slug = 'rust'",
    )
    .await
    .unwrap();
    assert_eq!(&v[14..15], "7", "{v}");
    assert_eq!(
        i64::from_str_radix(&v.replace('-', "")[..12], 16).unwrap(),
        1_767_323_045_678
    );
    let hlc = Hlc(query_i64(db, "SELECT hlc FROM engine_terms").await.unwrap());
    assert_eq!((hlc.wall_ms(), hlc.counter()), (1_770_091_506_789, 0));
    assert_eq!(
        query_text(
            db,
            "SELECT string_agg(slug, ',' ORDER BY slug) FROM content_post WHERE published"
        )
        .await
        .unwrap(),
        "a"
    );
    assert_eq!(
        query_i64(db, "SELECT count(*) FROM engine_redirects WHERE published")
            .await
            .unwrap(),
        1
    );
    // The backfill is not a change to publish.
    assert_eq!(
        query_i64(db, "SELECT count(*) FROM engine_changes")
            .await
            .unwrap(),
        changes_before
    );

    // A write is stamped; an update keeps the identity and moves the clock.
    exec_sql(
        db,
        "INSERT INTO content_post (slug, title) VALUES ('c', 'C')",
    )
    .await
    .unwrap();
    let (id_c, hlc_c) = (
        query_text(
            db,
            "SELECT record_id::text FROM content_post WHERE slug = 'c'",
        )
        .await
        .unwrap(),
        query_i64(db, "SELECT hlc FROM content_post WHERE slug = 'c'")
            .await
            .unwrap(),
    );
    assert!(hlc_c > hlc.0);
    exec_sql(
        db,
        "UPDATE content_post SET title = 'C2', record_id = engine_uuidv7(), hlc = 1 WHERE slug = 'c'",
    )
    .await
    .unwrap();
    assert_eq!(
        query_text(
            db,
            "SELECT record_id::text FROM content_post WHERE slug = 'c'"
        )
        .await
        .unwrap(),
        id_c
    );
    assert!(
        query_i64(db, "SELECT hlc FROM content_post WHERE slug = 'c'")
            .await
            .unwrap()
            > hlc_c
    );
    assert_eq!(
        query_i64(db, "SELECT count(*) FROM content_post WHERE published")
            .await
            .unwrap(),
        1
    );
    exec_sql(
        db,
        "UPDATE content_post SET status = 'published' WHERE slug = 'c'",
    )
    .await
    .unwrap();
    assert_eq!(
        query_i64(db, "SELECT count(*) FROM content_post WHERE published")
            .await
            .unwrap(),
        2
    );

    // A content table an older generated migration makes after the
    // upgrade is caught up by the next `engine migrate`.
    exec_sql(
        db,
        &OLD_TYPE
            .replace("content_post", "content_page")
            .replace("'post'", "'page'"),
    )
    .await
    .unwrap();
    exec_sql(db, "INSERT INTO content_page (slug) VALUES ('p')")
        .await
        .unwrap();
    migrate::apply(db, &all).await.unwrap();
    assert_eq!(
        query_i64(
            db,
            "SELECT count(*) FROM content_page WHERE record_id IS NOT NULL"
        )
        .await
        .unwrap(),
        1
    );

    // Reversible: the rollback drops the columns, the cell stays; applying
    // again backfills again.
    migrate::rollback(db, &all, Some("content/0003_redirects"))
        .await
        .unwrap();
    for table in [
        "engine_terms",
        "engine_redirects",
        "content_post",
        "content_page",
    ] {
        assert_eq!(
            query_i64(
                db,
                &format!(
                    "SELECT count(*) FROM pg_attribute WHERE attrelid = '{table}'::regclass
                         AND attname IN ('record_id', 'origin_cell', 'hlc', 'deleted', 'owner', 'published')
                         AND NOT attisdropped"
                ),
            )
            .await
            .unwrap(),
            0,
            "{table}"
        );
    }
    migrate::apply(db, &all).await.unwrap();
    assert_eq!(records::cell(db).await.unwrap(), cell);
    assert_eq!(
        query_i64(
            db,
            "SELECT count(*) FROM content_post WHERE record_id IS NULL"
        )
        .await
        .unwrap(),
        0
    );
    t.cleanup().await;
}

#[tokio::test]
async fn clock_is_monotonic_across_connections_and_observes_others() {
    let Some(t) = TestDb::create("records_clock").await else {
        return;
    };
    let db = &t.db;
    migrate::apply(db, &records::migrations()).await.unwrap();

    // Many timestamps, from several connections at once: all distinct in
    // practice, each connection's strictly increasing.
    let mut tasks = Vec::new();
    for _ in 0..4 {
        let db = db.clone();
        tasks.push(tokio::spawn(async move {
            let mut out = Vec::new();
            for _ in 0..200 {
                out.push(records::now(&db).await.unwrap());
            }
            out
        }));
    }
    let mut all = Vec::new();
    for task in tasks {
        let seq = task.await.unwrap();
        assert!(seq.windows(2).all(|w| w[0] < w[1]));
        all.extend(seq);
    }
    let wall = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    assert!(all.iter().all(|h| (h.wall_ms() - wall).abs() < 60_000));

    // A timestamp from a cell whose clock runs an hour ahead: what happens
    // here next sorts after it.
    let remote = Hlc::new(wall + 3_600_000, 7);
    let seen = records::observe(db, remote).await.unwrap();
    assert!(seen > remote);
    assert!(records::now(db).await.unwrap() > seen);

    // The clock is persisted: a new pool (a restart) continues after it,
    // even with the wall clock behind.
    let last = records::now(db).await.unwrap();
    let url = engine_db::testing::with_database(
        &std::env::var(engine_db::testing::TEST_URL_ENV).unwrap(),
        &query_text(db, "SELECT current_database()").await.unwrap(),
    );
    db.close().await;
    let again = engine_db::Db::connect(&engine_db::DbConfig::new(url))
        .await
        .unwrap();
    assert!(records::now(&again).await.unwrap() > last);
    again.close().await;
    t.cleanup().await;
}
