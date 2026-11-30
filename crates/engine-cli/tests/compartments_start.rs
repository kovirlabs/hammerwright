//! Start degraded, not down (DECISIONS.md, "Compartments: the core"): a
//! feature that cannot start (here the shop, whose fake payment provider
//! is not allowed without ENGINE_PAYMENTS_FAKE=1) is left off and
//! reported; the engine and every other feature start. Its own binary, so
//! the variable is never set here (`tests/compartments.rs` sets it).
//! Skipped without ENGINE_TEST_DATABASE_URL.

#![cfg(all(feature = "testing", feature = "app", feature = "payments"))]

mod compartment_site;

use compartment_site::{app, site};
use engine_cli::testing::TestApp;
use engine_core::compartments::{Compartment, State};
use serde_json::Value as Json;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_feature_that_cannot_start_is_off_and_the_rest_starts() {
    if std::env::var_os("ENGINE_PAYMENTS_FAKE").is_some() {
        eprintln!("skipped: ENGINE_PAYMENTS_FAKE is set, the shop would start");
        return;
    }
    let dir = site();
    let Some(app) = TestApp::new(&dir).app(app()).start().await else {
        let _ = std::fs::remove_dir_all(&dir);
        return;
    };
    let reg = app.compartments().clone();
    assert_eq!(reg.state(Compartment::Payments), Some(State::Off));
    let visitor = app.client();
    let r = visitor
        .post("/_engine/shop/cart/")
        .body("{}", "application/json")
        .await;
    assert_eq!(r.status(), 503, "{}", r.text());
    assert!(r.header("retry-after").is_some());
    assert!(r.text().contains("Temporarily unavailable"), "{}", r.text());
    // Published pages, sign-in, the site's own routes and the rest start.
    visitor.get("/shop/").await.assert_status(200);
    visitor.get("/account/login/").await.assert_status(200);
    visitor.get("/hello/").await.assert_status(200);
    visitor.get("/find/?q=pan").await.assert_status(200);
    let h = visitor.get("/_engine/health").await;
    h.assert_status(200);
    let body: Json = h.json();
    assert_eq!(body["status"], "ok", "{body}");
    assert_eq!(body["features"], "degraded", "{body}");
    let shop = body["compartments"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["name"] == "payments")
        .unwrap()
        .clone();
    assert_eq!(shop["state"], "off");
    assert!(
        shop["reason"]
            .as_str()
            .unwrap()
            .contains("ENGINE_PAYMENTS_FAKE"),
        "{shop}"
    );
    // The plain-text form.
    let t = visitor.get("/_engine/health?format=text").await;
    t.assert_status(200).assert_contains("payments: off");
    // It is tried again, and stays off with its reason.
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert_eq!(reg.state(Compartment::Payments), Some(State::Off));
    drop(app);
    let _ = std::fs::remove_dir_all(&dir);
}
