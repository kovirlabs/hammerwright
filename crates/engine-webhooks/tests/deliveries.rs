//! Outbound webhooks end to end: an app model saved through the lifecycle
//! queues a delivery in its transaction, the job queue sends it to a local
//! server (nothing leaves the machine), signed; failures are recorded and
//! retried; a rolled-back save sends nothing. Needs ENGINE_TEST_DATABASE_URL.

use std::sync::{Arc, Mutex};

use axum::http::{HeaderMap, StatusCode};
use engine_db::migrate;
use engine_db::testing::TestDb;
use engine_jobs::{Handlers, JobsConfig, WorkerOptions};
use engine_lifecycle::model::{Model, Models, SaveError};
use engine_lifecycle::{Action, Actor, Lifecycle, Rules};
use engine_webhooks::{
    DELIVERY_HEADER, EVENT_HEADER, SIGNATURE_HEADER, TOLERANCE_SECONDS, Webhooks, signature,
};
use serde_json::{Value, json};

const SECRET_ENV: &str = "HAMMERWRIGHT_TEST_WEBHOOK_SECRET";

#[derive(Clone, Default)]
struct Seen(Arc<Mutex<Vec<(HeaderMap, String)>>>);

/// A receiver on this machine: records requests, answers with the status
/// in `answer` (200 at first).
async fn receiver(answer: Arc<Mutex<u16>>) -> (String, Seen) {
    let seen = Seen::default();
    let s = seen.clone();
    let app = axum::Router::new().fallback(move |headers: HeaderMap, body: String| {
        let (s, answer) = (s.clone(), answer.clone());
        async move {
            s.0.lock().unwrap().push((headers, body));
            StatusCode::from_u16(*answer.lock().unwrap()).unwrap()
        }
    });
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    (format!("http://{addr}/hook?key=s3cr3t"), seen)
}

fn config(url: &str) -> Vec<toml::Table> {
    let t: toml::Table = toml::from_str(&format!(
        "[[webhooks]]\nname = 'crm'\nurl = '{url}'\nevents = ['model.signup.*']\n\
         secret_env = '{SECRET_ENV}'\nmax_attempts = 3\n\
         [[webhooks]]\nname = 'deletes'\nurl = '{url}'\nevents = ['*.*.delete']\n\
         secret_env = '{SECRET_ENV}'"
    ))
    .unwrap();
    t["webhooks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_table().unwrap().clone())
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn model_events_are_signed_queued_delivered_and_retried() {
    let Some(t) = TestDb::create("webhook_deliveries").await else {
        return;
    };
    // SAFETY: the only test in this binary; nothing else reads or writes the
    // environment while it runs.
    unsafe { std::env::set_var(SECRET_ENV, "whsec_local_test") };
    let mut all = engine_lifecycle::migrations();
    all.extend(engine_jobs::migrations());
    all.extend(engine_webhooks::migrations());
    all.push(migrate::Migration::new(
        "app/0001_signups",
        "CREATE TABLE app_signups (id bigserial PRIMARY KEY, email text NOT NULL,
             password_hash text, created_at timestamptz NOT NULL DEFAULT now());
         CREATE UNIQUE INDEX app_signups_email ON app_signups (email);",
    ));
    migrate::apply(&t.db, &all).await.unwrap();

    let answer = Arc::new(Mutex::new(200u16));
    let (url, seen) = receiver(answer.clone()).await;
    let hooks = Webhooks::from_config(&config(&url)).unwrap().unwrap();
    let mut life = Lifecycle::new();
    life.model(
        Model::new("signup", "app_signups").field(
            "email",
            Rules::new()
                .required()
                .pattern("[^@\\s]+@[^@\\s]+")
                .pattern_message("is not an email address")
                .unique(),
        ),
    );
    life.before(
        "signup",
        &[Action::Create],
        Arc::new(|mut ch| {
            Box::pin(async move {
                if let Some(e) = ch.text("email").map(str::to_lowercase) {
                    ch.set("email", e);
                }
                Ok(ch)
            })
        }),
    );
    life.sink(engine_webhooks::sink(hooks.clone()));
    assert!(engine_lifecycle::attach(&t.db, life));
    let mut handlers = Handlers::new();
    engine_webhooks::register(&mut handlers, hooks, t.db.clone());
    let opts = WorkerOptions::from_config(&JobsConfig::default()).unwrap();
    let models = Models::new(t.db.clone());
    let actor = Actor::app("signup form");

    // Rules first: nothing is saved or sent.
    match models
        .create("signup", json!({ "email": "nope" }), &actor)
        .await
        .unwrap_err()
    {
        SaveError::Invalid(e) => assert_eq!(e.get("email"), Some("is not an email address")),
        other => panic!("{other}"),
    }
    match models
        .create("signup", json!({ "emial": "a@b.c" }), &actor)
        .await
        .unwrap_err()
    {
        SaveError::Invalid(e) => {
            assert_eq!(e.get("emial"), Some("is not a column of `app_signups`"));
            assert_eq!(e.get("email"), Some("is required"));
        }
        other => panic!("{other}"),
    }

    // A create: the hook lower-cases, the delivery is queued with it.
    let row = models
        .create(
            "signup",
            json!({ "email": "Ada@Example.org", "password_hash": "argon2..." }),
            &actor,
        )
        .await
        .unwrap();
    assert_eq!(row["email"], "ada@example.org");
    let id = row["id"].as_i64().unwrap();
    match models
        .create("signup", json!({ "email": "ADA@example.org" }), &actor)
        .await
        .unwrap_err()
    {
        SaveError::Invalid(e) => assert_eq!(e.get("email"), Some("is already used")),
        other => panic!("{other}"),
    }
    let (list, n) = engine_webhooks::deliveries(&t.db, None, None, 10, 0)
        .await
        .unwrap();
    assert_eq!((n, list[0].status.as_str()), (1, "pending"));
    assert!(
        seen.0.lock().unwrap().is_empty(),
        "the save never waits for the network"
    );

    let ran = engine_jobs::run_pending(&t.db, &handlers, &opts)
        .await
        .unwrap();
    assert_eq!(ran.done.len(), 1, "{ran:?}");
    {
        let got = seen.0.lock().unwrap();
        assert_eq!(got.len(), 1);
        let (h, body) = &got[0];
        let sig = h.get(SIGNATURE_HEADER).and_then(|v| v.to_str().ok());
        let now = engine_db::sleep::unix_now();
        signature::verify(
            sig,
            body.as_bytes(),
            "whsec_local_test",
            now,
            TOLERANCE_SECONDS,
        )
        .expect("the signature verifies with the shared secret");
        assert!(signature::verify(sig, body.as_bytes(), "other", now, TOLERANCE_SECONDS).is_err());
        assert!(
            signature::verify(
                sig,
                body.as_bytes(),
                "whsec_local_test",
                now + 301,
                TOLERANCE_SECONDS
            )
            .is_err(),
            "outside the replay window"
        );
        assert_eq!(h[EVENT_HEADER], "model.signup.create");
        assert_eq!(h[DELIVERY_HEADER], list[0].id.to_string());
        let b: Value = serde_json::from_str(body).unwrap();
        assert_eq!(b["event"], "model.signup.create");
        assert_eq!(
            b["object"],
            json!({ "source": "model", "type": "signup", "id": id.to_string() })
        );
        assert_eq!(b["actor"]["kind"], "app");
        assert_eq!(b["data"]["email"], "ada@example.org");
        assert_eq!(b["data"]["password_hash"], "[redacted]");
        assert_eq!(b["changes"]["password_hash"], json!({ "to": "[redacted]" }));
    }
    let (list, _) = engine_webhooks::deliveries(&t.db, Some("crm"), None, 10, 0)
        .await
        .unwrap();
    assert_eq!(list[0].status, "delivered");
    assert_eq!((list[0].attempts, list[0].last_status), (1, Some(200)));

    // The receiver fails: recorded on the delivery, retried by the queue.
    *answer.lock().unwrap() = 503;
    models
        .update("signup", id, json!({ "email": "ada@example.net" }), &actor)
        .await
        .unwrap();
    let ran = engine_jobs::run_pending(&t.db, &handlers, &opts)
        .await
        .unwrap();
    assert_eq!(ran.failed.len(), 1, "{ran:?}");
    assert!(
        !ran.failed[0].2.contains("s3cr3t"),
        "no query string in errors: {ran:?}"
    );
    let (list, _) = engine_webhooks::deliveries(&t.db, None, Some("pending"), 10, 0)
        .await
        .unwrap();
    assert_eq!(list[0].event, "model.signup.update");
    assert_eq!((list[0].attempts, list[0].last_status), (1, Some(503)));
    assert_eq!(
        list[0].last_error.as_deref(),
        Some("answered 503 Service Unavailable")
    );
    *answer.lock().unwrap() = 204;
    engine_db::query("UPDATE engine_jobs SET run_at = now() WHERE status = 'queued'")
        .execute(&t.db)
        .await
        .unwrap();
    let ran = engine_jobs::run_pending(&t.db, &handlers, &opts)
        .await
        .unwrap();
    assert_eq!(ran.done.len(), 1, "{ran:?}");
    let got = seen.0.lock().unwrap().clone();
    assert_eq!(got[1].1, got[2].1, "a retry sends the same body");
    assert_eq!(got[1].0[DELIVERY_HEADER], got[2].0[DELIVERY_HEADER]);

    // A delete matches both endpoints; a refused one sends nothing.
    models.delete("signup", id, &actor).await.unwrap();
    let (list, n) = engine_webhooks::deliveries(&t.db, None, Some("pending"), 10, 0)
        .await
        .unwrap();
    assert_eq!(n, 2, "{list:?}");
    assert!(matches!(
        models.delete("signup", id, &actor).await.unwrap_err(),
        SaveError::NotFound { .. }
    ));
    // The secret gone: attempts fail with a reason, never unsigned.
    unsafe { std::env::remove_var(SECRET_ENV) };
    let ran = engine_jobs::run_pending(&t.db, &handlers, &opts)
        .await
        .unwrap();
    assert_eq!(ran.failed.len(), 2, "{ran:?}");
    assert_eq!(seen.0.lock().unwrap().len(), 3);
    let (list, _) = engine_webhooks::deliveries(&t.db, Some("deletes"), None, 10, 0)
        .await
        .unwrap();
    assert!(list[0].last_error.as_deref().unwrap().contains(SECRET_ENV));

    // The audit log has every model change, secrets redacted.
    let (rows, total) = engine_lifecycle::audit::list(&t.db, &Default::default(), 10, 0)
        .await
        .unwrap();
    assert_eq!(total, 3);
    assert_eq!(rows[0].action, "delete");
    assert_eq!(rows[0].source, "model");
    assert_eq!(
        rows[2].changes["password_hash"],
        json!({ "to": "[redacted]" })
    );
    assert_eq!(
        rows[1].changes,
        json!({ "email": { "from": "ada@example.org", "to": "ada@example.net" } })
    );
    t.cleanup().await;
}
