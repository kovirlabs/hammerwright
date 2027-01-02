//! The query catalogue check: every statement the engine runs on its own
//! tables (each crate's `sql::ALL`) is prepared against a database that has
//! every engine migration applied. A misspelt column, a missing table or a
//! syntax slip fails here, in seconds, instead of at run time. This stands
//! in for sqlx's compile-time `query!` checks (see DECISIONS.md, v0.5): run
//! it with `scripts/check-queries.sh`.
//!
//! Needs every feature (`--all-features`) and ENGINE_TEST_DATABASE_URL.

#![cfg(all(
    feature = "app",
    feature = "db-postgres",
    feature = "media",
    feature = "search",
    feature = "api",
    feature = "oidc"
))]

use engine_db::migrate;
use engine_db::sql::Sql;
use engine_db::testing::TestDb;

fn catalogue() -> Vec<&'static Sql> {
    let mut v: Vec<&'static Sql> = Vec::new();
    for list in [
        engine_db::migrate::sql::ALL,
        engine_db::scope::sql::ALL,
        engine_content::sql::ALL,
        engine_publish::sql::ALL,
        engine_auth::sql::ALL,
        engine_auth::oidc::sql::ALL,
        engine_admin::workflow::sql::ALL,
        engine_admin::releases::sql::ALL,
        engine_forms::store::sql::ALL,
        engine_jobs::sql::ALL,
        engine_media::sql::ALL,
        engine_search::sql::ALL,
        engine_api::sql::ALL,
        engine_realtime::sql::ALL,
        engine_lifecycle::sql::ALL,
        engine_webhooks::sql::ALL,
    ] {
        v.extend(list.iter().copied());
    }
    #[cfg(feature = "payments")]
    v.extend(engine_payments::sql::ALL.iter().copied());
    #[cfg(feature = "organisations")]
    v.extend(engine_auth::orgs::sql::ALL.iter().copied());
    #[cfg(feature = "mail")]
    v.extend(engine_mail::sql::ALL.iter().copied());
    v
}

fn all_migrations() -> Vec<engine_db::Migration> {
    let mut all = Vec::new();
    all.extend(engine_content::migrations());
    all.extend(engine_publish::migrations());
    all.extend(engine_auth::migrations());
    all.extend(engine_admin::workflow_migrations());
    all.extend(engine_forms::migrations());
    all.extend(engine_jobs::migrations());
    all.extend(engine_webhooks::migrations());
    all.extend(engine_media::migrations());
    all.extend(engine_search::migrations());
    all.extend(engine_api::migrations());
    #[cfg(feature = "payments")]
    all.extend(engine_payments::migrations());
    #[cfg(feature = "mail")]
    all.extend(engine_mail::migrations());
    all
}

#[tokio::test(flavor = "multi_thread")]
async fn every_statement_prepares_against_the_real_schema() {
    let Some(t) = TestDb::create("query_catalogue").await else {
        return;
    };
    migrate::apply(&t.db, &all_migrations()).await.unwrap();
    let list = catalogue();
    let mut names = std::collections::BTreeSet::new();
    let mut failed = Vec::new();
    let mut checked = 0;
    for s in &list {
        assert!(names.insert(s.name), "{} is listed twice", s.name);
        checked += 1;
        if let Err(e) = engine_db::sql::check(&t.db, s.text).await {
            failed.push(format!("{}: {e}", s.name));
        }
    }
    eprintln!(
        "query catalogue: {checked} of {} statements prepared",
        list.len()
    );
    assert!(checked > 100, "only {checked} statements checked");
    assert!(
        failed.is_empty(),
        "{} statement(s) failed:\n{}",
        failed.len(),
        failed.join("\n")
    );
    t.cleanup().await;
}

/// What a page of results costs on 10,000 documents (docs: "Search"): the
/// plain statement, which a site without facets, synonyms or relevance
/// settings runs, and the extended one. Prints the medians; asserts only
/// what does not depend on the machine: a selective search reads the GIN
/// index, and the filter's look-up its own.
#[tokio::test(flavor = "multi_thread")]
async fn a_page_of_results_uses_the_indexes() {
    let Some(t) = TestDb::create("query_search_cost").await else {
        return;
    };
    migrate::apply(&t.db, &all_migrations()).await.unwrap();
    // One in 100 documents has `rare`, all have `iron`; 200 more words.
    for sql in [
        "INSERT INTO engine_terms (vocabulary, slug, name)
         SELECT 'topics', 'topic-' || i, 'Topic ' || i FROM generate_series(0, 39) i",
        "INSERT INTO engine_search (content_type, item_id, title, body, published_at, facets, typos)
         SELECT 'post', i, 'Iron note ' || i,
             (SELECT string_agg('word' || (i * 7 + w * 13) % 5000, ' ')
                FROM generate_series(1, 200) w) || CASE WHEN i % 100 = 0 THEN ' rare' ELSE '' END,
             now() - make_interval(hours => i),
             ARRAY['topics:topic-' || i % 40, 'topics:topic-' || i % 7, 'level:' || i % 3], false
         FROM generate_series(1, 10000) i",
        "VACUUM ANALYZE engine_search",
    ] {
        engine_db::query(sql).execute(&t.db).await.unwrap();
    }
    // One transaction: prepared statements belong to a connection.
    let mut tx = t.db.begin().await.unwrap();
    let tuned = |q: &str, facets: bool, filter: &str| {
        let (f, v) = if facets {
            ("'{topics,level}'", "'{topics}'")
        } else {
            ("'{}'", "'{}'")
        };
        format!(
            "'english', '{q}', NULL, 10, 0, NULL, NULL, false, '{{0.1,0.2,0.4,1}}', '{{}}', '{{}}', \
             0, 180, {f}, {v}, '{{}}', '{filter}', 30"
        )
    };
    for (name, sql) in [
        ("plain", engine_search::sql::PAGE.text),
        ("tuned", engine_search::sql::PAGE_TUNED.text),
    ] {
        engine_db::query(format!("PREPARE {name} AS {sql}"))
            .execute(&mut tx)
            .await
            .unwrap();
    }
    for (label, call) in [
        (
            "plain, 100 matches",
            "plain('english', 'rare', NULL, 10, 0)".to_string(),
        ),
        (
            "extended, no facets, 100",
            format!("tuned({})", tuned("rare", false, "{}")),
        ),
        (
            "two facets, 100",
            format!("tuned({})", tuned("rare", true, "{}")),
        ),
        (
            "two facets and a filter, 100",
            format!("tuned({})", tuned("rare", true, "{topics:topic-3}")),
        ),
        (
            "plain, 10000 matches",
            "plain('english', 'iron', NULL, 10, 0)".to_string(),
        ),
        (
            "extended, no facets, 10000",
            format!("tuned({})", tuned("iron", false, "{}")),
        ),
        (
            "two facets, 10000",
            format!("tuned({})", tuned("iron", true, "{}")),
        ),
        (
            "two facets and a filter, 10000",
            format!("tuned({})", tuned("iron", true, "{topics:topic-3}")),
        ),
    ] {
        let mut ms = Vec::new();
        let mut plan = Vec::new();
        for _ in 0..7 {
            plan = engine_db::query(format!("EXPLAIN (ANALYZE, TIMING OFF) EXECUTE {call}"))
                .scalars::<String>(&mut tx)
                .await
                .unwrap();
            ms.push(
                plan.iter()
                    .find_map(|l| {
                        l.strip_prefix("Execution Time: ")?
                            .strip_suffix(" ms")?
                            .parse::<f64>()
                            .ok()
                    })
                    .unwrap(),
            );
        }
        ms.sort_by(f64::total_cmp);
        eprintln!("search page: {label}: {:.1} ms", ms[ms.len() / 2]);
        let plan = plan.join("\n");
        if call.contains("'rare'") {
            assert!(plan.contains("engine_search_tsv"), "{label}\n{plan}");
        }
        if label.contains("a filter") {
            assert!(plan.contains("engine_search_facets"), "{label}\n{plan}");
        }
    }
    drop(tx);
    t.cleanup().await;
}

/// Typo tolerance (docs: "Search"): the statements of a search that has hits
/// do not know the word list, and a look-up of near words in 50,000 reads its
/// index. Prints the medians, and what keeping the words adds to writing
/// 2,000 documents.
#[tokio::test(flavor = "multi_thread")]
async fn near_words_are_read_from_their_index() {
    use engine_search::sql;
    for s in [
        &sql::PAGE,
        &sql::PAGE_HEADLINE,
        &sql::PAGE_LOCALE,
        &sql::PAGE_HEADLINE_LOCALE,
        &sql::PAGE_TUNED,
        &sql::COUNT,
        &sql::COUNT_LOCALE,
    ] {
        for word in ["engine_search_words", "engine_search_near", "typos"] {
            assert!(!s.text.contains(word), "{} reads {word}", s.name);
        }
    }
    let Some(t) = TestDb::create("query_search_typos").await else {
        return;
    };
    migrate::apply(&t.db, &all_migrations()).await.unwrap();
    // Word i of 50,000: seven letters from a hash, the same in every run.
    let word = "translate(left(md5((i)::text), 7), '0123456789', 'ghijklmnop')";
    let docs = |from: i32, typos: bool| {
        format!(
            "INSERT INTO engine_search (content_type, item_id, title, body, typos)
             SELECT 'post', d, 'Iron note', (SELECT string_agg({word}, ' ')
                 FROM (SELECT (d * 7919 + w * 104729) % 50000 AS i
                     FROM generate_series(1, 200) w) x), {typos}
             FROM generate_series({from}, {from} + 1999) d"
        )
    };
    for (typos, from) in [(false, 1), (true, 2001)] {
        let started = std::time::Instant::now();
        engine_db::query(docs(from, typos))
            .execute(&t.db)
            .await
            .unwrap();
        eprintln!(
            "search words: 2000 documents, kept: {typos}: {} ms",
            started.elapsed().as_millis()
        );
    }
    engine_db::query(format!(
        "INSERT INTO engine_search_words SELECT '', {word}, 1 FROM generate_series(0, 49999) i
         ON CONFLICT DO NOTHING"
    ))
    .execute(&t.db)
    .await
    .unwrap();
    for table in ["engine_search", "engine_search_words"] {
        engine_db::query(format!("VACUUM ANALYZE {table}"))
            .execute(&t.db)
            .await
            .unwrap();
    }
    let mut tx = t.db.begin().await.unwrap();
    for (name, sql) in [("plain", sql::PAGE.text), ("near", sql::NEAR.text)] {
        engine_db::query(format!("PREPARE {name} AS {sql}"))
            .execute(&mut tx)
            .await
            .unwrap();
    }
    for (label, call) in [
        (
            "a page without hits",
            "plain('english', 'gardne', NULL, 10, 0)",
        ),
        (
            "near words of one word",
            "near('english', '{gardne}', NULL, 50)",
        ),
        (
            "near words of five",
            "near('english', '{gardne,wruoght,raillings,blaksmith,hamer}', NULL, 50)",
        ),
    ] {
        let (mut ms, mut plan) = (Vec::new(), String::new());
        for _ in 0..7 {
            let lines = engine_db::query(format!("EXPLAIN (ANALYZE, TIMING OFF) EXECUTE {call}"))
                .scalars::<String>(&mut tx)
                .await
                .unwrap();
            plan = lines.join("\n");
            let time = lines.iter().find_map(|l| {
                l.strip_prefix("Execution Time: ")?
                    .strip_suffix(" ms")?
                    .parse::<f64>()
                    .ok()
            });
            ms.push(time.unwrap());
        }
        ms.sort_by(f64::total_cmp);
        eprintln!("search typos: {label}: {:.2} ms", ms[ms.len() / 2]);
        if label.starts_with("near") {
            assert!(plan.contains("engine_search_words_near"), "{label}\n{plan}");
        }
    }
    drop(tx);
    t.cleanup().await;
}

/// No statement is left in SQLite's dialect (removed in 0.8: one SQL text
/// per statement, PostgreSQL's), and every name says where it lives.
#[test]
fn statements_are_postgresql_only() {
    for s in catalogue() {
        assert!(s.name.starts_with("engine_"), "{}", s.name);
        let lower = s.text.to_lowercase();
        for slip in [
            "json_each(",
            "sqlite_master",
            "strftime(",
            " glob ",
            "begin immediate",
            "autoincrement",
        ] {
            assert!(!lower.contains(slip), "{} uses `{slip}`", s.name);
        }
    }
}

/// Requests run as a login that may read and write rows and no more
/// (`engine_db::roles`): every statement outside the migration runner's
/// own is DML, so the request role can run it. A schema change belongs in
/// a migration (run by `engine migrate`, as the owner).
#[test]
fn every_runtime_statement_is_rows_only() {
    let runner: Vec<&str> = engine_db::migrate::sql::ALL
        .iter()
        .map(|s| s.name)
        .collect();
    let mut ddl = Vec::new();
    for s in catalogue() {
        if runner.contains(&s.name) {
            continue;
        }
        let first = s
            .text
            .split_whitespace()
            .next()
            .unwrap_or("")
            .to_ascii_uppercase();
        if !matches!(
            first.as_str(),
            "SELECT" | "INSERT" | "UPDATE" | "DELETE" | "WITH" | "VALUES"
            // Transaction control and session settings any login may use.
                | "SAVEPOINT" | "RELEASE" | "ROLLBACK" | "SET"
        ) {
            ddl.push(format!("{}: {first}", s.name));
        }
    }
    assert!(ddl.is_empty(), "not rows-only: {ddl:?}");
}
