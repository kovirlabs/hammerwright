//! The App crate example through the test client (`engine_cli::testing`):
//! the site's own handler, job, named queries, publish hook and factory,
//! in this test's process on a fresh database. No binary is started and no
//! port opened. Needs ENGINE_TEST_DATABASE_URL; skipped otherwise.

use std::time::Duration;

use engine_cli::serde_json::{Value, json};
use engine_cli::testing::TestApp;

async fn start() -> Option<TestApp> {
    TestApp::new(env!("CARGO_MANIFEST_DIR"))
        .app(custom_app::app())
        .start()
        .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn signup_handler_job_and_published_home_page() {
    let Some(app) = start().await else { return };
    let browser = app.client();

    // The handler stores the signup and queues the welcome job.
    let r = browser
        .post("/signups/")
        .json(&json!({ "email": "Ada@Example.org" }))
        .await;
    r.assert_status(201);
    let id = r.json::<Value>()["id"].as_i64().unwrap();
    browser
        .post("/signups/")
        .json(&json!({ "email": "ada@example.org" }))
        .await
        .assert_status(409);
    // A cross-site post is refused (the handler checks the origin).
    browser
        .post("/signups/")
        .json(&json!({ "email": "eve@example.org" }))
        .header("origin", "https://evil.example")
        .await
        .assert_status(403);

    let page = browser.get(&format!("/signups/{id}/")).await;
    page.assert_status(200)
        .assert_text("h1", &format!("Signup {id}"))
        .assert_contains("waiting for the welcome job")
        .assert_queries_at_most(3);

    // The job runs on the test's task.
    let ran = app.run_jobs().await;
    assert_eq!(ran.done.len(), 1, "{ran:?}");
    assert_eq!(ran.done[0].1, "signup.welcome");
    browser
        .get(&format!("/signups/{id}/"))
        .await
        .assert_contains("welcomed");

    // Factories make the rest; one publish puts them on the home page,
    // whose named queries run once each however many signups it lists.
    let more = app.factory("signup").create_many(3).await;
    assert_eq!(more[2]["email"], "signup3@example.org");
    app.factory("note")
        .set("title", "First note")
        .create()
        .await;
    let report = app.publish().await.expect("the site publishes");
    assert!(report.rendered.iter().any(|p| p == "/"), "{report:?}");
    let home = browser.get("/").await;
    home.assert_status(200)
        .assert_contains("4 signups so far.")
        .assert_contains("ada@example.org (welcomed)")
        .assert_contains("signup3@example.org")
        .assert_count("ul li a[href^='/notes/']", 1);
    let note = browser.get("/notes/first-note/").await;
    note.assert_status(200).assert_text("h1", "First note");

    // The publish hook (beside the publish path) logged the pages.
    // Up to 30 s: a job worker runs it, which waits for CPU on a loaded host
    // (two test runs at once); the loop ends as soon as the row is there.
    let mut logged = 0;
    for _ in 0..600 {
        logged = engine_cli::engine_db::query("SELECT count(*) FROM app_publish_log")
            .scalar::<i64>(app.db())
            .await
            .unwrap();
        if logged > 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(logged > 0, "the on_publish hook ran");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn factories_take_overrides_and_count_on() {
    let Some(app) = start().await else { return };
    let a = app
        .factory("signup")
        .set("email", "chosen@example.org")
        .create()
        .await;
    assert_eq!(a["email"], "chosen@example.org");
    let b = app.factory("signup").create().await;
    assert_eq!(b["email"], "signup2@example.org");
    let n = app.factory("note").create().await;
    assert_eq!(n["fields"]["title"], "Title 1");
    assert_eq!(n["slug"], "title-1");
}
