//! The push and `engine audit export`'s writer against PostgreSQL and a
//! collector on this machine (nothing leaves it).

use std::collections::BTreeMap;
use std::sync::Mutex;

use axum::http::{HeaderMap, StatusCode, header};
use axum::response::IntoResponse;
use engine_db::testing::{TestDb, exec_sql, query_i64};
use engine_jobs::{Handlers, JobsConfig, Schedule, WorkerOptions, run_pending};
use engine_webhooks::{DELIVERY_HEADER, EVENT_HEADER, SIGNATURE_HEADER, signature};
use serde_json::Value as Json;

use super::*;

const SECRET: &str = "collector-signing-secret";
const KEY: &str = "0123456789abcdef0123456789abcdef-siem";

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Ok,
    Status(u16),
    Redirect,
    /// Reads the request and never answers.
    Hang,
}

#[derive(Clone)]
struct Collector {
    mode: Arc<Mutex<Mode>>,
    seen: Arc<Mutex<Vec<(HeaderMap, String)>>>,
    url: String,
}

impl Collector {
    async fn start() -> Collector {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let c = Collector {
            mode: Arc::new(Mutex::new(Mode::Ok)),
            seen: Arc::default(),
            url: format!("http://{}/in?key=s3cr3t", l.local_addr().unwrap()),
        };
        let s = c.clone();
        let app = axum::Router::new().fallback(move |h: HeaderMap, body: String| {
            let s = s.clone();
            async move {
                s.seen.lock().unwrap().push((h, body));
                let mode = *s.mode.lock().unwrap();
                match mode {
                    Mode::Ok => StatusCode::NO_CONTENT.into_response(),
                    Mode::Status(n) => StatusCode::from_u16(n).unwrap().into_response(),
                    Mode::Redirect => (
                        StatusCode::TEMPORARY_REDIRECT,
                        [(header::LOCATION, "/moved")],
                    )
                        .into_response(),
                    Mode::Hang => std::future::pending().await,
                }
            }
        });
        tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
        c
    }

    fn set(&self, m: Mode) {
        *self.mode.lock().unwrap() = m;
    }

    fn take(&self) -> Vec<(HeaderMap, String)> {
        std::mem::take(&mut *self.seen.lock().unwrap())
    }
}

/// Accepts connections and drops them.
async fn dropper() -> String {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/in", l.local_addr().unwrap());
    tokio::spawn(async move {
        while let Ok((s, _)) = l.accept().await {
            drop(s);
        }
    });
    url
}

struct Site {
    t: TestDb,
    dir: tempfile::TempDir,
}

impl Site {
    async fn new(name: &str) -> Option<Site> {
        let t = TestDb::create(name).await?;
        let mut all = engine_lifecycle::migrations();
        all.extend(engine_jobs::migrations());
        engine_db::migrate::apply(&t.db, &all).await.unwrap();
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("key"), KEY).unwrap();
        let key = engine_lifecycle::sitekey::SiteKey::from_text(KEY).unwrap();
        let stored = BTreeMap::from([("siem.secret".to_string(), SECRET.to_string())]);
        engine_lifecycle::credentials::replace_all(&t.db, &key, &stored)
            .await
            .unwrap();
        // What storing it logged is not these tests' subject.
        exec_sql(&t.db, "ALTER TABLE engine_audit DISABLE TRIGGER USER")
            .await
            .unwrap();
        exec_sql(&t.db, "TRUNCATE engine_audit RESTART IDENTITY")
            .await
            .unwrap();
        exec_sql(&t.db, "ALTER TABLE engine_audit ENABLE TRIGGER USER")
            .await
            .unwrap();
        Some(Site { t, dir })
    }

    /// The site's configuration with this `[audit.export]`.
    fn config(&self, export: &str) -> SiteConfig {
        std::fs::write(
            self.dir.path().join("site.toml"),
            format!(
                "[site]\nname = \"S\"\nbase_url = \"https://www.example.test\"\n\
                 [database]\nurl = \"{}\"\n[auth]\nsecret_key_file = \"{}\"\n\
                 [audit.export]\n{export}\n",
                self.t.url,
                self.dir.path().join("key").display()
            ),
        )
        .unwrap();
        engine_core::builder::load_config(self.dir.path())
            .unwrap()
            .0
    }

    fn handlers(&self, export: &str) -> (Handlers, Schedule) {
        let mut h = Handlers::new();
        let cfg = self.config(export);
        let s = register(
            &mut h,
            self.dir.path(),
            &cfg,
            &self.t.db,
            "https://www.example.test/",
        )
        .unwrap()
        .unwrap();
        (h, s)
    }

    async fn add(&self, n: usize) {
        for i in 0..n {
            engine_lifecycle::audit::record_engine(
                &self.t.db,
                "test",
                "update",
                "thing",
                &format!("t{i}"),
                serde_json::json!({"api_key": {"to": "hunter2"}, "n": {"to": i}})
                    .as_object()
                    .cloned()
                    .unwrap(),
                None,
            )
            .await
            .unwrap();
        }
    }

    /// A tick of the schedule: queue the push and run what is due.
    async fn tick(&self, h: &Handlers) -> engine_jobs::Ran {
        Jobs::new(self.t.db.clone())
            .enqueue("engine.audit-export", serde_json::json!({}))
            .await
            .unwrap();
        let wo = WorkerOptions::from_config(&JobsConfig::default()).unwrap();
        run_pending(&self.t.db, h, &wo).await.unwrap()
    }

    async fn status(&self) -> Status {
        export::status(&self.t.db).await.unwrap()
    }

    async fn retry_now(&self) {
        exec_sql(
            &self.t.db,
            "UPDATE engine_audit_export SET retry_at = now()",
        )
        .await
        .unwrap();
    }
}

use engine_jobs::Jobs;

fn entry_ids(requests: &[(HeaderMap, String)]) -> Vec<i64> {
    requests
        .iter()
        .flat_map(|(_, b)| b.lines())
        .map(|l| {
            serde_json::from_str::<Json>(l).unwrap()["id"]
                .as_i64()
                .unwrap()
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn the_push_is_signed_in_order_and_at_least_once() {
    let Some(s) = Site::new("audit_push").await else {
        return;
    };
    let c = Collector::start().await;
    let (mut h, schedule) = s.handlers(&format!(
        "url = '{}'\nsecret_credential = 'siem.secret'\nbatch = 2\ntimeout_seconds = 1\n\
         every = '30s'",
        c.url
    ));
    assert_eq!(schedule.every, Duration::from_secs(30));
    h.register("other.work", |_| async { Ok(()) });

    s.add(5).await;
    assert_eq!(s.tick(&h).await.done.len(), 1);
    let first = c.take();
    assert_eq!(first.len(), 3, "2 + 2 + 1 entries");
    assert_eq!(entry_ids(&first), [1, 2, 3, 4, 5]);
    for (head, body) in &first {
        let get = |k: &str| head.get(k).unwrap().to_str().unwrap();
        signature::verify(
            Some(get(SIGNATURE_HEADER)),
            body.as_bytes(),
            SECRET,
            engine_db::sleep::unix_now(),
            engine_webhooks::TOLERANCE_SECONDS,
        )
        .unwrap();
        assert_eq!(get(EVENT_HEADER), "audit.export");
        assert_eq!(get("content-type"), "application/x-ndjson");
        assert!(!body.contains("hunter2"), "{body}");
        assert!(body.contains(r#""site":"www.example.test""#), "{body}");
    }
    assert_eq!(first[0].0[DELIVERY_HEADER], "1-2");
    assert_eq!((s.status().await.cursor, s.status().await.waiting), (5, 0));

    // Each way to fail: the cursor stays, the error is kept (without the
    // URL's query), the job is no failure, and other jobs run.
    s.add(3).await;
    let mut tried = Vec::new();
    for (n, (mode, says)) in [
        (Mode::Status(500), "answered 500"),
        (Mode::Redirect, "redirects are not followed"),
        (Mode::Hang, "request failed"),
    ]
    .into_iter()
    .enumerate()
    {
        c.set(mode);
        let other = Jobs::new(s.t.db.clone());
        other
            .enqueue("other.work", serde_json::json!({}))
            .await
            .unwrap();
        let ran = s.tick(&h).await;
        assert_eq!((ran.done.len(), ran.failed.len()), (2, 0), "{ran:?}");
        let sent = c.take();
        assert_eq!(
            sent.len(),
            1,
            "one try, nothing after the failed request: {says}"
        );
        tried.push(sent[0].1.clone());
        let st = s.status().await;
        assert_eq!((st.cursor, st.waiting, st.failures), (5, 3, n as i32 + 1));
        let e = st.last_error.unwrap();
        assert!(e.contains(says) && !e.contains("s3cr3t"), "{e}");
        assert!(st.retry_in_s.is_some());
        // The backoff: a tick before its end sends nothing.
        s.tick(&h).await;
        assert!(c.take().is_empty());
        s.retry_now().await;
    }
    // Nothing is left over in the queue.
    let left = query_i64(
        &s.t.db,
        "SELECT count(*) FROM engine_jobs WHERE status <> 'done'",
    );
    assert_eq!(left.await.unwrap(), 0);

    // Back: the same entries with the same ids, then the rest.
    c.set(Mode::Ok);
    s.tick(&h).await;
    let sent = c.take();
    assert_eq!(entry_ids(&sent), [6, 7, 8]);
    assert!(
        tried.iter().all(|b| *b == sent[0].1),
        "a retry repeats the body"
    );
    let st = s.status().await;
    assert_eq!((st.cursor, st.failures, st.last_error), (8, 0, None));
    s.t.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn dropped_connections_open_changes_and_one_sender() {
    let Some(s) = Site::new("audit_push_edges").await else {
        return;
    };
    s.add(2).await;
    let (h, _) = s.handlers(&format!(
        "url = '{}'\nsecret_credential = 'siem.secret'",
        dropper().await
    ));
    s.tick(&h).await;
    let st = s.status().await;
    assert_eq!((st.cursor, st.failures), (0, 1));
    assert!(st.last_error.unwrap().contains("request failed"));
    s.retry_now().await;

    // A secret that is not there: nothing is sent unsigned.
    let c = Collector::start().await;
    for (setting, says) in [
        (
            "secret_env = 'HAMMERWRIGHT_TEST_NEVER_SET'",
            "HAMMERWRIGHT_TEST_NEVER_SET",
        ),
        ("secret_credential = 'nope'", "no credential nope"),
    ] {
        let (h, _) = s.handlers(&format!("url = '{}'\n{setting}", c.url));
        s.tick(&h).await;
        assert!(c.take().is_empty());
        assert!(s.status().await.last_error.unwrap().contains(says));
        s.retry_now().await;
    }

    // An entry still being saved holds back what came after it.
    let (h, _) = s.handlers(&format!(
        "url = '{}'\nsecret_credential = 'siem.secret'\nformat = 'cef'",
        c.url
    ));
    let mut late = s.t.db.begin().await.unwrap();
    engine_db::query(
        "INSERT INTO engine_audit (actor_kind, action, source, object_type, object_id)
         VALUES ('app', 'update', 'model', 'thing', 'late')",
    )
    .execute(&mut late)
    .await
    .unwrap();
    s.add(1).await;
    s.tick(&h).await;
    let sent = c.take();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].1.lines().count(), 2);
    assert!(
        sent[0]
            .1
            .lines()
            .all(|l| l.starts_with("CEF:0|Hammerwright|"))
    );
    assert_eq!(sent[0].0["content-type"], "text/plain; charset=utf-8");
    late.commit().await.unwrap();
    // Another sender at work: this one leaves it alone.
    let lease = Duration::from_secs(60);
    export::claim(&s.t.db, "another node", lease)
        .await
        .unwrap()
        .unwrap();
    s.tick(&h).await;
    assert!(c.take().is_empty());
    export::release(&s.t.db, "another node").await.unwrap();
    s.tick(&h).await;
    let sent = c.take();
    assert_eq!(sent[0].0[DELIVERY_HEADER], "3-4");
    assert!(sent[0].1.lines().next().unwrap().contains("cs3=late"));
    s.t.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_run_out_of_time_goes_on_in_a_new_job() {
    let Some(s) = Site::new("audit_push_long").await else {
        return;
    };
    let c = Collector::start().await;
    let cfg = s.config(&format!(
        "url = '{}'\nsecret_credential = 'siem.secret'\nbatch = 1",
        c.url
    ));
    let e = config(&cfg).unwrap().export.unwrap();
    let push = push::Push {
        to: engine_webhooks::Outbound::new(&e.url, SECTION, Duration::from_secs(5)).unwrap(),
        cfg: e,
        site: s.dir.path().to_path_buf(),
        label: "x".into(),
        db: s.t.db.clone(),
    };
    s.add(3).await;
    assert!(
        push.run("a", Duration::ZERO).await.unwrap(),
        "more is waiting"
    );
    assert_eq!(entry_ids(&c.take()), [1]);
    // The lease was given back with it.
    assert!(!push.run("b", Duration::from_secs(60)).await.unwrap());
    assert_eq!(entry_ids(&c.take()), [2, 3]);
    s.t.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_command_resumes_from_its_cursor() {
    let Some(s) = Site::new("audit_export_cmd").await else {
        return;
    };
    // More than a page.
    let n = export::PAGE as usize + 5;
    s.add(n).await;
    let write = |after: i64, f: Filter| {
        let db = s.t.db.clone();
        async move {
            let mut out = Vec::new();
            let wait = Duration::from_secs(10);
            let r = write_entries(&db, &f, after, wait, Format::Json, "x", &mut out).await;
            r.map(|(n, s)| (n, s.upto, String::from_utf8(out).unwrap()))
        }
    };
    let (count, cursor, text) = write(0, Filter::default()).await.unwrap();
    assert_eq!((count, cursor), (n as u64, n as i64));
    assert_eq!(text.lines().count(), n);
    assert!(!text.contains("hunter2"));
    s.add(2).await;
    let (count, next, _) = write(cursor, Filter::default()).await.unwrap();
    assert_eq!((count, next), (2, cursor + 2));
    // A filter moves the cursor past what it left out.
    let only = Filter {
        object_id: Some("t1".into()),
        ..Default::default()
    };
    let (count, upto, _) = write(0, only).await.unwrap();
    assert_eq!((count, upto), (2, next));
    let e = write(next + 1, Filter::default()).await.unwrap_err();
    assert!(e.to_string().contains("past the log's newest entry"), "{e}");

    // The doctor: the state, and no secret.
    s.config("url = 'https://siem.example/in?key=s3cr3t'\nsecret_credential = 'siem.secret'");
    let dir = s.dir.path().to_path_buf();
    let text = tokio::task::spawn_blocking(move || doctor_report(&dir))
        .await
        .unwrap();
    assert!(
        text.contains("POST https://siem.example/in?… (query hidden) as json"),
        "{text}"
    );
    assert!(text.contains(&format!("{next} entries waiting")), "{text}");
    assert!(!text.contains("s3cr3t") && !text.contains(SECRET), "{text}");
    s.t.cleanup().await;
}

#[test]
fn the_cursor_file() {
    let d = tempfile::tempdir().unwrap();
    let f = d.path().join("cursor");
    assert_eq!(read_cursor(&f).unwrap(), 0);
    write_cursor(&f, 41).unwrap();
    write_cursor(&f, 42).unwrap();
    assert_eq!(read_cursor(&f).unwrap(), 42);
    std::fs::write(&f, "soon").unwrap();
    assert!(read_cursor(&f).is_err());
}

#[test]
fn the_section_is_checked() {
    let cfg = |export: &str| {
        let text = format!("[site]\nname = 'S'\n[audit.export]\n{export}");
        let c: SiteConfig = toml::from_str(&text).unwrap();
        config(&c).map(|_| ()).map_err(|e| format!("{e:#}"))
    };
    cfg("url = 'https://siem.example/'\nsecret_env = 'X'").unwrap();
    cfg("url = 'http://127.0.0.1:9/'\nsecret_credential = 'siem'").unwrap();
    let e = cfg("url = 'http://siem.example/'\nsecret_env = 'X'").unwrap_err();
    assert!(e.contains("https://"), "{e}");
    let e = cfg("url = 'https://u:pw@siem.example/'\nsecret_env = 'X'").unwrap_err();
    assert!(e.contains("password") && !e.contains("pw@"), "{e}");
    let e = cfg("url = 'https://siem.example/'\nsecret = 'hunter2'").unwrap_err();
    assert!(
        e.contains("never go in site.toml") && !e.contains("hunter2"),
        "{e}"
    );
    assert!(cfg("url = 'https://siem.example/'\nsecret_env = 'X'\nevery = '1s'").is_err());
}

#[test]
fn the_state_in_words() {
    let mut s = Status::default();
    assert_eq!(
        summary(&s),
        "audit export: up to date; nothing delivered yet"
    );
    s.waiting = 3;
    s.lag_s = Some(90);
    s.sent_s_ago = Some(95);
    s.cursor = 7;
    s.failures = 2;
    s.last_error = Some("answered 500".into());
    s.last_error_s_ago = Some(5);
    assert_eq!(
        summary(&s),
        "audit export: 3 entries waiting, the oldest for 90 s; last delivery 95 s ago (cursor 7); \
         FAILING (2 in a row, last 5 s ago): answered 500"
    );
}
