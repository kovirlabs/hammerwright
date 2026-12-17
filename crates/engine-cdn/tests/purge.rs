//! Purges: batching and spacing, through the PostgreSQL job queue with the
//! recording purger (skipped without ENGINE_TEST_DATABASE_URL), and the
//! webhook purger against a local HTTP server. No call leaves the machine.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::http::{HeaderMap, Method, StatusCode};
use engine_cdn::{CdnPurger, RecordingPurger, WebhookPurger};
use engine_core::cdn::{CdnConfig, WebhookConfig};
use engine_db::testing::TestDb;
use engine_jobs::{Handlers, Jobs, WorkerOptions};

fn keys(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| s.to_string()).collect()
}

fn worker() -> WorkerOptions {
    WorkerOptions {
        id: engine_jobs::worker_id(),
        concurrency: 1,
        poll: Duration::from_millis(100),
        lease: Duration::from_secs(30),
        grace: Duration::from_secs(5),
        retry_base_seconds: 0.05,
        retry_max_seconds: 0.2,
        timeout: Duration::from_secs(30),
        schedules: Vec::new(),
        compartments: None,
        leader: None,
        leader_kinds: Vec::new(),
    }
}

#[tokio::test]
async fn batches_are_split_spaced_and_collapsed() {
    let p = RecordingPurger::new(2, Duration::from_millis(150));
    let last = tokio::sync::Mutex::new(None);
    let started = Instant::now();
    engine_cdn::purge_in_batches(&p, &last, keys(&["c", "a", "b", "a", "d"]), Some("hw:all"))
        .await
        .unwrap();
    assert_eq!(
        p.calls(),
        [keys(&["a", "b"]), keys(&["c", "d"])],
        "sorted, without duplicates, two per request"
    );
    assert!(
        started.elapsed() >= Duration::from_millis(150),
        "the second request waited for the interval"
    );
    let p = RecordingPurger::new(30, Duration::ZERO);
    engine_cdn::purge_in_batches(&p, &last, keys(&["x", "hw:all"]), Some("hw:all"))
        .await
        .unwrap();
    let many: Vec<String> = (0..1500).map(|i| format!("c:t{i}")).collect();
    engine_cdn::purge_in_batches(&p, &last, many, Some("hw:all"))
        .await
        .unwrap();
    assert_eq!(p.calls(), [keys(&["hw:all"]), keys(&["hw:all"])]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn purges_go_through_the_job_queue_and_are_retried() {
    let Some(t) = TestDb::create("purges_go_through_the_job_queue_and_are_retried").await else {
        return;
    };
    engine_db::migrate::apply(&t.db, &engine_jobs::migrations())
        .await
        .unwrap();
    let jobs = Jobs::new(t.db.clone());
    let cfg = CdnConfig {
        enabled: true,
        key_prefix: "s1-".into(),
        ..Default::default()
    };
    let rec = Arc::new(RecordingPurger::new(30, Duration::ZERO));
    let mut handlers = Handlers::new();
    engine_cdn::register(&mut handlers, engine_cdn::Purge::new(rec.clone()));
    // Two batches before the job runs: one job, one request.
    let a = cfg.purge_keys(&["i:article:1", "c:article"], false);
    let b = cfg.purge_keys(&["s:site"], false);
    let ja = engine_cdn::enqueue(&jobs, &cfg, &a).await.unwrap();
    let jb = engine_cdn::enqueue(&jobs, &cfg, &b).await.unwrap();
    assert_eq!(ja, jb, "the second batch joined the queued job");
    assert_eq!(engine_cdn::enqueue(&jobs, &cfg, &[]).await.unwrap(), None);
    // The CDN is down for the first attempt: the job fails and is retried.
    rec.fail_next(1);
    let ran = engine_jobs::run_pending(&t.db, &handlers, &worker())
        .await
        .unwrap();
    assert_eq!(ran.failed.len(), 1, "{ran:?}");
    assert!(rec.calls().is_empty());
    tokio::time::sleep(Duration::from_millis(300)).await;
    let ran = engine_jobs::run_pending(&t.db, &handlers, &worker())
        .await
        .unwrap();
    assert_eq!(ran.done.len(), 1, "{ran:?}");
    assert_eq!(
        rec.calls(),
        [keys(&[
            "s1-c:article",
            "s1-hw:more",
            "s1-i:article:1",
            "s1-s:site"
        ])]
    );
    // A purge of everything is one key.
    let all = cfg.purge_keys::<&str>(&[], true);
    engine_cdn::enqueue(&jobs, &cfg, &all).await.unwrap();
    engine_jobs::run_pending(&t.db, &handlers, &worker())
        .await
        .unwrap();
    assert_eq!(rec.calls().last().unwrap(), &keys(&["s1-hw:all"]));
    t.cleanup().await;
}

#[derive(Clone, Default)]
struct Seen(Arc<Mutex<Vec<(Method, HeaderMap, String)>>>);

/// A local stand-in for a CDN's purge endpoint: records requests, answers
/// `/ok` 200, `/fail` 503 and `/moved` 307 to `/ok`.
async fn server() -> (String, Seen) {
    let seen = Seen::default();
    let s = seen.clone();
    let app = axum::Router::new().fallback(
        move |method: Method, uri: axum::http::Uri, headers: HeaderMap, body: String| {
            let s = s.clone();
            async move {
                s.0.lock().unwrap().push((method, headers, body));
                match uri.path() {
                    "/ok" => (StatusCode::OK, HeaderMap::new()),
                    "/moved" => {
                        let mut h = HeaderMap::new();
                        h.insert("location", "/ok".parse().unwrap());
                        (StatusCode::TEMPORARY_REDIRECT, h)
                    }
                    _ => (StatusCode::SERVICE_UNAVAILABLE, HeaderMap::new()),
                }
            }
        },
    );
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    (format!("http://{addr}"), seen)
}

fn hook(url: &str, extra: &str) -> WebhookConfig {
    toml::from_str(&format!("url = '{url}'\n{extra}")).unwrap()
}

#[tokio::test]
async fn the_webhook_sends_tags_with_the_token_from_the_environment() {
    let (base, seen) = server().await;
    // Cargo sets CARGO_PKG_NAME for the test process: a token from the
    // environment without changing it.
    let p = WebhookPurger::new(&hook(
        &format!("{base}/ok"),
        "token_env = 'CARGO_PKG_NAME'\nmax_keys = 2\ninterval_ms = 0",
    ))
    .unwrap();
    assert_eq!(p.max_keys(), 2);
    p.purge(&keys(&["c:article", "hw:more"])).await.unwrap();
    {
        let s = seen.0.lock().unwrap();
        let (method, headers, body) = &s[0];
        assert_eq!(method, Method::POST);
        assert_eq!(headers["authorization"], "Bearer engine-cdn");
        assert_eq!(headers["content-type"], "application/json");
        let v: serde_json::Value = serde_json::from_str(body).unwrap();
        assert_eq!(v, serde_json::json!({ "tags": ["c:article", "hw:more"] }));
    }
    // Another header, no scheme, another method.
    let p = WebhookPurger::new(&hook(
        &format!("{base}/ok"),
        "token_env = 'CARGO_PKG_NAME'\nheader = 'X-Purge-Key'\nscheme = ''\nmethod = 'PUT'",
    ))
    .unwrap();
    p.purge(&keys(&["s:site"])).await.unwrap();
    {
        let s = seen.0.lock().unwrap();
        let (method, headers, _) = &s[1];
        assert_eq!(method, Method::PUT);
        assert_eq!(headers["x-purge-key"], "engine-cdn");
        assert!(!headers.contains_key("authorization"));
    }
    // A failure and a redirect are errors (the redirect is not followed).
    for path in ["/fail", "/moved"] {
        let p = WebhookPurger::new(&hook(&format!("{base}{path}"), "")).unwrap();
        let err = p.purge(&keys(&["x"])).await.unwrap_err().to_string();
        assert!(err.contains("answered"), "{err}");
    }
    assert_eq!(
        seen.0.lock().unwrap().len(),
        4,
        "the redirect target got nothing"
    );
    // A token variable that is not set fails each attempt, sending nothing.
    let p = WebhookPurger::new(&hook(
        &format!("{base}/ok"),
        "token_env = 'HAMMERWRIGHT_TEST_UNSET_PURGE_TOKEN'",
    ))
    .unwrap();
    let err = p.purge(&keys(&["x"])).await.unwrap_err().to_string();
    assert!(err.contains("HAMMERWRIGHT_TEST_UNSET_PURGE_TOKEN"), "{err}");
    assert_eq!(seen.0.lock().unwrap().len(), 4);
}

#[test]
fn the_webhook_only_sends_a_token_over_https_or_to_this_machine() {
    for url in [
        "http://cdn.example/purge",
        "http://10.0.0.1/purge",
        "http://127.0.0.1.example/purge",
        "ftp://127.0.0.1/purge",
    ] {
        assert!(WebhookPurger::new(&hook(url, "")).is_err(), "{url}");
    }
    for url in [
        "https://cdn.example/purge",
        "http://127.0.0.1:9/purge",
        "http://[::1]:9/purge",
        "http://localhost:9/purge",
    ] {
        assert!(WebhookPurger::new(&hook(url, "")).is_ok(), "{url}");
    }
}

#[test]
fn from_config_follows_the_settings() {
    let off: CdnConfig =
        toml::from_str("purge = 'webhook'\n[webhook]\nurl = 'https://x.example/'").unwrap();
    assert!(
        engine_cdn::from_config(&off).unwrap().is_none(),
        "not enabled"
    );
    let on: CdnConfig =
        toml::from_str("enabled = true\npurge = 'webhook'\n[webhook]\nurl = 'https://x.example/'")
            .unwrap();
    assert_eq!(
        engine_cdn::from_config(&on).unwrap().unwrap().name(),
        "webhook"
    );
    let none: CdnConfig = toml::from_str("enabled = true").unwrap();
    assert!(engine_cdn::from_config(&none).unwrap().is_none());
}
