//! Environments (spec v1.2): a bundle exported from one test site and
//! imported into a second, each on its own database (D012). The dry run
//! prints the diff and changes nothing; the apply lands the content as
//! drafts, with its media and relations, and the configuration; a second
//! dry run finds nothing to do; an edit made on the target afterwards wins
//! unless --overwrite; and a field the target marks sensitive is refused.
//!
//! The same over HTTP (`/admin/environments/`): a stale credential check
//! goes to the re-check first, a developer applies the build parts and
//! nothing else, an admin applies the rest, and a checked bundle is
//! applied once, by the account that checked it.

#![cfg(all(feature = "app", feature = "media"))]

mod common;

use std::path::Path;
use std::process::Command;

use common::*;
use engine_db::testing::TestDb;

fn sql_text(db: &str, sql: &str) -> String {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let mut c = engine_db::DbConfig::new(url_of(db, sql));
        c.max_connections = 1;
        let d = engine_db::Db::connect(&c).await.unwrap();
        let s = engine_db::testing::query_text(&d, &format!("SELECT ({sql})::text"))
            .await
            .unwrap();
        d.close().await;
        s
    })
}

fn sql_exec(db: &str, sql: &str) {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let mut c = engine_db::DbConfig::new(url_of(db, sql));
        c.max_connections = 1;
        let d = engine_db::Db::connect(&c).await.unwrap();
        engine_db::query(sql).execute(&d).await.unwrap();
        d.close().await;
    })
}

/// `engine` that is expected to fail: its output.
fn engine_fails(db: &str, args: &[&str]) -> String {
    let out = Command::new(ENGINE)
        .env("ENGINE_DATABASE_URL", db)
        .envs(users_env(db))
        .env("ENGINE_DATABASE_MAX_CONNECTIONS", "3")
        .env("ENGINE_SECRET_KEY", SITE_KEY)
        .args(args)
        .output()
        .unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        !out.status.success(),
        "engine {args:?} should have failed:\n{text}"
    );
    text
}

fn make_site(root: &Path, name: &str, db: &str, seed: bool) -> std::path::PathBuf {
    let dir = root.join(name);
    copy_dir(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/cms-site"),
        &dir,
    );
    let s = dir.to_str().unwrap();
    engine(db, &["migrate", "--site", s], None);
    if seed {
        // Media #1 and #2, the seed's article covers.
        for f in ["harbour-at-dusk.jpg", "forge-yard.jpg"] {
            let p = dir.join("media-samples").join(f);
            engine(
                db,
                &["media", "add", "--site", s, p.to_str().unwrap()],
                None,
            );
        }
        engine(db, &["content", "seed", "--site", s], None);
    }
    dir
}

#[tokio::test(flavor = "multi_thread")]
async fn a_bundle_moves_configuration_and_content_between_two_sites() {
    let Some(a) = TestDb::create("environments_a").await else {
        return;
    };
    let Some(b) = TestDb::create("environments_b").await else {
        a.cleanup().await;
        return;
    };
    let (ua, ub) = (a.url.clone(), b.url.clone());
    tokio::task::spawn_blocking(move || scenario(&ua, &ub))
        .await
        .unwrap();
    a.cleanup().await;
    b.cleanup().await;
}

fn scenario(db_a: &str, db_b: &str) {
    let root = tempfile::tempdir().unwrap();
    let site_a = make_site(root.path(), "a", db_a, true);
    let site_b = make_site(root.path(), "b", db_b, false);
    let (sa, sb) = (site_a.to_str().unwrap(), site_b.to_str().unwrap());

    // Development has a new template, a flag and a hand-made redirect.
    std::fs::write(site_a.join("templates/env-note.html"), "<p>note</p>\n").unwrap();
    sql_text(db_a, "SELECT count(*) FROM engine_flags");
    sql_exec(
        db_a,
        "INSERT INTO engine_flags (name, enabled) VALUES ('beta', true)",
    );
    sql_exec(
        db_a,
        "INSERT INTO engine_redirects (from_path, to_url, status) VALUES ('/old-a/', '/articles/', 301)",
    );
    // What the library says about a file travels with it.
    sql_exec(
        db_a,
        "UPDATE engine_media SET credit = 'A. Painter', rights_note = 'Web only',
             rights_expires = '2099-01-31', keywords = 'sea, dusk', focal_x = 0.1, focal_y = 0.2
         WHERE id = 1",
    );
    // A private file stays private on the other side.
    sql_exec(db_a, "UPDATE engine_media SET private = true WHERE id = 2");
    let files = site_a.join("data/media");
    std::fs::create_dir_all(files.join("private")).unwrap();
    std::fs::rename(files.join("public/2"), files.join("private/2")).unwrap();
    let bundle = root.path().join("bundle.zip");
    let bs = bundle.to_str().unwrap();
    let out = engine(
        db_a,
        &[
            "env",
            "export",
            "--site",
            sa,
            "--config",
            "--content",
            "author",
            "--content",
            "article",
            "--out",
            bs,
        ],
        None,
    );
    assert!(out.contains("wrote"), "{out}");
    let articles_a = sql_text(db_a, "SELECT count(*) FROM content_article");
    assert_ne!(articles_a, "0");

    // The dry run: the diff, and nothing changed.
    let dry = engine(
        db_b,
        &["env", "import", "--site", sb, bs, "--dry-run"],
        None,
    );
    for want in [
        "+ added       build   templates/env-note.html",
        "+ added       config  flag beta",
        "+ added       config  redirect /old-a/",
        "+ added       content article/",
        "+ added       content author/ada",
    ] {
        assert!(dry.contains(want), "missing {want:?} in:\n{dry}");
    }
    assert!(!site_b.join("templates/env-note.html").exists());
    assert_eq!(sql_text(db_b, "SELECT count(*) FROM engine_flags"), "0");
    assert_eq!(sql_text(db_b, "SELECT count(*) FROM content_article"), "0");

    // The apply: content as drafts, media by hash, relations by slug.
    let out = engine(db_b, &["env", "import", "--site", sb, bs, "--apply"], None);
    assert!(out.contains("applied"), "{out}");
    assert_eq!(
        std::fs::read_to_string(site_b.join("templates/env-note.html")).unwrap(),
        "<p>note</p>\n"
    );
    assert_eq!(
        sql_text(db_b, "SELECT enabled FROM engine_flags WHERE name = 'beta'"),
        "true"
    );
    assert_eq!(
        sql_text(
            db_b,
            "SELECT to_url FROM engine_redirects WHERE from_path = '/old-a/'"
        ),
        "/articles/"
    );
    assert_eq!(
        sql_text(db_b, "SELECT count(*) FROM content_article"),
        articles_a
    );
    assert_eq!(
        sql_text(
            db_b,
            "SELECT count(*) FROM content_article WHERE status <> 'draft'"
        ),
        "0",
        "an import never publishes"
    );
    assert_eq!(
        sql_text(
            db_b,
            "SELECT string_agg(private::text, ',' ORDER BY id) FROM engine_media"
        ),
        "false,true",
        "the public file and the private one"
    );
    // A cover came across with its file, matched by hash.
    assert_eq!(
        sql_text(
            db_b,
            "SELECT count(*) FROM content_article c JOIN engine_media m ON m.id = c.cover"
        ),
        sql_text(
            db_a,
            "SELECT count(*) FROM content_article WHERE cover IS NOT NULL"
        ),
    );
    assert_eq!(
        sql_text(
            db_b,
            "SELECT count(*) FROM engine_audit WHERE object_type = 'bundle_import'"
        ),
        "1"
    );
    let details = "SELECT string_agg(concat_ws('|', credit, rights_note, rights_expires, keywords,
             focal_x, focal_y), ';') FROM engine_media WHERE credit <> ''";
    let there = sql_text(db_b, details);
    assert!(
        there.starts_with("A. Painter|Web only|2099-01-31|sea, dusk|0.1"),
        "{there}"
    );
    assert_eq!(there, sql_text(db_a, details));
    // No account, session or secret crossed over.
    assert_eq!(sql_text(db_b, "SELECT count(*) FROM engine_users"), "0");

    // Nothing left to do.
    let again = engine(
        db_b,
        &["env", "import", "--site", sb, bs, "--dry-run"],
        None,
    );
    assert!(
        again.contains("0 added, 0 changed, 0 removed, 0 conflicting"),
        "{again}"
    );

    // An edit made here afterwards wins, unless --overwrite.
    let slug = sql_text(db_b, "SELECT slug FROM content_article ORDER BY id LIMIT 1");
    engine(
        db_b,
        &[
            "content",
            "set",
            "--site",
            sb,
            "article",
            &slug,
            "--set",
            "summary=Edited on staging",
        ],
        None,
    );
    let dry = engine(
        db_b,
        &["env", "import", "--site", sb, bs, "--dry-run"],
        None,
    );
    assert!(
        dry.contains(&format!("! conflicting content article/{slug}"))
            && dry.contains("this site's edit wins"),
        "{dry}"
    );
    let dry = engine(
        db_b,
        &[
            "env",
            "import",
            "--site",
            sb,
            bs,
            "--dry-run",
            "--overwrite",
        ],
        None,
    );
    assert!(
        dry.contains(&format!("~ changed     content article/{slug}")),
        "{dry}"
    );

    // Over an item published here the change is staged: the live page stays.
    engine(
        db_b,
        &["content", "publish", "--site", sb, "article", &slug],
        None,
    );
    let out = engine(
        db_b,
        &["env", "import", "--site", sb, bs, "--apply", "--overwrite"],
        None,
    );
    assert!(out.contains("as a draft over the published page"), "{out}");
    assert_eq!(
        sql_text(
            db_b,
            &format!("SELECT status || ': ' || summary FROM content_article WHERE slug = '{slug}'")
        ),
        "published: Edited on staging"
    );
    assert_eq!(
        sql_text(
            db_b,
            &format!(
                "SELECT count(*) FROM engine_staged_drafts d JOIN content_article a
                 ON a.id = d.item_id WHERE a.slug = '{slug}'
                 AND d.fields->>'summary' <> 'Edited on staging'"
            )
        ),
        "1"
    );

    // The command line: a change says it is staged, `--publish` puts it
    // live with what was staged before.
    let summary = || {
        sql_text(
            db_b,
            &format!("SELECT summary FROM content_article WHERE slug = '{slug}'"),
        )
    };
    let set = |args: &[&str]| {
        let mut all = vec!["content", "set", "--site", sb, "article", slug.as_str()];
        all.extend_from_slice(args);
        engine(db_b, &all, None)
    };
    let out = set(&["--set", "summary=From the command line"]);
    assert!(out.contains("the live page is unchanged"), "{out}");
    assert_eq!(summary(), "Edited on staging");
    let show = |draft: &[&str]| {
        let mut all = vec!["content", "show", "--site", sb, "article", slug.as_str()];
        all.extend_from_slice(draft);
        engine(db_b, &all, None)
    };
    assert!(show(&[]).contains("Edited on staging"));
    assert!(show(&["--draft"]).contains("From the command line"));
    set(&["--set", "title=Put live", "--publish"]);
    assert_eq!(summary(), "From the command line");
    let out = engine(
        db_b,
        &[
            "content",
            "restore",
            "--site",
            sb,
            "article",
            &slug,
            "--version",
            "1",
        ],
        None,
    );
    assert!(out.contains("the live page is unchanged"), "{out}");
    assert_eq!(summary(), "From the command line");
    let id = sql_text(
        db_b,
        &format!("SELECT id FROM content_article WHERE slug = '{slug}'"),
    );
    let csv = root.path().join("rows.csv");
    std::fs::write(
        &csv,
        format!("id,summary,status\n{id},From a CSV,published\n"),
    )
    .unwrap();
    let import = |more: &[&str]| {
        let mut all = vec!["content", "import", "--site", sb, "article"];
        all.push(csv.to_str().unwrap());
        all.extend_from_slice(more);
        engine(db_b, &all, None)
    };
    let out = import(&[]);
    assert!(out.contains("1 of them staged as drafts"), "{out}");
    assert_eq!(summary(), "From the command line");
    import(&["--publish"]);
    assert_eq!(summary(), "From a CSV");

    // A release bundle: its new release takes the staged draft.
    sql_exec(db_a, "INSERT INTO engine_releases (name) VALUES ('Spring')");
    sql_exec(
        db_a,
        &format!(
            "INSERT INTO engine_release_items (release_id, item_type, item_id, draft_version)
             SELECT r.id, 'article', a.id, a.version FROM engine_releases r, content_article a
             WHERE r.name = 'Spring' AND a.slug = '{slug}'"
        ),
    );
    let rid = sql_text(db_a, "SELECT max(id) FROM engine_releases");
    let spring = root.path().join("spring.zip");
    let sp = spring.to_str().unwrap();
    engine(
        db_a,
        &[
            "env",
            "export",
            "--site",
            sa,
            "--content",
            &format!("release:{rid}"),
            "--out",
            sp,
        ],
        None,
    );
    engine(
        db_b,
        &["env", "import", "--site", sb, sp, "--apply", "--overwrite"],
        None,
    );
    assert_eq!(summary(), "From a CSV", "the live page stays");
    assert_eq!(
        sql_text(
            db_b,
            &format!(
                "SELECT count(*) FROM engine_release_items i
                 JOIN engine_staged_drafts d USING (item_type, item_id)
                 JOIN content_article a ON a.id = i.item_id
                 WHERE i.item_id = {id} AND i.staged AND i.draft_version = d.version
                 AND i.live_version = a.version"
            )
        ),
        "1",
        "the release's member is the staged draft"
    );

    // A field the target keeps sensitive is refused, and nothing changes.
    let ty = site_b.join("types/article.toml");
    let t = std::fs::read_to_string(&ty).unwrap().replace(
        "help = \"One or two sentences for listings.\"",
        "help = \"One or two sentences for listings.\"\nsensitive = true",
    );
    std::fs::write(&ty, t).unwrap();
    let err = engine_fails(db_b, &["env", "import", "--site", sb, bs, "--apply"]);
    assert!(
        err.contains("`summary` is sensitive here") && err.contains("D001"),
        "{err}"
    );
    assert_eq!(
        sql_text(
            db_b,
            "SELECT count(*) FROM engine_audit WHERE object_type = 'bundle_import'"
        ),
        "3"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn the_admin_page_rechecks_and_applies_only_what_a_role_permits() {
    let Some(a) = TestDb::create("environments_web_a").await else {
        return;
    };
    let Some(b) = TestDb::create("environments_web_b").await else {
        a.cleanup().await;
        return;
    };
    let (ua, ub) = (a.url.clone(), b.url.clone());
    tokio::task::spawn_blocking(move || web_scenario(&ua, &ub))
        .await
        .unwrap();
    a.cleanup().await;
    b.cleanup().await;
}

fn web_scenario(db_a: &str, db_b: &str) {
    const PAGE: &str = "/admin/environments/";
    const APPLY: &str = "/admin/environments/apply/";
    let root = tempfile::tempdir().unwrap();
    let site_a = make_site(root.path(), "a", db_a, false);
    let site_b = make_site(root.path(), "b", db_b, false);
    let (sa, sb) = (site_a.to_str().unwrap(), site_b.to_str().unwrap());
    std::fs::write(site_a.join("templates/env-note.html"), "<p>note</p>\n").unwrap();
    sql_exec(
        db_a,
        "INSERT INTO engine_flags (name, enabled) VALUES ('beta', true)",
    );
    let bundle = |part: &str| {
        let out = root.path().join(format!("{part}.zip"));
        engine(
            db_a,
            &[
                "env",
                "export",
                "--site",
                sa,
                &format!("--config={part}"),
                "--out",
                out.to_str().unwrap(),
            ],
            None,
        );
        std::fs::read(out).unwrap()
    };
    let (build, operate) = (bundle("build"), bundle("operate"));
    // A secret by its name stays: the export is refused, as its import is.
    sql_exec(
        db_a,
        "INSERT INTO engine_flags (name, enabled) VALUES ('client_secret', true)",
    );
    let out = root.path().join("secret.zip");
    let args = ["env", "export", "--site", sa, "--config=operate", "--out"];
    let text = engine_fails(db_a, &[&args[..], &[out.to_str().unwrap()]].concat());
    assert!(text.contains("never exported"), "{text}");
    assert!(!out.exists());
    sql_exec(
        db_a,
        "DELETE FROM engine_flags WHERE name = 'client_secret'",
    );
    // One article, for a role that may not change its summary.
    engine(
        db_a,
        &[
            "content",
            "create",
            "--site",
            sa,
            "article",
            "--set",
            "title=From the copy",
            "--set",
            "summary=Not theirs to write.",
            "--set",
            "body=Text.",
        ],
        None,
    );
    let out = root.path().join("content.zip");
    let out = out.to_str().unwrap();
    engine(
        db_a,
        &[
            "env",
            "export",
            "--site",
            sa,
            "--content=article",
            "--out",
            out,
        ],
        None,
    );
    let content = std::fs::read(out).unwrap();
    sql_exec(
        db_b,
        r#"INSERT INTO engine_roles (name, label, is_admin, grants) VALUES
           ('writer', 'Writer', false, '{"types": {"article": {"view": true, "create": true,
             "edit": true, "fields": {"summary": "read"}}}}'),
           ('desk', 'Desk', false, '{"types": {"article": {"view": true, "create": true,
             "edit": true, "only": {"sections": ["path:news-"]}}}}')"#,
    );

    for (who, role) in [
        ("admin", None),
        ("dev", Some("developer")),
        ("writer", Some("writer")),
        ("desk", Some("desk")),
    ] {
        let email = format!("{who}@example.org");
        let mut args = vec![
            "user", "create", "--site", sb, "--email", &email, "--name", who,
        ];
        if let Some(r) = role {
            args.extend(["--role", r]);
        }
        args.push("--password-stdin");
        engine(db_b, &args, Some("a password, long enough\n"));
    }
    engine(db_b, &["build", "--site", sb], None);
    let (_server, port) = serve(db_b, &site_b, &root.path().join("serve.log"), &[]);
    let mut dev = Browser::new(port);
    wait_for("the sign-in page", || {
        dev.get("/account/login/").status == 200
    });
    assert_eq!(dev.sign_in("dev@example.org").status, 303);
    let mut admin = Browser::new(port);
    assert_eq!(admin.sign_in("admin@example.org").status, 303);

    let upload = |b: &mut Browser, csrf: &str, body: &[u8]| {
        b.multipart(PAGE, &[("_csrf", csrf)], &[("file", "bundle.zip", body)])
    };
    let kept = || sql_text(db_b, "SELECT count(*) FROM engine_bundle_imports");
    let flags = || sql_text(db_b, "SELECT count(*) FROM engine_flags");
    let audited = || {
        sql_text(
            db_b,
            "SELECT count(*) FROM engine_audit WHERE object_type = 'bundle_import'",
        )
    };
    let note = site_b.join("templates/env-note.html");
    let checked = |ago: &str| {
        sql_exec(
            db_b,
            &format!("UPDATE engine_sessions SET checked_at = now() - interval '{ago}'"),
        )
    };
    let to_recheck = |r: &Resp, what: &str| {
        assert_eq!(r.status, 303, "{what}: {}", r.body);
        assert!(
            r.location().starts_with("/account/recheck/?next=")
                && r.location().contains("environments"),
            "{what}: {}",
            r.location()
        );
    };

    // --- Signed out, then with a stale credential check --------------------
    let r = Browser::new(port).get(PAGE);
    assert!(
        r.status == 303 && r.location().starts_with("/account/login/"),
        "{} {}",
        r.status,
        r.body
    );
    let page = dev.get(PAGE);
    assert_eq!(page.status, 200, "{}", page.body);
    let csrf = hidden(&page.body, "_csrf");
    let acsrf = hidden(&admin.get(PAGE).body, "_csrf");
    checked("1 hour");
    to_recheck(&dev.get(PAGE), "the page");
    to_recheck(&upload(&mut dev, &csrf, &build), "the upload");
    assert_eq!(kept(), "0", "nothing is kept before the re-check");
    checked("0 seconds");
    assert_eq!(dev.get(PAGE).status, 200);

    // --- A developer: the build parts, not the operating ones ---------------
    let r = upload(&mut dev, &csrf, &operate);
    assert_eq!(r.status, 200, "{}", r.body);
    assert!(
        r.body.contains("Your roles do not cover these parts"),
        "{}",
        r.body
    );
    assert!(!r.body.contains(APPLY), "no way to apply it is offered");
    assert_eq!(kept(), "0", "a refused bundle is not kept");
    assert!(
        !r.body.contains("flag beta"),
        "nor told what is there: {}",
        r.body
    );

    // --- A writer: content, but only the fields the role may write ----------
    let mut writer = Browser::new(port);
    assert_eq!(writer.sign_in("writer@example.org").status, 303);
    let wcsrf = hidden(&writer.get(PAGE).body, "_csrf");
    let r = upload(&mut writer, &wcsrf, &content);
    assert_eq!(r.status, 200, "{}", r.body);
    assert!(r.body.contains("article.summary"), "{}", r.body);
    assert!(!r.body.contains(APPLY), "no way to apply it is offered");
    assert_eq!(kept(), "0");

    // --- A role limited to a section: nothing outside it, new or changed ----
    let mut desk = Browser::new(port);
    assert_eq!(desk.sign_in("desk@example.org").status, 303);
    let kcsrf = hidden(&desk.get(PAGE).body, "_csrf");
    let r = upload(&mut desk, &kcsrf, &content);
    assert_eq!(r.status, 200, "{}", r.body);
    let token = hidden(&r.body, "token");
    let articles = || sql_text(db_b, "SELECT count(*) FROM content_article");
    let before = articles();
    let r = desk.post(APPLY, &[("_csrf", &kcsrf), ("token", &token)]);
    assert_eq!(r.status, 422, "{}", r.body);
    assert!(r.body.contains("Nothing was imported"), "{}", r.body);
    assert_eq!(articles(), before);
    // The item is here already, outside the section: refused, not named.
    let args = ["--set", "title=Theirs", "--set", "body=Text."];
    let make = ["content", "create", "--site", sb, "article"];
    let slug = ["--slug", "from-the-copy"];
    engine(db_b, &[&make[..], &args, &slug].concat(), None);
    sql_exec(
        db_b,
        "UPDATE content_article SET updated_at = now() - interval '1 year'
         WHERE slug = 'from-the-copy'",
    );
    let r = upload(&mut desk, &kcsrf, &content);
    assert_eq!(r.status, 200, "{}", r.body);
    assert!(!r.body.contains(APPLY), "no way to apply it is offered");
    assert!(!r.body.contains("from-the-copy"), "{}", r.body);
    sql_exec(db_b, "DELETE FROM engine_bundle_imports");
    sql_exec(
        db_b,
        "DELETE FROM content_article WHERE slug = 'from-the-copy'",
    );

    assert_eq!(upload(&mut dev, "wrong", &build).status, 403);
    // One waiting bundle an account: the later upload replaces the earlier.
    assert_eq!(upload(&mut dev, &csrf, &build).status, 200);
    let r = upload(&mut dev, &csrf, &build);
    assert_eq!(r.status, 200, "{}", r.body);
    assert!(r.body.contains("templates/env-note.html"), "the diff");
    assert!(!note.exists(), "checking changes nothing");
    assert_eq!(kept(), "1", "the later upload only");
    let token = hidden(&r.body, "token");
    let form = [("_csrf", csrf.as_str()), ("token", token.as_str())];
    checked("1 hour");
    to_recheck(&dev.post(APPLY, &form), "the apply");
    assert!(!note.exists());
    assert_eq!(kept(), "1", "still there after the re-check");
    checked("0 seconds");
    let r = dev.post(APPLY, &form);
    assert_eq!((r.status, r.location()), (303, PAGE), "{}", r.body);
    assert_eq!(std::fs::read_to_string(&note).unwrap(), "<p>note</p>\n");
    assert_eq!((kept(), audited()), ("0".into(), "1".into()));
    let r = dev.post(APPLY, &form);
    assert_eq!(r.status, 422, "applied once: {}", r.body);

    // --- An admin's operating parts, out of the developer's reach ----------
    let check = |admin: &mut Browser| {
        let r = upload(admin, &acsrf, &operate);
        assert_eq!(r.status, 200, "{}", r.body);
        hidden(&r.body, "token")
    };
    let token = check(&mut admin);
    let r = dev.post(APPLY, &[("_csrf", &csrf), ("token", &token)]);
    assert_eq!(r.status, 422, "another account's upload: {}", r.body);
    assert_eq!(kept(), "1", "and it is still the admin's to apply");
    // Even kept under the developer's name (their role changed since the
    // check), apply asks again what they may do.
    let dev_id = account_id(db_b, SITE_KEY, "dev@example.org");
    sql_exec(
        db_b,
        &format!("UPDATE engine_bundle_imports SET user_id = {dev_id}"),
    );
    let r = dev.post(APPLY, &[("_csrf", &csrf), ("token", &token)]);
    assert_eq!(r.status, 403, "{}", r.body);
    assert_eq!((flags(), audited()), ("0".into(), "1".into()));

    let token = check(&mut admin);
    let r = admin.post(APPLY, &[("_csrf", &acsrf), ("token", &token)]);
    assert_eq!((r.status, r.location()), (303, PAGE), "{}", r.body);
    assert_eq!(
        sql_text(db_b, "SELECT enabled FROM engine_flags WHERE name = 'beta'"),
        "true"
    );
    assert_eq!(audited(), "2");
}
