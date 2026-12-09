//! Subscriptions end to end on PostgreSQL with the fake provider, in each
//! of its shapes (its own, Stripe's, PayPal's): start, first payment,
//! renewal, a failed renewal, pause, resume, cancel; replays and events
//! after the end change nothing. With `organisations`: an organisation's
//! subscriptions are under row-level security.
//!
//! Needs ENGINE_TEST_DATABASE_URL (skipped otherwise).

use std::sync::Arc;

use axum::http::{HeaderMap, HeaderValue};
use engine_db::migrate;
use engine_db::testing::{TestDb, exec_sql, query_i64};
use engine_payments::fake::{Fake, Outcome, SIGNATURE_HEADER, Shape};
use engine_payments::provider::SubAction;
use engine_payments::subscriptions::Holder;
use engine_payments::{FileCatalogue, Payments, PaymentsConfig, Provider};

const CONFIG: &str = r#"
provider = "fake"
currency = "GBP"
[plans.member]
label = "Membership"
amount = 500
interval = "month"
paypal_plan = "P-TESTPLAN"
[plans.team]
label = "Team plan"
amount = 12000
interval = "year"
for_whom = "organisation"
"#;

async fn setup(name: &str, shape: Shape) -> Option<(TestDb, Payments, Arc<Fake>, i64)> {
    let t = TestDb::create(name).await?;
    let mut all = engine_auth::migrations();
    all.extend(engine_jobs::migrations());
    all.extend(engine_payments::migrations());
    migrate::apply(&t.db, &all).await.unwrap();
    exec_sql(
        &t.db,
        "INSERT INTO engine_users (email, password_hash) VALUES ('ann@example.org', 'x')",
    )
    .await
    .unwrap();
    let uid = query_i64(&t.db, "SELECT id FROM engine_users")
        .await
        .unwrap();
    let cfg: toml::Table = toml::from_str(CONFIG).unwrap();
    let cfg = PaymentsConfig::from_site(Some(&cfg)).unwrap().unwrap();
    let fake = Arc::new(Fake::new("a test secret, long enough".into()).with_shape(shape));
    let p = Payments::new(
        t.db.clone(),
        fake.clone() as Arc<dyn Provider>,
        Arc::new(FileCatalogue::parse("", "GBP", "test").unwrap()),
        cfg,
        "http://shop.test",
    )
    .unwrap();
    Some((t, p, fake, uid))
}

fn headers(sig: &str) -> HeaderMap {
    let mut h = HeaderMap::new();
    h.insert(SIGNATURE_HEADER, HeaderValue::from_str(sig).unwrap());
    h
}

async fn apply_all(t: &TestDb, p: &Payments) -> Vec<String> {
    let mut out = Vec::new();
    loop {
        let id = query_i64(
            &t.db,
            "SELECT coalesce(min(id), 0) FROM engine_payment_events WHERE status = 'received'",
        )
        .await
        .unwrap();
        if id == 0 {
            return out;
        }
        out.push(p.store().apply_event(id).await.unwrap().status.to_string());
    }
}

/// The buyer's choice on the fake page, delivered as a webhook.
async fn choose(p: &Payments, fake: &Fake, session: &str, o: Outcome) -> (Vec<u8>, String) {
    let (_, body, sig) = fake.event(session, o).expect("the outcome fits");
    p.receive(&headers(&sig), &body).await.unwrap();
    (body, sig)
}

async fn status(p: &Payments, h: Holder, id: &str) -> (String, i32) {
    let s = p.subscriptions().get(h, id).await.unwrap().unwrap();
    (s.status, s.renewals)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_subscription_lives_and_ends_in_each_shape() {
    for (name, shape) in [
        ("subs_native", Shape::Native),
        ("subs_stripe", Shape::Stripe),
        ("subs_paypal", Shape::Paypal),
    ] {
        let Some((t, p, fake, uid)) = setup(name, shape).await else {
            return;
        };
        let me = Holder::Person(uid);
        let key = "subscribe-form-key-0001";
        let (s, url) = p
            .subscribe(me, uid, Some("ann@example.org"), "member", key, "/account/")
            .await
            .unwrap();
        assert_eq!(s.status, "pending");
        let url = url.unwrap();
        // The same form again: the same subscription and checkout.
        let (again, url2) = p
            .subscribe(me, uid, None, "member", key, "/account/")
            .await
            .unwrap();
        assert_eq!((again.id, url2.as_deref()), (s.id, Some(url.as_str())));
        // An organisation-only plan is refused to a person.
        assert!(
            p.subscribe(me, uid, None, "team", "another-form-key-01", "/a/")
                .await
                .is_err()
        );
        let session = url
            .trim_end_matches('/')
            .rsplit('/')
            .next()
            .unwrap()
            .to_string();

        // First payment.
        let (body, sig) = choose(&p, &fake, &session, Outcome::Pay).await;
        assert_eq!(apply_all(&t, &p).await, ["applied"], "{name}");
        assert_eq!(status(&p, me, &s.public_id).await, ("active".into(), 0));
        // A replay is a no-op.
        p.receive(&headers(&sig), &body).await.unwrap();
        assert!(apply_all(&t, &p).await.is_empty());

        // Two renewals around a failed one.
        choose(&p, &fake, &session, Outcome::Renew).await;
        choose(&p, &fake, &session, Outcome::FailRenewal).await;
        apply_all(&t, &p).await;
        assert_eq!(
            status(&p, me, &s.public_id).await,
            ("past_due".into(), 1),
            "{name}"
        );
        choose(&p, &fake, &session, Outcome::Renew).await;
        apply_all(&t, &p).await;
        assert_eq!(
            status(&p, me, &s.public_id).await,
            ("active".into(), 2),
            "{name}"
        );
        let s = p
            .subscriptions()
            .get(me, &s.public_id)
            .await
            .unwrap()
            .unwrap();
        assert!(s.current_period_end.is_some(), "{name}");
        assert!(s.provider_subscription.is_some(), "{name}");

        // Pause, resume, cancel through the provider; the fake delivers
        // each webhook, and the job moves the record.
        p.manage_subscription(&s, SubAction::Pause).await.unwrap();
        apply_all(&t, &p).await;
        let s = p
            .subscriptions()
            .get(me, &s.public_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            (s.status.as_str(), s.requested.as_deref()),
            ("paused", None),
            "{name}"
        );
        assert!(p.manage_subscription(&s, SubAction::Pause).await.is_err());
        p.manage_subscription(&s, SubAction::Resume).await.unwrap();
        apply_all(&t, &p).await;
        let s = p
            .subscriptions()
            .get(me, &s.public_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(s.status, "active", "{name}");
        p.manage_subscription(&s, SubAction::Cancel).await.unwrap();
        apply_all(&t, &p).await;
        let s = p
            .subscriptions()
            .get(me, &s.public_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(s.status, "cancelled", "{name}");
        assert!(s.cancelled_at.is_some());
        assert!(p.manage_subscription(&s, SubAction::Resume).await.is_err());

        // The account's list; nobody else's key sees it.
        assert_eq!(p.subscriptions().of(me, 10).await.unwrap().len(), 1);
        assert!(
            p.subscriptions()
                .get(Holder::Person(uid + 1), &s.public_id)
                .await
                .unwrap()
                .is_none()
        );
        t.cleanup().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_underpaid_first_payment_is_flagged() {
    let Some((t, p, fake, uid)) = setup("subs_underpaid", Shape::Native).await else {
        return;
    };
    let me = Holder::Person(uid);
    let (s, url) = p
        .subscribe(me, uid, None, "member", "subscribe-form-key-0002", "/a/")
        .await
        .unwrap();
    let session = url
        .unwrap()
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap()
        .to_string();
    choose(&p, &fake, &session, Outcome::Underpay).await;
    assert_eq!(apply_all(&t, &p).await, ["flagged"]);
    assert_eq!(status(&p, me, &s.public_id).await.0, "pending");
    t.cleanup().await;
}

/// An organisation's subscription under row-level security: the request
/// role sees it only with the organisation's key, and the job that applies
/// its events finds it through `engine_subscription_key`.
#[cfg(feature = "organisations")]
#[tokio::test(flavor = "multi_thread")]
async fn organisation_subscriptions_are_row_secured() {
    let Some((mut t, owner_p, fake, uid)) = setup("subs_org_rows", Shape::Stripe).await else {
        return;
    };
    for sql in [
        "INSERT INTO engine_organisations (id, name, created_at, updated_at)
             VALUES (1, 'A', now(), now()), (2, 'B', now(), now())",
        "INSERT INTO engine_org_members (org_id, user_id, role, joined_at)
             VALUES (1, 1, 'owner', now())",
    ] {
        exec_sql(&t.db, sql).await.unwrap();
    }
    let app = t.request_role().await.unwrap();
    let cfg: toml::Table = toml::from_str(CONFIG).unwrap();
    let p = Payments::new(
        app.clone(),
        fake.clone() as Arc<dyn Provider>,
        Arc::new(FileCatalogue::parse("", "GBP", "test").unwrap()),
        PaymentsConfig::from_site(Some(&cfg)).unwrap().unwrap(),
        "http://shop.test",
    )
    .unwrap();
    let org = Holder::Organisation(1);
    let (s, url) = p
        .subscribe(org, uid, None, "team", "subscribe-form-key-0003", "/a/")
        .await
        .unwrap();
    // Another organisation's key, the person's key, no key: nothing.
    let store = p.subscriptions();
    assert!(
        store
            .get(Holder::Organisation(2), &s.public_id)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        store
            .of(Holder::Organisation(2), 10)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(store.of(Holder::Person(uid), 10).await.unwrap().is_empty());
    assert_eq!(
        query_i64(&app, "SELECT count(*) FROM engine_subscriptions")
            .await
            .unwrap(),
        0
    );
    // A person's key can't write an organisation's row either.
    assert!(
        exec_sql(
            &app,
            "INSERT INTO engine_subscriptions (public_id, subscriber, org_id, plan, label, \
             currency, amount, interval, provider, idempotency_key) VALUES \
             ('sub_xxxxxxxxxxxx', 'organisation', 2, 'team', 'x', 'GBP', 1, 'year', 'fake', \
             'a-key-long-enough-1')"
        )
        .await
        .is_err()
    );
    // The event's job, as the request role, keys itself and applies.
    let session = url
        .unwrap()
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap()
        .to_string();
    choose(&p, &fake, &session, Outcome::Pay).await;
    assert_eq!(apply_all(&t, &p).await, ["applied"]);
    assert_eq!(status(&p, org, &s.public_id).await.0, "active");
    drop(owner_p);
    app.close().await;
    t.cleanup().await;
}
