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
//! * edits staged over live pages (D053) stay unseen until their release
//!   publishes them, and survive its rollback;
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

/// A checker during whose work the member is edited and approved again.
struct Racing {
    store: engine_content::store::Store,
    release: i64,
    item: i64,
}

type Fut<'a, T> = engine_admin::preview::BoxFuture<'a, anyhow::Result<T>>;

impl engine_admin::preview::Preview for Racing {
    fn render<'a>(
        &'a self,
        _: &'a engine_content::store::Item,
        _: &'a axum::http::HeaderMap,
        _: bool,
    ) -> Fut<'a, Option<String>> {
        Box::pin(async { Ok(None) })
    }
    fn render_site<'a>(
        &'a self,
        _: String,
        _: Vec<engine_content::store::Item>,
        _: &'a str,
        _: &'a axum::http::HeaderMap,
    ) -> Fut<'a, Option<String>> {
        Box::pin(async { Ok(None) })
    }
    fn quality<'a>(
        &'a self,
        _: Option<String>,
        _: Vec<engine_content::store::Item>,
        check: Vec<(usize, engine_content::quality::Rules)>,
    ) -> Fut<'a, Vec<Option<engine_content::quality::Report>>> {
        Box::pin(async move {
            use engine_content::store::{Actor, Changes};
            let ch = Changes::default().set("body", "Never checked.");
            let done = self
                .store
                .update("article", self.item, 1, &ch, &Actor::cli(None))
                .await?;
            engine_db::testing::exec_sql(
                self.store.db(),
                &format!(
                    "UPDATE engine_release_items SET draft_version = {0}, approved_version = {0}
                     WHERE release_id = {1}",
                    done.version, self.release
                ),
            )
            .await?;
            Ok(check.iter().map(|_| None).collect())
        })
    }
}

/// What a release publishes is what its checks saw, not a version approved
/// while they ran.
#[tokio::test(flavor = "multi_thread")]
async fn a_member_changed_during_the_checks_is_not_published() {
    let Some(t) = TestDb::create("releases_race").await else {
        return;
    };
    let (url, dir) = (t.url.clone(), tempfile::tempdir().unwrap());
    let site = dir.path().join("site");
    let at = site.clone();
    tokio::task::spawn_blocking(move || {
        copy_dir(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/cms-site"),
            &at,
        );
        let s = at.to_str().unwrap();
        engine(&url, &["migrate", "--site", s], None);
        let new = ["content", "create", "--site", s, "article"];
        let set = ["--set", "title=Raced", "--set", "body=Checked."];
        engine(&url, &[&new[..], &set[..]].concat(), None);
        db_exec(
            &url,
            "INSERT INTO engine_releases (name) VALUES ('Raced');
             INSERT INTO engine_release_items
                (release_id, item_type, item_id, draft_version, approved_version)
             SELECT r.id, 'article', a.id, a.version, a.version
             FROM engine_releases r, content_article a WHERE a.slug = 'raced'",
        );
    })
    .await
    .unwrap();
    let mut c = engine_db::DbConfig::new(t.url.clone());
    c.max_connections = 3;
    let d = engine_db::Db::connect(&c).await.unwrap();
    let one = async |sql: &str| engine_db::testing::query_i64(&d, sql).await.unwrap();
    let release = one("SELECT id FROM engine_releases").await;
    let item = one("SELECT id FROM content_article WHERE slug = 'raced'").await;
    let reg = engine_content::Registry::load(&site).unwrap();
    let store = engine_content::store::Store::new(d.clone(), std::sync::Arc::new(reg));
    let racing = Racing {
        store: store.clone(),
        release,
        item,
    };
    let actor = engine_content::store::Actor::cli(None);
    let r = engine_admin::releases::publish(&store, Some(&racing), release, &actor, false).await;
    assert!(
        matches!(r, Ok(engine_admin::releases::Published::Failed(_))),
        "{r:?}"
    );
    assert_eq!(
        one("SELECT count(*) FROM content_article WHERE status = 'published'").await,
        0
    );
    d.close().await;
    t.cleanup().await;
}

fn db_exec(db: &str, sql: &str) {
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

fn db_i64(db: &str, sql: &str) -> i64 {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let mut c = engine_db::DbConfig::new(url_of(db, sql));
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
    // Edits another type only: builds releases too, but may not see articles.
    db_exec(
        db,
        r#"INSERT INTO engine_roles (name, label, grants) VALUES ('people', 'People',
           '{"types": {"author": {"view": true, "edit": true}}}')"#,
    );
    let new = ["user", "create", "--site", s, "--email", "pe@example.org"];
    let who = ["--name", "pe", "--role", "people", "--password-stdin"];
    engine(
        db,
        &[&new[..], &who[..]].concat(),
        Some(&format!("{ED_PW}\n")),
    );
    passwords_on(db, Path::new(s));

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
    let mut people = Browser::new(port);
    assert_eq!(people.login("pe@example.org", ED_PW).status, 303);
    let r = people.get(&here);
    assert_eq!(r.status, 200, "{}", r.body);
    assert!(
        !r.body.contains("Launch one"),
        "a draft's title is for who may view its type: {}",
        r.body
    );
    assert_eq!(people.get(&preview).status, 403, "and so is its page");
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
/// published; a link to another draft of the same release, or to a path
/// with a redirect, counts as resolved, and one to a `410 Gone` path does
/// not. Fixed and taken again, the release publishes.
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
        "See [the notes](/articles/quality-notes/), [the gone page](/articles/no-such-page/), \
         [the moved page](/old-notes/) and [the removed page](/removed-notes/).",
    );
    // The first is stored without its trailing slash, as an import may.
    db_exec(
        db,
        "INSERT INTO engine_redirects (from_path, to_url, status) VALUES
         ('/old-notes', '/articles/', 301), ('/removed-notes/', '', 410)",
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
                 AND last_error LIKE '%/removed-notes/%'
                 AND last_error NOT LIKE '%quality-notes%'
                 AND last_error NOT LIKE '%old-notes%'"
            )
        ),
        1,
        "failed, naming the dead links only: the other draft and the redirect resolve"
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
            "body=See [the notes](/articles/quality-notes/) and [the moved page](/old-notes/).",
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

/// Draft-over-live (D053): an edit to a published page waits beside it,
/// unseen by every public output, and goes out with a release of new and
/// live pages; the rollback keeps a newer staged draft, and a copy of the
/// rolled-back release stages the page's draft again. Then the same
/// through the review workflow.
#[tokio::test(flavor = "multi_thread")]
async fn release_of_new_and_live_pages_with_staged_drafts() {
    let Some(t) = TestDb::create("release_staged").await else {
        return;
    };
    let url = t.url.clone();
    tokio::task::spawn_blocking(move || staged_scenario(&url))
        .await
        .unwrap();
    t.cleanup().await;
}

fn staged_scenario(db: &str) {
    let dir = tempfile::tempdir().unwrap();
    let site = dir.path().join("site");
    copy_dir(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/cms-site"),
        &site,
    );
    let s = site.to_str().unwrap();
    engine(db, &["migrate", "--site", s], None);
    engine(db, &["content", "seed", "--site", s], None);
    for (who, role, pw) in [
        ("admin", None, ADMIN_PW),
        ("ed1", Some("editor"), ED_PW),
        ("ed2", Some("editor"), ED_PW),
    ] {
        let email = format!("{who}@example.org");
        let mut args = vec![
            "user", "create", "--site", s, "--email", &email, "--name", who,
        ];
        if let Some(r) = role {
            args.extend(["--role", r]);
        }
        args.push("--password-stdin");
        engine(db, &args, Some(&format!("{pw}\n")));
    }
    passwords_on(db, Path::new(s));
    for (title, body) in [("Live page", "Zebra text."), ("New page", "Okapi text.")] {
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
                "summary=A summary.",
                "--set",
                &format!("body={body}"),
            ],
            None,
        );
    }
    engine(
        db,
        &["content", "publish", "--site", s, "article", "live-page"],
        None,
    );
    engine(db, &["build", "--site", s], None);
    let id_of = |slug: &str| {
        db_i64(
            db,
            &format!("SELECT id FROM content_article WHERE slug = '{slug}'"),
        )
    };
    let (live, new) = (id_of("live-page"), id_of("new-page"));
    let staged_version = || {
        db_i64(
            db,
            &format!(
                "SELECT coalesce(max(version), 0)::bigint FROM engine_staged_drafts WHERE item_id = {live}"
            ),
        )
    };
    let live_version = || {
        db_i64(
            db,
            &format!("SELECT version::bigint FROM content_article WHERE id = {live}"),
        )
    };
    let file =
        |rel: &str| std::fs::read_to_string(site.join("public").join(rel)).unwrap_or_default();

    let out = engine(
        db,
        &[
            "api",
            "token",
            "create",
            "--site",
            s,
            "--email",
            "ed1@example.org",
            "--name",
            "reader",
            "--scope",
            "read",
        ],
        None,
    );
    let token = out
        .split_whitespace()
        .find(|w| w.starts_with("wr_"))
        .unwrap_or_else(|| panic!("no token: {out}"))
        .to_string();

    let (_server, port) = serve(db, Path::new(s), &dir.path().join("serve.log"), &[]);
    let mut ed = Browser::new(port);
    wait_for("the sign-in page", || {
        ed.get("/account/login/").status == 200
    });
    assert_eq!(ed.login("ed1@example.org", ED_PW).status, 303);
    let mut anon = Browser::new(port);
    // Everything the public can read.
    let mut public = || {
        let api = anon.api(
            "GET",
            &format!("/api/v1/content/article/{live}"),
            &token,
            None,
            &[],
        );
        assert_eq!(api.status, 200, "{}", api.body);
        let mut found = vec![
            file("articles/live-page/index.html"),
            file("articles/index.html"),
            file("articles/feed.xml"),
            file("sitemap.xml"),
            api.body,
        ];
        for q in ["zebra", "walrus"] {
            let hits = anon.get(&format!("/search/?q={q}")).body;
            found.push(hits.contains("/articles/live-page/").to_string());
        }
        found
    };
    let before = public();
    assert!(before[0].contains("Zebra text") && before[2].contains("Live page"));
    assert_eq!(before[5..], ["true", "false"]);

    // --- Stage an edit over the live page ---------------------------------
    let edit = format!("/admin/content/article/{live}/");
    let staged = format!("{edit}staged/");
    let page = ed.get(&edit);
    assert!(page.body.contains("Save as draft over the live page"));
    let csrf = hidden(&page.body, "_csrf");
    let version = hidden(&page.body, "_version");
    let mark = db_i64(db, "SELECT coalesce(max(id), 0) FROM engine_changes");
    let stage = [
        ("_csrf", csrf.as_str()),
        ("_version", version.as_str()),
        ("_action", "save"),
        ("_status", "published"),
        ("_slug", "moved-page"),
        ("title", "Walrus page"),
        ("body", "Walrus text."),
    ];
    let r = ed.post(&edit, &stage);
    assert_eq!((r.status, r.location()), (303, edit.as_str()), "{}", r.body);
    assert_eq!(
        db_i64(db, "SELECT coalesce(max(id), 0) FROM engine_changes"),
        mark,
        "nothing for the publisher, search or webhooks to act on"
    );
    assert_eq!(public(), before, "nothing public changed");
    assert_eq!(anon_status(port, "/articles/moved-page/"), 404);
    let page = ed.get(&staged);
    assert!(page.body.contains("You are editing the staged draft"));
    assert!(page.body.contains("Walrus text."));
    let page = ed.get(&edit);
    assert!(page.body.contains("Walrus text.") && !page.body.contains("Zebra text."));
    assert!(
        ed.get(&format!("{edit}preview/"))
            .body
            .contains("Walrus text.")
    );
    // A second draft does not replace the first unseen.
    let r = ed.post(&edit, &stage);
    assert_eq!(r.status, 409, "one staged draft per item");

    // --- A release of a new page and the live page's draft ----------------
    assert_eq!(
        ed.post("/admin/releases/", &[("_csrf", &csrf), ("name", "Mixed")])
            .status,
        303
    );
    let rid = db_i64(db, "SELECT id FROM engine_releases WHERE name = 'Mixed'");
    let here = format!("/admin/releases/{rid}/");
    for id in [live, new] {
        let r = ed.post(
            &here,
            &[
                ("_csrf", &csrf),
                ("action", "add"),
                ("type", "article"),
                ("item", &id.to_string()),
            ],
        );
        assert_eq!(r.status, 303, "{}", r.body);
    }
    assert_eq!(
        ed.post(
            &here,
            &[
                ("_csrf", &csrf),
                ("action", "add"),
                ("type", "article"),
                ("item", "why-wrought-iron-lasts")
            ]
        )
        .status,
        409,
        "a published item without a draft has nothing to release"
    );
    let shown = ed.get(&format!("{here}preview/articles/moved-page/"));
    assert!(shown.body.contains("Walrus text."), "{}", shown.body);
    let list = ed.get(&format!("{here}preview/articles/")).body;
    assert!(list.contains("New page") && list.contains("Walrus page"));
    assert!(!list.contains("Live page"));

    let mut admin = Browser::new(port);
    assert_eq!(admin.sign_in("admin@example.org").status, 303);
    let acsrf = hidden(&admin.get(&here).body, "_csrf");
    // The release's embargo holds the staged draft from every other path.
    let embargo = |admin: &mut Browser, at: &str| {
        let r = admin.post(
            &here,
            &[("_csrf", &acsrf), ("action", "embargo"), ("embargo", at)],
        );
        assert_eq!(r.status, 303, "{}", r.body);
    };
    embargo(&mut admin, "2099-01-01T00:00");
    let publish_staged = |ed: &mut Browser| {
        ed.post(
            &staged,
            &[
                ("_csrf", &csrf),
                ("_version", &staged_version().to_string()),
                ("_action", "publish"),
            ],
        )
    };
    let r = publish_staged(&mut ed);
    assert_eq!(r.status, 409, "{}", r.body);
    assert!(r.body.contains("embargoed until"), "{}", r.body);
    embargo(&mut admin, "");
    assert_eq!(public(), before, "still nothing public changed");

    let r = admin.post(&here, &[("_csrf", &acsrf), ("action", "publish")]);
    assert_eq!(
        r.location(),
        format!("{here}?notice=published"),
        "{}",
        r.body
    );
    wait_until("both pages to be live", || {
        file("articles/moved-page/index.html").contains("Walrus text.")
            && file("articles/new-page/index.html").contains("Okapi text.")
    });
    assert_eq!(
        db_i64(
            db,
            &format!(
                "SELECT count(*) FROM engine_release_items WHERE release_id = {rid} AND
                 ((item_id = {live} AND staged AND live_version = 2 AND published_version = 3)
                  OR (item_id = {new} AND NOT staged AND live_version IS NULL))"
            )
        ),
        2,
        "what each member replaced and published is recorded"
    );
    assert_eq!(staged_version(), 0, "published, so no draft is left");

    // --- Rolled back, a newer staged draft kept ---------------------------
    let stage_again = |ed: &mut Browser, title: &str| {
        let r = ed.post(
            &edit,
            &[
                ("_csrf", &csrf),
                ("_version", &live_version().to_string()),
                ("_action", "save"),
                ("title", title),
            ],
        );
        assert_eq!(r.status, 303, "{}", r.body);
    };
    stage_again(&mut ed, "Newer draft");
    let newer = staged_version();
    let r = admin.post(&here, &[("_csrf", &acsrf), ("action", "rollback")]);
    assert_eq!(
        r.location(),
        format!("{here}?notice=rolled-back"),
        "{}",
        r.body
    );
    wait_until("the old page to be back", || {
        file("articles/live-page/index.html").contains("Zebra text.")
            && file("articles/new-page/index.html").is_empty()
            && file("articles/moved-page/index.html").is_empty()
    });
    assert_eq!(staged_version(), newer, "the newer staged draft is kept");
    let page = ed.get(&staged).body;
    assert!(page.contains("Newer draft") && page.contains("The live page changed since"));
    assert_eq!(
        publish_staged(&mut ed).status,
        409,
        "not over a live version it was not made from"
    );
    // Once the editor has checked the live version, it may.
    let r = ed.post(
        &staged,
        &[
            ("_csrf", &csrf),
            ("_version", &newer.to_string()),
            ("_base", "3"),
            ("_rebase", &live_version().to_string()),
            ("_action", "save"),
            ("title", "Newer draft"),
        ],
    );
    assert_eq!(r.status, 303, "{}", r.body);
    assert!(!ed.get(&staged).body.contains("The live page changed since"));
    let r = ed.post(
        &staged,
        &[
            ("_csrf", &csrf),
            ("_version", &staged_version().to_string()),
            ("_action", "discard"),
        ],
    );
    assert_eq!(r.status, 303, "{}", r.body);
    assert_eq!(staged_version(), 0);

    // --- A copy stages the replaced page's draft again --------------------
    let r = ed.post(&here, &[("_csrf", &csrf), ("action", "copy")]);
    assert_eq!(r.status, 303, "{}", r.body);
    let copy = r.location().split('?').next().unwrap().to_string();
    assert!(ed.get(&staged).body.contains("Walrus text."));
    let r = admin.post(&copy, &[("_csrf", &acsrf), ("action", "publish")]);
    assert_eq!(
        r.location(),
        format!("{copy}?notice=published"),
        "{}",
        r.body
    );
    wait_until("the copy to be live", || {
        file("articles/moved-page/index.html").contains("Walrus text.")
            && file("articles/new-page/index.html").contains("Okapi text.")
    });

    // --- Review: the staged draft is sent, seen and approved --------------
    let r = admin.post(
        "/admin/workflows/",
        &[
            ("_csrf", &acsrf),
            ("action", "save"),
            ("type", "article"),
            ("section", ""),
            ("name", "Sign-off"),
            ("step_name_1", "Second pair of eyes"),
            ("step_role_1", "editor"),
            ("step_user_1", ""),
            ("step_quorum_1", "1"),
            ("step_due_1", "24"),
        ],
    );
    assert_eq!(r.status, 303, "{}", r.body);
    let broken = "See [this](/articles/no-such-page/).";
    let r = ed.post(
        &edit,
        &[
            ("_csrf", &csrf),
            ("_version", &live_version().to_string()),
            ("_action", "save"),
            ("title", "Reviewed page"),
            ("body", broken),
        ],
    );
    assert_eq!(r.status, 303, "{}", r.body);
    let review = format!("{edit}review/");
    let r = ed.post(&review, &[("_csrf", &csrf), ("action", "submit")]);
    assert_eq!(r.status, 303, "{}", r.body);
    let mut ed2 = Browser::new(port);
    assert_eq!(ed2.login("ed2@example.org", ED_PW).status, 303);
    assert!(ed2.get("/admin/review/").body.contains("Reviewed page"));
    let csrf2 = hidden(&ed2.get(&edit).body, "_csrf");
    let approve = |ed2: &mut Browser| {
        ed2.post(
            &review,
            &[
                ("_csrf", &csrf2),
                ("action", "approve"),
                ("_version", &staged_version().to_string()),
                ("quality_reason", "Fine."),
            ],
        )
    };
    let r = approve(&mut ed2);
    assert!(
        r.location().contains("quality-blocked"),
        "the checks read the staged draft: {}",
        r.location()
    );
    let r = ed.post(
        &staged,
        &[
            ("_csrf", &csrf),
            ("_version", &staged_version().to_string()),
            ("_base", &live_version().to_string()),
            ("_action", "save"),
            ("body", "Reviewed text."),
        ],
    );
    assert_eq!(r.status, 303, "{}", r.body);
    let was = live_version();
    let r = approve(&mut ed2);
    assert!(r.location().ends_with("notice=approved"), "{}", r.body);
    assert_eq!((live_version(), staged_version()), (was + 1, 0));
    wait_until("the approved draft to be live", || {
        file("articles/moved-page/index.html").contains("Reviewed text.")
    });
}

fn anon_status(port: u16, path: &str) -> u16 {
    Browser::new(port).get(path).status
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
