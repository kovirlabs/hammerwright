//! Acceptance test for roadmap v0.3: two editors saving the same item get
//! a conflict, not an overwrite. Runs the real `engine` binary
//! (`engine migrate`, `content seed`, `build`, `user create`, `serve`)
//! against a throwaway database and drives the admin over HTTP with
//! separate cookie jars, like two browsers. Also covers sign-in, cookies,
//! CSRF, per-field rights, revisions, rate limits, password reset, TOTP,
//! `request` mode and paginated lists.
//!
//! Needs the `cms` features (`--all-features`) and ENGINE_TEST_DATABASE_URL;
//! skipped otherwise.

#![cfg(all(feature = "admin", feature = "roles", feature = "publish"))]

mod common;

use std::net::TcpStream;
use std::path::Path;
use std::process::{Command, Stdio};

use common::*;
use engine_db::testing::TestDb;

const ADMIN_PW: &str = "admin password, long enough";
const ED_PW: &str = "editor password, long enough";

#[tokio::test(flavor = "multi_thread")]
async fn two_editors_get_a_conflict_not_an_overwrite() {
    let Some(t) = TestDb::create("two_editors_get_a_conflict").await else {
        return;
    };
    let url = t.url.clone();
    // The whole scenario blocks (processes, sockets).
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
    engine(db, &["content", "seed", "--site", s], None);
    engine(db, &["build", "--site", s], None);
    let out = engine(
        db,
        &[
            "user",
            "create",
            "--site",
            s,
            "--email",
            "admin@example.org",
            "--name",
            "Admin",
            "--password-stdin",
        ],
        Some(&format!("{ADMIN_PW}\n")),
    );
    assert!(
        out.contains("roles: super_admin"),
        "first account is the super-admin: {out}"
    );
    for who in ["ed1", "ed2"] {
        engine(
            db,
            &[
                "user",
                "create",
                "--site",
                s,
                "--email",
                &format!("{who}@example.org"),
                "--role",
                "editor",
                "--password-stdin",
            ],
            Some(&format!("{ED_PW}\n")),
        );
    }
    // No password given: an unusable one and a link to choose one.
    let out = engine(
        db,
        &[
            "user",
            "create",
            "--site",
            s,
            "--email",
            "later@example.org",
        ],
        None,
    );
    assert!(out.contains("/account/setup/?token="), "{out}");

    passwords_on(db, Path::new(s));
    let port = free_port();
    served(port, db, Path::new(s));
    let log = dir.path().join("serve.log");
    let logf = std::fs::File::create(&log).unwrap();
    let mut c = Command::new(ENGINE);
    databases(&mut c, db);
    let child = c
        .args(["serve", "--site", s, "--port", &port.to_string()])
        .env("ENGINE_DATABASE_MAX_CONNECTIONS", "4")
        .env("ENGINE_SECRET_KEY", SITE_KEY)
        .env("ENGINE_PUBLIC_URL", format!("http://localhost:{port}"))
        .stdout(Stdio::from(logf.try_clone().unwrap()))
        .stderr(Stdio::from(logf))
        .spawn()
        .unwrap();
    let server = Server { child, log };
    wait_for("engine serve", || {
        TcpStream::connect(("127.0.0.1", port)).is_ok()
    });
    // It listens before its database is connected (503 until then); with
    // another test's server starting at the same time that takes longer.
    wait_for("engine serve's database", || {
        Browser::new(port).get("/account/login/").status == 200
    });
    let public = site.join("public");

    // --- Signed out: no admin, no account page --------------------------
    let mut anon = Browser::new(port);
    let r = anon.get("/admin/");
    assert_eq!(r.status, 303);
    assert_eq!(r.location(), "/account/login/?next=/admin/");
    let r = anon.get("/admin/content/article/");
    assert_eq!(r.status, 303, "every admin page needs a session");
    let r = anon.post("/admin/content/article/new/", &[("title", "x")]);
    assert!(r.status == 303 || r.status == 403, "{}", r.status);
    let r = anon.get("/account/");
    assert_eq!(r.status, 303, "requires = auth");
    assert!(r.location().starts_with("/account/login/?next=/account/"));
    assert!(
        !public.join("account/index.html").exists(),
        "request routes are never written"
    );
    // Published pages are files; anonymous visitors get them as files.
    let r = anon.get("/articles/");
    assert_eq!(r.status, 200);
    assert_eq!(r.header("cache-control"), Some("no-cache"));

    // --- Sign-in, cookie flags --------------------------------------------
    let mut admin = Browser::new(port);
    let r = admin.sign_in("admin@example.org");
    assert_eq!(r.status, 303, "{}", r.body);
    assert_eq!(r.location(), "/admin/");
    let session_cookie = admin
        .set_cookies
        .iter()
        .find(|c| c.starts_with("__Host-hammerwright_session="))
        .expect("session cookie")
        .clone();
    for flag in ["HttpOnly", "Secure", "SameSite=Lax", "Path=/"] {
        assert!(
            session_cookie.contains(flag),
            "{flag} missing: {session_cookie}"
        );
    }
    assert!(!session_cookie.contains("Domain="), "{session_cookie}");
    let r = admin.get("/admin/");
    assert_eq!(r.status, 200);
    assert!(r.body.contains("Signed in as Admin"), "{}", r.body);
    for h in ["content-security-policy", "x-frame-options"] {
        assert!(r.header(h).is_some(), "{h}");
    }
    // Admin pages are never stored, by shared caches above all.
    assert_eq!(
        r.header("cache-control"),
        Some("private, no-store, no-transform")
    );
    assert!(
        r.body.contains("/_engine/ui/htmx-2.0.11.min.js"),
        "htmx is served locally"
    );
    let htmx = admin.get("/_engine/ui/htmx-2.0.11.min.js");
    assert_eq!(htmx.status, 200);
    assert!(htmx.body.contains("htmx"));

    // Signed in, a published page is rendered for the request (personal).
    let r = admin.get("/articles/");
    assert_eq!(r.status, 200);
    assert_eq!(
        r.header("cache-control"),
        Some("private, no-store, no-transform")
    );
    let r = admin.get("/account/");
    assert_eq!(r.status, 200);
    assert!(r.body.contains("admin@example.org"), "{}", r.body);

    // Content work is an editor's: privileged roles have none (R14).
    let r = admin.get("/admin/content/article/");
    assert_eq!(r.status, 403, "the super-admin edits no content");
    let acsrf = hidden(&admin.get("/admin/profile/").body, "_csrf");
    let mut ed1 = Browser::new(port);
    assert_eq!(ed1.login("ed1@example.org", ED_PW).status, 303);

    // --- CSRF ---------------------------------------------------------------
    let r = ed1.post(
        "/admin/content/article/new/",
        &[("title", "No token"), ("body", "x")],
    );
    assert_eq!(r.status, 403, "a POST without a CSRF token is refused");
    let page = ed1.get("/admin/content/article/new/");
    let csrf = hidden(&page.body, "_csrf");
    let r = ed1.post(
        "/admin/content/article/new/",
        &[
            ("_csrf", "forged-token-forged-token-forged-token-xxx"),
            ("title", "Bad token"),
            ("body", "x"),
        ],
    );
    assert_eq!(r.status, 403);
    let r = ed1.post_with(
        "/admin/content/article/new/",
        &[("_csrf", &csrf), ("title", "Cross site"), ("body", "x")],
        &[("Origin", "https://evil.example")],
    );
    assert_eq!(r.status, 403, "cross-origin POST");

    // --- Create through the admin; the page is published -----------------
    let r = ed1.post(
        "/admin/content/article/new/",
        &[
            ("_csrf", &csrf),
            ("title", "Made in the admin"),
            ("summary", "Written in a browser."),
            ("body", "First *draft* of the text."),
            ("author", ""),
            ("topics", "Admin, Testing"),
            ("_status", "published"),
            ("_action", "save"),
        ],
    );
    assert_eq!(r.status, 303, "{}", r.body);
    let edit = r.location().split('?').next().unwrap().to_string();
    assert!(edit.starts_with("/admin/content/article/"), "{edit}");
    let page_file = public.join("articles/made-in-the-admin/index.html");
    wait_for("the new article's page", || {
        read(&page_file).contains("Made in the admin")
    });
    assert!(read(&page_file).contains("<em>draft</em>"));

    // Edit it: the change waits as a staged draft until it is published,
    // and the published page is then rewritten (D053).
    let live_title = |t: &str| {
        db_i64(
            db,
            &format!("SELECT count(*) FROM content_article WHERE title = '{t}'"),
        )
    };
    let publish_staged = |b: &mut Browser| {
        let page = b.get(&edit);
        assert!(
            page.body.contains("You are editing the staged draft"),
            "{}",
            page.body
        );
        let (csrf, version) = (hidden(&page.body, "_csrf"), hidden(&page.body, "_version"));
        let r = b.post(
            &format!("{edit}staged/"),
            &[
                ("_csrf", &csrf),
                ("_version", &version),
                ("_action", "publish"),
            ],
        );
        assert_eq!(r.status, 303, "{}", r.body);
    };
    let form = ed1.get(&edit);
    assert_eq!(form.status, 200);
    let v1 = hidden(&form.body, "_version");
    let r = ed1.post(
        &edit,
        &[
            ("_csrf", &csrf),
            ("_version", &v1),
            ("title", "Made in the admin, edited"),
            ("body", "Second text."),
        ],
    );
    assert_eq!(r.status, 303, "{}", r.body);
    assert_eq!(live_title("Made in the admin"), 1, "the live page stays");
    assert!(
        ed1.get("/admin/content/article/?q=Made+in+the+admin")
            .body
            .contains("with staged changes")
    );
    let form = ed1.get(&edit);
    assert!(form.body.contains("value=\"Made in the admin, edited\""));
    publish_staged(&mut ed1);
    wait_for("the rewritten page", || {
        read(&page_file).contains("Made in the admin, edited")
    });

    // --- The acceptance test: two editors, one item -----------------------
    let mut ed2 = Browser::new(port);
    assert_eq!(ed2.login("ed2@example.org", ED_PW).status, 303);
    let f1 = ed1.get(&edit);
    let f2 = ed2.get(&edit);
    let (c1, c2) = (hidden(&f1.body, "_csrf"), hidden(&f2.body, "_csrf"));
    let (v_ed1, v_ed2) = (hidden(&f1.body, "_version"), hidden(&f2.body, "_version"));
    assert_eq!(v_ed1, v_ed2, "both start from the same version");

    let r = ed1.post(
        &edit,
        &[
            ("_csrf", &c1),
            ("_version", &v_ed1),
            ("title", "Title by editor one"),
            ("body", "Body by editor one."),
            ("_action", "save_publish"),
        ],
    );
    assert_eq!(r.status, 303, "first save wins: {}", r.body);

    let r = ed2.post(
        &edit,
        &[
            ("_csrf", &c2),
            ("_version", &v_ed2),
            ("title", "Title by editor two"),
            ("body", "Body by editor two."),
        ],
    );
    assert_eq!(r.status, 409, "second save is a conflict, not an overwrite");
    let html = &r.body;
    assert!(html.contains("Your changes were not saved"), "{html}");
    assert!(html.contains("ed1@example.org"), "says who saved: {html}");
    assert!(
        html.contains("Title by editor one"),
        "shows the current version: {html}"
    );
    assert!(
        html.contains("value=\"Title by editor two\""),
        "keeps editor two's changes in the form: {html}"
    );
    assert!(html.contains("Body by editor two."), "{html}");
    assert!(html.contains("Save my version"), "{html}");
    let v_now = hidden(html, "_version");
    assert_ne!(v_now, v_ed2, "the form now carries the current version");
    // Nothing was overwritten.
    wait_for("editor one's title on the site", || {
        read(&page_file).contains("Title by editor one")
    });
    let current = ed2.get(&edit);
    assert!(current.body.contains("value=\"Title by editor one\""));

    // Editor two decides to replace it, knowingly.
    let r = ed2.post(
        &edit,
        &[
            ("_csrf", &c2),
            ("_version", &v_now),
            ("title", "Title by editor two"),
            ("body", "Body by editor two."),
            ("_action", "save_publish"),
        ],
    );
    assert_eq!(r.status, 303, "{}", r.body);
    wait_for("editor two's title on the site", || {
        read(&page_file).contains("Title by editor two")
    });
    // Replaying the old form again is still a conflict.
    let r = ed1.post(
        &edit,
        &[("_csrf", &c1), ("_version", &v_ed1), ("title", "Stale")],
    );
    assert_eq!(r.status, 409);

    // A delete from a stale page is refused too.
    let r = ed1.post(
        &format!("{edit}delete/"),
        &[("_csrf", &c1), ("_version", &v_ed1)],
    );
    assert_eq!(r.status, 409);

    // --- Revisions: view and restore --------------------------------------
    let hist = ed1.get(&format!("{edit}revisions/"));
    assert_eq!(hist.status, 200);
    for who in ["ed1@example.org", "ed2@example.org"] {
        assert!(hist.body.contains(who), "{who} in history: {}", hist.body);
    }
    assert!(!hist.body.contains("admin@example.org"), "{}", hist.body);
    let rev = ed1.get(&format!("{edit}revisions/3/"));
    assert_eq!(rev.status, 200);
    assert!(rev.body.contains("Title by editor one"), "{}", rev.body);
    let cur_v = hidden(&rev.body, "_version");
    let r = ed1.post(
        &format!("{edit}revisions/3/restore/"),
        &[("_csrf", &csrf), ("_version", &cur_v)],
    );
    assert_eq!(r.status, 303, "{}", r.body);
    assert_eq!(
        live_title("Title by editor two"),
        1,
        "a restore over a live page is staged"
    );
    publish_staged(&mut ed1);
    wait_for("the restored title", || {
        read(&page_file).contains("Title by editor one")
    });

    // --- Block trees as JSON (for the visual editor) ------------------------
    let api = edit.replacen("/admin/content/", "/admin/api/items/", 1);
    let r = ed1.get(&api);
    assert_eq!(r.status, 200, "{}", r.body);
    let doc: serde_json::Value = serde_json::from_str(&r.body).unwrap();
    let v = doc["version"].as_i64().unwrap();
    assert!(
        doc["block_fields"].to_string().contains("sections"),
        "{doc}"
    );
    let blocks = r#"[{"type": "quote", "text": "Saved from **JSON**", "cite": "Tester"}]"#;
    let put = |b: &mut Browser, version: i64, csrf: Option<&str>| {
        let mut h = vec![("Content-Type", "application/json")];
        if let Some(c) = csrf {
            h.push(("X-CSRF-Token", c));
        }
        b.request(
            "PUT",
            &format!("{api}blocks/sections/"),
            Some(format!(r#"{{"version": {version}, "blocks": {blocks}}}"#)),
            &h,
        )
    };
    assert_eq!(put(&mut ed1, v, None).status, 403, "no CSRF token, no save");
    assert_eq!(anon.get(&api).status, 401);
    let r = put(&mut ed1, v - 1, Some(&csrf));
    assert_eq!(r.status, 409, "a stale version is a conflict: {}", r.body);
    assert!(
        r.body.contains(&format!("\"current_version\":{v}")),
        "{}",
        r.body
    );
    let r = put(&mut ed1, v, Some(&csrf));
    assert_eq!(r.status, 200, "{}", r.body);
    assert!(r.body.contains("\"staged\":true"), "{}", r.body);
    let sections = |what: &str| {
        db_i64(
            db,
            &format!("SELECT count(*) FROM content_article WHERE sections::text LIKE '%{what}%'"),
        )
    };
    assert_eq!(sections("Saved from"), 0, "the live page stays");
    publish_staged(&mut ed1);
    wait_for("the block saved as JSON on the site", || {
        read(&page_file).contains("Saved from <strong>JSON</strong>")
    });

    // --- The visual editor's endpoints --------------------------------------
    #[cfg(feature = "visual-editor")]
    {
        let doc: serde_json::Value = serde_json::from_str(&ed1.get(&api).body).unwrap();
        let id0 = doc["fields"]["sections"][0]["id"]
            .as_str()
            .unwrap()
            .to_string();
        assert!(!id0.is_empty(), "saved blocks get stable ids: {doc}");
        let panel = &doc["block_types"]["panel"];
        assert_eq!(panel["fields"][2]["type"], "token", "{panel}");
        assert_eq!(panel["editor"]["icon"], "panel");
        // `text` takes its fields from the rich_text component's manifest.
        assert!(
            doc["block_types"]["text"]["fields"]
                .to_string()
                .contains("\"markdown\"")
        );
        let v = doc["version"].as_i64().unwrap();
        let send = |b: &mut Browser, method: &str, url: &str, body: &str, csrf: Option<&str>| {
            let mut h = vec![("Content-Type", "application/json")];
            if let Some(c) = csrf {
                h.push(("X-CSRF-Token", c));
            }
            b.request(method, url, Some(body.to_string()), &h)
        };
        let preview = format!("{api}preview/");
        let evil = format!(
            r#"{{"tab": "t1", "fields": {{"sections": [
                {{"type": "quote", "id": "{id0}", "text": "Kept"}},
                {{"type": "panel", "id": "p1", "title": "<img src=x onerror=alert(1)>",
                  "text": "**live** [x](javascript:alert(1))\\n\\n<script>alert(1)</script>",
                  "background": "primary", "padding": "lg"}}]}}}}"#
        );
        assert_eq!(
            send(&mut ed1, "POST", &preview, &evil, None).status,
            403,
            "no CSRF, no preview"
        );
        let r = send(&mut ed1, "POST", &preview, &evil, Some(&csrf));
        assert_eq!(r.status, 200, "{}", r.body);
        let out: serde_json::Value = serde_json::from_str(&r.body).unwrap();
        let html = out["html"].as_str().unwrap();
        assert!(html.contains("<!--hammerwright-block:p1-->"), "{html}");
        assert!(html.contains("<strong>live</strong>"), "{html}");
        assert!(html.contains("data-background=\"primary\""));
        assert!(!html.contains("<script>alert"), "sanitised like a save");
        assert!(!html.contains("href=\"javascript"), "sanitised like a save");
        assert!(!html.contains("<img src=x"), "text is escaped");
        // The frame shows it, framed by this origin only.
        let frame = ed1.get(out["frame"].as_str().unwrap());
        assert_eq!(frame.status, 200);
        assert!(frame.body.contains("<!--hammerwright-block:p1-->"));
        let csp = frame.header("content-security-policy").unwrap_or("");
        assert!(
            csp.contains("frame-ancestors 'self'") && csp.contains("form-action 'none'"),
            "{csp}"
        );
        assert_eq!(frame.header("x-frame-options"), Some("SAMEORIGIN"));
        assert_eq!(
            frame.header("cache-control"),
            Some("private, no-store, no-transform")
        );
        // Another tab (or user) does not see this draft.
        let other = ed1.get(&format!("{}2", out["frame"].as_str().unwrap()));
        assert!(!other.body.contains("hammerwright-block:p1"));
        assert_eq!(anon.get(out["frame"].as_str().unwrap()).status, 303);
        // Refused exactly like a save: a colour that is not a token, a
        // field the block does not have, a bad id.
        for (bad, why) in [
            (
                r##"{"type": "panel", "text": "x", "background": "#ff0000"}"##,
                "design tokens",
            ),
            (
                r#"{"type": "panel", "text": "x", "style": "color:red"}"#,
                "no field `style`",
            ),
            (
                r#"{"type": "quote", "text": "x", "id": "a-->b"}"#,
                "`id` must be",
            ),
        ] {
            let body = format!(r#"{{"tab": "t1", "fields": {{"sections": [{bad}]}}}}"#);
            let r = send(&mut ed1, "POST", &preview, &body, Some(&csrf));
            assert_eq!(r.status, 422, "{bad}: {}", r.body);
            assert!(r.body.contains(why), "{}", r.body);
        }
        let r = send(
            &mut ed1,
            "POST",
            &preview,
            r#"{"tab": "t1", "fields": {"title": "x"}}"#,
            Some(&csrf),
        );
        assert_eq!(r.status, 404, "only block fields: {}", r.body);
        // Nothing was saved by previews.
        let now: serde_json::Value = serde_json::from_str(&ed1.get(&api).body).unwrap();
        assert_eq!(now["version"].as_i64(), Some(v));
        assert!(!read(&page_file).contains("hammerwright-block"));
        // Saving all block fields at once, with the version check.
        let save = format!("{api}blocks/");
        let body = |version: i64, status: &str| {
            format!(
                r#"{{"version": {version}, "status": {status}, "fields": {{"sections": [
                    {{"type": "panel", "id": "p1", "text": "Saved by the **editor**", "background": "surface"}},
                    {{"type": "quote", "id": "{id0}", "text": "Second now"}}]}}}}"#
            )
        };
        let r = send(&mut ed1, "PUT", &save, &body(v - 1, "null"), Some(&csrf));
        assert_eq!(r.status, 409, "{}", r.body);
        assert!(
            r.body.contains(&format!("\"current_version\":{v}")),
            "{}",
            r.body
        );
        let r = send(&mut ed1, "PUT", &save, &body(v, "null"), Some(&csrf));
        assert_eq!(r.status, 200, "{}", r.body);
        let saved: serde_json::Value = serde_json::from_str(&r.body).unwrap();
        assert_eq!(
            saved["fields"]["sections"][0]["id"], "p1",
            "ids kept: {saved}"
        );
        assert_eq!(saved["fields"]["sections"][1]["id"], id0.as_str());
        assert_eq!(saved["staged"], true, "{saved}");
        assert_eq!(sections("Second now"), 0, "the live page stays");
        // The editor loads the staged draft, and publishes when asked.
        let doc: serde_json::Value = serde_json::from_str(&ed1.get(&api).body).unwrap();
        assert_eq!(doc["staged"], true);
        assert_eq!(doc["version"], saved["version"]);
        assert_eq!(doc["fields"]["sections"][0]["id"], "p1");
        let now = doc["version"].as_i64().unwrap();
        let r = send(
            &mut ed1,
            "PUT",
            &save,
            &body(now, "\"published\""),
            Some(&csrf),
        );
        assert_eq!(r.status, 200, "{}", r.body);
        assert!(r.body.contains("\"staged\":false"), "{}", r.body);
        wait_for("the editor's blocks on the site, in the new order", || {
            let p = read(&page_file);
            matches!((p.find("Saved by the <strong>editor</strong>"), p.find("Second now")), (Some(a), Some(b)) if a < b)
                && p.contains("data-background=\"surface\"")
                && p.contains("/_engine/components/tokens-")
                && !p.contains("hammerwright-block")
        });
        // The editor page itself.
        let page = ed1.get(&api.replacen("/admin/api/items/", "/admin/editor/", 1));
        assert_eq!(page.status, 200);
        assert!(
            page.body.contains("id=\"hammerwright-editor\"") && page.body.contains(".mjs"),
            "{}",
            page.body
        );
        let csp = page.header("content-security-policy").unwrap_or("");
        assert!(
            csp.contains("script-src 'self';") && csp.contains("frame-ancestors 'none'"),
            "{csp}"
        );
    }

    // --- Roles and per-field access ----------------------------------------
    let r = admin.post(
        "/admin/roles/new/",
        &[
            ("_csrf", &acsrf),
            ("name", "article_writer"),
            ("label", "Article writer"),
            ("own.article", "true"),
            ("t.article.view", "true"),
            ("t.article.edit", "true"),
            ("t.article.create", "true"),
            ("f.article.author", "read"),
            ("f.article.sections", "none"),
        ],
    );
    assert_eq!(r.status, 303, "{}", r.body);
    let r = admin.post(
        "/admin/users/new/",
        &[
            ("_csrf", &acsrf),
            ("email", "cont@example.org"),
            ("name", "Cont"),
            ("password", ED_PW),
            ("roles", "article_writer"),
        ],
    );
    assert_eq!(r.status, 303, "{}", r.body);
    let mut cont = Browser::new(port);
    assert_eq!(cont.login("cont@example.org", ED_PW).status, 303);
    let f = cont.get(&edit);
    assert_eq!(f.status, 200);
    let cc = hidden(&f.body, "_csrf");
    let cv = hidden(&f.body, "_version");
    assert!(
        !f.body.contains("name=\"author\""),
        "author is read-only: no input name"
    );
    assert!(f.body.contains("id=\"f-author\""), "but it is shown");
    assert!(
        !f.body.contains("f-sections"),
        "sections are hidden entirely"
    );
    assert!(!f.body.contains("name=\"_status\""), "no publishing");
    for crafted in [
        vec![("title", "Sneaky"), ("author", "1")],
        vec![
            ("title", "Sneaky"),
            ("sections.0.type", "quote"),
            ("sections.0.text", "x"),
        ],
        vec![("title", "Sneaky"), ("_status", "draft")],
    ] {
        let mut form = vec![("_csrf", cc.as_str()), ("_version", cv.as_str())];
        form.extend(crafted.iter().copied());
        let r = cont.post(&edit, &form);
        assert_eq!(
            r.status, 403,
            "crafted POST {crafted:?} is refused: {}",
            r.body
        );
    }
    #[cfg(feature = "visual-editor")]
    {
        let r = cont.request(
            "POST",
            &format!(
                "{}preview/",
                edit.replacen("/admin/content/", "/admin/api/items/", 1)
            ),
            Some(r#"{"tab": "t1", "fields": {"sections": []}}"#.into()),
            &[("Content-Type", "application/json"), ("X-CSRF-Token", &cc)],
        );
        assert_eq!(r.status, 403, "a field the role may not write: {}", r.body);
        assert!(r.body.contains("field_forbidden"), "{}", r.body);
    }
    // Nothing changed.
    let check = ed1.get(&edit);
    assert!(!check.body.contains("Sneaky"));
    assert_eq!(hidden(&check.body, "_version"), cv);
    // Fields it may write work.
    let r = cont.post(
        &edit,
        &[
            ("_csrf", &cc),
            ("_version", &cv),
            ("title", "Contributor title"),
        ],
    );
    assert_eq!(r.status, 303, "{}", r.body);
    // Without the right to publish, the change only waits; asking to
    // publish it is refused.
    assert_eq!(live_title("Contributor title"), 0);
    let f = cont.get(&edit);
    assert!(!f.body.contains("save_publish") && !f.body.contains("value=\"unpublish\""));
    let cv = hidden(&f.body, "_version");
    for action in ["save_publish", "unpublish"] {
        let r = cont.post(
            &edit,
            &[
                ("_csrf", &cc),
                ("_version", &cv),
                ("title", "Contributor title"),
                ("_action", action),
            ],
        );
        assert_eq!(r.status, 403, "{action}: {}", r.body);
    }
    // Deleting says the staged draft goes too; unpublishing keeps it.
    let del = ed1.get(&format!("{edit}delete/"));
    assert!(
        del.body.contains("The draft staged over it is deleted too"),
        "{}",
        del.body
    );
    let f = ed1.get(&edit);
    assert!(f.body.contains("it becomes the item’s draft"), "{}", f.body);
    let r = ed1.post(
        &edit,
        &[
            ("_csrf", &csrf),
            ("_version", &hidden(&f.body, "_version")),
            ("_action", "unpublish"),
        ],
    );
    assert_eq!(r.status, 303, "{}", r.body);
    assert_eq!(live_title("Contributor title"), 1);
    assert_eq!(
        db_i64(
            db,
            "SELECT count(*) FROM content_article a WHERE title = 'Contributor title'
             AND status = 'draft' AND NOT EXISTS (SELECT FROM engine_staged_drafts d
                 WHERE d.item_type = 'article' AND d.item_id = a.id)"
        ),
        1,
        "the staged draft is the item's own now"
    );
    let f = ed1.get(&edit);
    let r = ed1.post(
        &edit,
        &[
            ("_csrf", &csrf),
            ("_version", &hidden(&f.body, "_version")),
            ("_status", "published"),
        ],
    );
    assert_eq!(r.status, 303, "{}", r.body);
    assert_eq!(cont.get("/admin/users/").status, 403);
    assert_eq!(cont.get("/admin/content/author/").status, 403);
    assert_eq!(cont.get("/admin/content/author/1/").status, 403);
    // Hidden fields stay hidden in the history too.
    let rev = cont.get(&format!("{edit}revisions/1/"));
    assert_eq!(rev.status, 200);
    assert!(!rev.body.contains("Sections"), "{}", rev.body);

    // --- Pagination of database lists ---------------------------------------
    for i in 0..3 {
        let r = ed1.post(
            "/admin/content/article/new/",
            &[
                ("_csrf", &csrf),
                ("title", &format!("Filler {i}")),
                ("body", "x"),
                ("_status", "published"),
            ],
        );
        assert_eq!(r.status, 303);
    }
    wait_for("a second list page", || {
        public.join("articles/page/2/index.html").is_file()
    });
    let r = anon.get("/articles/page/2/");
    assert_eq!(r.status, 200);
    assert!(r.body.contains("aria-label=\"Pagination\""), "{}", r.body);

    // --- Login rate limit -----------------------------------------------------
    let mut attacker = Browser::new(port);
    for _ in 0..5 {
        assert_eq!(
            attacker.login("ed1@example.org", "wrong password!!").status,
            401
        );
    }
    let r = attacker.login("ed1@example.org", ED_PW);
    assert_eq!(
        r.status, 429,
        "even the right password waits after 5 failures"
    );
    assert!(
        r.body.contains("emailed code"),
        "a held account steps up: {}",
        r.body
    );

    // --- Password reset -------------------------------------------------------
    let mut forgetful = Browser::new(port);
    let page = forgetful.get("/account/reset/");
    let c = hidden(&page.body, "_csrf");
    let r = forgetful.post(
        "/account/reset/",
        &[("_csrf", &c), ("email", "ed2@example.org")],
    );
    assert_eq!(r.status, 200);
    let same = forgetful.post(
        "/account/reset/",
        &[("_csrf", &c), ("email", "nobody@example.org")],
    );
    assert_eq!(same.body, r.body, "no account enumeration");
    let mut link = String::new();
    wait_for("the reset link in the log", || {
        link = server
            .log()
            .lines()
            .filter(|l| {
                l.contains("ed2@example.org") && l.contains("/account/reset/confirm/?token=")
            })
            .filter_map(|l| l.split_whitespace().last().map(str::to_string))
            .next_back()
            .unwrap_or_default();
        !link.is_empty()
    });
    let path = link
        .trim_start_matches(&format!("http://localhost:{port}"))
        .to_string();
    let page = forgetful.get(&path);
    assert_eq!(page.status, 200, "{}", page.body);
    let c = hidden(&page.body, "_csrf");
    let token = hidden(&page.body, "token");
    let r = forgetful.post(
        "/account/reset/confirm/",
        &[
            ("_csrf", &c),
            ("token", &token),
            ("password", "short"),
            ("password_again", "short"),
        ],
    );
    assert_eq!(r.status, 422, "policy");
    let new_pw = "a brand new passphrase";
    let r = forgetful.post(
        "/account/reset/confirm/",
        &[
            ("_csrf", &c),
            ("token", &token),
            ("password", new_pw),
            ("password_again", new_pw),
        ],
    );
    assert_eq!(r.status, 303, "{}", r.body);
    assert_eq!(forgetful.get(&path).status, 400, "the link works once");
    assert_eq!(
        ed2.get("/admin/").status,
        303,
        "a reset signs the account out everywhere"
    );
    assert_eq!(
        Browser::new(port).login("ed2@example.org", ED_PW).status,
        401
    );
    assert_eq!(
        Browser::new(port).login("ed2@example.org", new_pw).status,
        303
    );

    // --- Two-factor sign-in: never for administrators (D012) ----------------------
    let prof = admin.get("/admin/profile/");
    assert!(!prof.body.contains("name=\"secret\""), "{}", prof.body);
    assert!(
        !prof.body.contains("/admin/profile/password/"),
        "{}",
        prof.body
    );
    let secret = engine_auth::totp::new_secret();
    let code = engine_auth::totp::code_at(&secret, engine_auth::totp::current_step()).unwrap();
    let r = admin.post(
        "/admin/profile/totp/",
        &[("_csrf", &acsrf), ("secret", &secret), ("code", &code)],
    );
    assert_eq!(r.status, 403, "{}", r.body);
    // A passkey sign-in is a full session; administrators have no password
    // or TOTP step.
    let mut second = Browser::new(port);
    let r = second.sign_in("admin@example.org");
    assert_eq!(r.status, 303);
    assert_eq!(r.location(), "/admin/");
    assert_eq!(second.get("/admin/").status, 200);

    // --- Sign out ------------------------------------------------------------------
    let r = admin.post("/account/logout/", &[("_csrf", &acsrf)]);
    assert_eq!(r.status, 303);
    // The session, and the media page's note about an unfinished upload.
    for name in [
        "hammerwright_session=;",
        "hammerwright_upload=; Path=/admin/media/;",
    ] {
        assert!(
            admin
                .set_cookies
                .iter()
                .any(|c| c.contains(name) && c.contains("Max-Age=0")),
            "{name} in {:?}",
            admin.set_cookies
        );
    }
    assert_eq!(admin.get("/admin/").status, 303);

    drop(server);
}

/// One statement against the test database (setup and checks).
fn db_exec(db: &str, sql: &str) {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let mut c = engine_db::DbConfig::new(url_of(db, sql));
        c.max_connections = 1;
        let d = engine_db::Db::connect(&c).await.unwrap();
        engine_db::testing::exec_sql(&d, sql).await.unwrap();
        d.close().await;
    });
}

fn db_i64(db: &str, sql: &str) -> i64 {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let mut c = engine_db::DbConfig::new(url_of(db, sql));
        c.max_connections = 1;
        let d = engine_db::Db::connect(&c).await.unwrap();
        let n = engine_db::testing::query_i64(&d, sql).await.unwrap();
        d.close().await;
        n
    })
}

/// Spec v1.2, configurable approvals: a two-step workflow approved by two
/// different roles (a quorum of two at the first step), reassignment,
/// threaded comments, the overdue notice (once) and the publish at the
/// last step.
#[cfg(feature = "workflow")]
#[tokio::test(flavor = "multi_thread")]
async fn two_step_workflow_with_quorum_reassignment_and_overdue() {
    let Some(t) = TestDb::create("two_step_workflow").await else {
        return;
    };
    let url = t.url.clone();
    tokio::task::spawn_blocking(move || workflow_scenario(&url))
        .await
        .unwrap();
    t.cleanup().await;
}

/// The asset library (v0.1.2): the focal point crops the published page's
/// picture, expired rights are flagged (and withdrawn only when the site
/// asks for it), and the usage index follows edits and guards deletes.
#[cfg(feature = "media")]
#[tokio::test(flavor = "multi_thread")]
async fn media_rights_focal_point_and_usage() {
    let Some(t) = TestDb::create("media_rights_and_usage").await else {
        return;
    };
    let url = t.url.clone();
    tokio::task::spawn_blocking(move || media_scenario(&url))
        .await
        .unwrap();
    t.cleanup().await;
}

#[cfg(feature = "workflow")]
fn workflow_scenario(db: &str) {
    let dir = tempfile::tempdir().unwrap();
    let site = dir.path().join("site");
    copy_dir(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/cms-site"),
        &site,
    );
    let s = site.to_str().unwrap();
    engine(db, &["migrate", "--site", s], None);
    engine(db, &["content", "seed", "--site", s], None);
    engine(db, &["build", "--site", s], None);
    // A writer may write but not publish; legal reviews but never publishes.
    db_exec(
        db,
        r#"INSERT INTO engine_roles (name, label, is_admin, grants) VALUES
           ('writer', 'Writer', false, '{"types": {"*": {"view": true, "create": true, "edit": true}}}'),
           ('legal', 'Legal', false, '{"types": {"*": {"view": true, "edit": true}}}')"#,
    );
    engine(
        db,
        &[
            "user",
            "create",
            "--site",
            s,
            "--email",
            "admin@example.org",
            "--name",
            "Admin",
            "--password-stdin",
        ],
        Some(&format!("{ADMIN_PW}\n")),
    );
    for (who, role) in [
        ("w1", "writer"),
        ("l1", "legal"),
        ("l2", "legal"),
        ("ed1", "editor"),
        ("ed2", "editor"),
    ] {
        engine(
            db,
            &[
                "user",
                "create",
                "--site",
                s,
                "--email",
                &format!("{who}@example.org"),
                "--name",
                who,
                "--role",
                role,
                "--password-stdin",
            ],
            Some(&format!("{ED_PW}\n")),
        );
    }
    let uid = |who: &str| {
        db_i64(
            db,
            &format!("SELECT id FROM engine_users WHERE email = '{who}@example.org'"),
        )
    };
    passwords_on(db, Path::new(s));
    let (server, port) = serve(db, Path::new(s), &dir.path().join("serve.log"), &[]);
    let notices = |template: &str, who: &str| {
        server
            .log()
            .matches(&format!(
                "notify: `{template}` message for {who}@example.org"
            ))
            .count()
    };

    // --- The definition (admins only) -----------------------------------
    let mut admin = Browser::new(port);
    // The server answers before its database is connected.
    wait_for("the sign-in page", || {
        admin.get("/account/login/").status == 200
    });
    assert_eq!(admin.sign_in("admin@example.org").status, 303);
    let page = admin.get("/admin/workflows/");
    assert_eq!(page.status, 200, "{}", page.body);
    assert!(
        page.body.contains("Legal") && !page.body.contains("value=\"super_admin\""),
        "privileged roles are not offered"
    );
    let acsrf = hidden(&page.body, "_csrf");
    let def = |b: &mut Browser, role1: &str| {
        b.post(
            "/admin/workflows/",
            &[
                ("_csrf", &acsrf),
                ("action", "save"),
                ("type", "article"),
                ("section", ""),
                ("name", "Press review"),
                ("step_name_1", "Legal check"),
                ("step_role_1", role1),
                ("step_user_1", ""),
                ("step_quorum_1", "2"),
                ("step_due_1", "24"),
                ("step_name_2", "Editor sign-off"),
                ("step_role_2", "editor"),
                ("step_user_2", ""),
                ("step_quorum_2", "1"),
                ("step_due_2", "48"),
            ],
        )
    };
    assert_eq!(def(&mut admin, "admin").status, 303);
    assert_eq!(
        db_i64(db, "SELECT count(*) FROM engine_workflow_def"),
        0,
        "a privileged role is refused"
    );
    assert_eq!(def(&mut admin, "legal").status, 303);
    assert_eq!(db_i64(db, "SELECT count(*) FROM engine_workflow_step"), 2);
    // D052: a step's one user must hold a content role. An admin account
    // is refused with the user error; an editor's is accepted.
    let one = |b: &mut Browser, email: &str| {
        b.post(
            "/admin/workflows/",
            &[
                ("_csrf", &acsrf),
                ("action", "save"),
                ("type", "article"),
                ("section", "path:/one-user"),
                ("name", "One reviewer"),
                ("step_name_1", "Sign-off"),
                ("step_role_1", ""),
                ("step_user_1", email),
                ("step_quorum_1", "1"),
                ("step_due_1", "24"),
            ],
        )
    };
    let r = one(&mut admin, "admin@example.org");
    let refused = admin.get(r.location());
    assert!(
        refused
            .body
            .contains("No active account with a content role"),
        "{}",
        refused.body
    );
    assert_eq!(db_i64(db, "SELECT count(*) FROM engine_workflow_step"), 2);
    assert_eq!(one(&mut admin, "ed1@example.org").status, 303);
    assert_eq!(db_i64(db, "SELECT count(*) FROM engine_workflow_step"), 3);
    // A step saved before the rule that names an admin shows as needing a
    // new user (the rule's flag, not the form's).
    let boss = db_i64(
        db,
        "SELECT id FROM engine_users WHERE email = 'admin@example.org'",
    );
    db_exec(
        db,
        &format!("UPDATE engine_workflow_step SET user_id = {boss} WHERE user_id IS NOT NULL"),
    );
    let page = admin.get("/admin/workflows/");
    assert!(
        page.body.contains("Needs a new user") && page.body.contains("aria-invalid=\"true\""),
        "{}",
        page.body
    );
    let one_id = db_i64(
        db,
        "SELECT id FROM engine_workflow_def WHERE section = 'path:/one-user'",
    );
    assert_eq!(
        admin
            .post(
                "/admin/workflows/",
                &[
                    ("_csrf", &acsrf),
                    ("action", "delete"),
                    ("id", &one_id.to_string())
                ],
            )
            .status,
        303
    );
    assert_eq!(db_i64(db, "SELECT count(*) FROM engine_workflow_step"), 2);
    let mut w1 = Browser::new(port);
    assert_eq!(w1.login("w1@example.org", ED_PW).status, 303);
    assert_eq!(
        w1.get("/admin/workflows/").status,
        403,
        "not for editors' roles"
    );

    // --- Sent for review: step 1 goes to legal ----------------------------
    engine(
        db,
        &[
            "content",
            "create",
            "--site",
            s,
            "article",
            "--set",
            "title=Quarterly results",
            "--set",
            "body=Numbers.",
        ],
        None,
    );
    let id = db_i64(
        db,
        "SELECT id FROM content_article WHERE slug = 'quarterly-results'",
    );
    let edit_url = format!("/admin/content/article/{id}/");
    let review_url = format!("{edit_url}review/");
    let act = |b: &mut Browser, fields: &[(&str, &str)]| {
        let edit = b.get(&edit_url);
        assert_eq!(edit.status, 200, "{}", edit.body);
        let (csrf, version) = (hidden(&edit.body, "_csrf"), hidden(&edit.body, "_version"));
        let mut f: Vec<(&str, &str)> = vec![("_csrf", &csrf), ("_version", &version)];
        f.extend_from_slice(fields);
        b.post(&review_url, &f)
    };
    let edit = w1.get(&edit_url);
    assert!(
        edit.body.contains("Steps of “Press review”"),
        "{}",
        edit.body
    );
    let r = act(
        &mut w1,
        &[("action", "submit"), ("note", "Ready for review.")],
    );
    assert_eq!(r.status, 303, "{}", r.body);
    wait_for("legal to be told", || {
        notices("workflow_assigned", "l1") == 1 && notices("workflow_assigned", "l2") == 1
    });
    assert_eq!(
        notices("workflow_assigned", "ed1"),
        0,
        "editors wait for step 2"
    );
    assert_eq!(notices("workflow_review", "ed1"), 0, "no one-step notice");

    let mut ed1 = Browser::new(port);
    assert_eq!(ed1.login("ed1@example.org", ED_PW).status, 303);
    let r = act(&mut ed1, &[("action", "approve")]);
    assert_eq!(r.status, 403, "an editor does not act on the legal step");

    // --- Quorum: two different legal reviewers ----------------------------
    let mut l1 = Browser::new(port);
    assert_eq!(l1.login("l1@example.org", ED_PW).status, 303);
    let r = act(&mut l1, &[("action", "approve")]);
    assert_eq!(r.status, 303, "{}", r.body);
    assert!(
        r.location().contains("notice=step-approved"),
        "{}",
        r.location()
    );
    assert_eq!(
        db_i64(
            db,
            &format!("SELECT step::bigint FROM engine_workflow WHERE item_id = {id}")
        ),
        1,
        "one of two"
    );
    let again = l1.get(&edit_url);
    assert!(
        !again.body.contains("Approve this step"),
        "one approval per person"
    );

    // Reassigned to l2, who sees it as theirs.
    let r = act(
        &mut l1,
        &[("action", "reassign"), ("assignee", &uid("l2").to_string())],
    );
    assert_eq!(r.status, 303, "{}", r.body);
    assert_eq!(
        db_i64(
            db,
            &format!("SELECT assignee FROM engine_workflow WHERE item_id = {id}")
        ),
        uid("l2")
    );
    wait_for("the reassignment notice", || {
        notices("workflow_assigned", "l2") == 2
    });
    let r = act(
        &mut l1,
        &[
            ("action", "reassign"),
            ("assignee", &uid("ed1").to_string()),
        ],
    );
    assert_eq!(r.status, 400, "only the step's people can take it");
    let mut l2 = Browser::new(port);
    assert_eq!(l2.login("l2@example.org", ED_PW).status, 303);
    let queue = l2.get("/admin/review/");
    assert!(
        queue.body.contains("Assigned to me (1)") && queue.body.contains("Quarterly results"),
        "{}",
        queue.body
    );
    assert!(queue.body.contains("class=\"card\""), "cards");
    let r = act(&mut l2, &[("action", "approve")]);
    assert!(r.location().contains("notice=advanced"), "{}", r.location());
    assert_eq!(
        db_i64(
            db,
            &format!("SELECT step::bigint FROM engine_workflow WHERE item_id = {id}")
        ),
        2
    );
    assert_eq!(
        db_i64(db, "SELECT count(*) FROM engine_workflow_approval"),
        0,
        "cleared for the next step"
    );
    wait_for("the editors to be told", || {
        notices("workflow_assigned", "ed1") == 1 && notices("workflow_assigned", "ed2") == 1
    });

    // --- Edited after an approval: the steps start again ------------------
    // What legal approved is not what the editor would publish now.
    let state = || {
        db_i64(
            db,
            &format!(
                "SELECT step * 10 + (SELECT count(*) FROM engine_workflow_approval)
                 FROM engine_workflow WHERE item_id = {id}"
            ),
        )
    };
    let page = ed1.get(&edit_url).body;
    let (ecsrf, seen) = (hidden(&page, "_csrf"), hidden(&page, "_version"));
    let page = w1.get(&edit_url).body;
    let (csrf, version) = (hidden(&page, "_csrf"), hidden(&page, "_version"));
    let r = w1.post(
        &edit_url,
        &[
            ("_csrf", &csrf),
            ("_version", &version),
            ("title", "Quarterly results"),
            ("body", "Other numbers."),
        ],
    );
    assert_eq!(r.status, 303, "{}", r.body);
    assert_eq!(state(), 10, "at the first step, with no approvals");
    let r = ed1.post(
        &review_url,
        &[
            ("_csrf", &ecsrf),
            ("_version", &seen),
            ("action", "approve"),
        ],
    );
    assert_eq!(r.status, 409, "of the version before the edit: {}", r.body);
    let r = act(&mut ed1, &[("action", "approve")]);
    assert_eq!(r.status, 403, "it is legal's again: {}", r.body);
    // Also in the middle of a quorum, and by a way that is not the admin.
    let r = act(&mut l1, &[("action", "approve")]);
    assert!(r.location().contains("notice=step-approved"));
    engine(
        db,
        &[
            "content",
            "set",
            "--site",
            s,
            "article",
            "quarterly-results",
            "--set",
            "body=Final numbers.",
        ],
        None,
    );
    let r = act(&mut l2, &[("action", "approve")]);
    assert!(
        r.location().contains("notice=step-approved"),
        "l1's approval was of the text before: {}",
        r.location()
    );
    assert_eq!(state(), 11);
    let r = act(&mut l1, &[("action", "approve")]);
    assert!(r.location().contains("notice=advanced"), "{}", r.location());
    assert_eq!(state(), 20);

    // --- Comments, threaded and length-checked ----------------------------
    let r = act(
        &mut ed1,
        &[("action", "comment"), ("body", "Is the date right?")],
    );
    assert_eq!(r.status, 303, "{}", r.body);
    let first = db_i64(db, "SELECT max(id) FROM engine_workflow_comment");
    let r = act(
        &mut w1,
        &[
            ("action", "comment"),
            ("body", "Yes, checked."),
            ("parent", &first.to_string()),
        ],
    );
    assert_eq!(r.status, 303, "{}", r.body);
    let long = "x".repeat(4001);
    assert_eq!(
        act(&mut w1, &[("action", "comment"), ("body", &long)]).status,
        400
    );
    assert_eq!(
        db_i64(
            db,
            "SELECT count(*) FROM engine_workflow_comment WHERE parent_id IS NOT NULL"
        ),
        1
    );
    assert_eq!(
        db_i64(
            db,
            "SELECT count(*) FROM engine_workflow_log WHERE action = 'comment'"
        ),
        2
    );
    assert_eq!(
        db_i64(
            db,
            "SELECT count(*) FROM engine_audit WHERE source = 'workflow' AND note = 'comment'"
        ),
        2
    );
    let page = w1.get(&edit_url);
    assert!(page.body.contains("Is the date right?") && page.body.contains("Yes, checked."));

    // --- Overdue: the job tells the step's people once --------------------
    db_exec(
        db,
        &format!(
            "UPDATE engine_workflow SET due_at = now() - interval '1 hour' WHERE item_id = {id}"
        ),
    );
    for _ in 0..2 {
        db_exec(
            db,
            "INSERT INTO engine_jobs (kind, payload) VALUES ('engine.workflow.due', '{}')",
        );
    }
    wait_for("the overdue notices", || {
        notices("workflow_due", "ed1") == 1 && notices("workflow_due", "ed2") == 1
    });
    wait_for("both due jobs to run", || {
        db_i64(
            db,
            "SELECT count(*) FROM engine_jobs WHERE kind = 'engine.workflow.due' AND status = 'done'",
        ) >= 2
    });
    assert_eq!(notices("workflow_due", "ed1"), 1, "sent once");
    assert!(server.log().contains("\"overdue\":true"));
    let queue = ed1.get("/admin/review/");
    assert!(queue.body.contains("Overdue (1)"), "{}", queue.body);

    // --- The last step publishes (versioned save) --------------------------
    let r = act(&mut ed1, &[("action", "approve"), ("note", "")]);
    assert!(
        r.location().contains("notice=approved"),
        "{} {}",
        r.status,
        r.location()
    );
    wait_for("the article to be published", || {
        site.join("public/articles/quarterly-results/index.html")
            .is_file()
    });
    assert_eq!(db_i64(db, "SELECT count(*) FROM engine_workflow"), 0);
    assert_eq!(
        db_i64(
            db,
            "SELECT count(*) FROM engine_workflow_log WHERE action = 'approve-step'"
        ),
        5
    );
    wait_for("the writer to hear", || {
        notices("workflow_decision", "w1") == 1
    });
    drop(server);
}

#[cfg(feature = "media")]
fn media_scenario(db: &str) {
    let dir = tempfile::tempdir().unwrap();
    let site = dir.path().join("site");
    let example = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/cms-site");
    copy_dir(&example, &site);
    // The article shows its cover as a square.
    let tpl = site.join("templates/article.html");
    let text = read(&tpl);
    assert!(text.contains("media(page.cover)"), "{text}");
    std::fs::write(
        &tpl,
        text.replace("media(page.cover)", "media(page.cover, ratio=\"1:1\")"),
    )
    .unwrap();
    let s = site.to_str().unwrap();
    engine(db, &["migrate", "--site", s], None);
    for f in ["harbour-at-dusk.jpg", "forge-yard.jpg"] {
        let f = example.join("media-samples").join(f);
        let f = f.to_str().unwrap();
        engine(db, &["media", "add", "--site", s, f], None);
    }
    engine(db, &["build", "--site", s], None);
    let args = ["user", "create", "--site", s, "--email", "ed1@example.org"];
    let args = [&args[..], &["--role", "editor", "--password-stdin"]].concat();
    engine(db, &args, Some(&format!("{ED_PW}\n")));
    passwords_on(db, &site);
    let (server, port) = serve(db, &site, &dir.path().join("serve.log"), &[]);

    let mut ed = Browser::new(port);
    assert_eq!(ed.login("ed1@example.org", ED_PW).status, 303);
    let page = ed.get("/admin/media/1/");
    assert_eq!(page.status, 200, "{}", page.body);
    assert!(
        page.body.contains("No content item uses this file."),
        "{}",
        page.body
    );
    let csrf = hidden(&page.body, "_csrf");
    // Save what is given over the file's page; the other fields empty.
    let save = |ed: &mut Browser, id: i64, fields: &[(&str, &str)]| {
        let at = format!("/admin/media/{id}/");
        let v = hidden(&ed.get(&at).body, "_version");
        let form = [&[("_csrf", csrf.as_str()), ("_version", &v)], fields].concat();
        ed.post(&at, &form)
    };

    // Details: refused with what was typed kept, then saved.
    let r = save(&mut ed, 1, &[("title", "Dusk"), ("focal_x", "10")]);
    assert_eq!(r.status, 422, "one number is no point: {}", r.body);
    assert!(r.body.contains("value=\"Dusk\""), "{}", r.body);
    let r = save(&mut ed, 1, &[("rights_expires", "2027-02-30")]);
    assert_eq!(r.status, 422, "{}", r.body);
    let expired = [
        ("title", "Dusk"),
        ("credit", "A. Painter"),
        ("rights_expires", "2020-01-31"),
        ("focal_x", "10"),
        ("focal_y", "20"),
    ];
    let r = save(&mut ed, 1, &expired);
    assert_eq!(r.status, 303, "{}", r.body);
    let page = ed.get("/admin/media/1/").body;
    assert!(page.contains("Rights ended on 2020-01-31"), "{page}");
    assert!(page.contains("x=\"10%\" y=\"20%\""), "the mark: {page}");

    // Flagged in the library, under the filter and in the picker; the other
    // file isn't.
    for at in ["/admin/media/", "/admin/media/?filter=expiring"] {
        let list = ed.get(at).body;
        assert!(list.contains("Rights ended on 2020-01-31"), "{at}: {list}");
        assert_eq!(list.contains("forge-yard.jpg"), !at.contains("filter"));
    }
    let new = "/admin/content/article/new/";
    let form = ed.get(new).body;
    assert!(
        form.contains("#1 Dusk (Rights ended on 2020-01-31)"),
        "{form}"
    );

    // An article with the cover and, in its text, the other file.
    let other = "Text ![yard](/media/2/forge-yard.jpg) end.";
    let r = ed.post(
        new,
        &[
            ("_csrf", &csrf),
            ("title", "Uses both files"),
            ("body", other),
            ("cover", "1"),
            ("_status", "published"),
            ("_action", "save"),
        ],
    );
    assert_eq!(r.status, 303, "{}", r.body);
    let edit = r.location().split('?').next().unwrap().to_string();
    let file = site.join("public/articles/uses-both-files/index.html");
    // The copies' names hold a hash of what made them.
    let square = |html: &str| {
        html.split([' ', '"', ','])
            .find(|u| u.starts_with("/media/1/harbour-at-dusk-1x1-") && u.ends_with("-320.jpg"))
            .map(str::to_string)
    };
    wait_for("the page with its cropped cover", || {
        square(&read(&file)).is_some()
    });
    let first = square(&read(&file)).unwrap();
    let mut anon = Browser::new(port);
    assert_eq!(anon.get(&first).status, 200);
    for id in [1, 2] {
        let page = ed.get(&format!("/admin/media/{id}/")).body;
        assert!(page.contains(&format!("href=\"{edit}\"")), "#{id}: {page}");
        assert!(page.contains("Uses both files"), "#{id}: {page}");
    }

    // Deleting a file in use asks first.
    let v = hidden(&ed.get("/admin/media/2/").body, "_version");
    let del = [("_csrf", csrf.as_str()), ("_version", v.as_str())];
    let r = ed.post("/admin/media/2/delete/", &del);
    assert_eq!(r.status, 409, "{}", r.body);
    assert!(
        r.body.contains("Content still uses this file"),
        "{}",
        r.body
    );
    assert_eq!(anon.get("/media/2/forge-yard.jpg").status, 200);
    // An edit that drops the reference drops the use, and then it doesn't.
    let v_item = hidden(&ed.get(&edit).body, "_version");
    let r = ed.post(
        &edit,
        &[
            ("_csrf", &csrf),
            ("_version", &v_item),
            ("title", "Uses both files"),
            ("body", "No picture."),
            ("cover", "1"),
        ],
    );
    assert_eq!(r.status, 303, "{}", r.body);
    // Saved as a staged draft: the live page still shows the picture.
    let r = ed.post("/admin/media/2/delete/", &del);
    assert_eq!(r.status, 409, "in use on the live page: {}", r.body);
    let staged_action = |ed: &mut Browser, action: &str| {
        let v = hidden(&ed.get(&edit).body, "_version");
        let form = [
            ("_csrf", csrf.as_str()),
            ("_version", &v),
            ("_action", action),
        ];
        let r = ed.post(&format!("{edit}staged/"), &form);
        assert_eq!(r.status, 303, "{action}: {}", r.body);
    };
    staged_action(&mut ed, "publish");
    let page = ed.get("/admin/media/2/").body;
    assert!(page.contains("No content item uses this file."), "{page}");
    // A file only a staged draft names is in use too, until it is discarded.
    let v_item = hidden(&ed.get(&edit).body, "_version");
    let r = ed.post(
        &edit,
        &[
            ("_csrf", &csrf),
            ("_version", &v_item),
            ("title", "Uses both files"),
            ("body", other),
            ("cover", "1"),
        ],
    );
    assert_eq!(r.status, 303, "{}", r.body);
    let page = ed.get("/admin/media/2/").body;
    assert!(page.contains("staged, not live yet"), "{page}");
    let r = ed.post("/admin/media/2/delete/", &del);
    assert_eq!(r.status, 409, "in use by the staged draft: {}", r.body);
    staged_action(&mut ed, "discard");
    let page = ed.get("/admin/media/2/").body;
    assert!(page.contains("No content item uses this file."), "{page}");
    let r = ed.post("/admin/media/2/delete/", &del);
    assert_eq!(r.status, 303, "{}", r.body);
    assert_eq!(anon.get("/media/2/forge-yard.jpg").status, 404);

    // Expired, but by default still served.
    assert_eq!(anon.get("/media/1/harbour-at-dusk.jpg").status, 200);
    drop(server);

    // With the setting on, the file is withdrawn: 410, and off the page.
    let conf = site.join("site.toml");
    let text = read(&conf).replace("[media]\n", "[media]\nwithdraw_expired = true\n");
    std::fs::write(&conf, text).unwrap();
    let log = dir.path().join("serve2.log");
    let (server, port) = serve(db, &site, &log, &[]);
    let mut anon = Browser::new(port);
    wait_for("the withdrawal", || {
        anon.get("/media/1/harbour-at-dusk.jpg").status == 410
    });
    assert_eq!(anon.get(&first).status, 410);
    wait_for("the page without the picture", || {
        !read(&file).contains("/media/1/")
    });
    assert!(
        read(&log).contains("media: withdrew #1 harbour-at-dusk.jpg"),
        "{}",
        read(&log)
    );
    // A later date puts both back.
    let mut ed = Browser::new(port);
    assert_eq!(ed.login("ed1@example.org", ED_PW).status, 303);
    let page = ed.get("/admin/media/1/").body;
    assert!(page.contains("Withdrawn from the site"), "{page}");
    let csrf = hidden(&page, "_csrf");
    let v = hidden(&page, "_version");
    let form = [
        ("_csrf", csrf.as_str()),
        ("_version", v.as_str()),
        ("rights_expires", ""),
    ];
    assert_eq!(ed.post("/admin/media/1/", &form).status, 303);
    assert_eq!(anon.get("/media/1/harbour-at-dusk.jpg").status, 200);
    wait_for("the page with the picture again", || {
        square(&read(&file)).is_some_and(|url| url != first)
    });

    // Deleting the item takes its uses along.
    let v_item = hidden(&ed.get(&edit).body, "_version");
    let del = [("_csrf", csrf.as_str()), ("_version", v_item.as_str())];
    assert_eq!(ed.post(&format!("{edit}delete/"), &del).status, 303);
    let page = ed.get("/admin/media/1/").body;
    assert!(page.contains("No content item uses this file."), "{page}");
    drop(server);
}

/// Folders, search, bulk changes and renditions over HTTP, and who may.
#[cfg(feature = "media")]
#[tokio::test(flavor = "multi_thread")]
async fn media_folders_search_bulk_and_renditions() {
    let Some(t) = TestDb::create("media_folders_and_bulk").await else {
        return;
    };
    let url = t.url.clone();
    tokio::task::spawn_blocking(move || media_bulk_scenario(&url))
        .await
        .unwrap();
    t.cleanup().await;
}

#[cfg(feature = "media")]
fn media_bulk_scenario(db: &str) {
    let dir = tempfile::tempdir().unwrap();
    let site = dir.path().join("site");
    let example = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/cms-site");
    copy_dir(&example, &site);
    let s = site.to_str().unwrap();
    engine(db, &["migrate", "--site", s], None);
    for f in ["harbour-at-dusk.jpg", "forge-yard.jpg"] {
        let f = example.join("media-samples").join(f);
        let f = f.to_str().unwrap();
        engine(db, &["media", "add", "--site", s, f], None);
    }
    engine(db, &["build", "--site", s], None);
    for (email, role) in [("ed1@example.org", "editor"), ("boss@example.org", "admin")] {
        let args = ["user", "create", "--site", s, "--email", email];
        let args = [&args[..], &["--role", role, "--password-stdin"]].concat();
        engine(db, &args, Some(&format!("{ED_PW}\n")));
    }
    passwords_on(db, &site);
    let (server, port) = serve(db, &site, &dir.path().join("serve.log"), &[]);
    let mut ed = Browser::new(port);
    assert_eq!(ed.login("ed1@example.org", ED_PW).status, 303);
    let csrf = hidden(&ed.get("/admin/media/").body, "_csrf");
    let post = |ed: &mut Browser, at: &str, fields: &[(&str, &str)]| {
        ed.post(at, &[&[("_csrf", csrf.as_str())], fields].concat())
    };

    // A folder in a folder; a name twice is refused with what was typed.
    let folders = "/admin/media/folders/";
    assert_eq!(post(&mut ed, folders, &[("name", "Press")]).status, 303);
    let inner = [("name", "2027"), ("parent", "1")];
    assert_eq!(post(&mut ed, folders, &inner).status, 303);
    let r = post(&mut ed, folders, &[("name", "press")]);
    assert_eq!(r.status, 422, "{}", r.body);
    assert!(r.body.contains("value=\"press\""), "{}", r.body);
    let r = post(
        &mut ed,
        &format!("{folders}1/"),
        &[("name", "Press"), ("parent", "2")],
    );
    assert_eq!(r.status, 422, "into itself: {}", r.body);
    assert_eq!(ed.get(&format!("{folders}9/")).status, 404);

    // Everything that matches goes into the inner folder, unless the list
    // is not the one that was looked at.
    let page = ed.get("/admin/media/?q=harb&select=1").body;
    assert!(
        page.contains("harbour-at-dusk.jpg") && !page.contains("forge-yard.jpg"),
        "{page}"
    );
    let total = hidden(&page, "total");
    assert_eq!(total, "1");
    let bulk = "/admin/media/bulk/";
    let all = [
        ("scope", "all"),
        ("q", "harb"),
        ("action", "move"),
        ("to", "2"),
    ];
    let r = post(&mut ed, bulk, &[&all[..], &[("total", "2")]].concat());
    assert_eq!(r.status, 409, "{}", r.body);
    assert!(r.body.contains("the list changed"), "{}", r.body);
    let r = post(
        &mut ed,
        bulk,
        &[&all[..], &[("total", total.as_str())]].concat(),
    );
    assert_eq!(r.status, 303, "{}", r.body);
    assert_eq!(r.location(), "/admin/media/?q=harb&notice=changed&n=1&of=1");
    let page = ed.get(r.location()).body;
    assert!(page.contains("Changed 1 of 1 file."), "{page}");
    let outer = ed.get("/admin/media/?folder=1").body;
    assert!(
        outer.contains("harbour-at-dusk.jpg") && !outer.contains("forge-yard.jpg"),
        "{outer}"
    );
    assert!(
        ed.get("/admin/media/?folder=none")
            .body
            .contains("forge-yard.jpg")
    );
    assert!(
        ed.get("/admin/media/?folder=77")
            .body
            .contains("No file matches.")
    );
    let r = post(&mut ed, &format!("{folders}2/"), &[("action", "delete")]);
    assert_eq!(r.status, 422, "it has a file: {}", r.body);

    // The ticked files get a keyword and rights; a mistake changes nothing
    // and keeps the ticks.
    let ticked = [("id", "1"), ("id", "2")];
    let r = post(
        &mut ed,
        bulk,
        &[&ticked[..], &[("action", "tag"), ("tag", "Yard")]].concat(),
    );
    assert_eq!(r.status, 303, "{}", r.body);
    let wrong = [
        ("action", "rights"),
        ("ends", "on"),
        ("credit", "A. Painter"),
    ];
    let r = post(&mut ed, bulk, &[&ticked[..], &wrong].concat());
    assert_eq!(r.status, 422, "{}", r.body);
    assert!(
        r.body.contains("Give the day the rights end."),
        "{}",
        r.body
    );
    assert!(
        r.body.contains("value=\"1\" form=\"media-bulk\" checked"),
        "{}",
        r.body
    );
    let right = [&wrong[..], &[("end", "2020-01-31")]].concat();
    let r = post(&mut ed, bulk, &[&ticked[..], &right].concat());
    assert_eq!(r.status, 303, "{}", r.body);
    let page = ed
        .get("/admin/media/?tag=yard&rights=expired&until=2020-01-31")
        .body;
    assert!(
        page.contains("harbour-at-dusk.jpg") && page.contains("forge-yard.jpg"),
        "{page}"
    );
    assert!(
        ed.get("/admin/media/?until=2020-01-30")
            .body
            .contains("No file matches.")
    );
    assert_eq!(ed.get("/admin/media/?until=soon").status, 422);

    // A rendition is made when it is first asked for, and again after the
    // focal point moved.
    let card = "/admin/media/1/rendition/card/";
    assert!(
        ed.get("/admin/media/1/").body.contains(card),
        "not made yet"
    );
    let r = ed.get(card);
    assert_eq!(r.status, 303, "{}", r.body);
    let first = r.location().to_string();
    assert!(
        first.starts_with("/media/1/harbour-at-dusk-4x3-"),
        "{first}"
    );
    assert_eq!(Browser::new(port).get(&first).status, 200);
    let page = ed.get("/admin/media/1/").body;
    assert!(page.contains(&first) && !page.contains(card), "{page}");
    let v = hidden(&page, "_version");
    let form = [("_version", v.as_str()), ("focal_x", "5"), ("focal_y", "5")];
    assert_eq!(post(&mut ed, "/admin/media/1/", &form).status, 303);
    assert!(
        ed.get("/admin/media/1/").body.contains(card),
        "to be made again"
    );
    assert_ne!(ed.get(card).location(), first);
    assert_eq!(ed.get("/admin/media/1/rendition/poster/").status, 404);

    // Administrators hold no content rights (D039), here neither.
    let mut boss = Browser::new(port);
    assert_eq!(boss.sign_in("boss@example.org").status, 303);
    let csrf = hidden(&boss.get("/admin/").body, "_csrf");
    for at in [
        "/admin/media/?select=1",
        folders,
        "/admin/media/folders/1/",
        card,
    ] {
        assert_eq!(boss.get(at).status, 403, "{at}");
    }
    let form = [
        ("_csrf", csrf.as_str()),
        ("name", "Mine"),
        ("action", "tag"),
        ("tag", "x"),
        ("id", "1"),
    ];
    for at in [bulk, folders, "/admin/media/folders/1/"] {
        assert_eq!(boss.post(at, &form).status, 403, "{at}");
    }
    drop(server);
}
