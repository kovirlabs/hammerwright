//! The statements a page rendered per request runs (DECISIONS.md,
//! "Contrib set and SEO", the speed note): the cms example's article with
//! the render dial at `request`, and its search page, as
//! `scripts/check-speed.sh` loads them. A new query on either path costs
//! every visitor; this makes one a decision, not an accident. A
//! multilingual variant (English and Polish, articles translatable) has
//! its own counts (DECISIONS.md, "Internationalisation"). Skipped without
//! ENGINE_TEST_DATABASE_URL.

#![cfg(all(feature = "testing", feature = "app"))]

use std::path::{Path, PathBuf};

use engine_cli::testing::{TestApp, TestResponse};

fn site() -> PathBuf {
    site_in("reqq")
}

fn site_in(name: &str) -> PathBuf {
    let from = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/cms-site");
    let dir = std::env::temp_dir().join(format!("hammerwright-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    copy(&from, &dir);
    let _ = std::fs::remove_dir_all(dir.join("public"));
    let toml = std::fs::read_to_string(dir.join("site.toml")).unwrap();
    assert!(toml.contains("\ndefault = \"publish\"\n"));
    let toml = toml.replace("\ndefault = \"publish\"\n", "\ndefault = \"request\"\n");
    std::fs::write(dir.join("site.toml"), toml).unwrap();
    dir
}

fn copy(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        let p = e.path();
        let name = e.file_name();
        if name == "public" || name == ".engine" || name == "data" {
            continue;
        }
        if p.is_dir() {
            copy(&p, &to.join(name));
        } else {
            std::fs::copy(&p, to.join(name)).unwrap();
        }
    }
}

fn listing(r: &TestResponse) -> String {
    r.queries()
        .iter()
        .map(|q| format!("  {} | {}", q.call_site().unwrap_or_default(), q.shape()))
        .collect::<Vec<_>>()
        .join("\n")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pages_rendered_per_request_keep_their_statement_count() {
    let dir = site();
    let Some(app) = TestApp::new(&dir).start().await else {
        let _ = std::fs::remove_dir_all(&dir);
        return;
    };
    let visitor = app.client();
    let author = app.factory("author").set("name", "Ada").create().await;
    let article = app
        .factory("article")
        .set("author", author["id"].clone())
        .set("cover", 1)
        .set("title", "Flattening a plane sole")
        .set("summary", "Lapping a sole flat.")
        .set("body", "A plane only cuts as true as its sole.")
        .set("topics", serde_json::json!(["Hand tools", "Sharpening"]))
        .create()
        .await;
    let slug = article["slug"].as_str().unwrap().to_string();
    for n in 0..3 {
        app.factory("article")
            .set("title", format!("Sharpening a chisel {n}"))
            .set("topics", serde_json::json!(["Sharpening"]))
            .create()
            .await;
    }
    app.publish().await.expect("publishes");

    let path = format!("/articles/{slug}/");
    // Twice: the first may warm what is kept between requests.
    visitor.get(&path).await.assert_status(200);
    let page = visitor.get(&path).await;
    page.assert_status(200)
        .assert_contains("\"@type\":\"BlogPosting\"")
        .assert_contains("og:image");
    // The article, its author, its cover, the related articles. Before
    // the fix, `jsonld(page)` asked for the author and the cover again: 6.
    assert_eq!(
        page.queries().len(),
        4,
        "the article rendered per request:\n{}",
        listing(&page)
    );
    page.assert_no_repeated_queries(2);

    // The test app keeps no search index (that is `serve`'s listener).
    index_document(&app, None, "Sharpening a plane").await;
    visitor.get("/search/?q=plane").await.assert_status(200);
    let search = visitor.get("/search/?q=sharpening").await;
    search
        .assert_status(200)
        .assert_contains("value=\"sharpening\"")
        .assert_contains("og:image");
    // The search statement alone (its hits come back with it).
    assert_eq!(
        search.queries().len(),
        1,
        "the search page:\n{}",
        listing(&search)
    );
    // Only a search that finds nothing looks for a typo: the search, the
    // near words, and the corrected search when there is one.
    for (q, statements) in [("zzzzzz", 2), ("sharpenign", 3)] {
        let search = visitor.get(&format!("/search/?q={q}")).await;
        assert_eq!(
            search.queries().len(),
            statements,
            "the search page for {q}:\n{}",
            listing(&search)
        );
    }

    drop(app);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A document in the search index, as `serve` would keep it.
async fn index_document(app: &TestApp, locale: Option<&str>, title: &str) {
    engine_db::query(
        "INSERT INTO engine_search (content_type, item_id, title, lang, locale)
         VALUES ('article', 1, $1, $2::regconfig, $3)",
    )
    .bind(title)
    .bind(if locale.is_some() {
        "simple"
    } else {
        "english"
    })
    .bind(locale)
    .execute(app.db())
    .await
    .unwrap();
}

/// The same site in two languages, articles translatable (`engine types
/// sync` writes the migration).
fn multilingual_site() -> PathBuf {
    let dest = site_in("reqq-multi");
    let toml = std::fs::read_to_string(dest.join("site.toml")).unwrap();
    let toml = toml.replacen(
        "\n[database]\n",
        "\n[i18n]\nlocales = [\"en\", \"pl\"]\n\n[database]\n",
        1,
    );
    std::fs::write(dest.join("site.toml"), toml).unwrap();
    let t = std::fs::read_to_string(dest.join("types/article.toml")).unwrap();
    std::fs::write(
        dest.join("types/article.toml"),
        t.replacen(
            "label = \"Article\"",
            "label = \"Article\"\ntranslatable = true",
            1,
        ),
    )
    .unwrap();
    let reg = engine_content::types::Registry::load(&dest).unwrap();
    engine_content::schema::sync(&dest, &reg, Default::default()).unwrap();
    dest
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_multilingual_sites_pages_keep_their_statement_count() {
    let dir = multilingual_site();
    let Some(app) = TestApp::new(&dir).start().await else {
        let _ = std::fs::remove_dir_all(&dir);
        return;
    };
    let visitor = app.client();
    let author = app.factory("author").set("name", "Ada").create().await;
    let article = app
        .factory("article")
        .set("author", author["id"].clone())
        .set("cover", 1)
        .set("title", "Flattening a plane sole")
        .set("body", "A plane only cuts as true as its sole.")
        .set("topics", serde_json::json!(["Hand tools"]))
        .create()
        .await;
    let store = app.store().unwrap().clone();
    let actor = engine_content::store::Actor::system("test");
    let pl = store
        .create_translation("article", article["id"].as_i64().unwrap(), "pl", &actor)
        .await
        .unwrap();
    store
        .update(
            "article",
            pl.id,
            pl.version,
            &engine_content::store::Changes::default()
                .set("title", "Wyrównywanie stopy strugu")
                .status(engine_content::store::Status::Published),
            &actor,
        )
        .await
        .unwrap();
    app.publish().await.expect("publishes");

    let path = format!("/pl/articles/{}/", pl.slug);
    visitor.get(&path).await.assert_status(200);
    let page = visitor.get(&path).await;
    page.assert_status(200)
        .assert_contains("<html lang=\"pl\" dir=\"ltr\">")
        .assert_contains("hreflang=\"en\"");
    // The same four as with one language: the item's translations come
    // with the item's own row (a column of its statement), and its
    // language's related articles in the same statement as before.
    assert_eq!(
        page.queries().len(),
        4,
        "the Polish article rendered per request:\n{}",
        listing(&page)
    );
    page.assert_no_repeated_queries(2);

    index_document(&app, Some("pl"), "Wyrównywanie stopy strugu").await;
    visitor.get("/pl/search/?q=plane").await.assert_status(200);
    let search = visitor.get("/pl/search/?q=stopy").await;
    search.assert_status(200);
    // One statement: the language's search.
    assert_eq!(
        search.queries().len(),
        1,
        "the Polish search page:\n{}",
        listing(&search)
    );
    drop(app);
    let _ = std::fs::remove_dir_all(&dir);
}
