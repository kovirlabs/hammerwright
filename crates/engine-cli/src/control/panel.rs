//! The instrument panel at `/admin/control/`: sign-in, the readings, the
//! levers next to them, break-glass, approvals.
//!
//! These routes are in no compartment (the top priority, never shed), read
//! only memory to render (the database may be down), render with the
//! engine UI's own templates (no site template, no optional feature) and
//! answer `Cache-Control: no-store` with no CDN header, on the public
//! listener and on the control room's own.

use std::collections::BTreeMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;

use axum::Router;
use axum::extract::{ConnectInfo, Form, Query, RawQuery, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use engine_auth::web::{FormData, see_other, url_encode};
use engine_core::compartments::Compartment;
use engine_core::control::Mode;
use engine_core::web::AnonCsrf;
use minijinja::context;
use serde::{Deserialize, Serialize};

use super::levers::Lever;
use super::{By, ControlRoom, OpSession, Operator, Readings, Sample};

type C = State<Arc<ControlRoom>>;

/// The control room's routes, for the public listener (merged beside the
/// features, outside every compartment).
pub fn router(c: Arc<ControlRoom>) -> Router {
    Router::new()
        .route(
            "/admin/control",
            get(|| async { see_other("/admin/control/") }),
        )
        .route("/admin/control/", get(panel))
        .route("/admin/control/login/", get(login_page).post(login_post))
        .route("/admin/control/passkey/", post(passkey_options))
        .route(
            "/admin/control/break-glass/",
            get(break_glass_page).post(break_glass_post),
        )
        .route("/admin/control/lever/", post(lever))
        .route("/admin/control/flag/", post(flag))
        .route("/admin/control/approve/", post(approve))
        .route("/admin/control/logout/", post(logout))
        .route("/admin/control/readings.json", get(readings_json))
        .route("/admin/control/readings.txt", get(readings_text))
        .route("/admin/control/live", get(live))
        .with_state(c)
        .layer(axum::middleware::map_response(no_store))
}

/// The router of the control room's own listener (`[control] listen`):
/// the panel and the UI's assets, for allowed addresses only.
pub fn own_listener(c: Arc<ControlRoom>) -> Router {
    let assets = c.clone();
    let allow = c.allow.clone();
    let gate = c.gate.clone();
    router(c)
        .route("/", get(|| async { see_other("/admin/control/") }))
        .route(
            "/_engine/ui/{file}",
            get(
                move |axum::extract::Path(f): axum::extract::Path<String>,
                      headers: axum::http::HeaderMap| {
                    let a = assets.clone();
                    async move { a.ui.asset_response(&f, &headers).await }
                },
            ),
        )
        .layer(axum::middleware::from_fn(
            move |req: axum::extract::Request, next: axum::middleware::Next| {
                let (allow, gate) = (allow.clone(), gate.clone());
                async move {
                    // The real peer, unless it is a trusted proxy: a
                    // forged X-Forwarded-For never gets in.
                    let peer = req
                        .extensions()
                        .get::<ConnectInfo<SocketAddr>>()
                        .map(|c| c.0.ip());
                    if !allowed(gate.trust(), &allow, req.headers(), peer) {
                        return (StatusCode::FORBIDDEN, "Not allowed from this address.\n")
                            .into_response();
                    }
                    next.run(req).await
                }
            },
        ))
}

/// Whether the control listener lets a request in: its client (the real
/// peer, or behind a trusted proxy the address that proxy forwarded) is in
/// `allow`. A request through a proxy whose client cannot be told is
/// refused, never taken for the proxy itself.
fn allowed(
    trust: &engine_core::control::Trust,
    allow: &[engine_core::control::Net],
    headers: &HeaderMap,
    peer: Option<IpAddr>,
) -> bool {
    // Unknown (no peer, or a trusted proxy that named no client): refused.
    let Some(client) = trust.client(headers, peer) else {
        return false;
    };
    allow.iter().any(|n| n.contains(client))
}

async fn no_store(mut r: Response) -> Response {
    let h = r.headers_mut();
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    for name in engine_core::cdn::HEADERS {
        h.remove(name);
    }
    r
}

fn cookie_name(c: &ControlRoom) -> &'static str {
    if c.secure_cookie {
        "__Host-hammerwright_control"
    } else {
        "hammerwright_control"
    }
}

fn session_of(c: &ControlRoom, headers: &HeaderMap) -> Option<OpSession> {
    let t = engine_auth::web::cookie(headers, cookie_name(c))?;
    c.session(&t)
}

/// The client: the same rule as the gate's (the peer, or behind a trusted
/// proxy the address it forwarded).
fn ip_of(c: &ControlRoom, headers: &HeaderMap, peer: Option<SocketAddr>) -> Option<IpAddr> {
    c.gate.trust().client(headers, peer.map(|p| p.ip()))
}

fn anon(c: &ControlRoom) -> AnonCsrf {
    AnonCsrf {
        secure: c.secure_cookie,
    }
}

fn with_cookie(mut r: Response, v: Option<HeaderValue>) -> Response {
    if let Some(v) = v {
        r.headers_mut().append(header::SET_COOKIE, v);
    }
    r
}

fn request_id(headers: &HeaderMap) -> String {
    engine_lifecycle::request_id(headers.get("x-request-id").and_then(|v| v.to_str().ok()))
}

// ----- sign-in ------------------------------------------------------------------

#[derive(Deserialize, Default)]
struct Notice {
    notice: Option<String>,
    error: Option<String>,
}

fn login_form(
    c: &ControlRoom,
    headers: &HeaderMap,
    status: StatusCode,
    error: Option<&str>,
) -> Response {
    let (csrf, set) = anon(c).token(headers);
    let r = c.ui.page(
        status,
        "admin/control/login.html",
        context! { title => "Control room sign-in", csrf, error },
    );
    with_cookie(r, set)
}

async fn login_page(State(c): C, headers: HeaderMap) -> Response {
    if session_of(&c, &headers).is_some() {
        return see_other("/admin/control/");
    }
    login_form(&c, &headers, StatusCode::OK, None)
}

/// What to say when the database cannot check a passkey.
fn unavailable(e: anyhow::Error) -> &'static str {
    eprintln!("control room: sign-in: {e:#}");
    "The database cannot be reached, so accounts cannot be checked. From a shell on the host, \
     `engine admin break-glass` gives a sign-in link that works without it."
}

/// `POST /admin/control/passkey/`: a fresh challenge of the control
/// room's own (never the site's sign-in): `control` for its door (the
/// sign-in form's token), `confirm` for re-checking the signed-in
/// operator before a lever (the session's token; that account's passkeys).
async fn passkey_options(State(c): C, headers: HeaderMap, Form(form): Form<FormData>) -> Response {
    let refused = || {
        (
            StatusCode::FORBIDDEN,
            axum::Json(serde_json::json!({ "error": "refused" })),
        )
            .into_response()
    };
    let auth = c.auth();
    let opts = match form.get("purpose") {
        Some("control") if anon(&c).check(&headers, &form) => auth.control_request_options().await,
        Some("confirm") => match session_of(&c, &headers) {
            Some(s) if csrf_ok(&s, &headers, &form) => match s.op.user_id {
                Some(id) if s.op.break_glass.is_none() => auth.confirm_options(id).await,
                _ => return refused(),
            },
            _ => return refused(),
        },
        _ => return refused(),
    };
    match opts {
        Ok(v) => axum::Json(v).into_response(),
        Err(e) => {
            let msg = unavailable(e);
            (
                StatusCode::SERVICE_UNAVAILABLE,
                axum::Json(serde_json::json!({ "error": "unavailable", "message": msg })),
            )
                .into_response()
        }
    }
}

/// The door: a fresh passkey assertion answering the control room's own
/// challenge, from an administrator. No password and no two-factor code
/// (DECISIONS.md, "The control room"; D008, D012).
async fn login_post(
    State(c): C,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Form(form): Form<FormData>,
) -> Response {
    if !anon(&c).check(&headers, &form) {
        return engine_auth::web::forbidden_csrf(&c.ui);
    }
    let credential = form.get("credential").unwrap_or("");
    let ip = ip_of(&c, &headers, Some(peer));
    let ip_s = ip.map(|i| i.to_string());
    let auth = c.auth();
    let fail = |msg: &str| login_form(&c, &headers, StatusCode::UNAUTHORIZED, Some(msg));
    if credential.is_empty() {
        return fail("Sign in with your passkey: the control room takes no password.");
    }
    let user = match auth.control_login(credential, ip_s.as_deref()).await {
        Ok(engine_auth::LoginResult::Ok(u)) => u,
        Ok(engine_auth::LoginResult::Limited) => {
            return fail("Too many failed sign-ins. Wait a few minutes.");
        }
        Ok(_) => return fail("That passkey was not accepted. Please try again."),
        Err(e) => return fail(unavailable(e)),
    };
    let access = match auth.access(&user).await {
        Ok(a) => a,
        Err(e) => return fail(unavailable(e)),
    };
    if !access.is_super_admin() {
        return fail("Only super-administrators can use the control room.");
    }
    let op = Operator {
        name: user.email.clone(),
        user_id: Some(user.id),
        break_glass: None,
    };
    signed_in(&c, op, ip, &headers).await
}

async fn signed_in(
    c: &ControlRoom,
    op: Operator,
    ip: Option<IpAddr>,
    headers: &HeaderMap,
) -> Response {
    let mut ch = serde_json::Map::new();
    ch.insert("from".into(), serde_json::json!(ip.map(|i| i.to_string())));
    c.record(
        &op.actor().with_request(request_id(headers)),
        "sign_in",
        "operator",
        &op.name.clone(),
        ch,
        Some("control room sign-in"),
    )
    .await;
    let s = c.start_session(op);
    let mut r = see_other("/admin/control/");
    r.headers_mut().append(
        header::SET_COOKIE,
        engine_auth::web::set_cookie(
            cookie_name(c),
            &s.key,
            c.session_seconds(),
            c.secure_cookie,
            "Strict",
        ),
    );
    r
}

#[derive(Deserialize)]
struct TokenQuery {
    token: Option<String>,
}

async fn break_glass_page(
    State(c): C,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
) -> Response {
    let (csrf, set) = anon(&c).token(&headers);
    let token = q.token.unwrap_or_default();
    let r = c.ui.page(
        StatusCode::OK,
        "admin/control/break_glass.html",
        context! { title => "Break-glass sign-in", csrf, token },
    );
    with_cookie(r, set)
}

async fn break_glass_post(
    State(c): C,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Form(form): Form<FormData>,
) -> Response {
    if !anon(&c).check(&headers, &form) {
        return engine_auth::web::forbidden_csrf(&c.ui);
    }
    let ip = ip_of(&c, &headers, Some(peer));
    match c
        .take_break_glass(form.get("token").unwrap_or(""), ip)
        .await
    {
        Ok(op) => signed_in(&c, op, ip, &headers).await,
        Err(e) => {
            let (csrf, set) = anon(&c).token(&headers);
            let r = c.ui.page(
                StatusCode::FORBIDDEN,
                "admin/control/break_glass.html",
                context! { title => "Break-glass sign-in", csrf, token => "", error => e },
            );
            with_cookie(r, set)
        }
    }
}

async fn logout(State(c): C, headers: HeaderMap, Form(form): Form<FormData>) -> Response {
    if let Some(s) = session_of(&c, &headers)
        && csrf_ok(&s, &headers, &form)
    {
        c.end_session(&s.key);
    }
    let mut r = see_other("/admin/control/login/");
    r.headers_mut().append(
        header::SET_COOKIE,
        engine_auth::web::set_cookie(cookie_name(&c), "", 0, c.secure_cookie, "Strict"),
    );
    r
}

fn csrf_ok(s: &OpSession, headers: &HeaderMap, form: &FormData) -> bool {
    engine_core::serve::same_origin(headers)
        && form
            .get("_csrf")
            .is_some_and(|t| super::key::same(t, &s.csrf))
}

// ----- the panel --------------------------------------------------------------------

/// The readings flattened for the page and its live updates: text by key
/// (`r`), meter values (`m`), lights (`l`) and graph lines (`g`). The page
/// renders from these and the script swaps them in, so both say the same.
#[derive(Debug, Default, Serialize)]
pub struct View {
    pub r: BTreeMap<String, String>,
    pub m: BTreeMap<String, f64>,
    pub l: BTreeMap<String, &'static str>,
    pub g: BTreeMap<String, String>,
}

fn mib(b: u64) -> String {
    if b >= 10 << 30 {
        format!("{:.0} GiB", b as f64 / (1u64 << 30) as f64)
    } else if b >= 1 << 30 {
        format!("{:.1} GiB", b as f64 / (1u64 << 30) as f64)
    } else {
        format!("{:.0} MiB", b as f64 / (1u64 << 20) as f64)
    }
}

/// Graph width (one sample a unit) and height.
const GW: f64 = 300.0;
const GH: f64 = 60.0;

fn line(values: &[f64]) -> (String, f64) {
    let max = values.iter().copied().fold(0.0f64, f64::max);
    let top = if max <= 0.0 { 1.0 } else { max };
    let n = values.len();
    let pts = values
        .iter()
        .enumerate()
        .map(|(i, v)| {
            let x = GW - (n - 1 - i) as f64 * (GW / (super::SAMPLES - 1) as f64);
            let y = (GH - 2.0) - (v / top) * (GH - 4.0);
            format!("{x:.1},{y:.1}")
        })
        .collect::<Vec<_>>()
        .join(" ");
    (pts, max)
}

pub fn view(rd: &Readings, samples: &[Sample]) -> View {
    let mut v = View::default();
    let r = &mut v.r;
    r.insert(
        "at".into(),
        format!(
            "{} UTC",
            engine_db::Timestamp::from_unix(rd.at_unix as i64)
                .map(|t| t.iso().get(11..19).unwrap_or("").to_string())
                .unwrap_or_default()
        ),
    );
    r.insert("mode".into(), rd.gate.mode.name().into());
    r.insert(
        "db.state".into(),
        if rd.db.up {
            "up".into()
        } else if rd.db.asleep {
            "asleep".into()
        } else {
            match rd.db.down_for_s {
                Some(s) => format!("down for {s:.0} s"),
                None => "down".into(),
            }
        },
    );
    r.insert(
        "db.use".into(),
        format!(
            "{} of {} connection(s) in use ({} open); {} more held for the control room",
            rd.db.in_use, rd.db.max, rd.db.open, rd.db.reserved
        ),
    );
    v.m.insert("db".into(), f64::from(rd.db.in_use));
    for s in &rd.db.shares {
        r.insert(
            format!("share.{}", s.name),
            format!("{} of {} free", s.available, s.share),
        );
    }
    match rd.memory.resident {
        Some(res) => {
            r.insert(
                "mem".into(),
                format!(
                    "{} of {} in use by the engine",
                    mib(res),
                    mib(rd.memory.total)
                ),
            );
            v.m.insert("mem".into(), res as f64);
        }
        None => {
            r.insert("mem".into(), "not measured on this system".into());
        }
    }
    match &rd.disk {
        Some(d) => {
            r.insert(
                "disk".into(),
                format!("{} free of {}", mib(d.free), mib(d.total)),
            );
            v.m.insert("disk".into(), d.total.saturating_sub(d.free) as f64);
        }
        None => {
            r.insert("disk".into(), "not measured on this system".into());
        }
    }
    r.insert(
        "jobs".into(),
        match &rd.jobs {
            Some(j) => format!(
                "{} queued, {} running, {} dead",
                j.queued, j.running, j.dead
            ),
            None => "not read yet".into(),
        },
    );
    r.insert(
        "shed".into(),
        format!(
            "{} of 4{}",
            rd.shedding.level,
            if rd.shedding.floor > 0 {
                format!(" (set by hand: at least {})", rd.shedding.floor)
            } else {
                String::new()
            }
        ),
    );
    v.m.insert("shed".into(), f64::from(rd.shedding.level));
    r.insert(
        "queue".into(),
        format!(
            "shortest wait {:.0} ms, runtime late {:.0} ms",
            rd.shedding.queue_ms, rd.shedding.lag_ms
        ),
    );
    r.insert(
        "publishing".into(),
        match rd.publishing_paused {
            Some(true) => "paused".into(),
            Some(false) => "running".into(),
            None => "not in this server".into(),
        },
    );
    r.insert("hold".into(), if rd.hold { "on" } else { "off" }.into());
    r.insert(
        "rate".into(),
        if rd.gate.rate == 0 {
            "no limit".into()
        } else {
            format!("{} a second per address", rd.gate.rate)
        },
    );
    r.insert(
        "challenge".into(),
        if rd.gate.challenge { "on" } else { "off" }.into(),
    );
    let c = &rd.gate.counts;
    r.insert(
        "turned".into(),
        format!(
            "{} blocked, {} checked, {} over the rate limit, {} refused by the mode",
            c.blocked, c.challenged, c.limited, c.refused
        ),
    );
    for s in &rd.compartments {
        v.l.insert(s.name.to_string(), s.state.name());
        r.insert(format!("c.{}.state", s.name), s.state.name().into());
        r.insert(
            format!("c.{}.reason", s.name),
            s.reason.clone().unwrap_or_default(),
        );
    }
    let take = |f: fn(&Sample) -> f64| samples.iter().map(f).collect::<Vec<f64>>();
    let last = samples.last().copied().unwrap_or_default();
    for (k, vals, now, unit) in [
        ("rps", take(|s| s.rps), last.rps, "requests a second"),
        ("lat", take(|s| s.avg_ms), last.avg_ms, "ms average"),
        ("eps", take(|s| s.eps), last.eps, "errors a second"),
    ] {
        let (pts, max) = line(&vals);
        v.g.insert(k.into(), pts);
        r.insert(
            format!("g.{k}"),
            format!(
                "{now:.1} {unit} now; highest {max:.1} over the last {} s",
                vals.len()
            ),
        );
    }
    r.insert("lat.max".into(), format!("{:.1} ms", last.max_ms));
    v
}

#[derive(Serialize)]
struct Item {
    name: &'static str,
    label: &'static str,
    priority: &'static str,
    state: &'static str,
    reason: Option<String>,
    manual: bool,
    pausable: bool,
}

async fn panel(State(c): C, headers: HeaderMap, Query(n): Query<Notice>) -> Response {
    let Some(s) = session_of(&c, &headers) else {
        return see_other("/admin/control/login/");
    };
    render_panel(
        &c,
        &s,
        StatusCode::OK,
        n.notice.as_deref(),
        n.error.as_deref(),
    )
}

fn render_panel(
    c: &ControlRoom,
    s: &OpSession,
    status: StatusCode,
    notice: Option<&str>,
    error: Option<&str>,
) -> Response {
    let rd = c.readings();
    let samples = c.samples();
    let v = view(&rd, &samples);
    let items: Vec<Item> = rd
        .compartments
        .iter()
        .map(|x| Item {
            name: x.name,
            label: x.compartment.label(),
            priority: x.priority,
            state: x.state.name(),
            reason: x.reason.clone(),
            manual: x.manual,
            pausable: matches!(
                x.compartment,
                Compartment::Jobs
                    | Compartment::Mail
                    | Compartment::Webhooks
                    | Compartment::Editing
            ),
        })
        .collect();
    let live = cfg!(feature = "realtime");
    let mut flags: Vec<(String, bool)> = c
        .flags
        .snapshot()
        .iter()
        .map(|(k, v)| (k.clone(), *v))
        .collect();
    flags.sort();
    let flags: Vec<_> = flags
        .into_iter()
        .map(|(name, on)| context! { name, on })
        .collect();
    let purge = c.preview(&Lever::PurgeCdn, None);
    let rollback = c.preview(&Lever::Rollback, None);
    c.ui.page(
        status,
        "admin/control/panel.html",
        context! {
            title => "Control room",
            op => s.op.name,
            break_glass => s.op.break_glass.is_some(),
            csrf => s.csrf,
            notice, error,
            v,
            items,
            mode => rd.gate.mode.name(),
            modes => [Mode::Normal, Mode::ReadOnly, Mode::FilesOnly].map(|m| m.name()),
            blocks => rd.gate.blocks,
            rate => rd.gate.rate,
            challenge => rd.gate.challenge,
            hold => rd.hold,
            shed_floor => rd.shedding.floor,
            db_max => rd.db.max,
            mem_total => rd.memory.total,
            disk_total => rd.disk.as_ref().map(|d| d.total),
            has_jobs => c.reg.present(Compartment::Jobs),
            has_editing => c.reg.present(Compartment::Editing),
            publishing => rd.publishing_paused,
            approvals => rd.approvals,
            two_person => rd.two_person,
            purge_ok => purge.available,
            purge_why => purge.effect,
            rollback_why => rollback.effect,
            break_glass_used => rd.break_glass.used,
            live,
            flags,
        },
    )
}

async fn readings_json(State(c): C, headers: HeaderMap) -> Response {
    if session_of(&c, &headers).is_none() {
        return (StatusCode::UNAUTHORIZED, "sign in first\n").into_response();
    }
    let rd = c.readings();
    let v = view(&rd, &c.samples());
    (
        [(header::CONTENT_TYPE, "application/json")],
        serde_json::to_string(&v).unwrap_or_default(),
    )
        .into_response()
}

async fn readings_text(State(c): C, headers: HeaderMap) -> Response {
    if session_of(&c, &headers).is_none() {
        return (StatusCode::UNAUTHORIZED, "sign in first\n").into_response();
    }
    (
        [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
        c.readings().text(),
    )
        .into_response()
}

#[allow(unused_variables)]
async fn live(State(c): C, headers: HeaderMap, RawQuery(q): RawQuery) -> Response {
    if session_of(&c, &headers).is_none() {
        return (StatusCode::UNAUTHORIZED, "sign in first\n").into_response();
    }
    #[cfg(feature = "realtime")]
    if let Some(h) = c.live()
        && c.reg.would_admit(Compartment::Realtime)
    {
        return h.stream(&[super::LIVE_TAG], &headers, q.as_deref());
    }
    (
        StatusCode::SERVICE_UNAVAILABLE,
        [(header::RETRY_AFTER, "30")],
        "live updates are off: reload the page for new readings\n",
    )
        .into_response()
}

// ----- levers ---------------------------------------------------------------------

fn preview_page(
    c: &ControlRoom,
    s: &OpSession,
    l: &Lever,
    fields: &FormData,
    ip: Option<IpAddr>,
    error: Option<&str>,
) -> Response {
    let p = c.preview(l, ip);
    let hidden: Vec<(String, String)> = fields
        .0
        .iter()
        .filter(|(k, _)| !matches!(k.as_str(), "_csrf" | "go" | "confirm"))
        .cloned()
        .collect();
    c.ui.page(
        if error.is_some() {
            StatusCode::FORBIDDEN
        } else {
            StatusCode::OK
        },
        "admin/control/preview.html",
        context! {
            title => format!("Confirm: {}", p.lever),
            op => s.op.name,
            break_glass => s.op.break_glass.is_some(),
            csrf => s.csrf,
            p,
            hidden,
            error,
        },
    )
}

async fn lever(
    State(c): C,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Form(form): Form<FormData>,
) -> Response {
    let Some(s) = session_of(&c, &headers) else {
        return see_other("/admin/control/login/");
    };
    if !csrf_ok(&s, &headers, &form) {
        return engine_auth::web::forbidden_csrf(&c.ui);
    }
    let ip = ip_of(&c, &headers, Some(peer));
    let l = match Lever::from_fields(|k| form.get(k).map(str::to_string)) {
        Ok(l) => l,
        Err(e) => return see_other(&format!("/admin/control/?error={}", url_encode(&e))),
    };
    let apply = form.get("go") == Some("apply");
    if !apply || (!l.restores() && form.get("confirm").unwrap_or("").is_empty()) {
        return preview_page(&c, &s, &l, &form, ip, None);
    }
    let t0 = std::time::Instant::now();
    if !l.restores()
        && let Err(e) = c
            .recheck(&s.op, form.get("confirm").unwrap_or(""), ip)
            .await
    {
        return preview_page(&c, &s, &l, &form, ip, Some(&e));
    }
    if t0.elapsed() > std::time::Duration::from_millis(500) {
        eprintln!(
            "control room: re-checking {}'s credential took {:.2} s",
            s.op.name,
            t0.elapsed().as_secs_f64()
        );
    }
    let by = By {
        op: s.op.clone(),
        session: Some(s.key.clone()),
        request_id: Some(request_id(&headers)),
    };
    match c.request(&by, &l).await {
        Ok(m) => see_other(&format!("/admin/control/?notice={}", url_encode(&m))),
        Err(e) => see_other(&format!("/admin/control/?error={}", url_encode(&e))),
    }
}

/// Turn a feature flag on or off (DECISIONS.md, "Agency operations"):
/// a signed-in operator, audited with the operator's name; no re-check, a
/// flag is the site's own switch, not a lever on the server.
async fn flag(State(c): C, headers: HeaderMap, Form(form): Form<FormData>) -> Response {
    let Some(s) = session_of(&c, &headers) else {
        return see_other("/admin/control/login/");
    };
    if !csrf_ok(&s, &headers, &form) {
        return engine_auth::web::forbidden_csrf(&c.ui);
    }
    let name = form.get("name").unwrap_or("").trim().to_string();
    let on = form.get("on") == Some("on");
    let actor = s.op.actor().with_request(request_id(&headers));
    match c.flags.set(&c.db, &actor, &name, on).await {
        Ok(()) => see_other(&format!(
            "/admin/control/?notice={}",
            url_encode(&format!("{name} is {}", if on { "on" } else { "off" }))
        )),
        Err(e) => see_other(&format!(
            "/admin/control/?error={}",
            url_encode(&format!("{e:#}"))
        )),
    }
}

async fn approve(
    State(c): C,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Form(form): Form<FormData>,
) -> Response {
    let Some(s) = session_of(&c, &headers) else {
        return see_other("/admin/control/login/");
    };
    if !csrf_ok(&s, &headers, &form) {
        return engine_auth::web::forbidden_csrf(&c.ui);
    }
    let ip = ip_of(&c, &headers, Some(peer));
    if let Err(e) = c
        .recheck(&s.op, form.get("confirm").unwrap_or(""), ip)
        .await
    {
        return see_other(&format!("/admin/control/?error={}", url_encode(&e)));
    }
    let by = By {
        op: s.op.clone(),
        session: Some(s.key.clone()),
        request_id: Some(request_id(&headers)),
    };
    match c.approve(&by, form.get("id").unwrap_or("")).await {
        Ok(m) => see_other(&format!("/admin/control/?notice={}", url_encode(&m))),
        Err(e) => see_other(&format!("/admin/control/?error={}", url_encode(&e))),
    }
}

#[cfg(test)]
mod tests {
    use engine_core::control::{Net, Trust};

    fn allowed(trust: &Trust, allow: &[Net], peer: &str, xff: &[&str]) -> bool {
        let mut h = axum::http::HeaderMap::new();
        for v in xff {
            h.append("x-forwarded-for", v.parse().unwrap());
        }
        super::allowed(trust, allow, &h, Some(peer.parse().unwrap()))
    }

    #[test]
    fn a_forged_forwarded_address_never_satisfies_the_allow_list() {
        let allow = vec![Net::parse("127.0.0.0/8").unwrap()];
        let none = Trust::default();
        // A stranger claiming to be local, in one line or two.
        assert!(!allowed(&none, &allow, "203.0.113.9", &["127.0.0.1"]));
        assert!(!allowed(
            &none,
            &allow,
            "203.0.113.9",
            &["10.0.0.1", "127.0.0.1"]
        ));
        assert!(allowed(&none, &allow, "127.0.0.1", &[]));
        // Behind a trusted proxy on this host: the forwarded client counts,
        // so a stranger is refused even though the proxy is local...
        let proxy = Trust {
            proxies: vec![Net::parse("127.0.0.0/8").unwrap()],
            ..Trust::default()
        };
        assert!(!allowed(&proxy, &allow, "127.0.0.1", &["203.0.113.9"]));
        // ...whatever the client put first, or in an extra line.
        assert!(!allowed(
            &proxy,
            &allow,
            "127.0.0.1",
            &["127.0.0.1, 203.0.113.9"]
        ));
        assert!(!allowed(
            &proxy,
            &allow,
            "127.0.0.1",
            &["127.0.0.1", "203.0.113.9"]
        ));
        // A malformed header, or none, through the proxy: the client is
        // unknown, so it is refused (never taken for the local proxy).
        assert!(!allowed(&proxy, &allow, "127.0.0.1", &["127.0.0.1, junk"]));
        assert!(!allowed(&proxy, &allow, "127.0.0.1", &[]));
        // A real local client forwarded by the proxy is let in.
        let wide = vec![Net::parse("10.8.0.0/24").unwrap()];
        assert!(allowed(&proxy, &wide, "127.0.0.1", &["junk, 10.8.0.5"]));
        // A non-ASCII line the client added to the left is not read either;
        // non-ASCII where the proxy wrote is unknown, so refused.
        assert!(allowed(&proxy, &wide, "127.0.0.1", &["\u{e9}", "10.8.0.5"]));
        assert!(!allowed(&proxy, &wide, "127.0.0.1", &["10.8.0.5, \u{e9}"]));
    }
}
