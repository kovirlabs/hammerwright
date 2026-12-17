//! The Site maintenance page past the disk watermark (D039, D033): every
//! action is refused with a clear message, and the page says why. Its own
//! test binary, because the storage floor is read once per process.
//!
//! Needs ENGINE_TEST_DATABASE_URL.

#![cfg(all(
    feature = "testing",
    feature = "admin",
    feature = "jobs",
    feature = "publish"
))]

use std::path::Path;

use engine_cli::engine_db::testing::query_i64;
use engine_cli::testing::TestApp;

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

#[tokio::test(flavor = "multi_thread")]
async fn past_the_watermark_maintenance_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let site = dir.path().join("site");
    copy(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/cms-site"),
        &site,
    );
    // A floor just under what is free: writes still fit (the site is
    // built), but free space is under the watermark, a tenth above it.
    let (free, _) = engine_core::control::disk_space(dir.path()).expect("statvfs");
    let floor_mib = (free / 100 * 93) >> 20;
    assert!(floor_mib > 1024, "the test needs a few GiB free");
    let host = dir.path().join("host.toml");
    std::fs::write(&host, format!("[reserve]\nstorage = \"{floor_mib}M\"\n")).unwrap();
    // SAFETY: set before anything in this process reads it (one test).
    unsafe { std::env::set_var("ENGINE_HOST_CONFIG", &host) };
    let Some(app) = TestApp::new(&site).start().await else {
        return;
    };
    let admin = app.client();
    admin.login_as(&["admin"]).await;
    let page = admin.get("/admin/maintenance/").await;
    page.assert_status(200);
    page.assert_contains("almost out of storage space");
    let token = page.form_with("_csrf").get("_csrf").unwrap().to_string();
    for (action, extra) in [("clear-caches", None), ("rerender-tags", Some("c:article"))] {
        let mut form = vec![("_csrf", token.as_str())];
        if let Some(t) = extra {
            form.push(("tags", t));
        }
        let r = admin
            .post(&format!("/admin/maintenance/{action}/"))
            .form(&form)
            .no_redirects()
            .send()
            .await;
        r.assert_status(507);
        r.assert_contains("almost out of storage space");
    }
    let n = query_i64(
        app.db(),
        "SELECT count(*) FROM engine_jobs WHERE kind LIKE 'maintenance.%'",
    )
    .await
    .unwrap();
    assert_eq!(n, 0, "nothing was queued");
}
