//! Environments (spec v1.2): a bundle exported from one test site and
//! imported into a second, each on its own database (D012). The dry run
//! prints the diff and changes nothing; the apply lands the content as
//! drafts, with its media and relations, and the configuration; a second
//! dry run finds nothing to do; an edit made on the target afterwards wins
//! unless --overwrite; and a field the target marks sensitive is refused.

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
        let mut c = engine_db::DbConfig::new(db.to_string());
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
        let mut c = engine_db::DbConfig::new(db.to_string());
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
        "2"
    );
}
