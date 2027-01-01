//! Consent records on a running site (docs: "Forms", "Consent records"):
//! the words on the page are the ones recorded, somebody withdraws on
//! their account page, an admin lists, exports and records a withdrawal,
//! and a developer sees none of it.
//!
//! Needs `--all-features` and ENGINE_TEST_DATABASE_URL; skipped otherwise.

#![cfg(all(
    feature = "publish",
    feature = "admin",
    feature = "jobs",
    feature = "forms"
))]

mod common;

use std::path::Path;

use common::*;
use engine_db::testing::TestDb;

const PW: &str = "correct horse battery";
const OLD: &str = "Send me news, at most monthly.";
const NEW: &str = "Send me news and offers.";

#[tokio::test(flavor = "multi_thread")]
async fn consents_over_http() {
    let Some(t) = TestDb::create("consents_over_http").await else {
        return;
    };
    let url = t.url.clone();
    tokio::task::spawn_blocking(move || scenario(&url))
        .await
        .unwrap();
    t.cleanup().await;
}

fn form(words: &str) -> String {
    format!(
        "title = \"News\"\nunique = \"email\"\nmoderation = \"none\"\n[spam]\nmin_seconds = 0\n\
         [[fields]]\nname = \"email\"\ntype = \"email\"\nrequired = true\n\
         [[fields]]\nname = \"ok\"\ntype = \"checkbox\"\nlabel = \"{words}\"\nconsent = \"news\"\n"
    )
}

/// Send the form as it stands on `page`.
fn send(b: &mut Browser, page: &str, email: &str, ok: bool) -> Resp {
    let (csrf, stamp) = (hidden(page, "_csrf"), hidden(page, "_t"));
    let mut f = vec![
        ("_csrf", csrf.as_str()),
        ("_t", stamp.as_str()),
        ("_page", "/news/"),
        ("email", email),
    ];
    if ok {
        f.push(("ok", "yes"));
    }
    b.post("/_engine/forms/news/", &f)
}

fn scenario(db: &str) {
    let dir = tempfile::tempdir().unwrap();
    let site = dir.path().join("site");
    copy_dir(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/cms-site"),
        &site,
    );
    let toml = std::fs::read_to_string(site.join("site.toml")).unwrap();
    let route = "[[routes]]\npath = \"/news/\"\ntemplate = \"news.html\"\nmode = \"request\"\n\
                 title = \"News\"\n";
    std::fs::write(site.join("site.toml"), format!("{toml}\n{route}")).unwrap();
    std::fs::create_dir_all(site.join("forms")).unwrap();
    std::fs::write(site.join("forms/news.toml"), form(OLD)).unwrap();
    std::fs::write(
        site.join("templates/news.html"),
        "{% extends \"base.html\" %}{% block main %}<h1>{{ page.title }}</h1>\
         {{ component(\"form\", name=\"news\") }}{% endblock %}",
    )
    .unwrap();
    let s = site.to_str().unwrap();
    engine(db, &["migrate", "--site", s], None);
    engine(db, &["build", "--site", s], None);
    for (email, role) in [
        ("boss@example.org", "admin"),
        ("dev@example.org", "developer"),
        ("ed@example.org", "editor"),
    ] {
        let args = ["user", "create", "--site", s, "--email", email];
        let args = [&args[..], &["--role", role, "--password-stdin"]].concat();
        engine(db, &args, Some(&format!("{PW}\n")));
    }
    passwords_on(db, &site);
    let (server, port) = serve(db, &site, &dir.path().join("one.log"), &[]);
    let mut ed = Browser::new(port);
    assert_eq!(ed.login("ed@example.org", PW).status, 303);
    let page = ed.get("/news/").body;
    assert!(page.contains(OLD), "{page}");
    let r = send(&mut ed, &page, "ed@example.org", true);
    assert_eq!(r.status, 303, "{}\n{}", r.body, server.log());
    let mut anon = Browser::new(port);
    let page = anon.get("/news/").body;
    assert_eq!(send(&mut anon, &page, "ann@example.org", true).status, 303);
    assert_eq!(send(&mut anon, &page, "no@example.org", false).status, 303);
    drop(server);

    // The words change while a page with the old ones is open: the post is
    // shown again with the new ones and an empty box, and nothing stored.
    std::fs::write(site.join("forms/news.toml"), form(NEW)).unwrap();
    engine(db, &["build", "--site", s], None);
    let (server, port) = serve(db, &site, &dir.path().join("two.log"), &[]);
    let mut late = Browser::new(port);
    late.get("/news/");
    let fresh = late.get("/news/").body;
    let old = page.replace(&hidden(&page, "_csrf"), &hidden(&fresh, "_csrf"));
    let r = send(&mut late, &old, "late@example.org", true);
    assert_eq!(r.status, 422, "{}", r.body);
    assert!(
        r.body.contains(NEW) && r.body.contains("late@example.org"),
        "{}",
        r.body
    );
    assert!(!r.body.contains(" checked"), "{}", r.body);
    let r = send(&mut late, &r.body, "late@example.org", true);
    assert_eq!(r.status, 303, "{}", r.body);

    // Their own page: withdrawn without an administrator, once.
    let mut ed = Browser::new(port);
    assert_eq!(ed.login("ed@example.org", PW).status, 303);
    let page = ed.get("/account/privacy/").body;
    assert!(page.contains(OLD) && !page.contains("ann@"), "{page}");
    let to = "/account/privacy/withdraw/";
    assert_eq!(ed.post(to, &[("purpose", "news")]).status, 403);
    let csrf = hidden(&page, "_csrf");
    let f = [("_csrf", csrf.as_str()), ("purpose", "news")];
    let r = ed.post(to, &f);
    assert_eq!(r.location(), "/account/privacy/?done=withdrawn");
    let page = ed.get(r.location()).body;
    assert!(
        page.contains("You withdrew on") && !page.contains(to),
        "{page}"
    );
    assert_eq!(ed.post(to, &f).location(), "/account/privacy/");

    // An editor and a developer get none of it, on any route.
    let mut dev = Browser::new(port);
    assert_eq!(dev.sign_in("dev@example.org").status, 303);
    for b in [&mut ed, &mut dev] {
        for p in [
            "/admin/consents/",
            "/admin/consents/1/",
            "/admin/consents/export.csv",
        ] {
            assert_eq!(b.get(p).status, 403, "{p}");
        }
        let csrf = hidden(&b.get("/admin/").body, "_csrf");
        let r = b.post("/admin/consents/2/withdraw/", &[("_csrf", &csrf)]);
        assert_eq!(r.status, 403);
    }

    let mut boss = Browser::new(port);
    assert_eq!(boss.sign_in("boss@example.org").status, 303);
    let given = "?purpose=news&state=given";
    let page = boss.get(&format!("/admin/consents/{given}"));
    assert_eq!(page.status, 200, "{}\n{}", page.body, server.log());
    for (who, there) in [
        ("ann@", true),
        ("late@", true),
        ("ed@", false),
        ("no@", false),
    ] {
        assert_eq!(page.body.contains(who), there, "{who}: {}", page.body);
    }
    assert_eq!(boss.get("/admin/consents/?state=maybe").status, 404);
    let csv = boss.get(&format!("/admin/consents/export.csv{given}"));
    assert_eq!(csv.header("content-type"), Some("text/csv; charset=utf-8"));
    assert_eq!(csv.body.lines().count(), 3, "{}", csv.body);
    assert!(csv.body.contains(&format!("\"{OLD}\"")) && csv.body.contains(NEW));

    // Ann wrote to the site: the admin records it on her record.
    let one = page
        .body
        .split("<a href=\"")
        .find(|x| x.contains(">ann@"))
        .and_then(|x| x.split('"').next())
        .unwrap()
        .to_string();
    let body = boss.get(&one).body;
    assert!(body.contains(OLD), "{body}");
    let csrf = hidden(&body, "_csrf");
    let to = format!("{one}withdraw/");
    assert_eq!(boss.post(&to, &[]).status, 403);
    assert_eq!(boss.post(&to, &[("_csrf", &csrf)]).location(), one);
    let body = boss.get(&one).body;
    assert!(
        body.contains(OLD) && body.contains("Recorded by boss@example.org"),
        "{body}"
    );
    assert!(!body.contains(&to), "{body}");
    let csv = boss.get(&format!("/admin/consents/export.csv{given}"));
    assert!(!csv.body.contains("ann@"), "{}", csv.body);
    assert!(!server.log().contains("panicked"), "{}", server.log());
}
