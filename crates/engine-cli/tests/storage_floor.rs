//! The storage floor over HTTP (D033): past it, what a site adds is refused
//! with a clear `507` (content, uploads, form posts), operators get an
//! alert, pages and sign-in keep working, deleting works, the control room
//! still records on the host, and changes made meanwhile are published once
//! there is room. The filesystem half (a disk really filled) is
//! scripts/check-slice.sh.
//!
//! Needs `--all-features` and ENGINE_TEST_DATABASE_URL.

#![cfg(all(
    feature = "admin",
    feature = "api",
    feature = "forms",
    feature = "media",
    feature = "publish"
))]

mod common;

use std::path::Path;
use std::time::Duration;

use common::*;
use engine_db::testing::TestDb;

const BOSS: &str = "boss@example.org";
/// Content is an editor's, not an administrator's.
const ED: &str = "ed@example.org";
const UPDATES: &str = "/api/v1/content/update/";

#[tokio::test(flavor = "multi_thread")]
async fn past_the_floor_sites_read_but_do_not_write() {
    let Some(t) = TestDb::create("storage_floor").await else {
        return;
    };
    let url = t.url.clone();
    tokio::task::spawn_blocking(move || scenario(&url))
        .await
        .unwrap();
    t.cleanup().await;
}

fn query(db: &str, sql: &str) -> i64 {
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let mut c = engine_db::DbConfig::new(url_of(db, sql));
        c.max_connections = 1;
        let d = engine_db::Db::connect(&c).await.unwrap();
        let n = engine_db::testing::query_i64(&d, sql).await.unwrap();
        d.close().await;
        n
    })
}

fn token(db: &str) -> String {
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let mut c = engine_db::DbConfig::new(users_url(db));
        c.max_connections = 1;
        let d = engine_db::Db::connect(&c).await.unwrap();
        let id = account_id(db, SITE_KEY, ED);
        let scope = engine_api::tokens::Scope::parse("write").unwrap();
        let t = engine_api::TokenStore::new(d.clone())
            .create(
                id,
                "floor",
                &[scope],
                None,
                &engine_lifecycle::Actor::system("test"),
            )
            .await
            .unwrap();
        d.close().await;
        t.secret
    })
}

fn add(port: u16, token: &str, title: &str) -> Resp {
    let body =
        format!(r#"{{"fields": {{"title": "{title}", "body": "Hello."}}, "status": "published"}}"#);
    Browser::new(port).api("POST", UPDATES, token, Some(&body), &[])
}

fn support(b: &mut Browser) -> Resp {
    let page = b.get("/support/");
    assert_eq!(page.status, 200, "{}", page.body);
    std::thread::sleep(Duration::from_millis(2100)); // the time trap
    b.post(
        "/_engine/forms/support/",
        &[
            ("_csrf", &hidden(&page.body, "_csrf")),
            ("_page", "/support/"),
            ("_t", &hidden(&page.body, "_t")),
            ("_step", "0"),
            ("name", "Ann Example"),
            ("email", "ann@example.test"),
            ("topic", "Bug"),
            ("priority", "High"),
            ("message", "Is anyone there?"),
            ("website", ""),
        ],
    )
}

const START: [(&str, &str); 2] = [
    ("Upload-Length", "1000"),
    ("Upload-Metadata", "filename YS5wZGY="),
];

/// A request of an upload in parts (`at`: where it is; empty to start one).
fn part(b: &mut Browser, method: &str, at: &str, h: &[(&str, &str)], body: &[u8]) -> Resp {
    let csrf = hidden(&b.get("/admin/media/").body, "_csrf");
    let mut all = vec![("X-CSRF-Token", csrf.as_str()), ("Tus-Resumable", "1.0.0")];
    all.extend_from_slice(h);
    let at = if at.is_empty() {
        "/admin/api/media/uploads/"
    } else {
        at
    };
    let body =
        (method != "HEAD").then(|| (body.to_vec(), "application/offset+octet-stream".to_string()));
    b.request_bytes(method, at, body, &all)
}

fn scenario(db: &str) {
    let dir = tempfile::tempdir().unwrap();
    let site = dir.path().join("floorsite");
    copy_dir(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/small-app"),
        &site,
    );
    let s = site.to_str().unwrap();
    engine(db, &["migrate", "--site", s], None);
    engine(db, &["build", "--site", s], None);
    for (email, role) in [(BOSS, "admin"), (ED, "editor")] {
        engine(
            db,
            &[
                "user", "create", "--site", s, "--email", email, "--name", role, "--role", role,
            ],
            None,
        );
    }
    let token = token(db);
    // The host's folder for the control room's files, outside the site's.
    let state = dir.path().join("host-state");
    std::fs::create_dir_all(state.join("floorsite")).unwrap();
    let host = dir.path().join("host.toml");
    let env = [
        ("ENGINE_HOST_CONFIG", host.to_str().unwrap()),
        ("ENGINE_CONTROL_STATE", state.to_str().unwrap()),
        ("ENGINE_SMTP_URL", "smtp://127.0.0.1:9"),
    ];
    let floor = |size: &str| {
        std::fs::write(&host, format!("[reserve]\nstorage = \"{size}\"\n")).unwrap();
    };

    // --- Room: everything is taken and published.
    floor("64M");
    let (server, port) = serve(db, &site, &dir.path().join("room.log"), &env);
    let r = add(port, &token, "Before the floor");
    assert_eq!(r.status, 201, "{}", r.body);
    let mut b = Browser::new(port);
    let published = |port: u16, path: &str| Browser::new(port).get(path).status == 200;
    wait_for("the first update's page", || {
        published(port, "/updates/before-the-floor/")
    });
    let r = support(&mut b);
    assert_eq!(r.status, 303, "{}", r.body);
    // An upload in parts, begun while there is room.
    let mut ed = Browser::new(port);
    assert_eq!(ed.sign_in(ED).status, 303);
    let r = part(&mut ed, "POST", "", &START, b"");
    assert_eq!(r.status, 201, "{}", r.body);
    let begun = r.location().to_string();
    let r = part(
        &mut ed,
        "PATCH",
        &begun,
        &[("Upload-Offset", "0")],
        b"%PDF-",
    );
    assert_eq!(r.status, 204, "{}", r.body);
    assert!(state.join("floorsite/control.key").is_file());
    assert!(!site.join(".engine/control.key").exists());
    drop(server);

    // --- The floor is above what is free: no write fits.
    floor("99999999G");
    let (server, port) = serve(db, &site, &dir.path().join("full.log"), &env);
    let mut b = Browser::new(port);
    for path in ["/updates/", "/updates/before-the-floor/", "/support/"] {
        assert_eq!(b.get(path).status, 200, "{path}");
    }
    let r = add(port, &token, "Past the floor");
    assert_eq!(r.status, 507, "{}", r.body);
    assert!(r.body.contains("storage_full"), "{}", r.body);
    // Refusals are no failure of the feature: its compartment stays up for
    // those who read.
    for _ in 0..30 {
        assert_eq!(add(port, &token, "Past the floor").status, 507);
    }
    let r = Browser::new(port).api("GET", UPDATES, &token, None, &[]);
    assert_eq!(r.status, 200, "{}", r.body);
    let r = support(&mut b);
    assert_eq!(r.status, 507, "{}", r.body);
    assert!(r.body.contains("out of storage space"), "{}", r.body);
    assert_eq!(query(db, "SELECT count(*) FROM engine_form_submissions"), 1);

    // Sign-in works, and the editor is told what is wrong.
    let mut ed = Browser::new(port);
    assert_eq!(ed.sign_in(ED).status, 303);
    let page = ed.get("/admin/media/");
    assert_eq!(page.status, 200, "{}", page.body);
    let r = ed.multipart(
        "/admin/media/",
        &[("_csrf", &hidden(&page.body, "_csrf")), ("alt", "")],
        &[("file", "note.txt", b"a plain text file")],
    );
    assert_eq!(r.status, 507, "{}", r.body);
    assert!(r.body.contains("Out of storage space"), "{}", r.body);
    assert_eq!(query(db, "SELECT count(*) FROM engine_media"), 0);
    // Parts too: no new upload, not one more byte of an open one, which
    // keeps what it has and can still be given up (below).
    let r = part(&mut ed, "POST", "", &START, b"");
    assert_eq!(r.status, 507, "{}", r.body);
    let r = part(
        &mut ed,
        "PATCH",
        &begun,
        &[("Upload-Offset", "5")],
        b"1.4\n",
    );
    assert_eq!(r.status, 507, "{}", r.body);
    assert!(r.body.contains("storage_full"), "{}", r.body);
    let r = part(&mut ed, "HEAD", &begun, &[], b"");
    assert_eq!(
        (r.status, r.header("upload-offset")),
        (200, Some("5")),
        "{r:?}"
    );
    assert_eq!(part(&mut ed, "DELETE", &begun, &[], b"").status, 204);

    let page = ed.get("/admin/content/update/new/");
    assert_eq!(page.status, 200, "{}", page.body);
    let r = ed.post(
        "/admin/content/update/new/",
        &[
            ("_csrf", &hidden(&page.body, "_csrf")),
            ("title", "By hand"),
            ("body", "Hello."),
        ],
    );
    assert_eq!(r.status, 507, "{}", r.body);
    assert!(r.body.contains("Out of storage space"), "{}", r.body);
    // Deleting makes room, so it works.
    let first = query(db, "SELECT id FROM content_update");
    let r = Browser::new(port).api(
        "DELETE",
        &format!("{UPDATES}{first}?version=1"),
        &token,
        None,
        &[],
    );
    assert!(matches!(r.status, 200 | 204), "{} {}", r.status, r.body);
    wait_for("the deleted update's page to go", || {
        !published(port, "/updates/before-the-floor/")
    });

    // One alert, however often it is refused.
    wait_for("the operator alert", || {
        query(
            db,
            "SELECT count(*) FROM engine_alerts WHERE kind = 'storage_full'",
        ) == 1
    });

    // A change that got into the database anyway (the command line) waits.
    engine(db, &["content", "seed", "--site", s], None);
    wait_for("the publisher to say it waits", || {
        server.log().contains("publishing waits for storage space")
    });
    assert!(!published(port, "/updates/support-requests-are-open/"));

    // A whole build is refused and leaves the published pages.
    let mut build = std::process::Command::new(env!("CARGO_BIN_EXE_engine"));
    build
        .args(["build", "--site", s])
        .env("ENGINE_DATABASE_URL", db)
        .envs(users_env(db));
    let out = build.envs(env).output().unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "{err}");
    assert!(err.contains("storage floor reached"), "{err}");
    assert!(published(port, "/updates/"));

    // The control room pulls a lever and keeps it on the host's disk.
    let control = |args: &[&str]| engine_env(db, args, None, &env);
    control(&["control", "block", "203.0.113.0/24", "--site", s]);
    assert!(read(&state.join("floorsite/control.json")).contains("203.0.113.0/24"));
    assert!(!site.join(".engine/control.json").exists());

    let report = control(&["doctor", "--site", s]);
    assert!(report.contains("Storage floor"), "{report}");
    assert!(report.contains("site writes are refused"), "{report}");
    drop(server);

    // --- Room again: what waited is published, and writes are taken.
    floor("64M");
    let (_server, port) = serve(db, &site, &dir.path().join("again.log"), &env);
    wait_for("the update that waited", || {
        published(port, "/updates/support-requests-are-open/")
    });
    let r = add(port, &token, "After the floor");
    assert_eq!(r.status, 201, "{}", r.body);
    wait_for("the new update's page", || {
        published(port, "/updates/after-the-floor/")
    });
}
