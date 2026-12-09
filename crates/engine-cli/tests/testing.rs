//! The test client (`engine_cli::testing`) against the small-app example:
//! factories and publish, request pages and their query counts, sign-in
//! through the account pages, a form posted from its page (CSRF token and
//! all), the mail its job delivers, a password reset's link, and a live
//! region's event. Needs ENGINE_TEST_DATABASE_URL; skipped otherwise.

#![cfg(all(feature = "testing", feature = "app"))]

use std::path::{Path, PathBuf};
use std::time::Duration;

use engine_cli::testing::TestApp;

fn example(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../examples")
        .join(name)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_small_app_driven_in_process() {
    let Some(app) = TestApp::new(example("small-app")).start().await else {
        return;
    };
    let visitor = app.client();

    // A factory item, published: on the list page and its own page.
    let update = app
        .factory("update")
        .set("title", "Shipped the test client")
        .create()
        .await;
    assert_eq!(update["status"], "published");
    let generated = app.factory("update").create_many(2).await;
    assert_eq!(generated[0]["fields"]["title"], "Title 2");
    assert_eq!(generated[1]["fields"]["title"], "Title 3");
    let report = app.publish().await.expect("the site publishes");
    assert!(!report.rendered.is_empty(), "{report:?}");
    let slug = update["slug"].as_str().unwrap();
    let page = visitor.get(&format!("/updates/{slug}/")).await;
    page.assert_status(200)
        .assert_text("h1", "Shipped the test client");
    let list = visitor.get("/updates/").await;
    list.assert_status(200).assert_contains("Title 3");

    // A request page: its queries are recorded, none repeated.
    let status = visitor.get("/status/").await;
    status.assert_status(200);
    assert!(!status.queries().is_empty(), "the query log is on");
    status.assert_no_n_plus_one();

    // Signed out, the account page sends the visitor to sign in.
    let me = visitor.get("/me/").await;
    assert!(
        me.redirects().first().is_some_and(|r| r == "/me/"),
        "{:?} {me:?}",
        me.redirects()
    );
    assert!(me.url().contains("login"), "{}", me.url());

    // Signed in through the real form (anonymous CSRF cookie and token).
    let member = app.client();
    let user = member.login_as(&[]).await;
    let me = member.get("/me/").await;
    me.assert_status(200).assert_contains(&user.email);

    // A form posted from its page; the receipt and the team's notice are
    // queued and delivered by the jobs.
    let support = member.get("/support/").await;
    support.assert_status(200);
    // The form's spam check refuses posts sent faster than a person types.
    tokio::time::sleep(Duration::from_millis(2100)).await;
    let sent = support
        .form_with("message")
        .set("name", "Ada")
        .set("email", "ada@example.org")
        .set("topic", "Bug")
        .set("priority", "High")
        .set("message", "The test client found a bug.")
        .submit()
        .await;
    sent.assert_status(200).assert_contains("Thank you");
    let ran = app.run_jobs().await;
    assert!(ran.failed.is_empty(), "{ran:?}");
    let mail = app.mail();
    assert!(
        mail.iter().any(|m| m.to.contains("ada@example.org")),
        "{mail:#?}"
    );
    assert!(mail.iter().any(|m| m.to.contains("support@small-app.test")));

    // A password reset: the mail carries the link, which opens the form.
    app.clear_mail();
    app.passwords_on().await;
    let reset = visitor.get("/account/reset/").await;
    reset
        .form_with("email")
        .set("email", &user.email)
        .submit()
        .await
        .assert_status(200);
    app.run_jobs().await;
    let mail = app.mail();
    let link = mail
        .iter()
        .find(|m| m.to.contains(&user.email))
        .and_then(|m| {
            m.text
                .split_whitespace()
                .find(|w| w.contains("/account/reset/"))
                .map(str::to_string)
        })
        .unwrap_or_else(|| panic!("no reset link in {mail:#?}"));
    visitor
        .get(&link)
        .await
        .assert_status(200)
        .assert_selector("input[type=password]");

    // A live region's stream gets the change after it is published.
    let mut live = visitor.live(&["c:update"]).await;
    app.factory("update").set("title", "Live").create().await;
    app.publish().await;
    let ev = live.expect("live").await;
    assert_eq!(ev.json()["kind"], "change", "{ev:?}");
    assert_eq!(ev.json()["tag"], "c:update", "{ev:?}");

    // A tag that is not public is refused.
    let r = visitor.get("/_engine/live?tags=c:engine_users").await;
    r.assert_status(403);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn factories_refuse_what_is_not_valid() {
    let Some(app) = TestApp::new(example("small-app")).start().await else {
        return;
    };
    let e = app
        .factory("update")
        .set("nope", 1)
        .try_create()
        .await
        .unwrap_err();
    assert!(format!("{e:#}").contains("no field `nope`"), "{e:#}");
    let e = app.factory("nothing").try_create().await.unwrap_err();
    assert!(format!("{e:#}").contains("no factory `nothing`"), "{e:#}");
    let long = "x".repeat(500);
    let e = app
        .factory("update")
        .set("title", long.as_str())
        .try_create()
        .await
        .unwrap_err();
    assert!(format!("{e:#}").contains("title"), "{e:#}");
}
