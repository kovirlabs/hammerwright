//! Internationalisation (DECISIONS.md, "Internationalisation"), driven
//! in-process on the cms example made multilingual (English, Polish and an
//! Arabic sample) with the test client on PostgreSQL:
//!
//! * a translatable type made so by `engine types sync`; a translation is
//!   its own item in a translation group, with its own slug in its own
//!   language, its own audit rows and webhook body carrying `locale` and
//!   `group`;
//! * published output per language: Polish pages under `/pl/` at their
//!   translated paths, `hreflang` alternates with `x-default`, `lang` and
//!   `dir`, a sitemap per language, a feed per language;
//! * the admin: translations side by side, making a translation, the
//!   "out of date" mark, the admin in Spanish and in Arabic (`dir="rtl"`);
//! * a search page per language; a slug change redirecting within its
//!   language;
//! * the language switcher's cookie, never read by published pages.
//!
//! Skipped without ENGINE_TEST_DATABASE_URL.

#![cfg(all(feature = "testing", feature = "app"))]

use std::path::{Path, PathBuf};

use engine_cli::testing::TestApp;
use engine_content::store::{Actor, ActorKind, Changes, Status, TranslationState};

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

/// The cms example in three languages, articles translatable.
fn site() -> PathBuf {
    site_with("i18n", "")
}

/// The test site, in its own folder `name`, with `i18n` added to its
/// `[i18n]` table.
fn site_with(name: &str, i18n: &str) -> PathBuf {
    let from = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/cms-site");
    let dir = std::env::temp_dir().join(format!("hammerwright-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    copy(&from, &dir);
    let mut toml = std::fs::read_to_string(dir.join("site.toml")).unwrap();
    toml = toml.replacen(
        "\n[database]\n",
        &format!(
            "\n[i18n]\nlocales = [\"en\", \"pl\", \"ar\"]\ntime_zone = \"Europe/Warsaw\"\n{i18n}\n[database]\n"
        ),
        1,
    );
    // Polish articles live at /pl/artykuly/{slug}/.
    toml = toml.replacen(
        "[[routes]]\npath = \"/articles/{slug}/\"\ntype = \"article\"\ntemplate = \"article.html\"\n",
        "[[routes]]\npath = \"/articles/{slug}/\"\ntype = \"article\"\ntemplate = \"article.html\"\n\
         [routes.paths]\npl = \"/artykuly/{slug}/\"\n",
        1,
    );
    std::fs::write(dir.join("site.toml"), toml).unwrap();
    let t = std::fs::read_to_string(dir.join("types/article.toml")).unwrap();
    std::fs::write(
        dir.join("types/article.toml"),
        t.replacen(
            "label = \"Article\"",
            "label = \"Article\"\ntranslatable = true",
            1,
        ),
    )
    .unwrap();
    std::fs::create_dir_all(dir.join("locales")).unwrap();
    std::fs::write(dir.join("locales/pl.ftl"), "site-hello = Dzień dobry\n").unwrap();
    // The migration that makes articles translatable, as `engine types
    // sync` writes it.
    let reg = engine_content::types::Registry::load(&dir).unwrap();
    let out = engine_content::schema::sync(&dir, &reg, Default::default()).unwrap();
    assert!(
        out.plan
            .summary
            .iter()
            .any(|s| s.contains("translatable `article`")),
        "{:?}",
        out.plan
    );
    dir
}

fn read(app: &TestApp, rel: &str) -> String {
    std::fs::read_to_string(app.site().join("public").join(rel)).unwrap_or_default()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn translated_content_urls_admin_and_search() {
    let dir = site();
    let Some(app) = TestApp::new(&dir).start().await else {
        let _ = std::fs::remove_dir_all(&dir);
        return;
    };
    let store = app.store().expect("a content site").clone();
    let visitor = app.client();
    // Translating is content work: an editor's (R14).
    let editor = app.client();
    editor.login_as(&["editor"]).await;
    let actor = Actor::new(ActorKind::Cli, Some("i18n test".into()));

    // ----- a translation is its own item in the source's group ----------
    let en = app
        .factory("article")
        .set("title", "Forging a hook")
        .set("body", "Heat the iron until it glows.")
        .slug("forging-a-hook")
        .create()
        .await;
    let en_id = en["id"].as_i64().unwrap();
    let source = store
        .get("article", &engine_content::Key::Id(en_id), None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(source.locale.as_deref(), Some("en"));
    assert_eq!(source.group, Some(en_id));
    let pl = store
        .create_translation("article", en_id, "pl", &actor)
        .await
        .unwrap();
    assert_eq!(pl.locale.as_deref(), Some("pl"));
    assert_eq!(pl.group, Some(en_id));
    assert_eq!(pl.status, Status::Draft);
    assert_eq!(pl.source_version, Some(source.version));
    // The same slug is free in another language; a second Polish one is
    // not.
    assert_eq!(pl.slug, "forging-a-hook");
    let again = store
        .create_translation("article", en_id, "pl", &actor)
        .await;
    assert!(again.is_err(), "one translation per language");
    let pl = store
        .update(
            "article",
            pl.id,
            pl.version,
            &Changes {
                fields: vec![
                    ("title".into(), "Kucie haka".into()),
                    ("body".into(), "Rozgrzej żelazo do czerwoności.".into()),
                ],
                slug: Some("kucie-haka".into()),
                status: Some(Status::Published),
                ..Default::default()
            },
            &actor,
        )
        .await
        .unwrap();
    // Each translation is audited on its own, with its language and group.
    let (locale, group): (Option<String>, Option<String>) = {
        let row = engine_db::query(
            "SELECT locale, translation_group FROM engine_audit \
             WHERE object_type = 'article' AND object_id = $1 AND action = 'publish'",
        )
        .bind(pl.id.to_string())
        .row_opt(app.db())
        .await
        .unwrap()
        .expect("an audit row");
        (
            row.get("locale").unwrap(),
            row.get("translation_group").unwrap(),
        )
    };
    assert_eq!(locale.as_deref(), Some("pl"));
    assert_eq!(group, Some(en_id.to_string()));

    // ----- published output per language ---------------------------------
    let report = app.publish().await.expect("publishes");
    assert!(report.errors.is_empty(), "{report:?}");
    let en_page = read(&app, "articles/forging-a-hook/index.html");
    assert!(
        en_page.contains("<html lang=\"en\" dir=\"ltr\">"),
        "{en_page}"
    );
    assert!(
        en_page.contains(
            "<link rel=\"alternate\" hreflang=\"pl\" href=\"https://cms.example.org/pl/artykuly/kucie-haka/\">"
        ),
        "{en_page}"
    );
    assert!(en_page.contains(
        "<link rel=\"alternate\" hreflang=\"x-default\" href=\"https://cms.example.org/articles/forging-a-hook/\">"
    ));
    let pl_page = read(&app, "pl/artykuly/kucie-haka/index.html");
    assert!(
        pl_page.contains("<html lang=\"pl\" dir=\"ltr\">"),
        "{pl_page}"
    );
    assert!(pl_page.contains("Kucie haka"), "{pl_page}");
    assert!(
        pl_page.contains("Skip to content"),
        "Polish is not one of the engine's languages: its own text is English"
    );
    assert!(pl_page.contains("hreflang=\"en\""), "{pl_page}");
    // Not translated into Arabic: no Arabic page, and no Arabic alternate.
    assert!(
        !app.site()
            .join("public/ar/articles/forging-a-hook")
            .exists()
    );
    assert!(!en_page.contains("hreflang=\"ar\""));
    // A plain route exists in every language: in Arabic, right to left.
    // (The home page is Markdown, `_index.md`: English only.)
    let ar_topics = read(&app, "ar/topics/index.html");
    assert!(
        ar_topics.contains("<html lang=\"ar\" dir=\"rtl\">"),
        "{ar_topics}"
    );
    assert!(!app.site().join("public/ar/index.html").exists());
    // Lists in each language list that language's items.
    let pl_list = read(&app, "pl/articles/index.html");
    assert!(pl_list.contains("Kucie haka"), "{pl_list}");
    assert!(!pl_list.contains("Forging a hook"), "{pl_list}");
    assert!(read(&app, "articles/index.html").contains("Forging a hook"));
    // Sitemaps per language, feeds per language.
    let index = read(&app, "sitemap.xml");
    assert!(index.contains("<sitemapindex"), "{index}");
    assert!(index.contains("https://cms.example.org/sitemap-pl.xml"));
    let pl_map = read(&app, "sitemap-pl.xml");
    assert!(
        pl_map.contains("https://cms.example.org/pl/artykuly/kucie-haka/"),
        "{pl_map}"
    );
    assert!(!pl_map.contains("forging-a-hook"), "{pl_map}");
    let pl_feed = read(&app, "pl/articles/feed.xml");
    assert!(pl_feed.contains("Kucie haka"), "{pl_feed}");
    assert!(!pl_feed.contains("Forging a hook"), "{pl_feed}");

    // ----- published pages never vary on the visitor's language -----------
    let page = visitor
        .get("/articles/forging-a-hook/")
        .header("Accept-Language", "pl")
        .await;
    page.assert_status(200).assert_contains("Forging a hook");
    assert!(
        page.header("vary")
            .is_none_or(|v| !v.contains("Accept-Language"))
    );
    // The switcher keeps the choice in a cookie and goes on.
    let r = visitor
        .get("/_engine/lang/?set=pl&next=/pl/")
        .no_redirects()
        .await;
    assert_eq!(r.status(), 303);
    assert_eq!(r.header("location"), Some("/pl/"));
    assert_eq!(visitor.cookie("hammerwright_lang").as_deref(), Some("pl"));
    visitor
        .get("/_engine/lang/?set=xx&next=/")
        .no_redirects()
        .await
        .assert_status(400);

    // ----- the admin -------------------------------------------------------
    let edit = editor
        .get(&format!("/admin/content/article/{en_id}/"))
        .await;
    edit.assert_status(200)
        .assert_contains("Translations")
        .assert_contains("Translate into العربية");
    // The source changes: its Polish translation is out of date until
    // marked up to date.
    let src = store
        .get("article", &engine_content::Key::Id(en_id), None)
        .await
        .unwrap()
        .unwrap();
    store
        .update(
            "article",
            en_id,
            src.version,
            &Changes::default().set("summary", "How to forge a hook."),
            &actor,
        )
        .await
        .unwrap();
    let pl_edit = editor
        .get(&format!("/admin/content/article/{}/", pl.id))
        .await;
    pl_edit
        .assert_status(200)
        .assert_contains("out of date")
        .assert_contains("name=\"_up_to_date\"");
    let side = editor
        .get(&format!("/admin/content/article/{en_id}/translations/"))
        .await;
    side.assert_status(200)
        .assert_contains("Kucie haka")
        .assert_contains("Forging a hook")
        .assert_contains("out of date");
    // Making the Arabic translation through the admin.
    let form = edit.form_with("locale");
    let made = form.set("locale", "ar").submit().await;
    made.assert_status(200).assert_contains("dir=\"rtl\"");
    // The admin in Polish, and in Arabic (right to left).
    editor
        .get("/_engine/lang/?set=es&next=/admin/")
        .await
        .assert_status(200)
        .assert_contains("<html lang=\"es\" dir=\"ltr\">")
        .assert_contains("Ver el sitio");
    editor
        .get("/_engine/lang/?set=ar&next=/admin/")
        .await
        .assert_status(200)
        .assert_contains("<html lang=\"ar\" dir=\"rtl\">")
        .assert_contains("عرض الموقع");
    // The "updated" times in the admin's language too, French and Arabic
    // (right to left), in the site's zone, written on the server.
    for (tag, dir) in [("fr", "ltr"), ("ar", "rtl")] {
        let list = editor
            .get(&format!(
                "/_engine/lang/?set={tag}&next=/admin/content/article/"
            ))
            .await;
        let item = editor
            .get(&format!("/admin/content/article/{en_id}/"))
            .await;
        for page in [&list, &item] {
            page.assert_status(200)
                .assert_contains(&format!("<html lang=\"{tag}\" dir=\"{dir}\">"));
            let (at, shown) = first_time(page.text()).expect("an updated time");
            let when = engine_core::i18n::format::parse_when(&at).expect("a time");
            let waw = engine_core::i18n::format::zone("Europe/Warsaw").unwrap();
            let fmt = |t: &str| {
                engine_core::i18n::format::datetime(
                    engine_core::i18n::data::for_tag(t),
                    &when,
                    &waw,
                    "medium",
                    true,
                )
            };
            assert_eq!(shown, fmt(tag), "{tag}: {at}");
            assert_ne!(shown, fmt("en"), "{tag}: still English");
            // Kept as written: TagAction would rewrite it in the browser's
            // language otherwise.
            page.assert_contains(&format!(
                "<time datetime=\"{at}\" data-tagaction=\"off\">{shown}</time>"
            ));
        }
    }
    let _ = editor.get("/_engine/lang/?set=en&next=/admin/").await;

    // ----- the search page in each language (the index per language is
    // tested in engine-search's own tests) ---------------------------------
    visitor
        .get("/pl/search/?q=iron")
        .await
        .assert_status(200)
        .assert_contains("<html lang=\"pl\"");

    // ----- a slug change redirects within its language ---------------------
    let cur = store
        .get("article", &engine_content::Key::Id(pl.id), None)
        .await
        .unwrap()
        .unwrap();
    store
        .update(
            "article",
            pl.id,
            cur.version,
            &Changes {
                slug: Some("kucie-haczyka".into()),
                ..Default::default()
            },
            &actor,
        )
        .await
        .unwrap();
    let to: Option<String> =
        engine_db::query("SELECT to_url FROM engine_redirects WHERE from_path = $1")
            .bind("/pl/artykuly/kucie-haka/")
            .scalar_opt(app.db())
            .await
            .unwrap();
    assert_eq!(to.as_deref(), Some("/pl/artykuly/kucie-haczyka/"));

    // ----- doctor: languages and what they lack -----------------------------
    let i18n = engine_core::i18n::I18n::for_site(
        &engine_core::builder::load_config(app.site()).unwrap().0,
        Some(app.site()),
    );
    assert!(
        i18n.missing("es")
            .contains(&"admin-notice-form-saved".to_string())
    );
    assert!(!i18n.missing("es").contains(&"skip-to-content".to_string()));
    // Polish has only the site's own messages.
    assert!(i18n.missing("pl").contains(&"skip-to-content".to_string()));
    drop(app);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The first `<time datetime="…">…</time>` of a page: the attribute and
/// the text shown (unescaped enough for dates: `&amp;` is all they hold).
/// Language fallbacks (`[i18n] fallback_pages`) and the translation
/// status page: a missing Polish translation shows the English item at the
/// Polish address (its content marked English, canonical to the English
/// page, no `hreflang`, not in the sitemap) until the Polish one is
/// published; the counts follow each step; the page is content work.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fallback_pages_and_translation_status() {
    let dir = site_with(
        "i18n-fallback",
        "fallback_pages = true\nfallback = { ar = [\"pl\"] }\n",
    );
    let Some(app) = TestApp::new(&dir).start().await else {
        let _ = std::fs::remove_dir_all(&dir);
        return;
    };
    let store = app.store().expect("a content site").clone();
    let actor = Actor::new(ActorKind::Cli, Some("fallback test".into()));
    let langs = ["pl".to_string(), "ar".to_string()];
    let count = async |locale: &str, st: TranslationState| -> i64 {
        store
            .translation_counts("article", &langs, None)
            .await
            .unwrap()
            .into_iter()
            .filter(|(l, x, _)| l == locale && *x == st)
            .map(|(_, _, n)| n)
            .sum()
    };

    let en = app
        .factory("article")
        .set("title", "Quenching oil")
        .set("body", "Warm the oil first.")
        .slug("quenching-oil")
        .create()
        .await;
    let en_id = en["id"].as_i64().unwrap();
    assert_eq!(count("pl", TranslationState::Missing).await, 1);
    assert_eq!(count("ar", TranslationState::Missing).await, 1);

    let report = app.publish().await.expect("publishes");
    assert!(report.errors.is_empty(), "{report:?}");
    // Polish falls back to English (the default), Arabic to Polish, then
    // English.
    for (rel, lang, dir) in [
        ("pl/artykuly/quenching-oil/index.html", "pl", "ltr"),
        ("ar/articles/quenching-oil/index.html", "ar", "rtl"),
    ] {
        let page = read(&app, rel);
        assert!(page.contains("Quenching oil"), "{rel}: {page}");
        assert!(
            page.contains(&format!("<html lang=\"{lang}\" dir=\"{dir}\"")),
            "{rel}"
        );
        assert!(
            page.contains("<main id=\"main\" lang=\"en\" dir=\"ltr\">"),
            "{rel}"
        );
        assert!(
            page.contains(
                "<link rel=\"canonical\" href=\"https://cms.example.org/articles/quenching-oil/\">"
            ),
            "{rel}"
        );
        assert!(
            !page.contains("hreflang"),
            "{rel}: a fallback names no versions"
        );
    }
    let en_page = read(&app, "articles/quenching-oil/index.html");
    assert!(
        !en_page.contains("hreflang"),
        "the source names no fallback"
    );
    for f in ["sitemap-pl.xml", "sitemap-ar.xml"] {
        assert!(
            !read(&app, f).contains("quenching-oil"),
            "{f} lists no fallback"
        );
    }
    assert!(read(&app, "sitemap-en.xml").contains("/articles/quenching-oil/"));

    // A Polish draft: still the fallback; then published under its own
    // slug, the Polish fallback goes and Arabic now falls back to Polish.
    let pl = store
        .create_translation("article", en_id, "pl", &actor)
        .await
        .unwrap();
    assert_eq!(count("pl", TranslationState::Draft).await, 1);
    let pl = store
        .update(
            "article",
            pl.id,
            pl.version,
            &Changes {
                fields: vec![("title".into(), "Olej do hartowania".into())],
                slug: Some("olej".into()),
                status: Some(Status::Published),
                ..Default::default()
            },
            &actor,
        )
        .await
        .unwrap();
    assert_eq!(count("pl", TranslationState::UpToDate).await, 1);
    let report = app.publish().await.expect("publishes");
    assert!(report.errors.is_empty(), "{report:?}");
    assert!(
        read(&app, "pl/artykuly/quenching-oil/index.html").is_empty(),
        "fallback removed"
    );
    assert!(read(&app, "pl/artykuly/olej/index.html").contains("Olej do hartowania"));
    let ar = read(&app, "ar/articles/olej/index.html");
    assert!(
        ar.contains("Olej do hartowania") && ar.contains("<main id=\"main\" lang=\"pl\""),
        "{ar}"
    );
    assert!(read(&app, "ar/articles/quenching-oil/index.html").is_empty());

    // The source changes: the Polish translation is out of date.
    let cur = store
        .get("article", &engine_content::Key::Id(en_id), None)
        .await
        .unwrap()
        .unwrap();
    store
        .update(
            "article",
            en_id,
            cur.version,
            &Changes {
                fields: vec![("body".into(), "Warm the oil to 50 °C first.".into())],
                ..Default::default()
            },
            &actor,
        )
        .await
        .unwrap();
    assert_eq!(count("pl", TranslationState::OutOfDate).await, 1);
    let rows = store
        .translation_rows(
            "article",
            &langs,
            Some(TranslationState::OutOfDate),
            None,
            50,
            0,
        )
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!((rows[0].id, rows[0].translation), (en_id, Some(pl.id)));

    // The page: an editor's (content work), not an admin's (D039).
    let editor = app.client();
    editor.login_as(&["editor"]).await;
    editor
        .get("/admin/translations/?lang=pl&type=article&state=out_of_date")
        .await
        .assert_status(200)
        .assert_contains(&format!("/admin/content/article/{en_id}/translations/"))
        .assert_contains("href=\"/admin/translations/\"");
    let admin = app.client();
    admin.login_as(&["admin"]).await;
    admin.get("/admin/translations/").await.assert_status(403);
    let _ = std::fs::remove_dir_all(&dir);
}

fn first_time(html: &str) -> Option<(String, String)> {
    let rest = &html[html.find("<time datetime=\"")? + 16..];
    let (at, rest) = rest.split_once('"')?;
    let rest = &rest[rest.find('>')? + 1..];
    let (shown, _) = rest.split_once("</time>")?;
    Some((at.to_string(), shown.replace("&amp;", "&")))
}

/// A multipart upload of one file, with the form's `_csrf`.
fn upload(csrf: &str, name: &str, file: &[u8]) -> (Vec<u8>, String) {
    let b = "hwxliffboundary7";
    let mut body = format!(
        "--{b}\r\nContent-Disposition: form-data; name=\"_csrf\"\r\n\r\n{csrf}\r\n\
         --{b}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{name}\"\r\n\
         Content-Type: application/octet-stream\r\n\r\n"
    )
    .into_bytes();
    body.extend_from_slice(file);
    body.extend_from_slice(format!("\r\n--{b}--\r\n").as_bytes());
    (body, format!("multipart/form-data; boundary={b}"))
}

#[tokio::test]
async fn xliff_export_and_import() {
    use engine_content::xliff;
    let dir = site_with("i18n-xliff", "");
    let Some(app) = TestApp::new(&dir).start().await else {
        let _ = std::fs::remove_dir_all(&dir);
        return;
    };
    let store = app.store().expect("a content site").clone();
    let actor = Actor::new(ActorKind::Cli, Some("xliff test".into()));
    let mut ids = Vec::new();
    for (title, slug) in [("Quenching oil", "quenching-oil"), ("Tongs", "tongs")] {
        let it = app
            .factory("article")
            .set("title", title)
            .set("body", "Warm it *first*.")
            .slug(slug)
            .create()
            .await;
        ids.push(it["id"].as_i64().unwrap());
    }
    let editor = app.client();
    editor.login_as(&["editor"]).await;
    let r = editor
        .get("/admin/translations/export/?lang=pl&select=needs&type=article&format=xlf")
        .await;
    r.assert_status(200)
        .assert_header("content-type", "application/xliff+xml");
    let limits = xliff::Limits {
        max_bytes: 1 << 20,
        max_units: 1000,
    };
    let doc = xliff::parse(r.body(), &limits).expect("the export parses");
    assert_eq!((doc.src_lang.as_str(), doc.trg_lang.as_str()), ("en", "pl"));
    assert_eq!(doc.units.len(), 4, "{doc:?}");
    // A role gets the fields its edit form shows, no hidden one.
    engine_db::testing::exec_sql(
        app.users_db(),
        r#"INSERT INTO engine_roles (name, label, grants) VALUES ('desk', 'Desk',
           '{"types": {"article": {"view": true, "edit": true, "fields": {"body": "none"}}}}')"#,
    )
    .await
    .unwrap();
    let desk = app.client();
    desk.login_as(&["desk"]).await;
    let r = desk
        .get("/admin/translations/export/?lang=pl&select=needs&type=article&format=xlf")
        .await;
    r.assert_status(200);
    let theirs = xliff::parse(r.body(), &limits).unwrap();
    assert!(
        theirs.units.len() == 2 && theirs.units.iter().all(|u| u.field == "title"),
        "{theirs:?}"
    );
    // The zip holds the same file.
    let z = editor
        .get("/admin/translations/export/?lang=pl&select=needs&format=zip")
        .await;
    z.assert_status(200);
    let files = xliff::unzip(z.body(), &limits).unwrap();
    assert_eq!(files[0].0, "article-pl.xlf");

    // The vendor translates; meanwhile the second item's source changes.
    let translated: Vec<xliff::ExportItem> = ids
        .iter()
        .map(|id| xliff::ExportItem {
            item_type: "article".into(),
            id: *id,
            version: 1,
            label: String::new(),
            units: doc
                .units
                .iter()
                .filter(|u| u.item == *id)
                .map(|u| xliff::ExportUnit {
                    field: u.field.clone(),
                    markdown: u.field == "body",
                    source: u.source.clone(),
                    target: Some(format!("PL {}", u.source)),
                })
                .collect(),
        })
        .collect();
    let file = xliff::write("en", "pl", &translated);
    store
        .update(
            "article",
            ids[1],
            1,
            &Changes {
                fields: vec![("body".into(), "Hold them firmly.".into())],
                ..Default::default()
            },
            &actor,
        )
        .await
        .unwrap();

    // Preview, then apply.
    let form = editor.get("/admin/translations/import/").await;
    form.assert_status(200);
    let csrf = form.form_with("_csrf").get("_csrf").unwrap().to_string();
    let (body, ct) = upload(&csrf, "back.xlf", file.as_bytes());
    let preview = editor
        .post("/admin/translations/import/")
        .body(body, &ct)
        .send()
        .await;
    preview
        .assert_status(200)
        .assert_contains("PL Quenching oil")
        .assert_contains("source changed since export");
    let token = preview.form_with("token").get("token").unwrap().to_string();
    editor
        .post("/admin/translations/import/apply/")
        .form(&[("_csrf", &csrf), ("token", &token)])
        .no_redirects()
        .send()
        .await
        .assert_status(303);
    let pairs = store
        .translation_pairs("article", "pl", &[], None, None, 10)
        .await
        .unwrap();
    let a = pairs.iter().find(|p| p.id == ids[0]).unwrap();
    let tr = a.target.as_ref().expect("the translation was made");
    assert_eq!(tr["title"], "PL Quenching oil");
    assert_eq!(tr["status"], "draft");
    assert_eq!(tr["source_version"], 1, "marked up to date");
    let b = pairs.iter().find(|p| p.id == ids[1]).unwrap();
    assert!(b.target.is_none(), "stale units are not applied");
    // Once only.
    editor
        .post("/admin/translations/import/apply/")
        .form(&[("_csrf", &csrf), ("token", &token)])
        .send()
        .await
        .assert_status(422)
        .assert_contains("expired");

    // Into a published translation: staged over it, the live one stays
    // (D054); its state follows the live version.
    let tid = a.translation.unwrap().0;
    let actor = Actor::console();
    let live = store
        .save(
            "article",
            tid,
            a.translation.unwrap().1,
            &Changes::default().status(Status::Published),
            &actor,
        )
        .await
        .unwrap()
        .into_item();
    let newer = file.replace("PL Quenching oil", "PL Olej hartowniczy");
    let (body, ct) = upload(&csrf, "newer.xlf", newer.as_bytes());
    let preview = editor
        .post("/admin/translations/import/")
        .body(body, &ct)
        .send()
        .await;
    let token = preview.form_with("token").get("token").unwrap().to_string();
    editor
        .post("/admin/translations/import/apply/")
        .form(&[("_csrf", &csrf), ("token", &token)])
        .no_redirects()
        .send()
        .await
        .assert_status(303);
    let w = store
        .working("article", &engine_content::store::Key::Id(tid))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(w.live.version, live.version);
    assert_eq!(w.live.fields["title"], "PL Quenching oil");
    assert!(w.is_staged());
    assert_eq!(w.draft().fields["title"], "PL Olej hartowniczy");
    editor
        .get("/admin/translations/?lang=pl")
        .await
        .assert_contains("live, with staged changes");

    // One waiting file an account: a later upload replaces the earlier.
    for _ in 0..2 {
        let (body, ct) = upload(&csrf, "again.xlf", file.as_bytes());
        editor
            .post("/admin/translations/import/")
            .body(body, &ct)
            .send()
            .await
            .assert_status(200);
    }
    let waiting =
        engine_db::testing::query_i64(app.db(), "SELECT count(*) FROM engine_translation_imports");
    assert_eq!(waiting.await.unwrap(), 1);

    // Untrusted files are refused whole.
    let refused = async |name: &str, bytes: &[u8], why: &str| {
        let (body, ct) = upload(&csrf, name, bytes);
        editor
            .post("/admin/translations/import/")
            .body(body, &ct)
            .send()
            .await
            .assert_status(422)
            .assert_contains(why);
    };
    let unknown = file.replace(&format!("article.{}.v1", ids[0]), "article.999999.v1");
    refused("x.xlf", unknown.as_bytes(), "export again").await;
    let field = file.replace("<unit id=\"title\">", "<unit id=\"secret\">");
    refused("x.xlf", field.as_bytes(), "not a translatable field").await;
    let dtd = format!("<!DOCTYPE x [<!ENTITY e SYSTEM \"file:///etc/passwd\">]>{file}");
    refused("x.xlf", dtd.as_bytes(), "DOCTYPE").await;
    refused("x.zip", b"PK\x03\x04garbage", "zip").await;

    // Content roles only (D039).
    let admin = app.client();
    admin.login_as(&["admin"]).await;
    admin
        .get("/admin/translations/export/?lang=pl")
        .await
        .assert_status(403);
    admin
        .get("/admin/translations/import/")
        .await
        .assert_status(403);
    let _ = std::fs::remove_dir_all(&dir);
}
