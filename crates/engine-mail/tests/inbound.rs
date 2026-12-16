//! Inbound mail and delivery reports through the signed webhooks (a fake
//! provider), and the suppression list on the way out,
//! read back from Mailpit. Skipped without ENGINE_TEST_DATABASE_URL (and,
//! for the sending half, ENGINE_TEST_SMTP_URL and ENGINE_TEST_MAILPIT_URL).

use std::time::Duration;

use engine_db::migrate;
use engine_db::testing::{TestDb, query_i64};
use engine_jobs::{Handlers, Jobs, WorkerOptions};
use engine_mail::testing::{FakeProvider, Mailpit};
use engine_mail::{MailConfig, Mailer, inbound, suppress};

const SECRET: &str = "a-test-secret-of-some-length";

async fn serve(router: axum::Router) -> String {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(l, router).await.unwrap() });
    format!("http://{addr}")
}

async fn post(base: &str, path: &str, body: Vec<u8>, sig: Option<String>) -> (u16, String) {
    let mut r = reqwest::Client::new()
        .post(format!("{base}{path}"))
        .header("content-type", "application/json");
    if let Some(s) = sig {
        r = r.header("Hammerwright-Signature", s);
    }
    let resp = r.body(body).send().await.unwrap();
    (resp.status().as_u16(), resp.text().await.unwrap())
}

const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR";

fn message(id: &str) -> Vec<u8> {
    use base64::Engine as _;
    let b64 = |b: &[u8]| base64::engine::general_purpose::STANDARD.encode(b);
    format!(
        "From: Visitor <visitor@example.test>\r\nTo: support@site.test\r\nSubject: Help\r\n\
         Message-ID: <{id}@example.test>\r\nMIME-Version: 1.0\r\n\
         Content-Type: multipart/mixed; boundary=\"b\"\r\n\r\n\
         --b\r\nContent-Type: text/plain\r\n\r\nMy order is late.\r\n\
         --b\r\nContent-Type: application/pdf; name=\"photo.pdf\"\r\n\
         Content-Disposition: attachment; filename=\"photo.pdf\"\r\n\
         Content-Transfer-Encoding: base64\r\n\r\n{}\r\n\
         --b\r\nContent-Type: image/png; name=\"logo.png\"\r\n\
         Content-Disposition: attachment; filename=\"logo.png\"\r\n\
         Content-Transfer-Encoding: base64\r\n\r\n{}\r\n--b--\r\n",
        b64(b"<svg xmlns=\"http://www.w3.org/2000/svg\"><script/></svg>"),
        b64(PNG),
    )
    .into_bytes()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn inbound_mail_is_checked_stored_and_routed_and_reports_suppress() {
    let Some(t) = TestDb::create("mail_inbound_webhooks").await else {
        return;
    };
    let mut m = engine_jobs::migrations();
    m.extend(engine_mail::migrations());
    migrate::apply(&t.db, &m).await.unwrap();
    let jobs = Jobs::new(t.db.clone());
    let table: toml::Table = toml::from_str(
        "[inbound]\nmax_bytes = 4096\nroutes = [{ address = 'support@site.test', job = 'support.ticket' }]",
    )
    .unwrap();
    let cfg = MailConfig::from_site(Some(&table)).unwrap();
    let base =
        serve(engine_mail::web::router(jobs.clone(), cfg.inbound, Some(SECRET.into())).unwrap())
            .await;
    let fake = FakeProvider::new(SECRET);

    // Routed: stored once with its attachment checks, and a job queued.
    let body = FakeProvider::inbound_body(
        "visitor@example.test",
        &["Support@Site.test", "nobody@site.test"],
        &message("m1"),
    );
    let (st, text) = post(
        &base,
        "/_engine/mail/inbound/",
        body.clone(),
        Some(fake.sign(&body)),
    )
    .await;
    assert_eq!(st, 200, "{text}");
    let out: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(out["unrouted"], serde_json::json!(["nobody@site.test"]));
    let id = out["routed"][0][1].as_i64().unwrap();
    let msg = inbound::get(&t.db, id).await.unwrap().unwrap();
    assert_eq!(msg.recipient, "support@site.test");
    assert_eq!(msg.from_header, "visitor@example.test");
    assert_eq!(msg.subject, "Help");
    assert!(msg.text().contains("My order is late."));
    let checks = msg.attachments.as_array().unwrap();
    assert_eq!(checks.len(), 2);
    assert!(
        checks[0]["refused"].as_str().unwrap().contains("SVG"),
        "{checks:?}"
    );
    assert_eq!(checks[1]["mime"], "image/png");
    let ok = msg.attachments();
    assert_eq!(
        (ok.len(), ok[0].name.as_str(), ok[0].mime),
        (1, "logo.png", "image/png")
    );
    assert_eq!(
        query_i64(
            &t.db,
            &format!(
                "SELECT count(*) FROM engine_jobs WHERE kind = 'support.ticket' \
             AND (payload->>'inbound_id')::bigint = {id} AND id = {}",
                msg.job_id.unwrap()
            )
        )
        .await
        .unwrap(),
        1
    );
    // The provider's retry is stored once.
    let (st, text) = post(
        &base,
        "/_engine/mail/inbound/",
        body.clone(),
        Some(fake.sign(&body)),
    )
    .await;
    assert_eq!(st, 200);
    assert!(
        text.contains("\"duplicate\":[\"support@site.test\"]"),
        "{text}"
    );

    // Refused: no or a wrong or an old signature, too large, not mail.
    assert_eq!(
        post(&base, "/_engine/mail/inbound/", body.clone(), None)
            .await
            .0,
        401
    );
    let wrong = FakeProvider::new("another-secret-entirely").sign(&body);
    assert_eq!(
        post(&base, "/_engine/mail/inbound/", body.clone(), Some(wrong))
            .await
            .0,
        401
    );
    let old = fake.sign_at(&body, engine_db::Timestamp::now().unix() - 600);
    assert_eq!(
        post(&base, "/_engine/mail/inbound/", body.clone(), Some(old))
            .await
            .0,
        401
    );
    let mut big = message("m2");
    big.extend(std::iter::repeat_n(b'x', 5000));
    let body = FakeProvider::inbound_body("", &["support@site.test"], &big);
    assert_eq!(
        post(
            &base,
            "/_engine/mail/inbound/",
            body.clone(),
            Some(fake.sign(&body))
        )
        .await
        .0,
        413
    );
    let body = FakeProvider::inbound_body("", &["support@site.test"], b"\x00\x01");
    assert_eq!(
        post(
            &base,
            "/_engine/mail/inbound/",
            body.clone(),
            Some(fake.sign(&body))
        )
        .await
        .0,
        422
    );
    assert_eq!(
        query_i64(&t.db, "SELECT count(*) FROM engine_mail_inbound")
            .await
            .unwrap(),
        1
    );

    // Reports: hard bounces and complaints suppress; soft bounces don't.
    let body = FakeProvider::events_body(&[
        ("bounce", "Gone@Example.test", true),
        ("bounce", "full@example.test", false),
        ("complaint", "angry@example.test", false),
        ("delivered", "fine@example.test", false),
    ]);
    assert_eq!(
        post(&base, "/_engine/mail/events/", body.clone(), None)
            .await
            .0,
        401
    );
    let (st, text) = post(
        &base,
        "/_engine/mail/events/",
        body.clone(),
        Some(fake.sign(&body)),
    )
    .await;
    assert_eq!(
        (st, text.as_str()),
        (200, "{\"ignored\":2,\"suppressed\":2}")
    );
    assert_eq!(
        suppress::check(&t.db, "gone@example.test")
            .await
            .unwrap()
            .as_deref(),
        Some("bounce")
    );
    assert!(
        suppress::check(&t.db, "full@example.test")
            .await
            .unwrap()
            .is_none()
    );
    // A later bounce keeps a complaint a complaint, and counts.
    let body = FakeProvider::events_body(&[("bounce", "angry@example.test", true)]);
    post(
        &base,
        "/_engine/mail/events/",
        body.clone(),
        Some(fake.sign(&body)),
    )
    .await;
    let (list, total) = suppress::list(&t.db, 10, 0).await.unwrap();
    assert_eq!(total, 2);
    let angry = list
        .iter()
        .find(|e| e.address == "angry@example.test")
        .unwrap();
    assert_eq!((angry.reason.as_str(), angry.hits), ("complaint", 2));
    assert!(suppress::remove(&t.db, "ANGRY@example.test").await.unwrap());
    assert!(
        suppress::check(&t.db, "angry@example.test")
            .await
            .unwrap()
            .is_none()
    );
}

fn options() -> WorkerOptions {
    WorkerOptions {
        id: engine_jobs::worker_id(),
        concurrency: 2,
        poll: Duration::from_millis(100),
        lease: Duration::from_secs(30),
        grace: Duration::from_secs(5),
        retry_base_seconds: 0.1,
        retry_max_seconds: 0.5,
        timeout: Duration::from_secs(30),
        schedules: Vec::new(),
        compartments: None,
        leader: None,
        leader_kinds: Vec::new(),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn suppressed_addresses_are_skipped() {
    let Some(mp) = Mailpit::from_env("suppressed_addresses_are_skipped") else {
        return;
    };
    let Some(t) = TestDb::create("mail_suppress").await else {
        return;
    };
    let mut m = engine_jobs::migrations();
    m.extend(engine_mail::migrations());
    migrate::apply(&t.db, &m).await.unwrap();
    let jobs = Jobs::new(t.db.clone());
    let table: toml::Table = toml::from_str(&format!(
        "from = 'Test Site <noreply@site.test>'\nsmtp_url = '{}'",
        mp.smtp_url
    ))
    .unwrap();
    let cfg = MailConfig::from_site(Some(&table)).unwrap();
    let dir = std::env::temp_dir();
    let mailer = Mailer::new(jobs.clone(), cfg, &dir, "Test Site", "https://site.example").unwrap();
    let gone = Mailpit::address("gone");
    let ok = Mailpit::address("ok");
    suppress::add(
        &t.db,
        &gone,
        suppress::Reason::Bounce,
        "550 no such user",
        "test",
    )
    .await
    .unwrap();
    let data = serde_json::json!({ "link": "https://site.example/x" });
    let skipped = mailer
        .send(&gone, "", "password_reset", data.clone())
        .await
        .unwrap();
    let sent = mailer.send(&ok, "", "password_reset", data).await.unwrap();
    let mut h = Handlers::new();
    mailer.register(&mut h);
    let (tx, rx) = tokio::sync::oneshot::channel::<()>();
    let w = tokio::spawn(engine_jobs::run(t.db.clone(), h, options(), async {
        let _ = rx.await;
    }));
    let mp2 = mp.clone();
    let ok2 = ok.clone();
    let got = tokio::task::spawn_blocking(move || mp2.wait_for(&ok2, 1, Duration::from_secs(20)))
        .await
        .unwrap()
        .unwrap();
    let raw = mp.raw(&got[0].id).unwrap();
    assert!(raw.contains("Subject: "), "{raw}");
    for id in [skipped, sent] {
        let mut n = 0;
        while query_i64(
            &t.db,
            &format!("SELECT count(*) FROM engine_jobs WHERE id = {id} AND status = 'done'"),
        )
        .await
        .unwrap()
            == 0
        {
            n += 1;
            assert!(n < 100, "job {id} not done");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
    let _ = tx.send(());
    w.await.unwrap().unwrap();
    assert!(mp.messages_to(&gone).unwrap().is_empty());
}
