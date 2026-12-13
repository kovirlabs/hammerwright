//! The Site maintenance page (D039): its guards (role, shedding, the
//! credential re-check and confirmation of heavy actions, one at a time,
//! cooldowns) and its four actions (re-render all or by tag, check and
//! repair published files, rebuild the indexes, clear the render caches).
//! The disk watermark is `maintenance_storage.rs` (the floor is read once
//! per process).
//!
//! Needs ENGINE_TEST_DATABASE_URL.

#![cfg(all(
    feature = "testing",
    feature = "admin",
    feature = "roles",
    feature = "jobs",
    feature = "publish"
))]

use std::path::Path;

use engine_cli::engine_db::testing::{exec_sql, query_i64, query_text};
use engine_cli::testing::{Client, TestApp, TestResponse};

fn copy(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        let name = e.file_name();
        if name == "public" || name == ".engine" {
            continue;
        }
        if e.file_type().unwrap().is_dir() {
            copy(&e.path(), &to.join(&name));
        } else {
            std::fs::copy(e.path(), to.join(&name)).unwrap();
        }
    }
}

async fn csrf(c: &Client) -> String {
    let page = c.get("/admin/maintenance/").await;
    page.assert_status(200);
    page.form_with("_csrf")
        .get("_csrf")
        .expect("a CSRF token")
        .to_string()
}

async fn post(c: &Client, action: &str, fields: &[(&str, &str)]) -> TestResponse {
    let token = csrf(c).await;
    let mut all = vec![("_csrf", token.as_str())];
    all.extend_from_slice(fields);
    c.post(&format!("/admin/maintenance/{action}/"))
        .form(&all)
        .no_redirects()
        .send()
        .await
}

fn queued(r: &TestResponse, what: &str) {
    r.assert_status(303);
    assert_eq!(
        r.header("location"),
        Some("/admin/maintenance/?notice=queued"),
        "{what}: {}",
        r.text()
    );
}

fn goes_to_recheck(r: &TestResponse, what: &str) {
    r.assert_status(303);
    assert!(
        r.header("location")
            .is_some_and(|l| l.starts_with("/account/recheck/")),
        "{what} without a fresh check goes to the re-check: {:?}",
        r.header("location")
    );
}

async fn ran(app: &TestApp, kind: &str) {
    let r = app.run_jobs().await;
    assert!(r.failed.is_empty(), "{:?}", r.failed);
    assert!(
        r.done.iter().any(|(_, k)| k == kind),
        "{kind} ran: {:?}",
        r.done
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn maintenance_actions_and_their_guards() {
    let dir = tempfile::tempdir().unwrap();
    let site = dir.path().join("site");
    copy(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/cms-site"),
        &site,
    );
    let Some(app) = TestApp::new(&site).start().await else {
        return;
    };
    let db = app.db().clone();
    let admin = app.client();
    let me = admin.login_as(&["admin"]).await;
    let fresh = format!(
        "UPDATE engine_sessions SET checked_at = now() WHERE user_id = {}",
        me.id
    );
    let stale = format!(
        "UPDATE engine_sessions SET checked_at = now() - interval '1 hour' WHERE user_id = {}",
        me.id
    );

    // --- Role: developers and content roles are refused, page and action.
    let token = csrf(&admin).await;
    for role in ["developer", "editor"] {
        let c = app.client();
        c.login_as(&[role]).await;
        c.get("/admin/maintenance/").await.assert_status(403);
        c.get("/admin/maintenance/repair/").await.assert_status(403);
        let r = c
            .post("/admin/maintenance/clear-caches/")
            .form(&[("_csrf", token.as_str())])
            .no_redirects()
            .send()
            .await;
        assert!(matches!(r.status().as_u16(), 403), "{role}: {}", r.status());
        c.get("/admin/")
            .await
            .assert_not_contains("href=\"/admin/maintenance/\"");
    }
    admin
        .get("/admin/")
        .await
        .assert_contains("href=\"/admin/maintenance/\"");

    // --- A light action: queued at once, with its audit entry; one at a
    // time, then the cooldown.
    queued(&post(&admin, "clear-caches", &[]).await, "clear caches");
    let n = query_i64(
        &db,
        "SELECT count(*) FROM engine_audit WHERE action = 'maintenance' \
         AND object_type = 'site' AND object_id = 'clear-caches'",
    )
    .await
    .unwrap();
    assert_eq!(n, 1, "audited");
    let r = post(&admin, "clear-caches", &[]).await;
    r.assert_status(409);
    let n = query_i64(
        &db,
        "SELECT count(*) FROM engine_jobs WHERE kind = 'maintenance.clear-caches'",
    )
    .await
    .unwrap();
    assert_eq!(n, 1, "queued once");
    ran(&app, "maintenance.clear-caches").await;
    let r = post(&admin, "clear-caches", &[]).await;
    r.assert_status(429);
    r.assert_contains("min");
    admin
        .get("/admin/maintenance/")
        .await
        .assert_contains("done");

    // --- Shedding refuses, before anything else.
    app.compartments().set_shed_floor(1);
    let r = post(&admin, "rerender-tags", &[("tags", "c:article")]).await;
    r.assert_status(503);
    app.compartments().set_shed_floor(0);

    // --- Heavy actions: a fresh check, then a confirmation.
    exec_sql(&db, &stale).await.unwrap();
    goes_to_recheck(
        &admin
            .get("/admin/maintenance/rerender-all/")
            .no_redirects()
            .send()
            .await,
        "the confirmation page",
    );
    goes_to_recheck(
        &post(&admin, "rerender-all", &[("confirm", "yes")]).await,
        "re-render all",
    );
    exec_sql(&db, &fresh).await.unwrap();
    admin
        .get("/admin/maintenance/rerender-all/")
        .await
        .assert_status(200)
        .assert_contains("name=\"confirm\"");
    let r = post(&admin, "rerender-all", &[]).await;
    r.assert_status(303);
    assert_eq!(
        r.header("location"),
        Some("/admin/maintenance/rerender-all/"),
        "unconfirmed: to the confirmation page"
    );
    queued(
        &post(&admin, "rerender-all", &[("confirm", "yes")]).await,
        "re-render all",
    );
    ran(&app, "maintenance.rerender-all").await;
    let pages = query_i64(&db, "SELECT count(*) FROM engine_pages")
        .await
        .unwrap();
    assert!(pages > 3, "pages published: {pages}");

    // --- Re-render by tag: tags are checked.
    let r = post(&admin, "rerender-tags", &[("tags", "not a tag")]).await;
    r.assert_status(422);
    queued(
        &post(&admin, "rerender-tags", &[("tags", "c:article")]).await,
        "re-render by tag",
    );
    ran(&app, "maintenance.rerender-tags").await;

    // --- Check and repair: a missing and a damaged file are written again.
    // The server runs on a copy of the site folder.
    let out = app.site().join("public");
    let damaged = query_text(&db, "SELECT output FROM engine_pages ORDER BY path LIMIT 1")
        .await
        .unwrap();
    let index = out.join(&damaged);
    let good = std::fs::read(&index).unwrap();
    std::fs::write(&index, b"damaged").unwrap();
    let missing = query_text(
        &db,
        "SELECT output FROM engine_pages ORDER BY path LIMIT 1 OFFSET 1",
    )
    .await
    .unwrap();
    let gone = out.join(&missing);
    let before = std::fs::read(&gone).unwrap();
    std::fs::remove_file(&gone).unwrap();
    queued(
        &post(&admin, "repair", &[("confirm", "yes")]).await,
        "check and repair",
    );
    ran(&app, "maintenance.repair").await;
    assert_eq!(std::fs::read(&index).unwrap(), good, "the damaged file");
    assert_eq!(std::fs::read(&gone).unwrap(), before, "the missing file");

    // --- Rebuild the indexes: the search index is rebuilt from the content
    // and the tag index keeps every page.
    exec_sql(&db, "DELETE FROM engine_page_tags").await.unwrap();
    queued(
        &post(&admin, "reindex", &[("confirm", "yes")]).await,
        "rebuild indexes",
    );
    ran(&app, "maintenance.reindex").await;
    let tags = query_i64(&db, "SELECT count(*) FROM engine_page_tags")
        .await
        .unwrap();
    assert!(tags > 0, "the tag index is back");
    assert_eq!(
        query_i64(&db, "SELECT count(*) FROM engine_pages")
            .await
            .unwrap(),
        pages
    );
    let audited = query_i64(
        &db,
        "SELECT count(DISTINCT object_id) FROM engine_audit WHERE action = 'maintenance'",
    )
    .await
    .unwrap();
    assert_eq!(audited, 5, "every action is in the audit log");
}
