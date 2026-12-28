//! Several engine nodes on one database (DECISIONS.md, "Several engine
//! nodes on one database"): two `engine serve` processes for the cms
//! example share one throwaway PostgreSQL and one output folder. Exactly
//! one holds the publish lock; re-renders asked for twice run on it alone;
//! an edit evicts the other node's cached fragment; killing the leader
//! hands the lock to the other within a bounded time, which then
//! publishes; readiness fails while a node drains, liveness does not.
//!
//! Needs `realtime`, `publish`, `jobs` and `admin` (`--all-features`) and
//! ENGINE_TEST_DATABASE_URL (scripts/test-postgres.sh); skipped otherwise.

#![cfg(all(
    feature = "realtime",
    feature = "publish",
    feature = "jobs",
    feature = "admin"
))]

mod common;

use std::path::Path;
use std::time::{Duration, Instant};

use common::*;
use engine_db::testing::TestDb;

/// A `request` page whose list of articles is a shared fragment.
const FRAG_PAGE: &str = r#"{% extends "base.html" %}
{% block main %}{{ fragment("frag_inner.html", key="arts") }}{% endblock %}"#;
const FRAG_INNER: &str = r#"<ul id="arts">{% for a in list_items("article", limit=50) %}<li>{{ a.title }}</li>{% endfor %}</ul>"#;

fn site(dir: &Path) -> std::path::PathBuf {
    let site = dir.join("site");
    copy_dir(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/cms-site"),
        &site,
    );
    std::fs::write(site.join("templates/frag.html"), FRAG_PAGE).unwrap();
    std::fs::write(site.join("templates/frag_inner.html"), FRAG_INNER).unwrap();
    let toml = std::fs::read_to_string(site.join("site.toml")).unwrap();
    std::fs::write(
        site.join("site.toml"),
        format!(
            "{toml}\n[[routes]]\npath = \"/frag/\"\ntemplate = \"frag.html\"\n\
             mode = \"request\"\ntitle = \"Fragments\"\n"
        ),
    )
    .unwrap();
    site
}

fn exec(db: &str, sql: &str) {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let mut c = engine_db::DbConfig::new(url_of(db, sql));
        c.max_connections = 1;
        let d = engine_db::Db::connect(&c).await.unwrap();
        engine_db::testing::exec_sql(&d, sql).await.unwrap();
        d.close().await;
    });
}

fn leads(s: &Server) -> bool {
    s.log().contains("Publish lock taken")
}

fn set_title(db: &str, s: &str, title: &str) {
    engine(
        db,
        &[
            "content",
            "set",
            "--publish",
            "article",
            "1",
            "--site",
            s,
            "--set",
            &format!("title={title}"),
        ],
        None,
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn two_nodes_share_one_database() {
    let Some(t) = TestDb::create("scale_out").await else {
        return;
    };
    let url = t.url.clone();
    tokio::task::spawn_blocking(move || scenario(&url))
        .await
        .unwrap();
    t.cleanup().await;
}

fn scenario(db: &str) {
    let dir = tempfile::tempdir().unwrap();
    let site = site(dir.path());
    let s = site.to_str().unwrap();
    engine(db, &["migrate", "--site", s], None);
    engine(db, &["content", "seed", "--site", s], None);
    engine(db, &["build", "--site", s], None);

    let (a, pa) = serve(db, &site, &dir.path().join("a.log"), &[]);
    let (b, pb) = serve(db, &site, &dir.path().join("b.log"), &[]);
    wait_for("one node to take the publish lock", || {
        leads(&a) || leads(&b)
    });
    // Give the other time to try (it retries every 2 s): still one.
    std::thread::sleep(Duration::from_secs(3));
    assert!(leads(&a) != leads(&b), "exactly one leader");
    let (leader, follower, pf) = if leads(&a) { (a, b, pb) } else { (b, a, pa) };
    assert!(follower.log().contains("following"), "{}", follower.log());

    // Both serve and are ready; liveness never asks the database.
    for p in [pa, pb] {
        let r = Browser::new(p).get("/_engine/ready");
        assert_eq!((r.status, r.body.as_str()), (200, "ready\n"), "{p}");
        assert_eq!(Browser::new(p).get("/_engine/alive").status, 200);
    }

    // A re-render asked for twice (as from each node's maintenance page):
    // both run, one at a time, on the leader only.
    exec(
        db,
        "INSERT INTO engine_jobs (kind, payload) VALUES \
         ('maintenance.rerender-all', '{}'), ('maintenance.rerender-all', '{}')",
    );
    wait_for("both re-renders to finish", || {
        leader.log().matches("publish (rebuild)").count() >= 2
    });
    assert!(
        !follower.log().contains("publish (rebuild)"),
        "the follower never publishes:\n{}",
        follower.log()
    );

    // The follower caches the fragment; an edit (published by the leader)
    // evicts it there.
    let mut fb = Browser::new(pf);
    let first = fb.get("/frag/");
    assert_eq!(first.status, 200, "{}", first.body);
    let again = fb.get("/frag/");
    assert!(
        again
            .header("x-hammerwright-fragments")
            .is_some_and(|h| h.starts_with("hits=1")),
        "the fragment is reused: {:?}",
        again.header("x-hammerwright-fragments")
    );
    set_title(db, s, "Shared by every node");
    let started = Instant::now();
    wait_for("the follower's fragment to be evicted", || {
        Browser::new(pf)
            .get("/frag/")
            .body
            .contains("Shared by every node")
    });
    assert!(started.elapsed() < Duration::from_secs(10));

    // The leader dies without a word: the follower takes over within the
    // bound (the session ends with the process; one retry).
    let killed = Instant::now();
    drop(leader);
    wait_for("the follower to take the lock", || leads(&follower));
    let took = killed.elapsed();
    assert!(took < Duration::from_secs(15), "took {took:?}");
    // And publishes.
    set_title(db, s, "Published by the new leader");
    wait_for("the new leader to publish", || {
        std::fs::read_to_string(site.join("public/index.html"))
            .is_ok_and(|p| p.contains("Published by the new leader"))
            || std::fs::read_to_string(site.join("public/articles/index.html"))
                .is_ok_and(|p| p.contains("Published by the new leader"))
    });

    // Draining: readiness fails at once, liveness and pages still answer
    // until the drain ends.
    let (mut c, pc) = serve(
        db,
        &site,
        &dir.path().join("c.log"),
        &[("ENGINE_DRAIN_SECONDS", "4")],
    );
    assert_eq!(Browser::new(pc).get("/_engine/ready").status, 200);
    let pid = c.child.id().to_string();
    let killed = std::process::Command::new("kill")
        .args(["-TERM", &pid])
        .status()
        .unwrap();
    assert!(killed.success());
    wait_for("readiness to fail while draining", || {
        let r = Browser::new(pc).get("/_engine/ready");
        r.status == 503 && r.body.contains("draining")
    });
    assert_eq!(Browser::new(pc).get("/_engine/alive").status, 200);
    assert_eq!(Browser::new(pc).get("/frag/").status, 200);
    let exited = Instant::now();
    while c.child.try_wait().unwrap().is_none() {
        assert!(exited.elapsed() < Duration::from_secs(20), "{}", c.log());
        std::thread::sleep(Duration::from_millis(100));
    }
    drop(follower);
}

/// `engine rebuild` from the command line takes the publish lock, and
/// refuses, naming the holder, while another process (a leading node)
/// holds it.
#[tokio::test(flavor = "multi_thread")]
async fn rebuild_refuses_while_another_holds_the_publish_lock() {
    let Some(t) = TestDb::create("rebuild_lock").await else {
        return;
    };
    let url = t.url.clone();
    let dir = tempfile::tempdir().unwrap();
    let site = site(dir.path());
    let s = site.to_str().unwrap().to_string();
    {
        let (url, s) = (url.clone(), s.clone());
        tokio::task::spawn_blocking(move || {
            engine(&url, &["migrate", "--site", &s], None);
            engine(&url, &["content", "seed", "--site", &s], None);
            engine(&url, &["build", "--site", &s], None);
        })
        .await
        .unwrap();
    }
    let mut c = engine_db::DbConfig::new(url.clone());
    c.max_connections = 1;
    let db = engine_db::Db::connect(&c).await.unwrap();
    let held = engine_db::leader::try_take(&db, engine_db::leader::PUBLISH_KEY)
        .await
        .unwrap()
        .expect("the lock is free");

    let (u, site_arg) = (url.clone(), s.clone());
    let out = tokio::task::spawn_blocking(move || {
        std::process::Command::new(ENGINE)
            .env("ENGINE_DATABASE_URL", &u)
            .env("ENGINE_DATABASE_MAX_CONNECTIONS", "3")
            .env("ENGINE_SECRET_KEY", SITE_KEY)
            .args(["rebuild", "--site", &site_arg])
            .output()
            .unwrap()
    })
    .await
    .unwrap();
    let text = String::from_utf8_lossy(&out.stderr);
    assert!(
        !out.status.success(),
        "rebuilt while the lock was held: {text}"
    );
    assert!(
        text.contains("hammerwright-engine-") && text.contains("holds the publish lock"),
        "{text}"
    );

    // Released: the command takes it and rebuilds.
    drop(held);
    let (u, site_arg) = (url.clone(), s.clone());
    let text =
        tokio::task::spawn_blocking(move || engine(&u, &["rebuild", "--site", &site_arg], None))
            .await
            .unwrap();
    assert!(!text.contains("holds the publish lock"), "{text}");
    db.close().await;
    t.cleanup().await;
}
