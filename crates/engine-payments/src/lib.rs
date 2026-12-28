//! Hammerwright's `payments` feature: checkout through a pluggable provider,
//! signed webhooks, orders with a state machine, a server-side cart, and
//! the Commerce components.
//!
//! **PostgreSQL only.** The spec gives `payments` the dependencies `auth`
//! and `jobs`; `jobs` needs Postgres, so payments does too.
//!
//! How a purchase goes:
//!
//! 1. A signed-in visitor adds products to their cart
//!    (`POST /_engine/shop/cart/`). The cart stores product ids and
//!    quantities only.
//! 2. Checkout (`POST /_engine/shop/checkout/`) prices the cart again from
//!    the catalogue ([`catalogue`]), stores a `pending` order with its
//!    lines, asks the provider for a hosted checkout and sends the visitor
//!    there. The form carries an idempotency key, so posting it twice
//!    makes one order; the provider gets a key too.
//! 3. The provider calls `POST /_engine/payments/webhook/<provider>/`. The
//!    signature is checked over the raw body with a timestamp tolerance;
//!    forged or stale deliveries get 400 and change nothing. The event is
//!    stored under its provider event id (a replay is a 200 no-op) and a
//!    `payments.apply` job is queued in the same transaction.
//! 4. The job applies the event to the order ([`orders::decide`]): amount
//!    and currency must match the order, illegal moves are refused and
//!    logged, every change is version-checked.
//!
//! Providers: [`stripe::Stripe`], [`paypal::Paypal`] and [`fake::Fake`]
//! (in-process, for tests and examples; refused unless
//! `ENGINE_PAYMENTS_FAKE=1`).
//!
//! Donations ([`donations`]) are a second record type beside orders: the
//! giver picks the amount, and a donation may arrive by webhook with no
//! record made first (a donate button). Administrators refund orders and
//! donations through the provider ([`Payments::refund`]).

pub mod catalogue;
pub mod donations;
pub mod fake;
pub mod money;
pub mod orders;
pub mod paypal;
pub mod provider;
/// Webhook signatures (Stripe's scheme), shared with the outbound
/// webhooks that sign the same way.
pub use engine_webhooks::signature;
pub mod site;
pub mod sql;
pub mod stripe;
pub mod subscriptions;
pub mod web;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use axum::http::HeaderMap;
use engine_db::{Db, Migration};
use serde::Deserialize;

pub use catalogue::{Catalogue, FileCatalogue, Product};
pub use orders::{Cart, Order, OrderStore};
pub use provider::{Event, EventKind, Provider, WebhookError};

/// The job kind that applies a stored provider event.
pub const JOB_KIND: &str = "payments.apply";

/// Environment variable that allows the fake provider.
pub const FAKE_ENV: &str = "ENGINE_PAYMENTS_FAKE";

/// The `payments` feature's schema.
pub fn migrations() -> Vec<Migration> {
    let mut all = engine_db::refs::migrations();
    all.extend([
        Migration::new(
            "payments/0001_payments",
            include_str!("../migrations/postgres/0001_payments.sql"),
        )
        .revised("231ebc6fba611dd6c51c57d2776c46b46d40cb4439843afacf4c94fa3ae122ec"),
        Migration::new(
            "payments/0002_settlement",
            include_str!("../migrations/postgres/0002_settlement.sql"),
        ),
        Migration::new(
            "payments/0003_donations",
            include_str!("../migrations/postgres/0003_donations.sql"),
        )
        .revised("61960073054492684727dd5e5deacd5c4bcd686a0458bbb894a353aca7c44b0f"),
        Migration::new(
            "payments/0004_subscriptions",
            include_str!("../migrations/postgres/0004_subscriptions.sql"),
        )
        .revised("0c39fc7534f4d0ab513e8cac4c7347a853782662e4799bfe62ffc2d54b6f108d"),
        // Organisation-owned subscriptions under row-level security: only
        // with the `organisations` feature (it needs its tables and keys).
        #[cfg(feature = "organisations")]
        Migration::new(
            "payments/0005_subscription_rows",
            include_str!("../migrations/postgres/0005_subscription_rows.sql"),
        )
        .revised("bedbf4cf9ec92bba8c1a172fe5717ab2b12d394c141baeb4cfa4aaedbeb0e369"),
        Migration::new(
            "payments/0006_user_refs",
            include_str!("../migrations/postgres/0006_user_refs.sql"),
        ),
    ]);
    all
}

/// A plan in `[payments.plans.<id>]`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlanConfig {
    /// What the plan is called (on the account page and the provider's).
    pub label: String,
    /// Each period's price, in minor units of the shop's currency.
    pub amount: i64,
    pub interval: provider::Interval,
    /// PayPal only: the plan made in PayPal beforehand (`P-...`).
    #[serde(default)]
    pub paypal_plan: Option<String>,
    /// Who may hold it: `person`, `organisation` or `both` (default).
    #[serde(default)]
    pub for_whom: PlanHolders,
}

/// Who may hold a plan.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PlanHolders {
    Person,
    Organisation,
    #[default]
    Both,
}

/// Which provider's event bodies the fake sends (`[payments] fake_shape`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FakeShape {
    #[default]
    Native,
    Stripe,
    Paypal,
}

/// Which provider takes the money.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProviderKind {
    Stripe,
    Paypal,
    Fake,
}

fn d_tolerance() -> i64 {
    300
}
fn d_success() -> String {
    "/shop/orders/".into()
}
fn d_cancel() -> String {
    "/shop/cart/".into()
}

/// `[payments]` in `site.toml`. No keys here: Stripe's and PayPal's come
/// from the environment.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PaymentsConfig {
    pub provider: ProviderKind,
    /// The shop's currency (ISO 4217, e.g. `GBP`). One per shop.
    pub currency: String,
    /// Products from this content type (needs the `content` feature).
    #[serde(default)]
    pub product_type: Option<String>,
    /// Products from this TOML file when there is no `product_type`
    /// (default `products.toml`).
    #[serde(default)]
    pub products_file: Option<PathBuf>,
    /// Where the provider sends buyers after paying (`?order=<id>` is
    /// added).
    #[serde(default = "d_success")]
    pub success_path: String,
    /// Where buyers who give up land.
    #[serde(default = "d_cancel")]
    pub cancel_path: String,
    /// How far a webhook's signed timestamp may be from now, in seconds.
    #[serde(default = "d_tolerance")]
    pub webhook_tolerance_seconds: i64,
    /// PayPal only: use PayPal's sandbox (`api-m.sandbox.paypal.com`) with
    /// sandbox keys. Off: live.
    #[serde(default)]
    pub paypal_sandbox: bool,
    /// Fake provider only: send Stripe- or PayPal-shaped event bodies, so
    /// that provider's event mapping runs end to end without it.
    #[serde(default)]
    pub fake_shape: FakeShape,
    /// Subscription plans, by id (`[payments.plans.member]`).
    #[serde(default)]
    pub plans: std::collections::BTreeMap<String, PlanConfig>,
}

impl PaymentsConfig {
    pub fn from_site(section: Option<&toml::Table>) -> Result<Option<Self>> {
        let Some(t) = section else {
            return Ok(None);
        };
        let cfg: PaymentsConfig = t
            .clone()
            .try_into()
            .map_err(|e| anyhow::anyhow!("[payments]: {e}"))?;
        if !money::valid_currency(&cfg.currency) {
            bail!(
                "[payments] currency `{}` must be an ISO 4217 code such as GBP",
                cfg.currency
            );
        }
        for (k, p) in [
            ("success_path", &cfg.success_path),
            ("cancel_path", &cfg.cancel_path),
        ] {
            if engine_core::web::safe_path(Some(p)).is_none() || p.contains('?') {
                bail!("[payments] {k} must be a path on this site, like /shop/");
            }
        }
        if !(30..=3600).contains(&cfg.webhook_tolerance_seconds) {
            bail!("[payments] webhook_tolerance_seconds must be between 30 and 3600");
        }
        if cfg.paypal_sandbox && cfg.provider != ProviderKind::Paypal {
            bail!("[payments] paypal_sandbox is only for provider = \"paypal\"");
        }
        if cfg.product_type.is_some() && cfg.products_file.is_some() {
            bail!("[payments] has both product_type and products_file; choose one");
        }
        if let Some(f) = &cfg.products_file
            && (f.is_absolute() || f.components().any(|c| c.as_os_str() == ".."))
        {
            bail!("[payments] products_file must be a file inside the site");
        }
        Ok(Some(cfg))
    }

    /// The products file, when products come from a file.
    pub fn products_file(&self) -> Option<PathBuf> {
        match &self.product_type {
            Some(_) => None,
            None => Some(
                self.products_file
                    .clone()
                    .unwrap_or_else(|| "products.toml".into()),
            ),
        }
    }
}

/// Build the configured provider. The fake one only with
/// `ENGINE_PAYMENTS_FAKE=1`, so a `site.toml` that names it cannot go live
/// by accident; Stripe only with its keys in the environment. PayPal
/// without its keys starts degraded: the shop's pages work, checkout and
/// webhooks are refused until the keys are set (a warning says so).
pub fn provider(cfg: &PaymentsConfig) -> Result<Arc<dyn Provider>> {
    match cfg.provider {
        ProviderKind::Paypal => {
            let keys = paypal::PaypalConfig::from_env();
            if keys.is_none() {
                eprintln!(
                    "payments: PayPal starts degraded: set {}, {} and {} in the environment \
                     to take payments (keys are never read from site.toml)",
                    paypal::CLIENT_ID_ENV,
                    paypal::CLIENT_SECRET_ENV,
                    paypal::WEBHOOK_ID_ENV
                );
            }
            Ok(Arc::new(paypal::Paypal::new(keys, cfg.paypal_sandbox)?))
        }
        ProviderKind::Stripe => Ok(Arc::new(stripe::Stripe::new(
            stripe::StripeConfig::from_env()?,
        )?)),
        ProviderKind::Fake => {
            if std::env::var(FAKE_ENV).ok().as_deref() != Some("1") {
                bail!(
                    "[payments] provider = \"fake\" takes no money and accepts every payment; it \
                     only runs when {FAKE_ENV}=1 is set in the environment (for tests and local \
                     development). Use provider = \"stripe\" for a live shop."
                );
            }
            let shape = match cfg.fake_shape {
                FakeShape::Native => fake::Shape::Native,
                FakeShape::Stripe => fake::Shape::Stripe,
                FakeShape::Paypal => fake::Shape::Paypal,
            };
            Ok(Arc::new(fake::Fake::from_env().with_shape(shape)))
        }
    }
}

/// The shop of one site. Cheap to clone.
#[derive(Clone)]
pub struct Payments {
    inner: Arc<Inner>,
}

struct Inner {
    store: OrderStore,
    provider: Arc<dyn Provider>,
    catalogue: Arc<dyn Catalogue>,
    config: PaymentsConfig,
    public_url: String,
}

/// The running shop, shared with the admin once the payments compartment
/// has started (it may start late: see `engine-cli`'s compartments).
pub type Slot = Arc<std::sync::OnceLock<Payments>>;

/// What became of a webhook delivery.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Received {
    /// Stored and queued.
    New,
    /// Seen before: nothing done.
    Duplicate,
    /// Genuine, but of a type the engine does not act on.
    Ignored,
}

/// Seconds since 1970.
pub fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

impl Payments {
    pub fn new(
        db: Db,
        provider: Arc<dyn Provider>,
        catalogue: Arc<dyn Catalogue>,
        config: PaymentsConfig,
        public_url: &str,
    ) -> Result<Self> {
        Ok(Payments {
            inner: Arc::new(Inner {
                store: OrderStore::new(db),
                provider,
                catalogue,
                config,
                public_url: public_url.trim_end_matches('/').to_string(),
            }),
        })
    }

    pub fn store(&self) -> &OrderStore {
        &self.inner.store
    }

    /// Donations (same database and events as orders).
    pub fn donations(&self) -> donations::DonationStore {
        donations::DonationStore::new(self.inner.store.db().clone())
    }

    /// Subscriptions (same database and events as orders).
    pub fn subscriptions(&self) -> subscriptions::SubscriptionStore {
        subscriptions::SubscriptionStore::new(self.inner.store.db().clone())
    }

    pub fn provider(&self) -> &dyn Provider {
        self.inner.provider.as_ref()
    }

    pub fn catalogue(&self) -> &dyn Catalogue {
        self.inner.catalogue.as_ref()
    }

    pub fn config(&self) -> &PaymentsConfig {
        &self.inner.config
    }

    pub fn public_url(&self) -> &str {
        &self.inner.public_url
    }

    /// The fake provider, when it is the one in use.
    pub fn fake(&self) -> Option<&fake::Fake> {
        self.provider().as_any().downcast_ref::<fake::Fake>()
    }

    /// The visitor's priced cart.
    pub async fn cart(&self, user: i64) -> Result<Cart> {
        let lines = self.store().cart_lines(user).await?;
        orders::price_cart(&lines, self.catalogue(), &self.config().currency).await
    }

    /// Handle one webhook delivery: verify, store, queue. Used by the HTTP
    /// endpoint and by the fake provider's deliveries alike.
    pub async fn receive(
        &self,
        headers: &HeaderMap,
        body: &[u8],
    ) -> Result<Received, ReceiveError> {
        let ev = self
            .provider()
            .parse_webhook(
                headers,
                body,
                now(),
                self.config().webhook_tolerance_seconds,
            )
            .await
            .map_err(|e| match e {
                WebhookError::Unavailable(_) => ReceiveError::Unavailable(e),
                e => ReceiveError::Refused(e),
            })?;
        let Some(ev) = ev else {
            return Ok(Received::Ignored);
        };
        let payload: serde_json::Value = serde_json::from_slice(body)
            .map_err(|e| ReceiveError::Refused(WebhookError::Payload(e.to_string())))?;
        match self
            .store()
            .record_event(self.provider().name(), &ev, &payload)
            .await
            .map_err(ReceiveError::Internal)?
        {
            orders::Recorded::New(_) => Ok(Received::New),
            orders::Recorded::Duplicate => Ok(Received::Duplicate),
        }
    }
}

/// What an administrator refunds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefundTarget {
    Order(i64),
    Donation(i64),
}

impl Payments {
    /// Refund a paid order or donation in full through the provider. The
    /// caller has checked the administrator's fresh credential (D020) and
    /// writes the audit entry. The record moves to `refunded` when the
    /// provider's refund webhook arrives; the request is noted on the
    /// record now. Repeating it sends the same idempotency key, so the
    /// provider refunds once.
    pub async fn refund(&self, target: RefundTarget) -> Result<provider::RefundOutcome> {
        let (public_id, status, payment, amount, currency, provider_name) = match target {
            RefundTarget::Order(id) => {
                let o = self.store().order(id).await?.context("no such order")?;
                (
                    o.public_id,
                    o.status,
                    o.provider_payment,
                    o.total,
                    o.currency,
                    o.provider,
                )
            }
            RefundTarget::Donation(id) => {
                let d = self
                    .donations()
                    .donation(id)
                    .await?
                    .context("no such donation")?;
                (
                    d.public_id,
                    d.status,
                    d.provider_payment,
                    d.amount,
                    d.currency,
                    d.provider,
                )
            }
        };
        if status != "paid" {
            bail!("only a paid {public_id} can be refunded (it is {status})");
        }
        if provider_name != self.provider().name() {
            bail!("{public_id} was paid through {provider_name}, not the provider in use");
        }
        let payment = payment.context("the provider gave no payment id to refund")?;
        let out = self
            .provider()
            .refund(&provider::RefundRequest {
                payment,
                amount,
                currency,
                idempotency_key: format!("refund-{public_id}"),
            })
            .await?;
        let note = format!("refund {} asked of the provider ({})", out.id, out.status);
        match target {
            RefundTarget::Order(id) => self.store().note(id, &note).await?,
            RefundTarget::Donation(id) => self.donations().note(id, &note).await?,
        }
        self.deliver_fake_outbox().await;
        Ok(out)
    }

    /// The fake provider's queued deliveries (refunds), handed to the
    /// webhook handling like real ones.
    pub async fn deliver_fake_outbox(&self) {
        let Some(f) = self.fake() else { return };
        for d in f.take_outbox() {
            let mut h = HeaderMap::new();
            if let Ok(v) = axum::http::HeaderValue::from_str(&d.signature) {
                h.insert(fake::SIGNATURE_HEADER, v);
            }
            let status = match self.receive(&h, &d.body).await {
                Ok(_) => 200,
                Err(ReceiveError::Refused(_)) => 400,
                Err(_) => 503,
            };
            f.record(
                &d.session,
                fake::Delivery {
                    event: d.event,
                    signature: d.signature,
                    body: String::from_utf8_lossy(&d.body).into_owned(),
                    status,
                },
            );
        }
    }
}

impl Payments {
    /// Start (or return) a subscription to `plan` for `holder` and its
    /// hosted checkout. The caller has checked that `by` may manage
    /// `holder`'s subscriptions. `Ok(Err(url))`: no checkout is needed
    /// (the subscription is past `pending`); go to `url`.
    pub async fn subscribe(
        &self,
        holder: subscriptions::Holder,
        by: i64,
        email: Option<&str>,
        plan_id: &str,
        key: &str,
        back: &str,
    ) -> Result<(subscriptions::Subscription, Option<String>)> {
        let plan = self
            .config()
            .plans
            .get(plan_id)
            .with_context(|| format!("no plan {plan_id:?}"))?;
        let fits = matches!(
            (plan.for_whom, holder),
            (PlanHolders::Both, _)
                | (PlanHolders::Person, subscriptions::Holder::Person(_))
                | (
                    PlanHolders::Organisation,
                    subscriptions::Holder::Organisation(_)
                )
        );
        if !fits {
            bail!("plan {plan_id:?} is not offered to this kind of subscriber");
        }
        let store = self.subscriptions();
        let s = store
            .create_pending(&subscriptions::NewSubscription {
                holder,
                by,
                plan: plan_id,
                label: &plan.label,
                amount: plan.amount,
                currency: &self.config().currency,
                interval: plan.interval,
                provider: self.provider().name(),
                key,
            })
            .await?;
        if s.status != "pending" {
            return Ok((s, None));
        }
        if let Some(url) = &s.checkout_url {
            let url = url.clone();
            return Ok((s, Some(url)));
        }
        let req = provider::SubscriptionRequest {
            subscription: s.public_id.clone(),
            label: plan.label.clone(),
            amount: plan.amount,
            currency: self.config().currency.clone(),
            interval: plan.interval,
            provider_plan: plan.paypal_plan.clone(),
            success_url: format!("{}{back}?subscription={}", self.public_url(), s.public_id),
            cancel_url: format!("{}{back}?subscription={}", self.public_url(), s.public_id),
            idempotency_key: format!("subscribe-{}", s.public_id),
            customer_email: email.map(str::to_string),
        };
        match self.provider().create_subscription(&req).await {
            Ok(session) => {
                store.set_session(&s, &session.id, &session.url).await?;
                Ok((s, Some(session.url)))
            }
            Err(e) => {
                store.fail_unstarted(&s, &e.to_string()).await?;
                Err(e.into())
            }
        }
    }

    /// Pause, resume or cancel a subscription through the provider. The
    /// caller has checked who may. The state moves when the provider's
    /// webhook arrives; the request is noted on the record now.
    pub async fn manage_subscription(
        &self,
        s: &subscriptions::Subscription,
        action: provider::SubAction,
    ) -> Result<()> {
        if !s.allows(action) {
            bail!(
                "{} can't be {} now (it is {})",
                s.public_id,
                action.as_str(),
                s.status
            );
        }
        if s.provider != self.provider().name() {
            bail!(
                "{} is with {}, not the provider in use",
                s.public_id,
                s.provider
            );
        }
        let Some(theirs) = s.provider_subscription.as_deref() else {
            bail!("{} has no subscription at the provider yet", s.public_id);
        };
        let key = format!("{}-{}-{}", action.as_str(), s.public_id, s.renewals);
        self.provider()
            .manage_subscription(theirs, action, &key)
            .await?;
        self.subscriptions()
            .requested(
                s,
                action,
                &format!("{} asked of the provider", action.as_str()),
            )
            .await?;
        self.deliver_fake_outbox().await;
        Ok(())
    }
}

/// Why a delivery was not taken.
#[derive(Debug, thiserror::Error)]
pub enum ReceiveError {
    /// Forged, stale or unreadable: 400.
    #[error("{0}")]
    Refused(WebhookError),
    /// Could not be verified now (the provider is unreachable): 503,
    /// nothing stored.
    #[error("{0}")]
    Unavailable(WebhookError),
    /// Our side failed (database): 500, the provider retries.
    #[error("{0:#}")]
    Internal(anyhow::Error),
}

/// Register the job that applies provider events.
pub fn register_jobs(handlers: &mut engine_jobs::Handlers, db: Db) {
    let store = OrderStore::new(db);
    handlers.register(JOB_KIND, move |ctx| {
        let store = store.clone();
        async move {
            let id = ctx.payload["event"]
                .as_i64()
                .ok_or_else(|| anyhow::anyhow!("payments.apply without an event id"))?;
            let r = store.apply_event(id).await?;
            if r.status == "applied" {
                println!(
                    "payments: event {id} applied to order {}",
                    r.order.as_deref().unwrap_or("?")
                );
            }
            Ok(())
        }
    });
}

/// The products file of a site, resolved (for messages).
pub fn products_path(site: &Path, cfg: &PaymentsConfig) -> Option<PathBuf> {
    cfg.products_file().map(|f| site.join(f))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(s: &str) -> Result<Option<PaymentsConfig>> {
        let t: toml::Table = toml::from_str(s).unwrap();
        PaymentsConfig::from_site(Some(&t))
    }

    #[test]
    fn config() {
        let c = parse("provider = \"fake\"\ncurrency = \"GBP\"")
            .unwrap()
            .unwrap();
        assert_eq!(c.products_file(), Some(PathBuf::from("products.toml")));
        assert_eq!(c.success_path, "/shop/orders/");
        let c = parse("provider = \"stripe\"\ncurrency = \"JPY\"\nproduct_type = \"product\"")
            .unwrap()
            .unwrap();
        assert_eq!(c.products_file(), None);
        for bad in [
            "provider = \"pay-pal\"\ncurrency = \"GBP\"",
            "provider = \"stripe\"\ncurrency = \"GBP\"\npaypal_sandbox = true",
            "provider = \"fake\"\ncurrency = \"gbp\"",
            "provider = \"fake\"\ncurrency = \"GBP\"\nsecret_key = \"sk\"",
            "provider = \"fake\"\ncurrency = \"GBP\"\nsuccess_path = \"https://evil.test/\"",
            "provider = \"fake\"\ncurrency = \"GBP\"\nproducts_file = \"../x.toml\"",
            "provider = \"fake\"\ncurrency = \"GBP\"\nwebhook_tolerance_seconds = 99999",
        ] {
            assert!(parse(bad).is_err(), "{bad}");
        }
        assert!(PaymentsConfig::from_site(None).unwrap().is_none());
    }

    #[test]
    fn the_fake_provider_needs_its_variable() {
        let c = parse("provider = \"fake\"\ncurrency = \"GBP\"")
            .unwrap()
            .unwrap();
        // The test environment does not set ENGINE_PAYMENTS_FAKE.
        if std::env::var(FAKE_ENV).is_err() {
            let e = provider(&c).err().unwrap().to_string();
            assert!(e.contains(FAKE_ENV), "{e}");
        }
    }
}
