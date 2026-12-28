//! The site's half of the control room (DECISIONS.md, "The control room
//! as a host process (D010)"): no door on the site's own listener any
//! more, the panel's data, the levers' previews, the gate (files-only,
//! read-only, blocks, the rate limit, the "under attack" check), the hold,
//! the two-person rule and the audit log. The room's pages, sign-in and
//! re-checks are tested in `control::capsule`. In-process with the test
//! client on PostgreSQL.
//!
//! What it needs:
//!
//! - The features `testing` and `app` (`required-features` in Cargo.toml:
//!   `cargo test --test control` without them is an error that names them,
//!   not a run of 0 tests).
//! - `ENGINE_TEST_DATABASE_URL`, a `postgres://` URL whose user may create
//!   databases and roles. Without it each test says so and is skipped.
//!   `HAMMERWRIGHT_PG_URL` is read by `scripts/test-postgres.sh` only, which
//!   passes it on under that name; `cargo test` alone does not.
//!
//! ```sh
//! scripts/test-postgres.sh -p engine-cli --test control
//! ```

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use engine_cli::control::levers::Lever;
use engine_cli::control::{By, Operator};
use engine_cli::testing::TestApp;
use engine_core::compartments::{Compartment, State};
use engine_core::control::Mode;

/// The cms example with the two-person rule on.
fn site(name: &str) -> PathBuf {
    let from = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/cms-site");
    let dir = std::env::temp_dir().join(format!("hammerwright-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    copy(&from, &dir);
    let _ = std::fs::remove_dir_all(dir.join("public"));
    let _ = std::fs::remove_dir_all(dir.join("data"));
    let mut toml = std::fs::read_to_string(dir.join("site.toml")).unwrap();
    toml.push_str("\n[control]\ntwo_person = true\n");
    std::fs::write(dir.join("site.toml"), toml).unwrap();
    dir
}

/// Say why a test is skipped. Written to stderr directly: the test harness
/// hides `eprintln!` output of a test that passes.
fn skipped(test: &str) {
    let _ = writeln!(
        std::io::stderr(),
        "skipping {test}: set ENGINE_TEST_DATABASE_URL, or run \
         scripts/test-postgres.sh -p engine-cli --test control"
    );
}

fn copy(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        let p = e.path();
        let name = e.file_name();
        if matches!(name.to_str(), Some("public" | "data" | ".engine")) {
            continue;
        }
        if p.is_dir() {
            copy(&p, &to.join(&name));
        } else {
            std::fs::copy(&p, to.join(&name)).unwrap();
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_control_room() {
    let dir = site("control");
    let Some(app) = TestApp::new(&dir).start().await else {
        let _ = std::fs::remove_dir_all(&dir);
        skipped("the_control_room");
        return;
    };
    let c = app
        .control()
        .expect("the admin brings the control room")
        .clone();
    let recorder = Arc::new(engine_cdn::RecordingPurger::new(
        10,
        std::time::Duration::ZERO,
    ));
    c.set_purger(recorder.clone());
    let alice = app.create_user("alice@example.org", &["super_admin"]).await;

    let bob = app.create_user("bob@example.org", &["super_admin"]).await;

    // --- No door on the site any more (D010): the room is the capsule.
    let visitor = app.client();
    for path in [
        "/admin/control/",
        "/admin/control/login/",
        "/admin/control/readings.json",
    ] {
        let r = visitor.get(path).await;
        assert_ne!(r.status(), 200, "{path} is retired");
        assert!(!r.text().contains("Control room"), "{path}");
    }

    // --- The panel's data, as the room reads it from the socket.
    let p = c.panel();
    assert_eq!(p.mode, "normal");
    assert_eq!(
        p.v.l.get("pages").map(String::as_str),
        Some("up"),
        "{:?}",
        p.v.l
    );
    assert!(p.items.iter().any(|i| i.name == "pages"));
    assert!(p.v.g.contains_key("rps") && p.two_person);

    // --- A dangerous lever: the site previews it, then applies it.
    let pv = c.preview(
        &Lever::Mode {
            mode: Mode::FilesOnly,
        },
        None,
    );
    assert!(
        pv.dangerous && pv.available && pv.reverse.is_some(),
        "{pv:?}"
    );
    assert_eq!(c.gate().mode(), Mode::Normal);
    c.request(
        &by(&alice),
        &Lever::Mode {
            mode: Mode::FilesOnly,
        },
    )
    .await
    .unwrap();
    assert_eq!(c.gate().mode(), Mode::FilesOnly);
    // Published files only: a published page is served, a request page
    // is not rendered, a post is refused; its readings still answer.
    let pages = app.client();
    pages.get("/about/").await.assert_status(200);
    let s = pages.get("/search/?q=iron").await.status().as_u16();
    assert_eq!(s, 404, "no request page in files-only mode");
    let p = pages
        .post("/account/login/")
        .form(&[("email", "x")])
        .send()
        .await;
    assert_eq!(p.status(), 503);
    assert_eq!(c.panel().mode, "files-only");
    c.request(&by(&alice), &Lever::Mode { mode: Mode::Normal })
        .await
        .unwrap();
    assert_eq!(c.gate().mode(), Mode::Normal);
    pages.get("/search/?q=iron").await.assert_status(200);

    // --- Read-only: reads work, changes are refused.
    c.request(
        &by(&alice),
        &Lever::Mode {
            mode: Mode::ReadOnly,
        },
    )
    .await
    .unwrap();
    pages.get("/search/?q=iron").await.assert_status(200);
    let p = pages
        .post("/account/login/")
        .form(&[("email", "x")])
        .send()
        .await;
    assert_eq!(p.status(), 503);
    c.request(&by(&alice), &Lever::Mode { mode: Mode::Normal })
        .await
        .unwrap();

    // --- Blocks: the address gets 403 everywhere on this listener.
    let preview = c.preview(
        &Lever::Block {
            net: "127.0.0.0/8".into(),
        },
        Some("127.0.0.1".parse().unwrap()),
    );
    assert!(
        !preview.warnings.is_empty(),
        "blocking yourself is warned about"
    );
    c.request(
        &by(&alice),
        &Lever::Block {
            net: "127.0.0.1".into(),
        },
    )
    .await
    .unwrap();
    pages.get("/about/").await.assert_status(403);
    c.request(
        &by(&alice),
        &Lever::Unblock {
            net: "127.0.0.1".into(),
        },
    )
    .await
    .unwrap();
    pages.get("/about/").await.assert_status(200);

    // --- The rate limit per address.
    c.request(&by(&alice), &Lever::RateLimit { per_second: 1 })
        .await
        .unwrap();
    let mut limited = false;
    for _ in 0..6 {
        if pages.get("/about/").await.status() == 429 {
            limited = true;
        }
    }
    assert!(limited, "over the limit is 429");
    c.request(&by(&alice), &Lever::RateLimit { per_second: 0 })
        .await
        .unwrap();

    // --- "Under attack": a client without the pass gets the check page
    // (with the pass as a cookie), then the page.
    c.request(&by(&alice), &Lever::Challenge { on: true })
        .await
        .unwrap();
    let fresh = app.client();
    let first = fresh.get("/about/").await;
    first
        .assert_status(503)
        .assert_contains("Checking your connection");
    assert!(
        first
            .header("set-cookie")
            .is_some_and(|c| c.contains("hammerwright_pass="))
    );
    // The page continues on its own; the pass is in the jar now.
    fresh.get("/about/").await.assert_status(200);
    // A client that keeps no cookies never gets through.
    app.client().get("/about/").await.assert_status(503);
    c.request(&by(&alice), &Lever::Challenge { on: false })
        .await
        .unwrap();

    // --- Switch off, the hold, bring back: an operator's switch-off is
    // never undone automatically.
    c.request(
        &by(&alice),
        &Lever::SwitchOff {
            compartment: "search".into(),
            reason: String::new(),
        },
    )
    .await
    .unwrap();
    assert_eq!(
        app.compartments().state(Compartment::Search),
        Some(State::Off)
    );
    c.request(&by(&alice), &Lever::Hold { on: true })
        .await
        .unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert_eq!(
        app.compartments().state(Compartment::Search),
        Some(State::Off)
    );
    c.request(
        &by(&alice),
        &Lever::BringBack {
            compartment: "search".into(),
        },
    )
    .await
    .unwrap();
    assert_eq!(
        app.compartments().state(Compartment::Search),
        Some(State::Up)
    );
    c.request(&by(&alice), &Lever::Hold { on: false })
        .await
        .unwrap();

    // --- Shedding by hand, pausing publishing.
    c.request(&by(&alice), &Lever::Shed { level: 2 })
        .await
        .unwrap();
    assert_eq!(app.compartments().pressure().floor, 2);
    c.request(&by(&alice), &Lever::Shed { level: 0 })
        .await
        .unwrap();
    c.request(
        &by(&alice),
        &Lever::Pause {
            what: engine_cli::control::levers::Pausable::Publishing,
        },
    )
    .await
    .unwrap();
    assert_eq!(c.readings().publishing_paused, Some(true));
    c.request(
        &by(&alice),
        &Lever::Resume {
            what: engine_cli::control::levers::Pausable::Publishing,
        },
    )
    .await
    .unwrap();

    // --- The CDN, through the site's purger (a recording one here).
    c.request(&by(&alice), &Lever::PurgeCdn).await.unwrap();
    assert_eq!(recorder.calls().len(), 1);
    // Rollback says why it is not there.
    assert!(c.request(&by(&alice), &Lever::Rollback).await.is_err());

    // --- Two people for revoke-all.
    let msg = c.request(&by(&alice), &Lever::RevokeAll).await.unwrap();
    assert!(msg.contains("second operator"), "{msg}");
    let id = c.approvals()[0].id.clone();
    assert!(
        c.approve(&by(&alice), &id).await.is_err(),
        "not the one who asked"
    );
    c.approve(&by(&bob), &id).await.unwrap();
    assert!(c.approvals().is_empty());

    // --- The flight recorder: every lever is in the audit log.
    let n = engine_db::testing::query_i64(
        app.db(),
        "SELECT count(*) FROM engine_audit WHERE source = 'control' AND actor_kind = 'operator'",
    )
    .await
    .unwrap();
    assert!(n >= 18, "{n} control entries");
    // The levers are kept for the next start.
    let saved = engine_cli::control::Saved::load(app.site());
    assert_eq!(saved.mode, Mode::Normal);
    drop(app);
    let _ = std::fs::remove_dir_all(&dir);
}

fn by(u: &engine_auth::User) -> By {
    By {
        op: Operator {
            name: u.email.clone(),
            user_id: Some(u.id),
        },
        request_id: None,
    }
}

/// D032: each site's admin keeps a read-only view of its own readings.
/// Super-admins, admins and developers read it; other roles get `404`;
/// nothing under it changes state; levers stay in the capsule.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_readings_page_only_reads() {
    let dir = site("readings");
    let Some(app) = TestApp::new(&dir).start().await else {
        let _ = std::fs::remove_dir_all(&dir);
        skipped("the_readings_page_only_reads");
        return;
    };
    let c = app
        .control()
        .expect("the admin brings the readings")
        .clone();

    for role in ["super_admin", "admin", "developer"] {
        let u = app.client();
        u.login_as(&[role]).await;
        let r = u.get("/admin/readings/").await;
        r.assert_status(200);
        let cc = r.header("cache-control").unwrap_or("");
        assert!(cc.contains("no-store"), "{role}: {cc}");
        let body = r.text();
        assert!(
            body.contains("href=\"/admin/readings/\""),
            "{role}: nav link"
        );
        let main = &body[body.find("<h1>").expect("a heading")..];
        // Gauges, compartments with their state, flags, graph points.
        assert!(main.contains("aria-labelledby=\"g-db\""), "{role}: a meter");
        assert!(main.contains("Compartments") && main.contains("(pages)"));
        assert!(main.contains("<polyline points="), "{role}: graphs");
        assert!(main.contains("Feature flags"));
        // Read-only: no form, no button, no lever, no door.
        for no in [
            "<form",
            "<button",
            "method=\"post\"",
            "/admin/control/",
            "lever",
        ] {
            assert!(!main.contains(no), "{role}: {no} on the readings page");
        }
        assert!(main.contains("in the control room on the host"));
    }

    // A content role finds nothing there; a member with no admin access
    // is turned away by the admin's own gate, as on every admin page.
    let ed = app.client();
    ed.login_as(&["editor"]).await;
    let r = ed.get("/admin/readings/").await;
    assert_eq!(r.status(), 404);
    assert!(!r.text().contains("href=\"/admin/readings/\""));
    let member = app.client();
    member.login_as(&[]).await;
    assert_eq!(
        member.get("/admin/readings/").await.status(),
        member.get("/admin/audit/").await.status()
    );
    assert_ne!(member.get("/admin/readings/").await.status(), 200);

    // No state-changing route exists under the page: every write method,
    // on the page and below it, finds nothing to call, and the readings
    // are what they were.
    let dev = app.client();
    dev.login_as(&["super_admin"]).await;
    let before = (c.gate().mode(), c.panel().items.len(), c.panel().flags);
    for path in [
        "/admin/readings/",
        "/admin/readings/lever/",
        "/admin/readings/mode/",
        "/admin/readings/flag/",
        "/admin/readings/approve/",
        "/admin/readings/break-glass/",
    ] {
        for m in ["POST", "PUT", "PATCH", "DELETE"] {
            let r = match m {
                "POST" => dev.post(path).form(&[("mode", "files-only")]).await,
                "PUT" => dev.put(path).await,
                "PATCH" => dev.patch(path).await,
                _ => dev.delete(path).await,
            };
            let s = r.status().as_u16();
            assert!(matches!(s, 404 | 405), "{m} {path}: {s}");
        }
        if path != "/admin/readings/" {
            assert_eq!(dev.get(path).await.status(), 404, "GET {path}");
        }
    }
    assert_eq!(
        before,
        (c.gate().mode(), c.panel().items.len(), c.panel().flags)
    );
    drop(app);
    let _ = std::fs::remove_dir_all(&dir);
}
