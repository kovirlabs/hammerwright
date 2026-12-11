//! Stripe, through Checkout Sessions.
//!
//! * **Checkout:** `POST /v1/checkout/sessions` (form-encoded, `mode =
//!   payment`) with the engine's own prices as `price_data` lines, the
//!   order's public id as `client_reference_id` and in `metadata[order]`
//!   (also on the PaymentIntent, so refunds can be traced), and an
//!   `Idempotency-Key` header so a retried request makes no second
//!   session. The visitor is sent to the session's `url`.
//! * **Webhooks:** `Stripe-Signature` checked over the raw body (see
//!   [`crate::signature`]), then `checkout.session.completed` (when
//!   `payment_status` is `paid`), `checkout.session.async_payment_succeeded`,
//!   `...async_payment_failed`, `checkout.session.expired` and
//!   `charge.refunded` (full refunds only) become events; other types are
//!   acknowledged and ignored.
//! * **Keys** come from the environment only: `ENGINE_STRIPE_SECRET_KEY`
//!   and `ENGINE_STRIPE_WEBHOOK_SECRET`. They are never printed (`Debug`
//!   redacts them) and never read from `site.toml`.

use axum::http::HeaderMap;
use serde_json::Value as Json;

use crate::provider::{
    BoxFuture, CheckoutRequest, CheckoutSession, Event, EventKind, Provider, ProviderError,
    WebhookError,
};
use crate::signature;

pub const SECRET_KEY_ENV: &str = "ENGINE_STRIPE_SECRET_KEY";
pub const WEBHOOK_SECRET_ENV: &str = "ENGINE_STRIPE_WEBHOOK_SECRET";
/// The only host the secret key is ever sent to.
pub const API_HOST: &str = "api.stripe.com";
const API_BASE: &str = "https://api.stripe.com";

/// Stripe's keys, from the environment ([`StripeConfig::from_env`]). There is
/// no setting for the API address: the key goes to `https://api.stripe.com`
/// and nowhere else (the crate's own tests use a `#[cfg(test)]` constructor
/// that allows a loopback mock server).
#[derive(Clone)]
pub struct StripeConfig {
    pub secret_key: String,
    pub webhook_secret: String,
}

impl std::fmt::Debug for StripeConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StripeConfig")
            .field("secret_key", &"[redacted]")
            .field("webhook_secret", &"[redacted]")
            .finish()
    }
}

impl StripeConfig {
    /// Read the keys from the environment; both must be set.
    pub fn from_env() -> anyhow::Result<Self> {
        let get = |name: &str| {
            std::env::var(name)
                .ok()
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
        };
        let (Some(secret_key), Some(webhook_secret)) =
            (get(SECRET_KEY_ENV), get(WEBHOOK_SECRET_ENV))
        else {
            anyhow::bail!(
                "[payments] provider = \"stripe\" needs {SECRET_KEY_ENV} and {WEBHOOK_SECRET_ENV} \
                 in the environment (keys are never read from site.toml)"
            );
        };
        Ok(StripeConfig {
            secret_key,
            webhook_secret,
        })
    }
}

pub use crate::provider::is_loopback;
use crate::provider::{
    RefundOutcome, RefundRequest, SubAction, SubscriptionRequest, acceptable_redirect,
};

/// Check the address the secret key would be sent to: `https` to exactly
/// `api.stripe.com` (see [`crate::provider::check_origin`]).
pub fn check_api_base(base: &str, allow_loopback_http: bool) -> anyhow::Result<reqwest::Url> {
    crate::provider::check_origin(base, &[API_HOST], allow_loopback_http, "Stripe")
}

/// The Stripe provider.
pub struct Stripe {
    cfg: StripeConfig,
    api_base: reqwest::Url,
    allow_loopback_http: bool,
    http: reqwest::Client,
}

impl std::fmt::Debug for Stripe {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Stripe")
            .field("cfg", &self.cfg)
            .field("api_base", &self.api_base.as_str())
            .finish()
    }
}

impl Stripe {
    /// The provider, talking to `https://api.stripe.com`.
    pub fn new(cfg: StripeConfig) -> anyhow::Result<Self> {
        Self::build(cfg, API_BASE, false)
    }

    /// A provider talking to a mock server on loopback `http` (this crate's
    /// tests only; neither `site.toml` nor the environment can do this).
    #[cfg(test)]
    pub(crate) fn with_mock(cfg: StripeConfig, base: &str) -> anyhow::Result<Self> {
        Self::build(cfg, base, true)
    }

    fn build(cfg: StripeConfig, base: &str, allow_loopback_http: bool) -> anyhow::Result<Self> {
        let api_base = check_api_base(base, allow_loopback_http)?;
        // The client carries the key: it never follows a redirect, so the
        // key cannot be sent on to another host.
        let http = crate::provider::api_client()?;
        Ok(Stripe {
            cfg,
            api_base,
            allow_loopback_http,
            http,
        })
    }

    /// The form body of a Checkout Session request.
    pub fn session_form(req: &CheckoutRequest) -> Vec<(String, String)> {
        let mut f: Vec<(String, String)> = vec![
            ("mode".into(), "payment".into()),
            ("success_url".into(), req.success_url.clone()),
            ("cancel_url".into(), req.cancel_url.clone()),
            ("client_reference_id".into(), req.order.clone()),
            ("metadata[order]".into(), req.order.clone()),
            (
                "payment_intent_data[metadata][order]".into(),
                req.order.clone(),
            ),
        ];
        if let Some(e) = &req.customer_email {
            f.push(("customer_email".into(), e.clone()));
        }
        let cur = req.currency.to_ascii_lowercase();
        for (i, l) in req.lines.iter().enumerate() {
            let p = format!("line_items[{i}]");
            f.push((format!("{p}[quantity]"), l.quantity.to_string()));
            f.push((format!("{p}[price_data][currency]"), cur.clone()));
            f.push((
                format!("{p}[price_data][unit_amount]"),
                l.unit_amount.to_string(),
            ));
            f.push((
                format!("{p}[price_data][product_data][name]"),
                l.name.clone(),
            ));
        }
        f
    }

    /// POST a form to the API with the key and an idempotency key; the
    /// answer's JSON on success.
    async fn post(
        &self,
        path: &str,
        idempotency_key: &str,
        form: &[(String, String)],
    ) -> Result<Json, ProviderError> {
        self.send(reqwest::Method::POST, path, idempotency_key, form)
            .await
    }

    /// [`Stripe::post`] with any method (`DELETE` cancels a subscription).
    async fn send(
        &self,
        method: reqwest::Method,
        path: &str,
        idempotency_key: &str,
        form: &[(String, String)],
    ) -> Result<Json, ProviderError> {
        // Checked again right before the key is attached.
        let base = check_api_base(self.api_base.as_str(), self.allow_loopback_http)
            .map_err(|e| ProviderError::Unexpected(e.to_string()))?;
        let url = base
            .join(path)
            .map_err(|e| ProviderError::Unexpected(e.to_string()))?;
        let resp = self
            .http
            .request(method, url)
            .bearer_auth(&self.cfg.secret_key)
            .header("Idempotency-Key", idempotency_key)
            .form(form)
            .send()
            .await
            // reqwest errors carry the URL, never the key.
            .map_err(|e| ProviderError::Unreachable(e.without_url().to_string()))?;
        let status = resp.status();
        if status.is_redirection() {
            return Err(ProviderError::Unexpected(format!(
                "Stripe answered with a redirect ({status}); not followed"
            )));
        }
        let body = resp
            .bytes()
            .await
            .map_err(|e| ProviderError::Unreachable(e.without_url().to_string()))?;
        let v: Json = serde_json::from_slice(&body)
            .map_err(|e| ProviderError::Unexpected(format!("not JSON ({e})")))?;
        if !status.is_success() {
            let message = v["error"]["message"]
                .as_str()
                .unwrap_or("no message")
                .chars()
                .take(300)
                .collect();
            return Err(ProviderError::Refused {
                status: status.as_u16(),
                message,
            });
        }
        Ok(v)
    }

    async fn create(&self, req: &CheckoutRequest) -> Result<CheckoutSession, ProviderError> {
        self.checkout_session(&req.idempotency_key, &Self::session_form(req))
            .await
    }

    async fn checkout_session(
        &self,
        idempotency_key: &str,
        form: &[(String, String)],
    ) -> Result<CheckoutSession, ProviderError> {
        let v = self
            .post("/v1/checkout/sessions", idempotency_key, form)
            .await?;
        match (v["id"].as_str(), v["url"].as_str()) {
            (Some(id), Some(url)) if acceptable_redirect(url, self.allow_loopback_http) => {
                Ok(CheckoutSession {
                    id: id.to_string(),
                    url: url.to_string(),
                })
            }
            _ => Err(ProviderError::Unexpected(
                "the session has no id or no https url".into(),
            )),
        }
    }
}

fn s(v: &Json) -> Option<String> {
    v.as_str().filter(|s| !s.is_empty()).map(str::to_string)
}

async fn refund_of(s: &Stripe, req: &RefundRequest) -> Result<RefundOutcome, ProviderError> {
    let form = vec![
        ("payment_intent".to_string(), req.payment.clone()),
        ("amount".to_string(), req.amount.to_string()),
    ];
    let v = s.post("/v1/refunds", &req.idempotency_key, &form).await?;
    match (v["id"].as_str(), v["status"].as_str()) {
        (Some(id), Some(st)) => Ok(RefundOutcome {
            id: id.to_string(),
            status: st.to_string(),
        }),
        _ => Err(ProviderError::Unexpected("the refund has no id".into())),
    }
}

/// A donation, when the session or charge says so (`metadata[kind] =
/// donation`, set by the engine's donation checkout or a Payment Link).
fn giver_of(o: &Json) -> Option<crate::provider::Giver> {
    let m = &o["metadata"];
    let donation = m["kind"].as_str() == Some("donation")
        || s(&m["order"]).is_some_and(|r| r.starts_with("don_"));
    donation.then(|| {
        crate::provider::Giver {
            name: s(&o["customer_details"]["name"]).or_else(|| s(&m["name"])),
            email: s(&o["customer_details"]["email"]).or_else(|| s(&m["email"])),
            employer: s(&m["employer"]),
            occupation: s(&m["occupation"]),
        }
        .cleaned()
    })
}

/// Turn a verified Stripe event into the engine's terms (`None`: a type
/// the engine does not act on).
pub fn parse_event(v: &Json) -> Result<Option<Event>, WebhookError> {
    let id = s(&v["id"]).ok_or_else(|| WebhookError::Payload("no event id".into()))?;
    let ty = s(&v["type"]).ok_or_else(|| WebhookError::Payload("no event type".into()))?;
    let o = &v["data"]["object"];
    let session_event = |kind| Event {
        id: id.clone(),
        kind,
        provider_type: ty.clone(),
        order: s(&o["client_reference_id"]).or_else(|| s(&o["metadata"]["order"])),
        session: s(&o["id"]),
        payment: s(&o["payment_intent"]),
        amount: o["amount_total"].as_i64(),
        currency: s(&o["currency"]).map(|c| c.to_ascii_uppercase()),
        donation: giver_of(o),
        subscription: s(&o["subscription"]),
        period_end: None,
    };
    Ok(match ty.as_str() {
        "checkout.session.completed" => match o["payment_status"].as_str() {
            Some("paid") | Some("no_payment_required") => Some(session_event(EventKind::Paid)),
            // `unpaid`: a delayed method (a bank debit) was submitted; an
            // async_payment event follows when it settles or fails.
            Some("unpaid") => Some(session_event(EventKind::Processing)),
            _ => None,
        },
        "checkout.session.async_payment_succeeded" => Some(session_event(EventKind::Paid)),
        "checkout.session.async_payment_failed" => Some(session_event(EventKind::Failed)),
        "checkout.session.expired" => Some(session_event(EventKind::Expired)),
        "charge.refunded" if o["refunded"].as_bool() == Some(true) => Some(Event {
            id,
            kind: EventKind::Refunded,
            provider_type: ty,
            order: s(&o["metadata"]["order"]),
            session: None,
            payment: s(&o["payment_intent"]),
            amount: o["amount_refunded"].as_i64(),
            currency: s(&o["currency"]).map(|c| c.to_ascii_uppercase()),
            donation: giver_of(o),
            subscription: None,
            period_end: None,
        }),
        "invoice.paid" | "invoice.payment_succeeded" | "invoice.payment_failed" => {
            let Some(sub) = s(&o["subscription"])
                .or_else(|| s(&o["parent"]["subscription_details"]["subscription"]))
            else {
                return Ok(None);
            };
            let meta = if o["subscription_details"]["metadata"].is_object() {
                &o["subscription_details"]["metadata"]
            } else {
                &o["parent"]["subscription_details"]["metadata"]
            };
            let failed = ty == "invoice.payment_failed";
            // The first invoice starts the subscription (its checkout's
            // completion pays it); later ones are renewals.
            let kind = match (failed, o["billing_reason"].as_str()) {
                (true, _) => EventKind::Failed,
                (false, Some("subscription_create")) => EventKind::Resumed,
                (false, _) => EventKind::Paid,
            };
            Some(Event {
                id,
                kind,
                provider_type: ty,
                order: s(&meta["subscription"]),
                session: None,
                payment: s(&o["payment_intent"]),
                amount: if failed {
                    o["amount_due"].as_i64()
                } else {
                    o["amount_paid"].as_i64()
                },
                currency: s(&o["currency"]).map(|c| c.to_ascii_uppercase()),
                donation: None,
                subscription: Some(sub),
                period_end: o["lines"]["data"][0]["period"]["end"].as_i64(),
            })
        }
        "customer.subscription.updated" | "customer.subscription.deleted" => {
            let kind = if ty.ends_with("deleted") {
                EventKind::Cancelled
            } else if o["pause_collection"].is_object() {
                EventKind::Paused
            } else if o["status"].as_str() == Some("active") {
                EventKind::Resumed
            } else {
                return Ok(None);
            };
            Some(Event {
                id,
                kind,
                provider_type: ty,
                order: s(&o["metadata"]["subscription"]),
                session: None,
                payment: None,
                amount: None,
                currency: None,
                donation: None,
                subscription: s(&o["id"]),
                period_end: o["current_period_end"].as_i64(),
            })
        }
        _ => None,
    })
}

/// The Checkout Session form for a subscription: the engine's price as
/// recurring `price_data`, the engine's id on the session and on the
/// subscription (its events carry it back).
pub fn subscription_form(req: &SubscriptionRequest) -> Vec<(String, String)> {
    let mut f: Vec<(String, String)> = vec![
        ("mode".into(), "subscription".into()),
        ("success_url".into(), req.success_url.clone()),
        ("cancel_url".into(), req.cancel_url.clone()),
        ("client_reference_id".into(), req.subscription.clone()),
        ("metadata[subscription]".into(), req.subscription.clone()),
        (
            "subscription_data[metadata][subscription]".into(),
            req.subscription.clone(),
        ),
        ("line_items[0][quantity]".into(), "1".into()),
        (
            "line_items[0][price_data][currency]".into(),
            req.currency.to_ascii_lowercase(),
        ),
        (
            "line_items[0][price_data][unit_amount]".into(),
            req.amount.to_string(),
        ),
        (
            "line_items[0][price_data][product_data][name]".into(),
            req.label.clone(),
        ),
        (
            "line_items[0][price_data][recurring][interval]".into(),
            req.interval.as_str().into(),
        ),
    ];
    if let Some(e) = &req.customer_email {
        f.push(("customer_email".into(), e.clone()));
    }
    f
}

/// Stripe's id of a subscription (`sub_...`): checked before it goes in a
/// URL path.
fn valid_sub_id(id: &str) -> bool {
    id.starts_with("sub_")
        && id.len() <= 255
        && id[4..]
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

async fn manage_of(
    s: &Stripe,
    sub: &str,
    action: SubAction,
    key: &str,
) -> Result<(), ProviderError> {
    if !valid_sub_id(sub) {
        return Err(ProviderError::Unexpected(
            "not a Stripe subscription id".into(),
        ));
    }
    let path = format!("/v1/subscriptions/{sub}");
    let form: Vec<(String, String)> = match action {
        SubAction::Pause => vec![("pause_collection[behavior]".into(), "void".into())],
        // An empty value unsets the pause.
        SubAction::Resume => vec![("pause_collection".into(), String::new())],
        SubAction::Cancel => Vec::new(),
    };
    let method = if action == SubAction::Cancel {
        reqwest::Method::DELETE
    } else {
        reqwest::Method::POST
    };
    s.send(method, &path, key, &form).await.map(|_| ())
}

impl Stripe {
    /// The signature check and parse (synchronous: Stripe signs with a
    /// shared secret, no call out).
    pub fn verify_webhook(
        &self,
        headers: &HeaderMap,
        body: &[u8],
        now: i64,
        tolerance: i64,
    ) -> Result<Option<Event>, WebhookError> {
        let header = headers
            .get("stripe-signature")
            .and_then(|v| v.to_str().ok());
        signature::verify(header, body, &self.cfg.webhook_secret, now, tolerance)?;
        let v: Json = serde_json::from_slice(body)
            .map_err(|e| WebhookError::Payload(format!("not JSON ({e})")))?;
        parse_event(&v)
    }
}

impl Provider for Stripe {
    fn name(&self) -> &'static str {
        "stripe"
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn create_checkout<'a>(
        &'a self,
        req: &'a CheckoutRequest,
    ) -> BoxFuture<'a, Result<CheckoutSession, ProviderError>> {
        Box::pin(self.create(req))
    }

    fn parse_webhook<'a>(
        &'a self,
        headers: &'a HeaderMap,
        body: &'a [u8],
        now: i64,
        tolerance: i64,
    ) -> BoxFuture<'a, Result<Option<Event>, WebhookError>> {
        Box::pin(async move { self.verify_webhook(headers, body, now, tolerance) })
    }

    fn refund<'a>(
        &'a self,
        req: &'a RefundRequest,
    ) -> BoxFuture<'a, Result<RefundOutcome, ProviderError>> {
        Box::pin(refund_of(self, req))
    }

    fn create_subscription<'a>(
        &'a self,
        req: &'a SubscriptionRequest,
    ) -> BoxFuture<'a, Result<CheckoutSession, ProviderError>> {
        Box::pin(async move {
            self.checkout_session(&req.idempotency_key, &subscription_form(req))
                .await
        })
    }

    fn manage_subscription<'a>(
        &'a self,
        subscription: &'a str,
        action: SubAction,
        idempotency_key: &'a str,
    ) -> BoxFuture<'a, Result<(), ProviderError>> {
        Box::pin(manage_of(self, subscription, action, idempotency_key))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req() -> CheckoutRequest {
        CheckoutRequest {
            order: "ord_abc".into(),
            currency: "GBP".into(),
            lines: vec![crate::provider::CheckoutLine {
                name: "Mug".into(),
                unit_amount: 1250,
                quantity: 2,
            }],
            total: 2500,
            success_url: "https://shop.test/ok".into(),
            cancel_url: "https://shop.test/cart".into(),
            idempotency_key: "checkout-ord_abc".into(),
            customer_email: Some("ann@example.org".into()),
        }
    }

    #[test]
    fn form_carries_server_prices_and_the_order() {
        let f = Stripe::session_form(&req());
        let get = |k: &str| f.iter().find(|(a, _)| a == k).map(|(_, v)| v.as_str());
        assert_eq!(get("mode"), Some("payment"));
        assert_eq!(get("client_reference_id"), Some("ord_abc"));
        assert_eq!(get("metadata[order]"), Some("ord_abc"));
        assert_eq!(get("line_items[0][price_data][currency]"), Some("gbp"));
        assert_eq!(get("line_items[0][price_data][unit_amount]"), Some("1250"));
        assert_eq!(get("line_items[0][quantity]"), Some("2"));
        assert_eq!(
            get("line_items[0][price_data][product_data][name]"),
            Some("Mug")
        );
    }

    #[test]
    fn debug_never_shows_keys() {
        let c = StripeConfig {
            secret_key: "sk_test_SECRET".into(),
            webhook_secret: "whsec_SECRET".into(),
        };
        let d = format!("{:?}", Stripe::new(c).unwrap());
        assert!(!d.contains("SECRET"), "{d}");
    }
}

#[cfg(test)]
#[path = "stripe_mock_tests.rs"]
mod mock_tests;
