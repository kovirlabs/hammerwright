//! Accounts from before one role per account (D039) that have yet to choose
//! theirs. One that may choose a privileged role is protected like an
//! account that holds it, and gets to the choice.
//!
//! Needs the `cms` features (`--all-features`) and ENGINE_TEST_DATABASE_URL.

#![cfg(all(feature = "admin", feature = "roles"))]

mod common;

use std::path::Path;

use common::*;
use engine_db::testing::TestDb;

/// Run `stmt`, which returns one number, in the accounts' database.
fn sql(db: &str, stmt: &str) -> i64 {
    let (url, stmt) = (users_url(db), stmt.to_string());
    let run = async move {
        let mut c = engine_db::DbConfig::new(url);
        c.max_connections = 1;
        let d = engine_db::Db::connect(&c).await.unwrap();
        let n = engine_db::testing::query_i64(&d, &stmt).await.unwrap();
        d.close().await;
        n
    };
    std::thread::spawn(|| tokio::runtime::Runtime::new().unwrap().block_on(run))
        .join()
        .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_privileged_choice_is_protected_and_can_be_made() {
    let Some(t) = TestDb::create("undecided").await else {
        return;
    };
    let url = t.url.clone();
    tokio::task::spawn_blocking(move || scenario(&url))
        .await
        .unwrap();
    t.cleanup().await;
}

fn scenario(db: &str) {
    let dir = tempfile::tempdir().unwrap();
    let site = dir.path().join("site");
    copy_dir(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/cms-site"),
        &site,
    );
    let s = site.to_str().unwrap();
    engine(db, &["migrate", "--site", s], None);
    engine(db, &["build", "--site", s], None);
    sql(
        db,
        "INSERT INTO engine_roles (name, label, grants) \
         VALUES ('people', 'Account manager', '{\"users\": true}') RETURNING 1::bigint",
    );
    let create = |email: &str, roles: &[&str]| {
        let args = [
            "user", "create", "--site", s, "--email", email, "--role", roles[0],
        ];
        engine(db, &args, None);
        let id = account_id(db, SITE_KEY, email);
        for role in &roles[1..] {
            sql(
                db,
                &format!(
                    "INSERT INTO engine_user_roles (user_id, role, choose) \
                     VALUES ({id}, '{role}', true) RETURNING user_id"
                ),
            );
        }
        id
    };
    create("root@example.org", &["super_admin"]);
    create("boss@example.org", &["admin"]);
    create("manager@example.org", &["people"]);
    // (roles to choose from, changed by an account manager, by an admin)
    let targets = [
        (["editor", "super_admin"], false, false),
        (["member", "admin"], false, false),
        (["editor", "developer"], false, true),
        (["editor", "contributor"], true, true),
    ]
    .map(|(roles, manager, admin)| {
        let email = format!("{}-{}@example.org", roles[0], roles[1]);
        let id = create(&email, &roles);
        (id, email, manager, admin)
    });

    let (_server, port) = serve(db, &site, &dir.path().join("serve.log"), &[]);
    let signed_in = |email: &str| {
        let mut b = Browser::new(port);
        assert_eq!(b.sign_in(email).status, 303, "{email}");
        let page = b.get("/admin/users/");
        assert_eq!(page.status, 200, "{email}: {}", page.body);
        let csrf = hidden(&page.body, "_csrf");
        (b, csrf)
    };
    let mut manager = signed_in("manager@example.org");
    let mut boss = signed_in("boss@example.org");
    let mut root = signed_in("root@example.org");
    for (id, email, by_manager, by_admin) in &targets {
        for (who, (b, csrf), may) in [
            ("manager", &mut manager, *by_manager),
            ("admin", &mut boss, *by_admin),
            ("super-admin", &mut root, true),
        ] {
            for what in ["reset", "totp-off"] {
                let r = b.post(&format!("/admin/users/{id}/{what}/"), &[("_csrf", csrf)]);
                let want = if may { 303 } else { 403 };
                assert_eq!(r.status, want, "{what} of {email} by {who}");
            }
            if may {
                continue;
            }
            // Its address, its roles, and suspending it (no `active`).
            let version = format!("SELECT version::bigint FROM engine_users WHERE id = {id}");
            let version = sql(db, &version).to_string();
            for (address, active) in [("taken@example.org", "true"), (email, "false")] {
                let r = b.post(
                    &format!("/admin/users/{id}/"),
                    &[
                        ("_csrf", csrf),
                        ("_version", &version),
                        ("email", address),
                        ("name", ""),
                        ("active", active),
                        ("roles", "editor"),
                    ],
                );
                assert_eq!(r.status, 403, "{email} changed by {who}");
            }
        }
        assert_eq!(account_id(db, SITE_KEY, email), *id);
    }
    // One with only unprivileged roles to choose from is managed as before.
    let (id, ..) = &targets[3];
    let version = format!("SELECT version::bigint FROM engine_users WHERE id = {id}");
    let version = sql(db, &version).to_string();
    let (b, csrf) = &mut manager;
    let r = b.post(
        &format!("/admin/users/{id}/"),
        &[
            ("_csrf", csrf),
            ("_version", &version),
            ("email", "moved@example.org"),
            ("name", ""),
            ("active", "true"),
            ("roles", "editor"),
        ],
    );
    assert_eq!(r.status, 303, "{}", r.body);
    assert_eq!(account_id(db, SITE_KEY, "moved@example.org"), *id);

    // The lowest role opens no admin page, but the choice is there.
    let mut b = Browser::new(port);
    let r = b.sign_in("member-admin@example.org");
    assert_eq!((r.status, r.location()), (303, "/admin/"), "{}", r.body);
    assert_eq!(b.get("/admin/").location(), "/admin/role-choice/");
    assert_eq!(b.get("/admin/users/").location(), "/admin/role-choice/");
    let page = b.get("/admin/role-choice/");
    assert_eq!(page.status, 200, "{}", page.body);
    let csrf = hidden(&page.body, "_csrf");
    let r = b.post(
        "/admin/role-choice/",
        &[("_csrf", &csrf), ("role", "admin")],
    );
    assert_eq!((r.status, r.location()), (303, "/admin/"), "{}", r.body);
    assert_eq!(b.get("/admin/users/").status, 200);
}
