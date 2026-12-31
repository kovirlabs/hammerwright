//! `/admin/privacy/`, `/account/privacy/` and `engine privacy` on a running
//! site (docs: "Privacy"): who may do what, the job behind it, the zip and
//! the list of erased people beside the backups.
//!
//! Needs `--all-features` and ENGINE_TEST_DATABASE_URL; skipped otherwise.

#![cfg(all(
    feature = "publish",
    feature = "admin",
    feature = "jobs",
    feature = "forms"
))]

mod common;

use std::path::Path;

use common::*;
use engine_db::testing::TestDb;

const PW: &str = "correct horse battery";

#[tokio::test(flavor = "multi_thread")]
async fn a_person_is_exported_and_erased_over_http() {
    let Some(t) = TestDb::create("privacy_over_http").await else {
        return;
    };
    let url = t.url.clone();
    tokio::task::spawn_blocking(move || scenario(&url))
        .await
        .unwrap();
    t.cleanup().await;
}

/// The page of a request once its job is done.
fn finished(server: &Server, b: &mut Browser, at: &str) -> String {
    let mut body = String::new();
    assert!(!at.is_empty(), "no request was made");
    wait_for("the privacy job", || {
        body = b.get(at).body;
        assert!(
            !body.contains("<strong>Failed</strong>"),
            "{at}: {}",
            server.log()
        );
        body.contains("<strong>Done</strong>")
    });
    body
}

fn scenario(db: &str) {
    let dir = tempfile::tempdir().unwrap();
    let site = dir.path().join("site");
    copy_dir(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/cms-site"),
        &site,
    );
    let backups = dir.path().join("backups");
    let toml = std::fs::read_to_string(site.join("site.toml")).unwrap();
    std::fs::write(
        site.join("site.toml"),
        format!("{toml}\n[backup]\ntarget = \"{}\"\n", backups.display()),
    )
    .unwrap();
    let s = site.to_str().unwrap();
    engine(db, &["migrate", "--site", s], None);
    engine(db, &["build", "--site", s], None);
    for (email, role) in [
        ("root@example.org", "super_admin"),
        ("boss@example.org", "admin"),
        ("ed@example.org", "editor"),
    ] {
        let args = ["user", "create", "--site", s, "--email", email];
        let args = [&args[..], &["--role", role, "--password-stdin"]].concat();
        engine(db, &args, Some(&format!("{PW}\n")));
    }
    passwords_on(db, &site);
    let (server, port) = serve(db, &site, &dir.path().join("serve.log"), &[]);
    let mut boss = Browser::new(port);
    assert_eq!(boss.sign_in("boss@example.org").status, 303);
    let mut ed = Browser::new(port);
    assert_eq!(ed.login("ed@example.org", PW).status, 303);

    // An editor's own copy, from their account page; not the admin's.
    assert_eq!(ed.get("/admin/privacy/").status, 403);
    assert!(
        ed.get("/account/profile/")
            .body
            .contains("/account/privacy/")
    );
    let page = ed.get("/account/privacy/");
    assert_eq!(page.status, 200, "{}\n{}", page.body, server.log());
    let csrf = hidden(&page.body, "_csrf");
    assert_eq!(ed.post("/account/privacy/", &[]).status, 403);
    let r = ed.post("/account/privacy/", &[("_csrf", &csrf)]);
    assert_eq!(r.location(), "/account/privacy/?done=asked", "{}", r.body);
    let mut link = String::new();
    wait_for("the own export", || {
        let body = ed.get("/account/privacy/").body;
        link = body
            .split("href=\"")
            .filter_map(|x| x.split('"').next())
            .find(|h| h.ends_with("/download/"))
            .unwrap_or_default()
            .to_string();
        !link.is_empty()
    });
    let r = ed.get(&link);
    assert_eq!(
        (r.status, r.header("content-type")),
        (200, Some("application/zip"))
    );
    assert!(r.body.contains("index.html") && r.body.contains("users.json"));
    // Somebody else's session doesn't get it, an admin's neither.
    assert_eq!(boss.get(&link).status, 404);
    let own = link.replace("/account/privacy/", "/admin/privacy/");
    assert_eq!(boss.get(&own).status, 404);

    // The admin: a super-admin's data is not theirs to touch.
    let page = boss.get("/admin/privacy/");
    assert_eq!(page.status, 200, "{}\n{}", page.body, server.log());
    let csrf = hidden(&page.body, "_csrf");
    let ask = |b: &mut Browser, email: &str, kind: &str| {
        let form = [("_csrf", csrf.as_str()), ("email", email), ("kind", kind)];
        b.post("/admin/privacy/", &form)
    };
    assert_eq!(ask(&mut boss, "root@example.org", "export").status, 403);
    assert_eq!(ask(&mut boss, "nobody", "export").status, 422);
    let r = ask(&mut boss, "ed@example.org", "export");
    assert_eq!(r.status, 303, "{}\n{}", r.body, server.log());
    let at = r.location().to_string();
    finished(&server, &mut boss, &at);
    assert_eq!(boss.get(&format!("{at}download/")).status, 200);

    // Erased from a finished check only, and only when sure.
    let export = format!("{at}erase/");
    let yes = [("_csrf", csrf.as_str()), ("sure", "yes")];
    assert_eq!(boss.post(&export, &yes).status, 409);
    let r = ask(&mut boss, "ed@example.org", "check");
    let at = r.location().to_string();
    let body = finished(&server, &mut boss, &at);
    assert!(
        body.contains("The account") && body.contains("Erase now"),
        "{body}"
    );
    let erase = format!("{at}erase/");
    assert_eq!(boss.post(&erase, &yes[..1]).location(), at);
    let r = boss.post(&erase, &yes);
    assert_eq!(r.status, 303, "{}", r.body);
    let body = finished(&server, &mut boss, r.location());
    assert!(!body.contains("ed@example.org"), "{body}");
    let users = engine(db, &["user", "list", "--site", s], None);
    assert!(!users.contains("ed@example.org"), "{users}");
    assert_eq!(ed.get("/account/privacy/").status, 303, "signed out");

    // An admin's data is a super-admin's to touch, as the account is; and
    // nobody erases themselves, nor the last super-administrator.
    assert_eq!(ask(&mut boss, "boss@example.org", "check").status, 403);
    let mut root = Browser::new(port);
    assert_eq!(root.sign_in("root@example.org").status, 303);
    let csrf = hidden(&root.get("/admin/privacy/").body, "_csrf");
    let form = [
        ("_csrf", csrf.as_str()),
        ("email", "root@example.org"),
        ("kind", "check"),
    ];
    let r = root.post("/admin/privacy/", &form);
    let at = r.location().to_string();
    let body = finished(&server, &mut root, &at);
    assert!(body.contains("last super-administrator"), "{body}");
    assert!(!body.contains("Erase now"), "{body}");
    let yes = [("_csrf", csrf.as_str()), ("sure", "yes")];
    assert_eq!(root.post(&format!("{at}erase/"), &yes).status, 409);
    assert!(!server.log().contains("panicked"), "{}", server.log());
    drop(server);

    // The command: a dry run, the refusal, the list beside the backups.
    let dry = [
        "privacy",
        "erase",
        "--site",
        s,
        "--email",
        "boss@example.org",
    ];
    let out = engine(db, &dry, None);
    assert!(out.contains("Nothing was changed"), "{out}");
    let mut c = std::process::Command::new(env!("CARGO_BIN_EXE_engine"));
    databases(&mut c, db);
    let o = c
        .env("ENGINE_SECRET_KEY", SITE_KEY)
        .args([
            "privacy",
            "erase",
            "--site",
            s,
            "--email",
            "root@example.org",
            "--yes",
        ])
        .output()
        .unwrap();
    assert!(!o.status.success());
    assert!(String::from_utf8_lossy(&o.stdout).contains("last super-administrator"));
    let zip = dir.path().join("boss.zip");
    let z = zip.to_str().unwrap();
    let args = [
        "privacy",
        "export",
        "--site",
        s,
        "--email",
        "boss@example.org",
        "--out",
        z,
    ];
    engine(db, &args, None);
    assert!(std::fs::read(&zip).unwrap().starts_with(b"PK"));
    let list = engine(db, &["privacy", "erased", "--site", s], None);
    let entries = list.lines().filter(|l| l.starts_with('{')).count();
    assert_eq!(entries, 1, "{list}");
    let kept: Vec<_> = std::fs::read_dir(backups.join("erasures"))
        .unwrap()
        .collect();
    assert_eq!(kept.len(), 1);
    let out = engine(db, &["privacy", "reapply", "--site", s], None);
    assert!(out.contains("1 on the list, 0 erased again"), "{out}");
}
