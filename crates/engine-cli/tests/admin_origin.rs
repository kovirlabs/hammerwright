//! The separate admin origin and its black-hole door (g2b; DECISIONS.md,
//! "Separate admin origin and the black-hole door"): the public origin
//! refuses the admin, the admin origin without proof answers exactly like
//! an unknown host name, enrolment links work once, revocation shuts the
//! door. Same-origin (no `admin_url`) is what every other test runs.
//!
//! Needs ENGINE_TEST_DATABASE_URL; skipped otherwise.

#![cfg(all(feature = "testing", feature = "admin", feature = "roles"))]

use std::path::{Path, PathBuf};

use engine_cli::testing::{TestApp, TestResponse};

const PUBLIC: &str = "cms.example.org";
const ADMIN: &str = "admin.cms.example.org";

fn site(dir: &Path, door: bool) -> PathBuf {
    let site = dir.join("site");
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/cms-site");
    copy(&src, &site);
    let toml = site.join("site.toml");
    let text = std::fs::read_to_string(&toml).unwrap().replacen(
        "[auth]\n",
        &format!("[auth]\nadmin_url = \"https://{ADMIN}\"\ndoor = {door}\n"),
        1,
    );
    std::fs::write(&toml, text).unwrap();
    // The door's key comes from the site key.
    // SAFETY: set before the app starts, the same value in every test.
    unsafe {
        std::env::set_var(
            "ENGINE_SECRET_KEY",
            "door test key, long enough to be a key",
        )
    };
    site
}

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

fn same(a: &TestResponse, b: &TestResponse) {
    assert_eq!(a.status(), b.status());
    assert_eq!(a.headers(), b.headers());
    assert_eq!(a.body(), b.body());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_black_hole_door() {
    let dir = tempfile::tempdir().unwrap();
    let Some(app) = TestApp::new(site(dir.path(), true)).start().await else {
        return;
    };
    let auth = app.context().auth().clone();
    let c = app.client();
    let at = |host: &str, path: &str| c.get(path).header("host", host).no_redirects();

    // The public origin serves the site and refuses the admin with its 404.
    at(PUBLIC, "/").send().await.assert_status(200);
    at(PUBLIC, "/admin/").send().await.assert_status(404);
    at(PUBLIC, "/admin/content/")
        .send()
        .await
        .assert_status(404);

    // Without proof the admin origin is an unknown name: same status,
    // headers and bytes, whatever the path or a forged cookie.
    let unknown = at("nothing-here.example.org", "/admin/").send().await;
    unknown.assert_status(421);
    assert!(unknown.body().is_empty());
    for path in ["/admin/", "/", "/account/login/", "/_engine/door/x"] {
        same(&at(ADMIN, path).send().await, &unknown);
        same(&at("other.example.org", path).send().await, &unknown);
    }
    let forged = format!(
        "__Host-hammerwright_door={}.{}",
        "ab".repeat(16),
        "00".repeat(16)
    );
    same(
        &at(ADMIN, "/admin/").header("cookie", &forged).send().await,
        &unknown,
    );

    // Break-glass enrolment: a one-time link on the admin origin.
    let link = auth
        .door_link("/admin/", engine_auth::door::Via::BreakGlass, None)
        .await
        .unwrap();
    let path = link
        .strip_prefix(&format!("https://{ADMIN}"))
        .expect("the link is on the admin origin")
        .to_string();
    // The link is no proof on the public origin's paths... nor elsewhere.
    same(&at("other.example.org", &path).send().await, &unknown);
    let r = at(ADMIN, &path).send().await;
    r.assert_status(303);
    let set = r.header("set-cookie").unwrap().to_string();
    for part in [
        "__Host-hammerwright_door=",
        "HttpOnly",
        "Secure",
        "SameSite=Strict",
        "Path=/",
    ] {
        assert!(set.contains(part), "{set}");
    }
    assert!(!set.contains("Domain"), "host-only: {set}");
    // Through the door: the admin asks for a passkey sign-in, not a 421.
    let admin = at(ADMIN, "/admin/").send().await;
    assert_ne!(admin.status().as_u16(), 421);
    // The public origin still refuses the admin, door cookie or not.
    at(PUBLIC, "/admin/").send().await.assert_status(404);
    // The cookie names this host only: on another name it is the hole.
    same(&at("other.example.org", "/admin/").send().await, &unknown);
    // A link works once (another browser, its own cookie jar).
    let other = app.client();
    same(
        &other
            .get(&path)
            .header("host", ADMIN)
            .no_redirects()
            .send()
            .await,
        &unknown,
    );

    // Revoked: the cookie opens nothing.
    let devices = auth.door_devices().await.unwrap();
    assert_eq!(devices.len(), 1);
    assert_eq!(devices[0].via, "break-glass");
    assert!(auth.door_revoke(&devices[0].id, None).await.unwrap());
    let after = at(ADMIN, "/admin/").send().await;
    assert_eq!(after.status().as_u16(), 421);
    assert_eq!(after.headers(), unknown.headers());

    // The first administrator's setup link enrols the device first.
    let u = app.create_user("first@example.org", &["super_admin"]).await;
    let setup = auth.setup_link(u.id).await.unwrap();
    assert!(
        setup.starts_with(&format!("https://{ADMIN}/_engine/door/")),
        "{setup}"
    );
    let r = other
        .get(setup.strip_prefix(&format!("https://{ADMIN}")).unwrap())
        .header("host", ADMIN)
        .no_redirects()
        .send()
        .await;
    r.assert_status(303);
    assert!(
        r.header("location")
            .unwrap()
            .starts_with("/account/setup/?token=")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_separate_origin_without_the_door() {
    let dir = tempfile::tempdir().unwrap();
    let Some(app) = TestApp::new(site(dir.path(), false)).start().await else {
        return;
    };
    let c = app.client();
    let at = |host: &str, path: &str| c.get(path).header("host", host).no_redirects();
    at(PUBLIC, "/admin/").send().await.assert_status(404);
    assert_ne!(at(ADMIN, "/admin/").send().await.status().as_u16(), 421);
    at("other.example.org", "/").send().await.assert_status(421);
    // Setup links point at the admin origin, with no door to pass.
    let auth = app.context().auth().clone();
    let u = app.create_user("first@example.org", &["super_admin"]).await;
    let setup = auth.setup_link(u.id).await.unwrap();
    assert!(
        setup.starts_with(&format!("https://{ADMIN}/account/setup/")),
        "{setup}"
    );
}
