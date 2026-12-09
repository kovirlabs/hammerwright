//! The site's own readings, read-only: `/admin/readings/` (D032). Gauges,
//! compartments with their state and reason, feature flags and the last
//! five minutes of traffic, rendered on the server from the readings the
//! site keeps in memory for the control room (no database round trip).
//!
//! Super-admins, admins and developers see it; every other role gets the
//! same `404` as a page that is not there. GET only: nothing here changes
//! state. Levers (modes, blocks, compartments, shedding, flags, approvals,
//! break-glass) live in the control-room capsule alone (D010), and the
//! page only says so in plain text: it never links to the room's door.

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::Response;
use engine_auth::Access;
use minijinja::context;

use crate::Admin;

/// Who may read the site's readings: super-admin, admin or developer.
pub(crate) fn may_see(a: &Access) -> bool {
    a.is_privileged()
}

pub(crate) async fn page(State(a): State<Admin>, headers: HeaderMap, uri: Uri) -> Response {
    let s = match a.require(&headers, &uri).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    let Some(src) = a.readings().filter(|_| may_see(&s.access)) else {
        return a.not_found(&s);
    };
    let p = src.page();
    a.page(
        StatusCode::OK,
        "admin/readings.html",
        a.base(&s, "Readings"),
        context! { p => minijinja::Value::from_serialize(&p) },
    )
}
