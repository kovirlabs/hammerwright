//! The model lifecycle of the App crate example through the test client:
//! a validator and a before hook on notes shown inline in the admin (with
//! the accessible error markup), the signup model's rules behind the
//! site's own handler, a job queued in a publish's transaction, the audit
//! log and the webhook delivery log in the admin, and the data migration.
//! Needs ENGINE_TEST_DATABASE_URL; skipped otherwise.

use engine_cli::serde_json::{Value, json};
use engine_cli::testing::TestApp;

async fn start() -> Option<TestApp> {
    TestApp::new(env!("CARGO_MANIFEST_DIR"))
        .app(custom_app::app())
        .start()
        .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn validation_hooks_audit_and_jobs_through_the_admin() {
    let Some(app) = start().await else { return };
    // Content work as an editor; the back end (audit and delivery logs) as
    // an administrator, who has no content rights (R14).
    let editor = app.client();
    let me = editor.login_as(&["editor"]).await;
    let admin = app.client();
    admin.login_as(&["admin"]).await;
    admin
        .get("/admin/content/note/new/")
        .await
        .assert_status(403);

    // The app's validator refuses the title: shown on the field, with
    // `aria-invalid` and the error tied to it by `aria-describedby`.
    let page = editor.get("/admin/content/note/new/").await;
    page.assert_status(200);
    let r = page
        .form_with("title")
        .set("title", "TODO: a title")
        .submit()
        .await;
    r.assert_status(422)
        .assert_selector(
            "input[name='title'][aria-invalid='true'][aria-describedby~='f-title-error']",
        )
        .assert_text("#f-title-error", "Title still says TODO.")
        .assert_contains("Not saved: please correct the fields marked below.");

    // The before hook tidies the title of the saved note.
    let page = editor.get("/admin/content/note/new/").await;
    let r = page
        .form_with("title")
        .set("title", "  First    note ")
        .set("_status", "published")
        .submit()
        .await;
    r.assert_status(200).assert_contains("First note");
    let id: i64 =
        engine_cli::engine_db::query("SELECT id FROM content_note WHERE title = 'First note'")
            .scalar(app.db())
            .await
            .unwrap();

    // The create queued `note.published` in its own transaction.
    let ran = app.run_jobs().await;
    assert!(
        ran.done.iter().any(|(_, k)| k == "note.published"),
        "{ran:?}"
    );
    let (event, title): (String, Option<String>) =
        engine_cli::engine_db::query("SELECT event, title FROM app_note_events")
            .fetch_one(app.db())
            .await
            .unwrap();
    assert_eq!(
        (event.as_str(), title.as_deref()),
        ("content.note.create", Some("First note"))
    );

    // The site's handler saves through the signup model: its rules answer.
    let visitor = app.client();
    let r = visitor
        .post("/signups/")
        .json(&json!({ "email": "x@y" }))
        .await;
    r.assert_status(422);
    assert_eq!(
        r.json::<Value>()["fields"]["email"],
        "is not an email address"
    );
    visitor
        .post("/signups/")
        .json(&json!({ "email": "grace@example.org" }))
        .await
        .assert_status(201);

    // The audit log: who did what, from where (`admin`: through the admin
    // pages), filtered by type.
    let log = admin.get("/admin/audit/?object_type=note").await;
    log.assert_status(200)
        .assert_contains(&format!("note #{id}"))
        .assert_contains(&me.email)
        .assert_contains("(admin)")
        .assert_contains("First note");
    let log = admin.get("/admin/audit/?object_type=signup").await;
    log.assert_status(200)
        .assert_contains("signups")
        .assert_contains("(app)")
        .assert_contains("grace@example.org");
    admin
        .get("/admin/audit/?since=yesterday")
        .await
        .assert_status(400);
    // The item's page links to its entries only for those who may read
    // the log: not for the editor, and the administrator cannot open the
    // item (R14).
    editor
        .get(&format!("/admin/content/note/{id}/"))
        .await
        .assert_status(200)
        .assert_not_contains("/admin/audit/?object_type=note");
    admin
        .get(&format!("/admin/content/note/{id}/"))
        .await
        .assert_status(403);

    // The delivery log lists deliveries (none are configured here: one is
    // written as the sink would).
    engine_cli::engine_db::query(
        "INSERT INTO engine_webhook_deliveries (endpoint, event, event_id, body, attempts,
             last_status, last_error)
         VALUES ('crm', 'model.signup.create', 'e1', '{}', 2, 503, 'answered 503')",
    )
    .execute(app.db())
    .await
    .unwrap();
    admin
        .get("/admin/webhooks/?status=pending")
        .await
        .assert_status(200)
        .assert_contains("model.signup.create")
        .assert_contains("answered 503");

    // Administrators only.
    editor.get("/admin/audit/").await.assert_status(403);
    editor.get("/admin/webhooks/").await.assert_status(403);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_data_migration_is_recorded_and_rollback_refuses_without_a_down_step() {
    let Some(app) = start().await else { return };
    let migrations = engine_cli::engine_db::migrate::site_migrations(app.site()).unwrap();
    let mut all = vec![];
    all.extend(migrations);
    let status: Vec<(String, String)> = engine_cli::engine_db::query(
        "SELECT id, kind FROM engine_migrations WHERE id LIKE 'app/%' ORDER BY id",
    )
    .fetch_all(app.db())
    .await
    .unwrap();
    assert_eq!(
        status,
        [
            ("app/0001_signups".to_string(), "schema".to_string()),
            ("app/0002_note_events".into(), "schema".into()),
            ("app/0003_signup_source".into(), "data".into()),
        ]
    );
    // The last one applied is the site folder's type migration, which has
    // no down step: refused, nothing changed.
    let err = engine_cli::engine_db::migrate::rollback(app.db(), &all, None)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("site/0001_types_note"), "{err}");
    assert!(err.to_string().contains("Nothing was changed"), "{err}");
}
