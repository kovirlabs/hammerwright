//! Roles limited to sections and languages (DECISIONS.md, "Roles limited
//! to sections and languages"), through HTTP on the cms example with
//! articles in English and Polish: the matrix of role, section, language
//! and action for the admin and the API, by direct address and in lists,
//! counts and search; saves that would cross a limit; staged drafts; object
//! grants; the role form, its audit row and open sessions; the paths
//! that take many items (bulk, CSV, translations, XLIFF, releases, library
//! copies); workflow steps and who hears of them; and that every admin and
//! API route declares its check (`scoped_routes.txt`). Skipped without ENGINE_TEST_DATABASE_URL.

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
            &Actor::system("test"),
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
    // Somebody whose role lets them manage roles can't change what their
    // own allows, only others'.
    let g = serde_json::from_value(json!({ "users": true })).unwrap();
    role(&app, "people", &g).await;
    let (people, _, _) = account(&app, "people").await;
    for (name, answer) in [("people", 422), ("desk", 200)] {
        let page = people.get(&format!("/admin/roles/{name}/")).await;
        let r = page
            .form_with("only.article.sections")
            .set("taxonomy", "true")
            .submit()
            .await;
        r.assert_status(answer);
        assert_eq!(r.text().contains("a role you hold"), answer == 422);
        let r = app.context().auth().role(name).await.unwrap().unwrap();
        assert_eq!(r.grants.taxonomy, answer == 200, "{name}");
    }
    // The audit log has the change with its limits.
    boss.get("/admin/audit/?type=role")
        .await
        .assert_status(200)
        .assert_contains("path:/news-");
    let _ = std::fs::remove_dir_all(&dir);
}

/// `f` posted with the client's CSRF token: the status and the page.
async fn post(c: &Client, token: &str, path: &str, f: &[(&str, &str)]) -> (u16, String) {
    let mut form = vec![("_csrf", token)];
    form.extend_from_slice(f);
    let r = c.post(path).form(&form).no_redirects().await;
    (r.status().as_u16(), r.text().to_string())
}

/// A file uploaded to `path`.
async fn upload(c: &Client, token: &str, path: &str, file: &str, dry: bool) -> (u16, String) {
    let mut body =
        format!("--XX\r\ncontent-disposition: form-data; name=\"_csrf\"\r\n\r\n{token}\r\n");
    if dry {
        body.push_str("--XX\r\ncontent-disposition: form-data; name=\"dry_run\"\r\n\r\n1\r\n");
    }
    body.push_str(&format!(
        "--XX\r\ncontent-disposition: form-data; name=\"file\"; filename=\"f\"\r\n\
         content-type: application/octet-stream\r\n\r\n{file}\r\n--XX--\r\n"
    ));
    let r = c
        .post(path)
        .body(body, "multipart/form-data; boundary=XX")
        .no_redirects()
        .await;
    (r.status().as_u16(), r.text().to_string())
}

async fn now(store: &Store, i: &Item) -> Item {
    let w = store.working("article", &Key::Id(i.id)).await.unwrap();
    w.unwrap().draft().clone()
}

async fn by_slug(store: &Store, slug: &str, locale: &str) -> Option<Item> {
    store.get_in("article", slug, locale, None).await.unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn paths_with_many_items_decide_each() {
    let dir = site("scoped-many");
    let Some(app) = TestApp::new(&dir).start().await else {
        let _ = std::fs::remove_dir_all(&dir);
        return;
    };
    let store = app.store().expect("a content site").clone();
    let section = json!({ "sections": ["path:/news-"] });
    role(&app, "news", &grants(&ALL, section)).await;
    role(&app, "all", &grants(&ALL, Json::Null)).await;
    let english = json!({ "sections": ["path:/news-"], "locales": ["en"] });
    role(&app, "english", &grants(&ALL, english)).await;
    let (news, _, _) = account(&app, "news").await;
    let (all, _, _) = account(&app, "all").await;
    let (english, _, _) = account(&app, "english").await;
    let token = csrf(&news.get("/admin/content/article/").await);
    let all_token = csrf(&all.get("/admin/content/article/").await);
    let en_token = csrf(&english.get("/admin/content/article/").await);
    let ours = article(&store, "news-ours", "en", &[], Status::Draft).await;
    let other = article(&store, "blog-other", "en", &[], Status::Draft).await;
    let (id, oid) = (ours.id.to_string(), other.id.to_string());
    const SECRET: &str = "Title of blog-other";

    // ----- bulk actions ------------------------------------------------------
    let bulk = "/admin/content/article/bulk/";
    let both = [("ids", id.as_str()), ("ids", oid.as_str())];
    let act = |f: &[(&'static str, &'static str)]| [&both[..], f].concat();
    let (st, page) = post(&news, &token, bulk, &act(&[("action", "delete")])).await;
    assert_eq!(st, 200);
    assert!(page.contains("Title of news-ours") && !page.contains(SECRET));
    let f = act(&[("action", "set"), ("field", "summary"), ("value", "Set.")]);
    let (st, page) = post(&news, &token, bulk, &f).await;
    assert_eq!(st, 422, "one of them failed");
    assert!(page.contains("Not permitted") && !page.contains(SECRET));
    assert_eq!(now(&store, &ours).await.fields["summary"], "Set.");
    assert_eq!(now(&store, &other).await.version, other.version);
    let (_, page) = post(&news, &token, bulk, &act(&[("action", "publish")])).await;
    assert!(!page.contains(SECRET));
    assert_eq!(now(&store, &ours).await.status, Status::Published);
    assert_eq!(now(&store, &other).await.status, Status::Draft);
    // A draft somebody else staged outside the section is not theirs.
    let ch = Changes {
        slug: Some("blog-moved".into()),
        ..Default::default()
    };
    let moved = article(&store, "news-moved", "en", &[], Status::Published).await;
    store
        .save("article", moved.id, moved.version, &ch, &Actor::console())
        .await
        .unwrap();
    let staged = draft_version(&store, &moved).await;
    let mid = moved.id.to_string();
    let f = [("action", "delete"), ("confirm", "yes"), ("ids", &mid)];
    assert_eq!(post(&news, &token, bulk, &f).await.0, 422);
    assert_eq!(draft_version(&store, &moved).await, staged);

    // ----- CSV -----------------------------------------------------------------
    let csv = news.get("/admin/content/article/export.csv").await;
    csv.assert_contains("news-ours").assert_not_contains(SECRET);
    let rows = format!(
        "id,slug,title,body\n{id},,Ours again,Text\n{oid},,Taken,Text\n\
         ,news-row,A row,Text\n,blog-row,Astray,Text\n"
    );
    let import = "/admin/content/article/import/";
    news.get(import).await.assert_status(200);
    let (st, page) = upload(&news, &token, import, &rows, false).await;
    assert_eq!(st, 422);
    assert!(!page.contains(SECRET));
    assert_eq!(now(&store, &ours).await.fields["title"], "Ours again");
    assert_eq!(now(&store, &other).await.version, other.version);
    assert!(by_slug(&store, "news-row", "en").await.is_some());
    assert!(by_slug(&store, "blog-row", "en").await.is_none());

    // ----- translations ----------------------------------------------------------
    let make = |i: &str| format!("/admin/content/article/{i}/translate/");
    let pl = [("locale", "pl")];
    let (st, _) = post(&news, &token, &make(&oid), &pl).await;
    assert_eq!(st, 404, "a source outside the limits");
    let (st, _) = post(&english, &en_token, &make(&id), &pl).await;
    assert_eq!(st, 422, "a language outside the limits");
    assert!(by_slug(&store, "news-ours", "pl").await.is_none());
    assert_eq!(post(&news, &token, &make(&id), &pl).await.0, 303);
    let polish = by_slug(&store, "news-ours", "pl").await.expect("made");
    post(&all, &all_token, &make(&oid), &pl).await;
    let other_pl = by_slug(&store, "blog-other", "pl").await.expect("made");
    let link = format!("/admin/content/article/{}/", polish.id);
    for page in ["", "translations/"] {
        let path = format!("/admin/content/article/{id}/{page}");
        news.get(&path).await.assert_contains(&link);
        english.get(&path).await.assert_not_contains(&link);
    }
    let list = news.get("/admin/translations/").await;
    list.assert_status(200)
        .assert_contains("Title of news-ours");
    list.assert_not_contains(SECRET);

    // ----- XLIFF -------------------------------------------------------------------
    let export = "/admin/translations/export/?lang=pl&select=all";
    let theirs = news.get(export).await;
    theirs
        .assert_status(200)
        .assert_contains("Title of news-ours");
    theirs.assert_not_contains(SECRET);
    let whole = all.get(export).await;
    whole.assert_contains(SECRET);
    // One item outside the limits refuses the whole file, unnamed.
    let import = "/admin/translations/import/";
    let file = whole
        .text()
        .replace("Title of news-ours</target>", "Nasze</target>")
        .replace("Title of blog-other</target>", "Cudze</target>");
    let (st, page) = upload(&news, &token, import, &file, false).await;
    assert_eq!(st, 422, "{page}");
    assert!(!page.contains(SECRET) && !page.contains("Nasze"));
    let file = theirs
        .text()
        .replace("Title of news-ours</target>", "Nasze</target>");
    let (st, page) = upload(&news, &token, import, &file, false).await;
    assert_eq!(st, 200, "{page}");
    let at = page.find("name=\"token\" value=\"").expect("a token") + 20;
    let t = page[at..].split('"').next().unwrap();
    let apply = "/admin/translations/import/apply/";
    let (st, page) = post(&news, &token, apply, &[("token", t)]).await;
    assert_eq!(st, 303, "{page}");
    assert_eq!(now(&store, &polish).await.fields["title"], "Nasze");
    assert_eq!(now(&store, &other_pl).await.version, other_pl.version);

    // ----- a library's copies ------------------------------------------------------
    let cell = "00000000-0000-4000-8000-000000000001";
    engine_db::query(format!(
        "INSERT INTO engine_share_libraries (cell, name, offered_key) VALUES ('{cell}', 'Lib', 'k')"
    ))
    .execute(app.db())
    .await
    .unwrap();
    for i in [&ours, &other] {
        engine_db::query(format!(
            "INSERT INTO engine_share_items (library, item_type, slug, item_id, fields)
             VALUES ('{cell}', 'article', '{}', {}, '{{\"title\": \"Theirs\"}}')",
            i.slug, i.id
        ))
        .execute(app.db())
        .await
        .unwrap();
    }
    let page = news.get("/admin/sharing/").await;
    page.assert_status(200)
        .assert_contains("news-ours")
        .assert_not_contains("blog-other");
    let copy = format!("/admin/sharing/article/{id}/");
    assert_eq!(status(&news, &copy).await, 200);
    engine_db::query("DELETE FROM engine_share_libraries")
        .execute(app.db())
        .await
        .unwrap();

    // ----- where a file is used ------------------------------------------------------
    let media: i64 = engine_db::query(
        "INSERT INTO engine_media (name, ext, mime, bytes, sha256)
         VALUES ('plan', 'pdf', 'application/pdf', 1, 'x') RETURNING id",
    )
    .scalar(app.db())
    .await
    .unwrap();
    engine_db::query(
        "INSERT INTO engine_media_usage (content_type, item_id, media_id, field)
         SELECT 'article', unnest($1::bigint[]), $2, 'cover'",
    )
    .bind(vec![ours.id, other.id])
    .bind(media)
    .execute(app.db())
    .await
    .unwrap();
    let page = news.get(&format!("/admin/media/{media}/")).await;
    page.assert_status(200)
        .assert_contains(&format!("/admin/content/article/{id}/"))
        .assert_not_contains(&format!("/admin/content/article/{oid}/"))
        .assert_not_contains(SECRET);

    // ----- releases --------------------------------------------------------------------
    let (st, _) = post(&all, &all_token, "/admin/releases/", &[("name", "June")]).await;
    assert_eq!(st, 303);
    let rel = "/admin/releases/1/";
    let add = |i: &'static str| [("action", "add"), ("type", "article"), ("item", i)];
    let fresh = article(&store, "news-fresh", "en", &[], Status::Draft).await;
    assert_eq!(post(&all, &all_token, rel, &add("blog-other")).await.0, 303);
    let (st, page) = post(&news, &token, rel, &add("blog-other")).await;
    assert_eq!(st, 404, "as one that does not exist");
    assert!(!page.contains(SECRET));
    assert_eq!(post(&news, &token, rel, &add("news-fresh")).await.0, 303);
    let page = news.get(rel).await;
    page.assert_status(200)
        .assert_contains("Title of news-fresh")
        .assert_contains(&format!("article #{oid}"))
        .assert_not_contains(SECRET);
    let member = |i: i64| {
        let db = app.db().clone();
        async move {
            let sql = "SELECT id FROM engine_release_items WHERE item_id = $1";
            let m: Option<i64> = engine_db::query(sql).bind(i).scalar_opt(&db).await.unwrap();
            m.map(|m| m.to_string())
        }
    };
    let remove = |m: &str| [("action", "remove".to_string()), ("member", m.to_string())];
    let theirs = member(other.id).await.unwrap();
    let f = remove(&theirs);
    let f: Vec<(&str, &str)> = f.iter().map(|(k, v)| (*k, v.as_str())).collect();
    assert_eq!(post(&news, &token, rel, &f).await.0, 403);
    assert!(member(other.id).await.is_some());
    for a in ["publish", "schedule", "rollback", "unpublish_at", "embargo"] {
        assert_eq!(
            post(&news, &token, rel, &[("action", a)]).await.0,
            403,
            "{a}"
        );
    }
    // The whole-site preview shows every member, so it is all or nothing.
    assert_eq!(status(&news, &format!("{rel}preview/")).await, 403);
    let mine = member(fresh.id).await.unwrap();
    let f = remove(&mine);
    let f: Vec<(&str, &str)> = f.iter().map(|(k, v)| (*k, v.as_str())).collect();
    assert_eq!(post(&news, &token, rel, &f).await.0, 303);
    assert!(member(fresh.id).await.is_none());

    // ----- every route about one item ------------------------------------------------
    let (c, bearer, _) = account(&app, "news").await;
    for (kind, route) in declared().into_iter().filter(|(k, _)| *k == "item") {
        let path = route
            .replace("{ty}", "article")
            .replace("{type}", "article")
            .replace("{field}", "summary")
            .replace("{version}", "1")
            .replace("{grant}", "1")
            .replace("{key}", &oid)
            .replace("{id}", &oid);
        let get = c.get(&path).header("authorization", &bearer).no_redirects();
        let got = get.await;
        let form = [("_csrf", token.as_str()), ("_version", "1")];
        let sent = news.post(&path).form(&form).no_redirects().await;
        for r in [got, sent] {
            let st = r.status().as_u16();
            assert!([403, 404, 405, 415].contains(&st), "{kind} {route}: {st}");
            r.assert_not_contains(SECRET);
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// `scoped_routes.txt`: each route and how it holds a role to its limits.
fn declared() -> Vec<(&'static str, &'static str)> {
    include_str!("scoped_routes.txt")
        .lines()
        .filter(|l| !l.starts_with('#') && !l.is_empty())
        .map(|l| l.split_once(' ').expect("`kind route`"))
        .map(|(k, r)| (k, r.trim()))
        .collect()
}

/// The routes in the admin's source: every `.route("…"`.
fn admin_routes(dir: &Path, out: &mut Vec<String>) {
    for e in std::fs::read_dir(dir).unwrap() {
        let p = e.unwrap().path();
        if p.is_dir() {
            admin_routes(&p, out);
            continue;
        }
        let s = std::fs::read_to_string(&p).unwrap();
        for part in s.split(".route(").skip(1) {
            let route = part.trim_start().strip_prefix('"');
            let route = route.and_then(|r| r.split('"').next());
            let route = route.unwrap_or_else(|| {
                panic!("{}: write a route's path in its `.route(`", p.display())
            });
            out.push(route.to_string());
        }
    }
}

/// A new admin or API route has to say how it holds a role to its sections
/// and languages before this passes; `paths_with_many_items_decide_each`
/// then probes the ones about one item.
#[test]
fn every_route_declares_its_permission_check() {
    let mut routes = Vec::new();
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("../engine-admin/src");
    admin_routes(&src, &mut routes);
    routes.extend(engine_api::openapi::ENDPOINTS.iter().map(|e| e.path.into()));
    routes.sort();
    routes.dedup();
    let mut known: Vec<String> = declared().iter().map(|(_, r)| r.to_string()).collect();
    known.sort();
    let undeclared: Vec<_> = routes.iter().filter(|r| !known.contains(r)).collect();
    assert!(
        undeclared.is_empty(),
        "add to scoped_routes.txt: {undeclared:?}"
    );
    let gone: Vec<_> = known.iter().filter(|r| !routes.contains(r)).collect();
    assert!(gone.is_empty(), "no longer routes: {gone:?}");
    for (kind, route) in declared() {
        assert!(["item", "items", "site"].contains(&kind), "{route}: {kind}");
        // A path that names an item of a type is about that item.
        let one = ["{ty}/{", "{type}/{"].iter().any(|p| route.contains(p));
        assert_eq!(one, kind == "item", "{route}: {kind}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn workflow_steps_are_for_people_whose_limits_cover_the_item() {
    let dir = site("scoped-steps");
    let Some(app) = TestApp::new(&dir).start().await else {
        let _ = std::fs::remove_dir_all(&dir);
        return;
    };
    let store = app.store().expect("a content site").clone();
    let only = |s: &str| json!({ "sections": [s] });
    role(
        &app,
        "writer",
        &grants(&["view", "create", "edit"], Json::Null),
    )
    .await;
    role(&app, "desk", &grants(&ALL, only("path:/news-"))).await;
    role(&app, "blogs", &grants(&ALL, only("path:/blog-"))).await;
    let (writer, _, _) = account(&app, "writer").await;
    let (desk, _, desk_user) = account(&app, "desk").await;
    let (_, _, blogger) = account(&app, "blogs").await;
    let token = csrf(&writer.get("/admin/content/article/").await);
    let desk_token = csrf(&desk.get("/admin/content/article/").await);

    // Without a definition: whoever may publish the item is told.
    let news = article(&store, "news-one", "en", &[], Status::Draft).await;
    let blog = article(&store, "blog-one", "en", &[], Status::Draft).await;
    let review = |i: &Item| format!("/admin/content/article/{}/review/", i.id);
    let told = || {
        let mut to: Vec<String> = app.mail().iter().map(|m| m.to.to_string()).collect();
        to.sort();
        to
    };
    // The sign-ins' own mail first.
    app.run_jobs().await;
    app.clear_mail();
    let submit = [("action", "submit")];
    assert_eq!(post(&writer, &token, &review(&blog), &submit).await.0, 303);
    app.run_jobs().await;
    let to = told();
    assert!(to.iter().any(|m| m.contains(&blogger.email)), "{to:?}");
    assert!(!to.iter().any(|m| m.contains(&desk_user.email)), "{to:?}");

    // A step for the desk, on every article.
    engine_db::query(
        "WITH d AS (INSERT INTO engine_workflow_def (item_type, section, name, quality)
             VALUES ('article', '', 'Desk', '') RETURNING id)
         INSERT INTO engine_workflow_step (def_id, position, name, role, quorum, due_hours)
         SELECT id, 1, 'Sign-off', 'desk', 1, 24 FROM d",
    )
    .execute(app.db())
    .await
    .unwrap();
    app.clear_mail();
    let blog2 = article(&store, "blog-two", "en", &[], Status::Draft).await;
    assert_eq!(post(&writer, &token, &review(&blog2), &submit).await.0, 303);
    app.run_jobs().await;
    assert_eq!(told(), Vec::<String>::new(), "nobody may act on it");
    assert_eq!(post(&writer, &token, &review(&news), &submit).await.0, 303);
    app.run_jobs().await;
    let to = told();
    assert_eq!(to.len(), 1, "{to:?}");
    assert!(to[0].contains(&desk_user.email), "{to:?}");

    // The queue, in as many queries however many wait, and the decision.
    let queue = desk.get("/admin/review/").await;
    queue
        .assert_contains("Title of news-one")
        .assert_not_contains("Title of blog-")
        .assert_no_n_plus_one();
    let approve = [("action", "approve"), ("_version", "1")];
    let (st, _) = post(&desk, &desk_token, &review(&blog2), &approve).await;
    assert_eq!(st, 404, "the step names the role; the item is not theirs");
    assert_eq!(now(&store, &blog2).await.status, Status::Draft);

    // Overdue: only who can act hears of it.
    app.clear_mail();
    engine_db::query("UPDATE engine_workflow SET due_at = now() - interval '1 hour'")
        .execute(app.db())
        .await
        .unwrap();
    let auth = app.context().auth();
    let (_, late) = engine_admin::workflow::due_notices(&store, auth)
        .await
        .unwrap();
    assert_eq!(late, 3);
    app.run_jobs().await;
    let to = told();
    assert_eq!(to.len(), 1, "{to:?}");
    assert!(to[0].contains(&desk_user.email), "{to:?}");

    let (st, page) = post(&desk, &desk_token, &review(&news), &approve).await;
    // A site without the page's quality checks set up answers 503 here; what
    // matters is that the step was theirs to decide.
    assert!(![403, 404].contains(&st), "{st}: {page}");

    // The definitions page warns of a step nobody can complete.
    let admin = app.client();
    admin.login_as(&["admin"]).await;
    let page = admin.get("/admin/workflows/").await;
    page.assert_status(200)
        .assert_not_contains("Nobody can complete this step");
    engine_db::query("UPDATE engine_workflow_def SET section = 'path:/blog-'")
        .execute(app.db())
        .await
        .unwrap();
    let page = admin.get("/admin/workflows/").await;
    page.assert_contains("Nobody can complete this step");
    let _ = std::fs::remove_dir_all(&dir);
}
