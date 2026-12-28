//! Spec v1.2, releases part 2, against the real `engine` binary and a
//! throwaway database (`scripts/check-campaign.sh` runs this file and never
//! skips it):
//!
//! * `campaign`: a twenty-page campaign in two languages (ten articles and
//!   their Polish translations) goes through a two-step workflow approved
//!   by two roles (legal, then editor), is previewed whole, published at a
//!   set time and rolled back in one action (an item edited since is
//!   listed for confirmation first). The published output is checked at
//!   each stage: pages, the feed and the sitemap.
//! * `embargo_and_unpublish`: an embargoed item or release is never
//!   published early by any path (the store, publish now, the scheduled
//!   job), and nothing of it reaches the pages, feed, sitemap, search or
//!   webhooks until the embargo ends; then the same checks see it. Scheduled
//!   unpublish of one item and of a release, through the due job.
//! * `staged_edits_across_features`: a release of edits staged over live
//!   pages (D053) goes through a two-role workflow whose quality checks
//!   refuse a dead link first, is previewed whole, publishes at a set time
//!   and rolls back in one action. Until it is published, and again after
//!   the rollback, the pages, feed, sitemap and search have only the live
//!   version.
//!
//! Needs the `app` features (`--all-features`) and
//! ENGINE_TEST_DATABASE_URL; skipped otherwise (the check script sets
//! HAMMERWRIGHT_REQUIRE_DB so it fails instead).

#![cfg(all(feature = "workflow", feature = "jobs", feature = "publish"))]

mod common;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use common::*;
use engine_content::store::{Actor, Changes, SaveError, Status, Store};
use engine_db::testing::TestDb;

const ADMIN_PW: &str = "admin password, long enough";
const PW: &str = "editor password, long enough";
const PAGES: usize = 10;

fn rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
}

async fn connect(db: &str) -> engine_db::Db {
    let mut c = engine_db::DbConfig::new(db.to_string());
    c.max_connections = 2;
    engine_db::Db::connect(&c).await.unwrap()
}

fn db_exec(db: &str, sql: &str) {
    rt().block_on(async {
        let d = connect(&url_of(db, sql)).await;
        engine_db::testing::exec_sql(&d, sql).await.unwrap();
        d.close().await;
    });
}

fn db_i64(db: &str, sql: &str) -> i64 {
    rt().block_on(async {
        let d = connect(&url_of(db, sql)).await;
        let n = engine_db::testing::query_i64(&d, sql).await.unwrap();
        d.close().await;
        n
    })
}

/// Run `f` with the site's content store (in this process: no lifecycle
/// hooks, so the store's own checks are what is tested).
fn with_store<T>(db: &str, site: &Path, f: impl AsyncFnOnce(&Store) -> T) -> T {
    rt().block_on(async {
        let d = connect(db).await;
        let reg = engine_content::Registry::load(site).unwrap();
        let store = Store::new(d.clone(), Arc::new(reg));
        let out = f(&store).await;
        d.close().await;
        out
    })
}

fn require_db() -> bool {
    if std::env::var_os("HAMMERWRIGHT_REQUIRE_DB").is_some()
        && std::env::var_os(engine_db::testing::TEST_URL_ENV).is_none()
    {
        panic!("HAMMERWRIGHT_REQUIRE_DB is set: this check needs ENGINE_TEST_DATABASE_URL");
    }
    true
}

/// The cms example, with a webhook endpoint on a closed local port (the
/// deliveries are written, never sent anywhere) and, with `polish`,
/// articles translatable into Polish.
fn site(dir: &Path, polish: bool) -> PathBuf {
    let site = dir.join("site");
    copy_dir(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/cms-site"),
        &site,
    );
    let mut toml = std::fs::read_to_string(site.join("site.toml")).unwrap();
    toml.push_str(
        "\n[[webhooks]]\nname = \"leaks\"\nurl = \"http://127.0.0.1:9/hooks\"\n\
         events = [\"content.*\"]\nsecret_env = \"CAMPAIGN_HOOK_SECRET\"\n",
    );
    if polish {
        toml = toml.replacen(
            "\n[database]\n",
            "\n[i18n]\nlocales = [\"en\", \"pl\"]\n\n[database]\n",
            1,
        );
        toml = toml.replacen(
            "[[routes]]\npath = \"/articles/{slug}/\"\ntype = \"article\"\ntemplate = \"article.html\"\n",
            "[[routes]]\npath = \"/articles/{slug}/\"\ntype = \"article\"\ntemplate = \"article.html\"\n\
             [routes.paths]\npl = \"/artykuly/{slug}/\"\n",
            1,
        );
        let t = std::fs::read_to_string(site.join("types/article.toml")).unwrap();
        std::fs::write(
            site.join("types/article.toml"),
            t.replacen(
                "label = \"Article\"",
                "label = \"Article\"\ntranslatable = true",
                1,
            ),
        )
        .unwrap();
    }
    std::fs::write(site.join("site.toml"), toml).unwrap();
    if polish {
        let reg = engine_content::types::Registry::load(&site).unwrap();
        engine_content::schema::sync(&site, &reg, Default::default()).unwrap();
    }
    site
}

const ENV: &[(&str, &str)] = &[("CAMPAIGN_HOOK_SECRET", "a webhook secret, long enough")];

fn user(db: &str, s: &str, who: &str, role: Option<&str>, pw: &str) {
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

fn public(site: &Path, rel: &str) -> String {
    std::fs::read_to_string(site.join("public").join(rel)).unwrap_or_default()
}

fn page_exists(site: &Path, rel: &str) -> bool {
    site.join("public").join(rel).join("index.html").exists()
}

/// Like `wait_for`, with room for a node's start, its first job poll and a
/// rebuild.
fn wait_until(what: &str, mut f: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(90);
    while Instant::now() < end {
        if f() {
            return;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    panic!("timed out waiting for {what}");
}

/// Make the due job run at the next poll of the node started next.
fn due_now(db: &str) {
    db_exec(
        db,
        "UPDATE engine_job_schedules SET next_run_at = now() WHERE name = 'engine.releases.due'",
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn campaign() {
    require_db();
    let Some(t) = TestDb::create("campaign").await else {
        return;
    };
    let url = t.url.clone();
    tokio::task::spawn_blocking(move || campaign_scenario(&url))
        .await
        .unwrap();
    t.cleanup().await;
}

fn campaign_scenario(db: &str) {
    let dir = tempfile::tempdir().unwrap();
    let site = site(dir.path(), true);
    let s = site.to_str().unwrap();
    engine(db, &["migrate", "--site", s], None);
    engine(db, &["content", "seed", "--site", s], None);
    engine(db, &["build", "--site", s], None);
    db_exec(
        db,
        r#"INSERT INTO engine_roles (name, label, is_admin, grants) VALUES
           ('legal', 'Legal', false, '{"types": {"*": {"view": true, "edit": true}}}')"#,
    );
    user(db, s, "admin", None, ADMIN_PW);
    user(db, s, "ed1", Some("editor"), PW);
    user(db, s, "ed2", Some("editor"), PW);
    user(db, s, "l1", Some("legal"), PW);
    passwords_on(db, &site);

    // Ten articles and their Polish translations: twenty pages, drafts.
    let ids: Vec<i64> = with_store(db, &site, async |st: &Store| {
        let actor = Actor::cli(Some("campaign".into()));
        let mut ids = Vec::new();
        for n in 1..=PAGES {
            let en = st
                .create(
                    "article",
                    &Changes::default()
                        .set("title", format!("Campaign page {n}"))
                        .set("body", format!("Spring campaign, part {n}.")),
                    &actor,
                )
                .await
                .unwrap();
            let pl = st
                .create_translation("article", en.id, "pl", &actor)
                .await
                .unwrap();
            let pl = st
                .update(
                    "article",
                    pl.id,
                    pl.version,
                    &Changes::default()
                        .set("title", format!("Strona kampanii {n}"))
                        .set("body", format!("Wiosenna kampania, część {n}.")),
                    &actor,
                )
                .await
                .unwrap();
            ids.push(en.id);
            ids.push(pl.id);
        }
        ids
    });
    assert_eq!(ids.len(), 2 * PAGES);
    let id_list = ids
        .iter()
        .map(|i| i.to_string())
        .collect::<Vec<_>>()
        .join(", ");
    let published = || {
        db_i64(
            db,
            &format!(
                "SELECT count(*) FROM content_article WHERE id IN ({id_list}) AND status = 'published'"
            ),
        )
    };
    assert_eq!(published(), 0);

    let (server, port) = serve(db, &site, &dir.path().join("serve-a.log"), ENV);
    let mut admin = Browser::new(port);
    wait_for("the sign-in page", || {
        admin.get("/account/login/").status == 200
    });
    assert_eq!(admin.sign_in("admin@example.org").status, 303);
    let acsrf = hidden(&admin.get("/admin/workflows/").body, "_csrf");
    // Two steps, two roles: legal, then an editor.
    let r = admin.post(
        "/admin/workflows/",
        &[
            ("_csrf", &acsrf),
            ("action", "save"),
            ("type", "article"),
            ("section", ""),
            ("name", "Campaign review"),
            ("step_name_1", "Legal check"),
            ("step_role_1", "legal"),
            ("step_user_1", ""),
            ("step_quorum_1", "1"),
            ("step_due_1", "24"),
            ("step_name_2", "Editor sign-off"),
            ("step_role_2", "editor"),
            ("step_user_2", ""),
            ("step_quorum_2", "1"),
            ("step_due_2", "24"),
        ],
    );
    assert_eq!(r.status, 303, "{}", r.body);
    assert_eq!(db_i64(db, "SELECT count(*) FROM engine_workflow_step"), 2);

    // --- An editor builds the release from the twenty drafts -------------
    let mut ed1 = Browser::new(port);
    assert_eq!(ed1.login("ed1@example.org", PW).status, 303);
    let csrf = hidden(&ed1.get("/admin/releases/").body, "_csrf");
    let r = ed1.post(
        "/admin/releases/",
        &[("_csrf", &csrf), ("name", "Spring campaign")],
    );
    assert_eq!(r.status, 303, "{}", r.body);
    let rid = db_i64(
        db,
        "SELECT id FROM engine_releases WHERE name = 'Spring campaign'",
    );
    let here = format!("/admin/releases/{rid}/");
    for id in &ids {
        let r = ed1.post(
            &here,
            &[
                ("_csrf", &csrf),
                ("action", "add"),
                ("type", "article"),
                ("item", &id.to_string()),
            ],
        );
        assert_eq!(r.status, 303, "adding #{id}: {}", r.body);
    }
    let approved = || {
        db_i64(
            db,
            &format!(
                "SELECT count(*) FROM engine_release_items WHERE release_id = {rid} AND approved_version = draft_version"
            ),
        )
    };
    assert_eq!(
        approved(),
        0,
        "the workflow covers articles: not cleared yet"
    );

    // --- Two roles approve each page through the two steps ---------------
    let mut l1 = Browser::new(port);
    assert_eq!(l1.login("l1@example.org", PW).status, 303);
    let mut ed2 = Browser::new(port);
    assert_eq!(ed2.login("ed2@example.org", PW).status, 303);
    for id in &ids {
        let edit_url = format!("/admin/content/article/{id}/");
        let review_url = format!("{edit_url}review/");
        let act = |b: &mut Browser, action: &str| {
            let edit = b.get(&edit_url);
            assert_eq!(edit.status, 200, "{}", edit.body);
            let (c, v) = (hidden(&edit.body, "_csrf"), hidden(&edit.body, "_version"));
            let r = b.post(
                &review_url,
                &[
                    ("_csrf", &c),
                    ("_version", &v),
                    ("action", action),
                    ("note", ""),
                ],
            );
            assert_eq!(r.status, 303, "{action} #{id}: {}", r.body);
        };
        act(&mut ed1, "submit");
        act(&mut l1, "approve");
        act(&mut ed2, "approve");
    }
    assert_eq!(
        approved(),
        2 * PAGES as i64,
        "every page cleared for the release"
    );
    assert_eq!(
        published(),
        0,
        "the last approval does not publish a member"
    );
    assert!(!page_exists(&site, "articles/campaign-page-1"));
    assert!(!public(&site, "articles/feed.xml").contains("Campaign page"));

    // --- Previewed whole, in both languages --------------------------------
    for (path, text) in [
        ("articles/campaign-page-3/", "Campaign page 3"),
        ("pl/artykuly/campaign-page-3/", "Strona kampanii 3"),
    ] {
        let r = admin.get(&format!("{here}preview/{path}"));
        assert_eq!(r.status, 200, "{path}: {}", r.body);
        assert!(r.body.contains(text), "{path}");
    }
    let mut anon = Browser::new(port);
    assert_ne!(
        anon.get(&format!("{here}preview/articles/campaign-page-3/"))
            .status,
        200
    );

    // --- Published at a set time --------------------------------------------
    let acsrf = hidden(&admin.get(&here).body, "_csrf");
    let r = admin.post(
        &here,
        &[
            ("_csrf", &acsrf),
            ("action", "schedule"),
            ("publish_at", "2099-04-01T09:00"),
        ],
    );
    assert_eq!(r.status, 303, "{}", r.body);
    drop(server);
    // The set time comes a few seconds after the node starts.
    db_exec(
        db,
        &format!(
            "UPDATE engine_releases SET publish_at = now() + interval '4 seconds' WHERE id = {rid}"
        ),
    );
    due_now(db);
    let (server, port) = serve(db, &site, &dir.path().join("serve-b.log"), ENV);
    assert_eq!(published(), 0, "not before its time");
    wait_until("the release to be published", || {
        published() == 2 * PAGES as i64
    });
    assert_eq!(
        db_i64(
            db,
            &format!(
                "SELECT count(*) FROM engine_releases WHERE id = {rid} AND published_at >= publish_at"
            )
        ),
        1,
        "published at its time, not before"
    );
    let missing = || {
        let mut m = Vec::new();
        if !page_exists(&site, &format!("articles/campaign-page-{PAGES}")) {
            m.push("en page");
        }
        if !page_exists(&site, &format!("pl/artykuly/campaign-page-{PAGES}")) {
            m.push("pl page");
        }
        if !public(&site, "articles/feed.xml").contains("Campaign page") {
            m.push("feed");
        }
        if !public(&site, "sitemap-en.xml").contains("/articles/campaign-page-1/")
            || !public(&site, "sitemap-pl.xml").contains("/pl/artykuly/campaign-page-1/")
        {
            m.push("sitemap");
        }
        m
    };
    let end = Instant::now() + Duration::from_secs(90);
    while !missing().is_empty() && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(250));
    }
    assert!(
        missing().is_empty(),
        "published output lacks {:?}; public/: {:?}; sitemap: {}",
        missing(),
        std::fs::read_dir(site.join("public"))
            .unwrap()
            .flatten()
            .map(|e| e.file_name())
            .collect::<Vec<_>>(),
        public(&site, "sitemap.xml")
            .chars()
            .take(600)
            .collect::<String>()
    );
    for n in 1..=PAGES {
        assert!(page_exists(&site, &format!("articles/campaign-page-{n}")));
        assert!(page_exists(
            &site,
            &format!("pl/artykuly/campaign-page-{n}")
        ));
    }

    // --- Rolled back in one action ------------------------------------------
    let mut admin = Browser::new(port);
    wait_for("the sign-in page", || {
        admin.get("/account/login/").status == 200
    });
    assert_eq!(admin.sign_in("admin@example.org").status, 303);
    let acsrf = hidden(&admin.get(&here).body, "_csrf");
    // One page is edited after publishing: the rollback lists it first.
    db_exec(
        db,
        &format!(
            "UPDATE content_article SET version = version + 1 WHERE id = {}",
            ids[4]
        ),
    );
    let r = admin.post(&here, &[("_csrf", &acsrf), ("action", "rollback")]);
    assert_eq!(r.status, 409, "{}", r.body);
    assert!(
        r.body.contains("Campaign page 3"),
        "the edited page is listed: {}",
        r.body
    );
    assert!(r.body.contains("name=\"confirm\""));
    assert_eq!(
        published(),
        2 * PAGES as i64,
        "nothing changed before confirming"
    );
    let r = admin.post(
        &here,
        &[
            ("_csrf", &acsrf),
            ("action", "rollback"),
            ("confirm", "yes"),
        ],
    );
    assert_eq!(r.status, 303, "{}", r.body);
    assert_eq!(published(), 0, "pages new in the release are drafts again");
    assert_eq!(
        db_i64(
            db,
            &format!(
                "SELECT count(*) FROM engine_audit WHERE object_type = 'release' AND object_id = '{rid}' AND note LIKE 'release rolled back%'"
            )
        ),
        1,
        "the rollback is audited"
    );
    wait_until("the pages to leave the site", || {
        (1..=PAGES).all(|n| {
            !page_exists(&site, &format!("articles/campaign-page-{n}"))
                && !page_exists(&site, &format!("pl/artykuly/campaign-page-{n}"))
        }) && !public(&site, "articles/feed.xml").contains("Campaign page")
            && !public(&site, "sitemap-en.xml").contains("campaign-page-")
            && !public(&site, "sitemap-pl.xml").contains("campaign-page-")
    });
    // Not again, and not published as it is; it can be copied.
    assert_eq!(
        admin
            .post(&here, &[("_csrf", &acsrf), ("action", "rollback")])
            .status,
        409
    );
    assert_eq!(
        admin
            .post(&here, &[("_csrf", &acsrf), ("action", "publish")])
            .status,
        409
    );
    let mut ed1 = Browser::new(port);
    assert_eq!(ed1.login("ed1@example.org", PW).status, 303);
    let csrf = hidden(&ed1.get(&here).body, "_csrf");
    let r = ed1.post(&here, &[("_csrf", &csrf), ("action", "copy")]);
    assert_eq!(r.status, 303, "{}", r.body);
    assert_eq!(
        db_i64(
            db,
            &format!(
                "SELECT count(*) FROM engine_release_items m JOIN engine_releases r ON r.id = m.release_id \
                 WHERE r.copied_from = {rid} AND r.state = 'draft' AND m.open"
            )
        ),
        2 * PAGES as i64,
        "the copy is a new draft release with the same pages"
    );
    drop(server);
}

#[tokio::test(flavor = "multi_thread")]
async fn embargo_and_unpublish() {
    require_db();
    let Some(t) = TestDb::create("embargo").await else {
        return;
    };
    let url = t.url.clone();
    tokio::task::spawn_blocking(move || embargo_scenario(&url))
        .await
        .unwrap();
    t.cleanup().await;
}

fn embargo_scenario(db: &str) {
    let dir = tempfile::tempdir().unwrap();
    let site = site(dir.path(), false);
    let s = site.to_str().unwrap();
    engine(db, &["migrate", "--site", s], None);
    engine(db, &["content", "seed", "--site", s], None);
    engine(db, &["build", "--site", s], None);
    user(db, s, "admin", None, ADMIN_PW);
    user(db, s, "ed1", Some("editor"), PW);
    passwords_on(db, &site);
    for (title, body) in [
        ("Embargoed news", "Zeppelin quarterly figures."),
        ("Old news", "Last year's figures."),
        ("Short sale", "Three days only."),
    ] {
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
    }
    engine(
        db,
        &["content", "publish", "--site", s, "article", "old-news"],
        None,
    );
    let id_of = |slug: &str| {
        db_i64(
            db,
            &format!("SELECT id FROM content_article WHERE slug = '{slug}'"),
        )
    };
    let (news, old, sale) = (
        id_of("embargoed-news"),
        id_of("old-news"),
        id_of("short-sale"),
    );
    let status_of = |id: i64| {
        db_i64(
            db,
            &format!(
                "SELECT count(*) FROM content_article WHERE id = {id} AND status = 'published'"
            ),
        )
    };

    let (server, port) = serve(db, &site, &dir.path().join("serve-a.log"), ENV);
    let mut ed1 = Browser::new(port);
    wait_for("the sign-in page", || {
        ed1.get("/account/login/").status == 200
    });
    assert_eq!(ed1.login("ed1@example.org", PW).status, 303);

    // --- An item's own embargo, enforced by the store -----------------------
    // Deliveries before the embargo (the draft's creation) are not leaks.
    let mark = db_i64(
        db,
        "SELECT coalesce(max(id), 0) FROM engine_webhook_deliveries",
    );
    let sched = format!("/admin/schedule/article/{news}/");
    let page = ed1.get(&sched);
    assert_eq!(page.status, 200, "{}", page.body);
    let csrf = hidden(&page.body, "_csrf");
    let r = ed1.post(
        &sched,
        &[
            ("_csrf", &csrf),
            ("embargo_until", "2099-01-01T00:00"),
            ("unpublish_at", ""),
        ],
    );
    assert_eq!(r.status, 303, "{}", r.body);
    let refused = |id: i64| {
        with_store(db, &site, async |st: &Store| {
            let item = st
                .get("article", &engine_content::store::Key::Id(id), None)
                .await
                .unwrap()
                .unwrap();
            st.update(
                "article",
                id,
                item.version,
                &Changes::default().status(Status::Published),
                &Actor::cli(None),
            )
            .await
        })
    };
    assert!(
        matches!(refused(news), Err(SaveError::Invalid(_))),
        "the store refuses publishing an embargoed item"
    );
    assert_eq!(status_of(news), 0);

    // --- A release's embargo ----------------------------------------------
    let r = ed1.post(
        "/admin/releases/",
        &[("_csrf", &csrf), ("name", "Quarterly")],
    );
    assert_eq!(r.status, 303, "{}", r.body);
    let rid = db_i64(
        db,
        "SELECT id FROM engine_releases WHERE name = 'Quarterly'",
    );
    let here = format!("/admin/releases/{rid}/");
    let r = ed1.post(
        &here,
        &[
            ("_csrf", &csrf),
            ("action", "add"),
            ("type", "article"),
            ("item", "embargoed-news"),
        ],
    );
    assert_eq!(r.status, 303, "{}", r.body);
    // The item's own embargo lifted: the release's still holds it.
    let r = ed1.post(
        &sched,
        &[
            ("_csrf", &csrf),
            ("embargo_until", ""),
            ("unpublish_at", ""),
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
            ("action", "embargo"),
            ("embargo", "2099-01-01T00:00"),
        ],
    );
    assert_eq!(r.status, 303, "{}", r.body);
    assert!(
        matches!(refused(news), Err(SaveError::Invalid(_))),
        "a member of an embargoed release is held too"
    );
    assert_eq!(
        admin
            .post(&here, &[("_csrf", &acsrf), ("action", "publish")])
            .status,
        409,
        "publish now is refused before the embargo ends"
    );
    assert_eq!(
        admin
            .post(
                &here,
                &[
                    ("_csrf", &acsrf),
                    ("action", "schedule"),
                    ("publish_at", "2098-01-01T00:00")
                ]
            )
            .status,
        409,
        "a time before the embargo is refused"
    );

    // --- Scheduled unpublish of one item, and the job ignoring the embargo --
    let r = ed1.post(
        &format!("/admin/schedule/article/{old}/"),
        &[
            ("_csrf", &csrf),
            ("embargo_until", ""),
            ("unpublish_at", "2099-01-01T00:00"),
        ],
    );
    assert_eq!(r.status, 303, "{}", r.body);
    drop(server);
    // Due now: the item's unpublish, and the embargoed release (scheduled
    // by hand as if someone had approved it early).
    db_exec(
        db,
        &format!(
            "UPDATE engine_item_unpublish SET unpublish_at = now() - interval '1 second';
             UPDATE engine_releases SET state = 'scheduled', publish_at = now() - interval '1 second' WHERE id = {rid}"
        ),
    );
    due_now(db);
    let (server, port) = serve(db, &site, &dir.path().join("serve-b.log"), ENV);
    wait_until("the item's scheduled unpublish", || status_of(old) == 0);
    assert_eq!(
        status_of(news),
        0,
        "the due job does not publish an embargoed release"
    );
    assert_eq!(
        db_i64(
            db,
            &format!(
                "SELECT count(*) FROM engine_releases WHERE id = {rid} AND state = 'scheduled'"
            )
        ),
        1
    );
    wait_until("the unpublished page to leave the site", || {
        !page_exists(&site, "articles/old-news")
    });
    // Nothing of the embargoed item anywhere.
    let mut anon = Browser::new(port);
    let search = |b: &mut Browser| b.get("/search/?q=Zeppelin").body;
    let leaks = |b: &mut Browser| {
        let mut found = Vec::new();
        if page_exists(&site, "articles/embargoed-news") {
            found.push("page");
        }
        if public(&site, "articles/feed.xml").contains("Embargoed news") {
            found.push("feed");
        }
        if public(&site, "sitemap.xml").contains("embargoed-news") {
            found.push("sitemap");
        }
        if search(b).contains("Embargoed news") {
            found.push("search");
        }
        if db_i64(
            db,
            &format!(
                "SELECT count(*) FROM engine_webhook_deliveries WHERE id > {mark} \
                 AND body LIKE '%Embargoed news%' AND attempts > 0"
            ),
        ) > 0
        {
            found.push("webhooks");
        }
        found
    };
    assert_eq!(
        leaks(&mut anon),
        Vec::<&str>::new(),
        "nothing leaks before the embargo ends"
    );

    // --- The embargo ends: the job publishes it, and every channel has it --
    db_exec(
        db,
        &format!(
            "UPDATE engine_releases SET embargo_until = now() - interval '1 second' WHERE id = {rid};
             UPDATE engine_publish_holds SET until = now() - interval '1 second'"
        ),
    );
    drop(server);
    due_now(db);
    let (server, port) = serve(db, &site, &dir.path().join("serve-c.log"), ENV);
    wait_until("the release to be published", || status_of(news) == 1);
    let mut anon = Browser::new(port);
    wait_until("every channel to have it", || leaks(&mut anon).len() == 5);

    // --- Scheduled unpublish of a release -----------------------------------
    let mut ed1 = Browser::new(port);
    wait_for("the sign-in page", || {
        ed1.get("/account/login/").status == 200
    });
    assert_eq!(ed1.login("ed1@example.org", PW).status, 303);
    let csrf = hidden(&ed1.get("/admin/releases/").body, "_csrf");
    assert_eq!(
        ed1.post("/admin/releases/", &[("_csrf", &csrf), ("name", "Sale")])
            .status,
        303
    );
    let sid = db_i64(db, "SELECT id FROM engine_releases WHERE name = 'Sale'");
    let shere = format!("/admin/releases/{sid}/");
    assert_eq!(
        ed1.post(
            &shere,
            &[
                ("_csrf", &csrf),
                ("action", "add"),
                ("type", "article"),
                ("item", "short-sale")
            ],
        )
        .status,
        303
    );
    let mut admin = Browser::new(port);
    assert_eq!(admin.sign_in("admin@example.org").status, 303);
    let acsrf = hidden(&admin.get(&shere).body, "_csrf");
    let r = admin.post(&shere, &[("_csrf", &acsrf), ("action", "publish")]);
    assert_eq!(r.status, 303, "{}", r.body);
    assert_eq!(status_of(sale), 1);
    let r = admin.post(
        &shere,
        &[
            ("_csrf", &acsrf),
            ("action", "unpublish_at"),
            ("unpublish_at", "2099-01-01T00:00"),
        ],
    );
    assert_eq!(r.status, 303, "{}", r.body);
    drop(server);
    db_exec(
        db,
        &format!(
            "UPDATE engine_releases SET unpublish_at = now() - interval '1 second' WHERE id = {sid}"
        ),
    );
    due_now(db);
    let (_server, _) = serve(db, &site, &dir.path().join("serve-d.log"), ENV);
    wait_until("the release's scheduled unpublish", || {
        db_i64(
            db,
            &format!(
                "SELECT count(*) FROM engine_releases WHERE id = {sid} AND state = 'unpublished'"
            ),
        ) == 1
    });
    assert_eq!(status_of(sale), 0, "its items are drafts again");
    assert_eq!(status_of(news), 1, "other releases stay published");
}

#[tokio::test(flavor = "multi_thread")]
async fn staged_edits_across_features() {
    require_db();
    let Some(t) = TestDb::create("campaign_staged").await else {
        return;
    };
    let url = t.url.clone();
    tokio::task::spawn_blocking(move || staged_edits_scenario(&url))
        .await
        .unwrap();
    t.cleanup().await;
}

/// Which version each public output shows: `(output, live, staged)`.
type Shown = Vec<(&'static str, bool, bool)>;

const LIVE: (bool, bool) = (true, false);
const STAGED: (bool, bool) = (false, true);

fn all_show(shown: &Shown, want: (bool, bool)) -> bool {
    shown.iter().all(|(_, live, new)| (*live, *new) == want)
}

/// [`wait_until`] every output shows `want`; names the ones that don't.
fn wait_shown(what: &str, shown: &dyn Fn() -> Shown, want: (bool, bool)) {
    let end = Instant::now() + Duration::from_secs(90);
    loop {
        let now = shown();
        if all_show(&now, want) {
            return;
        }
        assert!(
            Instant::now() < end,
            "timed out waiting for {what}: {now:?}"
        );
        std::thread::sleep(Duration::from_millis(250));
    }
}

fn staged_edits_scenario(db: &str) {
    let dir = tempfile::tempdir().unwrap();
    let site = site(dir.path(), false);
    let s = site.to_str().unwrap();
    engine(db, &["migrate", "--site", s], None);
    engine(db, &["content", "seed", "--site", s], None);
    db_exec(
        db,
        r#"INSERT INTO engine_roles (name, label, is_admin, grants) VALUES
           ('legal', 'Legal', false, '{"types": {"*": {"view": true, "edit": true}}}')"#,
    );
    user(db, s, "admin", None, ADMIN_PW);
    user(db, s, "ed1", Some("editor"), PW);
    user(db, s, "ed2", Some("editor"), PW);
    user(db, s, "l1", Some("legal"), PW);
    passwords_on(db, &site);
    // Two published pages.
    let ids: Vec<i64> = with_store(db, &site, async |st: &Store| {
        let actor = Actor::cli(Some("campaign".into()));
        let mut ids = Vec::new();
        for (title, body) in [
            ("Harbour guide", "Zebra text."),
            ("Forge guide", "Quagga text."),
        ] {
            let mut c = Changes::default()
                .set("title", title)
                .set("summary", "A guide.")
                .set("body", body);
            c.status = Some(Status::Published);
            ids.push(st.create("article", &c, &actor).await.unwrap().id);
        }
        ids
    });
    engine(db, &["build", "--site", s], None);

    // Everything the public reads, each as (live version, staged version).
    // The staged edit of the first page moves it to a new address too.
    let shown = |port: u16| -> Shown {
        let mut anon = Browser::new(port);
        let mut hits = |q: &str, path: &str| {
            let r = anon.get(&format!("/search/?q={q}"));
            assert_eq!(r.status, 200, "{}", r.body);
            r.body.contains(path)
        };
        let search = (
            hits("zebra", "/articles/harbour-guide/") && hits("quagga", "/articles/forge-guide/"),
            hits("walrus", "/articles/harbour-handbook/")
                || hits("okapi", "/articles/forge-guide/"),
        );
        let old = public(&site, "articles/harbour-guide/index.html");
        let new = public(&site, "articles/harbour-handbook/index.html");
        let forge = public(&site, "articles/forge-guide/index.html");
        let list = public(&site, "articles/index.html");
        let feed = public(&site, "articles/feed.xml");
        let map = public(&site, "sitemap.xml");
        vec![
            (
                "moved page",
                old.contains("Zebra text."),
                new.contains("Walrus text."),
            ),
            (
                "page kept in place",
                forge.contains("Quagga text."),
                forge.contains("Okapi text."),
            ),
            (
                "list",
                list.contains("Harbour guide"),
                list.contains("Harbour handbook"),
            ),
            (
                "feed",
                feed.contains("Harbour guide"),
                feed.contains("Harbour handbook"),
            ),
            (
                "sitemap",
                map.contains("/articles/harbour-guide/"),
                map.contains("/articles/harbour-handbook/"),
            ),
            ("search", search.0, search.1),
        ]
    };

    let (server, port) = serve(db, &site, &dir.path().join("serve-a.log"), ENV);
    let mut admin = Browser::new(port);
    wait_for("the sign-in page", || {
        admin.get("/account/login/").status == 200
    });
    assert_eq!(admin.sign_in("admin@example.org").status, 303);
    let acsrf = hidden(&admin.get("/admin/workflows/").body, "_csrf");
    let r = admin.post(
        "/admin/workflows/",
        &[
            ("_csrf", &acsrf),
            ("action", "save"),
            ("type", "article"),
            ("section", ""),
            ("name", "Two roles"),
            ("step_name_1", "Legal check"),
            ("step_role_1", "legal"),
            ("step_user_1", ""),
            ("step_quorum_1", "1"),
            ("step_due_1", "24"),
            ("step_name_2", "Editor sign-off"),
            ("step_role_2", "editor"),
            ("step_user_2", ""),
            ("step_quorum_2", "1"),
            ("step_due_2", "24"),
        ],
    );
    assert_eq!(r.status, 303, "{}", r.body);
    wait_shown("the live version everywhere", &|| shown(port), LIVE);

    // --- An editor stages an edit over each live page ---------------------
    let mut ed1 = Browser::new(port);
    assert_eq!(ed1.login("ed1@example.org", PW).status, 303);
    let csrf = hidden(&ed1.get("/admin/releases/").body, "_csrf");
    let edit = |id: i64| format!("/admin/content/article/{id}/");
    let staged_version = |id: i64| {
        db_i64(
            db,
            &format!(
                "SELECT coalesce(max(version), 0)::bigint FROM engine_staged_drafts WHERE item_id = {id}"
            ),
        )
    };
    let live_version = |id: i64| {
        db_i64(
            db,
            &format!("SELECT version::bigint FROM content_article WHERE id = {id}"),
        )
    };
    let (moved, kept) = (ids[0], ids[1]);
    for (id, slug, title, body) in [
        (
            moved,
            "harbour-handbook",
            "Harbour handbook",
            "Walrus text. See [the forge](/articles/forge-guide/).",
        ),
        // The link to the other draft's new address resolves only on the
        // release's whole site; the other link is dead.
        (
            kept,
            "forge-guide",
            "Forge guide",
            "Okapi text. See [the harbour](/articles/harbour-handbook/) and [this](/articles/no-such-page/).",
        ),
    ] {
        let page = ed1.get(&edit(id));
        let r = ed1.post(
            &edit(id),
            &[
                ("_csrf", &csrf),
                ("_version", &hidden(&page.body, "_version")),
                ("_action", "save"),
                ("_status", "published"),
                ("_slug", slug),
                ("title", title),
                ("summary", "A guide."),
                ("body", body),
            ],
        );
        assert_eq!(r.status, 303, "{}", r.body);
        assert_ne!(
            staged_version(id),
            0,
            "staged, not saved over the live page"
        );
    }

    // --- The release, through two roles and the quality checks -------------
    let r = ed1.post(
        "/admin/releases/",
        &[("_csrf", &csrf), ("name", "New guides")],
    );
    assert_eq!(r.status, 303, "{}", r.body);
    let rid = db_i64(
        db,
        "SELECT id FROM engine_releases WHERE name = 'New guides'",
    );
    let here = format!("/admin/releases/{rid}/");
    let add = |ed1: &mut Browser, id: i64| {
        let r = ed1.post(
            &here,
            &[
                ("_csrf", &csrf),
                ("action", "add"),
                ("type", "article"),
                ("item", &id.to_string()),
            ],
        );
        assert_eq!(r.status, 303, "adding #{id}: {}", r.body);
    };
    add(&mut ed1, moved);
    add(&mut ed1, kept);
    let approved = || {
        db_i64(
            db,
            &format!(
                "SELECT count(*) FROM engine_release_items WHERE release_id = {rid} AND approved_version = draft_version"
            ),
        )
    };
    let mut l1 = Browser::new(port);
    assert_eq!(l1.login("l1@example.org", PW).status, 303);
    let mut ed2 = Browser::new(port);
    assert_eq!(ed2.login("ed2@example.org", PW).status, 303);
    let act = |b: &mut Browser, id: i64, action: &str| {
        let c = hidden(&b.get(&edit(id)).body, "_csrf");
        let r = b.post(
            &format!("{}review/", edit(id)),
            &[
                ("_csrf", &c),
                ("_version", &staged_version(id).to_string()),
                ("action", action),
                ("note", ""),
            ],
        );
        assert_eq!(r.status, 303, "{action} #{id}: {}", r.body);
        r.location().to_string()
    };
    for id in [moved, kept] {
        act(&mut ed1, id, "submit");
        act(&mut l1, id, "approve");
    }
    act(&mut ed2, moved, "approve");
    assert_eq!(approved(), 1, "one page is through both steps");
    let to = act(&mut ed2, kept, "approve");
    assert!(
        to.contains("quality-blocked"),
        "the dead link blocks it: {to}"
    );
    assert_eq!(approved(), 1);
    let r = ed1.post(
        &format!("{}staged/", edit(kept)),
        &[
            ("_csrf", &csrf),
            ("_version", &staged_version(kept).to_string()),
            ("_base", &live_version(kept).to_string()),
            ("_action", "save"),
            (
                "body",
                "Okapi text. See [the harbour](/articles/harbour-handbook/).",
            ),
        ],
    );
    assert_eq!(r.status, 303, "{}", r.body);
    // The text legal approved was another: both steps again.
    act(&mut l1, kept, "approve");
    let to = act(&mut ed2, kept, "approve");
    assert!(!to.contains("quality-"), "{to}");
    assert_eq!(approved(), 2, "both pages are cleared for the release");
    for id in [moved, kept] {
        assert_ne!(staged_version(id), 0, "cleared, not published");
    }
    assert!(all_show(&shown(port), LIVE), "{:?}", shown(port));

    // --- Previewed whole ----------------------------------------------------
    for (path, text) in [
        ("articles/harbour-handbook/", "Walrus text."),
        ("articles/forge-guide/", "Okapi text."),
        ("articles/", "Harbour handbook"),
    ] {
        let r = admin.get(&format!("{here}preview/{path}"));
        assert_eq!(r.status, 200, "{path}: {}", r.body);
        assert!(r.body.contains(text), "{path}: {}", r.body);
    }

    // --- Published at a set time ----------------------------------------------
    let r = admin.post(
        &here,
        &[
            ("_csrf", &acsrf),
            ("action", "schedule"),
            ("publish_at", "2099-04-01T09:00"),
        ],
    );
    assert_eq!(r.status, 303, "{}", r.body);
    assert!(all_show(&shown(port), LIVE), "{:?}", shown(port));
    drop(server);
    db_exec(
        db,
        &format!(
            "UPDATE engine_releases SET publish_at = now() + interval '4 seconds' WHERE id = {rid}"
        ),
    );
    // The due job runs every minute: make it run when the set time comes,
    // not up to a minute later (`campaign` has it run too early as well).
    db_exec(
        db,
        &format!(
            "UPDATE engine_job_schedules SET next_run_at =
             (SELECT publish_at FROM engine_releases WHERE id = {rid})
             WHERE name = 'engine.releases.due'"
        ),
    );
    let (server, port) = serve(db, &site, &dir.path().join("serve-b.log"), ENV);
    let published = || {
        db_i64(
            db,
            &format!(
                "SELECT count(*) FROM engine_releases WHERE id = {rid} AND state = 'published'"
            ),
        ) == 1
    };
    wait_until("the release to be published", || {
        // Read before asking: when it still isn't published afterwards,
        // what was read is from before, however slow this machine is.
        let seen = shown(port);
        let done = published();
        assert!(done || all_show(&seen, LIVE), "shown early: {seen:?}");
        done
    });
    assert_eq!(
        db_i64(
            db,
            &format!(
                "SELECT count(*) FROM engine_releases WHERE id = {rid} AND published_at >= publish_at"
            )
        ),
        1,
        "published at its time, not before"
    );
    wait_shown("the new version everywhere", &|| shown(port), STAGED);

    // --- Rolled back in one action ------------------------------------------
    let mut admin = Browser::new(port);
    assert_eq!(admin.sign_in("admin@example.org").status, 303);
    let acsrf = hidden(&admin.get(&here).body, "_csrf");
    let r = admin.post(&here, &[("_csrf", &acsrf), ("action", "rollback")]);
    assert_eq!(
        r.location(),
        format!("{here}?notice=rolled-back"),
        "{}",
        r.body
    );
    wait_shown("the replaced version everywhere", &|| shown(port), LIVE);
    assert_eq!(
        db_i64(
            db,
            &format!(
                "SELECT count(*) FROM content_article WHERE id IN ({moved}, {kept}) AND status = 'published'"
            )
        ),
        2,
        "the pages stay live, as they were"
    );
    drop(server);
}
