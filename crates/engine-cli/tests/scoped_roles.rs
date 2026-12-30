//! Roles limited to sections and languages (DECISIONS.md, "Roles limited
//! to sections and languages"), through HTTP on the cms example with
//! articles in English and Polish: the matrix of role, section, language
//! and action for the admin and the API, by direct address and in lists,
//! counts and search; saves that would cross a limit; staged drafts; object
//! grants; the role form, its audit row and open sessions; and the paths
//! that refuse a limited role. Skipped without ENGINE_TEST_DATABASE_URL.

#![cfg(all(feature = "testing", feature = "app"))]

use std::path::{Path, PathBuf};

use engine_cli::engine_auth::{self, Grants};
use engine_cli::testing::{Client, TestApp, TestResponse};
use engine_content::store::{Actor, Changes, Item, Key, Status, Store};
use serde_json::{Value as Json, json};

fn copy(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        let (p, name) = (e.path(), e.file_name());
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

/// The cms example in English and Polish, articles translatable.
fn site(name: &str) -> PathBuf {
    let from = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/cms-site");
    let dir = std::env::temp_dir().join(format!("hammerwright-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    copy(&from, &dir);
    let edit = |file: &str, from: &str, to: &str| {
        let s = std::fs::read_to_string(dir.join(file)).unwrap();
        assert!(s.contains(from), "{file}: {from}");
        std::fs::write(dir.join(file), s.replacen(from, to, 1)).unwrap();
    };
    edit(
        "site.toml",
        "\n[database]\n",
        "\n[i18n]\nlocales = [\"en\", \"pl\"]\n\n[database]\n",
    );
    edit(
        "types/article.toml",
        "label = \"Article\"",
        "label = \"Article\"\ntranslatable = true",
    );
    let reg = engine_content::types::Registry::load(&dir).unwrap();
    engine_content::schema::sync(&dir, &reg, Default::default()).unwrap();
    dir
}

fn grants(rights: &[&str], only: Json) -> Grants {
    let mut t = json!({});
    for r in rights {
        t[*r] = json!(true);
    }
    if !only.is_null() {
        t["only"] = only;
    }
    serde_json::from_value(json!({ "types": { "article": t } })).unwrap()
}

async fn role(app: &TestApp, name: &str, g: &Grants) {
    app.context()
        .auth()
        .create_role(name, name, g, &Actor::console())
        .await
        .unwrap();
}

async fn article(store: &Store, slug: &str, locale: &str, topics: &[&str], st: Status) -> Item {
    let mut ch = Changes::default()
        .set("title", format!("Title of {slug}"))
        .set("body", "Text.")
        .set("topics", json!(topics))
        .status(st);
    ch.slug = Some(slug.into());
    ch.locale = Some(locale.into());
    store
        .create("article", &ch, &Actor::console())
        .await
        .unwrap()
}

/// A signed-in account of `role` and an API token of it.
async fn account(app: &TestApp, role: &str) -> (Client, String, engine_auth::User) {
    let c = app.client();
    let user = c.login_as(&[role]).await;
    let token = engine_api::TokenStore::new(app.users_db().clone())
        .create(
            user.id,
            "test",
            &[engine_api::tokens::Scope::parse("write").unwrap()],
            None,
        )
        .await
        .unwrap();
    (c, format!("Bearer {}", token.secret), user)
}

fn csrf(page: &TestResponse) -> String {
    let form = page.form_with("_csrf");
    form.get("_csrf").expect("a CSRF token").to_string()
}

async fn status(c: &Client, path: &str) -> u16 {
    c.get(path).no_redirects().send().await.status().as_u16()
}

async fn patch(c: &Client, bearer: &str, i: &Item, version: i32, body: Json) -> TestResponse {
    c.patch(&format!("/api/v1/content/article/{}", i.id))
        .header("authorization", bearer)
        .header("if-match", &format!("\"{version}\""))
        .json(&body)
        .await
}

async fn draft_version(store: &Store, i: &Item) -> i32 {
    let w = store.working("article", &Key::Id(i.id)).await.unwrap();
    w.unwrap().draft().version
}

const ALL: [&str; 5] = ["view", "create", "edit", "delete", "publish"];

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_matrix_of_role_section_language_and_action() {
    let dir = site("scoped-matrix");
    let Some(app) = TestApp::new(&dir).start().await else {
        let _ = std::fs::remove_dir_all(&dir);
        return;
    };
    let store = app.store().expect("a content site").clone();
    let news = json!({ "sections": ["path:/news-"] });
    // Per role: its rights, its limit, and which of the four items below
    // the limit covers.
    let roles = [
        ("whole", &ALL[..], Json::Null, [true; 4]),
        (
            "by_path",
            &ALL[..],
            news.clone(),
            [true, true, false, false],
        ),
        (
            "by_term",
            &ALL[..],
            json!({ "sections": ["term:SPORT"] }),
            [false, true, true, false],
        ),
        (
            "polish",
            &ALL[..],
            json!({ "locales": ["pl"] }),
            [false, true, false, true],
        ),
        (
            "both",
            &ALL[..],
            json!({ "sections": ["path:/news-"], "locales": ["pl"] }),
            [false, true, false, false],
        ),
        (
            "either",
            &ALL[..],
            json!({ "sections": ["path:/news-", "term:sport"] }),
            [true, true, true, false],
        ),
        ("reader", &["view"][..], news, [true, true, false, false]),
    ];
    for (name, rights, only, covered) in roles {
        role(&app, name, &grants(rights, only)).await;
        let tag = name.replace('_', "-");
        let d = Status::Draft;
        let items = [
            article(&store, &format!("news-{tag}-en"), "en", &[], d).await,
            article(&store, &format!("news-{tag}-pl"), "pl", &["Sport"], d).await,
            article(&store, &format!("other-{tag}-en"), "en", &["Sport"], d).await,
            article(&store, &format!("other-{tag}-pl"), "pl", &[], d).await,
        ];
        let (c, bearer, _) = account(&app, name).await;
        let may = |a: &str| rights.contains(&a);

        // Lists, counts and search, in the admin and the API.
        let want = covered.iter().filter(|x| **x).count();
        for word in [format!("news-{tag}"), format!("other-{tag}")] {
            let page = c.get(&format!("/admin/content/article/?q={word}")).await;
            page.assert_status(200);
            for (i, yes) in items.iter().zip(covered) {
                let seen = page.text().contains(&format!("Title of {}<", i.slug))
                    || page.text().contains(&format!("/article/{}/", i.id));
                assert_eq!(seen, yes && i.slug.starts_with(&word), "{name}: {}", i.slug);
            }
        }
        let mut total = 0;
        for word in [format!("news-{tag}"), format!("other-{tag}")] {
            let r = c
                .get(&format!(
                    "/api/v1/content/article/?status=all&per_page=1&q={word}"
                ))
                .header("authorization", &bearer)
                .await;
            r.assert_status(200);
            let b: Json = r.json();
            total += b["total"].as_u64().unwrap() as usize;
            assert_eq!(b["pages"], b["total"].as_u64().unwrap().max(1), "{b}");
        }
        assert_eq!(total, want, "{name}: the API's total");

        let token = csrf(&c.get("/admin/content/article/").await);
        for (i, yes) in items.iter().zip(covered) {
            let at = format!("{name}: {}", i.slug);
            let base = format!("/admin/content/article/{}", i.id);
            let seen = if yes { 200 } else { 404 };
            let writes = match (yes, may("edit")) {
                (false, _) => 404,
                (true, true) => 200,
                (true, false) => 403,
            };
            for p in ["/", "/revisions/", "/revisions/1/", "/preview/"] {
                assert_eq!(status(&c, &format!("{base}{p}")).await, seen, "{at} {p}");
            }
            assert_eq!(status(&c, &format!("{base}/delete/")).await, writes, "{at}");
            let inline = format!("{base}/field/summary/");
            assert_eq!(status(&c, &inline).await, writes, "{at}");
            let editor = format!("/admin/editor/article/{}/", i.id);
            assert_eq!(status(&c, &editor).await, seen, "{at}");
            let frame = format!("{editor}frame/");
            assert_eq!(status(&c, &frame).await, seen, "{at}");
            let json_api = format!("/admin/api/items/article/{}/", i.id);
            assert_eq!(status(&c, &json_api).await, seen, "{at}");
            let blocks = c
                .put(&format!("/admin/api/items/article/{}/blocks/", i.id))
                .header("x-csrf-token", &token)
                .json(&json!({ "version": i.version, "fields": { "sections": [] } }))
                .await;
            assert_eq!(blocks.status().as_u16(), writes, "{at}: {}", blocks.text());

            let version = draft_version(&store, i).await.to_string();
            let saved = c
                .post(&format!("{base}/"))
                .form(&[
                    ("_csrf", &token),
                    ("_version", &version),
                    ("summary", "By form."),
                ])
                .await;
            assert_eq!(saved.status().as_u16(), writes, "{at}: {}", saved.text());

            let path = format!("/api/v1/content/article/{}", i.id);
            let get = c.get(&path).header("authorization", &bearer).await;
            assert_eq!(get.status().as_u16(), seen, "{at}");
            let draft = c
                .get(&format!("{path}?draft=true"))
                .header("authorization", &bearer)
                .await;
            assert_eq!(draft.status().as_u16(), writes, "{at}");
            // The type-wide right is asked first, so a reader is told no
            // before the item is looked at.
            let api = if may("edit") { writes } else { 403 };
            let v = draft_version(&store, i).await;
            let r = patch(&c, &bearer, i, v, json!({"fields": {"summary": "By API."}})).await;
            assert_eq!(r.status().as_u16(), api, "{at}: {}", r.text());
            let v = draft_version(&store, i).await;
            let r = patch(&c, &bearer, i, v, json!({"status": "published"})).await;
            assert_eq!(r.status().as_u16(), api, "{at}: {}", r.text());
            let v = draft_version(&store, i).await;
            let r = c
                .delete(&path)
                .header("authorization", &bearer)
                .header("if-match", &format!("\"{v}\""))
                .await;
            let gone = if api == 200 { 204 } else { api };
            assert_eq!(r.status().as_u16(), gone, "{at}: {}", r.text());
            let left = store.get("article", &Key::Id(i.id), None).await.unwrap();
            assert_eq!(left.is_some(), gone != 204, "{at}");
            if let Some(left) = left {
                assert_eq!(left.version, i.version, "{at}: nothing was written");
            }
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn saves_do_not_cross_a_limit() {
    let dir = site("scoped-moves");
    let Some(app) = TestApp::new(&dir).start().await else {
        let _ = std::fs::remove_dir_all(&dir);
        return;
    };
    let store = app.store().expect("a content site").clone();
    let by_path = json!({ "sections": ["path:/news-", "path:/blog-"], "locales": ["en"] });
    role(&app, "news", &grants(&ALL, by_path)).await;
    role(
        &app,
        "sport",
        &grants(&ALL, json!({ "sections": ["term:sport"] })),
    )
    .await;
    let (news, news_api, news_user) = account(&app, "news").await;
    let (sport, sport_api, _) = account(&app, "sport").await;
    let token = csrf(&news.get("/admin/content/article/").await);

    // ----- creating ------------------------------------------------------
    let make = |slug: &str, locale: &str, topics: Json| {
        json!({ "slug": slug, "locale": locale,
                "fields": { "title": "New", "body": "x", "topics": topics } })
    };
    for (c, bearer, body, want, field) in [
        (&news, &news_api, make("news-1", "en", json!([])), 201, ""),
        (
            &news,
            &news_api,
            make("misc-1", "en", json!([])),
            422,
            "slug",
        ),
        (
            &news,
            &news_api,
            make("news-2", "pl", json!([])),
            422,
            "locale",
        ),
        (
            &sport,
            &sport_api,
            make("s-1", "pl", json!(["Sport"])),
            201,
            "",
        ),
        (
            &sport,
            &sport_api,
            make("s-2", "en", json!(["Art"])),
            422,
            "topics",
        ),
    ] {
        let r = c
            .post("/api/v1/content/article/")
            .header("authorization", bearer)
            .json(&body)
            .await;
        assert_eq!(r.status().as_u16(), want, "{body}: {}", r.text());
        if !field.is_empty() {
            let b: Json = r.json();
            assert!(
                b["error"]["fields"][field].is_string() || b.to_string().contains(field),
                "{b}"
            );
        }
    }
    // The admin's form, with the message at the field.
    news.get("/admin/content/article/new/")
        .await
        .assert_status(200);
    for (slug, want) in [("news-form", 200), ("misc-form", 422)] {
        let r = news
            .post("/admin/content/article/new/")
            .form(&[
                ("_csrf", &token),
                ("_slug", slug),
                ("title", "By form"),
                ("body", "x"),
            ])
            .await;
        assert_eq!(r.status().as_u16(), want, "{slug}: {}", r.text());
    }
    let slugs = |items: Vec<Item>| items.into_iter().map(|i| i.slug).collect::<Vec<_>>();
    let all = store
        .list(
            "article",
            &engine_content::store::ListQuery {
                status: None,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let all = slugs(all);
    assert!(all.contains(&"news-form".into()) && !all.iter().any(|s| s.starts_with("misc-")));

    // ----- moving, as a draft and staged over a live page ------------------
    for st in [Status::Draft, Status::Published] {
        let s = st.as_str();
        let i = article(&store, &format!("news-m-{s}"), "en", &["Sport"], st).await;
        // Out of the section: nothing is kept, not even a staged draft.
        let r = patch(
            &news,
            &news_api,
            &i,
            i.version,
            json!({ "slug": format!("misc-{s}") }),
        )
        .await;
        assert_eq!(r.status().as_u16(), 422, "{}", r.text());
        assert_eq!(draft_version(&store, &i).await, i.version);
        let r = patch(
            &sport,
            &sport_api,
            &i,
            i.version,
            json!({"fields": {"topics": []}}),
        )
        .await;
        assert_eq!(r.status().as_u16(), 422, "{}", r.text());
        assert_eq!(draft_version(&store, &i).await, i.version);
        let r = news
            .post(&format!("/admin/content/article/{}/", i.id))
            .form(&[
                ("_csrf", &token),
                ("_version", &i.version.to_string()),
                ("_slug", &format!("misc-{s}")),
            ])
            .await;
        assert_eq!(r.status().as_u16(), 422, "{}", r.text());
        assert_eq!(draft_version(&store, &i).await, i.version);
        // Between two of the role's own sections is no crossing.
        let r = patch(
            &news,
            &news_api,
            &i,
            i.version,
            json!({ "slug": format!("blog-{s}") }),
        )
        .await;
        assert_eq!(r.status().as_u16(), 200, "{}", r.text());
        // Into it: the item can't be reached at all.
        let o = article(&store, &format!("misc-o-{s}"), "en", &[], st).await;
        let r = patch(
            &news,
            &news_api,
            &o,
            o.version,
            json!({ "slug": format!("news-o-{s}") }),
        )
        .await;
        assert_eq!(r.status().as_u16(), 404, "{}", r.text());
    }

    // ----- a restored version may not carry the item out ---------------------
    let i = article(&store, "back", "en", &[], Status::Draft).await;
    let with = Changes::default().set("topics", json!(["Sport"]));
    let i = store
        .update("article", i.id, i.version, &with, &Actor::console())
        .await
        .unwrap();
    let r = sport
        .post(&format!(
            "/admin/content/article/{}/revisions/1/restore/",
            i.id
        ))
        .form(&[
            ("_csrf", &csrf(&sport.get("/admin/content/article/").await)),
            ("_version", &i.version.to_string()),
        ])
        .await;
    assert_eq!(r.status().as_u16(), 422, "{}", r.text());

    // ----- a draft somebody else staged outside the section -------------------
    let i = article(&store, "news-live", "en", &[], Status::Published).await;
    let away = Changes {
        slug: Some("misc-live".into()),
        ..Default::default()
    };
    store
        .save("article", i.id, i.version, &away, &Actor::console())
        .await
        .unwrap();
    let v = draft_version(&store, &i).await;
    let path = format!("/api/v1/content/article/{}", i.id);
    let get = |p: String| news.get(&p).header("authorization", &news_api);
    // The live page is in the section; the draft is not for this role.
    get(path.clone()).await.assert_status(200);
    get(format!("{path}?draft=true")).await.assert_status(404);
    assert_eq!(
        status(&news, &format!("/admin/content/article/{}/", i.id)).await,
        404
    );
    let r = patch(&news, &news_api, &i, v, json!({"status": "published"})).await;
    assert_eq!(r.status().as_u16(), 404, "{}", r.text());

    // ----- an object grant adds rights on its one item, and no way in ----------
    let o = article(&store, "misc-granted", "en", &[], Status::Draft).await;
    engine_auth::objects::grant(
        app.context().auth(),
        "article",
        o.id,
        &engine_auth::objects::Who::User(news_user.id),
        (true, true, false, false),
        "test",
    )
    .await
    .unwrap();
    news.get("/admin/content/article/?q=misc-")
        .await
        .assert_contains("Title of misc-granted")
        .assert_not_contains("misc-o-draft");
    let r = patch(
        &news,
        &news_api,
        &o,
        o.version,
        json!({"fields": {"summary": "Yes"}}),
    )
    .await;
    assert_eq!(r.status().as_u16(), 200, "{}", r.text());
    let v = draft_version(&store, &o).await;
    let r = patch(&news, &news_api, &o, v, json!({"status": "published"})).await;
    assert_eq!(r.status().as_u16(), 403, "{}", r.text());
    let r = patch(&news, &news_api, &o, v, json!({"slug": "news-granted"})).await;
    assert_eq!(r.status().as_u16(), 422, "{}", r.text());
    let r = patch(&news, &news_api, &o, v, json!({"slug": "misc-renamed"})).await;
    assert_eq!(r.status().as_u16(), 200, "{}", r.text());

    // ----- paths without the check refuse the role (chunk 2) --------------------
    let i = article(&store, "news-refused", "en", &[], Status::Draft).await;
    let id = i.id.to_string();
    let post = |path: String, form: Vec<(&'static str, String)>| {
        let (news, token) = (&news, &token);
        async move {
            let mut f: Vec<(&str, &str)> = vec![("_csrf", token)];
            f.extend(form.iter().map(|(k, v)| (*k, v.as_str())));
            let r = news.post(&path).form(&f).no_redirects().await;
            r.status().as_u16()
        }
    };
    let bulk = vec![("action", "publish".to_string()), ("ids", id.clone())];
    let got = post("/admin/content/article/bulk/".into(), bulk).await;
    assert!((400..500).contains(&got), "bulk: {got}");
    let got = post(
        format!("/admin/content/article/{id}/translate/"),
        vec![("locale", "pl".into())],
    )
    .await;
    assert_eq!(got, 403, "translate");
    for p in [
        format!("/admin/content/article/{id}/translations/"),
        "/admin/content/article/import/".into(),
    ] {
        let got = status(&news, &p).await;
        assert!((400..500).contains(&got), "{p}: {got}");
    }
    let now = store.get("article", &Key::Id(i.id), None).await.unwrap();
    assert_eq!(now.unwrap().version, i.version);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_role_form_sets_limits_and_reaches_open_sessions() {
    let dir = site("scoped-form");
    let Some(app) = TestApp::new(&dir).start().await else {
        let _ = std::fs::remove_dir_all(&dir);
        return;
    };
    let store = app.store().expect("a content site").clone();
    role(&app, "desk", &grants(&ALL, Json::Null)).await;
    let out = article(&store, "misc-a", "en", &[], Status::Draft).await;
    let (desk, _, _) = account(&app, "desk").await;
    let url = format!("/admin/content/article/{}/", out.id);
    assert_eq!(status(&desk, &url).await, 200);

    let boss = app.client();
    boss.login_as(&["super_admin"]).await;
    let page = boss.get("/admin/roles/desk/").await;
    page.assert_status(200)
        .assert_contains("only.article.sections")
        .assert_contains("only.article.locale");
    // A section that is not one is refused, at its field.
    let bad = page
        .form_with("only.article.sections")
        .set("only.article.sections", "news")
        .submit()
        .await;
    bad.assert_status(422).assert_contains("s-article-error");
    assert_eq!(status(&desk, &url).await, 200, "nothing was saved");
    page.form_with("only.article.sections")
        .set("only.article.sections", " path:/news- \n\nterm:sport")
        .submit()
        .await
        .assert_status(200);
    let saved = app.context().auth().role("desk").await.unwrap().unwrap();
    let only = saved.grants.types["article"].only.clone().unwrap();
    assert_eq!(only.sections, ["path:/news-", "term:sport"]);
    // The open session is limited at its next request.
    assert_eq!(status(&desk, &url).await, 404);
    // Saving the form again as it is keeps the limit.
    boss.get("/admin/roles/desk/")
        .await
        .form_with("only.article.sections")
        .submit()
        .await
        .assert_status(200);
    let again = app.context().auth().role("desk").await.unwrap().unwrap();
    assert_eq!(again.grants, saved.grants);
    // The audit log has the change with its limits.
    boss.get("/admin/audit/?type=role")
        .await
        .assert_status(200)
        .assert_contains("path:/news-");
    let _ = std::fs::remove_dir_all(&dir);
}
