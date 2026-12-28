//! The Site maintenance page (D039): its guards (role, shedding, the
//! credential re-check and confirmation of heavy actions, one at a time,
//! cooldowns) and its actions (re-render all or by tag, check and repair
//! published files, rebuild the indexes, clear the render caches, retry
//! dead jobs of a kind, purge the CDN by tag), with the counts of each
//! successful run.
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
    exec_sql(app.users_db(), &stale).await.unwrap();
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
    exec_sql(app.users_db(), &fresh).await.unwrap();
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
    // The run's counts are on the page.
    admin
        .get("/admin/maintenance/")
        .await
        .assert_contains("Files repaired: 2")
        .assert_contains(&format!("Files checked: {pages}"));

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

/// The cms-site example in a fresh folder, with `extra` added to its
/// site.toml.
fn site(dir: &Path, extra: &str) -> std::path::PathBuf {
    let site = dir.join("site");
    copy(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/cms-site"),
        &site,
    );
    if !extra.is_empty() {
        let mut toml = std::fs::read_to_string(site.join("site.toml")).unwrap();
        toml.push_str(extra);
        std::fs::write(site.join("site.toml"), toml).unwrap();
    }
    site
}

/// Run the queued jobs: `kind` among those done (others may fail: the
/// retried test jobs have no handler).
async fn ran_kind(app: &TestApp, kind: &str) {
    let r = app.run_jobs().await;
    assert!(
        r.done.iter().any(|(_, k)| k == kind),
        "{kind} ran: {:?} failed {:?}",
        r.done,
        r.failed
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn retry_dead_jobs_of_a_kind() {
    let dir = tempfile::tempdir().unwrap();
    let Some(app) = TestApp::new(site(dir.path(), "")).start().await else {
        return;
    };
    let db = app.db().clone();
    let admin = app.client();
    let me = admin.login_as(&["admin"]).await;
    exec_sql(
        app.users_db(),
        &format!(
            "UPDATE engine_sessions SET checked_at = now() WHERE user_id = {}",
            me.id
        ),
    )
    .await
    .unwrap();
    // Two dead jobs of one kind, a dead webhook delivery (its delivery
    // gave up), and a dead maintenance job, which the page never retries.
    let delivery = query_i64(
        &db,
        "INSERT INTO engine_webhook_deliveries (endpoint, event, event_id, body, status) \
         VALUES ('crm', 'entry.saved', 'e1', '{}', 'failed') RETURNING id",
    )
    .await
    .unwrap();
    exec_sql(
        &db,
        &format!(
            "INSERT INTO engine_jobs (kind, payload, status, attempts, max_attempts) VALUES \
             ('test.dead', '{{}}', 'dead', 3, 3), ('test.dead', '{{}}', 'dead', 3, 3), \
             ('engine.webhook', '{{\"delivery\": {delivery}}}', 'dead', 8, 8), \
             ('maintenance.repair', '{{}}', 'dead', 2, 2)"
        ),
    )
    .await
    .unwrap();

    let page = admin.get("/admin/maintenance/").await;
    page.assert_status(200)
        .assert_contains("/admin/maintenance/retry-dead/?kind=test.dead")
        .assert_contains("/admin/maintenance/retry-dead/?kind=engine.webhook")
        .assert_contains("Webhook deliveries")
        .assert_not_contains("?kind=maintenance.repair");
    // Not a kind the page retries.
    admin
        .get("/admin/maintenance/retry-dead/?kind=maintenance.repair")
        .await
        .assert_status(404);
    admin
        .get("/admin/maintenance/retry-dead/")
        .await
        .assert_status(404);

    // The confirmation shows the count; a stale stamp is refused with the
    // new count, and nothing is queued.
    let confirm = admin
        .get("/admin/maintenance/retry-dead/?kind=test.dead")
        .await;
    confirm.assert_status(200).assert_contains("2 failed");
    let stamp = confirm.form_with("stamp").get("stamp").unwrap().to_string();
    exec_sql(
        &db,
        "INSERT INTO engine_jobs (kind, status, attempts, max_attempts) \
         VALUES ('test.dead', 'dead', 3, 3)",
    )
    .await
    .unwrap();
    let r = post(
        &admin,
        "retry-dead",
        &[("confirm", "yes"), ("kind", "test.dead"), ("stamp", &stamp)],
    )
    .await;
    r.assert_status(409);
    r.assert_contains("3 failed");
    let stamp = r.form_with("stamp").get("stamp").unwrap().to_string();
    // Shedding refuses it too.
    app.compartments().set_shed_floor(1);
    post(
        &admin,
        "retry-dead",
        &[("confirm", "yes"), ("kind", "test.dead"), ("stamp", &stamp)],
    )
    .await
    .assert_status(503);
    app.compartments().set_shed_floor(0);
    queued(
        &post(
            &admin,
            "retry-dead",
            &[("confirm", "yes"), ("kind", "test.dead"), ("stamp", &stamp)],
        )
        .await,
        "retry dead test.dead",
    );
    let audit = query_text(
        &db,
        "SELECT changes::text FROM engine_audit WHERE action = 'maintenance' \
         AND object_id = 'retry-dead'",
    )
    .await
    .unwrap();
    assert!(
        audit.contains("\"kind\": \"test.dead\"") && audit.contains("\"count\": 3"),
        "{audit}"
    );
    ran_kind(&app, "maintenance.retry-dead").await;
    assert_eq!(
        query_i64(
            &db,
            "SELECT count(*) FROM engine_jobs WHERE kind = 'test.dead' AND status = 'dead' \
             AND attempts = 3"
        )
        .await
        .unwrap(),
        0,
        "every confirmed one was retried (and failed again with no handler)"
    );
    admin
        .get("/admin/maintenance/")
        .await
        .assert_contains("Jobs queued again: 3");

    // The webhook delivery: open again, its job queued. Cooldown first.
    let confirm = admin
        .get("/admin/maintenance/retry-dead/?kind=engine.webhook")
        .await;
    let stamp = confirm.form_with("stamp").get("stamp").unwrap().to_string();
    let r = post(
        &admin,
        "retry-dead",
        &[
            ("confirm", "yes"),
            ("kind", "engine.webhook"),
            ("stamp", &stamp),
        ],
    )
    .await;
    r.assert_status(429);
    exec_sql(
        &db,
        "UPDATE engine_job_once SET queued_at = now() - interval '1 hour' \
         WHERE kind = 'maintenance.retry-dead'",
    )
    .await
    .unwrap();
    queued(
        &post(
            &admin,
            "retry-dead",
            &[
                ("confirm", "yes"),
                ("kind", "engine.webhook"),
                ("stamp", &stamp),
            ],
        )
        .await,
        "retry dead webhooks",
    );
    ran_kind(&app, "maintenance.retry-dead").await;
    assert_eq!(
        query_text(
            &db,
            &format!("SELECT status FROM engine_webhook_deliveries WHERE id = {delivery}")
        )
        .await
        .unwrap(),
        "pending"
    );
    assert_eq!(
        query_i64(
            &db,
            "SELECT count(*) FROM engine_jobs WHERE kind = 'maintenance.repair' AND status = 'dead'"
        )
        .await
        .unwrap(),
        1,
        "the page's own jobs are never retried"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn purge_the_cdn_by_tag() {
    use std::sync::{Arc, Mutex};
    let seen: Arc<Mutex<Vec<serde_json::Value>>> = Arc::default();
    let s = seen.clone();
    let cdn = axum::Router::new().route(
        "/purge",
        axum::routing::post(move |body: String| {
            let s = s.clone();
            async move {
                s.lock().unwrap().push(serde_json::from_str(&body).unwrap());
                "ok"
            }
        }),
    );
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/purge", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, cdn).await.unwrap() });

    // Without a CDN purger the action is not offered.
    let plain = tempfile::tempdir().unwrap();
    let Some(app) = TestApp::new(site(plain.path(), "")).start().await else {
        return;
    };
    let c = app.client();
    c.login_as(&["admin"]).await;
    c.get("/admin/maintenance/")
        .await
        .assert_not_contains("action-cdn-purge");
    post(&c, "cdn-purge", &[("tags", "c:article")])
        .await
        .assert_status(404);
    drop(app);

    let dir = tempfile::tempdir().unwrap();
    let toml = format!(
        "\n[cache.cdn]\nenabled = true\nshared_max_age = 30\npurge = \"webhook\"\n\n\
         [cache.cdn.webhook]\nurl = \"{url}\"\ntoken_env = \"CARGO_PKG_NAME\"\ninterval_ms = 0\n"
    );
    let Some(app) = TestApp::new(site(dir.path(), &toml)).start().await else {
        return;
    };
    let db = app.db().clone();
    // Whatever the start-up publish queued goes first.
    app.run_jobs().await;
    seen.lock().unwrap().clear();
    let admin = app.client();
    admin.login_as(&["admin"]).await;
    let ed = app.client();
    ed.login_as(&["developer"]).await;
    ed.get("/admin/maintenance/").await.assert_status(403);
    admin
        .get("/admin/maintenance/")
        .await
        .assert_contains("action-cdn-purge");

    // Tags are checked: never the whole site, never junk.
    for bad in ["hw:all", "*", "not a tag", ""] {
        post(&admin, "cdn-purge", &[("tags", bad)])
            .await
            .assert_status(422);
    }
    assert!(seen.lock().unwrap().is_empty());
    // Under load: refused.
    app.compartments().set_shed_floor(1);
    post(&admin, "cdn-purge", &[("tags", "c:article")])
        .await
        .assert_status(503);
    app.compartments().set_shed_floor(0);

    // An item id may hold quotes: the audit log keeps them escaped.
    queued(
        &post(&admin, "cdn-purge", &[("tags", "c:article i:article:\"x")]).await,
        "purge by tag",
    );
    let audit = query_text(
        &db,
        "SELECT changes->'tags'->>1 FROM engine_audit WHERE action = 'maintenance' \
         AND object_id = 'cdn-purge'",
    )
    .await
    .unwrap();
    assert_eq!(audit, "i:article:\\\"x");
    post(&admin, "cdn-purge", &[("tags", "c:article")])
        .await
        .assert_status(409);
    ran_kind(&app, "maintenance.cdn-purge").await;
    let sent: Vec<String> = seen
        .lock()
        .unwrap()
        .iter()
        .flat_map(|b| serde_json::from_value::<Vec<String>>(b["tags"].clone()).unwrap())
        .collect();
    assert!(sent.iter().any(|k| k == "c:article"), "{sent:?}");
    assert!(
        !sent.iter().any(|k| k == "hw:all"),
        "never everything: {sent:?}"
    );
    admin
        .get("/admin/maintenance/")
        .await
        .assert_contains("Tags purged: 2");
    post(&admin, "cdn-purge", &[("tags", "c:article")])
        .await
        .assert_status(429);
}
