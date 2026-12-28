//! The orders and donations screens (`payments` feature):
//! `/admin/orders/` and `/admin/donations/`. Counts per status, the
//! records filtered by status with paging (flagged ones first: they need a
//! person) as phone-first cards (D005), and one record with its buyer or
//! giver and the provider events that moved it (with the reason when an
//! event was refused or flagged it). Administrators only.
//!
//! The one change made here is a full **refund** of a paid order or
//! donation, through the provider ([`engine_payments::Payments::refund`]).
//! Like publishing, it needs a fresh credential check (D020, the site's
//! publish re-check policy); every attempt, refused or not, leaves an
//! audit entry. The record itself moves to `refunded` when the provider's
//! refund webhook arrives.

use crate::Refusal;
use axum::Form;
use axum::Router;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::Response;
use axum::routing::{get, post};
use engine_auth::Session;
use engine_auth::web::FormData;
use engine_content::lifecycle::{Action as LAction, Event};
use engine_payments::RefundTarget;
use minijinja::context;
use serde::Deserialize;
use serde_json::{Map, Value as Json};

use crate::{Admin, PER_PAGE, Pager};

const STATUSES: [&str; 9] = engine_payments::orders::STATUSES;

#[derive(Deserialize)]
pub(crate) struct ListQ {
    status: Option<String>,
    page: Option<i64>,
}

async fn guard(a: &Admin, headers: &HeaderMap, uri: &Uri) -> Result<Session, Refusal> {
    let s = a.require(headers, uri).await?;
    if s.access.is_admin() {
        Ok(s)
    } else {
        Err(Box::new(a.forbidden(&s, "see orders")))
    }
}

pub(crate) async fn list(
    State(a): State<Admin>,
    headers: HeaderMap,
    uri: Uri,
    Query(q): Query<ListQ>,
) -> Response {
    let s = match guard(&a, &headers, &uri).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    let Some(orders) = a.orders() else {
        return a.not_found(&s);
    };
    let counts = match orders.counts().await {
        Ok(c) => c,
        Err(e) => return a.error(&s, e),
    };
    let count = |st: &str| {
        counts
            .iter()
            .find(|(k, _)| k == st)
            .map(|(_, n)| *n)
            .unwrap_or(0)
    };
    let default = if count("flagged") > 0 {
        "flagged"
    } else {
        "all"
    };
    let status = q
        .status
        .as_deref()
        .filter(|s| STATUSES.contains(s) || *s == "all")
        .unwrap_or(default);
    let filter = (status != "all").then_some(status);
    let total = match filter {
        Some(f) => count(f),
        None => counts.iter().map(|(_, n)| n).sum(),
    };
    let pager = Pager::new(q.page.unwrap_or(1), total, |p| {
        format!("/admin/orders/?status={status}&page={p}")
    });
    let list = match orders.page(filter, PER_PAGE, pager.offset()).await {
        Ok(l) => l,
        Err(e) => return a.error(&s, e),
    };
    let tabs: Vec<_> = STATUSES
        .iter()
        .map(|st| context! { status => st, n => count(st) })
        .collect();
    a.page(
        StatusCode::OK,
        "admin/orders.html",
        a.base(&s, "Orders"),
        context! { orders => list, tabs, status, pager },
    )
}

pub(crate) async fn item(
    State(a): State<Admin>,
    headers: HeaderMap,
    uri: Uri,
    Path(id): Path<i64>,
) -> Response {
    let s = match guard(&a, &headers, &uri).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    let Some(orders) = a.orders() else {
        return a.not_found(&s);
    };
    let o = match orders.order(id).await {
        Ok(Some(o)) => o,
        Ok(None) => return a.not_found(&s),
        Err(e) => return a.error(&s, e),
    };
    let buyer = match o.user_id {
        Some(u) => match a.auth().people(vec![u]).await {
            Ok(p) => p.get(u).map(|p| p.email.clone()),
            Err(_) => None,
        },
        None => None,
    };
    let events = match orders.events_of(o.id).await {
        Ok(e) => e,
        Err(e) => return a.error(&s, e),
    };
    a.page(
        StatusCode::OK,
        "admin/order.html",
        a.base(&s, &format!("Order {}", o.public_id)),
        context! { order => o, buyer, events, refundable => a.payments().is_some() },
    )
}

pub(crate) async fn donations(
    State(a): State<Admin>,
    headers: HeaderMap,
    uri: Uri,
    Query(q): Query<ListQ>,
) -> Response {
    let s = match guard(&a, &headers, &uri).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    let Some(orders) = a.orders() else {
        return a.not_found(&s);
    };
    let store = engine_payments::donations::DonationStore::new(orders.db().clone());
    let counts = match store.counts().await {
        Ok(c) => c,
        Err(e) => return a.error(&s, e),
    };
    let count = |st: &str| {
        counts
            .iter()
            .find(|(k, _)| k == st)
            .map(|(_, n)| *n)
            .unwrap_or(0)
    };
    let default = if count("flagged") > 0 {
        "flagged"
    } else {
        "all"
    };
    let status = q
        .status
        .as_deref()
        .filter(|s| STATUSES.contains(s) || *s == "all")
        .unwrap_or(default);
    let filter = (status != "all").then_some(status);
    let total = match filter {
        Some(f) => count(f),
        None => counts.iter().map(|(_, n)| n).sum(),
    };
    let pager = Pager::new(q.page.unwrap_or(1), total, |p| {
        format!("/admin/donations/?status={status}&page={p}")
    });
    let list = match store.page(filter, PER_PAGE, pager.offset()).await {
        Ok(l) => l,
        Err(e) => return a.error(&s, e),
    };
    let tabs: Vec<_> = STATUSES
        .iter()
        .filter(|st| count(st) > 0 || **st == "paid")
        .map(|st| context! { status => st, n => count(st) })
        .collect();
    a.page(
        StatusCode::OK,
        "admin/donations.html",
        a.base(&s, "Donations"),
        context! { donations => list, tabs, status, pager },
    )
}

pub(crate) async fn donation(
    State(a): State<Admin>,
    headers: HeaderMap,
    uri: Uri,
    Path(id): Path<i64>,
) -> Response {
    let s = match guard(&a, &headers, &uri).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    let Some(orders) = a.orders() else {
        return a.not_found(&s);
    };
    let store = engine_payments::donations::DonationStore::new(orders.db().clone());
    let d = match store.donation(id).await {
        Ok(Some(d)) => d,
        Ok(None) => return a.not_found(&s),
        Err(e) => return a.error(&s, e),
    };
    let events = match store.events_of(d.id).await {
        Ok(e) => e,
        Err(e) => return a.error(&s, e),
    };
    a.page(
        StatusCode::OK,
        "admin/donation.html",
        a.base(&s, &format!("Donation {}", d.public_id)),
        context! { donation => d, events, refundable => a.payments().is_some() },
    )
}

pub(crate) async fn refund_order(
    State(a): State<Admin>,
    headers: HeaderMap,
    uri: Uri,
    Path(id): Path<i64>,
    Form(form): Form<FormData>,
) -> Response {
    refund(a, headers, uri, form, RefundTarget::Order(id)).await
}

pub(crate) async fn refund_donation(
    State(a): State<Admin>,
    headers: HeaderMap,
    uri: Uri,
    Path(id): Path<i64>,
    Form(form): Form<FormData>,
) -> Response {
    refund(a, headers, uri, form, RefundTarget::Donation(id)).await
}

/// A full refund through the provider: admin, fresh credential (D020),
/// audited whether the provider takes it or not.
async fn refund(
    a: Admin,
    headers: HeaderMap,
    uri: Uri,
    form: FormData,
    target: RefundTarget,
) -> Response {
    let s = match a.require_post(&headers, &uri, &form).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    if !s.access.is_admin() {
        return a.forbidden(&s, "refund payments");
    }
    let (ty, id) = match target {
        RefundTarget::Order(id) => ("order", id),
        RefundTarget::Donation(id) => ("donation", id),
    };
    let here = format!("/admin/{ty}s/{id}/");
    if let Some(r) = a.publish_recheck(&s, &here).await {
        return r;
    }
    let Some(p) = a.payments() else {
        return a.flash_to(
            &here,
            engine_core::flash::Flash::error(
                "The shop is not running, so nothing was refunded. Try again once it has started.",
            ),
        );
    };
    let r = p.refund(target).await;
    let mut change = Map::new();
    match &r {
        Ok(out) => {
            change.insert("refund".into(), Json::from(out.id.clone()));
            change.insert("provider_status".into(), Json::from(out.status.clone()));
        }
        Err(e) => {
            change.insert("refused".into(), Json::from(format!("{e:#}")));
        }
    }
    audit(&a, &s, &headers, ty, id, change).await;
    match r {
        Ok(_) => a.flash_to(
            &here,
            engine_core::flash::Flash::success(
                "Refund sent to the payment provider. The status changes when the provider confirms it.",
            ),
        ),
        Err(e) => a.flash_to(
            &here,
            engine_core::flash::Flash::error(format!("Nothing was refunded: {e:#}")),
        ),
    }
}

async fn audit(
    a: &Admin,
    s: &Session,
    headers: &HeaderMap,
    ty: &str,
    id: i64,
    change: Map<String, Json>,
) {
    let Some(orders) = a.orders() else { return };
    let ev = Event {
        id: engine_content::lifecycle::random_hex(8),
        source: "payments",
        object_type: ty.to_string(),
        object_id: id.to_string(),
        action: LAction::Update,
        actor: Admin::actor(s, headers),
        before: None,
        after: Some(change),
        note: Some("refund".into()),
        locale: None,
        group: None,
        sensitive: Vec::new(),
    };
    let r = async {
        let mut tx = orders.db().begin().await?;
        engine_content::lifecycle::audit::write(&mut tx, &ev).await?;
        tx.commit().await?;
        anyhow::Ok(())
    }
    .await;
    if let Err(e) = r {
        eprintln!("admin: recording a refund in the audit log: {e:#}");
    }
}

pub(crate) fn routes(r: Router<Admin>) -> Router<Admin> {
    r.route("/admin/orders/", get(list))
        .route("/admin/orders/{id}/", get(item))
        .route("/admin/orders/{id}/refund/", post(refund_order))
        .route("/admin/donations/", get(donations))
        .route("/admin/donations/{id}/", get(donation))
        .route("/admin/donations/{id}/refund/", post(refund_donation))
}
