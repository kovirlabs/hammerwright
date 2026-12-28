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
    let child = Command::new(ENGINE)
        .args(["serve", "--site", s, "--port", &port.to_string()])
        .env("ENGINE_DATABASE_URL", db)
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

    // Edit it: the published page is rewritten.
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
        let body = |version: i64| {
            format!(
                r#"{{"version": {version}, "fields": {{"sections": [
                    {{"type": "panel", "id": "p1", "text": "Saved by the **editor**", "background": "surface"}},
                    {{"type": "quote", "id": "{id0}", "text": "Second now"}}]}}}}"#
            )
        };
        let r = send(&mut ed1, "PUT", &save, &body(v - 1), Some(&csrf));
        assert_eq!(r.status, 409, "{}", r.body);
        assert!(
            r.body.contains(&format!("\"current_version\":{v}")),
            "{}",
            r.body
        );
        let r = send(&mut ed1, "PUT", &save, &body(v), Some(&csrf));
        assert_eq!(r.status, 200, "{}", r.body);
        let saved: serde_json::Value = serde_json::from_str(&r.body).unwrap();
        assert_eq!(
            saved["fields"]["sections"][0]["id"], "p1",
            "ids kept: {saved}"
        );
        assert_eq!(saved["fields"]["sections"][1]["id"], id0.as_str());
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
