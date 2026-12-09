//! The PayPal adapter against an in-process mock of PayPal's API (bound to
//! 127.0.0.1 on an ephemeral port). No real network calls, no real keys.
//! The mock's verification endpoint answers `SUCCESS` only for the one
//! signature it was told is genuine, the way PayPal checks a delivery
//! against its own records.

use std::sync::{Arc, Mutex};

use axum::Router;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::IntoResponse;
use axum::routing::post;
use serde_json::{Value as Json, json};

use crate::paypal::{Paypal, PaypalConfig, from_value, shaped_event, to_value};
use crate::provider::{
    CheckoutLine, CheckoutRequest, EventKind, Giver, Provider, ProviderError, RefundRequest,
    WebhookError,
};

const GOOD_SIG: &str = "genuine-transmission-signature";
const WEBHOOK_ID: &str = "WH-MOCK-0001";

#[derive(Default)]
struct Seen {
    token_auth: Option<String>,
    order_headers: Option<HeaderMap>,
    order_body: Json,
    captures: Vec<String>,
    verifications: usize,
    refund_body: Json,
}

type S = State<Arc<Mutex<Seen>>>;

fn ok(v: Json) -> axum::response::Response {
    (StatusCode::OK, axum::Json(v)).into_response()
}

async fn token(State(seen): S, headers: HeaderMap) -> axum::response::Response {
    seen.lock().unwrap().token_auth = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    ok(json!({ "access_token": "A21_mock_token", "token_type": "Bearer", "expires_in": 32400 }))
}

async fn orders(State(seen): S, headers: HeaderMap, body: String) -> axum::response::Response {
    let mut s = seen.lock().unwrap();
    s.order_headers = Some(headers);
    s.order_body = serde_json::from_str(&body).unwrap();
    ok(json!({
        "id": "5O190127TN364715T",
        "status": "PAYER_ACTION_REQUIRED",
        "links": [
            { "rel": "self", "href": "https://api-m.paypal.com/v2/checkout/orders/5O190127TN364715T" },
            { "rel": "payer-action", "href": "https://www.paypal.test/checkoutnow?token=5O190127TN364715T" },
        ],
    }))
}

async fn capture(State(seen): S, Path(id): Path<String>) -> axum::response::Response {
    let mut s = seen.lock().unwrap();
    if s.captures.contains(&id) {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            axum::Json(json!({ "name": "UNPROCESSABLE_ENTITY",
                "details": [{ "issue": "ORDER_ALREADY_CAPTURED" }] })),
        )
            .into_response();
    }
    s.captures.push(id.clone());
    ok(json!({ "id": id, "status": "COMPLETED" }))
}

async fn refund(State(seen): S, Path(_id): Path<String>, body: String) -> axum::response::Response {
    seen.lock().unwrap().refund_body = serde_json::from_str(&body).unwrap();
    ok(json!({ "id": "1JU08902781691411", "status": "COMPLETED" }))
}

async fn verify(State(seen): S, body: String) -> axum::response::Response {
    seen.lock().unwrap().verifications += 1;
    let v: Json = serde_json::from_str(&body).unwrap();
    let good = v["transmission_sig"] == GOOD_SIG
        && v["webhook_id"] == WEBHOOK_ID
        && v["webhook_event"]["id"].is_string();
    ok(json!({ "verification_status": if good { "SUCCESS" } else { "FAILURE" } }))
}

async fn mock() -> (String, Arc<Mutex<Seen>>) {
    let seen = Arc::new(Mutex::new(Seen::default()));
    let app = Router::new()
        .route("/v1/oauth2/token", post(token))
        .route("/v2/checkout/orders", post(orders))
        .route("/v2/checkout/orders/{id}/capture", post(capture))
        .route("/v2/payments/captures/{id}/refund", post(refund))
        .route("/v1/notifications/verify-webhook-signature", post(verify))
        .with_state(seen.clone());
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    (format!("http://{addr}"), seen)
}

fn keys() -> PaypalConfig {
    PaypalConfig {
        client_id: "mock-client-id".into(),
        client_secret: "mock-client-secret".into(),
        webhook_id: WEBHOOK_ID.into(),
    }
}

fn req() -> CheckoutRequest {
    CheckoutRequest {
        order: "ord_abcdefgh12".into(),
        currency: "GBP".into(),
        lines: vec![CheckoutLine {
            name: "Enamel mug".into(),
            unit_amount: 1200,
            quantity: 2,
        }],
        total: 2400,
        success_url: "https://shop.test/shop/orders/?order=ord_abcdefgh12".into(),
        cancel_url: "https://shop.test/shop/cart/".into(),
        idempotency_key: "checkout-ord_abcdefgh12".into(),
        customer_email: None,
    }
}

fn now() -> i64 {
    crate::now()
}

fn rfc3339(t: i64) -> String {
    chrono::DateTime::from_timestamp(t, 0)
        .unwrap()
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

fn headers(sig: &str, at: i64, cert: &str) -> HeaderMap {
    let mut h = HeaderMap::new();
    for (k, v) in [
        (
            "paypal-transmission-id",
            "69cd13f0-d67a-11e5-baa3-778b53f4ae55",
        ),
        ("paypal-transmission-sig", sig),
        ("paypal-cert-url", cert),
        ("paypal-auth-algo", "SHA256withRSA"),
    ] {
        h.insert(k, HeaderValue::from_str(v).unwrap());
    }
    h.insert(
        "paypal-transmission-time",
        HeaderValue::from_str(&rfc3339(at)).unwrap(),
    );
    h
}

const CERT: &str = "https://api-m.paypal.com/v1/notifications/certs/CERT-360caa42-fca2a594-mock";

fn paid_body() -> Vec<u8> {
    shaped_event(
        "WH-2WR32451HC0233532-67976317FL4543714",
        "PAYMENT.CAPTURE.COMPLETED",
        "5O190127TN364715T",
        "3C679366HH908993F",
        Some("ord_abcdefgh12"),
        2400,
        "GBP",
        None,
    )
    .to_string()
    .into_bytes()
}

#[tokio::test]
async fn checkout_sends_server_prices_and_a_request_id() {
    let (base, seen) = mock().await;
    let p = Paypal::with_mock(Some(keys()), &base).unwrap();
    let s = p.create_checkout(&req()).await.unwrap();
    assert_eq!(s.id, "5O190127TN364715T");
    assert!(s.url.starts_with("https://www.paypal.test/checkoutnow"));
    let seen = seen.lock().unwrap();
    assert!(seen.token_auth.as_deref().unwrap().starts_with("Basic "));
    let h = seen.order_headers.as_ref().unwrap();
    assert_eq!(h.get("authorization").unwrap(), "Bearer A21_mock_token");
    assert_eq!(
        h.get("paypal-request-id").unwrap(),
        "checkout-ord_abcdefgh12"
    );
    let pu = &seen.order_body["purchase_units"][0];
    assert_eq!(seen.order_body["intent"], "CAPTURE");
    assert_eq!(pu["custom_id"], "ord_abcdefgh12");
    assert_eq!(pu["amount"]["value"], "24.00");
    assert_eq!(pu["items"][0]["unit_amount"]["value"], "12.00");
    assert_eq!(pu["items"][0]["quantity"], "2");
}

#[tokio::test]
async fn a_verified_capture_is_paid_and_a_refund_goes_to_the_capture() {
    let (base, seen) = mock().await;
    let p = Paypal::with_mock(Some(keys()), &base).unwrap();
    let body = paid_body();
    let ev = p
        .parse_webhook(&headers(GOOD_SIG, now(), CERT), &body, now(), 300)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(ev.kind, EventKind::Paid);
    assert_eq!(ev.order.as_deref(), Some("ord_abcdefgh12"));
    assert_eq!(ev.session.as_deref(), Some("5O190127TN364715T"));
    assert_eq!(ev.payment.as_deref(), Some("3C679366HH908993F"));
    assert_eq!(
        (ev.amount, ev.currency.as_deref()),
        (Some(2400), Some("GBP"))
    );
    assert!(ev.donation.is_none());

    let out = p
        .refund(&RefundRequest {
            payment: "3C679366HH908993F".into(),
            amount: 2400,
            currency: "GBP".into(),
            idempotency_key: "refund-ord_abcdefgh12".into(),
        })
        .await
        .unwrap();
    assert_eq!(out.status, "COMPLETED");
    assert_eq!(seen.lock().unwrap().refund_body["amount"]["value"], "24.00");

    // The refund's webhook names the capture through its "up" link.
    let rb = shaped_event(
        "WH-REFUND-1",
        "PAYMENT.CAPTURE.REFUNDED",
        "5O190127TN364715T",
        "3C679366HH908993F",
        Some("ord_abcdefgh12"),
        2400,
        "GBP",
        None,
    )
    .to_string();
    let ev = p
        .parse_webhook(&headers(GOOD_SIG, now(), CERT), rb.as_bytes(), now(), 300)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(ev.kind, EventKind::Refunded);
    assert_eq!(ev.payment.as_deref(), Some("3C679366HH908993F"));
}

#[tokio::test]
async fn an_approval_captures_once() {
    let (base, seen) = mock().await;
    let p = Paypal::with_mock(Some(keys()), &base).unwrap();
    let body = shaped_event(
        "WH-APPROVED-1",
        "CHECKOUT.ORDER.APPROVED",
        "5O190127TN364715T",
        "",
        Some("ord_abcdefgh12"),
        2400,
        "GBP",
        None,
    )
    .to_string();
    for _ in 0..2 {
        let r = p
            .parse_webhook(&headers(GOOD_SIG, now(), CERT), body.as_bytes(), now(), 300)
            .await
            .unwrap();
        assert!(r.is_none(), "an approval is acted on by capturing");
    }
    assert_eq!(seen.lock().unwrap().captures, vec!["5O190127TN364715T"]);
}

#[tokio::test]
async fn forged_stale_and_foreign_deliveries_are_refused() {
    let (base, seen) = mock().await;
    let p = Paypal::with_mock(Some(keys()), &base).unwrap();
    let body = paid_body();
    let forged = p
        .parse_webhook(&headers("forged", now(), CERT), &body, now(), 300)
        .await;
    assert!(
        matches!(forged, Err(WebhookError::Rejected(_))),
        "{forged:?}"
    );
    let calls = seen.lock().unwrap().verifications;
    // Stale (a replay of an old delivery) and a foreign certificate are
    // refused before PayPal is asked.
    let stale = p
        .parse_webhook(&headers(GOOD_SIG, now() - 900, CERT), &body, now(), 300)
        .await;
    assert!(matches!(stale, Err(WebhookError::Rejected(_))));
    let foreign = p
        .parse_webhook(
            &headers(GOOD_SIG, now(), "https://paypal.com.evil.test/cert"),
            &body,
            now(),
            300,
        )
        .await;
    assert!(matches!(foreign, Err(WebhookError::Rejected(_))));
    let bare = p.parse_webhook(&HeaderMap::new(), &body, now(), 300).await;
    assert!(matches!(bare, Err(WebhookError::Rejected(_))));
    assert_eq!(seen.lock().unwrap().verifications, calls);
}

#[tokio::test]
async fn no_network_fails_closed() {
    // A port nothing listens on.
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", l.local_addr().unwrap());
    drop(l);
    let p = Paypal::with_mock(Some(keys()), &base).unwrap();
    let r = p
        .parse_webhook(&headers(GOOD_SIG, now(), CERT), &paid_body(), now(), 300)
        .await;
    assert!(matches!(r, Err(WebhookError::Unavailable(_))), "{r:?}");
}

#[tokio::test]
async fn without_keys_it_is_degraded_not_down() {
    let p = Paypal::with_mock(None, "http://127.0.0.1:9").unwrap();
    assert!(!p.configured());
    let c = p.create_checkout(&req()).await;
    assert!(matches!(c, Err(ProviderError::Unreachable(m)) if m.contains("keys")));
    let w = p
        .parse_webhook(&headers(GOOD_SIG, now(), CERT), &paid_body(), now(), 300)
        .await;
    assert!(matches!(w, Err(WebhookError::Unavailable(_))));
    let d = format!("{:?}", Paypal::new(Some(keys()), true).unwrap());
    assert!(
        !d.contains("mock-client-secret") && !d.contains("mock-client-id"),
        "{d}"
    );
}

#[test]
fn keys_go_only_to_paypal() {
    assert!(Paypal::new(None, false).is_ok());
    for bad in [
        "https://api-m.paypal.com.evil.test",
        "http://api-m.paypal.com",
        "https://user:pw@api-m.paypal.com",
        "http://127.0.0.1:8080/v1",
    ] {
        assert!(
            crate::provider::check_origin(bad, &[crate::paypal::LIVE_HOST], false, "PayPal")
                .is_err(),
            "{bad}"
        );
    }
}

#[test]
fn decimal_values() {
    assert_eq!(to_value(1250, "GBP"), "12.50");
    assert_eq!(to_value(5, "USD"), "0.05");
    assert_eq!(to_value(1000, "JPY"), "1000");
    assert_eq!(from_value("12.5", "GBP"), Some(1250));
    assert_eq!(from_value("12.50", "GBP"), Some(1250));
    assert_eq!(from_value("1000", "JPY"), Some(1000));
    for bad in ["12.505", "-1.00", "", ".5", "1e3", "12.5x"] {
        assert_eq!(from_value(bad, "GBP"), None, "{bad}");
    }
    assert_eq!(from_value("10.5", "JPY"), None);
}

#[test]
fn a_donate_button_payment_is_a_donation() {
    let g = Giver {
        name: Some("Ann".into()),
        email: Some("ann@example.org".into()),
        ..Giver::default()
    };
    let v = shaped_event(
        "WH-DON-1",
        "PAYMENT.CAPTURE.COMPLETED",
        "",
        "8MC585209K746392H",
        None,
        1500,
        "EUR",
        Some(&g),
    );
    let ev = crate::paypal::parse_event(&v).unwrap().unwrap();
    assert_eq!(ev.order, None);
    let d = ev.donation.unwrap();
    assert_eq!(d.name.as_deref(), Some("Ann"));
    assert_eq!(d.email.as_deref(), Some("ann@example.org"));
    assert_eq!(ev.amount, Some(1500));
}
