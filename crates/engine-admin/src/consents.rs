//! `/admin/consents/`: who consents to what now, each answer behind it, a
//! CSV of the list, and recording that somebody withdrew (docs: "Forms",
//! "Consent records"). Personal data: for whoever reads submissions, never
//! a developer (D039).

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::Response;
use axum::routing::{get, post};
use axum::{Form, Router};
use engine_auth::Session;
use engine_auth::web::{FormData, url_encode};
use engine_core::flash::Flash;
use engine_core::i18n::{self, fluent::Arg};
use engine_forms::Consents;
use engine_forms::consent::{Record, State as Answer};
use minijinja::{Value, context};
use serde::Deserialize;

use crate::formsadmin::{Need, csv, csv_response, guard, guard_post};
use crate::{Admin, Pager, Refusal};

const HERE: &str = "/admin/consents/";

#[derive(Deserialize, Default)]
pub(crate) struct Q {
    page: Option<i64>,
    #[serde(default)]
    purpose: String,
    #[serde(default)]
    state: String,
}

impl Q {
    fn purpose(&self) -> Option<&str> {
        Some(self.purpose.as_str()).filter(|p| !p.is_empty())
    }

    /// `Err`: a state there isn't. Shown as an empty list it would read as
    /// "nobody".
    fn state(&self) -> Result<Option<Answer>, ()> {
        match self.state.as_str() {
            "" => Ok(None),
            s => Answer::parse(s).map(Some).ok_or(()),
        }
    }

    /// The filter as a query string.
    fn query(&self) -> String {
        format!(
            "purpose={}&state={}",
            url_encode(&self.purpose),
            url_encode(&self.state)
        )
    }
}

pub(crate) fn routes(r: Router<Admin>) -> Router<Admin> {
    r.route("/admin/consents/", get(list))
        .route("/admin/consents/export.csv", get(export))
        .route("/admin/consents/{id}/", get(one))
        .route("/admin/consents/{id}/withdraw/", post(withdraw))
}

fn store(a: &Admin, s: &Session, forms: &engine_forms::Forms) -> Result<Consents, Refusal> {
    match forms.store() {
        Some(f) => Ok(Consents::new(f.db().clone())),
        None => Err(Box::new(a.not_found(s))),
    }
}

async fn reader(a: &Admin, headers: &HeaderMap, uri: &Uri) -> Result<(Session, Consents), Refusal> {
    let (s, forms) = guard(a, headers, uri, Need::Submissions).await?;
    let c = store(a, &s, &forms)?;
    Ok((s, c))
}

/// Who it is, for a page: the address, or what there is instead.
fn who(r: &Record) -> String {
    match (r.address(), r.user_id) {
        (Some(a), _) => a.to_string(),
        (None, Some(id)) => i18n::t(
            "admin-consents-account",
            &[("id", Arg::Str(id.to_string()))],
        ),
        (None, None) => i18n::t("admin-consents-nobody", &[]),
    }
}

fn row(r: &Record) -> Value {
    context! { r, at => r.at(), who => who(r) }
}

async fn list(
    State(a): State<Admin>,
    headers: HeaderMap,
    uri: Uri,
    Query(q): Query<Q>,
) -> Response {
    let (s, c) = match reader(&a, &headers, &uri).await {
        Ok(x) => x,
        Err(r) => return *r,
    };
    let Ok(state) = q.state() else {
        return a.not_found(&s);
    };
    let shown = async {
        let total = c.count(q.purpose(), state).await?;
        let pager = Pager::new(q.page.unwrap_or(1), total, |p| {
            format!("{HERE}?{}&page={p}", q.query())
        });
        let rows = c
            .list(q.purpose(), state, None, crate::PER_PAGE, pager.offset())
            .await?;
        anyhow::Ok((pager, rows, c.purposes().await?))
    };
    let (pager, rows, purposes) = match shown.await {
        Ok(x) => x,
        Err(e) => return a.error(&s, e),
    };
    a.page(
        StatusCode::OK,
        "admin/consents.html",
        a.base(&s, &i18n::t("admin-consents-title", &[])),
        context! {
            rows => rows.iter().map(row).collect::<Vec<_>>(), pager, purposes,
            purpose => q.purpose, state => q.state, query => q.query(),
            states => Answer::ALL.map(Answer::as_str),
        },
    )
}

async fn one(
    State(a): State<Admin>,
    headers: HeaderMap,
    uri: Uri,
    Path(id): Path<i64>,
) -> Response {
    let (s, c) = match reader(&a, &headers, &uri).await {
        Ok(x) => x,
        Err(r) => return *r,
    };
    let found = async {
        anyhow::Ok(match c.get(id).await? {
            Some(r) => Some((c.history(&r).await?, r)),
            None => None,
        })
    };
    let (history, r) = match found.await {
        Ok(Some(x)) => x,
        Ok(None) => return a.not_found(&s),
        Err(e) => return a.error(&s, e),
    };
    a.page(
        StatusCode::OK,
        "admin/consent.html",
        a.base(
            &s,
            &i18n::t(
                "admin-consents-one",
                &[("purpose", Arg::Str(r.purpose.clone()))],
            ),
        ),
        context! {
            who => who(&r), record => r,
            given => history.first().is_some_and(|n| n.state == Answer::Given.as_str()),
            history => history.iter().map(row).collect::<Vec<_>>(),
        },
    )
}

async fn withdraw(
    State(a): State<Admin>,
    headers: HeaderMap,
    uri: Uri,
    Path(id): Path<i64>,
    Form(form): Form<FormData>,
) -> Response {
    let (s, forms) = match guard_post(&a, &headers, &uri, &form, Need::Submissions).await {
        Ok(x) => x,
        Err(r) => return *r,
    };
    let c = match store(&a, &s, &forms) {
        Ok(c) => c,
        Err(r) => return *r,
    };
    match c.get(id).await {
        Ok(Some(_)) => {}
        Ok(None) => return a.not_found(&s),
        Err(e) => return a.error(&s, e),
    }
    let note = match c.withdraw(id, &Admin::actor(&s, &headers)).await {
        Ok(true) => "admin-consents-withdrawn",
        Ok(false) => "admin-consents-not-given",
        Err(e) => return a.error(&s, e),
    };
    a.flash_to(&format!("{HERE}{id}/"), Flash::success(i18n::t(note, &[])))
}

/// The list as filtered: what holds now, so a mailing made from it has
/// nobody who withdrew.
async fn export(
    State(a): State<Admin>,
    headers: HeaderMap,
    uri: Uri,
    Query(q): Query<Q>,
) -> Response {
    let (s, c) = match reader(&a, &headers, &uri).await {
        Ok(x) => x,
        Err(r) => return *r,
    };
    let Ok(state) = q.state() else {
        return a.not_found(&s);
    };
    let mut out =
        String::from("id,purpose,state,address,account,at,form,language,wording,recorded_by\r\n");
    let mut before = None;
    loop {
        let batch = match c.list(q.purpose(), state, before, 500, 0).await {
            Ok(b) => b,
            Err(e) => return a.error(&s, e),
        };
        let Some(last) = batch.last() else { break };
        before = Some(last.id);
        for r in &batch {
            let cells = [
                r.id.to_string(),
                r.purpose.clone(),
                r.state.clone(),
                r.address().unwrap_or("").to_string(),
                r.user_id.map(|i| i.to_string()).unwrap_or_default(),
                r.at(),
                r.form.clone(),
                r.lang.clone().unwrap_or_default(),
                r.wording.clone().unwrap_or_default(),
                r.recorded_by.clone().unwrap_or_default(),
            ];
            out.push_str(&cells.iter().map(|c| csv(c)).collect::<Vec<_>>().join(","));
            out.push_str("\r\n");
        }
    }
    csv_response("consents", out)
}
