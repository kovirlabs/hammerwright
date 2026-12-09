//! The provider interface: create a hosted checkout, and turn a webhook
//! delivery into a normalised [`Event`] after checking its signature.
//!
//! Implementations: [`crate::stripe::Stripe`] (Checkout Sessions over
//! HTTPS), [`crate::paypal::Paypal`] (Orders v2: checkout, capture,
//! refund; webhooks verified by PayPal's own verification call) and
//! [`crate::fake::Fake`] (an in-process stand-in for tests and examples). Adding a provider means implementing [`Provider`]; the
//! webhook endpoint, replay protection, the job and the order state
//! machine are shared.

use std::future::Future;
use std::pin::Pin;

use axum::http::HeaderMap;
use serde::{Deserialize, Serialize};

use crate::signature::SignatureError;

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// One line of a checkout, priced by the engine (never by the client).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CheckoutLine {
    pub name: String,
    /// Price of one, in minor units.
    pub unit_amount: i64,
    pub quantity: i64,
}

/// What the engine asks a provider for.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CheckoutRequest {
    /// The order's public id (`ord_...`): the provider sends it back in its
    /// events (Stripe: `client_reference_id`).
    pub order: String,
    pub currency: String,
    pub lines: Vec<CheckoutLine>,
    /// The order total in minor units (the sum of the lines).
    pub total: i64,
    pub success_url: String,
    pub cancel_url: String,
    /// Sent to the provider so a retried request makes no second session.
    pub idempotency_key: String,
    pub customer_email: Option<String>,
}

/// A hosted checkout the visitor is sent to.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CheckoutSession {
    pub id: String,
    pub url: String,
}

/// What happened, in the engine's terms.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventKind {
    /// A delayed payment method (a bank debit) was submitted and is
    /// waiting to settle.
    Processing,
    /// The money was taken.
    Paid,
    /// The payment was declined or failed.
    Failed,
    /// The checkout timed out unpaid.
    Expired,
    /// The buyer gave up.
    Cancelled,
    /// The whole payment was given back.
    Refunded,
    /// A bank debit came back unpaid after it was submitted or settled.
    Returned,
    /// A subscription's collection was paused.
    Paused,
    /// A subscription started or was resumed (active again).
    Resumed,
}

impl EventKind {
    pub fn as_str(self) -> &'static str {
        match self {
            EventKind::Processing => "processing",
            EventKind::Paid => "paid",
            EventKind::Failed => "failed",
            EventKind::Expired => "expired",
            EventKind::Cancelled => "cancelled",
            EventKind::Refunded => "refunded",
            EventKind::Returned => "returned",
            EventKind::Paused => "paused",
            EventKind::Resumed => "resumed",
        }
    }

    pub fn parse(s: &str) -> Option<EventKind> {
        Some(match s {
            "processing" => EventKind::Processing,
            "paid" => EventKind::Paid,
            "failed" => EventKind::Failed,
            "expired" => EventKind::Expired,
            "cancelled" => EventKind::Cancelled,
            "refunded" => EventKind::Refunded,
            "returned" => EventKind::Returned,
            "paused" => EventKind::Paused,
            "resumed" => EventKind::Resumed,
            _ => return None,
        })
    }
}

/// A verified provider event, normalised.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Event {
    /// The provider's own event id (unique per provider): replays are
    /// recognised by it.
    pub id: String,
    pub kind: EventKind,
    /// The provider's raw event type (`checkout.session.completed`).
    pub provider_type: String,
    /// The order's public id, when the event carries it.
    pub order: Option<String>,
    /// The checkout session id.
    pub session: Option<String>,
    /// The provider's payment id (Stripe: the PaymentIntent), which refund
    /// events refer to.
    pub payment: Option<String>,
    /// Amount the event is about, in minor units.
    pub amount: Option<i64>,
    /// Upper-case ISO code.
    pub currency: Option<String>,
    /// Set when the payment is a donation (a giver's own amount, possibly
    /// with no order made first): what the provider knows of the giver.
    pub donation: Option<Giver>,
    /// The provider's subscription id when the event is about one (a
    /// renewal, a failed renewal, a pause, a resume, a cancellation). With
    /// it, `order` is the engine's subscription id (`sub_...`) when the
    /// provider sends it back.
    pub subscription: Option<String>,
    /// When the paid period ends (seconds since 1970), for renewals.
    pub period_end: Option<i64>,
}

/// A recurring plan's interval.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Interval {
    Month,
    Year,
}

impl Interval {
    pub fn as_str(self) -> &'static str {
        match self {
            Interval::Month => "month",
            Interval::Year => "year",
        }
    }
}

/// A hosted checkout that starts a subscription.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SubscriptionRequest {
    /// The engine's subscription id (`sub_...`), sent back in events.
    pub subscription: String,
    /// What the plan is called on the provider's page.
    pub label: String,
    /// Each period's price, in minor units.
    pub amount: i64,
    pub currency: String,
    pub interval: Interval,
    /// The plan made at the provider beforehand, for providers that need
    /// one (PayPal's `P-...`).
    pub provider_plan: Option<String>,
    pub success_url: String,
    pub cancel_url: String,
    pub idempotency_key: String,
    pub customer_email: Option<String>,
}

/// What a member (or an organisation's owner or admin) does to a running
/// subscription. The record moves when the provider's webhook arrives.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum SubAction {
    Pause,
    Resume,
    Cancel,
}

impl SubAction {
    pub fn as_str(self) -> &'static str {
        match self {
            SubAction::Pause => "pause",
            SubAction::Resume => "resume",
            SubAction::Cancel => "cancel",
        }
    }

    pub fn parse(s: &str) -> Option<SubAction> {
        Some(match s {
            "pause" => SubAction::Pause,
            "resume" => SubAction::Resume,
            "cancel" => SubAction::Cancel,
            _ => return None,
        })
    }
}

/// A giver, as far as the provider or the donation form knows. Employer
/// and occupation are the optional compliance fields some jurisdictions
/// ask of political or charitable donations.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Giver {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub employer: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub occupation: Option<String>,
}

impl Giver {
    /// Trim each field, drop empty ones and cap lengths (200 characters;
    /// 254 for the address), so a giver record always fits the schema.
    pub fn cleaned(self) -> Giver {
        fn c(v: Option<String>, max: usize) -> Option<String> {
            v.map(|s| s.trim().chars().take(max).collect::<String>())
                .filter(|s| !s.is_empty())
        }
        Giver {
            name: c(self.name, 200),
            email: c(self.email, 254),
            employer: c(self.employer, 200),
            occupation: c(self.occupation, 200),
        }
    }
}

/// An admin's refund, sent to the provider. Full refunds only (the order
/// state machine moves on full refunds; see [`crate::orders::decide`]).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RefundRequest {
    /// The provider's payment id (Stripe: PaymentIntent; PayPal: capture).
    pub payment: String,
    pub amount: i64,
    pub currency: String,
    /// Sent to the provider so a retried refund refunds once.
    pub idempotency_key: String,
}

/// What the provider said about a refund. The record itself moves when
/// the provider's refund webhook arrives, like every other change.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RefundOutcome {
    /// The provider's refund id.
    pub id: String,
    /// The provider's word for it (`succeeded`, `COMPLETED`, `pending`).
    pub status: String,
}

/// Why a webhook delivery was refused (answered with 400; nothing stored).
#[derive(Debug, thiserror::Error)]
pub enum WebhookError {
    #[error("bad signature: {0}")]
    Signature(#[from] SignatureError),
    #[error("unreadable event: {0}")]
    Payload(String),
    /// The provider says the delivery is not genuine (PayPal's
    /// verification answered `FAILURE`).
    #[error("the provider did not confirm the delivery: {0}")]
    Rejected(String),
    /// The provider could not be reached to verify or act on the delivery
    /// (PayPal checks signatures by a call back to PayPal). Fails closed:
    /// nothing is stored, the answer is 503 and the provider delivers
    /// again later.
    #[error("the delivery could not be verified now: {0}")]
    Unavailable(String),
}

/// Why creating a checkout failed.
#[derive(Debug, thiserror::Error)]
pub enum ProviderError {
    #[error("the payment provider could not be reached: {0}")]
    Unreachable(String),
    #[error("the payment provider refused the checkout ({status}): {message}")]
    Refused { status: u16, message: String },
    #[error("the payment provider's answer was not understood: {0}")]
    Unexpected(String),
}

/// A payment provider.
pub trait Provider: Send + Sync {
    /// `stripe`, `fake`: the last part of the webhook URL
    /// (`/_engine/payments/webhook/<name>/`).
    fn name(&self) -> &'static str;

    /// For reaching a concrete provider (the fake one's test pages).
    fn as_any(&self) -> &dyn std::any::Any;

    /// Create a hosted checkout for an order.
    fn create_checkout<'a>(
        &'a self,
        req: &'a CheckoutRequest,
    ) -> BoxFuture<'a, Result<CheckoutSession, ProviderError>>;

    /// Verify a webhook delivery (signature over the raw body, timestamp
    /// within `tolerance` seconds of `now`) and parse it. `Ok(None)`: a
    /// genuine event of a type the engine does not act on.
    fn parse_webhook<'a>(
        &'a self,
        headers: &'a HeaderMap,
        body: &'a [u8],
        now: i64,
        tolerance: i64,
    ) -> BoxFuture<'a, Result<Option<Event>, WebhookError>>;

    /// Take the money of an approved checkout (`session`), for providers
    /// that authorise first and capture on request (PayPal). Idempotent.
    /// Providers that capture by themselves (Stripe, fake) do nothing.
    fn capture<'a>(&'a self, session: &'a str) -> BoxFuture<'a, Result<(), ProviderError>> {
        let _ = session;
        Box::pin(async { Ok(()) })
    }

    /// Give a payment back in full.
    fn refund<'a>(
        &'a self,
        req: &'a RefundRequest,
    ) -> BoxFuture<'a, Result<RefundOutcome, ProviderError>>;

    /// Create a hosted checkout that starts a subscription. The returned
    /// session id is what the provider's events carry until the
    /// subscription has its own id.
    fn create_subscription<'a>(
        &'a self,
        req: &'a SubscriptionRequest,
    ) -> BoxFuture<'a, Result<CheckoutSession, ProviderError>>;

    /// Pause, resume or cancel a running subscription (`subscription`: the
    /// provider's id). Idempotent at the provider.
    fn manage_subscription<'a>(
        &'a self,
        subscription: &'a str,
        action: SubAction,
        idempotency_key: &'a str,
    ) -> BoxFuture<'a, Result<(), ProviderError>>;
}

/// Check an address a provider's secret goes to: `https` to one of
/// `hosts` (default port, no user name or password, no path, query or
/// fragment). With `allow_loopback_http` (this crate's tests only), plain
/// `http` to a loopback address is accepted too.
pub fn check_origin(
    base: &str,
    hosts: &[&str],
    allow_loopback_http: bool,
    what: &str,
) -> anyhow::Result<reqwest::Url> {
    let u = reqwest::Url::parse(base)
        .map_err(|e| anyhow::anyhow!("the {what} API address is not a URL ({e})"))?;
    if !u.username().is_empty() || u.password().is_some() {
        anyhow::bail!("the {what} API address must not carry a user name or password");
    }
    if u.query().is_some() || u.fragment().is_some() || !matches!(u.path(), "" | "/") {
        anyhow::bail!("the {what} API address must be a bare origin");
    }
    let real = u.scheme() == "https"
        && u.host_str().is_some_and(|h| hosts.contains(&h))
        && u.port().is_none();
    let mock = allow_loopback_http && u.scheme() == "http" && is_loopback(&u);
    if !(real || mock) {
        anyhow::bail!(
            "the {what} keys are only sent over https to {} (refused: {}://{})",
            hosts.join(" or "),
            u.scheme(),
            u.host_str().unwrap_or("?")
        );
    }
    Ok(u)
}

/// Whether a URL's host is a loopback address (`localhost`, 127.0.0.0/8,
/// `::1`).
pub fn is_loopback(u: &reqwest::Url) -> bool {
    use std::net::IpAddr;
    match u.host_str() {
        Some(h) if h.eq_ignore_ascii_case("localhost") => true,
        Some(h) => h
            .trim_start_matches('[')
            .trim_end_matches(']')
            .parse::<IpAddr>()
            .is_ok_and(|a| a.is_loopback()),
        None => false,
    }
}

/// Whether a checkout URL from a provider may be shown to the buyer:
/// https with a host, or http on loopback when tests allow it.
pub fn acceptable_redirect(url: &str, allow_loopback_http: bool) -> bool {
    match reqwest::Url::parse(url) {
        Ok(u) => {
            u.username().is_empty()
                && u.password().is_none()
                && u.host_str().is_some()
                && (u.scheme() == "https"
                    || (allow_loopback_http && u.scheme() == "http" && is_loopback(&u)))
        }
        Err(_) => false,
    }
}

/// An HTTP client for a provider's API: never follows redirects (the
/// client carries a key, which must not be sent on to another host).
pub fn api_client() -> anyhow::Result<reqwest::Client> {
    Ok(reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(20))
        .connect_timeout(std::time::Duration::from_secs(10))
        .redirect(reqwest::redirect::Policy::none())
        .user_agent(concat!("hammerwright/", env!("CARGO_PKG_VERSION")))
        .build()?)
}
