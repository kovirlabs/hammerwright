//! The fault-injection suite (DECISIONS.md, "Compartments: the core";
//! `scripts/check-compartments.sh`): every compartment of a site with
//! everything switched on is broken in turn with each fault (a panic, a
//! database error, a timeout, a misconfiguration, a used-up pool share).
//! For each one:
//!
//! * published pages, the health endpoint and every other feature keep
//!   working (a feature whose own page is a page rendered per request is
//!   not asked to while `pages` is the broken one);
//! * the broken feature answers "temporarily unavailable" (`503`,
//!   `Retry-After`; its jobs wait in the queue) and the health endpoint
//!   says so, with the reason;
//! * once the fault is removed it recovers on its own.
//!
//! Every state change is in the audit log. Driven in-process with the test
//! client on PostgreSQL (skipped without ENGINE_TEST_DATABASE_URL). Needs
//! `--features app,payments,testing,fault-injection` (`--all-features`):
//! the fault hooks exist only with `fault-injection` in a debug build.

#![cfg(all(
    feature = "testing",
    feature = "fault-injection",
    feature = "app",
    feature = "payments",
    debug_assertions
))]

use std::sync::Arc;
use std::time::{Duration, Instant};

mod compartment_site;

use compartment_site::{app, site};
use engine_cli::testing::{Client, TestApp, TestResponse};
use engine_core::compartments::{BreakerConfig, Compartment, Fault, Registry, State};
use serde_json::{Value as Json, json};

/// What the suite breaks, and how it uses each one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Feature {
    SignIn,
    Pages,
    Publish,
    Editing,
    Forms,
    Payments,
    Search,
    Realtime,
    Api,
    App,
    Jobs,
    Mail,
}

const FEATURES: [Feature; 12] = [
    Feature::SignIn,
    Feature::Pages,
    Feature::Publish,
    Feature::Editing,
    Feature::Forms,
    Feature::Payments,
    Feature::Search,
    Feature::Realtime,
    Feature::Api,
    Feature::App,
    Feature::Jobs,
    Feature::Mail,
];

impl Feature {
    fn compartment(self) -> Compartment {
        match self {
            Feature::SignIn => Compartment::SignIn,
            Feature::Pages => Compartment::Pages,
            Feature::Publish => Compartment::Publish,
            Feature::Editing => Compartment::Editing,
            Feature::Forms => Compartment::Forms,
            Feature::Payments => Compartment::Payments,
            Feature::Search => Compartment::Search,
            Feature::Realtime => Compartment::Realtime,
            Feature::Api => Compartment::Api,
            Feature::App => Compartment::App,
            Feature::Jobs => Compartment::Jobs,
            Feature::Mail => Compartment::Mail,
        }
    }

    /// Its own user interface is a page rendered per request (so it is
    /// not used while `pages` is broken).
    fn needs_pages(self) -> bool {
        matches!(self, Feature::Search | Feature::Forms)
    }

    fn is_job(self) -> bool {
        matches!(self, Feature::Jobs | Feature::Mail)
    }
}

struct Suite {
    app: TestApp,
    visitor: Client,
    admin: Client,
    reg: Arc<Registry>,
    n: std::sync::atomic::AtomicU64,
}

const JOB_OF_MAIL: &str = "mail.send";

impl Suite {
    fn job_kind(f: Feature) -> &'static str {
        match f {
            Feature::Mail => JOB_OF_MAIL,
            _ => "test.ping",
        }
    }

    fn job_payload(f: Feature) -> Json {
        match f {
            Feature::Mail => json!({
                "to": "someone@example.org", "to_name": "Someone", "subject": "Hello",
                "text": "Hello.", "html": null, "template": "test",
            }),
            _ => json!({}),
        }
    }

    /// Use `f` once: `Ok` when it did its job, else what it answered.
    async fn exercise(&self, f: Feature) -> Result<(), String> {
        let resp = match f {
            Feature::SignIn => self.visitor.get("/account/login/").await,
            Feature::Pages => self.visitor.get("/login/").await,
            Feature::Publish => {
                // A product whose page is not on disk yet: rendered on the
                // miss.
                let n = self.n.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let p = self
                    .app
                    .factory("product")
                    .set("title", format!("Pan {n}"))
                    .set("price", 1200)
                    .create()
                    .await;
                let slug = p["slug"].as_str().unwrap().to_string();
                self.visitor.get(&format!("/shop/{slug}/")).await
            }
            Feature::Editing => self.admin.get("/admin/").await,
            Feature::Forms => {
                let page = self.visitor.get("/contact/").await;
                if page.status() != 200 {
                    return Err(describe("/contact/", &page));
                }
                page.form("form")
                    .set("message", "Hello there")
                    .request()
                    .no_redirects()
                    .await
            }
            Feature::Payments => {
                self.visitor
                    .post("/_engine/payments/webhook/fake/")
                    .body("{}", "application/json")
                    .await
            }
            Feature::Search => self.visitor.get("/find/?q=pan").await,
            Feature::Realtime => {
                // A stream that opens is the feature working (`live`
                // panics when it does not).
                let c = self.visitor.clone();
                return match tokio::spawn(async move { c.live(&["c:product"]).await }).await {
                    Ok(_stream) => Ok(()),
                    Err(e) => Err(format!("the live stream did not open: {e}")),
                };
            }
            Feature::Api => self.visitor.get("/api/v1/").await,
            Feature::App => self.visitor.get("/hello/").await,
            Feature::Jobs | Feature::Mail => {
                let kind = Self::job_kind(f);
                let id = self.app.enqueue(kind, Self::job_payload(f)).await;
                let ran = self.app.run_jobs().await;
                if ran.done.iter().any(|(i, _)| *i == id) {
                    return Ok(());
                }
                return Err(format!("job {id} ({kind}) did not run: {ran:?}"));
            }
        };
        let s = resp.status().as_u16();
        if s < 500 {
            Ok(())
        } else {
            Err(describe(&format!("{f:?}"), &resp))
        }
    }

    /// `f` answers "temporarily unavailable": `503` with `Retry-After`
    /// and the styled page (or JSON), or for a job compartment, its new
    /// job waits in the queue.
    async fn assert_unavailable(&self, f: Feature, fault: Fault) {
        if f.is_job() {
            // As for requests: one job may be the trial (it fails, the
            // fault is still in); the next one waits in the queue.
            let kind = Self::job_kind(f);
            for _ in 0..6 {
                let id = self.app.enqueue(kind, Self::job_payload(f)).await;
                let ran = self.app.run_jobs().await;
                let ran_it = ran.done.iter().any(|(i, _)| *i == id)
                    || ran.failed.iter().any(|(i, _, _)| *i == id);
                assert!(
                    !ran.done.iter().any(|(i, _)| *i == id),
                    "{f:?} / {fault:?}: its job succeeded while broken: {ran:?}"
                );
                if !ran_it {
                    return;
                }
            }
            panic!("{f:?} / {fault:?}: its jobs kept running while broken");
        }
        let path = match f {
            Feature::SignIn => "/account/login/".to_string(),
            Feature::Pages => "/login/".to_string(),
            Feature::Publish => {
                let n = self.n.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let p = self
                    .app
                    .factory("product")
                    .set("title", format!("Pan {n}"))
                    .set("price", 1200)
                    .create()
                    .await;
                format!("/shop/{}/", p["slug"].as_str().unwrap())
            }
            Feature::Editing => "/admin/".into(),
            Feature::Forms => "/_engine/forms/contact/".into(),
            Feature::Payments => "/_engine/payments/webhook/fake/".into(),
            Feature::Search => "/find/?q=pan".into(),
            Feature::Realtime => "/_engine/live?tags=c:product".into(),
            Feature::Api => "/api/v1/".into(),
            Feature::App => "/hello/".into(),
            Feature::Jobs | Feature::Mail => unreachable!(),
        };
        let client = if f == Feature::Editing {
            &self.admin
        } else {
            &self.visitor
        };
        // The breaker's wait is short here: a request may be its trial,
        // which fails (the fault is still in) and opens it again; the
        // next one is refused.
        let mut resp = None;
        for _ in 0..6 {
            let req = if matches!(f, Feature::Forms | Feature::Payments) {
                client.post(&path).body("{}", "application/json")
            } else {
                client.get(&path)
            };
            let r = tokio::time::timeout(Duration::from_secs(10), req)
                .await
                .unwrap_or_else(|_| panic!("{f:?} / {fault:?}: {path} did not answer"));
            // Refused by its compartment (not a handler's own 503).
            let refused = r.status() == 503 && r.header("x-hammerwright-compartment").is_some();
            resp = Some(r);
            if refused {
                break;
            }
        }
        let resp = resp.expect("asked");
        assert_eq!(
            resp.status(),
            503,
            "{f:?} / {fault:?}: {path}: {}",
            describe(&path, &resp)
        );
        assert!(
            resp.header("retry-after").is_some(),
            "{f:?} / {fault:?}: {path} has no Retry-After"
        );
        let text = resp.text().to_ascii_lowercase();
        assert!(
            text.contains("temporarily unavailable") || text.contains("temporarily_unavailable"),
            "{f:?} / {fault:?}: {path}: {text}"
        );
    }

    /// The health endpoint answers and reports `c` as `want`.
    async fn health_says(&self, c: Compartment, want: State) -> Json {
        let h = self.visitor.get("/_engine/health").await;
        assert_eq!(h.status(), 200, "health: {}", h.text());
        let body: Json = h.json();
        let list = body["compartments"]
            .as_array()
            .expect("detail for a local caller");
        let me = list
            .iter()
            .find(|x| x["name"] == c.name())
            .unwrap_or_else(|| panic!("{c} not in {body}"));
        assert_eq!(me["state"], want.name(), "{body}");
        if want != State::Up {
            assert!(me["reason"].is_string(), "a reason: {me}");
        }
        body
    }

    /// Use `f` until its compartment is degraded (or off).
    async fn break_it(&self, f: Feature, fault: Fault) {
        let c = f.compartment();
        let t0 = Instant::now();
        while self.reg.state(c) == Some(State::Up) {
            assert!(
                t0.elapsed() < Duration::from_secs(30),
                "{f:?} / {fault:?}: never degraded: {:?}",
                self.reg.snapshot()
            );
            let _ = self.exercise(f).await;
        }
    }

    /// `f` comes back on its own once the fault is gone.
    async fn recovers(&self, f: Feature, fault: Fault) {
        let c = f.compartment();
        let t0 = Instant::now();
        loop {
            let worked = self.exercise(f).await;
            if worked.is_ok() && self.reg.state(c) == Some(State::Up) {
                break;
            }
            assert!(
                t0.elapsed() < Duration::from_secs(20),
                "{f:?} / {fault:?}: did not recover: {worked:?} {:?}",
                self.reg.snapshot()
            );
            tokio::time::sleep(Duration::from_millis(60)).await;
        }
    }
}

fn describe(what: &str, r: &TestResponse) -> String {
    // The text without the unavailable page's styles.
    let t = r.text();
    let t = match (t.find("<style>"), t.find("</style>")) {
        (Some(a), Some(b)) if a < b => format!("{}{}", &t[..a], &t[b + 8..]),
        _ => t.to_string(),
    };
    let end = t.char_indices().nth(600).map_or(t.len(), |(i, _)| i);
    format!(
        "{what}: {} [{}] {}",
        r.status(),
        r.header("x-hammerwright-compartment").unwrap_or("-"),
        &t[..end]
    )
}

#[test]
fn every_compartment_fails_alone_and_recovers() {
    // The fake payment provider only runs with this set; before any thread
    // reads the environment.
    // SAFETY: the only test in this binary, before its runtime starts.
    unsafe { std::env::set_var("ENGINE_PAYMENTS_FAKE", "1") };
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(suite());
}

async fn suite() {
    let dir = site();
    let Some(app) = TestApp::new(&dir).app(app()).start().await else {
        let _ = std::fs::remove_dir_all(&dir);
        return;
    };
    let reg = app.compartments().clone();
    // Short waits so the suite runs in seconds: a breaker opens after
    // three failures, a trial comes 100 ms later, a share is waited for
    // 100 ms.
    reg.set_config(BreakerConfig {
        window: Duration::from_secs(30),
        min_failures: 3,
        failure_ratio: 0.5,
        open_for: Duration::from_millis(100),
        max_open_for: Duration::from_millis(400),
        start_retry: Duration::from_millis(50),
        share_wait: Duration::from_millis(100),
    });
    let admin = app.client();
    admin.login_as(&["admin"]).await;
    let s = Suite {
        visitor: app.client(),
        admin,
        reg: reg.clone(),
        app,
        n: Default::default(),
    };
    // Everything works to begin with.
    for f in FEATURES {
        assert!(
            reg.present(f.compartment()),
            "{f:?} is wired: {:?}",
            reg.snapshot()
        );
        s.exercise(f)
            .await
            .unwrap_or_else(|e| panic!("{f:?} before any fault: {e}"));
    }
    let published = s.visitor.get("/shop/").await;
    published.assert_status(200);

    let started = Instant::now();
    for f in FEATURES {
        for fault in Fault::ALL {
            let c = f.compartment();
            // A hang is cut at a short deadline (search runs inside a page
            // and gives up first); the others keep theirs, so a slow
            // commit on a busy disk never ends their requests.
            let deadline = reg.deadline(c);
            if fault == Fault::Timeout {
                reg.set_deadline(c, Duration::from_millis(400));
            }
            reg.inject(c, fault);
            s.break_it(f, fault).await;
            let want = if fault == Fault::Misconfig {
                State::Off
            } else {
                State::Degraded
            };
            assert_eq!(reg.state(c), Some(want), "{f:?} / {fault:?}");
            // Published pages and the health endpoint.
            s.visitor
                .get("/shop/")
                .await
                .assert_status(200)
                .assert_contains("Shop");
            s.health_says(c, want).await;
            // Every other feature.
            for other in FEATURES {
                if other == f || (f == Feature::Pages && other.needs_pages()) {
                    continue;
                }
                let t = Instant::now();
                s.exercise(other)
                    .await
                    .unwrap_or_else(|e| panic!("{other:?} while {f:?} has a {fault:?}: {e}"));
                if t.elapsed() > Duration::from_secs(2) {
                    eprintln!(
                        "slow: {other:?} took {:.1} s while {f:?} has a {fault:?}",
                        t.elapsed().as_secs_f64()
                    );
                }
            }
            // The broken one answers "temporarily unavailable".
            let t = Instant::now();
            s.assert_unavailable(f, fault).await;
            // And recovers on its own.
            reg.clear(c);
            reg.set_deadline(c, deadline);
            s.recovers(f, fault).await;
            if t.elapsed() > Duration::from_secs(3) {
                eprintln!(
                    "slow: {f:?} took {:.1} s to answer and recover from a {fault:?}",
                    t.elapsed().as_secs_f64()
                );
            }
            s.health_says(c, State::Up).await;
            eprintln!(
                "ok: {f:?} / {} ({:.1} s)",
                fault.name(),
                started.elapsed().as_secs_f64()
            );
        }
    }

    // Every change is in the audit log (written beside the request).
    let t0 = Instant::now();
    let want = (FEATURES.len() * Fault::ALL.len() * 2) as i64;
    loop {
        let n = engine_db::testing::query_i64(
            s.app.db(),
            "SELECT count(*) FROM engine_audit WHERE object_type = 'compartment'",
        )
        .await
        .unwrap();
        if n >= want {
            break;
        }
        assert!(
            t0.elapsed() < Duration::from_secs(10),
            "{n} compartment changes audited, {want} expected"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let row = engine_db::testing::query_text(
        s.app.db(),
        "SELECT action || ' ' || object_id || ' ' || coalesce(note, '') FROM engine_audit \
         WHERE object_type = 'compartment' AND action = 'degrade' ORDER BY id LIMIT 1",
    )
    .await
    .unwrap();
    assert!(row.starts_with("degrade sign-in "), "{row}");
    drop(s);
    let _ = std::fs::remove_dir_all(&dir);
}
