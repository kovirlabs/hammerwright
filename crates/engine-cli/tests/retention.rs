//! Retention and legal holds over HTTP, the API and the command line: the
//! rule is confirmed with its count, a hold refuses every way to delete,
//! only admins set and lift, lifting needs a fresh credential check, and
//! none of it opens content to an admin. (The database's side:
//! `crates/engine-forms/tests/retention.rs`, `engine-content/tests/holds.rs`.)

#![cfg(all(feature = "app", feature = "admin"))]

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
async fn rules_are_confirmed_and_holds_refuse_every_delete() {
    let Some(t) = TestDb::create("retention_over_http").await else {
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
    copy_dir(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/cms-site"),
        &site,
    );
    std::fs::create_dir_all(site.join("forms")).unwrap();
    std::fs::write(
        site.join("forms/visit.toml"),
        "title = 'Visit'\nretention_days = 30\n[[fields]]\nname = 'email'\n",
    )
    .unwrap();
    let s = site.to_str().unwrap();
    engine(db, &["migrate", "--site", s], None);
    let new = ["content", "create", "--site", s, "article"];
    let set = ["--set", "title=Secret title", "--set", "body=Text"];
    engine(db, &[&new[..], &set].concat(), None);
    engine(db, &["build", "--site", s], None);
    for (email, role) in [("ed@example.org", "editor"), ("boss@example.org", "admin")] {
        let args = ["user", "create", "--site", s, "--email", email];
        let args = [&args[..], &["--role", role, "--password-stdin"]].concat();
        engine(db, &args, Some(&format!("{PW}\n")));
    }
    let item = sql(
        db,
        "INSERT INTO engine_form_submissions (form, data, created_at)
         SELECT f, '{\"email\": \"kim@example.org\"}', now() - interval '60 days'
         FROM unnest(ARRAY['contact', 'contact', 'contact', 'visit']) f",
        "SELECT max(id) FROM content_article",
    );
    let left = |form: &str| {
        let q = format!("SELECT count(*) FROM engine_form_submissions WHERE form = '{form}'");
        sql(db, "SELECT 1", &q)
    };
    let sub = sql(
        db,
        "SELECT 1",
        "SELECT min(id) FROM engine_form_submissions",
    );
    passwords_on(db, &site);
    let (server, port) = serve(db, &site, &dir.path().join("serve.log"), &[]);
    let mut boss = Browser::new(port);
    assert_eq!(boss.sign_in("boss@example.org").status, 303);
    let mut ed = Browser::new(port);
    assert_eq!(ed.login("ed@example.org", PW).status, 303);
    let page = boss.get("/admin/holds/");
    assert_eq!(page.status, 200, "{}\n{}", page.body, server.log());
    let csrf = hidden(&page.body, "_csrf");
    let ed_csrf = hidden(&ed.get("/admin/").body, "_csrf");
    let post = |b: &mut Browser, at: &str, f: &[(&str, &str)]| {
        b.post(at, &[&[("_csrf", csrf.as_str())], f].concat())
    };

    // The rule: asked about with its count, then in force. The page has it.
    let rule = "/admin/forms/contact/retention/";
    let page = boss.get("/admin/forms/contact/").body;
    assert!(page.contains("kept until somebody deletes them"), "{page}");
    let r = post(&mut boss, rule, &[("days", "30")]);
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(hidden(&r.body, "confirmed"), "3", "{}", r.body);
    assert!(engine(db, &["retention", "run", "--dry-run", "--site", s], None).starts_with("0 "));
    let r = post(&mut boss, rule, &[("days", "30"), ("confirmed", "3")]);
    assert_eq!(r.status, 303, "{}", r.body);
    assert_eq!(post(&mut boss, rule, &[("days", "x")]).status, 422);
    assert!(
        boss.get("/admin/forms/contact/")
            .body
            .contains("deleted after 30 days")
    );

    // The form file's rule waits for its confirmation.
    assert!(
        boss.get("/admin/forms/visit/")
            .body
            .contains("until you confirm it")
    );
    let why = refused(db, &["retention", "confirm", "visit", "--site", s]);
    assert!(why.contains("--delete 1"), "{why}");
    let r = post(&mut boss, "/admin/forms/visit/retention/", &[("days", "9")]);
    assert_eq!(r.status, 409, "the file decides: {}", r.body);

    // Holds: only an admin sets one, on something that exists.
    let holds = "/admin/holds/";
    let (sub_s, item_s) = (sub.to_string(), item.to_string());
    let on_sub = [
        ("kind", "submission"),
        ("type", "contact"),
        ("id", sub_s.as_str()),
        ("name", "Case 7"),
        ("reason", "a claim by Kim"),
    ];
    let on_item = [
        ("kind", "item"),
        ("type", "article"),
        ("id", item_s.as_str()),
        ("name", "Case 8"),
        ("reason", "a dispute"),
    ];
    assert_eq!(ed.get(holds).status, 403);
    let mine = [&[("_csrf", ed_csrf.as_str())], &on_item[..]].concat();
    assert_eq!(ed.post(holds, &mine).status, 403);
    assert_eq!(ed.post("/admin/holds/1/lift/", &mine[..1]).status, 403);
    let mut nothing = on_item;
    nothing[2].1 = "99999";
    let r = post(&mut boss, holds, &nothing);
    assert_eq!(r.status, 422, "{}", r.body);
    assert_eq!(post(&mut boss, holds, &on_sub).status, 303);
    assert_eq!(
        post(&mut boss, holds, &on_sub).status,
        422,
        "the name twice"
    );
    assert_eq!(post(&mut boss, holds, &on_item).status, 303);

    // It gives the admin no look into the item, and the editor no reason.
    let page = boss.get(holds).body;
    assert!(page.contains("Case 8") && !page.contains("Secret title"));
    let article = format!("/admin/content/article/{item}/");
    assert_eq!(boss.get(&article).status, 403);
    let page = ed.get(&article);
    assert!(page.body.contains("Case 8"), "{}", page.body);
    assert!(!page.body.contains("a dispute"));

    // Every way to delete the submission and the item.
    let at = format!("/admin/forms/contact/submissions/{sub}/");
    assert!(boss.get(&at).body.contains("a claim by Kim"));
    let r = post(&mut boss, &format!("{at}delete/"), &[]);
    assert_eq!(r.status, 409, "{}", r.body);
    let version = hidden(&page.body, "_version");
    let del = [("_csrf", ed_csrf.as_str()), ("_version", version.as_str())];
    let r = ed.post(&format!("{article}delete/"), &del);
    assert_eq!(r.status, 409, "{}", r.body);
    let r = ed.post(
        "/admin/content/article/bulk/",
        &[
            ("_csrf", ed_csrf.as_str()),
            ("action", "delete"),
            ("confirm", "yes"),
            ("ids", item_s.as_str()),
        ],
    );
    assert!(r.body.contains("under a legal hold"), "{}", r.body);
    let args = [
        "api",
        "token",
        "create",
        "--site",
        s,
        "--email",
        "ed@example.org",
    ];
    let args = [&args[..], &["--name", "t", "--scope", "write"]].concat();
    let out = engine(db, &args, None);
    let token = out
        .split_whitespace()
        .max_by_key(|w| w.len())
        .expect("a token");
    let r = ed.api(
        "DELETE",
        &format!("/api/v1/content/article/{item}"),
        token,
        None,
        &[("If-Match", &format!("\"{version}\""))],
    );
    assert_eq!(r.status, 423, "{}", r.body);
    let why = refused(db, &["content", "delete", "--site", s, "article", &item_s]);
    assert!(why.contains("legal hold"), "{why}");
    assert_eq!(
        sql(
            db,
            "SELECT 1",
            "SELECT count(*) FROM content_article WHERE title = 'Secret title'"
        ),
        1
    );

    // The cleanup leaves the held one, and says so before.
    let out = engine(db, &["retention", "run", "--dry-run", "--site", s], None);
    assert!(
        out.contains("contact: 2 older than 30 days would be deleted, 1 held"),
        "{out}"
    );
    assert_eq!((left("contact"), left("visit")), (3, 1));
    let out = engine(db, &["retention", "run", "--site", s], None);
    assert!(out.contains("Deleted 2 submission(s)"), "{out}");
    assert_eq!((left("contact"), left("visit")), (1, 1));
    engine(
        db,
        &[
            "retention",
            "confirm",
            "visit",
            "--delete",
            "1",
            "--site",
            s,
        ],
        None,
    );
    let out = engine(db, &["retention", "status", "--site", s], None);
    for want in [
        "legal hold `Case 7`",
        "(2 legal hold(s) stand)",
        "deleted after 30 days",
    ] {
        assert!(out.contains(want), "{want}: {out}");
    }

    // Lifting: a check a few minutes old at most, else the way to it.
    // (Two statements: the sessions may be in another database.)
    sql(
        db,
        "UPDATE engine_sessions SET checked_at = now() - interval '1 hour'",
        "SELECT 1",
    );
    let id = sql(
        db,
        "SELECT 1",
        "SELECT id FROM engine_legal_holds WHERE kind = 'submission'",
    );
    let lift = format!("/admin/holds/{id}/lift/");
    let r = post(&mut boss, &lift, &[]);
    assert!(r.location().starts_with("/account/recheck/"), "{}", r.body);
    sql(
        db,
        "UPDATE engine_sessions SET checked_at = now()",
        "SELECT 1",
    );
    let r = post(&mut boss, &lift, &[]);
    assert_eq!((r.status, r.location()), (303, "/admin/holds/"));
    engine(db, &["retention", "run", "--site", s], None);
    assert_eq!((left("contact"), left("visit")), (0, 0));
    // The admin's two holds, lift and rule; the command line's rule, and a
    // row per form and run.
    let audited = "SELECT count(*) FROM engine_audit WHERE object_type IN
        ('legal_hold', 'form_retention', 'form_submissions')";
    assert_eq!(sql(db, "SELECT 1", audited), (2 + 1 + 1) + (1 + 3));
    drop(server);
}
