//! Subscriptions: a recurring plan paid through the provider, held by a
//! person or by an organisation.
//!
//! A subscription starts `pending` with a hosted checkout
//! ([`crate::Payments::subscribe`]); the provider's webhooks move it, through
//! the same event table, replay guard and job as orders:
//!
//! | event                        | from                         | to          |
//! |------------------------------|------------------------------|-------------|
//! | paid (first payment, renewal)| pending, active, past_due    | active      |
//! | failed (a renewal)           | active, paused               | past_due    |
//! | failed (the first payment)   | pending                      | failed      |
//! | paused                       | active, past_due             | paused      |
//! | resumed (started, resumed)   | pending, paused, past_due    | active      |
//! | cancelled                    | any but cancelled            | cancelled   |
//! | expired (checkout timed out) | pending                      | cancelled   |
//!
//! A cancelled subscription takes no more events (they are `ignored`). A
//! paid event whose amount or currency is not the plan's is `flagged` and
//! moves nothing.
//!
//! **Row-level security.** With the `organisations` feature the table is
//! organisation-owned (payments/0005): an organisation's subscriptions
//! show only in a transaction keyed to it, a person's only in one keyed
//! to the account. Every query here opens a keyed transaction
//! ([`Holder::scope`]); the job that applies an event first reads the key
//! through `engine_subscription_key` (the key only, never the row) and
//! re-keys its transaction.

use anyhow::{Result, bail};
use engine_db::{Db, Scope, Timestamp, Tx};
use serde::Serialize;

use crate::money;
use crate::orders::{Applied, EventRow};
use crate::provider::{EventKind, Interval, SubAction};
use crate::sql;

/// Subscription states.
pub const STATUSES: [&str; 6] = [
    "pending",
    "active",
    "past_due",
    "paused",
    "cancelled",
    "failed",
];

/// Who holds a subscription.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(tag = "kind", content = "id", rename_all = "lowercase")]
pub enum Holder {
    Person(i64),
    Organisation(i64),
}

impl Holder {
    /// The row-level security key of this holder's rows.
    pub fn scope(self) -> Scope {
        match self {
            Holder::Person(u) => Scope::user(u),
            Holder::Organisation(o) => Scope::org(o),
        }
    }
}

#[derive(sqlx::FromRow)]
struct SubRow {
    id: i64,
    public_id: String,
    subscriber: String,
    user_id: Option<i64>,
    org_id: Option<i64>,
    plan: String,
    label: String,
    status: String,
    currency: String,
    amount: i64,
    interval: String,
    provider: String,
    // Read by the queries (matching events), not by pages.
    #[allow(dead_code)]
    provider_session: Option<String>,
    provider_subscription: Option<String>,
    checkout_url: Option<String>,
    requested: Option<String>,
    current_period_end: Option<Timestamp>,
    renewals: i32,
    note: Option<String>,
    version: i32,
    created_at: Timestamp,
    cancelled_at: Option<Timestamp>,
}

/// A subscription, for pages and handlers.
#[derive(Debug, Clone, Serialize)]
pub struct Subscription {
    pub id: i64,
    pub public_id: String,
    pub holder: Holder,
    /// Who started it (for an organisation's: the owner or admin).
    pub user_id: Option<i64>,
    pub plan: String,
    pub label: String,
    pub status: String,
    pub currency: String,
    pub amount: i64,
    pub amount_display: String,
    pub interval: String,
    pub provider: String,
    pub provider_subscription: Option<String>,
    pub checkout_url: Option<String>,
    /// What was last asked of the provider and not yet confirmed.
    pub requested: Option<String>,
    pub current_period_end: Option<Timestamp>,
    pub renewals: i32,
    pub note: Option<String>,
    pub created_at: Timestamp,
    pub cancelled_at: Option<Timestamp>,
}

impl Subscription {
    /// Whether it can still be paused, resumed or cancelled.
    pub fn running(&self) -> bool {
        matches!(self.status.as_str(), "active" | "past_due" | "paused")
            && self.provider_subscription.is_some()
    }

    /// Whether `action` fits the current state.
    pub fn allows(&self, action: SubAction) -> bool {
        self.running()
            && match action {
                SubAction::Pause => self.status != "paused",
                SubAction::Resume => self.status == "paused",
                SubAction::Cancel => true,
            }
    }
}

impl From<SubRow> for Subscription {
    fn from(r: SubRow) -> Self {
        let holder = match (r.subscriber.as_str(), r.org_id) {
            ("organisation", Some(o)) => Holder::Organisation(o),
            _ => Holder::Person(r.user_id.unwrap_or(0)),
        };
        Subscription {
            amount_display: money::format(r.amount, &r.currency),
            id: r.id,
            public_id: r.public_id,
            holder,
            user_id: r.user_id,
            plan: r.plan,
            label: r.label,
            status: r.status,
            currency: r.currency,
            amount: r.amount,
            interval: r.interval,
            provider: r.provider,
            provider_subscription: r.provider_subscription,
            checkout_url: r.checkout_url,
            requested: r.requested,
            current_period_end: r.current_period_end,
            renewals: r.renewals,
            note: r.note,
            created_at: r.created_at,
            cancelled_at: r.cancelled_at,
        }
    }
}

/// A new subscription's public id.
pub fn new_public_id() -> String {
    let t = engine_core::web::secret::token();
    format!("sub_{}", &t[..24])
}

/// What a new subscription is.
#[derive(Debug, Clone)]
pub struct NewSubscription<'a> {
    pub holder: Holder,
    /// Who starts it.
    pub by: i64,
    pub plan: &'a str,
    pub label: &'a str,
    pub amount: i64,
    pub currency: &'a str,
    pub interval: Interval,
    pub provider: &'a str,
    /// The form's idempotency key: the same form posted again is the same
    /// subscription.
    pub key: &'a str,
}

/// Subscriptions in the database. Cheap to clone.
#[derive(Clone, Debug)]
pub struct SubscriptionStore {
    db: Db,
}

impl SubscriptionStore {
    pub fn new(db: Db) -> Self {
        SubscriptionStore { db }
    }

    async fn tx(&self, holder: Holder) -> Result<Tx> {
        Ok(self.db.begin_scoped(holder.scope()).await?)
    }

    /// Make a `pending` subscription, or return the one this key made.
    pub async fn create_pending(&self, n: &NewSubscription<'_>) -> Result<Subscription> {
        let (subscriber, org) = match n.holder {
            Holder::Person(u) => {
                if u != n.by {
                    bail!("a person's subscription is started by that person");
                }
                ("person", None)
            }
            Holder::Organisation(o) => ("organisation", Some(o)),
        };
        let mut tx = self.tx(n.holder).await?;
        sql::SUB_INSERT
            .bind(new_public_id())
            .bind(subscriber)
            .bind(n.by)
            .bind(org)
            .bind(n.plan)
            .bind(n.label)
            .bind(n.currency)
            .bind(n.amount)
            .bind(n.interval.as_str())
            .bind(n.provider)
            .bind(n.key)
            .scalar_opt::<i64>(&mut tx)
            .await?;
        let row: Option<SubRow> = sql::SUB_BY_KEY.bind(n.key).fetch_optional(&mut tx).await?;
        tx.commit().await?;
        let Some(row) = row else {
            bail!("this form's key belongs to another subscriber's subscription");
        };
        let s: Subscription = row.into();
        if s.holder != n.holder || s.plan != n.plan {
            bail!("this form's key belongs to another subscription");
        }
        Ok(s)
    }

    /// One of `holder`'s subscriptions by its public id (`None`: not
    /// theirs, or no such subscription).
    pub async fn get(&self, holder: Holder, public_id: &str) -> Result<Option<Subscription>> {
        let mut tx = self.tx(holder).await?;
        let row: Option<SubRow> = sql::SUB_BY_PUBLIC
            .bind(public_id)
            .fetch_optional(&mut tx)
            .await?;
        tx.commit().await?;
        Ok(row.map(Subscription::from).filter(|s| s.holder == holder))
    }

    /// `holder`'s subscriptions, newest first.
    pub async fn of(&self, holder: Holder, limit: i64) -> Result<Vec<Subscription>> {
        let mut tx = self.tx(holder).await?;
        let rows: Vec<SubRow> = match holder {
            Holder::Person(u) => sql::SUB_OF_PERSON.bind(u).bind(limit),
            Holder::Organisation(o) => sql::SUB_OF_ORG.bind(o).bind(limit),
        }
        .fetch_all(&mut tx)
        .await?;
        tx.commit().await?;
        Ok(rows.into_iter().map(Into::into).collect())
    }

    /// Note the provider's checkout session on a pending subscription.
    pub async fn set_session(&self, s: &Subscription, session: &str, url: &str) -> Result<()> {
        let mut tx = self.tx(s.holder).await?;
        sql::SUB_SET_SESSION
            .bind(s.id)
            .bind(session)
            .bind(url)
            .execute(&mut tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    /// The provider refused to start the checkout.
    pub async fn fail_unstarted(&self, s: &Subscription, why: &str) -> Result<()> {
        let mut tx = self.tx(s.holder).await?;
        sql::SUB_FAIL_UNSTARTED
            .bind(s.id)
            .bind(why)
            .execute(&mut tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Note what was asked of the provider (the state moves when its
    /// webhook arrives).
    pub async fn requested(&self, s: &Subscription, action: SubAction, note: &str) -> Result<()> {
        let mut tx = self.tx(s.holder).await?;
        sql::SUB_REQUEST
            .bind(s.id)
            .bind(action.as_str())
            .bind(note)
            .execute(&mut tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }
}

/// What an event does to a subscription in `status`: the new state,
/// whether it counts as a renewal, or why it moves nothing.
pub fn decide_sub(
    status: &str,
    amount: i64,
    currency: &str,
    kind: EventKind,
    ev_amount: Option<i64>,
    ev_currency: Option<&str>,
) -> Result<(&'static str, bool), String> {
    if status == "cancelled" {
        return Err("the subscription has ended".into());
    }
    let to = match (kind, status) {
        (EventKind::Paid, "pending" | "active" | "past_due" | "failed") => {
            if ev_amount.is_some_and(|a| a != amount)
                || ev_currency.is_some_and(|c| !c.eq_ignore_ascii_case(currency))
            {
                return Err(format!(
                    "paid {} {} but the plan is {amount} {currency}",
                    ev_amount.unwrap_or(0),
                    ev_currency.unwrap_or("?")
                ));
            }
            return Ok(("active", status != "pending" && status != "failed"));
        }
        (EventKind::Failed, "pending") => "failed",
        (EventKind::Failed, "active" | "paused" | "past_due") => "past_due",
        (EventKind::Paused, "active" | "past_due" | "paused") => "paused",
        (EventKind::Resumed, "pending" | "paused" | "past_due" | "active") => "active",
        (EventKind::Cancelled, _) => "cancelled",
        (EventKind::Expired, "pending") => "cancelled",
        _ => {
            return Err(format!(
                "a {} event does not apply to a {status} subscription",
                kind.as_str()
            ));
        }
    };
    Ok((to, false))
}

/// Apply an event to its subscription, inside the event's transaction.
/// `None`: not a subscription's event.
pub(crate) async fn apply(tx: &mut Tx, ev: &EventRow, kind: EventKind) -> Result<Option<Applied>> {
    let public = ev.order_ref.as_deref().filter(|r| r.starts_with("sub_"));
    if ev.subscription.is_none() && public.is_none() {
        return Ok(None);
    }
    // The key first (the row stays hidden from the request role until the
    // transaction is keyed to its holder).
    let key: Option<(Option<i64>, Option<i64>)> = sql::SUB_KEY
        .bind(&ev.provider)
        .bind(public)
        .bind(ev.subscription.as_deref())
        .bind(ev.session.as_deref())
        .fetch_optional(&mut *tx)
        .await?;
    let Some((org, user)) = key else {
        // A subscription event for nothing the engine made: keep it.
        let note = "no subscription matches this event";
        done(tx, ev.id, "unmatched", Some(note), None).await?;
        return Ok(Some(Applied {
            status: "unmatched",
            note: Some(note.into()),
            order: None,
        }));
    };
    match (org, user) {
        (Some(o), _) => tx.set_org(o).await?,
        (None, Some(u)) => tx.set_user(u).await?,
        (None, None) => {}
    }
    let row: Option<SubRow> = sql::SUB_FOR_EVENT
        .bind(&ev.provider)
        .bind(public)
        .bind(ev.subscription.as_deref())
        .bind(ev.session.as_deref())
        .fetch_optional(&mut *tx)
        .await?;
    let Some(s) = row else {
        bail!(
            "subscription for event {} is not visible after keying; trying again",
            ev.id
        );
    };
    if let (Some(mine), Some(theirs)) = (&s.provider_subscription, &ev.subscription)
        && mine != theirs
    {
        let note = "the event's subscription is not this one's";
        done(tx, ev.id, "refused", Some(note), Some(s.id)).await?;
        return Ok(Some(Applied {
            status: "refused",
            note: Some(note.into()),
            order: Some(s.public_id),
        }));
    }
    let (ev_status, note) = match decide_sub(
        &s.status,
        s.amount,
        &s.currency,
        kind,
        ev.amount,
        ev.currency.as_deref(),
    ) {
        Ok((to, renewal)) => {
            let confirms = matches!(
                (s.requested.as_deref(), to),
                (Some("pause"), "paused")
                    | (Some("resume"), "active")
                    | (Some("cancel"), "cancelled")
            );
            let n = sql::SUB_APPLY
                .bind(s.id)
                .bind(s.version)
                .bind(to)
                .bind(ev.subscription.as_deref())
                .bind(ev.period_end.map(|t| t.unix() as f64))
                .bind(i32::from(renewal))
                .bind(confirms)
                .bind(None::<String>)
                .execute(&mut *tx)
                .await?;
            if n != 1 {
                bail!(
                    "subscription {} changed while event {} was applied; trying again",
                    s.public_id,
                    ev.id
                );
            }
            ("applied", None)
        }
        Err(why) if kind == EventKind::Paid && s.status != "cancelled" => {
            eprintln!(
                "payments: {} event {} for subscription {}: flagged: {why}",
                ev.provider, ev.event_id, s.public_id
            );
            ("flagged", Some(why))
        }
        Err(why) => ("ignored", Some(why)),
    };
    done(tx, ev.id, ev_status, note.as_deref(), Some(s.id)).await?;
    Ok(Some(Applied {
        status: ev_status,
        note,
        order: Some(s.public_id),
    }))
}

async fn done(
    tx: &mut Tx,
    event: i64,
    status: &str,
    note: Option<&str>,
    id: Option<i64>,
) -> Result<()> {
    sql::EVENT_DONE_SUB
        .bind(event)
        .bind(status)
        .bind(note)
        .bind(id)
        .execute(tx)
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_state_machine() {
        let d = |st, k, a| decide_sub(st, 500, "GBP", k, a, Some("GBP"));
        assert_eq!(
            d("pending", EventKind::Paid, Some(500)),
            Ok(("active", false))
        );
        assert_eq!(
            d("active", EventKind::Paid, Some(500)),
            Ok(("active", true))
        );
        assert_eq!(d("past_due", EventKind::Paid, None), Ok(("active", true)));
        assert!(d("active", EventKind::Paid, Some(499)).is_err());
        assert_eq!(
            d("active", EventKind::Failed, None),
            Ok(("past_due", false))
        );
        assert_eq!(d("pending", EventKind::Failed, None), Ok(("failed", false)));
        assert_eq!(d("active", EventKind::Paused, None), Ok(("paused", false)));
        assert_eq!(d("paused", EventKind::Resumed, None), Ok(("active", false)));
        assert_eq!(
            d("paused", EventKind::Cancelled, None),
            Ok(("cancelled", false))
        );
        assert_eq!(
            d("pending", EventKind::Expired, None),
            Ok(("cancelled", false))
        );
        assert!(d("cancelled", EventKind::Paid, Some(500)).is_err());
        assert!(d("cancelled", EventKind::Resumed, None).is_err());
        assert!(d("active", EventKind::Refunded, None).is_err());
    }
}
