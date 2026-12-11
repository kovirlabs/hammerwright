//! Organisations and teams: an account creates an organisation and
//! invites a colleague, whose invitation link arrives by mail (the test
//! client keeps the mail; nothing is sent). Needs
//! ENGINE_TEST_DATABASE_URL, skipped without it.

use engine_cli::testing::TestApp;

#[engine_cli::tokio::test(flavor = "multi_thread", crate = "engine_cli::tokio")]
async fn an_owner_invites_a_colleague() {
    let Some(app) = TestApp::new(env!("CARGO_MANIFEST_DIR"))
        .app(__crate_ident__::app())
        .start()
        .await
    else {
        return;
    };
    let owner = app.client();
    owner.login_as(&[]).await;
    let org = owner
        .get("/account/organisations/")
        .await
        .form("#org-create")
        .set("name", "Acme")
        .submit()
        .await;
    org.assert_status(200).assert_contains("Acme");
    org.form("#org-invite")
        .set("email", "colleague@example.org")
        .submit()
        .await
        .assert_status(200);
    app.run_jobs().await;
    let mail = app.mail();
    assert!(
        mail.iter().any(|m| m.to.contains("colleague@example.org")
            && m.text.contains("/account/invitation/?token=")),
        "{mail:#?}"
    );
}
