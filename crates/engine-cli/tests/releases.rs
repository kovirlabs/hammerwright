//! Spec v1.2, releases: drafts across items previewed as a whole site and
//! published together. Runs the real `engine` binary against a throwaway
//! database:
//!
//! * the whole-site preview shows the drafts as published, behind the
//!   session (an anonymous request is refused), `no-store` and `noindex`,
//!   with links kept inside the preview, and nothing reaches the site;
//! * an item is in one open release at a time, and editors cannot publish;
//! * all or nothing: a member edited after approval fails the publish and
//!   none of the members is published;
//! * a scheduled release whose time passed while no node ran is published
//!   once by two nodes starting together, and the missed time is logged.
//!
//! Needs the `app` features (`--all-features`) and
//! ENGINE_TEST_DATABASE_URL; skipped otherwise.

#![cfg(all(feature = "workflow", feature = "jobs", feature = "publish"))]

mod common;

use std::path::Path;
use std::time::{Duration, Instant};

use common::*;
use engine_db::testing::TestDb;

const ADMIN_PW: &str = "admin password, long enough";
const ED_PW: &str = "editor password, long enough";

fn db_exec(db: &str, sql: &str) {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let mut c = engine_db::DbConfig::new(db.to_string());
        c.max_connections = 1;
        let d = engine_db::Db::connect(&c).await.unwrap();
        engine_db::testing::exec_sql(&d, sql).await.unwrap();
        d.close().await;
    });
}

fn db_i64(db: &str, sql: &str) -> i64 {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let mut c = engine_db::DbConfig::new(db.to_string());
        c.max_connections = 1;
        let d = engine_db::Db::connect(&c).await.unwrap();
        let n = engine_db::testing::query_i64(&d, sql).await.unwrap();
        d.close().await;
        n
    })
}

#[tokio::test(flavor = "multi_thread")]
async fn releases_preview_publish_all_or_nothing_and_fire_once() {
    let Some(t) = TestDb::create("releases").await else {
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
    let site = dir.path().join("site");
    copy_dir(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/cms-site"),
        &site,
    );
    let s = site.to_str().unwrap();
    engine(db, &["migrate", "--site", s], None);
    engine(db, &["content", "seed", "--site", s], None);
    engine(db, &["build", "--site", s], None);
    engine(
        db,
        &[
            "user",
            "create",
            "--site",
            s,
            "--email",
            "admin@example.org",
            "--name",
            "Admin",
            "--password-stdin",
        ],
        Some(&format!("{ADMIN_PW}\n")),
    );
    engine(
        db,
        &[
            "user",
            "create",
            "--site",
            s,
            "--email",
            "ed1@example.org",
            "--name",
            "ed1",
            "--role",
            "editor",
            "--password-stdin",
        ],
        Some(&format!("{ED_PW}\n")),
    );
    passwords_on(db, Path::new(s));
    let titles = ["Launch one", "Launch two", "Launch three"];
    for title in titles {
        engine(
            db,
            &[
                "content",
                "create",
                "--site",
                s,
                "article",
                "--set",
                &format!("title={title}"),
                "--set",
                "body=Embargoed.",
            ],
            None,
        );
    }
    let ids: Vec<i64> = ["launch-one", "launch-two", "launch-three"]
        .iter()
        .map(|slug| {
            db_i64(
                db,
                &format!("SELECT id FROM content_article WHERE slug = '{slug}'"),
            )
        })
        .collect();
    let id_list = format!("{}, {}, {}", ids[0], ids[1], ids[2]);
    let published = || {
        db_i64(
            db,
            &format!(
                "SELECT count(*) FROM content_article WHERE id IN ({id_list}) AND status = 'published'"
            ),
        )
    };
    assert_eq!(published(), 0, "drafts to begin with");

    let (server, port) = serve(db, Path::new(s), &dir.path().join("serve-a.log"), &[]);
    let mut ed = Browser::new(port);
    wait_for("the sign-in page", || {
        ed.get("/account/login/").status == 200
    });
    assert_eq!(ed.login("ed1@example.org", ED_PW).status, 303);

    // --- An editor builds the release --------------------------------------
    let page = ed.get("/admin/releases/");
    assert_eq!(page.status, 200, "{}", page.body);
    let csrf = hidden(&page.body, "_csrf");
    let r = ed.post(
        "/admin/releases/",
        &[("_csrf", &csrf), ("name", "Launch day")],
    );
    assert_eq!(r.status, 303, "{}", r.body);
    let rid = db_i64(
        db,
        "SELECT id FROM engine_releases WHERE name = 'Launch day'",
    );
    let here = format!("/admin/releases/{rid}/");
    for slug in ["launch-one", "launch-two", "launch-three"] {
        let r = ed.post(
            &here,
            &[
                ("_csrf", &csrf),
                ("action", "add"),
                ("type", "article"),
                ("item", slug),
            ],
        );
        assert_eq!(r.status, 303, "adding {slug}: {}", r.body);
    }
    assert_eq!(
        db_i64(
            db,
            &format!(
                "SELECT count(*) FROM engine_release_items WHERE release_id = {rid} AND approved_version = draft_version"
            )
        ),
        3,
        "an editor who may publish articles clears them (no workflow covers them)"
    );
    // One open release per item.
    assert_eq!(
        ed.post("/admin/releases/", &[("_csrf", &csrf), ("name", "Other")])
            .status,
        303
    );
    let other = db_i64(db, "SELECT id FROM engine_releases WHERE name = 'Other'");
    let r = ed.post(
        &format!("/admin/releases/{other}/"),
        &[
            ("_csrf", &csrf),
            ("action", "add"),
            ("type", "article"),
            ("item", "launch-one"),
        ],
    );
    assert_eq!(r.status, 409, "an item is in one open release at a time");
    let detail = ed.get(&here);
    assert_eq!(detail.status, 200);
    assert!(detail.body.contains("Launch three") && detail.body.contains("/preview/"));
    assert_eq!(
        ed.post(&here, &[("_csrf", &csrf), ("action", "publish")])
            .status,
        403,
        "editors build releases; admins publish them"
    );

    // --- Whole-site preview -------------------------------------------------
    let preview = format!("{here}preview/articles/launch-one/");
    let mut anon = Browser::new(port);
    let r = anon.get(&preview);
    assert_ne!(
        r.status, 200,
        "an anonymous request to the preview is refused"
    );
    assert!(!r.body.contains("Embargoed"), "{}", r.body);
    let r = ed.get(&preview);
    assert_eq!(r.status, 200, "{}", r.body);
    assert!(r.body.contains("Launch one") && r.body.contains("Embargoed"));
    assert!(
        r.header("cache-control")
            .is_some_and(|v| v.contains("no-store"))
    );
    assert!(
        r.header("x-robots-tag")
            .is_some_and(|v| v.contains("noindex"))
    );
    let list = ed.get(&format!("{here}preview/articles/"));
    assert_eq!(list.status, 200, "{}", list.body);
    assert!(
        list.body
            .contains(&format!("href=\"{here}preview/articles/launch-two/\"")),
        "the listing shows the drafts, linked inside the preview: {}",
        list.body
    );
    assert_eq!(
        anon.get("/articles/launch-one/").status,
        404,
        "not on the site"
    );
    assert!(
        !site.join("public/articles/launch-one").exists(),
        "never written to the published output"
    );

    // --- All or nothing -----------------------------------------------------
    let mut admin = Browser::new(port);
    assert_eq!(admin.sign_in("admin@example.org").status, 303);
    let acsrf = hidden(&admin.get(&here).body, "_csrf");
    // The third member is edited after its approval.
    db_exec(
        db,
        &format!(
            "UPDATE content_article SET version = version + 1 WHERE id = {}",
            ids[2]
        ),
    );
    assert!(ed.get(&here).body.contains("Changed since approval"));
    // Publishing now refuses an unready release outright ...
    assert_eq!(
        admin
            .post(&here, &[("_csrf", &acsrf), ("action", "publish")])
            .status,
        409
    );
    // ... and a scheduled one fails in its transaction: the first two
    // members were written before the third failed, and are rolled back.
    db_exec(
        db,
        &format!(
            "UPDATE engine_releases SET state = 'scheduled', publish_at = now() - interval '1 second' WHERE id = {rid}"
        ),
    );
    drop(server);
    db_exec(
        db,
        "UPDATE engine_job_schedules SET next_run_at = now() WHERE name = 'engine.releases.due'",
    );
    let (server, port) = serve(db, Path::new(s), &dir.path().join("serve-b.log"), &[]);
    wait_until("the release to fail", || {
        db_i64(
            db,
            &format!("SELECT count(*) FROM engine_releases WHERE id = {rid} AND state = 'failed'"),
        ) == 1
    });
    assert_eq!(published(), 0, "a failing member publishes nothing");
    assert_eq!(
        db_i64(
            db,
            &format!("SELECT count(*) FROM engine_release_items WHERE release_id = {rid} AND open")
        ),
        3,
        "a failed release stays open"
    );
    assert!(
        server
            .log()
            .contains(&format!("release #{rid} not published")),
        "{}",
        server.log()
    );

    // The editor takes the new draft; an admin schedules it.
    let mut ed = Browser::new(port);
    assert_eq!(ed.login("ed1@example.org", ED_PW).status, 303);
    let csrf = hidden(&ed.get(&here).body, "_csrf");
    let r = ed.post(
        &here,
        &[
            ("_csrf", &csrf),
            ("action", "retake"),
            ("type", "article"),
            ("item", &ids[2].to_string()),
        ],
    );
    assert_eq!(r.status, 303, "{}", r.body);
    let mut admin = Browser::new(port);
    assert_eq!(admin.sign_in("admin@example.org").status, 303);
    let acsrf = hidden(&admin.get(&here).body, "_csrf");
    let r = admin.post(
        &here,
        &[
            ("_csrf", &acsrf),
            ("action", "schedule"),
            ("publish_at", "2099-01-01T09:00"),
        ],
    );
    assert_eq!(r.status, 303, "{}", r.body);
    assert_eq!(
        db_i64(
            db,
            &format!(
                "SELECT count(*) FROM engine_audit WHERE object_type = 'release' AND object_id = '{rid}' AND note LIKE 'release scheduled%'"
            )
        ),
        1,
        "scheduling is audited"
    );
    drop(server);

    // --- Every node down past the time; two nodes start together -----------
    db_exec(
        db,
        &format!(
            "UPDATE engine_releases SET publish_at = now() - interval '10 minutes' WHERE id = {rid}"
        ),
    );
    db_exec(
        db,
        "UPDATE engine_job_schedules SET next_run_at = now() WHERE name = 'engine.releases.due'",
    );
    let (node1, _) = serve(db, Path::new(s), &dir.path().join("node-1.log"), &[]);
    let (node2, _) = serve(db, Path::new(s), &dir.path().join("node-2.log"), &[]);
    wait_until("the release to be published", || {
        db_i64(
            db,
            &format!(
                "SELECT count(*) FROM engine_releases WHERE id = {rid} AND state = 'published'"
            ),
        ) == 1
    });
    assert_eq!(published(), 3, "every member, together");
    // Give the other node time to run the job too: it still fires once.
    std::thread::sleep(Duration::from_secs(5));
    assert_eq!(
        db_i64(
            db,
            &format!(
                "SELECT count(*) FROM engine_revisions WHERE content_type = 'article' AND item_id IN ({id_list}) AND data->>'status' = 'published'"
            ),
        ),
        3,
        "each member is published once"
    );
    assert_eq!(
        db_i64(
            db,
            &format!(
                "SELECT count(*) FROM engine_audit WHERE object_type = 'release' AND object_id = '{rid}' AND note LIKE 'release published%'"
            )
        ),
        1,
        "one publish, audited"
    );
    let missed = [node1.log(), node2.log()]
        .iter()
        .map(|l| {
            l.matches(&format!("release #{rid} missed its time"))
                .count()
        })
        .sum::<usize>();
    assert_eq!(missed, 1, "the missed time is logged once");
    assert_eq!(
        db_i64(
            db,
            &format!("SELECT count(*) FROM engine_release_items WHERE release_id = {rid} AND open")
        ),
        0,
        "a published release's items are free for another release"
    );
}

/// Quality checks before publish (spec v1.2): a release whose draft links
/// to a page that does not exist is refused (marked failed, the link
/// named, the results panel on the release page) and nothing is
/// published; a link to another draft of the same release counts as
/// resolved. Fixed and taken again, the release publishes.
#[tokio::test(flavor = "multi_thread")]
async fn release_with_a_dead_internal_link_is_refused_then_published() {
    let Some(t) = TestDb::create("release_quality").await else {
        return;
    };
    let url = t.url.clone();
    tokio::task::spawn_blocking(move || quality_scenario(&url))
        .await
        .unwrap();
    t.cleanup().await;
}

fn quality_scenario(db: &str) {
    let dir = tempfile::tempdir().unwrap();
    let site = dir.path().join("site");
    copy_dir(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/cms-site"),
        &site,
    );
    let s = site.to_str().unwrap();
    engine(db, &["migrate", "--site", s], None);
    engine(db, &["content", "seed", "--site", s], None);
    engine(db, &["build", "--site", s], None);
    for (email, role, pw) in [
        ("admin@example.org", None, ADMIN_PW),
        ("ed1@example.org", Some("editor"), ED_PW),
    ] {
        let mut args = vec![
            "user",
            "create",
            "--site",
            s,
            "--email",
            email,
            "--name",
            email,
            "--password-stdin",
        ];
        if let Some(r) = role {
            args.extend(["--role", r]);
        }
        engine(db, &args, Some(&format!("{pw}\n")));
    }
    passwords_on(db, Path::new(s));
    let article = |title: &str, body: &str| {
        engine(
            db,
            &[
                "content",
                "create",
                "--site",
                s,
                "article",
                "--set",
                &format!("title={title}"),
                "--set",
                &format!("body={body}"),
            ],
            None,
        );
    };
    // The plan links to the other draft (same release) and to a page that
    // does not exist.
    article(
        "Quality plan",
        "See [the notes](/articles/quality-notes/) and [the gone page](/articles/no-such-page/).",
    );
    article("Quality notes", "Notes.");
    let plan = db_i64(
        db,
        "SELECT id FROM content_article WHERE slug = 'quality-plan'",
    );

    let (_server, port) = serve(db, Path::new(s), &dir.path().join("serve.log"), &[]);
    let mut ed = Browser::new(port);
    wait_for("the sign-in page", || {
        ed.get("/account/login/").status == 200
    });
    assert_eq!(ed.login("ed1@example.org", ED_PW).status, 303);
    let csrf = hidden(&ed.get("/admin/releases/").body, "_csrf");
    assert_eq!(
        ed.post(
            "/admin/releases/",
            &[("_csrf", &csrf), ("name", "Quality day")]
        )
        .status,
        303
    );
    let rid = db_i64(
        db,
        "SELECT id FROM engine_releases WHERE name = 'Quality day'",
    );
    let here = format!("/admin/releases/{rid}/");
    let add = |ed: &mut Browser, slug: &str| {
        let r = ed.post(
            &here,
            &[
                ("_csrf", &csrf),
                ("action", "add"),
                ("type", "article"),
                ("item", slug),
            ],
        );
        assert_eq!(r.status, 303, "adding {slug}: {}", r.body);
    };
    add(&mut ed, "quality-plan");
    add(&mut ed, "quality-notes");

    // --- Refused: the dead link blocks, nothing is published ---------------
    let mut admin = Browser::new(port);
    assert_eq!(admin.sign_in("admin@example.org").status, 303);
    let acsrf = hidden(&admin.get(&here).body, "_csrf");
    let r = admin.post(&here, &[("_csrf", &acsrf), ("action", "publish")]);
    assert_eq!(r.status, 303, "{}", r.body);
    let state = || {
        db_i64(
            db,
            &format!(
                "SELECT count(*) FROM engine_releases WHERE id = {rid} AND state = 'published'"
            ),
        )
    };
    assert_eq!(state(), 0, "a blocking check refuses the release");
    assert_eq!(
        db_i64(
            db,
            &format!(
                "SELECT count(*) FROM engine_releases WHERE id = {rid} AND state = 'failed'
                 AND last_error LIKE '%/articles/no-such-page/%'
                 AND last_error NOT LIKE '%quality-notes%'"
            )
        ),
        1,
        "failed, naming the dead link only: the link to the other draft resolves"
    );
    assert_eq!(
        db_i64(
            db,
            "SELECT count(*) FROM content_article WHERE slug LIKE 'quality-%' AND status = 'published'"
        ),
        0
    );
    let page = admin.get(&format!("{here}?checks=1"));
    assert_eq!(page.status, 200);
    assert!(page.body.contains("Quality checks"), "the results panel");
    assert!(page.body.contains("Broken internal link"));
    assert!(page.body.contains("/articles/no-such-page/"));
    assert!(
        page.body.contains("Blocks:"),
        "text labels, not colour alone"
    );

    // --- Fixed and taken again: published ----------------------------------
    engine(
        db,
        &[
            "content",
            "set",
            "--site",
            s,
            "article",
            &plan.to_string(),
            "--set",
            "body=See [the notes](/articles/quality-notes/).",
        ],
        None,
    );
    add(&mut ed, "quality-plan");
    let r = admin.post(&here, &[("_csrf", &acsrf), ("action", "publish")]);
    assert_eq!(r.status, 303, "{}", r.body);
    assert_eq!(state(), 1, "published once the link is fixed");
    assert_eq!(
        db_i64(
            db,
            "SELECT count(*) FROM content_article WHERE slug LIKE 'quality-%' AND status = 'published'"
        ),
        2
    );
}

/// Like `wait_for`, with room for a node's start and its first job poll.
fn wait_until(what: &str, mut f: impl FnMut() -> bool) {
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(60) {
        if f() {
            return;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    panic!("timed out waiting for {what}");
}
