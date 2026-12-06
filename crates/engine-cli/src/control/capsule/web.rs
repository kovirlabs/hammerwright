//! The control room's pages on its WireGuard door (D010). Passkey sign-in
//! from the room's own store; every lever that cuts service shows the
//! site's preview, then asks for a fresh passkey assertion (break-glass
//! sessions: the code printed beside the link). Restoring levers need no
//! re-check: undoing must never be harder than breaking.
//!
//! Plain pages, no styles worth naming, one shared script (the engine's
//! `passkey.mjs`): the room has to work on a phone over a slow tunnel.
//! Every POST must carry the room's own `Origin`; sessions are in memory
//! (a restart signs operators out), with a `SameSite=Strict` cookie.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::extract::{Form, Path, Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use engine_auth::webauthn::{self, ALGORITHMS, ClientData, Credential, b64, unb64};
use serde::Deserialize;
use serde_json::json;

use super::Room;
use super::sites::{self, SiteState};
use super::store::Passkey;
use crate::control::key::{self, now_unix, random_hex};
use crate::control::levers::{Lever, Pausable};

const SESSION_SECS: u64 = 30 * 60;
const IDLE_SECS: u64 = 10 * 60;
const MAX_SESSIONS: usize = 64;
const CHALLENGE_SECS: u64 = 300;
const MAX_CHALLENGES: usize = 256;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Purpose {
    /// Sign in.
    Control,
    /// Re-check before a lever.
    Confirm,
    /// Register a passkey through a setup link.
    Setup,
}

#[derive(Debug, Clone)]
struct Challenge {
    purpose: Purpose,
    operator: Option<String>,
    expires: u64,
}

#[derive(Debug, Clone)]
pub struct Session {
    pub operator: Option<String>,
    pub name: String,
    /// Break-glass: the nonce its confirmation code derives from.
    pub break_glass: Option<String>,
    created: u64,
    seen: u64,
}

#[derive(Debug, Default)]
pub struct Doorstate {
    sessions: Mutex<HashMap<String, Session>>,
    challenges: Mutex<HashMap<String, Challenge>>,
    used: Mutex<HashMap<String, u64>>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

impl Doorstate {
    pub fn new(used: HashMap<String, u64>) -> Self {
        Doorstate {
            used: Mutex::new(used),
            ..Default::default()
        }
    }

    fn challenge(&self, purpose: Purpose, operator: Option<String>) -> String {
        let mut b = [0u8; 32];
        getrandom::getrandom(&mut b).expect("random");
        let c = b64(&b);
        let now = now_unix();
        let mut m = lock(&self.challenges);
        m.retain(|_, v| v.expires > now);
        if m.len() >= MAX_CHALLENGES {
            // The oldest goes first; a flood from a peer cannot grow memory.
            if let Some(k) = m
                .iter()
                .min_by_key(|(_, v)| v.expires)
                .map(|(k, _)| k.clone())
            {
                m.remove(&k);
            }
        }
        m.insert(
            c.clone(),
            Challenge {
                purpose,
                operator,
                expires: now + CHALLENGE_SECS,
            },
        );
        c
    }

    /// Use up a challenge the room issued for `purpose` (and `operator`).
    fn take(&self, raw: &[u8], purpose: Purpose, operator: Option<&str>) -> bool {
        let c = lock(&self.challenges).remove(&b64(raw));
        c.is_some_and(|c| {
            c.purpose == purpose && c.expires > now_unix() && c.operator.as_deref() == operator
        })
    }

    fn open_session(&self, s: Session) -> String {
        let id = random_hex(32);
        let now = now_unix();
        let mut m = lock(&self.sessions);
        m.retain(|_, v| live(v, now));
        if m.len() >= MAX_SESSIONS
            && let Some(k) = m.iter().min_by_key(|(_, v)| v.seen).map(|(k, _)| k.clone())
        {
            m.remove(&k);
        }
        m.insert(id.clone(), s);
        id
    }

    fn session(&self, headers: &HeaderMap, secure: bool) -> Option<Session> {
        let id = cookie(headers, cookie_name(secure))?;
        let now = now_unix();
        let mut m = lock(&self.sessions);
        let s = m.get_mut(&id)?;
        if !live(s, now) {
            m.remove(&id);
            return None;
        }
        s.seen = now;
        Some(s.clone())
    }

    fn end(&self, headers: &HeaderMap, secure: bool) {
        if let Some(id) = cookie(headers, cookie_name(secure)) {
            lock(&self.sessions).remove(&id);
        }
    }
}

fn live(s: &Session, now: u64) -> bool {
    now < s.created + SESSION_SECS && now < s.seen + IDLE_SECS
}

fn cookie_name(secure: bool) -> &'static str {
    if secure {
        "__Host-control-room"
    } else {
        "control-room"
    }
}

fn cookie(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .find_map(|kv| {
            let (k, v) = kv.trim().split_once('=')?;
            (k == name).then(|| v.to_string())
        })
}

type S = State<Arc<Room>>;

pub fn router(room: Arc<Room>) -> Router {
    Router::new()
        .route("/", get(home))
        .route("/passkey.mjs", get(script))
        .route("/passkey/", post(options))
        .route("/login/", post(login))
        .route("/logout/", post(logout))
        .route("/setup/{token}", get(setup_page).post(setup_finish))
        .route("/lever/", post(lever))
        .route(
            "/break-glass/{token}",
            get(break_glass_page).post(break_glass_use),
        )
        .route("/health", get(|| async { "ok" }))
        .layer(axum::middleware::from_fn_with_state(room.clone(), guard))
        .with_state(room)
}

/// Same-origin POSTs only; nothing cached, framed or fetched elsewhere.
async fn guard(State(room): S, req: Request, next: Next) -> Response {
    if req.method() == Method::POST {
        let origin = req
            .headers()
            .get(header::ORIGIN)
            .and_then(|v| v.to_str().ok());
        if origin != Some(room.rp.origin.as_str()) {
            return (
                StatusCode::FORBIDDEN,
                "refused: not from the control room's own page",
            )
                .into_response();
        }
    }
    let mut r = next.run(req).await;
    let h = r.headers_mut();
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    h.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    h.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(
            "default-src 'none'; script-src 'self'; connect-src 'self'; img-src 'self' data:; \
             style-src 'unsafe-inline'; form-action 'self'; frame-ancestors 'none'; base-uri 'none'",
        ),
    );
    r
}

// ----- pages -----------------------------------------------------------------------

fn esc(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '"' => o.push_str("&quot;"),
            '\'' => o.push_str("&#39;"),
            c => o.push(c),
        }
    }
    o
}

fn page(title: &str, body: &str) -> Html<String> {
    Html(format!(
        "<!doctype html>\n<html lang=\"en\"><head><meta charset=\"utf-8\">\
         <meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
         <title>{} · Control room</title>\
         <style>body{{font:1rem/1.5 system-ui,sans-serif;max-width:48rem;margin:0 auto;padding:1rem}}\
         button{{min-height:44px;min-width:44px;font:inherit}}pre{{white-space:pre-wrap}}</style>\
         <script type=\"module\" src=\"/passkey.mjs\"></script></head>\
         <body><main><h1>{}</h1>{body}</main></body></html>",
        esc(title),
        esc(title)
    ))
}

fn refused(status: StatusCode, why: &str) -> Response {
    (
        status,
        page(
            "Refused",
            &format!(
                "<p role=\"alert\">{}</p><p><a href=\"/\">Back to the control room</a></p>",
                esc(why)
            ),
        ),
    )
        .into_response()
}

const PASSKEY_FIELDS: &str = "<input type=\"hidden\" name=\"_csrf\" value=\"-\">\
    <input type=\"hidden\" name=\"credential\" value=\"\">\
    <p data-passkey-status hidden role=\"alert\">The passkey was not accepted. Try again.</p>";

async fn script() -> Response {
    (
        [(header::CONTENT_TYPE, "text/javascript; charset=utf-8")],
        include_str!("../../../../engine-auth/ui/passkey.mjs"),
    )
        .into_response()
}

fn lever_form(site: &str, l: &Lever, label: &str, break_glass: bool) -> String {
    let lever = serde_json::to_string(l).unwrap_or_default();
    let hidden = format!(
        "<input type=\"hidden\" name=\"site\" value=\"{}\"><input type=\"hidden\" name=\"lever\" value=\"{}\">",
        esc(site),
        esc(&lever)
    );
    if l.restores() {
        return format!(
            "<form method=\"post\" action=\"/lever/\">{hidden}<button type=\"submit\">{}</button></form>",
            esc(label)
        );
    }
    if break_glass {
        return format!(
            "<form method=\"post\" action=\"/lever/\">{hidden}\
             <p><label>Confirmation code (printed beside the break-glass link) \
             <input name=\"code\" inputmode=\"numeric\" autocomplete=\"off\" required></label></p>\
             <button type=\"submit\">{}</button></form>",
            esc(label)
        );
    }
    format!(
        "<form method=\"post\" action=\"/lever/\" data-passkey=\"confirm\" data-passkey-options=\"/passkey/\">\
         {hidden}{PASSKEY_FIELDS}<button type=\"submit\">{} (confirm with your passkey)</button></form>",
        esc(label)
    )
}

async fn home(State(room): S, headers: HeaderMap) -> Response {
    let Some(s) = room.door.session(&headers, room.secure()) else {
        let body = format!(
            "<form method=\"post\" action=\"/login/\" data-passkey=\"control\" data-passkey-options=\"/passkey/\">\
             {PASSKEY_FIELDS}<p><button type=\"submit\">Sign in with a passkey</button></p></form>\
             <p data-passkey-unsupported hidden>This browser cannot use passkeys. \
             From a shell on the host, <code>engine control-room break-glass</code> prints a one-time link.</p>"
        );
        return page("Control room", &body).into_response();
    };
    let views = sites::read_all(&room.sites(), &who(&s)).await;
    let mut body = format!(
        "<p>Signed in as {}{}.</p><form method=\"post\" action=\"/logout/\"><button type=\"submit\">Sign out</button></form>",
        esc(&s.name),
        if s.break_glass.is_some() {
            " (break-glass)"
        } else {
            ""
        }
    );
    if views.is_empty() {
        body.push_str(
            "<p>No sites on this host yet. Add one from a shell: \
             <code>engine control-room site add NAME /path/to/site</code>.</p>",
        );
    }
    let bg = s.break_glass.is_some();
    for v in &views {
        body.push_str(&format!("<section><h2>{}</h2>", esc(&v.name)));
        match &v.state {
            SiteState::Answering { text, .. } => {
                body.push_str(&format!("<pre>{}</pre>", esc(text)));
                use engine_core::control::Mode;
                for (l, label) in [
                    (Lever::Mode { mode: Mode::Normal }, "Normal mode"),
                    (
                        Lever::Mode {
                            mode: Mode::ReadOnly,
                        },
                        "Read-only",
                    ),
                    (
                        Lever::Mode {
                            mode: Mode::FilesOnly,
                        },
                        "Published files only",
                    ),
                    (
                        Lever::Pause {
                            what: Pausable::Jobs,
                        },
                        "Pause jobs",
                    ),
                    (
                        Lever::Resume {
                            what: Pausable::Jobs,
                        },
                        "Resume jobs",
                    ),
                    (Lever::Challenge { on: true }, "\"Under attack\" check on"),
                    (Lever::Challenge { on: false }, "\"Under attack\" check off"),
                ] {
                    body.push_str(&lever_form(&v.name, &l, label, bg));
                }
            }
            SiteState::Stopped => {
                body.push_str("<p>Not running: no server answers on its socket.</p>")
            }
            SiteState::Silent(why) => body.push_str(&format!(
                "<p role=\"alert\">Not answering: {}</p>",
                esc(why)
            )),
        }
        body.push_str("</section>");
    }
    page("Control room", &body).into_response()
}

fn who(s: &Session) -> String {
    format!("{} (control room)", s.name)
}

// ----- passkeys --------------------------------------------------------------------

#[derive(Deserialize)]
struct OptionsForm {
    purpose: String,
    #[serde(default)]
    token: String,
}

async fn options(State(room): S, headers: HeaderMap, Form(f): Form<OptionsForm>) -> Response {
    let rp = &room.rp;
    let v = match f.purpose.as_str() {
        "control" => json!({"publicKey": {
            "challenge": room.door.challenge(Purpose::Control, None),
            "rpId": rp.id, "timeout": 120000, "userVerification": "required",
            "allowCredentials": [],
        }}),
        "confirm" => {
            let Some(s) = room.door.session(&headers, room.secure()) else {
                return refused(StatusCode::FORBIDDEN, "sign in first");
            };
            let Some(op) = s.operator.clone() else {
                return refused(
                    StatusCode::FORBIDDEN,
                    "a break-glass session confirms with its code",
                );
            };
            let allow: Vec<_> = room.store.read(|d| {
                d.operator(&op)
                    .map(|o| {
                        o.passkeys
                            .iter()
                            .map(|p| json!({"type": "public-key", "id": p.id}))
                            .collect()
                    })
                    .unwrap_or_default()
            });
            json!({"publicKey": {
                "challenge": room.door.challenge(Purpose::Confirm, Some(op)),
                "rpId": rp.id, "timeout": 120000, "userVerification": "required",
                "allowCredentials": allow,
            }})
        }
        "setup" => {
            let Some(o) = room.store.setup_operator(&f.token) else {
                return refused(
                    StatusCode::FORBIDDEN,
                    "this setup link has expired or was already used",
                );
            };
            let exclude: Vec<_> = o
                .passkeys
                .iter()
                .map(|p| json!({"type": "public-key", "id": p.id}))
                .collect();
            let params: Vec<_> = ALGORITHMS
                .iter()
                .map(|a| json!({"type": "public-key", "alg": a}))
                .collect();
            json!({"publicKey": {
                "rp": {"id": rp.id, "name": "Control room"},
                "user": {"id": o.handle, "name": o.name, "displayName": o.name},
                "challenge": room.door.challenge(Purpose::Setup, Some(o.id.clone())),
                "pubKeyCredParams": params, "timeout": 120000, "attestation": "none",
                "authenticatorSelection": {"residentKey": "required", "userVerification": "required"},
                "excludeCredentials": exclude,
            }})
        }
        _ => return refused(StatusCode::BAD_REQUEST, "unknown purpose"),
    };
    ([(header::CONTENT_TYPE, "application/json")], v.to_string()).into_response()
}

/// Check an assertion for `purpose`; on success the operator's id and name.
fn assert(
    room: &Room,
    credential: &str,
    purpose: Purpose,
    operator: Option<&str>,
) -> Result<(String, String), String> {
    let cred = Credential::parse(credential).map_err(|e| e.to_string())?;
    let client = ClientData::parse(&cred.response.client_data_json).map_err(|e| e.to_string())?;
    if !room.door.take(&client.challenge, purpose, operator) {
        return Err(
            "the passkey answered a challenge the control room did not ask (or it expired)".into(),
        );
    }
    let id = b64(&cred.raw_id().map_err(|e| e.to_string())?);
    let (op, pk) = room
        .store
        .read(|d| d.by_passkey(&id).map(|(o, p)| (o.clone(), p.clone())))
        .ok_or("this passkey is not an operator's")?;
    if operator.is_some_and(|want| want != op.id) {
        return Err("this passkey belongs to another operator".into());
    }
    let public = unb64(&pk.public_key).ok_or("stored key unreadable")?;
    let n = webauthn::verify_assertion(&room.rp, &client, &cred, &public, pk.count)
        .map_err(|e| e.to_string())?;
    room.store.set_count(&id, n).map_err(|e| format!("{e:#}"))?;
    Ok((op.id, op.name))
}

#[derive(Deserialize)]
struct CredForm {
    #[serde(default)]
    credential: String,
}

fn signed_in(room: &Room, s: Session) -> Response {
    let id = room.door.open_session(s);
    let secure = room.secure();
    let c = format!(
        "{}={id}; Path=/; HttpOnly; SameSite=Strict{}",
        cookie_name(secure),
        if secure { "; Secure" } else { "" }
    );
    let mut r = Redirect::to("/").into_response();
    if let Ok(v) = HeaderValue::from_str(&c) {
        r.headers_mut().insert(header::SET_COOKIE, v);
    }
    r
}

fn session_of(operator: Option<String>, name: String, break_glass: Option<String>) -> Session {
    let now = now_unix();
    Session {
        operator,
        name,
        break_glass,
        created: now,
        seen: now,
    }
}

async fn login(State(room): S, Form(f): Form<CredForm>) -> Response {
    match assert(&room, &f.credential, Purpose::Control, None) {
        Ok((id, name)) => {
            room.store.audit_or_alert(&name, "sign-in", "passkey");
            signed_in(&room, session_of(Some(id), name, None))
        }
        Err(why) => {
            room.store
                .audit_or_alert("unknown", "sign-in refused", &why);
            refused(StatusCode::FORBIDDEN, &format!("Not signed in: {why}"))
        }
    }
}

async fn logout(State(room): S, headers: HeaderMap) -> Response {
    room.door.end(&headers, room.secure());
    Redirect::to("/").into_response()
}

async fn setup_page(State(room): S, Path(token): Path<String>) -> Response {
    let Some(o) = room.store.setup_operator(&token) else {
        return refused(
            StatusCode::NOT_FOUND,
            "This setup link has expired or was already used.",
        );
    };
    let body = format!(
        "<p>Register a passkey for operator {}.</p>\
         <form method=\"post\" action=\"/setup/{t}\" data-passkey=\"setup\" data-passkey-options=\"/passkey/\">\
         <input type=\"hidden\" name=\"token\" value=\"{t}\">{PASSKEY_FIELDS}\
         <p><button type=\"submit\">Create a passkey</button></p></form>\
         <p data-passkey-unsupported hidden>This browser cannot create passkeys.</p>",
        esc(&o.name),
        t = esc(&token)
    );
    page("Set up your passkey", &body).into_response()
}

async fn setup_finish(
    State(room): S,
    Path(token): Path<String>,
    Form(f): Form<CredForm>,
) -> Response {
    let Some(o) = room.store.setup_operator(&token) else {
        return refused(
            StatusCode::FORBIDDEN,
            "This setup link has expired or was already used.",
        );
    };
    let r = (|| {
        let cred = Credential::parse(&f.credential).map_err(|e| e.to_string())?;
        let client =
            ClientData::parse(&cred.response.client_data_json).map_err(|e| e.to_string())?;
        if !room
            .door
            .take(&client.challenge, Purpose::Setup, Some(&o.id))
        {
            return Err(
                "the passkey answered a challenge the control room did not ask".to_string(),
            );
        }
        let n =
            webauthn::verify_registration(&room.rp, &client, &cred).map_err(|e| e.to_string())?;
        room.store
            .finish_setup(
                &token,
                Passkey {
                    id: b64(&n.id),
                    public_key: b64(&n.public_key),
                    count: n.sign_count,
                    added: now_unix(),
                },
            )
            .map_err(|e| format!("{e:#}"))
    })();
    match r {
        Ok(o) => {
            room.store
                .audit_or_alert(&o.name, "passkey added", "setup link");
            signed_in(&room, session_of(Some(o.id), o.name, None))
        }
        Err(why) => refused(StatusCode::FORBIDDEN, &format!("No passkey added: {why}")),
    }
}

// ----- levers ----------------------------------------------------------------------

#[derive(Deserialize)]
struct LeverForm {
    site: String,
    lever: String,
    #[serde(default)]
    credential: String,
    #[serde(default)]
    code: String,
}

async fn lever(State(room): S, headers: HeaderMap, Form(f): Form<LeverForm>) -> Response {
    let Some(s) = room.door.session(&headers, room.secure()) else {
        return refused(StatusCode::FORBIDDEN, "Sign in first.");
    };
    let Ok(l) = serde_json::from_str::<Lever>(&f.lever) else {
        return refused(StatusCode::BAD_REQUEST, "Not a lever.");
    };
    let Some(site) = room.sites().into_iter().find(|x| x.name == f.site) else {
        return refused(StatusCode::NOT_FOUND, "No such site on this host.");
    };
    if !l.restores() {
        let checked = match &s.break_glass {
            Some(nonce) => {
                if key::same(f.code.trim(), &room.key.confirm_code(nonce)) {
                    Ok(())
                } else {
                    Err("the confirmation code does not match".to_string())
                }
            }
            None if f.credential.is_empty() => {
                Err("this lever needs a fresh passkey assertion".into())
            }
            None => assert(
                &room,
                &f.credential,
                Purpose::Confirm,
                s.operator.as_deref(),
            )
            .map(|_| ()),
        };
        if let Err(why) = checked {
            room.store.audit_or_alert(
                &s.name,
                "lever refused",
                &format!("{}: {}: {why}", site.name, l.describe()),
            );
            return refused(StatusCode::FORBIDDEN, &format!("Not done: {why}."));
        }
    }
    let a = sites::pull(&site, l.clone(), false, &who(&s)).await;
    room.store.audit_or_alert(
        &s.name,
        "lever",
        &format!(
            "{}: {}: {}{}",
            site.name,
            l.describe(),
            if a.ok { "" } else { "refused: " },
            a.message
        ),
    );
    let body = format!(
        "<p role=\"status\">{}: {}</p><pre>{}</pre><p><a href=\"/\">Back to the control room</a></p>",
        esc(&site.name),
        esc(&l.describe()),
        esc(&a.message)
    );
    let status = if a.ok {
        StatusCode::OK
    } else {
        StatusCode::CONFLICT
    };
    (status, page(if a.ok { "Done" } else { "Not done" }, &body)).into_response()
}

// ----- break-glass -----------------------------------------------------------------

async fn break_glass_page(Path(token): Path<String>) -> Response {
    let body = format!(
        "<p>A one-time sign-in link from a shell on this host. It works once.</p>\
         <form method=\"post\" action=\"/break-glass/{}\"><button type=\"submit\">Sign in</button></form>",
        esc(&token)
    );
    page("Break-glass sign-in", &body).into_response()
}

async fn break_glass_use(State(room): S, Path(token): Path<String>) -> Response {
    let Some((nonce, exp)) = room.key.check_break_glass(&token) else {
        room.store
            .audit_or_alert("break-glass", "sign-in refused", "bad or expired link");
        return refused(
            StatusCode::FORBIDDEN,
            "This link is not valid or has expired.",
        );
    };
    {
        let mut used = lock(&room.door.used);
        if used.contains_key(&nonce) {
            drop(used);
            room.store
                .audit_or_alert("break-glass", "sign-in refused", "link used twice");
            return refused(StatusCode::FORBIDDEN, "This link was already used.");
        }
        if let Err(e) = room.store.use_nonce(&nonce, exp) {
            return refused(StatusCode::INTERNAL_SERVER_ERROR, &format!("{e:#}"));
        }
        used.insert(nonce.clone(), exp);
    }
    crate::control::alert("control room: a break-glass link was used");
    room.store
        .audit_or_alert("break-glass", "sign-in", &nonce[..8]);
    signed_in(&room, session_of(None, "break-glass".into(), Some(nonce)))
}

#[cfg(test)]
mod tests {
    use super::super::{CapsuleConfig, Room};
    use super::*;
    use axum::body::Body;
    use engine_auth::webauthn::softkey::SoftKey;
    use tower::ServiceExt as _;

    const ORIGIN: &str = "http://localhost:8443";

    fn room(dir: &std::path::Path) -> Arc<Room> {
        let mut c = CapsuleConfig::example();
        c.door.origin = ORIGIN.into();
        c.save(dir).unwrap();
        Arc::new(Room::open(dir).unwrap())
    }

    fn enc(s: &str) -> String {
        s.bytes()
            .map(|b| match b {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' => {
                    (b as char).to_string()
                }
                _ => format!("%{b:02X}"),
            })
            .collect()
    }

    async fn call(
        r: &Router,
        method: &str,
        path: &str,
        cookie: &str,
        form: &[(&str, &str)],
    ) -> (StatusCode, String, Option<String>) {
        let body: Vec<_> = form
            .iter()
            .map(|(k, v)| format!("{k}={}", enc(v)))
            .collect();
        let mut req = axum::http::Request::builder()
            .method(method)
            .uri(path)
            .header(header::ORIGIN, ORIGIN)
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded");
        if !cookie.is_empty() {
            req = req.header(header::COOKIE, cookie);
        }
        let res = r
            .clone()
            .oneshot(req.body(Body::from(body.join("&"))).unwrap())
            .await
            .unwrap();
        let status = res.status();
        let set = res
            .headers()
            .get(header::SET_COOKIE)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.split(';').next())
            .map(str::to_string);
        let b = axum::body::to_bytes(res.into_body(), 1 << 20)
            .await
            .unwrap();
        (status, String::from_utf8_lossy(&b).into_owned(), set)
    }

    /// A host with no sites: the room alone. An operator sets up a passkey
    /// from a setup link, signs out, signs in again with it, and a lever
    /// that cuts service is refused without a fresh assertion.
    #[tokio::test]
    async fn the_room_alone_signs_in_with_its_own_store() {
        let t = tempfile::tempdir().unwrap();
        let dir = t.path().join("room");
        let room = room(&dir);
        let r = router(room.clone());
        let (_, token) = room.store.add_operator("ana").unwrap();

        let (st, html, _) = call(&r, "GET", "/", "", &[]).await;
        assert_eq!(st, StatusCode::OK);
        assert!(html.contains("Sign in with a passkey") && !html.contains("password"));

        let (st, _, _) = call(&r, "GET", &format!("/setup/{token}"), "", &[]).await;
        assert_eq!(st, StatusCode::OK);
        let (_, opts, _) = call(
            &r,
            "POST",
            "/passkey/",
            "",
            &[("purpose", "setup"), ("token", &token)],
        )
        .await;
        let mut key = SoftKey::new();
        let cred = key.create(&serde_json::from_str(&opts).unwrap(), ORIGIN);
        let (st, _, c) = call(
            &r,
            "POST",
            &format!("/setup/{token}"),
            "",
            &[("credential", &cred)],
        )
        .await;
        assert_eq!(st, StatusCode::SEE_OTHER);
        let c = c.unwrap();
        let (_, html, _) = call(&r, "GET", "/", &c, &[]).await;
        assert!(
            html.contains("Signed in as ana") && html.contains("No sites on this host yet"),
            "{html}"
        );
        call(&r, "POST", "/logout/", &c, &[]).await;
        let (_, html, _) = call(&r, "GET", "/", &c, &[]).await;
        assert!(html.contains("Sign in with a passkey"));

        let (_, opts, _) = call(&r, "POST", "/passkey/", "", &[("purpose", "control")]).await;
        let cred = key.get(&serde_json::from_str(&opts).unwrap(), ORIGIN);
        let (st, _, c) = call(&r, "POST", "/login/", "", &[("credential", &cred)]).await;
        assert_eq!(st, StatusCode::SEE_OTHER);
        let c = c.unwrap();
        // The same assertion again: its challenge is used up.
        let (st, _, _) = call(&r, "POST", "/login/", "", &[("credential", &cred)]).await;
        assert_eq!(st, StatusCode::FORBIDDEN);

        // A site that is stopped: the cutting lever still needs the re-check.
        let site = t.path().join("blog");
        std::fs::create_dir(&site).unwrap();
        key::HostKey::load_or_create(&site).unwrap();
        room.add_site("blog", &site).unwrap();
        let (_, html, _) = call(&r, "GET", "/", &c, &[]).await;
        assert!(html.contains("Not running"), "{html}");
        let files_only = r#"{"lever":"mode","mode":"files-only"}"#;
        let (st, html, _) = call(
            &r,
            "POST",
            "/lever/",
            &c,
            &[("site", "blog"), ("lever", files_only)],
        )
        .await;
        assert_eq!(st, StatusCode::FORBIDDEN, "{html}");
        let (_, opts, _) = call(&r, "POST", "/passkey/", &c, &[("purpose", "confirm")]).await;
        let cred = key.get(&serde_json::from_str(&opts).unwrap(), ORIGIN);
        let (st, html, _) = call(
            &r,
            "POST",
            "/lever/",
            &c,
            &[
                ("site", "blog"),
                ("lever", files_only),
                ("credential", &cred),
            ],
        )
        .await;
        assert_eq!(
            st,
            StatusCode::CONFLICT,
            "re-checked, then the stopped site says so: {html}"
        );
        assert!(html.contains("not running"));

        let log = std::fs::read_to_string(dir.join("audit.jsonl")).unwrap();
        for a in ["passkey added", "sign-in", "lever refused", "\"lever\""] {
            assert!(log.contains(a), "{a} in {log}");
        }
    }

    #[tokio::test]
    async fn posts_from_elsewhere_and_reused_break_glass_links_are_refused() {
        let t = tempfile::tempdir().unwrap();
        let room = room(&t.path().join("room"));
        let r = router(room.clone());
        let req = axum::http::Request::builder()
            .method("POST")
            .uri("/passkey/")
            .header(header::ORIGIN, "https://elsewhere.example")
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(Body::from("purpose=control"))
            .unwrap();
        assert_eq!(
            r.clone().oneshot(req).await.unwrap().status(),
            StatusCode::FORBIDDEN
        );

        let (token, code, _) = room.key.break_glass(15);
        let (st, _, c) = call(&r, "POST", &format!("/break-glass/{token}"), "", &[]).await;
        assert_eq!(st, StatusCode::SEE_OTHER);
        let (_, html, _) = call(&r, "GET", "/", &c.unwrap(), &[]).await;
        assert!(html.contains("(break-glass)"));
        let (st, _, _) = call(&r, "POST", &format!("/break-glass/{token}"), "", &[]).await;
        assert_eq!(st, StatusCode::FORBIDDEN, "a link works once");
        // Even after a restart.
        let again = Arc::new(Room::open(&room.store.dir).unwrap());
        let (st, _, _) = call(
            &router(again),
            "POST",
            &format!("/break-glass/{token}"),
            "",
            &[],
        )
        .await;
        assert_eq!(st, StatusCode::FORBIDDEN);
        assert_eq!(code.len(), 8);
    }
}
