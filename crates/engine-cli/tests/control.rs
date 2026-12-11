//! The control room (DECISIONS.md, "The control room (2026-11-30)"): its
//! own sign-in, the panel's readings, the levers with their preview and
//! re-check, the gate (files-only, read-only, blocks, the rate limit, the
//! "under attack" check), the hold, break-glass links, the two-person rule
//! and the audit log. In-process with the test client on PostgreSQL
//! (skipped without ENGINE_TEST_DATABASE_URL).

#![cfg(all(feature = "testing", feature = "app"))]

use std::path::{Path, PathBuf};
use std::sync::Arc;

use engine_cli::control::key::HostKey;
use engine_cli::control::levers::Lever;
use engine_cli::control::{By, Operator};
use engine_cli::testing::{Client, PASSWORD, TestApp};
use engine_core::compartments::{Compartment, State};
use engine_core::control::Mode;

/// The cms example with the two-person rule on.
fn site() -> PathBuf {
    let from = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/cms-site");
    let dir = std::env::temp_dir().join(format!("hammerwright-control-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    copy(&from, &dir);
    let _ = std::fs::remove_dir_all(dir.join("public"));
    let _ = std::fs::remove_dir_all(dir.join("data"));
    let mut toml = std::fs::read_to_string(dir.join("site.toml")).unwrap();
    toml.push_str("\n[control]\ntwo_person = true\n");
    std::fs::write(dir.join("site.toml"), toml).unwrap();
    dir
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

/// Whose passkey answers the control room's door.
enum Key<'a> {
    /// The software passkey of an account `create_user` made.
    Of(&'a str),
    /// A passkey no account has.
    Stranger,
}

/// The control room's own passkey challenge for `purpose` (`control`
/// with the sign-in form's token, `confirm` with the panel's).
async fn options(b: &Client, csrf: &str, purpose: &str) -> serde_json::Value {
    let r = b
        .post("/admin/control/passkey/")
        .form(&[("_csrf", csrf), ("purpose", purpose)])
        .send()
        .await;
    r.assert_status(200);
    r.json()
}

/// Sign `b` in to the control room with a fresh passkey assertion.
async fn sign_in(b: &Client, key: Key<'_>) -> u16 {
    let page = b.get("/admin/control/login/").await;
    page.assert_status(200);
    let form = page.form_with("credential");
    let csrf = form.get("_csrf").unwrap_or_default().to_string();
    let opts = options(b, &csrf, "control").await;
    let answer = match key {
        Key::Of(email) => b.passkey_answer(email, &opts),
        Key::Stranger => b.stranger_passkey_answer(&opts),
    };
    let r = form
        .set("credential", &answer)
        .request()
        .no_redirects()
        .await;
    r.status().as_u16()
}

/// A lever re-check: `signer`'s passkey answering a fresh `confirm`
/// challenge asked by `b`'s operator session.
async fn reassert(b: &Client, signer: &str) -> String {
    let panel = b.get("/admin/control/").await;
    panel.assert_status(200);
    let csrf = panel
        .form_with("lever")
        .get("_csrf")
        .unwrap_or_default()
        .to_string();
    let opts = options(b, &csrf, "confirm").await;
    b.passkey_answer(signer, &opts)
}

/// Pull `lever` (form fields) from the panel, confirming with `confirm`.
async fn pull(
    b: &Client,
    fields: &[(&str, &str)],
    confirm: Option<&str>,
) -> engine_cli::testing::TestResponse {
    let panel = b.get("/admin/control/").await;
    panel.assert_status(200);
    let mut f = panel.form_with("lever").set(
        "go",
        if confirm.is_some() {
            "apply"
        } else {
            "preview"
        },
    );
    for (k, v) in fields {
        f = f.set(k, v);
    }
    if let Some(c) = confirm {
        f = f.set("confirm", c);
    }
    f.request().no_redirects().await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_control_room() {
    let dir = site();
    let Some(app) = TestApp::new(&dir).start().await else {
        let _ = std::fs::remove_dir_all(&dir);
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
    app.create_user("bob@example.org", &["super_admin"]).await;
    app.create_user("eve@example.org", &["editor"]).await;

    // --- Its own door: signed out, the panel sends you to its sign-in.
    let visitor = app.client();
    let r = visitor.get("/admin/control/").await;
    assert!(r.url().ends_with("/admin/control/login/"), "{}", r.url());
    assert!(r.header("cache-control").unwrap().contains("no-store"));
    assert_eq!(
        sign_in(&visitor, Key::Of("eve@example.org")).await,
        401,
        "not an operator"
    );
    assert_eq!(
        sign_in(&visitor, Key::Stranger).await,
        401,
        "a passkey no account has"
    );
    // A password is never taken at this door (administrators have none).
    let page = visitor.get("/admin/control/login/").await;
    let csrf = page
        .form_with("credential")
        .get("_csrf")
        .unwrap_or_default()
        .to_string();
    let r = visitor
        .post("/admin/control/login/")
        .form(&[
            ("_csrf", csrf.as_str()),
            ("email", "alice@example.org"),
            ("password", PASSWORD),
        ])
        .send()
        .await;
    r.assert_status(401);
    // Its own challenge only: an answer to the site's sign-in challenge,
    // or one already used, is refused.
    let site_login = visitor.get("/account/login/").await;
    let site_csrf = site_login
        .form_with("credential")
        .get("_csrf")
        .unwrap_or_default()
        .to_string();
    let site_opts: serde_json::Value = visitor
        .post("/account/passkey/options/")
        .form(&[("_csrf", site_csrf.as_str()), ("purpose", "login")])
        .send()
        .await
        .json();
    let answer = visitor.passkey_answer("alice@example.org", &site_opts);
    let r = visitor
        .post("/admin/control/login/")
        .form(&[("_csrf", csrf.as_str()), ("credential", answer.as_str())])
        .send()
        .await;
    r.assert_status(401);

    let a = app.client();
    assert_eq!(sign_in(&a, Key::Of("alice@example.org")).await, 303);
    let panel = a.get("/admin/control/").await;
    panel.assert_status(200);
    assert!(panel.header("cache-control").unwrap().contains("no-store"));
    assert!(panel.header("surrogate-key").is_none());
    panel
        .assert_contains("Compartments")
        .assert_contains("data-l=\"pages\"");
    panel.assert_selector("meter[data-m=db]");
    let json = a.get("/admin/control/readings.json").await;
    json.assert_status(200);
    let v: serde_json::Value = json.json();
    assert_eq!(v["l"]["pages"], "up", "{v}");
    assert_eq!(v["r"]["mode"], "normal");
    a.get("/admin/control/readings.txt")
        .await
        .assert_status(200)
        .assert_contains("pages: up");
    // Its readings are refused to anyone signed out.
    visitor
        .get("/admin/control/readings.json")
        .await
        .assert_status(401);

    // --- A dangerous lever: previewed first, then re-checked.
    let r = pull(&a, &[("lever", "mode"), ("mode", "files-only")], None).await;
    r.assert_status(200).assert_contains("What it does");
    let r = pull(
        &a,
        &[("lever", "mode"), ("mode", "files-only")],
        Some("nope"),
    )
    .await;
    r.assert_status(403);
    assert_eq!(c.gate().mode(), Mode::Normal);
    // Neither a password nor a two-factor code confirms a lever; nor
    // another operator's passkey, nor an answer used once already.
    for wrong in [PASSWORD, "123456"] {
        let r = pull(
            &a,
            &[("lever", "mode"), ("mode", "files-only")],
            Some(wrong),
        )
        .await;
        r.assert_status(403);
    }
    let bobs = reassert(&a, "bob@example.org").await;
    let r = pull(
        &a,
        &[("lever", "mode"), ("mode", "files-only")],
        Some(&bobs),
    )
    .await;
    r.assert_status(403);
    assert_eq!(c.gate().mode(), Mode::Normal);
    let mine = reassert(&a, "alice@example.org").await;
    let r = pull(
        &a,
        &[("lever", "mode"), ("mode", "files-only")],
        Some(&mine),
    )
    .await;
    assert_eq!(r.status(), 303, "{}", r.text());
    assert_eq!(c.gate().mode(), Mode::FilesOnly);
    // Published files only: a published page is served, a request page
    // is not rendered, a post is refused; the control room still works.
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
    a.get("/admin/control/").await.assert_status(200);
    // Back to normal: a restoring lever needs no re-check.
    let r = pull(&a, &[("lever", "mode"), ("mode", "normal")], Some("")).await;
    assert_eq!(r.status(), 303);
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
    // The control room is not limited.
    a.get("/admin/control/").await.assert_status(200);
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
    // The control room is not checked.
    a.get("/admin/control/").await.assert_status(200);
    c.request(&by(&alice), &Lever::Challenge { on: false })
        .await
        .unwrap();

    // --- Switch off, the hold, bring back: an operator's switch-off is
    // never undone automatically.
    let r = pull(
        &a,
        &[("lever", "switch-off"), ("compartment", "search")],
        Some(&reassert(&a, "alice@example.org").await),
    )
    .await;
    assert_eq!(r.status(), 303);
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
    let r = pull(
        &a,
        &[("lever", "bring-back"), ("compartment", "search")],
        Some(""),
    )
    .await;
    assert_eq!(r.status(), 303);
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

    // --- Break-glass: a link signs in once; its code re-checks.
    let key = HostKey::load(app.site()).unwrap();
    let (token, code, _) = key.break_glass(5);
    let g = app.client();
    let page = g
        .get(&format!("/admin/control/break-glass/?token={token}"))
        .await;
    page.assert_status(200);
    let r = page.form_with("token").request().no_redirects().await;
    assert_eq!(r.status(), 303, "{}", r.text());
    g.get("/admin/control/").await.assert_status(200);
    // Once only.
    let page = app
        .client()
        .get(&format!("/admin/control/break-glass/?token={token}"))
        .await;
    page.form_with("token")
        .request()
        .no_redirects()
        .await
        .assert_status(403);
    let r = pull(&g, &[("lever", "shed"), ("level", "1")], Some("00000000")).await;
    r.assert_status(403);
    let r = pull(&g, &[("lever", "shed"), ("level", "1")], Some(&code)).await;
    assert_eq!(r.status(), 303);
    assert_eq!(app.compartments().pressure().floor, 1);
    c.request(&by(&alice), &Lever::Shed { level: 0 })
        .await
        .unwrap();
    assert!(c.break_glass_reading().used >= 1);

    // --- Two people for revoke-all.
    let msg = c.request(&by(&alice), &Lever::RevokeAll).await.unwrap();
    assert!(msg.contains("second operator"), "{msg}");
    let id = c.approvals()[0].id.clone();
    assert!(
        c.approve(&by(&alice), &id).await.is_err(),
        "not the one who asked"
    );
    let b = app.client();
    assert_eq!(sign_in(&b, Key::Of("bob@example.org")).await, 303);
    let panel = b.get("/admin/control/").await;
    panel.assert_contains("Waiting for a second operator");
    let confirm = reassert(&b, "bob@example.org").await;
    let r = panel
        .form_with("id")
        .set("confirm", &confirm)
        .request()
        .no_redirects()
        .await;
    assert_eq!(r.status(), 303);
    assert!(c.approvals().is_empty());
    // Alice's control room session ended (Bob's was kept).
    let r = a.get("/admin/control/").await;
    assert!(r.url().ends_with("/login/"), "{}", r.url());
    b.get("/admin/control/").await.assert_status(200);

    // --- The flight recorder: every lever is in the audit log.
    let n = engine_db::testing::query_i64(
        app.db(),
        "SELECT count(*) FROM engine_audit WHERE source = 'control' AND actor_kind = 'operator'",
    )
    .await
    .unwrap();
    assert!(n >= 20, "{n} control entries");
    let bg = engine_db::testing::query_i64(
        app.db(),
        "SELECT count(*) FROM engine_audit WHERE action = 'break_glass_sign_in'",
    )
    .await
    .unwrap();
    assert_eq!(bg, 1);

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
            break_glass: None,
        },
        session: None,
        request_id: None,
    }
}
