//! `engine console`, `engine db seed`, fixtures and `engine generate seed`
//! on the small-app example: SQL with tables and timing on one session,
//! content commands through the store (revisions), the read-only mode,
//! scripts on standard input stopping at the first error; seeds run twice
//! without doubling anything; a fixture loaded into a fresh database with
//! the same ids every time, from the command line and from Rust
//! (`FixtureDb`).
//!
//! Needs ENGINE_TEST_DATABASE_URL (scripts/test-postgres.sh); skipped
//! otherwise.

#![cfg(all(feature = "content", feature = "forms"))]

mod common;

use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

use common::*;
use engine_db::testing::TestDb;

/// `engine` with `stdin`, whatever its exit status: (success, output).
fn try_engine(db: &str, args: &[&str], stdin: Option<&str>) -> (bool, String) {
    let mut c = Command::new(ENGINE)
        .args(args)
        .env("ENGINE_DATABASE_URL", db)
        .envs(users_env(db))
        .env("ENGINE_DATABASE_MAX_CONNECTIONS", "3")
        .env("ENGINE_SECRET_KEY", SITE_KEY)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    {
        let mut i = c.stdin.take().unwrap();
        if let Some(s) = stdin {
            i.write_all(s.as_bytes()).unwrap();
        }
    }
    let out = c.wait_with_output().unwrap();
    (
        out.status.success(),
        format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        ),
    )
}

fn site_copy(dir: &Path) -> std::path::PathBuf {
    let site = dir.join("site");
    copy_dir(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/small-app"),
        &site,
    );
    std::fs::write(
        site.join("seed/notes.sql"),
        "CREATE TABLE IF NOT EXISTS demo_notes (id int PRIMARY KEY, note text NOT NULL);\n\
         INSERT INTO demo_notes VALUES (1, 'one'), (2, 'two') ON CONFLICT DO NOTHING;\n",
    )
    .unwrap();
    let fx = site.join("fixtures/default");
    std::fs::create_dir_all(&fx).unwrap();
    std::fs::write(
        fx.join("updates.toml"),
        "[[update]]\ntitle = \"First\"\nstatus = \"published\"\nbody = \"One.\"\n\n\
         [[update]]\ntitle = \"Second\"\nbody = \"Two.\"\n",
    )
    .unwrap();
    std::fs::write(
        fx.join("zz_notes.sql"),
        "CREATE TABLE demo_notes (id int PRIMARY KEY, note text NOT NULL);\n\
         INSERT INTO demo_notes VALUES (7, 'fixture');\n",
    )
    .unwrap();
    site
}

#[tokio::test(flavor = "multi_thread")]
async fn console_seeds_and_fixtures() {
    let Some(t) = TestDb::create("console").await else {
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
    let site = site_copy(dir.path());
    let s = site.to_str().unwrap();
    engine(db, &["migrate", "--site", s], None);

    // Seeds: content, SQL; twice, nothing doubled.
    let out = engine(db, &["db", "seed", "--site", s], None);
    assert!(
        out.contains("2 item(s) created") && out.contains("ran seed/notes.sql"),
        "{out}"
    );
    let out = engine(db, &["db", "seed", "--site", s], None);
    assert!(
        out.contains("0 item(s) created, 2 already there, 1 SQL file(s)"),
        "{out}"
    );

    // SQL: a table with the row count and the time; one session.
    let out = engine(
        db,
        &[
            "console",
            "--site",
            s,
            "-c",
            "SELECT id, note FROM demo_notes ORDER BY id",
            "-c",
            "CREATE TEMP TABLE t (x int); INSERT INTO t VALUES (1), (2);",
            "-c",
            "SELECT count(*) AS n FROM t;",
        ],
        None,
    );
    assert!(
        out.contains(" id | note\n----+------\n 1  | one\n 2  | two\n(2 rows, "),
        "{out}"
    );
    assert!(out.contains("(2 rows affected"), "{out}");
    assert!(
        out.contains(" n\n---\n 2\n(1 row, "),
        "temp table kept: {out}"
    );

    // Content through the store: create, publish, revisions; timing lists
    // the store's queries.
    let out = engine(
        db,
        &[
            "console",
            "--site",
            s,
            "-c",
            "\\content create update --set 'title=From the console' --set body=Hi",
            "-c",
            "\\content publish update from-the-console",
            "-c",
            "\\content revisions update from-the-console",
            "-c",
            "\\types",
        ],
        None,
    );
    assert!(
        out.contains("created update #3 `from-the-console` (draft"),
        "{out}"
    );
    assert!(
        out.contains("published update #3 `from-the-console` (published, version 2)"),
        "{out}"
    );
    assert!(out.contains("v2") && out.contains("v1"), "revisions: {out}");
    assert!(
        out.contains("queries in") && out.contains("content_update"),
        "{out}"
    );
    assert!(
        out.contains("update  (Update, table content_update)"),
        "{out}"
    );

    // A script on standard input: runs in order, stops at the first error.
    let (ok, out) = try_engine(
        db,
        &["console", "--site", s],
        Some("SELECT 1 AS one;\nSELECT nope\n  FROM nowhere;\nSELECT 'never' AS x;\n"),
    );
    assert!(!ok, "{out}");
    assert!(out.contains(" one\n-----\n 1\n"), "{out}");
    assert!(out.contains("nowhere"), "{out}");
    assert!(!out.contains("never"), "{out}");
    let (ok, out) = try_engine(db, &["console", "--site", s, "-c", "\\nonsense"], None);
    assert!(!ok && out.contains("no command \\nonsense"), "{out}");

    // `--as`: seeding and importing content are content work, an editor's;
    // privileged roles have none (R14).
    #[cfg(feature = "roles")]
    {
        for (email, role) in [
            ("first@example.org", "editor"),
            ("ad@example.org", "admin"),
            ("ed@example.org", "editor"),
        ] {
            engine(
                db,
                &[
                    "user", "create", "--site", s, "--email", email, "--role", role,
                ],
                None,
            );
        }
        let csv = dir.path().join("updates.csv");
        std::fs::write(&csv, "title,body\nImported,Hi.\n").unwrap();
        let import = format!("\\content import update {} --dry-run", csv.display());
        let as_ = |email: &str, input: &str| {
            try_engine(
                db,
                &["console", "--site", s, "--as", email, "-c", input],
                None,
            )
        };
        let (ok, out) = as_("ad@example.org", &import);
        assert!(
            !ok && out.contains("ad@example.org may not import update items"),
            "{out}"
        );
        let (ok, out) = as_("ad@example.org", "\\content seed");
        assert!(
            !ok && out.contains("ad@example.org may not seed content"),
            "{out}"
        );
        let (ok, out) = as_("ed@example.org", &import);
        assert!(ok, "an editor imports: {out}");

        // A role limited to a section keeps to it.
        let sql = "INSERT INTO engine_roles (name, label, grants) VALUES ('desk', 'Desk', \
             '{\"types\": {\"update\": {\"view\": true, \"create\": true, \"edit\": true, \
             \"publish\": true, \"delete\": true, \"only\": {\"sections\": [\"path:news-\"]}}}}')";
        engine(db, &["console", "--site", s, "-c", sql], None);
        let desk = "desk@example.org";
        let args = [
            "user", "create", "--site", s, "--email", desk, "--role", "desk",
        ];
        engine(db, &args, None);
        let make = "\\content create update --set title=T --set body=B --slug";
        let (ok, out) = as_(desk, &format!("{make} news-desk"));
        assert!(ok, "{out}");
        let (ok, out) = as_(desk, &format!("{make} elsewhere"));
        assert!(!ok && out.contains("outside your role's sections"), "{out}");
        let (ok, out) = as_(desk, "\\content list update --all");
        assert!(
            ok && out.contains("news-desk") && out.contains("(1 item)"),
            "{out}"
        );
        let (ok, out) = as_(desk, "\\content export update");
        assert!(ok && out.contains("news-desk"), "{out}");
        assert!(!out.contains("from-the-console"), "{out}");
        for cmd in ["show", "publish", "delete"] {
            let (ok, out) = as_(desk, &format!("\\content {cmd} update from-the-console"));
            assert!(!ok && out.contains("no update"), "{cmd}: {out}");
        }
        let id = engine(
            db,
            &[
                "console",
                "--site",
                s,
                "-c",
                "SELECT 'id=' || id AS i FROM content_update WHERE slug = 'from-the-console'",
            ],
            None,
        );
        let id = id
            .split("id=")
            .nth(1)
            .unwrap()
            .split_whitespace()
            .next()
            .unwrap();
        std::fs::write(&csv, format!("id,title\n{id},Taken\n")).unwrap();
        let (ok, out) = as_(desk, &import);
        assert!(
            !ok && out.contains("outside the account's role's limits"),
            "{out}"
        );
        engine(
            db,
            &["content", "delete", "--site", s, "update", "news-desk"],
            None,
        );
    }

    // Read-only: no writes, one statement, no content changes.
    for (input, want) in [
        ("DELETE FROM demo_notes", "read-only transaction"),
        ("SELECT 1; DELETE FROM demo_notes", "multiple commands"),
        ("COMMIT; DELETE FROM demo_notes", "multiple commands"),
        ("\\content delete update first", "read-only"),
    ] {
        let (ok, out) = try_engine(
            db,
            &["console", "--site", s, "--read-only", "-c", input],
            None,
        );
        assert!(!ok && out.contains(want), "{input}: {out}");
    }
    let out = engine(
        db,
        &[
            "console",
            "--site",
            s,
            "--read-only",
            "-c",
            "SELECT count(*) AS n FROM demo_notes",
        ],
        None,
    );
    assert!(out.contains(" 2\n"), "{out}");
    let out = engine(db, &["console", "--site", s, "-c", "\\queries"], None);
    assert!(out.contains("No named queries"), "{out}");

    // `engine generate seed`: an example item per type, loaded by the seed.
    engine(db, &["generate", "seed", "demo", "--site", s], None);
    let text = read(&site.join("seed/demo.toml"));
    assert!(
        text.contains("[[update]]") && text.contains("slug = \"example-update\""),
        "{text}"
    );
    let out = engine(db, &["db", "seed", "--site", s], None);
    assert!(out.contains("created update `example-update`"), "{out}");
    engine(
        db,
        &["generate", "seed", "more", "--sql", "--site", s],
        None,
    );
    assert!(read(&site.join("seed/more.sql")).contains("ON CONFLICT DO NOTHING"));

    // Fixtures load into a fresh database only.
    let out = engine(db, &["db", "fixtures", "list", "--site", s], None);
    assert_eq!(out.trim(), "default");
    let (ok, out) = try_engine(db, &["db", "fixtures", "load", "--site", s], None);
    assert!(!ok && out.contains("already holds"), "{out}");
}

/// The same fixture on two fresh databases: the same data, ids included;
/// once from Rust (`FixtureDb`), once from the command line.
#[tokio::test(flavor = "multi_thread")]
async fn fixtures_are_deterministic() {
    let dir = tempfile::tempdir().unwrap();
    let site = site_copy(dir.path());
    let Some(f) = engine_cli::fixtures::FixtureDb::create(&site, "default").await else {
        return;
    };
    assert_eq!(f.report.created.len(), 2, "{:?}", f.report);
    let rows = |db: engine_db::Db| async move {
        engine_db::query(
            "SELECT id || ':' || slug || ':' || status FROM content_update ORDER BY id",
        )
        .scalars::<String>(&db)
        .await
        .unwrap()
    };
    let a = rows(f.db().clone()).await;
    assert_eq!(a, ["1:first:published", "2:second:draft"]);
    let note: String = engine_db::query("SELECT note FROM demo_notes WHERE id = 7")
        .scalar(f.db())
        .await
        .unwrap();
    assert_eq!(note, "fixture");
    f.cleanup().await;

    let Some(t) = TestDb::create("fixtures_cli").await else {
        return;
    };
    let (url, s) = (t.url.clone(), site.to_str().unwrap().to_string());
    let out = tokio::task::spawn_blocking(move || {
        engine(
            &url,
            &["db", "fixtures", "load", "default", "--site", &s],
            None,
        )
    })
    .await
    .unwrap();
    assert!(
        out.contains("Fixture `default`: 2 item(s) created"),
        "{out}"
    );
    assert_eq!(rows(t.db.clone()).await, a);
    // A missing fixture names the ones there are.
    let err = engine_cli::fixtures::load(&t.db, &site, "nope")
        .await
        .unwrap_err();
    assert!(
        format!("{err:#}").contains("the site has: default"),
        "{err:#}"
    );
    t.cleanup().await;
}
