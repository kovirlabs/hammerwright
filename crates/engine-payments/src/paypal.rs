//! PayPal, through the Orders v2 API.
//!
//! * **Checkout:** `POST /v2/checkout/orders` (`intent = CAPTURE`) with the
//!   engine's own prices as items, the order's public id as the purchase
//!   unit's `custom_id` and `reference_id`, and a `PayPal-Request-Id` so a
//!   retried request makes no second PayPal order. The visitor is sent to
//!   the `payer-action` link.
//! * **Capture:** PayPal authorises first. When the buyer approves,
//!   PayPal sends `CHECKOUT.ORDER.APPROVED`; the engine then captures
//!   (`POST /v2/checkout/orders/<id>/capture`, idempotent by request id)
//!   and the `PAYMENT.CAPTURE.COMPLETED` that follows moves the order to
//!   `paid`, like every other change.
//! * **Refund:** `POST /v2/payments/captures/<capture>/refund`; the
//!   `PAYMENT.CAPTURE.REFUNDED` webhook moves the record.
//! * **Webhooks:** PayPal does not sign with a shared secret. Its own way
//!   is the verification call (`POST /v1/notifications/verify-webhook-signature`
//!   with the five `PayPal-*` transmission headers, the webhook id and the
//!   event); only `verification_status = SUCCESS` is accepted. The
//!   transmission time must be within the tolerance first, and the event
//!   id is the replay guard as for every provider. When PayPal cannot be
//!   reached the delivery **fails closed**: 503, nothing stored, PayPal
//!   delivers again later.
//! * **Keys** come from the environment only (`ENGINE_PAYPAL_CLIENT_ID`,
//!   `ENGINE_PAYPAL_CLIENT_SECRET`, `ENGINE_PAYPAL_WEBHOOK_ID`) and go only
//!   to `api-m.paypal.com` (or `api-m.sandbox.paypal.com` with
//!   `paypal_sandbox = true`). Without them the provider starts
//!   **degraded**: the shop's pages work, checkout says payments are not
//!   available, and webhooks are refused.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use axum::http::HeaderMap;
use serde_json::{Value as Json, json};

use crate::money;
use crate::provider::{
    BoxFuture, CheckoutRequest, CheckoutSession, Event, EventKind, Giver, Provider, ProviderError,
    RefundOutcome, RefundRequest, SubAction, SubscriptionRequest, WebhookError,
    acceptable_redirect, check_origin,
};

pub const CLIENT_ID_ENV: &str = "ENGINE_PAYPAL_CLIENT_ID";
pub const CLIENT_SECRET_ENV: &str = "ENGINE_PAYPAL_CLIENT_SECRET";
pub const WEBHOOK_ID_ENV: &str = "ENGINE_PAYPAL_WEBHOOK_ID";
pub const LIVE_HOST: &str = "api-m.paypal.com";
pub const SANDBOX_HOST: &str = "api-m.sandbox.paypal.com";

/// The `custom_id` of a donate button's payment (no order behind it).
pub const DONATION_CUSTOM_ID: &str = "donation";

/// PayPal's keys and webhook id, from the environment.
#[derive(Clone)]
pub struct PaypalConfig {
    pub client_id: String,
    pub client_secret: String,
    pub webhook_id: String,
}

impl std::fmt::Debug for PaypalConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PaypalConfig")
            .field("client_id", &"[redacted]")
            .field("client_secret", &"[redacted]")
            .field("webhook_id", &self.webhook_id)
            .finish()
    }
}

impl PaypalConfig {
    /// The keys, when all three are set (`None`: start degraded).
    pub fn from_env() -> Option<Self> {
        let get = |name: &str| {
            std::env::var(name)
                .ok()
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
        };
        Some(PaypalConfig {
            client_id: get(CLIENT_ID_ENV)?,
            client_secret: get(CLIENT_SECRET_ENV)?,
            webhook_id: get(WEBHOOK_ID_ENV)?,
        })
    }
}

/// The PayPal provider.
pub struct Paypal {
    keys: Option<PaypalConfig>,
    api_base: reqwest::Url,
    hosts: &'static [&'static str],
    allow_loopback_http: bool,
    http: reqwest::Client,
    /// The OAuth access token and when to stop using it.
    token: Mutex<Option<(String, Instant)>>,
}

impl std::fmt::Debug for Paypal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Paypal")
            .field("keys", &self.keys)
            .field("api_base", &self.api_base.as_str())
            .finish()
    }
}

const NOT_SET: &str = "PayPal is not set up on this site yet (its keys are missing)";

/// A PayPal id as it may appear in a URL path (orders, captures).
fn valid_id(id: &str) -> bool {
    (1..=64).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

impl Paypal {
    /// The provider, talking to PayPal (live, or the sandbox). `None`
    /// keys: degraded (see the module docs).
    pub fn new(keys: Option<PaypalConfig>, sandbox: bool) -> anyhow::Result<Self> {
        if sandbox {
            Self::build(
                keys,
                "https://api-m.sandbox.paypal.com",
                &[SANDBOX_HOST],
                false,
            )
        } else {
            Self::build(keys, "https://api-m.paypal.com", &[LIVE_HOST], false)
        }
    }

    /// A provider talking to a mock server on loopback `http` (this crate's
    /// tests only; neither `site.toml` nor the environment can do this).
    #[cfg(test)]
    pub(crate) fn with_mock(keys: Option<PaypalConfig>, base: &str) -> anyhow::Result<Self> {
        Self::build(keys, base, &[LIVE_HOST], true)
    }

    fn build(
        keys: Option<PaypalConfig>,
        base: &str,
        hosts: &'static [&'static str],
        allow_loopback_http: bool,
    ) -> anyhow::Result<Self> {
        let api_base = check_origin(base, hosts, allow_loopback_http, "PayPal")?;
        Ok(Paypal {
            keys,
            api_base,
            hosts,
            allow_loopback_http,
            http: crate::provider::api_client()?,
            token: Mutex::default(),
        })
    }

    /// Whether the keys are set (otherwise the shop runs degraded).
    pub fn configured(&self) -> bool {
        self.keys.is_some()
    }

    fn keys(&self) -> Result<&PaypalConfig, ProviderError> {
        self.keys
            .as_ref()
            .ok_or_else(|| ProviderError::Unreachable(NOT_SET.into()))
    }

    fn url(&self, path: &str) -> Result<reqwest::Url, ProviderError> {
        // Checked again right before a key is attached.
        check_origin(
            self.api_base.as_str(),
            self.hosts,
            self.allow_loopback_http,
            "PayPal",
        )
        .and_then(|b| Ok(b.join(path)?))
        .map_err(|e| ProviderError::Unexpected(e.to_string()))
    }

    async fn read(resp: reqwest::Response) -> Result<Json, ProviderError> {
        let status = resp.status();
        if status.is_redirection() {
            return Err(ProviderError::Unexpected(format!(
                "PayPal answered with a redirect ({status}); not followed"
            )));
        }
        let body = resp
            .bytes()
            .await
            .map_err(|e| ProviderError::Unreachable(e.without_url().to_string()))?;
        let v: Json = if body.is_empty() {
            Json::Null
        } else {
            serde_json::from_slice(&body)
                .map_err(|e| ProviderError::Unexpected(format!("not JSON ({e})")))?
        };
        if !status.is_success() {
            let name = v["name"].as_str().or(v["error"].as_str()).unwrap_or("");
            let detail = v["details"][0]["issue"]
                .as_str()
                .or(v["message"].as_str())
                .or(v["error_description"].as_str())
                .unwrap_or("no message");
            return Err(ProviderError::Refused {
                status: status.as_u16(),
                message: format!("{name} {detail}")
                    .trim()
                    .chars()
                    .take(300)
                    .collect(),
            });
        }
        Ok(v)
    }

    /// An OAuth access token (client credentials), cached until a minute
    /// before it runs out.
    async fn access_token(&self) -> Result<String, ProviderError> {
        if let Ok(t) = self.token.lock()
            && let Some((tok, until)) = t.as_ref()
            && Instant::now() < *until
        {
            return Ok(tok.clone());
        }
        let k = self.keys()?;
        let resp = self
            .http
            .post(self.url("/v1/oauth2/token")?)
            .basic_auth(&k.client_id, Some(&k.client_secret))
            .form(&[("grant_type", "client_credentials")])
            .send()
            .await
            .map_err(|e| ProviderError::Unreachable(e.without_url().to_string()))?;
        let v = Self::read(resp).await?;
        let tok = v["access_token"]
            .as_str()
            .filter(|t| !t.is_empty())
            .ok_or_else(|| ProviderError::Unexpected("no access token".into()))?
            .to_string();
        let life = v["expires_in"].as_u64().unwrap_or(300).saturating_sub(60);
        if let Ok(mut t) = self.token.lock() {
            *t = Some((tok.clone(), Instant::now() + Duration::from_secs(life)));
        }
        Ok(tok)
    }

    /// POST JSON with the access token and a `PayPal-Request-Id`.
    async fn post(&self, path: &str, request_id: &str, body: &Json) -> Result<Json, ProviderError> {
        let tok = self.access_token().await?;
        let resp = self
            .http
            .post(self.url(path)?)
            .bearer_auth(tok)
            .header("PayPal-Request-Id", request_id)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(body.to_string())
            .send()
            .await
            .map_err(|e| ProviderError::Unreachable(e.without_url().to_string()))?;
        Self::read(resp).await
    }

    /// The Orders v2 request body for a checkout.
    pub fn order_body(req: &CheckoutRequest) -> Json {
        let cur = &req.currency;
        let items: Vec<Json> = req
            .lines
            .iter()
            .map(|l| {
                json!({
                    "name": l.name.chars().take(127).collect::<String>(),
                    "quantity": l.quantity.to_string(),
                    "unit_amount": { "currency_code": cur, "value": to_value(l.unit_amount, cur) },
                })
            })
            .collect();
        json!({
            "intent": "CAPTURE",
            "purchase_units": [{
                "reference_id": req.order,
                "custom_id": req.order,
                "amount": {
                    "currency_code": cur,
                    "value": to_value(req.total, cur),
                    "breakdown": { "item_total": { "currency_code": cur, "value": to_value(req.total, cur) } },
                },
                "items": items,
            }],
            "payment_source": { "paypal": { "experience_context": {
                "return_url": req.success_url,
                "cancel_url": req.cancel_url,
                "user_action": "PAY_NOW",
                "shipping_preference": "NO_SHIPPING",
            }}},
        })
    }

    async fn create(&self, req: &CheckoutRequest) -> Result<CheckoutSession, ProviderError> {
        let v = self
            .post(
                "/v2/checkout/orders",
                &req.idempotency_key,
                &Self::order_body(req),
            )
            .await?;
        let link = v["links"].as_array().and_then(|ls| {
            ls.iter()
                .find(|l| matches!(l["rel"].as_str(), Some("payer-action" | "approve")))
                .and_then(|l| l["href"].as_str())
        });
        match (v["id"].as_str(), link) {
            (Some(id), Some(url))
                if valid_id(id) && acceptable_redirect(url, self.allow_loopback_http) =>
            {
                Ok(CheckoutSession {
                    id: id.to_string(),
                    url: url.to_string(),
                })
            }
            _ => Err(ProviderError::Unexpected(
                "the PayPal order has no id or no https approval link".into(),
            )),
        }
    }

    /// The Subscriptions v1 request body: the plan made in PayPal, the
    /// engine's id as `custom_id`, the return addresses.
    pub fn subscription_body(req: &SubscriptionRequest, plan: &str) -> Json {
        json!({
            "plan_id": plan,
            "custom_id": req.subscription,
            "subscriber": req.customer_email.as_ref().map(|e| json!({ "email_address": e })),
            "application_context": {
                "user_action": "SUBSCRIBE_NOW",
                "shipping_preference": "NO_SHIPPING",
                "return_url": req.success_url,
                "cancel_url": req.cancel_url,
            },
        })
    }

    async fn create_sub(
        &self,
        req: &SubscriptionRequest,
    ) -> Result<CheckoutSession, ProviderError> {
        let Some(plan) = req.provider_plan.as_deref().filter(|p| valid_id(p)) else {
            return Err(ProviderError::Unexpected(
                "this plan has no PayPal plan id ([payments.plans.<id>] paypal_plan)".into(),
            ));
        };
        let v = self
            .post(
                "/v1/billing/subscriptions",
                &req.idempotency_key,
                &Self::subscription_body(req, plan),
            )
            .await?;
        let link = v["links"].as_array().and_then(|ls| {
            ls.iter()
                .find(|l| l["rel"].as_str() == Some("approve"))
                .and_then(|l| l["href"].as_str())
        });
        match (v["id"].as_str(), link) {
            (Some(id), Some(url))
                if valid_id(id) && acceptable_redirect(url, self.allow_loopback_http) =>
            {
                Ok(CheckoutSession {
                    id: id.to_string(),
                    url: url.to_string(),
                })
            }
            _ => Err(ProviderError::Unexpected(
                "the PayPal subscription has no id or no https approval link".into(),
            )),
        }
    }

    /// Suspend, activate again or cancel (PayPal answers 204).
    async fn manage_sub(
        &self,
        sub: &str,
        action: SubAction,
        key: &str,
    ) -> Result<(), ProviderError> {
        if !valid_id(sub) {
            return Err(ProviderError::Unexpected(
                "not a PayPal subscription id".into(),
            ));
        }
        let (verb, reason) = match action {
            SubAction::Pause => ("suspend", "Paused by the subscriber"),
            SubAction::Resume => ("activate", "Resumed by the subscriber"),
            SubAction::Cancel => ("cancel", "Cancelled by the subscriber"),
        };
        self.post(
            &format!("/v1/billing/subscriptions/{sub}/{verb}"),
            key,
            &json!({ "reason": reason }),
        )
        .await
        .map(|_| ())
    }

    async fn capture_order(&self, order: &str) -> Result<(), ProviderError> {
        if !valid_id(order) {
            return Err(ProviderError::Unexpected("not a PayPal order id".into()));
        }
        match self
            .post(
                &format!("/v2/checkout/orders/{order}/capture"),
                &format!("capture-{order}"),
                &json!({}),
            )
            .await
        {
            Ok(_) => Ok(()),
            // Captured before (a repeated approval): nothing to do.
            Err(ProviderError::Refused {
                status: 422,
                message,
            }) if message.contains("ORDER_ALREADY_CAPTURED") => Ok(()),
            Err(e) => Err(e),
        }
    }

    async fn refund_capture(&self, req: &RefundRequest) -> Result<RefundOutcome, ProviderError> {
        if !valid_id(&req.payment) {
            return Err(ProviderError::Unexpected("not a PayPal capture id".into()));
        }
        let v = self
            .post(
                &format!("/v2/payments/captures/{}/refund", req.payment),
                &req.idempotency_key,
                &json!({ "amount": {
                    "currency_code": req.currency,
                    "value": to_value(req.amount, &req.currency),
                }}),
            )
            .await?;
        match (v["id"].as_str(), v["status"].as_str()) {
            (Some(id), Some(st)) => Ok(RefundOutcome {
                id: id.to_string(),
                status: st.to_string(),
            }),
            _ => Err(ProviderError::Unexpected("the refund has no id".into())),
        }
    }

    /// PayPal's own check of a delivery, then the parse. An approval
    /// captures the order and is otherwise not acted on.
    pub async fn verify_webhook(
        &self,
        headers: &HeaderMap,
        body: &[u8],
        now: i64,
        tolerance: i64,
    ) -> Result<Option<Event>, WebhookError> {
        let Some(k) = self.keys.as_ref() else {
            return Err(WebhookError::Unavailable(NOT_SET.into()));
        };
        let h = |name: &str| -> Result<String, WebhookError> {
            headers
                .get(name)
                .and_then(|v| v.to_str().ok())
                .filter(|v| !v.is_empty() && v.len() <= 2048)
                .map(str::to_string)
                .ok_or_else(|| WebhookError::Rejected(format!("no {name} header")))
        };
        let (id, time, sig, cert, algo) = (
            h("paypal-transmission-id")?,
            h("paypal-transmission-time")?,
            h("paypal-transmission-sig")?,
            h("paypal-cert-url")?,
            h("paypal-auth-algo")?,
        );
        // Stale or future deliveries are refused before calling out.
        let sent = chrono::DateTime::parse_from_rfc3339(&time)
            .map_err(|_| WebhookError::Rejected("unreadable transmission time".into()))?
            .timestamp();
        if (now - sent).abs() > tolerance {
            return Err(WebhookError::Rejected(
                "the transmission time is outside the tolerance".into(),
            ));
        }
        // PayPal's certificates are served from PayPal over https only.
        let cert_ok = reqwest::Url::parse(&cert).is_ok_and(|u| {
            u.scheme() == "https"
                && u.host_str()
                    .is_some_and(|h| h == "paypal.com" || h.ends_with(".paypal.com"))
        });
        if !cert_ok {
            return Err(WebhookError::Rejected(
                "the certificate address is not PayPal's".into(),
            ));
        }
        let event: Json = serde_json::from_slice(body)
            .map_err(|e| WebhookError::Payload(format!("not JSON ({e})")))?;
        let check = json!({
            "auth_algo": algo,
            "cert_url": cert,
            "transmission_id": id,
            "transmission_sig": sig,
            "transmission_time": time,
            "webhook_id": k.webhook_id,
            "webhook_event": event,
        });
        let v = self
            .post(
                "/v1/notifications/verify-webhook-signature",
                &format!("verify-{id}"),
                &check,
            )
            .await
            .map_err(|e| match e {
                ProviderError::Refused { status, message } if status < 500 => {
                    WebhookError::Rejected(message)
                }
                e => WebhookError::Unavailable(e.to_string()),
            })?;
        if v["verification_status"].as_str() != Some("SUCCESS") {
            return Err(WebhookError::Rejected(
                "PayPal did not confirm the signature".into(),
            ));
        }
        if event["event_type"].as_str() == Some("CHECKOUT.ORDER.APPROVED") {
            let order = event["resource"]["id"].as_str().unwrap_or("");
            self.capture_order(order)
                .await
                .map_err(|e| WebhookError::Unavailable(format!("capture: {e}")))?;
            return Ok(None);
        }
        parse_event(&event)
    }
}

/// Minor units as PayPal's decimal string (`1250`, GBP → `12.50`).
pub fn to_value(amount: i64, currency: &str) -> String {
    let e = money::exponent(currency);
    if e == 0 {
        return amount.to_string();
    }
    let p = 10i64.pow(e);
    let sign = if amount < 0 { "-" } else { "" };
    let a = amount.unsigned_abs();
    format!(
        "{sign}{}.{:0w$}",
        a / p as u64,
        a % p as u64,
        w = e as usize
    )
}

/// PayPal's decimal string as minor units (`None` when it does not fit the
/// currency).
pub fn from_value(value: &str, currency: &str) -> Option<i64> {
    let e = money::exponent(currency) as usize;
    let (whole, frac) = value.split_once('.').unwrap_or((value, ""));
    if whole.is_empty()
        || frac.len() > e
        || !whole.bytes().all(|b| b.is_ascii_digit())
        || !frac.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let w: i64 = whole.parse().ok()?;
    let f: i64 = if e == 0 {
        0
    } else {
        format!("{frac:0<e$}").parse().ok()?
    };
    w.checked_mul(10i64.pow(e as u32))?.checked_add(f)
}

fn s(v: &Json) -> Option<String> {
    v.as_str().filter(|s| !s.is_empty()).map(str::to_string)
}

/// Turn a verified PayPal event into the engine's terms (`None`: a type
/// the engine does not act on). Also reads the fake provider's
/// PayPal-shaped events.
pub fn parse_event(v: &Json) -> Result<Option<Event>, WebhookError> {
    let id = s(&v["id"]).ok_or_else(|| WebhookError::Payload("no event id".into()))?;
    let ty = s(&v["event_type"]).ok_or_else(|| WebhookError::Payload("no event type".into()))?;
    let r = &v["resource"];
    if let Some(ev) = subscription_event(&id, &ty, r) {
        return Ok(ev);
    }
    let kind = match ty.as_str() {
        "PAYMENT.CAPTURE.COMPLETED" => EventKind::Paid,
        "PAYMENT.CAPTURE.PENDING" => EventKind::Processing,
        "PAYMENT.CAPTURE.DENIED" | "PAYMENT.CAPTURE.DECLINED" => EventKind::Failed,
        "PAYMENT.CAPTURE.REFUNDED" => EventKind::Refunded,
        "PAYMENT.CAPTURE.REVERSED" => EventKind::Returned,
        "CHECKOUT.PAYMENT-APPROVAL.REVERSED" => EventKind::Cancelled,
        "CHECKOUT.ORDER.VOIDED" => EventKind::Expired,
        _ => return Ok(None),
    };
    let checkout = ty.starts_with("CHECKOUT.");
    let (custom, amount_v) = if checkout {
        let pu = &r["purchase_units"][0];
        (s(&pu["custom_id"]), &pu["amount"])
    } else {
        (s(&r["custom_id"]), &r["amount"])
    };
    let currency = s(&amount_v["currency_code"]).map(|c| c.to_ascii_uppercase());
    let amount = match (amount_v["value"].as_str(), &currency) {
        (Some(val), Some(c)) => from_value(val, c),
        _ => None,
    };
    let (session, payment) = if checkout {
        (s(&r["id"]), None)
    } else if kind == EventKind::Refunded {
        // A refund's own id is not the payment: the "up" link is the
        // capture it gives back.
        let up = r["links"].as_array().and_then(|ls| {
            ls.iter()
                .find(|l| l["rel"].as_str() == Some("up"))
                .and_then(|l| l["href"].as_str())
                .and_then(|h| h.trim_end_matches('/').rsplit('/').next())
                .map(str::to_string)
        });
        (None, up)
    } else {
        (
            s(&r["supplementary_data"]["related_ids"]["order_id"]),
            s(&r["id"]),
        )
    };
    let donation = custom
        .as_deref()
        .is_some_and(|c| c == DONATION_CUSTOM_ID || c.starts_with("don_"))
        .then(|| {
            let p = &r["payer"];
            let name = [s(&p["name"]["given_name"]), s(&p["name"]["surname"])]
                .into_iter()
                .flatten()
                .collect::<Vec<_>>()
                .join(" ");
            Giver {
                name: Some(name),
                email: s(&p["email_address"]),
                employer: None,
                occupation: None,
            }
            .cleaned()
        });
    Ok(Some(Event {
        id,
        kind,
        provider_type: ty,
        order: custom.filter(|c| c != DONATION_CUSTOM_ID),
        session,
        payment,
        amount,
        currency,
        donation,
        subscription: None,
        period_end: None,
    }))
}

/// PayPal's subscription events (`BILLING.SUBSCRIPTION.*`, and a
/// subscription's payment, `PAYMENT.SALE.COMPLETED` with a
/// `billing_agreement_id`). `None`: not a subscription's event;
/// `Some(None)`: one the engine does not act on.
fn subscription_event(id: &str, ty: &str, r: &Json) -> Option<Option<Event>> {
    let ev = |kind, sub: Option<String>, custom: Option<String>, amount, currency, end| Event {
        id: id.to_string(),
        kind,
        provider_type: ty.to_string(),
        order: custom,
        session: None,
        payment: None,
        amount,
        currency,
        donation: None,
        subscription: sub,
        period_end: end,
    };
    if ty == "PAYMENT.SALE.COMPLETED" {
        let sub = s(&r["billing_agreement_id"])?;
        let currency = s(&r["amount"]["currency"]).map(|c| c.to_ascii_uppercase());
        let amount = match (r["amount"]["total"].as_str(), &currency) {
            (Some(t), Some(c)) => from_value(t, c),
            _ => None,
        };
        return Some(Some(Event {
            payment: s(&r["id"]),
            ..ev(
                EventKind::Paid,
                Some(sub),
                s(&r["custom"]),
                amount,
                currency,
                None,
            )
        }));
    }
    let rest = ty.strip_prefix("BILLING.SUBSCRIPTION.")?;
    let kind = match rest {
        "ACTIVATED" | "RE-ACTIVATED" => EventKind::Resumed,
        "SUSPENDED" => EventKind::Paused,
        "CANCELLED" | "EXPIRED" => EventKind::Cancelled,
        "PAYMENT.FAILED" => EventKind::Failed,
        _ => return Some(None),
    };
    let end = s(&r["billing_info"]["next_billing_time"])
        .and_then(|t| chrono::DateTime::parse_from_rfc3339(&t).ok())
        .map(|t| t.timestamp());
    Some(Some(ev(
        kind,
        s(&r["id"]),
        s(&r["custom_id"]),
        None,
        None,
        end,
    )))
}

/// A PayPal-shaped subscription webhook body (the fake provider's PayPal
/// mode and the tests).
pub fn shaped_subscription_event(
    id: &str,
    event_type: &str,
    sub: &str,
    custom: &str,
    amount: i64,
    currency: &str,
    period_end: i64,
) -> Json {
    let resource = if event_type == "PAYMENT.SALE.COMPLETED" {
        json!({
            "id": format!("SALE{}", &sub[sub.len().saturating_sub(12)..]),
            "state": "completed",
            "billing_agreement_id": sub,
            "custom": custom,
            "amount": { "currency": currency, "total": to_value(amount, currency) },
        })
    } else {
        json!({
            "id": sub,
            "custom_id": custom,
            "status": event_type.rsplit('.').next(),
            "billing_info": {
                "next_billing_time": chrono::DateTime::from_timestamp(period_end, 0)
                    .filter(|_| period_end > 0)
                    .map(|t| t.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)),
            },
        })
    };
    json!({
        "id": id,
        "event_version": "1.0",
        "resource_type": if event_type.starts_with("PAYMENT.") { "sale" } else { "subscription" },
        "event_type": event_type,
        "resource": resource,
    })
}

/// A PayPal-shaped webhook body (the fake provider's PayPal mode and the
/// tests). `order`: the engine's public id (`custom_id`); none for a
/// donate button's payment.
#[allow(clippy::too_many_arguments)]
pub fn shaped_event(
    id: &str,
    event_type: &str,
    session: &str,
    payment: &str,
    order: Option<&str>,
    amount: i64,
    currency: &str,
    giver: Option<&Giver>,
) -> Json {
    let custom = order.unwrap_or(DONATION_CUSTOM_ID);
    let money = json!({ "currency_code": currency, "value": to_value(amount, currency) });
    let payer = giver.map(|g| {
        json!({
            "name": { "given_name": g.name },
            "email_address": g.email,
        })
    });
    let resource = if event_type.starts_with("CHECKOUT.") {
        json!({
            "id": session,
            "intent": "CAPTURE",
            "purchase_units": [{ "reference_id": custom, "custom_id": custom, "amount": money }],
        })
    } else if event_type == "PAYMENT.CAPTURE.REFUNDED" {
        json!({
            "id": format!("RF{}", &payment[payment.len().saturating_sub(12)..]),
            "status": "COMPLETED",
            "custom_id": custom,
            "amount": money,
            "links": [{ "rel": "up", "method": "GET",
                        "href": format!("https://{LIVE_HOST}/v2/payments/captures/{payment}") }],
        })
    } else {
        json!({
            "id": payment,
            "status": "COMPLETED",
            "custom_id": custom,
            "amount": money,
            "payer": payer,
            "supplementary_data": { "related_ids": { "order_id": session } },
        })
    };
    json!({
        "id": id,
        "event_version": "1.0",
        "create_time": chrono::DateTime::from_timestamp(crate::now(), 0)
            .map(|t| t.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)),
        "resource_type": if event_type.starts_with("CHECKOUT.") { "checkout-order" } else { "capture" },
        "event_type": event_type,
        "resource": resource,
    })
}

impl Provider for Paypal {
    fn name(&self) -> &'static str {
        "paypal"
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
        Box::pin(self.verify_webhook(headers, body, now, tolerance))
    }

    fn capture<'a>(&'a self, session: &'a str) -> BoxFuture<'a, Result<(), ProviderError>> {
        Box::pin(self.capture_order(session))
    }

    fn refund<'a>(
        &'a self,
        req: &'a RefundRequest,
    ) -> BoxFuture<'a, Result<RefundOutcome, ProviderError>> {
        Box::pin(self.refund_capture(req))
    }

    fn create_subscription<'a>(
        &'a self,
        req: &'a SubscriptionRequest,
    ) -> BoxFuture<'a, Result<CheckoutSession, ProviderError>> {
        Box::pin(self.create_sub(req))
    }

    fn manage_subscription<'a>(
        &'a self,
        subscription: &'a str,
        action: SubAction,
        idempotency_key: &'a str,
    ) -> BoxFuture<'a, Result<(), ProviderError>> {
        Box::pin(self.manage_sub(subscription, action, idempotency_key))
    }
}

#[cfg(test)]
#[path = "paypal_mock_tests.rs"]
mod mock_tests;
