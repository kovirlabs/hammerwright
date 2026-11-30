//! The statements a page rendered per request runs (DECISIONS.md,
//! "Contrib set and SEO", the speed note): the cms example's article with
//! the render dial at `request`, and its search page, as
//! `scripts/check-speed.sh` loads them. A new query on either path costs
//! every visitor; this makes one a decision, not an accident. Skipped
//! without ENGINE_TEST_DATABASE_URL.

#![cfg(all(feature = "testing", feature = "app"))]

use std::path::{Path, PathBuf};

use engine_cli::testing::{TestApp, TestResponse};

fn site() -> PathBuf {
    let from = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/cms-site");
    let dir = std::env::temp_dir().join(format!("hammerwright-reqq-{}", std::process::id()));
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

    // The test app keeps no search index (that is `serve`'s listener), so
    // no hits: their rows come back with the search statement itself, so
    // the count is the same with them.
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

    drop(app);
    let _ = std::fs::remove_dir_all(&dir);
}
