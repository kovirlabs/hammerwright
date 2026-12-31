//! The archive over HTTP and the command line: an archived page leaves the
//! site, its feed, the sitemap, search and the API's lists, and comes back
//! as a draft; what stands in the way is refused; the retention rule runs
//! as the real `engine.cleanup` job of a running server; and what a legal
//! hold keeps (a shown file, replaced drafts). The store's side:
//! `crates/engine-content/tests/archive.rs`.

#![cfg(all(feature = "app", feature = "workflow", feature = "media"))]

mod common;

use std::path::Path;

use common::*;
use engine_db::testing::TestDb;

const PW: &str = "correct horse battery staple";

/// Statements, then a number read.
fn sql(db: &str, run: &str, read: &str) -> i64 {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let mut c = engine_db::DbConfig::new(url_of(db, run));
        c.max_connections = 1;
        let d = engine_db::Db::connect(&c).await.unwrap();
        engine_db::testing::exec_sql(&d, run).await.unwrap();
        let read = format!("SELECT ({read})::bigint");
        let n = engine_db::testing::query_i64(&d, &read).await.unwrap();
        d.close().await;
        n
    })
}

/// The command's answer when it fails.
fn refused(db: &str, args: &[&str]) -> String {
    let mut c = std::process::Command::new(env!("CARGO_BIN_EXE_engine"));
    databases(&mut c, db);
    let o = c.args(args).output().unwrap();
    assert!(!o.status.success(), "{args:?} worked");
    String::from_utf8_lossy(&o.stderr).into_owned()
}

#[tokio::test(flavor = "multi_thread")]
async fn archived_items_leave_the_site_and_come_back_as_drafts() {
    let Some(t) = TestDb::create("archive_over_http").await else {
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
    let example = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/cms-site");
    copy_dir(&example, &site);
    let s = site.to_str().unwrap();
    engine(db, &["migrate", "--site", s], None);
    let photo = example.join("media-samples/forge-yard.jpg");
    engine(
        db,
        &["media", "add", "--site", s, photo.to_str().unwrap()],
        None,
    );
    let file = sql(db, "SELECT 1", "SELECT max(id) FROM engine_media");
    let cover = format!("cover={file}");
    for (slug, more) in [
        ("quillwork-one", &["--publish", "--set", &cover][..]),
        ("quillwork-two", &["--publish"]),
        ("quillwork-draft", &[]),
    ] {
        let title = format!("title=Quillwork {slug}");
        let new = [
            "content",
            "create",
            "--site",
            s,
            "article",
            "--slug",
            slug,
            "--set",
            &title,
            "--set",
            "body=Text",
        ];
        engine(db, &[&new[..], more].concat(), None);
    }
    engine(db, &["build", "--site", s], None);
    for (email, role) in [
        ("ed@example.org", "editor"),
        ("co@example.org", "contributor"),
    ] {
        let args = ["user", "create", "--site", s, "--email", email];
        let args = [&args[..], &["--role", role, "--password-stdin"]].concat();
        engine(db, &args, Some(&format!("{PW}\n")));
    }
    let id_of = |slug: &str| {
        let q = format!("SELECT id FROM content_article WHERE slug = '{slug}'");
        sql(db, "SELECT 1", &q)
    };
    let (one, two, draft) = (
        id_of("quillwork-one"),
        id_of("quillwork-two"),
        id_of("quillwork-draft"),
    );
    passwords_on(db, &site);
    let (server, port) = serve(db, &site, &dir.path().join("serve.log"), &[]);
    let mut ed = Browser::new(port);
    assert_eq!(ed.login("ed@example.org", PW).status, 303);
    let mut anon = Browser::new(port);
    let csrf = hidden(&ed.get("/admin/").body, "_csrf");
    let at = |id: i64| format!("/admin/content/article/{id}/");
    let version = |id: i64| {
        let q = format!("SELECT version FROM content_article WHERE id = {id}");
        sql(db, "SELECT 1", &q).to_string()
    };
    let act = |b: &mut Browser, id: i64, what: &str| {
        let csrf = hidden(&b.get("/account/").body, "_csrf");
        let v = version(id);
        let form = [
            ("_csrf", csrf.as_str()),
            ("_version", &v),
            ("_action", what),
        ];
        b.post(&format!("{}archive/", at(id)), &form)
    };
    let args = ["api", "token", "create", "--site", s, "--email"];
    let more = ["ed@example.org", "--name", "t", "--scope", "write"];
    let out = engine(db, &[&args[..], &more].concat(), None);
    let token = out
        .split_whitespace()
        .max_by_key(|w| w.len())
        .expect("a token")
        .to_string();
    // Where article `one` is public: its page, the list, the feed, the
    // sitemap and search.
    let mut public = |slug: &str| -> Vec<&'static str> {
        let page = format!("/articles/{slug}/");
        let mut on = Vec::new();
        if anon.get(&page).status == 200 {
            on.push("page");
        }
        for (name, path) in [
            ("list", "/articles/"),
            ("feed", "/articles/feed.xml"),
            ("sitemap", "/sitemap.xml"),
            ("search", "/search/?q=quillwork"),
        ] {
            let r = anon.get(path);
            assert_eq!(r.status, 200, "{path}: {}", r.body);
            if r.body.contains(&page) {
                on.push(name);
            }
        }
        on
    };
    let all = ["page", "list", "feed", "sitemap", "search"];
    wait_for("the page everywhere", || public("quillwork-one") == all);

    // --- One item -----------------------------------------------------------
    let page = ed.get(&at(one)).body;
    assert!(page.contains("Archive…"), "{page}");
    let r = act(&mut ed, one, "archive");
    assert_eq!(
        (r.status, r.location()),
        (303, at(one).as_str()),
        "{}",
        r.body
    );
    wait_for("the page gone everywhere", || {
        public("quillwork-one").is_empty()
    });
    assert_eq!(public("quillwork-two"), all, "the others stay");

    // The API's lists, drafts included; the admin's, but for its filter.
    let api = |b: &mut Browser, path: &str| {
        b.api(
            "GET",
            &format!("/api/v1/content/article/{path}"),
            &token,
            None,
            &[],
        )
    };
    for q in ["?per_page=100", "?status=draft&per_page=100"] {
        let r = api(&mut ed, q);
        assert_eq!(r.status, 200, "{}", r.body);
        assert!(!r.body.contains("quillwork-one"), "{q}: {}", r.body);
    }
    assert!(
        api(&mut ed, "?status=draft")
            .body
            .contains("quillwork-draft")
    );
    let link = at(one);
    assert!(
        !ed.get("/admin/content/article/?q=quillwork")
            .body
            .contains(&link)
    );
    let archive = "/admin/content/article/?status=archived";
    let page = ed.get(archive).body;
    assert!(page.contains(&link) && !page.contains(&at(two)), "{page}");
    let list = engine(
        db,
        &["content", "list", "--site", s, "article", "--archived"],
        None,
    );
    assert!(
        list.contains("quillwork-one") && list.contains("(1 item)"),
        "{list}"
    );

    // Read-only until it is restored; its history and its file stay.
    let page = ed.get(&at(one)).body;
    assert!(page.contains("in the archive") && page.contains("Restore from the archive"));
    assert!(!page.contains("name=\"title\""), "{page}");
    assert_eq!(ed.get(&format!("{}revisions/", at(one))).status, 200);
    assert_eq!(sql(db, "SELECT 1", "SELECT count(*) FROM engine_media"), 1);
    let v = version(one);
    let save = [
        ("_csrf", csrf.as_str()),
        ("_version", &v),
        ("title", "X"),
        ("body", "X"),
    ];
    let r = ed.post(&at(one), &save);
    assert_eq!(r.status, 422, "{}", r.body);
    let r = ed.api(
        "PATCH",
        &format!("/api/v1/content/article/{one}"),
        &token,
        Some("{\"status\": \"published\"}"),
        &[("If-Match", &format!("\"{v}\""))],
    );
    assert_eq!(r.status, 422, "{}", r.body);
    assert!(r.body.contains("in the archive"), "{}", r.body);

    // Somebody who may not publish neither archives nor restores.
    let mut co = Browser::new(port);
    assert_eq!(co.login("co@example.org", PW).status, 303);
    assert!([403, 404].contains(&act(&mut co, one, "restore").status));
    assert!([403, 404].contains(&act(&mut co, two, "archive").status));

    // Restored: a draft, on no public page.
    let r = act(&mut ed, one, "restore");
    assert_eq!(r.status, 303, "{}", r.body);
    assert!(public("quillwork-one").is_empty());
    assert!(
        ed.get("/admin/content/article/?status=draft")
            .body
            .contains(&link)
    );
    engine(
        db,
        &[
            "content",
            "publish",
            "--site",
            s,
            "article",
            "quillwork-one",
        ],
        None,
    );
    // Asked for before the publisher wrote it, a page would be rendered on
    // demand and stay out of the sitemap: so the sitemap's file first.
    wait_for("the page in the sitemap again", || {
        read(&site.join("public/sitemap.xml")).contains("/articles/quillwork-one/")
    });
    // Search follows the batch's report, after the files are written.
    wait_for("the page everywhere again", || {
        public("quillwork-one") == all
    });

    // --- What stands in the way ---------------------------------------------
    // An open release and a review refuse; a time to unpublish is dropped,
    // an embargo stays.
    let r = ed.post("/admin/releases/", &[("_csrf", &csrf), ("name", "Spring")]);
    assert_eq!(r.status, 303, "{}", r.body);
    let rid = sql(db, "SELECT 1", "SELECT max(id) FROM engine_releases");
    let release = format!("/admin/releases/{rid}/");
    let add = |b: &mut Browser, slug: &str| {
        let form = [("_csrf", csrf.as_str()), ("action", "add")];
        let item = [("type", "article"), ("item", slug)];
        b.post(&release, &[form, item].concat())
    };
    assert_eq!(add(&mut ed, "quillwork-draft").status, 303);
    let r = act(&mut ed, draft, "archive");
    assert_eq!(r.status, 409);
    assert!(r.body.contains("in the release `Spring`"), "{}", r.body);
    let member = "DELETE FROM engine_release_items";
    let in_review = format!(
        "{member}; INSERT INTO engine_workflow (item_type, item_id) VALUES ('article', {draft})"
    );
    sql(db, &in_review, "SELECT 1");
    let r = act(&mut ed, draft, "archive");
    assert_eq!(r.status, 409);
    assert!(r.body.contains("in review"), "{}", r.body);
    sql(
        db,
        &format!(
            "DELETE FROM engine_workflow;
             INSERT INTO engine_item_unpublish (item_type, item_id, unpublish_at)
                 VALUES ('article', {draft}, now() + interval '1 day');
             INSERT INTO engine_publish_holds (item_type, item_id, source, until)
                 VALUES ('article', {draft}, 'item', now() + interval '1 day')"
        ),
        "SELECT 1",
    );
    assert_eq!(act(&mut ed, draft, "archive").status, 303);
    let left = "SELECT 10 * (SELECT count(*) FROM engine_item_unpublish)
        + (SELECT count(*) FROM engine_publish_holds WHERE item_type = 'article')";
    assert_eq!(sql(db, "SELECT 1", left), 1);
    // And archived, it goes into no release and no review.
    let r = add(&mut ed, "quillwork-draft");
    assert_eq!(r.status, 409, "{}", r.body);
    let ask = [("_csrf", csrf.as_str()), ("action", "submit")];
    let r = ed.post(&format!("{}review/", at(draft)), &ask);
    assert_eq!(r.status, 409, "{}", r.body);

    // --- In bulk, and by command ----------------------------------------------
    let (a, b) = (one.to_string(), draft.to_string());
    let bulk = |b_: &mut Browser, what: &str| {
        let form = [
            ("_csrf", csrf.as_str()),
            ("action", what),
            ("ids", &a),
            ("ids", &b),
        ];
        b_.post("/admin/content/article/bulk/", &form)
    };
    let r = bulk(&mut ed, "archive");
    assert!(
        r.body.contains("1 item archived, 1 left as they were"),
        "{}",
        r.body
    );
    let r = bulk(&mut ed, "publish");
    assert!(
        r.body.contains("2 failed") && r.body.contains("in the archive"),
        "{}",
        r.body
    );
    let r = bulk(&mut ed, "restore");
    assert!(r.body.contains("2 items restored as drafts"), "{}", r.body);
    engine(
        db,
        &[
            "content",
            "archive",
            "--site",
            s,
            "article",
            "quillwork-two",
        ],
        None,
    );
    engine(
        db,
        &[
            "content",
            "unarchive",
            "--site",
            s,
            "article",
            "quillwork-two",
        ],
        None,
    );

    // --- A legal hold ----------------------------------------------------------
    sql(
        db,
        &format!(
            "INSERT INTO engine_legal_holds (name, reason, kind, target_type, target_id, set_by)
             VALUES ('Case 9', 'x', 'item', 'article', {one}, 'boss')"
        ),
        "SELECT 1",
    );
    // The file it shows stays, also for somebody who ticked "delete it
    // although it is used".
    let mv = sql(db, "SELECT 1", "SELECT version FROM engine_media").to_string();
    let del = [
        ("_csrf", csrf.as_str()),
        ("_version", mv.as_str()),
        ("used", "yes"),
    ];
    let r = ed.post(&format!("/admin/media/{file}/delete/"), &del);
    assert_eq!(r.status, 409, "{}", r.body);
    assert!(r.body.contains("legal hold"), "{}", r.body);
    assert_eq!(sql(db, "SELECT 1", "SELECT count(*) FROM engine_media"), 1);
    // A replaced draft is kept, and read on its own page.
    engine(
        db,
        &[
            "content",
            "publish",
            "--site",
            s,
            "article",
            "quillwork-one",
        ],
        None,
    );
    for title in ["title=Kept words", "title=Newer words"] {
        let set = [
            "content",
            "set",
            "--site",
            s,
            "article",
            "quillwork-one",
            "--set",
            title,
        ];
        engine(db, &set, None);
    }
    let kept = format!("{}kept-drafts/", at(one));
    assert!(ed.get(&format!("{}staged/", at(one))).body.contains(&kept));
    let page = ed.get(&kept);
    assert_eq!(page.status, 200, "{}\n{}", page.body, server.log());
    let v = sql(
        db,
        "SELECT 1",
        "SELECT max(version) FROM engine_held_drafts",
    );
    let one_of = format!("{kept}{v}/");
    assert!(page.body.contains(&one_of), "{}", page.body);
    let page = ed.get(&one_of).body;
    assert!(
        page.contains("Kept words") && !page.contains("Newer words"),
        "{page}"
    );
    assert!(!page.contains("<button type=\"submit\" name=\"_action\""));
    assert_eq!(ed.get(&format!("{kept}1/")).status, 404);
    assert!([403, 404, 200].contains(&co.get(&kept).status));

    // --- The rule, by the server's own cleanup job ------------------------------
    let old = "UPDATE content_article SET updated_at = now() - interval '400 days'
            WHERE slug LIKE 'quillwork-%';
         UPDATE engine_staged_drafts SET updated_at = now() - interval '400 days'";
    let due = sql(
        db,
        old,
        "SELECT count(*) FROM content_article WHERE updated_at < now() - interval '365 days'",
    );
    let rule = ["retention", "content", "article", "--site", s];
    let rule = [
        &rule[..],
        &["--archive-after", "365", "--delete-after", "30"],
    ]
    .concat();
    let why = refused(db, &rule);
    assert!(why.contains(&format!("--accept-archive {due} ")), "{why}");
    let n = due.to_string();
    engine(db, &[&rule[..], &["--accept-archive", &n]].concat(), None);
    let dry = engine(db, &["retention", "run", "--dry-run", "--site", s], None);
    assert!(
        dry.contains(&format!(
            "article: {due} would be archived, 0 would be deleted"
        )),
        "{dry}"
    );
    let marks = "SELECT count(*) FROM engine_archived_items";
    assert_eq!(sql(db, "SELECT 1", marks), 0, "a dry run changes nothing");
    let queue = "INSERT INTO engine_jobs (kind) VALUES ('engine.cleanup'); NOTIFY engine_jobs";
    sql(db, queue, "SELECT 1");
    wait_for("the cleanup archives", || sql(db, "SELECT 1", marks) == due);
    wait_for("the page gone after the cleanup", || {
        public("quillwork-one").is_empty()
    });
    sql(
        db,
        &format!(
            "UPDATE engine_archived_items SET archived_at = now() - interval '31 days'; {queue}"
        ),
        "SELECT 1",
    );
    wait_for("the cleanup deletes, but for the held item", || {
        sql(db, "SELECT 1", marks) == 1
    });
    assert_eq!(id_of("quillwork-one"), one);
    let by_job = "SELECT count(*) FROM engine_audit WHERE action = 'delete'
        AND object_type = 'article' AND actor_kind = 'job'";
    assert_eq!(sql(db, "SELECT 1", by_job), due - 1);
    let out = engine(db, &["retention", "status", "--site", s], None);
    assert!(
        out.contains("1 held") && out.contains("in the archive"),
        "{out}"
    );
    engine(
        db,
        &["retention", "content", "article", "--off", "--site", s],
        None,
    );
    drop(server);
}
