//! The contrib set and SEO (DECISIONS.md, "Contrib set and SEO"), driven
//! in-process on the cms example with the test client on PostgreSQL:
//! feeds, the sitemap, social cards and JSON-LD kept in step with
//! publishing; the redirects manager (served from the published file,
//! loops and unsafe targets refused, a redirect when a slug changes, 410,
//! CSV); flash messages; list filters, bulk actions (one batch, per-item
//! audit, failures listed), editing in place; CSV export (formula-safe)
//! and import (dry run, errors per row); object-level permissions in the
//! admin, bulk actions and the API. Skipped without
//! ENGINE_TEST_DATABASE_URL.

#![cfg(all(feature = "testing", feature = "app"))]

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use engine_cli::testing::{Client, TestApp, TestResponse};

fn site() -> PathBuf {
    let from = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/cms-site");
    let dir = std::env::temp_dir().join(format!("hammerwright-contrib-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    copy(&from, &dir);
    let _ = std::fs::remove_dir_all(dir.join("public"));
    let mut toml = std::fs::read_to_string(dir.join("site.toml")).unwrap();
    // An RSS feed beside the example's Atom one.
    let at = toml
        .find("[[routes]]\npath = \"/authors/{slug}/\"")
        .unwrap();
    toml.insert_str(
        at,
        "[[routes]]\npath = \"/articles/rss.xml\"\ntitle = \"Articles (RSS)\"\n\n\
         [routes.feed]\ntype = \"article\"\nformat = \"rss\"\nlimit = 5\n\n",
    );
    std::fs::write(dir.join("site.toml"), toml).unwrap();
    dir
}

fn copy(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        let p = e.path();
        let name = e.file_name();
        if name == "public" || name == ".engine" {
            continue;
        }
        if p.is_dir() {
            copy(&p, &to.join(name));
        } else {
            std::fs::copy(&p, to.join(name)).unwrap();
        }
    }
}

fn csrf_of(page: &TestResponse) -> String {
    page.form_with("_csrf")
        .get("_csrf")
        .expect("a CSRF token")
        .to_string()
}

/// A multipart body of text fields (and a CSV file).
fn multipart(fields: &[(&str, &str)], file: Option<&str>) -> (Vec<u8>, String) {
    let b = "hwtestboundary41";
    let mut body = String::new();
    for (k, v) in fields {
        body.push_str(&format!(
            "--{b}\r\nContent-Disposition: form-data; name=\"{k}\"\r\n\r\n{v}\r\n"
        ));
    }
    if let Some(csv) = file {
        body.push_str(&format!(
            "--{b}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"x.csv\"\r\n\
             Content-Type: text/csv\r\n\r\n{csv}\r\n"
        ));
    }
    body.push_str(&format!("--{b}--\r\n"));
    (
        body.into_bytes(),
        format!("multipart/form-data; boundary={b}"),
    )
}

/// Ask until `f` says yes (the file server looks at the redirect file at
/// most once a second).
async fn eventually<F, Fut>(what: &str, mut f: F) -> TestResponse
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = (bool, TestResponse)>,
{
    let t0 = Instant::now();
    loop {
        let (ok, r) = f().await;
        if ok {
            return r;
        }
        assert!(
            t0.elapsed() < Duration::from_secs(5),
            "{what}: {} {}",
            r.status(),
            r.text()
        );
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
}

async fn redirect_of(visitor: &Client, path: &str) -> TestResponse {
    visitor.get(path).no_redirects().await
}

fn read(app: &TestApp, rel: &str) -> String {
    std::fs::read_to_string(app.site().join("public").join(rel)).unwrap_or_default()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn contrib_set_and_seo() {
    let dir = site();
    let Some(app) = TestApp::new(&dir).start().await else {
        let _ = std::fs::remove_dir_all(&dir);
        return;
    };
    let visitor = app.client();
    // Content work as an editor; redirects and who may work on an item as
    // an administrator, who has no content rights (R14).
    let editor = app.client();
    editor.login_as(&["editor"]).await;
    let admin = app.client();
    admin.login_as(&["admin"]).await;
    admin
        .get("/admin/content/article/")
        .await
        .assert_status(403);

    // ----- feeds, sitemap, cards, JSON-LD: kept in step with publishing --
    let one = app
        .factory("article")
        .set("title", "Forging a hook")
        .set("summary", "=HYPERLINK(\"http://evil.example\")")
        .set("body", "Heat it *orange*.")
        .create()
        .await;
    let slug = one["slug"].as_str().unwrap().to_string();
    let id = one["id"].as_i64().unwrap();
    let report = app.publish().await.expect("publishes");
    assert!(report.errors.is_empty(), "{report:?}");
    let atom = read(&app, "articles/feed.xml");
    assert!(atom.starts_with("<?xml"), "{atom}");
    assert!(atom.contains("<feed xmlns=\"http://www.w3.org/2005/Atom\">"));
    assert!(atom.contains("<title>Forging a hook</title>"), "{atom}");
    assert!(atom.contains(&format!("https://cms.example.org/articles/{slug}/")));
    // The Markdown body arrives escaped, as HTML text.
    assert!(atom.contains("&lt;em&gt;orange&lt;/em&gt;"), "{atom}");
    let rss = read(&app, "articles/rss.xml");
    assert!(rss.contains("<rss version=\"2.0\""), "{rss}");
    assert!(rss.contains("+0000</pubDate>"), "{rss}");
    let sitemap = read(&app, "sitemap.xml");
    assert!(
        sitemap.contains(&format!("https://cms.example.org/articles/{slug}/")),
        "{sitemap}"
    );
    assert!(
        !sitemap.contains("feed.xml"),
        "feeds are not pages: {sitemap}"
    );
    let page = visitor.get(&format!("/articles/{slug}/")).await;
    page.assert_status(200)
        .assert_contains("<meta property=\"og:title\" content=\"Forging a hook\">")
        .assert_contains(&format!(
            "<link rel=\"canonical\" href=\"https://cms.example.org/articles/{slug}/\">"
        ))
        .assert_contains("<script type=\"application/ld+json\">")
        .assert_contains("\"@type\":\"BlogPosting\"")
        .assert_contains("\"headline\":\"Forging a hook\"")
        .assert_contains("application/atom+xml")
        .assert_contains(&format!(
            "content=\"https://cms.example.org/_engine/cards/articles/{slug}.png\""
        ));
    let card = visitor
        .get(&format!("/_engine/cards/articles/{slug}.png"))
        .await;
    card.assert_status(200);
    assert!(card.body().starts_with(b"\x89PNG"), "a PNG");
    let home = visitor.get("/").await;
    home.assert_contains("\"@type\":\"WebSite\"");

    // A second article: the feed and sitemap follow, the first card stays.
    let card_before = std::fs::metadata(
        app.site()
            .join(format!("public/_engine/cards/articles/{slug}.png")),
    )
    .unwrap()
    .modified()
    .unwrap();
    let two = app
        .factory("article")
        .set("title", "Drawing out a taper")
        .set("body", "Long blows.")
        .create()
        .await;
    let slug2 = two["slug"].as_str().unwrap().to_string();
    app.publish().await.unwrap();
    assert!(read(&app, "articles/feed.xml").contains("Drawing out a taper"));
    assert!(read(&app, "sitemap.xml").contains(&format!("/articles/{slug2}/")));
    let card_after = std::fs::metadata(
        app.site()
            .join(format!("public/_engine/cards/articles/{slug}.png")),
    )
    .unwrap()
    .modified()
    .unwrap();
    assert_eq!(
        card_before, card_after,
        "an unchanged card is not drawn again"
    );

    // ----- a slug change: the old address redirects, in the same save ---
    let edit = editor.get(&format!("/admin/content/article/{id}/")).await;
    edit.assert_status(200);
    let saved = edit
        .form_with("_slug")
        .set("_slug", "forging-a-better-hook")
        .set("_action", "save_publish")
        .submit()
        .await;
    saved.assert_status(200);
    // The flash message: in the polite live region, once.
    saved.assert_contains("<div id=\"flash\" role=\"status\">");
    saved.assert_contains("Published. The site’s pages are rewritten in a moment.");
    let again = editor.get(&format!("/admin/content/article/{id}/")).await;
    again.assert_not_contains("pages are rewritten");
    app.publish().await.unwrap();
    let moved = eventually("the slug-change redirect", || async {
        let r = redirect_of(&visitor, &format!("/articles/{slug}/")).await;
        (r.status() == 301, r)
    })
    .await;
    assert_eq!(
        moved.header("location"),
        Some("/articles/forging-a-better-hook/")
    );
    assert!(read(&app, "sitemap.xml").contains("/articles/forging-a-better-hook/"));
    assert!(!read(&app, "sitemap.xml").contains(&format!("/articles/{slug}/")));

    // ----- the redirects manager ------------------------------------------
    let new = admin.get("/admin/redirects/new/").await;
    new.assert_status(200);
    let token = csrf_of(&new);
    let made = admin
        .post("/admin/redirects/new/")
        .form(&[
            ("_csrf", &token),
            ("from", "/promo/"),
            ("to", "/articles/forging-a-better-hook/"),
            ("status", "302"),
        ])
        .await;
    made.assert_status(200)
        .assert_contains("Redirect from /promo/ added.");
    let promo = eventually("a manual redirect", || async {
        let r = redirect_of(&visitor, "/promo/?utm_source=mail").await;
        (r.status() == 302, r)
    })
    .await;
    assert_eq!(
        promo.header("location"),
        Some("/articles/forging-a-better-hook/?utm_source=mail")
    );
    // Unsafe targets and loops are refused.
    for (from, to, why) in [
        ("/x1/", "javascript:alert(1)", "http"),
        ("/x2/", "//evil.example/", "one `/`"),
        ("/x3/", "https://user@evil.example/", "user name"),
        ("/admin/x/", "/y/", "own paths"),
        ("/articles/forging-a-better-hook/", "/promo/", "loop"),
    ] {
        let r = admin
            .post("/admin/redirects/new/")
            .form(&[
                ("_csrf", &token),
                ("from", from),
                ("to", to),
                ("status", "301"),
            ])
            .await;
        r.assert_status(422).assert_contains(why);
    }
    let gone = admin
        .post("/admin/redirects/new/")
        .form(&[
            ("_csrf", &token),
            ("from", "/old-news/"),
            ("to", ""),
            ("status", "410"),
        ])
        .await;
    gone.assert_status(200);
    eventually("410 gone", || async {
        let r = redirect_of(&visitor, "/old-news/").await;
        (r.status() == 410, r)
    })
    .await;
    // CSV: export, then an import with a dry run and a bad row.
    let csv = admin.get("/admin/redirects/export.csv").await;
    csv.assert_status(200)
        .assert_contains("from,to,status,note");
    assert!(
        csv.text()
            .contains("/promo/,/articles/forging-a-better-hook/,302")
    );
    let import_csv = "from,to,status\n/cats/,/articles/,301\n/dogs/,javascript:alert(1),301\n";
    let (body, ct) = multipart(&[("_csrf", &token), ("dry_run", "1")], Some(import_csv));
    let dry = admin.post("/admin/redirects/import/").body(body, &ct).await;
    dry.assert_status(422)
        .assert_contains("would create")
        .assert_contains("Nothing was saved");
    assert_eq!(
        engine_cli::engine_db::testing::query_i64(
            app.db(),
            "SELECT count(*) FROM engine_redirects WHERE from_path = '/cats/'"
        )
        .await
        .unwrap(),
        0
    );
    let (body, ct) = multipart(&[("_csrf", &token)], Some(import_csv));
    let real = admin.post("/admin/redirects/import/").body(body, &ct).await;
    real.assert_status(422)
        .assert_contains("1 row(s) saved, 1 failed");
    eventually("an imported redirect", || async {
        let r = redirect_of(&visitor, "/cats/").await;
        (r.status() == 301, r)
    })
    .await;

    // ----- list filters, bulk actions, editing in place --------------------
    let mut drafts = Vec::new();
    for t in ["Draft one", "Draft two", "Draft three"] {
        let d = app
            .factory("article")
            .set("title", t)
            .set("body", "x")
            .draft()
            .create()
            .await;
        drafts.push(d["id"].as_i64().unwrap());
    }
    let list = editor
        .get("/admin/content/article/?status=draft&q=Draft")
        .await;
    list.assert_status(200)
        .assert_contains("Draft one")
        .assert_not_contains("Drawing out a taper")
        .assert_contains("Clear the filter");
    let token = csrf_of(&list);
    let mut form: Vec<(&str, String)> = vec![
        ("_csrf", token.clone()),
        ("action", "publish".into()),
        ("back", "/admin/content/article/?status=draft".into()),
    ];
    for d in &drafts {
        form.push(("ids", d.to_string()));
    }
    // An item that is not there (or not visible) fails alone.
    form.push(("ids", "999999".into()));
    let pairs: Vec<(&str, &str)> = form.iter().map(|(k, v)| (*k, v.as_str())).collect();
    // Publishing in bulk needs the same fresh credential check as one
    // item (R17): with the last check older than the policy, it sends the
    // editor to the re-check and publishes nothing.
    let db = app.users_db();
    let age = "UPDATE engine_sessions SET checked_at = now() - interval '13 hours'";
    engine_cli::engine_db::testing::exec_sql(db, age)
        .await
        .unwrap();
    let due = editor
        .post("/admin/content/article/bulk/")
        .form(&pairs)
        .no_redirects()
        .send()
        .await;
    due.assert_status(303);
    assert!(
        due.header("location")
            .is_some_and(|l| l.starts_with("/account/recheck/")),
        "bulk publish without a fresh check goes to the re-check: {:?}",
        due.header("location")
    );
    let published = engine_cli::engine_db::testing::query_i64(
        app.db(),
        "SELECT count(*) FROM engine_audit WHERE action = 'publish' AND batch IS NOT NULL",
    )
    .await
    .unwrap();
    assert_eq!(published, 0, "nothing published before the re-check");
    let fresh = "UPDATE engine_sessions SET checked_at = now()";
    engine_cli::engine_db::testing::exec_sql(db, fresh)
        .await
        .unwrap();
    let bulk = editor
        .post("/admin/content/article/bulk/")
        .form(&pairs)
        .await;
    bulk.assert_status(422)
        .assert_contains("3 items published")
        .assert_contains("1 failed")
        .assert_contains("Not permitted (or no such item).");
    let batches = engine_cli::engine_db::testing::query_text(
        app.db(),
        "SELECT count(*)::text || ' ' || count(DISTINCT batch)::text FROM engine_audit \
         WHERE action = 'publish' AND batch IS NOT NULL",
    )
    .await
    .unwrap();
    assert_eq!(batches, "3 1", "one audit row per item, one batch");
    // Set a field on two items.
    let set = editor
        .post("/admin/content/article/bulk/")
        .form(&[
            ("_csrf", &token),
            ("action", "set"),
            ("field", "summary"),
            ("value", "Set in bulk."),
            ("ids", &drafts[0].to_string()),
            ("ids", &drafts[1].to_string()),
        ])
        .await;
    set.assert_status(200)
        .assert_contains("2 items changed")
        .assert_contains("Changes staged over live pages: 2.");
    let summaries = async |what: &str| {
        engine_cli::engine_db::testing::query_i64(
            app.db(),
            &format!("SELECT count(*) FROM content_article WHERE summary = '{what}'"),
        )
        .await
        .unwrap()
    };
    assert_eq!(summaries("Set in bulk.").await, 0, "the live pages stay");
    // Publishing published items publishes what is staged over them.
    let publish_two = async || {
        editor
            .post("/admin/content/article/bulk/")
            .form(&[
                ("_csrf", &token),
                ("action", "publish"),
                ("ids", &drafts[0].to_string()),
                ("ids", &drafts[1].to_string()),
            ])
            .await
    };
    publish_two()
        .await
        .assert_status(200)
        .assert_contains("2 items published");
    assert_eq!(summaries("Set in bulk.").await, 2);
    // Delete asks first.
    let confirm = editor
        .post("/admin/content/article/bulk/")
        .form(&[
            ("_csrf", &token),
            ("action", "delete"),
            ("ids", &drafts[2].to_string()),
        ])
        .await;
    confirm.assert_status(200).assert_contains("Delete 1 items");
    let deleted = editor
        .post("/admin/content/article/bulk/")
        .form(&[
            ("_csrf", &token),
            ("action", "delete"),
            ("confirm", "yes"),
            ("ids", &drafts[2].to_string()),
        ])
        .await;
    deleted.assert_status(200).assert_contains("1 item deleted");
    // Editing the summary in place (htmx: the cell and the message).
    let cell = editor
        .get(&format!(
            "/admin/content/article/{}/field/summary/",
            drafts[0]
        ))
        .header("hx-request", "true")
        .await;
    cell.assert_status(200)
        .assert_contains("Summary of Draft one");
    let version = cell.form("form").get("_version").unwrap().to_string();
    let inline = editor
        .post(&format!(
            "/admin/content/article/{}/field/summary/",
            drafts[0]
        ))
        .header("hx-request", "true")
        .form(&[
            ("_csrf", &token),
            ("_version", &version),
            ("value", "Edited in place."),
        ])
        .await;
    inline
        .assert_status(200)
        .assert_contains("Edited in place.")
        .assert_contains("The live page has not changed.")
        .assert_contains("hx-swap-oob=\"true\"");
    assert_eq!(summaries("Edited in place.").await, 0);
    // A stale version is a conflict, not an overwrite.
    let stale = editor
        .post(&format!(
            "/admin/content/article/{}/field/summary/",
            drafts[0]
        ))
        .header("hx-request", "true")
        .form(&[
            ("_csrf", &token),
            ("_version", &version),
            ("value", "Lost?"),
        ])
        .await;
    stale.assert_status(409);
    publish_two()
        .await
        .assert_status(200)
        .assert_contains("1 item published, 1 left as they were");
    let filtered = editor
        .get("/admin/content/article/?f.summary=edited+in")
        .await;
    filtered
        .assert_contains("Draft one")
        .assert_not_contains("Draft two");

    // ----- CSV: a formula-safe export, an import with a dry run ------------
    let export = editor.get("/admin/content/article/export.csv").await;
    export.assert_status(200);
    assert_eq!(
        export.header("content-type"),
        Some("text/csv; charset=utf-8")
    );
    assert!(
        export
            .text()
            .contains("\"'=HYPERLINK(\"\"http://evil.example\"\")\""),
        "{}",
        export.text()
    );
    let csv =
        "title,body,status\nImported one,Hello,published\n,No title,draft\nImported two,Hi,draft\n";
    let (body, ct) = multipart(&[("_csrf", &token), ("dry_run", "1")], Some(csv));
    let dry = editor
        .post("/admin/content/article/import/")
        .body(body, &ct)
        .await;
    dry.assert_status(422)
        .assert_contains("would create")
        .assert_contains("title: is required");
    assert_eq!(
        engine_cli::engine_db::testing::query_i64(
            app.db(),
            "SELECT count(*) FROM content_article WHERE title LIKE 'Imported%'"
        )
        .await
        .unwrap(),
        0,
        "a dry run saves nothing"
    );
    let (body, ct) = multipart(&[("_csrf", &token)], Some(csv));
    let real = editor
        .post("/admin/content/article/import/")
        .body(body, &ct)
        .await;
    real.assert_status(422)
        .assert_contains("2 row(s) saved, 1 failed");
    let audited = engine_cli::engine_db::testing::query_text(
        app.db(),
        "SELECT count(*)::text || ' ' || count(DISTINCT batch)::text FROM engine_audit \
         WHERE object_type = 'article' AND action IN ('create', 'publish') \
         AND batch IS NOT NULL AND actor_kind = 'admin' \
         AND changes->'title'->>'to' LIKE 'Imported%'",
    )
    .await
    .unwrap();
    assert_eq!(audited, "2 1", "an import is audited per row, in one batch");
    // A row that changes a live item is staged, also when it carries the
    // status an export gave it.
    let csv = format!("id,summary,status\n{},From a CSV.,published\n", drafts[0]);
    let (body, ct) = multipart(&[("_csrf", &token)], Some(&csv));
    editor
        .post("/admin/content/article/import/")
        .body(body, &ct)
        .await
        .assert_status(200)
        .assert_contains("staged over the live page");
    assert_eq!(summaries("From a CSV.").await, 0, "the live page stays");
    assert_eq!(summaries("Edited in place.").await, 1);

    // ----- object-level permissions ----------------------------------------
    app.context()
        .auth()
        .create_role(
            "guest",
            "Guest",
            &engine_cli::engine_auth::Grants::default(),
            &engine_content::store::Actor::console(),
        )
        .await
        .unwrap();
    let guest_user = app.create_user("guest@example.org", &["guest"]).await;
    let perms = admin
        .get(&format!("/admin/content/article/{id}/permissions/"))
        .await;
    perms.assert_status(200);
    let given = admin
        .post(&format!("/admin/content/article/{id}/permissions/"))
        .form(&[
            ("_csrf", &csrf_of(&perms)),
            ("email", "guest@example.org"),
            ("view", "1"),
            ("edit", "1"),
        ])
        .await;
    given
        .assert_status(200)
        .assert_contains("Permission saved.");
    let guest = app.client();
    guest.sign_in("guest@example.org").await;
    let theirs = guest.get("/admin/content/article/").await;
    theirs
        .assert_status(200)
        .assert_contains("Forging a hook")
        .assert_not_contains("Drawing out a taper");
    guest
        .get(&format!("/admin/content/article/{id}/"))
        .await
        .assert_status(200);
    guest
        .get(&format!(
            "/admin/content/article/{}/",
            two["id"].as_i64().unwrap()
        ))
        .await
        .assert_status(404);
    let gtoken = csrf_of(&theirs);
    let gbulk = guest
        .post("/admin/content/article/bulk/")
        .form(&[
            ("_csrf", &gtoken),
            ("action", "set"),
            ("field", "summary"),
            ("value", "By the guest."),
            ("ids", &id.to_string()),
            ("ids", &two["id"].as_i64().unwrap().to_string()),
        ])
        .await;
    gbulk
        .assert_status(422)
        .assert_contains("1 item changed")
        .assert_contains("Not permitted (or no such item).");
    // No right to publish it: the bulk publish fails for it.
    let gpub = guest
        .post("/admin/content/article/bulk/")
        .form(&[
            ("_csrf", &gtoken),
            ("action", "unpublish"),
            ("ids", &id.to_string()),
        ])
        .await;
    gpub.assert_status(403);
    // The API: the token sees the granted item only.
    let token = engine_api::TokenStore::new(app.users_db().clone())
        .create(
            guest_user.id,
            "test",
            &[engine_api::tokens::Scope::parse("write").unwrap()],
            None,
            &engine_lifecycle::Actor::system("test"),
        )
        .await
        .unwrap();
    let api = app.client();
    let listed = api
        .get("/api/v1/content/article/?status=all")
        .header("authorization", &format!("Bearer {}", token.secret))
        .await;
    listed.assert_status(200);
    let body: serde_json::Value = listed.json();
    assert_eq!(body["total"], 1, "{body}");
    api.get(&format!(
        "/api/v1/content/article/{}",
        two["id"].as_i64().unwrap()
    ))
    .header("authorization", &format!("Bearer {}", token.secret))
    .await
    .assert_status(404);
    api.get(&format!("/api/v1/content/article/{id}"))
        .header("authorization", &format!("Bearer {}", token.secret))
        .await
        .assert_status(200);

    // ----- security review: no item or field the user may not see leaks ---
    // (1) Bulk actions: an item the user may not see is never named, not
    // even on the delete confirmation; it is "not permitted" by number.
    let two_id = two["id"].as_i64().unwrap();
    assert!(
        !gbulk.text().contains("Drawing out a taper"),
        "a bulk result names an item the user may not see"
    );
    admin
        .post(&format!("/admin/content/article/{id}/permissions/"))
        .form(&[
            ("_csrf", &csrf_of(&admin.get("/admin/").await)),
            ("email", "guest@example.org"),
            ("view", "1"),
            ("edit", "1"),
            ("delete", "1"),
        ])
        .await
        .assert_status(200);
    let gconfirm = guest
        .post("/admin/content/article/bulk/")
        .form(&[
            ("_csrf", &gtoken),
            ("action", "delete"),
            ("ids", &id.to_string()),
            ("ids", &two_id.to_string()),
        ])
        .await;
    gconfirm
        .assert_status(200)
        .assert_contains("Forging a hook")
        .assert_contains("1 other selected item is not permitted")
        .assert_not_contains("Drawing out a taper");

    // A role that sees articles but not their summary, and may edit one
    // article through an object grant.
    let partial: engine_cli::engine_auth::Grants = serde_json::from_value(serde_json::json!({
        "types": { "article": { "view": true, "fields": { "summary": "none" } } }
    }))
    .unwrap();
    app.context()
        .auth()
        .create_role(
            "partial",
            "Partial",
            &partial,
            &engine_content::store::Actor::console(),
        )
        .await
        .unwrap();
    let puser = app.create_user("partial@example.org", &["partial"]).await;
    let atoken = csrf_of(&admin.get("/admin/").await);
    admin
        .post(&format!("/admin/content/article/{id}/permissions/"))
        .form(&[
            ("_csrf", &atoken),
            ("email", "partial@example.org"),
            ("view", "1"),
            ("edit", "1"),
        ])
        .await
        .assert_status(200);
    let pc = app.client();
    pc.sign_in("partial@example.org").await;
    // (2) CSV: no column, no cell of the hidden field, whatever grants
    // open; an import row that changes it is refused with the reason.
    let pexport = pc.get("/admin/content/article/export.csv").await;
    pexport.assert_status(200);
    let header = pexport.text().lines().next().unwrap().to_string();
    assert!(!header.contains("summary"), "{header}");
    assert!(!pexport.text().contains("HYPERLINK"), "{}", pexport.text());
    assert!(!pexport.text().contains("Set in bulk."));
    let plist = pc.get("/admin/content/article/").await;
    plist.assert_status(200);
    let ptoken = csrf_of(&plist);
    let csv = format!("id,summary,title\n{id},Sneaky,Forging a hook\n");
    let (body, ct) = multipart(&[("_csrf", &ptoken)], Some(&csv));
    let pimport = pc
        .post("/admin/content/article/import/")
        .body(body, &ct)
        .await;
    pimport
        .assert_status(422)
        .assert_contains("change `summary` of this item");
    assert_eq!(
        engine_cli::engine_db::testing::query_i64(
            app.db(),
            "SELECT count(*) FROM content_article WHERE summary = 'Sneaky'"
        )
        .await
        .unwrap(),
        0
    );
    // (3) Filters and sorting by a hidden field are ignored (admin) or
    // refused (API): trying values would read it.
    let probe = pc
        .get("/admin/content/article/?f.summary=zzz-matches-nothing")
        .await;
    probe
        .assert_status(200)
        .assert_contains("Draft two")
        .assert_not_contains("Clear the filter");
    let ptok = engine_api::TokenStore::new(app.users_db().clone())
        .create(
            puser.id,
            "p",
            &[engine_api::tokens::Scope::parse("read").unwrap()],
            None,
            &engine_lifecycle::Actor::system("test"),
        )
        .await
        .unwrap();
    api.get("/api/v1/content/article/?order=-summary")
        .header("authorization", &format!("Bearer {}", ptok.secret))
        .await
        .assert_status(400);
    api.get("/api/v1/content/article/?order=-title")
        .header("authorization", &format!("Bearer {}", ptok.secret))
        .await
        .assert_status(200);

    drop(app);
    let _ = std::fs::remove_dir_all(&dir);
}
