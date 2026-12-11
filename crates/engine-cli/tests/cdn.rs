//! `[cache.cdn]` end to end with the test client, on a copy of the
//! small-app example: surrogate keys and the shared-cache lifetime on
//! published and shared request pages (and their 304s), none on anything
//! personal, and an edit purged by tag through the job queue and the
//! webhook purger, against a local HTTP server standing in for the CDN.
//! Needs ENGINE_TEST_DATABASE_URL; skipped otherwise.

#![cfg(all(feature = "testing", feature = "app"))]

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::http::HeaderMap;
use engine_cli::testing::{TestApp, TestResponse};

const CDN_HEADERS: [&str; 4] = [
    "surrogate-key",
    "cache-tag",
    "cdn-cache-control",
    "surrogate-control",
];

#[derive(Clone, Default)]
struct Purges(Arc<Mutex<Vec<(HeaderMap, serde_json::Value)>>>);

impl Purges {
    fn tags(&self) -> Vec<Vec<String>> {
        self.0
            .lock()
            .unwrap()
            .iter()
            .map(|(_, b)| serde_json::from_value(b["tags"].clone()).unwrap())
            .collect()
    }
}

async fn purge_server() -> (String, Purges) {
    let seen = Purges::default();
    let s = seen.clone();
    let app = axum::Router::new().route(
        "/purge",
        axum::routing::post(move |headers: HeaderMap, body: String| {
            let s = s.clone();
            async move {
                s.0.lock()
                    .unwrap()
                    .push((headers, serde_json::from_str(&body).unwrap()));
                "ok"
            }
        }),
    );
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/purge", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    (url, seen)
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        let name = e.file_name();
        if ["public", "data", ".engine"].contains(&name.to_str().unwrap_or("")) {
            continue;
        }
        if e.file_type().unwrap().is_dir() {
            copy_dir(&e.path(), &to.join(&name));
        } else {
            std::fs::copy(e.path(), to.join(&name)).unwrap();
        }
    }
}

/// The small-app example with `[cache.cdn]` on, purging through `url`.
fn site_with_cdn(url: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("hammerwright-cdn-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    copy_dir(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/small-app"),
        &dir,
    );
    let mut toml = std::fs::read_to_string(dir.join("site.toml")).unwrap();
    // Cargo sets CARGO_PKG_NAME for the test process: a token from the
    // environment without changing it.
    toml.push_str(&format!(
        "\n[cache.cdn]\nenabled = true\nshared_max_age = 30\npurge = \"webhook\"\n\n\
         [cache.cdn.webhook]\nurl = \"{url}\"\ntoken_env = \"CARGO_PKG_NAME\"\ninterval_ms = 0\n"
    ));
    std::fs::write(dir.join("site.toml"), toml).unwrap();
    dir
}

fn keys_of(r: &TestResponse) -> Vec<String> {
    let k = r
        .header("surrogate-key")
        .unwrap_or_else(|| panic!("no Surrogate-Key: {r:?}"));
    assert_eq!(
        r.header("cache-tag"),
        Some(k.replace(' ', ",").as_str()),
        "Cache-Tag is the same list, comma-separated"
    );
    for h in ["cdn-cache-control", "surrogate-control"] {
        assert_eq!(
            r.header(h),
            Some("max-age=30, stale-while-revalidate=60"),
            "{h}"
        );
    }
    assert_eq!(
        r.header("cache-control"),
        Some("no-cache"),
        "browsers revalidate"
    );
    k.split(' ').map(str::to_string).collect()
}

fn assert_no_cdn_headers(r: &TestResponse, what: &str) {
    for h in CDN_HEADERS {
        assert!(r.header(h).is_none(), "{what}: {h} on a personal response");
    }
    assert_eq!(
        r.header("cache-control"),
        Some("private, no-store, no-transform"),
        "{what}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn surrogate_keys_and_purge_by_tag() {
    let (url, purges) = purge_server().await;
    let site = site_with_cdn(&url);
    let Some(app) = TestApp::new(&site).start().await else {
        let _ = std::fs::remove_dir_all(&site);
        return;
    };
    let _ = std::fs::remove_dir_all(&site);
    let visitor = app.client();

    let update = app
        .factory("update")
        .set("title", "Keys for the CDN")
        .create()
        .await;
    let id = update["id"].as_i64().unwrap();
    let slug = update["slug"].as_str().unwrap().to_string();
    app.publish().await.expect("the site publishes");

    // A published page: its keys from the marker the publish wrote.
    let page = visitor.get(&format!("/updates/{slug}/")).await;
    page.assert_status(200).assert_contains("Keys for the CDN");
    let keys = keys_of(&page);
    assert!(keys.contains(&"hw:all".to_string()), "{keys:?}");
    assert!(
        keys.contains(&format!("i:update:{id}")) || keys.contains(&"c:update".to_string()),
        "{keys:?}"
    );
    // Revalidating it: a 304 that still says what it is.
    let etag = page.header("etag").unwrap().to_string();
    let again = visitor
        .get(&format!("/updates/{slug}/"))
        .header("if-none-match", &etag)
        .send()
        .await;
    again.assert_status(304);
    assert_eq!(again.header("surrogate-key"), page.header("surrogate-key"));

    // A shared request page (the latest updates: `c:update`).
    let status = visitor.get("/status/").await;
    status.assert_status(200);
    let keys = keys_of(&status);
    assert!(keys.contains(&"c:update".to_string()), "{keys:?}");
    let etag = status
        .header("etag")
        .expect("a shared page has an ETag")
        .to_string();
    let again = visitor
        .get("/status/")
        .header("if-none-match", &etag)
        .send()
        .await;
    again.assert_status(304);
    assert_eq!(
        again.header("surrogate-key"),
        status.header("surrogate-key")
    );

    // Nothing personal tells a CDN anything.
    let member = app.client();
    member.login_as(&[]).await;
    for path in [
        format!("/updates/{slug}/"),
        "/status/".into(),
        "/me/".into(),
    ] {
        let r = member.get(&path).await;
        r.assert_status(200);
        assert_no_cdn_headers(&r, &path);
    }
    let login = visitor.get("/login/").await;
    assert_no_cdn_headers(&login, "a page with the visitor's form token");

    // The creation's purge, then an edit's: by the item's tag and its
    // collection, through the job queue, with the token from the
    // environment.
    drain(&app, &purges, |t| t.contains(&format!("i:update:{id}"))).await;
    purges.0.lock().unwrap().clear();
    let store = engine_content::store::Store::new(
        app.db().clone(),
        Arc::new(engine_content::Registry::load(app.site()).unwrap()),
    );
    let item = store
        .get("update", &engine_content::store::Key::Id(id), None)
        .await
        .unwrap()
        .unwrap();
    store
        .update(
            "update",
            id,
            item.version,
            &engine_content::store::Changes::default().set("title", "Keys, edited"),
            &engine_content::store::Actor::system("test"),
        )
        .await
        .unwrap();
    let report = app.publish().await.unwrap();
    assert!(
        report.tags.contains(&format!("i:update:{id}")),
        "{report:?}"
    );
    drain(&app, &purges, |t| t.contains(&format!("i:update:{id}"))).await;
    let tags = purges.tags();
    let tags = tags
        .iter()
        .find(|t| t.contains(&format!("i:update:{id}")))
        .unwrap();
    for k in ["c:update", "hw:more"] {
        assert!(tags.contains(&k.to_string()), "{tags:?}");
    }
    assert!(
        purges
            .0
            .lock()
            .unwrap()
            .iter()
            .all(|(h, _)| h["authorization"] == "Bearer engine-cli")
    );
    let page = visitor.get(&format!("/updates/{slug}/")).await;
    page.assert_contains("Keys, edited");
    assert!(keys_of(&page).contains(&"hw:all".to_string()));
}

/// Run the queued jobs until the purge server got a request whose tags
/// satisfy `want` (the purge is queued just after the publish report).
async fn drain(app: &TestApp, purges: &Purges, want: impl Fn(&Vec<String>) -> bool) {
    let started = Instant::now();
    loop {
        app.run_jobs().await;
        if purges.tags().iter().any(&want) {
            return;
        }
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "no purge arrived: {:?}",
            purges.tags()
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}
