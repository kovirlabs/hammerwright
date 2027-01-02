//! Search against the test database (skipped without
//! ENGINE_TEST_DATABASE_URL).

use engine_content::store::Actor;
use std::path::Path;
use std::sync::Arc;

use engine_content::schema::{self, SyncOptions};
use engine_content::store::{Changes, Status};
use engine_content::{ContentSite, Registry, Store};
use engine_db::migrate;
use engine_db::testing::TestDb;
use engine_search::{SearchConfig, SearchIndex};
use serde_json::json;

fn write(root: &Path, rel: &str, text: &str) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, text).unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn published_items_are_found_ranked_and_highlighted() {
    let Some(t) = TestDb::create("search_items").await else {
        return;
    };
    let d = tempfile::tempdir().unwrap();
    write(
        d.path(),
        "site.toml",
        "[site]\nname='T'\n[[routes]]\npath='/posts/{slug}/'\ntype='post'\ntemplate='post.html'\n",
    );
    write(d.path(), "templates/post.html", "{{ page.title }}");
    write(
        d.path(),
        "types/post.toml",
        "title_field='title'\n[[fields]]\nname='title'\ntype='text'\nrequired=true\n\
         [[fields]]\nname='body'\ntype='markdown'\n[[fields]]\nname='topics'\ntype='terms'\nvocabulary='topics'\n",
    );
    let reg = Registry::load(d.path()).unwrap();
    schema::sync(d.path(), &reg, SyncOptions::default()).unwrap();
    let mut all = engine_content::migrations();
    all.extend(engine_search::migrations());
    all.extend(migrate::site_migrations(d.path()).unwrap());
    migrate::apply(&t.db, &all).await.unwrap();
    let store = Store::new(t.db.clone(), Arc::new(reg));
    let cfg = engine_core::builder::load_config(d.path()).unwrap().0;
    let site = ContentSite::new(store.clone(), tokio::runtime::Handle::current(), &cfg).unwrap();
    let index = SearchIndex::new(t.db.clone(), site, SearchConfig::default()).unwrap();

    let mk = |title: &str, body: &str, status: Status| {
        Changes::default()
            .set("title", title)
            .set("body", body)
            .set("topics", json!(["Iron"]))
            .status(status)
    };
    let a = store
        .create(
            "post",
            &mk(
                "Wrought iron gates",
                "Forged by hand in the <b>smithy</b>.",
                Status::Published,
            ),
            &Actor::system("test"),
        )
        .await
        .unwrap();
    store
        .create(
            "post",
            &mk(
                "Garden notes",
                "The gate to the garden is iron, and old.",
                Status::Published,
            ),
            &Actor::system("test"),
        )
        .await
        .unwrap();
    store
        .create(
            "post",
            &mk("Secret iron draft", "Not for the public.", Status::Draft),
            &Actor::system("test"),
        )
        .await
        .unwrap();
    assert_eq!(
        index.reindex_all().await.unwrap(),
        2,
        "drafts are not indexed"
    );

    // Stemming: "gate" finds "gates" and "gate"; the title match ranks first.
    let r = index.search("gate", None, 10, 1).await.unwrap();
    assert_eq!(r.total, 2, "{r:?}");
    assert_eq!(r.hits[0].title, "Wrought iron gates");
    assert_eq!(r.hits[0].url.as_deref(), Some("/posts/wrought-iron-gates/"));
    // Snippets are escaped text with marks, never the stored markup.
    let all_snips: String = r.hits.iter().map(|h| h.snippet.clone()).collect();
    assert!(all_snips.contains("<mark>"), "{all_snips}");
    assert!(!all_snips.contains("<b>"), "{all_snips}");
    // Terms are searchable; drafts are not.
    assert_eq!(index.search("secret", None, 10, 1).await.unwrap().total, 0);
    // Query syntax is not an attack surface.
    for q in ["\"", "a OR", "NEAR(", "title:x*", "' OR 1=1 --", "-", "*"] {
        index.search(q, None, 10, 1).await.unwrap();
    }
    // Paging.
    let p2 = index.search("iron", None, 1, 2).await.unwrap();
    assert_eq!((p2.total, p2.pages, p2.hits.len()), (2, 2, 1));
    // An edit, then a reindex of that item; unpublishing removes it.
    store
        .update(
            "post",
            a.id,
            a.version,
            &Changes::default().set("title", "Railings"),
            &Actor::system("test"),
        )
        .await
        .unwrap();
    index.reindex_item("post", a.id).await.unwrap();
    assert_eq!(
        index.search("railings", None, 10, 1).await.unwrap().total,
        1
    );
    let cur = store
        .get("post", &engine_content::Key::Id(a.id), None)
        .await
        .unwrap()
        .unwrap();
    store
        .update(
            "post",
            a.id,
            cur.version,
            &Changes::default().status(Status::Draft),
            &Actor::system("test"),
        )
        .await
        .unwrap();
    index.reindex_item("post", a.id).await.unwrap();
    assert_eq!(
        index.search("railings", None, 10, 1).await.unwrap().total,
        0
    );
    assert_eq!(index.len().await.unwrap(), 1);
    t.cleanup().await;
}

/// The build stall of v0.7 (see DECISIONS.md, 2026-11-26): `engine build`
/// rewrote the whole search index in a logged table, several MB of WAL for
/// 1000 articles, so the build waited on PostgreSQL's WAL syncs and stalled
/// for seconds whenever the disk was slow to sync. Guard the three parts of
/// the fix: the index writes no WAL (unlogged), a reindex of a current index
/// rewrites no row, and an index emptied the way a crash empties unlogged
/// tables is refilled.
#[tokio::test(flavor = "multi_thread")]
async fn postgres_reindex_writes_no_wal_and_skips_unchanged_documents() {
    let Some(t) = TestDb::create("search_unlogged").await else {
        return;
    };
    let d = tempfile::tempdir().unwrap();
    write(
        d.path(),
        "site.toml",
        "[site]\nname='T'\n[[routes]]\npath='/posts/{slug}/'\ntype='post'\ntemplate='post.html'\n",
    );
    write(d.path(), "templates/post.html", "{{ page.title }}");
    write(
        d.path(),
        "types/post.toml",
        "title_field='title'\n[[fields]]\nname='title'\ntype='text'\nrequired=true\n\
         [[fields]]\nname='body'\ntype='markdown'\n",
    );
    let reg = Registry::load(d.path()).unwrap();
    schema::sync(d.path(), &reg, SyncOptions::default()).unwrap();
    let mut all = engine_content::migrations();
    all.extend(engine_search::migrations());
    all.extend(migrate::site_migrations(d.path()).unwrap());
    migrate::apply(&t.db, &all).await.unwrap();
    let store = Store::new(t.db.clone(), Arc::new(reg));
    let cfg = engine_core::builder::load_config(d.path()).unwrap().0;
    let site = ContentSite::new(store.clone(), tokio::runtime::Handle::current(), &cfg).unwrap();
    let index = SearchIndex::new(t.db.clone(), site, SearchConfig::default()).unwrap();
    let pg = t.db.pool();

    // The table, its indexes and its id sequence are all unlogged.
    let logged: Vec<(String, String)> = sqlx::query_as(
        "SELECT c.relname::text, c.relpersistence::text FROM pg_class c
         WHERE c.relname LIKE 'engine_search%' AND c.relkind IN ('r', 'i', 'S')
           AND c.relnamespace = 'public'::regnamespace AND c.relpersistence <> 'u'",
    )
    .fetch_all(pg)
    .await
    .unwrap();
    assert!(logged.is_empty(), "logged search relations: {logged:?}");

    let mut ids = Vec::new();
    for i in 0..30 {
        let it = store
            .create(
                "post",
                &Changes::default()
                    .set("title", format!("Forge note {i}"))
                    .set("body", format!("Hammer and anvil, number {i}."))
                    .status(Status::Published),
                &Actor::system("test"),
            )
            .await
            .unwrap();
        ids.push(it);
    }
    assert_eq!(index.ensure_built().await.unwrap(), Some(30));
    assert_eq!(index.ensure_built().await.unwrap(), None, "already built");
    let versions = || async {
        sqlx::query_scalar::<_, String>(
            "SELECT string_agg(item_id || ':' || xmin::text, ',' ORDER BY item_id)
             FROM engine_search",
        )
        .fetch_one(pg)
        .await
        .unwrap()
    };
    let before = versions().await;
    assert_eq!(index.reindex_all().await.unwrap(), 30);
    assert_eq!(versions().await, before, "a current index is not rewritten");

    // One edit, one unpublish: exactly those rows change.
    let a = &ids[3];
    store
        .update(
            "post",
            a.id,
            a.version,
            &Changes::default().set("title", "Railings"),
            &Actor::system("test"),
        )
        .await
        .unwrap();
    let b = &ids[4];
    store
        .update(
            "post",
            b.id,
            b.version,
            &Changes::default().status(Status::Draft),
            &Actor::system("test"),
        )
        .await
        .unwrap();
    assert_eq!(index.reindex_all().await.unwrap(), 29);
    let after = versions().await;
    let changed: Vec<&str> = before
        .split(',')
        .filter(|row| !after.split(',').any(|r| r == *row))
        .collect();
    assert_eq!(
        changed.len(),
        2,
        "only the edited and the removed: {changed:?}"
    );
    assert_eq!(
        index.search("railings", None, 10, 1).await.unwrap().total,
        1
    );
    assert_eq!(index.len().await.unwrap(), 29);

    // A crash empties unlogged tables; the engine refills the index.
    sqlx::query("TRUNCATE engine_search")
        .execute(pg)
        .await
        .unwrap();
    assert_eq!(index.ensure_built().await.unwrap(), Some(29));
    assert_eq!(
        index.search("hammer", None, 100, 1).await.unwrap().total,
        29
    );
    t.cleanup().await;
}

/// Snippets are cut in the engine (`snippet.rs`) from the text the page of
/// results brings back: the words it marks are the words PostgreSQL's own
/// `ts_headline` marks, the ranking, total and paging stay PostgreSQL's,
/// one statement answers a page, the tsvector stays in its row, and the
/// query can use the GIN index.
#[tokio::test(flavor = "multi_thread")]
async fn postgres_snippets_match_ts_headline() {
    use engine_search::snippet::{Language, Snippets, query_lexemes};
    let Some(t) = TestDb::create("search_snippets").await else {
        return;
    };
    let d = tempfile::tempdir().unwrap();
    write(
        d.path(),
        "site.toml",
        "[site]\nname='T'\n[[routes]]\npath='/posts/{slug}/'\ntype='post'\ntemplate='post.html'\n",
    );
    write(d.path(), "templates/post.html", "{{ page.title }}");
    write(
        d.path(),
        "types/post.toml",
        "title_field='title'\n[[fields]]\nname='title'\ntype='text'\nrequired=true\n\
         [[fields]]\nname='body'\ntype='markdown'\n",
    );
    let reg = Registry::load(d.path()).unwrap();
    schema::sync(d.path(), &reg, SyncOptions::default()).unwrap();
    let mut all = engine_content::migrations();
    all.extend(engine_search::migrations());
    all.extend(migrate::site_migrations(d.path()).unwrap());
    migrate::apply(&t.db, &all).await.unwrap();
    let store = Store::new(t.db.clone(), Arc::new(reg));
    let cfg = engine_core::builder::load_config(d.path()).unwrap().0;
    let site = ContentSite::new(store.clone(), tokio::runtime::Handle::current(), &cfg).unwrap();
    let pg = t.db.pool().clone();

    let bodies = [
        "The smiths were forging railings; a forged gate hung on hinges, and the \
         forge's bellows roared. Ironwork, irons and IRON: quenching, tempered, tempering.",
        "Running, ran and runs. Studies, studying, studied! Happily, happiness and \
         happy cats, cat's whiskers. Generously generous generations of generators.",
        "Numbers 1990 and 3.14, e-mail me@example.org, well-known hand-forged nails, \
         don't won't O'Brien's. Café naïve résumé, déjà vu.",
    ];
    for (i, body) in bodies.iter().enumerate() {
        store
            .create(
                "post",
                &Changes::default()
                    .set("title", format!("Note {i}"))
                    .set("body", *body)
                    .status(Status::Published),
                &Actor::system("test"),
            )
            .await
            .unwrap();
    }
    let index = SearchIndex::new(t.db.clone(), site.clone(), SearchConfig::default()).unwrap();
    assert_eq!(index.reindex_all().await.unwrap(), 3);
    let queries = [
        "forge",
        "iron",
        "gate hinge",
        "quench temper",
        "run",
        "study",
        "happy",
        "cat",
        "generous",
        "generation",
        "1990",
        "known",
        "nail",
        "brien",
        "cafe",
        "café",
        "naive",
        "\"forged gate\"",
        "iron -railings",
        "bellows or whiskers",
    ];
    let lang = Language::for_config("english").unwrap();
    for q in queries {
        let lexemes: String =
            sqlx::query_scalar("SELECT websearch_to_tsquery('english', $1)::text")
                .bind(q)
                .fetch_one(&pg)
                .await
                .unwrap();
        for body in &bodies {
            let text: String =
                sqlx::query_scalar("SELECT body FROM engine_search WHERE body LIKE $1 || '%'")
                    .bind(&body[..20])
                    .fetch_one(&pg)
                    .await
                    .unwrap();
            let theirs: String = sqlx::query_scalar(
                "SELECT ts_headline('english', $1, websearch_to_tsquery('english', $2),
                     'HighlightAll=true, StartSel=<<, StopSel=>>')",
            )
            .bind(&text)
            .bind(q)
            .fetch_one(&pg)
            .await
            .unwrap();
            let mut theirs: Vec<String> = theirs
                .split("<<")
                .skip(1)
                .map(|p| p.split(">>").next().unwrap().to_lowercase())
                .collect();
            let mut ours = Snippets::new(lang, query_lexemes(&lexemes)).marked_words(&text);
            theirs.sort();
            ours.sort();
            // ts_headline also marks negated words (`-railings`); the
            // engine marks only the words searched for.
            let negated: Vec<String> = lexemes
                .split("!'")
                .skip(1)
                .filter_map(|p| p.split('\'').next())
                .map(str::to_string)
                .collect();
            if !negated.is_empty() {
                let neg = Snippets::new(lang, negated).marked_words(&text);
                theirs.retain(|w| !neg.contains(w));
            }
            // ts_headline marks phrase words only where the phrase holds;
            // the engine marks each positive lexeme wherever it occurs, so
            // it may mark more, never less.
            if q.contains('"') {
                assert!(
                    theirs.iter().all(|w| ours.contains(w)),
                    "{q}: {theirs:?} {ours:?}"
                );
            } else {
                assert_eq!(ours, theirs, "query {q:?} on {:?}", &text[..30]);
            }
        }
    }

    // Results: the snippet has the marks, the total and paging hold, and a
    // page past the end still knows the total.
    // "forging" finds the smiths (forging, forged, forge's) and the
    // hand-forged nails.
    let r = index.search("forging", None, 10, 1).await.unwrap();
    assert_eq!(r.total, 2, "{r:?}");
    let smiths = r
        .hits
        .iter()
        .find(|h| h.snippet.contains("<mark>forging</mark>"))
        .unwrap_or_else(|| panic!("{r:?}"));
    assert!(smiths.snippet.contains("<mark>forge</mark>"), "{smiths:?}");
    let r = index.search("note", None, 1, 2).await.unwrap();
    assert_eq!((r.total, r.pages, r.hits.len()), (3, 3, 1));
    // The title matched, the text did not: the text's first words.
    assert!(
        r.hits[0].snippet.split_whitespace().count() <= 24,
        "{:?}",
        r.hits[0]
    );
    let r = index.search("note", None, 10, 7).await.unwrap();
    assert_eq!((r.total, r.pages, r.hits.len()), (3, 1, 0));

    // A configuration the engine has no stemmer for: `ts_headline` cuts.
    sqlx::query("CREATE TEXT SEARCH CONFIGURATION wr_test_cfg (COPY = english)")
        .execute(&pg)
        .await
        .unwrap();
    let custom = SearchIndex::new(
        t.db.clone(),
        site,
        SearchConfig {
            language: "wr_test_cfg".into(),
            ..SearchConfig::default()
        },
    )
    .unwrap();
    assert_eq!(custom.reindex_all().await.unwrap(), 3);
    let r = custom.search("forging", None, 10, 1).await.unwrap();
    assert_eq!(r.total, 2, "{r:?}");
    assert!(
        r.hits
            .iter()
            .any(|h| h.snippet.contains("<mark>forging</mark>")),
        "{r:?}"
    );

    // The tsvector is kept in the row (ranking reads it for every match).
    let storage: String = sqlx::query_scalar(
        "SELECT attstorage::text FROM pg_attribute
         WHERE attrelid = 'engine_search'::regclass AND attname = 'tsv'",
    )
    .fetch_one(&pg)
    .await
    .unwrap();
    assert_eq!(storage, "m");
    // The query shape can use the GIN index (on a table this small the
    // planner rightly prefers a scan, so scans are switched off to ask).
    let mut c = pg.acquire().await.unwrap();
    sqlx::query("SET enable_seqscan = off")
        .execute(&mut *c)
        .await
        .unwrap();
    let plan: Vec<String> = sqlx::query_scalar(
        "EXPLAIN SELECT s.item_id, ts_rank(s.tsv, q), count(*) OVER ()
         FROM engine_search s, websearch_to_tsquery('english'::regconfig, 'anvil') q
         WHERE s.tsv @@ q AND (NULL::text IS NULL OR s.content_type = NULL::text)
         ORDER BY 2 DESC LIMIT 10",
    )
    .fetch_all(&mut *c)
    .await
    .unwrap();
    assert!(
        plan.iter().any(|l| l.contains("engine_search_tsv")),
        "{plan:#?}"
    );
    drop(c);
    t.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_multilingual_site_searches_one_language_with_its_configuration() {
    let Some(t) = TestDb::create("search_locales").await else {
        return;
    };
    let d = tempfile::tempdir().unwrap();
    write(
        d.path(),
        "site.toml",
        "[site]\nname='T'\n[i18n]\nlocales=['en','pl']\n\
         [[routes]]\npath='/posts/{slug}/'\ntype='post'\ntemplate='post.html'\n",
    );
    write(d.path(), "templates/post.html", "{{ page.title }}");
    write(
        d.path(),
        "types/post.toml",
        "translatable=true\ntitle_field='title'\n[[fields]]\nname='title'\ntype='text'\n\
         required=true\n[[fields]]\nname='body'\ntype='markdown'\n",
    );
    let reg = Registry::load(d.path()).unwrap();
    schema::sync(d.path(), &reg, SyncOptions::default()).unwrap();
    let mut all = engine_content::migrations();
    all.extend(engine_search::migrations());
    all.extend(migrate::site_migrations(d.path()).unwrap());
    migrate::apply(&t.db, &all).await.unwrap();
    let store = Store::new(t.db.clone(), Arc::new(reg));
    let cfg = engine_core::builder::load_config(d.path()).unwrap().0;
    let site = ContentSite::new(store.clone(), tokio::runtime::Handle::current(), &cfg).unwrap();
    let index = SearchIndex::new(t.db.clone(), site, SearchConfig::default()).unwrap();
    let en = store
        .create(
            "post",
            &Changes::default()
                .set("title", "Wrought iron gates")
                .set("body", "The gates were forged by hand.")
                .status(Status::Published),
            &Actor::system("test"),
        )
        .await
        .unwrap();
    let pl = store
        .create_translation("post", en.id, "pl", &Actor::system("test"))
        .await
        .unwrap();
    store
        .update(
            "post",
            pl.id,
            pl.version,
            &Changes::default()
                .set("title", "Bramy z żelaza")
                .set("body", "Bramy wykuto ręcznie z żelaza.")
                .status(Status::Published),
            &Actor::system("test"),
        )
        .await
        .unwrap();
    assert_eq!(index.reindex_all().await.unwrap(), 2);
    // Each language is stemmed with its own configuration: English's
    // stemmer, Polish with none (PostgreSQL ships no Polish one).
    assert_eq!(index.config_of(Some("en")), "english");
    assert_eq!(index.config_of(Some("pl")), "simple");
    let lang: String = engine_db::query("SELECT lang::text FROM engine_search WHERE locale = 'pl'")
        .scalar(&t.db)
        .await
        .unwrap();
    assert_eq!(lang, "simple");
    // A search in Polish finds the Polish item only; in English, the
    // English one (`forged` stems to `forg`).
    let r = index
        .search_in("żelaza", None, 10, 1, Some("pl"))
        .await
        .unwrap();
    assert_eq!(r.total, 1, "{r:?}");
    assert_eq!(r.hits[0].title, "Bramy z żelaza");
    assert_eq!(
        r.hits[0].url.as_deref(),
        Some("/pl/posts/wrought-iron-gates/")
    );
    let r = index
        .search_in("żelaza", None, 10, 1, Some("en"))
        .await
        .unwrap();
    assert_eq!(r.total, 0, "{r:?}");
    let r = index
        .search_in("forging", None, 10, 1, Some("en"))
        .await
        .unwrap();
    assert_eq!(r.total, 1, "{r:?}");
    assert_eq!(r.hits[0].title, "Wrought iron gates");
    // Past the last page the count still names the language's matches.
    let r = index
        .search_in("bramy", None, 10, 3, Some("pl"))
        .await
        .unwrap();
    assert_eq!((r.total, r.hits.len()), (1, 0));
    t.cleanup().await;
}

/// A site with a vocabulary (`topics`), a choice field (`level`) and two
/// types, and its index with the given `[search]` settings.
struct Shop {
    t: TestDb,
    store: Store,
    site: ContentSite,
    _dir: tempfile::TempDir,
}

impl Shop {
    async fn new(name: &str, i18n: &str) -> Option<Shop> {
        let t = TestDb::create(name).await?;
        let d = tempfile::tempdir().unwrap();
        write(
            d.path(),
            "site.toml",
            &format!(
                "[site]\nname='T'\n{i18n}\n\
                 [[routes]]\npath='/posts/{{slug}}/'\ntype='post'\ntemplate='post.html'\n\
                 [[routes]]\npath='/guides/{{slug}}/'\ntype='guide'\ntemplate='post.html'\n"
            ),
        );
        write(d.path(), "templates/post.html", "{{ page.title }}");
        let fields = "title_field='title'\n[[fields]]\nname='title'\ntype='text'\nrequired=true\n\
             [[fields]]\nname='body'\ntype='markdown'\n\
             [[fields]]\nname='topics'\ntype='terms'\nvocabulary='topics'\n\
             [[fields]]\nname='level'\nlabel='Skill level'\ntype='select'\n\
             options=['starter','for experts: 100% \"hard\"']\n";
        let tr = if i18n.is_empty() {
            ""
        } else {
            "translatable=true\n"
        };
        write(d.path(), "types/post.toml", &format!("{tr}{fields}"));
        write(d.path(), "types/guide.toml", &format!("{tr}{fields}"));
        let reg = Registry::load(d.path()).unwrap();
        schema::sync(d.path(), &reg, SyncOptions::default()).unwrap();
        let mut all = engine_content::migrations();
        all.extend(engine_search::migrations());
        all.extend(migrate::site_migrations(d.path()).unwrap());
        migrate::apply(&t.db, &all).await.unwrap();
        let store = Store::new(t.db.clone(), Arc::new(reg));
        let cfg = engine_core::builder::load_config(d.path()).unwrap().0;
        let site =
            ContentSite::new(store.clone(), tokio::runtime::Handle::current(), &cfg).unwrap();
        Some(Shop {
            t,
            store,
            site,
            _dir: d,
        })
    }

    fn try_index(&self, settings: &str) -> anyhow::Result<SearchIndex> {
        let table: toml::Table = toml::from_str(settings).unwrap();
        let cfg = SearchConfig::from_site(Some(&table))?;
        SearchIndex::new(self.t.db.clone(), self.site.clone(), cfg)
    }

    fn index(&self, settings: &str) -> SearchIndex {
        self.try_index(settings).unwrap()
    }

    async fn add(
        &self,
        ty: &str,
        title: &str,
        body: &str,
        topics: &[&str],
        level: &str,
        status: Status,
    ) -> engine_content::store::Item {
        let mut c = Changes::default()
            .set("title", title)
            .set("body", body)
            .set("topics", json!(topics))
            .status(status);
        if !level.is_empty() {
            c = c.set("level", level);
        }
        self.store
            .create(ty, &c, &Actor::system("test"))
            .await
            .unwrap()
    }
}

impl Shop {
    /// Change a post as it stands now (a concurrent change may win).
    async fn change(&self, id: i64, c: Changes) {
        let key = engine_content::Key::Id(id);
        let now = self.store.get("post", &key, None).await.unwrap().unwrap();
        let by = Actor::system("test");
        let _ = self.store.update("post", id, now.version, &c, &by).await;
    }
}

const HARD: &str = "for experts: 100% \"hard\"";

fn pairs(f: &[(&str, &str)]) -> Vec<(String, String)> {
    f.iter()
        .map(|(a, b)| (a.to_string(), b.to_string()))
        .collect()
}

async fn find(
    index: &SearchIndex,
    q: &str,
    filters: &[(&str, &str)],
    locale: Option<&str>,
) -> engine_search::Results {
    index
        .find(&engine_search::Request {
            q,
            limit: 10,
            page: 1,
            locale,
            filters: &pairs(filters),
            ..Default::default()
        })
        .await
        .unwrap()
}

/// `value=count` of a facet, in its order.
fn counts(r: &engine_search::Results, facet: &str) -> String {
    let f = r.facets.iter().find(|f| f.name == facet);
    let v: Vec<String> = f
        .iter()
        .flat_map(|f| &f.values)
        .map(|v| format!("{}={}", v.value, v.count))
        .collect();
    v.join(" ")
}

fn titles(r: &engine_search::Results) -> Vec<&str> {
    r.hits.iter().map(|h| h.title.as_str()).collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn facets_filter_and_count_published_items() {
    use Status::{Draft, Published};
    let Some(s) = Shop::new("search_facets", "").await else {
        return;
    };
    let a = s
        .add(
            "post",
            "Iron gates",
            "x",
            &["Forging", "Gates & doors"],
            "starter",
            Published,
        )
        .await;
    s.add("post", "Iron nails", "x", &["Forging"], HARD, Published)
        .await;
    s.add(
        "guide",
        "Iron doors",
        "x",
        &["Gates & doors"],
        "",
        Published,
    )
    .await;
    s.add(
        "post",
        "Iron merger",
        "x",
        &["Secret merger", "Forging"],
        "starter",
        Draft,
    )
    .await;
    s.add("post", "Oak table", "x", &["Wood"], "starter", Published)
        .await;
    let index = s.index("facets = ['topics', 'level']");
    assert_eq!(index.reindex_all().await.unwrap(), 4);

    // Counts are the query's, of published items; choices keep the field's
    // order, labels come from the term and the field.
    let r = find(&index, "iron", &[], None).await;
    assert_eq!(r.total, 3);
    assert_eq!(counts(&r, "topics"), "forging=2 gates-and-doors=2");
    assert_eq!(counts(&r, "level"), format!("starter=1 {HARD}=1"));
    assert_eq!(r.facets[0].values[1].label, "Gates & doors");
    assert_eq!(r.facets[1].label, "Skill level");

    // A filter narrows the results and the other facets' counts; its own
    // facet still says what another choice would show.
    let r = find(&index, "iron", &[("topics", "forging")], None).await;
    assert_eq!(r.total, 2);
    assert_eq!(counts(&r, "topics"), "forging=2 gates-and-doors=2");
    assert_eq!(r.facets[0].selected.as_deref(), Some("forging"));
    let r = find(&index, "iron", &[("topics", "gates-and-doors")], None).await;
    assert_eq!((r.total, counts(&r, "level")), (2, "starter=1".into()));
    let r = find(
        &index,
        "iron",
        &[("topics", "forging"), ("level", HARD)],
        None,
    )
    .await;
    assert_eq!(titles(&r), ["Iron nails"]);
    assert_eq!(counts(&r, "topics"), "forging=1");
    // No result: the facets are still there to choose another value from.
    let r = find(&index, "iron", &[("topics", "wood")], None).await;
    assert_eq!(r.total, 0);
    assert_eq!(counts(&r, "topics"), "forging=2 gates-and-doors=2 wood=0");
    // Past the last page: the total and the facets.
    let r = index
        .find(&engine_search::Request {
            q: "iron",
            limit: 2,
            page: 9,
            filters: &pairs(&[("topics", "forging")]),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!((r.total, r.pages, r.hits.len()), (2, 1, 0));
    assert_eq!(counts(&r, "topics"), "forging=2 gates-and-doors=2");

    // Unknown names and values are ignored, and nothing in them is SQL. A
    // term only a draft has is as unknown as one nobody has.
    let long = "x".repeat(100_000);
    for (n, v) in [
        ("nope", "forging"),
        ("topics", "secret-merger"),
        ("topics", "nobody-has-this"),
        ("topics", "forging'; DROP TABLE engine_search; --"),
        ("topics", "{forging,wood}"),
        ("topics", "forging\u{0}"),
        ("topics", "forging\u{1f}topics:wood"),
        ("topics", ""),
        ("topics", &long),
        ("level", "expert"),
        ("level", "%"),
        ("content_type", "guide"),
    ] {
        let r = find(&index, "iron", &[(n, v)], None).await;
        assert_eq!(r.total, 3, "{n}={}", &v[..v.len().min(40)]);
        assert!(r.facets.iter().all(|f| f.selected.is_none()), "{n}");
        let all = format!("{:?}", r.facets);
        assert!(!all.contains("merger"), "{all}");
    }

    // The single-item path writes the same values as the bulk one, and a
    // current index is not rewritten.
    let stored = || async {
        sqlx::query_scalar::<_, String>(
            "SELECT string_agg(item_id || content_type || COALESCE(facets::text, '-'), ';'
                ORDER BY content_type, item_id) FROM engine_search",
        )
        .fetch_one(s.t.db.pool())
        .await
        .unwrap()
    };
    let bulk = stored().await;
    sqlx::query("UPDATE engine_search SET facets = NULL")
        .execute(s.t.db.pool())
        .await
        .unwrap();
    for id in 1..=5 {
        index.reindex_item("post", id).await.unwrap();
        index.reindex_item("guide", id).await.unwrap();
    }
    assert_eq!(stored().await, bulk);
    s.store
        .update(
            "post",
            a.id,
            a.version,
            &Changes::default().set("topics", json!(["Wood"])),
            &Actor::system("test"),
        )
        .await
        .unwrap();
    index.reindex_item("post", a.id).await.unwrap();
    let r = find(&index, "iron", &[], None).await;
    assert_eq!(counts(&r, "topics"), "forging=1 gates-and-doors=1 wood=1");

    // Settings that fit nothing are refused.
    for bad in [
        "facets = ['nope']",
        "facets = ['title']",
        "facets = ['q']",
        "facets = ['topics', 'topics']",
        "facets = ['a','b','c','d','e','f','g','h','i']",
        "[relevance.types]\nnope = 2.0",
        "[synonyms]\npl = ['a, b']",
    ] {
        assert!(s.try_index(bad).is_err(), "{bad}");
    }

    // The down step takes the column and its index away again.
    let migrations = {
        let mut m = engine_content::migrations();
        m.extend(engine_search::migrations());
        m.extend(migrate::site_migrations(s._dir.path()).unwrap());
        m
    };
    let down = migrations
        .iter()
        .find(|m| m.id == "search/0005_facets")
        .and_then(|m| m.down.clone());
    let Some(migrate::Step::Sql(down)) = down else {
        panic!("no down step");
    };
    sqlx::raw_sql(sqlx::AssertSqlSafe(down))
        .execute(s.t.db.pool())
        .await
        .unwrap();
    let left: i64 = sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM information_schema.columns
                 WHERE table_name = 'engine_search' AND column_name = 'facets')
              + (SELECT count(*) FROM pg_class WHERE relname = 'engine_search_facets')",
    )
    .fetch_one(s.t.db.pool())
    .await
    .unwrap();
    assert_eq!(left, 0);
    s.t.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_multilingual_site_counts_and_expands_in_the_pages_language() {
    let Some(s) = Shop::new("search_facets_i18n", "[i18n]\nlocales=['en','pl']").await else {
        return;
    };
    let en = s
        .add(
            "post",
            "Radio repair",
            "x",
            &["Forging"],
            "",
            Status::Published,
        )
        .await;
    s.add("post", "Radio waves", "x", &["Wood"], "", Status::Published)
        .await;
    let pl = s
        .store
        .create_translation("post", en.id, "pl", &Actor::system("test"))
        .await
        .unwrap();
    s.store
        .update(
            "post",
            pl.id,
            pl.version,
            &Changes::default()
                .set("title", "Radio i kanapa")
                .set("topics", json!(["Forging"]))
                .status(Status::Published),
            &Actor::system("test"),
        )
        .await
        .unwrap();
    let index = s.index("facets = ['topics']\n[synonyms]\npl = ['sofa, kanapa']");
    index.reindex_all().await.unwrap();
    let r = find(&index, "radio", &[], Some("en")).await;
    assert_eq!(
        (r.total, counts(&r, "topics")),
        (2, "forging=1 wood=1".into())
    );
    let r = find(&index, "radio", &[], Some("pl")).await;
    assert_eq!((r.total, counts(&r, "topics")), (1, "forging=1".into()));
    let r = find(&index, "radio", &[("topics", "wood")], Some("pl")).await;
    assert_eq!(
        (r.total, counts(&r, "topics")),
        (0, "forging=1 wood=0".into())
    );
    // Each language has its own synonyms.
    assert_eq!(find(&index, "sofa", &[], Some("pl")).await.total, 1);
    assert_eq!(find(&index, "sofa", &[], Some("en")).await.total, 0);
    s.t.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn synonyms_apply_to_the_query_without_a_reindex() {
    let Some(s) = Shop::new("search_synonyms", "").await else {
        return;
    };
    let p = Status::Published;
    s.add("post", "One", "A red couch by the window.", &[], "", p)
        .await;
    s.add("post", "Two", "The sofa bed.", &[], "", p).await;
    s.add("post", "Three", "Hotels in New York City.", &[], "", p)
        .await;
    s.add("post", "Four", "York has a new hotel.", &[], "", p)
        .await;
    s.index("").reindex_all().await.unwrap();
    let list = "[synonyms]\nen = ['sofa, couch', 'nyc => new york', 'settee => sofa']";
    let index = s.index(list);
    let total = |q: &'static str| {
        let index = &index;
        async move { find(index, q, &[], None).await.total }
    };
    assert_eq!(find(&s.index(""), "sofas", &[], None).await.total, 1);
    let r = find(&index, "sofas", &[], None).await;
    assert_eq!(r.total, 2, "{r:?}");
    assert!(
        r.hits
            .iter()
            .any(|h| h.snippet.contains("<mark>couch</mark>")),
        "{r:?}"
    );
    // One way; a phrase synonym is a phrase.
    assert_eq!(total("settee").await, 1);
    let r = find(&index, "nyc", &[], None).await;
    assert_eq!(titles(&r), ["Three"]);
    assert!(r.hits[0].snippet.contains("<mark>New</mark>"), "{r:?}");
    assert_eq!(total("new york").await, 2);
    // Quotes, `or` and `-word` as before, with and without synonyms.
    assert_eq!(total("\"sofa\"").await, 1, "a quoted word is that word");
    assert_eq!(total("sofa -red").await, 1);
    assert_eq!(total("sofa -couch").await, 1);
    assert_eq!(total("sofa \"by the window\"").await, 1);
    assert_eq!(total("sofa or york").await, 4);
    // A configuration the engine has no stemmer for: `ts_headline` marks.
    sqlx::query("CREATE TEXT SEARCH CONFIGURATION wr_syn_cfg (COPY = english)")
        .execute(s.t.db.pool())
        .await
        .unwrap();
    let custom = s.index(&format!("language = 'wr_syn_cfg'\n{list}"));
    let r = find(&custom, "sofa", &[], None).await;
    assert!(
        r.hits
            .iter()
            .any(|h| h.snippet.contains("<mark>couch</mark>")),
        "{r:?}"
    );

    // Very long and hostile queries: cut, bounded, never an error.
    for q in [
        "sofa ".repeat(20_000),
        "sofa' | 'x ".repeat(50),
        "\\' sofa & !( ".repeat(50),
        "sofa \"".into(),
        "sofa or".into(),
        "- - sofa or or -".into(),
        "sofa:* <-> \u{0} (((".into(),
        "sofa the".into(),
    ] {
        find(&index, &q, &[], None).await;
    }

    // The engine reads a query as PostgreSQL does.
    for q in [
        "iron gates",
        "\"iron gates\" -rust or wood",
        "iron or",
        "or iron",
        "iron OR gates or nails",
        "iron order",
        "iron or-else",
        "hand-forged it's 3.14",
        "a & b | c ! (d)",
        "iron -\"red rust\" x",
        "iron \"unclosed phrase",
        "iron\"gates\"wood",
        "the sofa of the year",
        "https://example.org/a?b=c me@example.org",
        "żelazo ärger",
        "a1|b1 c1&d1 e1(f1)g1 h1!i1 j1:k1 l1<m1 n1>o1 p1*",
        "b1\\c1 d1'e1 'f1 g1'",
        "b1 or:c1 or(d1 or -e1 or \"f1",
        "b1 or :",
        "- b1 -(c1 -:d1 !e1 -\"\" f1",
        "b1 <-> c1 <2> d1",
    ] {
        let (theirs, ours): (String, String) = sqlx::query_as(
            "SELECT websearch_to_tsquery('english', $1)::text, to_tsquery('english', $2)::text",
        )
        .bind(q)
        .bind(engine_search::synonyms::rewritten(q))
        .fetch_one(s.t.db.pool())
        .await
        .unwrap();
        assert_eq!(ours, theirs, "{q}");
    }
    s.t.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn relevance_changes_the_order_only_when_it_is_set() {
    let Some(s) = Shop::new("search_relevance", "").await else {
        return;
    };
    let p = Status::Published;
    let none: &[&str] = &[];
    s.add("post", "Anvil", "Nothing else here.", none, "", p)
        .await;
    s.add(
        "guide",
        "Tools",
        "The anvil, and the anvil's horn, and an anvil.",
        none,
        "",
        p,
    )
    .await;
    for i in 0..12 {
        let (ty, body) = match i % 3 {
            0 => ("post", "An anvil."),
            1 => ("guide", "An anvil and another anvil."),
            _ => ("post", "Some words, then more of them, then an anvil."),
        };
        s.add(ty, &format!("Note {i}"), body, &["Forging"], "", p)
            .await;
    }
    let plain = s.index("");
    plain.reindex_all().await.unwrap();
    // Dates a year apart, two of them the same, one missing.
    sqlx::query(
        "UPDATE engine_search SET published_at = CASE WHEN item_id % 7 = 3 THEN NULL
            ELSE now() - make_interval(years => (item_id / 2)::int) END",
    )
    .execute(s.t.db.pool())
    .await
    .unwrap();

    // The extended statement with every setting at its default (a facet
    // sends the search there) gives exactly the plain one's pages.
    let tuned = s.index("facets = ['topics']\n[relevance]\ntitle = 1.0\nbody = 0.4\nnewer = 0.0");
    for q in [
        "anvil",
        "anvil -words",
        "anvil or tools",
        "\"another anvil\"",
        "nothing",
    ] {
        for page in 1..=5 {
            let a = plain.search(q, None, 4, page).await.unwrap();
            let b = tuned.search(q, None, 4, page).await.unwrap();
            assert_eq!(a.hits, b.hits, "{q} page {page}");
            assert_eq!((a.total, a.pages), (b.total, b.pages), "{q} page {page}");
        }
    }

    let first = |settings: &'static str| {
        let index = s.index(settings);
        async move { find(&index, "anvil", &[], None).await.hits[0].clone() }
    };
    assert_eq!(first("").await.title, "Anvil");
    assert_eq!(
        first("[relevance]\ntitle = 0.1\nbody = 1.0").await.title,
        "Tools"
    );
    assert_eq!(
        first("[relevance.types]\nguide = 5.0").await.content_type,
        "guide"
    );
    let newest = first("[relevance]\nnewer = 10.0\nnewer_half_life = 1").await;
    let date: String = sqlx::query_scalar(
        "SELECT to_char(max(published_at) AT TIME ZONE 'UTC', 'YYYY-MM-DD') FROM engine_search",
    )
    .fetch_one(s.t.db.pool())
    .await
    .unwrap();
    assert!(newest.published_at.unwrap().starts_with(&date));

    // The explanation multiplies out to the rank.
    let index = s.index("[relevance]\nnewer = 2.0\n[relevance.types]\nguide = 3.0");
    let r = find(&index, "anvil", &[], None).await;
    let req = engine_search::Request {
        q: "anvil",
        ..Default::default()
    };
    let why = index.why(&req, &r.hits).await.unwrap();
    assert_eq!(why.len(), r.hits.len());
    for (h, w) in r.hits.iter().zip(&why) {
        assert_eq!((h.id, &h.content_type), (w.item_id, &w.content_type));
        // `now()` moved a little between the two statements.
        let rank = w.words * w.type_boost * w.newer;
        assert!((h.rank - rank).abs() < 1e-4, "{h:?} {w:?}");
    }
    s.t.cleanup().await;
}

/// The component's links: every one keeps the query, the other facets and
/// the page's language (they are relative), and is escaped.
#[tokio::test(flavor = "multi_thread")]
async fn the_results_component_links_to_the_facets() {
    use engine_core::builder::SiteExtension;
    let Some(s) = Shop::new("search_component", "").await else {
        return;
    };
    for i in 0..12 {
        s.add(
            "post",
            &format!("Iron {i}"),
            "x",
            &["Forging"],
            HARD,
            Status::Published,
        )
        .await;
    }
    let index = s.index("facets = ['topics', 'level']");
    index.reindex_all().await.unwrap();
    let ext = engine_search::SearchExtension::new(index, tokio::runtime::Handle::current());
    let html = tokio::task::spawn_blocking(move || {
        let mut env = minijinja::Environment::new();
        ext.extend_env(&mut env);
        env.add_function("t", |k: String, kw: minijinja::value::Kwargs| {
            let v: Option<String> = kw.get("vocabulary").unwrap_or_default();
            kw.args().for_each(|a| drop(kw.get::<minijinja::Value>(a)));
            format!("{k} {}", v.unwrap_or_default())
        });
        env.add_filter("date", |v: String| v);
        let src = engine_search::ext::COMPONENTS
            .get_file("components/search_results.html")
            .unwrap();
        env.add_template("r.html", src.contents_utf8().unwrap())
            .unwrap();
        env.get_template("r.html")
            .unwrap()
            .render(minijinja::context! {
                request => minijinja::context! {
                    args => minijinja::context! {
                        q => "iron \"&<x> or iron", topics => "forging", level => "<script>",
                        other => "kept out",
                    }
                }
            })
            .unwrap()
    })
    .await
    .unwrap();
    let q = "?q=iron%20%22%26%3Cx%3E%20or%20iron";
    let hard = "for%20experts%3A%20100%25%20%22hard%22";
    for want in [
        format!("href=\"{q}\""),
        format!("href=\"{q}&amp;topics=forging&amp;level={hard}\""),
        format!("href=\"{q}&amp;topics=forging&amp;page=2\""),
        format!("href=\"{q}&amp;topics=forging\" aria-current=\"true\">forging")
            .replace(">forging", ">Forging"),
        "aria-label=\"filter-by Skill level\"".into(),
    ] {
        assert!(html.contains(&want), "{want}\n{html}");
    }
    assert!(!html.contains("script") && !html.contains("kept"), "{html}");
    s.t.cleanup().await;
}

/// The word list as `locale/word=documents`, sorted.
async fn words(db: &engine_db::Db) -> Vec<String> {
    engine_db::query(
        "SELECT locale || '/' || word || '=' || docs FROM engine_search_words ORDER BY 1",
    )
    .scalars(db)
    .await
    .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn typos_are_corrected_only_when_nothing_is_found() {
    let Some(s) = Shop::new("search_typos", "").await else {
        return;
    };
    let index = s.index("facets = ['topics']\n[synonyms]\nen = ['couch, sofa']");
    for (title, body) in [
        ("Wrought iron gates", "Forged by hand in the smithy, 1851."),
        ("Garden railings", "The blacksmith forged iron railings."),
        ("A coach house", "Well-known doors."),
    ] {
        s.add("post", title, body, &["Forging"], "", Status::Published)
            .await;
    }
    index.reindex_all().await.unwrap();
    for (typed, query, total) in [
        ("wruoght", "wrought", 1),
        ("Irno  gaets", "iron  gates", 1),
        ("raillings -wrought", "railings -wrought", 1),
        (
            "blaksmithe or nothingatall",
            "blacksmith or nothingatall",
            1,
        ),
        ("well-knwon", "well-known", 1),
        // The stem is known: only the other word is looked up.
        ("gate wrougt", "gate wrought", 1),
    ] {
        let r = find(&index, typed, &[], None).await;
        assert_eq!(
            (r.query.as_str(), r.typed.as_deref(), r.total),
            (query, Some(typed), total)
        );
        assert_eq!(r.hits.len() as i64, total, "{typed}");
    }
    for typed in [
        "iron",                  // has hits
        "\"wruoght\"",           // quoted
        "iron -iron",            // nothing misspelt
        "smithy -wruoght coach", // the exclusion is no reason either
        "1815",                  // a number
        "irn",                   // too short
        "qwertzuiop",            // near nothing
        "couch",                 // near `coach`, but it has a synonym
        "wruoght coach",         // corrected, still nothing
    ] {
        let r = find(&index, typed, &[], None).await;
        assert_eq!((r.query.as_str(), r.typed), (typed, None));
    }
    // Filters hold for the corrected query too, and so does the page.
    let r = find(&index, "wruoght", &[("topics", "forging")], None).await;
    assert_eq!(
        (r.total, r.facets[0].selected.as_deref()),
        (1, Some("forging"))
    );
    let asked = engine_search::Request {
        q: "wruoght",
        limit: 10,
        page: 2,
        ..Default::default()
    };
    let r = index.find(&asked).await.unwrap();
    assert_eq!((r.total, r.hits.len()), (1, 0));
    let exact = engine_search::Request {
        exact: true,
        ..asked
    };
    assert_eq!(index.find(&exact).await.unwrap().total, 0);

    // Off: nothing is corrected, and a reindex drops the words.
    let off = s.index("typos = false");
    assert_eq!(find(&off, "wruoght", &[], None).await.total, 0);
    off.reindex_all().await.unwrap();
    assert_eq!(words(&s.t.db).await, [""; 0]);
    assert_eq!(engine_search::words(&s.t.db).await.unwrap(), (0, 3));
    index.reindex_all().await.unwrap();
    assert_eq!(find(&index, "wruoght", &[], None).await.total, 1);

    // A search with hits never reads the word list: it works without one.
    engine_db::query("DROP TABLE engine_search_words")
        .execute(&s.t.db)
        .await
        .unwrap();
    for index in [&index, &s.index("")] {
        assert_eq!(find(index, "iron", &[], None).await.total, 2);
        let miss = engine_search::Request {
            q: "wruoght",
            limit: 10,
            page: 1,
            ..Default::default()
        };
        assert!(index.find(&miss).await.is_err());
    }
    s.t.cleanup().await;
}

/// The list holds the words of what is published now and nothing else, so
/// no suggestion can show a draft's.
#[tokio::test(flavor = "multi_thread")]
async fn the_word_list_follows_what_is_published() {
    let Some(s) = Shop::new("search_words", "").await else {
        return;
    };
    let index = s.index("");
    let a = s
        .add("post", "Secret merger", "", &[], "", Status::Draft)
        .await;
    let b = s
        .add(
            "post",
            "Open merger",
            "merger mail a@b.example",
            &[],
            "",
            Status::Published,
        )
        .await;
    index.reindex_all().await.unwrap();
    index.reindex_item("post", a.id).await.unwrap();
    let only_b = ["/mail=1", "/merger=1", "/open=1"];
    assert_eq!(words(&s.t.db).await, only_b);
    assert_eq!(find(&index, "sercet", &[], None).await.typed, None);

    let publish = |id: i64, st: Status| s.change(id, Changes::default().status(st));
    publish(a.id, Status::Published).await;
    index.reindex_item("post", a.id).await.unwrap();
    assert_eq!(
        words(&s.t.db).await,
        ["/mail=1", "/merger=2", "/open=1", "/secret=1"]
    );
    assert_eq!(find(&index, "sercet", &[], None).await.query, "secret");
    // Writing it again, whole or alone, counts nothing twice.
    index.reindex_item("post", a.id).await.unwrap();
    index.reindex_all().await.unwrap();
    assert_eq!(words(&s.t.db).await.len(), 4);

    publish(a.id, Status::Draft).await;
    index.reindex_item("post", a.id).await.unwrap();
    assert_eq!(words(&s.t.db).await, only_b);
    assert_eq!(find(&index, "sercet", &[], None).await.typed, None);

    // An edit changes the words that differ.
    s.change(b.id, Changes::default().set("body", "merger post"))
        .await;
    index.reindex_item("post", b.id).await.unwrap();
    assert_eq!(words(&s.t.db).await, ["/merger=1", "/open=1", "/post=1"]);

    // Unpublished while nobody indexed: the next whole reindex prunes it.
    publish(b.id, Status::Draft).await;
    index.reindex_all().await.unwrap();
    assert_eq!(words(&s.t.db).await, [""; 0]);

    // Saves and whole reindexes at once: no deadlock, and the sums are right.
    let mut ids = Vec::new();
    for i in 0..8 {
        let item = s
            .add(
                "post",
                "Shared words here",
                &format!("zebra apple {}", "abcdefgh".repeat(i + 1)),
                &[],
                "",
                Status::Published,
            )
            .await;
        ids.push(item.id);
    }
    let s = Arc::new(s);
    let mut tasks = tokio::task::JoinSet::new();
    for round in 0..40 {
        let (index, id) = (index.clone(), ids[round % ids.len()]);
        let s = s.clone();
        tasks.spawn(async move {
            if round % 10 == 9 {
                return index.reindex_all().await.map(drop);
            }
            let st = if round % 3 == 0 {
                Status::Draft
            } else {
                Status::Published
            };
            s.change(id, Changes::default().status(st)).await;
            index.reindex_item("post", id).await
        });
    }
    while let Some(r) = tasks.join_next().await {
        r.unwrap().unwrap();
    }
    let kept = words(&s.t.db).await;
    engine_db::query("TRUNCATE engine_search_words")
        .execute(&s.t.db)
        .await
        .unwrap();
    let docs: i64 = index.len().await.unwrap();
    engine_db::query("UPDATE engine_search SET typos = false")
        .execute(&s.t.db)
        .await
        .unwrap();
    engine_db::query("DELETE FROM engine_search_words")
        .execute(&s.t.db)
        .await
        .unwrap();
    engine_db::query("UPDATE engine_search SET typos = true")
        .execute(&s.t.db)
        .await
        .unwrap();
    assert_eq!(words(&s.t.db).await, kept, "{docs} documents");
    Arc::into_inner(s).unwrap().t.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_typo_is_corrected_in_the_pages_language() {
    let Some(s) = Shop::new("search_typos_locale", "[i18n]\nlocales=['en','pl']").await else {
        return;
    };
    let index = s.index("");
    for (title, locale) in [("Garden gates", "en"), ("Żelazne bramy", "pl")] {
        let c = Changes {
            locale: Some(locale.into()),
            ..Changes::default()
                .set("title", title)
                .set("body", "x")
                .status(Status::Published)
        };
        s.store
            .create("post", &c, &Actor::system("test"))
            .await
            .unwrap();
    }
    index.reindex_all().await.unwrap();
    assert_eq!(
        words(&s.t.db).await,
        ["en/garden=1", "en/gates=1", "pl/bramy=1", "pl/żelazne=1"]
    );
    assert_eq!(
        find(&index, "żelzane", &[], Some("pl")).await.query,
        "żelazne"
    );
    assert_eq!(find(&index, "żelzane", &[], Some("en")).await.typed, None);
    assert_eq!(
        find(&index, "gardne", &[], Some("en")).await.query,
        "garden"
    );
    assert_eq!(find(&index, "gardne", &[], Some("pl")).await.typed, None);
    s.t.cleanup().await;
}

/// The migration as a site's owner role (no superuser, no extension), its
/// down step, and every write and search as the request role; documents
/// indexed before it get their words from the next reindex.
#[tokio::test(flavor = "multi_thread")]
async fn the_word_list_needs_no_superuser() {
    let Some(mut s) = Shop::new("search_words_roles", "").await else {
        return;
    };
    s.add("post", "Wrought iron", "x", &[], "", Status::Published)
        .await;
    s.index("").reindex_all().await.unwrap();
    let m = engine_search::migrations()
        .into_iter()
        .find(|m| m.id == "search/0006_words")
        .unwrap();
    let Some(migrate::Step::Sql(down)) = m.down.clone() else {
        panic!("no down step");
    };
    let up = m.sql.split("-- migrate:down").next().unwrap();
    let owner = format!("search_words_owner_{}", std::process::id());
    for st in [
        format!("CREATE ROLE {owner} NOSUPERUSER NOCREATEDB NOCREATEROLE"),
        format!("GRANT CREATE, USAGE ON SCHEMA public TO {owner}"),
        format!("ALTER TABLE engine_search OWNER TO {owner}"),
        format!("ALTER TABLE engine_search_words OWNER TO {owner}"),
        format!("ALTER FUNCTION engine_search_count_words() OWNER TO {owner}"),
        format!("ALTER FUNCTION engine_search_words_of(text) OWNER TO {owner}"),
        format!("ALTER FUNCTION engine_search_near(text) OWNER TO {owner}"),
    ] {
        engine_db::query(st).execute(&s.t.db).await.unwrap();
    }
    for part in [&*down, up] {
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
            "BEGIN; SET LOCAL ROLE {owner}; {part}; COMMIT"
        )))
        .execute(s.t.db.pool())
        .await
        .unwrap();
    }
    // The document is still there, and its words are not counted yet.
    assert_eq!(engine_search::words(&s.t.db).await.unwrap(), (0, 1));
    assert_eq!(find(&s.index(""), "wruoght", &[], None).await.total, 0);

    let app = s.t.request_role().await.unwrap();
    let cfg = SearchConfig::from_site(None).unwrap();
    let index = SearchIndex::new(app.clone(), s.site.clone(), cfg).unwrap();
    index.reindex_all().await.unwrap();
    assert_eq!(engine_search::words(&app).await.unwrap(), (2, 0));
    assert_eq!(find(&index, "wruoght", &[], None).await.query, "wrought");
    app.close().await;
    engine_db::query(format!("REASSIGN OWNED BY {owner} TO CURRENT_USER"))
        .execute(&s.t.db)
        .await
        .unwrap();
    engine_db::query(format!("DROP OWNED BY {owner}"))
        .execute(&s.t.db)
        .await
        .unwrap();
    engine_db::query(format!("DROP ROLE {owner}"))
        .execute(&s.t.db)
        .await
        .unwrap();
    s.t.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_results_component_offers_what_was_typed() {
    use engine_core::builder::SiteExtension;
    let Some(s) = Shop::new("search_typos_page", "").await else {
        return;
    };
    for i in 0..12 {
        s.add(
            "post",
            &format!("Iron {i}"),
            "x",
            &["Forging"],
            "",
            Status::Published,
        )
        .await;
    }
    let index = s.index("facets = ['topics']");
    index.reindex_all().await.unwrap();
    let ext = engine_search::SearchExtension::new(index, tokio::runtime::Handle::current());
    let render = move |exact: &'static str| {
        let ext = ext.clone();
        tokio::task::spawn_blocking(move || {
            let mut env = minijinja::Environment::new();
            ext.extend_env(&mut env);
            env.add_function("t", |k: String, kw: minijinja::value::Kwargs| {
                let v: Option<minijinja::Value> = kw.get("query").unwrap_or_default();
                kw.args().for_each(|a| drop(kw.get::<minijinja::Value>(a)));
                // As the engine's `t`: markup stays, text is escaped.
                v.filter(|v| v.is_safe())
                    .map(|v| minijinja::Value::from_safe_string(format!("{k} [{v}]")))
                    .unwrap_or(k.into())
            });
            env.add_filter("date", |v: String| v);
            let src = engine_search::ext::COMPONENTS
                .get_file("components/search_results.html")
                .unwrap();
            env.add_template("r.html", src.contents_utf8().unwrap())
                .unwrap();
            env.get_template("r.html")
                .unwrap()
                .render(minijinja::context! {
                    request => minijinja::context! {
                        args => minijinja::context! {
                            q => "irno -\"<b>&\"", topics => "forging", exact => exact,
                        }
                    }
                })
                .unwrap()
        })
    };
    let html = render("").await.unwrap();
    let typed = "?q=irno%20%2D%22%3Cb%3E%26%22";
    let fixed = "?q=iron%20%2D%22%3Cb%3E%26%22";
    for want in [
        "search-corrected [iron -&quot;&lt;b&gt;&amp;&quot;]".to_string(),
        format!("href=\"{typed}&amp;exact=1&amp;topics=forging\">search-exactly [irno -&quot;"),
        // The next page is the corrected search's own.
        format!("href=\"{fixed}&amp;topics=forging&amp;page=2\""),
    ] {
        assert!(html.contains(&want), "{want}\n{html}");
    }
    assert!(!html.contains("<b>"), "{html}");
    let html = render("1").await.unwrap();
    assert!(
        !html.contains("search-corrected") && html.contains("search-try-other"),
        "{html}"
    );
    s.t.cleanup().await;
}
