//! `engine user role-code` (D019): the host-shell code a site's single
//! administrator confirms a privileged role change with, from the real
//! command to the admin's confirmation page.
//!
//! Needs ENGINE_TEST_DATABASE_URL; skipped otherwise.

#![cfg(all(feature = "testing", feature = "admin", feature = "roles"))]

use std::path::Path;
use std::process::Command;

use engine_cli::engine_db::sql::query;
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

/// `engine user role-code ARGS` on the site: (success, stdout, stderr).
fn role_code(site: &Path, db: &str, args: &[&str]) -> (bool, String, String) {
    let mut c = Command::new(env!("CARGO_BIN_EXE_engine"));
    if engine_cli::engine_db::testing::split() {
        c.env("ENGINE_DATABASE_USERS_URL", format!("{db}_users"));
    }
    let out = c
        .args(["user", "role-code", "--site"])
        .arg(site)
        .args(args)
        .env("ENGINE_DATABASE_URL", db)
        .output()
        .unwrap();
    (
        out.status.success(),
        String::from_utf8(out.stdout).unwrap(),
        String::from_utf8(out.stderr).unwrap(),
    )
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
async fn a_host_code_confirms_the_waiting_role_change() {
    let dir = tempfile::tempdir().unwrap();
    let site = dir.path().join("site");
    copy(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/cms-site"),
        &site,
    );
    let Some(app) = TestApp::new(&site).start().await else {
        return;
    };
    let name: String = query("SELECT current_database()::text")
        .scalar(app.db())
        .await
        .unwrap();
    let base = std::env::var("ENGINE_TEST_DATABASE_URL").unwrap();
    let db = format!("{}/{name}", base.rsplit_once('/').unwrap().0);

    let admin = app.client();
    let me = admin.login_as(&["super_admin"]).await;
    let ed = app.client().login_as(&["editor"]).await;
    let (ok, _, err) = role_code(&site, &db, &["--email", &me.email]);
    assert!(!ok && err.contains("no such role change waiting"), "{err}");

    // The change waits; the session was re-checked with a passkey.
    exec_sql(
        app.users_db(),
        &format!(
            "INSERT INTO engine_role_requests (user_id, roles, requested_by, created_at, \
             expires_at) VALUES ({}, '{{developer}}', {}, now(), now() + interval '1 day')",
            ed.id, me.id
        ),
    )
    .await
    .unwrap();
    exec_sql(
        app.users_db(),
        &format!(
            "UPDATE engine_sessions SET checked_at = now(), checked_with = 'passkey:1' \
             WHERE user_id = {}",
            me.id
        ),
    )
    .await
    .unwrap();

    // The page names the exact command and has a labelled field.
    let path = format!("/admin/role-requests/{}/confirm/", ed.id);
    let page = admin.get(&path).await;
    page.assert_status(200);
    let command = format!(
        "engine user role-code --email={} --for={}",
        me.email, ed.email
    );
    assert!(page.text().contains(&command), "{}", page.text());
    assert!(page.text().contains("<label for=\"host_code\">"));

    // Someone else's change gets no code.
    let (ok, _, err) = role_code(&site, &db, &["--email", &ed.email]);
    assert!(!ok && err.contains("no such role change waiting"), "{err}");
    let args: Vec<&str> = command.split(' ').skip(3).collect();
    let (ok, out, err) = role_code(&site, &db, &args);
    assert!(ok, "{err}");
    assert!(out.contains(&format!("account: {}", ed.email)), "{out}");
    assert!(out.contains("roles:   editor -> developer"), "{out}");
    let code = out.lines().last().unwrap().trim().to_string();
    assert_eq!(code.len(), 19, "{out}");

    // Not a recovery code, here or on the re-check page.
    post(&admin, &path, &[("code", &code)])
        .await
        .assert_status(422);
    for field in ["code", "host_code"] {
        let r = post(&admin, "/account/recheck/", &[(field, &code)]).await;
        assert_ne!(r.status(), 303, "{field} re-checked a session");
    }
    post(&admin, &path, &[("host_code", "AAAA-BBBB-CCCC-DDDD")])
        .await
        .assert_status(422);

    let r = post(&admin, &path, &[("host_code", &code)]).await;
    r.assert_status(303);
    assert_eq!(
        r.header("location"),
        Some("/admin/role-requests/?notice=applied")
    );
    let role: String = query("SELECT role FROM engine_user_roles WHERE user_id = $1")
        .bind(ed.id)
        .scalar(app.users_db())
        .await
        .unwrap();
    assert_eq!(role, "developer");
}
