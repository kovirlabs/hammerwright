//! Security review of v0.9 (docs/security-review-v0.9.md): an account's
//! own credentials (another passkey, removing one, a new set of recovery
//! codes) change only after a fresh credential check, like role and
//! security changes (`recheck::CHANGE_MINUTES`). Otherwise a session
//! left open could add the taker's passkey and codes, and then answer the
//! single administrator's two-credential confirmation alone. The first
//! passkey of an account that has none needs no check.
//!
//! Needs ENGINE_TEST_DATABASE_URL; skipped otherwise.

#![cfg(all(feature = "testing", feature = "admin", feature = "roles"))]

use std::path::Path;

use engine_cli::engine_db::testing::exec_sql;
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

fn goes_to_recheck(r: &TestResponse, what: &str) {
    r.assert_status(303);
    assert!(
        r.header("location")
            .is_some_and(|l| l.starts_with("/account/recheck/")),
        "{what} without a fresh check goes to the re-check: {:?}",
        r.header("location")
    );
}

async fn post(c: &Client, path: &str, fields: &[(&str, &str)]) -> TestResponse {
    let page = c.get(path).await;
    page.assert_status(200);
    let csrf = page
        .form_with("_csrf")
        .get("_csrf")
        .expect("a CSRF token")
        .to_string();
    let mut all = vec![("_csrf", csrf.as_str())];
    all.extend_from_slice(fields);
    c.post(path).form(&all).no_redirects().send().await
}

#[tokio::test(flavor = "multi_thread")]
async fn own_credentials_change_only_after_a_fresh_check() {
    let dir = tempfile::tempdir().unwrap();
    let site = dir.path().join("site");
    copy(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/cms-site"),
        &site,
    );
    let Some(app) = TestApp::new(&site).start().await else {
        return;
    };
    let admin = app.client();
    let me = admin.login_as(&["admin"]).await;
    let stale = format!(
        "UPDATE engine_sessions SET checked_at = now() - interval '1 hour' WHERE user_id = {}",
        me.id
    );
    exec_sql(app.users_db(), &stale).await.unwrap();

    let codes = post(&admin, "/account/passkeys/", &[("action", "codes")]).await;
    goes_to_recheck(&codes, "a new recovery code set");
    let add = post(
        &admin,
        "/account/passkeys/",
        &[("action", "add"), ("credential", "{}"), ("name", "Taker")],
    )
    .await;
    goes_to_recheck(&add, "adding a passkey");
    let remove = post(
        &admin,
        "/account/passkeys/",
        &[("action", "remove"), ("id", "1")],
    )
    .await;
    goes_to_recheck(&remove, "removing a passkey");
    let backup = post(&admin, "/account/backup/", &[("action", "codes")]).await;
    goes_to_recheck(&backup, "recovery codes from the backup step");
    let left = engine_cli::engine_db::testing::query_i64(
        app.users_db(),
        &format!(
            "SELECT count(*) FROM engine_passkeys WHERE user_id = {}",
            me.id
        ),
    )
    .await
    .unwrap();
    assert!(left >= 1, "no passkey was removed");

    // Checked again: the same request goes through.
    let fresh = format!(
        "UPDATE engine_sessions SET checked_at = now() WHERE user_id = {}",
        me.id
    );
    exec_sql(app.users_db(), &fresh).await.unwrap();
    let codes = post(&admin, "/account/passkeys/", &[("action", "codes")]).await;
    codes.assert_status(200);
}
