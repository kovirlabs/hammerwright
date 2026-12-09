//! Donations: a second record type beside orders.
//!
//! The giver picks the amount. A donation is made one of two ways:
//!
//! * **A donation form** ([`DonationStore::create_pending`]; the public
//!   form route is still to come): a `pending` donation with
//!   the giver's amount and the optional compliance fields (employer,
//!   occupation), then a hosted checkout whose events move it like an
//!   order (`pending → processing → paid → refunded | returned`, or
//!   `failed`/`expired`/`cancelled`), through the same state machine
//!   ([`crate::orders::decide`]): the paid amount must be the amount given.
//! * **A provider event with no record first** (a donate button): an event
//!   the provider marks as a donation ([`crate::provider::Giver`]) that
//!   matches no order or donation makes one, in the state of the event
//!   (`paid`, `processing` or `failed`), with the amount the event
//!   carries. The event id is the de-duplication key twice over: the
//!   event table's replay guard, and `source_event` (unique per provider)
//!   on the donation.
//!
//! Later events (a refund, a returned bank debit) find the donation by
//! its payment id.

use anyhow::{Context, Result, bail};
use engine_db::{Db, Timestamp, Tx};
use serde::Serialize;

use crate::money;
use crate::orders::{Applied, Decision, EventRow, StoredEvent, decide};
use crate::provider::{EventKind, Giver};
use crate::sql;

/// Donation states (the order states).
pub const STATUSES: [&str; 9] = crate::orders::STATUSES;

/// Smallest and largest gift the form takes, in minor units.
pub const MIN_AMOUNT: i64 = 100;
pub const MAX_AMOUNT: i64 = 10_000_000;

#[derive(sqlx::FromRow)]
struct DonationRow {
    id: i64,
    public_id: String,
    user_id: Option<i64>,
    status: String,
    currency: String,
    amount: i64,
    provider: String,
    provider_session: Option<String>,
    provider_payment: Option<String>,
    source_event: Option<String>,
    giver_name: Option<String>,
    giver_email: Option<String>,
    employer: Option<String>,
    occupation: Option<String>,
    note: Option<String>,
    version: i32,
    created_at: Timestamp,
    updated_at: Timestamp,
    paid_at: Option<Timestamp>,
}

/// A donation.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Donation {
    pub id: i64,
    pub public_id: String,
    pub user_id: Option<i64>,
    pub status: String,
    pub currency: String,
    pub amount: i64,
    pub amount_display: String,
    pub provider: String,
    pub provider_session: Option<String>,
    pub provider_payment: Option<String>,
    /// The provider event that made it (a donate button); `None` when the
    /// form made it.
    pub source_event: Option<String>,
    pub giver: Giver,
    pub note: Option<String>,
    pub version: i32,
    pub created_at: String,
    pub updated_at: String,
    pub paid_at: Option<String>,
}

impl From<DonationRow> for Donation {
    fn from(r: DonationRow) -> Donation {
        Donation {
            amount_display: money::format(r.amount, &r.currency),
            id: r.id,
            public_id: r.public_id,
            user_id: r.user_id,
            status: r.status,
            currency: r.currency,
            amount: r.amount,
            provider: r.provider,
            provider_session: r.provider_session,
            provider_payment: r.provider_payment,
            source_event: r.source_event,
            giver: Giver {
                name: r.giver_name,
                email: r.giver_email,
                employer: r.employer,
                occupation: r.occupation,
            },
            note: r.note,
            version: r.version,
            created_at: r.created_at.iso(),
            updated_at: r.updated_at.iso(),
            paid_at: r.paid_at.map(|t| t.iso()),
        }
    }
}

/// A public donation id: `don_` + 24 random URL-safe characters.
pub fn new_public_id() -> String {
    let t = engine_core::web::secret::token();
    format!("don_{}", &t[..24])
}

/// Donations in the database. Cheap to clone.
#[derive(Clone, Debug)]
pub struct DonationStore {
    db: Db,
}

impl DonationStore {
    pub fn new(db: Db) -> Self {
        DonationStore { db }
    }

    pub async fn donation(&self, id: i64) -> Result<Option<Donation>> {
        let r: Option<DonationRow> = sql::DONATION_BY_ID
            .bind(id)
            .fetch_optional(&self.db)
            .await?;
        Ok(r.map(Into::into))
    }

    /// An account's own donations, newest first.
    pub async fn of_user(&self, user: i64, limit: i64) -> Result<Vec<Donation>> {
        let rows: Vec<DonationRow> = sql::DONATIONS_OF_USER
            .bind(user)
            .bind(limit)
            .fetch_all(&self.db)
            .await?;
        Ok(rows.into_iter().map(Into::into).collect())
    }

    /// Every donation, newest first; `status` filters.
    pub async fn page(
        &self,
        status: Option<&str>,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<Donation>> {
        let rows: Vec<DonationRow> = sql::DONATIONS_PAGE
            .bind(status)
            .bind(limit)
            .bind(offset)
            .fetch_all(&self.db)
            .await?;
        Ok(rows.into_iter().map(Into::into).collect())
    }

    pub async fn counts(&self) -> Result<Vec<(String, i64)>> {
        Ok(sql::DONATION_COUNTS.q().fetch_all(&self.db).await?)
    }

    /// The events applied to a donation.
    pub async fn events_of(&self, id: i64) -> Result<Vec<StoredEvent>> {
        let rows: Vec<EventRow> = sql::EVENTS_OF_DONATION.bind(id).fetch_all(&self.db).await?;
        Ok(crate::orders::stored_events(rows))
    }

    /// Note something on a donation (an administrator's refund request).
    pub async fn note(&self, id: i64, note: &str) -> Result<()> {
        sql::DONATION_NOTE
            .bind(id)
            .bind(note)
            .execute(&self.db)
            .await?;
        Ok(())
    }

    /// A `pending` donation from the form. A second call with the same
    /// `key` returns the first (`false`: not new).
    pub async fn create_pending(
        &self,
        key: &str,
        user: Option<i64>,
        amount: i64,
        currency: &str,
        provider: &str,
        giver: Giver,
    ) -> Result<(Donation, bool)> {
        if !(MIN_AMOUNT..=MAX_AMOUNT).contains(&amount) {
            bail!(
                "a gift is between {} and {}",
                money::format(MIN_AMOUNT, currency),
                money::format(MAX_AMOUNT, currency)
            );
        }
        let g = giver.cleaned();
        let id: Option<i64> = sql::DONATION_INSERT
            .bind(new_public_id())
            .bind(user)
            .bind("pending")
            .bind(currency)
            .bind(amount)
            .bind(provider)
            .bind(None::<String>)
            .bind(None::<String>)
            .bind(None::<String>)
            .bind(key)
            .bind(g.name)
            .bind(g.email)
            .bind(g.employer)
            .bind(g.occupation)
            .scalar_opt(&self.db)
            .await?;
        let new = id.is_some();
        let r: Option<DonationRow> = sql::DONATION_BY_KEY
            .bind(key)
            .fetch_optional(&self.db)
            .await?;
        Ok((r.context("donation vanished")?.into(), new))
    }

    /// Record the provider's checkout session on a pending donation.
    pub async fn set_session(&self, id: i64, session: &str) -> Result<()> {
        sql::DONATION_SET_SESSION
            .bind(id)
            .bind(session)
            .execute(&self.db)
            .await?;
        Ok(())
    }

    /// A pending donation whose checkout could not be made: failed.
    pub async fn fail_unstarted(&self, d: &Donation, why: &str) -> Result<()> {
        sql::DONATION_TRANSITION
            .bind(d.id)
            .bind(d.version)
            .bind("failed")
            .bind(why)
            .bind(None::<String>)
            .execute(&self.db)
            .await?;
        Ok(())
    }
}

async fn done(tx: &mut Tx, event: i64, status: &str, note: Option<&str>, id: i64) -> Result<()> {
    sql::EVENT_DONE_DONATION
        .bind(event)
        .bind(status)
        .bind(note)
        .bind(id)
        .execute(tx)
        .await?;
    Ok(())
}

/// Apply an event no order claimed to a donation, inside the event's
/// transaction (the event row is locked). `None`: not a donation's.
pub(crate) async fn apply(tx: &mut Tx, ev: &EventRow, kind: EventKind) -> Result<Option<Applied>> {
    let mut row: Option<DonationRow> = None;
    if let Some(r) = ev.order_ref.as_deref().filter(|r| r.starts_with("don_")) {
        row = sql::DONATION_BY_PUBLIC
            .bind(r)
            .bind(&ev.provider)
            .fetch_optional(&mut *tx)
            .await?;
    }
    if row.is_none()
        && let Some(s) = &ev.session
    {
        row = sql::DONATION_BY_SESSION
            .bind(&ev.provider)
            .bind(s)
            .fetch_optional(&mut *tx)
            .await?;
    }
    if row.is_none()
        && let Some(p) = &ev.payment
    {
        row = sql::DONATION_BY_PAYMENT
            .bind(&ev.provider)
            .bind(p)
            .fetch_optional(&mut *tx)
            .await?;
    }
    match row {
        Some(d) => apply_to(tx, ev, kind, d).await.map(Some),
        None => make(tx, ev, kind).await,
    }
}

/// An event for an existing donation: the order state machine.
async fn apply_to(tx: &mut Tx, ev: &EventRow, kind: EventKind, d: DonationRow) -> Result<Applied> {
    if let (Some(s), Some(mine)) = (&ev.session, &d.provider_session)
        && s != mine
    {
        let note = "the event's checkout session is not the donation's";
        done(tx, ev.id, "refused", Some(note), d.id).await?;
        return Ok(Applied {
            status: "refused",
            note: Some(note.into()),
            order: Some(d.public_id),
        });
    }
    let decision = decide(
        &d.status,
        d.amount,
        &d.currency,
        kind,
        ev.amount,
        ev.currency.as_deref(),
    );
    let (ev_status, to, note): (&'static str, Option<&'static str>, Option<String>) = match decision
    {
        Decision::To(s) => ("applied", Some(s), None),
        Decision::Same => (
            "ignored",
            None,
            Some(format!("the donation is already {}", d.status)),
        ),
        Decision::Flag(why) => ("flagged", Some("flagged"), Some(why)),
        Decision::Refuse(why) => ("refused", None, Some(why)),
    };
    if let Some(to) = to {
        let n = sql::DONATION_TRANSITION
            .bind(d.id)
            .bind(d.version)
            .bind(to)
            .bind(note.as_deref())
            .bind(ev.payment.as_deref())
            .execute(&mut *tx)
            .await?;
        if n != 1 {
            bail!(
                "donation {} changed while event {} was applied; trying again",
                d.public_id,
                ev.id
            );
        }
    }
    done(tx, ev.id, ev_status, note.as_deref(), d.id).await?;
    if ev_status == "refused" || ev_status == "flagged" {
        eprintln!(
            "payments: {} event {} ({}) for donation {}: {ev_status}: {}",
            ev.provider,
            ev.event_id,
            ev.kind,
            d.public_id,
            note.as_deref().unwrap_or("")
        );
    }
    Ok(Applied {
        status: ev_status,
        note,
        order: Some(d.public_id),
    })
}

/// A donation event with no record first: make the donation.
async fn make(tx: &mut Tx, ev: &EventRow, kind: EventKind) -> Result<Option<Applied>> {
    let Some(giver) = ev.donation.as_ref() else {
        return Ok(None);
    };
    if !matches!(
        kind,
        EventKind::Paid | EventKind::Processing | EventKind::Failed
    ) {
        return Ok(None);
    }
    let (Some(amount), Some(currency)) = (ev.amount, ev.currency.as_deref()) else {
        return Ok(None);
    };
    if amount <= 0 || !money::valid_currency(currency) {
        return Ok(None);
    }
    let g: Giver = serde_json::from_value::<Giver>(giver.clone())
        .unwrap_or_default()
        .cleaned();
    let id: Option<i64> = sql::DONATION_INSERT
        .bind(new_public_id())
        .bind(None::<i64>)
        .bind(kind.as_str())
        .bind(currency)
        .bind(amount)
        .bind(&ev.provider)
        .bind(ev.session.as_deref())
        .bind(ev.payment.as_deref())
        .bind(&ev.event_id)
        .bind(None::<String>)
        .bind(g.name)
        .bind(g.email)
        .bind(g.employer)
        .bind(g.occupation)
        .scalar_opt(&mut *tx)
        .await?;
    let Some(id) = id else {
        // Its session or source event made one before.
        let d: Option<DonationRow> = sql::DONATION_BY_SOURCE
            .bind(&ev.provider)
            .bind(&ev.event_id)
            .fetch_optional(&mut *tx)
            .await?;
        let Some(d) = d else {
            return Ok(None);
        };
        let note = "this donation was recorded before";
        done(tx, ev.id, "ignored", Some(note), d.id).await?;
        return Ok(Some(Applied {
            status: "ignored",
            note: Some(note.into()),
            order: Some(d.public_id),
        }));
    };
    let public: String = sql::DONATION_BY_ID
        .bind(id)
        .fetch_one::<DonationRow>(&mut *tx)
        .await?
        .public_id;
    done(tx, ev.id, "applied", None, id).await?;
    Ok(Some(Applied {
        status: "applied",
        note: None,
        order: Some(public),
    }))
}
