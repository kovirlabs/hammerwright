//! The site's registrations are accepted (a refused one, such as a path
//! under `/admin`, is an error before anything runs) and its server starts
//! under the test client (`engine_cli::testing`; needs
//! ENGINE_TEST_DATABASE_URL, skipped without it).

use engine_cli::testing::TestApp;

#[test]
fn registrations_are_accepted() {
    __crate_ident__::app().install().unwrap();
}

#[engine_cli::tokio::test(flavor = "multi_thread", crate = "engine_cli::tokio")]
async fn the_site_starts() {
    let Some(app) = TestApp::new(env!("CARGO_MANIFEST_DIR"))
        .app(__crate_ident__::app())
        .start()
        .await
    else {
        return;
    };
    let home = app.client().get("/").await;
    assert!(home.status().as_u16() < 500, "{home:?}");
}
