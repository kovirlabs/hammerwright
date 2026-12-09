//! The fake provider: a hosted checkout served by the engine itself, for
//! tests and examples. No money moves and no network is used.
//!
//! Checkout sends the buyer to `/_engine/payments/fake/checkout/<session>/`,
//! a page that says it is a test and offers to pay, decline, cancel, let
//! the checkout expire, pay too little (to see the amount check), and,
//! once paid, refund. Each choice makes an event, **signs** it in the same
//! `t=...,v1=...` scheme as Stripe (header `Hammerwright-Signature`) and hands
//! it to the same webhook handling as a real delivery
//! ([`crate::Payments::receive`]): verification, replay guard, job.
//!
//! Every delivery (raw body and signature header) is kept in memory and
//! listed at `/_engine/payments/fake/deliveries/<session>/` as JSON, so a
//! delivery can be replayed by hand with curl.
//!
//! Two event shapes: the fake's own (`checkout.paid`, ...) and PayPal's
//! (`PAYMENT.CAPTURE.COMPLETED` with a `resource`, see
//! [`crate::paypal::parse_event`]), so the PayPal mapping runs end to end
//! without PayPal. Donation events ([`Fake::donation`]) arrive with no
//! order made first, as a provider's donate button sends them. Refunds
//! asked through [`Provider::refund`] are queued in an outbox that
//! [`crate::Payments::refund`] delivers like any other webhook.
//!
//! The fake provider only runs when `ENGINE_PAYMENTS_FAKE=1` is set
//! (see [`crate::provider`]). Its signing secret is random per process,
//! or `ENGINE_PAYMENTS_FAKE_SECRET` when set (to sign events by hand).

use std::collections::HashMap;
use std::sync::Mutex;

use axum::http::HeaderMap;
use serde::Serialize;
use serde_json::{Value as Json, json};

use crate::provider::{
    BoxFuture, CheckoutRequest, CheckoutSession, Event, EventKind, Giver, Interval, Provider,
    ProviderError, RefundOutcome, RefundRequest, SubAction, SubscriptionRequest, WebhookError,
};
use crate::signature;

/// The fake provider's signature header.
pub const SIGNATURE_HEADER: &str = "hammerwright-signature";
pub const SECRET_ENV: &str = "ENGINE_PAYMENTS_FAKE_SECRET";

/// A fake checkout session.
#[derive(Debug, Clone, Serialize)]
pub struct FakeSession {
    pub id: String,
    pub order: String,
    pub currency: String,
    pub total: i64,
    pub total_display: String,
    pub lines: Vec<crate::provider::CheckoutLine>,
    pub success_url: String,
    pub cancel_url: String,
    /// `open`, `paid`, `failed`, `cancelled`, `expired`, `refunded`.
    pub state: String,
    pub payment: String,
    /// For a subscription's checkout: the fake's subscription id.
    pub subscription: Option<String>,
    /// For a subscription: the period's length in seconds and when the
    /// paid period ends.
    pub period: i64,
    pub period_end: i64,
}

/// One webhook delivery, kept for replays.
#[derive(Debug, Clone, Serialize)]
pub struct Delivery {
    pub event: String,
    pub signature: String,
    pub body: String,
    /// What the webhook handling answered (200, 400, 500).
    pub status: u16,
}

/// What the buyer chose on the fake page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Pay,
    Underpay,
    Decline,
    Cancel,
    Expire,
    Refund,
    /// A subscription's next period is paid.
    Renew,
    /// A subscription's renewal fails.
    FailRenewal,
}

impl Outcome {
    pub fn parse(s: &str) -> Option<Outcome> {
        Some(match s {
            "pay" => Outcome::Pay,
            "underpay" => Outcome::Underpay,
            "decline" => Outcome::Decline,
            "cancel" => Outcome::Cancel,
            "expire" => Outcome::Expire,
            "refund" => Outcome::Refund,
            "renew" => Outcome::Renew,
            "fail-renewal" => Outcome::FailRenewal,
            _ => return None,
        })
    }
}

/// Which provider's event bodies the fake sends.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Shape {
    /// The fake's own (`checkout.paid`, ...).
    #[default]
    Native,
    /// PayPal's webhook bodies (`event_type`, `resource`).
    Paypal,
    /// Stripe's webhook bodies (`checkout.session.completed`, `invoice.paid`,
    /// `customer.subscription.*`), read by [`crate::stripe::parse_event`].
    Stripe,
}

/// A signed delivery waiting to be handed to the webhook handling.
#[derive(Debug, Clone)]
pub struct Pending {
    pub session: String,
    pub event: String,
    pub body: Vec<u8>,
    pub signature: String,
}

pub struct Fake {
    secret: String,
    shape: Shape,
    outbox: Mutex<Vec<Pending>>,
    sessions: Mutex<HashMap<String, FakeSession>>,
    by_key: Mutex<HashMap<String, String>>,
    deliveries: Mutex<HashMap<String, Vec<Delivery>>>,
}

impl std::fmt::Debug for Fake {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Fake { .. }")
    }
}

fn rand_id(prefix: &str) -> String {
    let t = engine_core::web::secret::token().replace(['-', '_'], "x");
    format!("{prefix}{}", &t[..24])
}

impl Fake {
    pub fn new(secret: String) -> Self {
        Fake {
            secret,
            shape: Shape::Native,
            outbox: Mutex::default(),
            sessions: Mutex::default(),
            by_key: Mutex::default(),
            deliveries: Mutex::default(),
        }
    }

    /// A fake that sends PayPal-shaped bodies.
    pub fn with_shape(mut self, shape: Shape) -> Self {
        self.shape = shape;
        self
    }

    pub fn shape(&self) -> Shape {
        self.shape
    }

    /// Take the queued deliveries (refunds asked through the provider).
    pub fn take_outbox(&self) -> Vec<Pending> {
        self.outbox
            .lock()
            .map(|mut o| std::mem::take(&mut *o))
            .unwrap_or_default()
    }

    /// A donation paid through a donate button: no order and no checkout
    /// made by the engine first. Returns (event id, body, signature) and
    /// the payment id (a pseudo-session keeps it, so it can be refunded).
    pub fn donation(
        &self,
        amount: i64,
        currency: &str,
        giver: &Giver,
    ) -> Option<(String, Vec<u8>, String, String)> {
        let session = FakeSession {
            id: rand_id("cs_fake_"),
            order: String::new(),
            currency: currency.to_string(),
            total: amount,
            total_display: crate::money::format(amount, currency),
            lines: Vec::new(),
            success_url: String::new(),
            cancel_url: String::new(),
            state: "paid".into(),
            payment: rand_id("pi_fake_"),
            subscription: None,
            period: 0,
            period_end: 0,
        };
        let id = rand_id("evt_fake_");
        let body = self.body(&id, "paid", &session, amount, Some(giver));
        let payment = session.payment.clone();
        self.sessions
            .lock()
            .ok()?
            .insert(session.id.clone(), session);
        let header = signature::header(&self.secret, crate::now(), &body);
        Some((id, body, header, payment))
    }

    /// An event body in the fake's shape. `what` is the engine's kind
    /// (`paid`, `failed`, `cancelled`, `expired`, `refunded`).
    fn body(
        &self,
        id: &str,
        what: &str,
        s: &FakeSession,
        amount: i64,
        giver: Option<&Giver>,
    ) -> Vec<u8> {
        if let Some(sub) = &s.subscription {
            return self.subscription_body(id, what, s, sub, amount);
        }
        let v = match self.shape {
            Shape::Stripe => {
                let object = json!({
                    "id": s.id,
                    "object": "checkout.session",
                    "mode": "payment",
                    "client_reference_id": (!s.order.is_empty()).then_some(&s.order),
                    "payment_intent": s.payment,
                    "payment_status": if what == "paid" { "paid" } else { "unpaid" },
                    "amount_total": amount,
                    "currency": s.currency.to_ascii_lowercase(),
                    "metadata": match giver {
                        Some(g) => json!({ "kind": "donation", "name": g.name, "email": g.email,
                                           "employer": g.employer, "occupation": g.occupation }),
                        None => json!({ "order": s.order }),
                    },
                });
                let (ty, object) = match what {
                    "paid" => ("checkout.session.completed", object),
                    "failed" => ("checkout.session.async_payment_failed", object),
                    "cancelled" | "expired" => ("checkout.session.expired", object),
                    _ => (
                        "charge.refunded",
                        json!({
                            "id": format!("ch_{}", &s.payment[s.payment.len().saturating_sub(16)..]),
                            "object": "charge",
                            "payment_intent": s.payment,
                            "refunded": true,
                            "amount_refunded": amount,
                            "currency": s.currency.to_ascii_lowercase(),
                            "metadata": { "order": s.order },
                        }),
                    ),
                };
                json!({ "id": id, "object": "event", "type": ty, "created": crate::now(),
                        "data": { "object": object } })
            }
            Shape::Native => {
                let ty = match what {
                    "paid" if s.order.is_empty() => "donation.paid",
                    "paid" => "checkout.paid",
                    "failed" => "checkout.failed",
                    "cancelled" => "checkout.cancelled",
                    "expired" => "checkout.expired",
                    _ => "payment.refunded",
                };
                json!({
                    "id": id,
                    "type": ty,
                    "created": crate::now(),
                    "session": s.id,
                    "order": s.order,
                    "payment": s.payment,
                    "amount": amount,
                    "currency": s.currency,
                    "giver": giver,
                })
            }
            Shape::Paypal => {
                let ty = match what {
                    "paid" => "PAYMENT.CAPTURE.COMPLETED",
                    "failed" => "PAYMENT.CAPTURE.DENIED",
                    "cancelled" => "CHECKOUT.PAYMENT-APPROVAL.REVERSED",
                    "expired" => "CHECKOUT.ORDER.VOIDED",
                    _ => "PAYMENT.CAPTURE.REFUNDED",
                };
                crate::paypal::shaped_event(
                    id,
                    ty,
                    &s.id,
                    &s.payment,
                    (!s.order.is_empty()).then_some(s.order.as_str()),
                    amount,
                    &s.currency,
                    giver,
                )
            }
        };
        v.to_string().into_bytes()
    }

    /// A subscription event body in the fake's shape. `what`: `paid`,
    /// `failed`, `paused`, `resumed`, `cancelled`, `expired`.
    fn subscription_body(
        &self,
        id: &str,
        what: &str,
        s: &FakeSession,
        sub: &str,
        amount: i64,
    ) -> Vec<u8> {
        let v = match self.shape {
            Shape::Native => {
                let ty = match what {
                    "paid" => "subscription.paid",
                    "failed" => "subscription.payment_failed",
                    "paused" => "subscription.paused",
                    "resumed" => "subscription.resumed",
                    "expired" => "checkout.expired",
                    _ => "subscription.cancelled",
                };
                json!({
                    "id": id, "type": ty, "created": crate::now(), "session": s.id,
                    "order": s.order, "subscription": sub, "amount": amount,
                    "currency": s.currency, "period_end": s.period_end,
                })
            }
            Shape::Stripe => {
                let meta = json!({ "subscription": s.order });
                let sub_obj = |status: &str, paused: bool| {
                    json!({ "id": sub, "object": "subscription", "status": status,
                            "pause_collection": if paused { json!({ "behavior": "void" }) } else { Json::Null },
                            "metadata": meta })
                };
                let invoice = |reason: &str| {
                    json!({ "id": rand_id("in_fake_"), "object": "invoice", "subscription": sub,
                            "billing_reason": reason, "amount_paid": amount, "amount_due": amount,
                            "currency": s.currency.to_ascii_lowercase(),
                            "subscription_details": { "metadata": meta },
                            "lines": { "data": [{ "period": { "end": s.period_end } }] } })
                };
                let (ty, object) = match what {
                    "paid" if s.payment.is_empty() => {
                        ("invoice.paid", invoice("subscription_cycle"))
                    }
                    "paid" => (
                        "checkout.session.completed",
                        json!({ "id": s.id, "object": "checkout.session", "mode": "subscription",
                                "client_reference_id": s.order, "subscription": sub,
                                "payment_status": "paid", "amount_total": amount,
                                "currency": s.currency.to_ascii_lowercase(),
                                "metadata": { "subscription": s.order } }),
                    ),
                    "failed" => ("invoice.payment_failed", invoice("subscription_cycle")),
                    "paused" => ("customer.subscription.updated", sub_obj("active", true)),
                    "resumed" => ("customer.subscription.updated", sub_obj("active", false)),
                    "expired" => (
                        "checkout.session.expired",
                        json!({ "id": s.id, "object": "checkout.session", "mode": "subscription",
                                "client_reference_id": s.order, "payment_status": "unpaid",
                                "currency": s.currency.to_ascii_lowercase() }),
                    ),
                    _ => ("customer.subscription.deleted", sub_obj("canceled", false)),
                };
                json!({ "id": id, "object": "event", "type": ty, "created": crate::now(),
                        "data": { "object": object } })
            }
            Shape::Paypal => {
                let ty = match what {
                    "paid" if s.payment.is_empty() => "PAYMENT.SALE.COMPLETED",
                    "paid" | "resumed" => "BILLING.SUBSCRIPTION.ACTIVATED",
                    "failed" => "BILLING.SUBSCRIPTION.PAYMENT.FAILED",
                    "paused" => "BILLING.SUBSCRIPTION.SUSPENDED",
                    _ => "BILLING.SUBSCRIPTION.CANCELLED",
                };
                crate::paypal::shaped_subscription_event(
                    id,
                    ty,
                    sub,
                    &s.order,
                    amount,
                    &s.currency,
                    s.period_end,
                )
            }
        };
        v.to_string().into_bytes()
    }

    /// Queue a signed subscription event for [`crate::Payments::deliver_fake_outbox`].
    fn queue(&self, s: &FakeSession, what: &str) {
        let Some(sub) = &s.subscription else { return };
        let id = rand_id("evt_fake_");
        let body = self.subscription_body(&id, what, s, sub, s.total);
        let signature = signature::header(&self.secret, crate::now(), &body);
        if let Ok(mut o) = self.outbox.lock() {
            o.push(Pending {
                session: s.id.clone(),
                event: id,
                body,
                signature,
            });
        }
    }

    pub fn from_env() -> Self {
        let secret = std::env::var(SECRET_ENV)
            .ok()
            .filter(|s| s.len() >= 16)
            .unwrap_or_else(engine_core::web::secret::token);
        Fake::new(secret)
    }

    pub fn session(&self, id: &str) -> Option<FakeSession> {
        self.sessions.lock().ok()?.get(id).cloned()
    }

    pub fn deliveries(&self, session: &str) -> Vec<Delivery> {
        self.deliveries
            .lock()
            .ok()
            .and_then(|d| d.get(session).cloned())
            .unwrap_or_default()
    }

    pub fn record(&self, session: &str, d: Delivery) {
        if let Ok(mut m) = self.deliveries.lock() {
            m.entry(session.to_string()).or_default().push(d);
        }
    }

    /// The event for `outcome` on a session, as (event id, raw body,
    /// signature header), and the session's new state. `None` if the
    /// session is unknown or the outcome does not fit its state.
    pub fn event(&self, session: &str, outcome: Outcome) -> Option<(String, Vec<u8>, String)> {
        let mut sessions = self.sessions.lock().ok()?;
        let s = sessions.get_mut(session)?;
        let open = s.state == "open";
        if s.subscription.is_some() {
            let (what, state) = match outcome {
                Outcome::Pay if open => ("paid", "paid"),
                Outcome::Underpay if open => ("paid", "paid"),
                Outcome::Decline if open => ("failed", "failed"),
                Outcome::Cancel | Outcome::Expire if open => ("expired", "expired"),
                Outcome::Renew if matches!(s.state.as_str(), "paid" | "past_due") => {
                    ("paid", "paid")
                }
                Outcome::FailRenewal if s.state == "paid" => ("failed", "past_due"),
                _ => return None,
            };
            let amount = if outcome == Outcome::Underpay {
                s.total - 1
            } else {
                s.total
            };
            if what == "paid" {
                s.period_end = s.period_end.max(crate::now()) + s.period;
            }
            // After the first payment, the next "paid" is a renewal.
            let first = open;
            s.state = state.into();
            let mut snap = s.clone();
            if !first {
                snap.payment = String::new();
            }
            drop(sessions);
            let id = rand_id("evt_fake_");
            let sub = snap.subscription.clone().unwrap_or_default();
            let body = self.subscription_body(&id, what, &snap, &sub, amount);
            let header = signature::header(&self.secret, crate::now(), &body);
            return Some((id, body, header));
        }
        let (ty, state, amount) = match outcome {
            Outcome::Pay if open => ("checkout.paid", "paid", s.total),
            Outcome::Underpay if open => ("checkout.paid", "paid", s.total - 1),
            Outcome::Decline if open => ("checkout.failed", "failed", s.total),
            Outcome::Cancel if open => ("checkout.cancelled", "cancelled", s.total),
            Outcome::Expire if open => ("checkout.expired", "expired", s.total),
            Outcome::Refund if s.state == "paid" => ("payment.refunded", "refunded", s.total),
            _ => return None,
        };
        let _ = ty;
        s.state = state.into();
        let id = rand_id("evt_fake_");
        let s = s.clone();
        drop(sessions);
        let body = self.body(&id, state, &s, amount, None);
        let header = signature::header(&self.secret, crate::now(), &body);
        Some((id, body, header))
    }

    /// Sign a body as the fake provider would (tests).
    pub fn sign(&self, timestamp: i64, body: &[u8]) -> String {
        signature::header(&self.secret, timestamp, body)
    }
}

/// Map a fake event's JSON to the engine's terms (either shape).
pub fn parse_event(v: &Json) -> Result<Option<Event>, WebhookError> {
    if v.get("event_type").is_some() {
        return crate::paypal::parse_event(v);
    }
    if v["object"].as_str() == Some("event") {
        return crate::stripe::parse_event(v);
    }
    let s = |k: &str| v[k].as_str().filter(|s| !s.is_empty()).map(str::to_string);
    let id = s("id").ok_or_else(|| WebhookError::Payload("no event id".into()))?;
    let ty = s("type").ok_or_else(|| WebhookError::Payload("no event type".into()))?;
    let kind = match ty.as_str() {
        "checkout.paid" => EventKind::Paid,
        "checkout.failed" => EventKind::Failed,
        "checkout.cancelled" => EventKind::Cancelled,
        "checkout.expired" => EventKind::Expired,
        "payment.refunded" => EventKind::Refunded,
        "donation.paid" => EventKind::Paid,
        "subscription.paid" => EventKind::Paid,
        "subscription.payment_failed" => EventKind::Failed,
        "subscription.paused" => EventKind::Paused,
        "subscription.resumed" => EventKind::Resumed,
        "subscription.cancelled" => EventKind::Cancelled,
        _ => return Ok(None),
    };
    let order = s("order");
    let donation = (ty == "donation.paid"
        || v["giver"].is_object()
        || order.as_deref().is_some_and(|o| o.starts_with("don_")))
    .then(|| {
        serde_json::from_value::<Giver>(v["giver"].clone())
            .unwrap_or_default()
            .cleaned()
    });
    Ok(Some(Event {
        id,
        kind,
        provider_type: ty,
        order,
        session: s("session"),
        payment: s("payment"),
        amount: v["amount"].as_i64(),
        currency: s("currency"),
        donation,
        subscription: s("subscription"),
        period_end: v["period_end"].as_i64().filter(|t| *t > 0),
    }))
}

impl Provider for Fake {
    fn name(&self) -> &'static str {
        "fake"
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn create_checkout<'a>(
        &'a self,
        req: &'a CheckoutRequest,
    ) -> BoxFuture<'a, Result<CheckoutSession, ProviderError>> {
        Box::pin(async move {
            let mut keys = self
                .by_key
                .lock()
                .map_err(|_| ProviderError::Unexpected("lock".into()))?;
            let mut sessions = self
                .sessions
                .lock()
                .map_err(|_| ProviderError::Unexpected("lock".into()))?;
            let id = match keys.get(&req.idempotency_key) {
                Some(id) => id.clone(),
                None => {
                    let id = rand_id("cs_fake_");
                    sessions.insert(
                        id.clone(),
                        FakeSession {
                            id: id.clone(),
                            order: req.order.clone(),
                            currency: req.currency.clone(),
                            total: req.total,
                            total_display: crate::money::format(req.total, &req.currency),
                            lines: req.lines.clone(),
                            success_url: req.success_url.clone(),
                            cancel_url: req.cancel_url.clone(),
                            state: "open".into(),
                            payment: rand_id("pi_fake_"),
                            subscription: None,
                            period: 0,
                            period_end: 0,
                        },
                    );
                    keys.insert(req.idempotency_key.clone(), id.clone());
                    id
                }
            };
            Ok(CheckoutSession {
                url: format!("/_engine/payments/fake/checkout/{id}/"),
                id,
            })
        })
    }

    fn parse_webhook<'a>(
        &'a self,
        headers: &'a HeaderMap,
        body: &'a [u8],
        now: i64,
        tolerance: i64,
    ) -> BoxFuture<'a, Result<Option<Event>, WebhookError>> {
        Box::pin(async move {
            let header = headers.get(SIGNATURE_HEADER).and_then(|v| v.to_str().ok());
            signature::verify(header, body, &self.secret, now, tolerance)?;
            let v: Json = serde_json::from_slice(body)
                .map_err(|e| WebhookError::Payload(format!("not JSON ({e})")))?;
            parse_event(&v)
        })
    }

    fn create_subscription<'a>(
        &'a self,
        req: &'a SubscriptionRequest,
    ) -> BoxFuture<'a, Result<CheckoutSession, ProviderError>> {
        Box::pin(async move {
            let lock = || ProviderError::Unexpected("lock".into());
            let mut keys = self.by_key.lock().map_err(|_| lock())?;
            let mut sessions = self.sessions.lock().map_err(|_| lock())?;
            let id = match keys.get(&req.idempotency_key) {
                Some(id) => id.clone(),
                None => {
                    let id = rand_id("cs_fake_");
                    sessions.insert(
                        id.clone(),
                        FakeSession {
                            id: id.clone(),
                            order: req.subscription.clone(),
                            currency: req.currency.clone(),
                            total: req.amount,
                            total_display: crate::money::format(req.amount, &req.currency),
                            lines: vec![crate::provider::CheckoutLine {
                                name: req.label.clone(),
                                unit_amount: req.amount,
                                quantity: 1,
                            }],
                            success_url: req.success_url.clone(),
                            cancel_url: req.cancel_url.clone(),
                            state: "open".into(),
                            payment: rand_id("pi_fake_"),
                            subscription: Some(rand_id("sub_fake_")),
                            period: match req.interval {
                                Interval::Month => 30 * 86_400,
                                Interval::Year => 365 * 86_400,
                            },
                            period_end: 0,
                        },
                    );
                    keys.insert(req.idempotency_key.clone(), id.clone());
                    id
                }
            };
            Ok(CheckoutSession {
                url: format!("/_engine/payments/fake/checkout/{id}/"),
                id,
            })
        })
    }

    fn manage_subscription<'a>(
        &'a self,
        subscription: &'a str,
        action: SubAction,
        idempotency_key: &'a str,
    ) -> BoxFuture<'a, Result<(), ProviderError>> {
        Box::pin(async move {
            let _ = idempotency_key;
            let snap = {
                let mut sessions = self
                    .sessions
                    .lock()
                    .map_err(|_| ProviderError::Unexpected("lock".into()))?;
                let Some(s) = sessions
                    .values_mut()
                    .find(|s| s.subscription.as_deref() == Some(subscription))
                else {
                    return Err(ProviderError::Refused {
                        status: 404,
                        message: "no such subscription".into(),
                    });
                };
                let (ok, to) = match action {
                    SubAction::Pause => (matches!(s.state.as_str(), "paid" | "past_due"), "paused"),
                    SubAction::Resume => (s.state == "paused", "paid"),
                    SubAction::Cancel => (
                        matches!(s.state.as_str(), "paid" | "past_due" | "paused"),
                        "cancelled",
                    ),
                };
                if !ok {
                    // Already there: the provider answers as if it did it.
                    if s.state == to || (to == "cancelled" && s.state == "cancelled") {
                        return Ok(());
                    }
                    return Err(ProviderError::Refused {
                        status: 409,
                        message: format!("the subscription is {}", s.state),
                    });
                }
                s.state = to.into();
                s.clone()
            };
            let what = match action {
                SubAction::Pause => "paused",
                SubAction::Resume => "resumed",
                SubAction::Cancel => "cancelled",
            };
            let mut snap = snap;
            snap.payment = String::new();
            self.queue(&snap, what);
            Ok(())
        })
    }

    fn refund<'a>(
        &'a self,
        req: &'a RefundRequest,
    ) -> BoxFuture<'a, Result<RefundOutcome, ProviderError>> {
        Box::pin(async move {
            let s = {
                let mut sessions = self
                    .sessions
                    .lock()
                    .map_err(|_| ProviderError::Unexpected("lock".into()))?;
                let Some(s) = sessions.values_mut().find(|s| s.payment == req.payment) else {
                    return Err(ProviderError::Refused {
                        status: 404,
                        message: "no such payment".into(),
                    });
                };
                if s.state != "paid" {
                    return Err(ProviderError::Refused {
                        status: 409,
                        message: format!("the payment is {}", s.state),
                    });
                }
                if req.amount != s.total || req.currency != s.currency {
                    return Err(ProviderError::Refused {
                        status: 400,
                        message: "only full refunds".into(),
                    });
                }
                s.state = "refunded".into();
                s.clone()
            };
            let id = rand_id("evt_fake_");
            let body = self.body(&id, "refunded", &s, s.total, None);
            let signature = signature::header(&self.secret, crate::now(), &body);
            if let Ok(mut o) = self.outbox.lock() {
                o.push(Pending {
                    session: s.id.clone(),
                    event: id,
                    body,
                    signature,
                });
            }
            Ok(RefundOutcome {
                id: rand_id("re_fake_"),
                status: "succeeded".into(),
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    fn req(key: &str) -> CheckoutRequest {
        CheckoutRequest {
            order: "ord_abcdefgh".into(),
            currency: "GBP".into(),
            lines: vec![],
            total: 1000,
            success_url: "/ok".into(),
            cancel_url: "/cart".into(),
            idempotency_key: key.into(),
            customer_email: None,
        }
    }

    #[tokio::test]
    async fn sessions_are_idempotent_and_events_verify() {
        let f = Fake::new("a test secret, long enough".into());
        let a = f.create_checkout(&req("k1")).await.unwrap();
        let b = f.create_checkout(&req("k1")).await.unwrap();
        let c = f.create_checkout(&req("k2")).await.unwrap();
        assert_eq!(a, b);
        assert_ne!(a.id, c.id);
        assert!(f.event(&a.id, Outcome::Refund).is_none(), "not paid yet");
        let (id, body, sig) = f.event(&a.id, Outcome::Pay).unwrap();
        assert!(f.event(&a.id, Outcome::Pay).is_none(), "paid once");
        let mut h = HeaderMap::new();
        h.insert(SIGNATURE_HEADER, HeaderValue::from_str(&sig).unwrap());
        let ev = f
            .parse_webhook(&h, &body, crate::now(), 300)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(ev.id, id);
        assert_eq!(ev.kind, EventKind::Paid);
        assert_eq!(ev.amount, Some(1000));
        assert_eq!(ev.order.as_deref(), Some("ord_abcdefgh"));
        // Another provider's secret does not verify.
        let other = Fake::new("another secret, long enough".into());
        assert!(
            other
                .parse_webhook(&h, &body, crate::now(), 300)
                .await
                .is_err()
        );
        assert!(f.event(&a.id, Outcome::Refund).is_some());
    }
}
