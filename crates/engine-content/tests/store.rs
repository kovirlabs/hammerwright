//! Store tests against the test database (ENGINE_TEST_DATABASE_URL;
//! skipped when unset, see engine_db::testing).

use engine_content::store::Actor;
use std::path::Path;
use std::sync::Arc;

use engine_content::schema::{self, SyncOptions};
use engine_content::store::{Changes, Key, ListQuery, SaveError, Status, Store};
use engine_content::{ContentSite, Registry};
use engine_db::migrate;
use engine_db::testing::TestDb;
use serde_json::json;

fn write(root: &Path, rel: &str, text: &str) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, text).unwrap();
}

const SITE: &[(&str, &str)] = &[
    (
        "site.toml",
        "[site]\nname='T'\n[[routes]]\npath='/posts/{slug}/'\ntype='post'\ntemplate='post.html'\n[[routes]]\npath='/topics/{term}/'\ntaxonomy='topics'\ntemplate='topic.html'\n",
    ),
    (
        "types/person.toml",
        "title_field='name'\n[[fields]]\nname='name'\ntype='text'\nrequired=true\n",
    ),
    (
        "types/post.toml",
        r#"
[[fields]]
name = "title"
type = "text"
required = true
[[fields]]
name = "body"
type = "markdown"
[[fields]]
name = "link"
type = "url"
[[fields]]
name = "day"
type = "date"
[[fields]]
name = "rank"
type = "integer"
[[fields]]
name = "by"
type = "relation"
to = "person"
[[fields]]
name = "topics"
type = "terms"
vocabulary = "topics"
[[fields]]
name = "parts"
type = "blocks"
"#,
    ),
    (
        "types/blocks/callout.toml",
        "[[fields]]\nname='text'\ntype='markdown'\nrequired=true\n[[fields]]\nname='href'\ntype='url'\n",
    ),
    (
        "types/settings.toml",
        "singleton=true\n[[fields]]\nname='tagline'\ntype='text'\n",
    ),
];

async fn setup(t: &TestDb) -> (tempfile::TempDir, Store) {
    let d = tempfile::tempdir().unwrap();
    for (p, text) in SITE {
        write(d.path(), p, text);
    }
    let reg = Registry::load(d.path()).unwrap();
    schema::sync(d.path(), &reg, SyncOptions::default()).unwrap();
    let mut all = engine_content::migrations();
    all.extend(migrate::site_migrations(d.path()).unwrap());
    migrate::apply(&t.db, &all).await.unwrap();
    (d, Store::new(t.db.clone(), Arc::new(reg)))
}

async fn count(t: &TestDb, sql: &str) -> i64 {
    engine_db::query(sql).scalar(&t.db).await.unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn create_update_conflict_revisions_terms() {
    let Some(t) = TestDb::create("create_update_conflict_revisions_terms").await else {
        return;
    };
    let (_d, store) = setup(&t).await;

    let ada = store
        .create(
            "person",
            &Changes::default().set("name", "Ada"),
            &Actor::system("seed"),
        )
        .await
        .unwrap();
    assert_eq!(ada.slug, "ada");

    let post = store
        .create(
            "post",
            &Changes::default()
                .set("title", "Hello, World")
                .set("body", "# Hi\n\n<script>alert(1)</script>**ok**")
                .set("day", "2026-11-20")
                .set("rank", "3")
                .set("by", "ada")
                .set("topics", json!(["Rust", "Web"]))
                .set(
                    "parts",
                    json!([{"type": "callout", "text": "*x*", "href": "javascript:evil()"}]),
                )
                .status(Status::Published),
            &Actor::system("alice"),
        )
        .await;
    // The callout's javascript: link is refused at save time.
    let err = post.unwrap_err();
    assert!(matches!(err, SaveError::Invalid(_)), "{err}");
    assert!(err.to_string().contains("parts"), "{err}");

    let post = store
        .create(
            "post",
            &Changes::default()
                .set("title", "Hello, World")
                .set("body", "# Hi\n\n<script>alert(1)</script>**ok**")
                .set("day", "2026-11-20")
                .set("rank", "3")
                .set("by", "ada")
                .set("topics", json!(["Rust", "Web"]))
                .set("parts", json!([{"type": "callout", "text": "*x*"}]))
                .status(Status::Published),
            &Actor::system("alice"),
        )
        .await
        .unwrap();
    assert_eq!(post.slug, "hello-world");
    assert_eq!(post.version, 1);
    assert_eq!(post.fields["day"], "2026-11-20");
    assert_eq!(post.fields["rank"], 3);
    assert_eq!(post.fields["by"], ada.id);
    assert_eq!(post.fields["topics"].as_array().unwrap().len(), 2);
    assert!(post.published_at.is_some());

    // Same title: unique slug.
    let twin = store
        .create(
            "post",
            &Changes::default().set("title", "Hello world"),
            &Actor::system("test"),
        )
        .await
        .unwrap();
    assert_eq!(twin.slug, "hello-world-2");
    assert_eq!(twin.status, Status::Draft);

    // Required, unknown fields, bad relation.
    let err = store
        .create(
            "post",
            &Changes::default().set("nope", 1).set("by", "nobody"),
            &Actor::system("test"),
        )
        .await
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("`title` is required") && err.contains("`nope`"),
        "{err}"
    );
    let err = store
        .create(
            "post",
            &Changes::default().set("title", "x").set("by", "nobody"),
            &Actor::system("test"),
        )
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("refers to no person"), "{err}");

    // Update with the right version; then a stale one conflicts.
    let v2 = store
        .update(
            "post",
            post.id,
            1,
            &Changes::default().set("title", "Hello again"),
            &Actor::system("bob"),
        )
        .await
        .unwrap();
    assert_eq!(v2.version, 2);
    assert_eq!(v2.slug, "hello-world", "slugs stay stable");
    let stale = store
        .update(
            "post",
            post.id,
            1,
            &Changes::default().set("title", "Lost update"),
            &Actor::system("carol"),
        )
        .await
        .unwrap_err();
    match &stale {
        SaveError::Conflict {
            expected, current, ..
        } => assert_eq!((*expected, *current), (1, 2)),
        other => panic!("expected a conflict, got {other}"),
    }
    let now = store
        .get("post", &Key::Id(post.id), None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        now.fields["title"], "Hello again",
        "the stale save changed nothing"
    );

    // Revisions: one per save, in order, with authors.
    let revs = store.revisions("post", post.id).await.unwrap();
    let vs: Vec<(i32, &str, Option<&str>)> = revs
        .iter()
        .map(|r| (r.version, r.op.as_str(), r.author.as_deref()))
        .collect();
    assert_eq!(
        vs,
        [
            (2, "update", Some("bob (system)")),
            (1, "create", Some("alice (system)"))
        ]
    );
    assert_eq!(revs[0].data["fields"]["title"], "Hello again");

    // A save whose revision cannot be written rolls back entirely: make the
    // next revision row collide, then try to save.
    engine_db::query(
        "INSERT INTO engine_revisions (content_type, item_id, version, op, data) \
         VALUES ('post', $1, 3, 'update', '{}')",
    )
    .bind(post.id)
    .execute(&t.db)
    .await
    .unwrap();
    assert!(
        store
            .update(
                "post",
                post.id,
                2,
                &Changes::default().set("title", "Doomed"),
                &Actor::system("test")
            )
            .await
            .is_err()
    );
    let after = store
        .get("post", &Key::Id(post.id), None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (after.version, after.fields["title"].as_str()),
        (2, Some("Hello again"))
    );

    // Terms and term filters.
    let topics = store.terms("topics").await.unwrap();
    let names: Vec<&str> = topics.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(names, ["Rust", "Web"]);
    let rust = store
        .list(
            "post",
            &ListQuery {
                term: Some("rust".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(rust.len(), 1);
    assert!(
        store
            .list(
                "post",
                &ListQuery {
                    term: Some("topics/nothing".into()),
                    ..Default::default()
                }
            )
            .await
            .unwrap()
            .is_empty()
    );
    // Published only by default; drafts with status None.
    assert_eq!(
        store
            .list("post", &ListQuery::default())
            .await
            .unwrap()
            .len(),
        1
    );
    let all = store
        .list(
            "post",
            &ListQuery {
                status: None,
                order: "title".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(all.len(), 2);
    assert_eq!(all[0].fields["title"], "Hello again");
    assert!(
        store
            .list(
                "post",
                &ListQuery {
                    order: "parts".into(),
                    ..Default::default()
                }
            )
            .await
            .is_err()
    );

    // Singletons.
    store
        .create(
            "settings",
            &Changes::default().set("tagline", "Hi"),
            &Actor::system("test"),
        )
        .await
        .unwrap();
    assert!(
        store
            .create("settings", &Changes::default(), &Actor::system("test"))
            .await
            .is_err()
    );
    assert_eq!(
        store.singleton("settings").await.unwrap().unwrap().slug,
        "settings"
    );

    // Deleting checks the version and keeps a final revision.
    assert!(matches!(
        store
            .delete("post", twin.id, Some(7), &Actor::system("test"))
            .await,
        Err(SaveError::Conflict { .. })
    ));
    store
        .delete("post", twin.id, Some(1), &Actor::system("dan"))
        .await
        .unwrap();
    assert!(
        store
            .get("post", &Key::Id(twin.id), None)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        store.revisions("post", twin.id).await.unwrap()[0].op,
        "delete"
    );

    // Every change landed in the change log (via triggers).
    let changes = count(
        &t,
        "SELECT count(*) FROM engine_changes WHERE content_type = 'post'",
    )
    .await;
    assert!(changes >= 4, "{changes}");
    let term_changes = count(
        &t,
        "SELECT count(*) FROM engine_changes WHERE content_type = 'topics'",
    )
    .await;
    assert_eq!(term_changes, 2);

    // The database refuses unsafe slugs even from raw SQL.
    assert!(
        engine_db::query("UPDATE content_post SET slug = '../x' WHERE id = $1")
            .bind(post.id)
            .execute(&t.db)
            .await
            .is_err()
    );

    t.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn template_values_are_sanitised_even_after_raw_sql_edits() {
    let Some(t) = TestDb::create("template_values_are_sanitised").await else {
        return;
    };
    let (d, store) = setup(&t).await;
    let post = store
        .create(
            "post",
            &Changes::default()
                .set("title", "<b>T</b>")
                .set("body", "ok")
                .set("parts", json!([{"type": "callout", "text": "fine"}]))
                .set("topics", "Rust")
                .status(Status::Published),
            &Actor::system("test"),
        )
        .await
        .unwrap();
    // Someone edits the row directly in SQL with hostile values.
    engine_db::query(
        "UPDATE content_post SET body = $1, link = 'javascript:alert(1)', \
         parts = $2 WHERE id = $3",
    )
    .bind("<img src=x onerror=alert(1)>[x](javascript:alert(2))<script>alert(3)</script>")
    .bind(
        json!([{"type": "callout", "text": "<script>x</script>", "href": "javascript:y"},
                 {"type": "../../etc/passwd", "text": "?"}]),
    )
    .bind(post.id)
    .execute(&t.db)
    .await
    .unwrap();

    let cfg = engine_core::builder::load_config(d.path()).unwrap().0;
    let rt = tokio::runtime::Handle::current();
    let site = ContentSite::new(store.clone(), rt, &cfg).unwrap();
    let item = store
        .get("post", &Key::Id(post.id), None)
        .await
        .unwrap()
        .unwrap();
    let ty = store.registry().get("post").unwrap();
    // What templates get: markdown is safe-marked HTML, plain text is not.
    let tv = site.item_value(ty, &item);
    assert!(tv.get_attr("body").unwrap().is_safe());
    assert!(!tv.get_attr("title").unwrap().is_safe());
    let v = site.item_json(ty, &item);
    let body = v["body"].as_str().unwrap().to_ascii_lowercase();
    assert!(
        !body.contains("onerror") && !body.contains("javascript:") && !body.contains("<script"),
        "{body}"
    );
    assert!(v["link"].is_null());
    let parts = v["parts"].as_array().unwrap();
    assert_eq!(parts.len(), 1, "unknown block types are dropped");
    assert!(!parts[0]["text"].as_str().unwrap().contains("<script"));
    assert!(parts[0]["href"].is_null());
    assert_eq!(
        v["title"], "<b>T</b>",
        "plain text stays text; templates escape it"
    );
    assert_eq!(v["url"], "/posts/b-t-b/");
    assert_eq!(v["topics"][0]["url"], "/topics/rust/");
    t.cleanup().await;
}

/// A template function whose query finds the database unavailable fails
/// the render with an error that still says so (DECISIONS.md, "Fix
/// intermittent outage failures"): the request path answers `503` or the
/// published copy from that, not from the health flag (which can already
/// say "up" again). Forced here with a closed pool, which the health flag
/// never sees.
#[tokio::test(flavor = "multi_thread")]
async fn a_template_function_keeps_the_database_error() {
    use engine_core::SiteExtension as _;
    let Some(t) = TestDb::create("template_function_keeps_db_error").await else {
        return;
    };
    let (d, store) = setup(&t).await;
    let cfg = engine_core::builder::load_config(d.path()).unwrap().0;
    let site = ContentSite::new(store.clone(), tokio::runtime::Handle::current(), &cfg).unwrap();
    let mut env = minijinja::Environment::new();
    site.extend_env(&mut env);
    env.add_template(
        "home.html",
        "<ul>{% for u in list_items(\"post\", limit=3) %}<li>{{ u.title }}</li>{% endfor %}</ul>",
    )
    .unwrap();
    let render = move |env: minijinja::Environment<'static>| {
        tokio::task::spawn_blocking(move || {
            env.get_template("home.html")
                .and_then(|t| t.render(()))
                .map_err(|e| {
                    engine_core::templates::render_error(e).context("rendering / with home.html")
                })
        })
    };
    let ok = render(env.clone()).await.unwrap();
    assert!(ok.is_ok(), "{ok:?}");
    assert!(!t.db.health().is_down());

    t.db.close().await;
    let e = render(env).await.unwrap().unwrap_err();
    assert!(
        engine_db::health::is_unavailable_any(&e),
        "not recognised as unavailable: {e:#}"
    );
    assert!(
        !t.db.health().is_down(),
        "the flag alone would have said 500"
    );
    // The message still names the template and the cause.
    let msg = format!("{e:#}");
    assert!(msg.contains("home.html") && msg.contains("closed"), "{msg}");
    t.cleanup().await;
}

/// Draft-over-live (D053): a published item holds one staged draft; the
/// live row and everything public reads stay as they are until it is
/// published through the normal save.
#[tokio::test(flavor = "multi_thread")]
async fn a_draft_staged_over_a_published_item() {
    let Some(t) = TestDb::create("content_staged").await else {
        return;
    };
    let (_d, store) = setup(&t).await;
    let me = Actor::cli(None);
    let ann = store
        .create("person", &Changes::default().set("name", "Ann"), &me)
        .await
        .unwrap();
    let draft = Changes::default()
        .set("title", "Live title")
        .set("body", "Live body")
        .set("topics", json!(["Iron"]));
    let a = store.create("post", &draft, &me).await.unwrap();
    let edit = |title: &str| Changes::default().set("title", title);

    // Only over a published item.
    assert!(matches!(
        store.stage("post", a.id, 1, None, &edit("X"), &me).await,
        Err(SaveError::Invalid(_))
    ));
    let a = store
        .update(
            "post",
            a.id,
            1,
            &Changes::default().status(Status::Published),
            &me,
        )
        .await
        .unwrap();
    assert_eq!(a.version, 2);
    let changes = count(&t, "SELECT count(*) FROM engine_revisions").await;

    let ch = Changes {
        slug: Some("new-address".into()),
        ..edit("Staged title")
            .set("by", json!(ann.id))
            .set("topics", json!(["Iron", "Steel Works"]))
    };
    let s = store.stage("post", a.id, 2, None, &ch, &me).await.unwrap();
    assert_eq!((s.base, s.item.status), (2, Status::Draft));
    assert_eq!(s.item.slug, "new-address");
    assert_eq!(s.item.fields["title"], json!("Staged title"));
    assert_eq!(s.item.fields["by"], json!(ann.id));
    assert_eq!(s.item.fields["body"], json!("Live body"), "kept from live");
    assert_eq!(s.item.fields["topics"][1]["slug"], json!("steel-works"));

    // The live row, its revisions and its terms have not moved.
    let key = Key::Id(a.id);
    assert_eq!(store.get("post", &key, None).await.unwrap().unwrap(), a);
    assert_eq!(
        count(&t, "SELECT count(*) FROM engine_revisions").await,
        changes
    );
    assert_eq!(count(&t, "SELECT count(*) FROM engine_terms").await, 1);

    // One at a time; a replace names the draft's version; bad input is
    // refused while staging.
    let conflict = |r: Result<_, SaveError>| matches!(r, Err(SaveError::Conflict { .. }));
    assert!(conflict(
        store
            .stage("post", a.id, 2, None, &ch, &me)
            .await
            .map(|_| ())
    ));
    let v1 = s.item.version;
    let s = store
        .stage("post", a.id, 2, Some(v1), &edit("Staged again"), &me)
        .await
        .unwrap();
    assert!(s.item.version > v1);
    assert_eq!(s.item.slug, "new-address", "the rest of the draft is kept");
    assert!(conflict(
        store
            .stage("post", a.id, 2, Some(v1), &edit("Lost"), &me)
            .await
            .map(|_| ())
    ));
    assert!(matches!(
        store
            .stage("post", a.id, 2, Some(s.item.version), &edit(""), &me)
            .await,
        Err(SaveError::Invalid(_))
    ));

    // The live version moves on: refused until saved over the new one.
    let live = store
        .update("post", a.id, 2, &edit("Live edit"), &me)
        .await
        .unwrap();
    assert!(store.working("post", &key).await.unwrap().unwrap().moved());
    assert!(conflict(
        store
            .publish_staged("post", a.id, s.item.version, &me)
            .await
            .map(|_| ())
    ));
    let s = store
        .stage(
            "post",
            a.id,
            live.version,
            Some(s.item.version),
            &Changes::default(),
            &me,
        )
        .await
        .unwrap();

    // Held by an embargo, though the item is published already.
    let hold = |until: &'static str| {
        let sql = format!(
            "INSERT INTO engine_publish_holds VALUES ('post', {}, 'item', now() + interval '{until}')
             ON CONFLICT (item_type, item_id, source) DO UPDATE SET until = EXCLUDED.until",
            a.id
        );
        let db = t.db.clone();
        async move { engine_db::testing::exec_sql(&db, &sql).await.unwrap() }
    };
    hold("1 hour").await;
    match store
        .publish_staged("post", a.id, s.item.version, &me)
        .await
    {
        Err(SaveError::Invalid(e)) => assert!(e.to_string().contains("embargoed"), "{e}"),
        other => panic!("{other:?}"),
    }
    assert_eq!(store.get("post", &key, None).await.unwrap().unwrap(), live);
    hold("-1 second").await;

    // Published: the normal save, and no draft is left.
    let p = store
        .publish_staged("post", a.id, s.item.version, &me)
        .await
        .unwrap();
    assert_eq!((p.version, p.status), (live.version + 1, Status::Published));
    assert_eq!(p.published_at, a.published_at);
    assert_eq!(p.fields["title"], json!("Staged again"));
    assert_eq!(p.slug, "new-address");
    assert_eq!(p.fields["topics"].as_array().unwrap().len(), 2);
    assert!(
        store
            .working("post", &key)
            .await
            .unwrap()
            .unwrap()
            .staged
            .is_none()
    );
    let rev = store.revision("post", a.id, p.version).await.unwrap();
    assert!(rev.is_some(), "a revision like any save's");
    assert_eq!(
        count(
            &t,
            "SELECT count(*) FROM engine_audit WHERE note LIKE 'published the draft staged%'"
        )
        .await,
        1
    );

    // A new draft never reuses a version; discarding keeps the live page.
    let n = store
        .stage("post", a.id, p.version, None, &edit("Other"), &me)
        .await
        .unwrap();
    assert!(n.item.version > s.item.version);
    assert!(conflict(
        store
            .discard_staged("post", a.id, s.item.version, &me)
            .await
    ));
    store
        .discard_staged("post", a.id, n.item.version, &me)
        .await
        .unwrap();
    assert_eq!(store.get("post", &key, None).await.unwrap().unwrap(), p);

    // Deleting the item deletes its staged draft.
    store
        .stage("post", a.id, p.version, None, &edit("Gone"), &me)
        .await
        .unwrap();
    store.delete("post", a.id, None, &me).await.unwrap();
    assert_eq!(
        count(&t, "SELECT count(*) FROM engine_staged_drafts").await,
        0
    );
    t.cleanup().await;
}

/// One rule for every writer (D053): a save over a published item stages,
/// and only an explicit status reaches the live page.
#[tokio::test]
async fn a_save_stages_over_a_published_item() {
    let Some(t) = TestDb::create("content_save").await else {
        return;
    };
    let (_dir, store) = setup(&t).await;
    let me = Actor::console();
    let title = |s: &str| Changes::default().set("title", s);
    let live = async |id: i64| {
        let i = store.get("post", &Key::Id(id), None).await.unwrap();
        let i = i.unwrap();
        (i.fields["title"].as_str().unwrap().to_string(), i.version)
    };
    let a = store
        .create("post", &title("One").set("body", "x"), &me)
        .await
        .unwrap();
    // A draft is saved in place.
    let a = store
        .save("post", a.id, a.version, &title("Two"), &me)
        .await
        .unwrap();
    assert!(!a.is_staged());
    let a = store
        .save(
            "post",
            a.item().id,
            a.item().version,
            &Changes::default().status(Status::Published),
            &me,
        )
        .await
        .unwrap()
        .into_item();
    assert_eq!(a.status, Status::Published);

    // A save that changes nothing stages nothing.
    let same = store
        .save("post", a.id, a.version, &title("Two"), &me)
        .await
        .unwrap();
    assert!(!same.is_staged());
    assert_eq!(same.item().version, a.version);

    // A change is staged; the live page stays.
    let s = store
        .save("post", a.id, a.version, &title("Three"), &me)
        .await
        .unwrap();
    assert!(s.is_staged());
    assert!(s.item().version > engine_content::store::STAGED_VERSIONS);
    assert_eq!(live(a.id).await, ("Two".into(), a.version));
    // A writer who read the live page did not see the draft: a conflict,
    // for a delete too.
    assert!(matches!(
        store
            .save("post", a.id, a.version, &title("Four"), &me)
            .await,
        Err(SaveError::Conflict { current, .. }) if current == s.item().version
    ));
    assert!(matches!(
        store.delete("post", a.id, Some(a.version), &me).await,
        Err(SaveError::Conflict { .. })
    ));
    // The next save goes over the draft and keeps the rest of it.
    let s = store
        .save(
            "post",
            a.id,
            s.item().version,
            &Changes::default().set("body", "staged body"),
            &me,
        )
        .await
        .unwrap();
    assert_eq!(s.item().fields["title"], "Three");
    // A restore is a save like any other.
    let r = store
        .restore(
            "post",
            a.id,
            1,
            s.item().version,
            |f| f == "title",
            None,
            &me,
        )
        .await
        .unwrap();
    assert!(r.is_staged());
    assert_eq!(r.item().fields["title"], "One");
    assert_eq!(r.item().fields["body"], "staged body");
    assert_eq!(live(a.id).await, ("Two".into(), a.version));

    // Publishing takes the draft with the change, as one new version.
    let p = store
        .save(
            "post",
            a.id,
            r.item().version,
            &title("Five").status(Status::Published),
            &me,
        )
        .await
        .unwrap();
    assert!(!p.is_staged());
    assert_eq!(p.item().fields["body"], "staged body");
    assert_eq!(live(a.id).await, ("Five".into(), a.version + 1));
    assert_eq!(
        count(&t, "SELECT count(*) FROM engine_staged_drafts").await,
        0
    );

    // Unpublishing keeps the staged changes: they are the item's draft.
    let s = store
        .save("post", a.id, p.item().version, &title("Six"), &me)
        .await
        .unwrap();
    let u = store
        .save(
            "post",
            a.id,
            s.item().version,
            &Changes::default().status(Status::Draft),
            &me,
        )
        .await
        .unwrap();
    assert!(!u.is_staged());
    assert_eq!(u.item().status, Status::Draft);
    assert_eq!(u.item().fields["title"], "Six");
    assert_eq!(
        count(&t, "SELECT count(*) FROM engine_staged_drafts").await,
        0
    );
}

/// An embargo holds a change published in one step over a live page too,
/// and a draft made from an older live version asks first.
#[tokio::test]
async fn publishing_a_save_is_checked() {
    let Some(t) = TestDb::create("content_save_checks").await else {
        return;
    };
    let (_dir, store) = setup(&t).await;
    let me = Actor::console();
    let title = |s: &str| Changes::default().set("title", s);
    let a = store
        .create("post", &title("One").status(Status::Published), &me)
        .await
        .unwrap();
    let s = store
        .save("post", a.id, a.version, &title("Two"), &me)
        .await
        .unwrap();
    // Site code changes the live page in place.
    let b = store
        .update("post", a.id, a.version, &title("Hotfix"), &me)
        .await
        .unwrap();
    let publish = Changes::default().status(Status::Published);
    assert!(matches!(
        store
            .save("post", a.id, s.item().version, &publish, &me)
            .await,
        Err(SaveError::Conflict { .. })
    ));
    let mut checked = publish.clone();
    checked.rebase = Some(b.version);
    let p = store
        .save("post", a.id, s.item().version, &checked, &me)
        .await
        .unwrap();
    assert_eq!(p.item().fields["title"], "Two");
    engine_db::query(
        "INSERT INTO engine_publish_holds (item_type, item_id, source, until)
         VALUES ('post', $1, 'item', now() + interval '1 hour')",
    )
    .bind(a.id)
    .execute(store.db())
    .await
    .unwrap();
    assert!(matches!(
        store
            .save(
                "post",
                a.id,
                p.item().version,
                &title("Held").status(Status::Published),
                &me
            )
            .await,
        Err(SaveError::Invalid(_))
    ));
}
