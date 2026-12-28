//! Content shared between two sites of one organisation (spec v1.2, D055):
//! a library offers, a subscriber's admin subscribes, and the control room
//! moves the signed bundle over both sites' own sockets. The items land as
//! drafts with their media and relations; their fields are read-only until
//! overridden; an update fills the other fields, flags the overridden ones
//! and never changes the live page. The refusals (no subscription, forged
//! and unsigned bundles, another organisation) are in containment.rs.

#![cfg(all(feature = "app", feature = "media"))]

mod common;

use std::path::{Path, PathBuf};
use std::process::Command;

use common::*;
use engine_db::testing::TestDb;

const ADMIN: &str = "admin@example.org";
const ED: &str = "ed@example.org";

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

fn make_site(root: &Path, name: &str, db: &str, seed: bool) -> PathBuf {
    let dir = root.join(name);
    copy_dir(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/cms-site"),
        &dir,
    );
    let s = dir.to_str().unwrap();
    engine(db, &["migrate", "--site", s], None);
    if seed {
        for f in ["harbour-at-dusk.jpg", "forge-yard.jpg"] {
            let p = dir.join("media-samples").join(f);
            let p = p.to_str().unwrap();
            engine(db, &["media", "add", "--site", s, p], None);
        }
        engine(db, &["content", "seed", "--site", s], None);
    }
    engine(db, &["build", "--site", s], None);
    for (email, role) in [(ADMIN, "admin"), (ED, "editor")] {
        engine(
            db,
            &[
                "user",
                "create",
                "--site",
                s,
                "--email",
                email,
                "--name",
                role,
                "--role",
                role,
                "--password-stdin",
            ],
            Some("a password, long enough\n"),
        );
    }
    dir
}

fn signed_in(port: u16, email: &str) -> Browser {
    let mut b = Browser::new(port);
    let r = b.sign_in(email);
    assert_eq!(r.status, 303, "{email}: {}", r.body);
    b
}

/// Post a form of `page` there, with its CSRF token.
fn act(b: &mut Browser, page: &str, form: &[(&str, &str)]) {
    let p = b.get(page);
    assert_eq!(p.status, 200, "{page}: {}", p.body);
    let csrf = hidden(&p.body, "_csrf");
    let mut f = vec![("_csrf", csrf.as_str())];
    f.extend_from_slice(form);
    let r = b.post(page, &f);
    assert_eq!(r.status, 303, "{page} {form:?}: {}", r.body);
    assert_eq!(r.location(), page, "{form:?}: a re-check or a refusal");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_subscriber_gets_a_library_s_items_as_drafts_and_keeps_its_overrides() {
    let Some(a) = TestDb::create("shared_a").await else {
        return;
    };
    let Some(b) = TestDb::create("shared_b").await else {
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

fn scenario(da: &str, db: &str) {
    let root = tempfile::tempdir().unwrap();
    let site_a = make_site(root.path(), "a", da, true);
    let site_b = make_site(root.path(), "b", db, false);
    let (sa, sb) = (site_a.to_str().unwrap(), site_b.to_str().unwrap());
    let (_a, pa) = serve(da, &site_a, &root.path().join("a.log"), &[]);
    let (_b, pb) = serve(db, &site_b, &root.path().join("b.log"), &[]);
    let room = TestRoom::new(root.path());
    room.add_site("lib", &site_a, "Acme");
    room.add_site("shop", &site_b, "Acme");

    let slug = sql_text(
        da,
        "SELECT slug FROM content_article WHERE status = 'published' AND cover IS NOT NULL
         AND author IS NOT NULL ORDER BY id LIMIT 1",
    );
    let slug = slug.as_str();
    let of = |db: &str, what: &str| {
        sql_text(
            db,
            &format!("SELECT {what} FROM content_article WHERE slug = '{slug}'"),
        )
    };
    let set = |db: &str, site: &str, field: &str, publish: bool| {
        let mut args = vec![
            "content", "set", "--site", site, "article", slug, "--set", field,
        ];
        if publish {
            args.push("--publish");
        }
        engine(db, &args, None)
    };

    // Nothing is offered yet: a round moves nothing.
    assert_eq!(room.round(), "");

    // The library offers one article and every author.
    let mut lib = signed_in(pa, ADMIN);
    let here = "/admin/sharing/";
    act(
        &mut lib,
        here,
        &[("op", "share"), ("type", "author"), ("slug", "")],
    );
    act(
        &mut lib,
        here,
        &[("op", "share"), ("type", "article"), ("slug", slug)],
    );
    act(&mut lib, here, &[("op", "offer-on")]);
    let out = room.round();
    assert!(out.contains("lib: signed bundle"), "{out}");
    assert!(!out.contains("shop"), "not subscribed: {out}");
    let copies = "SELECT count(*) FROM engine_share_items";
    assert_eq!(sql_text(db, copies), "0");

    // The subscriber's admin sees the library and subscribes.
    let mut shop = signed_in(pb, ADMIN);
    let page = shop.get(here);
    assert!(page.body.contains("Subscribe to lib"), "{}", page.body);
    let cell = sql_text(da, "SELECT id FROM engine_cell");
    act(&mut shop, here, &[("op", "subscribe"), ("library", &cell)]);
    let out = room.round();
    assert!(
        out.contains("lib to shop:") && out.contains("0 changed"),
        "{out}"
    );
    assert_eq!(of(db, "status"), "draft", "it arrives as a draft");
    assert_eq!(of(db, "title"), of(da, "title"));
    let related = |db: &str| {
        sql_text(
            db,
            &format!(
                "SELECT w.slug FROM content_author w JOIN content_article a ON a.author = w.id
                 WHERE a.slug = '{slug}'"
            ),
        )
    };
    assert_eq!(related(db), related(da), "the author came first");
    assert_eq!(of(db, "cover IS NOT NULL"), "true", "its picture came too");
    assert_eq!(
        sql_text(db, "SELECT count(*) FROM content_article"),
        "1",
        "only what is shared"
    );
    assert_eq!(room.round(), "", "nothing changed: nothing moves");

    // Its fields are read-only: on the form, and for every other save.
    let id = of(db, "id");
    let edit = format!("/admin/content/article/{id}/");
    let item = format!("/admin/sharing/article/{id}/");
    let mut ed = signed_in(pb, ED);
    let form = ed.get(&edit);
    assert!(form.body.contains("From the library lib."), "{}", form.body);
    assert!(
        !form.body.contains("name=\"title\""),
        "the title is read-only"
    );
    let refused = Command::new(ENGINE)
        .env("ENGINE_DATABASE_URL", db)
        .envs(users_env(db))
        .env("ENGINE_SECRET_KEY", SITE_KEY)
        .args(["content", "set", "--site", sb, "article", slug])
        .args(["--set", "title=Ours"])
        .output()
        .unwrap();
    let why = String::from_utf8_lossy(&refused.stderr);
    assert!(!refused.status.success(), "{why}");
    assert!(why.contains("read-only here"), "{why}");

    // An override opens one field; the library's update leaves it alone,
    // flags it, and fills the others.
    let page = ed.get(&item).body;
    assert!(
        page.contains("<h2>Title</h2>"),
        "each card names its field: {page}"
    );
    act(&mut ed, &item, &[("op", "override"), ("field", "title")]);
    assert!(ed.get(&edit).body.contains("name=\"title\""));
    set(db, sb, "title=Ours", false);
    set(da, sa, "title=Theirs again", true);
    set(da, sa, "summary=A new summary.", true);
    let out = room.round();
    assert!(out.contains("0 added, 1 changed"), "{out}");
    assert_eq!(of(db, "title"), "Ours");
    assert_eq!(of(db, "summary"), "A new summary.");
    let conflicts = format!(
        "SELECT array_to_string(conflicts, ',') FROM engine_share_items
         WHERE item_type = 'article' AND item_id = {id}"
    );
    assert_eq!(sql_text(db, &conflicts), "title");
    let page = ed.get(&item);
    assert!(page.body.contains("Theirs again") && page.body.contains("Ours"));
    act(&mut ed, &item, &[("op", "keep"), ("field", "title")]);
    assert_eq!(sql_text(db, &conflicts), "");

    // Over a published copy, an update is staged; the live page stays.
    engine(
        db,
        &["content", "publish", "--site", sb, "article", slug],
        None,
    );
    set(da, sa, "summary=A third summary.", true);
    let out = room.round();
    assert!(out.contains("0 added, 1 changed"), "{out}");
    assert_eq!(of(db, "summary"), "A new summary.", "live as before");
    let staged = format!(
        "SELECT count(*) FROM engine_staged_drafts WHERE item_id = {id} AND item_type = 'article'"
    );
    assert_eq!(sql_text(db, &staged), "1");

    // Back to the library's title: into the same draft, then published.
    let version = hidden(&ed.get(&item).body, "version");
    act(
        &mut ed,
        &item,
        &[("op", "library"), ("field", "title"), ("version", &version)],
    );
    engine(
        db,
        &["content", "publish", "--site", sb, "article", slug],
        None,
    );
    assert_eq!(of(db, "title"), "Theirs again");
    assert_eq!(of(db, "summary"), "A third summary.");

    // Another site is not told of an item that is not published, not even
    // by a relation that names it.
    engine(
        da,
        &[
            "content",
            "create",
            "--site",
            sa,
            "author",
            "--set",
            "name=Secret Hire",
        ],
        None,
    );
    set(da, sa, "author=secret-hire", true);
    assert_eq!(related(da), "secret-hire");
    room.round();
    assert_eq!(
        sql_text(
            db,
            &format!(
                "SELECT count(*) FROM engine_share_items
                 WHERE item_id = {id} AND item_type = 'article' AND fields->>'author' IS NULL"
            )
        ),
        "1",
        "imported, without the name"
    );
    assert_eq!(
        sql_text(
            db,
            "SELECT count(*) FROM engine_share_libraries WHERE notes::text LIKE '%secret-hire%'"
        ),
        "0"
    );

    // No longer shared: the copy stays, marked.
    act(
        &mut lib,
        here,
        &[("op", "unshare"), ("type", "article"), ("slug", slug)],
    );
    room.round();
    assert_eq!(of(db, "status"), "published");
    assert_eq!(
        sql_text(
            db,
            "SELECT string_agg(slug, ',') FROM engine_share_items WHERE withdrawn"
        ),
        slug
    );
    // The signing key is the room's alone (D017).
    let key = std::fs::read_to_string(room.0.join("cells/lib.json")).unwrap();
    let key: serde_json::Value = serde_json::from_str(&key).unwrap();
    let secret = key["pkcs8"].as_str().unwrap();
    for (d, s) in [(da, &site_a), (db, &site_b)] {
        let row = sql_text(d, "SELECT row_to_json(x) FROM engine_share_site x");
        assert!(!row.contains(secret));
        assert!(!s.join(".engine").join("cells").exists());
    }
}
