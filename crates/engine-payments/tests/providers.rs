//! Checkout → paid → refund through both event shapes (the fake's own and
//! PayPal's), forged and replayed webhooks, admin refunds through the
//! provider, and donations, with or without a record made first. Real
//! Postgres (ENGINE_TEST_DATABASE_URL; skipped without it).

use std::sync::Arc;

use axum::http::{HeaderMap, HeaderValue};
use engine_db::migrate;
use engine_db::testing::{TestDb, exec_sql, query_i64, query_text};
use engine_payments::fake::{Fake, Outcome, SIGNATURE_HEADER, Shape};
use engine_payments::provider::{CheckoutRequest, Giver, Provider};
use engine_payments::{
    FileCatalogue, Payments, PaymentsConfig, ReceiveError, Received, RefundTarget,
};

const PRODUCTS: &str = r#"
[[products]]
id = "mug"
name = "Enamel mug"
price = 1200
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
    let cfg: toml::Table = toml::from_str("provider = \"fake\"\ncurrency = \"GBP\"").unwrap();
    let cfg = PaymentsConfig::from_site(Some(&cfg)).unwrap().unwrap();
    let fake = Arc::new(Fake::new("a test secret, long enough".into()).with_shape(shape));
    let p = Payments::new(
        t.db.clone(),
        fake.clone() as Arc<dyn Provider>,
        Arc::new(FileCatalogue::parse(PRODUCTS, "GBP", "test").unwrap()),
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

/// Apply every received event, as the `payments.apply` job would.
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

async fn checkout(p: &Payments, fake: &Fake, uid: i64, key: &str) -> (i64, String) {
    let store = p.store();
    store.cart_add(uid, "mug", 2).await.unwrap();
    let cart = p.cart(uid).await.unwrap();
    let (o, _) = store.create_order(uid, key, &cart, "fake").await.unwrap();
    let s = fake
        .create_checkout(&CheckoutRequest {
            order: o.public_id.clone(),
            currency: o.currency.clone(),
            lines: vec![],
            total: o.total,
            success_url: "/ok".into(),
            cancel_url: "/cart".into(),
            idempotency_key: format!("checkout-{}", o.public_id),
            customer_email: None,
        })
        .await
        .unwrap();
    store.set_session(o.id, &s.id, &s.url).await.unwrap();
    (o.id, s.id)
}

async fn status(t: &TestDb, table: &str, id: i64) -> String {
    query_text(
        &t.db,
        &format!("SELECT status FROM {table} WHERE id = {id}"),
    )
    .await
    .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn checkout_paid_refund_for_both_shapes() {
    for (name, shape) in [
        ("payments_flow_native", Shape::Native),
        ("payments_flow_paypal", Shape::Paypal),
    ] {
        let Some((t, p, fake, uid)) = setup(name, shape).await else {
            return;
        };
        let (order, session) = checkout(&p, &fake, uid, "key-flow-0123456789").await;
        // Refunding an unpaid order is refused before the provider is asked.
        assert!(p.refund(RefundTarget::Order(order)).await.is_err());
        let (_, body, sig) = fake.event(&session, Outcome::Pay).unwrap();
        assert_eq!(
            p.receive(&headers(&sig), &body).await.unwrap(),
            Received::New
        );
        assert_eq!(apply_all(&t, &p).await, ["applied"], "{name}");
        assert_eq!(status(&t, "engine_orders", order).await, "paid");
        let payment = query_text(
            &t.db,
            &format!("SELECT provider_payment FROM engine_orders WHERE id = {order}"),
        )
        .await
        .unwrap();
        assert!(payment.starts_with("pi_fake_"), "{name}: {payment}");

        // The admin's refund goes through the provider; its webhook moves
        // the order.
        let out = p.refund(RefundTarget::Order(order)).await.unwrap();
        assert_eq!(out.status, "succeeded");
        assert_eq!(apply_all(&t, &p).await, ["applied"], "{name}");
        assert_eq!(status(&t, "engine_orders", order).await, "refunded");
        // A second refund is refused: the order is not paid any more.
        assert!(p.refund(RefundTarget::Order(order)).await.is_err());
        let deliveries = fake.deliveries(&session);
        assert_eq!(deliveries.len(), 1);
        assert_eq!(deliveries[0].status, 200);
        if shape == Shape::Paypal {
            assert!(deliveries[0].body.contains("PAYMENT.CAPTURE.REFUNDED"));
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn forged_stale_and_replayed_webhooks_are_refused() {
    let Some((t, p, fake, uid)) = setup("payments_forged_paypal", Shape::Paypal).await else {
        return;
    };
    let (order, session) = checkout(&p, &fake, uid, "key-forged-0123456789").await;
    let (_, body, sig) = fake.event(&session, Outcome::Pay).unwrap();

    // Forged: signed with another secret, or the body changed after signing.
    let other = Fake::new("someone else's secret, long".into());
    let forged = other.sign(engine_payments::now(), &body);
    assert!(matches!(
        p.receive(&headers(&forged), &body).await,
        Err(ReceiveError::Refused(_))
    ));
    let mut tampered = body.clone();
    let at = tampered.windows(5).position(|w| w == b"24.00").unwrap();
    tampered[at] = b'0';
    assert!(matches!(
        p.receive(&headers(&sig), &tampered).await,
        Err(ReceiveError::Refused(_))
    ));
    // Stale: a genuine signature from long ago.
    let old = fake.sign(engine_payments::now() - 3600, &body);
    assert!(matches!(
        p.receive(&headers(&old), &body).await,
        Err(ReceiveError::Refused(_))
    ));
    assert_eq!(
        query_i64(&t.db, "SELECT count(*) FROM engine_payment_events")
            .await
            .unwrap(),
        0
    );

    // Genuine once; the replay is stored nowhere and queues nothing.
    assert_eq!(
        p.receive(&headers(&sig), &body).await.unwrap(),
        Received::New
    );
    assert_eq!(
        p.receive(&headers(&sig), &body).await.unwrap(),
        Received::Duplicate
    );
    assert_eq!(
        query_i64(
            &t.db,
            "SELECT count(*) FROM engine_jobs WHERE kind = 'payments.apply'"
        )
        .await
        .unwrap(),
        1
    );
    assert_eq!(apply_all(&t, &p).await, ["applied"]);
    assert_eq!(status(&t, "engine_orders", order).await, "paid");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_donation_without_an_order() {
    for (name, shape) in [
        ("payments_gift_native", Shape::Native),
        ("payments_gift_paypal", Shape::Paypal),
    ] {
        let Some((t, p, fake, _)) = setup(name, shape).await else {
            return;
        };
        let giver = Giver {
            name: Some("  Ann Smith ".into()),
            email: Some("ann@example.org".into()),
            employer: Some("Forge Co".into()),
            occupation: Some("Smith".into()),
        };
        let (_, body, sig, _payment) = fake.donation(2500, "GBP", &giver).unwrap();
        assert_eq!(
            p.receive(&headers(&sig), &body).await.unwrap(),
            Received::New
        );
        // The same event again: de-duplicated on its id.
        assert_eq!(
            p.receive(&headers(&sig), &body).await.unwrap(),
            Received::Duplicate
        );
        assert_eq!(apply_all(&t, &p).await, ["applied"], "{name}");
        assert_eq!(
            query_i64(&t.db, "SELECT count(*) FROM engine_orders")
                .await
                .unwrap(),
            0
        );
        let id = query_i64(&t.db, "SELECT id FROM engine_donations")
            .await
            .unwrap();
        let d = p.donations().donation(id).await.unwrap().unwrap();
        assert_eq!((d.status.as_str(), d.amount), ("paid", 2500), "{name}");
        assert_eq!(d.amount_display, "£25.00");
        assert_eq!(d.giver.name.as_deref(), Some("Ann Smith"));
        assert!(d.source_event.is_some());
        if shape == Shape::Native {
            // The compliance fields, when the provider carries them.
            assert_eq!(d.giver.employer.as_deref(), Some("Forge Co"));
            assert_eq!(d.giver.occupation.as_deref(), Some("Smith"));
        }

        // Refunded by an administrator, through the provider.
        p.refund(RefundTarget::Donation(id)).await.unwrap();
        assert_eq!(apply_all(&t, &p).await, ["applied"], "{name}");
        assert_eq!(status(&t, "engine_donations", id).await, "refunded");
        assert_eq!(p.donations().events_of(id).await.unwrap().len(), 2);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_donation_from_the_form_settles_like_an_order() {
    let Some((t, p, fake, uid)) = setup("payments_gift_form", Shape::Native).await else {
        return;
    };
    let ds = p.donations();
    let giver = Giver {
        employer: Some("Forge Co".into()),
        ..Giver::default()
    };
    assert!(
        ds.create_pending("gift-key-0123456789", None, 5, "GBP", "fake", giver.clone())
            .await
            .is_err(),
        "too small"
    );
    let (d, new) = ds
        .create_pending(
            "gift-key-0123456789",
            Some(uid),
            1000,
            "GBP",
            "fake",
            giver.clone(),
        )
        .await
        .unwrap();
    let (again, new2) = ds
        .create_pending("gift-key-0123456789", Some(uid), 1000, "GBP", "fake", giver)
        .await
        .unwrap();
    assert!(new && !new2 && d.id == again.id);
    assert_eq!(d.status, "pending");
    let s = fake
        .create_checkout(&CheckoutRequest {
            order: d.public_id.clone(),
            currency: "GBP".into(),
            lines: vec![],
            total: 1000,
            success_url: "/ok".into(),
            cancel_url: "/".into(),
            idempotency_key: "gift-key-0123456789".into(),
            customer_email: None,
        })
        .await
        .unwrap();
    ds.set_session(d.id, &s.id).await.unwrap();
    // Paying less than the giver chose flags it.
    let (_, body, sig) = fake.event(&s.id, Outcome::Underpay).unwrap();
    p.receive(&headers(&sig), &body).await.unwrap();
    assert_eq!(apply_all(&t, &p).await, ["flagged"]);
    let d = ds.donation(d.id).await.unwrap().unwrap();
    assert_eq!(d.status, "flagged");
    assert_eq!(d.giver.employer.as_deref(), Some("Forge Co"));
    assert_eq!(
        query_i64(&t.db, "SELECT count(*) FROM engine_donations")
            .await
            .unwrap(),
        1
    );
}
