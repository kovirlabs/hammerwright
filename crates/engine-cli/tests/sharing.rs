//! The `sharing` compartment in the fault-injection suite (DECISIONS.md,
//! "Contrib set and SEO"; `scripts/check-compartments.sh`): feeds, the
//! sitemap, social cards and the redirect file are written beside the
//! pages at publish. Broken with each fault, a publish still writes its
//! pages, each of those files keeps its last good copy, the health
//! endpoint shows `sharing` degraded (or off) with the reason, and once
//! the fault is gone the next publish brings everything up to date.
//! Skipped without ENGINE_TEST_DATABASE_URL.

#![cfg(all(
    feature = "testing",
    feature = "fault-injection",
    feature = "app",
    debug_assertions
))]

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use engine_cli::testing::TestApp;
use engine_core::compartments::{BreakerConfig, Compartment, Fault, State};

fn site() -> PathBuf {
    let from = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/cms-site");
    let dir = std::env::temp_dir().join(format!("hammerwright-sharing-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    copy(&from, &dir);
    let _ = std::fs::remove_dir_all(dir.join("public"));
    dir
}

fn copy(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        let p = e.path();
        let name = e.file_name();
        if name == "public" || name == ".engine" {
            continue;
        }
        if p.is_dir() {
            copy(&p, &to.join(name));
        } else {
            std::fs::copy(&p, to.join(name)).unwrap();
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sharing_fails_alone_and_keeps_its_last_good_copies() {
    let dir = site();
    let Some(app) = TestApp::new(&dir).start().await else {
        let _ = std::fs::remove_dir_all(&dir);
        return;
    };
    let reg = app.compartments().clone();
    assert!(reg.present(Compartment::Sharing), "{:?}", reg.snapshot());
    reg.set_config(BreakerConfig {
        // A short window: the successes of one recovery do not outweigh
        // the next fault's failures for long.
        window: Duration::from_millis(1500),
        min_failures: 2,
        failure_ratio: 0.5,
        open_for: Duration::from_millis(100),
        max_open_for: Duration::from_millis(400),
        start_retry: Duration::from_millis(50),
        share_wait: Duration::from_millis(100),
    });
    let visitor = app.client();
    let out = app.site().join("public");
    let read = |rel: &str| std::fs::read_to_string(out.join(rel)).unwrap_or_default();

    let first = app
        .factory("article")
        .set("title", "The first piece")
        .set("body", "x")
        .create()
        .await;
    app.publish().await.unwrap();
    assert!(read("articles/feed.xml").contains("The first piece"));
    let card = format!(
        "_engine/cards/articles/{}.png",
        first["slug"].as_str().unwrap()
    );
    assert!(out.join(&card).is_file());

    let mut n = 0;
    for fault in Fault::ALL {
        reg.inject(Compartment::Sharing, fault);
        let feed_before = read("articles/feed.xml");
        let sitemap_before = read("sitemap.xml");
        // Publish changes until the compartment gives up on them.
        let t0 = Instant::now();
        let mut titles = Vec::new();
        loop {
            n += 1;
            let title = format!("Piece {n}");
            let a = app
                .factory("article")
                .set("title", title.as_str())
                .set("body", "y")
                .create()
                .await;
            titles.push(title.clone());
            let report = app.publish().await.unwrap();
            // The article's own page is written whatever happens to the
            // files beside it.
            let slug = a["slug"].as_str().unwrap();
            visitor
                .get(&format!("/articles/{slug}/"))
                .await
                .assert_status(200)
                .assert_contains(&title);
            assert!(
                out.join(format!("articles/{slug}/index.html")).is_file(),
                "{fault:?}: {report:?}"
            );
            if reg.state(Compartment::Sharing) != Some(State::Up) {
                break;
            }
            assert!(
                t0.elapsed() < Duration::from_secs(20),
                "{fault:?}: sharing never degraded: {:?}",
                reg.snapshot()
            );
        }
        // Last good copies: the feed and sitemap from before the fault.
        assert_eq!(read("articles/feed.xml"), feed_before, "{fault:?}");
        assert_eq!(read("sitemap.xml"), sitemap_before, "{fault:?}");
        assert!(out.join(&card).is_file(), "{fault:?}: the card was kept");
        // Published pages and health keep answering; health says why.
        visitor.get("/articles/").await.assert_status(200);
        let h = visitor.get("/_engine/health").await;
        h.assert_status(200);
        let body: serde_json::Value = h.json();
        let me = body["compartments"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["name"] == "sharing")
            .cloned()
            .unwrap();
        assert_ne!(me["state"], "up", "{body}");
        assert!(me["reason"].is_string(), "{me}");

        // The fault goes; the next publish brings it all up to date.
        reg.clear(Compartment::Sharing);
        let t0 = Instant::now();
        loop {
            tokio::time::sleep(Duration::from_millis(150)).await;
            n += 1;
            app.factory("article")
                .set("title", format!("Piece {n}"))
                .set("body", "z")
                .create()
                .await;
            app.publish().await.unwrap();
            let feed = read("articles/feed.xml");
            if reg.state(Compartment::Sharing) == Some(State::Up)
                && feed.contains(&format!("Piece {n}"))
            {
                break;
            }
            assert!(
                t0.elapsed() < Duration::from_secs(20),
                "{fault:?}: sharing did not recover: {:?}",
                reg.snapshot()
            );
        }
        assert!(read("sitemap.xml").contains(&format!("/articles/piece-{}/", n)));
        eprintln!("ok: sharing / {}", fault.name());
    }
    drop(app);
    let _ = std::fs::remove_dir_all(&dir);
}
